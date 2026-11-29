//! The report on what a key did on a hub in a range of record numbers (ADR-003, STEMMA-314): the
//! tool after the theft of a key. It reads the record and the held statements of a remote, and
//! lists the record entries that the key signed, the statements that it signed, and the moves
//! of `main` that rested on those statements. It changes nothing and proposes nothing: the
//! clean-up after a theft (a revert, a purge) stays with the humans.
//!
//! Every reader can make the report, as every record entry and every statement carries the key
//! that signed it; the report needs no register and judges no key. It checks what every reader
//! of a hub checks: the repository and the key of the hub in the list of references, the
//! signature of the hub on every entry and every statement, the chain of the record from its
//! first entry ([`Chain::accept`]), and the order of the statements: their numbers rise, the
//! entries they name do not fall, and none names an entry after the last one. Every move of
//! `main` with evidence finds that evidence among the statements held before its entry.
//!
//! **The range.** A record entry lies in the range by its number. A held statement lies in it if
//! the first entry after it does, as it was accepted between the entry before the range and its
//! last entry; a range that runs to the end also takes the statements after the last entry.
//!
//! **What rested on a statement.** A move of `main` rests on a statement of the key if the
//! statement lies before its entry and is the evidence of the move (the opening of the pull
//! request of a merge, or a purge statement), or is an approval of that opening and its head, or
//! a passing check of that head merged onto a tip of `main`, the only check that the gate counts
//! for a change. A failed check and a run on the head alone carry no merge. Such moves are looked
//! for from the first entry of the range to the end of the record, as a merge after the range
//! can rest on an approval in it.
//!
//! **Commits that are gone.** An entry whose commits this clone does not hold, because a purge
//! removed them from the hub or no fetch brought them, is reported with those commits: it is no
//! longer checkable here, and it is no damage. Damage is a record or a statement that the checks
//! above refuse.

use std::error::Error;
use std::fmt;
use std::io::Read;

use super::fetch::read_ref_list;
use super::{Repository, SubmitError};
use crate::object::CommitId;
use crate::oplog::CheckResult;
use crate::protocol::held::{HeldStatement, Range};
use crate::protocol::record::{read_record, Chain, ChainError, RecordEntry, RecordParseError};
use crate::protocol::statement::{Body, StatementHash};
use crate::protocol::{ErrorMessage, QualifiedName};
use crate::pull::TARGET;
use crate::refs::{BranchName, RefKind};
use crate::remote::RemoteName;
use crate::signature::PublicKey;
use crate::store::{ObjectStore, StoreError};
use crate::transport::{Answer, Transport};
use crate::{Actor, Authorizer};

/// The longest answer with the record of a repository that is read: 256 MiB, as for the held
/// statements ([`MAX_HELD_LIST`](super::MAX_HELD_LIST)).
pub const MAX_RECORD: u64 = 256 << 20;

/// The longest error message that is read in place of the record: 64 KiB.
const MAX_ERROR_MESSAGE: u64 = 64 << 10;

/// What a key did on a hub in a range of record numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyActivity {
    /// The key.
    pub key: PublicKey,
    /// The range that was asked for.
    pub range: Range,
    /// The number of the last entry of the record, or 0 for a record without an entry.
    pub last: u64,
    /// The record entries in the range that the key signed, in their order.
    pub moves: Vec<KeyMove>,
    /// The held statements in the range that the key signed, in the order of the hub.
    pub statements: Vec<HeldStatement>,
    /// The moves of `main` from the first entry of the range on that rested on one of those
    /// statements, in their order.
    pub rested: Vec<RestedMove>,
}

/// A record entry of the report, with the commits of its moves that this clone does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyMove {
    /// The entry.
    pub entry: RecordEntry,
    /// The old and new commits of its moves that this clone does not hold. An entry with such
    /// commits is no longer checkable here; it is no damage.
    pub gone: Vec<CommitId>,
}

impl KeyMove {
    /// Whether this clone holds every commit of the entry.
    pub fn checkable(&self) -> bool {
        self.gone.is_empty()
    }
}

/// A move of `main` that rested on statements of the key.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RestedMove {
    /// The entry, with the commits that this clone does not hold.
    pub moved: KeyMove,
    /// The evidence of the move of `main`: the opening of a merge, or a purge statement.
    pub evidence: StatementHash,
    /// The statements of the key that the move rested on, in the order of the hub.
    pub statements: Vec<StatementHash>,
}

