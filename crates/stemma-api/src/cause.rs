//! The cause of a failure as data (ADR-039, decisions 3 and 4).
//!
//! A failure of the cases that ADR-039 names (a held lock, a reference that moved, a branch that
//! another worktree has checked out, a lease, the owner of the working copy, the merge gate)
//! carries an object `cause` with a field `kind` and the fields of that kind. The code of the
//! failure stays that of ADR-018; the cause tells the cases of one code apart. The other failures
//! have no cause.
//!
//! The kinds and their fields:
//!
//! - `locked` (code 6): `file`, the lock file of the references or of the call log
//!   (`calls.lock`), or `null` for the writer of the operation log that lost every race for a
//!   number; `retry`, whether stemma knows that waiting can release the lock (amended by
//!   STEMMA-492).
//! - `stale` (code 1): `refs`, one item per reference with `ref`, `expected`, and `found`; an item
//!   of a hub also has `remote`, `expected_entry`, and `entry`.
//! - `checked-out` (code 1): `branch`, `worktree`.
//! - `lease-held` (code 1): `branch`, `expires`, and `holder` (local) or `identity` and `remote`
//!   (hub).
//! - `no-lease` (code 1): `branch`.
//! - `not-owner` (code 1): `owner`.
//! - `gate-conflict` (code 1): `pull`, `tip`.
//! - `not-checked` (code 1): `pull`, `level`, `tip`.
//! - `pull-moved` (code 1): `pull`.
//! - `gate-contended` (code 6): `pull`, `attempts`.
//!
//! A new kind is added without raising `schema`, as a new field is (ADR-018); a caller that meets
//! a kind it does not know acts on the code. Renaming or removing a kind or one of its fields
//! raises `schema`.
//!
//! The core wraps its errors in each other, and [`std::error::Error::source`] leaves the wrapped
//! error out (`stemma_core::failure`), so the functions of this module look through the wrappers
//! of the operations that the layer offers, as [`Classify`](stemma_core::failure::Classify) does
//! for the kind of a failure.

use std::path::PathBuf;

use stemma_core::calls::CallLogError;
use stemma_core::lease::Held;
use stemma_core::object::CommitId;
use stemma_core::oplog::OpLogError;
use stemma_core::policy::RiskLevel;
use stemma_core::protocol::record::{Move, StaleReference};
use stemma_core::protocol::refusal::{RefusalReason, Refused};
use stemma_core::protocol::{ErrorMessage, RecordHash};
use stemma_core::refs::{BranchName, Head, LockHolder, RefError};
use stemma_core::register::{Identity, IdentityKind};
use stemma_core::remote::RemoteName;
use stemma_core::repository::{
    AnchorFailure, ApplyPurgeError, CheckError, CheckoutError, CommitError, DiffError, FetchError,
    FollowPurgeError, GateError, HubCheckError, LeaseError, LogAnchorError, MergeBranchError,
    PinError, PullError, PurgeError, PushError, RebaseError, RemoteConfigError, RestoreError,
    RewriteError, SnapshotError, StatusError, SwitchError, TrackError, UnfollowedError,
    UpdateError, WorktreeError,
};
use stemma_core::Actor;

use crate::json::{quote, JSON_SCHEMA};

/// Why an operation failed, as far as a caller acts on it (ADR-039, decision 3). It is
/// `non_exhaustive` as the list of kinds is: a new kind comes without a new `schema`, and a
/// caller that does not know it acts on the code.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    /// Another call holds the lock of the references or of the call log, or the writer of the
    /// operation log lost every race for a number.
    Locked {
        /// The lock file of the references or of the call log, as the message names it. `None` is
        /// no unknown file: it is the writer of the operation log, which takes no lock file and
        /// lost every race for a number.
        file: Option<PathBuf>,
        /// Whether stemma knows that waiting can release the lock: a running process holds it,
        /// also another call of this process, as the core keeps one list of the locks of the
        /// whole process, or the writer of the operation log lost a race. It is `false` for a
        /// lock that a command on another host made, a lock file of another form, and a lock
        /// whose guard could not be taken: stemma cannot tell whether the holder still runs, so
        /// a human checks it before removing the file.
        retry: bool,
    },
    /// A reference moved between the read and the swap, locally or on a hub.
    Stale {
        /// Each reference that moved.
        refs: Vec<StaleRef>,
    },
    /// Another worktree has the branch checked out.
    CheckedOut {
        /// The branch.
        branch: BranchName,
        /// The worktree that has it checked out.
        worktree: String,
    },
    /// Another actor holds the lease of the branch, locally or on a hub.
    LeaseHeld {
        /// The branch.
        branch: BranchName,
        /// The end of the lease, in seconds since the Unix epoch.
        expires: i64,
        /// Who holds it.
        holder: Holder,
    },
    /// The caller holds no valid lease of the branch (`pr open`).
    NoLease {
        /// The branch.
        branch: BranchName,
    },
    /// Another actor owns the working copy.
    NotOwner {
        /// The owner.
        owner: Actor,
    },
    /// The merge of the pull request onto the tip of `main` is not clean.
    GateConflict {
        /// The number of the pull request.
        pull: u64,
        /// The tip of `main` that the gate merged onto.
        tip: CommitId,
    },
    /// The checks of the pull request no longer count, as `main` moved.
    NotChecked {
        /// The number of the pull request.
        pull: u64,
        /// The risk level of the change.
        level: RiskLevel,
        /// The tip of `main` that the gate merged onto.
        tip: CommitId,
    },
    /// The branch of the pull request moved after the opening.
    PullMoved {
        /// The number of the pull request.
        pull: u64,
    },
    /// `main` moved in every attempt of the merge gate, locally or on a hub.
    GateContended {
        /// The number of the pull request.
        pull: u64,
        /// The attempts made.
        attempts: u32,
    },
}

