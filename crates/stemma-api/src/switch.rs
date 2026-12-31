//! `switch`, `rebase`, `merge`, and `op restore`: the operations that move HEAD, a branch, or the
//! working copy after a snapshot (ADR-010). Each may take the working copy over (`--take-over`),
//! so each answers as a [`TakenOver`], with its failure as well.

use std::path::PathBuf;

use stemma_core::oplog::Entry;
use stemma_core::refs::{BranchName, Head};
use stemma_core::repository::{
    Changes, Handled, MergeBranchError, MergeKind, Merged, Planned, Rebased, RestorePlan, Restored,
    Revision, SwitchTarget, Switched,
};
use stemma_core::{Actor, AllowAll};

use crate::json::{json_number, json_value, quote, JSON_SCHEMA};
use crate::status::conflicts_json;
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

/// The number of an entry for JSON, or `null` without one.
fn entry_number(entry: Option<&Entry>) -> String {
    json_number(entry.map(Entry::number))
}

/// The switch as one JSON object and a newline (`schema`, ADR-018):
///
/// - `already_on`: true if HEAD named the branch already and the working-copy commit stood on
///   its tip, so that nothing was written; every other field but `branch` is then `null`,
///   `changes` is `none`, and `conflicts` is empty.
/// - `branch`: the branch that HEAD names afterwards, or `null` for a detached HEAD.
/// - `commit`: the commit at the target, the parent of the new working-copy commit.
/// - `working_copy`: the new working-copy commit.
/// - `snapshot`: the number of the entry of the snapshot that came first, or `null` if the
///   directory held no unsaved change; `entry`: the number of the entry of the switch, which
///   `op restore` takes to undo it.
/// - `changes`: what became of the changes of the working copy, `none`, `carried`, or
///   `discarded`.
/// - `conflicts`: the paths in conflict in the new working-copy commit, with the number of their
///   sides, as `status` lists them (ADR-039, decision 7): those of the carried changes, or,
///   without them, those that the commit at the target records itself.
#[must_use]
pub fn switched_json(switched: &Switched) -> String {
    let (already_on, branch, commit, working_copy, snapshot, entry, changes, conflicts) =
        match switched {
            Switched::AlreadyOn(name) => {
                (true, Some(name), None, None, None, None, "none", &[][..])
            }
            Switched::Done {
                snapshot,
                entry,
                head,
                commit,
                working_copy,
                handled,
                conflicts,
            } => (
                false,
                match head {
                    Head::Branch(name) => Some(name),
                    Head::Detached(_) => None,
                },
                Some(commit),
                Some(working_copy),
                snapshot.as_deref(),
                Some(&**entry),
                match handled {
                    Handled::Nothing => "none",
                    Handled::Carried { .. } => "carried",
                    Handled::Discarded => "discarded",
                },
                conflicts.as_slice(),
            ),
        };
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"already_on\":{already_on},\"branch\":{},\"commit\":{},\
         \"working_copy\":{},\"snapshot\":{},\"entry\":{},\"changes\":\"{changes}\",\
         \"conflicts\":{}}}\n",
        json_value(branch),
        json_value(commit),
        json_value(working_copy),
        entry_number(snapshot),
        entry_number(entry),
        conflicts_json(conflicts),
    )
}

