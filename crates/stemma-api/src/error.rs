//! The failure of an operation and its exit code (ADR-018).
//!
//! The codes: 1 for an operation that fails, 3 for an operation that has done its work but could
//! not finish (a result exists, but it is incomplete or not durable), 5 for damage, and 6 for a
//! held lock or a log whose writer lost every number race. Code 2 (the arguments) and code 4
//! (`diff --exit-code`) are not failures of an operation, and the codes of a failed write of the
//! output belong to the caller that writes it. See the module documentation of the CLI for which
//! failure of which command ends with which code.

use std::error;
use std::fmt;

use stemma_core::calls::CallLogError;
use stemma_core::failure::{Classify, FailureKind};
use stemma_core::history::HistoryError;
use stemma_core::limit::Exceeded;
use stemma_core::oplog::{EntryHash, OpLogError};
use stemma_core::refs::{BranchName, RefError};
use stemma_core::repository::{
    ApplyPurgeError, CommitError, DiffError, FollowPurgeError, InitError, LogAnchorError,
    MergeBranchError, OpenError, PurgeError, RebaseError, ReservedPrefix, RestoreError,
    RevisionError, SnapshotError, StatusError, SwitchError, TrackError, UpdateError, WorktreeError,
};
use stemma_core::ActorParseError;

use crate::anchor::Anchor;
use crate::cause::{self, Cause};
use crate::network::{HubLimit, NetworkError};
use crate::review::ReviewError;
use crate::{escape_path, ACTOR_ENV};
use stemma_core::limit::Limited;

