//! The second entry of the accepting operation (ADR-025): [`Repository::accept_statement`] takes
//! a signed statement and answers with the statement as the hub holds it, with the lines of the
//! hub, or with a typed refusal. Beside it stand the readers of a range of the statements and of
//! the record ([`held_in`], [`record_in`]), which answer the two reading requests, and the
//! selection of the statements that a fetch brings into a clone ([`statements_of_open_pulls`]).
//!
//! The rules are the ones of the local writer of phase 4, asked against the register at the tip
//! of `main` on the hub; they stand in the documentation of the method, which is the public one.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use super::{
    names_purge, AcceptContext, AcceptError, CurrentVisibility, Lock, Record, RecordDestination,
    RecordStep,
};
use crate::allowed::Allowed;
use crate::evidence::{self, Evidence, Merge, Placed};
use crate::history::{self, HistoryError, Parents};
use crate::lease;
use crate::object::CommitId;
use crate::oplog::{OperationName, CHECK, PR_APPROVE, PR_CLOSE, PR_OPEN, PURGE};
use crate::protocol::held::{
    read_held, HeldParseError, HeldStatement, HubLines, Range, StatementRefusal,
};
use crate::protocol::namespace::Visibility;
use crate::protocol::record::{read_record, HubKeys, RecordEntry, RecordParseError, SealError};
use crate::protocol::statement::{Body, Statement, StatementHash};
use crate::protocol::{ErrorMessage, QualifiedName, Reason};
use crate::pull::{self, TARGET};
use crate::refs::{BranchName, RefKind, WriteLock};
use crate::register::{Identity, Mode, ModeError, Register, RegisterAuthorizer, Verified};
use crate::repository::statements::actor_of_identity;
use crate::repository::submit::signed_by_hub;
use crate::repository::{PolicyError, Repository};
use crate::statements::{SetError, MAX_STATEMENT_LEN};
use crate::store::ObjectStore;
use crate::{Actor, AllowAll, Authorizer};

/// The destination of the statements that a hub holds for one repository (ADR-025): the held
/// statements one after the other, in the order of their numbers. The layout of a repository
/// holds no file for them (ADR-009); the hub keeps them where it keeps its data and passes the
/// way to them with every call, as it does for the record ([`RecordDestination`]).
///
/// [`Repository::accept_statement`] calls both methods under the lock of the references. The
/// reader of a range ([`held_in`]) and the preview of the verdict about `main`
/// ([`Repository::preview_main`]) call [`read`](Self::read) without the lock, beside a writer,
/// so `read` answers what is durable and nothing that is still being written.
pub trait StatementDestination {
    /// The held statements: the bytes of every one whose [`append`](Self::append) returned
    /// `Ok`, in their order, and nothing else. A repository without an accepted statement has
    /// none.
    ///
    /// The call may run without the lock, while an `append` runs. It never returns bytes of an
    /// append that has not returned, or that failed and was cut back: an implementation keeps
    /// the length of the durable part, which it sets after the sync, and reads up to it. A
    /// lock-free reader would otherwise serve a held statement that the hub then denies holding.
    /// What `read` returns beyond the held statements, a part of one left by a crash, is damage,
    /// which the readers report.
    ///
    /// # Errors
    ///
    /// The error of the storage.
    fn read(&mut self) -> io::Result<Vec<u8>>;

    /// Appends the bytes of one held statement and makes them durable. When the call returns
    /// `Ok`, the statement survives a crash and the answer leaves the hub.
    ///
    /// # Errors
    ///
    /// The error of the storage. The destination is then as it was before the call: an
    /// implementation cuts back what it wrote, because a part of a held statement makes the
    /// list unreadable.
    fn append(&mut self, held: &[u8]) -> io::Result<()>;
}

/// Why a statement was not accepted. [`Refused`](Self::Refused) is the answer to the sender
/// ([`answer`](Self::answer)); every other variant is a failure of the hub.
#[derive(Debug)]
#[non_exhaustive]
pub enum StatementError {
    /// The repository has a working copy. A clone keeps its statements through the operation
    /// log (ADR-011), not as a hub.
    NotBare {
        /// The root of the repository.
        path: PathBuf,
    },
    /// The statement is refused. Nothing was written, unless an earlier ref update was being
    /// completed.
    Refused(StatementRefusal),
    /// A failure that the accepting operation of a ref update shares: the lock is held, the
    /// record cannot be read or is damaged, the references do not agree with it, the register
    /// at the tip of `main` cannot be read, the policy cannot be read from the store, or an
    /// earlier ref update that stopped cannot be completed. It is never
    /// [`AcceptError::Stale`] or [`AcceptError::Refused`].
    Hub(Box<AcceptError>),
    /// The held statements could not be read or the new one could not be appended.
    StatementsIo {
        /// What was tried.
        step: RecordStep,
        /// The error of the destination.
        source: io::Error,
    },
    /// The held statements are damaged: one is refused by its reader.
    Statements(Box<HeldParseError>),
    /// The held statements are damaged: one breaks the order that the writer keeps. It carries
    /// another number than its place, a `record` line or a time before the one of the statement
    /// before it, or a `record` line after the last entry of the record.
    Order {
        /// The position of the held statement, from 1.
        position: usize,
        /// The number that it carries.
        number: u64,
    },
    /// The time of the hub lies before the time of the last held statement or of the last
    /// record entry: its clock stepped back. Nothing was written.
    Time {
        /// The time of the hub.
        now: i64,
        /// The time that it lies before.
        last: i64,
    },
    /// The history that a rule reads cannot be read from the store.
    History(Box<HistoryError>),
    /// The lines of the hub could not be signed: the signer failed or its signature does not
    /// verify. Nothing was written.
    Seal(Box<SealError>),
    // The verdict of a purge, fixed on the hub (STEMMA-399).
    /// A file that the hub keeps for a purge, its void statements, the commits that it removed,
    /// or the first entry with such files, could not be read or written.
    VoidedIo {
        /// The file or the directory.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
    /// A file that the hub keeps for a purge is damaged: it is not in the canonical form of its
    /// writer, or it is missing for a purge that the hub accepted with its files.
    Voided {
        /// The file.
        path: PathBuf,
    },
}

impl StatementError {
    /// The error message that answers the sender (ADR-023): [`ErrorMessage::StatementRefused`]
    /// for a refused statement, and `None` for a failure of the hub.
    pub fn answer(&self) -> Option<ErrorMessage> {
        match self {
            Self::Refused(refusal) => Some(ErrorMessage::StatementRefused(refusal.clone())),
            _ => None,
        }
    }

    /// The error of the file system, if that is what failed.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::StatementsIo { source, .. } | Self::VoidedIo { source, .. } => Some(source),
            Self::Hub(error) => error.io_error(),
            Self::Seal(error) => error.io_error(),
            Self::NotBare { .. }
            | Self::Refused(_)
            | Self::Statements(_)
            | Self::Order { .. }
            | Self::Time { .. }
            | Self::History(_)
            | Self::Voided { .. } => None,
        }
    }
}

impl fmt::Display for StatementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotBare { path } => write!(
                f,
                "{} has a working copy; a statement is accepted by a bare repository only",
                path.display()
            ),
            Self::Refused(refusal) => refusal.fmt(f),
            Self::Hub(error) => error.fmt(f),
            Self::StatementsIo { step, source } => {
                let step = match step {
                    RecordStep::Read => "read",
                    RecordStep::Append => "append to",
                };
                write!(f, "cannot {step} the statements of the hub: {source}")
            }
            Self::Statements(error) => write!(f, "the statements of the hub are damaged: {error}"),
            Self::Order { position, number } => write!(
                f,
                "the statements of the hub are damaged: held statement {position}, number \
                 {number}, breaks their order"
            ),
            Self::Time { now, last } => write!(
                f,
                "the time of the hub ({now}) lies before the time of its last statement or \
                 record entry ({last}); its clock stepped back"
            ),
            Self::History(error) => error.fmt(f),
            Self::Seal(error) => write!(f, "cannot sign the lines of the hub: {error}"),
            Self::VoidedIo { path, source } => write!(
                f,
                "cannot read or write the file of a purge at {}: {source}",
                path.display()
            ),
            Self::Voided { path } => write!(
                f,
                "the file of a purge at {} is damaged or missing; it cannot be rebuilt once \
                 the old objects are gone, so restore it from a backup",
                path.display()
            ),
        }
    }
}

// Each message is or includes the message of its cause, so no source is named (see the crate
// documentation).
impl Error for StatementError {}

impl From<AcceptError> for StatementError {
    fn from(error: AcceptError) -> Self {
        Self::Hub(Box::new(error))
    }
}

impl From<StatementRefusal> for StatementError {
    fn from(refusal: StatementRefusal) -> Self {
        Self::Refused(refusal)
    }
}

impl StatementError {
    /// The error of the accepting operation of a ref update for a failure of a rule of the
    /// statements that it asks: the error of the history and of the hub as they are, so they
    /// keep their classification, and every other error as [`AcceptError::Statements`].
    pub(super) fn into_accept(self) -> AcceptError {
        match self {
            Self::History(error) => AcceptError::History(error),
            Self::Hub(error) => *error,
            other => AcceptError::Statements(Box::new(other)),
        }
    }
}

impl From<HistoryError> for StatementError {
    fn from(error: HistoryError) -> Self {
        Self::History(Box::new(error))
    }
}

