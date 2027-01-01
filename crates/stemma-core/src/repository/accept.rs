//! The accepting operation of a hub (ADR-025): [`Repository::accept_ref_update`] takes a signed
//! ref update and answers with the receipt or with a typed refusal. The checks, their order, and
//! the rules for branches, tags, and `main` stand in the documentation of that method, which is
//! the public one.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use super::revision::require_unreserved;
use super::{GateError, NamespaceError, PolicyError, Repository};
use crate::allowed::Allowed;
use crate::conflict::AnyCommit;
use crate::history::HistoryError;
use crate::merge_base::merge_bases;
// The namespace policy (ADR-027, STEMMA-311).
use crate::namespace::Namespace;
use crate::object::CommitId;
use crate::policy::Policy;
use crate::protocol::held::HeldStatement;
use crate::protocol::namespace::Visibility;
use crate::protocol::record::{
    read_record, Acceptance, Chain, ChainError, HubAddress, Move, RecordEntry, RecordParseError,
    RefUpdate, Stale, StatementHash, WriteError,
};
use crate::protocol::refusal::{
    RefOperation, RefusalReason, Refused, RefusedReference, RefusedReferences,
};
use crate::protocol::statement::Body;
use crate::protocol::{ErrorMessage, QualifiedName, Reason, RepositoryId};
use crate::pull::TARGET;
use crate::receive::ConnectivityError;
use crate::refs::{BranchName, HeldLock, RefError, RefKind, WriteLock};
use crate::register::{Identity, Mode, ModeError, Register, RegisterAuthorizer, Verified};
use crate::signature::Signer;
use crate::store::{ObjectStore, ReadError, StoreError};
use crate::{lease, AllowAll, Authorizer};

/// The destination of the record of ref updates of one repository (ADR-025). The layout of a
/// repository holds no file for the record (ADR-009): the hub keeps it where it keeps its data
/// and passes the way to it with every call.
///
/// The accepting operation calls both methods under the lock of the references, so no other
/// writer of the same repository runs between them. The reader of a range
/// ([`record_in`](crate::repository::record_in)) and the preview of the verdict about `main`
/// ([`Repository::preview_main`]) call [`read`](Self::read) without the lock.
pub trait RecordDestination {
    /// The whole record: the bytes of every entry whose [`append`](Self::append) returned `Ok`,
    /// in their order, and nothing else. A repository without an accepted update has an empty
    /// record.
    ///
    /// The call may run without the lock, while an `append` runs. It never returns bytes of an
    /// append that has not returned, or that failed and was cut back: an implementation keeps
    /// the length of the durable part, which it sets after the sync, and reads up to it.
    ///
    /// # Errors
    ///
    /// The error of the storage.
    fn read(&mut self) -> io::Result<Vec<u8>>;

    /// Appends the bytes of one entry and makes them durable (for a file, a sync). When the call
    /// returns `Ok`, the entry survives a crash: the references move after it, and the receipt
    /// leaves the hub.
    ///
    /// # Errors
    ///
    /// The error of the storage. The record is then as it was before the call: an
    /// implementation cuts back what it wrote, because a part of an entry makes the record
    /// unreadable, and a whole entry without its moves is completed by the next call.
    fn append(&mut self, entry: &[u8]) -> io::Result<()>;
}

/// What a hub passes to the accepting operation with a ref update or a statement (ADR-025): who
/// it is, which repository the update was sent to, where the record lies, its time, and its
/// signer. The slices of the gate add to it, so a caller outside the crate builds it with
/// [`new`](Self::new) and the methods `with_...`. The destination of the statements is a
/// parameter of [`accept_statement`](Repository::accept_statement) of its own; for a ref update
/// it is part of the context ([`with_statements`](Self::with_statements)), because the gate on a
/// hub counts the evidence of a move of `main` from it.
#[non_exhaustive]
pub struct AcceptContext<'a> {
    /// The public address under which the hub was called. An update that names another address
    /// was signed for another hub.
    pub hub: &'a HubAddress,
    /// The ID that the hub assigned to the repository (ADR-027).
    pub repository: RepositoryId,
    /// The record of the repository.
    pub record: &'a mut dyn RecordDestination,
    /// The time of the hub, in seconds since the Unix epoch (UTC). The entry carries it, and the
    /// leases are counted by it.
    pub time: i64,
    /// The signer of the hub (ADR-026). The core never holds the key.
    pub signer: &'a dyn Signer,
    // The gate on a hub (STEMMA-303).
    /// The held statements of the repository, which the gate on a hub folds for a move of
    /// `main`. `None` holds no statement: every move of `main` after the first push is then
    /// refused for want of a pull request. [`accept_statement`](Repository::accept_statement)
    /// takes its destination as a parameter and does not read this one.
    pub statements: Option<&'a mut dyn StatementDestination>,
    // The namespace policy (ADR-027, STEMMA-311).
    /// The namespace of the repository, read from the tip of `main` of its namespace repository
    /// ([`Repository::namespace`]): its policy counts beside the policy of the tip of `main`,
    /// combined with it by the maximum, and the owners that it demands must stand in the
    /// register of every new commit of `main`. `None` outside a namespace.
    pub namespace: Option<&'a Namespace>,
    // The visibility of a repository (ADR-030, STEMMA-364).
    /// The visibility of the repository and the setting "private only" of its namespace, which
    /// [`accept_statement`](Repository::accept_statement) needs for a visibility statement.
    /// `None` refuses such a statement as a kind that the hub does not accept.
    pub visibility: Option<CurrentVisibility>,
    // The founding commit of a namespace (STEMMA-367).
    /// Whether the repository is the namespace repository of a namespace (ADR-027). Then the
    /// first push and every new tip of `main` must set a namespace that can be read as
    /// [`Repository::namespace`] reads it, which every repository of the namespace reads, and
    /// [`accept_statement`](Repository::accept_statement) refuses a visibility statement to
    /// public, where [`visibility`](Self::visibility) is given, with
    /// [`NamespaceRepository`] (STEMMA-414).
    ///
    /// [`NamespaceRepository`]: crate::protocol::held::StatementRefusal::NamespaceRepository
    pub namespace_repository: bool,
    /// Whether the first push skips the check of the founding commit, as a hub did before it
    /// existed: the tests build such a repository to judge the data that it can still hold.
    #[cfg(test)]
    pub(crate) unchecked_founding: bool,
}

/// What the hub knows about the visibility of a repository (ADR-030, decision 22): the data of
/// the hub that the rule of a visibility statement reads. The last held visibility statement is
/// not part of it: the accepting operation finds it among the held statements, under the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CurrentVisibility {
    /// The own visibility of the repository: the one of the last held visibility statement, or
    /// the one at creation if the hub holds none. Under "private only" a public repository acts
    /// as private, and this is still `public`.
    pub own: Visibility,
    /// Whether the namespace of the repository has the setting "private only" (ADR-027).
    /// `false` outside a namespace.
    pub private_only: bool,
}

impl<'a> AcceptContext<'a> {
    /// The context of one call: the address under which the hub was called, the ID of the
    /// repository, its record, the time of the hub in seconds since the Unix epoch, and the
    /// signer of the hub.
    pub fn new(
        hub: &'a HubAddress,
        repository: RepositoryId,
        record: &'a mut dyn RecordDestination,
        time: i64,
        signer: &'a dyn Signer,
    ) -> Self {
        Self {
            hub,
            repository,
            record,
            time,
            signer,
            statements: None,
            namespace: None,
            visibility: None,
            namespace_repository: false,
            #[cfg(test)]
            unchecked_founding: false,
        }
    }

    // The gate on a hub (STEMMA-303).

