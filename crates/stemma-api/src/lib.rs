//! The API layer of Stemma (ADR-034).
//!
//! For every operation that the command line offers with `--json`, this crate holds the request
//! (the arguments after parsing, as a type), the call that runs the operation on the core, the
//! result (a type), and the JSON of the result, which is the object that the command writes with
//! `--json` (ADR-018). It also maps every failure of an operation to its exit code ([`Error`]),
//! the failures of the merge gate and of the lease among them ([`review`], ADR-039). The review
//! path (`pr`, `check`, `lease`, and `purge --remote`) has no `--json` yet and passes through the
//! layer with its request and result types alone (ADR-034, decision 2).
//! The CLI and, later, the MCP adapter link it and call it in their own process; neither calls
//! the core for such an operation past it. The CLI keeps the parsing of the arguments, the text
//! output, the writing of its output and the code of a write that fails, the signal codes, the
//! pager, and the terminal interface of `diff --tui`.
//!
//! The layer depends on `stemma-core` and `stemma-remote` alone (decision 7): it wires the HTTP
//! client of `stemma-remote` to the network operations of the core (ADR-022, as amended by
//! ADR-034). It writes JSON by hand and parses none.
//!
//! An operation keeps no state between two calls (decision 6): each call opens the repository and
//! runs as one command of the CLI would. The two warnings of [`discover`] and the warnings that an
//! operation gives while it runs go to the standard error stream, as on the command line.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::Path;

use stemma_core::object::CommitId;
use stemma_core::repository::{Discovered, Repository};
use stemma_core::Actor;

pub mod account;
pub mod activity;
pub mod anchor;
pub mod anchors;
pub mod check;
pub mod commit;
pub mod error;
pub mod json;
pub mod lease;
pub mod log;
pub mod namespace;
pub mod network;
pub mod op_log;
pub mod pr;
pub mod purge_remote;
pub mod push;
pub mod review;
pub mod statements;
pub mod status;
pub mod tag;
pub mod visibility;

pub use error::{by_kind, Error};

/// The name of the environment variable that holds the actor.
pub const ACTOR_ENV: &str = "STEMMA_ACTOR";

/// The actor of a call, from the text of `--actor` or of [`ACTOR_ENV`] (ADR-002). There is no
/// default.
///
/// # Errors
///
/// [`Error::MissingActor`] without a text, [`Error::EmptyActor`] for an empty one,
/// [`Error::ActorNotUtf8`] for bytes that are not UTF-8, and [`Error::Actor`] for a text that is
/// not an actor line.
pub fn actor(text: Option<OsString>) -> Result<Actor, Error> {
    // The flag takes the raw text, so that a value that is not UTF-8 is an error of the actor
    // (code 1) and not a usage error of the parser (code 2).
    match text.as_deref().map(OsStr::to_str) {
        None => Err(Error::MissingActor),
        Some(None) => Err(Error::ActorNotUtf8),
        Some(Some("")) => Err(Error::EmptyActor),
        Some(Some(line)) => line.parse().map_err(Error::Actor),
    }
}

/// Opens the repository that the directory lies in (ADR-009): the directory itself, or the
/// nearest one above it that contains `.stemma`.
///
/// # Errors
///
/// [`Error::Open`] if there is no repository or it cannot be opened.
pub fn open(dir: &Path) -> Result<Repository, Error> {
    discover(dir).map(|found| found.repository)
}

/// Finds the repository as [`open`] does, and warns if the search reached it through a link or
/// from inside a Git checkout below the root: a command in a link to a directory of another
/// repository works in that one, and a command in a Git worktree works in the repository above
/// it.
///
/// # Errors
///
/// [`Error::Open`] if there is no repository or it cannot be opened.
pub fn discover(dir: &Path) -> Result<Discovered, Error> {
    let found = Repository::discover(dir).map_err(Error::Open)?;
    if found.through_link {
        // A warning that cannot be written is dropped on purpose, the result does not depend on it.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: `{}` leads through a link into the repository at `{}`",
            dir.display(),
            found.repository.path().display()
        );
    }
    if let Some(checkout) = &found.nested_git {
        // The files of the checkout are paths of the root, and a `track` or `commit` would write
        // them into its history unless `.stemmaignore` excludes the directory. Dropped on
        // purpose when it cannot be written, as above.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: `{}` lies in the Git checkout `{}` inside the repository at `{}`; \
             the command works in that repository",
            dir.display(),
            checkout.display(),
            found.repository.path().display()
        );
    }
    Ok(found)
}