/// Whether the requester of a reading request may read the repository. The hub decides it from
/// its sign-in and its namespaces (ADR-024, ADR-027); the core takes the answer as an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadAccess {
    /// The requester may read the repository.
    Granted,
    /// The requester may not read it, or it does not exist.
    Denied,
}

/// Why a range of the statements or of the record was not read. [`NotReadable`](Self::NotReadable)
/// is the answer to the requester ([`answer`](Self::answer)); every other variant is a failure
/// of the hub.
#[derive(Debug)]
#[non_exhaustive]
pub enum RangeError {
    /// The requester may not read the repository ([`ReadAccess::Denied`]).
    NotReadable,
    /// The destination could not be read.
    Io(io::Error),
    /// A held statement is damaged.
    Held(Box<HeldParseError>),
    /// An entry of the record is damaged.
    Record(Box<RecordParseError>),
    /// The held statements or the record are damaged: an entry breaks the order that the writer
    /// keeps (see [`StatementError::Order`]; for the record, its number alone).
    Order {
        /// The position of the held statement or the entry, from 1.
        position: usize,
        /// The number that it carries.
        number: u64,
    },
}

impl RangeError {
    /// The error message that answers the requester: [`ErrorMessage::NotReadable`], and `None`
    /// for a failure of the hub.
    pub fn answer(&self) -> Option<ErrorMessage> {
        match self {
            Self::NotReadable => Some(ErrorMessage::NotReadable),
            _ => None,
        }
    }
}

impl fmt::Display for RangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotReadable => f.write_str("the requester may not read the repository"),
            Self::Io(error) => write!(f, "cannot read the destination: {error}"),
            Self::Held(error) => write!(f, "the statements of the hub are damaged: {error}"),
            Self::Record(error) => write!(f, "the record of ref updates is damaged: {error}"),
            Self::Order { position, number } => write!(
                f,
                "the statements or the record of the hub are damaged: their entry {position}, \
                 number {number}, breaks their order"
            ),
        }
    }
}

// Each message includes the message of its cause.
impl Error for RangeError {}

/// The held statements of a range, for the request that reads them (ADR-025). The reading
/// takes no lock; the destination answers only what is durable
/// ([`StatementDestination::read`]).
///
/// # Errors
///
/// [`RangeError::NotReadable`] for [`ReadAccess::Denied`], before the destination is read;
/// [`RangeError::Io`] if the destination cannot be read, and [`RangeError::Held`] and
/// [`RangeError::Order`] if it is damaged, which includes a part of a held statement that a
/// crash left at its end.
pub fn held_in(
    destination: &mut dyn StatementDestination,
    range: &Range,
    access: ReadAccess,
) -> Result<Vec<HeldStatement>, RangeError> {
    if access == ReadAccess::Denied {
        return Err(RangeError::NotReadable);
    }
    let bytes = destination.read().map_err(RangeError::Io)?;
    let held = read_held(&bytes).map_err(|error| RangeError::Held(Box::new(error)))?;
    if let Some((position, number)) = out_of_order(&held, None) {
        return Err(RangeError::Order { position, number });
    }
    Ok(held
        .into_iter()
        .filter(|held| range.contains(held.number()))
        .collect())
}

/// The entries of the record in a range, for the request that reads them (ADR-025). It reads
/// as [`held_in`] does, without the lock ([`RecordDestination::read`]). The chains of the
/// record are checked by the accepting operation and by the reader of the record in a clone;
/// this reader checks that the numbers follow one another.
///
/// # Errors
///
/// [`RangeError::NotReadable`] for [`ReadAccess::Denied`], before the destination is read;
/// [`RangeError::Io`] if the record cannot be read, and [`RangeError::Record`] and
/// [`RangeError::Order`] if it is damaged.
pub fn record_in(
    destination: &mut dyn RecordDestination,
    range: &Range,
    access: ReadAccess,
) -> Result<Vec<RecordEntry>, RangeError> {
    if access == ReadAccess::Denied {
        return Err(RangeError::NotReadable);
    }
    let bytes = destination.read().map_err(RangeError::Io)?;
    let entries = read_record(&bytes).map_err(|error| RangeError::Record(Box::new(error)))?;
    let numbers: Vec<u64> = entries.iter().map(RecordEntry::number).collect();
    if let Some((position, number)) = first_out_of_place(&numbers) {
        return Err(RangeError::Order { position, number });
    }
    Ok(entries
        .into_iter()
        .filter(|entry| range.contains(entry.number()))
        .collect())
}

/// The qualified name of a branch.
fn branch_reference(branch: &BranchName) -> QualifiedName {
    QualifiedName::new(RefKind::Branch, branch.clone())
}

