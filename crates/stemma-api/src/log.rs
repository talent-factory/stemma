//! `log`: the commits that lead to the working-copy commit, children before parents.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use stemma_core::conflict::AnyCommit;
use stemma_core::history::{self, Parents};
use stemma_core::object::CommitId;

use crate::json::{quote, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `log`.
#[derive(Debug, Clone)]
pub struct LogRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The number of commits; all of them without it.
    pub limit: Option<NonZeroUsize>,
    /// Follow only the first parent of each commit.
    pub first_parent: bool,
}

/// The commits of `log`, children before parents.
#[derive(Debug)]
pub struct Log {
    working_copy: CommitId,
    commits: Vec<(CommitId, AnyCommit)>,
}

/// One commit of [`Log`].
#[derive(Debug, Clone, Copy)]
pub struct LogItem<'a> {
    /// The ID of the commit.
    pub id: CommitId,
    /// The commit.
    pub commit: &'a AnyCommit,
    /// Whether it is the working-copy commit, `@`.
    pub current: bool,
}

/// Walks the history from the working-copy commit, which is `@`: on a branch it is the child of
/// the branch tip (ADR-010), so the tip and all of its ancestors follow. It only reads and takes
/// no snapshot, so it needs no actor.
///
/// # Errors
///
/// [`Error::Open`], [`Error::LogRefs`] if the working-copy commit cannot be read, and
/// [`Error::History`] if a commit cannot be read.
pub fn log(request: &LogRequest) -> Result<Log, Error> {
    let repository = open(&request.repository)?;
    let working_copy = repository.refs().working_copy().map_err(Error::LogRefs)?;
    let commits = history::ancestors(
        repository.objects(),
        working_copy,
        if request.first_parent {
            Parents::First
        } else {
            Parents::All
        },
        request.limit.map(NonZeroUsize::get),
    )
    .map_err(Error::History)?;
    Ok(Log {
        working_copy,
        commits,
    })
}

impl Log {
    /// The commits one by one, children before parents, so that a caller writes each as it comes
    /// and can stop writing early (ADR-034, decision 2). They were all read by [`log`] before this
    /// call: stopping early saves the writing, not the reading.
    pub fn items(&self) -> impl Iterator<Item = LogItem<'_>> {
        self.commits.iter().map(|(id, commit)| LogItem {
            id: *id,
            commit,
            current: *id == self.working_copy,
        })
    }
}

impl LogItem<'_> {
    /// The commit as one JSON object and a newline (`schema`, ADR-018): `commit`, `working_copy`
    /// (true for `@`), `parents` (a list of IDs), `change`, `author`, `time` (seconds since the
    /// Unix epoch, as the commit claims), `message` (verbatim), and `conflict`: `null`, or an
    /// object with `sides` for a commit that records an open conflict.
    #[must_use]
    pub fn json(&self) -> String {
        let commit = self.commit;
        let parents: Vec<String> = commit
            .parents()
            .iter()
            .map(|parent| quote(&parent.to_string()))
            .collect();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"commit\":{},\"working_copy\":{},\"parents\":[{}],\
             \"change\":{},\"author\":{},\"time\":{},\"message\":{},\"conflict\":{}}}\n",
            quote(&self.id.to_string()),
            self.current,
            parents.join(","),
            quote(&commit.change().to_string()),
            quote(&commit.author().to_string()),
            commit.timestamp(),
            quote(commit.message()),
            conflict_sides(commit).map_or_else(
                || "null".to_owned(),
                |sides| format!("{{\"sides\":{sides}}}")
            )
        )
    }
}

/// The number of sides of the conflict that a commit records, or `None` if it records none. Terms
/// that cancel are not counted.
#[must_use]
pub fn conflict_sides(commit: &AnyCommit) -> Option<usize> {
    let sum = commit.tree_sum().simplify();
    (!sum.is_resolved()).then(|| sum.sides())
}
