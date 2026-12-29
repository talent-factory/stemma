//! The purge itself: `stemma purge BLOB --apply`, `--resume`, and `--abort` (ADR-014), and the
//! one purge of several blobs that `purge --follow` makes.
//!
//! A purge takes a snapshot, takes the lock of the references, plans again under it, moves the
//! repository to format 4, and writes the journal. Then it writes the new trees and commits,
//! checks the pointers, writes the `purge` entry, moves the pointers, replaces the entries by
//! stubs, deletes the delete set, and removes the journal. Each step after the journal can be
//! repeated, so `--resume` runs them again from the journal. Until the `purge` entry is written,
//! nothing is lost, and `--abort` removes the new objects and the journal; after it, the purge can
//! only go forward.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;

use super::super::derived;
use super::journal::{self, Journal, JournalError};
use super::{check_remotes, check_tags, refuse_agent, Planner, PurgeError, PurgePlan, TagPolicy};
use crate::object::{BlobId, CommitId, ObjectId};
use crate::oplog::{Entry, EntryError, OpLogError, Purge, Record};
use crate::refs::{Logged, PurgeLock, RefError};
use crate::repository::{
    now, raise_format, Repository, SnapshotError, UpdateError, FORMAT_VERSION,
};
use crate::store::{scratch_left, ObjectStore, StoreError};
use crate::{Actor, Allowed, Authorizer};

/// What a purge did, or what `--resume` finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purged {
    snapshot: Option<Entry>,
    plan: PurgePlan,
    paths: Vec<String>,
    entries: Vec<Entry>,
    scratch_left: Vec<PathBuf>,
}

impl Purged {
    /// The entry of the snapshot that the purge took first, if the directory had changed. A
    /// resumed purge takes none.
    pub fn snapshot(&self) -> Option<&Entry> {
        self.snapshot.as_ref()
    }

    /// What the purge did: the plan that it carried out.
    pub fn plan(&self) -> &PurgePlan {
        &self.plan
    }

    /// The paths, relative to the root, at which a rewritten commit held a purged blob, sorted. A
    /// file that is still at such a path in the working directory is no longer tracked, but
    /// `track .` would save the secret again, so the command names them (ADR-014). A resumed purge
    /// names none: its journal does not keep them, and the old trees may be deleted.
    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    /// The `purge` entries of the log; more than one if the list of stubs did not fit into one,
    /// or if `--resume` wrote the rest of a list that stopped.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The scratch files in `tmp/` that could not be removed when the purge took the lock
    /// (ADR-011), sorted; empty if none stayed. Such a file may hold the secret after a failed
    /// write, so the purge names it instead of leaving it unseen (ADR-014).
    pub fn scratch_left(&self) -> &[PathBuf] {
        &self.scratch_left
    }
}

/// What `--abort` undid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aborted {
    plan: PurgePlan,
    removed: Vec<ObjectId>,
}

impl Aborted {
    /// The plan of the purge that was undone.
    pub fn plan(&self) -> &PurgePlan {
        &self.plan
    }

    /// The objects that the journal names as new and that the abort removed. One that the purge
    /// had not written yet, or that an earlier abort removed, is not among them.
    pub fn removed(&self) -> &[ObjectId] {
        &self.removed
    }
}

/// The step of a purge at which it stopped (ADR-014).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PurgeStep {
    /// Writing or reading the journal, or taking the lock for it.
    Journal,
    /// Writing the new trees and commits.
    Objects,
    /// Checking the pointers, writing the `purge` entry, and moving the pointers.
    Entry,
    /// Replacing the entries by stubs.
    Stubs,
    /// Deleting the delete set and the cache of derived data.
    Delete,
    /// Removing the journal.
    Finish,
    /// Removing the new objects for `--abort`.
    Abort,
}

impl fmt::Display for PurgeStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Journal => "the journal",
            Self::Objects => "writing the new objects",
            Self::Entry => "the entry and the move of the pointers",
            Self::Stubs => "replacing the entries by stubs",
            Self::Delete => "deleting the old objects",
            Self::Finish => "removing the journal",
            Self::Abort => "removing the new objects",
        })
    }
}

/// The step after which a test stops a purge, as a crash would: the lock file stays behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Journal,
    Objects,
    Entry,
    Moves,
    Stubs,
    Delete,
}

/// What failed in a step of a purge.
#[derive(Debug)]
#[non_exhaustive]
pub enum PurgeFailure {
    /// The references failed, or a pointer is at neither of its values
    /// ([`RefError::PurgeStale`]).
    Refs(RefError),
    /// The object store failed.
    Store(Box<StoreError>),
    /// The operation log failed.
    Log(OpLogError),
    /// The `purge` entry cannot be built.
    Entry(EntryError),
    /// The journal failed.
    Journal(JournalError),
    /// The new objects cannot be made again from the old ones, which `--resume` does.
    Plan(Box<PurgeError>),
    /// The rewrite of a commit gives another ID than the journal names: the store has changed.
    Mismatch {
        /// The old commit.
        old: CommitId,
        /// The new one that the journal names.
        expected: CommitId,
        /// The new one that the rewrite gives.
        found: CommitId,
    },
    /// A new commit is missing although the `purge` entry is written.
    Missing(CommitId),
}

impl fmt::Display for PurgeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refs(error) => error.fmt(f),
            Self::Store(error) => error.fmt(f),
            Self::Log(error) => error.fmt(f),
            Self::Entry(error) => error.fmt(f),
            Self::Journal(error) => error.fmt(f),
            Self::Plan(error) => error.reason(f),
            Self::Mismatch {
                old,
                expected,
                found,
            } => write!(
                f,
                "the journal names {expected} as the new version of {old}, but the rewrite gives \
                 {found}"
            ),
            Self::Missing(commit) => write!(
                f,
                "the new commit {commit} is missing, although the entry of the purge is written; \
                 a resume cannot make it again, so it has to be restored first"
            ),
        }
    }
}

impl Error for PurgeFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Refs(error) => error.source(),
            Self::Store(error) => error.source(),
            Self::Log(error) => error.source(),
            Self::Entry(error) => error.source(),
            Self::Journal(error) => error.source(),
            Self::Plan(error) => error.source(),
            Self::Mismatch { .. } | Self::Missing(_) => None,
        }
    }
}

/// Why [`Repository::apply_purge`], [`Repository::resume_purge`], or
/// [`Repository::abort_purge`] fails. [`pending`](Self::pending) says whether the journal stays,
/// so that `--resume` (or, before the `purge` entry, `--abort`) has to come next.
#[derive(Debug)]
#[non_exhaustive]
pub enum ApplyPurgeError {
    /// The purge was refused or could not be planned. Nothing of the purge was written. No
    /// journal exists.
    Plan(PurgeError),
    /// The snapshot before the purge failed. Nothing of the purge was written. No journal exists.
    Snapshot(SnapshotError),
    /// The purge could not start under the lock: the lock could not be taken, the log or the
    /// store could not be read, or the format file or the journal could not be written. No
    /// journal exists; the format can be 4 already.
    Start(PurgeFailure),
    /// The purge failed after the snapshot that it took first had saved the working directory.
    /// The snapshot stays, as any snapshot does; `source` says what failed, and whether a journal
    /// exists.
    AfterSnapshot {
        /// The entry of the snapshot.
        snapshot: Box<Entry>,
        /// What failed after it.
        source: Box<ApplyPurgeError>,
    },
    /// A purge has not finished: its journal exists. Only `--resume` or `--abort` may run.
    Pending {
        /// The journal.
        path: PathBuf,
    },
    /// `--resume` or `--abort` found a journal that cannot be read. It stays, and keeps every
    /// writer out; neither mode can go on before it is repaired by hand.
    Unreadable(Box<JournalError>),
    /// `--resume` or `--abort` found no journal: no purge is pending.
    NotPending {
        /// The path of the journal.
        path: PathBuf,
    },
    /// The purge stopped at a step. The journal stays; `--resume` finishes the purge, and
    /// `--abort` undoes it as long as the `purge` entry is not written.
    Stopped {
        /// The step.
        step: PurgeStep,
        /// The numbers of the `purge` entries that are written; empty if none is known to be,
        /// so that `--abort` can still undo the purge.
        entries: Vec<u64>,
        /// What failed.
        source: Box<PurgeFailure>,
    },
    /// The purge is finished, or undone by `--abort`, and its journal is removed, but the
    /// directory could not be flushed, so the removal may not survive a crash. No journal
    /// exists now; after a crash, `--resume` or `--abort` finds it again and finishes.
    NotDurable {
        /// The numbers of the `purge` entries; empty for an abort, as a purge writes at least one.
        entries: Vec<u64>,
        /// The error of the flush.
        source: Box<JournalError>,
    },
    /// `--abort` was refused, because the `purge` entry is written: that is the point of no
    /// return, and only `--resume` can finish the purge.
    PastNoReturn {
        /// The numbers of the `purge` entries.
        entries: Vec<u64>,
    },
}

impl ApplyPurgeError {
    /// Whether the journal of a purge exists after the failure, so that `--resume` or `--abort`
    /// has to come before any other command that writes.
    pub fn pending(&self) -> bool {
        match self {
            Self::Pending { .. }
            | Self::Unreadable(_)
            | Self::Stopped { .. }
            | Self::PastNoReturn { .. } => true,
            Self::AfterSnapshot { source, .. } => source.pending(),
            Self::Plan(_)
            | Self::Snapshot(_)
            | Self::Start(_)
            | Self::NotPending { .. }
            | Self::NotDurable { .. } => false,
        }
    }

    /// Whether the call made something that stays although it failed: a journal, or a purge or
    /// an abort that is not known to be flushed. A command ends with code 3 then.
    pub fn made(&self) -> bool {
        match self {
            Self::AfterSnapshot { source, .. } => source.made(),
            Self::NotDurable { .. } => true,
            // A journal that stays keeps every writer out, so it is code 3 whatever the cause, also
            // when the journal cannot be read (ADR-018: code 3 takes precedence over 5 and 6).
            other => other.pending(),
        }
    }
}

impl fmt::Display for ApplyPurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(error) => error.fmt(f),
            Self::Snapshot(error) if error.stands_alone() => error.fmt(f),
            Self::Snapshot(error) => write!(
                f,
                "could not save the working directory before the purge, nothing was purged: \
                 {error}"
            ),
            Self::Start(source) => {
                write!(f, "could not start the purge, nothing was purged: {source}")
            }
            Self::Pending { path } => RefError::PurgePending { path: path.clone() }.fmt(f),
            Self::Unreadable(source) => write!(
                f,
                "the journal of a purge cannot be read: {source}; neither `stemma purge --resume` \
                 nor `stemma purge --abort` can go on before it is repaired, and no other command \
                 writes while it exists"
            ),
            Self::NotPending { path } => write!(
                f,
                "no purge is pending: there is no journal `{}`",
                path.display()
            ),
            Self::AfterSnapshot { snapshot, source } => write!(
                f,
                "{source} (the working copy was saved first as entry {})",
                snapshot.number()
            ),
            Self::Stopped {
                step,
                entries,
                source,
            } if entries.is_empty() => write!(
                f,
                "the purge stopped at {step}: {source}; its journal stays, `stemma purge --resume` \
                 finishes it, and `stemma purge --abort` undoes it as long as its entry is not \
                 written"
            ),
            Self::Stopped {
                step,
                entries,
                source,
            } => write!(
                f,
                "the purge stopped at {step} after its entry {} was written: {source}; its \
                 journal stays, and only `stemma purge --resume` finishes it",
                numbers(entries)
            ),
            Self::NotDurable { entries, source } if entries.is_empty() => write!(
                f,
                "the purge was undone and its journal removed, but flushing failed: {source}; \
                 after a crash, run `stemma purge --abort` again"
            ),
            Self::NotDurable { entries, source } => write!(
                f,
                "the purge was made as entry {} and its journal removed, but flushing failed: \
                 {source}; after a crash, run `stemma purge --resume`",
                numbers(entries)
            ),
            Self::PastNoReturn { entries } => write!(
                f,
                "the purge cannot be undone, as its entry {} is written; `stemma purge --resume` \
                 finishes it",
                numbers(entries)
            ),
        }
    }
}

/// The error of a journal that could not be removed at the end of a purge (`entries` are its
/// `purge` entries) or of an abort (none): [`ApplyPurgeError::NotDurable`] if it is gone but not
/// known to be flushed, as the work is done, and a stop at [`PurgeStep::Finish`] if it stays.
fn not_removed(entries: &[u64], error: JournalError) -> ApplyPurgeError {
    if error.made() {
        ApplyPurgeError::NotDurable {
            entries: entries.to_vec(),
            source: Box::new(error),
        }
    } else {
        ApplyPurgeError::Stopped {
            step: PurgeStep::Finish,
            entries: entries.to_vec(),
            source: Box::new(PurgeFailure::Journal(error)),
        }
    }
}

/// The numbers of entries, for a message: `7` or `7, 8`.
fn numbers(entries: &[u64]) -> String {
    entries
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl Error for ApplyPurgeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Plan(error) => error.source(),
            Self::Snapshot(error) => error.source(),
            Self::Start(source) => source.source(),
            Self::Stopped { source, .. } => source.source(),
            Self::AfterSnapshot { source, .. } => source.source(),
            Self::NotDurable { source, .. } => source.source(),
            Self::Unreadable(source) => source.source(),
            Self::Pending { .. } | Self::NotPending { .. } | Self::PastNoReturn { .. } => None,
        }
    }
}

/// The error of a step that runs between the checks of the pointers and their moves.
enum EntryStep {
    /// The entry could not be written; carries the numbers of the `purge` entries that are in
    /// the log nonetheless.
    Failed(Vec<u64>, Box<PurgeFailure>),
    /// A test stopped the purge after the entry.
    Halted,
}

