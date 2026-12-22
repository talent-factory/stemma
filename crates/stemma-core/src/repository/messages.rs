//! The index of commit messages: a search over the messages of a history (ADR-015, ADR-017).
//!
//! [`Repository::search_messages`] lists the commits that one or more starts reach and whose
//! message holds every word of a query, in the order of `stemma log` ([`crate::history`]). It
//! reads the object store and the cache of derived data, asks no authorizer, as no read does
//! (ADR-002), and works on a bare repository.
//!
//! A word is a maximal run of alphanumeric characters, in lower case: `Fix STEMMA-454` holds the
//! words `fix`, `stemma`, and `454`. A query is split into words the same way, and a word of the
//! query matches a word of the message that begins with it, so `refact` finds `refactor`.
//!
//! The index of a commit is the index of its parents with the words of its own message: a value
//! of the commit and its ancestors. The cache holds the part that each commit adds (kind
//! `messages`, version 1, without a sub-key): its date, its parents, and its words. A search on a
//! warm cache walks the history from these entries and reads no commit but the starts, so a
//! search costs one small read per commit instead of the read and the check of the object. The
//! part of every commit that the walk read from the store is stored, best effort, unless it is
//! the working-copy commit of a worktree. Parts from the cache that form a cycle, which only a
//! damaged entry can do, make the search walk again from the store and store the parts anew.
//!
//! A combining mark, such as the accent of a decomposed `é`, is no alphanumeric character: it
//! ends a word and is dropped, so a decomposed `café` holds the word `cafe`.

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::fs;

use super::derived::{self, DerivedKind, NewEntry};
use super::Repository;
use crate::conflict::AnyCommit;
use crate::history::{read_commit, HistoryError};
use crate::object::{CommitId, ObjectId};
use crate::store::StoreError;

/// The kind of the cache that holds the part of the index for one commit. The version rises when
/// the split into words, the matching, or the encoding changes.
pub(super) const MESSAGES: DerivedKind = DerivedKind::plain("messages", 1);

/// The first line of an entry of [`MESSAGES`].
const HEADER: &str = "stemma-messages 1";

/// The most bytes of an entry of [`MESSAGES`]. A reader reads no more; a part whose encoding is
/// larger is not stored, because no reader would take it, and is computed on every search.
const ENTRY_LIMIT: u64 = 1 << 20;

/// What the index holds of one commit: its date, which orders the result, its parents, which
/// continue the walk, and the words of its message, sorted and without repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Part {
    timestamp: i64,
    parents: Vec<CommitId>,
    words: Vec<String>,
}

impl Part {
    fn of(commit: &AnyCommit) -> Self {
        Self {
            timestamp: commit.timestamp(),
            parents: commit.parents().to_vec(),
            words: words(commit.message()),
        }
    }

    /// Whether the message holds every word of `query`: for each, a word that begins with it.
    fn matches(&self, query: &[String]) -> bool {
        query.iter().all(|wanted| {
            // The words are sorted, so those that begin with `wanted` follow right after the
            // words that are smaller than it.
            let at = self.words.partition_point(|word| word < wanted);
            self.words
                .get(at)
                .is_some_and(|word| word.starts_with(wanted.as_str()))
        })
    }
}

/// The words of `text`: the maximal runs of alphanumeric characters, in lower case, sorted, and
/// each once.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() {
            // Each character is lowered on its own, so that a letter has one lower form wherever
            // it stands (a final `Σ` is `σ` as well), and what the lowering adds that is not
            // alphanumeric (the dot of `İ`) is dropped.
            word.extend(
                character
                    .to_lowercase()
                    .filter(|lowered| lowered.is_alphanumeric()),
            );
        } else if !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words.sort_unstable();
    words.dedup();
    words
}

/// What the walk keeps of one commit until it is listed.
struct Node {
    timestamp: i64,
    parents: Vec<CommitId>,
    matches: bool,
}