    /// The context with the held statements of the repository, which the gate on a hub folds
    /// for a move of `main`.
    #[must_use]
    pub fn with_statements(mut self, statements: &'a mut dyn StatementDestination) -> Self {
        self.statements = Some(statements);
        self
    }

    // The namespace policy (ADR-027, STEMMA-311).

    /// The context with the namespace of the repository (ADR-027): its policy counts beside the
    /// policy of the tip of `main`, and the owners that it demands must stand in the register of
    /// the first push and of every update of `main`.
    #[must_use]
    pub fn with_namespace(mut self, namespace: &'a Namespace) -> Self {
        self.namespace = Some(namespace);
        self
    }

    // The founding commit of a namespace (STEMMA-367).

    /// The context of the namespace repository of a namespace (ADR-027): the first push, every
    /// merge into `main`, and every purge of `main` are refused unless the new tip of `main` sets
    /// a namespace that can be read as [`Repository::namespace`] reads it, and a visibility
    /// statement to public is refused whoever signs it (STEMMA-414).
    #[must_use]
    pub fn with_namespace_repository(mut self) -> Self {
        self.namespace_repository = true;
        self
    }

    /// The context of a first push that skips the check of the founding commit (see the field).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_unchecked_founding(mut self) -> Self {
        self.unchecked_founding = true;
        self
    }

    // The visibility of a repository (ADR-030, STEMMA-364).

    /// The context with the visibility of the repository, which a visibility statement needs.
    #[must_use]
    pub fn with_visibility(mut self, visibility: CurrentVisibility) -> Self {
        self.visibility = Some(visibility);
        self
    }
}

impl fmt::Debug for AcceptContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The record and the signer are ways to a storage and to a key, which have no text.
        f.debug_struct("AcceptContext")
            .field("hub", &self.hub)
            .field("repository", &self.repository)
            .field("time", &self.time)
            .field("namespace", &self.namespace)
            .field("visibility", &self.visibility)
            .field("namespace_repository", &self.namespace_repository)
            .finish_non_exhaustive()
    }
}

/// The step at the destination of the record that failed ([`AcceptError::RecordIo`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordStep {
    /// The record was read.
    Read,
    /// The entry of the update was appended.
    Append,
}

/// Why a ref update was not accepted. [`Stale`](Self::Stale) and [`Refused`](Self::Refused)
/// are answers to the sender ([`answer`](Self::answer)); every other variant is a failure of
/// the hub, which the sender cannot mend.
#[derive(Debug)]
#[non_exhaustive]
pub enum AcceptError {
    /// The repository has a working copy. Its references move through the operation log
    /// (ADR-011), not through the record of a hub.
    NotBare {
        /// The root of the repository.
        path: PathBuf,
    },
    /// The update does not continue the chains of its names. No entry was written and no
    /// reference of this update moved; an earlier update may have been completed.
    Stale(Stale),
    /// The update is refused. No entry was written and no reference of this update moved; an
    /// earlier update may have been completed.
    Refused(Refused),
    /// The lock of the references is held by another writer ([`RefError::Locked`]), or the
    /// references failed. Nothing was written, unless an earlier update was being completed.
    Refs(Box<RefError>),
    /// The record could not be read or the entry could not be appended. No reference of this
    /// update moved.
    RecordIo {
        /// What was tried.
        step: RecordStep,
        /// The error of the destination.
        source: io::Error,
    },
    /// The record is damaged: an entry is refused by its reader.
    Record(Box<RecordParseError>),
    /// The record is damaged: its entries do not follow one another, or it is the record of
    /// another repository.
    Chain(Box<ChainError>),
    /// A reference is not where the record leaves it: something moved it past the accepting
    /// operation. No entry was written and no reference of this update moved.
    Diverged {
        /// The qualified name.
        name: QualifiedName,
        /// The commit that the record leaves the reference at, or `None`.
        recorded: Option<CommitId>,
        /// The commit of the reference, or `None`.
        found: Option<CommitId>,
    },
    /// The register that counts cannot be read, or `main` holds none. It is the register at the
    /// tip of `main`, of the pushed commit of a first push, or of the commit that the last entry
    /// of the record names when that entry is completed.
    Register(Box<ModeError>),
    /// The policy at the tip of `main` could not be read from the store. A policy that is
    /// missing or not valid is [`Refused`](Self::Refused) instead.
    Policy {
        /// What the reader of the policy reported.
        source: Box<PolicyError>,
        /// Whether the store is damaged: an object on the way to the policy is missing or not
        /// in canonical form. `false` if the storage failed, so that a later call can succeed.
        damaged: bool,
    },
    /// The last entry of the record stopped before its moves, and the register that it names
    /// does not allow them: the commit holds no register, the register does not hold the key of
    /// the update as an active key of the actor that the entry names, or its authorizer refuses
    /// a move. The operation writes no such entry, so its moves are not completed.
    LastEntry {
        /// The number of the entry.
        number: u64,
    },
    /// The connectivity check could not run: the storage failed. An update whose objects do not
    /// hold together is [`Refused`](Self::Refused) instead.
    Connectivity(Box<ConnectivityError>),
    /// The history between the old and the new commit of a branch cannot be read.
    History(Box<HistoryError>),
    /// The entry could not be made: the signer of the hub failed or its signature does not
    /// verify, the time of the hub lies before the time of the last entry
    /// ([`ChainError::Time`]: its clock stepped back), or the record holds the largest number.
    /// No entry was written and no reference of this update moved; an earlier update may have
    /// been completed.
    Write(Box<WriteError>),
    // The gate on a hub (STEMMA-303).
    /// The held statements, which the gate on a hub folds for a move of `main` and which tell
    /// the entry of a purge for the write owner of a branch, cannot be read or are damaged. No entry was written and no reference of this update moved.
    Statements(Box<StatementError>),
    /// The verdict about `main` could not be reached: the store failed while the tree merge,
    /// the difference, or the history was read. A verdict that refuses is
    /// [`Refused`](Self::Refused) instead.
    Verdict(Box<GateError>),
    // The founding commit of a namespace (STEMMA-367).
    /// The namespace that a new tip of `main` of a namespace repository sets could not be read
    /// from the store ([`NamespaceError::is_failure`]). A namespace policy that is missing or
    /// cannot be used is [`Refused`](Self::Refused) instead.
    Namespace {
        /// What the reader of the namespace reported.
        source: Box<NamespaceError>,
        /// Whether the store is damaged: an object on the way to the namespace policy is missing
        /// or not in canonical form. `false` if the storage failed, so that a later call can
        /// succeed.
        damaged: bool,
    },
    /// The entry is in the record, and a reference did not move: the storage failed. The update
    /// is accepted, and the next call for this repository completes its moves from the entry.
    NotCompleted {
        /// The entry that was written.
        receipt: Box<RecordEntry>,
        /// Why a reference did not move.
        source: Box<RefError>,
    },
}

impl AcceptError {
    /// The error message that answers the sender (ADR-023): [`ErrorMessage::Stale`] for a stale
    /// update and [`ErrorMessage::Refused`] for a refused one. `None` for a failure of the hub.
    pub fn answer(&self) -> Option<ErrorMessage> {
        match self {
            Self::Stale(stale) => Some(ErrorMessage::Stale(stale.clone())),
            Self::Refused(refused) => Some(ErrorMessage::Refused(refused.clone())),
            _ => None,
        }
    }

    /// The entry of an update that is accepted although the call failed
    /// ([`NotCompleted`](Self::NotCompleted)): it is in the record, and the next call makes its
    /// moves. [`answer`](Self::answer) is `None` for it, because the hub sends no receipt
    /// before the references moved; a hub that drops the entry here loses nothing, as the
    /// sender reads the outcome from the list of references. `None` for every other error.
    pub fn receipt(&self) -> Option<&RecordEntry> {
        match self {
            Self::NotCompleted { receipt, .. } => Some(receipt),
            _ => None,
        }
    }

