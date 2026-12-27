//! `stemma purge --follow <name>`: a clone follows the purges of `main` on its hub by a purge of
//! its own (ADR-014, "A purge reaches the hub first"; ADR-025, STEMMA-390).
//!
//! The person names the remote, not the blob: the purge statement does not name it (ADR-014).
//! The blobs are derived from the history. The old history is what the old tips of the purges
//! that the entries `fetch` of the remote recorded reach, and what the remote reference `main`
//! reached before each such fetch; the new history is what the new tips of the purges that the
//! last such fetch recorded and the remote reference `main` after it reach. A blob that a tree of the old history
//! names and no tree of the new history names left the history. Every other blob stays, as a
//! purge takes only the purged blob out of a tree, so for the purges of the hub these are exactly
//! the purged blobs that the clone holds.
//!
//! The derived blobs are checked before anything is written. The rewrite of every commit of the
//! old history that the clone holds as a tip, without these blobs, is made in memory, and it must
//! be a commit of the new history. Where the clone holds the old tip and the new tip of a purge,
//! the rewrite of the old tip must also be the rewrite of the new tip: for the last purge that is
//! exactly the new tip that its record entry names, and for an earlier one, which a fetch
//! recorded before a later purge rewrote its new tip, both lose the later blobs alike. Where the
//! clone does not hold the old tip, because `main` moved on the hub between the last fetch and the
//! purge, the rule on the new history is all (decided by the author on 2026-12-13, STEMMA-390):
//! the commits between the tip that it held and the old tip did not come to the clone by a fetch
//! of `main`, so its purge touches nothing that it cannot check. A commit of its own that reached
//! `main` on the hub by a push of another branch is such a commit: the follow does not see it,
//! and its blob is purged with `stemma purge BLOB --apply` (ADR-014, open items).
//!
//! The follow does detect the case where it finds nothing to purge (decided by the author on
//! 2026-12-19, STEMMA-406): the purge on the hub moves or deletes every branch that reaches a
//! removed commit, so the fetch that recorded it moved such a branch away from the commit that
//! the clone held, and the entry `fetch` keeps that old commit. Where the clone still holds it,
//! and neither the new history nor a remote branch of the remote reaches it, after the fetch or
//! today, the plan names that remote branch ([`FollowPurgePlan::moved_away`]), and the command
//! warns instead of saying that there is nothing to purge. The branch widens neither history nor
//! the guard of STEMMA-387: a branch that the hub rebased or deleted for another reason looks the
//! same, so it is a hint, not a removed commit. Where the follow derives blobs, it looks for no
//! such branch.
//!
//! If a rewrite does not match, the owner rewrote the history in another way than a purge does,
//! and the command refuses: a new clone is the way out. The rewrite is the same as that of the
//! purges of the blobs one after another, as each takes only its blob out of the trees, so the
//! purge itself is one local purge of all the blobs together: one lock, one journal with a line
//! `blob` for each, and one `purge` entry (ADR-014, STEMMA-407). The clone follows either all of
//! the purges of the hub or, until that entry is written, none of them. A purge that stops is
//! finished with `stemma purge --resume` or, before its entry, undone with `stemma purge --abort`,
//! as every purge is; until its stubs are written, the entries `fetch` that recorded the purges
//! stand, so the guard of STEMMA-387 keeps the clone from pushing the old history.
//!
//! The level of this code is 2 by ADR-004 (proposed in STEMMA-390).

use std::collections::{BTreeSet, HashSet};
use std::error::Error;
use std::fmt;

use super::super::accept::reached_from_all;
use super::super::snapshot::read_any_commit;
use super::super::statements::recorded_cuts;
use super::super::Repository;
use super::{
    read_tree, refuse_agent, ApplyPurgeError, Planner, PurgeError, PurgePlan, Purged, Stop,
    TagPolicy,
};
use crate::object::{BlobId, CommitId, FileMode, ObjectId, TreeId};
use crate::oplog::{Entry, ReceivedPurge};
use crate::refs::{RefError, RefKind};
use crate::remote::{RemoteName, RemoteRefName};
use crate::repository::SnapshotError;
use crate::store::{FsObjectStore, ObjectStore};
use crate::{Actor, Authorizer};

/// What `purge --follow` checked for one tip of the old history that the clone holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowPurgeCheck {
    /// The tip: the old tip of a purge, or the commit that the remote reference `main` named
    /// before the fetch that recorded it.
    pub old: CommitId,
    /// The rewrite of the tip without the derived blobs.
    pub rewritten: CommitId,
    /// The new tip of the purge, where the tip is the old tip of the purge and the clone holds
    /// the new tip: the rewrite must be the rewrite of the new tip, which is the new tip itself
    /// unless a later purge rewrote it. `None` where the tip is the commit of the remote reference
    /// `main` before the fetch, or the clone does not hold the new tip. Either way the rewrite
    /// must be a commit of the new history.
    pub expected: Option<CommitId>,
}