/// Who holds a lease.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Holder {
    /// The holder of the lease file of this repository.
    Local(Actor),
    /// The write owner of the branch on a hub (ADR-025).
    Hub {
        /// The identity of the register that the hub names.
        identity: Identity,
        /// The remote of the hub.
        remote: RemoteName,
    },
}

/// One reference that moved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StaleRef {
    /// `heads/<name>`, `HEAD`, or `working-copy`; for a hub `heads/<name>` or `tags/<name>`. A
    /// local tag that moved (`RefError::StaleTag`) is no case of ADR-039 and has no cause.
    pub reference: String,
    /// What the caller expected.
    pub expected: RefValue,
    /// What the reference holds.
    pub found: RefValue,
    /// The fields of a reference on a hub.
    pub hub: Option<HubStale>,
}

/// The fields of a reference on a hub that moved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HubStale {
    /// The remote of the hub.
    pub remote: RemoteName,
    /// The `previous` of the sender's update: the last record entry of the name as the clone
    /// knows it.
    pub expected_entry: Option<RecordHash>,
    /// The last record entry of the name that the hub has.
    pub entry: Option<RecordHash>,
}

/// The value of a reference in a [`StaleRef`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RefValue {
    /// No value: a branch that does not exist, a first commit, or a value that the hub left out.
    None,
    /// A commit.
    Commit(CommitId),
    /// The parents of the working-copy commit, for a `commit` whose branch moved.
    Commits(Vec<CommitId>),
    /// The branch that HEAD names.
    Branch(BranchName),
}

impl RefValue {
    fn of(commit: Option<&CommitId>) -> Self {
        commit.map_or(Self::None, |id| Self::Commit(*id))
    }

    fn of_head(head: &Head) -> Self {
        match head {
            Head::Branch(name) => Self::Branch(name.clone()),
            Head::Detached(id) => Self::Commit(*id),
        }
    }

    fn json(&self) -> String {
        match self {
            Self::None => "null".to_owned(),
            Self::Commit(id) => quote(&id.to_string()),
            Self::Commits(ids) => {
                let ids: Vec<String> = ids.iter().map(|id| quote(&id.to_string())).collect();
                format!("[{}]", ids.join(","))
            }
            Self::Branch(name) => quote(name.as_str()),
        }
    }
}

fn hash_json(hash: Option<&RecordHash>) -> String {
    hash.map_or_else(|| "null".to_owned(), |hash| quote(&hash.to_string()))
}

impl StaleRef {
    fn json(&self) -> String {
        let mut text = format!(
            "{{\"ref\":{},\"expected\":{},\"found\":{}",
            quote(&self.reference),
            self.expected.json(),
            self.found.json()
        );
        if let Some(hub) = &self.hub {
            text.push_str(&format!(
                ",\"remote\":{},\"expected_entry\":{},\"entry\":{}",
                quote(hub.remote.as_str()),
                hash_json(hub.expected_entry.as_ref()),
                hash_json(hub.entry.as_ref())
            ));
        }
        text.push('}');
        text
    }
}

impl Cause {
    /// The name of the kind, the field `kind` of the object.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Locked { .. } => "locked",
            Self::Stale { .. } => "stale",
            Self::CheckedOut { .. } => "checked-out",
            Self::LeaseHeld { .. } => "lease-held",
            Self::NoLease { .. } => "no-lease",
            Self::NotOwner { .. } => "not-owner",
            Self::GateConflict { .. } => "gate-conflict",
            Self::NotChecked { .. } => "not-checked",
            Self::PullMoved { .. } => "pull-moved",
            Self::GateContended { .. } => "gate-contended",
        }
    }

    /// The exit code of a failure of this kind (ADR-018): 6 for `locked` and `gate-contended`, 1
    /// for the others.
    #[must_use]
    pub fn code(&self) -> u8 {
        match self {
            Self::Locked { .. } | Self::GateContended { .. } => 6,
            _ => 1,
        }
    }

    /// The object `cause`: the field `kind` and the fields of that kind, on one line and without
    /// a line break.
    #[must_use]
    pub fn json(&self) -> String {
        let fields = match self {
            Self::Locked { file, retry } => format!(
                "\"file\":{},\"retry\":{retry}",
                file.as_ref()
                    .map_or_else(|| "null".to_owned(), |path| quote(&path.to_string_lossy()))
            ),
            Self::Stale { refs } => {
                let refs: Vec<String> = refs.iter().map(StaleRef::json).collect();
                format!("\"refs\":[{}]", refs.join(","))
            }
            Self::CheckedOut { branch, worktree } => format!(
                "\"branch\":{},\"worktree\":{}",
                quote(branch.as_str()),
                quote(worktree)
            ),
            Self::LeaseHeld {
                branch,
                expires,
                holder,
            } => {
                let holder = match holder {
                    Holder::Local(actor) => format!("\"holder\":{}", quote(&actor.to_string())),
                    Holder::Hub { identity, remote } => format!(
                        "\"identity\":{{\"kind\":{},\"id\":{}}},\"remote\":{}",
                        quote(match identity.kind() {
                            IdentityKind::Human => "human",
                            IdentityKind::Agent => "agent",
                        }),
                        quote(identity.id()),
                        quote(remote.as_str())
                    ),
                };
                format!(
                    "\"branch\":{},\"expires\":{expires},{holder}",
                    quote(branch.as_str())
                )
            }
            Self::NoLease { branch } => format!("\"branch\":{}", quote(branch.as_str())),
            Self::NotOwner { owner } => format!("\"owner\":{}", quote(&owner.to_string())),
            Self::GateConflict { pull, tip } => {
                format!("\"pull\":{pull},\"tip\":{}", quote(&tip.to_string()))
            }
            Self::NotChecked { pull, level, tip } => format!(
                "\"pull\":{pull},\"level\":{},\"tip\":{}",
                level.number(),
                quote(&tip.to_string())
            ),
            Self::PullMoved { pull } => format!("\"pull\":{pull}"),
            Self::GateContended { pull, attempts } => {
                format!("\"pull\":{pull},\"attempts\":{attempts}")
            }
        };
        format!("{{\"kind\":{},{fields}}}", quote(self.kind()))
    }

    /// The line that a command with `--json` writes last when it fails with this cause
    /// (ADR-039, decision 4): `{"schema": 1, "cause": {...}}` and a newline.
    #[must_use]
    pub fn line(&self) -> String {
        format!("{{\"schema\":{JSON_SCHEMA},\"cause\":{}}}\n", self.json())
    }
}