impl Repository {
    /// Purges the blob: removes it from the history and from the operation log (ADR-014).
    ///
    /// The actor must be a human, and the authorizer is asked for `purge` with the blob, as for
    /// [`plan_purge`](Self::plan_purge). Then the purge takes a snapshot of the working directory,
    /// takes the lock of the references and keeps it to the end, and plans again under it, so its
    /// plan can differ from one printed before. It moves the repository to format 4 and writes
    /// the journal `.stemma/purge-pending`, and from then on every other command that writes
    /// refuses. It writes the new trees and commits, checks that every pointer is at its value
    /// before the purge, writes the `purge` entry, and moves the pointers. Last, it replaces the
    /// entries that named a rewritten commit by stubs, deletes the old commits, the old trees, and
    /// the blob, and removes the journal.
    ///
    /// # Errors
    ///
    /// Returns [`ApplyPurgeError::Plan`] for the errors of [`plan_purge`](Self::plan_purge),
    /// [`ApplyPurgeError::Pending`] if a purge has not finished, [`ApplyPurgeError::Snapshot`] if
    /// the snapshot fails (with [`RefError::Locked`] while another command holds the lock; nothing
    /// is written then), [`ApplyPurgeError::Start`] if the purge cannot start under the lock, and
    /// [`ApplyPurgeError::Stopped`] if a step after the journal fails; then the journal stays.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn apply_purge(
        &self,
        blob: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Purged, ApplyPurgeError> {
        self.require_oplog("purge")
            .map_err(|error| ApplyPurgeError::Snapshot(SnapshotError::Refs(error)))?;
        self.apply_purge_with(blob, actor, authorizer, TagPolicy::Refuse)
    }

    /// [`apply_purge`](Self::apply_purge) with the decision of the person about the tags that
    /// point to a rewritten commit (ADR-014): with [`TagPolicy::Move`] the purge sets each such
    /// tag again at the new version of its commit, in the same step as the branches, and the
    /// `purge` entry counts them. A resume needs no policy: the journal names the tags that move.
    ///
    /// # Errors
    ///
    /// The errors of [`apply_purge`](Self::apply_purge); [`PurgeError::TaggedCommit`] (inside
    /// [`ApplyPurgeError::Plan`]) only with [`TagPolicy::Refuse`].
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn apply_purge_with(
        &self,
        blob: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
    ) -> Result<Purged, ApplyPurgeError> {
        self.require_oplog("purge")
            .map_err(|error| ApplyPurgeError::Snapshot(SnapshotError::Refs(error)))?;
        self.apply_purge_policy_until(blob, actor, authorizer, tags, None)
            .map(|purged| purged.expect("only a test stops a purge"))
    }

    /// Purges several blobs in one purge (`purge --follow`, ADR-014): one snapshot, one lock, one
    /// plan, one journal, and one `purge` entry for all of them, so the purge either takes every
    /// blob out of the history or, until its entry is written, none. The authorizer is asked for
    /// `purge` with each blob. `blobs` is not empty.
    ///
    /// `paths` receives the paths of the plan made under the lock, as [`Purged::paths`] names
    /// them, as soon as that plan is made: an error after it leaves them there, and the journal
    /// keeps none, so the caller can name them for a purge that stopped (STEMMA-407).
    ///
    /// # Errors
    ///
    /// The errors of [`apply_purge_with`](Self::apply_purge_with).
    pub(crate) fn apply_purge_blobs(
        &self,
        blobs: &[BlobId],
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
        stop: Option<Stop>,
        paths: &mut Vec<String>,
    ) -> Result<Option<Purged>, ApplyPurgeError> {
        let ids: Vec<ObjectId> = blobs.iter().map(|blob| blob.object_id()).collect();
        self.apply_purge_ids_until(&ids, actor, authorizer, tags, stop, paths)
    }