impl Repository {
    /// Returns the commits that `starts` reach, the starts included, whose message holds every
    /// word of `query`, in the order of `stemma log` with all parents: a commit before its
    /// parents, and among the commits that are ready at once the newest commit date first, then
    /// the greater ID. At most `limit` commits are returned; `None` returns all.
    ///
    /// A word is a maximal run of alphanumeric characters, compared in lower case, and a word of
    /// the query matches a word of the message that begins with it. A query without a word
    /// matches every commit. A commit reached from several starts is listed once.
    ///
    /// The walk reads the part of the index of each commit from the cache, or the commit from
    /// the store if the cache has none, and stores what it read from the store, best effort
    /// (ADR-017); a failure to store changes nothing in the result. If the parts from the cache
    /// form a cycle, the walk is repeated from the store. The order needs the whole
    /// reachable set, so the walk reads all of it before it lists the first commit.
    ///
    /// # Errors
    ///
    /// Returns [`MessageSearchError::UnknownCommit`] if the store lacks a start or holds another
    /// kind of object under its ID, and [`MessageSearchError::History`] if a commit of the
    /// history is absent or cannot be read; [`MessageSearchError::store_error`] finds the error
    /// of the store.
    pub fn search_messages(
        &self,
        starts: &[CommitId],
        query: &str,
        limit: Option<usize>,
    ) -> Result<Vec<CommitId>, MessageSearchError> {
        let query = words(query);
        let objects = self.objects();
        // The starts are read from the store in any case, so that an unknown one is refused
        // although the cache may still hold an entry for it.
        let mut read: HashMap<CommitId, AnyCommit> = HashMap::new();
        for &start in starts {
            if read.contains_key(&start) {
                continue;
            }
            let commit = match read_commit(objects, start, None) {
                // The caller named the commit: an object of another kind is no commit either.
                Err(HistoryError::Missing { .. }) => {
                    return Err(MessageSearchError::UnknownCommit { commit: start })
                }
                Err(error)
                    if matches!(error.store_error(), Some(StoreError::KindMismatch { .. })) =>
                {
                    return Err(MessageSearchError::UnknownCommit { commit: start })
                }
                other => other.map_err(MessageSearchError::History)?,
            };
            read.insert(start, commit);
        }

        // A damaged but well-formed entry can name a parent that the store lacks, or a
        // descendant as a parent, so that the commits on the cycle are never ready. Either makes
        // the search walk again from the store, which holds neither: commits are
        // content-addressed and form no cycle. The parts of that walk replace the entries.
        let dir = self.metadata_dir();
        let (hits, found) = match self.walk_messages(starts, &query, limit, &read, true) {
            Ok(Walk::Listed(walked)) => walked,
            Ok(Walk::Cycle(left)) => {
                // Best effort, so that a write that fails below does not keep the cycle.
                for commit in left {
                    let _ = fs::remove_file(derived::entry_path(&dir, MESSAGES, commit, None));
                }
                self.walk_from_store(starts, &query, limit, &read)?
            }
            Err(_) => self.walk_from_store(starts, &query, limit, &read)?,
        };
        let working_copies = derived::working_copies(self);
        let entries: Vec<NewEntry> = found
            .into_iter()
            .filter(|(commit, _)| !working_copies.contains(commit))
            .map(|(commit, part)| NewEntry {
                kind: MESSAGES,
                commit,
                sub: None,
                bytes: encode(&part),
            })
            .filter(|entry| entry.bytes.len() as u64 <= ENTRY_LIMIT)
            .collect();
        self.store_derived(&entries);
        Ok(hits)
    }

    /// Walks the history from the store alone, without the cache.
    fn walk_from_store(
        &self,
        starts: &[CommitId],
        query: &[String],
        limit: Option<usize>,
        read: &HashMap<CommitId, AnyCommit>,
    ) -> Result<Walked, MessageSearchError> {
        match self.walk_messages(starts, query, limit, read, false)? {
            Walk::Listed(walked) => Ok(walked),
            Walk::Cycle(_) => unreachable!("the commits of the store form no cycle"),
        }
    }

    /// Walks the history from `starts` and returns the commits that match `query` in the order
    /// of `stemma log`, at most `limit`, with the parts that it read from the store. `read` holds
    /// the starts, whose part always comes from their commit. With `cached`, the part of every
    /// other commit comes from the cache where it is there. Returns [`Walk::Cycle`] if the parts
    /// form a cycle, which only parts from the cache can do.
    fn walk_messages(
        &self,
        starts: &[CommitId],
        query: &[String],
        limit: Option<usize>,
        read: &HashMap<CommitId, AnyCommit>,
        cached: bool,
    ) -> Result<Walk, MessageSearchError> {
        // The first pass finds every reachable commit once and counts, for each, the edges from
        // its children, as `history::ancestors` does.
        let dir = self.metadata_dir();
        let mut nodes: HashMap<CommitId, Node> = HashMap::new();
        let mut waiting: HashMap<CommitId, usize> = HashMap::new();
        let mut found: Vec<(CommitId, Part)> = Vec::new();
        let mut pending: Vec<(CommitId, Option<CommitId>)> =
            starts.iter().rev().map(|&start| (start, None)).collect();
        while let Some((id, child)) = pending.pop() {
            if nodes.contains_key(&id) {
                continue;
            }
            let from_cache = cached
                .then(|| derived::read(&dir, MESSAGES, id, None, ENTRY_LIMIT))
                .flatten()
                .and_then(|bytes| decode(&bytes));
            let part = match (read.get(&id), from_cache) {
                // A start was read from the store anyway: its part comes from its commit, and an
                // entry that differs from it is replaced.
                (Some(commit), from_cache) => {
                    let part = Part::of(commit);
                    if from_cache.as_ref() != Some(&part) {
                        found.push((id, part.clone()));
                    }
                    part
                }
                (None, Some(part)) => part,
                (None, None) => {
                    let part = Part::of(
                        &read_commit(self.objects(), id, child)
                            .map_err(MessageSearchError::History)?,
                    );
                    found.push((id, part.clone()));
                    part
                }
            };
            for &parent in &part.parents {
                *waiting.entry(parent).or_insert(0) += 1;
                pending.push((parent, Some(id)));
            }
            let matches = part.matches(query);
            nodes.insert(
                id,
                Node {
                    timestamp: part.timestamp,
                    parents: part.parents,
                    matches,
                },
            );
        }

        // A start that no other commit of the set names as a parent is ready first. The list
        // runs to its end also past `limit`, so that a cycle cannot hide behind it.
        let mut ready = BinaryHeap::new();
        let mut seen = HashSet::new();
        for &start in starts {
            if seen.insert(start) && !waiting.contains_key(&start) {
                ready.push((nodes[&start].timestamp, start));
            }
        }
        let mut hits = Vec::new();
        while let Some((_, id)) = ready.pop() {
            let node = nodes
                .remove(&id)
                .expect("a ready commit is found and not yet listed");
            if node.matches && limit.is_none_or(|limit| hits.len() < limit) {
                hits.push(id);
            }
            for parent in &node.parents {
                let count = waiting.get_mut(parent).expect("every parent was counted");
                *count -= 1;
                if *count == 0 {
                    ready.push((nodes[parent].timestamp, *parent));
                }
            }
        }
        if nodes.is_empty() {
            Ok(Walk::Listed((hits, found)))
        } else {
            Ok(Walk::Cycle(nodes.into_keys().collect()))
        }
    }
}

