//! What a caller can do about a failure (ADR-018).
//!
//! The errors of the crate wrap each other, and `Display` prints the wrapped message, so
//! [`std::error::Error::source`] leaves the wrapped error out. A caller that wants to know whether
//! a lock was held cannot walk that chain. [`Classify::kind`] looks through the wrappers and
//! names the one cause that decides what the caller does next.
//!
//! Every `match` here lists all variants and has no wildcard arm. A new variant of an error does
//! not compile until it is classified, so a lock or damage cannot fall back to
//! [`FailureKind::Other`] unnoticed.

use crate::history::HistoryError;
use crate::index::WriteTreeError;
use crate::merge::MergeError;
use crate::oplog::OpLogError;
use crate::refs::RefError;
use crate::repository::{
    ApplyPurgeError, CheckoutError, CommitError, DiffError, FollowPurgeError, InitError,
    JournalError, MergeBranchError, OpenError, PurgeError, PurgeFailure, RebaseError, RestoreError,
    RevisionError, RewriteError, SnapshotError, StatusError, SwitchError, TrackError,
    UnfollowedError, UpdateError, WorktreeError,
};
use crate::store::{ReadError, StoreError};
use crate::verify::VerifyError;

/// The kind of a failure, as far as a caller acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Another writer holds a lock, or won every race the writer tried. A later call can
    /// succeed. The lock error itself writes nothing, but the call may have left an entry for a move
    /// that did not happen, or the entry of the snapshot that came first.
    Locked,
    /// The repository is damaged: the log has a gap or a wrong number, the chain does not hold, or
    /// a file or object is not in canonical form. A retry does not help.
    Damaged,
    /// Every other failure.
    Other,
}

/// An error that can say what kind of failure it is.
pub trait Classify {
    /// The kind of the failure, looking through the errors that wrap the cause.
    fn kind(&self) -> FailureKind;
}

impl Classify for StoreError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Corrupt { .. } => FailureKind::Damaged,
            // Like `RefError::MissingCommit`, the variant also stands for an object that the caller
            // named with the wrong kind, which is an argument error.
            Self::Io { .. } | Self::KindMismatch { .. } => FailureKind::Other,
        }
    }
}

impl Classify for OpenError {
    fn kind(&self) -> FailureKind {
        match self {
            // The file is there but not in canonical form.
            Self::MalformedFormat { .. }
            | Self::MalformedPointer { .. }
            | Self::MalformedBareMarker { .. }
            // A marker beside a version that knows no bare repository: no writer made that.
            | Self::BareFormat { .. } => FailureKind::Damaged,
            // A missing `format`, one that is not a regular file or not shown to be ours, another
            // version, and a `.stemma` that is not a directory are not a form the code wrote, but
            // the caller cannot tell them from a wrong directory or a newer program, so they stay
            // with the other failures.
            Self::NotARepository { .. }
            | Self::NoRepositoryAbove { .. }
            | Self::Missing { .. }
            | Self::NotADirectoryToStartIn { .. }
            | Self::NotUtf8 { .. }
            | Self::OtherOwner { .. }
            | Self::AtVolumeRoot { .. }
            | Self::ReparsePoint { .. }
            | Self::NotADirectory { .. }
            | Self::MissingWorktreeState { .. }
            | Self::WorktreeMoved { .. }
            | Self::MissingFormat { .. }
            | Self::FormatNotRegular { .. }
            | Self::FormatOwner { .. }
            | Self::FormatShared { .. }
            | Self::Changed { .. }
            | Self::UnsupportedFormat { .. }
            // A bare repository where one with a working copy was asked for, and the other way
            // round, is a wrong directory or a wrong call. That holds also for a marker that
            // someone put beside a working copy or into the shared directory of a linked
            // worktree: the code cannot tell that state from a wrong directory.
            | Self::Bare { .. }
            | Self::NotBare { .. }
            | Self::Io { .. } => FailureKind::Other,
        }
    }
}

impl Classify for InitError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Log(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Leftover { error, .. } => error.kind(),
            Self::Denied { .. }
            | Self::AlreadyExists { .. }
            | Self::ReservedName(_)
            | Self::Io { .. }
            | Self::NotDurable { .. }
            | Self::ChangeId(_) => FailureKind::Other,
        }
    }
}

impl<L> Classify for VerifyError<L> {
    fn kind(&self) -> FailureKind {
        match self {
            // An object that a tree, commit or index names is not in the store.
            Self::Missing { .. } => FailureKind::Damaged,
            Self::Store { source, .. } => source.kind(),
        }
    }
}

impl Classify for RefError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Locked { .. } => FailureKind::Locked,
            Self::Corrupt { .. } => FailureKind::Damaged,
            Self::Store(error) => error.kind(),
            // A branch, HEAD, or the working-copy commit that moved is the caller's stale view, not
            // a held lock: the caller reads again and decides (ADR-018 keeps "a moved branch" at
            // 1). `StaleHead` and `StaleWorkingCopy` are the same case for HEAD and the
            // working-copy commit.
            // A tag that was deleted, or deleted and set again, since the caller looked is the
            // same stale view.
            Self::Stale { .. }
            | Self::StaleTag { .. }
            | Self::StaleHead { .. }
            | Self::StaleWorkingCopy { .. } => FailureKind::Other,
            // A tag that exists is a name that is taken; it never moves, so there is nothing to
            // read again and retry.
            Self::TagExists { .. } => FailureKind::Other,
            // A name that is taken, the branch of HEAD or of another worktree, and a worktree that
            // does not exist: the caller picks another name or switches that HEAD first, so a
            // retry of the same call does not help.
            Self::BranchExists { .. }
            | Self::HeadBranch { .. }
            | Self::CheckedOut { .. }
            | Self::NoSuchWorktree { .. } => FailureKind::Other,
            // A pointer that a purge moves is at neither of its journal values. A person has to
            // look at it, but the variant also stands for a plain race after a lock removed by
            // hand, so it is not called damage here; `purge --resume` says what to do.
            Self::PurgeStale { .. } => FailureKind::Other,
            // The variant cannot tell a commit that the caller named (an argument error) from one
            // that the log or a pointer names (damage), so it stays 1 in both.
            Self::MissingCommit(_) | Self::NotACommit { .. } => FailureKind::Other,
            Self::PurgePending { .. }
            | Self::Io { .. }
            | Self::Conflict { .. }
            | Self::RemoteConflict { .. }
            | Self::NotFlushed { .. }
            | Self::NoHead { .. }
            | Self::NoWorkingCopy { .. } => FailureKind::Other,
            // A bare repository is whole; the call asked it for what it does not have.
            Self::Bare { .. } => FailureKind::Other,
        }
    }
}

