//! The removal of unreachable objects on a bare repository (ADR-007, STEMMA-292):
//! [`Repository::remove_unreachable_objects`]. The rules stand in the documentation of that
//! method, which is the public one.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use super::accept::RecordDestination;
use super::derived;
use super::Repository;
use crate::object::{CommitId, EntryMode, Kind, ObjectId, TreeId};
use crate::protocol::record::{read_record, RecordParseError};
use crate::refs::RefError;
use crate::store::{ObjectStore, ReadError, StoreError};

/// What [`Repository::remove_unreachable_objects`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedObjects {
    removed: Vec<ObjectId>,
    young: usize,
    reachable: usize,
}

impl RemovedObjects {
    /// The objects that were removed, in the order of the removal.
    pub fn removed(&self) -> &[ObjectId] {
        &self.removed
    }

    /// The number of unreachable objects that were kept for the grace period: their file is
    /// younger than it, or a commit or a tree with such a file reaches them.
    pub fn young(&self) -> usize {
        self.young
    }

    /// The number of objects that the roots reach: commits, trees, and the blobs that the trees
    /// name, whether the store has these blobs or not.
    pub fn reachable(&self) -> usize {
        self.reachable
    }
}

impl Repository {
    /// Removes the objects that no reference reaches and whose file is older than `grace`: the
    /// cleanup of a bare repository on a hub (ADR-007). A hub starts it rarely, for example once a
    /// day.
    ///
    /// The roots are the current branches and tags alone. The record of ref updates is no root,
    /// so a history that a reference left by a rewrite or a deletion goes (ADR-025). The one
    /// exception is the last entry of the record: an update whose entry was written and whose
    /// references did not move yet is completed by the next accepting call (ADR-025), so while
    /// one of its references is not at its new commit, or a name in the way leaves its state
    /// unknown, its new commits and its register count as roots. Once its moves are made they do
    /// not: the register of the entry of a purge is the old tip of `main`, whose history the purge
    /// removes (STEMMA-310). `record` is the record of this repository, the one that the hub
    /// passes to [`accept_ref_update`](Self::accept_ref_update).
    ///
    /// The walk reads every commit and every tree that the roots reach, with the strict readers
    /// (ADR-005), and no blob: a blob that a tree names is kept by its ID. An object that the walk
    /// does not reach is unnamed, whatever stored it: a refused upload, an upload whose ref update
    /// has not come yet, or a computation of the hub such as a merge of the gate (ADR-025). It is
    /// removed when its file is at least `grace` old by its time of modification, and kept
    /// otherwise; a file with a time after the clock of the system is young. What a young object
    /// reaches is kept with it, so that no commit in the store loses its history: an upload does
    /// not write an object that the store has, so its new commit may stand on an old unnamed
    /// parent. Below a young object each object is taken by the kind in its header, because an
    /// upload is not checked before its ref update, and a path ends at an object that is missing,
    /// since an upload may stop half way. The grace period spans the time between an upload
    /// ([`receive_objects`](Self::receive_objects)), which takes no lock, and its ref update. One that is too short costs a repeated upload and no data:
    /// the ref update reports the objects as missing, and the client uploads them again.
    ///
    /// The call holds the lock of the references from before it reads them to its end, so no ref
    /// update and no other writer of the repository names an object in between. It takes the lock
    /// itself and never waits for it. It asks no authorizer: it is an operation of the hub and not
    /// of an actor, like [`receive_objects`](Self::receive_objects).
    ///
    /// It refuses a repository with a working copy: there the operation log, the working copies,
    /// and the remote references are roots as well, and a garbage collection of it comes with the
    /// retention of snapshot entries (ADR-011).
    ///
    /// # Errors
    ///
    /// [`UnreachableError::NotBare`] for a repository with a working copy,
    /// [`UnreachableError::Refs`] if the lock is held ([`RefError::Locked`]) or the references
    /// cannot be read, [`UnreachableError::RecordIo`] and [`UnreachableError::Record`] if the
    /// record cannot be read or is damaged, [`UnreachableError::Missing`] and
    /// [`UnreachableError::Read`] if a commit or a tree that the roots reach is not in the store or
    /// cannot be read, or if one below a young object is damaged, and [`UnreachableError::Store`]
    /// if the objects cannot be listed, inspected, or removed. Every error but the last comes before the first removal. After an error of the
    /// last kind the objects that were removed stay removed: none of them was reachable.
    pub fn remove_unreachable_objects(
        &self,
        record: &mut dyn RecordDestination,
        grace: Duration,
    ) -> Result<RemovedObjects, UnreachableError> {
        self.remove_unreachable_objects_at(record, grace, SystemTime::now())
    }