    /// Finishes a purge that stopped, from its journal (ADR-014). The lock that the purge left
    /// behind is taken for its own and removed, and the repository moves to format 4, as a purge
    /// that an older program started left an older one. Each step is repeated: a new object that
    /// exists is left alone, a pointer at its new value is skipped, a `purge` entry that is written
    /// is found and not written again, a stub is replaced by itself, and a deleted object is gone.
    ///
    /// The authorizer is asked for each blob of the journal before the lock is taken. If the
    /// journal under the lock names other blobs, it is asked again, with each of them, while the
    /// lock is held; it must not block. A command can therefore ask it twice.
    ///
    /// # Errors
    ///
    /// Returns [`ApplyPurgeError::Plan`] with [`PurgeError::Agent`] or [`PurgeError::Update`] if
    /// the actor is an agent or the authorizer refuses, [`ApplyPurgeError::NotPending`] if there is
    /// no journal, and [`ApplyPurgeError::Stopped`] if a step fails again, among them a pointer
    /// that is at neither of its values ([`RefError::PurgeStale`]).
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn resume_purge(
        &self,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Purged, ApplyPurgeError> {
        self.require_oplog("purge")
            .map_err(|error| ApplyPurgeError::Snapshot(SnapshotError::Refs(error)))?;
        self.resume_purge_until(actor, authorizer, None)
            .map(|purged| purged.expect("only a test stops a purge"))
    }

    /// Undoes a purge that stopped before its `purge` entry (ADR-014): removes the objects that
    /// the journal names as new, then the journal. The lock that the purge left behind is taken
    /// for its own and removed. The format stays where the purge raised it, as a format is never
    /// lowered.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`resume_purge`](Self::resume_purge) before a step, and
    /// [`ApplyPurgeError::PastNoReturn`] if the `purge` entry is written.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn abort_purge(
        &self,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Aborted, ApplyPurgeError> {
        self.require_oplog("purge")
            .map_err(|error| ApplyPurgeError::Snapshot(SnapshotError::Refs(error)))?;
        let (journal, lock) = self.take_over(actor, authorizer)?;
        let written = self.written_purge(&journal).map_err(stopped(
            PurgeStep::Abort,
            &[],
            PurgeFailure::Log,
        ))?;
        if !written.is_empty() {
            return Err(ApplyPurgeError::PastNoReturn {
                entries: written.iter().map(Entry::number).collect(),
            });
        }
        let mut removed = Vec::new();
        for id in &journal.new {
            if self
                .objects()
                .remove(id)
                .map_err(stopped(PurgeStep::Abort, &[], store))?
            {
                removed.push(*id);
            }
        }
        self.remove_journal(&[])?;
        drop(lock);
        Ok(Aborted {
            plan: journal.plan,
            removed,
        })
    }

    /// [`apply_purge`](Self::apply_purge), which a test can stop at a step. Returns `None` if it
    /// stopped.
    #[cfg(test)]
    pub(super) fn apply_purge_until(
        &self,
        blob: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        stop: Option<Stop>,
    ) -> Result<Option<Purged>, ApplyPurgeError> {
        self.apply_purge_policy_until(blob, actor, authorizer, TagPolicy::Refuse, stop)
    }

    /// [`apply_purge_with`](Self::apply_purge_with), which a test can stop at a step.
    pub(super) fn apply_purge_policy_until(
        &self,
        blob: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
        stop: Option<Stop>,
    ) -> Result<Option<Purged>, ApplyPurgeError> {
        self.apply_purge_ids_until(&[blob], actor, authorizer, tags, stop, &mut Vec::new())
    }

    /// The purge of the blobs `blobs`, all in one, which a test can stop at a step. `paths`
    /// receives the paths of its plan, as for [`apply_purge_blobs`](Self::apply_purge_blobs).
    fn apply_purge_ids_until(
        &self,
        blobs: &[ObjectId],
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
        stop: Option<Stop>,
        paths: &mut Vec<String>,
    ) -> Result<Option<Purged>, ApplyPurgeError> {
        let mut found = Vec::with_capacity(blobs.len());
        let mut proof = None;
        for blob in blobs {
            let (blob, allowed) = self
                .check_purge(*blob, actor, authorizer)
                .map_err(ApplyPurgeError::Plan)?;
            found.push(blob);
            proof = Some(allowed);
        }
        let allowed = proof.expect("a purge takes at least one blob");
        let pending = |error| match error {
            RefError::PurgePending { path } => ApplyPurgeError::Pending { path },
            other => ApplyPurgeError::Start(PurgeFailure::Refs(other)),
        };
        self.refs_store().refuse_pending_purge().map_err(pending)?;
        // A purge that wrote its journal since the check above is refused by the snapshot.
        let snapshot = self
            .snapshot(actor, authorizer)
            .map_err(|error| match error {
                SnapshotError::Update(UpdateError::Refs(RefError::PurgePending { path })) => {
                    ApplyPurgeError::Pending { path }
                }
                other => ApplyPurgeError::Snapshot(other.without_take_over_option()),
            })?;
        let purged = self.start_purge(&found, actor, &allowed, tags, stop, pending, paths);
        match (purged, snapshot) {
            (Ok(purged), snapshot) => Ok(purged.map(|purged| Purged { snapshot, ..purged })),
            (Err(error), Some(snapshot)) => Err(ApplyPurgeError::AfterSnapshot {
                snapshot: Box::new(snapshot),
                source: Box::new(error),
            }),
            (Err(error), None) => Err(error),
        }
    }

    /// The purge after its snapshot: the lock, the plan, the format, the journal, and the steps.
    /// `planned` receives the paths of the plan as soon as it is made.
    #[allow(clippy::too_many_arguments)]
    fn start_purge(
        &self,
        blobs: &[BlobId],
        actor: &Actor,
        allowed: &Allowed,
        tags: TagPolicy,
        stop: Option<Stop>,
        pending: impl Fn(RefError) -> ApplyPurgeError,
        planned: &mut Vec<String>,
    ) -> Result<Option<Purged>, ApplyPurgeError> {
        let lock = self.refs_store().lock_purge(allowed).map_err(pending)?;
        let left = scratch_left(&self.metadata_dir());
        let (plan, planner) = self
            .plan_blobs(blobs, tags)
            .map_err(ApplyPurgeError::Plan)?;
        let paths = planner.paths();
        planned.clone_from(&paths);
        let start = |source| ApplyPurgeError::Start(source);
        let last = self
            .oplog()
            .numbers()
            .map_err(|error| start(PurgeFailure::Log(error)))?
            .into_iter()
            .max()
            .unwrap_or(0);
        let mut new = Vec::new();
        for object in planner.new_objects(&plan.rewrites) {
            let id = object.id();
            if !self
                .objects()
                .contains(&id)
                .map_err(|error| start(store(error)))?
            {
                new.push(id);
            }
        }
        new.sort();
        new.dedup();
        let dir = self.metadata_dir();
        raise_format(&dir, FORMAT_VERSION).map_err(|error| start(store(error)))?;
        let journal = Journal { plan, last, new };
        journal::write(&dir, &journal).map_err(|error| {
            if error.made() {
                ApplyPurgeError::Stopped {
                    step: PurgeStep::Journal,
                    entries: Vec::new(),
                    source: Box::new(PurgeFailure::Journal(error)),
                }
            } else {
                start(PurgeFailure::Journal(error))
            }
        })?;
        if stop == Some(Stop::Journal) {
            lock.leak();
            return Ok(None);
        }
        Ok(self
            .carry_out(&journal, actor, lock, stop)?
            .map(|entries| Purged {
                snapshot: None,
                plan: journal.plan,
                paths,
                entries,
                scratch_left: left,
            }))
    }

    /// [`resume_purge`](Self::resume_purge), which a test can stop at a step.
    pub(super) fn resume_purge_until(
        &self,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        stop: Option<Stop>,
    ) -> Result<Option<Purged>, ApplyPurgeError> {
        let (journal, lock) = self.take_over(actor, authorizer)?;
        // A purge that an older program started left an older format; the entries that the
        // resume writes are in the hash chain, so the format rises first, as for a new purge.
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(stopped(
            PurgeStep::Journal,
            &[],
            store,
        ))?;
        let left = scratch_left(&self.metadata_dir());
        Ok(self
            .carry_out(&journal, actor, lock, stop)?
            .map(|entries| Purged {
                snapshot: None,
                plan: journal.plan,
                paths: Vec::new(),
                entries,
                scratch_left: left,
            }))
    }

    /// Refuses an agent, reads the journal, asks the authorizer for `purge` with each of its
    /// blobs, takes the lock over, and reads the journal again under it. The journal under the
    /// lock is the one that is carried out, so if its blobs are others, the authorizer is asked
    /// for each of them as well; the lock is released on a refusal. `resume_purge` and
    /// `abort_purge` both call it. The second question runs under the lock, so an authorizer must
    /// not block.
    fn take_over(
        &self,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<(Journal, PurgeLock), ApplyPurgeError> {
        refuse_agent(actor).map_err(ApplyPurgeError::Plan)?;
        let dir = self.metadata_dir();
        let read = || match journal::read(&dir) {
            Ok(Some(journal)) => Ok(journal),
            Ok(None) => Err(ApplyPurgeError::NotPending {
                path: journal::path(&dir),
            }),
            Err(error) => Err(ApplyPurgeError::Unreadable(Box::new(error))),
        };
        let asked = read()?;
        let mut proof = None;
        for blob in &asked.plan.purged {
            proof = Some(
                self.authorize_purge(actor, authorizer, &blob.to_string())
                    .map_err(ApplyPurgeError::Plan)?,
            );
        }
        let allowed = proof.expect("a journal names at least one blob");
        let lock = self.refs_store().take_over_lock(&allowed).map_err(stopped(
            PurgeStep::Journal,
            &[],
            PurgeFailure::Refs,
        ))?;
        let journal = read()?;
        if journal.plan.purged != asked.plan.purged {
            // The lock is held already: this asks the authorizer again for the blobs that the
            // journal names, and the proof is not needed.
            for blob in &journal.plan.purged {
                let _ = self
                    .authorize_purge(actor, authorizer, &blob.to_string())
                    .map_err(ApplyPurgeError::Plan)?;
            }
        }
        Ok((journal, lock))
    }

    /// The error for the journal of a purge at `path` that was there before a command: past no
    /// return, with the numbers of its `purge` entries, if they are written, so that only
    /// `--resume` is named; [`ApplyPurgeError::Pending`] otherwise, also if the journal or the log
    /// cannot be read, as `--resume` and `--abort` then report what they find. It reads without
    /// the lock, for a message only.
    pub(super) fn pending_purge(&self, path: PathBuf) -> ApplyPurgeError {
        let written = journal::read(&self.metadata_dir())
            .ok()
            .flatten()
            .and_then(|journal| self.written_purge(&journal).ok())
            .unwrap_or_default();
        if written.is_empty() {
            ApplyPurgeError::Pending { path }
        } else {
            ApplyPurgeError::PastNoReturn {
                entries: written.iter().map(Entry::number).collect(),
            }
        }
    }

    /// The `purge` entries that the purge of the journal has written: those after the last entry
    /// that the journal recorded. The lock keeps every other writer out, so no other entry can
    /// come after it.
    fn written_purge(&self, journal: &Journal) -> Result<Vec<Entry>, OpLogError> {
        Ok(self
            .oplog()
            .entries()?
            .into_iter()
            .filter(|entry| {
                entry.number() > journal.last && matches!(entry.record(), Record::Purge(_))
            })
            .collect())
    }

    /// The steps from the new objects on (5 to 8 of ADR-014), with the lock that the purge holds.
    /// Every step can be repeated, so the same code finishes a purge that stopped. Returns the
    /// `purge` entries, or `None` if a test stopped it.
    fn carry_out(
        &self,
        journal: &Journal,
        actor: &Actor,
        lock: PurgeLock,
        stop: Option<Stop>,
    ) -> Result<Option<Vec<Entry>>, ApplyPurgeError> {
        let plan = &journal.plan;
        let mut written = self.written_purge(journal).map_err(stopped(
            PurgeStep::Objects,
            &[],
            PurgeFailure::Log,
        ))?;
        // A tag or a remote reference that was written since the plan, by hand or by a program
        // that does not know the lock, must not point to a commit that the purge deletes (ADR-014). This is checked
        // again on a resume, and before anything is written or deleted.
        self.check_tags_against(plan, &written)?;
        // The numbers of the `purge` entries that are written, for an error: once there is one,
        // only `--resume` can finish the purge.
        let numbers = |written: &[Entry]| written.iter().map(Entry::number).collect::<Vec<_>>();

        // Step 5: the new objects. Nothing is deleted before the entry, so the old ones are there
        // to make them again from.
        if written.is_empty() {
            self.write_new_objects(journal).map_err(stopped(
                PurgeStep::Objects,
                &[],
                |failure| failure,
            ))?;
        } else {
            for (_, new) in &plan.rewrites {
                let present = self.objects().contains(&new.object_id()).map_err(stopped(
                    PurgeStep::Objects,
                    &numbers(&written),
                    store,
                ))?;
                if !present {
                    return Err(ApplyPurgeError::Stopped {
                        step: PurgeStep::Objects,
                        entries: numbers(&written),
                        source: Box::new(PurgeFailure::Missing(*new)),
                    });
                }
            }
        }
        if stop == Some(Stop::Objects) {
            lock.leak();
            return Ok(None);
        }

        // Step 6: the pointers are checked, then the entry is written, then they move. A list of
        // stubs that stopped after a part is finished with the rest, without the count.
        let listed = |number: u64| {
            written.iter().any(|entry| match entry.record() {
                Record::Purge(purge) => purge.lists(number),
                _ => false,
            })
        };
        let missing: Vec<u64> = plan
            .entries
            .iter()
            .copied()
            .filter(|number| !listed(*number))
            .collect();
        let (commits, tags) = if written.is_empty() {
            (plan.rewrites.len() as u64, plan.tags.len() as u64)
        } else {
            (0, 0)
        };
        let step = || {
            let mut entries = Vec::new();
            if written.is_empty() || !missing.is_empty() {
                let purge = Purge::try_new(now(), actor.clone(), commits, &missing)
                    .and_then(|purge| purge.with_tags(tags))
                    .map_err(|error| {
                        EntryStep::Failed(Vec::new(), Box::new(PurgeFailure::Entry(error)))
                    })?;
                entries = self.append_purge(&lock, purge).map_err(|error| {
                    // An entry that is in the log although the call failed is written.
                    let made = match &error {
                        OpLogError::NotFlushed { entry, .. } => vec![entry.number()],
                        OpLogError::PurgeIncomplete { written, .. }
                        | OpLogError::PurgeNotFlushed { written, .. } => numbers(written),
                        // Every other error leaves no entry behind (see `FsOpLog::append`).
                        OpLogError::Io { .. }
                        | OpLogError::Corrupt { .. }
                        | OpLogError::WrongNumber { .. }
                        | OpLogError::Gap { .. }
                        | OpLogError::TipAhead { .. }
                        | OpLogError::BadTip { .. }
                        | OpLogError::TipMismatch { .. }
                        | OpLogError::ChainBroken { .. }
                        | OpLogError::UnchainedAfterChain { .. }
                        | OpLogError::TipMissing { .. }
                        | OpLogError::TipBehind { .. }
                        | OpLogError::Predecessor { .. }
                        | OpLogError::UnexpectedFile { .. }
                        | OpLogError::Missing { .. }
                        | OpLogError::Full
                        | OpLogError::Contended { .. }
                        | OpLogError::EntryTooLarge { .. }
                        | OpLogError::Entry(_)
                        | OpLogError::UnlistedStub { .. }
                        | OpLogError::NotListed { .. }
                        | OpLogError::NotAChange { .. } => Vec::new(),
                    };
                    EntryStep::Failed(made, Box::new(PurgeFailure::Log(error)))
                })?;
            }
            if stop == Some(Stop::Entry) {
                return Err(EntryStep::Halted);
            }
            Ok(entries)
        };
        let outcome = self
            .refs_store()
            .purge_moves(&lock, &journal.moves(), self.objects(), step)
            .map_err(stopped(
                PurgeStep::Entry,
                &numbers(&written),
                PurgeFailure::Refs,
            ))?;
        let entry_failed = |entries: Vec<u64>, source| ApplyPurgeError::Stopped {
            step: PurgeStep::Entry,
            entries,
            source,
        };
        match outcome {
            Logged::Moved(entries) => written.extend(entries),
            Logged::Unchanged => unreachable!("a purge runs its step even if no pointer moves"),
            Logged::StepFailed(EntryStep::Failed(made, source)) => {
                let mut entries = numbers(&written);
                entries.extend(made);
                return Err(entry_failed(entries, source));
            }
            Logged::StepFailed(EntryStep::Halted) => {
                lock.leak();
                return Ok(None);
            }
            Logged::MoveFailed(done, error)
            | Logged::NotFlushed(done, error)
            | Logged::PartlyMoved(done, error) => {
                written.extend(done);
                return Err(entry_failed(
                    numbers(&written),
                    Box::new(PurgeFailure::Refs(error)),
                ));
            }
        }
        if stop == Some(Stop::Moves) {
            lock.leak();
            return Ok(None);
        }
        let entries = numbers(&written);

        // Step 7: the stubs. The `purge` entries that list them are at hand, so the log is not
        // read again for each stub.
        for number in &plan.entries {
            self.oplog()
                .replace_with_stub_listed(*number, &written)
                .map_err(stopped(PurgeStep::Stubs, &entries, PurgeFailure::Log))?;
        }
        if stop == Some(Stop::Stubs) {
            lock.leak();
            return Ok(None);
        }

        // Step 8: the delete set, the commits first, then the trees, then the blobs, so that no
        // object that is left names one that is gone.
        let deleted = plan
            .commits
            .iter()
            .map(|commit| commit.object_id())
            .chain(plan.trees.iter().map(|tree| tree.object_id()))
            .chain(plan.blobs.iter().map(|blob| blob.object_id()))
            .chain(plan.purged.iter().map(|blob| blob.object_id()));
        for id in deleted {
            self.objects()
                .remove(&id)
                .map_err(stopped(PurgeStep::Delete, &entries, store))?;
        }
        // The cache of derived data can hold what the purge removed: it goes completely, with the
        // delete set and before the journal (ADR-017). A resume repeats it.
        let dir = self.metadata_dir();
        derived::remove_all(&dir)
            .map_err(|source| StoreError::Io {
                operation: "remove the cache of derived data",
                path: dir.join(derived::DERIVED_DIR),
                source,
            })
            .map_err(stopped(PurgeStep::Delete, &entries, store))?;
        if stop == Some(Stop::Delete) {
            lock.leak();
            return Ok(None);
        }
        self.remove_journal(&entries)?;
        drop(lock);
        Ok(Some(written))
    }

    /// Refuses the delete set of `plan` if a tag points to a commit that it rewrites and the plan
    /// does not move it, or if a remote reference points to a commit that it rewrites or only
    /// deletes. Both are read again under the
    /// lock, because the plan may be older than a tag or a remote reference (a resume, or a file
    /// that was written by hand).
    fn check_tags_against(
        &self,
        plan: &PurgePlan,
        written: &[Entry],
    ) -> Result<(), ApplyPurgeError> {
        let entries: Vec<u64> = written.iter().map(Entry::number).collect();
        let tags = self.refs().tags().map_err(stopped(
            PurgeStep::Objects,
            &entries,
            PurgeFailure::Refs,
        ))?;
        let remotes = self.refs().remote_refs().map_err(stopped(
            PurgeStep::Objects,
            &entries,
            PurgeFailure::Refs,
        ))?;
        let rewritten: HashSet<CommitId> = plan.rewrites.iter().map(|(old, _)| *old).collect();
        // A tag that the journal moves is the person's decision; any other is refused.
        let moving: Vec<_> = plan.tags.iter().map(|(name, _)| name.clone()).collect();
        // A plan made now counts a remote reference as a root, so its commit is kept or
        // rewritten and is never a leftover. A reference that is younger than the plan may name
        // a commit that the plan only deletes, a leftover that nothing reached then.
        let removed: HashSet<CommitId> = rewritten.iter().chain(&plan.commits).copied().collect();
        check_tags(&tags, &rewritten, &moving)
            .and_then(|()| check_remotes(&remotes, &removed))
            .map_err(|error| ApplyPurgeError::Stopped {
                step: PurgeStep::Objects,
                entries,
                source: Box::new(PurgeFailure::Plan(Box::new(error))),
            })
    }

    /// Removes the journal: the last step of a purge (`entries` are its `purge` entries) and of
    /// an abort (no entries). The error is that of [`not_removed`].
    fn remove_journal(&self, entries: &[u64]) -> Result<(), ApplyPurgeError> {
        journal::remove(&self.metadata_dir()).map_err(|error| not_removed(entries, error))
    }

    /// Makes the new trees and commits again from the old ones, checks that they are the ones
    /// that the journal names, and writes them.
    fn write_new_objects(&self, journal: &Journal) -> Result<(), PurgeFailure> {
        let plan = &journal.plan;
        let mut planner = Planner::with_blobs(self.objects(), &plan.purged);
        for (old, expected) in &plan.rewrites {
            planner
                .commit(*old)
                .map_err(|error| PurgeFailure::Plan(Box::new(error)))?;
            let found = planner.commits[old];
            if found != *expected {
                return Err(PurgeFailure::Mismatch {
                    old: *old,
                    expected: *expected,
                    found,
                });
            }
        }
        // The objects are flushed together, so that the directories above them are flushed once
        // and not once per object (ADR-007).
        let batch = self.objects().batch();
        for object in planner.new_objects(&plan.rewrites) {
            object.put(&batch).map_err(store)?;
        }
        batch.finish().map_err(store)
    }
}

fn store(error: StoreError) -> PurgeFailure {
    PurgeFailure::Store(Box::new(error))
}

/// Maps the error of a step to [`ApplyPurgeError::Stopped`], with the numbers of the `purge`
/// entries that are written.
fn stopped<E>(
    step: PurgeStep,
    entries: &[u64],
    failure: impl FnOnce(E) -> PurgeFailure,
) -> impl FnOnce(E) -> ApplyPurgeError {
    let entries = entries.to_vec();
    move |error| ApplyPurgeError::Stopped {
        step,
        entries,
        source: Box::new(failure(error)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::io;

    use super::*;
    use crate::object::{Blob, Kind, Tree};
    use crate::oplog::{check_stubs, OperationName};
    use crate::refs::{encode_branch, BranchName, Head};
    use crate::repository::snapshot::pause::Stage;
    use crate::repository::{InitOptions, RestoreError, Restored, UpdateError};
    use crate::testutil::TempDir;
    use crate::{AllowAll, Decision};

    struct DenyAll;

    impl Authorizer for DenyAll {
        fn authorize(&self, _actor: &Actor, _operation: &OperationName, _target: &str) -> Decision {
            Decision::Deny
        }
    }

    const SECRET: &str = "key=hunter2";

    fn actor() -> Actor {
        Actor::human("daniel").unwrap()
    }

    fn agent() -> Actor {
        Actor::agent("bot", "model", "session", "daniel").unwrap()
    }

    fn secret() -> ObjectId {
        Blob::new(SECRET).id().object_id()
    }

    fn repository(dir: &TempDir) -> Repository {
        Repository::init(dir.path(), &InitOptions::default(), &actor(), &AllowAll).unwrap()
    }

    fn write(dir: &TempDir, path: &str, content: &str) {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn track(repository: &Repository, paths: &[&str]) {
        let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
        repository.track(&paths, &actor(), &AllowAll).unwrap();
    }

    fn commit(repository: &Repository, message: &str) -> CommitId {
        repository
            .commit(message, &actor(), &AllowAll)
            .unwrap()
            .commit
    }

    /// `a.txt` committed as "first", the secret in `config/key` committed as "second", and a
    /// change of `a.txt` committed as "third".
    fn history(dir: &TempDir, repository: &Repository) -> [CommitId; 3] {
        write(dir, "a.txt", "one");
        track(repository, &["a.txt"]);
        let first = commit(repository, "first");
        write(dir, "config/key", SECRET);
        track(repository, &["config/key"]);
        let second = commit(repository, "second");
        write(dir, "a.txt", "two");
        let third = commit(repository, "third");
        [first, second, third]
    }

    #[test]
    fn a_purge_makes_a_stub_of_a_check_that_names_a_rewritten_commit() {
        use crate::oplog::{CheckEntry, CheckResult};
        use crate::protocol::statement::{Body, Checked, Statement};
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        let checked = Checked::try_new(None, second, None, CheckResult::Pass).unwrap();
        let hash = repository
            .statement_set()
            .put(&Statement::unsigned(Body::Check(checked)))
            .unwrap();
        let named =
            CheckEntry::new(1, actor(), second, None, CheckResult::Pass).with_statement(hash);
        let number = repository.oplog().append_check(&named).unwrap().number();
        assert_eq!(repository.checks().unwrap().len(), 1);
        let purged = apply(&repository);
        assert!(purged.plan().entries().contains(&number));
        assert_purged(&dir, &repository, &purged);
        assert!(
            repository.checks().unwrap().is_empty(),
            "the stub is no check"
        );
        let entries = repository
            .oplog()
            .verify()
            .expect("the chain holds over the stub");
        // The statement stays in the set and counts for nothing: no entry names it any more
        // (ADR-025 leaves open what a purge does with it).
        let verified = repository.verify_statements(&entries, None).unwrap();
        assert_eq!((verified.statements, verified.unnamed), (1, 1));
        let _ = first;
    }

    #[test]
    fn a_purge_makes_a_stub_of_the_opening_of_an_ended_pull_request() {
        use crate::oplog::PullEntry;
        use crate::protocol::statement::{Body, Closing, Opening, Statement};
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        let branch = BranchName::try_new("feature").unwrap();
        let set = repository.statement_set();
        let opening = Opening::try_new(None, branch.clone(), second, Vec::new(), None).unwrap();
        let opening = set
            .put(&Statement::unsigned(Body::Opening(opening)))
            .unwrap();
        let open = PullEntry::open(1, actor(), branch, second, vec![], None)
            .unwrap()
            .with_statement(opening)
            .unwrap();
        let number = repository.oplog().append_pull(&open).unwrap().number();
        let closing = set
            .put(&Statement::unsigned(Body::Closing(Closing::new(
                None, opening,
            ))))
            .unwrap();
        let close = PullEntry::close(2, actor(), number)
            .unwrap()
            .with_statement(closing)
            .unwrap();
        repository.oplog().append_pull(&close).unwrap();
        assert_eq!(repository.pull_requests(None).unwrap().len(), 1);
        let purged = apply(&repository);
        assert!(purged.plan().entries().contains(&number));
        assert_purged(&dir, &repository, &purged);
        // The closing names no commit and stays; without its opening it tells of nothing.
        assert!(repository.pull_requests(None).unwrap().is_empty());
        let entries = repository
            .oplog()
            .verify()
            .expect("the chain holds over the stub");
        // The closing still names its statement, and that it names a purged opening is no
        // damage; the statement of the opening is in the set and no entry names it.
        let verified = repository.verify_statements(&entries, None).unwrap();
        assert_eq!((verified.statements, verified.unnamed), (2, 1));
    }

    fn ids(repository: &Repository) -> BTreeSet<ObjectId> {
        repository.objects().ids().unwrap().into_iter().collect()
    }

    fn apply(repository: &Repository) -> Purged {
        repository
            .apply_purge(secret(), &actor(), &AllowAll)
            .unwrap()
    }

    fn stop_at(repository: &Repository, stop: Stop) {
        let stopped = repository
            .apply_purge_until(secret(), &actor(), &AllowAll, Some(stop))
            .unwrap();
        assert!(stopped.is_none());
    }

    fn format(dir: &TempDir) -> String {
        fs::read_to_string(dir.path().join(".stemma").join("format")).unwrap()
    }

    /// Sets the format back to version 2, as a repository from before the purge and the chain
    /// has it, so that a test sees whether something moves it.
    fn old_format(dir: &TempDir) {
        fs::write(dir.path().join(".stemma/format"), "stemma-repository 2\n").unwrap();
    }

    fn journal_exists(dir: &TempDir) -> bool {
        dir.path().join(".stemma").join("purge-pending").exists()
    }

    fn lock_exists(dir: &TempDir) -> bool {
        dir.path().join(".stemma").join("refs.lock").exists()
    }

    /// What every finished purge leaves: no tree in the store names the blob, and the blob, the
    /// old commits, and the old trees are gone; every entry that is kept names only commits that
    /// exist; the entries of the plan are stubs; the numbering has no gap; the pointers have the
    /// values after the purge; the journal and the lock are gone, and the format is 4.
    fn assert_purged(dir: &TempDir, repository: &Repository, purged: &Purged) {
        let store = repository.objects();
        let plan = purged.plan();
        assert!(!store.contains(&secret()).unwrap(), "the blob is gone");
        for commit in plan.deleted_commits() {
            assert!(!store.contains(&commit.object_id()).unwrap());
        }
        for tree in plan.deleted_trees() {
            assert!(!store.contains(&tree.object_id()).unwrap());
        }
        for blob in plan.deleted_blobs() {
            assert!(!store.contains(&blob.object_id()).unwrap());
        }
        for id in ids(repository) {
            if store.kind_of(&id).unwrap() == Some(Kind::Tree) {
                let raw = store.get(&id).unwrap().unwrap();
                let tree = Tree::parse(raw.body()).unwrap();
                assert!(tree.entries().iter().all(|entry| entry.id() != secret()));
            }
        }
        let entries = repository.oplog().entries().unwrap();
        check_stubs(&entries).unwrap();
        let numbers: Vec<u64> = entries.iter().map(Entry::number).collect();
        let expected: Vec<u64> = (1..=entries.len() as u64).collect();
        assert_eq!(numbers, expected, "no gap");
        for entry in &entries {
            for commit in entry.commits() {
                assert!(store.contains(&commit.object_id()).unwrap(), "{commit}");
            }
        }
        for number in plan.entries() {
            let entry = repository.oplog().read(*number).unwrap();
            assert!(matches!(entry.record(), Record::Stub(_)), "{number}");
        }
        let purges: Vec<&Entry> = entries
            .iter()
            .filter(|entry| matches!(entry.record(), Record::Purge(_)))
            .collect();
        assert!(!purges.is_empty());
        if let Some(moved) = plan.working_copy("main") {
            assert_eq!(
                repository.refs().working_copy().unwrap(),
                *moved.after().unwrap()
            );
        }
        for (name, moved) in plan.branches() {
            assert_eq!(
                repository.refs().branch(name).unwrap(),
                moved.after().copied()
            );
        }
        assert!(!journal_exists(dir));
        assert!(!lock_exists(dir));
        assert_eq!(format(dir), "stemma-repository 28\n");
    }

    #[test]
    fn a_purge_removes_the_blob_from_the_history_and_the_log() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, third] = history(&dir, &repository);
        let before = repository.oplog().entries().unwrap().len() as u64;
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
        assert_eq!(purged.snapshot(), None, "nothing changed since the commit");
        assert!(repository.objects().contains(&first.object_id()).unwrap());
        assert!(!repository.objects().contains(&second.object_id()).unwrap());
        assert!(!repository.objects().contains(&third.object_id()).unwrap());
        let [entry] = purged.entries() else {
            panic!("one entry, got {:?}", purged.entries());
        };
        assert_eq!(entry.number(), before + 1);
        let Record::Purge(purge) = entry.record() else {
            panic!("a purge entry");
        };
        assert_eq!(purge.commits(), purged.plan().rewrites().len() as u64);
        assert!(purged.plan().entries().iter().all(|n| purge.lists(*n)));
        // The new commits keep the messages and the file outside the secret.
        let main = BranchName::try_new("main").unwrap();
        let tip = repository.refs().branch(&main).unwrap().unwrap();
        let tip = super::super::super::snapshot::read_commit(repository.objects(), tip).unwrap();
        assert_eq!(tip.message(), "third");
        // The directory is not touched: the file stays, untracked, and the purge names it.
        assert!(dir.path().join("config").join("key").exists());
        assert_eq!(purged.paths(), ["config/key"]);
    }

    #[test]
    fn a_purge_removes_the_cache_of_derived_data() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, _, third] = history(&dir, &repository);
        let blame = repository.blame(third, "config/key").unwrap();
        assert_eq!(blame.lines().len(), 1);
        let cache = dir.path().join(".stemma").join(derived::DERIVED_DIR);
        assert!(cache.exists(), "the blame stored its entries");
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
        assert!(!cache.exists(), "the purge removed the cache");
    }

    #[test]
    fn a_purge_that_cannot_remove_the_cache_stops_and_a_resume_removes_it() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, _, third] = history(&dir, &repository);
        repository.blame(third, "config/key").unwrap();
        let cache = dir.path().join(".stemma").join(derived::DERIVED_DIR);
        let error = {
            let _denied = crate::fault::deny_writes_in(&cache);
            repository
                .apply_purge(secret(), &actor(), &AllowAll)
                .unwrap_err()
        };
        assert!(
            matches!(
                error,
                ApplyPurgeError::Stopped {
                    step: PurgeStep::Delete,
                    ..
                }
            ),
            "{error}"
        );
        assert!(journal_exists(&dir));
        assert!(cache.exists());
        repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert!(!journal_exists(&dir));
        assert!(!cache.exists());
    }

    #[test]
    fn a_purge_removes_the_scratch_that_a_failed_write_left_in_tmp() {
        // A write that failed can leave the secret in `tmp/` (ADR-014). The purge holds the lock,
        // so the file is nobody's, and it is removed with the rest of the scratch (ADR-011).
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let scratch = dir.path().join(".stemma").join("tmp").join("1-0-stale");
        fs::write(&scratch, b"the secret").unwrap();
        let purged = apply(&repository);
        assert!(!scratch.exists());
        assert_eq!(purged.scratch_left(), &[] as &[std::path::PathBuf]);
    }

    #[test]
    fn a_resume_removes_the_scratch_and_names_none_when_all_is_gone() {
        // The resume takes the lock over and removes the scratch, as the start of a purge does. A
        // directory in `tmp/` is no scratch of a writer: it stays and is not named.
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Entry);
        let tmp = dir.path().join(".stemma").join("tmp");
        fs::write(tmp.join("1-0-stale"), b"the secret").unwrap();
        fs::create_dir(tmp.join("kept")).unwrap();
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_eq!(purged.scratch_left(), &[] as &[std::path::PathBuf]);
        assert!(!tmp.join("1-0-stale").exists());
        assert!(tmp.join("kept").is_dir());
    }

    #[test]
    fn a_stub_and_the_purge_entry_refuse_a_restore() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let purged = apply(&repository);
        let stub = purged.plan().entries()[0];
        let error = repository
            .restore(stub, true, &actor(), &AllowAll)
            .unwrap_err();
        assert!(matches!(error, RestoreError::Purged { .. }), "{error:?}");
        let entry = purged.entries()[0].number();
        let error = repository
            .restore(entry, true, &actor(), &AllowAll)
            .unwrap_err();
        assert!(matches!(error, RestoreError::IsPurge { .. }), "{error:?}");
    }

    #[test]
    fn a_blob_in_no_commit_is_deleted_with_an_entry_of_its_own() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        repository.objects().put_blob(&Blob::new(SECRET)).unwrap();
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
        let Record::Purge(purge) = purged.entries()[0].record() else {
            panic!("a purge entry");
        };
        assert_eq!(purge.commits(), 0);
        assert!(purge.stubs().is_empty());
    }

    #[test]
    fn no_object_keeps_a_copy_of_the_secret_in_the_text_of_a_conflict() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, ..] = history(&dir, &repository);
        let view = shown_secret_conflict(&repository, first);
        let store = repository.objects();
        assert!(holders(&repository).len() > 1, "the text is stored");

        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
        assert!(!store.contains(&view.object_id()).unwrap());
        assert_eq!(
            holders(&repository),
            Vec::<ObjectId>::new(),
            "no object holds the secret"
        );
    }

    #[test]
    fn a_resume_deletes_the_text_of_a_conflict_after_a_crash() {
        for stop in [Stop::Journal, Stop::Stubs, Stop::Delete] {
            let dir = TempDir::new();
            let repository = repository(&dir);
            let [first, ..] = history(&dir, &repository);
            let view = shown_secret_conflict(&repository, first);
            stop_at(&repository, stop);
            let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
            assert_purged(&dir, &repository, &purged);
            let store = repository.objects();
            assert!(!store.contains(&view.object_id()).unwrap(), "{stop:?}");
            assert_eq!(
                holders(&repository),
                Vec::<ObjectId>::new(),
                "{stop:?}: no object holds the secret"
            );
        }
    }

    /// Stores a branch on a `commit2` whose sides hold the secret and other texts, and shows its
    /// view, which stores the text with markers. Returns the root tree of the view.
    fn shown_secret_conflict(repository: &Repository, first: CommitId) -> crate::object::TreeId {
        use crate::change::ChangeId;
        use crate::conflict::Merge;
        use crate::object::{Commit2, FileMode, TreeEntry};
        use crate::repository::conflicted;

        let store = repository.objects();
        let tree = |content: &str| {
            let blob = store.put_blob(&Blob::new(content)).unwrap();
            let entry = TreeEntry::file("key", FileMode::File, blob).unwrap();
            store
                .put_tree(&Tree::try_new(vec![entry]).unwrap())
                .unwrap()
        };
        let sum = Merge::try_from_terms(vec![tree(SECRET), tree("base"), tree("other")]).unwrap();
        let commit = Commit2::try_new(
            sum.terms().to_vec(),
            vec![first],
            ChangeId::generate().unwrap(),
            actor(),
            8,
            "conflict",
        )
        .unwrap();
        let commit = store.put_raw(Kind::Commit2, &commit.encode()).unwrap();
        repository
            .create_branch(
                &OperationName::try_new("branch").unwrap(),
                &BranchName::try_new("conflict").unwrap(),
                commit,
                &actor(),
                &AllowAll,
            )
            .unwrap();
        // Showing the conflict stores the text with markers, which holds every side.
        conflicted::view(store, &sum).unwrap().tree
    }

    /// Stores `one` (a tree with the secret), `two` (the same without it, otherwise the same
    /// commit, so that the purge rewrites `one` to `two`), and an unrelated root `other`.
    fn twin_parents(
        repository: &Repository,
    ) -> (CommitId, CommitId, CommitId, crate::object::TreeId) {
        use crate::change::ChangeId;
        use crate::object::{Commit, FileMode, TreeEntry};

        let store = repository.objects();
        let file = |name: &str, content: &str| {
            TreeEntry::file(name, FileMode::File, Blob::new(content).id()).unwrap()
        };
        let put_tree = |entries: Vec<TreeEntry>| store.put_tree(&Tree::try_new(entries).unwrap());
        for content in [SECRET, "one", "other"] {
            store.put_blob(&Blob::new(content)).unwrap();
        }
        let with = put_tree(vec![file("a.txt", "one"), file("key", SECRET)]).unwrap();
        let without = put_tree(vec![file("a.txt", "one")]).unwrap();
        let unrelated = put_tree(vec![file("b.txt", "other")]).unwrap();
        let change = ChangeId::generate().unwrap();
        let root = |tree, change, message: &str| {
            Commit::try_new(tree, vec![], change, actor(), 5, message).unwrap()
        };
        let one = store.put_commit(&root(with, change, "p")).unwrap();
        let two = store.put_commit(&root(without, change, "p")).unwrap();
        let other = store
            .put_commit(&root(unrelated, ChangeId::generate().unwrap(), "o"))
            .unwrap();
        (one, two, other, without)
    }

    fn branch_at(repository: &Repository, name: &str, commit: ObjectId) {
        repository
            .create_branch(
                &OperationName::try_new("branch").unwrap(),
                &BranchName::try_new(name).unwrap(),
                commit,
                &actor(),
                &AllowAll,
            )
            .unwrap();
    }

    fn branch_tip(repository: &Repository, name: &str) -> crate::conflict::AnyCommit {
        let tip = repository
            .refs()
            .branch(&BranchName::try_new(name).unwrap())
            .unwrap()
            .unwrap();
        super::super::super::snapshot::read_any_commit(repository.objects(), tip).unwrap()
    }

    #[test]
    fn a_merge_whose_parents_become_one_is_purged_with_the_parent_once_in_its_place() {
        use crate::change::ChangeId;
        use crate::object::Commit;

        let dir = TempDir::new();
        let repository = repository(&dir);
        let (one, two, other, without) = twin_parents(&repository);
        let merge = Commit::try_new(
            without,
            vec![one, other, two],
            ChangeId::generate().unwrap(),
            actor(),
            6,
            "merge",
        )
        .unwrap();
        let merge = repository.objects().put_commit(&merge).unwrap();
        branch_at(&repository, "merge", merge.object_id());

        let purged = apply(&repository);

        let tip = branch_tip(&repository, "merge");
        assert_eq!(tip.message(), "merge");
        // `one` is rewritten to `two`, which takes the first place; `other` follows.
        assert_eq!(tip.parents(), [two, other]);
        let store = repository.objects();
        assert!(store.contains(&two.object_id()).unwrap());
        assert!(store.contains(&other.object_id()).unwrap());
        for old in [one, merge] {
            assert!(!store.contains(&old.object_id()).unwrap(), "{old}");
        }
        assert!(holders(&repository).is_empty());
        assert!(purged.plan().deleted_commits().contains(&one));
        assert!(!purged.plan().deleted_commits().contains(&two));
    }

    #[test]
    fn a_tag_on_a_merge_whose_parents_become_one_follows_the_rewritten_merge() {
        use crate::change::ChangeId;
        use crate::object::Commit;

        let dir = TempDir::new();
        let repository = repository(&dir);
        let (one, two, other, without) = twin_parents(&repository);
        let merge = Commit::try_new(
            without,
            vec![one, other, two],
            ChangeId::generate().unwrap(),
            actor(),
            6,
            "merge",
        )
        .unwrap();
        let merge = repository.objects().put_commit(&merge).unwrap();
        branch_at(&repository, "merge", merge.object_id());
        tag(&dir, &repository, "v1", merge);

        let purged = move_tags(&repository);

        let name = crate::refs::BranchName::try_new("v1").unwrap();
        let moved = repository.refs().tag(&name).unwrap().unwrap();
        assert_ne!(moved, merge);
        let branch = BranchName::try_new("merge").unwrap();
        assert_eq!(repository.refs().branch(&branch).unwrap(), Some(moved));
        assert!(repository.objects().contains(&moved.object_id()).unwrap());
        assert!(!repository.objects().contains(&merge.object_id()).unwrap());
        assert!(repository.verify_refs().unwrap().is_empty());
        assert!(purged.plan().tags().iter().any(|(n, _)| n == &name));
    }

    #[test]
    fn a_conflict_whose_parents_become_one_is_purged_and_stays_a_conflict() {
        use crate::change::ChangeId;
        use crate::conflict::AnyCommit;
        use crate::object::{Commit2, FileMode, TreeEntry};

        let dir = TempDir::new();
        let repository = repository(&dir);
        let (one, two, _, without) = twin_parents(&repository);
        let store = repository.objects();
        let tree = |content: &str| {
            let blob = store.put_blob(&Blob::new(content)).unwrap();
            let entry = TreeEntry::file("c.txt", FileMode::File, blob).unwrap();
            store
                .put_tree(&Tree::try_new(vec![entry]).unwrap())
                .unwrap()
        };
        let conflict = Commit2::try_new(
            vec![without, tree("base"), tree("side")],
            vec![one, two],
            ChangeId::generate().unwrap(),
            actor(),
            6,
            "conflict",
        )
        .unwrap();
        let conflict = store.put_raw(Kind::Commit2, &conflict.encode()).unwrap();
        branch_at(&repository, "conflict", conflict);

        apply(&repository);

        let AnyCommit::Commit2(tip) = branch_tip(&repository, "conflict") else {
            panic!("a conflict stays a conflict");
        };
        assert_eq!(tip.parents(), [two]);
        assert!(!repository.objects().contains(&one.object_id()).unwrap());
        assert!(holders(&repository).is_empty());
    }

    /// The blobs whose content holds the secret, the blob itself included.
    fn holders(repository: &Repository) -> Vec<ObjectId> {
        let store = repository.objects();
        ids(repository)
            .into_iter()
            .filter(|id| store.kind_of(id).unwrap() == Some(Kind::Blob))
            .filter(|id| {
                let raw = store.get(id).unwrap().unwrap();
                raw.body()
                    .windows(SECRET.len())
                    .any(|w| w == SECRET.as_bytes())
            })
            .collect()
    }

    #[test]
    fn an_agent_is_refused_and_nothing_is_written() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        old_format(&dir);
        let before = (ids(&repository), repository.oplog().numbers().unwrap());
        let error = repository
            .apply_purge(secret(), &agent(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::Plan(PurgeError::Agent)),
            "{error:?}"
        );
        assert!(!error.pending());
        assert_eq!(
            (ids(&repository), repository.oplog().numbers().unwrap()),
            before
        );
        assert_eq!(format(&dir), "stemma-repository 2\n");
    }

    /// Creates a tag directly in the store, without an entry in the operation log.
    fn tag(dir: &TempDir, repository: &Repository, name: &str, commit: CommitId) {
        use crate::refs::{FsRefStore, RefStore};
        FsRefStore::new(dir.path().join(".stemma"))
            .create_tag(
                &crate::refs::BranchName::try_new(name).unwrap(),
                commit,
                repository.objects(),
                &Allowed::granted(),
            )
            .unwrap();
    }

    #[test]
    fn a_purge_leaves_the_call_log_untouched() {
        use crate::calls::{Argument, Binding, CallOrigin, CallRecord, FsCallLog, ProcessId};
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let log = FsCallLog::new(repository.metadata_dir());
        let origin = CallOrigin {
            actor: Actor::agent("bot", "model", "session", "daniel").unwrap(),
            process: ProcessId::from_bytes([7; 16]),
            binding: Binding::Claim,
            worktree: None,
        };
        let record = CallRecord::new(
            &origin,
            1_767_000_000,
            OperationName::try_new("commit").unwrap(),
            vec![Argument::withheld("message").unwrap()],
            0,
            5,
            vec![4],
        )
        .unwrap();
        log.append(record).unwrap();
        let calls = repository.metadata_dir().join(crate::calls::DIR);
        let before = (
            log.entries().unwrap(),
            fs::read(calls.join("000000000001")).unwrap(),
        );
        repository
            .apply_purge(secret(), &actor(), &AllowAll)
            .unwrap();
        let after = (
            log.entries().unwrap(),
            fs::read(calls.join("000000000001")).unwrap(),
        );
        assert_eq!(before, after);
        assert!(log.start().unwrap().is_none());
    }

    #[test]
    fn a_tag_on_a_rewritten_commit_refuses_the_purge_and_changes_nothing() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        let error = repository
            .apply_purge(secret(), &actor(), &AllowAll)
            .unwrap_err();
        let refused = match &error {
            ApplyPurgeError::Plan(PurgeError::TaggedCommit { .. }) => true,
            ApplyPurgeError::AfterSnapshot { source, .. } => matches!(
                **source,
                ApplyPurgeError::Plan(PurgeError::TaggedCommit { .. })
            ),
            _ => false,
        };
        assert!(refused, "{error:?}");
        assert!(!error.pending());
        assert!(!journal_exists(&dir), "no journal was written");
        assert!(!lock_exists(&dir), "the lock is released");
        assert!(repository.objects().contains(&secret()).unwrap());
        let name = crate::refs::BranchName::try_new("v1").unwrap();
        assert_eq!(repository.refs().tag(&name).unwrap(), Some(second));
    }

    #[test]
    fn a_tag_on_a_commit_before_the_secret_lets_the_purge_through() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, ..] = history(&dir, &repository);
        tag(&dir, &repository, "v0", first);
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
        let name = crate::refs::BranchName::try_new("v0").unwrap();
        assert_eq!(repository.refs().tag(&name).unwrap(), Some(first));
        assert!(
            repository.verify_refs().unwrap().is_empty(),
            "verify is clean"
        );
    }

    fn move_tags(repository: &Repository) -> Purged {
        repository
            .apply_purge_with(secret(), &actor(), &AllowAll, TagPolicy::Move)
            .unwrap()
    }

    #[test]
    fn the_plan_lists_the_tags_that_move_only_when_the_person_asks_for_it() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v0", first);
        tag(&dir, &repository, "v1", second);
        let refused = repository
            .plan_purge(secret(), &actor(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(&refused, PurgeError::TaggedCommit { tags } if tags.len() == 1),
            "{refused:?}"
        );
        assert!(refused.to_string().contains("--move-tags"), "{refused}");
        let plan = repository
            .plan_purge_with(secret(), &actor(), &AllowAll, TagPolicy::Move)
            .unwrap();
        let [(name, moved)] = plan.tags() else {
            panic!("one tag moves: {:?}", plan.tags());
        };
        assert_eq!(name.as_str(), "v1", "v0 is before the secret and stays");
        assert_eq!(moved.before(), Some(&second));
        let rewritten = plan.rewrites().iter().find(|(old, _)| *old == second);
        assert_eq!(moved.after(), rewritten.map(|(_, new)| new));
    }

    #[test]
    fn a_purge_that_moves_the_tag_leaves_it_at_the_new_commit_and_counts_it() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v0", first);
        tag(&dir, &repository, "v1", second);
        let purged = move_tags(&repository);
        assert_purged(&dir, &repository, &purged);
        let new_second = purged
            .plan()
            .rewrites()
            .iter()
            .find(|(old, _)| *old == second)
            .map(|(_, new)| *new)
            .unwrap();
        let name = |text| crate::refs::BranchName::try_new(text).unwrap();
        assert_eq!(
            repository.refs().tag(&name("v1")).unwrap(),
            Some(new_second)
        );
        assert_eq!(repository.refs().tag(&name("v0")).unwrap(), Some(first));
        assert!(!repository.objects().contains(&second.object_id()).unwrap());
        let counted: Vec<u64> = purged
            .entries()
            .iter()
            .map(|entry| match entry.record() {
                Record::Purge(purge) => purge.tags(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(counted, [1]);
        assert!(
            repository.verify_refs().unwrap().is_empty(),
            "verify is clean"
        );
        assert_eq!(format(&dir), "stemma-repository 28\n");
    }

    #[test]
    fn a_purge_that_stopped_after_its_entry_moves_the_tags_on_resume() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        let stopped = repository
            .apply_purge_policy_until(
                secret(),
                &actor(),
                &AllowAll,
                TagPolicy::Move,
                Some(Stop::Entry),
            )
            .unwrap();
        assert!(stopped.is_none());
        let name = crate::refs::BranchName::try_new("v1").unwrap();
        assert_eq!(
            repository.refs().tag(&name).unwrap(),
            Some(second),
            "the tag has not moved yet"
        );
        // The journal names the tag, so the resume needs no policy and the check of the tags
        // under the lock accepts it.
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        let now = repository.refs().tag(&name).unwrap().unwrap();
        assert_ne!(now, second);
        assert!(repository.objects().contains(&now.object_id()).unwrap());
        assert!(!journal_exists(&dir));
        assert!(!lock_exists(&dir));
        assert_eq!(purged.plan().tags().len(), 1);
        assert!(repository.verify_refs().unwrap().is_empty());
    }

    #[test]
    fn a_tag_that_the_journal_does_not_move_still_stops_the_resume() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        stop_at_with_tags(&repository, Stop::Journal);
        // Another tag appears at the same commit after the plan, by a program that ignores the
        // lock: the person decided on `v1` only.
        fs::write(
            dir.path().join(".stemma/refs/tags/v2"),
            format!("{second}\n"),
        )
        .unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("v2") && !text.contains("tag `v1`"), "{text}");
        assert!(repository.objects().contains(&second.object_id()).unwrap());
    }

    #[test]
    fn a_journalled_tag_that_was_set_elsewhere_is_stale_and_nothing_is_deleted() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        stop_at_with_tags(&repository, Stop::Journal);
        // The tag is set to a third commit by a program that ignores the lock.
        fs::write(
            dir.path().join(".stemma/refs/tags/v1"),
            format!("{first}\n"),
        )
        .unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(error.to_string().contains("v1"), "{error}");
        assert!(repository.objects().contains(&second.object_id()).unwrap());
        assert!(repository.objects().contains(&secret()).unwrap());
        // A tag that is gone is stale as well.
        fs::remove_file(dir.path().join(".stemma/refs/tags/v1")).unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(error.to_string().contains("v1"), "{error}");
        assert!(repository.objects().contains(&secret()).unwrap());
    }

    #[test]
    fn a_journalled_tag_that_is_at_its_new_value_is_skipped_on_resume() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        stop_at_with_tags(&repository, Stop::Journal);
        // Read the new value from the journal.
        let journal = fs::read_to_string(dir.path().join(".stemma/purge-pending")).unwrap();
        let line = journal.lines().find(|l| l.starts_with("tag v1 ")).unwrap();
        let new = line.rsplit(' ').next().unwrap();
        fs::write(dir.path().join(".stemma/refs/tags/v1"), format!("{new}\n")).unwrap();
        repository.resume_purge(&actor(), &AllowAll).unwrap();
        let name = crate::refs::BranchName::try_new("v1").unwrap();
        let now = repository.refs().tag(&name).unwrap().unwrap();
        assert_eq!(now.to_string(), new);
        assert!(repository.objects().contains(&now.object_id()).unwrap());
    }

    fn journal_new_value(dir: &TempDir, tag: &str) -> String {
        let journal = fs::read_to_string(dir.path().join(".stemma/purge-pending")).unwrap();
        let prefix = format!("tag {tag} ");
        let line = journal.lines().find(|l| l.starts_with(&prefix)).unwrap();
        line.rsplit(' ').next().unwrap().to_string()
    }

    #[test]
    fn two_tags_on_one_commit_both_move_and_are_counted_as_two() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        tag(&dir, &repository, "v2", second);
        let purged = move_tags(&repository);
        let new_second = purged
            .plan()
            .rewrites()
            .iter()
            .find(|(old, _)| *old == second)
            .map(|(_, new)| *new)
            .unwrap();
        let name = |text| crate::refs::BranchName::try_new(text).unwrap();
        for text in ["v1", "v2"] {
            assert_eq!(
                repository.refs().tag(&name(text)).unwrap(),
                Some(new_second)
            );
        }
        let counted: Vec<u64> = purged
            .entries()
            .iter()
            .map(|entry| match entry.record() {
                Record::Purge(purge) => purge.tags(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(counted, [2]);
        assert!(repository.verify_refs().unwrap().is_empty());
    }

    #[test]
    fn a_resume_finishes_when_only_one_of_two_tags_was_moved() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        tag(&dir, &repository, "v2", second);
        stop_at_with_tags(&repository, Stop::Journal);
        // A crash between the two tag writes: v1 has its new value, v2 still the old one.
        let new = journal_new_value(&dir, "v1");
        fs::write(dir.path().join(".stemma/refs/tags/v1"), format!("{new}\n")).unwrap();
        repository.resume_purge(&actor(), &AllowAll).unwrap();
        let name = |text| crate::refs::BranchName::try_new(text).unwrap();
        let v1 = repository.refs().tag(&name("v1")).unwrap().unwrap();
        let v2 = repository.refs().tag(&name("v2")).unwrap().unwrap();
        assert_eq!(v1, v2);
        assert_ne!(v1, second);
        assert!(repository.objects().contains(&v1.object_id()).unwrap());
        assert!(repository.verify_refs().unwrap().is_empty());
    }

    #[test]
    fn a_journalled_tag_moved_by_hand_after_the_entry_stops_the_resume_and_the_abort() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        stop_at_with_tags(&repository, Stop::Entry);
        fs::write(
            dir.path().join(".stemma/refs/tags/v1"),
            format!("{first}\n"),
        )
        .unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                ApplyPurgeError::Stopped { source, .. }
                    if matches!(&**source, PurgeFailure::Refs(RefError::PurgeStale { .. }))
            ),
            "{error:?}"
        );
        let error = repository.abort_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::PastNoReturn { .. }),
            "{error:?}"
        );
        // Restoring the old value (the journal still has it) lets the purge finish.
        fs::write(
            dir.path().join(".stemma/refs/tags/v1"),
            format!("{second}\n"),
        )
        .unwrap();
        repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert!(!journal_exists(&dir));
    }

    #[test]
    fn an_abort_leaves_the_tag_and_a_later_purge_without_the_option_is_refused() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        tag(&dir, &repository, "v1", second);
        stop_at_with_tags(&repository, Stop::Journal);
        repository.abort_purge(&actor(), &AllowAll).unwrap();
        let name = crate::refs::BranchName::try_new("v1").unwrap();
        assert_eq!(repository.refs().tag(&name).unwrap(), Some(second));
        assert!(!journal_exists(&dir) && !lock_exists(&dir));
        let error = repository
            .plan_purge(secret(), &actor(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(error, PurgeError::TaggedCommit { .. }),
            "{error:?}"
        );

        // After the entry there is no way back, and the resume still moves the tag.
        stop_at_with_tags(&repository, Stop::Entry);
        let error = repository.abort_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::PastNoReturn { .. }),
            "{error:?}"
        );
        repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_ne!(repository.refs().tag(&name).unwrap(), Some(second));
    }

    fn stop_at_with_tags(repository: &Repository, stop: Stop) {
        let stopped = repository
            .apply_purge_policy_until(secret(), &actor(), &AllowAll, TagPolicy::Move, Some(stop))
            .unwrap();
        assert!(stopped.is_none());
    }

    #[test]
    fn a_remote_reference_written_after_the_journal_stops_the_resume_before_any_delete() {
        use crate::testutil::write_remote_ref;
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        // A program that does not know the lock writes the remote reference.
        write_remote_ref(&repository.metadata_dir(), "origin/heads/main", second);
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        match &error {
            ApplyPurgeError::Stopped { source, .. } => assert!(
                matches!(&**source, PurgeFailure::Plan(plan)
                    if matches!(**plan, PurgeError::RemoteReference { .. })),
                "{error:?}"
            ),
            other => panic!("expected a stopped purge, got {other:?}"),
        }
        assert!(repository.objects().contains(&secret()).unwrap());
        assert!(
            journal_exists(&dir),
            "the journal stays, so the purge can be aborted"
        );
        // With the remote reference gone, the resume finishes the purge.
        fs::remove_file(dir.path().join(".stemma/refs/remotes/origin/heads/main")).unwrap();
        repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert!(!journal_exists(&dir));
    }

    /// A commit with the tree of `like` and the parent `parent`, which no pointer reaches.
    fn loose_commit(repository: &Repository, like: CommitId, parent: CommitId) -> CommitId {
        let store = repository.objects();
        let raw = store.get(&like.object_id()).unwrap().unwrap();
        let tree = crate::object::Commit::parse(raw.body()).unwrap().tree();
        let commit = crate::object::Commit::try_new(
            tree,
            vec![parent],
            crate::change::ChangeId::generate().unwrap(),
            actor(),
            7,
            "loose",
        )
        .unwrap();
        store.put_commit(&commit).unwrap()
    }

    #[test]
    fn a_purge_leaves_a_remote_reference_on_a_clean_commit_and_what_it_reaches() {
        use crate::testutil::write_remote_ref;
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, ..] = history(&dir, &repository);
        // A commit that only a remote reference reaches, as a fetch leaves it.
        let fetched = loose_commit(&repository, first, first);
        let root = repository.metadata_dir();
        write_remote_ref(&root, "origin/heads/old", first);
        write_remote_ref(&root, "origin/heads/fetched", fetched);
        let before = repository.refs().remote_refs().unwrap();
        let file = root.join("refs/remotes/origin/heads/fetched");
        let bytes = fs::read(&file).unwrap();

        apply(&repository);

        assert!(!repository.objects().contains(&secret()).unwrap());
        assert_eq!(repository.refs().remote_refs().unwrap(), before);
        assert_eq!(fs::read(&file).unwrap(), bytes);
        assert!(repository.verify_refs().unwrap().is_empty());
        assert_reachable_objects_exist(&repository);
    }

    #[test]
    fn a_remote_reference_on_a_leftover_that_the_plan_deletes_stops_the_resume() {
        use crate::testutil::write_remote_ref;
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        // Nothing reaches the commit when the plan is made, and it follows a rewritten commit:
        // the plan deletes it and does not rewrite it.
        let leftover = loose_commit(&repository, first, second);
        stop_at(&repository, Stop::Journal);
        write_remote_ref(&repository.metadata_dir(), "origin/heads/late", leftover);
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        match &error {
            ApplyPurgeError::Stopped { source, .. } => assert!(
                matches!(&**source, PurgeFailure::Plan(plan)
                    if matches!(&**plan, PurgeError::RemoteReference { references }
                        if references.len() == 1 && references[0].1 == leftover)),
                "{error:?}"
            ),
            other => panic!("expected a stopped purge, got {other:?}"),
        }
        assert!(repository
            .objects()
            .contains(&leftover.object_id())
            .unwrap());
        assert!(journal_exists(&dir));
    }

    #[test]
    fn a_tag_written_by_hand_after_the_journal_stops_the_resume_before_any_delete() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        // A program that does not know the lock writes the tag.
        fs::create_dir_all(dir.path().join(".stemma/refs/tags")).unwrap();
        fs::write(
            dir.path().join(".stemma/refs/tags/v1"),
            format!("{second}\n"),
        )
        .unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        match &error {
            ApplyPurgeError::Stopped { source, .. } => assert!(
                matches!(&**source, PurgeFailure::Plan(plan)
                    if matches!(**plan, PurgeError::TaggedCommit { .. })),
                "{error:?}"
            ),
            other => panic!("expected a stopped purge, got {other:?}"),
        }
        assert!(repository.objects().contains(&secret()).unwrap());
        assert!(
            journal_exists(&dir),
            "the journal stays, so the purge can be aborted"
        );
        // With the tag gone, the resume finishes the purge.
        fs::remove_file(dir.path().join(".stemma/refs/tags/v1")).unwrap();
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_refusal_of_the_authorizer_writes_nothing() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let before = ids(&repository);
        fs::write(dir.path().join(".stemma/refs.lock"), "other").unwrap();
        let error = repository
            .apply_purge(secret(), &actor(), &DenyAll)
            .unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::Plan(PurgeError::Update(_))),
            "{error:?}"
        );
        assert_eq!(ids(&repository), before);
        assert_eq!(
            fs::read(dir.path().join(".stemma/refs.lock")).unwrap(),
            b"other",
            "a refusal leaves a foreign lock alone"
        );
    }

    #[test]
    fn a_change_that_holds_the_secret_is_saved_by_the_snapshot_and_purged() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        write(&dir, "a.txt", "one");
        track(&repository, &["a.txt"]);
        commit(&repository, "first");
        // The secret is written into a tracked file and never saved by hand.
        write(&dir, "a.txt", SECRET);
        repository.objects().put_blob(&Blob::new(SECRET)).unwrap();
        let purged = apply(&repository);
        assert!(purged.snapshot().is_some(), "the snapshot saved the change");
        assert!(purged
            .plan()
            .entries()
            .contains(&purged.snapshot().unwrap().number()));
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_crash_after_each_step_is_finished_by_resume() {
        for stop in [
            Stop::Journal,
            Stop::Objects,
            Stop::Entry,
            Stop::Moves,
            Stop::Stubs,
            Stop::Delete,
        ] {
            let dir = TempDir::new();
            let repository = repository(&dir);
            history(&dir, &repository);
            stop_at(&repository, stop);
            assert!(journal_exists(&dir), "{stop:?}");
            assert!(lock_exists(&dir), "{stop:?}: the crash left the lock");
            let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
            assert_purged(&dir, &repository, &purged);
            assert!(
                purged.paths().is_empty(),
                "{stop:?}: the journal keeps no paths"
            );
            let purges = repository
                .oplog()
                .entries()
                .unwrap()
                .into_iter()
                .filter(|entry| matches!(entry.record(), Record::Purge(_)))
                .count();
            assert_eq!(purges, 1, "{stop:?}: the entry is not written twice");
            // A second resume finds nothing to do.
            let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
            assert!(
                matches!(error, ApplyPurgeError::NotPending { .. }),
                "{error:?}"
            );
        }
    }

    /// A linked worktree on a new branch `feat`, made from the history of the main one, so that
    /// its working-copy commit has the secret in its ancestry. Returns the directory of the
    /// worktree (kept alive by the caller) and the file `working-copy` of its state directory.
    fn linked(dir: &TempDir, repository: &Repository) -> (TempDir, std::path::PathBuf) {
        let place = TempDir::new();
        let path = place.path().join("linked");
        let _added = repository
            .add_worktree(
                &path,
                &crate::repository::WorktreeBranch::Create(BranchName::try_new("feat").unwrap()),
                Some(&actor()),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        let state = fs::read_dir(dir.path().join(".stemma/worktrees"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        (place, state)
    }

    #[test]
    fn a_stopped_purge_across_worktrees_names_the_worktree_and_resume_moves_it() {
        for stop in [Stop::Journal, Stop::Entry, Stop::Moves, Stop::Stubs] {
            let dir = TempDir::new();
            let repository = repository(&dir);
            history(&dir, &repository);
            let (_place, state) = linked(&dir, &repository);
            let before = fs::read_to_string(state.join("working-copy")).unwrap();
            stop_at(&repository, stop);
            let journal =
                fs::read_to_string(dir.path().join(".stemma").join("purge-pending")).unwrap();
            assert!(
                journal.starts_with("stemma-purge 2\n"),
                "{stop:?}: {journal}"
            );
            assert!(
                journal.contains("\nworking-copy linked "),
                "{stop:?}: {journal}"
            );

            let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();

            assert_purged(&dir, &repository, &purged);
            let after = fs::read_to_string(state.join("working-copy")).unwrap();
            assert_ne!(
                after, before,
                "{stop:?}: the working-copy commit of the worktree moved"
            );
        }
    }

    #[test]
    fn an_abort_before_the_entry_leaves_the_pointers_of_a_linked_worktree() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let (_place, state) = linked(&dir, &repository);
        let before = fs::read_to_string(state.join("working-copy")).unwrap();
        stop_at(&repository, Stop::Objects);

        repository.abort_purge(&actor(), &AllowAll).unwrap();

        assert_eq!(
            fs::read_to_string(state.join("working-copy")).unwrap(),
            before
        );
        assert!(!journal_exists(&dir));
    }

    #[test]
    fn a_linked_worktree_that_is_gone_after_the_crash_does_not_stop_the_resume() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let (_place, state) = linked(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        // Someone removes the state directory by hand while the purge is pending.
        fs::remove_dir_all(&state).unwrap();

        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();

        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_resume_of_a_purge_from_before_the_chain_moves_the_repository_to_format_4() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        // An older program wrote the journal at format 3.
        fs::write(dir.path().join(".stemma/format"), "stemma-repository 3\n").unwrap();
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_purged(&dir, &repository, &purged);
        assert_eq!(format(&dir), "stemma-repository 28\n");
        assert!(repository.oplog().verify().is_ok());
    }

    #[test]
    fn a_refusal_of_the_authorizer_leaves_a_pending_purge_as_it_was() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        let lock = dir.path().join(".stemma/refs.lock");
        let held = fs::read(&lock).ok();
        assert!(held.is_some(), "the stopped purge left its lock");
        let error = repository.resume_purge(&actor(), &DenyAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::Plan(PurgeError::Update(_))),
            "{error:?}"
        );
        let error = repository.abort_purge(&actor(), &DenyAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::Plan(PurgeError::Update(_))),
            "{error:?}"
        );
        // The lock was not taken over and the journal is still there: an allowed resume finishes.
        assert_eq!(fs::read(&lock).ok(), held);
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_resume_that_stops_again_is_finished_by_the_next() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        let resumed = repository
            .resume_purge_until(&actor(), &AllowAll, Some(Stop::Entry))
            .unwrap();
        assert!(resumed.is_none());
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn every_writer_refuses_while_a_purge_is_pending() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, ..] = history(&dir, &repository);
        stop_at(&repository, Stop::Objects);
        let before = ids(&repository);
        write(&dir, "new.txt", "new");
        write(&dir, "a.txt", "changed");
        let pending = |error: &dyn std::fmt::Display| {
            assert!(
                error.to_string().contains("stemma purge --resume"),
                "{error}"
            );
        };
        let error = repository
            .track(&["new.txt".to_owned()], &actor(), &AllowAll)
            .unwrap_err();
        pending(&error);
        pending(&repository.snapshot(&actor(), &AllowAll).unwrap_err());
        pending(&repository.status(&actor(), &AllowAll).unwrap_err());
        pending(&repository.commit("more", &actor(), &AllowAll).unwrap_err());
        let error = repository
            .restore(1, true, &actor(), &AllowAll)
            .unwrap_err();
        pending(&error);
        // A move of a pointer is refused under the lock as well, also by the lock of the crash.
        let operation = OperationName::try_new("checkout").unwrap();
        let error = repository
            .set_head(
                &operation,
                &repository.refs().head().unwrap(),
                &Head::Detached(first),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::PurgePending { .. })),
            "{error:?}"
        );
        assert_eq!(ids(&repository), before, "no writer wrote an object");
        // A second purge is refused too.
        let error = repository
            .apply_purge(secret(), &actor(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::Pending { .. }),
            "{error:?}"
        );
        assert!(error.pending());
    }

    #[test]
    fn an_abort_before_the_entry_leaves_the_repository_as_it_was() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let before = (
            ids(&repository),
            repository.oplog().entries().unwrap(),
            repository.refs().working_copy().unwrap(),
            repository.refs().branches().unwrap(),
        );
        stop_at(&repository, Stop::Objects);
        assert_ne!(ids(&repository), before.0, "the new objects are written");
        let aborted = repository.abort_purge(&actor(), &AllowAll).unwrap();
        assert!(!aborted.removed().is_empty());
        let after = (
            ids(&repository),
            repository.oplog().entries().unwrap(),
            repository.refs().working_copy().unwrap(),
            repository.refs().branches().unwrap(),
        );
        assert_eq!(after, before);
        assert!(!journal_exists(&dir));
        assert!(!lock_exists(&dir));
        assert_eq!(
            format(&dir),
            "stemma-repository 28\n",
            "a format is never lowered"
        );
        // The repository can be written again, and purged.
        write(&dir, "a.txt", "three");
        commit(&repository, "fourth");
        assert_purged(&dir, &repository, &apply(&repository));
    }

    #[test]
    fn an_abort_keeps_an_object_that_the_store_had_before() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        // The tree of "first" is the tree that the rewrite of "second" makes.
        let [first, ..] = history(&dir, &repository);
        let tree = super::super::super::snapshot::read_commit(repository.objects(), first)
            .unwrap()
            .tree();
        stop_at(&repository, Stop::Objects);
        let journal = journal::read(&repository.metadata_dir()).unwrap().unwrap();
        assert!(!journal.new.contains(&tree.object_id()));
        repository.abort_purge(&actor(), &AllowAll).unwrap();
        assert!(repository.objects().contains(&tree.object_id()).unwrap());
    }

    #[test]
    fn an_abort_after_the_entry_is_refused_and_resume_finishes() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Entry);
        let error = repository.abort_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::PastNoReturn { .. }),
            "{error:?}"
        );
        assert!(error.pending());
        assert!(error.to_string().contains("cannot be undone"));
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_pointer_at_neither_value_stops_the_resume_and_is_named() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, ..] = history(&dir, &repository);
        stop_at(&repository, Stop::Objects);
        // A foreign change after the lock was removed by hand.
        let branch = dir.path().join(".stemma/refs/heads/main");
        fs::write(&branch, encode_branch(&first)).unwrap();
        let entries = repository.oplog().numbers().unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        match &error {
            ApplyPurgeError::Stopped {
                step: PurgeStep::Entry,
                entries,
                source,
            } => {
                let PurgeFailure::Refs(RefError::PurgeStale { pointer }) = &**source else {
                    panic!("expected a stale pointer, got {source:?}");
                };
                assert_eq!(pointer, "main");
                assert!(entries.is_empty(), "no entry, so the abort is offered");
            }
            other => panic!("expected a stale pointer, got {other:?}"),
        }
        assert!(error.to_string().contains("`main` is at neither"));
        assert_eq!(repository.oplog().numbers().unwrap(), entries, "no entry");
        // Nothing moved, so the purge can still be undone.
        repository.abort_purge(&actor(), &AllowAll).unwrap();
        let main = BranchName::try_new("main").unwrap();
        assert_eq!(repository.refs().branch(&main).unwrap(), Some(first));
    }

    #[test]
    fn resume_and_abort_without_a_journal_are_refused() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::NotPending { .. }),
            "{error:?}"
        );
        assert!(!error.pending());
        let error = repository.abort_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(error, ApplyPurgeError::NotPending { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn an_agent_may_not_resume_or_abort() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        for error in [
            repository.resume_purge(&agent(), &AllowAll).unwrap_err(),
            repository
                .abort_purge(&agent(), &AllowAll)
                .map(|_| ())
                .unwrap_err(),
        ] {
            assert!(
                matches!(error, ApplyPurgeError::Plan(PurgeError::Agent)),
                "{error:?}"
            );
        }
        assert!(journal_exists(&dir));
    }

    /// Records what it is asked. During the first call it replaces the blob of the journal by
    /// `other`, as a second `stemma purge` would between the two reads of `take_over`, and it
    /// refuses `other`.
    struct SwapsJournal {
        metadata: std::path::PathBuf,
        other: crate::object::BlobId,
        asked: std::cell::RefCell<Vec<(String, String)>>,
    }

    impl SwapsJournal {
        fn new(dir: &TempDir) -> Self {
            Self {
                metadata: dir.path().join(".stemma"),
                other: Blob::new("other secret").id(),
                asked: std::cell::RefCell::new(Vec::new()),
            }
        }
    }

    impl Authorizer for SwapsJournal {
        fn authorize(&self, _actor: &Actor, operation: &OperationName, target: &str) -> Decision {
            let first = self.asked.borrow().is_empty();
            self.asked
                .borrow_mut()
                .push((operation.to_string(), target.to_owned()));
            if first {
                let mut journal = journal::read(&self.metadata).unwrap().unwrap();
                journal.plan.purged = vec![self.other];
                fs::write(journal::path(&self.metadata), journal.encode()).unwrap();
            }
            if !first && target == self.other.to_string() {
                Decision::Deny
            } else {
                Decision::Allow
            }
        }
    }

    #[test]
    fn a_journal_that_changes_before_the_lock_is_authorized_again_by_resume_and_abort() {
        for abort in [false, true] {
            let dir = TempDir::new();
            let repository = repository(&dir);
            history(&dir, &repository);
            stop_at(&repository, Stop::Journal);
            let before = ids(&repository);
            let authorizer = SwapsJournal::new(&dir);

            let error = if abort {
                repository
                    .abort_purge(&actor(), &authorizer)
                    .map(|_| ())
                    .unwrap_err()
            } else {
                repository
                    .resume_purge(&actor(), &authorizer)
                    .map(|_| ())
                    .unwrap_err()
            };

            assert!(
                matches!(&error, ApplyPurgeError::Plan(PurgeError::Update(
                    UpdateError::Denied { target, .. }
                )) if *target == authorizer.other.to_string()),
                "{error:?}"
            );
            assert_eq!(
                *authorizer.asked.borrow(),
                [
                    ("purge".to_owned(), secret().to_string()),
                    ("purge".to_owned(), authorizer.other.to_string()),
                ]
            );
            assert!(!lock_exists(&dir), "the lock is released on a refusal");
            assert!(journal_exists(&dir), "the journal stays");
            assert_eq!(ids(&repository), before);
        }
    }

    /// Records what it is asked. During the first call it adds `other` to the blobs of the
    /// journal, as a `purge --follow` of two blobs would leave it, and it refuses `other`.
    struct GrowsJournal(SwapsJournal);

    impl Authorizer for GrowsJournal {
        fn authorize(&self, _actor: &Actor, operation: &OperationName, target: &str) -> Decision {
            let inner = &self.0;
            let first = inner.asked.borrow().is_empty();
            inner
                .asked
                .borrow_mut()
                .push((operation.to_string(), target.to_owned()));
            if first {
                let mut journal = journal::read(&inner.metadata).unwrap().unwrap();
                journal.plan.purged.push(inner.other);
                journal.plan.purged.sort();
                fs::write(journal::path(&inner.metadata), journal.encode()).unwrap();
            }
            if target == inner.other.to_string() {
                Decision::Deny
            } else {
                Decision::Allow
            }
        }
    }

    #[test]
    fn a_journal_that_gains_a_blob_before_the_lock_is_authorized_for_each_blob() {
        for abort in [false, true] {
            let dir = TempDir::new();
            let repository = repository(&dir);
            history(&dir, &repository);
            stop_at(&repository, Stop::Journal);
            let before = ids(&repository);
            let authorizer = GrowsJournal(SwapsJournal::new(&dir));

            let error = if abort {
                repository
                    .abort_purge(&actor(), &authorizer)
                    .map(|_| ())
                    .unwrap_err()
            } else {
                repository
                    .resume_purge(&actor(), &authorizer)
                    .map(|_| ())
                    .unwrap_err()
            };

            let other = authorizer.0.other.to_string();
            assert!(
                matches!(&error, ApplyPurgeError::Plan(PurgeError::Update(
                    UpdateError::Denied { target, .. }
                )) if *target == other),
                "{error:?}"
            );
            // The first question is for the one blob of the journal; under the lock the journal
            // names two, and each is asked in the order of the IDs until the refusal.
            let asked: Vec<String> = authorizer
                .0
                .asked
                .borrow()
                .iter()
                .map(|(_, target)| target.clone())
                .collect();
            let mut expected = vec![secret().to_string()];
            if secret().to_string() < other {
                expected.push(secret().to_string());
            }
            expected.push(other);
            assert_eq!(asked, expected);
            assert!(!lock_exists(&dir), "the lock is released on a refusal");
            assert!(journal_exists(&dir), "the journal stays");
            assert_eq!(ids(&repository), before);
        }
    }

    #[test]
    fn a_journal_that_does_not_change_is_authorized_once_with_the_operation_and_the_blob() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        let mut authorizer = SwapsJournal::new(&dir);
        // The first call writes the blob that the journal already has.
        authorizer.other = Blob::new(SECRET).id();

        repository.resume_purge(&actor(), &authorizer).unwrap();

        assert_eq!(
            *authorizer.asked.borrow(),
            [("purge".to_owned(), secret().to_string())]
        );
    }

    #[test]
    fn a_damaged_journal_stops_the_resume() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Journal);
        fs::write(journal::path(&repository.metadata_dir()), "junk").unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(&error, ApplyPurgeError::Unreadable(source)
                if matches!(**source, JournalError::Malformed { .. })),
            "{error:?}"
        );
        assert!(error.pending() && error.made());
        assert!(
            !error.to_string().contains("finishes it"),
            "neither mode can go on: {error}"
        );
        let error = repository.abort_purge(&actor(), &AllowAll).unwrap_err();
        assert!(matches!(error, ApplyPurgeError::Unreadable(_)), "{error:?}");
    }

    #[test]
    fn a_second_purge_purges_another_secret_over_the_stubs_of_the_first() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        apply(&repository);
        write(&dir, "other", "token=swordfish");
        track(&repository, &["other"]);
        commit(&repository, "fourth");
        let other = Blob::new("token=swordfish").id().object_id();
        let purged = repository.apply_purge(other, &actor(), &AllowAll).unwrap();
        assert!(!repository.objects().contains(&other).unwrap());
        assert!(!purged.plan().rewrites().is_empty());
        // `assert_purged` checks the numbering and that every kept entry names existing commits;
        // the entry of the first purge is kept and is no stub.
        assert_purged(&dir, &repository, &purged);
        let purges = repository
            .oplog()
            .entries()
            .unwrap()
            .into_iter()
            .filter(|entry| matches!(entry.record(), Record::Purge(_)))
            .count();
        assert_eq!(purges, 2);
    }

    #[test]
    fn a_detached_head_on_a_rewritten_commit_moves() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [_, second, _] = history(&dir, &repository);
        let operation = OperationName::try_new("checkout").unwrap();
        repository
            .set_head(
                &operation,
                &repository.refs().head().unwrap(),
                &Head::Detached(second),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        let purged = apply(&repository);
        let moved = purged.plan().head("main").unwrap();
        assert_eq!(repository.refs().head().unwrap(), *moved.after().unwrap());
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_purge_entry_that_stopped_after_a_part_is_finished_with_the_rest() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Objects);
        let journal = journal::read(&repository.metadata_dir()).unwrap().unwrap();
        let stubs = journal.plan.entries().to_vec();
        assert!(stubs.len() > 1, "{stubs:?}");
        // The first part of a split entry: the count and some of the stubs.
        let first = Purge::try_new(
            0,
            actor(),
            journal.plan.rewrites().len() as u64,
            &stubs[..1],
        )
        .unwrap();
        repository.oplog().append_purge(first).unwrap();
        let purged = repository.resume_purge(&actor(), &AllowAll).unwrap();
        assert_purged(&dir, &repository, &purged);
        let parts: Vec<Purge> = purged
            .entries()
            .iter()
            .map(|entry| match entry.record() {
                Record::Purge(purge) => purge.clone(),
                other => panic!("a purge entry, got {other:?}"),
            })
            .collect();
        assert_eq!(parts.len(), 2, "the first part and the rest");
        assert_eq!(parts[0].commits(), journal.plan.rewrites().len() as u64);
        assert_eq!(parts[1].commits(), 0, "the count is not written twice");
        assert!(stubs[1..].iter().all(|number| parts[1].lists(*number)));
        assert!(!parts[1].lists(stubs[0]));
    }

    #[test]
    fn a_working_copy_at_neither_value_stops_the_resume_and_is_named() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, ..] = history(&dir, &repository);
        stop_at(&repository, Stop::Objects);
        fs::write(
            dir.path().join(".stemma/working-copy"),
            encode_branch(&first),
        )
        .unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                ApplyPurgeError::Stopped { source, .. }
                    if matches!(&**source, PurgeFailure::Refs(RefError::PurgeStale { pointer })
                        if pointer == "working-copy")
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_detached_head_at_neither_value_stops_the_resume_and_is_named() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        let [first, second, _] = history(&dir, &repository);
        let operation = OperationName::try_new("checkout").unwrap();
        repository
            .set_head(
                &operation,
                &repository.refs().head().unwrap(),
                &Head::Detached(second),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        stop_at(&repository, Stop::Objects);
        fs::write(
            dir.path().join(".stemma/HEAD"),
            Head::Detached(first).encode(),
        )
        .unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                ApplyPurgeError::Stopped { source, .. }
                    if matches!(&**source, PurgeFailure::Refs(RefError::PurgeStale { pointer })
                        if pointer == "HEAD")
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_held_lock_stops_the_purge_before_the_format_and_the_journal() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        old_format(&dir);
        // Another process changes the references. The snapshot of the purge takes the lock
        // first, before its first object, and is refused.
        fs::write(dir.path().join(".stemma/refs.lock"), "other").unwrap();
        let before = ids(&repository);
        let error = repository
            .apply_purge(secret(), &actor(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(
                error,
                ApplyPurgeError::Snapshot(SnapshotError::Update(UpdateError::Refs(
                    RefError::Locked { .. }
                )))
            ),
            "{error:?}"
        );
        assert!(!error.pending());
        assert!(!error.made());
        assert!(!journal_exists(&dir));
        assert_eq!(format(&dir), "stemma-repository 2\n");
        assert_eq!(ids(&repository), before, "no new object");
    }

    #[test]
    fn a_failure_after_the_snapshot_names_its_entry() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        write(&dir, "a.txt", "changed");
        // A damaged object that only the plan under the lock looks at.
        let damaged = Blob::new("never stored").id().object_id();
        let path = repository.objects().object_path(&damaged);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "junk").unwrap();
        let error = repository
            .apply_purge(secret(), &actor(), &AllowAll)
            .unwrap_err();
        let ApplyPurgeError::AfterSnapshot { snapshot, source } = &error else {
            panic!("expected a failure after the snapshot, got {error:?}");
        };
        assert!(matches!(**source, ApplyPurgeError::Plan(_)), "{source:?}");
        assert!(!error.pending());
        assert!(error.to_string().ends_with(&format!(
            "(the working copy was saved first as entry {})",
            snapshot.number()
        )));
        assert!(!journal_exists(&dir));

        // What stays after the snapshot decides the code: a journal, or a purge not flushed.
        let after = |source: ApplyPurgeError| ApplyPurgeError::AfterSnapshot {
            snapshot: snapshot.clone(),
            source: Box::new(source),
        };
        let stopped = after(ApplyPurgeError::Stopped {
            step: PurgeStep::Objects,
            entries: Vec::new(),
            source: Box::new(PurgeFailure::Refs(RefError::Locked {
                path: dir.path().join(".stemma/refs.lock"),
                holder: crate::refs::LockHolder::Unknown,
            })),
        });
        assert!(stopped.pending() && stopped.made());
        let not_durable = after(not_removed(&[7], not_flushed(&dir)));
        assert!(!not_durable.pending() && not_durable.made());
    }

    fn not_flushed(dir: &TempDir) -> JournalError {
        JournalError::NotFlushed {
            path: dir.path().join(".stemma"),
            source: io::Error::other("no flush"),
        }
    }

    #[test]
    fn a_journal_that_is_gone_but_not_flushed_names_the_mode_that_finishes_it() {
        let dir = TempDir::new();
        let purged = not_removed(&[7], not_flushed(&dir));
        assert!(
            matches!(purged, ApplyPurgeError::NotDurable { .. }),
            "{purged:?}"
        );
        let message = purged.to_string();
        assert!(message.contains("entry 7"), "{message}");
        assert!(
            message.contains("--resume") && !message.contains("--abort"),
            "{message}"
        );
        let aborted = not_removed(&[], not_flushed(&dir));
        let message = aborted.to_string();
        assert!(
            message.contains("--abort") && !message.contains("--resume"),
            "{message}"
        );

        // A journal that could not be removed stays: the purge stopped at its end.
        let stays = not_removed(
            &[7],
            JournalError::Io {
                operation: "remove the journal",
                path: dir.path().join(".stemma/purge-pending"),
                source: io::Error::other("denied"),
            },
        );
        assert!(
            matches!(
                &stays,
                ApplyPurgeError::Stopped { step: PurgeStep::Finish, entries, .. }
                    if entries == &[7]
            ),
            "{stays:?}"
        );
        assert!(stays.pending());
    }

    #[test]
    fn a_new_commit_that_is_missing_after_the_entry_stops_the_resume() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Entry);
        let journal = journal::read(&repository.metadata_dir()).unwrap().unwrap();
        let (_, new) = journal.plan.rewrites()[0];
        repository.objects().remove(&new.object_id()).unwrap();
        let error = repository.resume_purge(&actor(), &AllowAll).unwrap_err();
        match &error {
            ApplyPurgeError::Stopped {
                step: PurgeStep::Objects,
                entries,
                source,
            } => {
                assert!(
                    matches!(**source, PurgeFailure::Missing(missing) if missing == new),
                    "{source:?}"
                );
                assert_eq!(entries.len(), 1, "the entry is named");
            }
            other => panic!("expected a missing commit, got {other:?}"),
        }
        assert!(error.to_string().contains("only `stemma purge --resume`"));
        assert!(!error.to_string().contains("--abort"));
    }

    #[test]
    fn an_abort_names_only_the_objects_that_it_removed() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        // Before the new objects: the journal names them, but none is written yet.
        stop_at(&repository, Stop::Journal);
        let aborted = repository.abort_purge(&actor(), &AllowAll).unwrap();
        assert!(aborted.removed().is_empty(), "{:?}", aborted.removed());
    }

    /// The objects that the pointers reach, through parents and tree entries, are all in the
    /// store: no pointer names a commit with a dangling reference.
    fn assert_reachable_objects_exist(repository: &Repository) {
        let store = repository.objects();
        let refs = repository.refs();
        let mut todo: Vec<ObjectId> = vec![refs.working_copy().unwrap().object_id()];
        todo.extend(
            refs.remote_refs()
                .unwrap()
                .iter()
                .map(|(_, reference)| reference.commit.object_id()),
        );
        todo.extend(
            refs.branches()
                .unwrap()
                .iter()
                .map(|(_, id)| id.object_id()),
        );
        if let Head::Detached(commit) = refs.head().unwrap() {
            todo.push(commit.object_id());
        }
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id) {
                continue;
            }
            let raw = store.get(&id).unwrap();
            let raw = raw.unwrap_or_else(|| panic!("{id} is reachable but missing"));
            match store.kind_of(&id).unwrap() {
                Some(Kind::Commit) => {
                    let commit = crate::object::Commit::parse(raw.body()).unwrap();
                    todo.push(commit.tree().object_id());
                    todo.extend(commit.parents().iter().map(|parent| parent.object_id()));
                }
                Some(Kind::Commit2) => {
                    let commit = crate::object::Commit2::parse(raw.body()).unwrap();
                    todo.extend(commit.trees().iter().map(|tree| tree.object_id()));
                    todo.extend(commit.parents().iter().map(|parent| parent.object_id()));
                }
                Some(Kind::Tree) => {
                    let tree = Tree::parse(raw.body()).unwrap();
                    todo.extend(tree.entries().iter().map(|entry| entry.id()));
                }
                _ => {}
            }
        }
    }

    /// Runs a purge of the secret when this thread next reaches `stage`, while the writer holds
    /// the lock, as a second process in the same repository would, and returns its error.
    fn purge_at_the_stop_point(
        dir: &TempDir,
        stage: Stage,
    ) -> std::rc::Rc<std::cell::RefCell<Option<String>>> {
        let result = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (path, seen) = (dir.path().to_path_buf(), result.clone());
        crate::repository::snapshot::pause::at_next(stage, move || {
            let other = Repository::open(&path).unwrap();
            let error = other
                .apply_purge(secret(), &actor(), &AllowAll)
                .unwrap_err();
            assert!(
                matches!(
                    &error,
                    ApplyPurgeError::Snapshot(SnapshotError::Update(UpdateError::Refs(
                        RefError::Locked { .. }
                    )))
                ),
                "{error:?}"
            );
            assert!(!error.pending());
            assert!(!journal_exists_at(&path), "the purge wrote no journal");
            *seen.borrow_mut() = Some(error.to_string());
        });
        result
    }

    fn journal_exists_at(path: &std::path::Path) -> bool {
        path.join(".stemma").join("purge-pending").exists()
    }

    #[test]
    fn a_purge_cannot_overtake_a_snapshot_that_saved_the_secret_again() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        // The writer saves the secret again (the blob exists, so its save is no change) and
        // another file that changed, so that it moves the working-copy commit.
        write(&dir, "a.txt", "changed again");
        let refused = purge_at_the_stop_point(&dir, Stage::Saved);
        let entry = repository.snapshot(&actor(), &AllowAll).unwrap();
        assert!(
            entry.is_some(),
            "the snapshot moved the working-copy commit"
        );
        assert!(
            refused.borrow().is_some(),
            "the purge ran at the stop point"
        );
        // The writer moved the repository to the format of the chain; the purge left it alone.
        assert_eq!(format(&dir), "stemma-repository 28\n");
        assert!(!lock_exists(&dir));
        assert!(repository.objects().contains(&secret()).unwrap());
        assert_reachable_objects_exist(&repository);
        // Run again afterwards, the purge sees the snapshot and removes the secret from it too.
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
        assert_reachable_objects_exist(&repository);
    }

    #[test]
    fn a_purge_cannot_overtake_a_commit_between_its_snapshot_and_its_moves() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        write(&dir, "a.txt", "fourth");
        let refused = purge_at_the_stop_point(&dir, Stage::Moves);
        let committed = repository.commit("fourth", &actor(), &AllowAll).unwrap();
        assert!(
            refused.borrow().is_some(),
            "the purge ran at the stop point"
        );
        assert!(!lock_exists(&dir));
        let refs = repository.refs();
        let main = BranchName::try_new("main").unwrap();
        assert_eq!(refs.branch(&main).unwrap(), Some(committed.commit));
        assert_eq!(refs.working_copy().unwrap(), committed.working_copy);
        assert_reachable_objects_exist(&repository);
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_purge_cannot_overtake_a_restore_between_its_snapshot_and_its_moves() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        let last = repository
            .oplog()
            .numbers()
            .unwrap()
            .into_iter()
            .max()
            .unwrap();
        write(&dir, "a.txt", "unsaved");
        let refused = purge_at_the_stop_point(&dir, Stage::Moves);
        let restored = repository.restore(last, true, &actor(), &AllowAll).unwrap();
        assert!(matches!(restored, Restored::Done { .. }), "{restored:?}");
        assert!(
            refused.borrow().is_some(),
            "the purge ran at the stop point"
        );
        assert!(!lock_exists(&dir));
        assert_reachable_objects_exist(&repository);
        let purged = apply(&repository);
        assert_purged(&dir, &repository, &purged);
    }

    #[test]
    fn a_writer_after_a_stopped_purge_writes_no_object_and_the_abort_is_clean() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        stop_at(&repository, Stop::Objects);
        let before = ids(&repository);
        write(&dir, "a.txt", "changed");
        let error = repository.snapshot(&actor(), &AllowAll).unwrap_err();
        assert!(
            matches!(
                error,
                SnapshotError::Update(UpdateError::Refs(RefError::PurgePending { .. }))
            ),
            "{error:?}"
        );
        assert_eq!(ids(&repository), before, "the writer wrote no object");
        repository.abort_purge(&actor(), &AllowAll).unwrap();
        assert!(!journal_exists(&dir));
        assert!(!lock_exists(&dir));
        assert_reachable_objects_exist(&repository);
        repository.snapshot(&actor(), &AllowAll).unwrap();
        assert_reachable_objects_exist(&repository);
    }

    #[test]
    fn a_snapshot_holds_the_lock_from_its_objects_to_its_move_and_releases_it() {
        let dir = TempDir::new();
        let repository = repository(&dir);
        history(&dir, &repository);
        write(&dir, "a.txt", "changed");
        let path = dir.path().to_path_buf();
        crate::repository::snapshot::pause::at_next(Stage::Saved, move || {
            assert!(path.join(".stemma").join("refs.lock").exists());
        });
        repository.snapshot(&actor(), &AllowAll).unwrap();
        assert!(!lock_exists(&dir));
        // A snapshot that fails after its lock releases it too.
        fs::remove_file(dir.path().join("a.txt")).unwrap();
        let error = repository
            .track(&["a.txt".to_owned()], &actor(), &AllowAll)
            .unwrap_err();
        assert!(error.to_string().contains("a.txt"), "{error}");
        assert!(!lock_exists(&dir));
    }
}