impl Classify for OpLogError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Contended { .. } => FailureKind::Locked,
            Self::Corrupt { .. }
            | Self::WrongNumber { .. }
            | Self::Gap { .. }
            | Self::TipAhead { .. }
            | Self::BadTip { .. }
            | Self::TipMismatch { .. }
            | Self::TipMissing { .. }
            | Self::TipBehind { .. }
            | Self::ChainBroken { .. }
            | Self::UnchainedAfterChain { .. }
            | Self::UnexpectedFile { .. }
            | Self::UnlistedStub { .. } => FailureKind::Damaged,
            Self::Predecessor { source, .. } | Self::PurgeIncomplete { source, .. } => {
                source.kind()
            }
            Self::Io { .. }
            | Self::Missing { .. }
            | Self::Full
            | Self::NotFlushed { .. }
            | Self::EntryTooLarge { .. }
            | Self::Entry(_)
            | Self::NotListed { .. }
            | Self::NotAChange { .. }
            | Self::PurgeNotFlushed { .. } => FailureKind::Other,
        }
    }
}

impl Classify for UpdateError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::MoveFailed { source, .. }
            | Self::PartlyMoved { source, .. }
            | Self::NotDurable { source, .. } => source.kind(),
            Self::Denied { .. } | Self::ReservedName(_) => FailureKind::Other,
        }
    }
}

impl Classify for RevisionError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::NoSuchBranch(_) | Self::NoSuchCommit(_) | Self::Name(_) => FailureKind::Other,
        }
    }
}

impl Classify for WriteTreeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Store(error) => error.kind(),
            Self::Verify(error) => error.kind(),
            Self::Tree(_) => FailureKind::Other,
        }
    }
}

impl Classify for SnapshotError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::TakeOver(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::WriteTree(error) => error.kind(),
            Self::NotOwner { .. } | Self::AgentTakeOver | Self::Conflicted { .. } => {
                FailureKind::Other
            }
            // The working-copy commit names an object that is not there or does not parse.
            Self::Missing { .. } | Self::Commit { .. } | Self::Tree { .. } => FailureKind::Damaged,
            Self::Unsupported { .. } | Self::Gone { .. } | Self::Index(_) | Self::Io { .. } => {
                FailureKind::Other
            }
        }
    }
}

impl Classify for CommitError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Snapshot(error) | Self::Tip(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Update(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::EmptyMessage
            | Self::DetachedHead(_)
            | Self::NothingToCommit
            | Self::BranchMoved { .. }
            | Self::ChangeId(_) => FailureKind::Other,
        }
    }
}

impl Classify for StatusError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Walk(error) => error.kind(),
            Self::Snapshot(error) => error.kind(),
            Self::Refs { source, .. } => source.kind(),
            Self::Read { source, .. } => source.kind(),
            Self::Ignore(_) => FailureKind::Other,
        }
    }
}

impl Classify for TrackError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Snapshot(error) => error.kind(),
            Self::NotDurable { error, .. } => error.kind(),
            Self::InvalidPath { .. }
            | Self::InvalidName { .. }
            | Self::NotFound { .. }
            | Self::Spelling { .. }
            | Self::Excluded { .. }
            | Self::GitDirectory { .. }
            | Self::CheckoutLeftover { .. }
            | Self::Ignore(_) => FailureKind::Other,
        }
    }
}

impl Classify for DiffError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Snapshot(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            // An object that a commit of the repository names is not there or does not parse.
            Self::Missing { .. } | Self::Damaged { .. } => FailureKind::Damaged,
            Self::UnknownCommit { .. } | Self::InvalidPath { .. } | Self::NoSuchPath { .. } => {
                FailureKind::Other
            }
        }
    }
}

impl Classify for MergeError {
    fn kind(&self) -> FailureKind {
        match self {
            // A commit that the caller named and the store lacks is an argument error. Any other
            // commit that the walk reaches is damage, as for `HistoryError`.
            Self::History(HistoryError::Missing { child: None, .. }) => FailureKind::Other,
            Self::History(error) => error.kind(),
            // A tree that a commit of the repository names is damaged or does not parse; a missing
            // one is `Missing`. Nobody named these objects as an argument, so only a failing disk
            // is another kind.
            Self::Tree(error) => match error.store_error() {
                Some(StoreError::Io { .. }) => FailureKind::Other,
                Some(StoreError::Corrupt { .. } | StoreError::KindMismatch { .. }) | None => {
                    FailureKind::Damaged
                }
            },
            // Unlike `StoreError::kind`, a kind mismatch is damage here: it comes from an entry
            // of a tree, and the caller named no object.
            Self::Store(error) => match error {
                StoreError::Io { .. } => FailureKind::Other,
                StoreError::Corrupt { .. } | StoreError::KindMismatch { .. } => {
                    FailureKind::Damaged
                }
            },
            Self::Missing { .. } => FailureKind::Damaged,
            // The names come from trees that were valid; a rejection is a defect, not input.
            Self::Entries(_) => FailureKind::Other,
        }
    }
}

impl Classify for HistoryError {
    fn kind(&self) -> FailureKind {
        match self {
            // A commit that a pointer or a commit names is not there, or its body is not in
            // canonical form: the history is damaged. Nobody named these commits as an argument.
            Self::Missing { .. } => FailureKind::Damaged,
            Self::Read(error) => match error.store_error() {
                Some(StoreError::Io { .. }) => FailureKind::Other,
                // A parent of the wrong kind (`KindMismatch`) is damage here, unlike the case of
                // `StoreError::kind`, where the caller named the object. So is an object that is
                // corrupt, a body that is not canonical, and an ID that does not match (a defect of
                // the reader, which the caller cannot tell from damage).
                Some(StoreError::Corrupt { .. } | StoreError::KindMismatch { .. }) | None => {
                    FailureKind::Damaged
                }
            },
        }
    }
}

impl Classify for crate::repository::BlameError {
    fn kind(&self) -> FailureKind {
        match self {
            // The caller named a path or a commit that does not fit, or a file without lines.
            Self::InvalidPath { .. }
            | Self::UnknownCommit { .. }
            | Self::NoSuchFile { .. }
            | Self::Binary { .. }
            | Self::TooLarge { .. } => FailureKind::Other,
            Self::History(error) => error.kind(),
            // A tree or a blob that the history names is absent or does not read: damage, as for
            // a commit in `HistoryError`, unless the storage itself failed.
            Self::Missing { .. } | Self::Damaged { .. } => FailureKind::Damaged,
            Self::Store(StoreError::Io { .. }) => FailureKind::Other,
            Self::Store(StoreError::Corrupt { .. } | StoreError::KindMismatch { .. }) => {
                FailureKind::Damaged
            }
            Self::View { source, .. } => source.kind(),
            Self::Log(error) => error.kind(),
            Self::Refs(error) => error.kind(),
        }
    }
}

impl Classify for crate::repository::MessageSearchError {
    fn kind(&self) -> FailureKind {
        match self {
            // The caller named a start that is no commit of the store.
            Self::UnknownCommit { .. } => FailureKind::Other,
            Self::History(error) => error.kind(),
        }
    }
}

