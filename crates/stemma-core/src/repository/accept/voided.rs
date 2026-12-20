//! What a purge removed, fixed on a hub while the old history is whole (ADR-025, STEMMA-399).
//!
//! A statement about a commit that reaches a commit which a purge removed is void
//! ([`voided_by_purges`](super::statement::voided_by_purges)), and no branch and no tag may reach
//! such a commit again ([`former_tip_reached`](Repository::former_tip_reached)). Both need the
//! old history. The removal of unreachable objects keeps what a young object reaches, so it can
//! take the old tip and keep a commit below it, on which an unnamed young commit stands: a walk
//! would then find no removed commit, and the statement would count again, and the branch be set
//! again, until the young commit expires. So the hub writes two files for each purge, under the
//! lock of the accepting operation and before it writes the entry, while the old history is
//! complete, and one file that names where these files start (ADR-009):
//!
//! ```text
//! <root>/purges/since                  the number of the first entry with files
//! <root>/purges/<purge hash>.void      one hash of a void statement per line, sorted
//! <root>/purges/<purge hash>.removed   one ID of a removed commit per line, sorted
//! ```
//!
//! The removal of unreachable objects takes the same lock, so it never runs between the entry of
//! a purge and its files. From the entry in `since` on, every purge has both files, and a missing
//! one is damage. A purge before it, accepted before the files existed, gets them on the first
//! question while the store still holds its old tip; after that, it is walked as before, and the
//! case of the young commit is not caught for it.
//!
//! The files are trusted over the walk, as the walk cannot be repeated once the old objects are
//! gone: a file that is canonical and was edited changes the verdict, and a lost `since` lets a
//! lost file go unnoticed. They cannot be rebuilt after the removal of unreachable objects; a
//! damaged one is restored from a backup of the bare repository.

use std::collections::HashSet;
use std::fmt::Display;
use std::hash::Hash;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use super::purge::Removal;
use super::statement::{
    cuts, present_of, reached_from, voided_by_cut, voided_within, Cut, Gap, Live, StatementError,
};
use crate::fault;
use crate::history::{self, HistoryError};
use crate::object::{CommitId, ObjectId};
use crate::protocol::held::HeldStatement;
use crate::protocol::record::RecordEntry;
use crate::protocol::statement::StatementHash;
use crate::refs::WriteLock;
use crate::repository::Repository;
use crate::store::{flush_directory, unique_temp_name};

/// The directory of the files of the purges in a bare repository.
const PURGES: &str = "purges";

/// The file that names the first entry whose purge has its files.
const SINCE: &str = "since";

/// The two files of one purge.
#[derive(Clone, Copy)]
enum Fixed {
    /// The held statements that the purge voids.
    Void,
    /// The commits that the purge removes.
    Removed,
}

impl Fixed {
    fn extension(self) -> &'static str {
        match self {
            Self::Void => "void",
            Self::Removed => "removed",
        }
    }
}

impl Repository {
    /// The held statements that no longer count because a purge removed a commit that they name,
    /// as [`voided_by_purges`](super::statement::voided_by_purges) finds them, with the verdict
    /// that the hub fixed for each purge where it has one. A purge without one is walked, and
    /// its verdict is fixed now if the store still holds its old tip (see the module). The
    /// caller holds the lock of the references.
    ///
    /// # Errors
    ///
    /// [`StatementError::VoidedIo`] if a file cannot be read or written,
    /// [`StatementError::Voided`] if one is damaged or missing for a purge from `since` on, the
    /// error of [`Live::check`], and [`StatementError::History`] for an error of the walk.
    pub(super) fn voided(
        &self,
        held: &[HeldStatement],
        entries: &[RecordEntry],
        live: Option<&Live<'_>>,
    ) -> Result<HashSet<StatementHash>, StatementError> {
        let void = self.voided_by_files(held, entries, live);
        // A walk of the references that failed ends the walk of the history; its error is the
        // cause.
        live.map_or(Ok(()), Live::check)?;
        void
    }