/// A remote branch other than `main` that an entry `fetch` which recorded a purge moved away from
/// a commit that the clone still holds, and that neither the new history nor a remote branch of
/// the remote reaches, after the fetch or today (STEMMA-406). A commit of the clone that reached
/// `main` on the hub through this branch may hold a purged blob that the follow does not see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedAway {
    /// The remote branch.
    pub name: RemoteRefName,
    /// The commit that it named before the fetch.
    pub old: CommitId,
    /// The commit that it named after the fetch; `None` if the fetch deleted it.
    pub new: Option<CommitId>,
}

/// What `purge --follow` would do: the purges of the hub that it follows, the checks of the
/// rewrite, the blobs that it derived, and the plan of the one purge of all of them as the
/// repository is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowPurgePlan {
    remote: RemoteName,
    purges: Vec<ReceivedPurge>,
    checks: Vec<FollowPurgeCheck>,
    blobs: Vec<BlobId>,
    plan: Option<PurgePlan>,
    moved_away: Vec<MovedAway>,
}

impl FollowPurgePlan {
    /// The remote whose purges are followed.
    pub fn remote(&self) -> &RemoteName {
        &self.remote
    }

    /// The purges of `main` that the entries `fetch` of the remote recorded, in the order of the
    /// log.
    pub fn purges(&self) -> &[ReceivedPurge] {
        &self.purges
    }

    /// The checks of the rewrite of the tips of the old history that the clone holds: one for each
    /// tip, and a second one for a tip that is the old tip of one purge and was also checked
    /// against the new history alone. Empty if the clone holds nothing of the old history that the
    /// new history lacks.
    pub fn checks(&self) -> &[FollowPurgeCheck] {
        &self.checks
    }

    /// The blobs that left the history, sorted by ID: the blobs that the purge removes. Empty if
    /// the clone holds none of them.
    pub fn blobs(&self) -> &[BlobId] {
        &self.blobs
    }

    /// The plan of the one purge that takes every blob of [`blobs`](Self::blobs) out of the
    /// history, made from the repository as it is now; `None` if there is no blob. The purge
    /// plans again under its lock (ADR-014).
    pub fn plan(&self) -> Option<&PurgePlan> {
        self.plan.as_ref()
    }

    /// The other remote branches of the remote that a fetch which recorded a purge moved away
    /// from a commit that the clone holds, in the order of the log;
    /// see [`MovedAway`]. Only looked for where the clone holds nothing of the old history that
    /// the new history lacks, so empty whenever [`blobs`](Self::blobs) is not.
    pub fn moved_away(&self) -> &[MovedAway] {
        &self.moved_away
    }
}

/// What `purge --follow --apply` did: the plan that it followed and the one purge of all the
/// blobs.
#[derive(Debug)]
pub struct FollowedPurge {
    plan: FollowPurgePlan,
    purged: Option<Purged>,
}

impl FollowedPurge {
    /// The plan that was followed.
    pub fn plan(&self) -> &FollowPurgePlan {
        &self.plan
    }

    /// The purge of the blobs of [`FollowPurgePlan::blobs`], all in one; `None` if there is no
    /// blob, and nothing was written.
    pub fn purged(&self) -> Option<&Purged> {
        self.purged.as_ref()
    }
}

/// A recorded purge whose tips `purge --follow` cannot walk whole: the store of the clone lacks
/// a parent below one of them ([`FollowPurgeError::Unjudged`], STEMMA-466).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnjudgedFollow {
    /// The remote whose purges were to be followed.
    pub remote: RemoteName,
    /// The purge as the entry `fetch` recorded it: its old and new tip and its owner.
    pub purge: ReceivedPurge,
    /// The missing commit, the one with the smallest ID if several are missing, so that the
    /// report is the same on every run.
    pub missing: CommitId,
    /// The commit that the store holds and that names `missing` as its parent.
    pub child: CommitId,
}

