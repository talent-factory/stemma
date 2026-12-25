//! Generation numbers on the cache of derived data, for a merge base that costs the divergence of
//! two commits and not their history (ADR-017, ADR-033).
//!
//! The generation number of a commit is the length of the longest path from it to a root: 0 for
//! a root, otherwise one more than the greatest number of its parents. It is a value of the commit
//! and its ancestors, so it is derived data. The cache holds it as the kind `generation`
//! (version 1, without a sub-key), one small file per commit.
//!
//! [`Repository::merge_bases`] gives the result of [`crate::merge_base::merge_bases`], with a walk
//! that takes the commits in the order of their numbers and ends at the fork. It reads the numbers
//! from the cache, computes the missing ones from the store, and stores those, best effort, unless
//! a commit is the working-copy commit of a worktree. A number from the cache that does not fit
//! the parents of its commit makes it walk again without the cache, and the numbers of that walk
//! replace the entries. Any other damaged but well-formed entry is believed, as ADR-017 believes
//! one for every kind, and can change the result; removing `derived/` repairs it.

use super::derived::{self, DerivedKind, NewEntry};
use super::Repository;
use crate::history::HistoryError;
use crate::merge_base::{merge_bases_by_generation, ByGeneration, GenerationStop};
use crate::object::CommitId;

/// The kind of the cache that holds the generation number of a commit. The version rises when the
/// definition of the number or the encoding changes.
pub(super) const GENERATION: DerivedKind = DerivedKind::plain("generation", 1);

/// The first line of an entry of [`GENERATION`].
const HEADER: &str = "stemma-generation 1";

/// The most bytes of an entry of [`GENERATION`]: the header and a number of 20 digits fit.
const ENTRY_LIMIT: u64 = 64;

impl Repository {
    /// Returns the best common ancestors of two commits, sorted by ID: the result of
    /// [`crate::merge_base::merge_bases`] for the object store of the repository.
    ///
    /// The walk takes the commits in the order of their generation numbers and ends at the
    /// fork, so on a warm cache a call reads the commits between the two tips and their bases,
    /// not the whole history (ADR-033). The numbers come from the cache of derived data; the
    /// missing ones are computed from the store, which costs one walk down to the commits whose
    /// number is known, or to the roots, and are stored best effort (ADR-017). A failure to
    /// store changes nothing in the result. A number from the cache that does not fit the
    /// parents of its commit makes the call walk again without the cache, and the numbers of
    /// that walk replace the entries. The walk checks every commit that enters its queue against
    /// its parents, so one wrong entry in a cache that is otherwise right changes no result. A
    /// wrong entry further below the queue, and the numbers computed from it, fit their parents
    /// and are believed, as ADR-017 believes a damaged entry that is well formed; they can
    /// change the result until `derived/` is removed.
    ///
    /// It takes no actor and asks no authorizer, as no read does (ADR-002), and works on a bare
    /// repository.
    ///
    /// # Errors
    ///
    /// The errors of [`crate::merge_base::merge_bases`] for every commit that the walk reads.
    /// A warm walk does not read the commits below the fork and does not notice an ancestor
    /// there whose object is lost, which a cold walk reports as [`HistoryError::Missing`].
    pub fn merge_bases(&self, a: CommitId, b: CommitId) -> Result<Vec<CommitId>, HistoryError> {
        let dir = self.metadata_dir();
        let mut from_cache = |commit| {
            derived::read(&dir, GENERATION, commit, None, ENTRY_LIMIT)
                .and_then(|bytes| decode(&bytes))
        };
        let found = match merge_bases_by_generation(self.objects(), a, b, &mut from_cache) {
            Ok(found) => found,
            Err(GenerationStop::History(error)) => return Err(error),
            Err(GenerationStop::Inconsistent(_)) => self.merge_bases_from_store(a, b)?,
        };
        let working_copies = derived::working_copies(self);
        let entries: Vec<NewEntry> = found
            .computed
            .iter()
            .filter(|(commit, _)| !working_copies.contains(commit))
            .map(|&(commit, number)| NewEntry {
                kind: GENERATION,
                commit,
                sub: None,
                bytes: encode(number),
            })
            .collect();
        self.store_derived(&entries);
        Ok(found.bases)
    }

    /// The walk of [`Repository::merge_bases`] without the cache: every number is computed from
    /// the store.
    fn merge_bases_from_store(
        &self,
        a: CommitId,
        b: CommitId,
    ) -> Result<ByGeneration, HistoryError> {
        match merge_bases_by_generation(self.objects(), a, b, &mut |_| None) {
            Ok(found) => Ok(found),
            Err(GenerationStop::History(error)) => Err(error),
            Err(GenerationStop::Inconsistent(commit)) => {
                unreachable!("a number computed from the store fits its parents ({commit})")
            }
        }
    }
}

/// Encodes the generation number of a commit for an entry of the cache.
///
/// ```text
/// stemma-generation 1
/// generation <n>
/// ```
fn encode(number: u64) -> Vec<u8> {
    format!("{HEADER}\ngeneration {number}\n").into_bytes()
}

/// Decodes an entry that [`encode`] wrote. Returns `None` for anything else, also for a number
/// with a sign or a leading zero: the last check encodes the number again and compares.
fn decode(bytes: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.split_terminator('\n');
    if lines.next()? != HEADER {
        return None;
    }
    let number: u64 = lines.next()?.strip_prefix("generation ")?.parse().ok()?;
    (encode(number) == bytes).then_some(number)
}

#[cfg(test)]
mod tests;