    /// The error of the file system, if that is what failed.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::RecordIo { source, .. } => Some(source),
            Self::Refs(source) | Self::NotCompleted { source, .. } => source.io_error(),
            Self::Connectivity(source) => source.io_error(),
            Self::Write(source) => source.io_error(),
            Self::Statements(source) => source.io_error(),
            Self::Verdict(source) => io_error_of(source),
            Self::Namespace { source, .. } => match &**source {
                NamespaceError::Register(ModeError::Io(error)) => Some(error),
                NamespaceError::Refs(error) => error.io_error(),
                _ => None,
            },
            Self::Register(source) => match &**source {
                ModeError::Io(error) => Some(error),
                _ => None,
            },
            Self::NotBare { .. }
            | Self::Stale(_)
            | Self::Refused(_)
            | Self::Record(_)
            | Self::Chain(_)
            | Self::Diverged { .. }
            | Self::Policy { .. }
            | Self::LastEntry { .. }
            | Self::History(_) => None,
        }
    }
}

impl fmt::Display for AcceptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let or_none = |commit: &Option<CommitId>| {
            commit.map_or_else(|| "no commit".to_owned(), |commit| commit.to_string())
        };
        match self {
            Self::NotBare { path } => write!(
                f,
                "{} has a working copy; a ref update is accepted by a bare repository only",
                path.display()
            ),
            Self::Stale(stale) => stale.fmt(f),
            Self::Refused(refused) => refused.fmt(f),
            Self::Refs(error) => error.fmt(f),
            Self::RecordIo { step, source } => {
                let step = match step {
                    RecordStep::Read => "read",
                    RecordStep::Append => "append to",
                };
                write!(f, "cannot {step} the record of ref updates: {source}")
            }
            Self::Record(error) => write!(f, "the record of ref updates is damaged: {error}"),
            Self::Chain(error) => write!(f, "the record of ref updates is damaged: {error}"),
            Self::Diverged {
                name,
                recorded,
                found,
            } => write!(
                f,
                "the reference {name} is at {}, and the record of ref updates leaves it at {}",
                or_none(found),
                or_none(recorded)
            ),
            Self::Register(error) => {
                write!(
                    f,
                    "cannot read the register that counts for the ref update: {error}"
                )
            }
            Self::Policy { source, .. } => source.fmt(f),
            Self::LastEntry { number } => write!(
                f,
                "the register that the record entry {number} names does not allow its moves, so \
                 they are not completed"
            ),
            Self::Connectivity(error) => error.fmt(f),
            Self::History(error) => error.fmt(f),
            Self::Write(error) => error.fmt(f),
            Self::Statements(error) => error.fmt(f),
            Self::Verdict(error) => {
                write!(f, "cannot reach the verdict about `main`: {error}")
            }
            Self::Namespace { source, .. } => {
                write!(
                    f,
                    "cannot read the namespace of the new tip of `main`: {source}"
                )
            }
            Self::NotCompleted { receipt, source } => write!(
                f,
                "the record entry {} is written, but a reference did not move: {source}",
                receipt.number()
            ),
        }
    }
}

// Each message is or includes the message of its cause, so no source is named (see the crate
// documentation).
impl Error for AcceptError {}

/// The error of the file system behind a failure of the verdict, if that is what failed.
fn io_error_of(error: &GateError) -> Option<&io::Error> {
    let mut source: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(found) = source {
        if let Some(io) = found.downcast_ref::<io::Error>() {
            return Some(io);
        }
        source = found.source();
    }
    None
}

impl From<RefError> for AcceptError {
    fn from(source: RefError) -> Self {
        Self::Refs(Box::new(source))
    }
}

