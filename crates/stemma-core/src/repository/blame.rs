//! Blame: the commit that brought each line of a file at a commit (ADR-015, ADR-017).
//!
//! [`Repository::blame`] answers for one path at one commit, [`Repository::blame_before`] for the
//! same path at the first parent of a commit: the blame before the change. Both read the object
//! store and the cache of derived data, ask no authorizer, as no read does (ADR-002), and work on
//! a bare repository.
//!
//! The value is defined recursively. If a parent holds the same blob at the path, the commit
//! changed nothing there and has the value of the first such parent. Otherwise each line that the
//! edit script of [`crate::diff::diff_byte_lines`] keeps from a parent comes from where that line
//! of the parent came from, the parents tried in their order; every other line comes from the
//! commit itself. A parent without the file, or with a binary or too large file at the path,
//! contributes no line. The path is followed as it is: a file that was renamed starts at the
//! commit of the rename.
//!
//! The value of every commit that the walk passed and did not find in the cache is stored, keyed by
//! the commit and the path (kind `blame`, version 1), unless it is the working-copy commit of a
//! worktree. An entry holds commit IDs and line numbers, no content. A symbolic link is no file
//! to blame.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::rc::Rc;

use super::derived::{self, DerivedKind, NewEntry};
use super::{conflicted, Repository, SnapshotError};
use crate::conflict::AnyCommit;
use crate::diff::{diff_byte_lines, is_binary, is_too_large, Edit};
use crate::history::{read_commit, HistoryError};
use crate::object::{CommitId, EntryMode, Kind, ObjectId, TreeId};
use crate::refs::{parse_working_copy, WORKTREES_DIR};
use crate::store::{FsObjectStore, ObjectStore, ReadError, StoreError};

/// The kind of the cache that holds a blame. The version rises when the algorithm or the encoding
/// changes.
pub(super) const BLAME: DerivedKind = DerivedKind::keyed("blame", 1);

/// The first line of an entry of [`BLAME`].
const HEADER: &str = "stemma-blame 1";

/// The most bytes that one line of the file adds to an entry of [`BLAME`]: an origin of its own
/// (`b3:`, 64 hexadecimal digits, and a newline) and a run of its own (three numbers of at most
/// ten digits, two spaces, and a newline).
const BYTES_PER_LINE: u64 = 68 + 33;

/// The bytes of an entry of [`BLAME`] besides its lines and its path: the four lines of its
/// head without the path itself, which the reader adds.
const HEAD_BYTES: u64 = 64;

/// The blame of one file at one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blame {
    commit: CommitId,
    path: String,
    lines: Vec<BlameLine>,
}

impl Blame {
    /// The commit that the blame is for.
    pub fn commit(&self) -> CommitId {
        self.commit
    }

    /// The path of the file.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The lines of the file, in order.
    pub fn lines(&self) -> &[BlameLine] {
        &self.lines
    }
}

/// One line of a [`Blame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameLine {
    origin: CommitId,
    origin_line: usize,
    content: Vec<u8>,
}

impl BlameLine {
    /// The commit that brought the line.
    pub fn origin(&self) -> CommitId {
        self.origin
    }

    /// The number of the line in the file at [`origin`](Self::origin), counted from 1.
    pub fn origin_line(&self) -> usize {
        self.origin_line
    }

    /// The bytes of the line with its line end; the last line of a file has none if the file does
    /// not end with one.
    pub fn content(&self) -> &[u8] {
        &self.content
    }
}

/// Where a line came from, with the commit as an index into the commits of one walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Origin {
    commit: u32,
    line: u32,
}

/// What a walk keeps of a blob that it read: whether it can be blamed, neither binary nor too
/// large, and its number of lines.
#[derive(Debug, Clone, Copy)]
struct Shape {
    text: bool,
    lines: usize,
}

/// What a walk knows about one commit: the blob at the path, if it is a file, and the parents.
#[derive(Debug, Clone)]
struct Node {
    file: Option<ObjectId>,
    parents: Vec<CommitId>,
}

