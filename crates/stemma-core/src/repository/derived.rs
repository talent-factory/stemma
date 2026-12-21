//! The cache of derived data in `.stemma/derived/` (ADR-017).
//!
//! A value of derived data is a function of a commit and its ancestors, and of a sub-key for a
//! kind that needs one, such as the path of a blame. It lives outside the object model: no
//! object, no reference, and no entry of the log names it, and a repository without the
//! directory is complete. An entry is the file
//! `derived/<kind>-v<n>/<algorithm>/<first 2 hex digits>/<remaining hex digits>` for the ID of
//! the commit, the path form of ADR-007. A kind with a sub-key makes that path a directory and
//! names the entry inside it by the 64 hex digits of the BLAKE3 hash of the sub-key (ADR-032).
//!
//! Commits do not change, so an entry needs no invalidation. A reader distrusts an entry: one
//! that is not a regular file, is larger than the limit that the query gives, or that the
//! decoder of the kind rejects, is computed again. A writer stores best effort under the lock of
//! the references, a batch at a time ([`Repository::store_derived`]); a purge removes the
//! directory ([`remove_all`]), and the removal of unreachable objects removes the entries of the
//! commits it removed ([`remove_objects`]).

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::{raise_format, Repository, FORMAT_VERSION};
use crate::fault;
use crate::object::{CommitId, ObjectId};
use crate::refs::{parse_working_copy, WORKTREES_DIR};
use crate::store::{create_temp, unique_temp_name, ObjectStore};

/// The name of the directory of the cache in the metadata directory (ADR-009, ADR-017).
pub(super) const DERIVED_DIR: &str = "derived";

/// A kind of derived data: its name, the version of its algorithm and its encoding, and whether
/// it has a sub-key (ADR-032). The version rises when any of them changes; entries of another
/// version are never read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DerivedKind {
    name: &'static str,
    version: u32,
    keyed: bool,
}

impl DerivedKind {
    /// A kind whose entry for a commit is one file.
    pub(super) const fn plain(name: &'static str, version: u32) -> Self {
        Self {
            name,
            version,
            keyed: false,
        }
    }

    /// A kind with a sub-key: its entry for a commit is a directory with one file per sub-key.
    pub(super) const fn keyed(name: &'static str, version: u32) -> Self {
        Self {
            name,
            version,
            keyed: true,
        }
    }

    /// The directory of the kind below `derived/`: `<name>-v<version>`.
    fn directory(self) -> String {
        format!("{}-v{}", self.name, self.version)
    }
}

/// The path of the entry of `kind` for `commit` and `sub`, in the metadata directory `dir`.
/// `sub` is given exactly for a kind with a sub-key, so that one path is never both a file and a
/// directory.
pub(super) fn entry_path(
    dir: &Path,
    kind: DerivedKind,
    commit: CommitId,
    sub: Option<&[u8]>,
) -> PathBuf {
    debug_assert_eq!(
        kind.keyed,
        sub.is_some(),
        "the sub-key of kind {}",
        kind.name
    );
    let path = commit_path(&dir.join(DERIVED_DIR).join(kind.directory()), commit);
    match sub {
        Some(sub) => path.join(blake3::hash(sub).to_hex().as_str()),
        None => path,
    }
}

/// The path form of ADR-007 for `commit` below `base`.
fn commit_path(base: &Path, commit: CommitId) -> PathBuf {
    id_path(base, &commit.object_id())
}

/// The path form of ADR-007 for `id` below `base`.
fn id_path(base: &Path, id: &ObjectId) -> PathBuf {
    let hex = id.hex();
    base.join(id.algorithm()).join(&hex[..2]).join(&hex[2..])
}