impl From<Refused> for AcceptError {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

/// The qualified name of `main`.
fn main_reference() -> QualifiedName {
    let name = BranchName::try_new(TARGET).expect("`main` is a branch name");
    QualifiedName::new(RefKind::Branch, name)
}

/// A reference with the reason that this operation found for it.
fn refused_reference(name: QualifiedName, reason: RefusalReason) -> RefusedReference {
    RefusedReference::try_new(name, reason)
        .expect("the operation gives a reference only a reason of its kind")
}

/// The refusal of one reference.
fn one_refused(name: &QualifiedName, reason: RefusalReason) -> AcceptError {
    Refused::References(
        RefusedReferences::try_new(vec![refused_reference(name.clone(), reason)])
            .expect("one reference is at least one, and it is named once"),
    )
    .into()
}

/// The refusal of the references of `refused`, which is not empty.
fn all_refused(refused: BTreeMap<QualifiedName, RefusalReason>) -> AcceptError {
    let references = refused
        .into_iter()
        .map(|(name, reason)| refused_reference(name, reason))
        .collect();
    Refused::References(
        RefusedReferences::try_new(references)
            .expect("the map is not empty, and a key of a map stands once"),
    )
    .into()
}

/// The operation that the authorizer is asked for: `push` for a branch, `tag` to set a tag,
/// and `untag` to delete one.
fn operation_of(moved: &Move) -> RefOperation {
    match (moved.name().kind(), moved.new_commit()) {
        (RefKind::Branch, _) => RefOperation::Push,
        (RefKind::Tag, Some(_)) => RefOperation::Tag,
        (RefKind::Tag, None) => RefOperation::Untag,
    }
}

/// Whether one name holds the place of the other in a directory of references: they are equal
/// or one is a directory above the other, compared without the case of ASCII letters, as the
/// reference store compares them.
fn in_the_way(one: &BranchName, other: &BranchName) -> bool {
    let (one, other) = (
        one.as_str().to_ascii_lowercase(),
        other.as_str().to_ascii_lowercase(),
    );
    let (short, long) = if one.len() <= other.len() {
        (one, other)
    } else {
        (other, one)
    };
    long == short
        || long
            .strip_prefix(&short)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The lock of the references through one call: held from the start, and open for a write
/// from the first answer of the authorizer on (ADR-002). One of the two fields is always set.
struct Lock {
    held: Option<HeldLock>,
    writer: Option<WriteLock>,
}

impl Lock {
    fn new(held: HeldLock) -> Self {
        Self {
            held: Some(held),
            writer: None,
        }
    }

    /// The lock for a writer. The first call opens it with the proof that the authorizer
    /// allowed an operation; a later call returns the lock that is open already.
    fn writer(&mut self, allowed: &Allowed) -> &WriteLock {
        if let Some(held) = self.held.take() {
            self.writer = Some(held.into_writer(allowed));
        }
        self.writer
            .as_ref()
            .expect("the lock is held or open for a writer")
    }
}

/// Who sends a ref update, by the register that counts for it.
struct Sender {
    /// The commit whose register was read: the tip of `main`, or the pushed commit of the first
    /// push.
    register: CommitId,
    /// Whether `main` does not exist, so that this is the first push.
    first: bool,
    mode: Mode,
    verified: Verified,
}

impl Sender {
    /// The register that counts for the update.
    fn register_of(&self) -> &Register {
        match &self.mode {
            Mode::Enforcing(register) => register,
            Mode::Open => unreachable!("a hub judges by an enforcing register only"),
        }
    }

    /// Asks the authorizer of the register, and `also`, for the move of one reference. Both
    /// must allow it.
    fn ask(&self, moved: &Move, also: &dyn Authorizer) -> Result<Allowed, RefusalReason> {
        let operation = operation_of(moved);
        let asked = operation.operation_name();
        let target = moved.name().name().as_str();
        let actor = self.verified.actor();
        let authorizer = RegisterAuthorizer::new(&self.mode, Some(&self.verified));
        match (
            Allowed::ask(&authorizer, actor, &asked, target),
            Allowed::ask(also, actor, &asked, target),
        ) {
            (Some(allowed), Some(_)) => Ok(allowed),
            _ => Err(RefusalReason::Denied { operation }),
        }
    }
}

/// One record entry of a name: its actor and time, the commit that it left the reference at,
/// and the evidence of its move of `main`. [`Record::write_owner`] finds the write owner of a
/// branch among them.
struct Owner {
    /// The evidence of the move of `main` in the same entry, which names the statement of a
    /// purge where the entry is one (STEMMA-384).
    main_evidence: Option<StatementHash>,
    actor: Identity,
    time: i64,
    /// The commit that the entry left the reference at, or `None` if it deleted it. A branch
    /// that was deleted has no write owner.
    commit: Option<CommitId>,
}

/// The record of a repository, as it was read.
struct Record {
    chain: Chain,
    /// The entries, in their order. The last one's moves may not be made yet.
    entries: Vec<RecordEntry>,
    /// The entries of every name, in the order of the record.
    owners: BTreeMap<QualifiedName, Vec<Owner>>,
}

impl Record {
    fn read(
        destination: &mut dyn RecordDestination,
        repository: RepositoryId,
    ) -> Result<Self, AcceptError> {
        let bytes = destination.read().map_err(|source| AcceptError::RecordIo {
            step: RecordStep::Read,
            source,
        })?;
        let entries = read_record(&bytes).map_err(|error| AcceptError::Record(Box::new(error)))?;
        let mut chain = Chain::new(repository);
        let mut owners = BTreeMap::new();
        let main = main_reference();
        for entry in &entries {
            chain
                .accept(entry)
                .map_err(|error| AcceptError::Chain(Box::new(error)))?;
            let moves = entry.update().payload().moves();
            let main_evidence = moves
                .iter()
                .find(|moved| moved.name() == &main)
                .and_then(Move::evidence);
            for moved in moves {
                owners
                    .entry(moved.name().clone())
                    .or_insert_with(Vec::new)
                    .push(Owner {
                        main_evidence,
                        actor: entry.actor().clone(),
                        time: entry.time(),
                        commit: moved.new_commit(),
                    });
            }
        }
        Ok(Self {
            chain,
            entries,
            owners,
        })
    }

    /// The last entry, whose moves may not be made yet.
    fn last(&self) -> Option<&RecordEntry> {
        self.entries.last()
    }

    /// The write owner of the branch `name`: the last record entry of the name, or `None` if that
    /// entry deleted the branch. An entry of a purge that moved the branch does not
    /// count (STEMMA-384): the write ownership stays with the entry before it, whose lease runs
    /// from its own time, so the holder of a branch that a purge rewrote goes on working on it.
    /// A branch that the purge set and that had no commit before belongs to the entry of the
    /// purge. `is_purge` tells a purge statement from another evidence by its hash; it is asked
    /// only for an entry that moved `main` with an evidence.
    fn write_owner<E>(
        &self,
        name: &QualifiedName,
        mut is_purge: impl FnMut(StatementHash) -> Result<bool, E>,
    ) -> Result<Option<&Owner>, E> {
        let Some(owners) = self.owners.get(name) else {
            return Ok(None);
        };
        let mut owners = owners.iter().rev();
        let Some(mut owner) = owners.next().filter(|owner| owner.commit.is_some()) else {
            return Ok(None);
        };
        while owner.main_evidence.map_or(Ok(false), &mut is_purge)? {
            match owners.next() {
                Some(before) if before.commit.is_some() => owner = before,
                _ => break,
            }
        }
        Ok(Some(owner))
    }
}

/// Whether `hash` names a held purge statement.
fn names_purge(held: &[HeldStatement], hash: StatementHash) -> bool {
    held.iter()
        .any(|one| one.hash() == hash && matches!(one.statement().body(), Body::Purge(_)))
}

/// The held statements of the repository, read at most once per update and only where a rule
/// asks for them: for a move of `main` that the authorizer allowed, and for a branch with an
/// entry that moved `main` with an evidence, which may be a purge (STEMMA-384).
struct Held<'s> {
    statements: Option<&'s mut dyn StatementDestination>,
    last_entry: u64,
    read: Option<Vec<HeldStatement>>,
}

impl<'s> Held<'s> {
    fn new(statements: Option<&'s mut dyn StatementDestination>, last_entry: u64) -> Self {
        Self {
            statements,
            last_entry,
            read: None,
        }
    }