/// The result of one walk: the matching commits in order, and the parts read from the store.
type Walked = (Vec<CommitId>, Vec<(CommitId, Part)>);

/// How a walk ended.
enum Walk {
    /// Every commit was listed.
    Listed(Walked),
    /// The parts form a cycle; these commits were never ready.
    Cycle(Vec<CommitId>),
}

/// Encodes the part of the index for one commit for an entry of the cache.
///
/// ```text
/// stemma-messages 1
/// time <commit date>
/// parents <k>
/// <commit ID>          k lines, in the order of the parents
/// words <n>
/// <word>               n lines, sorted by their bytes, each once
/// ```
///
/// A word holds no newline, as it is alphanumeric, so the same part gives the same bytes.
fn encode(part: &Part) -> Vec<u8> {
    let mut out = format!(
        "{HEADER}\ntime {}\nparents {}\n",
        part.timestamp,
        part.parents.len()
    );
    for parent in &part.parents {
        out.push_str(&format!("{parent}\n"));
    }
    out.push_str(&format!("words {}\n", part.words.len()));
    for word in &part.words {
        out.push_str(word);
        out.push('\n');
    }
    out.into_bytes()
}

/// Decodes an entry that [`encode`] wrote. Returns `None` for anything else: a count that does
/// not fit the lines, an empty word, a word with a space or a control character, words out of
/// order or repeated, or bytes that are not in the form that `encode` gives for the part they
/// hold. Nothing is allocated for a count before its lines are there; the last check encodes the
/// part again and compares.
fn decode(bytes: &[u8]) -> Option<Part> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.split_terminator('\n');
    if lines.next()? != HEADER {
        return None;
    }
    let timestamp: i64 = lines.next()?.strip_prefix("time ")?.parse().ok()?;
    let parent_count: usize = lines.next()?.strip_prefix("parents ")?.parse().ok()?;
    let mut parents = Vec::new();
    for _ in 0..parent_count {
        let id: ObjectId = lines.next()?.parse().ok()?;
        parents.push(CommitId::new(id));
    }
    let word_count: usize = lines.next()?.strip_prefix("words ")?.parse().ok()?;
    let words: Vec<String> = lines.map(str::to_owned).collect();
    let well_formed = words.len() == word_count
        && words.iter().all(|word| {
            !word.is_empty()
                && word
                    .chars()
                    .all(|character| !character.is_whitespace() && !character.is_control())
        })
        && words.windows(2).all(|pair| pair[0] < pair[1]);
    if !well_formed {
        return None;
    }
    let part = Part {
        timestamp,
        parents,
        words,
    };
    (encode(&part) == bytes).then_some(part)
}

/// Why [`Repository::search_messages`] failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum MessageSearchError {
    /// The store lacks a start, or holds another kind of object under its ID.
    UnknownCommit {
        /// The start.
        commit: CommitId,
    },
    /// A commit of the history cannot be read, or a parent is absent.
    History(HistoryError),
}

impl MessageSearchError {
    /// The error of the store behind this one, if the store failed.
    #[must_use]
    pub fn store_error(&self) -> Option<&StoreError> {
        match self {
            Self::History(source) => source.store_error(),
            Self::UnknownCommit { .. } => None,
        }
    }
}

impl fmt::Display for MessageSearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommit { commit } => {
                write!(f, "commit {commit} is not in the object store")
            }
            Self::History(source) => write!(f, "{source}"),
        }
    }
}

impl Error for MessageSearchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // The message of the wrapped error is part of the message here, so the source is its
        // cause (see the crate documentation).
        match self {
            Self::History(source) => source.source(),
            Self::UnknownCommit { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests;
