//! The verdict of a purge on a hub, fixed when the hub accepts it (ADR-025, STEMMA-399).
//!
//! A statement about a commit that reaches a commit which a purge removed is void
//! ([`voided_by_purges`](super::statement::voided_by_purges)). The walk that finds such a commit
//! needs the old history. The removal of unreachable objects keeps what a young object reaches,
//! so it can take the old tip and keep a commit below it, on which an unnamed young commit
//! stands: the walk would then find no removed commit, and the statement would count again until
//! the young commit expires. So the hub judges the statements before the entry of the purge once,
//! under the lock of the accepting operation and before it writes the entry, while the old
//! history is complete, and keeps the hashes in one file of the bare repository (ADR-009):
//!
//! ```text
//! <root>/voided/<hash of the purge statement>   one hash of a void statement per line, sorted
//! ```
//!
//! The removal of unreachable objects takes the same lock, so it never runs between the entry of
//! a purge and its file. A purge that the record holds without a file, accepted before the file
//! existed, is walked as before. A purge after one with a file has a file as well, as every
//! purge that this program accepts gets one before its entry, so a missing file there is damage.
//!
//! The file is trusted over the walk, as the walk cannot be repeated once the old objects are
//! gone: a file that is canonical and was edited, or deleted for the first purge with a file,
//! changes the verdict. It cannot be rebuilt after the removal of unreachable objects; a damaged
//! one is restored from a backup of the bare repository.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use super::statement::{cuts, voided_by_cut, voided_by_purges_with, StatementError};
use crate::fault;
use crate::object::CommitId;
use crate::protocol::held::HeldStatement;
use crate::protocol::record::RecordEntry;
use crate::protocol::statement::StatementHash;
use crate::repository::Repository;
use crate::store::{flush_directory, unique_temp_name};

/// The directory of the fixed verdicts in a bare repository.
const VOIDED: &str = "voided";

impl Repository {
    /// The held statements that no longer count because a purge removed a commit that they name,
    /// as [`voided_by_purges`](super::statement::voided_by_purges) finds them, with the verdict
    /// that the hub fixed for each purge where it has one ([`fix_voided`](Self::fix_voided)).
    ///
    /// # Errors
    ///
    /// [`StatementError::VoidedIo`] if a file of a fixed verdict cannot be read,
    /// [`StatementError::Voided`] if one is damaged or missing after a purge with a file, and
    /// [`StatementError::History`] for an error of the walk.
    pub(super) fn voided(
        &self,
        held: &[HeldStatement],
        entries: &[RecordEntry],
        live: Option<&HashSet<CommitId>>,
    ) -> Result<HashSet<StatementHash>, StatementError> {
        let mut fixed = HashMap::new();
        for cut in cuts(held, entries) {
            match self.read_voided(cut.statement)? {
                Some(set) => {
                    fixed.insert(cut.statement, set);
                }
                // A purge after one with a file was accepted by a program that writes one.
                None if !fixed.is_empty() => {
                    return Err(StatementError::Voided {
                        path: self.voided_path(cut.statement),
                    });
                }
                // Accepted before the file existed: walked.
                None => {}
            }
        }
        Ok(voided_by_purges_with(
            held,
            entries,
            self.objects(),
            live,
            &fixed,
        )?)
    }

    /// Fixes the verdict of the purge that `entry`, the next entry of the record, makes: the
    /// held statements that it voids, judged while the store still holds the old history. It is
    /// called under the lock of the references and before the entry is appended, so a record
    /// entry of a purge has its file once it is written. The caller calls it for the entry of an
    /// accepted purge only; a file that a failed append left is written again.
    ///
    /// # Errors
    ///
    /// [`StatementError::VoidedIo`] if the file cannot be written, [`StatementError::Hub`] if
    /// the references cannot be read, and [`StatementError::History`] for an error of the walk.
    pub(super) fn fix_voided(
        &self,
        held: &[HeldStatement],
        entry: &RecordEntry,
    ) -> Result<(), StatementError> {
        let Some(cut) = cuts(held, std::slice::from_ref(entry)).pop() else {
            debug_assert!(false, "the entry of an accepted purge is a cut");
            return Ok(());
        };
        // The commits that the references reach before the moves of the entry: the old history
        // is still there, so a commit that the store lacks was removed by an earlier purge.
        let live = self.reached_by_references()?;
        let present = super::statement::reached_from(self.objects(), cut.new)?;
        let void = voided_by_cut(
            held,
            &cut,
            self.objects(),
            Some(&live),
            &present,
            &HashSet::new(),
        )?;
        self.write_voided(cut.statement, &void)
    }