impl Repository {
    /// Returns the blame of the file `path` at `commit`: for every line, the commit that brought
    /// it and its number there.
    ///
    /// `path` is in the form of the repository: relative, with `/` between its parts, and without
    /// an empty part, `.`, or `..`. A commit with an open conflict is read as the tree that shows
    /// the conflict, with the markers, as the diff reads it; the trees of that view stay in
    /// memory. The values that the walk computed are stored in the cache, best effort
    /// (ADR-017); a failure to store changes nothing in the result.
    ///
    /// # Errors
    ///
    /// Returns [`BlameError::InvalidPath`] for a path that is not in the form of the repository,
    /// [`BlameError::UnknownCommit`] if the store lacks `commit`, [`BlameError::NoSuchFile`] if
    /// the commit holds no file at the path, [`BlameError::Binary`] and [`BlameError::TooLarge`]
    /// for a file that has no lines to blame, and [`BlameError::History`],
    /// [`BlameError::Store`], [`BlameError::Missing`], [`BlameError::Damaged`], and
    /// [`BlameError::View`] if an object of the history cannot be read;
    /// [`BlameError::store_error`] finds the error of the store in any of them.
    pub fn blame(&self, commit: CommitId, path: &str) -> Result<Blame, BlameError> {
        if !is_file_path(path) {
            return Err(BlameError::InvalidPath {
                path: path.to_owned(),
            });
        }
        Walk::new(self, path).blame(commit)
    }

    /// Returns the blame of the file `path` at the first parent of `commit`: the blame before the
    /// change that `commit` made. `None` if `commit` has no parent, or if its first parent holds
    /// no file at the path, as for a change that adds the file.
    ///
    /// # Errors
    ///
    /// Those of [`blame`](Self::blame), for the parent. A first parent with a binary or too large
    /// file at the path is [`BlameError::Binary`] or [`BlameError::TooLarge`] for the parent, not
    /// `None`: it holds a file, but one without lines.
    pub fn blame_before(&self, commit: CommitId, path: &str) -> Result<Option<Blame>, BlameError> {
        if !is_file_path(path) {
            return Err(BlameError::InvalidPath {
                path: path.to_owned(),
            });
        }
        let mut walk = Walk::new(self, path);
        let Some(parent) = walk.start(commit)?.parents().first().copied() else {
            return Ok(None);
        };
        if walk.node(parent, Some(commit))?.file.is_none() {
            return Ok(None);
        }
        walk.blame(parent).map(Some)
    }
}

/// The state of one blame: the store to read through, the nodes and the values found so far.
struct Walk<'a> {
    repository: &'a Repository,
    /// The store of the repository with a memory of its own, so that the view of a commit with a
    /// conflict writes no file.
    objects: FsObjectStore,
    path: &'a str,
    nodes: HashMap<CommitId, Rc<Node>>,
    /// What the walk knows of a blob without keeping its content.
    shapes: HashMap<ObjectId, Shape>,
    commits: Vec<CommitId>,
    index: HashMap<CommitId, u32>,
}

