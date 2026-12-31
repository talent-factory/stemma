//! `status`: what the working copy changes, which files are not tracked, and which files an
//! interrupted checkout left.

use std::path::PathBuf;

use stemma_core::repository::{ConflictedFile, Status};
use stemma_core::{Actor, AllowAll};

use crate::json::{quote, JSON_SCHEMA};
use crate::{open, taking_over, Error, TakenOver};

/// The arguments of `status`.
#[derive(Debug, Clone)]
pub struct StatusRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it; the snapshot that it takes is made by this actor.
    pub actor: Actor,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// Saves the tracked files and reports the status. A snapshot that could not be flushed is part
/// of the result (`Status::snapshot`): the status exists, and the caller reports it with the code
/// of [`code`], 3, after the status (ADR-018).
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Status`], each as a [`TakenOver`] that names the entry of a
/// take-over written before the failure.
pub fn status(request: &StatusRequest) -> Result<TakenOver<Status>, Box<TakenOver<Error>>> {
    let repository = open(&request.repository).map_err(TakenOver::before)?;
    let repository = taking_over(repository, request.take_over);
    TakenOver::of(&repository, |repository| {
        repository
            .status(&request.actor, &AllowAll)
            .map_err(Error::Status)
    })
}

/// The exit code of a status that was reported (ADR-018): 3 if the snapshot that it took could
/// not be flushed (`Saved::late`), because its entry exists but may not survive a crash, and 0
/// otherwise.
#[must_use]
pub fn code(status: &Status) -> u8 {
    if status
        .snapshot
        .as_ref()
        .is_some_and(|saved| saved.late.is_some())
    {
        3
    } else {
        0
    }
}

/// The status as one JSON object and a newline (`schema`, ADR-018): `clean`, `conflicts` (a list
/// of `path` and `sides`), `changes` (a list of `kind` and `path`), `untracked`, and `leftovers`.
/// A path is a plain JSON string, not escaped by [`crate::escape_path`].
#[must_use]
pub fn json(status: &Status) -> String {
    let paths = |paths: &[String]| {
        paths
            .iter()
            .map(|path| quote(path))
            .collect::<Vec<_>>()
            .join(",")
    };
    let changes = status
        .changes
        .iter()
        .map(|change| {
            format!(
                "{{\"kind\":\"{}\",\"path\":{}}}",
                change.kind.letter(),
                quote(&change.path)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let conflicts = conflicts_json(&status.conflicts);
    let clean = status.conflicts.is_empty()
        && status.changes.is_empty()
        && status.untracked.is_empty()
        && status.leftovers.is_empty();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"clean\":{clean},\"conflicts\":{conflicts},\
         \"changes\":[{changes}],\"untracked\":[{}],\"leftovers\":[{}]}}\n",
        paths(&status.untracked),
        paths(&status.leftovers)
    )
}

/// The paths in conflict as the JSON list of `status`, which `switch`, `rebase`, and `merge` write
/// as well (ADR-039, decision 7): one object with `path` and `sides` for each, in their order.
#[must_use]
pub fn conflicts_json(conflicts: &[ConflictedFile]) -> String {
    let items = conflicts
        .iter()
        .map(|conflict| {
            format!(
                "{{\"path\":{},\"sides\":{}}}",
                quote(&conflict.path),
                conflict.sides
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("[{items}]")
}