/// Reads the entry of `kind` for `commit` and `sub`, at most `limit` bytes. Returns `None` for an
/// entry that is absent, that is not a regular file, that is larger than `limit`, or that cannot
/// be read: every such entry is computed again, so no error is returned.
pub(super) fn read(
    dir: &Path,
    kind: DerivedKind,
    commit: CommitId,
    sub: Option<&[u8]>,
    limit: u64,
) -> Option<Vec<u8>> {
    let path = entry_path(dir, kind, commit, sub);
    // A link found at the path is not read: the cache holds only what a writer of this module put
    // there. A link that replaces the file between the check and the open is read, and its bytes
    // go to the decoder of the kind, which refuses what it did not write; the directory is local.
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    fault::open(&path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// One entry that a query computed and wants to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NewEntry {
    pub(super) kind: DerivedKind,
    pub(super) commit: CommitId,
    pub(super) sub: Option<Vec<u8>>,
    pub(super) bytes: Vec<u8>,
}

/// How many entries one hold of the lock writes at most. A writer of the references does not
/// wait for the lock, so a query that stores many entries lets it go between batches.
const BATCH: usize = 32;

impl Repository {
    /// Stores `entries` in the cache, best effort (ADR-017), and returns how many were stored.
    ///
    /// The lock of the references is taken for the writes only, for [`BATCH`] entries at a time,
    /// so that a writer of the references finds it free between them. If it is held, also by a
    /// purge that stopped, the rest is not stored. Under the lock, an entry is stored only if the
    /// object of its commit still exists, so that a query that began before a purge does not put
    /// back a value for a commit the purge deleted. Before the first entry the repository moves
    /// to [`FORMAT_VERSION`], the first version that knows `derived/`, so that an older program
    /// refuses the repository instead of a purge that leaves the cache behind.
    ///
    /// Each entry is written to `tmp/` and renamed into place. It is not flushed: after a crash
    /// an entry may be empty or cut short, which its decoder refuses, and the next query computes
    /// it again. An entry that cannot be written is skipped; a failure of the lock, of the store,
    /// or of the format ends the writes. What was stored stays.
    pub(super) fn store_derived(&self, entries: &[NewEntry]) -> usize {
        let dir = self.metadata_dir();
        let mut raised = false;
        let mut stored = 0;
        for (index, batch) in entries.chunks(BATCH).enumerate() {
            if index > 0 {
                between_batches(self);
            }
            let Ok(_lock) = self.refs_store().lock_held() else {
                return stored;
            };
            for entry in batch {
                match self.objects().contains(&entry.commit.object_id()) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => return stored,
                }
                if !raised {
                    if raise_format(&dir, FORMAT_VERSION).is_err() {
                        return stored;
                    }
                    raised = true;
                }
                let path = entry_path(&dir, entry.kind, entry.commit, entry.sub.as_deref());
                if write_entry(&dir, &path, &entry.bytes).is_ok() {
                    stored += 1;
                }
            }
        }
        stored
    }
}

/// The working-copy commits of all worktrees of `repository`, whose values a query does not store
/// (ADR-017): each is replaced with the next snapshot. A bare repository has none. A file that
/// cannot be read names none; its commit is then stored, which costs space and nothing else.
pub(super) fn working_copies(repository: &Repository) -> HashSet<CommitId> {
    if repository.is_bare() {
        return HashSet::new();
    }
    let shared = repository.metadata_dir();
    let mut files = vec![shared.join("working-copy")];
    if let Ok(states) = fs::read_dir(shared.join(WORKTREES_DIR)) {
        files.extend(
            states
                .flatten()
                .map(|state| state.path().join("working-copy")),
        );
    }
    files
        .into_iter()
        .filter_map(|file| fs::read(file).ok())
        .filter_map(|bytes| parse_working_copy(&bytes).ok())
        .map(|(commit, _)| commit)
        .collect()
}

#[cfg(not(test))]
fn between_batches(_: &Repository) {}

/// What a test does between two batches of [`Repository::store_derived`], with the lock free.
#[cfg(test)]
type BatchHook = Option<Box<dyn FnMut(&Repository)>>;

#[cfg(test)]
thread_local! {
    static BETWEEN_BATCHES: std::cell::RefCell<BatchHook> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn between_batches(repository: &Repository) {
    BETWEEN_BATCHES.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(repository);
        }
    });
}