    /// The held statements; none without a destination.
    fn get(&mut self) -> Result<&[HeldStatement], AcceptError> {
        if self.read.is_none() {
            let held = match &mut self.statements {
                Some(statements) => statement::read_destination(&mut **statements, self.last_entry)
                    .map_err(|error| AcceptError::Statements(Box::new(error)))?,
                None => Vec::new(),
            };
            self.read = Some(held);
        }
        Ok(self.read.as_deref().unwrap_or_default())
    }
}

impl Repository {
    /// Accepts a ref update on a bare repository (ADR-025): checks it, writes the record entry
    /// with the signature of the hub, moves the references, and returns the entry, which is the
    /// receipt. All references of the update move, or none does, and only an accepted update is
    /// recorded.
    ///
    /// The operation is one call, and it takes the lock of the references itself, in the middle:
    ///
    /// - **Before the lock** it compares the address of the hub and the ID of the repository
    ///   with the payload. Nothing of the repository is read: the signature was checked when
    ///   the update was read, and everything else depends on state that only the lock holds
    ///   still.
    /// - **The lock** is held from then on without a proof, which opens no write. It becomes
    ///   the lock of a writer with the answer of the authorizer (ADR-002), which is asked under
    ///   it: for the update of this call after all its checks, and for an earlier update that
    ///   stopped before that one is completed.
    /// - **Under the lock** it reads the record, completes an update that stopped after its
    ///   entry, and checks that the references are where the record leaves them. Then it checks,
    ///   in this order: `previous` and `old` against the chain of every name, the names, the
    ///   connectivity of the new commits, the sender against the register at the tip of `main`
    ///   before the update, and for every reference the authorizer and the rule of its kind.
    ///   Then it writes the record entry with the signature of the hub, moves the references,
    ///   and returns the entry as the receipt.
    ///
    /// A refusal writes no entry and moves no reference of its update: the record holds
    /// accepted updates only. This version judges branches and tags:
    ///
    /// - **A branch.** Its write owner is the actor of the last record entry of its name. The
    ///   lease runs from the time of the hub in that entry, for the duration that the policy at
    ///   the tip of `main` names. Before its end another actor is refused; after it, whoever
    ///   stands in the register takes the branch. The write owner makes any move, and the entry
    ///   says whether it was a fast-forward. A name whose last entry deleted the branch has no
    ///   write owner. An entry of a purge that moved the branch does not count: the write owner
    ///   stays the actor of the entry before it, unless the branch had no commit before the
    ///   purge (STEMMA-384).
    /// - **A branch or a tag after a purge** (STEMMA-384). It is not set to a commit that reaches
    ///   a former tip of `main` (a value of `main` in the record) that the present `main` does not
    ///   reach, or a commit that a purge removed (STEMMA-399) ([`RefusalReason::Purged`]).
    /// - **A tag.** It is set and deleted by the authorizer, with the operations `tag` and
    ///   `untag`, and never moved from one commit to another (ADR-008).
    /// - **`main`.** It is set by the first push into an empty repository, whose pushed register
    ///   must hold the key of the update as an active key of an owner (ADR-024), and whose
    ///   pushed commit must hold a policy that can be used, and, in a namespace repository
    ///   ([`AcceptContext::with_namespace_repository`]), a namespace policy that can be read as
    ///   [`namespace`](Self::namespace) reads it ([`RefusalReason::BadPolicy`]). Every later
    ///   update of `main` goes through the gate on a hub (STEMMA-303): the authorizer for `push`,
    ///   and then the verdict about `main` that the local gate reaches as well. `M` must have the
    ///   single parent `T`, its evidence must name the opening of an open pull request that the
    ///   hub holds ([`AcceptContext::with_statements`]), and its tree must be the clean merge of
    ///   the head onto `T`; the level, the checks, the approvals, and the bounds are counted over
    ///   the held statements in the order of the hub, by the register and the policy of `T` and
    ///   the policies of the context. A deletion of `main` is refused as
    ///   [`RefusalReason::Gate`], every verdict as [`RefusalReason::Verdict`]. The first version
    ///   computes the verdict under the lock. In a namespace repository the merge must also set
    ///   a namespace that can be read, or the verdict is
    ///   [`GateRefusal::Unusable`](crate::protocol::refusal::GateRefusal::Unusable).
    /// - **A purge of `main`** (STEMMA-310). The one exception to the gate: the evidence names a
    ///   purge statement that the hub holds ([`accept_statement`](Self::accept_statement)). The
    ///   sender is a human owner by the register of `T` and signed the statement, the statement
    ///   names the old and the new commit of the move and was named by no entry before, the
    ///   register and the policy of the new tip can be used (in a namespace repository also its
    ///   namespace), that register holds the sender as an owner, and no tag and no branch other
    ///   than `main` that stays after the update reaches a commit that the purge removes from
    ///   `main`. Every refusal is [`RefusalReason::Purge`]. For a branch whose commit before the
    ///   update reaches such a commit, the update of an accepted purge asks for no write
    ///   ownership (STEMMA-384). The owners that a namespace demands are asked as for every
    ///   move of `main`, and the entry then names the namespace policy; it names no policy of
    ///   `T`. From the entry on, a statement that lies before it and names a commit that reaches
    ///   a commit that the purge removed no longer counts.
    ///
    /// The operation demands nothing from the sender that only a clone has: no operation log, no
    /// anchor, and no ID of a log (ADR-025). It reads the whole record under the lock; the
    /// trigger for keeping its state between two calls is the measured holding time of the lock.
    ///
    /// The objects that the update names were uploaded before
    /// ([`receive_objects`](Self::receive_objects)); the call checks their connectivity under
    /// the lock. It takes the lock of the references itself and never waits for it.
    ///
    /// An update that stopped after its entry and before its last move, because the process
    /// ended or the storage failed, is completed by the next call for the repository, before
    /// that call judges its own update.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Stale`] if a reference of the update does not name the last record entry
    /// of its name and the commit that this entry left, with every such reference and its state,
    /// and [`AcceptError::Refused`] with the typed reason if the update names another hub or
    /// another repository, the register does not hold its key, the repository has no `main` and
    /// the update does not set it, or a reference is refused. Both are answered to the sender
    /// ([`AcceptError::answer`]).
    ///
    /// Every other error is a failure of the hub: [`AcceptError::NotBare`] for a repository with
    /// a working copy, [`AcceptError::Refs`] if the lock is held ([`RefError::Locked`]) or the
    /// references cannot be read, [`AcceptError::RecordIo`], [`AcceptError::Record`],
    /// [`AcceptError::Chain`], and [`AcceptError::Diverged`] for a record that cannot be read
    /// or written, is damaged, or does not agree with the references,
    /// [`AcceptError::Register`] if the store cannot return the register that counts, or if
    /// the register at the tip of `main` is not
    /// valid, or is not there, [`AcceptError::Policy`], [`AcceptError::Connectivity`], and
    /// [`AcceptError::History`] if the store fails, [`AcceptError::LastEntry`] if an earlier
    /// update that stopped cannot be completed, [`AcceptError::Write`] if the signer fails, the
    /// time of the hub lies before the time of the last entry, or the record is full, and
    /// [`AcceptError::NotCompleted`] if the entry is written and a reference did not move.
    /// [`AcceptError::Statements`] if the held statements cannot be read or are damaged, and
    /// [`AcceptError::Verdict`] if the store fails under the verdict about `main`.
    pub fn accept_ref_update(
        &self,
        update: &RefUpdate,
        context: AcceptContext<'_>,
    ) -> Result<RecordEntry, AcceptError> {
        self.accept_ref_update_with(update, context, &AllowAll)
    }