/// The held statements and the merges of the record in the one order of the hub (ADR-025): a
/// held statement comes after the record entry that its `record` line names and before the next
/// one, and the held statements among themselves by their numbers. The fold takes one sequence
/// of numbers, so every step gets its place in that order as its number.
///
/// A merge is an entry that moves `main` with the opening of a pull request as its evidence;
/// its commit is the head that the opening names. The actor of a statement or of an entry is
/// built from its identity ([`Actors::of`]), so no step is left out: a closing or a merge of an
/// actor that a later register no longer holds still ends its pull request.
///
/// The third part maps the number of every placed statement to the `record` line of its held
/// statement, which the gate on a hub needs to judge a key that was retired or revoked.
///
/// A held statement in `void` is left out: it is about a commit that a purge removed
/// ([`voided_by_purges`]).
pub(super) fn placed_in_order(
    held: &[HeldStatement],
    entries: &[RecordEntry],
    actors: &Actors<'_>,
    void: &HashSet<StatementHash>,
) -> (Vec<Placed>, Vec<Merge>, BTreeMap<u64, u64>) {
    enum Step<'a> {
        Entry(&'a RecordEntry),
        Held(&'a HeldStatement),
    }
    let mut steps: Vec<((u64, u8, u64), Step<'_>)> = entries
        .iter()
        .map(|entry| ((entry.number(), 0, 0), Step::Entry(entry)))
        .chain(
            held.iter()
                .map(|held| ((held.record(), 1, held.number()), Step::Held(held))),
        )
        .collect();
    steps.sort_by_key(|(key, _)| *key);
    let main = branch_reference(&BranchName::try_new(TARGET).expect("`main` is a branch name"));
    let head_of = |pull: StatementHash| {
        held.iter()
            .find(|held| held.hash() == pull)
            .and_then(|held| match held.statement().body() {
                Body::Opening(opening) => Some(opening.head()),
                _ => None,
            })
    };
    let mut placed = Vec::new();
    let mut merges = Vec::new();
    let mut order = BTreeMap::new();
    for (number, (_, step)) in (1..).zip(steps) {
        match step {
            Step::Held(held) if void.contains(&held.hash()) => {}
            Step::Held(held) => {
                let actor = actors.of(held.actor(), held.register());
                let statement = held.statement().clone();
                placed.push(Placed::new(number, held.time(), actor, statement));
                order.insert(number, held.record());
            }
            Step::Entry(entry) => {
                let merged = entry
                    .update()
                    .payload()
                    .moves()
                    .iter()
                    .find(|moved| moved.name() == &main && moved.new_commit().is_some())
                    .and_then(|moved| moved.evidence());
                let Some(pull) = merged else {
                    continue;
                };
                // An opening that the hub does not hold, or that a purge voided, names no pull
                // request that the fold knows, and the fold skips its merge.
                if void.contains(&pull) {
                    continue;
                }
                if let Some(commit) = head_of(pull) {
                    merges.push(Merge {
                        pull,
                        number,
                        time: entry.time(),
                        by: actors.of(entry.actor(), entry.register()),
                        commit,
                    });
                }
            }
        }
    }
    (placed, merges, order)
}

// The purge of `main` on a hub (STEMMA-310).

/// A purge that the record holds: an entry that moves `main` with a held purge statement as its
/// evidence.
pub(crate) struct Cut {
    /// The number of the entry.
    pub(crate) entry: u64,
    /// The tip of `main` before the purge.
    pub(crate) old: CommitId,
    /// The tip of `main` after the purge.
    pub(crate) new: CommitId,
    /// The hash of the held purge statement that the entry names as its evidence.
    pub(crate) statement: StatementHash,
}

/// The purges of the record, in its order.
pub(crate) fn cuts(held: &[HeldStatement], entries: &[RecordEntry]) -> Vec<Cut> {
    let main = branch_reference(&BranchName::try_new(TARGET).expect("`main` is a branch name"));
    let purges: HashSet<StatementHash> = held
        .iter()
        .filter(|held| matches!(held.statement().body(), Body::Purge(_)))
        .map(HeldStatement::hash)
        .collect();
    entries
        .iter()
        .filter_map(|entry| {
            let moved = entry
                .update()
                .payload()
                .moves()
                .iter()
                .find(|moved| moved.name() == &main)?;
            let evidence = moved.evidence()?;
            if !purges.contains(&evidence) {
                return None;
            }
            Some(Cut {
                entry: entry.number(),
                old: moved.old_commit()?,
                new: moved.new_commit()?,
                statement: evidence,
            })
        })
        .collect()
}

/// The commits that `tip` reaches, `tip` included, as far as the store holds them: none if it
/// does not hold `tip`, which a purge and the removal of unreachable objects leave so. A missing
/// parent of a commit that is there fails the walk; whether that is damage is for the caller to
/// say ([`Gap`]), and [`reached_until_gap`] walks on.
pub(super) fn reached_from(
    store: &dyn ObjectStore,
    tip: CommitId,
) -> Result<HashSet<CommitId>, HistoryError> {
    reached_from_all(store, [tip])
}

/// The commits that any of `tips` reaches, as [`reached_from`] gives them for one tip, in one
/// walk.
pub(crate) fn reached_from_all(
    store: &dyn ObjectStore,
    tips: impl IntoIterator<Item = CommitId>,
) -> Result<HashSet<CommitId>, HistoryError> {
    let mut reached = HashSet::new();
    let mut stack: Vec<(CommitId, Option<CommitId>)> =
        tips.into_iter().map(|tip| (tip, None)).collect();
    while let Some((id, child)) = stack.pop() {
        if reached.contains(&id) {
            continue;
        }
        match history::read_commit(store, id, child) {
            Ok(commit) => {
                reached.insert(id);
                stack.extend(commit.parents().iter().map(|&parent| (parent, Some(id))));
            }
            Err(HistoryError::Missing { child: None, .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(reached)
}

/// What a walk of tips reaches in a store that may lack a parent of a commit that it holds, as
/// that of a clone can after a crash while a batch of objects is put in place ([`Gap`],
/// STEMMA-413).
#[derive(Debug, Default)]
pub(crate) struct Reach {
    /// The commits that the tips reach, as [`reached_from_all`] gives them, where the walk ends
    /// at a missing parent instead of failing.
    pub(crate) reached: HashSet<CommitId>,
    /// The missing parents of commits in `reached`, each with the commit that names it.
    pub(crate) gaps: HashMap<CommitId, CommitId>,
}

impl Reach {
    /// The error of the walk at the missing parent with the smallest ID, as [`reached_from_all`]
    /// gives it, or `None` if no parent is missing. The smallest makes the report the same on
    /// every run.
    fn first_missing(&self) -> Option<HistoryError> {
        self.gaps
            .iter()
            .min_by_key(|(id, _)| **id)
            .map(|(&id, &child)| HistoryError::Missing {
                id,
                child: Some(child),
            })
    }
}

/// [`reached_from_all`], where a missing parent of a held commit ends the walk on its path and is
/// kept in [`Reach::gaps`] instead of failing it. A failure of the store still fails the walk.
///
/// # Errors
///
/// The error of the history if the store fails or a commit cannot be read.
pub(crate) fn reached_until_gap(
    store: &dyn ObjectStore,
    tips: impl IntoIterator<Item = CommitId>,
) -> Result<Reach, HistoryError> {
    let mut reach = Reach::default();
    let mut stack: Vec<(CommitId, Option<CommitId>)> =
        tips.into_iter().map(|tip| (tip, None)).collect();
    while let Some((id, child)) = stack.pop() {
        if reach.reached.contains(&id) {
            continue;
        }
        match history::read_commit(store, id, child) {
            Ok(commit) => {
                reach.reached.insert(id);
                stack.extend(commit.parents().iter().map(|&parent| (parent, Some(id))));
            }
            Err(HistoryError::Missing { child: None, .. }) => {}
            Err(HistoryError::Missing {
                child: Some(child), ..
            }) => {
                reach.gaps.insert(id, child);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(reach)
}

/// [`reached_until_gap`] for the tips of a purge and `others`, the remote references `main` of
/// a clone, where only a missing parent that the tips of the purge reach and `others` do not is a
/// gap. One that `others` reach lies below history that the hub still serves, so it is damage, as
/// in [`reached_from_all`] and the fetch.
///
/// # Errors
///
/// The error of the history if the store fails, a commit cannot be read, or a parent is missing
/// below `others`.
pub(crate) fn reached_until_gap_below(
    store: &dyn ObjectStore,
    purge: impl IntoIterator<Item = CommitId>,
    others: impl IntoIterator<Item = CommitId>,
) -> Result<Reach, HistoryError> {
    let others = reached_until_gap(store, others)?;
    if let Some(error) = others.first_missing() {
        return Err(error);
    }
    let mut reach = reached_until_gap(store, purge)?;
    reach.reached.extend(others.reached);
    Ok(reach)
}

/// The held statements that no longer count because a purge removed a commit that they name
/// (ADR-014, ADR-025): a statement that lies before the entry of a purge and names a commit that
/// reaches a commit which the new tip does not reach and the old tip reaches (decision 6A of
/// STEMMA-378, built in STEMMA-384), such as the head of a branch that forked from the removed
/// history. A statement that the hub accepted after the purge was judged by the new history and
/// keeps counting.
///
/// The removal of unreachable objects takes the old history from the store, and the old tip
/// with it. `live` is what the branches and the tags reach in a store that holds all of it, the
/// store of a hub ([`Repository::live`]), or what the listed references of a fetch reach: a
/// commit that the store no longer holds and that no reference reaches counts as removed as
/// well, as nothing names it. Without `live`, a store that may lack commits, such as that of a
/// clone, counts an absent commit as kept, because absence proves nothing there.
///
/// The history of the present tip of `main`, the last value of `main` in the record, is kept for
/// every cut: no purge removed a commit that it reaches, as a rewritten commit has a new ID. It
/// stands in for the new tip of an earlier purge that a later one removed, which the store may no
/// longer hold (STEMMA-386).
///
/// A hub fixes the verdict of a purge in a file (STEMMA-399, [`Repository::voided`]): the
/// removal of unreachable objects can keep part of the old history below a young commit and
/// take the old tip, and the walk would then no longer find the removed commits.
///
/// `gap` says what a missing parent below the old or the new tip of a purge means: damage of the
/// history on a hub, a cut that the walk cannot judge in a clone ([`Gap`]).
///
/// # Errors
///
/// The error of the history if the store fails, a parent of a commit is missing (below a tip of a
/// purge only with [`Gap::Damage`]), or a commit that a statement names is absent while a tip
/// reaches it, which is damage.
pub(super) fn voided_by_purges(
    held: &[HeldStatement],
    entries: &[RecordEntry],
    store: &dyn ObjectStore,
    live: Option<&Live<'_>>,
    gap: Gap,
) -> Result<HashSet<StatementHash>, HistoryError> {
    judged_by_purges(held, entries, store, live, gap).map(|voided| voided.statements)
}

/// What [`voided_by_purges`] found: the void statements, and the purges whose walk could not
/// judge them ([`Gap::Unjudged`], STEMMA-466).
#[derive(Default)]
pub(super) struct Voided {
    /// The held statements that no longer count.
    pub(super) statements: HashSet<StatementHash>,
    /// The purges, in the order of the record, below whose old or new tip the store lacks a
    /// parent, so that every statement before them that names a commit outside the kept history
    /// is void. Only [`Gap::Unjudged`] gives any.
    pub(super) unjudged: Vec<Cut>,
}

/// [`voided_by_purges`] with the purges that the walk could not judge.
///
/// # Errors
///
/// The errors of [`voided_by_purges`].
fn judged_by_purges(
    held: &[HeldStatement],
    entries: &[RecordEntry],
    store: &dyn ObjectStore,
    live: Option<&Live<'_>>,
    gap: Gap,
) -> Result<Voided, HistoryError> {
    let mut voided = Voided::default();
    let cuts = cuts(held, entries);
    if cuts.is_empty() {
        return Ok(voided);
    }
    let present = present_of(entries, store)?;
    for cut in cuts {
        let verdict = judge_cut(held, &cut, store, live, &present, &voided.statements, gap)?;
        voided.statements.extend(verdict.void);
        if verdict.unjudged {
            voided.unjudged.push(cut);
        }
    }
    Ok(voided)
}

/// What the present tip of `main`, the last value of `main` in `entries`, reaches.
pub(super) fn present_of(
    entries: &[RecordEntry],
    store: &dyn ObjectStore,
) -> Result<HashSet<CommitId>, HistoryError> {
    let main = branch_reference(&BranchName::try_new(TARGET).expect("`main` is a branch name"));
    let present = entries
        .iter()
        .rev()
        .find_map(|entry| {
            let moved = entry
                .update()
                .payload()
                .moves()
                .iter()
                .find(|moved| moved.name() == &main)?;
            Some(moved.new_commit())
        })
        .flatten();
    match present {
        Some(tip) => reached_from(store, tip),
        None => Ok(HashSet::new()),
    }
}

/// What a walk of the old and the new tip of a purge makes of a missing parent of a commit that
/// the store holds (STEMMA-413).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gap {
    /// Damage of the history, an error: the store of a hub holds the whole history of its
    /// references, and the verdict of a purge rests on it.
    Damage,
    /// A cut that the walk cannot judge, as in the store of a clone: a crash while a batch of
    /// objects is put in place, or a hub that sent a child before its parent, can leave a tip
    /// without its parents, and the hub no longer serves the removed history. That holds only
    /// where `live` is known, as the fetch walks the listed references first and fails where one
    /// reaches the missing parent; without it the missing parent is an error, as with
    /// [`Gap::Damage`]. Every statement
    /// before the cut that names a commit which the new tip and the present tip of `main` do not
    /// reach is void then, as a failure must not let a statement count; the fetch goes on. The
    /// walks end at the missing parent ([`reached_until_gap`]), so the kept history is what the
    /// new tip reaches above it. What the listed references of the hub reach is not kept: a
    /// branch can still reach the removed history, and the hub voids a statement about it
    /// (ADR-025).
    Unjudged,
}

/// The held statements that one purge voids, by the rule of [`voided_by_purges`], without those
/// in `void`, which an earlier purge voided. `present` is what the present tip of `main` reaches.
/// `gap` is that of [`voided_by_purges`].
///
/// # Errors
///
/// The errors of [`voided_by_purges`].
pub(super) fn voided_by_cut(
    held: &[HeldStatement],
    cut: &Cut,
    store: &dyn ObjectStore,
    live: Option<&Live<'_>>,
    present: &HashSet<CommitId>,
    void: &HashSet<StatementHash>,
    gap: Gap,
) -> Result<HashSet<StatementHash>, HistoryError> {
    judge_cut(held, cut, store, live, present, void, gap).map(|verdict| verdict.void)
}

/// What [`judge_cut`] found for one purge.
struct CutVerdict {
    /// The held statements that the purge voids.
    void: HashSet<StatementHash>,
    /// Whether the walk could not judge the purge ([`Gap::Unjudged`]).
    unjudged: bool,
}

impl CutVerdict {
    /// The verdict of a walk that judged the purge.
    fn judged(void: HashSet<StatementHash>) -> Self {
        Self {
            void,
            unjudged: false,
        }
    }
}

/// [`voided_by_cut`], which also says whether the walk could not judge the purge. A purge before
/// which no held statement names a commit is not walked, so it voids nothing and counts as
/// judged: the gap below its tips takes nothing from the verdict.
///
/// # Errors
///
/// The errors of [`voided_by_purges`].
fn judge_cut(
    held: &[HeldStatement],
    cut: &Cut,
    store: &dyn ObjectStore,
    live: Option<&Live<'_>>,
    present: &HashSet<CommitId>,
    void: &HashSet<StatementHash>,
    gap: Gap,
) -> Result<CutVerdict, HistoryError> {
    if statements_before(held, cut.entry, void).is_empty() {
        return Ok(CutVerdict::judged(HashSet::new()));
    }
    if gap == Gap::Damage {
        let mut kept = reached_from(store, cut.new)?;
        kept.extend(present.iter().copied());
        let old = reached_from(store, cut.old)?;
        return voided_within(held, cut.entry, store, live, &kept, &old, void)
            .map(CutVerdict::judged);
    }
    let new = reached_until_gap(store, [cut.new])?;
    let old = reached_until_gap(store, [cut.old])?;
    if new.gaps.is_empty() && old.gaps.is_empty() {
        let mut kept = new.reached;
        kept.extend(present.iter().copied());
        return voided_within(held, cut.entry, store, live, &kept, &old.reached, void)
            .map(CutVerdict::judged);
    }
    // A cut is unjudged only where no listed reference reaches the missing parent: the hub still
    // holds such history, so its absence is damage. The fetch has walked the listed references
    // before (STEMMA-386), so a list rules that out; without one, nothing does.
    if live.is_none() {
        let error = new.first_missing().or_else(|| old.first_missing());
        return Err(error.expect("a parent is missing"));
    }
    let mut kept = new.reached;
    kept.extend(present.iter().copied());
    // The new tip is kept by definition, even where the store does not hold it.
    kept.insert(cut.new);
    Ok(CutVerdict {
        void: outside_kept(held, cut.entry, &kept, void),
        unjudged: true,
    })
}

/// The held statements before the record entry `entry`, without those in `void`, that name a
/// commit outside `kept`: what a cut voids that the walk could not judge ([`Gap::Unjudged`]).
fn outside_kept(
    held: &[HeldStatement],
    entry: u64,
    kept: &HashSet<CommitId>,
    void: &HashSet<StatementHash>,
) -> HashSet<StatementHash> {
    statements_before(held, entry, void)
        .into_iter()
        .filter(|one| names_outside(one.statement(), kept))
        .map(HeldStatement::hash)
        .collect()
}

/// Whether `statement` names a commit outside `kept`, the rule for a cut that the walk could not
/// judge ([`Gap::Unjudged`]); the fold of a clone applies it as well.
pub(crate) fn names_outside(statement: &Statement, kept: &HashSet<CommitId>) -> bool {
    statement
        .body()
        .commits()
        .iter()
        .any(|commit| !kept.contains(commit))
}

/// The held statements that lie before the record entry `entry`, name a commit, and are not in
/// `void`.
fn statements_before<'h>(
    held: &'h [HeldStatement],
    entry: u64,
    void: &HashSet<StatementHash>,
) -> Vec<&'h HeldStatement> {
    held.iter()
        .filter(|one| one.lies_before(entry) && !void.contains(&one.hash()))
        .filter(|one| !one.statement().body().commits().is_empty())
        .collect()
}

/// [`voided_by_cut`] for the purge of the record entry `entry`, with what its new tip and the
/// present tip of `main` reach (`kept`) and the commits that its old tip reaches (`old`), where a
/// commit in both counts as kept: the accepting operation of the purge has them already
/// ([`Repository::fix_purge`]).
///
/// # Errors
///
/// The errors of [`voided_by_purges`].
pub(super) fn voided_within(
    held: &[HeldStatement],
    entry: u64,
    store: &dyn ObjectStore,
    live: Option<&Live<'_>>,
    kept: &HashSet<CommitId>,
    old: &HashSet<CommitId>,
    void: &HashSet<StatementHash>,
) -> Result<HashSet<StatementHash>, HistoryError> {
    let mut found = HashSet::new();
    // The verdict for every commit that was asked, so a commit is judged once per cut.
    let mut removed_by_cut: HashMap<CommitId, bool> = HashMap::new();
    for one in statements_before(held, entry, void) {
        for commit in one.statement().body().commits() {
            if kept.contains(&commit) {
                continue;
            }
            let gone = if let Some(known) = removed_by_cut.get(&commit) {
                *known
            } else {
                let verdict = reaches_removed(store, commit, kept, old, live)?;
                removed_by_cut.insert(commit, verdict);
                verdict
            };
            if gone {
                found.insert(one.hash());
                break;
            }
        }
    }
    Ok(found)
}

/// Whether `commit` reaches a commit that one purge removed: one that the old tip reaches
/// (`old`) and the new tip does not (`kept`). A commit that the store does not hold was removed
/// as well where `live` is known and does not hold it, and where `live` holds it the history is
/// damaged. Without `live`, as in the store of a clone, an absent commit counts as kept.
fn reaches_removed(
    store: &dyn ObjectStore,
    commit: CommitId,
    kept: &HashSet<CommitId>,
    old: &HashSet<CommitId>,
    live: Option<&Live<'_>>,
) -> Result<bool, HistoryError> {
    reaches_past(store, commit, kept, old, |id, error| match live {
        // The store of a clone may lack any commit, so absence proves nothing there.
        None => Ok(false),
        Some(live) => match live.reaches(id) {
            Some(false) => Ok(true),
            // A reference that reaches an absent commit has a damaged history. A walk of the
            // references that failed ends the walk as well; [`Live::check`] gives its error.
            Some(true) | None => Err(error),
        },
    })
}

/// Whether the history of `tip` reaches a commit in `hit`. The walk stops at a commit in
/// `kept`: its history is kept, so a commit in both counts as kept. `absent` judges a commit
/// that the store does not hold, with the error of the read: `Ok(true)` counts it as a hit,
/// `Ok(false)` ends the walk on that path, and an error ends the whole walk.
///
/// # Errors
///
/// The error of `absent`, or of the history if the store fails.
pub(crate) fn reaches_past(
    store: &dyn ObjectStore,
    tip: CommitId,
    kept: &HashSet<CommitId>,
    hit: &HashSet<CommitId>,
    mut absent: impl FnMut(CommitId, HistoryError) -> Result<bool, HistoryError>,
) -> Result<bool, HistoryError> {
    let mut seen = HashSet::new();
    let mut stack = vec![(tip, None)];
    while let Some((id, child)) = stack.pop() {
        if kept.contains(&id) || !seen.insert(id) {
            continue;
        }
        if hit.contains(&id) {
            return Ok(true);
        }
        match history::read_commit(store, id, child) {
            Ok(read) => stack.extend(read.parents().iter().map(|&parent| (parent, Some(id)))),
            Err(error @ HistoryError::Missing { .. }) => {
                if absent(id, error)? {
                    return Ok(true);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// [`voided_by_purges`] for the store of a clone, without what the references of the hub reach,
/// so an absent commit counts as kept. A failure of the store, or a missing parent below a tip
/// of a purge, which only the list of a fetch can judge ([`Gap::Unjudged`]), must not let a
/// statement count, so every statement that lies before a purge and names a commit is void then:
/// [`statements_of_open_pulls`] has no way to report the error. The fetch reports it instead
/// ([`selection_of_fetch`], STEMMA-405).
fn voided_or_all(
    held: &[HeldStatement],
    entries: &[RecordEntry],
    store: &dyn ObjectStore,
) -> HashSet<StatementHash> {
    voided_by_purges(held, entries, store, None, Gap::Unjudged).unwrap_or_else(|_| {
        let cuts = cuts(held, entries);
        held.iter()
            .filter(|one| !one.statement().body().commits().is_empty())
            .filter(|one| cuts.iter().any(|cut| one.lies_before(cut.entry)))
            .map(HeldStatement::hash)
            .collect()
    })
}

/// Where the fold takes the actors of the identities in the lines of the hub from.
pub(super) struct Actors<'a> {
    /// The register at the tip of `main`.
    pub(super) register: &'a Register,
    /// The store, which holds the register commits that the lines name, as far as they are
    /// not gone.
    pub(super) store: &'a dyn ObjectStore,
    /// The first register commit that a line names and that could not be read, or that holds
    /// no register, while an identity was asked for that the register at the tip does not hold.
    /// The actor of such an identity has no sponsor of its time, so the gate on a hub fails
    /// instead of judging with it.
    pub(super) unreadable: RefCell<Option<ModeError>>,
    /// What the references of a hub reach after a purge ([`Repository::live`]). A register
    /// commit that a purge removed is no damage: the actor of its identity is then the identity
    /// alone.
    pub(super) live: Option<&'a Live<'a>>,
}

impl<'a> Actors<'a> {
    /// The actors of the lines of a hub whose register at the tip of `main` is `register`.
    pub(super) fn new(register: &'a Register, store: &'a dyn ObjectStore) -> Self {
        Self {
            register,
            store,
            unreadable: RefCell::default(),
            live: None,
        }
    }

    /// The actors with what the references reach after a purge.
    pub(super) fn with_live(mut self, live: Option<&'a Live<'a>>) -> Self {
        self.live = live;
        self
    }

    /// The actor of `identity`, from the lines of a held statement or an entry that name the
    /// register commit `at`. The lines name an identity of the register of their time, so the
    /// step is never dropped: that would change the state of a pull request. The actor is the
    /// one that the register at the tip of `main` names, else the one of the register at `at`,
    /// whose sponsor of an agent is the one of its time. Where neither holds the identity, it is
    /// the identity alone, an agent with its own ID in the place of the sponsor: the rules of
    /// the fold and of the writers compare identities, but the independence of a check
    /// ([`crate::check::is_independent`]) reads the sponsor. A register at `at` that cannot be
    /// read is kept in [`Actors::unreadable`], which the gate on a hub asks, except a register
    /// commit that a purge removed ([`gone`]): that is no damage, and the actor is the identity
    /// alone.
    pub(super) fn of(&self, identity: &Identity, at: CommitId) -> Actor {
        self.register
            .actor_of(identity)
            .or_else(|| match Register::at_commit(self.store, &at) {
                Ok(Some(register)) => register.actor_of(identity),
                Ok(None) => self.unread(ModeError::RegisterMissing),
                Err(ModeError::Missing) if gone(self.store, self.live, at) => None,
                Err(error) => self.unread(error),
            })
            .unwrap_or_else(|| actor_of_identity(None, identity))
    }

    /// Keeps the first register that could not be read; the actor is then not found there.
    fn unread(&self, error: ModeError) -> Option<Actor> {
        self.unreadable.borrow_mut().get_or_insert(error);
        None
    }
}

/// What the held statements of a hub and its record add up to (see [`placed_in_order`]),
/// without the statements in `void`.
fn evidence_of(
    held: &[HeldStatement],
    entries: &[RecordEntry],
    actors: &Actors<'_>,
    void: &HashSet<StatementHash>,
) -> Evidence {
    let (placed, merges, _) = placed_in_order(held, entries, actors, void);
    evidence::fold(&placed, &merges)
}

/// The held statements that a fetch brings into the set of the clone (ADR-025), in the order
/// of their numbers: those of the open pull requests (the openings, the approvals that name
/// them, and the checks of their heads) and every closing. A closing ends a pull request that
/// a clone may hold from an earlier fetch, and the set of a clone only grows, so without it the
/// clone would keep the pull request open. Every visibility statement comes along as well
/// (ADR-030, decision 22): it is how a clone learns the visibility that the owners set. The rest
/// is history that the clone does not need for a verdict. A statement that lies before the entry
/// of a purge and names a commit that the purge removed is not selected; where the store of the
/// clone fails, none that lies before a purge and names a commit is, as this selection has no way
/// to report the error. The fetch of a clone fails instead (STEMMA-405). A missing parent below a
/// tip of a purge is such a failure here, as only the list of a fetch can judge it (STEMMA-413):
/// this selection is then stricter than the fetch and the fold of a clone, which keep a
/// statement about the kept history.
///
/// `held` and `record` are what the hub answered to the two reading requests from number 1 on,
/// `register` is the one at the tip of `main`, and `store` the store of the clone; both name
/// the actors of the identities. A commit that `store` lacks counts as kept here; the fetch of a
/// clone judges it by what the listed references reach.
pub fn statements_of_open_pulls(
    held: &[HeldStatement],
    record: &[RecordEntry],
    register: &Register,
    store: &dyn ObjectStore,
) -> Vec<HeldStatement> {
    let void = voided_or_all(held, record, store);
    select(held, record, register, store, &void).statements
}

/// What a fetch takes from the hub (STEMMA-400): the held statements that it brings into the set
/// of the clone ([`statements_of_open_pulls`]) and the merges of the record, in its order
/// (ADR-025, STEMMA-325). A merge is an entry that moved `main` with the opening of a pull
/// request as its evidence, which the fold of the hub counts; a fetch names those that end a pull
/// request which the clone holds open. Both come from one judgement of the void statements, so
/// an opening that a purge voided is neither selected nor names a merge.
pub(crate) struct Selection {
    /// The selected held statements, in the order of their numbers.
    pub(crate) statements: Vec<HeldStatement>,
    /// The merges of the record, in its order.
    pub(crate) merges: Vec<Merge>,
    /// The purges of the record, in its order, that the walk could not judge because the store
    /// of the clone lacks a parent below their old or new tip ([`Gap::Unjudged`], STEMMA-466):
    /// the selection voided every statement before them that names a commit outside the kept
    /// history, which can be more than the hub voids.
    pub(crate) unjudged: Vec<Cut>,
}

/// The [`Selection`] of a fetch, with `live`, what the references of the hub reach, which a fetch
/// knows from its list once every listed commit is complete in the store of the clone
/// (STEMMA-386, decided by the author on 2026-12-12). A commit that the store lacks and that no
/// listed reference reaches then counts as removed, as on a hub after the removal of
/// unreachable objects; so a clone that purged itself, or never held the old tip, does not get
/// the void statements back. The arguments are otherwise those of [`statements_of_open_pulls`].
///
/// # Errors
///
/// The error of [`voided_by_purges`]: the store fails, a parent of a commit that the present tip
/// of `main` reaches is missing, or a commit that a listed reference reaches is absent. Unlike
/// [`statements_of_open_pulls`], which voids every statement before a purge then, the fetch
/// reports it, and nothing moves (STEMMA-405). A missing parent below the old or the new tip of
/// a purge is no error: the fetch voids every statement before that purge that names a commit
/// outside the kept history ([`Gap::Unjudged`], STEMMA-413).
pub(crate) fn selection_of_fetch(
    held: &[HeldStatement],
    record: &[RecordEntry],
    register: &Register,
    store: &dyn ObjectStore,
    live: Option<&HashSet<CommitId>>,
) -> Result<Selection, HistoryError> {
    // The void statements are judged once, for the statements and the merges alike.
    let live = live.map(Live::Known);
    let voided = judged_by_purges(held, record, store, live.as_ref(), Gap::Unjudged)?;
    let mut selection = select(held, record, register, store, &voided.statements);
    selection.unjudged = voided.unjudged;
    Ok(selection)
}

/// The [`Selection`] of the held statements without those in `void`.
fn select(
    held: &[HeldStatement],
    record: &[RecordEntry],
    register: &Register,
    store: &dyn ObjectStore,
    void: &HashSet<StatementHash>,
) -> Selection {
    let (placed, merges, _) = placed_in_order(held, record, &Actors::new(register, store), void);
    let evidence = evidence::fold(&placed, &merges);
    let open: Vec<_> = evidence
        .pulls
        .iter()
        .filter(|pull| pull.is_open())
        .collect();
    let statements = held
        .iter()
        .filter(|held| !void.contains(&held.hash()))
        .filter(|held| match held.statement().body() {
            Body::Opening(_) => open.iter().any(|pull| pull.id() == held.hash()),
            Body::Approval(approval) => open.iter().any(|pull| pull.id() == approval.pull()),
            Body::Closing(_) => true,
            Body::Check(checked) => open.iter().any(|pull| *pull.head() == checked.commit()),
            Body::Visibility(_) => true,
            Body::Override(_) | Body::Purge(_) => false,
        })
        .cloned()
        .collect();
    Selection {
        statements,
        merges,
        unjudged: Vec::new(),
    }
}

/// The operation that the authorizer is asked for a statement, and its target. `None` for a kind
/// that asks no authorizer: an owner override, which the hub refuses, and a visibility
/// statement, whose rule is the human owner alone.
fn operation_of(statement: &Statement) -> Option<(&'static str, String)> {
    match statement.body() {
        Body::Opening(opening) => Some((PR_OPEN, opening.branch().as_str().to_owned())),
        Body::Approval(approval) => Some((PR_APPROVE, format!("pull {}", approval.pull()))),
        Body::Closing(closing) => Some((PR_CLOSE, format!("pull {}", closing.pull()))),
        Body::Check(checked) => Some((CHECK, checked.commit().to_string())),
        Body::Override(_) => None,
        // The purge of `main` on a hub (STEMMA-310).
        Body::Purge(_) => Some((PURGE, TARGET.to_owned())),
        // The visibility of a repository (STEMMA-364).
        Body::Visibility(_) => None,
    }
}

/// The hash of the last visibility statement among `held`, or `None` if there is none.
pub fn last_visibility(held: &[HeldStatement]) -> Option<StatementHash> {
    held.iter()
        .rev()
        .find(|held| matches!(held.statement().body(), Body::Visibility(_)))
        .map(HeldStatement::hash)
}

/// Everything that the rules of a statement read, under the lock.
struct State<'a> {
    record: &'a Record,
    tip: CommitId,
    register: &'a Register,
    verified: &'a Verified,
    identity: Identity,
    evidence: Evidence,
    now: i64,
    held: &'a [HeldStatement],
    visibility: Option<CurrentVisibility>,
}

impl Repository {
    /// Accepts a signed statement on a bare repository (ADR-025): checks it by the rules of the
    /// local writer of phase 4 against the register at the tip of `main`, keeps it with the
    /// lines of the hub signed by the signer of the hub, and returns it as the hub holds it.
    ///
    /// The lines of the hub are its running number in the repository, the time of the hub, the
    /// tip of `main` whose register was used, the number of the last record entry, and the
    /// identity that the register names for the key. The record number places the statement in
    /// the one order of the hub: it lies before every record entry with a larger number
    /// ([`HeldStatement::lies_before`]), so before a retirement or a revocation that such an
    /// entry brought to `main`.
    ///
    /// The call takes the lock of the references, as [`accept_ref_update`](Self::accept_ref_update)
    /// does, so statements and ref updates have one order. Before the lock only the form is
    /// judged: the repository that the statement names, its signature, its kind, and a change
    /// to public of a namespace repository. Under the lock it reads the record, completes a ref
    /// update that stopped after its entry, checks that the references agree with the record,
    /// reads the held statements, and then checks:
    ///
    /// - the signature and an active key of the register at the tip of `main`, and the
    ///   authorizer for `pr-open`, `pr-approve`, `pr-close`, `check`, or `purge`;
    /// - **an opening**: the opener is none of the reviewers, the branch is at the head of the
    ///   opening on the hub, the opener is the write owner of the branch where a lease applies
    ///   (the actor of the last record entry of the branch, before the end of the lease that
    ///   the policy at the tip of `main` names), the branch has no open pull request, every
    ///   reviewer is in the register, and the repaired commit is reached by a reference;
    /// - **an approval**: the pull request is known and open, its branch is at the approved
    ///   head on the hub, and the approver is neither the opener nor a writer of a commit that
    ///   the pull request brings (its author, or the actor of the record entry that first
    ///   brought it under a reference);
    /// - **a check result**: the commit and the base are reached by a branch or a tag;
    /// - **a closing**: the pull request is known and open, and the closer is the opener or an
    ///   owner;
    /// - **a purge** (STEMMA-310): the signer is a human owner, and `main` is at the old tip. The
    ///   authorizer is asked for `purge`. The ref update that names the purge asks the rest.
    /// - **a visibility statement** (STEMMA-364): the context names the visibility
    ///   ([`AcceptContext::with_visibility`]), else the kind is refused; a change to public of a
    ///   namespace repository ([`AcceptContext::with_namespace_repository`]) is refused before the
    ///   lock, with the form, whoever signs it ([`StatementRefusal::NamespaceRepository`],
    ///   STEMMA-414), and a change to private of it is judged as any other; the signer is a human
    ///   owner ([`StatementRefusal::NotOwner`]); `previous` names the last visibility statement
    ///   that the hub holds ([`StatementRefusal::Previous`]); the visibility is not the own one
    ///   already ([`StatementRefusal::Unchanged`]); and a change to public is refused while the
    ///   namespace has "private only" ([`StatementRefusal::PrivateOnly`]). No authorizer is
    ///   asked. A freeze is data of the hub, which refuses a statement to a frozen repository
    ///   before it calls this method.
    ///
    /// A statement that lies before the entry of a purge and names a commit that the purge
    /// removed no longer counts.
    ///
    /// A check that would not count for a change is still accepted: the verdict at the merge
    /// counts everything again. An owner override is refused as a kind that this version does
    /// not accept.
    ///
    /// A statement that the hub holds already is answered with the lines that it holds it with,
    /// and nothing is written, so a sender whose answer was lost can submit again. There are two
    /// exceptions. An opening whose pull request ended is final, and the same opening submitted
    /// again is refused as [`StatementRefusal::NotOpen`], as the local writer refuses it. A change
    /// to public of a namespace repository is refused before the lock
    /// ([`StatementRefusal::NamespaceRepository`]), also when a hub of before held it.
    ///
    /// # Errors
    ///
    /// [`StatementError::Refused`] with the typed reason, which is answered to the sender
    /// ([`StatementError::answer`]). Every other error is a failure of the hub:
    /// [`StatementError::NotBare`] for a repository with a working copy,
    /// [`StatementError::Hub`] for a failure that the accepting operation of a ref update
    /// shares (the lock, the record, the references, the register, the policy),
    /// [`StatementError::StatementsIo`], [`StatementError::Statements`], and
    /// [`StatementError::Order`] for held statements that cannot be read or written or are
    /// damaged, [`StatementError::Time`] for a clock that stepped back,
    /// [`StatementError::History`] if the store fails, and [`StatementError::Seal`] if the
    /// signer fails.
    pub fn accept_statement(
        &self,
        statement: &Statement,
        context: AcceptContext<'_>,
        statements: &mut dyn StatementDestination,
    ) -> Result<HeldStatement, StatementError> {
        self.accept_statement_with(statement, context, statements, &AllowAll)
    }

    /// [`accept_statement`](Self::accept_statement) with one more authorizer, which is asked
    /// beside the one of the register and can only refuse more. The tests pass one that denies.
    pub(crate) fn accept_statement_with(
        &self,
        statement: &Statement,
        context: AcceptContext<'_>,
        statements: &mut dyn StatementDestination,
        also: &dyn Authorizer,
    ) -> Result<HeldStatement, StatementError> {
        if !self.is_bare() {
            return Err(StatementError::NotBare {
                path: self.path().to_path_buf(),
            });
        }
        if statement.body().repository() != Some(context.repository) {
            return Err(StatementRefusal::Repository {
                id: context.repository,
            }
            .into());
        }
        if !statement.is_signed() {
            return Err(StatementRefusal::Unsigned.into());
        }
        let operation = match statement.body() {
            // A namespace repository is never public (ADR-027, STEMMA-414): refused whoever
            // signs, so before the register is read.
            Body::Visibility(change)
                if context.visibility.is_some()
                    && context.namespace_repository
                    && change.visibility() == Visibility::Public =>
            {
                return Err(StatementRefusal::NamespaceRepository.into());
            }
            Body::Visibility(_) if context.visibility.is_some() => None,
            _ => Some(operation_of(statement).ok_or(StatementRefusal::Kind(statement.kind()))?),
        };
        // Nothing but the form was judged so far. The lock is held from here on and opens no
        // write: a statement moves no reference, unless an earlier update is completed. The one
        // file that it may write is the verdict of a purge from before the files of the purges,
        // which the hub fixes under this lock while the old tip is there ([`Repository::voided`]):
        // no reference and no data of its own, but what the store and the record give.
        let mut lock = Lock::new(self.refs_store().lock_held().map_err(AcceptError::from)?);
        let record = Record::read(context.record, context.repository)?;
        if let Some(last) = record.last() {
            self.complete(&mut lock, last)?;
        }
        self.require_agreement(&record)?;
        let held = read_destination(statements, record.chain.last_number())?;
        let tip = self.main_tip()?.ok_or(StatementRefusal::NoMain)?;
        // A hub holds enforcing repositories only, so a `main` without a register is no state
        // that an accepted update left.
        let unreadable = |error: ModeError| AcceptError::Register(Box::new(error));
        let register = Register::at_commit(self.objects(), &tip)
            .map_err(unreadable)?
            .ok_or_else(|| unreadable(ModeError::RegisterMissing))?;
        let live = self.live(&held, &record.entries)?;
        let actors = Actors::new(&register, self.objects()).with_live(live.as_ref());
        let void = self.voided(&held, &record.entries, live.as_ref())?;
        let evidence = evidence_of(&held, &record.entries, &actors, &void);
        // An actor whose register commit is absent was judged with the references; a walk of
        // them that failed is the error of the hub.
        live.as_ref().map_or(Ok(()), Live::check)?;
        let hash = statement.hash();
        if let Some(same) = held.iter().find(|held| held.hash() == hash) {
            // An opening whose pull request ended is final: the same opening submitted again
            // is refused as the local writer refuses it, so the sender does not take a pull
            // request for open that is not.
            let ended = matches!(statement.body(), Body::Opening(_))
                && evidence
                    .pulls
                    .iter()
                    .any(|pull| pull.id() == hash && !pull.is_open());
            if ended {
                return Err(StatementRefusal::NotOpen.into());
            }
            return Ok(same.clone());
        }
        let verified = register
            .verify_statement_key(statement)
            .ok_or(StatementRefusal::Key { register: tip })?;
        let actor = verified.actor();
        if let Some((operation, target)) = operation {
            let operation = OperationName::try_new(operation).expect("the operation is a name");
            let mode = Mode::Enforcing(register.clone());
            let authorizer = RegisterAuthorizer::new(&mode, Some(&verified));
            if Allowed::ask(&authorizer, actor, &operation, &target).is_none()
                || Allowed::ask(also, actor, &operation, &target).is_none()
            {
                return Err(StatementRefusal::Denied(operation).into());
            }
        }

        let state = State {
            record: &record,
            tip,
            register: &register,
            verified: &verified,
            identity: Identity::of(actor),
            evidence,
            now: context.time,
            held: &held,
            visibility: context.visibility,
        };
        self.judge(statement, &state)?;

        let last = held
            .last()
            .map(HeldStatement::time)
            .into_iter()
            .chain(record.last().map(RecordEntry::time))
            .max();
        if let Some(last) = last.filter(|last| context.time < *last) {
            return Err(StatementError::Time {
                now: context.time,
                last,
            });
        }
        let lines = HubLines {
            number: held.len() as u64 + 1,
            time: context.time,
            register: tip,
            record: record.chain.last_number(),
            actor: state.identity,
        };
        let held = HeldStatement::seal(statement.clone(), lines, context.signer)
            .map_err(|error| StatementError::Seal(Box::new(error)))?;
        statements
            .append(&held.encode())
            .map_err(|source| StatementError::StatementsIo {
                step: RecordStep::Append,
                source,
            })?;
        Ok(held)
    }

    /// The rules of the kind of the statement (see [`accept_statement`](Self::accept_statement)).
    fn judge(&self, statement: &Statement, state: &State<'_>) -> Result<(), StatementError> {
        let tip_of = |branch: &BranchName| -> Result<Option<CommitId>, StatementError> {
            Ok(self.refs().branch(branch).map_err(AcceptError::from)?)
        };
        let pull_of = |pull: StatementHash| {
            let found = state
                .evidence
                .pulls
                .iter()
                .find(|known| known.id() == pull)
                .ok_or(StatementRefusal::NoPull)?;
            if found.is_open() {
                Ok(found)
            } else {
                Err(StatementRefusal::NotOpen)
            }
        };
        match statement.body() {
            Body::Opening(opening) => {
                if opening.reviewers().contains(&state.identity) {
                    return Err(StatementRefusal::SelfReview.into());
                }
                let tip = tip_of(opening.branch())?;
                if tip != Some(opening.head()) {
                    return Err(StatementRefusal::Head(tip).into());
                }
                if lease::applies(Some(state.register), false) {
                    self.require_write_owner(opening.branch(), state)?;
                }
                if let Some(open) = pull::open_for(&state.evidence.pulls, opening.branch()) {
                    return Err(StatementRefusal::AlreadyOpen(open.id()).into());
                }
                if let Some(unknown) = opening
                    .reviewers()
                    .iter()
                    .find(|reviewer| state.register.entry(reviewer).is_none())
                {
                    return Err(StatementRefusal::UnknownReviewer(unknown.clone()).into());
                }
                self.require_reachable(opening.repairs().into_iter().collect())
            }
            Body::Approval(approval) => {
                let pull = pull_of(approval.pull())?;
                let tip = tip_of(pull.branch())?;
                if tip != Some(approval.head()) {
                    return Err(StatementRefusal::Head(tip).into());
                }
                let opener = Identity::of(pull.opener());
                if opener == state.identity
                    || self
                        .writers(approval.head(), state.tip, state.record)?
                        .contains(&state.identity)
                {
                    return Err(StatementRefusal::SelfApproval.into());
                }
                Ok(())
            }
            Body::Check(_) => self.require_reachable(statement.body().commits()),
            Body::Closing(closing) => {
                let pull = pull_of(closing.pull())?;
                let opener = Identity::of(pull.opener());
                if opener != state.identity && !state.register.is_owner(state.verified.actor()) {
                    return Err(StatementRefusal::NotCloser.into());
                }
                Ok(())
            }
            // Refused before the lock.
            Body::Override(_) => Err(StatementRefusal::Kind(statement.kind()).into()),
            // The purge of `main` on a hub (STEMMA-310): a human owner by the register at the
            // tip, and `main` at the old tip. The ref update that names it asks the rest.
            Body::Purge(purge) => {
                if !state.register.is_owner(state.verified.actor()) {
                    return Err(StatementRefusal::NotOwner.into());
                }
                if purge.old_tip() != state.tip {
                    return Err(StatementRefusal::Head(Some(state.tip)).into());
                }
                Ok(())
            }
            // The visibility of a repository (STEMMA-364): a human owner, after the last
            // visibility statement, with a change that "private only" allows.
            Body::Visibility(change) => {
                let Some(current) = state.visibility else {
                    return Err(StatementRefusal::Kind(statement.kind()).into());
                };
                if !state.register.is_owner(state.verified.actor()) {
                    return Err(StatementRefusal::NotOwner.into());
                }
                let last = last_visibility(state.held);
                if change.previous() != last {
                    return Err(StatementRefusal::Previous(last).into());
                }
                if change.visibility() == current.own {
                    return Err(StatementRefusal::Unchanged.into());
                }
                if change.visibility() == Visibility::Public && current.private_only {
                    return Err(StatementRefusal::PrivateOnly.into());
                }
                Ok(())
            }
        }
    }

    /// The rule of the write ownership for an opening (ADR-025): the opener is the write owner
    /// of the branch ([`Record::write_owner`]: the actor of the last record entry of the branch
    /// that is no entry of a purge which moved it), and the lease that this entry began has not
    /// ended by the time of the hub. A branch that the record left deleted has no write owner.
    fn require_write_owner(
        &self,
        branch: &BranchName,
        state: &State<'_>,
    ) -> Result<(), StatementError> {
        // A purge that moved the branch leaves the write ownership with the entry before it
        // (STEMMA-384).
        let owner = state
            .record
            .write_owner(&branch_reference(branch), |hash| {
                Ok::<_, StatementError>(names_purge(state.held, hash))
            })?
            .filter(|owner| owner.actor == state.identity)
            .ok_or(StatementRefusal::NotWriteOwner)?;
        let policy = match self.policy_at(&state.tip, true) {
            Ok(policy) => policy,
            Err(
                error @ (PolicyError::Missing
                | PolicyError::NotAFile
                | PolicyError::Conflicted
                | PolicyError::Invalid(_)),
            ) => return Err(StatementRefusal::Policy(Reason::from_message(&error)).into()),
            Err(error) => {
                return Err(AcceptError::Policy {
                    damaged: self.policy_is_damaged(&state.tip),
                    source: Box::new(error),
                }
                .into())
            }
        };
        if state.now < lease::expiry(owner.time, policy.lease_minutes()) {
            Ok(())
        } else {
            Err(StatementRefusal::NotWriteOwner.into())
        }
    }

    /// Refuses the first commit of `commits` that no branch and no tag of the repository
    /// reaches (ADR-023): a statement about an object that the hub holds unnamed, or not at
    /// all, would stand for a commit that nobody can fetch.
    fn require_reachable(&self, commits: Vec<CommitId>) -> Result<(), StatementError> {
        if commits.is_empty() {
            return Ok(());
        }
        let refs = self.refs();
        let branches = refs.branches().map_err(AcceptError::from)?;
        let tags = refs.tags().map_err(AcceptError::from)?;
        let mut reached = HashSet::new();
        for (_, tip) in branches.into_iter().chain(tags) {
            if reached.contains(&tip) {
                continue;
            }
            for (id, _) in history::ancestors(self.objects(), tip, Parents::All, None)? {
                reached.insert(id);
            }
        }
        match commits.into_iter().find(|commit| !reached.contains(commit)) {
            Some(commit) => Err(StatementRefusal::Unreachable(commit).into()),
            None => Ok(()),
        }
    }

    /// The writers of the commits that a pull request with the head `head` brings, those that
    /// `head` reaches and `main` does not: the author of such a commit, and the actor of the
    /// record entry that first brought such a commit under a branch or a tag, directly or
    /// through a descendant. It is the rule of the local writer (ADR-004 rule 4), with the
    /// record of the hub in the place of the operation log of a clone.
    pub(super) fn writers(
        &self,
        head: CommitId,
        tip: CommitId,
        record: &Record,
    ) -> Result<Vec<Identity>, StatementError> {
        let store = self.objects();
        let own = history::ancestors(store, head, Parents::All, None)?;
        let known: HashSet<CommitId> = history::ancestors(store, tip, Parents::All, None)?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let mut writers: Vec<Identity> = Vec::new();
        let mut brought = HashSet::new();
        for (id, commit) in &own {
            if known.contains(id) {
                continue;
            }
            brought.insert(*id);
            let author = Identity::of(commit.author());
            if !writers.contains(&author) {
                writers.push(author);
            }
        }
        let mut reached: HashSet<CommitId> = HashSet::new();
        for entry in &record.entries {
            for new in entry
                .update()
                .payload()
                .moves()
                .iter()
                .filter_map(|moved| moved.new_commit())
            {
                // The walk stops at a commit that was reached before, so every commit is read
                // once over the whole record. A commit that the store does not hold any more
                // reaches only itself.
                let mut first = false;
                let mut stack = vec![(new, None)];
                while let Some((id, child)) = stack.pop() {
                    if !reached.insert(id) {
                        continue;
                    }
                    first |= brought.contains(&id);
                    match history::read_commit(store, id, child) {
                        Ok(commit) => {
                            stack.extend(commit.parents().iter().map(|&parent| (parent, Some(id))));
                        }
                        // The record keeps no commit alive (ADR-025), so the commit that an
                        // entry left may be gone; a missing parent of a commit that is there is
                        // damage of the history.
                        Err(HistoryError::Missing { child: None, .. }) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                if first && !writers.contains(entry.actor()) {
                    writers.push(entry.actor().clone());
                }
            }
        }
        Ok(writers)
    }

    /// Puts the statements that a fetch received into the set of the clone (ADR-025), for the
    /// entry `fetch` that names them (ADR-011). `held` is what [`statements_of_open_pulls`]
    /// selected from the answer of the hub; every held statement must be signed by the key of
    /// the hub at its time (ADR-026): the key that the clone pinned, or a former key of the list
    /// for its range, as for a submission. The caller holds the lock of the references, under
    /// which the set is written (ADR-009), and writes the entry after this call; a statement
    /// that no entry names counts for nothing. A file under the name of a statement that holds
    /// something else is replaced. Returns the hashes in the order of `held`.
    ///
    /// # Errors
    ///
    /// [`ReceivedError::OtherKey`] with the number of the first held statement that another key
    /// signed, before anything is written, and [`ReceivedError::Set`] if the set cannot be
    /// written.
    pub(crate) fn keep_received_statements(
        &self,
        _lock: &WriteLock,
        held: &[HeldStatement],
        hub: &HubKeys,
    ) -> Result<Vec<StatementHash>, ReceivedError> {
        if let Some(other) = held.iter().find(|held| !signed_by_hub(held, hub)) {
            return Err(ReceivedError::OtherKey {
                number: other.number(),
            });
        }
        let set = self.statement_set();
        held.iter()
            .map(|held| match set.put(held.statement()) {
                // A file under the name of the statement that is no such statement, or too long
                // to be one, is replaced by the statement of the hub, which was checked
                // (STEMMA-325). A statement of the hub that is too long itself is refused by
                // `put` before it reads the file, and that error stays.
                Err(SetError::TooLarge { .. })
                    if held.statement().encode().len() > MAX_STATEMENT_LEN =>
                {
                    Err(ReceivedError::Set(SetError::TooLarge { hash: held.hash() }))
                }
                Err(
                    SetError::TooLarge { .. }
                    | SetError::Malformed { .. }
                    | SetError::WrongName { .. },
                ) => {
                    let path = set.path_of(&held.hash());
                    std::fs::remove_file(&path).map_err(|source| {
                        ReceivedError::Set(SetError::Io {
                            operation: "remove the damaged statement",
                            path,
                            source,
                        })
                    })?;
                    set.put(held.statement()).map_err(ReceivedError::Set)
                }
                other => other.map_err(ReceivedError::Set),
            })
            .collect()
    }
}

/// Why the statements that a fetch received were not kept
/// ([`Repository::keep_received_statements`]).
#[derive(Debug)]
pub(crate) enum ReceivedError {
    /// A held statement is signed by another key than the pinned key of the hub.
    OtherKey {
        /// The number of the held statement.
        number: u64,
    },
    /// The set of statements cannot be written.
    Set(SetError),
}

/// What the branches and the tags reach: those of a hub after a purge ([`Repository::live`]),
/// walked on the first question, or the listed references of a fetch, known. Only a commit that
/// the store does not hold is asked about, so a hub whose store holds every commit that a verdict
/// reads never walks the history of its references.
pub(super) enum Live<'a> {
    /// The commits that the listed references of a fetch reach.
    Known(&'a HashSet<CommitId>),
    /// The references of a hub, walked once.
    Hub {
        repository: &'a Repository,
        reached: OnceCell<HashSet<CommitId>>,
        /// The error of a walk that failed, until [`Live::check`] takes it.
        failure: RefCell<Option<StatementError>>,
    },
}

impl<'a> Live<'a> {
    /// What the references of the hub `repository` reach, walked on the first question.
    pub(super) fn of_hub(repository: &'a Repository) -> Self {
        Self::Hub {
            repository,
            reached: OnceCell::new(),
            failure: RefCell::new(None),
        }
    }

    /// Whether a reference reaches `commit`, or `None` if the walk of the references of a hub
    /// failed: [`Live::check`] then gives its error, and the caller reads the answer as one that
    /// does not hold, so a verdict never rests on it.
    pub(super) fn reaches(&self, commit: CommitId) -> Option<bool> {
        match self {
            Self::Known(reached) => Some(reached.contains(&commit)),
            Self::Hub {
                repository,
                reached,
                failure,
            } => {
                if failure.borrow().is_some() {
                    return None;
                }
                if reached.get().is_none() {
                    match repository.reached_by_references() {
                        Ok(set) => {
                            let _ = reached.set(set);
                        }
                        Err(error) => {
                            *failure.borrow_mut() = Some(error);
                            return None;
                        }
                    }
                }
                reached.get().map(|reached| reached.contains(&commit))
            }
        }
    }

    /// The error of a walk of the references that failed.
    ///
    /// # Errors
    ///
    /// The errors of [`Repository::reached_by_references`].
    pub(super) fn check(&self) -> Result<(), StatementError> {
        match self {
            Self::Known(_) => Ok(()),
            Self::Hub { failure, .. } => failure.borrow_mut().take().map_or(Ok(()), Err),
        }
    }
}

impl Repository {
    /// What the branches and the tags of a hub reach, or `None` if the record holds no purge.
    /// After a purge and the removal of unreachable objects, a commit that the store does not
    /// hold and that is not in this set was removed, and is no damage: the voiding of statements
    /// ([`voided_by_purges`]), the actors of old lines ([`Actors`]), and the keys of old entries
    /// ask it. The commit of every reference is read now, so a missing one is damage before
    /// anything is judged; the history below them is walked on the first question ([`Live`]),
    /// and the caller asks [`Live::check`] after it.
    ///
    /// # Errors
    ///
    /// [`StatementError::Hub`] if the references cannot be read, and
    /// [`StatementError::History`] if the commit of a reference is missing or cannot be read.
    pub(super) fn live(
        &self,
        held: &[HeldStatement],
        entries: &[RecordEntry],
    ) -> Result<Option<Live<'_>>, StatementError> {
        if cuts(held, entries).is_empty() {
            return Ok(None);
        }
        let refs = self.refs();
        let tips = refs
            .branches()
            .map_err(AcceptError::from)?
            .into_iter()
            .chain(refs.tags().map_err(AcceptError::from)?);
        for (_, tip) in tips {
            history::read_commit(self.objects(), tip, None)?;
        }
        Ok(Some(Live::of_hub(self)))
    }

    /// What the branches and the tags reach. A reference whose commit is missing is damage.
    ///
    /// # Errors
    ///
    /// [`StatementError::Hub`] if the references cannot be read, and
    /// [`StatementError::History`] for an error of the history.
    pub(super) fn reached_by_references(&self) -> Result<HashSet<CommitId>, StatementError> {
        let refs = self.refs();
        let tips = refs
            .branches()
            .map_err(AcceptError::from)?
            .into_iter()
            .chain(refs.tags().map_err(AcceptError::from)?);
        let mut live = HashSet::new();
        for (_, tip) in tips {
            // A reference whose commit is missing is damage, never a purge: `reached_from`
            // gives no commit for an absent start, which would count its history as removed.
            history::read_commit(self.objects(), tip, None)?;
            live.extend(reached_from(self.objects(), tip)?);
        }
        Ok(live)
    }
}

/// Whether `commit` was removed by a purge and the removal of unreachable objects: `live` is
/// known, the store does not hold it, and no reference reaches it. The store is asked first, so
/// the references are walked only for an absent commit.
pub(super) fn gone(store: &dyn ObjectStore, live: Option<&Live<'_>>, commit: CommitId) -> bool {
    live.is_some_and(|live| {
        matches!(store.get_commit(&commit), Ok(None)) && live.reaches(commit) == Some(false)
    })
}

/// The held statements of the destination, checked for their numbers.
pub(super) fn read_destination(
    statements: &mut dyn StatementDestination,
    last_entry: u64,
) -> Result<Vec<HeldStatement>, StatementError> {
    let bytes = statements
        .read()
        .map_err(|source| StatementError::StatementsIo {
            step: RecordStep::Read,
            source,
        })?;
    held_of(&bytes, last_entry)
}

/// The held statements in `bytes`, as [`read_destination`] reads them from a destination.
pub(super) fn held_of(bytes: &[u8], last_entry: u64) -> Result<Vec<HeldStatement>, StatementError> {
    let held = read_held(bytes).map_err(|error| StatementError::Statements(Box::new(error)))?;
    if let Some((position, number)) = out_of_order(&held, Some(last_entry)) {
        return Err(StatementError::Order { position, number });
    }
    Ok(held)
}

/// The position, from 1, and the number of the first held statement that breaks a rule of the
/// writer: it carries another number than its place, a `record` line before the one of the
/// statement before it or after `last_entry`, the last number of the record where the caller
/// knows it, or a time before the one of the statement before it. The writer never writes such
/// a statement, so the order of the hub stays the order of the numbers.
fn out_of_order(held: &[HeldStatement], last_entry: Option<u64>) -> Option<(usize, u64)> {
    let numbers: Vec<u64> = held.iter().map(HeldStatement::number).collect();
    if let Some(found) = first_out_of_place(&numbers) {
        return Some(found);
    }
    held.iter()
        .enumerate()
        .find(|(index, one)| {
            let before = index.checked_sub(1).map(|before| &held[before]);
            before
                .is_some_and(|before| one.record() < before.record() || one.time() < before.time())
                || last_entry.is_some_and(|last| one.record() > last)
        })
        .map(|(index, one)| (index + 1, one.number()))
}

/// The position, from 1, and the number of the first number that is not its position.
fn first_out_of_place(numbers: &[u64]) -> Option<(usize, u64)> {
    (1u64..)
        .zip(numbers)
        .position(|(expected, number)| *number != expected)
        .map(|index| (index + 1, numbers[index]))
}

#[cfg(test)]
mod tests;