/// Writes `bytes` to a new file in `tmp/` and renames it to `path`, without a flush. The
/// directories on the way are made as needed. A temporary file that is left by a failure is
/// removed.
fn write_entry(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp_dir = dir.join("tmp");
    make_dirs(&temp_dir)?;
    make_dirs(path.parent().expect("an entry lies below `derived/`"))?;
    let (mut file, mut temp) = create_temp(&temp_dir, &mut unique_temp_name)
        .map_err(|error| io::Error::other(error.to_string()))?;
    file.write_all(bytes)?;
    drop(file);
    fault::rename(&temp.path, path)?;
    temp.disarm();
    Ok(())
}

/// Makes `path` and the directories above it that are missing. A directory of the cache needs no
/// flush, as its entries need none.
fn make_dirs(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_dirs(parent)?;
    }
    match fault::create_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Removes the cache of the metadata directory `dir` completely: step 8 of a purge (ADR-014,
/// ADR-017). A cache that is not there is no failure.
///
/// # Errors
///
/// Returns the error of the file system if the directory cannot be removed. Part of it may be
/// gone; a repeat removes the rest.
pub(super) fn remove_all(dir: &Path) -> io::Result<()> {
    match fault::remove_dir_all(&dir.join(DERIVED_DIR)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Removes the entries of every kind for the objects `ids` from the cache of the metadata
/// directory `dir`, best effort: the removal of unreachable objects calls it for the objects it
/// removed, so that no entry outlives its commit. Only a commit has entries; the ID of another
/// object finds none. An entry that stays costs space and nothing else, as no query asks for a
/// commit that is gone.
pub(super) fn remove_objects(dir: &Path, ids: &[ObjectId]) {
    if ids.is_empty() {
        return;
    }
    let Ok(kinds) = fault::read_dir(&dir.join(DERIVED_DIR)) else {
        return;
    };
    for kind in kinds.flatten() {
        if !kind.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        for id in ids {
            let path = id_path(&kind.path(), id);
            // Best effort: what stays is never asked for.
            let _ = match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => fault::remove_dir_all(&path),
                Ok(_) => fault::remove_file(&path),
                Err(_) => continue,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::sample_change;
    use crate::object::{Commit, Tree};
    use crate::testutil::TempDir;
    use crate::{Actor, AllowAll};

    const KIND: DerivedKind = DerivedKind::plain("test", 1);
    const KEYED: DerivedKind = DerivedKind::keyed("keyed", 1);

    fn bare(dir: &TempDir) -> Repository {
        let actor = Actor::human("daniel").unwrap();
        Repository::init_bare(dir.path().join("hub"), &actor, &AllowAll).unwrap()
    }

    fn commit(repository: &Repository, message: &str) -> CommitId {
        let store = repository.objects();
        let tree = store.put_tree(&Tree::try_new(vec![]).unwrap()).unwrap();
        let commit = Commit::try_new(
            tree,
            vec![],
            sample_change(),
            Actor::human("daniel").unwrap(),
            0,
            message,
        )
        .unwrap();
        store.put_commit(&commit).unwrap()
    }

    fn entry(commit: CommitId, sub: Option<&[u8]>, bytes: &[u8]) -> NewEntry {
        NewEntry {
            kind: if sub.is_some() { KEYED } else { KIND },
            commit,
            sub: sub.map(<[u8]>::to_vec),
            bytes: bytes.to_vec(),
        }
    }

    fn set_format(repository: &Repository, version: u32) {
        fs::write(
            repository.metadata_dir().join("format"),
            format!("stemma-repository {version}\n"),
        )
        .unwrap();
    }

    fn format(repository: &Repository) -> String {
        fs::read_to_string(repository.metadata_dir().join("format")).unwrap()
    }

    #[test]
    fn an_entry_lies_at_the_path_form_of_its_commit_and_its_sub_key() {
        let dir = Path::new("meta");
        let commit = CommitId::new(ObjectId::from_digest(blake3::hash(b"c")));
        let hex = commit.object_id().hex();
        let plain = entry_path(dir, KIND, commit, None);
        assert_eq!(
            plain,
            dir.join("derived")
                .join("test-v1")
                .join("b3")
                .join(&hex[..2])
                .join(&hex[2..])
        );
        let sub = entry_path(dir, KEYED, commit, Some(b"src/lib.rs"));
        assert_eq!(
            sub,
            dir.join("derived")
                .join("keyed-v1")
                .join("b3")
                .join(&hex[..2])
                .join(&hex[2..])
                .join(blake3::hash(b"src/lib.rs").to_hex().as_str())
        );
    }

    #[test]
    fn a_stored_entry_is_read_back_and_raises_the_format() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        set_format(&repository, 15);
        let first = commit(&repository, "first");
        let stored = repository.store_derived(&[entry(first, Some(b"a"), b"value")]);
        assert_eq!(stored, 1);
        assert_eq!(
            format(&repository),
            format!("stemma-repository {FORMAT_VERSION}\n")
        );
        let dir_path = repository.metadata_dir();
        assert_eq!(
            read(&dir_path, KEYED, first, Some(b"a"), 64).as_deref(),
            Some(&b"value"[..])
        );
        assert_eq!(read(&dir_path, KEYED, first, Some(b"b"), 64), None);
        assert_eq!(
            read(&dir_path, KEYED, first, Some(b"a"), 4),
            None,
            "over the limit"
        );
        // Another version of the kind is never read.
        let next = DerivedKind::keyed("keyed", 2);
        assert_eq!(read(&dir_path, next, first, Some(b"a"), 64), None);
        // Nothing is left in `tmp/`.
        let left: Vec<_> = fs::read_dir(dir_path.join("tmp")).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn nothing_is_stored_for_a_commit_that_is_gone_and_the_format_stays() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        set_format(&repository, 15);
        let gone = CommitId::new(ObjectId::from_digest(blake3::hash(b"gone")));
        assert_eq!(repository.store_derived(&[entry(gone, None, b"x")]), 0);
        assert_eq!(format(&repository), "stemma-repository 15\n");
        assert!(!repository.metadata_dir().join(DERIVED_DIR).exists());
    }

    #[test]
    fn a_commit_that_is_gone_is_skipped_and_the_others_are_stored() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let present = commit(&repository, "present");
        let gone = CommitId::new(ObjectId::from_digest(blake3::hash(b"gone")));
        let stored =
            repository.store_derived(&[entry(gone, None, b"x"), entry(present, None, b"y")]);
        assert_eq!(stored, 1);
        let meta = repository.metadata_dir();
        assert_eq!(read(&meta, KIND, gone, None, 64), None);
        assert_eq!(
            read(&meta, KIND, present, None, 64).as_deref(),
            Some(&b"y"[..])
        );
    }

    #[test]
    fn an_entry_that_cannot_be_written_is_skipped_and_the_rest_is_stored() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let meta = repository.metadata_dir();
        let commits: Vec<CommitId> = (0..BATCH + 3)
            .map(|number| commit(&repository, &format!("commit {number}")))
            .collect();
        // A directory in the place of the first entry: its rename fails.
        fs::create_dir_all(entry_path(&meta, KIND, commits[0], None).join("x")).unwrap();
        let entries: Vec<NewEntry> = commits
            .iter()
            .map(|commit| entry(*commit, None, b"v"))
            .collect();
        assert_eq!(repository.store_derived(&entries), BATCH + 2);
        assert_eq!(read(&meta, KIND, commits[0], None, 64), None);
        for commit in &commits[1..] {
            assert_eq!(
                read(&meta, KIND, *commit, None, 64).as_deref(),
                Some(&b"v"[..])
            );
        }
        assert!(
            !repository.refs().is_locked().unwrap(),
            "the lock is free again"
        );
    }

    #[test]
    fn nothing_is_stored_while_the_lock_is_held() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let first = commit(&repository, "first");
        let lock = repository.refs_store().lock_held().unwrap();
        assert_eq!(repository.store_derived(&[entry(first, None, b"x")]), 0);
        drop(lock);
        assert_eq!(repository.store_derived(&[entry(first, None, b"x")]), 1);
    }

    #[test]
    fn the_lock_is_free_between_batches_and_a_writer_there_ends_the_writes() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let commits: Vec<CommitId> = (0..BATCH + 1)
            .map(|number| commit(&repository, &format!("commit {number}")))
            .collect();
        let entries: Vec<NewEntry> = commits
            .iter()
            .map(|commit| entry(*commit, None, b"v"))
            .collect();
        // Another writer takes the lock between the first and the second batch.
        let held = std::rc::Rc::new(std::cell::RefCell::new(None));
        let taken = std::rc::Rc::clone(&held);
        BETWEEN_BATCHES.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |repository: &Repository| {
                assert!(
                    !repository.refs().is_locked().unwrap(),
                    "free between batches"
                );
                *taken.borrow_mut() = Some(repository.refs_store().lock_held().unwrap());
            }));
        });
        let stored = repository.store_derived(&entries);
        BETWEEN_BATCHES.with(|hook| hook.borrow_mut().take());
        assert!(held.borrow().is_some(), "the hook ran");
        assert_eq!(stored, BATCH);
        let meta = repository.metadata_dir();
        assert!(read(&meta, KIND, commits[BATCH - 1], None, 64).is_some());
        assert_eq!(read(&meta, KIND, commits[BATCH], None, 64), None);
    }

    #[test]
    fn a_failed_rise_of_the_format_stores_nothing() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        set_format(&repository, 15);
        let first = commit(&repository, "first");
        let meta = repository.metadata_dir();
        let guard = fault::deny_reads_of(&meta.join("format"));
        assert_eq!(repository.store_derived(&[entry(first, None, b"x")]), 0);
        drop(guard);
        assert_eq!(format(&repository), "stemma-repository 15\n");
        assert!(!meta.join(DERIVED_DIR).exists());
    }

    #[test]
    fn a_failed_write_stores_nothing_and_fails_nothing() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let first = commit(&repository, "first");
        let _guard = fault::deny_writes_in(&repository.metadata_dir());
        assert_eq!(repository.store_derived(&[entry(first, None, b"x")]), 0);
    }

    #[test]
    fn a_link_or_a_directory_in_the_place_of_an_entry_is_not_read() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let first = commit(&repository, "first");
        let meta = repository.metadata_dir();
        let path = entry_path(&meta, KIND, first, None);
        fs::create_dir_all(&path).unwrap();
        assert_eq!(read(&meta, KIND, first, None, 64), None);
        fs::remove_dir(&path).unwrap();
        #[cfg(unix)]
        {
            let target = dir.path().join("elsewhere");
            fs::write(&target, b"outside").unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert_eq!(read(&meta, KIND, first, None, 64), None);
        }
    }

    #[test]
    fn the_removal_of_objects_takes_the_entries_of_their_commits() {
        let dir = TempDir::new();
        let repository = bare(&dir);
        let first = commit(&repository, "first");
        let second = commit(&repository, "second");
        let other = DerivedKind::plain("other", 3);
        let mut with_other = entry(first, None, b"o");
        with_other.kind = other;
        assert_eq!(
            repository.store_derived(&[
                entry(first, Some(b"a"), b"1"),
                entry(second, Some(b"a"), b"2"),
                with_other,
            ]),
            3
        );
        let meta = repository.metadata_dir();
        remove_objects(&meta, &[first.object_id()]);
        assert_eq!(read(&meta, KEYED, first, Some(b"a"), 64), None);
        assert_eq!(read(&meta, other, first, None, 64), None);
        assert_eq!(
            read(&meta, KEYED, second, Some(b"a"), 64).as_deref(),
            Some(&b"2"[..])
        );
        remove_all(&meta).unwrap();
        assert!(!meta.join(DERIVED_DIR).exists());
        // A second removal finds nothing and is no failure.
        remove_all(&meta).unwrap();
    }
}
