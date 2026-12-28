//! `commit`: names the working-copy commit and starts a new one.

use std::path::PathBuf;

use stemma_core::repository::Committed;
use stemma_core::{Actor, AllowAll};

use crate::json::{quote, JSON_SCHEMA};
use crate::{open, taking_over, Error, TakenOver};

/// The arguments of `commit`.
#[derive(Debug, Clone)]
pub struct CommitRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The message of the commit.
    pub message: String,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// Names the working-copy commit and starts a new one. The core saves the tracked files first, so
/// a change since the last command is part of the commit. A commit whose directory could not be
/// flushed is a result (`Committed::late`), which the caller reports with the code of [`code`],
/// 3, after the object (ADR-018). `Committed::resumed` says that the call finished a commit that
/// had stopped, and that its message was not used.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Commit`], each as a [`TakenOver`] that names the entry of a
/// take-over written before the failure; the code of the latter is 3 if a pointer moved
/// ([`crate::error::pointer_moved`]).
pub fn commit(request: &CommitRequest) -> Result<TakenOver<Committed>, Box<TakenOver<Error>>> {
    let repository = open(&request.repository).map_err(TakenOver::before)?;
    let repository = taking_over(repository, request.take_over);
    TakenOver::of(&repository, |repository| {
        repository
            .commit(&request.message, &request.actor, &AllowAll)
            .map_err(Error::Commit)
    })
}

/// The exit code of a commit that was made (ADR-018): 3 if its directory could not be flushed
/// (`Committed::late`), because the commit exists but may not survive a crash, and 0 otherwise.
#[must_use]
pub fn code(result: &Committed) -> u8 {
    if result.late.is_some() {
        3
    } else {
        0
    }
}

/// The commit as one JSON object and a newline (`schema`, ADR-018): `commit`, `branch`, and
/// `resumed`.
#[must_use]
pub fn json(result: &Committed) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"commit\":{},\"branch\":{},\"resumed\":{}}}\n",
        quote(&result.commit.to_string()),
        quote(&result.branch.to_string()),
        result.resumed
    )
}