    /// [`accept_ref_update`](Self::accept_ref_update) with one more authorizer, which is asked
    /// beside the one of the register and can only refuse more. The tests pass one that denies.
    pub(crate) fn accept_ref_update_with(
        &self,
        update: &RefUpdate,
        mut context: AcceptContext<'_>,
        also: &dyn Authorizer,
    ) -> Result<RecordEntry, AcceptError> {
        if !self.is_bare() {
            return Err(AcceptError::NotBare {
                path: self.path().to_path_buf(),
            });
        }
        let payload = update.payload();
        if payload.hub() != context.hub {
            return Err(Refused::Hub {
                called: context.hub.clone(),
            }
            .into());
        }
        if payload.repository() != context.repository {
            return Err(Refused::Repository {
                id: context.repository,
            }
            .into());
        }
        // Nothing but the form was judged so far. The lock is held from here on, and it opens
        // a write only with the answer of the authorizer (ADR-002), which is asked under it.
        let mut lock = Lock::new(self.refs_store().lock_held()?);

        let mut record = Record::read(context.record, context.repository)?;
        if let Some(last) = record.last() {
            self.complete(&mut lock, last)?;
        }
        self.require_agreement(&record)?;
        match record.chain.check(update) {
            Ok(()) => {}
            Err(ChainError::Stale(stale)) => return Err(AcceptError::Stale(stale)),
            Err(error) => return Err(AcceptError::Chain(Box::new(error))),
        }

        let moves = payload.moves();
        let mut refused = self.refused_names(moves)?;
        for moved in moves {
            let Some(new) = moved.new_commit() else {
                continue;
            };
            if refused.contains_key(moved.name()) {
                continue;
            }
            match self.check_connectivity(&[new]) {
                Ok(()) => {}
                Err(error) if error.is_incomplete() => {
                    let reason = RefusalReason::Incomplete(Reason::from_message(&error));
                    refused.insert(moved.name().clone(), reason);
                }
                Err(error) => return Err(AcceptError::Connectivity(Box::new(error))),
            }
        }
        let main = main_reference();
        let main_tip = self.main_tip()?;
        if main_tip.is_none() && refused.contains_key(&main) {
            // The register of the first push lies in the commit that is refused.
            return Err(all_refused(refused));
        }
        let sender = self.sender_of(update, main_tip)?;
        #[cfg(test)]
        let check_founding = !context.unchecked_founding;
        #[cfg(not(test))]
        let check_founding = true;
        if sender.first && check_founding {
            // The founding commit (STEMMA-367): every later move of `main` reads the policy of
            // the tip, and every repository of a namespace the namespace that its namespace
            // repository sets.
            if let Some(reason) = self.founding_refused(&sender, context.namespace_repository)? {
                return Err(one_refused(&main, RefusalReason::BadPolicy(reason)));
            }
        }
        let identity = Identity::of(sender.verified.actor());
        let further: Vec<Policy> = context
            .namespace
            .map(|namespace| vec![namespace.policy().clone()])
            .unwrap_or_default();
        let mut policies = Vec::new();
        let mut proof = None;
        let mut held = Held::new(context.statements.take(), record.chain.last_number());
        // A purge moves or deletes a branch that reaches the old history past its lease
        // (STEMMA-384). The branches are found before the loop, as a branch may come before
        // `main` in the update.
        let mut removal = None;
        let mut exempt = BTreeSet::new();
        if let Some(moved) = moves.iter().find(|moved| moved.name() == &main) {
            if !sender.first && !refused.contains_key(&main) && sender.ask(moved, also).is_ok() {
                if let Some(purge) = purge::purge_in(moves, held.get()?) {
                    let found = purge::Removal::of(self.objects(), purge)?;
                    exempt = found.exempt(self.objects(), moves)?;
                    removal = Some(found);
                }
            }
        }
        let mut former = None;
        // Whether the update is an accepted purge of `main`, whose files are written below.
        let mut purged = false;
        for moved in moves {
            if refused.contains_key(moved.name()) {
                continue;
            }
            let verdict = match sender.ask(moved, also) {
                Ok(allowed) if moved.name() == &main && !sender.first => {
                    let held = held.get()?;
                    // The purge of `main` on a hub (STEMMA-310): the evidence names a held
                    // purge statement, and the move goes past the gate.
                    if let Some(purge) = purge::purge_of(moved, held) {
                        let verdict = self.purge_on_hub(
                            purge,
                            &sender,
                            &record,
                            moves,
                            context.namespace_repository,
                            removal.as_ref(),
                        )?;
                        if verdict.is_ok() {
                            proof = Some(allowed);
                            purged = true;
                        }
                        verdict.map(|()| None)
                    } else {
                        let state = main::HubState {
                            tip: sender.register,
                            record: &record,
                            held,
                            register: sender.register_of(),
                            policies: &further,
                            now: context.time,
                            namespace_repository: context.namespace_repository,
                            heads: None,
                        };
                        let verdict = self.gate_on_hub(moved, &state)?;
                        if verdict.is_ok() {
                            proof = Some(allowed);
                        }
                        // The verdict rests on the policy of `T`.
                        verdict.map(|()| Some(sender.register))
                    }
                }
                Ok(allowed) => {
                    proof = Some(allowed);
                    // The removed history does not come back (STEMMA-384).
                    let back = match moved.new_commit().filter(|_| moved.name() != &main) {
                        Some(new) => self.former_tip_reached(
                            held.get()?,
                            &record.entries,
                            main_tip,
                            new,
                            &mut former,
                        )?,
                        None => None,
                    };
                    match back {
                        Some(tip) => Err(RefusalReason::Purged(tip)),
                        None if exempt.contains(moved.name()) => Ok(None),
                        None => self.write_ownership(
                            moved,
                            &record,
                            &mut held,
                            &sender,
                            &identity,
                            context.time,
                        )?,
                    }
                }
                Err(reason) => Err(reason),
            };
            // The owners that the namespace demands stand in the register of every new commit
            // of `main`, the first push included (ADR-027).
            let verdict = match (verdict, context.namespace) {
                (Ok(policy), Some(namespace)) if moved.name() == &main => {
                    self.namespace_owners(namespace, moved, &sender)?.map(|()| {
                        policies.extend(policy);
                        Some(namespace.commit())
                    })
                }
                (verdict, _) => verdict,
            };
            match verdict {
                Ok(policy) => policies.extend(policy),
                Err(reason) => {
                    refused.insert(moved.name().clone(), reason);
                }
            }
        }
        if refused.contains_key(&main) {
            // Only the update of an accepted purge passes a lease: where the purge is refused,
            // the branches that it would have moved are judged by their ordinary rule as well.
            for moved in moves.iter().filter(|moved| exempt.contains(moved.name())) {
                if refused.contains_key(moved.name()) {
                    continue;
                }
                let verdict = self.write_ownership(
                    moved,
                    &record,
                    &mut held,
                    &sender,
                    &identity,
                    context.time,
                )?;
                if let Err(reason) = verdict {
                    refused.insert(moved.name().clone(), reason);
                }
            }
        }
        let allowed = match proof {
            Some(allowed) if refused.is_empty() => allowed,
            // An update names at least one reference, so one that names none that is refused
            // was allowed for every one of them.
            _ => return Err(all_refused(refused)),
        };
        policies.dedup();

        let mut fast_forward = BTreeSet::new();
        for moved in moves {
            if let (Some(old), Some(new)) = (moved.old_commit(), moved.new_commit()) {
                let bases = merge_bases(self.objects(), old, new)
                    .map_err(|error| AcceptError::History(Box::new(error)))?;
                if bases == [old] {
                    fast_forward.insert(moved.name().clone());
                }
            }
        }
        let acceptance = Acceptance {
            time: context.time,
            register: sender.register,
            policies,
            fast_forward,
            actor: identity,
        };
        // The entry is built in memory and handed to the destination whole, so the destination
        // makes it durable in one step, before the first reference moves.
        let mut bytes = Vec::new();
        let entry = record
            .chain
            .append(update, acceptance, context.signer, &mut bytes)
            .map_err(|error| AcceptError::Write(Box::new(error)))?;
        let writer = lock.writer(&allowed);
        if purged {
            // What the purge removed and voids is fixed while the store holds the old history,
            // before the entry is written (STEMMA-399).
            let held = held.get()?;
            let read;
            let removal = match &removal {
                Some(removal) => removal,
                None => {
                    let purge = purge::purge_in(moves, held)
                        .expect("an accepted purge names the move of `main`");
                    read = purge::Removal::of(self.objects(), purge)?;
                    &read
                }
            };
            self.fix_purge(writer, held, &entry, removal, &Live::of_hub(self))
                .map_err(StatementError::into_accept)?;
        }
        context
            .record
            .append(&bytes)
            .map_err(|source| AcceptError::RecordIo {
                step: RecordStep::Append,
                source,
            })?;
        match self.move_references(writer, update) {
            Ok(()) => Ok(entry),
            Err(source) => Err(AcceptError::NotCompleted {
                receipt: Box::new(entry),
                source: Box::new(source),
            }),
        }
    }

    // The namespace policy (ADR-027, STEMMA-311).

    /// Whether the register of the new commit of `main` holds every owner that `namespace`
    /// demands: the register of the first push, which the sender was read from, or the register
    /// of the merge `M` or of the new tip of a purge, which the gate or the check of the purge
    /// found usable.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Register`] if the register of the new commit cannot be read from the store.
    fn namespace_owners(
        &self,
        namespace: &Namespace,
        moved: &Move,
        sender: &Sender,
    ) -> Result<Result<(), RefusalReason>, AcceptError> {
        if namespace.owners().is_empty() {
            return Ok(Ok(()));
        }
        let read;
        let register = if sender.first {
            sender.register_of()
        } else {
            let Some(merged) = moved.new_commit() else {
                return Ok(Err(RefusalReason::Gate));
            };
            // The gate and the check of a purge refused a new commit without a usable register
            // before (`usable`), so a
            // failure here is one of the store.
            read = Register::at_commit(self.objects(), &merged)
                .map_err(|error| AcceptError::Register(Box::new(error)))?
                .ok_or_else(|| AcceptError::Register(Box::new(ModeError::RegisterMissing)))?;
            &read
        };
        Ok(match namespace.missing_owner(register) {
            Some(owner) => Err(RefusalReason::NamespaceOwner(owner.identity().clone())),
            None => Ok(()),
        })
    }

    // The founding commit (STEMMA-367).

    /// Why the commit of a first push cannot found the repository on a hub, or `None` if it
    /// can: its policy cannot be used, or, in a namespace repository (`namespace`), it sets no
    /// namespace that can be read. Its register was read before ([`sender_of`](Self::sender_of)).
    ///
    /// # Errors
    ///
    /// [`AcceptError::Policy`] and [`AcceptError::Namespace`] if the store fails.
    fn founding_refused(
        &self,
        sender: &Sender,
        namespace: bool,
    ) -> Result<Option<Reason>, AcceptError> {
        if let Err(reason) = self.policy_usable(&sender.register)? {
            return Ok(Some(reason));
        }
        if namespace {
            if let Err(reason) = self.namespace_usable(&sender.register, "the commit")? {
                return Ok(Some(reason));
            }
        }
        Ok(None)
    }

