//! `worktree add`, `worktree remove`, and `worktree list`: the working copies of a repository
//! (ADR-009).

use std::path::{Path, PathBuf};

use stemma_core::refs::Head;
use stemma_core::repository::{AddedWorktree, RemovedWorktree, WorktreeBranch, WorktreeInfo};
use stemma_core::{Actor, AllowAll};

use crate::json::{json_value, quote, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `worktree add PATH`.
#[derive(Debug, Clone)]
pub struct WorktreeAddRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The directory of the new worktree.
    pub path: PathBuf,
    /// The branch that it checks out, an existing one or one to create.
    pub branch: WorktreeBranch,
    /// The owner of the new working copy; by default the actor.
    pub owner: Option<Actor>,
}

/// The arguments of `worktree remove NAME`.
#[derive(Debug, Clone)]
pub struct WorktreeRemoveRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the worktree.
    pub worktree: String,
    /// Remove the files that no commit holds as well.
    pub force: bool,
    /// Take the working copy over from its owner for the snapshot.
    pub take_over: bool,
}

/// Adds a worktree: a second working copy with its own HEAD, working-copy commit, and owner, on a
/// branch that no other worktree has checked out. The core asks the authorizer for
/// `worktree-add` (the layer passes `AllowAll` until the policy of phase 4 exists) and writes one
/// entry; the working copy of the calling worktree is neither read nor saved.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Worktree`].
pub fn add(request: &WorktreeAddRequest) -> Result<AddedWorktree, Error> {
    let repository = open(&request.repository)?;
    repository
        .add_worktree(
            &request.path,
            &request.branch,
            request.owner.as_ref(),
            &request.actor,
            &AllowAll,
        )
        .map_err(Error::Worktree)
}

/// Removes a linked worktree: the files of its directory are saved in a snapshot first, then the
/// directory and the state of the worktree go, and one entry names the worktree, its directory,
/// HEAD, and the working-copy commit. The branch and the commits stay. The core asks the
/// authorizer for `worktree-remove`, and again for the snapshot.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Worktree`].
pub fn remove(request: &WorktreeRemoveRequest) -> Result<RemovedWorktree, Error> {
    let repository = open(&request.repository)?;
    repository
        .remove_worktree(
            &request.worktree,
            request.force,
            request.take_over,
            &request.actor,
            &AllowAll,
        )
        .map_err(Error::Worktree)
}

/// The worktrees, the main one first. It only reads.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Worktree`].
pub fn list(repository: &Path) -> Result<Vec<WorktreeInfo>, Error> {
    open(repository)?.worktrees().map_err(Error::Worktree)
}

/// A worktree as one JSON object and a newline (`schema`, ADR-018): `worktree` (its name),
/// `path` (its directory, which need not exist; a name that is not UTF-8 is written with U+FFFD
/// in place of its invalid bytes, as the text form shows it), `branch` (the branch of its HEAD, `null` if HEAD
/// is detached), `detached` (the commit of a detached HEAD, `null` on a branch), and `owner` (the
/// actor line, `null` for a working copy from before format 5).
#[must_use]
pub fn json(info: &WorktreeInfo) -> String {
    let (branch, detached) = match &info.head {
        Head::Branch(name) => (Some(name), None),
        Head::Detached(commit) => (None, Some(commit)),
    };
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"worktree\":{},\"path\":{},\"branch\":{},\"detached\":{},\
         \"owner\":{}}}\n",
        quote(&info.name),
        quote(&info.path.to_string_lossy()),
        json_value(branch),
        json_value(detached),
        json_value(info.owner.as_ref())
    )
}
