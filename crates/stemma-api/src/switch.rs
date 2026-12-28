//! `switch`, `rebase`, `merge`, and `op restore`: the operations that move HEAD, a branch, or the
//! working copy after a snapshot (ADR-010). Each may take the working copy over (`--take-over`),
//! so each answers as a [`TakenOver`], with its failure as well.

use std::path::PathBuf;

use stemma_core::refs::BranchName;
use stemma_core::repository::{
    Changes, Merged, Planned, Rebased, RestorePlan, Restored, Revision, SwitchTarget, Switched,
};
use stemma_core::{Actor, AllowAll};

use crate::{open, taking_over, Answer, Error, TakenOver};

/// The arguments of `switch`.
#[derive(Debug, Clone)]
pub struct SwitchRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The branch, the new branch, or the revision to detach HEAD at.
    pub target: SwitchTarget,
    /// Whether the changes of the working copy are carried to the target or left behind.
    pub changes: Changes,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// The arguments of `rebase`.
#[derive(Debug, Clone)]
pub struct RebaseRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The revision that the commits of the current branch are replayed on.
    pub target: Revision,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// The arguments of `merge`.
#[derive(Debug, Clone)]
pub struct MergeRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The branch that is merged into the branch of HEAD.
    pub branch: BranchName,
    /// The message of a merge commit; by default the core writes one.
    pub message: Option<String>,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// The arguments of `op restore`.
#[derive(Debug, Clone)]
pub struct RestoreRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The number of the entry whose state is restored.
    pub number: u64,
    /// Restore over changes that would be lost otherwise.
    pub force: bool,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// Runs `operation` on the repository of `directory`, taken over if `take_over` is set, and keeps
/// the entry of a take-over with the result or with the failure.
fn on_repository<T>(
    directory: &std::path::Path,
    take_over: bool,
    operation: impl FnOnce(&stemma_core::repository::Repository) -> Result<T, Error>,
) -> Answer<T> {
    let repository = open(directory).map_err(TakenOver::before)?;
    let repository = taking_over(repository, take_over);
    TakenOver::of(&repository, operation)
}

/// Changes the branch that HEAD names, makes a branch and changes to it, or detaches HEAD. The
/// core takes the snapshot first; a working-copy commit that holds changes is carried to the
/// target, or left behind. The core asks the authorizer (the layer passes `AllowAll` until the
/// policy of phase 4 exists).
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Switch`]; the code of the latter is 3 if a pointer moved.
/// [`stemma_core::repository::SwitchError::entry`] names the entry that the switch left in the
/// log, if any, and [`stemma_core::repository::SwitchError::made`] says whether it took effect.
pub fn switch(request: &SwitchRequest) -> Answer<Switched> {
    on_repository(&request.repository, request.take_over, |repository| {
        repository
            .switch(&request.target, request.changes, &request.actor, &AllowAll)
            .map_err(Error::Switch)
    })
}

/// What [`switch`] would do, without a snapshot (`--dry-run`). Nothing is written.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Switch`].
pub fn plan_switch(request: &SwitchRequest) -> Answer<Planned> {
    on_repository(&request.repository, request.take_over, |repository| {
        repository
            .plan_switch(&request.target, request.changes, &request.actor, &AllowAll)
            .map_err(Error::Switch)
    })
}

/// Replays the commits of the current branch on a target. The core takes the snapshot first.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Rebase`]; the code of the latter is 3 if a pointer moved.
pub fn rebase(request: &RebaseRequest) -> Answer<Rebased> {
    on_repository(&request.repository, request.take_over, |repository| {
        repository
            .rebase(&request.target, &request.actor, &AllowAll)
            .map_err(Error::Rebase)
    })
}

/// Merges a branch into the branch that HEAD names: a fast-forward, nothing, or a merge commit. A
/// conflict is no failure; the commit records it. The core takes the snapshot first and carries
/// the working-copy commit onto the new tip.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Merge`]; the code of the latter is 3 if a pointer moved.
pub fn merge(request: &MergeRequest) -> Answer<Merged> {
    on_repository(&request.repository, request.take_over, |repository| {
        repository
            .merge(
                &request.branch,
                request.message.as_deref(),
                &request.actor,
                &AllowAll,
            )
            .map_err(Error::Merge)
    })
}

/// Brings the pointers and the working copy back to the state after an entry of the log. The
/// core takes the snapshot first.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Restore`]; the code of the latter is 3 if a pointer moved.
pub fn restore(request: &RestoreRequest) -> Answer<Restored> {
    on_repository(&request.repository, request.take_over, |repository| {
        repository
            .restore(request.number, request.force, &request.actor, &AllowAll)
            .map_err(Error::Restore)
    })
}

/// What [`restore`] would do, without a snapshot (`--dry-run`); `None` if the state after the entry
/// is the state already. Nothing is written.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Restore`].
pub fn plan_restore(request: &RestoreRequest) -> Answer<Option<RestorePlan>> {
    on_repository(&request.repository, request.take_over, |repository| {
        repository
            .plan_restore(request.number, request.force, &request.actor, &AllowAll)
            .map_err(Error::Restore)
    })
}