    /// The tip of `main`, or `None` in a repository that no first push has reached.
    fn main_tip(&self) -> Result<Option<CommitId>, AcceptError> {
        let main = BranchName::try_new(TARGET).expect("`main` is a branch name");
        Ok(self.refs().branch(&main)?)
    }

    /// Who sends the update: the entry of the register at the tip of `main` that holds its key
    /// as an active key, or, without a `main`, the owner in the register of the commit that the
    /// update sets `main` to (ADR-024). The connectivity of that commit was checked before,
    /// because its register is read.
    fn sender_of(
        &self,
        update: &RefUpdate,
        main_tip: Option<CommitId>,
    ) -> Result<Sender, AcceptError> {
        let unreadable = |error: ModeError| AcceptError::Register(Box::new(error));
        if let Some(tip) = main_tip {
            // A hub holds enforcing repositories only, so a `main` without a register is no
            // state that an accepted update left.
            let register = Register::at_commit(self.objects(), &tip)
                .map_err(unreadable)?
                .ok_or_else(|| unreadable(ModeError::RegisterMissing))?;
            let verified = register
                .verify_ref_update(update)
                .ok_or(Refused::Key { register: tip })?;
            return Ok(Sender {
                register: tip,
                first: false,
                mode: Mode::Enforcing(register),
                verified,
            });
        }
        let main = main_reference();
        let pushed = update
            .payload()
            .moves()
            .iter()
            .find(|moved| moved.name() == &main)
            .and_then(Move::new_commit)
            .ok_or(Refused::NoMain)?;
        let incomplete = |error: &dyn fmt::Display| {
            one_refused(
                &main,
                RefusalReason::Incomplete(Reason::from_message(error)),
            )
        };
        // The connectivity check passes a commit that records an open conflict, which `main` never
        // holds (ADR-019) and which has no one tree to read a register from.
        match self.objects().get_any_commit(&pushed) {
            Ok(Some(AnyCommit::Commit2(_))) => {
                let reason = Reason::from_message(&"the commit records an open conflict");
                return Err(one_refused(&main, RefusalReason::BadRegister(reason)));
            }
            Ok(_) => {}
            Err(error) => return Err(unreadable(ModeError::Store(error))),
        }
        let register = match Register::at_commit(self.objects(), &pushed) {
            Ok(Some(register)) => register,
            Ok(None) => return Err(one_refused(&main, RefusalReason::NoRegister)),
            Err(error @ ModeError::Missing) => return Err(incomplete(&error)),
            Err(
                error @ (ModeError::Parse(_) | ModeError::NotRegisterFile | ModeError::Conflicted),
            ) => {
                let reason = RefusalReason::BadRegister(Reason::from_message(&error));
                return Err(one_refused(&main, reason));
            }
            Err(error) => return Err(unreadable(error)),
        };
        let verified = register
            .verify_ref_update(update)
            .filter(|verified| register.is_owner(verified.actor()))
            .ok_or_else(|| one_refused(&main, RefusalReason::NotOwner))?;
        Ok(Sender {
            register: pushed,
            first: true,
            mode: Mode::Enforcing(register),
            verified,
        })
    }