/// The rebase as one JSON object and a newline (`schema`, ADR-018):
///
/// - `up_to_date`: true if the branch had the target already, so that nothing was written;
///   every other field is then `null`, or empty for a list.
/// - `branch`: the branch that moved; `old_tip` and `new_tip`: its tip before and after.
/// - `working_copy`: the new working-copy commit, a child of `new_tip`.
/// - `snapshot` and `entry`: the numbers of the entries, as for `switch`.
/// - `replayed`: the commits of the new branch above the target, oldest first, each with
///   `commit` and its `conflicts`.
/// - `conflicts`: the paths in conflict in the new working-copy commit, with the number of their
///   sides, as `status` lists them (ADR-039, decision 7).
#[must_use]
pub fn rebased_json(rebased: &Rebased) -> String {
    let Rebased::Done {
        snapshot,
        entry,
        branch,
        old_tip,
        new_tip,
        replayed,
        working_copy,
        conflicts,
    } = rebased
    else {
        return format!(
            "{{\"schema\":{JSON_SCHEMA},\"up_to_date\":true,\"branch\":null,\"old_tip\":null,\
             \"new_tip\":null,\"working_copy\":null,\"snapshot\":null,\"entry\":null,\
             \"replayed\":[],\"conflicts\":[]}}\n"
        );
    };
    let replayed = replayed
        .iter()
        .map(|commit| {
            format!(
                "{{\"commit\":{},\"conflicts\":{}}}",
                quote(&commit.commit.to_string()),
                conflicts_json(&commit.conflicts)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"up_to_date\":false,\"branch\":{},\"old_tip\":{},\
         \"new_tip\":{},\"working_copy\":{},\"snapshot\":{},\"entry\":{},\
         \"replayed\":[{replayed}],\"conflicts\":{}}}\n",
        quote(branch.as_str()),
        quote(&old_tip.to_string()),
        quote(&new_tip.to_string()),
        quote(&working_copy.to_string()),
        entry_number(snapshot.as_deref()),
        entry.number(),
        conflicts_json(conflicts),
    )
}

/// The merge as one JSON object and a newline (`schema`, ADR-018):
///
/// - `up_to_date`: true if the other branch is an ancestor of the current one, so that nothing
///   but a snapshot was written; every other field but `snapshot` is then `null`, or empty for
///   `conflicts`.
/// - `branch`: the branch that moved, the one that HEAD names.
/// - `kind`: `fast-forward`, or `merge-commit` for a merge commit with two parents.
/// - `commit`: the commit that the branch names now; `working_copy`: the new working-copy
///   commit, a child of `commit`.
/// - `snapshot` and `entry`: the numbers of the entries, as for `switch`.
/// - `conflicts`: the paths in conflict in the new working-copy commit, with the number of their
///   sides, as `status` lists them (ADR-039, decision 7).
///
/// A merge that was made and whose flush failed has the same object ([`merge_failure_json`]).
#[must_use]
pub fn merged_json(merged: &Merged) -> String {
    match merged {
        Merged::UpToDate { snapshot } => format!(
            "{{\"schema\":{JSON_SCHEMA},\"up_to_date\":true,\"branch\":null,\"kind\":null,\
             \"commit\":null,\"working_copy\":null,\"snapshot\":{},\"entry\":null,\
             \"conflicts\":[]}}\n",
            entry_number(snapshot.as_deref())
        ),
        Merged::Done {
            snapshot,
            entry,
            branch,
            kind,
            commit,
            working_copy,
            conflicts,
            ..
        } => format!(
            "{{\"schema\":{JSON_SCHEMA},\"up_to_date\":false,\"branch\":{},\"kind\":\"{}\",\
             \"commit\":{},\"working_copy\":{},\"snapshot\":{},\"entry\":{},\
             \"conflicts\":{}}}\n",
            quote(branch.as_str()),
            kind_name(*kind),
            quote(&commit.to_string()),
            quote(&working_copy.to_string()),
            entry_number(snapshot.as_deref()),
            entry.number(),
            conflicts_json(conflicts),
        ),
    }
}

/// The merge of a failure that made it (code 3: the merge took effect and only the flush failed)
/// as the object of [`merged_json`], so that a caller that must not repeat the merge still learns
/// how the branch moved and which paths are in conflict. The failure does not know the new
/// working-copy commit, so `working_copy` is `null`. `None` for a failure that made nothing.
#[must_use]
pub fn merge_failure_json(error: &MergeBranchError) -> Option<String> {
    let (true, Some(entry), Some(result)) = (error.made(), error.entry(), error.result()) else {
        return None;
    };
    Some(format!(
        "{{\"schema\":{JSON_SCHEMA},\"up_to_date\":false,\"branch\":{},\"kind\":\"{}\",\
         \"commit\":{},\"working_copy\":null,\"snapshot\":{},\"entry\":{},\
         \"conflicts\":{}}}\n",
        quote(result.branch.as_str()),
        kind_name(result.kind),
        quote(&result.commit.to_string()),
        entry_number(error.snapshot()),
        entry.number(),
        conflicts_json(&result.conflicts),
    ))
}

/// The name of a kind of merge in JSON.
fn kind_name(kind: MergeKind) -> &'static str {
    match kind {
        MergeKind::FastForward => "fast-forward",
        MergeKind::MergeCommit => "merge-commit",
    }
}