impl<'a> Walk<'a> {
    fn new(repository: &'a Repository, path: &'a str) -> Self {
        Self {
            repository,
            objects: repository.objects().overlay(),
            path,
            nodes: HashMap::new(),
            shapes: HashMap::new(),
            commits: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// Reads the commit where the walk starts; an absent one is [`BlameError::UnknownCommit`].
    fn start(&mut self, commit: CommitId) -> Result<AnyCommit, BlameError> {
        match read_commit(&self.objects, commit, None) {
            // The caller named the commit: an object of another kind is no commit either.
            Err(HistoryError::Missing { .. }) => Err(BlameError::UnknownCommit { commit }),
            Err(error) if matches!(error.store_error(), Some(StoreError::KindMismatch { .. })) => {
                Err(BlameError::UnknownCommit { commit })
            }
            other => other.map_err(BlameError::History),
        }
    }

    fn blame(mut self, commit: CommitId) -> Result<Blame, BlameError> {
        self.start(commit)?;
        let Some(blob) = self.node(commit, None)?.file else {
            return Err(BlameError::NoSuchFile {
                commit,
                path: self.path.to_owned(),
            });
        };
        let content = self.blob(blob)?;
        if is_binary(&content) {
            return Err(BlameError::Binary {
                commit,
                path: self.path.to_owned(),
            });
        }
        if is_too_large(&content) {
            return Err(BlameError::TooLarge {
                commit,
                path: self.path.to_owned(),
            });
        }
        let (origins, entries) = self.walk(commit)?;
        self.repository.store_derived(&entries);
        let lines = split_lines(&content)
            .into_iter()
            .zip(origins.iter())
            .map(|(line, origin)| BlameLine {
                origin: self.commits[origin.commit as usize],
                origin_line: origin.line as usize,
                content: line.to_vec(),
            })
            .collect();
        Ok(Blame {
            commit,
            path: self.path.to_owned(),
            lines,
        })
    }

    /// Computes the value of `start`, whose file is text, and returns it with the entries to
    /// store. The walk keeps its own stack, so a long history does not grow the call stack.
    fn walk(&mut self, start: CommitId) -> Result<(Rc<[Origin]>, Vec<NewEntry>), BlameError> {
        let mut values: HashMap<CommitId, Rc<[Origin]>> = HashMap::new();
        let mut looked: HashSet<CommitId> = HashSet::new();
        // The commits whose value the walk found without the cache, in the order it found them.
        let mut found: Vec<CommitId> = Vec::new();
        let mut stack = vec![start];
        while let Some(&commit) = stack.last() {
            if values.contains_key(&commit) {
                stack.pop();
                continue;
            }
            let node = self.node(commit, None)?;
            let blob = node
                .file
                .expect("the walk visits only commits with the file");
            if looked.insert(commit) {
                if let Some(value) = self.cached(commit, blob)? {
                    values.insert(commit, value);
                    stack.pop();
                    continue;
                }
            }
            // A parent with the same blob: the commit changed nothing at the path.
            let mut same = None;
            for parent in &node.parents {
                if self.node(*parent, Some(commit))?.file == Some(blob) {
                    same = Some(*parent);
                    break;
                }
            }
            if let Some(parent) = same {
                match values.get(&parent) {
                    Some(value) => {
                        values.insert(commit, Rc::clone(value));
                        found.push(commit);
                        stack.pop();
                    }
                    None => stack.push(parent),
                }
                continue;
            }
            let mut sources = Vec::new();
            for parent in &node.parents {
                if let Some(file) = self.node(*parent, Some(commit))?.file {
                    if self.is_text(file)? {
                        sources.push((*parent, file));
                    }
                }
            }
            if let Some((parent, _)) = sources.iter().find(|(p, _)| !values.contains_key(p)) {
                stack.push(*parent);
                continue;
            }
            let value = self.compute(commit, blob, &sources, &values)?;
            values.insert(commit, value);
            found.push(commit);
            stack.pop();
        }
        let value = Rc::clone(&values[&start]);
        let working_copies = self.working_copies();
        let entries = found
            .into_iter()
            .filter(|commit| !working_copies.contains(commit))
            .map(|commit| NewEntry {
                kind: BLAME,
                commit,
                sub: Some(self.path.as_bytes().to_vec()),
                bytes: encode(self.path, &self.resolve(&values[&commit])),
            })
            .collect();
        Ok((value, entries))
    }

    /// The value of `commit`, which changed the file to `blob`, from the values of `sources`, the
    /// parents with a text file at the path.
    fn compute(
        &mut self,
        commit: CommitId,
        blob: ObjectId,
        sources: &[(CommitId, ObjectId)],
        values: &HashMap<CommitId, Rc<[Origin]>>,
    ) -> Result<Rc<[Origin]>, BlameError> {
        let content = self.blob(blob)?;
        let new = split_lines(&content);
        let mut found: Vec<Option<Origin>> = vec![None; new.len()];
        for (parent, file) in sources {
            let old_content = self.blob(*file)?;
            let old = split_lines(&old_content);
            let value = &values[parent];
            for edit in diff_byte_lines(&old, &new) {
                if let Edit::Equal { old, new } = edit {
                    if found[new].is_none() {
                        found[new] = value.get(old).copied();
                    }
                }
            }
        }
        let own = self.intern(commit);
        Ok(found
            .into_iter()
            .enumerate()
            .map(|(number, origin)| {
                origin.unwrap_or(Origin {
                    commit: own,
                    line: u32::try_from(number + 1).expect("a blamed file has fewer lines"),
                })
            })
            .collect())
    }

    /// The value of `commit` from the cache, if its entry decodes and fits the file `blob`. The
    /// entry must have one origin per line of the file, so the number of lines bounds the bytes
    /// that are read and what the decoder allocates; anything else is computed again.
    fn cached(
        &mut self,
        commit: CommitId,
        blob: ObjectId,
    ) -> Result<Option<Rc<[Origin]>>, BlameError> {
        let count = self.shape(blob)?.lines;
        let limit = HEAD_BYTES + self.path.len() as u64 + BYTES_PER_LINE * count as u64;
        let Some(bytes) = derived::read(
            &self.repository.metadata_dir(),
            BLAME,
            commit,
            Some(self.path.as_bytes()),
            limit,
        ) else {
            return Ok(None);
        };
        let Some(lines) = decode(self.path, count, &bytes) else {
            return Ok(None);
        };
        let mut value = Vec::with_capacity(lines.len());
        for (origin, line) in lines {
            value.push(Origin {
                commit: self.intern(origin),
                line,
            });
        }
        Ok(Some(value.into()))
    }

    fn intern(&mut self, commit: CommitId) -> u32 {
        if let Some(index) = self.index.get(&commit) {
            return *index;
        }
        let index = u32::try_from(self.commits.len()).expect("a walk names fewer commits");
        self.commits.push(commit);
        self.index.insert(commit, index);
        index
    }

    fn resolve(&self, value: &[Origin]) -> Vec<(CommitId, u32)> {
        value
            .iter()
            .map(|origin| (self.commits[origin.commit as usize], origin.line))
            .collect()
    }

    /// Reads a commit and the blob at the path in the tree that shows it. `child` is the commit
    /// that names it as a parent, for the error of an absent parent; a commit that was read
    /// before is not read again.
    fn node(&mut self, commit: CommitId, child: Option<CommitId>) -> Result<Rc<Node>, BlameError> {
        if let Some(node) = self.nodes.get(&commit) {
            return Ok(Rc::clone(node));
        }
        let read = read_commit(&self.objects, commit, child).map_err(BlameError::History)?;
        let view = conflicted::view(&self.objects, &read.tree_sum())
            .map_err(|source| view_error(commit, source))?;
        let node = Rc::new(Node {
            file: self.file_in(view.tree)?,
            parents: read.parents().to_vec(),
        });
        self.nodes.insert(commit, Rc::clone(&node));
        Ok(node)
    }

    /// The blob at the path in `root`, if the path names a file there.
    fn file_in(&self, root: TreeId) -> Result<Option<ObjectId>, BlameError> {
        let mut tree = root;
        let mut parts = self.path.split('/').peekable();
        while let Some(part) = parts.next() {
            let read =
                self.objects
                    .get_tree(&tree)
                    .map_err(read_error)?
                    .ok_or(BlameError::Missing {
                        id: tree.object_id(),
                    })?;
            let Some(entry) = read.entries().iter().find(|entry| entry.name() == part) else {
                return Ok(None);
            };
            match (entry.mode(), parts.peek()) {
                (EntryMode::Directory, Some(_)) => tree = TreeId::new(entry.id()),
                (EntryMode::File | EntryMode::Executable, None) => return Ok(Some(entry.id())),
                // A directory, a symbolic link, or a file on the way to a deeper path.
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    fn blob(&self, id: ObjectId) -> Result<Vec<u8>, BlameError> {
        Ok(self
            .objects
            .get_expecting(&id, Kind::Blob)
            .map_err(BlameError::Store)?
            .ok_or(BlameError::Missing { id })?
            .into_body())
    }

    fn is_text(&mut self, id: ObjectId) -> Result<bool, BlameError> {
        Ok(self.shape(id)?.text)
    }

    /// The shape of a blob, read once per walk.
    fn shape(&mut self, id: ObjectId) -> Result<Shape, BlameError> {
        if let Some(shape) = self.shapes.get(&id) {
            return Ok(*shape);
        }
        let content = self.blob(id)?;
        let shape = Shape {
            text: !is_binary(&content) && !is_too_large(&content),
            lines: split_lines(&content).len(),
        };
        self.shapes.insert(id, shape);
        Ok(shape)
    }

    /// The working-copy commits of all worktrees, which are not stored (ADR-017): each is
    /// replaced with the next snapshot. A bare repository has none. A file that cannot be read
    /// names none; its commit is then stored, which costs space and nothing else.
    fn working_copies(&self) -> HashSet<CommitId> {
        if self.repository.is_bare() {
            return HashSet::new();
        }
        let shared = self.repository.metadata_dir();
        let mut files = vec![shared.join("working-copy")];
        if let Ok(states) = std::fs::read_dir(shared.join(WORKTREES_DIR)) {
            files.extend(
                states
                    .flatten()
                    .map(|state| state.path().join("working-copy")),
            );
        }
        files
            .into_iter()
            .filter_map(|file| std::fs::read(file).ok())
            .filter_map(|bytes| parse_working_copy(&bytes).ok())
            .map(|(commit, _)| commit)
            .collect()
    }
}

/// The error of reading a tree on the way to the file.
fn read_error(error: ReadError) -> BlameError {
    match error {
        ReadError::Store(error) => BlameError::Store(*error),
        ReadError::Tree { id, source } => BlameError::Damaged {
            id: id.object_id(),
            reason: source.to_string(),
        },
        ReadError::Commit { id, source } => BlameError::Damaged {
            id: id.object_id(),
            reason: source.to_string(),
        },
        error @ ReadError::IdMismatch { requested, .. } => BlameError::Damaged {
            id: requested,
            reason: error.to_string(),
        },
    }
}

/// The error of building the tree that shows a commit with a conflict: an object that cannot be
/// read is reported as for a commit without one.
fn view_error(commit: CommitId, error: SnapshotError) -> BlameError {
    match error {
        SnapshotError::Store(error) => BlameError::Store(*error),
        SnapshotError::Missing { id, .. } => BlameError::Missing { id },
        SnapshotError::Tree { id, source } => BlameError::Damaged {
            id: id.object_id(),
            reason: source.to_string(),
        },
        other => BlameError::View {
            commit,
            source: Box::new(other),
        },
    }
}

/// Whether `path` is the path of a file in the form of the repository.
fn is_file_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && !path.contains(['\n', '\0'])
}

/// Splits a text into its lines, each with its line end, as the diff does.
fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes.split_inclusive(|byte| *byte == b'\n').collect()
}

/// Encodes the value of a blame for an entry of the cache.
///
/// ```text
/// stemma-blame 1
/// path <path>
/// lines <n>
/// origins <k>
/// <commit ID>                     k lines, in the order of their first line
/// <origin index> <line> <count>   one line per run
/// ```
///
/// A run is a maximal group of lines that follow each other in the file and come from following
/// lines of one origin. The order of the origins and the runs is fixed, so the same value gives
/// the same bytes.
fn encode(path: &str, lines: &[(CommitId, u32)]) -> Vec<u8> {
    let mut origins: Vec<CommitId> = Vec::new();
    let mut index: HashMap<CommitId, usize> = HashMap::new();
    let mut runs: Vec<(usize, u32, usize)> = Vec::new();
    for &(commit, line) in lines {
        let next = origins.len();
        let at = *index.entry(commit).or_insert(next);
        if at == next {
            origins.push(commit);
        }
        match runs.last_mut() {
            Some((last, first, count))
                if *last == at && u64::from(*first) + *count as u64 == u64::from(line) =>
            {
                *count += 1;
            }
            _ => runs.push((at, line, 1)),
        }
    }
    let mut out = format!(
        "{HEADER}\npath {path}\nlines {}\norigins {}\n",
        lines.len(),
        origins.len()
    );
    for origin in &origins {
        out.push_str(&format!("{origin}\n"));
    }
    for (at, first, count) in runs {
        out.push_str(&format!("{at} {first} {count}\n"));
    }
    out.into_bytes()
}

/// Decodes an entry that [`encode`] wrote for `path` and a file of `expected` lines. Returns
/// `None` for anything else: another path, another number of lines, a number out of range, or
/// bytes that are not in the form that `encode` gives for the value they hold. The number of
/// lines is checked before anything is allocated for them; the last check encodes the value
/// again and compares.
fn decode(path: &str, expected: usize, bytes: &[u8]) -> Option<Vec<(CommitId, u32)>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.split_terminator('\n');
    if lines.next()? != HEADER || lines.next()?.strip_prefix("path ")? != path {
        return None;
    }
    let count: usize = number(lines.next()?.strip_prefix("lines ")?)?;
    let origin_count: usize = number(lines.next()?.strip_prefix("origins ")?)?;
    if count != expected || origin_count > count {
        return None;
    }
    let mut origins = Vec::with_capacity(origin_count);
    for _ in 0..origin_count {
        let id: ObjectId = lines.next()?.parse().ok()?;
        origins.push(CommitId::new(id));
    }
    let mut value = Vec::with_capacity(count);
    for run in lines {
        let mut fields = run.split(' ');
        let at: usize = number(fields.next()?)?;
        let first: u32 = number(fields.next()?)?;
        let length: u32 = number(fields.next()?)?;
        if fields.next().is_some() || first == 0 || length == 0 {
            return None;
        }
        let origin = *origins.get(at)?;
        let end = first.checked_add(length - 1)?;
        if value.len() + length as usize > count {
            return None;
        }
        value.extend((first..=end).map(|line| (origin, line)));
    }
    (value.len() == count && encode(path, &value) == bytes).then_some(value)
}

/// Parses a decimal number without a sign and without a leading zero.
fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    let canonical = !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text.len() == 1 || !text.starts_with('0'));
    canonical.then(|| text.parse().ok()).flatten()
}