/// Why an operation fails.
#[derive(Debug)]
pub enum Error {
    /// A step of the review path failed: a pull request, a check, a lease, or the register that
    /// judges them; the error holds the message and the exit code.
    Review(ReviewError),
    /// An operation that speaks to a hub or reads the configuration of a remote failed; the error
    /// holds the message and the exit code.
    Network(NetworkError),
    /// There is no actor, neither as a flag nor in the environment.
    MissingActor,
    /// The flag or the variable is set, but empty. An empty flag does not fall back to the
    /// variable.
    EmptyActor,
    /// The text of the actor is not a valid actor line.
    Actor(ActorParseError),
    /// The flag or the variable holds bytes that are not UTF-8.
    ActorNotUtf8,
    /// The core refused or could not create the repository, or created it and could not make it
    /// durable ([`InitError::NotDurable`]).
    Init(InitError),
    /// The repository cannot be opened.
    Open(OpenError),
    /// The core refused the paths or could not track them. Nothing is tracked, except for
    /// [`TrackError::NotDurable`]; a failed move leaves an entry in the log that names a move that
    /// did not happen (`UpdateError::MoveFailed`).
    Track(TrackError),
    /// A path that `track` refused because it is not spelled as on disk, in a command that runs
    /// below the root: the hint of the core is relative to the root, and the paths of the call are
    /// relative to the directory, so the message names both. The second hint is added only if the
    /// path of the core lies below the directory; the CLI makes it for a `track` below the root.
    TrackSpelling {
        /// The refusal of the core, a [`TrackError::Spelling`] with a hint.
        error: Box<TrackError>,
        /// The directory of the call, relative to the root.
        subdirectory: String,
    },
    /// The core refused the commit or could not make it. Nothing is committed, except for what
    /// [`CommitError::pointer_moved`] says; the snapshot before it may have made an entry.
    Commit(CommitError),
    /// The core could not report the status. If it saved the tracked files before it failed, the
    /// message names the entry of that snapshot ([`StatusError::saved`]), and a failure of
    /// flushing it is part of the message and of the exit code.
    Status(StatusError),
    /// The diff could not be read. The message says which operand failed, or what the snapshot
    /// of the working copy or the store did.
    Diff(DiffError),
    /// The restore was refused or stopped. [`RestoreError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Restore(RestoreError),
    /// The switch was refused or stopped. [`SwitchError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Switch(SwitchError),
    /// The merge was refused or stopped. [`MergeBranchError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Merge(MergeBranchError),
    /// The rebase was refused or stopped. [`RebaseError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Rebase(RebaseError),
    /// The purge was refused, or it could not be planned. Nothing was written.
    Purge(PurgeError),
    /// The purge, its resume, or its abort was refused or stopped.
    /// [`ApplyPurgeError::pending`] says whether its journal stays.
    ApplyPurge(ApplyPurgeError),
    /// `purge --follow` was refused, or it stopped; [`FollowPurgeError::made`] says whether
    /// something was written: a purge, a journal, or a moved pointer.
    FollowPurge(FollowPurgeError),
    /// The core refused the tag or could not make or delete it. An entry of the log can name a
    /// tag that was not made or not deleted ([`UpdateError::MoveFailed`]).
    Tag(UpdateError),
    /// `tag` could not read the references.
    TagRefs(RefError),
    /// `tag` has no commit to tag: no commit is given and the branch of HEAD has none yet.
    NoCommitToTag,
    /// `tag --delete` names a tag that does not exist, or a name that is only a directory of tags.
    NoSuchTag(BranchName),
    /// The core refused the branch or could not create, rename, or delete it. An entry of the log
    /// can name a move that was not made ([`UpdateError::MoveFailed`]) or made in part
    /// ([`UpdateError::PartlyMoved`]).
    Branch(UpdateError),
    /// `branch` could not read the references.
    BranchRefs(RefError),
    /// The START of `branch NAME START` leads to no commit: no such branch, tag, remote
    /// reference, or commit, or a name that is a branch and a tag.
    BranchStart(RevisionError),
    /// `branch` has no commit to start from: no start is given and the branch of HEAD has none yet.
    NoCommitToBranch,
    /// `branch -d` or `branch -m` names a branch that does not exist, or a name that is only a
    /// directory of branches.
    NoSuchBranch(BranchName),
    /// `switch -c` got a qualified form (`heads/NAME`, `tags/NAME`, `remotes/...`) as the name of
    /// a new branch (ADR-008). The core refuses a plain name with such a prefix as
    /// [`UpdateError::ReservedName`].
    ReservedName(ReservedPrefix),
    /// The core refused the worktree or could not add or list it. An entry of the log can name a
    /// worktree that was not added ([`WorktreeError::pointer_moved`] says whether a pointer moved).
    Worktree(WorktreeError),
    /// The history cannot be read: a commit is absent, damaged, or the store failed.
    History(HistoryError),
    /// `log` could not read the working-copy pointer.
    LogRefs(RefError),
    /// The operation log cannot be read.
    OpLog(OpLogError),
    /// `op log` found damage in the entry before the oldest shown one, so the link of the shown
    /// entry to it cannot be checked. Other reasons only give a warning.
    OpLogUnchecked {
        /// The number of the entry that cannot be read.
        number: u64,
        /// What is wrong with it.
        reason: String,
    },
    /// `op log` found damage in the references that decide the outcome of the entries. Other
    /// reasons only give a warning.
    OpLogRefs(RefError),
    /// The entry that an anchor names is not in the log.
    AnchorMissing {
        /// The number of the entry.
        number: u64,
    },
    /// The entry that an anchor names was written before the chain, so it has no hash.
    AnchorUnchained {
        /// The number of the entry.
        number: u64,
    },
    /// The entry that an anchor names has another hash now.
    AnchorMismatch {
        /// The anchor.
        anchor: Anchor,
        /// The hash that the entry has now.
        found: EntryHash,
    },
    /// The arguments or files of a register command are wrong, or the register refuses the
    /// change. Nothing is changed.
    Register(String),
    /// The register, a proof, or a signed statement is not valid or not accepted: damage
    /// (code 5).
    RegisterDamaged(String),
    /// The ID of the log, or the register as it counts for the log, could not be read: the code
    /// follows the kind of the failure (ADR-026).
    LogId(LogAnchorError),
    /// The repository or the register file was made or changed, but the register could not be
    /// written completely or the result could not be written (code 3): a script must not run
    /// `init` again.
    RegisterNotWritten(String),
    /// The operation log has no entry at all. `init` writes entry 1, so entries were lost or the
    /// repository was tampered with.
    EmptyLog,
    /// The call log cannot take an entry or cannot be read (ADR-037): code 5 for damage, 6 for a
    /// lock that stays held, and 1 otherwise. Before an operation it refuses the call, and the
    /// operation does not run.
    CallLog(CallLogError),
    /// An operation of the agent interface changed something, but its entry in the call log could
    /// not be written although the check before it passed (ADR-037, decision 5): code 3.
    CallNotRecorded(CallLogError),
    /// The call log could not be pruned (ADR-037, decision 9): code 3 if its start is in place
    /// but the storage failed in a later step, 5 for damage (also after the start, as a second
    /// run does not repair it), 6 for a lock that stays held, and 1 otherwise.
    PruneCalls(CallLogError),
    /// A limit of the agent interface is reached (ADR-038, decision 7): code 6, and the operation
    /// did not run. The entry of the refused call carries the line `limited`; if it could not be
    /// written, the failure of the call log is part of the message, and the code stays 6.
    Limited {
        /// The limit and when a later call can pass it.
        exceeded: Exceeded,
        /// The failure to write the entry of the refused call, if it failed.
        unrecorded: Option<CallLogError>,
        /// The warning that the limits of the policy could not be read, so the defaults held.
        warning: Option<String>,
    },
    /// The call log could not be read to count the calls against the limits (ADR-038,
    /// decision 2): code 5 for damage in the entries of the window, 1 otherwise. The operation
    /// did not run.
    LimitCount {
        /// Why the call log could not be read.
        error: CallLogError,
        /// The warning that the limits of the policy could not be read, so the defaults held.
        warning: Option<String>,
    },
}