// The causes of the errors of the core. Each function looks through the wrappers of one error and
// returns the cause of the error that decides the failure, or `None` if it has none.

/// The cause of an error of the references.
#[must_use]
pub(crate) fn of_ref(error: &RefError) -> Option<Cause> {
    match error {
        RefError::Locked { path, holder } => Some(Cause::Locked {
            file: Some(path.clone()),
            retry: matches!(holder, LockHolder::Running { .. } | LockHolder::ThisProcess),
        }),
        RefError::Stale {
            name,
            expected,
            found,
        } => Some(Cause::Stale {
            refs: vec![StaleRef {
                reference: format!("heads/{name}"),
                expected: RefValue::of(expected.as_ref()),
                found: RefValue::of(found.as_ref()),
                hub: None,
            }],
        }),
        RefError::StaleHead { expected, found } => Some(Cause::Stale {
            refs: vec![StaleRef {
                reference: "HEAD".to_owned(),
                expected: RefValue::of_head(expected),
                found: RefValue::of_head(found),
                hub: None,
            }],
        }),
        RefError::StaleWorkingCopy { expected, found } => Some(Cause::Stale {
            refs: vec![StaleRef {
                reference: "working-copy".to_owned(),
                expected: RefValue::Commit(*expected),
                found: RefValue::Commit(*found),
                hub: None,
            }],
        }),
        RefError::CheckedOut { name, worktree } => Some(Cause::CheckedOut {
            branch: name.clone(),
            worktree: worktree.clone(),
        }),
        _ => None,
    }
}

/// The cause of an error of the operation log: `locked` for a writer that lost every race for a
/// number.
#[must_use]
pub(crate) fn of_log(error: &OpLogError) -> Option<Cause> {
    match error {
        OpLogError::Contended { .. } => Some(Cause::Locked {
            file: None,
            retry: true,
        }),
        _ => None,
    }
}

/// The cause of an error of the call log (ADR-037): `locked` for a lock of the call log that
/// another process held for longer than one second, with the lock file it names.
#[must_use]
pub(crate) fn of_call_log(error: &CallLogError) -> Option<Cause> {
    match error {
        CallLogError::Locked(error) => of_ref(error),
        _ => None,
    }
}

/// The cause of a failed move of a pointer.
#[must_use]
pub(crate) fn of_update(error: &UpdateError) -> Option<Cause> {
    match error {
        UpdateError::Refs(error)
        | UpdateError::MoveFailed { source: error, .. }
        | UpdateError::PartlyMoved { source: error, .. }
        | UpdateError::NotDurable { source: error, .. } => of_ref(error),
        UpdateError::Log(error) => of_log(error),
        _ => None,
    }
}

/// The cause of a failed snapshot: `not-owner` for another actor than the owner of the working
/// copy, or the cause of the move.
#[must_use]
pub(crate) fn of_snapshot(error: &SnapshotError) -> Option<Cause> {
    match error {
        SnapshotError::NotOwner { owner, .. } => Some(Cause::NotOwner {
            owner: (**owner).clone(),
        }),
        SnapshotError::Update(error) => of_update(error),
        SnapshotError::TakeOver(error) => of_update(error),
        SnapshotError::Refs(error) => of_ref(error),
        _ => None,
    }
}

/// The cause of a failed commit: `stale` for a branch that is not at the parents of the
/// working-copy commit, or the cause of the snapshot or the move.
#[must_use]
pub(crate) fn of_commit(error: &CommitError) -> Option<Cause> {
    match error {
        CommitError::BranchMoved {
            branch,
            parents,
            tip,
        } => Some(Cause::Stale {
            refs: vec![StaleRef {
                reference: format!("heads/{branch}"),
                expected: RefValue::Commits(parents.clone()),
                found: RefValue::of(tip.as_ref()),
                hub: None,
            }],
        }),
        CommitError::Snapshot(error) | CommitError::Tip(error) => of_snapshot(error),
        CommitError::Refs(error) => of_ref(error),
        CommitError::Update(error) => of_update(error),
        CommitError::Log(error) => of_log(error),
        CommitError::AfterSnapshot { source, .. } => of_commit(source),
        _ => None,
    }
}

/// The cause of a failed `track`.
#[must_use]
pub(crate) fn of_track(error: &TrackError) -> Option<Cause> {
    match error {
        TrackError::Snapshot(error) => of_snapshot(error),
        _ => None,
    }
}

/// The cause of a failed `status`.
#[must_use]
pub(crate) fn of_status(error: &StatusError) -> Option<Cause> {
    match error {
        StatusError::Update(error) => of_update(error),
        StatusError::Snapshot(error) => of_snapshot(error),
        StatusError::Refs { source, .. } => of_ref(source),
        _ => None,
    }
}

/// The cause of a failed `diff`.
#[must_use]
pub(crate) fn of_diff(error: &DiffError) -> Option<Cause> {
    match error {
        DiffError::Snapshot(error) => of_snapshot(error),
        DiffError::Refs(error) => of_ref(error),
        DiffError::AfterSnapshot { source, .. } => of_diff(source),
        _ => None,
    }
}

fn of_checkout(error: &CheckoutError) -> Option<Cause> {
    match error {
        CheckoutError::Snapshot(error) => of_snapshot(error),
        _ => None,
    }
}

/// The cause of a failed `op restore`.
#[must_use]
pub(crate) fn of_restore(error: &RestoreError) -> Option<Cause> {
    match error {
        RestoreError::Update(error) => of_update(error),
        RestoreError::Log(error) => of_log(error),
        RestoreError::Refs(error) => of_ref(error),
        RestoreError::Snapshot(error) => of_snapshot(error),
        RestoreError::Checkout(error) => of_checkout(error),
        RestoreError::AfterSnapshot { source, .. } => of_restore(source),
        _ => None,
    }
}