impl Repository {
    /// Reports what `key` did on the hub of the remote `remote` in the record entries of
    /// `range`, through `transport`: the record entries and the statements that the key signed,
    /// and the moves of `main` that rested on those statements. A statement lies in the range if
    /// the first entry after it does; a move of `main` rests on a statement that lies before its
    /// entry and is its evidence, an approval of that opening and its head, or a passing check of
    /// that head against a tip of `main`; such moves are looked for from the first entry of the
    /// range to the end of the record.
    ///
    /// The held statements are read first, as [`held_statements`](Self::held_statements) reads
    /// them (the authorizer is asked for `fetch` with the target `remote <name>`), then the list
    /// of references once more for the keys of the hub, and then the whole record, so that its
    /// chain is checked from the first entry. Nothing is written.
    ///
    /// # Errors
    ///
    /// [`ActivityError::Read`] with the errors of
    /// [`held_statements`](Self::held_statements), and for the reading of the record with
    /// [`SubmitError::Remote`], [`SubmitError::NoSuchRemote`],
    /// [`SubmitError::List`], [`SubmitError::HubKey`], [`SubmitError::Transport`],
    /// [`SubmitError::Body`], [`SubmitError::TooLarge`], [`SubmitError::Answer`], and
    /// [`SubmitError::Refused`] as there. [`ActivityError::Record`] for a record that the
    /// reader refuses, [`ActivityError::NotOfRemote`] and [`ActivityError::WrongHubKey`] for an
    /// entry of another repository or without a signature of the key of the hub,
    /// [`ActivityError::Chain`] for entries that do not follow one another,
    /// [`ActivityError::StatementOrder`] for statements out of the order of the hub or after
    /// the last entry, [`ActivityError::Unheld`] for a move of `main` whose evidence the hub did
    /// not hold before its entry, [`ActivityError::Moved`] for one that the hub took after the
    /// statements were read, and [`ActivityError::Store`] if the store of the clone fails.
    pub fn key_activity(
        &self,
        remote: &RemoteName,
        key: &PublicKey,
        range: Range,
        transport: &mut dyn Transport,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<KeyActivity, ActivityError> {
        self.require_oplog("report on the activity of a key")
            .map_err(|error| ActivityError::Read(SubmitError::Refs(error)))?;
        let held = self
            .held_statements(remote, transport, actor, authorizer)
            .map_err(ActivityError::Read)?;
        let entries = self.hub_record(remote, transport)?;
        let last = entries.last().map_or(0, RecordEntry::number);
        // The statements were read before the record, so none of an honest hub names a later
        // entry; their numbers rise as the hub held them, and a statement lies between the entry
        // it names and the next one, so the entries they name do not fall.
        let (mut number, mut record) = (0, 0);
        for statement in &held {
            if statement.number() <= number
                || statement.record() < record
                || statement.record() > last
            {
                return Err(ActivityError::StatementOrder(statement.hash()));
            }
            (number, record) = (statement.number(), statement.record());
        }
        let mut moves = Vec::new();
        for entry in entries
            .iter()
            .filter(|entry| range.contains(entry.number()))
        {
            if entry.update().payload().key() == key {
                moves.push(self.key_move(entry)?);
            }
        }
        let statements: Vec<HeldStatement> = held
            .iter()
            .filter(|held| held.statement().key() == Some(key) && in_range(held, &range))
            .cloned()
            .collect();
        let mut rested = Vec::new();
        for entry in entries
            .iter()
            .filter(|entry| entry.number() >= range.first())
        {
            let Some(evidence) = main_evidence(entry) else {
                continue;
            };
            let held_before = held
                .iter()
                .any(|one| one.hash() == evidence && one.lies_before(entry.number()));
            if !held_before {
                // The statements before entry `record` were complete when they were read, so
                // only an entry after it can be one that the hub took in the meantime.
                return Err(if entry.number() <= record {
                    ActivityError::Unheld(entry.number())
                } else {
                    ActivityError::Moved(entry.number())
                });
            }
            let resting: Vec<StatementHash> = statements
                .iter()
                .filter(|statement| {
                    statement.lies_before(entry.number()) && rests(statement, evidence, &held)
                })
                .map(HeldStatement::hash)
                .collect();
            if !resting.is_empty() {
                rested.push(RestedMove {
                    moved: self.key_move(entry)?,
                    evidence,
                    statements: resting,
                });
            }
        }
        Ok(KeyActivity {
            key: key.clone(),
            range,
            last,
            moves,
            statements,
            rested,
        })
    }

    /// Reads the whole record of the hub of `remote` and checks its entries: the repository,
    /// the key of the hub for the number of each entry, and the chain from the first entry.
    fn hub_record(
        &self,
        remote: &RemoteName,
        transport: &mut dyn Transport,
    ) -> Result<Vec<RecordEntry>, ActivityError> {
        let read = ActivityError::Read;
        let config = self
            .remote(remote)
            .map_err(|error| read(SubmitError::Remote(error)))?
            .ok_or_else(|| read(SubmitError::NoSuchRemote(remote.clone())))?;
        let list =
            read_ref_list(transport).map_err(|error| read(SubmitError::List(error.into())))?;
        let keys = config
            .hub_keys(&list)
            .map_err(|error| read(SubmitError::HubKey(error)))?;
        let request = Range::all().encode();
        let answer = transport
            .record(&mut request.as_slice())
            .map_err(|error| read(SubmitError::Transport(error)))?;
        let bytes = match answer {
            Answer::Message(body) => bounded(body, MAX_RECORD)?,
            Answer::Error(body) => {
                let bytes = bounded(body, MAX_ERROR_MESSAGE)?;
                let message = ErrorMessage::parse(&bytes)
                    .map_err(|error| read(SubmitError::Answer(error)))?;
                return Err(read(SubmitError::Refused(message)));
            }
        };
        let entries = read_record(&bytes).map_err(ActivityError::Record)?;
        let mut chain = Chain::new(config.repository);
        for entry in &entries {
            let number = entry.number();
            if entry.update().payload().repository() != config.repository {
                return Err(ActivityError::NotOfRemote(number));
            }
            if !keys.signed(entry) {
                return Err(ActivityError::WrongHubKey(number));
            }
            chain.accept(entry).map_err(ActivityError::Chain)?;
        }
        Ok(entries)
    }

    /// The entry with the commits of its moves that the store of this clone does not hold.
    fn key_move(&self, entry: &RecordEntry) -> Result<KeyMove, ActivityError> {
        let mut gone = Vec::new();
        for moved in entry.update().payload().moves() {
            for commit in [moved.old_commit(), moved.new_commit()]
                .into_iter()
                .flatten()
            {
                let held = self
                    .objects()
                    .contains(&commit.object_id())
                    .map_err(ActivityError::Store)?;
                if !held && !gone.contains(&commit) {
                    gone.push(commit);
                }
            }
        }
        Ok(KeyMove {
            entry: entry.clone(),
            gone,
        })
    }
}

/// Whether a held statement lies in the range: the first entry after it does. A range that runs
/// to the end contains every number from its first one, so it also takes the statements after
/// the last entry.
fn in_range(held: &HeldStatement, range: &Range) -> bool {
    range.contains(held.record().saturating_add(1))
}

/// The evidence of the move of `main` of an entry, or `None` for an entry that does not move
/// `main` or moves it without evidence.
fn main_evidence(entry: &RecordEntry) -> Option<StatementHash> {
    let main = QualifiedName::new(
        RefKind::Branch,
        BranchName::try_new(TARGET).expect("`main` is a branch name"),
    );
    entry
        .update()
        .payload()
        .moves()
        .iter()
        .find(|moved| moved.name() == &main)
        .and_then(|moved| moved.evidence())
}

/// Whether a move of `main` with this evidence rests on `statement`: it is the evidence, an
/// approval of the opening that the evidence is and of its head, or a passing check of that head
/// merged onto a tip of `main`. A failed check makes the gate only stricter, and a run on the
/// head alone is no result for a change (`check::applies_at`), so neither carries a merge.
fn rests(statement: &HeldStatement, evidence: StatementHash, held: &[HeldStatement]) -> bool {
    if statement.hash() == evidence {
        return true;
    }
    let head = held
        .iter()
        .find(|held| held.hash() == evidence)
        .and_then(|held| match held.statement().body() {
            Body::Opening(opening) => Some(opening.head()),
            _ => None,
        });
    let Some(head) = head else {
        return false;
    };
    match statement.statement().body() {
        Body::Approval(approval) => approval.pull() == evidence && approval.head() == head,
        Body::Check(check) => {
            check.commit() == head && check.base().is_some() && check.result() == CheckResult::Pass
        }
        _ => false,
    }
}

/// Reads a body to its end, up to `bound` bytes.
fn bounded(body: crate::transport::Body<'_>, bound: u64) -> Result<Vec<u8>, ActivityError> {
    let mut bytes = Vec::new();
    body.take(bound + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ActivityError::Read(SubmitError::Body(error)))?;
    if bytes.len() as u64 > bound {
        return Err(ActivityError::Read(SubmitError::TooLarge { bound }));
    }
    Ok(bytes)
}

/// Why the report on the activity of a key could not be made. None of them changed anything in
/// the clone.
#[derive(Debug)]
#[non_exhaustive]
pub enum ActivityError {
    /// The reading of the statements, the list of references, or the record failed: in the
    /// clone, on the way, because the hub refused, or because it answered with damaged
    /// statements ([`is_hub_damage`](Self::is_hub_damage)).
    Read(SubmitError),
    /// The record of the hub is not readable.
    Record(RecordParseError),
    /// The entry with this number names another repository than the one of the remote.
    NotOfRemote(u64),
    /// The entry with this number carries the signature of neither the pinned key of the hub
    /// nor a former key of the hub for its number.
    WrongHubKey(u64),
    /// The entries of the record do not follow one another.
    Chain(ChainError),
    /// The held statement with this hash does not have a higher number than the one before it,
    /// names an earlier record entry than that one, or names a record entry after the last one.
    StatementOrder(StatementHash),
    /// The entry with this number moves `main` on evidence that the hub did not hold before it,
    /// although the statements that were read reach past it.
    Unheld(u64),
    /// The entry with this number moves `main` on evidence that the statements that were read do
    /// not hold yet: the hub took the entry after they were read. A later report can succeed.
    Moved(u64),
    /// The store of the clone could not be read.
    Store(StoreError),
}

impl ActivityError {
    /// Whether the record or the statements that the hub answered with are damaged: unreadable,
    /// of another repository, without a signature of the key of the hub, broken in the chain,
    /// out of order, or without the evidence of a move of `main`. The damage of the clone itself
    /// is not meant.
    pub fn is_hub_damage(&self) -> bool {
        matches!(
            self,
            Self::Record(_)
                | Self::NotOfRemote(_)
                | Self::WrongHubKey(_)
                | Self::Chain(_)
                | Self::StatementOrder(_)
                | Self::Unheld(_)
                | Self::Read(
                    SubmitError::Held(_)
                        | SubmitError::NotOfRemote(_)
                        | SubmitError::WrongHubKey(_)
                )
        )
    }