/// Why `purge --follow` refused or stopped.
#[derive(Debug)]
#[non_exhaustive]
pub enum FollowPurgeError {
    /// No entry `fetch` of the remote recorded a purge of `main` that the clone has not followed.
    NoPurge {
        /// The remote.
        remote: RemoteName,
    },
    /// The rewrite of a tip of the old history without the derived blobs does not give the new
    /// history: the owner rewrote it in another way. Nothing was written.
    Mismatch(Box<FollowPurgeCheck>),
    /// The store of the clone lacks a parent below the old or the new tip of a recorded purge, as
    /// a crash while a batch of objects is put in place can leave it (STEMMA-413), so the follow
    /// cannot rewrite the history: a new clone is the way out (STEMMA-466). It is damage of the
    /// store. Nothing was written.
    Unjudged(Box<UnjudgedFollow>),
    /// The blobs could not be derived, or their purge could not be planned. Nothing was written.
    Plan(PurgeError),
    /// The journal of a purge that has not finished was there before the command, which then
    /// planned nothing, also without `--apply`: a plan made past it would show neither the blobs
    /// that it takes nor the stubs that it already wrote. `error` is
    /// [`ApplyPurgeError::PastNoReturn`] if its `purge` entry is written, and
    /// [`ApplyPurgeError::Pending`] otherwise, also if the journal cannot be read. Nothing was
    /// written, but the journal keeps every writer out, so [`made`](Self::made) is true.
    Pending {
        /// The remote whose purges were to be followed.
        remote: RemoteName,
        /// The purge that has not finished.
        error: Box<ApplyPurgeError>,
    },
    /// The purge of the blobs was refused or stopped. It takes all of them or, until its entry is
    /// written, none. A journal that stays is finished, or before its entry undone, as a whole.
    Apply {
        /// The remote whose purges were followed.
        remote: RemoteName,
        /// Why the purge failed.
        error: Box<ApplyPurgeError>,
        /// The paths at which the history held the blobs, from the plan that the purge made under
        /// its lock; empty if it failed before that plan. See
        /// [`secret_paths`](FollowPurgeError::secret_paths).
        paths: Vec<String>,
    },
}

impl FollowPurgeError {
    /// Whether something was written: the purge wrote its journal or is finished but not known
    /// to be flushed, or its snapshot moved a pointer before it failed.
    pub fn made(&self) -> bool {
        match self {
            Self::Apply { error, .. } => {
                error.made()
                    || matches!(
                        &**error,
                        ApplyPurgeError::Snapshot(SnapshotError::Update(update))
                            if update.pointer_moved()
                    )
            }
            Self::Pending { .. } => true,
            Self::NoPurge { .. } | Self::Mismatch(_) | Self::Unjudged(_) | Self::Plan(_) => false,
        }
    }

    /// The paths at which the history held the blobs, if the purge of this command left its
    /// journal or finished: once it is finished, by `--resume` or already, a file at such a path
    /// that is still there is untracked, so `track .` would save the secret again. The journal
    /// keeps no paths, so `--resume` cannot name them, and this error is the only one that can.
    /// Empty for any other error, also for the journal of a purge before the command.
    pub fn secret_paths(&self) -> &[String] {
        match self {
            Self::Apply { error, paths, .. } if left_or_finished(error) => paths,
            _ => &[],
        }
    }
}

impl fmt::Display for FollowPurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPurge { remote } => write!(
                f,
                "no fetch from `{remote}` recorded a purge of `main` that this clone has not \
                 followed; `stemma fetch {remote}` recognizes a purge of the hub"
            ),
            Self::Mismatch(check) => {
                write!(
                    f,
                    "could not follow the purge, nothing was written: the rewrite of the commit \
                     {} without the blobs that left the history gives {}, ",
                    check.old, check.rewritten
                )?;
                match check.expected {
                    Some(new) => write!(
                        f,
                        "which is not the new tip {new} that the purge names, or not its rewrite \
                         in the new history"
                    )?,
                    None => write!(f, "which is not in the new history of the hub")?,
                }
                write!(
                    f,
                    "; the owner rewrote the history in another way than a purge, so make a new \
                     clone of the hub"
                )
            }
            Self::Unjudged(gap) => write!(
                f,
                "could not follow the purge of `main` on `{}` from {} to {} by {}, nothing was \
                 written: this clone lacks the commit {}, a parent of {} below a tip of the \
                 purge, so the history cannot be rewritten; make a new clone of the hub, which \
                 brings the new history whole",
                gap.remote, gap.purge.old, gap.purge.new, gap.purge.actor, gap.missing, gap.child
            ),
            Self::Plan(error) => error.fmt(f),
            Self::Pending { remote, error } => write!(
                f,
                "{error}; once no journal is left, `stemma purge --follow {remote}` follows the \
                 purges that are still recorded, if any"
            ),
            Self::Apply { remote, error, .. } => {
                if entry_written(error) {
                    // Only `--resume` goes on, and it takes every blob: the entries that recorded
                    // the purges become stubs, so there is nothing left to follow.
                    write!(
                        f,
                        "{error}; it takes every blob, so nothing is left to follow"
                    )
                } else if error.pending() {
                    // The journal keeps every other writer out. It is that of this purge before its
                    // entry, which `--abort` undoes, or, if a purge wrote one after the check of
                    // the plan, that of another purge ([`FollowPurgeError::Pending`] otherwise).
                    write!(
                        f,
                        "{error}; once no journal is left, `stemma purge --follow {remote} \
                         --apply` follows again if it still finds the purges"
                    )
                } else if finished(error) {
                    write!(f, "{error}; every blob is purged")
                } else {
                    // No purge entry is written, so the entries that recorded the purges are no
                    // stubs: the follow can run again, with its check of the rewrite.
                    write!(
                        f,
                        "{error}; `stemma purge --follow {remote} --apply` may run again"
                    )
                }
            }
        }
    }
}

