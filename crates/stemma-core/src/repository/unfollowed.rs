//! The guard of a clone that has not followed a purge of `main` on its hub (ADR-025, STEMMA-387).
//!
//! A fetch that recognized a purge records it in its entry `fetch` with the old and the new tip
//! (STEMMA-386); `purge --remote` records its own purge of the hub the same way in its entry
//! `push` (STEMMA-389), and below "the entry `fetch`" stands for either. The clone keeps the old objects until a person purges it (ADR-014), and its
//! local branches may still name the old history. `merge`, `rebase`, `pr merge` and `push`
//! therefore ask [`Repository::refuse_unfollowed`] before they write a snapshot, a commit, or a
//! reference, or send anything (`pr merge` with a hub after the fetch of its attempt): a command
//! that would bring a removed commit along is refused, such as a `rebase` of the old `main` onto
//! the new one, which would replay the removed commits and with them the secret. No fetch moves a
//! local branch (ADR-008), so the way on is a local purge by a person, with
//! `stemma purge --follow <name>` (STEMMA-390) or with the blob ID.
//!
//! A commit brings a removed commit along if its history reaches one: a commit that the old
//! history of a recorded purge reaches and the new history does not. The old history is what the
//! old tip and the old commit of the remote reference `main` of the entry `fetch` reach; that
//! commit, a former tip of `main` on the hub, serves a clone that never held the old tip. The new
//! history is
//! what the new tip and the new commit of the remote reference `main` of that entry reach. The
//! remote references of today are left out: another remote, or one not fetched since, may still
//! name the old history. A later `main` of the hub needs no place of its own, as its walk
//! reaches the new tip of the purge, or the new tip of a later purge whose cut is judged in turn.
//! The walk counts a commit that the command names and the store lacks as kept, as a clone may
//! lack any commit, and a local purge removes the old objects; a missing parent of a held commit
//! is damage, except one below a tip of the purge (STEMMA-413): the walks end there, and a commit
//! whose history reaches such a parent counts as kept below the new history and as one that
//! brings a removed commit below the old history only.
//!
//! The rule of removed and kept is the one of the local fold (STEMMA-386) and of the hub
//! (STEMMA-384), except for an absent commit (above). The guard ends when the clone has purged
//! itself: its branches then name the rewritten commits, and the entries `fetch` that named the
//! old history are stubs.
//!
//! The guard knows the purges that a fetch recorded: a clone that has not fetched since the
//! purge is not guarded yet. It ends with the entries `fetch` that recorded the purges, which a
//! local purge replaces by stubs when it rewrites the old tip or the old commit of the remote
//! reference, also when that purge removed another blob than the purge of the hub (ADR-025,
//! open items).
//!
//! The level of this code is 3 by ADR-004 (the merge gate).

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::io;

use super::accept::{reached_until_gap, reaches_past};
use super::statements::recorded_cuts;
use super::Repository;
use crate::history::HistoryError;
use crate::object::CommitId;
use crate::oplog::OpLogError;
use crate::register::Identity;
use crate::store::StoreError;

/// A commit that a command would bring along, and the purge of the hub whose removed commits
/// its history reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unfollowed {
    /// The commit that the command would bring along.
    pub commit: CommitId,
    /// The tip of `main` on the hub before the purge.
    pub old: CommitId,
    /// The tip of `main` on the hub after the purge.
    pub new: CommitId,
    /// The owner who signed the purge statement.
    pub owner: Identity,
}

/// Why the guard of a purge that the clone has not followed refused a command.
#[derive(Debug)]
#[non_exhaustive]
pub enum UnfollowedError {
    /// The command would bring along commits that a purge of the hub removed.
    Refused(Box<Unfollowed>),
    /// The log could not be read.
    Log(OpLogError),
    /// The history could not be walked: the store failed, or a parent of a commit is missing.
    History(HistoryError),
}