    /// The error of the file system, if that is what failed (see the crate documentation).
    pub fn io_error(&self) -> Option<&std::io::Error> {
        match self {
            Self::Read(error) => error.io_error(),
            Self::Store(error) => error.io_error(),
            _ => None,
        }
    }
}

impl fmt::Display for ActivityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => error.fmt(f),
            Self::Record(error) => write!(f, "the record of the hub is not readable: {error}"),
            Self::NotOfRemote(number) => write!(
                f,
                "record entry {number} of the hub names another repository than the one of \
                 the remote"
            ),
            Self::WrongHubKey(number) => write!(
                f,
                "record entry {number} carries the signature of neither the pinned key of the \
                 hub nor a former key of the hub for its number"
            ),
            Self::Chain(error) => write!(f, "the record of the hub is broken: {error}"),
            Self::StatementOrder(hash) => write!(
                f,
                "the held statement {hash} is out of the order of the hub, or names a record \
                 entry after the last one"
            ),
            Self::Unheld(number) => write!(
                f,
                "record entry {number} moves `main` on evidence that the hub did not hold before \
                 it"
            ),
            Self::Moved(number) => write!(
                f,
                "record entry {number} moves `main` on evidence that the statements read before \
                 the record do not hold yet: the hub took it in the meantime; run the report \
                 again"
            ),
            Self::Store(error) => write!(f, "the store of the clone: {error}"),
        }
    }
}