/// Whether the purge that failed wrote its `purge` entry and kept its journal: only `--resume`
/// goes on from there, and it takes every blob.
fn entry_written(error: &ApplyPurgeError) -> bool {
    match error {
        ApplyPurgeError::Stopped { entries, .. } => !entries.is_empty(),
        ApplyPurgeError::PastNoReturn { .. } => true,
        ApplyPurgeError::AfterSnapshot { source, .. } => entry_written(source),
        _ => false,
    }
}

/// Whether the purge that failed left its journal or is finished nevertheless: a journal that it
/// wrote, before or after its entry, which `--resume` finishes, or a purge that is finished and
/// not known to be flushed. A journal of a purge before the command is no such journal.
fn left_or_finished(error: &ApplyPurgeError) -> bool {
    match error {
        ApplyPurgeError::Stopped { .. } | ApplyPurgeError::PastNoReturn { .. } => true,
        ApplyPurgeError::AfterSnapshot { source, .. } => left_or_finished(source),
        other => finished(other),
    }
}

/// Whether the purge that failed is finished nevertheless: only the flush after the removal of
/// its journal failed, so its blob is gone.
fn finished(error: &ApplyPurgeError) -> bool {
    match error {
        ApplyPurgeError::NotDurable { entries, .. } => !entries.is_empty(),
        ApplyPurgeError::AfterSnapshot { source, .. } => finished(source),
        _ => false,
    }
}

impl Error for FollowPurgeError {
    /// The cause of the cause, as the other errors of the crate give it: `Display` includes the
    /// message of the wrapped error.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Plan(error) => error.source(),
            Self::Pending { error, .. } | Self::Apply { error, .. } => error.source(),
            Self::NoPurge { .. } | Self::Mismatch(_) | Self::Unjudged(_) => None,
        }
    }
}