/// Why [`Repository::blame`] or [`Repository::blame_before`] failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum BlameError {
    /// The path is not the path of a file in the form of the repository.
    InvalidPath {
        /// The path as given.
        path: String,
    },
    /// The store lacks the commit that was asked for.
    UnknownCommit {
        /// The commit.
        commit: CommitId,
    },
    /// The commit holds no file at the path: nothing, a directory, or a symbolic link.
    NoSuchFile {
        /// The commit.
        commit: CommitId,
        /// The path.
        path: String,
    },
    /// The file at the path is binary and has no lines.
    Binary {
        /// The commit.
        commit: CommitId,
        /// The path.
        path: String,
    },
    /// The file at the path is larger than [`crate::diff::DIFF_SIZE_LIMIT`].
    TooLarge {
        /// The commit.
        commit: CommitId,
        /// The path.
        path: String,
    },
    /// A commit of the history cannot be read, or a parent is absent.
    History(HistoryError),
    /// The store cannot return a tree or a blob: the storage failed, or the object is damaged or
    /// of another kind.
    Store(StoreError),
    /// A tree or a blob that the history names is absent.
    Missing {
        /// The object.
        id: ObjectId,
    },
    /// A tree is intact in the store, but its body is not in canonical form.
    Damaged {
        /// The object.
        id: ObjectId,
        /// What is wrong with it.
        reason: String,
    },
    /// The tree that shows a commit with a conflict cannot be built, for a reason other than an
    /// object that cannot be read.
    View {
        /// The commit.
        commit: CommitId,
        /// Why.
        source: Box<SnapshotError>,
    },
}

