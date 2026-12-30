//! `branch`: creates a branch without switching to it, renames one, deletes one, or lists them
//! (ADR-008). Every change writes one entry with the operation `branch` (the core asks the
//! authorizer for it, and the layer passes `AllowAll` until the policy of phase 4 exists).

use std::path::{Path, PathBuf};

use stemma_core::history::{self, Parents};
use stemma_core::object::{CommitId, ObjectId};
use stemma_core::oplog::{Entry, OperationName};
use stemma_core::refs::{BranchName, Head, RefError};
use stemma_core::repository::{Repository, Revision, UpdateError};
use stemma_core::{Actor, AllowAll};

use crate::json::{json_value, quote, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `branch NAME [START]`.
#[derive(Debug, Clone)]
pub struct BranchRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the new branch.
    pub name: BranchName,
    /// Where it starts; by default the commit that HEAD leads to.
    pub start: Option<Revision>,
}

/// The arguments of `branch --move OLD NEW`.
#[derive(Debug, Clone)]
pub struct RenameRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The branch.
    pub old: BranchName,
    /// Its new name.
    pub new: BranchName,
}

/// The arguments of `branch --delete NAME`.
#[derive(Debug, Clone)]
pub struct DeleteRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The branch.
    pub name: BranchName,
}

/// A branch that was renamed or deleted: its tip and the entry that undoes the change.
#[derive(Debug)]
pub struct Changed {
    /// The commit that the branch had.
    pub tip: CommitId,
    /// The entry of the change.
    pub entry: Entry,
}

/// One branch of the list, or the detached HEAD.
#[derive(Debug, Clone)]
pub struct Listed {
    /// The name of the branch, or `None` for a detached HEAD.
    pub name: Option<BranchName>,
    /// Whether HEAD names it.
    pub current: bool,
    /// Its commit.
    pub commit: CommitId,
}

/// The branches of [`list`], with the repository that reads the message of each commit when the
/// caller comes to it, so that a list stops at the first commit that cannot be read.
#[derive(Debug)]
pub struct Branches {
    /// The detached HEAD first, if HEAD is detached, then the branches, sorted by name.
    pub rows: Vec<Listed>,
    repository: Repository,
}

impl Branches {
    /// The message of the commit of a row.
    ///
    /// # Errors
    ///
    /// [`Error::History`] if the commit cannot be read.
    pub fn message(&self, commit: CommitId) -> Result<String, Error> {
        let commits =
            history::ancestors(self.repository.objects(), commit, Parents::First, Some(1))
                .map_err(Error::History)?;
        Ok(commits
            .first()
            .map_or_else(String::new, |(_, found)| found.message().to_owned()))
    }

    /// A row as one JSON object and a newline (`schema`, ADR-018): `branch` (`null` for a
    /// detached HEAD), `current` (true for the branch of HEAD and for a detached HEAD), `commit`,
    /// and `message`, the message of the commit verbatim.
    ///
    /// # Errors
    ///
    /// [`Error::History`] if the commit cannot be read.
    pub fn json(&self, row: &Listed) -> Result<String, Error> {
        Ok(format!(
            "{{\"schema\":{JSON_SCHEMA},\"branch\":{},\"current\":{},\"commit\":{},\
             \"message\":{}}}\n",
            json_value(row.name.as_ref()),
            row.current,
            quote(&row.commit.to_string()),
            quote(&self.message(row.commit)?)
        ))
    }
}

fn operation() -> OperationName {
    OperationName::try_new("branch").expect("`branch` is an operation name")
}

/// Creates the branch at its start. A branch that exists is a taken name, not a moved branch: the
/// layer says so before the core does, and before it reads the start, so that the more basic
/// error comes first.
///
/// # Errors
///
/// [`Error::Open`], [`Error::BranchRefs`], [`Error::BranchStart`], [`Error::NoCommitToBranch`],
/// and [`Error::Branch`].
pub fn create(request: &BranchRequest) -> Result<ObjectId, Error> {
    let repository = open(&request.repository)?;
    if let Some(found) = repository
        .refs()
        .branch(&request.name)
        .map_err(Error::BranchRefs)?
    {
        return Err(Error::Branch(UpdateError::Refs(RefError::BranchExists {
            name: request.name.clone(),
            found,
        })));
    }
    let start = match &request.start {
        Some(revision) => repository
            .revision_commit(revision)
            .map_err(Error::BranchStart)?,
        None => repository
            .refs()
            .resolve_head()
            .map_err(Error::BranchRefs)?
            .ok_or(Error::NoCommitToBranch)?,
    }
    .object_id();
    repository
        .create_branch(
            &operation(),
            &request.name,
            start,
            &request.actor,
            &AllowAll,
        )
        .map_err(Error::Branch)?;
    Ok(start)
}

/// A branch that [`create`] made as one JSON object and a newline (`schema`, ADR-018): `branch`,
/// its name, and `commit`, where it starts, as `tag` writes a tag.
#[must_use]
pub fn created_json(name: &BranchName, start: ObjectId) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"branch\":{},\"commit\":{}}}\n",
        quote(name.as_str()),
        quote(&start.to_string())
    )
}

/// Renames the branch at the tip that it has now.
///
/// # Errors
///
/// [`Error::Open`], [`Error::BranchRefs`], [`Error::NoSuchBranch`], and [`Error::Branch`].
pub fn rename(request: &RenameRequest) -> Result<Changed, Error> {
    let repository = open(&request.repository)?;
    let tip = repository
        .refs()
        .branch(&request.old)
        .map_err(Error::BranchRefs)?
        .ok_or_else(|| Error::NoSuchBranch(request.old.clone()))?;
    let entry = repository
        .rename_branch(
            &operation(),
            &request.old,
            &request.new,
            tip.object_id(),
            &request.actor,
            &AllowAll,
        )
        .map_err(Error::Branch)?;
    Ok(Changed { tip, entry })
}

/// Deletes the branch. The tip goes to the core as the value that the branch is expected to
/// have, so a branch that moved since is not deleted by mistake.
///
/// # Errors
///
/// [`Error::Open`], [`Error::BranchRefs`], [`Error::NoSuchBranch`], and [`Error::Branch`].
pub fn delete(request: &DeleteRequest) -> Result<Changed, Error> {
    let repository = open(&request.repository)?;
    let tip = repository
        .refs()
        .branch(&request.name)
        .map_err(Error::BranchRefs)?
        .ok_or_else(|| Error::NoSuchBranch(request.name.clone()))?;
    let entry = repository
        .delete_branch(
            &operation(),
            &request.name,
            tip.object_id(),
            &request.actor,
            &AllowAll,
        )
        .map_err(Error::Branch)?;
    Ok(Changed { tip, entry })
}

/// The branches, sorted by name; a detached HEAD comes first, without a name. It only reads.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::BranchRefs`].
pub fn list(repository: &Path) -> Result<Branches, Error> {
    let repository = open(repository)?;
    let refs = repository.refs();
    let head = refs.head().map_err(Error::BranchRefs)?;
    let mut rows = Vec::new();
    if let Head::Detached(commit) = &head {
        rows.push(Listed {
            name: None,
            current: true,
            commit: *commit,
        });
    }
    for (name, commit) in refs.branches().map_err(Error::BranchRefs)? {
        let current = head == Head::Branch(name.clone());
        rows.push(Listed {
            name: Some(name),
            current,
            commit,
        });
    }
    Ok(Branches { rows, repository })
}