    fn voided_by_files(
        &self,
        held: &[HeldStatement],
        entries: &[RecordEntry],
        live: Option<&Live<'_>>,
    ) -> Result<HashSet<StatementHash>, StatementError> {
        let mut void = HashSet::new();
        let cuts = cuts(held, entries);
        if cuts.is_empty() {
            return Ok(void);
        }
        let since = self.read_since()?;
        let mut present = None;
        for cut in &cuts {
            let path = self.purge_path(cut.statement, Fixed::Void);
            if let Some(fixed) = read_list(&path, parse_statement)? {
                void.extend(fixed);
                continue;
            }
            unfixed(cut, since, path.clone())?;
            let present = match &present {
                Some(present) => present,
                None => present.insert(present_of(entries, self.objects())?),
            };
            if self.holds(cut.old)? {
                // Judged without the verdicts of the earlier purges, as at its acceptance, so
                // the file does not rest on a walk of theirs.
                let found = voided_by_cut(
                    held,
                    cut,
                    self.objects(),
                    live,
                    present,
                    &HashSet::new(),
                    Gap::Damage,
                )?;
                self.write_purge_file(&path, &encode_list(&found))?;
                void.extend(found);
            } else {
                let found =
                    voided_by_cut(held, cut, self.objects(), live, present, &void, Gap::Damage)?;
                void.extend(found);
            }
        }
        Ok(void)
    }

    /// The commits that the purges of the record removed, as far as the hub fixed them, for the
    /// rule that the removed history does not come back
    /// ([`former_tip_reached`](Self::former_tip_reached)). A purge without its file gets it now
    /// if the store still holds its old tip; `present` is what the present tip of `main`
    /// reaches, which no purge removed. The caller holds the lock of the references.
    ///
    /// # Errors
    ///
    /// [`StatementError::VoidedIo`] if a file cannot be read or written,
    /// [`StatementError::Voided`] if one is damaged or missing for a purge from `since` on, and
    /// [`StatementError::History`] for an error of the walk.
    pub(super) fn removed_by_purges(
        &self,
        held: &[HeldStatement],
        entries: &[RecordEntry],
        present: &HashSet<CommitId>,
    ) -> Result<HashSet<CommitId>, StatementError> {
        let mut removed = HashSet::new();
        let cuts = cuts(held, entries);
        if cuts.is_empty() {
            return Ok(removed);
        }
        let since = self.read_since()?;
        for cut in &cuts {
            let path = self.purge_path(cut.statement, Fixed::Removed);
            if let Some(fixed) = read_list(&path, parse_commit)? {
                removed.extend(fixed);
                continue;
            }
            unfixed(cut, since, path.clone())?;
            if self.holds(cut.old)? {
                let mut kept = reached_from(self.objects(), cut.new)?;
                kept.extend(present.iter().copied());
                let found: HashSet<CommitId> = reached_from(self.objects(), cut.old)?
                    .into_iter()
                    .filter(|commit| !kept.contains(commit))
                    .collect();
                self.write_purge_file(&path, &encode_list(&found))?;
                removed.extend(found);
            }
        }
        Ok(removed)
    }