impl Classify for crate::receive::ConnectivityError {
    fn kind(&self) -> FailureKind {
        match self {
            // What a sender delivered does not hold together. The repository is as it was, and
            // a second transfer can succeed.
            Self::Missing { .. } | Self::WrongKind { .. } => FailureKind::Other,
            Self::Unreadable { source, .. } => match &**source {
                // A body that the strict reader refuses came from the sender.
                ReadError::Tree { .. } | ReadError::Commit { .. } => FailureKind::Other,
                // A value with another ID than the one it was read by: a defect of the reader,
                // which the caller cannot tell from damage (see `HistoryError`).
                ReadError::IdMismatch { .. } => FailureKind::Damaged,
                // The check keeps an error of the store apart (`Store`), so this arm only
                // classifies a value that other code built.
                ReadError::Store(error) => error.kind(),
            },
            Self::Store(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Own(error) => error.kind(),
        }
    }
}

/// A register that does not parse, is missing, or is not a file is damage; a storage that fails
/// while it is read is not, and a later call can succeed, and neither is a register in conflict.
impl Classify for crate::register::ModeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::RegisterMissing | Self::Parse(_) | Self::Missing | Self::NotRegisterFile => {
                FailureKind::Damaged
            }
            // A body that is not canonical has no error of the store, and is damage.
            Self::Store(error) => error
                .store_error()
                .map_or(FailureKind::Damaged, Classify::kind),
            // A conflict in the register is a state that a human resolves, not damage.
            Self::Conflicted | Self::Head(_) | Self::Io(_) => FailureKind::Other,
        }
    }
}

impl Classify for crate::repository::AcceptError {
    fn kind(&self) -> FailureKind {
        match self {
            // The record does not read, does not chain, or does not agree with the references.
            Self::Record(_) | Self::Chain(_) | Self::Diverged { .. } => FailureKind::Damaged,
            Self::Refs(error) => error.kind(),
            Self::NotCompleted { source, .. } => source.kind(),
            Self::Connectivity(error) => error.kind(),
            Self::History(error) => error.kind(),
            // The policy could not be read; one that is not valid is a refusal.
            Self::Policy { damaged: true, .. } => FailureKind::Damaged,
            Self::Policy { damaged: false, .. } => FailureKind::Other,
            // An entry that the operation did not write.
            Self::LastEntry { .. } => FailureKind::Damaged,
            // Held statements that do not read or break the order that the writer keeps.
            Self::Statements(error) => match &**error {
                crate::repository::StatementError::Statements(_)
                | crate::repository::StatementError::Order { .. }
                | crate::repository::StatementError::Voided { .. } => FailureKind::Damaged,
                _ => FailureKind::Other,
            },
            // The store failed under the verdict; whether it is damage, its error says.
            Self::Verdict(error) => {
                use crate::repository::{CheckError, GateError, LevelError};
                match &**error {
                    GateError::Store(error) => error.kind(),
                    GateError::Read(error) => error
                        .store_error()
                        .map_or(FailureKind::Damaged, Classify::kind),
                    GateError::Merge(error) => error.kind(),
                    GateError::History(error) | GateError::Check(CheckError::History(error)) => {
                        error.kind()
                    }
                    GateError::Level(LevelError::Diff(error)) => error.kind(),
                    _ => FailureKind::Other,
                }
            }
            // A register of `main` that does not parse, or a `main` without one, is no state
            // that an accepted update left.
            Self::Register(error) => error.kind(),
            // The namespace of a new tip of `main` (STEMMA-367): an object that is missing or not
            // canonical is damage, a storage that fails is not. For the namespace policy the
            // accepting operation read the objects again (`damaged`), as for the policy.
            Self::Namespace { damaged: true, .. } => FailureKind::Damaged,
            Self::Namespace { source, .. } => match &**source {
                crate::repository::NamespaceError::Refs(error) => error.kind(),
                crate::repository::NamespaceError::Register(crate::register::ModeError::Store(
                    error,
                )) => error
                    .store_error()
                    .map_or(FailureKind::Damaged, Classify::kind),
                crate::repository::NamespaceError::Register(
                    crate::register::ModeError::Missing,
                ) => FailureKind::Damaged,
                // A namespace policy that the store cannot return lost the cause of the store to
                // its text; `damaged` above holds what the objects say. The other variants are
                // faults of the data and come here only by mistake.
                crate::repository::NamespaceError::Policy(_)
                | crate::repository::NamespaceError::Register(_)
                | crate::repository::NamespaceError::NoMain
                | crate::repository::NamespaceError::NoPolicy
                | crate::repository::NamespaceError::NoRegister
                | crate::repository::NamespaceError::NoOwner => FailureKind::Other,
            },
            // An answer to the sender, a wrong argument, the destination, or the signer.
            Self::NotBare { .. }
            | Self::Stale(_)
            | Self::Refused(_)
            | Self::RecordIo { .. }
            | Self::Write(_) => FailureKind::Other,
        }
    }
}

// The removal of unreachable objects on a bare repository (STEMMA-292).
impl Classify for crate::repository::UnreachableError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            // A reference or the record reaches an object that is not there, or the record does
            // not read: no state that a writer left.
            Self::Record(_) | Self::Missing { .. } => FailureKind::Damaged,
            // A body that the strict reader refuses has no error of the store, and is damage. So
            // is an object of another kind: a reference or a tree named it, not a caller.
            Self::Read { source, .. } => match source.store_error() {
                None | Some(StoreError::KindMismatch { .. }) => FailureKind::Damaged,
                Some(error) => error.kind(),
            },
            Self::Store { source, .. } => source.kind(),
            Self::NotBare { .. } | Self::RecordIo(_) => FailureKind::Other,
        }
    }
}

// The anchors of a log (ADR-026, STEMMA-300).
impl Classify for crate::repository::AnchorError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Hub(error) => error.kind(),
            // The list of the anchors does not read, or does not belong to the log.
            Self::Anchors(_) | Self::Order { .. } => FailureKind::Damaged,
            // An answer to the sender, a wrong argument, the destination, the clock, or the
            // signer.
            Self::NotBare { .. }
            | Self::Refused(_)
            | Self::AnchorsIo { .. }
            | Self::Time { .. }
            | Self::Seal(_) => FailureKind::Other,
        }
    }
}

impl Classify for crate::repository::LogAnchorError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::OpLog(error) => error.kind(),
            Self::Format(error) => error.kind(),
            Self::Remote(error) => error.kind(),
            // A file of the anchors that is not in canonical form, and a log that no longer
            // holds what the hub confirmed.
            Self::LogIdDamaged { .. }
            | Self::LogIdMissing { .. }
            | Self::ConfirmationDamaged { .. }
            | Self::Diverged(_)
            | Self::Confirmation(
                crate::repository::AnchorFinding::Cut { .. }
                | crate::repository::AnchorFinding::Rewritten { .. },
            ) => FailureKind::Damaged,
            // An anchor of another key, log, or repository, and a list out of order or without
            // the kept confirmation: an answer of the hub, not the state of this repository.
            Self::Confirmation(_) => FailureKind::Other,
            Self::Register(error) => match &**error {
                crate::register::ModeError::Io(_) | crate::register::ModeError::Head(_) => {
                    FailureKind::Other
                }
                crate::register::ModeError::Store(error) => error
                    .store_error()
                    .map_or(FailureKind::Damaged, Classify::kind),
                _ => FailureKind::Damaged,
            },
            Self::Io { .. }
            | Self::NoRemote(_)
            | Self::HubKey(_)
            | Self::Unchained
            | Self::Seal(_)
            | Self::NotConfirmed
            | Self::Older { .. } => FailureKind::Other,
        }
    }
}