impl Repository {
    /// Plans to follow the purges of `main` on the hub of `remote` and writes nothing (ADR-014,
    /// see the module documentation): derives the blobs, checks the rewrite, and plans one purge
    /// of all of them, as [`plan_purge_with`](Self::plan_purge_with) plans that of one; the
    /// authorizer is asked for `purge` with each blob. Only a human may run it.
    ///
    /// # Errors
    ///
    /// [`FollowPurgeError::NoPurge`] if no entry `fetch` of the remote recorded a purge that the
    /// clone has not followed, [`FollowPurgeError::Unjudged`] if the store lacks a parent below
    /// the old or the new tip of a recorded purge, [`FollowPurgeError::Mismatch`] if the rewrite
    /// does not give the new history, and [`FollowPurgeError::Plan`] with the errors of
    /// [`plan_purge_with`](Self::plan_purge_with), among them [`PurgeError::Agent`] for an agent
    /// before anything is read. [`FollowPurgeError::Pending`] if the journal of a purge exists:
    /// nothing is planned past it, and as the journal keeps every writer out,
    /// [`made`](FollowPurgeError::made) is true, although this call writes nothing.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn plan_follow(
        &self,
        remote: &RemoteName,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
    ) -> Result<FollowPurgePlan, FollowPurgeError> {
        self.require_oplog("purge")
            .map_err(|error| FollowPurgeError::Plan(PurgeError::Refs(error)))?;
        refuse_agent(actor).map_err(FollowPurgeError::Plan)?;
        // A purge that has not finished keeps every writer out, and the plan may show neither the
        // blobs that it takes nor the stubs that it already wrote: the dry run refuses as
        // `--apply` does, and names the journal.
        self.refs_store()
            .refuse_pending_purge()
            .map_err(|error| match error {
                RefError::PurgePending { path } => FollowPurgeError::Pending {
                    remote: remote.clone(),
                    error: Box::new(self.pending_purge(path)),
                },
                other => FollowPurgeError::Plan(PurgeError::Refs(other)),
            })?;
        let entries = self
            .oplog()
            .entries()
            .map_err(|error| FollowPurgeError::Plan(PurgeError::Log(error)))?;
        // An entry `fetch` moves the remote references of one remote, and so does the entry
        // `push` of `purge --remote` (STEMMA-389) until its local purge makes a stub of it.
        let of_remote: Vec<Entry> = entries
            .into_iter()
            .filter(|entry| {
                entry.change().is_some_and(|change| {
                    change
                        .remotes()
                        .iter()
                        .any(|(name, _)| &name.remote == remote)
                })
            })
            .collect();
        let cuts = recorded_cuts(&of_remote);
        if cuts.is_empty() {
            return Err(FollowPurgeError::NoPurge {
                remote: remote.clone(),
            });
        }
        let objects = self.objects();
        let history = |error| FollowPurgeError::Plan(PurgeError::History(error));
        refuse_gaps(objects, remote, &cuts)?;
        let old = reached_from_all(objects, cuts.iter().flat_map(|cut| cut.old_tips()))
            .map_err(history)?;
        // The new history is that of the last fetch that recorded a purge: the new tips of its
        // purges and the remote reference `main` after it. The new tip of an earlier purge may be
        // the old tip of a later one, and its history still names the later blob. The fetch
        // stored the new tips of the last purge that it recorded, so a missing one is damage:
        // without it, too much would count as removed. The new tip of an earlier purge of the
        // same fetch may be absent, as the later purge removed it before the fetch.
        let newest = cuts.last().expect("the cuts are not empty");
        for tip in newest.new_tips() {
            read_any_commit(objects, tip)
                .map_err(|error| FollowPurgeError::Plan(PurgeError::Read(error)))?;
        }
        let kept = reached_from_all(
            objects,
            cuts.iter()
                .filter(|cut| cut.number == newest.number)
                .flat_map(|cut| cut.new_tips()),
        )
        .map_err(history)?;
        let mut plan = FollowPurgePlan {
            remote: remote.clone(),
            purges: cuts.iter().map(|cut| cut.purge.clone()).collect(),
            checks: Vec::new(),
            blobs: Vec::new(),
            plan: None,
            moved_away: Vec::new(),
        };
        let removed: Vec<CommitId> = old
            .iter()
            .filter(|commit| !kept.contains(commit))
            .copied()
            .collect();
        if removed.is_empty() {
            // The clone holds nothing of the old history that the new one lacks: the purges
            // removed only commits that its fetches never brought. A commit of its own that
            // reached `main` on the hub by another branch is not part of that history, but the
            // recording fetch moved that branch away from it (STEMMA-406).
            let today: Vec<CommitId> = self
                .refs()
                .remote_refs()
                .map_err(|error| FollowPurgeError::Plan(PurgeError::Refs(error)))?
                .into_iter()
                .filter(|(name, _)| &name.remote == remote && name.kind == RefKind::Branch)
                .map(|(_, reference)| reference.commit)
                .collect();
            plan.moved_away = moved_away(objects, remote, &of_remote, &cuts, &kept, &today)?;
            return Ok(plan);
        }
        plan.blobs = derive_blobs(objects, &kept, &removed).map_err(FollowPurgeError::Plan)?;
        plan.checks = check_rewrite(objects, &cuts, &old, &kept, &plan.blobs)?;
        let mut found = Vec::with_capacity(plan.blobs.len());
        for blob in &plan.blobs {
            let (blob, _) = self
                .check_purge(blob.object_id(), actor, authorizer)
                .map_err(FollowPurgeError::Plan)?;
            found.push(blob);
        }
        let (one, _) = self
            .plan_blobs(&found, tags)
            .map_err(FollowPurgeError::Plan)?;
        plan.plan = Some(one);
        Ok(plan)
    }

    /// Follows the purges of `main` on the hub of `remote`: plans with
    /// [`plan_follow`](Self::plan_follow), then purges all the derived blobs in one purge, as
    /// [`apply_purge_with`](Self::apply_purge_with) purges one: one snapshot, one lock, one
    /// journal, and one `purge` entry (ADR-014, STEMMA-407).
    ///
    /// # Errors
    ///
    /// The errors of [`plan_follow`](Self::plan_follow), before anything is written (a journal
    /// that was there before the command gives [`FollowPurgeError::Pending`]), and
    /// [`FollowPurgeError::Apply`] if the purge is refused or stops: it takes every blob or,
    /// until its entry is written, none, and a journal that stays finishes or undoes it whole.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn apply_follow(
        &self,
        remote: &RemoteName,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
    ) -> Result<FollowedPurge, FollowPurgeError> {
        self.require_oplog("purge")
            .map_err(|error| FollowPurgeError::Plan(PurgeError::Refs(error)))?;
        self.apply_follow_until(remote, actor, authorizer, tags, None)
            .map(|followed| followed.expect("only a test stops a purge"))
    }

    /// [`apply_follow`](Self::apply_follow), which a test can stop at a step of the purge.
    /// Returns `None` if it stopped.
    pub(crate) fn apply_follow_until(
        &self,
        remote: &RemoteName,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
        stop: Option<Stop>,
    ) -> Result<Option<FollowedPurge>, FollowPurgeError> {
        let plan = self.plan_follow(remote, actor, authorizer, tags)?;
        if plan.blobs.is_empty() {
            return Ok(Some(FollowedPurge { plan, purged: None }));
        }
        let mut paths = Vec::new();
        let purged =
            match self.apply_purge_blobs(&plan.blobs, actor, authorizer, tags, stop, &mut paths) {
                Ok(purged) => purged,
                Err(error) => {
                    return Err(FollowPurgeError::Apply {
                        remote: remote.clone(),
                        error: Box::new(error),
                        paths,
                    })
                }
            };
        Ok(purged.map(|purged| FollowedPurge {
            plan,
            purged: Some(purged),
        }))
    }
}

