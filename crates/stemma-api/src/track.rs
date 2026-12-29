//! `track` and `diff`: the two operations whose paths are relative to the directory of the call,
//! not to the root of the repository. Each finds the repository above the directory, takes the
//! paths into the root, and may take the working copy over (`--take-over`).

use std::path::PathBuf;

use stemma_core::repository::{
    normalize_path_in, Comparison, Diff, Discovered, Repository, TrackError, Tracking,
};
use stemma_core::{Actor, AllowAll};

use crate::{discover, taking_over, Answer, Error, TakenOver};

/// The arguments of `track`.
#[derive(Debug, Clone)]
pub struct TrackRequest {
    /// The directory of the call: the one that contains `.stemma`, or one below it. The paths are
    /// relative to it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The files and directories to track.
    pub paths: Vec<String>,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// The arguments of `diff`.
#[derive(Debug, Clone)]
pub struct DiffRequest<'a> {
    /// The directory of the call: the one that contains `.stemma`, or one below it. The paths are
    /// relative to it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The two sides.
    pub comparison: Comparison<'a>,
    /// The files that the diff is limited to; all files if empty.
    pub paths: Vec<String>,
    /// Take the working copy over from its owner when the snapshot is made.
    pub take_over: bool,
}

/// Finds the repository above `directory`, takes `paths` into its root, and runs `operation` on
/// it, taken over if `take_over` is set; the subdirectory of the call goes to `operation` too.
fn below<T>(
    directory: &std::path::Path,
    paths: &[String],
    take_over: bool,
    operation: impl FnOnce(&Repository, &[String], &str) -> Result<T, Error>,
) -> Answer<T> {
    let Discovered {
        repository,
        subdirectory,
        ..
    } = discover(directory).map_err(TakenOver::before)?;
    let repository = taking_over(repository, take_over);
    let paths: Vec<String> = paths
        .iter()
        .map(|path| normalize_path_in(&subdirectory, path))
        .collect();
    TakenOver::of(&repository, |repository| {
        operation(repository, &paths, &subdirectory)
    })
}

/// Tracks the files: the core takes the snapshot, and the files are part of the working-copy
/// commit from then on. The files are tracked and the pointer moved, but not flushed, in
/// [`TrackError::NotDurable`], which the caller reports with its code, 3, after the result.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Track`]; a path that is not spelled as on disk, in a call below
/// the root, is [`Error::TrackSpelling`], whose message names the path from the directory of the
/// call as well.
pub fn track(request: &TrackRequest) -> Answer<Tracking> {
    below(
        &request.repository,
        &request.paths,
        request.take_over,
        |repository, paths, subdirectory| {
            repository
                .track(paths, &request.actor, &AllowAll)
                .map_err(|error| below_the_root(error, subdirectory))
        },
    )
}

/// The failure of a `track` that ran in `subdirectory` of the root: a refusal for the spelling of a
/// path becomes [`Error::TrackSpelling`], so that its message names the path from there too. Any
/// other failure, and every failure at the root, is [`Error::Track`].
fn below_the_root(error: TrackError, subdirectory: &str) -> Error {
    match error {
        error @ TrackError::Spelling { .. } if !subdirectory.is_empty() => Error::TrackSpelling {
            error: Box::new(error),
            subdirectory: subdirectory.to_owned(),
        },
        other => Error::Track(other),
    }
}

/// The changes between the two sides, limited to the paths. The core saves the tracked files
/// first when a side is the working copy ([`Diff::saved_entry`]).
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Diff`].
pub fn diff(request: &DiffRequest<'_>) -> Answer<Diff> {
    below(
        &request.repository,
        &request.paths,
        request.take_over,
        |repository, paths, _| {
            repository
                .diff_paths(&request.actor, &AllowAll, request.comparison, paths)
                .map_err(Error::Diff)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_spelling_refusal_below_the_root_gets_the_second_hint() {
        let spelling = || TrackError::Spelling {
            path: "src/foo.txt".to_owned(),
            on_disk: Some("src/Foo.txt".to_owned()),
        };
        assert!(matches!(
            below_the_root(spelling(), "src"),
            Error::TrackSpelling { .. }
        ));
        // At the root there is nothing to translate, and another failure stays as it is.
        assert!(matches!(
            below_the_root(spelling(), ""),
            Error::Track(TrackError::Spelling { .. })
        ));
        let other = TrackError::NotFound {
            path: "src/x".to_owned(),
        };
        assert!(matches!(
            below_the_root(other, "src"),
            Error::Track(TrackError::NotFound { .. })
        ));
        // A hint without a spelling (`on_disk` is `None`) adds nothing to the core message.
        let error = below_the_root(
            TrackError::Spelling {
                path: "src/foo.txt".to_owned(),
                on_disk: None,
            },
            "src",
        );
        assert!(!error.to_string().contains("write `"), "{error}");
        // Names are written escaped, as in the other output.
        let error = Error::TrackSpelling {
            error: Box::new(TrackError::Spelling {
                path: "s\nrc/foo".to_owned(),
                on_disk: Some("s\nrc/Foo".to_owned()),
            }),
            subdirectory: "s\nrc".to_owned(),
        };
        assert!(!error.to_string().contains('\n'), "{error}");
    }
}