// The checks of a clone against its hub (STEMMA-313).
impl Classify for crate::repository::HubCheckError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::Remote(error) => error.kind(),
            Self::OpLog(error) => error.kind(),
            Self::List(error) | Self::Answer(error) => error.kind(),
            // A log that no longer holds what the hub confirmed, as in `LogAnchorError`.
            Self::Log(error) => error.kind(),
            // The store of this clone failed while it read the register of an entry: a failure
            // here, as in `LogAnchorError::Register`, and no finding about the hub.
            Self::Chain(crate::protocol::record::RecordError::Standing {
                source:
                    crate::protocol::record::StandingError::Unreadable(
                        crate::register::ModeError::Store(error),
                    ),
                ..
            }) => error
                .store_error()
                .map_or(FailureKind::Damaged, Classify::kind),
            Self::Chain(crate::protocol::record::RecordError::Standing {
                source:
                    crate::protocol::record::StandingError::Unreadable(crate::register::ModeError::Io(
                        _,
                    )),
                ..
            }) => FailureKind::Other,
            // A record of the hub that is cut, rewritten, or does not hold, and a list that
            // disagrees with it: the damage that the check is there to find.
            Self::Chain(_)
            | Self::ReceiptMissing { .. }
            | Self::ReceiptRewritten { .. }
            | Self::ListDisagrees { .. } => FailureKind::Damaged,
            Self::NoSuchRemote(_)
            | Self::HubKey(_)
            | Self::Transport(_)
            | Self::Refused(_)
            | Self::Anchors(_)
            | Self::Record(_) => FailureKind::Other,
        }
    }
}

impl Classify for crate::receive::FetchJournalError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Malformed { .. } => FailureKind::Damaged,
            // Another fetch holds the journal, and a later call can succeed.
            Self::Running { .. } => FailureKind::Locked,
            Self::Io { .. } => FailureKind::Other,
        }
    }
}

impl Classify for crate::receive::ReceiveError {
    fn kind(&self) -> FailureKind {
        match self {
            // The stream or its carrier, not the repository.
            Self::Stream(_) | Self::RequestTooLarge { .. } => FailureKind::Other,
            Self::Store(error) => error.kind(),
            Self::Connectivity(error) => error.kind(),
            Self::Journal(error) => error.kind(),
            Self::Refs(error) => error.kind(),
        }
    }
}

impl Classify for CheckoutError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Snapshot(error) => error.kind(),
            Self::TempLeft { source, .. } | Self::Interrupted { source, .. } => source.kind(),
            Self::Ignore(_)
            | Self::Reserved { .. }
            | Self::Name { .. }
            | Self::Excluded { .. }
            | Self::CaseCollision { .. }
            | Self::ThroughLink { .. }
            | Self::InTheWay { .. }
            | Self::ChangedSincePlan { .. }
            | Self::ForeignPlan { .. } => FailureKind::Other,
        }
    }
}

impl Classify for RestoreError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Remote(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Snapshot(error) => error.kind(),
            Self::Checkout(error) | Self::CheckoutFailed { source: error, .. } => error.kind(),
            Self::MoveFailed { source, .. }
            | Self::PartlyMoved { source, .. }
            | Self::NotDurable { source, .. }
            | Self::SnapshotNotDurable { source, .. } => source.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::NoSuchEntry { .. }
            | Self::Purged { .. }
            | Self::IsPurge { .. }
            | Self::IsLease { .. }
            | Self::IsPull { .. }
            | Self::IsCheck { .. }
            | Self::IsRemotePin { .. }
            | Self::IsRemoteConfig { .. }
            | Self::TagsOnly { .. }
            | Self::OtherWorktree { .. }
            | Self::WorktreeEntry { .. }
            | Self::GoneWorktree { .. }
            | Self::GoneRemote { .. }
            | Self::PurgePending { .. }
            | Self::OutcomeUnknown { .. }
            | Self::NoOldValue { .. } => FailureKind::Other,
        }
    }
}

impl Classify for SwitchError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Snapshot(error) | Self::Read(error) => error.kind(),
            Self::Checkout(error) | Self::CheckoutFailed { source: error, .. } => error.kind(),
            Self::Next(error) => error.kind(),
            Self::MoveFailed { source, .. }
            | Self::PartlyMoved { source, .. }
            | Self::NotDurable { source, .. }
            | Self::SnapshotNotDurable { source, .. } => source.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::NoSuchBranch(_)
            | Self::Name(_)
            | Self::NoSuchCommit(_)
            | Self::BranchExists(_)
            | Self::Stopped { .. }
            | Self::NoStart(_) => FailureKind::Other,
        }
    }
}

impl Classify for RewriteError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Snapshot(error) | Self::Read(error) => error.kind(),
            Self::Merge(error) => error.kind(),
            Self::Checkout(error) | Self::CheckoutFailed { source: error, .. } => error.kind(),
            Self::MoveFailed { source, .. }
            | Self::NotDurable { source, .. }
            | Self::SnapshotNotDurable { source, .. } => source.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::Invalid(_)
            | Self::ChangeId(_)
            | Self::NoSuchCommit(_)
            | Self::Parents { .. }
            | Self::StoppedOnOtherBase { .. }
            | Self::SameChange { .. } => FailureKind::Other,
        }
    }
}

impl Classify for MergeBranchError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Snapshot(error) | Self::Read(error) => error.kind(),
            Self::Merge(error) => error.kind(),
            Self::Rewrite(error) => error.kind(),
            Self::MoveFailed { source, .. }
            | Self::PartlyMoved { source, .. }
            | Self::NotDurable { source, .. }
            | Self::SnapshotNotDurable { source, .. } => source.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::Unfollowed(error) => error.kind(),
            Self::EmptyMessage
            | Self::DetachedHead(_)
            | Self::NoSuchBranch(_)
            | Self::NoCommit(_)
            | Self::Invalid(_)
            | Self::ChangeId(_)
            | Self::Stopped { .. } => FailureKind::Other,
        }
    }
}

impl Classify for UnfollowedError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refused(_) => FailureKind::Other,
            Self::Log(error) => error.kind(),
            Self::History(error) => error.kind(),
        }
    }
}

impl Classify for RebaseError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::History(error) => error.kind(),
            Self::Snapshot(error) | Self::Read(error) => error.kind(),
            Self::Replay(error) => error.kind(),
            Self::Checkout(error) | Self::CheckoutFailed { source: error, .. } => error.kind(),
            Self::MoveFailed { source, .. }
            | Self::PartlyMoved { source, .. }
            | Self::NotDurable { source, .. }
            | Self::SnapshotNotDurable { source, .. } => source.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::BrokenChain { .. } => FailureKind::Damaged,
            Self::Unfollowed(error) => error.kind(),
            Self::NotOnBranch
            | Self::NoCommits(_)
            | Self::NoSuchBranch(_)
            | Self::Name(_)
            | Self::NoSuchCommit(_)
            | Self::NoCommonAncestor { .. }
            | Self::AmbiguousBase { .. }
            | Self::MergeInRange { .. }
            | Self::StoppedOnOtherTarget { .. } => FailureKind::Other,
        }
    }
}