/// Refuses where the store lacks a parent below the old or the new tip of one of `cuts`
/// (STEMMA-413): the rewrite cannot read a commit without its parent, and the walks of the
/// histories would fail with the generic damage of the history, which does not say that a new
/// clone is the way out (STEMMA-466). The first such purge in the order of the log is named. A
/// missing parent below the remote reference `main` alone stays the error of the history, as
/// the hub still serves that history and a fetch fails on it as well.
///
/// # Errors
///
/// [`FollowPurgeError::Unjudged`] for the gap, and [`FollowPurgeError::Plan`] with
/// [`PurgeError::History`] if a walk fails otherwise.
fn refuse_gaps(
    objects: &FsObjectStore,
    remote: &RemoteName,
    cuts: &[super::super::statements::RecordedCut],
) -> Result<(), FollowPurgeError> {
    let history = |error| FollowPurgeError::Plan(PurgeError::History(error));
    for cut in cuts {
        for reach in [cut.old_reach(objects), cut.new_reach(objects)] {
            let reach = reach.map_err(history)?;
            if let Some((&missing, &child)) = reach.gaps.iter().min_by_key(|(id, _)| **id) {
                return Err(FollowPurgeError::Unjudged(Box::new(UnjudgedFollow {
                    remote: remote.clone(),
                    purge: cut.purge.clone(),
                    missing,
                    child,
                })));
            }
        }
    }
    Ok(())
}

/// The remote branches of `remote` other than `main` that an entry of `entries` which recorded
/// one of `cuts` moved away from a commit that `objects` holds, in the order of the log and
/// without repeats. A branch is moved away from its old commit if neither `kept`, the new
/// history, nor a remote branch of the remote reaches that commit, as the entry left it or as
/// `today` names it: a branch that only moved forward, or one that was deleted after it was
/// merged into another, is not. The entry lists only the references that it moved, so `today`
/// stands in for the ones that it left alone.
fn moved_away(
    objects: &FsObjectStore,
    remote: &RemoteName,
    entries: &[Entry],
    cuts: &[super::super::statements::RecordedCut],
    kept: &HashSet<CommitId>,
    today: &[CommitId],
) -> Result<Vec<MovedAway>, FollowPurgeError> {
    let recording: BTreeSet<u64> = cuts.iter().map(|cut| cut.number).collect();
    let mut found: Vec<MovedAway> = Vec::new();
    for entry in entries {
        if !recording.contains(&entry.number()) {
            continue;
        }
        let Some(change) = entry.change() else {
            continue;
        };
        let of_remote = || {
            change
                .remotes()
                .iter()
                .filter(|(name, _)| &name.remote == remote)
        };
        let mut candidates: Vec<MovedAway> = Vec::new();
        for (name, moved) in of_remote() {
            if name.kind != RefKind::Branch || name.name.as_str() == "main" {
                continue;
            }
            let Some(old) = moved.before().map(|reference| reference.commit) else {
                continue;
            };
            let new = moved.after().map(|reference| reference.commit);
            let seen = |one: &MovedAway| &one.name == name && one.old == old;
            if new == Some(old) || kept.contains(&old) || found.iter().chain(&candidates).any(seen)
            {
                continue;
            }
            let held = objects
                .contains(&old.object_id())
                .map_err(|error| FollowPurgeError::Plan(super::store(error)))?;
            if held {
                candidates.push(MovedAway {
                    name: name.clone(),
                    old,
                    new,
                });
            }
        }
        if candidates.is_empty() {
            continue;
        }
        // Walked only where there is a candidate: what the remote references reach after the
        // entry. A tip that the store lacks adds nothing; a missing parent of a held commit is
        // damage, as in the walk of the old history.
        let present = reached_from_all(
            objects,
            of_remote()
                .filter_map(|(_, moved)| moved.after().map(|reference| reference.commit))
                .chain(today.iter().copied()),
        )
        .map_err(|error| FollowPurgeError::Plan(PurgeError::History(error)))?;
        found.extend(
            candidates
                .into_iter()
                .filter(|candidate| !present.contains(&candidate.old)),
        );
    }
    Ok(found)
}