/// The cause of a failed `switch`: `checked-out` for a branch that another worktree has, or the
/// cause of the snapshot or the move.
#[must_use]
pub(crate) fn of_switch(error: &SwitchError) -> Option<Cause> {
    match error {
        SwitchError::Update(error) => of_update(error),
        SwitchError::Log(error) => of_log(error),
        SwitchError::Refs(error) => of_ref(error),
        SwitchError::Snapshot(error) | SwitchError::Read(error) => of_snapshot(error),
        SwitchError::Checkout(error) => of_checkout(error),
        SwitchError::AfterSnapshot { source, .. } => of_switch(source),
        _ => None,
    }
}

fn of_unfollowed(error: &UnfollowedError) -> Option<Cause> {
    match error {
        UnfollowedError::Log(error) => of_log(error),
        _ => None,
    }
}

fn of_rewrite(error: &RewriteError) -> Option<Cause> {
    match error {
        RewriteError::Update(error) => of_update(error),
        RewriteError::Log(error) => of_log(error),
        RewriteError::Refs(error) => of_ref(error),
        RewriteError::Snapshot(error) | RewriteError::Read(error) => of_snapshot(error),
        RewriteError::Checkout(error) => of_checkout(error),
        RewriteError::AfterSnapshot { source, .. } => of_rewrite(source),
        _ => None,
    }
}

/// The cause of a failed `merge`.
#[must_use]
pub(crate) fn of_merge(error: &MergeBranchError) -> Option<Cause> {
    match error {
        MergeBranchError::Update(error) => of_update(error),
        MergeBranchError::Refs(error) => of_ref(error),
        MergeBranchError::Log(error) => of_log(error),
        MergeBranchError::Snapshot(error) | MergeBranchError::Read(error) => of_snapshot(error),
        MergeBranchError::Rewrite(error) => of_rewrite(error),
        MergeBranchError::AfterSnapshot { source, .. } => of_merge(source),
        MergeBranchError::Unfollowed(error) => of_unfollowed(error),
        _ => None,
    }
}

/// The cause of a failed `rebase`.
#[must_use]
pub(crate) fn of_rebase(error: &RebaseError) -> Option<Cause> {
    match error {
        RebaseError::Update(error) => of_update(error),
        RebaseError::Log(error) => of_log(error),
        RebaseError::Refs(error) => of_ref(error),
        RebaseError::Snapshot(error) | RebaseError::Read(error) => of_snapshot(error),
        RebaseError::Checkout(error) => of_checkout(error),
        RebaseError::AfterSnapshot { source, .. } => of_rebase(source),
        RebaseError::Unfollowed(error) => of_unfollowed(error),
        _ => None,
    }
}

/// The cause of a failed `worktree` command: `checked-out` for a branch that another worktree
/// has, or the cause of the snapshot or the move.
#[must_use]
pub(crate) fn of_worktree(error: &WorktreeError) -> Option<Cause> {
    match error {
        WorktreeError::Update(error) => of_update(error),
        WorktreeError::Refs(error) => of_ref(error),
        WorktreeError::Read(error) => of_snapshot(error),
        WorktreeError::Snapshot(error) => of_snapshot(error),
        WorktreeError::Checkout(error) => of_checkout(error),
        WorktreeError::AfterSnapshot { source, .. } => of_worktree(source),
        _ => None,
    }
}

/// The cause of a purge that was refused or could not be planned: the lock of the references,
/// the log, or a move.
#[must_use]
pub(crate) fn of_purge(error: &PurgeError) -> Option<Cause> {
    match error {
        PurgeError::Update(error) => of_update(error),
        PurgeError::Refs(error) => of_ref(error),
        PurgeError::Log(error) => of_log(error),
        PurgeError::Read(error) => of_snapshot(error),
        _ => None,
    }
}

/// The cause of a failed `purge --apply`, `--resume`, or `--abort`.
#[must_use]
pub(crate) fn of_apply_purge(error: &ApplyPurgeError) -> Option<Cause> {
    match error {
        ApplyPurgeError::Plan(error) => of_purge(error),
        ApplyPurgeError::Snapshot(error) => of_snapshot(error),
        ApplyPurgeError::AfterSnapshot { source, .. } => of_apply_purge(source),
        _ => None,
    }
}

/// The cause of a failed `purge --follow`.
#[must_use]
pub(crate) fn of_follow_purge(error: &FollowPurgeError) -> Option<Cause> {
    match error {
        FollowPurgeError::Plan(error) => of_purge(error),
        _ => None,
    }
}

/// The cause of a failed operation on a lease: `lease-held` for a lease that another actor
/// holds, or the cause of the references or the log.
#[must_use]
pub(crate) fn of_lease(error: &LeaseError) -> Option<Cause> {
    match error {
        LeaseError::Held(held) => Some(lease_held(held)),
        LeaseError::Refs(error) => of_ref(error),
        LeaseError::Log(error) => of_log(error),
        _ => None,
    }
}

/// `lease-held` for a lease of this repository that another actor holds.
#[must_use]
pub(crate) fn lease_held(held: &Held) -> Cause {
    Cause::LeaseHeld {
        branch: held.branch.clone(),
        expires: held.expires,
        holder: Holder::Local(held.holder.clone()),
    }
}

/// The cause of a failed operation on a pull request: `no-lease` for a `pr open` without a valid
/// lease of the caller, or the cause of the lease, the references, or the log.
#[must_use]
pub(crate) fn of_pull(error: &PullError) -> Option<Cause> {
    match error {
        PullError::NotWriteOwner { branch } => Some(Cause::NoLease {
            branch: branch.clone(),
        }),
        PullError::Refs(error) => of_ref(error),
        PullError::Log(error) => of_log(error),
        PullError::Lease(error) => of_lease(error),
        _ => None,
    }
}