    /// The references of an update whose names cannot be used, each with the reason: a new name
    /// with a reserved prefix, and a new name that another reference holds, in the store or in
    /// the update itself.
    fn refused_names(
        &self,
        moves: &[Move],
    ) -> Result<BTreeMap<QualifiedName, RefusalReason>, AcceptError> {
        let mut refused = BTreeMap::new();
        for (index, moved) in moves.iter().enumerate() {
            let name = moved.name();
            let created = moved.old_commit().is_none();
            if !created {
                continue;
            }
            match self.refs_store().recorded(name.kind(), name.name()) {
                Ok(_) => {}
                Err(error @ RefError::Conflict { .. }) => {
                    // What is in the way is a reference or a directory of them, so it has a
                    // name; anything else in the directories of the references is damage.
                    let with = match &error {
                        RefError::Conflict { with, .. } => with.parse::<BranchName>().ok(),
                        _ => None,
                    };
                    let Some(with) = with else {
                        return Err(error.into());
                    };
                    refused.insert(name.clone(), RefusalReason::Conflict(with));
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            if require_unreserved(name.name().clone()).is_err() {
                refused.insert(name.clone(), RefusalReason::Reserved);
                continue;
            }
            // Two names of one update can stand in each other's way without a file in the
            // store: the later one is refused, so the entry never names a move that cannot be
            // made.
            let before = moves[..index].iter().find(|before| {
                before.name().kind() == name.kind()
                    && before.new_commit().is_some()
                    && in_the_way(before.name().name(), name.name())
            });
            if let Some(before) = before {
                let reason = RefusalReason::Conflict(before.name().name().clone());
                refused.insert(name.clone(), reason);
            }
        }
        Ok(refused)
    }

    /// The rule of the write ownership for the move of one reference (ADR-025). A tag and
    /// `main` have none. Returns the commit of the policy if the verdict rests on one: the
    /// duration of a lease that has ended. The inner error is the refusal of the reference.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Policy`] if the policy cannot be read from the store. A policy that is
    /// missing, no file, or not valid is a refusal ([`RefusalReason::Policy`]): the sender can
    /// read the same commit and see it.
    fn write_ownership(
        &self,
        moved: &Move,
        record: &Record,
        held: &mut Held<'_>,
        sender: &Sender,
        identity: &Identity,
        now: i64,
    ) -> Result<Result<Option<CommitId>, RefusalReason>, AcceptError> {
        if moved.name().kind() != RefKind::Branch {
            return Ok(Ok(None));
        }
        let owner = match record.write_owner(moved.name(), |hash| {
            held.get().map(|held| names_purge(held, hash))
        })? {
            Some(owner) if &owner.actor != identity => owner,
            _ => return Ok(Ok(None)),
        };
        let policy = match self.policy_at(&sender.register, true) {
            Ok(policy) => policy,
            Err(
                error @ (PolicyError::Missing
                | PolicyError::NotAFile
                | PolicyError::Conflicted
                | PolicyError::Invalid(_)),
            ) => return Ok(Err(RefusalReason::Policy(Reason::from_message(&error)))),
            Err(error) => {
                return Err(AcceptError::Policy {
                    damaged: self.policy_is_damaged(&sender.register),
                    source: Box::new(error),
                })
            }
        };
        let expires = lease::expiry(owner.time, policy.lease_minutes());
        if now < expires {
            return Ok(Err(RefusalReason::Leased {
                holder: owner.actor.clone(),
                expires,
            }));
        }
        Ok(Ok(Some(sender.register)))
    }

    /// Completes the moves of the last entry of the record, if its update stopped between the
    /// entry and its last move (ADR-025). A reference of the entry is at its new value already,
    /// or still at its old one; then the moves are made again, which changes only the
    /// references that did not move.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Diverged`] for a reference that is at neither value: no stop of this
    /// operation leaves it there.
    fn complete(&self, lock: &mut Lock, last: &RecordEntry) -> Result<(), AcceptError> {
        let mut stopped = false;
        for moved in last.update().payload().moves() {
            let name = moved.name();
            let found = match self.refs_store().recorded(name.kind(), name.name()) {
                Ok(found) => found,
                // The name was free when the entry was written, so what holds it came later,
                // past this operation. It is in the way of a reference that the entry sets.
                Err(RefError::Conflict { .. }) if moved.new_commit().is_some() => {
                    return Err(AcceptError::Diverged {
                        name: name.clone(),
                        recorded: moved.new_commit(),
                        found: None,
                    });
                }
                Err(RefError::Conflict { .. }) => None,
                Err(error) => return Err(error.into()),
            };
            if found == moved.new_commit() {
                continue;
            }
            if found != moved.old_commit() {
                return Err(AcceptError::Diverged {
                    name: name.clone(),
                    recorded: moved.new_commit(),
                    found,
                });
            }
            stopped = true;
        }
        if stopped {
            let allowed = self.allowed_again(last)?;
            self.move_references(lock.writer(&allowed), last.update())?;
        }
        Ok(())
    }

    /// The proof for the moves of an entry that is in the record: the question to the
    /// authorizer that was asked when the update was accepted, asked again by the register that
    /// the entry names. The lock opens for a write with a proof only (ADR-002), and the proof of
    /// the call that wrote the entry ended with that call.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Register`] if the store cannot return the register of the entry, and
    /// [`AcceptError::LastEntry`] if that register does not allow the moves (see there).
    fn allowed_again(&self, last: &RecordEntry) -> Result<Allowed, AcceptError> {
        let unstanding = || AcceptError::LastEntry {
            number: last.number(),
        };
        let register = Register::at_commit(self.objects(), &last.register())
            .map_err(|error| AcceptError::Register(Box::new(error)))?
            .ok_or_else(unstanding)?;
        let verified = register
            .verify_ref_update(last.update())
            .filter(|verified| &Identity::of(verified.actor()) == last.actor())
            .ok_or_else(unstanding)?;
        let sender = Sender {
            register: last.register(),
            first: false,
            mode: Mode::Enforcing(register),
            verified,
        };
        let mut proof = None;
        for moved in last.update().payload().moves() {
            proof = Some(sender.ask(moved, &AllowAll).map_err(|_| unstanding())?);
        }
        proof.ok_or_else(unstanding)
    }

    /// Checks that the branches and the tags are where the record leaves them: every reference
    /// of the store is the commit of the last entry of its name, and every name that the record
    /// leaves at a commit is a reference. The record is the order of the hub, so an update is
    /// judged only on a store that agrees with it.
    fn require_agreement(&self, record: &Record) -> Result<(), AcceptError> {
        self.agreement(record, false).map(|_| ())
    }

    /// The branches and tags with their commits, as the references hold them.
    fn found_references(&self) -> Result<BTreeMap<QualifiedName, CommitId>, AcceptError> {
        let refs = self.refs();
        let branches = refs
            .branches()?
            .into_iter()
            .map(|found| (RefKind::Branch, found));
        let tags = refs.tags()?.into_iter().map(|found| (RefKind::Tag, found));
        Ok(branches
            .chain(tags)
            .map(|(kind, (name, commit))| (QualifiedName::new(kind, name), commit))
            .collect())
    }

    /// The references as the record leaves them, after the check that the references agree
    /// with it: each name stands where its last entry set it. With `pending`, a name of the last
    /// entry may also stand where that entry found it, as a reader without the lock finds the
    /// moves of an update that has written its entry and not moved yet; the record counts then.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Diverged`] for a reference that stands elsewhere, and the error of the
    /// references if they cannot be read.
    fn agreement(
        &self,
        record: &Record,
        pending: bool,
    ) -> Result<BTreeMap<QualifiedName, CommitId>, AcceptError> {
        let found = self.found_references()?;
        let recorded: BTreeMap<QualifiedName, CommitId> = record
            .owners
            .iter()
            .filter_map(|(name, owners)| {
                owners
                    .last()
                    .and_then(|owner| owner.commit)
                    .map(|commit| (name.clone(), commit))
            })
            .collect();
        let last = record.last().filter(|_| pending);
        let names: BTreeSet<&QualifiedName> = found.keys().chain(recorded.keys()).collect();
        for name in names {
            let recorded = recorded.get(name).copied();
            let found = found.get(name).copied();
            if found == recorded {
                continue;
            }
            let not_moved_yet = last.is_some_and(|entry| {
                entry.update().payload().moves().iter().any(|moved| {
                    moved.name() == name
                        && moved.new_commit() == recorded
                        && moved.old_commit() == found
                })
            });
            if !not_moved_yet {
                return Err(AcceptError::Diverged {
                    name: name.clone(),
                    recorded,
                    found,
                });
            }
        }
        Ok(recorded)
    }

    /// Whether a policy that could not be read is damage of the store: the commit, its tree, or
    /// the file of the policy is missing or not in canonical form. The error of the policy
    /// carries text only, so the objects are read once more, and only what that read finds
    /// counts as damage. A failure of the storage is none, and neither is a read that succeeds
    /// now: the first failure was then one of the storage that passed.
    fn policy_is_damaged(&self, tip: &CommitId) -> bool {
        self.file_is_damaged(tip, crate::policy::FILE_NAME)
    }

    /// Whether the store is damaged on the way from `tip` to the file `name` in its root, as
    /// [`policy_is_damaged`](Self::policy_is_damaged) tells it for the policy file.
    pub(super) fn file_is_damaged(&self, tip: &CommitId, name: &str) -> bool {
        let store = self.objects();
        let damage =
            |error: &ReadError| !matches!(error.store_error(), Some(StoreError::Io { .. }));
        // A `commit2` is read as the policy is: every tree of its sum is on the way.
        let commit = match store.get_any_commit(tip) {
            Ok(Some(commit)) => commit,
            Ok(None) => return true,
            Err(error) => return damage(&error),
        };
        commit.tree_sum().terms().iter().any(|tree| {
            let tree = match store.get_tree(tree) {
                Ok(Some(tree)) => tree,
                Ok(None) => return true,
                Err(error) => return damage(&error),
            };
            let Some(entry) = tree.entries().iter().find(|entry| entry.name() == name) else {
                // The first read found a file of the policy here, or none in this tree.
                return false;
            };
            match store.get(&entry.id()) {
                Ok(Some(_)) | Err(StoreError::Io { .. }) => false,
                Ok(None) | Err(_) => true,
            }
        })
    }

    /// Makes the references agree with an update whose entry is in the record: the moves of an
    /// accepted update, and the completion of one that stopped. The deletions come first. No
    /// accepted update needs that order today, because a new name that a reference of the store
    /// holds is refused even if the same update deletes that reference; the order keeps the
    /// moves right if that rule is ever relaxed.
    fn move_references(&self, lock: &WriteLock, update: &RefUpdate) -> Result<(), RefError> {
        let moves = update.payload().moves();
        let deletions = moves.iter().filter(|moved| moved.new_commit().is_none());
        let others = moves.iter().filter(|moved| moved.new_commit().is_some());
        for moved in deletions.chain(others) {
            let name = moved.name();
            self.refs_store().set_recorded(
                lock,
                name.kind(),
                name.name(),
                moved.new_commit(),
                self.objects(),
            )?;
        }
        Ok(())
    }
}

// The second entry of the accepting operation, for a signed statement (STEMMA-299).
mod statement;

// The gate on a hub (STEMMA-303).
mod main;

// The purge of `main` on a hub (STEMMA-310).
mod purge;

// What a purge removed, fixed on the hub (STEMMA-399).
mod voided;

use statement::Live;

pub use statement::{
    held_in, last_visibility, record_in, statements_of_open_pulls, RangeError, ReadAccess,
    StatementDestination, StatementError,
};
// The fetch of the statements of a hub (STEMMA-325).
pub(super) use statement::{selection_of_fetch, ReceivedError};
// The purges that a fetch recognizes, and the void statements of a clone (STEMMA-386).
pub(super) use statement::{
    cuts, names_outside, reached_from_all, reached_until_gap, reached_until_gap_below,
    reaches_past, Reach,
};

// The preview of the verdict about `main` (ADR-031, STEMMA-452).
mod preview;

pub use preview::{MainPreview, PreviewContext, PreviewError};

// The anchors of a log (ADR-026, STEMMA-300).
mod anchor;

pub use anchor::{anchors_in, AnchorDestination, AnchorError};

#[cfg(test)]
mod tests;