/// The blobs that the trees of the commits `removed` name and no tree of the commits `kept`
/// names, sorted by ID. A tree of a removed commit that the kept history names too adds nothing,
/// so it is walked once.
fn derive_blobs(
    objects: &FsObjectStore,
    kept: &HashSet<CommitId>,
    removed: &[CommitId],
) -> Result<Vec<BlobId>, PurgeError> {
    let mut seen = HashSet::new();
    let mut kept_blobs = HashSet::new();
    for commit in kept {
        files_of(objects, *commit, &mut seen, &mut kept_blobs)?;
    }
    let mut removed_blobs = HashSet::new();
    for commit in removed {
        files_of(objects, *commit, &mut seen, &mut removed_blobs)?;
    }
    let blobs: BTreeSet<ObjectId> = removed_blobs
        .into_iter()
        .filter(|blob| !kept_blobs.contains(blob))
        .collect();
    Ok(blobs.into_iter().map(BlobId::new).collect())
}

/// Adds the IDs of the files of every tree of `commit` (one for a `commit`, the list for a
/// `commit2`) to `files`, at any depth, skipping the trees in `seen`.
fn files_of(
    objects: &FsObjectStore,
    commit: CommitId,
    seen: &mut HashSet<TreeId>,
    files: &mut HashSet<ObjectId>,
) -> Result<(), PurgeError> {
    let commit = read_any_commit(objects, commit).map_err(PurgeError::Read)?;
    let mut pending: Vec<TreeId> = commit.tree_sum().terms().to_vec();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        for entry in read_tree(objects, id)?.entries() {
            if FileMode::from_entry_mode(entry.mode()).is_some() {
                files.insert(entry.id());
            } else {
                pending.push(TreeId::new(entry.id()));
            }
        }
    }
    Ok(())
}

/// Rewrites every tip of the old history that the store holds without `blobs`, in memory, and
/// checks the result: it must be a commit of `kept`, the new history of the last fetch. Where the
/// store holds the old tip and the new tip of a purge, the rewrite of the old tip must also be
/// the rewrite of the new tip. For the last purge that is the new tip itself; for an earlier one
/// that a fetch recorded before a later purge, the new tip still names the later blobs, and both
/// tips lose them alike.
fn check_rewrite(
    objects: &FsObjectStore,
    cuts: &[super::super::statements::RecordedCut],
    old: &HashSet<CommitId>,
    kept: &HashSet<CommitId>,
    blobs: &[BlobId],
) -> Result<Vec<FollowPurgeCheck>, FollowPurgeError> {
    let held = |commit: CommitId| {
        objects
            .contains(&commit.object_id())
            .map_err(|error| FollowPurgeError::Plan(super::store(error)))
    };
    let mut planner = Planner::with_blobs(objects, blobs);
    let mut checks: Vec<FollowPurgeCheck> = Vec::new();
    for cut in cuts {
        for tip in cut.old_tips() {
            let expected = if tip == cut.purge.old && held(cut.purge.new)? {
                Some(cut.purge.new)
            } else {
                None
            };
            let known = checks
                .iter()
                // A check against a new tip covers the check against the new history alone.
                .any(|check| {
                    check.old == tip && (expected.is_none() || check.expected == expected)
                });
            if !old.contains(&tip) || known {
                continue;
            }
            planner.commit(tip).map_err(FollowPurgeError::Plan)?;
            let rewritten = planner.commits[&tip];
            let mut matches = kept.contains(&rewritten);
            if let Some(new) = expected {
                planner.commit(new).map_err(FollowPurgeError::Plan)?;
                matches &= planner.commits[&new] == rewritten;
            }
            let check = FollowPurgeCheck {
                old: tip,
                rewritten,
                expected,
            };
            if !matches {
                return Err(FollowPurgeError::Mismatch(Box::new(check)));
            }
            checks.push(check);
        }
    }
    Ok(checks)
}