    /// Fixes what the purge that `entry`, the next entry of the record, removes (`removal`) and
    /// the held statements that it voids, while the store still holds the old history. It is
    /// called with the lock open for the write and before the entry is appended, so a record
    /// entry of a purge has its files once it is written; the first such call writes `since`.
    /// The caller calls it for the entry of an accepted purge only; a file that a failed append
    /// left is written again. `live` is what the references reach before the moves of the
    /// entry, so a commit that the store lacks was removed by an earlier purge.
    ///
    /// # Errors
    ///
    /// [`StatementError::VoidedIo`] if a file cannot be read or written,
    /// [`StatementError::Voided`] if `since` is damaged, the error of [`Live::check`], and
    /// [`StatementError::History`] for an error of the walk.
    pub(super) fn fix_purge(
        &self,
        _writer: &WriteLock,
        held: &[HeldStatement],
        entry: &RecordEntry,
        removal: &Removal,
        live: &Live<'_>,
    ) -> Result<(), StatementError> {
        // An entry without its files would make every later judgement fail as damage.
        let cut = cuts(held, std::slice::from_ref(entry))
            .pop()
            .expect("the entry of an accepted purge is a cut");
        // The old tip reaches nothing but the commits that the new tip reaches and those that
        // the purge removes, so the removed ones stand in for the history of the old tip.
        let void = voided_within(
            held,
            cut.entry,
            self.objects(),
            Some(live),
            removal.kept(),
            removal.removed(),
            &HashSet::new(),
        );
        live.check()?;
        let void = void?;
        if self.read_since()?.is_none() {
            let since = self.path().join(PURGES).join(SINCE);
            self.write_purge_file(&since, format!("{}\n", cut.entry).as_bytes())?;
        }
        let removed = self.purge_path(cut.statement, Fixed::Removed);
        self.write_purge_file(&removed, &encode_list(removal.removed()))?;
        let voided = self.purge_path(cut.statement, Fixed::Void);
        self.write_purge_file(&voided, &encode_list(&void))
    }

    /// The file of the purge statement `purge` of the kind `fixed`.
    fn purge_path(&self, purge: StatementHash, fixed: Fixed) -> PathBuf {
        self.path()
            .join(PURGES)
            .join(format!("{}.{}", purge.hex(), fixed.extension()))
    }

    /// The number of the first entry whose purge has its files, or `None` if the hub accepted
    /// no purge with them.
    fn read_since(&self) -> Result<Option<u64>, StatementError> {
        let path = self.path().join(PURGES).join(SINCE);
        let Some(bytes) = read_file(&path)? else {
            return Ok(None);
        };
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .and_then(|number| number.parse::<u64>().ok())
            .filter(|number| format!("{number}\n").as_bytes() == bytes)
            .map(Some)
            .ok_or(StatementError::Voided { path })
    }

