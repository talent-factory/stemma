//! `track` and `diff`: the two operations whose paths are relative to the directory of the call,
//! not to the root of the repository. Each finds the repository above the directory, takes the
//! paths into the root, and may take the working copy over (`--take-over`).

use std::path::{Path, PathBuf};

use stemma_core::diff::{Edit, Hunk};
use stemma_core::object::ObjectId;
use stemma_core::repository::{
    normalize_path_in, Comparison, Content, Diff, Discovered, FileDiff, Repository, Side, TextDiff,
    TrackError, Tracking,
};
use stemma_core::store::ObjectStore;
use stemma_core::{Actor, AllowAll};

use crate::json::{json_number, quote, JSON_SCHEMA};
use crate::{discover, open, taking_over, Answer, Error, TakenOver};

/// Whether the store of the repository in `repository` holds every one of `ids` as a commit. It
/// opens the repository once and only reads, and any failure counts as no: a caller asks it
/// before it records IDs that it was given, so that the ID of a blob or a tree is withheld
/// (ADR-037, decision 6).
#[must_use]
pub fn holds_commits(repository: &Path, ids: &[ObjectId]) -> bool {
    open(repository).is_ok_and(|repository| {
        ids.iter()
            .all(|id| matches!(repository.objects().get_commit_object(id), Ok(Some(_))))
    })
}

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

/// [`track`] with `paths` relative to the root of the repository, wherever below the root
/// `repository` is, as for [`diff_from_root`]: the tool `track` takes the paths as the answers
/// of the other tools name them (ADR-035).
///
/// # Errors
///
/// As for [`track`]; a refused spelling is [`Error::Track`], as at the root.
pub fn track_from_root(request: &TrackRequest) -> Answer<Tracking> {
    let paths: Vec<String> = request
        .paths
        .iter()
        .map(|path| normalize_path_in("", path))
        .collect();
    let Discovered { repository, .. } = discover(&request.repository).map_err(TakenOver::before)?;
    let repository = taking_over(repository, request.take_over);
    TakenOver::of(&repository, |repository| {
        repository
            .track(&paths, &request.actor, &AllowAll)
            .map_err(Error::Track)
    })
}

/// What `track` did as one JSON object and a newline (`schema`, ADR-018): `added`, the files
/// that are tracked now and were not before, in the order of their paths, relative to the root.
/// A file that was tracked already is not in it, so the list may be empty. The object is the same
/// when the files are tracked but could not be flushed (code 3).
#[must_use]
pub fn tracked_json(added: &[String]) -> String {
    let added = added
        .iter()
        .map(|path| quote(path))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{\"schema\":{JSON_SCHEMA},\"added\":[{added}]}}\n")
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

/// [`diff`] with `paths` relative to the root of the repository, wherever below the root
/// `repository` is. A caller whose paths come from an earlier answer, which names the files from
/// the root, uses it, as the tool `diff_commits` does (ADR-035).
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Diff`].
pub fn diff_from_root(request: &DiffRequest<'_>) -> Answer<Diff> {
    let paths: Vec<String> = request
        .paths
        .iter()
        .map(|path| normalize_path_in("", path))
        .collect();
    let Discovered { repository, .. } = discover(&request.repository).map_err(TakenOver::before)?;
    let repository = taking_over(repository, request.take_over);
    TakenOver::of(&repository, |repository| {
        repository
            .diff_paths(&request.actor, &AllowAll, request.comparison, &paths)
            .map_err(Error::Diff)
    })
}

/// The diff as one JSON object and a newline (`schema`, ADR-018), built on the hunk structure of
/// the core (chapter 5):
///
/// - `old` and `new`: the sides, each an object with `commit` and `working_copy` (true for the
///   working-copy commit); `old` is `null` when the working-copy commit has no parent.
/// - `entry`: the entry of the snapshot that the diff took of the working copy before it
///   compared, or `null` (always for two commits).
/// - `differs`: whether a file differs, the condition of `--exit-code`.
/// - `files`: the files that differ, sorted by path, each with `path`, `old_exists`,
///   `new_exists`, `conflict`, `content` (`text`, `binary`, `too_large`, or `other` for a kind
///   that this version cannot show), and `hunks`, empty unless the content is `text`.
/// - A hunk has `old_start` and `new_start`, the zero-based index of its first line on each
///   side, `old_len` and `new_len`, and `lines`, its lines in order: each with `kind`
///   (`context`, `delete`, or `insert`), `old` and `new` (the line numbers from 1, `null` on the
///   side where the line is not), and `text`, the line as stored, with its line end.
#[must_use]
pub fn diff_json(diff: &Diff) -> String {
    let files: Vec<String> = diff.files().iter().map(file_json).collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"old\":{},\"new\":{},\"entry\":{},\"differs\":{},\
         \"files\":[{}]}}\n",
        diff.old_side().map_or_else(|| "null".to_owned(), side_json),
        side_json(diff.new_side()),
        json_number(diff.saved_entry()),
        !diff.files().is_empty(),
        files.join(",")
    )
}

fn side_json(side: Side) -> String {
    format!(
        "{{\"commit\":{},\"working_copy\":{}}}",
        quote(&side.commit().to_string()),
        matches!(side, Side::WorkingCopy(_))
    )
}

fn file_json(file: &FileDiff) -> String {
    let (content, hunks) = match file.content() {
        Content::Text(text) => (
            "text",
            text.hunks()
                .iter()
                .map(|hunk| hunk_json(text, hunk))
                .collect(),
        ),
        Content::Binary => ("binary", Vec::new()),
        Content::TooLarge => ("too_large", Vec::new()),
        // A kind of content that this version does not know how to show.
        _ => ("other", Vec::new()),
    };
    format!(
        "{{\"path\":{},\"old_exists\":{},\"new_exists\":{},\"conflict\":{},\
         \"content\":\"{content}\",\"hunks\":[{}]}}",
        quote(file.path()),
        file.old_exists(),
        file.new_exists(),
        file.conflict(),
        hunks.join(",")
    )
}

fn hunk_json(text: &TextDiff, hunk: &Hunk) -> String {
    let (old_lines, new_lines) = (text.old_lines(), text.new_lines());
    let lines: Vec<String> = hunk
        .edits
        .iter()
        .map(|edit| {
            let (kind, old, new, line) = match *edit {
                Edit::Equal { old, new } => ("context", Some(old), Some(new), &old_lines[old]),
                Edit::Delete { old } => ("delete", Some(old), None, &old_lines[old]),
                Edit::Insert { new } => ("insert", None, Some(new), &new_lines[new]),
            };
            format!(
                "{{\"kind\":\"{kind}\",\"old\":{},\"new\":{},\"text\":{}}}",
                json_number(old.map(|index| index + 1)),
                json_number(new.map(|index| index + 1)),
                quote(line)
            )
        })
        .collect();
    format!(
        "{{\"old_start\":{},\"old_len\":{},\"new_start\":{},\"new_len\":{},\"lines\":[{}]}}",
        hunk.old_start,
        hunk.old_len,
        hunk.new_start,
        hunk.new_len,
        lines.join(",")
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