/// The limit that a call met, as [`Error::limit`] gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitMet<'a> {
    /// The local limit refused the call before its operation (ADR-038, decision 7).
    Local(&'a Exceeded),
    /// A hub answered the call with 429 (ADR-038, decision 8).
    Hub(&'a HubLimit),
}

impl LimitMet<'_> {
    /// The limit as the line `limited` of the entry names it.
    #[must_use]
    pub fn limited(&self) -> Limited {
        match self {
            Self::Local(exceeded) => Limited::Local(exceeded.limit()),
            Self::Hub(_) => Limited::Hub,
        }
    }

    /// The field `limit` of the envelope of a tool (ADR-038, decisions 7 and 8): for the local
    /// limit `scope`, `class`, `allowed`, `window` in seconds, and `retry_after`; for a hub
    /// `scope` and, if the hub gave `Retry-After` in seconds, `retry_after`.
    #[must_use]
    pub fn json(&self) -> String {
        match self {
            Self::Local(exceeded) => {
                let limit = exceeded.limit();
                format!(
                    "{{\"scope\":\"{}\",\"class\":\"{}\",\"allowed\":{},\"window\":{},\
                     \"retry_after\":{}}}",
                    limit.scope().word(),
                    limit.class().word(),
                    limit.count(),
                    limit.window().seconds(),
                    exceeded.retry_after()
                )
            }
            Self::Hub(hub) => match hub.retry_after {
                Some(seconds) => format!("{{\"scope\":\"hub\",\"retry_after\":{seconds}}}"),
                None => "{\"scope\":\"hub\"}".to_owned(),
            },
        }
    }
}

/// The exit code of a failure of the given kind (ADR-018): 6 if a lock is held, 5 if the repository
/// is damaged, 1 otherwise. Code 4 is taken by `diff --exit-code`.
#[must_use]
pub fn by_kind(kind: FailureKind) -> u8 {
    match kind {
        FailureKind::Locked => 6,
        FailureKind::Damaged => 5,
        FailureKind::Other => 1,
    }
}