    /// Whether the store holds the commit `commit`.
    fn holds(&self, commit: CommitId) -> Result<bool, StatementError> {
        match history::read_commit(self.objects(), commit, None) {
            Ok(_) => Ok(true),
            Err(HistoryError::Missing { child: None, .. }) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Writes `bytes` to `path` in `purges/` durably: a temporary file in `tmp/`, flushed and
    /// moved into place, and the directory flushed.
    fn write_purge_file(&self, path: &Path, bytes: &[u8]) -> Result<(), StatementError> {
        let dir = self.path().join(PURGES);
        let scratch = self.path().join("tmp");
        let failed = |path: &Path| {
            let path = path.to_path_buf();
            move |source| StatementError::VoidedIo { path, source }
        };
        for made in [&scratch, &dir] {
            match fault::create_dir(made) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(failed(made)(error)),
            }
        }
        // Flushed on every write: an earlier call may have made `purges/` and stopped before
        // its flush, and the entry must not outlive the directory.
        flush_directory(self.path()).map_err(failed(self.path()))?;
        let temp = scratch.join(unique_temp_name());
        let written = (|| {
            let mut file = fault::create_new(&temp)?;
            io::Write::write_all(&mut file, bytes)?;
            file.sync_all()
        })();
        if let Err(error) = written {
            let _ = fault::remove_file(&temp);
            return Err(failed(&temp)(error));
        }
        if let Err(error) = fault::rename(&temp, path) {
            let _ = fault::remove_file(&temp);
            return Err(failed(path)(error));
        }
        flush_directory(&dir).map_err(failed(&dir))
    }
}

/// A purge without the file at `path`: damage from the entry in `since` on, as every purge from
/// there on got its files before its entry.
fn unfixed(cut: &Cut, since: Option<u64>, path: PathBuf) -> Result<(), StatementError> {
    match since {
        Some(since) if cut.entry >= since => Err(StatementError::Voided { path }),
        _ => Ok(()),
    }
}

/// The bytes of the file at `path`, or `None` if there is none.
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, StatementError> {
    match fault::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(StatementError::VoidedIo {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The set in the file at `path`, or `None` if there is none.
fn read_list<T>(
    path: &Path,
    parse: fn(&str) -> Option<T>,
) -> Result<Option<HashSet<T>>, StatementError>
where
    T: Display + Ord + Hash + Copy,
{
    let Some(bytes) = read_file(path)? else {
        return Ok(None);
    };
    parse_list(&bytes, parse)
        .map(Some)
        .ok_or_else(|| StatementError::Voided {
            path: path.to_path_buf(),
        })
}

fn parse_statement(text: &str) -> Option<StatementHash> {
    StatementHash::from_str(text).ok()
}

fn parse_commit(text: &str) -> Option<CommitId> {
    // The hub wrote the ID of a commit there.
    ObjectId::from_str(text).ok().map(CommitId::new)
}

/// The canonical form of a set: its members in their order, each in its text form and followed
/// by a newline. An empty set is an empty file.
fn encode_list<T: Display + Ord>(set: &HashSet<T>) -> Vec<u8> {
    let mut sorted: Vec<&T> = set.iter().collect();
    sorted.sort();
    let mut bytes = Vec::new();
    for member in sorted {
        bytes.extend_from_slice(member.to_string().as_bytes());
        bytes.push(b'\n');
    }
    bytes
}

/// Reads what [`encode_list`] writes and nothing else.
fn parse_list<T>(bytes: &[u8], parse: fn(&str) -> Option<T>) -> Option<HashSet<T>>
where
    T: Display + Ord + Hash + Copy,
{
    let text = std::str::from_utf8(bytes).ok()?;
    let body = text.strip_suffix('\n').unwrap_or(text);
    let mut set = HashSet::new();
    let mut last: Option<T> = None;
    if !body.is_empty() {
        for line in body.split('\n') {
            let member = parse(line)?;
            if last.is_some_and(|last| last >= member) {
                return None;
            }
            last = Some(member);
            set.insert(member);
        }
    }
    (encode_list(&set) == bytes).then_some(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(byte: u8) -> StatementHash {
        StatementHash::from_str(&format!("b3:{}", format!("{byte:02x}").repeat(32))).unwrap()
    }

    fn commit(byte: u8) -> CommitId {
        parse_commit(&format!("b3:{}", format!("{byte:02x}").repeat(32))).unwrap()
    }

    #[test]
    fn a_fixed_set_reads_its_canonical_form_and_nothing_else() {
        let void: HashSet<_> = [hash(2), hash(1)].into_iter().collect();
        let bytes = encode_list(&void);
        assert_eq!(bytes, format!("{}\n{}\n", hash(1), hash(2)).into_bytes());
        assert_eq!(parse_list(&bytes, parse_statement), Some(void));
        assert_eq!(parse_list(b"", parse_statement), Some(HashSet::new()));
        for damaged in [
            format!("{}\n{}\n", hash(2), hash(1)),
            format!("{}\n{}\n", hash(1), hash(1)),
            format!("{}", hash(1)),
            format!("{}\n\n", hash(1)),
            "\n".to_owned(),
            "not a hash\n".to_owned(),
        ] {
            assert_eq!(
                parse_list(damaged.as_bytes(), parse_statement),
                None,
                "{damaged:?}"
            );
        }
        let removed: HashSet<_> = [commit(7), commit(3)].into_iter().collect();
        let bytes = encode_list(&removed);
        assert_eq!(
            bytes,
            format!("{}\n{}\n", commit(3), commit(7)).into_bytes()
        );
        assert_eq!(parse_list(&bytes, parse_commit), Some(removed));
    }
}