/// The cause of a failed `check record` or list of the checks.
#[must_use]
pub(crate) fn of_check(error: &CheckError) -> Option<Cause> {
    match error {
        CheckError::Refs(error) => of_ref(error),
        CheckError::Log(error) => of_log(error),
        _ => None,
    }
}

/// The cause of a failure of the merge gate: `gate-conflict`, `not-checked`, `pull-moved`, and
/// `gate-contended`, or the cause of the references, the log, the move, or the pull request.
#[must_use]
pub(crate) fn of_gate(error: &GateError) -> Option<Cause> {
    match error {
        GateError::Conflict { number, tip } => Some(Cause::GateConflict {
            pull: *number,
            tip: *tip,
        }),
        GateError::NotChecked { number, level, tip } => Some(Cause::NotChecked {
            pull: *number,
            level: *level,
            tip: *tip,
        }),
        GateError::BranchMoved { number } => Some(Cause::PullMoved { pull: *number }),
        GateError::Contended {
            number, attempts, ..
        } => Some(Cause::GateContended {
            pull: *number,
            attempts: *attempts,
        }),
        GateError::Refs(error) => of_ref(error),
        GateError::Log(error) => of_log(error),
        GateError::Update(error) => of_update(error),
        GateError::Pull(error) => of_pull(error),
        GateError::Check(error) => of_check(error),
        _ => None,
    }
}

/// The cause of a failed fetch in the clone: the lock of the references or a move.
#[must_use]
pub(crate) fn of_fetch(error: &FetchError) -> Option<Cause> {
    match error {
        FetchError::Refs(error) => of_ref(error),
        FetchError::Update(error) => of_update(error),
        _ => None,
    }
}

/// The cause of a failed `remote add` or `remote remove`.
#[must_use]
pub(crate) fn of_remote_config(error: &RemoteConfigError) -> Option<Cause> {
    match error {
        RemoteConfigError::Refs(error) => of_ref(error),
        RemoteConfigError::Log(error) => of_log(error),
        RemoteConfigError::Update(error) => of_update(error),
        _ => None,
    }
}

/// The cause of a failed `remote pin`.
#[must_use]
pub(crate) fn of_pin(error: &PinError) -> Option<Cause> {
    match error {
        PinError::Refs(error) => of_ref(error),
        PinError::Log(error) => of_log(error),
        _ => None,
    }
}

/// The cause of a failed reading or making of the ID of the log, which takes the lock of the
/// references when the file does not exist yet.
#[must_use]
pub(crate) fn of_log_anchor(error: &LogAnchorError) -> Option<Cause> {
    match error {
        LogAnchorError::Refs(error) => of_ref(error),
        LogAnchorError::OpLog(error) => of_log(error),
        _ => None,
    }
}

/// The cause of an anchor that was not sent or whose confirmation was not kept: the lock of
/// the references, which the ID of the log and the confirmation take.
#[must_use]
pub(crate) fn of_anchor(failure: &AnchorFailure) -> Option<Cause> {
    match failure {
        AnchorFailure::Log(error) | AnchorFailure::NotKept(error) => of_log_anchor(error),
        _ => None,
    }
}

/// The cause of a failed check against a hub (`remote verify`, `op verify --hub`).
#[must_use]
pub(crate) fn of_hub_check(error: &HubCheckError) -> Option<Cause> {
    match error {
        HubCheckError::Refs(error) => of_ref(error),
        HubCheckError::OpLog(error) => of_log(error),
        HubCheckError::Log(error) => of_log_anchor(error),
        _ => None,
    }
}

/// The cause of a failed push to the hub of `remote`: `stale` for an update that does not
/// continue the chains of its names on the hub, `lease-held` for a branch whose write owner on
/// the hub is another identity, or the cause of the references or the move in the clone.
///
/// The `expected` and `expected_entry` of a stale reference are the `old` and the `previous` of
/// the move that the update sent ([`PushError::Stale`]), so a fetch that moved the remote
/// references of the clone while the update was on its way does not change them. The same holds
/// for the push of `purge --remote` through a hub. The merge gate through a hub starts another
/// attempt after a stale answer and ends in `gate-contended`, so its stale arm only takes effect
/// if a later gate passes a stale answer on.
#[must_use]
pub(crate) fn of_push(error: &PushError, remote: &RemoteName) -> Option<Cause> {
    match error {
        PushError::Stale { stale, sent } => Some(Cause::Stale {
            refs: stale
                .references()
                .iter()
                .map(|reference| hub_stale(reference, sent, remote))
                .collect(),
        }),
        PushError::Refused(ErrorMessage::Refused(Refused::References(refused))) => refused
            .references()
            .iter()
            .find_map(|reference| match reference.reason() {
                RefusalReason::Leased { holder, expires } => Some(Cause::LeaseHeld {
                    branch: reference.name().name().clone(),
                    expires: *expires,
                    holder: Holder::Hub {
                        identity: holder.clone(),
                        remote: remote.clone(),
                    },
                }),
                _ => None,
            }),
        PushError::Refs(error) => of_ref(error),
        PushError::Update(error) => of_update(error),
        PushError::Unrecorded { source, .. } => of_push(source, remote),
        PushError::Unfollowed(error) => of_unfollowed(error),
        _ => None,
    }
}