/// Whether the failed `commit` moved a pointer: the error says so itself, or it is the snapshot
/// before the commit that moved the working-copy commit and could not flush it.
#[must_use]
pub fn pointer_moved(error: &CommitError) -> bool {
    error.pointer_moved()
        || matches!(
            error,
            CommitError::Snapshot(SnapshotError::Update(update)) if update.pointer_moved()
        )
}

impl Error {
    /// The error of a mode that cannot be read ([`Mode::of`](stemma_core::register::Mode::of)):
    /// damage (code 5), except a register file in an open conflict, which a human resolves
    /// (code 1).
    #[must_use]
    pub fn unreadable_mode(error: &stemma_core::register::ModeError) -> Self {
        match error {
            stemma_core::register::ModeError::Conflicted => {
                Self::Register(format!("the actor register cannot be read: {error}"))
            }
            _ => Self::RegisterDamaged(error.to_string()),
        }
    }

    /// The snapshot error that the error of an operation carries, if it carries one.
    #[must_use]
    pub fn snapshot(&self) -> Option<&SnapshotError> {
        match self {
            Self::Track(TrackError::Snapshot(error))
            | Self::Commit(CommitError::Snapshot(error))
            | Self::Status(StatusError::Snapshot(error))
            | Self::Diff(DiffError::Snapshot(error))
            | Self::Restore(RestoreError::Snapshot(error))
            | Self::Switch(SwitchError::Snapshot(error))
            | Self::Rebase(RebaseError::Snapshot(error))
            | Self::Merge(MergeBranchError::Snapshot(error))
            | Self::ApplyPurge(ApplyPurgeError::Snapshot(error)) => Some(error),
            _ => None,
        }
    }