impl Error for ActivityError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::Record(error) => Some(error),
            Self::Chain(error) => Some(error),
            Self::Store(error) => Some(error),
            Self::NotOfRemote(_)
            | Self::WrongHubKey(_)
            | Self::StatementOrder(_)
            | Self::Unheld(_)
            | Self::Moved(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_errors_name_the_entry() {
        assert!(ActivityError::WrongHubKey(4)
            .to_string()
            .contains("entry 4"));
        assert!(ActivityError::NotOfRemote(2).is_hub_damage());
        assert!(ActivityError::Unheld(3).is_hub_damage());
        assert!(!ActivityError::Moved(3).is_hub_damage());
        // Damaged statements are damage of the hub; a refusal or a missing remote is not.
        let unreadable = crate::protocol::held::read_held(b"no statement").unwrap_err();
        assert!(ActivityError::Read(SubmitError::Held(unreadable)).is_hub_damage());
        let remote = RemoteName::try_new("origin").unwrap();
        assert!(!ActivityError::Read(SubmitError::NoSuchRemote(remote)).is_hub_damage());
        let store = StoreError::Io {
            operation: "read the object file",
            path: std::path::PathBuf::from("objects"),
            source: std::io::Error::other("the disk failed"),
        };
        let error = ActivityError::Store(store);
        assert!(!error.is_hub_damage());
        assert!(error.io_error().is_some());
    }
}