    /// The file of the fixed verdict of the purge statement `purge`.
    fn voided_path(&self, purge: StatementHash) -> PathBuf {
        self.path().join(VOIDED).join(purge.hex())
    }

    /// The fixed verdict of the purge statement `purge`, or `None` if the hub holds none.
    fn read_voided(
        &self,
        purge: StatementHash,
    ) -> Result<Option<HashSet<StatementHash>>, StatementError> {
        let path = self.voided_path(purge);
        let bytes = match fault::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StatementError::VoidedIo { path, source }),
        };
        parse_voided(&bytes)
            .map(Some)
            .ok_or(StatementError::Voided { path })
    }

    /// Writes the fixed verdict of the purge statement `purge` durably: a temporary file in
    /// `tmp/`, flushed and moved into place, and the directory flushed.
    fn write_voided(
        &self,
        purge: StatementHash,
        void: &HashSet<StatementHash>,
    ) -> Result<(), StatementError> {
        let dir = self.path().join(VOIDED);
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
        // Flushed on every write: an earlier call may have made `voided/` and stopped before
        // its flush, and the entry must not outlive the directory.
        flush_directory(self.path()).map_err(failed(self.path()))?;
        let temp = scratch.join(unique_temp_name());
        let written = (|| {
            let mut file = fault::create_new(&temp)?;
            io::Write::write_all(&mut file, &encode_voided(void))?;
            file.sync_all()
        })();
        if let Err(error) = written {
            let _ = fault::remove_file(&temp);
            return Err(failed(&temp)(error));
        }
        let path = self.voided_path(purge);
        if let Err(error) = fault::rename(&temp, &path) {
            let _ = fault::remove_file(&temp);
            return Err(failed(&path)(error));
        }
        flush_directory(&dir).map_err(failed(&dir))
    }
}

/// The canonical form of a fixed verdict: the hashes in their order, each in its text form and
/// followed by a newline. A purge that voids nothing has an empty file.
fn encode_voided(void: &HashSet<StatementHash>) -> Vec<u8> {
    let mut sorted: Vec<&StatementHash> = void.iter().collect();
    sorted.sort();
    let mut bytes = Vec::new();
    for hash in sorted {
        bytes.extend_from_slice(hash.to_string().as_bytes());
        bytes.push(b'\n');
    }
    bytes
}

/// Reads what [`encode_voided`] writes and nothing else.
fn parse_voided(bytes: &[u8]) -> Option<HashSet<StatementHash>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let body = text.strip_suffix('\n').unwrap_or(text);
    let mut void = HashSet::new();
    let mut last: Option<StatementHash> = None;
    if !body.is_empty() {
        for line in body.split('\n') {
            let hash = StatementHash::from_str(line).ok()?;
            if last.is_some_and(|last| last >= hash) {
                return None;
            }
            last = Some(hash);
            void.insert(hash);
        }
    }
    (encode_voided(&void) == bytes).then_some(void)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(byte: u8) -> StatementHash {
        StatementHash::from_str(&format!("b3:{}", format!("{byte:02x}").repeat(32))).unwrap()
    }

    #[test]
    fn a_fixed_verdict_reads_its_canonical_form_and_nothing_else() {
        let void: HashSet<_> = [hash(2), hash(1)].into_iter().collect();
        let bytes = encode_voided(&void);
        assert_eq!(bytes, format!("{}\n{}\n", hash(1), hash(2)).into_bytes());
        assert_eq!(parse_voided(&bytes), Some(void));
        assert_eq!(parse_voided(b""), Some(HashSet::new()));
        for damaged in [
            format!("{}\n{}\n", hash(2), hash(1)),
            format!("{}\n{}\n", hash(1), hash(1)),
            format!("{}", hash(1)),
            format!("{}\n\n", hash(1)),
            "\n".to_owned(),
            "not a hash\n".to_owned(),
        ] {
            assert_eq!(parse_voided(damaged.as_bytes()), None, "{damaged:?}");
        }
    }
}