    /// [`remove_unreachable_objects`](Self::remove_unreachable_objects) with the time of the
    /// clock as a parameter. The tests pass a later time in place of waiting for the grace period.
    pub(crate) fn remove_unreachable_objects_at(
        &self,
        record: &mut dyn RecordDestination,
        grace: Duration,
        now: SystemTime,
    ) -> Result<RemovedObjects, UnreachableError> {
        if !self.is_bare() {
            return Err(UnreachableError::NotBare {
                path: self.path().to_path_buf(),
            });
        }
        let _lock = self.refs_store().lock_held().map_err(refs)?;

        let view = self.refs();
        let mut roots: Vec<CommitId> = view
            .branches()
            .map_err(refs)?
            .into_iter()
            .chain(view.tags().map_err(refs)?)
            .map(|(_, commit)| commit)
            .collect();
        let bytes = record.read().map_err(UnreachableError::RecordIo)?;
        let entries =
            read_record(&bytes).map_err(|error| UnreachableError::Record(Box::new(error)))?;
        // Only an entry whose moves are not all made needs its commits and its register for the
        // completion. A complete entry keeps nothing beyond the references: the register of a
        // purge is the old tip, whose history the purge removes (STEMMA-310).
        if let Some(last) = entries.last() {
            let mut stopped = false;
            for moved in last.update().payload().moves() {
                let name = moved.name();
                let found = match self.refs_store().recorded(name.kind(), name.name()) {
                    Ok(found) => found,
                    // Something holds the name in the way: the state of the move is not known,
                    // so its roots are kept; the next accepting call reports it.
                    Err(RefError::Conflict { .. }) => {
                        stopped = true;
                        continue;
                    }
                    Err(error) => return Err(refs(error)),
                };
                stopped |= found != moved.new_commit();
            }
            if stopped {
                roots.extend(
                    last.update()
                        .payload()
                        .moves()
                        .iter()
                        .filter_map(|moved| moved.new_commit()),
                );
                roots.push(last.register());
            }
        }

        let mut kept = HashSet::new();
        self.walk(&mut kept, roots)?;
        let reachable = kept.len();
        let mut removed = Vec::new();
        let objects = self.objects();
        let failed = |removed: &Vec<ObjectId>| {
            let removed = removed.len();
            move |error| UnreachableError::Store {
                source: Box::new(error),
                removed,
            }
        };

        // The age of every unreachable object comes first, and nothing is removed before it.
        let mut old = Vec::new();
        let mut young = 0;
        let mut young_ids = Vec::new();
        for id in objects.ids().map_err(failed(&removed))? {
            if kept.contains(&id) {
                continue;
            }
            let path = objects.object_path(&id);
            let modified = match fs::symlink_metadata(&path).and_then(|data| data.modified()) {
                Ok(modified) => modified,
                // Gone since the listing: the lock keeps the purge and a second removal out, so
                // only something outside this crate took it, and gone is what the removal wants.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(failed(&removed)(StoreError::Io {
                        operation: "read the time of the object file",
                        path,
                        source: error,
                    }));
                }
            };
            // A time after the clock is young: the age is not known.
            if now.duration_since(modified).is_ok_and(|age| age >= grace) {
                old.push(id);
                continue;
            }
            young += 1;
            young_ids.push(id);
        }
        // What a young commit or tree reaches stays with it, however old its file: an upload
        // does not write an object that the store has, so a young commit may stand on an old
        // parent. Removing the parent would leave a commit without its history, which the record
        // may name, and the walk of the gate over the record would fail on it.
        self.keep_below_young(&mut kept, young_ids)?;

        for id in old {
            if kept.contains(&id) {
                young += 1;
                continue;
            }
            match objects.remove(&id) {
                Ok(true) => removed.push(id),
                Ok(false) => {}
                Err(error) => {
                    // What was removed loses its entries in the cache all the same.
                    derived::remove_objects(&self.metadata_dir(), &removed);
                    return Err(failed(&removed)(error));
                }
            }
        }
        // An entry of the cache outlives no commit that it is for (ADR-017).
        derived::remove_objects(&self.metadata_dir(), &removed);
        Ok(RemovedObjects {
            removed,
            young,
            reachable,
        })
    }

    /// Adds to `seen` the commits, the trees, and the IDs of the blobs that `roots` reach, through
    /// the parents and the trees of the commits and the entries of the trees. Blobs are not read. The walk stops at an object in `seen`.
    ///
    /// A commit or a tree that is missing or does not read as one is an error: the roots are
    /// references and the record, whose history the connectivity check accepted (ADR-023), so a
    /// blob that a tree names is a blob.
    fn walk(
        &self,
        seen: &mut HashSet<ObjectId>,
        roots: Vec<CommitId>,
    ) -> Result<(), UnreachableError> {
        let objects = self.objects();
        let mut commits: Vec<(CommitId, Option<ObjectId>)> =
            roots.into_iter().map(|root| (root, None)).collect();
        let mut trees: Vec<(TreeId, Option<ObjectId>)> = Vec::new();
        loop {
            // The trees go before the next commit, so that the stack of trees stays small.
            if let Some((tree_id, needed_by)) = trees.pop() {
                if !seen.insert(tree_id.object_id()) {
                    continue;
                }
                let tree = objects.get_tree(&tree_id).map_err(read(needed_by))?.ok_or(
                    UnreachableError::Missing {
                        id: tree_id.object_id(),
                        kind: Kind::Tree,
                        needed_by,
                    },
                )?;
                for entry in tree.entries() {
                    match entry.mode() {
                        EntryMode::Directory => {
                            trees.push((TreeId::new(entry.id()), Some(tree_id.object_id())));
                        }
                        EntryMode::File | EntryMode::Executable | EntryMode::Symlink => {
                            seen.insert(entry.id());
                        }
                    }
                }
            } else if let Some((id, needed_by)) = commits.pop() {
                if !seen.insert(id.object_id()) {
                    continue;
                }
                let commit = objects
                    .get_any_commit(&id)
                    .map_err(read(needed_by))?
                    .ok_or(UnreachableError::Missing {
                        id: id.object_id(),
                        kind: Kind::Commit,
                        needed_by,
                    })?;
                let by = Some(id.object_id());
                commits.extend(commit.parents().iter().map(|parent| (*parent, by)));
                trees.extend(commit.tree_sum().terms().iter().map(|tree| (*tree, by)));
            } else {
                return Ok(());
            }
        }
    }

    /// Adds to `kept` every object that `young` reach, the young unnamed objects themselves
    /// included. Each object is taken by the kind in its header, not by the kind that named it:
    /// an upload is not checked before its ref update, so a tree of it may name a commit as a
    /// file, and that commit is kept with its history all the same. A path ends at an object
    /// that is missing, since an upload may stop half way, and at a commit or a tree that the
    /// strict reader refuses, since no ref update can name it (ADR-023) and nothing reads it.
    /// An error of the store stops the removal.
    fn keep_below_young(
        &self,
        kept: &mut HashSet<ObjectId>,
        young: Vec<ObjectId>,
    ) -> Result<(), UnreachableError> {
        let objects = self.objects();
        let mut stack: Vec<(ObjectId, Option<ObjectId>)> =
            young.into_iter().map(|id| (id, None)).collect();
        while let Some((id, needed_by)) = stack.pop() {
            if !kept.insert(id) {
                continue;
            }
            let kind = objects
                .kind_of(&id)
                .map_err(|error| UnreachableError::Store {
                    source: Box::new(error),
                    removed: 0,
                })?;
            let by = Some(id);
            match kind {
                None | Some(Kind::Blob) => {}
                Some(Kind::Commit | Kind::Commit2) => {
                    match objects.get_any_commit(&CommitId::new(id)) {
                        Ok(Some(commit)) => {
                            stack.extend(commit.parents().iter().map(|p| (p.object_id(), by)));
                            stack.extend(
                                commit
                                    .tree_sum()
                                    .terms()
                                    .iter()
                                    .map(|t| (t.object_id(), by)),
                            );
                        }
                        Ok(None) | Err(ReadError::Commit { .. }) => {}
                        Err(error) => return Err(read(needed_by)(error)),
                    }
                }
                Some(Kind::Tree) => match objects.get_tree(&TreeId::new(id)) {
                    Ok(Some(tree)) => {
                        stack.extend(tree.entries().iter().map(|entry| (entry.id(), by)));
                    }
                    Ok(None) | Err(ReadError::Tree { .. }) => {}
                    Err(error) => return Err(read(needed_by)(error)),
                },
            }
        }
        Ok(())
    }
}