impl Classify for WorktreeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Read(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Checkout(error) | Self::CheckoutFailed { source: error, .. } => error.kind(),
            Self::NotCleaned { cause, .. } => cause.kind(),
            Self::MoveFailed { source, .. }
            | Self::PartlyMoved { source, .. }
            | Self::NotDurable { source, .. }
            | Self::RemoveMoveFailed { source, .. }
            | Self::RemovePartlyMoved { source, .. }
            | Self::RemoveNotDurable { source, .. } => source.kind(),
            Self::Snapshot(error) => error.kind(),
            Self::AfterSnapshot { source, .. } | Self::Damaged { source, .. } => source.kind(),
            // Damage wins; else the first kind stands, as with one damaged worktree.
            Self::SeveralDamaged { damaged, .. } => damaged
                .iter()
                .map(|(_, error)| error.kind())
                .find(|kind| *kind == FailureKind::Damaged)
                .or_else(|| damaged.first().map(|(_, error)| error.kind()))
                .unwrap_or(FailureKind::Other),
            Self::ChangeId(_)
            | Self::RemoveFailed { .. }
            | Self::NoSuchWorktree(_)
            | Self::Unfinished(_)
            | Self::RemoveMain
            | Self::RemoveCurrent(_)
            | Self::NotItsPointer { .. }
            | Self::Dirty { .. }
            | Self::Io { .. }
            | Self::PathNotUtf8(_)
            | Self::NotEmpty(_)
            | Self::PathInUse { .. }
            | Self::Nested { .. }
            | Self::NoSuchBranch(_)
            | Self::NoStart(_) => FailureKind::Other,
        }
    }
}

impl Classify for JournalError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Malformed { .. } => FailureKind::Damaged,
            Self::Io { .. } | Self::NotFlushed { .. } => FailureKind::Other,
        }
    }
}

impl Classify for crate::repository::FetchError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::Update(error) => error.kind(),
            Self::Remote(error) => error.kind(),
            Self::Receive(error) => error.kind(),
            Self::Connectivity(error) => error.kind(),
            Self::JournalLeft { source, .. } => source.kind(),
            Self::Namespace(crate::repository::KeepNamespaceError::Format(error)) => error.kind(),
            Self::Namespace(_) => FailureKind::Other,
            // The other side and the carrier: nothing of this repository is damaged or locked.
            Self::NoSuchRemote(_)
            | Self::Transport(_)
            | Self::Body(_)
            | Self::TooLarge
            | Self::List(_)
            | Self::Refused(_)
            | Self::Unreadable(_)
            | Self::OtherRepository { .. }
            | Self::HubKey(_) => FailureKind::Other,
            Self::RemoteChanged(_) => FailureKind::Locked,
            // The statements of the hub (STEMMA-325): what the hub answered says nothing about
            // this repository; a file of the set that is no statement does.
            Self::Statements(error) => {
                use crate::repository::FetchStatementsError as E;
                use crate::statements::SetError;
                match &**error {
                    E::Set(SetError::Io { .. }) => FailureKind::Other,
                    E::Set(
                        SetError::TooLarge { .. }
                        | SetError::Malformed { .. }
                        | SetError::WrongName { .. }
                        | SetError::UnexpectedFile(_),
                    ) => FailureKind::Damaged,
                    // The register and the record are read from the store of this clone, after
                    // the objects arrived: a failure of the store is one of this repository.
                    E::Register(error)
                    | E::Chain(crate::protocol::record::RecordError::Standing {
                        source: crate::protocol::record::StandingError::Unreadable(error),
                        ..
                    }) => fetched_register_kind(error),
                    // The history that judges the purges of the hub, read from this clone: what
                    // the listed references reach (STEMMA-386) and what judges the void
                    // statements of the selection (STEMMA-405).
                    E::History(error) => error.kind(),
                    E::Held(_)
                    | E::Record(_)
                    | E::Chain(_)
                    | E::NotOfRemote { .. }
                    | E::OtherKey { .. }
                    | E::NoRegister => FailureKind::Other,
                }
            }
        }
    }
}

/// The kind of a failure to read a register that a fetch brought (STEMMA-325): the store of this
/// clone failed or lacks a commit that the connectivity check saw, or the hub sent a register
/// that is not valid, which says nothing about this repository.
fn fetched_register_kind(error: &crate::register::ModeError) -> FailureKind {
    use crate::register::ModeError;
    match error {
        ModeError::Store(error) => error
            .store_error()
            .map_or(FailureKind::Damaged, Classify::kind),
        ModeError::Missing => FailureKind::Damaged,
        ModeError::Io(_) => FailureKind::Other,
        ModeError::RegisterMissing
        | ModeError::Parse(_)
        | ModeError::NotRegisterFile
        | ModeError::Conflicted
        | ModeError::Head(_) => FailureKind::Other,
    }
}

impl Classify for crate::repository::CloneError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Before(error) => error.kind(),
            Self::After { source, .. } => source.kind(),
            Self::Init(error) => error.kind(),
        }
    }
}

// Adding and removing a remote (STEMMA-305).
impl Classify for crate::repository::RemoteConfigError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::Remote(error) | Self::Written { source: error, .. } => error.kind(),
            Self::List(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Update(error) => error.kind(),
            Self::Namespace(crate::repository::KeepNamespaceError::Format(error)) => error.kind(),
            Self::Denied { .. }
            | Self::Exists(_)
            | Self::NoSuchRemote(_)
            | Self::HubKey(_)
            | Self::Namespace(_) => FailureKind::Other,
        }
    }
}

impl Classify for crate::remote::RemoteError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Corrupt { .. } => FailureKind::Damaged,
            Self::Io { .. } => FailureKind::Other,
        }
    }
}

impl Classify for PurgeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Update(error) => error.kind(),
            Self::Refs(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Read(error) => error.kind(),
            Self::View { source, .. } => source.kind(),
            Self::Store(error) | Self::BlobUnreadable { source: error, .. } => error.kind(),
            Self::History(error) => error.kind(),
            Self::Leftover { source, .. } => source.kind(),
            Self::Agent
            | Self::NoSuchBlob { .. }
            | Self::Rewrite { .. }
            | Self::TooManyEntries { .. }
            | Self::OpenPullRequest { .. }
            | Self::TaggedCommit { .. }
            | Self::RemoteReference { .. }
            | Self::Unsound { .. } => FailureKind::Other,
            // A statement that cannot be read is damage of the set.
            Self::UnreadableOpening { .. } => FailureKind::Damaged,
        }
    }
}

impl Classify for FollowPurgeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Plan(error) => error.kind(),
            Self::Pending { error, .. } | Self::Apply { error, .. } => error.kind(),
            // The store of the clone lacks a commit below a tip that it holds (STEMMA-466).
            Self::Unjudged(_) => FailureKind::Damaged,
            Self::NoPurge { .. } | Self::Mismatch(_) => FailureKind::Other,
        }
    }
}

