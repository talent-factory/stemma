//! `tag`: creates a tag, a name for a commit that never moves, deletes one, or lists them
//! (ADR-008).

use std::fmt;
use std::path::PathBuf;

use stemma_core::object::ObjectId;
use stemma_core::oplog::OperationName;
use stemma_core::refs::BranchName;
use stemma_core::{Actor, AllowAll};

use crate::json::{quote, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `tag NAME [COMMIT]`.
#[derive(Debug, Clone)]
pub struct TagRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the tag.
    pub name: BranchName,
    /// The commit; by default the one that HEAD leads to.
    pub commit: Option<ObjectId>,
}

/// The arguments of `tag --delete NAME`.
#[derive(Debug, Clone)]
pub struct UntagRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the tag.
    pub name: BranchName,
}

/// A tag and its commit: one that was made, deleted, or listed.
#[derive(Debug, Clone)]
pub struct Tag {
    /// The name of the tag.
    pub name: BranchName,
    /// Its commit.
    pub commit: ObjectId,
}

/// Creates the tag at a commit and writes the operation `tag` to the log (the core asks the
/// authorizer for it, and the layer passes `AllowAll` until the policy of phase 4 exists). A tag
/// that exists is refused, at this commit or at another, because a tag never moves.
///
/// # Errors
///
/// [`Error::Open`], [`Error::TagRefs`], [`Error::NoCommitToTag`], and [`Error::Tag`].
pub fn tag(request: &TagRequest) -> Result<Tag, Error> {
    let repository = open(&request.repository)?;
    let commit = match request.commit {
        Some(id) => id,
        None => repository
            .refs()
            .resolve_head()
            .map_err(Error::TagRefs)?
            .ok_or(Error::NoCommitToTag)?
            .object_id(),
    };
    let operation = OperationName::try_new("tag").expect("`tag` is an operation name");
    repository
        .create_tag(&operation, &request.name, commit, &request.actor, &AllowAll)
        .map_err(Error::Tag)?;
    Ok(Tag {
        name: request.name.clone(),
        commit,
    })
}

/// Deletes the tag at the commit that it has now and writes the operation `untag`. The commit
/// goes to the core as the value that the tag is expected to have, so a tag that was deleted and
/// set again at another commit since is not deleted by mistake.
///
/// # Errors
///
/// [`Error::Open`], [`Error::TagRefs`], [`Error::NoSuchTag`], and [`Error::Tag`].
pub fn untag(request: &UntagRequest) -> Result<Tag, Error> {
    let repository = open(&request.repository)?;
    let commit = repository
        .refs()
        .tag(&request.name)
        .map_err(Error::TagRefs)?
        .ok_or_else(|| Error::NoSuchTag(request.name.clone()))?
        .object_id();
    let operation = OperationName::try_new("untag").expect("`untag` is an operation name");
    repository
        .delete_tag(&operation, &request.name, commit, &request.actor, &AllowAll)
        .map_err(Error::Tag)?;
    Ok(Tag {
        name: request.name.clone(),
        commit,
    })
}

/// The tags with their commits, sorted by name. It only reads.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::TagRefs`].
pub fn tags(repository: &std::path::Path) -> Result<Vec<Tag>, Error> {
    let repository = open(repository)?;
    let tags = repository.refs().tags().map_err(Error::TagRefs)?;
    Ok(tags
        .into_iter()
        .map(|(name, commit)| Tag {
            name,
            commit: commit.object_id(),
        })
        .collect())
}

impl Tag {
    /// The tag as one JSON object and a newline (`schema`, ADR-018): `tag` and `commit`.
    #[must_use]
    pub fn json(&self) -> String {
        tag_json(&self.name, self.commit)
    }

    /// A deleted tag as one JSON object and a newline: `tag`, `commit`, and `deleted` (true).
    #[must_use]
    pub fn deleted_json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"tag\":{},\"commit\":{},\"deleted\":true}}\n",
            quote(self.name.as_str()),
            quote(&self.commit.to_string())
        )
    }
}

fn tag_json(name: &BranchName, commit: impl fmt::Display) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"tag\":{},\"commit\":{}}}\n",
        quote(name.as_str()),
        quote(&commit.to_string())
    )
}