    /// The limit that the call met (ADR-038, decisions 7 and 8): the local one, which refused it
    /// before its operation, or the one of a hub, which answered 429. `None` for every other
    /// failure; a 429 of a hub is named only with code 6.
    #[must_use]
    pub fn limit(&self) -> Option<LimitMet<'_>> {
        match self {
            Self::Limited { exceeded, .. } => Some(LimitMet::Local(exceeded)),
            Self::Network(error) => error.hub_limit().map(LimitMet::Hub),
            _ => None,
        }
    }

    /// The cause of the failure as data (ADR-039, decision 3), or `None` for a failure that has
    /// none. It is not named `cause`, as [`std::error::Error::cause`] would shadow it behind a
    /// `Box`. A cause is given only with the code of its kind: a failure that ends with another
    /// code, such as 3 for a pointer that moved before it or 5 for damage, has none, as the code
    /// decides what the caller does then.
    #[must_use]
    pub fn failure_cause(&self) -> Option<Cause> {
        let cause = match self {
            Self::Review(error) => error.failure_cause().cloned(),
            Self::Network(error) => error.failure_cause().cloned(),
            Self::Track(error) => cause::of_track(error),
            Self::TrackSpelling { error, .. } => cause::of_track(error),
            Self::Commit(error) => cause::of_commit(error),
            Self::Status(error) => cause::of_status(error),
            Self::Diff(error) => cause::of_diff(error),
            Self::Restore(error) => cause::of_restore(error),
            Self::Switch(error) => cause::of_switch(error),
            Self::Merge(error) => cause::of_merge(error),
            Self::Rebase(error) => cause::of_rebase(error),
            Self::Worktree(error) => cause::of_worktree(error),
            Self::Tag(error) | Self::Branch(error) => cause::of_update(error),
            Self::TagRefs(error) | Self::BranchRefs(error) | Self::LogRefs(error) => {
                cause::of_ref(error)
            }
            Self::OpLog(error) => cause::of_log(error),
            Self::CallLog(error) | Self::PruneCalls(error) => cause::of_call_log(error),
            Self::Purge(error) => cause::of_purge(error),
            Self::ApplyPurge(error) => cause::of_apply_purge(error),
            Self::FollowPurge(error) => cause::of_follow_purge(error),
            Self::LogId(error) => cause::of_log_anchor(error),
            _ => None,
        }?;
        (cause.code() == self.code()).then_some(cause)
    }

    /// The exit code of the failure (ADR-018).
    #[must_use]
    pub fn code(&self) -> u8 {
        // The order of the arms matters: the arms for code 3 come first, so that a result that is
        // incomplete or not durable ends with 3 whatever the cause was, and the arms that call
        // `by_kind` come after them.
        match self {
            Self::Init(InitError::NotDurable { .. })
            | Self::Track(TrackError::NotDurable { .. })
            | Self::RegisterNotWritten(_)
            | Self::CallNotRecorded(_) => 3,
            Self::PruneCalls(error) if error.pruned() => 3,
            // The take-over is made, but not flushed; the command stopped there.
            error
                if matches!(
                    error.snapshot(),
                    Some(SnapshotError::TakeOver(update))
                        if matches!(**update, UpdateError::NotDurable { .. })
                ) =>
            {
                3
            }
            Self::Restore(error) if error.pointer_moved() => 3,
            Self::Switch(error) if error.pointer_moved() => 3,
            Self::Rebase(error) if error.pointer_moved() => 3,
            Self::Merge(error) if error.pointer_moved() => 3,
            Self::Tag(error) if error.pointer_moved() => 3,
            Self::Branch(error) if error.pointer_moved() => 3,
            // The entry of the snapshot that came first does not make the code 3: the failure after
            // it keeps its own code, as for `commit` and `op restore`, unless the flush of the
            // snapshot failed.
            Self::Worktree(error) if error.pointer_moved() || error.wrote_its_entry() => 3,
            Self::Commit(error) if pointer_moved(error) => 3,
            Self::Status(error) if error.not_durable() => 3,
            Self::Diff(error) if error.not_durable() => 3,
            Self::ApplyPurge(error) if error.made() => 3,
            Self::FollowPurge(error) if error.made() => 3,
            Self::ApplyPurge(ApplyPurgeError::Snapshot(SnapshotError::Update(error)))
                if error.pointer_moved() =>
            {
                3
            }
            Self::Review(error) => error.code(),
            Self::Network(error) => error.code(),
            Self::Init(error) => by_kind(error.kind()),
            Self::Open(error) => by_kind(error.kind()),
            Self::Track(error) => by_kind(error.kind()),
            Self::TrackSpelling { error, .. } => by_kind(error.kind()),
            Self::Commit(error) => by_kind(error.kind()),
            Self::Status(error) => by_kind(error.kind()),
            Self::Diff(error) => by_kind(error.kind()),
            Self::Restore(error) => by_kind(error.kind()),
            Self::Switch(error) => by_kind(error.kind()),
            Self::Rebase(error) => by_kind(error.kind()),
            Self::Merge(error) => by_kind(error.kind()),
            Self::History(error) => by_kind(error.kind()),
            Self::Tag(error) => by_kind(error.kind()),
            Self::TagRefs(error) => by_kind(error.kind()),
            Self::Branch(error) => by_kind(error.kind()),
            Self::BranchRefs(error) => by_kind(error.kind()),
            Self::BranchStart(error) => by_kind(error.kind()),
            Self::Worktree(error) => by_kind(error.kind()),
            // `init` writes the file, so a repository without it lost it: damage, as for `op log`.
            Self::LogRefs(RefError::NoWorkingCopy { .. }) => 5,
            Self::LogRefs(error) => by_kind(error.kind()),
            Self::OpLog(error) => by_kind(error.kind()),
            Self::CallLog(error) => by_kind(error.kind()),
            Self::Limited { .. } => 6,
            Self::LimitCount { error, .. } => by_kind(error.kind()),
            Self::PruneCalls(error) => by_kind(error.kind()),
            Self::OpLogUnchecked { .. } => by_kind(FailureKind::Damaged),
            Self::OpLogRefs(error) => by_kind(error.kind()),
            Self::Purge(error) => by_kind(error.kind()),
            Self::ApplyPurge(error) => by_kind(error.kind()),
            Self::FollowPurge(error) => by_kind(error.kind()),
            Self::LogId(error) => by_kind(error.kind()),
            Self::AnchorMissing { .. }
            | Self::AnchorUnchained { .. }
            | Self::AnchorMismatch { .. }
            | Self::RegisterDamaged(_)
            | Self::EmptyLog => 5,
            Self::MissingActor
            | Self::EmptyActor
            | Self::ActorNotUtf8
            | Self::Actor(_)
            | Self::Register(_)
            | Self::NoCommitToTag
            | Self::NoSuchTag(_)
            | Self::NoCommitToBranch
            | Self::NoSuchBranch(_)
            | Self::ReservedName(_) => 1,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Review(error) => error.fmt(f),
            Self::Network(error) => error.fmt(f),
            Self::MissingActor => write!(
                f,
                "no actor: pass `--actor \"human <id>\"` or set {ACTOR_ENV}; an agent is \
                 `agent <id> model=<model> session=<session> sponsor=<sponsor>`"
            ),
            Self::EmptyActor => write!(
                f,
                "the actor is empty: `--actor` or {ACTOR_ENV} is set to an empty value; pass \
                 `human <id>` or `agent <id> model=<model> session=<session> sponsor=<sponsor>`"
            ),
            Self::Actor(error) => write!(f, "invalid actor: {error}"),
            Self::ActorNotUtf8 => write!(
                f,
                "the actor is not valid UTF-8: `--actor` or {ACTOR_ENV} holds bytes that are not \
                 UTF-8"
            ),
            Self::Init(error) => error.fmt(f),
            Self::Open(error @ OpenError::NoRepositoryAbove { .. }) => write!(
                f,
                "{error}; run the command in a repository or below it, name a directory of one \
                 with `-C`, or make one with `stemma init`"
            ),
            Self::Open(error) => error.fmt(f),
            Self::Track(error) => error.fmt(f),
            Self::TrackSpelling {
                error,
                subdirectory,
            } => {
                error.fmt(f)?;
                match &**error {
                    TrackError::Spelling {
                        on_disk: Some(on_disk),
                        ..
                    } => match on_disk.strip_prefix(&format!("{subdirectory}/")) {
                        Some(here) => write!(
                            f,
                            "; from `{}`, write `{}`",
                            escape_path(subdirectory),
                            escape_path(here)
                        ),
                        None => Ok(()),
                    },
                    _ => Ok(()),
                }
            }
            Self::Commit(CommitError::Snapshot(SnapshotError::Update(
                UpdateError::NotDurable { entry, source },
            ))) => write!(
                f,
                "saved the working copy as entry {} of the operation log, but flushing failed: \
                 {source}; the commit was not made, and `stemma commit` can be run again",
                entry.number()
            ),
            Self::Commit(error)
                if matches!(
                    error.failure(),
                    CommitError::Update(UpdateError::PartlyMoved { .. })
                ) =>
            {
                write!(
                    f,
                    "{error}; `stemma commit` run again finishes the commit, and the message of \
                     that call is not used"
                )
            }
            Self::Commit(error) => error.fmt(f),
            Self::Status(error) => error.fmt(f),
            Self::Diff(error) => error.fmt(f),
            Self::Restore(error) => error.fmt(f),
            Self::Switch(error) => error.fmt(f),
            Self::Rebase(error) => error.fmt(f),
            Self::Merge(error) => error.fmt(f),
            Self::Worktree(error) => error.fmt(f),
            Self::Purge(error) => error.fmt(f),
            Self::ApplyPurge(error) => error.fmt(f),
            Self::FollowPurge(error) => error.fmt(f),
            Self::OpLog(error) => error.fmt(f),
            Self::CallLog(error) | Self::PruneCalls(error) => error.fmt(f),
            Self::Limited {
                exceeded,
                unrecorded,
                warning,
            } => {
                exceeded.fmt(f)?;
                if let Some(error) = unrecorded {
                    write!(
                        f,
                        "; the refused call was not recorded in the call log: {error}"
                    )?;
                }
                if let Some(warning) = warning {
                    write!(f, "\nstemma: {warning}")?;
                }
                Ok(())
            }
            Self::LimitCount { error, warning } => {
                write!(
                    f,
                    "the call log cannot be read to count the calls against the limit per actor \
                     (ADR-038), so the call did not run: {error}"
                )?;
                if error.kind() == FailureKind::Damaged {
                    write!(
                        f,
                        "; `stemma op calls` shows the damage, and a human repairs it or prunes \
                         the log with `stemma op prune-calls`"
                    )?;
                }
                if let Some(warning) = warning {
                    write!(f, "\nstemma: {warning}")?;
                }
                Ok(())
            }
            Self::CallNotRecorded(error) => write!(
                f,
                "the operation ran and may have changed the repository or a hub, but its call was \
                 not recorded: {error}"
            ),
            Self::OpLogUnchecked { number, reason } => write!(
                f,
                "the link of the oldest shown entry to entry {number} cannot be checked, as the \
                 entry is damaged: {reason}; `stemma op verify` checks the whole log"
            ),
            Self::History(error) => {
                write!(f, "could not read the history: {error}")?;
                if error.kind() == FailureKind::Damaged {
                    write!(
                        f,
                        "; the object store lost a commit or holds a damaged one, so a person \
                         restores it from a copy of the repository"
                    )?;
                }
                Ok(())
            }
            Self::LogRefs(error) => {
                write!(f, "could not read the working-copy commit: {error}")?;
                if matches!(error, RefError::NoWorkingCopy { .. }) {
                    write!(f, "; `init` writes the file, so it was removed or lost")?;
                }
                Ok(())
            }
            Self::Tag(error) => error.fmt(f),
            Self::TagRefs(error) => write!(f, "could not read the references: {error}"),
            Self::NoCommitToTag => f.write_str(
                "there is no commit to tag: the branch of HEAD has none yet; name a commit",
            ),
            Self::NoSuchTag(name) => write!(f, "there is no tag `{name}` to delete"),
            Self::Branch(error) => error.fmt(f),
            Self::BranchRefs(error) => write!(f, "could not read the references: {error}"),
            Self::BranchStart(error) => write!(f, "the start of the branch: {error}"),
            Self::NoCommitToBranch => f.write_str(
                "there is no commit to start the branch from: the branch of HEAD has none yet; \
                 name a start (a branch, a tag, a remote reference, or a commit)",
            ),
            Self::NoSuchBranch(name) => write!(f, "there is no branch `{name}`"),
            Self::ReservedName(error) => error.fmt(f),
            Self::OpLogRefs(error) => write!(
                f,
                "could not read the references, so the outcome of the newest entries is not \
                 known: {error}"
            ),
            Self::AnchorMissing { number } => write!(
                f,
                "the anchor names entry {number}, but the log has no such entry: the entry was \
                 lost, or the anchor belongs to another repository"
            ),
            Self::AnchorUnchained { number } => write!(
                f,
                "the anchor names entry {number}, but that entry was written before the hash \
                 chain and has no hash: the entry was replaced, or the anchor belongs to another \
                 repository"
            ),
            Self::AnchorMismatch { anchor, found } => write!(
                f,
                "entry {} has the hash {found}, not the hash {} of the anchor: the log was \
                 changed and its chain computed again since the anchor was taken",
                anchor.number, anchor.hash
            ),
            Self::Register(message)
            | Self::RegisterDamaged(message)
            | Self::RegisterNotWritten(message) => f.write_str(message),
            Self::LogId(error) => error.fmt(f),
            Self::EmptyLog => write!(
                f,
                "the operation log is empty: `init` always writes entry 1, so entries were lost \
                 or the repository was tampered with"
            ),
        }
    }
}

impl error::Error for Error {}

impl From<NetworkError> for Error {
    fn from(error: NetworkError) -> Self {
        Self::Network(error)
    }
}

impl From<ReviewError> for Error {
    fn from(error: ReviewError) -> Self {
        Self::Review(error)
    }
}