/// A path as it is written in a message or in the text of the CLI, so that two different paths
/// are never written alike: every character is escaped as `char::escape_debug` does it (a quote,
/// a backslash, a control character, and a combining mark in every position, where
/// `str::escape_debug` leaves one after the first character as it is), and a space at the start
/// or the end of a name is `\u{20}`. The JSON of a path is a plain string, not escaped by this.
#[must_use]
pub fn escape_path(path: &str) -> String {
    path.split('/')
        .map(|name| {
            let last = name.chars().count().saturating_sub(1);
            name.chars()
                .enumerate()
                .map(|(index, c)| match c {
                    ' ' if index == 0 || index == last => "\\u{20}".to_owned(),
                    other => other.escape_debug().to_string(),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The repository, whose snapshot takes the working copy over from its owner if `wanted`
/// (ADR-010). The core takes it over after the checks of the operation, just before the snapshot
/// moves the working-copy commit, so an operation that is refused first takes nothing over.
#[must_use]
pub fn taking_over(repository: Repository, wanted: bool) -> Repository {
    if wanted {
        repository.taking_over()
    } else {
        repository
    }
}

/// The result of an operation that may take the working copy over (`--take-over`), and the number
/// of the entry of the take-over, if one was written. The caller names that entry after it wrote
/// the result ([`TakenOverNote`]), so that the standard output stays the result alone. A failure
/// comes in the same shape, boxed as `Box<TakenOver<Error>>`, because the take-over may have been
/// written before the operation failed: the caller names its entry with the failure, and the
/// layer writes nothing.
#[derive(Debug)]
pub struct TakenOver<T> {
    /// The result of the operation, or its failure.
    pub result: T,
    /// The number of the entry of the take-over, if the operation wrote one.
    pub entry: Option<u64>,
}

impl<T> TakenOver<T> {
    /// A failure before the repository could be taken over: no entry was written.
    fn before(result: T) -> Box<Self> {
        Box::new(Self {
            result,
            entry: None,
        })
    }

    /// Runs `operation` on the repository and keeps the entry of a take-over with its result or
    /// with its failure.
    fn of<E>(
        repository: &Repository,
        operation: impl FnOnce(&Repository) -> Result<T, E>,
    ) -> Result<Self, Box<TakenOver<E>>> {
        let outcome = operation(repository);
        let entry = repository.taken_over().map(|entry| entry.number());
        match outcome {
            Ok(result) => Ok(Self { result, entry }),
            Err(result) => Err(Box::new(TakenOver { result, entry })),
        }
    }
}

/// Names the entry of a take-over on standard error when it is dropped: the caller holds it until
/// it has written the result of the operation.
pub struct TakenOverNote(pub Option<u64>);

impl Drop for TakenOverNote {
    fn drop(&mut self) {
        if let Some(entry) = self.0 {
            // A note that cannot be written is dropped on purpose: the result does not depend
            // on it.
            let _ = writeln!(
                io::stderr(),
                "stemma: took the working copy over as entry {entry}"
            );
        }
    }
}

/// Names the entry of a take-over on standard error when the operation ends, also when it fails
/// after the take-over, so that the output of the command stays as it is. An actor that owns the
/// working copy already writes no entry and gets no note.
pub struct TakeOverNote<'a>(pub &'a Repository);

impl Drop for TakeOverNote<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.0.taken_over() {
            // A note that cannot be written is dropped on purpose: the result does not depend
            // on it.
            let _ = writeln!(
                io::stderr(),
                "stemma: took the working copy over as entry {}",
                entry.number()
            );
        }
    }
}

/// The first 12 hexadecimal digits of a commit ID, for a list that a person reads.
#[must_use]
pub fn short_id(id: CommitId) -> String {
    let text = id.to_string();
    let digits = text.split_once(':').map_or(text.as_str(), |(_, rest)| rest);
    digits.chars().take(12).collect()
}

/// Whether `mask_controls` writes the character as `\u{..}`: the controls of Unicode (C0, DEL, and
/// C1) except the tab, and the characters that change how a terminal lays out or reads the text:
/// the separators U+2028 and U+2029, the direction marks U+200E, U+200F, and U+061C, and the
/// embeddings, overrides, and isolates of the bidirectional algorithm (U+202A to U+202E and
/// U+2066 to U+2069), which can make a line read other than it is stored.
fn is_masked(c: char) -> bool {
    (c.is_control() && c != '\t')
        || matches!(
            c,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'
                | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// The text with every character that `is_masked` selects written as `\u{..}`. The author and
/// the message come from the commit, so they must not steer the terminal of the reader. Other
/// characters, such as umlauts and the tab, stay as they are.
#[must_use]
pub fn mask_controls(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    for c in text.chars() {
        if is_masked(c) {
            masked.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            masked.push(c);
        }
    }
    masked
}

/// Seconds since the Unix epoch as `YYYY-MM-DDThh:mm:ssZ` (UTC), by the civil-from-days
/// algorithm of Howard Hinnant.
#[must_use]
pub fn utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}