impl BlameError {
    /// The error of the store behind this one, if the store failed: for a commit of the history
    /// as for a tree or a blob.
    #[must_use]
    pub fn store_error(&self) -> Option<&StoreError> {
        match self {
            Self::History(source) => source.store_error(),
            Self::Store(source) => Some(source),
            _ => None,
        }
    }
}

impl fmt::Display for BlameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { path } => {
                write!(f, "{path:?} is not the path of a file in the repository")
            }
            Self::UnknownCommit { commit } => {
                write!(f, "commit {commit} is not in the object store")
            }
            Self::NoSuchFile { commit, path } => {
                write!(f, "commit {commit} has no file {path}")
            }
            Self::Binary { commit, path } => {
                write!(
                    f,
                    "file {path} of commit {commit} is binary and has no lines"
                )
            }
            Self::TooLarge { commit, path } => write!(
                f,
                "file {path} of commit {commit} is larger than {} bytes",
                crate::diff::DIFF_SIZE_LIMIT
            ),
            Self::History(source) => write!(f, "{source}"),
            Self::Store(source) => write!(f, "{source}"),
            Self::Missing { id } => write!(f, "object {id} is not in the object store"),
            Self::Damaged { id, reason } => write!(f, "object {id} is damaged: {reason}"),
            Self::View { commit, source } => {
                write!(f, "cannot show the conflict of commit {commit}: {source}")
            }
        }
    }
}

impl Error for BlameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // The messages of the wrapped errors are part of the message here, so the source is
        // their cause (see the crate documentation).
        match self {
            Self::History(source) => source.source(),
            Self::Store(source) => source.source(),
            Self::View { source, .. } => source.source(),
            Self::InvalidPath { .. }
            | Self::UnknownCommit { .. }
            | Self::NoSuchFile { .. }
            | Self::Binary { .. }
            | Self::TooLarge { .. }
            | Self::Missing { .. }
            | Self::Damaged { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests;