/// Why [`Repository::remove_unreachable_objects`] failed. The errors inside are boxed, because
/// the unboxed ones are too large for clippy's `result_large_err` lint.
#[derive(Debug)]
#[non_exhaustive]
pub enum UnreachableError {
    /// The repository has a working copy (see the method).
    NotBare {
        /// The repository.
        path: PathBuf,
    },
    /// The lock of the references is held, or the references cannot be read.
    Refs(Box<RefError>),
    /// The record of ref updates cannot be read.
    RecordIo(io::Error),
    /// The record of ref updates is damaged.
    Record(Box<RecordParseError>),
    /// A commit or a tree that the roots reach is not in the store. The repository is damaged,
    /// and nothing was removed.
    Missing {
        /// The object that is absent.
        id: ObjectId,
        /// The kind that the object must have. [`Kind::Commit`] stands for a commit of either
        /// kind.
        kind: Kind,
        /// The commit or the tree that names it, or `None` for a root.
        needed_by: Option<ObjectId>,
    },
    /// A commit or a tree that the roots reach cannot be read: the storage failed, its file is
    /// damaged, it has another kind, or the strict reader refuses its body. Or one that a young
    /// unnamed object reaches, or that young object itself, cannot be read for the storage or its
    /// damaged file. Nothing was removed.
    Read {
        /// The commit or the tree that names it, or `None` for a root or a young object.
        needed_by: Option<ObjectId>,
        /// The error of the read, which names the object.
        source: Box<ReadError>,
    },
    /// The objects cannot be listed, the time of a file cannot be read, or a file cannot be
    /// removed.
    Store {
        /// The error of the store.
        source: Box<StoreError>,
        /// The number of objects that were removed before the error. They stay removed: none of
        /// them was reachable.
        removed: usize,
    },
}