/// Writes the rewrite of `tip` without `blobs` into `objects` and returns its ID: the new history
/// that a purge of the hub makes, for the tests of a clone that follows it.
#[cfg(test)]
pub(crate) fn rewrite_into(objects: &FsObjectStore, tip: CommitId, blobs: &[BlobId]) -> CommitId {
    let mut planner = Planner::with_blobs(objects, blobs);
    planner.commit(tip).unwrap();
    let rewrites = planner.rewrites.clone();
    let batch = objects.batch();
    for object in planner.new_objects(&rewrites) {
        object.put(&batch).unwrap();
    }
    batch.finish().unwrap();
    planner.commits[&tip]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::JournalError;

    fn not_durable() -> ApplyPurgeError {
        ApplyPurgeError::NotDurable {
            entries: vec![7],
            source: Box::new(JournalError::NotFlushed {
                path: "stemma".into(),
                source: std::io::Error::other("no flush"),
            }),
        }
    }

    #[test]
    fn a_purge_that_is_finished_but_not_flushed_took_its_blob() {
        assert!(finished(&not_durable()));
        let undone = ApplyPurgeError::NotDurable {
            entries: Vec::new(),
            source: Box::new(JournalError::NotFlushed {
                path: "stemma".into(),
                source: std::io::Error::other("no flush"),
            }),
        };
        assert!(!finished(&undone), "an abort removed no blob");
        assert!(!finished(&ApplyPurgeError::Pending {
            path: "stemma/purge-pending".into()
        }));

        let remote = RemoteName::try_new("origin").unwrap();
        let finished = FollowPurgeError::Apply {
            remote: remote.clone(),
            error: Box::new(not_durable()),
            paths: vec!["config/key".to_owned()],
        };
        assert!(finished.made());
        assert_eq!(
            finished.secret_paths(),
            ["config/key"],
            "a purge that is finished but not flushed gives no `Purged`"
        );
        let message = finished.to_string();
        assert!(message.contains("entry 7"), "{message}");
        assert!(message.ends_with("every blob is purged"), "{message}");
        assert!(!message.contains("may run again"), "{message}");

        let refused = FollowPurgeError::Apply {
            remote,
            error: Box::new(ApplyPurgeError::Plan(PurgeError::Agent)),
            paths: vec!["config/key".to_owned()],
        };
        assert!(!refused.made());
        assert!(refused.secret_paths().is_empty(), "nothing is purged");
        let message = refused.to_string();
        assert!(
            message.ends_with("; `stemma purge --follow origin --apply` may run again"),
            "{message}"
        );
        assert_eq!(message.matches("nothing").count(), 0, "{message}");

        let past = FollowPurgeError::Apply {
            remote: RemoteName::try_new("origin").unwrap(),
            error: Box::new(ApplyPurgeError::Stopped {
                step: crate::repository::PurgeStep::Stubs,
                entries: vec![9],
                source: Box::new(crate::repository::PurgeFailure::Missing(CommitId::new(
                    crate::object::Blob::new("c").id().object_id(),
                ))),
            }),
            paths: vec!["config/key".to_owned()],
        };
        assert!(past.made());
        assert_eq!(
            past.secret_paths(),
            ["config/key"],
            "only this error can name them"
        );
        let before = FollowPurgeError::Apply {
            remote: RemoteName::try_new("origin").unwrap(),
            error: Box::new(ApplyPurgeError::Stopped {
                step: crate::repository::PurgeStep::Objects,
                entries: Vec::new(),
                source: Box::new(crate::repository::PurgeFailure::Missing(CommitId::new(
                    crate::object::Blob::new("c").id().object_id(),
                ))),
            }),
            paths: vec!["config/key".to_owned()],
        };
        assert_eq!(
            before.secret_paths(),
            ["config/key"],
            "`--resume` finishes the purge and names no paths either"
        );
        let other = FollowPurgeError::Apply {
            remote: RemoteName::try_new("origin").unwrap(),
            error: Box::new(ApplyPurgeError::Pending {
                path: "stemma/purge-pending".into(),
            }),
            paths: vec!["config/key".to_owned()],
        };
        assert!(
            other.secret_paths().is_empty(),
            "the journal of another purge"
        );
        let message = past.to_string();
        assert!(
            message.contains("only `stemma purge --resume`"),
            "{message}"
        );
        assert!(
            message.ends_with("it takes every blob, so nothing is left to follow"),
            "{message}"
        );
        assert!(!message.contains("follows again"), "{message}");
    }
}