impl fmt::Display for UnfollowedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(found) => write!(
                f,
                "commit {} reaches commits that the purge of `main` on the hub by {} removed \
                 ({} to {}), and this clone has not followed the purge: a person purges it \
                 first, with `stemma purge --follow <name> --apply` for the remote of the hub, \
                 or with `stemma purge BLOB --apply` and the blob ID from the owner",
                found.commit, found.owner, found.old, found.new
            ),
            Self::Log(error) => write!(f, "the log of the recorded purges: {error}"),
            Self::History(error) => write!(f, "the history of a recorded purge: {error}"),
        }
    }
}

impl Error for UnfollowedError {
    /// The cause of the cause, as the other errors of the crate give it: `Display` includes the
    /// message of the wrapped error.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Refused(_) => None,
            Self::Log(error) => error.source(),
            Self::History(error) => error.source(),
        }
    }
}

impl UnfollowedError {
    /// The error of the file system, if a read failed on it.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Log(error) => error.io_error(),
            Self::History(error) => error.store_error().and_then(StoreError::io_error),
            Self::Refused(_) => None,
        }
    }
}

impl Repository {
    /// Refuses `commits`, the commits that a command would bring along, while the history of one
    /// of them reaches a commit that a purge of the hub removed and the clone still holds (see
    /// the module documentation). Writes nothing. A clone without a recorded purge, or one that
    /// holds nothing of the old history, passes without a walk of its history.
    ///
    /// # Errors
    ///
    /// [`UnfollowedError::Refused`] names the first commit and the first purge found;
    /// [`UnfollowedError::Log`] and [`UnfollowedError::History`] are failures of the reads.
    pub(crate) fn refuse_unfollowed(&self, commits: &[CommitId]) -> Result<(), UnfollowedError> {
        if commits.is_empty() || self.is_bare() {
            return Ok(());
        }
        let entries = self.oplog().entries().map_err(UnfollowedError::Log)?;
        let cuts = recorded_cuts(&entries);
        if cuts.is_empty() {
            return Ok(());
        }
        let store = self.objects();
        for cut in &cuts {
            // A store that lacks a parent below a tip, as a crash while a batch of objects is put
            // in place can leave it, ends the walk there (STEMMA-413): a commit that reaches a
            // missing parent below the new history reaches kept history, and one that reaches a
            // missing parent below the old history only counts as removed.
            let old = reached_until_gap(store, cut.old_tips()).map_err(UnfollowedError::History)?;
            let (gaps, old) = (old.gaps, old.reached);
            if old.is_empty() {
                // The clone holds nothing of the old history: a local purge removed it, or the
                // clone never held it.
                continue;
            }
            let new = reached_until_gap(store, cut.new_tips()).map_err(UnfollowedError::History)?;
            let (below_kept, kept): (HashSet<CommitId>, HashSet<CommitId>) =
                (new.gaps, new.reached);
            if old.iter().all(|commit| kept.contains(commit)) {
                continue;
            }
            for &commit in commits {
                // A commit that the command names and the store lacks counts as kept: absence
                // proves nothing in a clone. A missing parent below the new history counts as
                // kept, one below the old history only as removed; any other missing parent of a
                // held commit is damage, as in `reached_from_all`.
                let reached = reaches_past(store, commit, &kept, &old, |id, error| match error {
                    HistoryError::Missing { child: None, .. } => Ok(false),
                    HistoryError::Missing { .. } if below_kept.contains(&id) => Ok(false),
                    HistoryError::Missing { .. } if gaps.contains(&id) => Ok(true),
                    error => Err(error),
                })
                .map_err(UnfollowedError::History)?;
                if reached {
                    return Err(UnfollowedError::Refused(Box::new(Unfollowed {
                        commit,
                        old: cut.purge.old,
                        new: cut.purge.new,
                        owner: cut.purge.actor.clone(),
                    })));
                }
            }
        }
        Ok(())
    }
}