/// One stale reference of a hub, with the move of the update for its name. A name that the
/// update did not send (which a hub does not answer) was expected to be absent.
fn hub_stale(reference: &StaleReference, sent: &[Move], remote: &RemoteName) -> StaleRef {
    let moved = sent.iter().find(|moved| *moved.name() == reference.name);
    StaleRef {
        reference: reference.name.to_string(),
        expected: RefValue::of(moved.and_then(Move::old_commit).as_ref()),
        found: RefValue::of(reference.commit.as_ref()),
        hub: Some(HubStale {
            remote: remote.clone(),
            expected_entry: moved.and_then(Move::previous),
            entry: reference.entry,
        }),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use stemma_core::change::ChangeId;
    use stemma_core::object::{Commit, Tree};
    use stemma_core::protocol::refusal::{RefusedReference, RefusedReferences};
    use stemma_core::repository::{InitOptions, Repository, Retry, TakeOverAdvice};
    use stemma_core::AllowAll;

    use super::*;
    use crate::review::{gate_error, lease_error, pull_error};
    use crate::Error;

    fn actor(text: &str) -> Actor {
        text.parse().unwrap()
    }

    /// A commit ID of its own for each `time`.
    pub(crate) fn commit(time: i64) -> CommitId {
        let tree = Tree::try_new(Vec::new()).unwrap().id();
        Commit::try_new(
            tree,
            Vec::new(),
            ChangeId::generate().unwrap(),
            actor("human alice"),
            time,
            "a commit",
        )
        .unwrap()
        .id()
    }

    fn branch(name: &str) -> BranchName {
        BranchName::try_new(name).unwrap()
    }

    fn locked() -> RefError {
        RefError::Locked {
            path: PathBuf::from(".stemma/refs.lock"),
            holder: LockHolder::ThisProcess,
        }
    }

    /// The line of the failure: the code and the cause, as the CLI writes it with `--json`.
    fn line(error: &Error) -> Option<String> {
        error.failure_cause().map(|cause| cause.line())
    }

    #[test]
    fn a_held_lock_and_a_contended_log_are_locked_with_code_6() {
        let error = Error::Commit(CommitError::Update(UpdateError::Refs(locked())));
        assert_eq!(error.code(), 6);
        assert_eq!(
            line(&error).unwrap(),
            "{\"schema\":1,\"cause\":{\"kind\":\"locked\",\"file\":\".stemma/refs.lock\",\"retry\":true}}\n"
        );
        let error = Error::Status(StatusError::Snapshot(SnapshotError::Update(
            UpdateError::Log(OpLogError::Contended { attempts: 5 }),
        )));
        assert_eq!(error.code(), 6);
        assert_eq!(
            error.failure_cause().unwrap().json(),
            "{\"kind\":\"locked\",\"file\":null,\"retry\":true}"
        );
        assert_eq!(
            Error::Tag(UpdateError::Refs(locked()))
                .failure_cause()
                .map(|c| c.kind()),
            Some("locked")
        );
    }

    /// Only a lock that a running process holds, this one or another, is one that waiting can
    /// release; the cause says so for the references and for the call log alike.
    #[test]
    fn only_a_running_holder_asks_for_a_retry() {
        let holders = [
            (LockHolder::Running { process: Some(42) }, true),
            (LockHolder::Running { process: None }, true),
            (LockHolder::ThisProcess, true),
            (
                LockHolder::Elsewhere {
                    host: "other".to_owned(),
                    process: 42,
                },
                false,
            ),
            (LockHolder::Unknown, false),
            (
                LockHolder::Unverified {
                    reason: "no locks of files".to_owned(),
                },
                false,
            ),
        ];
        for (holder, retry) in holders {
            let held = |file: &str| RefError::Locked {
                path: PathBuf::from(file),
                holder: holder.clone(),
            };
            let refs = Error::Tag(UpdateError::Refs(held(".stemma/refs.lock")));
            let calls = Error::CallLog(CallLogError::Locked(Box::new(held(".stemma/calls.lock"))));
            for (error, file) in [(refs, ".stemma/refs.lock"), (calls, ".stemma/calls.lock")] {
                assert_eq!(error.code(), 6, "{error}");
                assert_eq!(
                    error.failure_cause(),
                    Some(Cause::Locked {
                        file: Some(PathBuf::from(file)),
                        retry,
                    }),
                    "{holder:?}"
                );
            }
        }
    }

    /// Every wrapper of an operation leads to the lock behind it, so that no arm is lost when a
    /// wrapper changes.
    #[test]
    fn a_held_lock_is_found_behind_every_wrapper() {
        let update = || UpdateError::Refs(locked());
        let snapshot = || SnapshotError::Update(update());
        let errors = [
            Error::Track(TrackError::Snapshot(snapshot())),
            Error::Commit(CommitError::Tip(snapshot())),
            Error::Commit(CommitError::Log(OpLogError::Contended { attempts: 3 })),
            Error::Status(StatusError::Update(update())),
            Error::Diff(DiffError::Snapshot(snapshot())),
            Error::Restore(RestoreError::Update(update())),
            Error::Switch(SwitchError::Snapshot(snapshot())),
            Error::Merge(MergeBranchError::Update(update())),
            Error::Merge(MergeBranchError::Unfollowed(UnfollowedError::Log(
                OpLogError::Contended { attempts: 3 },
            ))),
            Error::Rebase(RebaseError::Update(update())),
            Error::Worktree(WorktreeError::Update(update())),
            Error::Branch(update()),
            Error::BranchRefs(locked()),
            Error::OpLog(OpLogError::Contended { attempts: 3 }),
            Error::Purge(PurgeError::Refs(locked())),
            Error::ApplyPurge(ApplyPurgeError::Plan(PurgeError::Update(update()))),
            Error::FollowPurge(FollowPurgeError::Plan(PurgeError::Log(
                OpLogError::Contended { attempts: 3 },
            ))),
            Error::LogId(LogAnchorError::Refs(Box::new(locked()))),
        ];
        for error in errors {
            assert_eq!(error.code(), 6, "{error}");
            assert_eq!(
                error.failure_cause().map(|cause| cause.kind()),
                Some("locked"),
                "{error}"
            );
        }
        // The commands of the network that have `--json` meet the lock of the clone too.
        let anchor = AnchorFailure::NotKept(Box::new(LogAnchorError::Refs(Box::new(locked()))));
        let check = HubCheckError::Log(Box::new(LogAnchorError::Refs(Box::new(locked()))));
        for cause in [
            of_fetch(&FetchError::Refs(locked())),
            of_remote_config(&RemoteConfigError::Refs(locked())),
            of_pin(&PinError::Refs(locked())),
            of_anchor(&anchor),
            of_hub_check(&check),
        ] {
            assert_eq!(cause.map(|cause| cause.kind()), Some("locked"));
        }
    }

    /// A lock of the call log that stays held is `locked` with its lock file, for the check
    /// before the operation, the entry of a read, and a prune; every other failure of the call
    /// log keeps its code and has no cause. The count against the limits takes no lock.
    #[test]
    fn a_held_lock_of_the_call_log_is_locked_with_code_6() {
        let held = || {
            CallLogError::Locked(Box::new(RefError::Locked {
                path: PathBuf::from(".stemma/calls.lock"),
                holder: LockHolder::Running { process: None },
            }))
        };
        let errors = [Error::CallLog(held()), Error::PruneCalls(held())];
        for error in errors {
            assert_eq!(error.code(), 6, "{error}");
            assert_eq!(
                line(&error).unwrap(),
                "{\"schema\":1,\"cause\":{\"kind\":\"locked\",\"file\":\".stemma/calls.lock\",\"retry\":true}}\n",
                "{error}"
            );
        }
        // The entry of a change that could not be written after the operation is
        // `CallNotRecorded`: code 3, without a cause.
        let error = Error::CallNotRecorded(held());
        assert_eq!(error.code(), 3);
        assert_eq!(error.failure_cause(), None);
        let gap = || CallLogError::Gap {
            path: PathBuf::from(".stemma/calls"),
            missing: 2,
        };
        let others = [
            (Error::CallLog(gap()), 5),
            (Error::PruneCalls(gap()), 5),
            (Error::CallLog(CallLogError::Lock(Box::new(locked()))), 1),
            (Error::CallLog(CallLogError::Full), 1),
            (
                Error::CallLog(CallLogError::Io {
                    operation: "write the entry",
                    path: PathBuf::from(".stemma/calls/1"),
                    source: std::io::Error::other("disk"),
                }),
                1,
            ),
        ];
        for (error, code) in others {
            assert_eq!(error.code(), code, "{error}");
            assert_eq!(error.failure_cause(), None, "{error}");
        }
    }

    #[test]
    fn a_moved_branch_head_and_working_copy_are_stale() {
        let (old, new) = (commit(1), commit(2));
        let error = Error::Branch(UpdateError::Refs(RefError::Stale {
            name: branch("feat"),
            expected: Some(old),
            found: None,
        }));
        assert_eq!(
            error.failure_cause().unwrap().json(),
            format!(
                "{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/feat\",\"expected\":\"{old}\",\
                 \"found\":null}}]}}"
            )
        );
        let head = RefError::StaleHead {
            expected: Head::Branch(branch("main")),
            found: Head::Detached(new),
        };
        assert_eq!(
            of_ref(&head).unwrap().json(),
            format!(
                "{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"HEAD\",\"expected\":\"main\",\
                 \"found\":\"{new}\"}}]}}"
            )
        );
        let working_copy = RefError::StaleWorkingCopy {
            expected: old,
            found: new,
        };
        assert_eq!(
            of_ref(&working_copy).unwrap().json(),
            format!(
                "{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"working-copy\",\"expected\":\"{old}\",\
                 \"found\":\"{new}\"}}]}}"
            )
        );
    }

    #[test]
    fn a_commit_whose_branch_moved_is_stale_with_the_parents_as_expected() {
        let (first, second, tip) = (commit(1), commit(2), commit(3));
        let error = Error::Commit(CommitError::BranchMoved {
            branch: branch("main"),
            parents: vec![first, second],
            tip: Some(tip),
        });
        assert_eq!(error.code(), 1);
        assert_eq!(
            error.failure_cause().unwrap().json(),
            format!(
                "{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/main\",\
                 \"expected\":[\"{first}\",\"{second}\"],\"found\":\"{tip}\"}}]}}"
            )
        );
    }

    #[test]
    fn a_branch_of_another_worktree_is_checked_out() {
        let error = Error::Switch(SwitchError::Refs(RefError::CheckedOut {
            name: branch("feat"),
            worktree: "second".to_owned(),
        }));
        assert_eq!(
            error.failure_cause().unwrap().json(),
            "{\"kind\":\"checked-out\",\"branch\":\"feat\",\"worktree\":\"second\"}"
        );
    }

    #[test]
    fn a_snapshot_of_another_actor_is_not_owner() {
        let error = Error::Commit(CommitError::Snapshot(SnapshotError::NotOwner {
            owner: Box::new(actor("human alice")),
            actor: Box::new(actor("human bob")),
            advice: TakeOverAdvice::Option,
        }));
        assert_eq!(
            error.failure_cause().unwrap().json(),
            "{\"kind\":\"not-owner\",\"owner\":\"human alice\"}"
        );
    }

    #[test]
    fn a_lease_of_another_actor_is_lease_held_and_no_lease_names_the_branch() {
        let held = LeaseError::Held(Box::new(Held {
            branch: branch("feat"),
            holder: actor("human alice"),
            expires: 1_700_000_000,
        }));
        let error: Error = lease_error(held).into();
        assert_eq!(error.code(), 1);
        assert_eq!(
            error.failure_cause().unwrap().json(),
            "{\"kind\":\"lease-held\",\"branch\":\"feat\",\"expires\":1700000000,\
             \"holder\":\"human alice\"}"
        );
        let error: Error = pull_error(PullError::NotWriteOwner {
            branch: branch("feat"),
        })
        .into();
        assert_eq!(
            error.failure_cause().unwrap().json(),
            "{\"kind\":\"no-lease\",\"branch\":\"feat\"}"
        );
    }

    #[test]
    fn each_refusal_of_the_gate_has_its_kind() {
        let tip = commit(1);
        let cause = |error| -> Error { gate_error(error).into() };
        assert_eq!(
            cause(GateError::Conflict { number: 4, tip })
                .failure_cause()
                .unwrap()
                .json(),
            format!("{{\"kind\":\"gate-conflict\",\"pull\":4,\"tip\":\"{tip}\"}}")
        );
        assert_eq!(
            cause(GateError::NotChecked {
                number: 4,
                level: RiskLevel::Two,
                tip
            })
            .failure_cause()
            .unwrap()
            .json(),
            format!("{{\"kind\":\"not-checked\",\"pull\":4,\"level\":2,\"tip\":\"{tip}\"}}")
        );
        assert_eq!(
            cause(GateError::BranchMoved { number: 4 })
                .failure_cause()
                .unwrap()
                .json(),
            "{\"kind\":\"pull-moved\",\"pull\":4}"
        );
        let contended = cause(GateError::Contended {
            number: 4,
            attempts: 8,
            last: Retry::Stale,
        });
        assert_eq!(contended.code(), 6);
        assert_eq!(
            contended.failure_cause().unwrap().json(),
            "{\"kind\":\"gate-contended\",\"pull\":4,\"attempts\":8}"
        );
    }

    /// A repository made for the test, without remote references.
    fn repository() -> (PathBuf, Repository) {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "stemma-api-cause-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let options = InitOptions::new(branch("main"));
        let repository =
            Repository::init(&dir, &options, &actor("human alice"), &AllowAll).unwrap();
        (dir, repository)
    }

    /// A stale answer of a hub, for `heads/feat` that the update moved from `old` (entry
    /// `previous`) and that the hub has at `found` (entry `entry`).
    pub(crate) fn stale_push(
        old: CommitId,
        previous: RecordHash,
        found: CommitId,
        entry: RecordHash,
    ) -> PushError {
        let sent = Move::try_new(
            "heads/feat".parse().unwrap(),
            Some(previous),
            Some(old),
            Some(commit(99)),
            None,
        )
        .unwrap();
        PushError::Stale {
            stale: stemma_core::protocol::record::Stale::try_new(vec![StaleReference {
                name: "heads/feat".parse().unwrap(),
                entry: Some(entry),
                commit: Some(found),
            }])
            .unwrap(),
            sent: vec![sent],
        }
    }

    /// A record hash of its own for each `byte`.
    pub(crate) fn hash(byte: &str) -> RecordHash {
        format!("b3:{}", byte.repeat(32)).parse().unwrap()
    }

    /// The object `cause` of a stale answer of `stale_push` on `origin`.
    pub(crate) fn stale_json(
        old: CommitId,
        previous: RecordHash,
        found: CommitId,
        entry: RecordHash,
    ) -> String {
        format!(
            "{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/feat\",\"expected\":\"{old}\",\
             \"found\":\"{found}\",\"remote\":\"origin\",\"expected_entry\":\"{previous}\",\
             \"entry\":\"{entry}\"}}]}}"
        )
    }

    #[test]
    fn a_refusal_of_a_hub_is_stale_or_lease_held_with_the_remote() {
        let origin = RemoteName::try_new("origin").unwrap();
        let (old, found) = (commit(1), commit(2));
        let (previous, entry) = (hash("ab"), hash("cd"));
        // `expected` and `expected_entry` are what the update sent, whatever the clone holds now.
        let stale = stale_push(old, previous, found, entry);
        assert_eq!(
            of_push(&stale, &origin).unwrap().json(),
            stale_json(old, previous, found, entry)
        );
        // A first push expected no value and no entry.
        let first = PushError::Stale {
            stale: stemma_core::protocol::record::Stale::try_new(vec![StaleReference {
                name: "heads/feat".parse().unwrap(),
                entry: Some(entry),
                commit: Some(found),
            }])
            .unwrap(),
            sent: vec![
                Move::try_new("heads/feat".parse().unwrap(), None, None, Some(old), None).unwrap(),
            ],
        };
        assert_eq!(
            of_push(&first, &origin).unwrap().json(),
            format!(
                "{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/feat\",\"expected\":null,\
                 \"found\":\"{found}\",\"remote\":\"origin\",\"expected_entry\":null,\
                 \"entry\":\"{entry}\"}}]}}"
            )
        );
        let leased = RefusalReason::Leased {
            holder: Identity::human("alice").unwrap(),
            expires: 1_700_000_000,
        };
        let refused = RefusedReferences::try_new(vec![RefusedReference::try_new(
            "heads/feat".parse().unwrap(),
            leased,
        )
        .unwrap()])
        .unwrap();
        let error = PushError::Refused(ErrorMessage::Refused(Refused::References(refused)));
        assert_eq!(
            of_push(&error, &origin).unwrap().json(),
            "{\"kind\":\"lease-held\",\"branch\":\"feat\",\"expires\":1700000000,\
             \"identity\":{\"kind\":\"human\",\"id\":\"alice\"},\"remote\":\"origin\"}"
        );
    }

    #[test]
    fn a_failure_with_another_code_than_its_kind_has_no_cause() {
        // A rename that moved one pointer and found the next one moved: the code is 3, and 3
        // decides.
        let (dir, repository) = repository();
        let entry = repository.oplog().entries().unwrap().remove(0);
        let error = Error::Branch(UpdateError::PartlyMoved {
            entry: Box::new(entry),
            source: RefError::Stale {
                name: branch("feat"),
                expected: None,
                found: Some(commit(1)),
            },
        });
        assert_eq!(error.code(), 3);
        assert_eq!(error.failure_cause(), None);
        // The same on the review path: a move of `main` after its entry is 3, and the error of
        // the review path does not keep the cause either.
        let entry = repository.oplog().entries().unwrap().remove(0);
        let failed = crate::review::gate_failure(
            GateError::Update(UpdateError::MoveFailed {
                entry: Box::new(entry),
                source: locked(),
            }),
            4,
        );
        assert_eq!(failed.code(), 3);
        assert_eq!(failed.failure_cause(), None);
        let _ = std::fs::remove_dir_all(dir);
        // A failure that is none of the cases has no cause.
        assert_eq!(Error::NoCommitToTag.failure_cause(), None);
    }
}