impl Classify for PurgeFailure {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Refs(error) => error.kind(),
            Self::Store(error) => error.kind(),
            Self::Log(error) => error.kind(),
            Self::Journal(error) => error.kind(),
            Self::Plan(error) => error.kind(),
            // The store no longer gives the objects that the journal names.
            Self::Mismatch { .. } | Self::Missing(_) => FailureKind::Damaged,
            Self::Entry(_) => FailureKind::Other,
        }
    }
}

impl Classify for ApplyPurgeError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Plan(error) => error.kind(),
            Self::Snapshot(error) => error.kind(),
            Self::Start(error) => error.kind(),
            Self::AfterSnapshot { source, .. } => source.kind(),
            Self::Unreadable(error) => error.kind(),
            Self::Stopped { source, .. } => source.kind(),
            Self::NotDurable { source, .. } => source.kind(),
            Self::Pending { .. } | Self::NotPending { .. } | Self::PastNoReturn { .. } => {
                FailureKind::Other
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::object::{Kind, ObjectId};
    use crate::refs::LockHolder;
    use crate::repository::ReservedPrefix;

    fn path() -> PathBuf {
        PathBuf::from(".stemma/x")
    }

    fn id() -> ObjectId {
        format!("b3:{}", "0".repeat(64)).parse().unwrap()
    }

    fn locked() -> RefError {
        RefError::Locked {
            path: path(),
            holder: LockHolder::Unknown,
        }
    }

    fn gap() -> OpLogError {
        OpLogError::Gap { missing: 2 }
    }

    fn missing_object() -> SnapshotError {
        SnapshotError::Missing {
            id: id(),
            kind: Kind::Commit,
        }
    }

    #[test]
    fn several_damaged_worktrees_are_damage_if_one_is_and_else_keep_the_first_kind() {
        let damaged = || {
            WorktreeError::Refs(RefError::Corrupt {
                path: path(),
                source: crate::refs::RefParseError::Malformed(
                    crate::refs::RefMalformed::WorktreeName,
                ),
            })
        };
        let io = || WorktreeError::Io {
            operation: "inspect",
            path: path(),
            source: std::io::Error::other("denied"),
        };
        let several = |errors: Vec<WorktreeError>| WorktreeError::SeveralDamaged {
            asked: None,
            damaged: errors
                .into_iter()
                .map(|error| ("w".to_owned(), Box::new(error)))
                .collect(),
        };
        assert_eq!(several(vec![io(), damaged()]).kind(), FailureKind::Damaged);
        assert_eq!(several(vec![io(), io()]).kind(), FailureKind::Other);
        assert_eq!(
            several(vec![WorktreeError::Refs(locked()), io()]).kind(),
            FailureKind::Locked
        );
    }

    #[test]
    fn a_stale_tag_is_no_damage_and_no_held_lock() {
        let stale = RefError::StaleTag {
            name: "v1".parse().unwrap(),
            expected: crate::object::CommitId::new(id()),
            found: None,
        };
        assert_eq!(stale.kind(), FailureKind::Other);
        assert_eq!(locked().kind(), FailureKind::Locked);
    }

    #[test]
    fn the_errors_of_a_merge_are_classified_by_their_cause() {
        use crate::merge::MergeError;
        use crate::object::{CommitParseError, TreeError};
        use crate::store::ReadError;

        let io = || StoreError::Io {
            operation: "read the object file",
            path: path(),
            source: std::io::Error::other("the disk failed"),
        };
        let mismatch = || StoreError::KindMismatch {
            id: id(),
            expected: Kind::Tree,
            found: Kind::Blob,
        };
        let commit = crate::object::CommitId::new(id());
        assert_eq!(MergeError::Store(io()).kind(), FailureKind::Other);
        assert_eq!(MergeError::Store(mismatch()).kind(), FailureKind::Damaged);
        assert_eq!(
            MergeError::Tree(ReadError::Store(Box::new(io()))).kind(),
            FailureKind::Other
        );
        assert_eq!(
            MergeError::Tree(ReadError::Store(Box::new(mismatch()))).kind(),
            FailureKind::Damaged
        );
        // A body that is not canonical has no store error and is damage.
        assert_eq!(
            MergeError::Tree(ReadError::Commit {
                id: commit,
                source: CommitParseError::NotUtf8 { valid_up_to: 0 }
            })
            .kind(),
            FailureKind::Damaged
        );
        assert_eq!(
            MergeError::Missing {
                id: id(),
                kind: Kind::Tree
            }
            .kind(),
            FailureKind::Damaged
        );
        assert_eq!(
            MergeError::Entries(TreeError::DuplicateName("n".into())).kind(),
            FailureKind::Other
        );
        // A start commit that the caller named is an argument error; a parent that is missing is
        // damage.
        assert_eq!(
            MergeError::History(HistoryError::Missing {
                id: commit,
                child: None
            })
            .kind(),
            FailureKind::Other
        );
        assert_eq!(
            MergeError::History(HistoryError::Missing {
                id: commit,
                child: Some(commit)
            })
            .kind(),
            FailureKind::Damaged
        );
    }

    #[test]
    fn the_read_errors_of_the_history_are_damage_except_a_failing_disk() {
        use crate::object::CommitParseError;
        use crate::store::ReadError;

        let commit = crate::object::CommitId::new(id());
        let tree = crate::object::TreeId::new(id());
        let io = StoreError::Io {
            operation: "read the object file",
            path: path(),
            source: std::io::Error::other("the disk failed"),
        };
        let mismatch = StoreError::KindMismatch {
            id: id(),
            expected: Kind::Commit,
            found: Kind::Tree,
        };
        let history = |error: ReadError| HistoryError::Read(error).kind();
        assert_eq!(history(ReadError::Store(Box::new(io))), FailureKind::Other);
        // A parent that names a tree: nobody gave that object as an argument.
        assert_eq!(
            history(ReadError::Store(Box::new(mismatch))),
            FailureKind::Damaged
        );
        assert_eq!(
            history(ReadError::Commit {
                id: commit,
                source: CommitParseError::NotUtf8 { valid_up_to: 0 }
            }),
            FailureKind::Damaged
        );
        assert_eq!(
            history(ReadError::IdMismatch {
                requested: id(),
                parsed: tree.object_id()
            }),
            FailureKind::Damaged
        );
    }

    #[test]
    fn a_commit_of_the_history_that_is_missing_is_damage() {
        let commit = crate::object::CommitId::new(id());
        assert_eq!(
            HistoryError::Missing {
                id: commit,
                child: None
            }
            .kind(),
            FailureKind::Damaged
        );
    }

    #[test]
    fn a_format_file_that_is_not_canonical_is_damage_and_the_other_open_errors_are_not() {
        assert_eq!(
            OpenError::MalformedFormat { path: path() }.kind(),
            FailureKind::Damaged
        );
        for error in [
            OpenError::NotARepository { path: path() },
            OpenError::MissingFormat { path: path() },
            OpenError::UnsupportedFormat {
                path: path(),
                found: "99".to_owned(),
            },
        ] {
            assert_eq!(error.kind(), FailureKind::Other, "{error}");
        }
    }

    #[test]
    fn init_passes_the_cause_of_the_log_and_the_store_on() {
        assert_eq!(InitError::Log(gap()).kind(), FailureKind::Damaged);
        assert_eq!(
            InitError::Leftover {
                path: path(),
                error: Box::new(InitError::Log(gap())),
                source: std::io::Error::other("disk"),
            }
            .kind(),
            FailureKind::Damaged
        );
        assert_eq!(
            InitError::AlreadyExists { path: path() }.kind(),
            FailureKind::Other
        );
        let reserved = ReservedPrefix {
            name: "heads/x".to_owned(),
            prefix: "heads/",
        };
        assert_eq!(InitError::ReservedName(reserved).kind(), FailureKind::Other);
    }

    /// These stay with the other failures because the code cannot tell a wrong argument from
    /// damage (see the comments at the variants), and ADR-018 says so. A change has to be made on
    /// purpose, with the ADR and the book.
    #[test]
    fn the_variants_that_stand_for_an_argument_as_well_as_for_damage_stay_with_the_others() {
        assert_eq!(
            RefError::NotACommit {
                id: id(),
                found: Kind::Blob,
            }
            .kind(),
            FailureKind::Other
        );
        assert_eq!(
            StoreError::KindMismatch {
                id: id(),
                expected: Kind::Commit,
                found: Kind::Blob,
            }
            .kind(),
            FailureKind::Other
        );
    }

    #[test]
    fn an_object_file_that_is_corrupt_is_damage_wherever_it_is_wrapped() {
        let corrupt = || StoreError::Corrupt {
            id: id(),
            path: path(),
            reason: crate::store::CorruptReason::NotARegularFile,
        };
        assert_eq!(corrupt().kind(), FailureKind::Damaged);
        assert_eq!(
            RefError::Store(Box::new(corrupt())).kind(),
            FailureKind::Damaged
        );
        assert_eq!(
            SnapshotError::Store(Box::new(corrupt())).kind(),
            FailureKind::Damaged
        );
    }

    #[test]
    fn a_conflict_that_a_command_cannot_read_as_one_tree_is_no_damage() {
        use crate::object::{Blob, CommitId};
        let id = CommitId::new(Blob::new("conflict").id().object_id());
        // A stored `commit2` is valid, so the repository is not told to be damaged.
        assert_eq!(SnapshotError::Conflicted { id }.kind(), FailureKind::Other);
        assert_eq!(
            StatusError::Snapshot(SnapshotError::Conflicted { id }).kind(),
            FailureKind::Other
        );
    }

    #[test]
    fn an_object_that_the_index_names_and_the_store_lacks_is_damage() {
        let missing: WriteTreeError = WriteTreeError::Verify(VerifyError::Missing {
            at: crate::verify::EntryPath("a.txt".to_owned()),
            id: id(),
        });
        assert_eq!(missing.kind(), FailureKind::Damaged);
        let io: VerifyError<()> = VerifyError::Store {
            at: (),
            source: Box::new(StoreError::Io {
                operation: "read the object file",
                path: path(),
                source: std::io::Error::other("disk"),
            }),
        };
        assert_eq!(io.kind(), FailureKind::Other);
    }

    #[test]
    fn a_lock_and_a_lost_number_race_are_retryable() {
        assert_eq!(locked().kind(), FailureKind::Locked);
        assert_eq!(
            OpLogError::Contended { attempts: 8 }.kind(),
            FailureKind::Locked
        );
    }

    #[test]
    fn every_damage_of_the_log_is_damage() {
        for error in [
            gap(),
            OpLogError::WrongNumber {
                path: path(),
                expected: 2,
                found: 3,
            },
            OpLogError::TipAhead {
                path: path(),
                tip: 5,
                last: 3,
            },
            OpLogError::BadTip { path: path() },
            OpLogError::TipMissing {
                path: path(),
                last: 3,
            },
            OpLogError::TipBehind {
                path: path(),
                tip: 1,
                last: 3,
            },
            OpLogError::UnexpectedFile { path: path() },
            OpLogError::UnlistedStub { number: 2 },
        ] {
            assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
        }
    }

    #[test]
    fn a_failure_of_the_log_that_is_neither_stays_other() {
        for error in [
            OpLogError::Missing { number: 9 },
            OpLogError::Full,
            OpLogError::EntryTooLarge { size: 1 << 20 },
            OpLogError::NotListed { number: 2 },
        ] {
            assert_eq!(error.kind(), FailureKind::Other, "{error}");
        }
    }

    #[test]
    fn a_missing_head_is_not_a_lock() {
        assert_eq!(RefError::NoHead { path: path() }.kind(), FailureKind::Other);
        assert_eq!(
            RefError::PurgeStale {
                pointer: "HEAD".to_owned()
            }
            .kind(),
            FailureKind::Other
        );
    }

    #[test]
    fn the_predecessor_of_an_entry_gives_its_own_kind() {
        let damaged = OpLogError::Predecessor {
            number: 1,
            source: Box::new(gap()),
        };
        let other = OpLogError::Predecessor {
            number: 1,
            source: Box::new(OpLogError::Missing { number: 1 }),
        };
        assert_eq!(damaged.kind(), FailureKind::Damaged);
        assert_eq!(other.kind(), FailureKind::Other);
    }

    #[test]
    fn the_failures_of_the_gate_on_a_hub_are_classified_by_their_cause() {
        use crate::merge::MergeError;
        use crate::object::CommitParseError;
        use crate::repository::{
            AcceptError, CheckError, DiffError, GateError, LevelError, RecordStep, StatementError,
        };
        use crate::store::ReadError;

        let io = || StoreError::Io {
            operation: "read the object file",
            path: path(),
            source: std::io::Error::other("the disk failed"),
        };
        let mismatch = || StoreError::KindMismatch {
            id: id(),
            expected: Kind::Tree,
            found: Kind::Blob,
        };
        let commit = crate::object::CommitId::new(id());
        let missing = || HistoryError::Missing {
            id: commit,
            child: Some(commit),
        };
        let statements = |error: StatementError| AcceptError::Statements(Box::new(error)).kind();
        let verdict = |error: GateError| AcceptError::Verdict(Box::new(error)).kind();

        assert_eq!(
            statements(StatementError::Order {
                position: 2,
                number: 3
            }),
            FailureKind::Damaged
        );
        assert_eq!(
            statements(StatementError::Voided {
                path: "voided/b3".into(),
            }),
            FailureKind::Damaged
        );
        assert_eq!(
            statements(StatementError::VoidedIo {
                path: "voided".into(),
                source: std::io::Error::other("the disk failed"),
            }),
            FailureKind::Other
        );
        assert_eq!(
            statements(StatementError::StatementsIo {
                step: RecordStep::Read,
                source: std::io::Error::other("the disk failed"),
            }),
            FailureKind::Other
        );
        for (error, kind) in [
            (GateError::Store(io()), FailureKind::Other),
            // The store classifies its own error: a wrong kind may be a wrong argument.
            (GateError::Store(mismatch()), FailureKind::Other),
            (
                GateError::Read(ReadError::Store(Box::new(io()))),
                FailureKind::Other,
            ),
            // A body that is not canonical has no error of the store, and is damage.
            (
                GateError::Read(ReadError::Commit {
                    id: commit,
                    source: CommitParseError::NotUtf8 { valid_up_to: 0 },
                }),
                FailureKind::Damaged,
            ),
            (
                GateError::Merge(MergeError::Store(io())),
                FailureKind::Other,
            ),
            (
                GateError::Merge(MergeError::Store(mismatch())),
                FailureKind::Damaged,
            ),
            (GateError::History(missing()), FailureKind::Damaged),
            (
                GateError::Check(CheckError::History(missing())),
                FailureKind::Damaged,
            ),
            (
                GateError::Level(LevelError::Diff(DiffError::Store(io()))),
                FailureKind::Other,
            ),
            (
                GateError::Level(LevelError::Diff(DiffError::Missing { id: id() })),
                FailureKind::Damaged,
            ),
            (GateError::NoMain, FailureKind::Other),
        ] {
            let shown = format!("{error:?}");
            assert_eq!(verdict(error), kind, "{shown}");
        }
    }

    #[test]
    fn a_namespace_that_the_hub_cannot_read_is_classified_by_its_cause() {
        use crate::register::ModeError;
        use crate::repository::{AcceptError, NamespaceError, PolicyError};
        use crate::store::ReadError;

        let namespace = |error: NamespaceError, damaged: bool| AcceptError::Namespace {
            source: Box::new(error),
            damaged,
        };
        let io = || StoreError::Io {
            operation: "read the object file",
            path: path(),
            source: std::io::Error::other("the disk failed"),
        };
        for (error, damaged, kind) in [
            (
                NamespaceError::Policy(PolicyError::Unreadable("lost".to_owned())),
                true,
                FailureKind::Damaged,
            ),
            (
                NamespaceError::Policy(PolicyError::Unreadable("the disk failed".to_owned())),
                false,
                FailureKind::Other,
            ),
            (NamespaceError::Refs(locked()), false, FailureKind::Locked),
            (
                NamespaceError::Register(ModeError::Store(ReadError::Store(Box::new(io())))),
                false,
                FailureKind::Other,
            ),
            (
                NamespaceError::Register(ModeError::Missing),
                false,
                FailureKind::Damaged,
            ),
            (
                NamespaceError::Register(ModeError::Io(std::io::Error::other("denied"))),
                false,
                FailureKind::Other,
            ),
        ] {
            let shown = format!("{error:?} {damaged}");
            let error = namespace(error, damaged);
            assert_eq!(error.kind(), kind, "{shown}");
            assert!(error.answer().is_none(), "{shown}");
        }
    }

    #[test]
    fn the_wrappers_of_an_update_pass_the_cause_on() {
        assert_eq!(UpdateError::Refs(locked()).kind(), FailureKind::Locked);
        assert_eq!(UpdateError::Log(gap()).kind(), FailureKind::Damaged);
        assert_eq!(
            UpdateError::Denied {
                operation: "commit".to_owned(),
                target: "main".to_owned()
            }
            .kind(),
            FailureKind::Other
        );
    }

    #[test]
    fn the_wrappers_of_a_snapshot_pass_the_cause_on() {
        assert_eq!(
            SnapshotError::Update(UpdateError::Refs(locked())).kind(),
            FailureKind::Locked
        );
        assert_eq!(SnapshotError::Refs(locked()).kind(), FailureKind::Locked);
        assert_eq!(
            SnapshotError::Update(UpdateError::Log(gap())).kind(),
            FailureKind::Damaged
        );
        assert_eq!(missing_object().kind(), FailureKind::Damaged);
    }

    #[test]
    fn the_wrappers_of_the_commands_pass_the_cause_on() {
        // Each pair is the kind of a wrapper around a lock and of one around damage.
        for (locked_kind, damaged_kind) in [
            (
                CommitError::Snapshot(SnapshotError::Refs(locked())).kind(),
                CommitError::Tip(missing_object()).kind(),
            ),
            (
                CommitError::Refs(locked()).kind(),
                CommitError::Log(gap()).kind(),
            ),
            (
                StatusError::Snapshot(SnapshotError::Refs(locked())).kind(),
                StatusError::Read {
                    source: missing_object(),
                    saved: None,
                }
                .kind(),
            ),
            (
                StatusError::Refs {
                    source: locked(),
                    saved: None,
                }
                .kind(),
                StatusError::Snapshot(missing_object()).kind(),
            ),
            (
                TrackError::Snapshot(SnapshotError::Refs(locked())).kind(),
                TrackError::Snapshot(missing_object()).kind(),
            ),
            (
                DiffError::Snapshot(SnapshotError::Refs(locked())).kind(),
                DiffError::Snapshot(missing_object()).kind(),
            ),
            (
                DiffError::Refs(locked()).kind(),
                DiffError::Damaged {
                    id: id(),
                    reason: "no".to_owned(),
                }
                .kind(),
            ),
            (
                RestoreError::Refs(locked()).kind(),
                RestoreError::Log(gap()).kind(),
            ),
            (
                RestoreError::Snapshot(SnapshotError::Refs(locked())).kind(),
                RestoreError::Snapshot(missing_object()).kind(),
            ),
            (
                RestoreError::Update(UpdateError::Refs(locked())).kind(),
                RestoreError::Update(UpdateError::Log(gap())).kind(),
            ),
        ] {
            assert_eq!(locked_kind, FailureKind::Locked);
            assert_eq!(damaged_kind, FailureKind::Damaged);
        }
    }

    #[test]
    fn a_diff_that_met_damage_after_its_snapshot_is_damage() {
        let after = DiffError::AfterSnapshot {
            entry: 4,
            source: Box::new(DiffError::Missing { id: id() }),
        };
        assert_eq!(after.kind(), FailureKind::Damaged);
        assert_eq!(
            DiffError::UnknownCommit {
                operand: "x".to_owned()
            }
            .kind(),
            FailureKind::Other
        );
    }

    #[test]
    fn the_wrappers_of_a_purge_pass_the_cause_on() {
        assert_eq!(
            ApplyPurgeError::Start(PurgeFailure::Refs(locked())).kind(),
            FailureKind::Locked
        );
        assert_eq!(
            ApplyPurgeError::Plan(PurgeError::Refs(locked())).kind(),
            FailureKind::Locked
        );
        assert_eq!(
            ApplyPurgeError::Snapshot(SnapshotError::Refs(locked())).kind(),
            FailureKind::Locked
        );
        assert_eq!(
            ApplyPurgeError::Stopped {
                step: crate::repository::PurgeStep::Entry,
                entries: Vec::new(),
                source: Box::new(PurgeFailure::Log(gap())),
            }
            .kind(),
            FailureKind::Damaged
        );
        assert_eq!(
            ApplyPurgeError::Unreadable(Box::new(JournalError::Malformed { path: path() })).kind(),
            FailureKind::Damaged
        );
        assert_eq!(
            ApplyPurgeError::Plan(PurgeError::Agent).kind(),
            FailureKind::Other
        );
        assert_eq!(
            ApplyPurgeError::NotPending { path: path() }.kind(),
            FailureKind::Other
        );
    }
}