impl UnreachableError {
    /// The error of the storage at the root of this error, if there is one.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::RecordIo(source) => Some(source),
            Self::Refs(source) => source.io_error(),
            Self::Read { source, .. } => source.store_error().and_then(StoreError::io_error),
            Self::Store { source, .. } => source.io_error(),
            Self::NotBare { .. } | Self::Record(_) | Self::Missing { .. } => None,
        }
    }
}

impl fmt::Display for UnreachableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotBare { path } => write!(
                f,
                "{} has a working copy; unreachable objects are removed from a bare repository \
                 only",
                path.display()
            ),
            Self::Refs(error) => write!(f, "{error}"),
            Self::RecordIo(error) => write!(f, "cannot read the record of ref updates: {error}"),
            Self::Record(error) => write!(f, "the record of ref updates is damaged: {error}"),
            Self::Missing {
                id,
                kind,
                needed_by,
            } => {
                // The walk looks for commits and trees only.
                let kind = if *kind == Kind::Tree {
                    "tree"
                } else {
                    "commit"
                };
                match needed_by {
                    Some(by) => write!(f, "the {kind} {id} that {by} names is missing")?,
                    None => write!(f, "the commit {id} of a root is missing")?,
                }
                write!(f, "; nothing was removed")
            }
            Self::Read { needed_by, source } => {
                write!(f, "{source}")?;
                if let Some(by) = needed_by {
                    write!(f, " ({by} names the object)")?;
                }
                write!(f, "; nothing was removed")
            }
            Self::Store { source, removed } => {
                let (objects, were) = if *removed == 1 {
                    ("object", "was")
                } else {
                    ("objects", "were")
                };
                write!(
                    f,
                    "{source}; {removed} unreachable {objects} {were} removed before"
                )
            }
        }
    }
}

impl Error for UnreachableError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            // The message holds the cause itself, so the chain starts below it.
            Self::RecordIo(source) => source.source(),
            Self::Refs(source) => source.source(),
            Self::Read { source, .. } => source.source(),
            Self::Store { source, .. } => source.source(),
            Self::Record(source) => source.source(),
            Self::NotBare { .. } | Self::Missing { .. } => None,
        }
    }
}

fn refs(error: RefError) -> UnreachableError {
    UnreachableError::Refs(Box::new(error))
}

fn read(needed_by: Option<ObjectId>) -> impl FnOnce(ReadError) -> UnreachableError {
    move |error| UnreachableError::Read {
        needed_by,
        source: Box::new(error),
    }
}
