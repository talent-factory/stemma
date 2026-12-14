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
//! If a rewrite does not match, the owner rewrote the history in another way than a purge does,
//! and the command refuses: a new clone is the way out. The rewrite is the same as that of the
//! purges of the blobs one after another, as each takes only its blob out of the trees, so the
//! purge itself is one local purge per blob, in the order of the blob IDs (ADR-014). After the
//! first one that rewrites a tip of the old history, the entries `fetch` that recorded the purges
//! are stubs, so a purge that stops halfway is finished with `stemma purge BLOB --apply` for the
//! blobs that are left, which the error names, after `stemma purge --resume` where the failed
//! purge left its journal. Until then the guard of STEMMA-387 no longer knows these blobs: the
//! stubs ended it (ADR-014, open items).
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
    read_tree, refuse_agent, ApplyPurgeError, Planner, PurgeError, PurgePlan, Purged, TagPolicy,
};
use crate::object::{BlobId, CommitId, FileMode, ObjectId, TreeId};
use crate::oplog::{Entry, ReceivedPurge};
use crate::remote::RemoteName;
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

/// What `purge --follow` would do: the purges of the hub that it follows, the checks of the
/// rewrite, the blobs that it derived, and the plan of the purge of each blob as the repository
/// is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowPurgePlan {
    remote: RemoteName,
    purges: Vec<ReceivedPurge>,
    checks: Vec<FollowPurgeCheck>,
    blobs: Vec<BlobId>,
    plans: Vec<PurgePlan>,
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

    /// The plan of the purge of each blob of [`blobs`](Self::blobs), each made from the
    /// repository as it is now. The purges run one after another, so the commits of a later one
    /// differ from its plan here; its refusals do not.
    pub fn plans(&self) -> &[PurgePlan] {
        &self.plans
    }
}

/// What `purge --follow --apply` did: the plan that it followed and the purge of each blob.
#[derive(Debug)]
pub struct FollowedPurge {
    plan: FollowPurgePlan,
    purged: Vec<Purged>,
}

impl FollowedPurge {
    /// The plan that was followed.
    pub fn plan(&self) -> &FollowPurgePlan {
        &self.plan
    }

    /// The purge of each blob, in the order of [`FollowPurgePlan::blobs`].
    pub fn purged(&self) -> &[Purged] {
        &self.purged
    }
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
    /// The blobs could not be derived, or the purge of one of them could not be planned. Nothing
    /// was written.
    Plan(PurgeError),
    /// The purge of a blob was refused or stopped. The purges before it are made.
    Apply {
        /// The remote whose purges were followed.
        remote: RemoteName,
        /// The purges that are made, in the order of the blobs.
        purged: Vec<Purged>,
        /// The blobs that are still to purge: the one whose purge failed, unless the failure came
        /// after its purge was finished, and the blobs after it.
        left: Vec<BlobId>,
        /// Why the purge of the first of them failed.
        error: Box<ApplyPurgeError>,
    },
}

impl FollowPurgeError {
    /// Whether something was written: a purge is made, the failed one wrote its journal, or its
    /// snapshot moved a pointer before it failed.
    pub fn made(&self) -> bool {
        match self {
            Self::Apply { purged, error, .. } => {
                !purged.is_empty()
                    || error.made()
                    || matches!(
                        &**error,
                        ApplyPurgeError::Snapshot(SnapshotError::Update(update))
                            if update.pointer_moved()
                    )
            }
            Self::NoPurge { .. } | Self::Mismatch(_) | Self::Plan(_) => false,
        }
    }
}

impl fmt::Display for FollowPurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPurge { remote } => write!(
                f,
                "no fetch from `{remote}` recorded a purge of `main` that this clone has not \
                 followed; `stemma fetch {remote}` recognizes a purge of the hub, and a `purge \
                 --follow` that stopped halfway is finished with `stemma purge BLOB --apply` for \
                 the blobs that its error named"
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
            Self::Plan(error) => error.fmt(f),
            Self::Apply {
                remote,
                purged,
                left,
                error,
            } => {
                if !purged.is_empty() {
                    let done: Vec<String> = purged
                        .iter()
                        .map(|purged| purged.plan().blob().to_string())
                        .collect();
                    write!(f, "purged the blobs {}, then: ", done.join(", "))?;
                }
                let left: Vec<String> = left.iter().map(ToString::to_string).collect();
                if error.pending() {
                    // `purge BLOB --apply` is refused while the journal stays. The journal may be
                    // that of the first of the blobs, or of a purge that stopped before the
                    // command: `--resume` finishes it, `--abort` may undo it.
                    write!(
                        f,
                        "{error}; then `stemma purge --follow {remote} --apply` follows again if \
                         it still finds the purges, else purge each with `stemma purge BLOB \
                         --apply` those of these blobs that the clone still holds: {}",
                        left.join(", ")
                    )
                } else if purged.is_empty() && !finished(error) {
                    // No purge entry is written, so the entries that recorded the purges are no
                    // stubs: the follow can run again, with its check of the rewrite.
                    write!(
                        f,
                        "{error}; nothing is purged, so `stemma purge --follow {remote} --apply` \
                         may run again"
                    )
                } else if left.is_empty() {
                    write!(f, "{error}; no blob is left to purge")
                } else {
                    write!(
                        f,
                        "{error}; still to purge, each with `stemma purge BLOB --apply`: {}",
                        left.join(", ")
                    )
                }
            }
        }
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
            Self::Apply { error, .. } => error.source(),
            Self::NoPurge { .. } | Self::Mismatch(_) => None,
        }
    }
}

impl Repository {
    /// Plans to follow the purges of `main` on the hub of `remote` and writes nothing (ADR-014,
    /// see the module documentation): derives the blobs, checks the rewrite, and plans the purge
    /// of each blob with [`plan_purge_with`](Self::plan_purge_with). Only a human may run it.
    ///
    /// # Errors
    ///
    /// [`FollowPurgeError::NoPurge`] if no entry `fetch` of the remote recorded a purge that the
    /// clone has not followed, [`FollowPurgeError::Mismatch`] if the rewrite does not give the new
    /// history, and [`FollowPurgeError::Plan`] with the errors of
    /// [`plan_purge_with`](Self::plan_purge_with), among them [`PurgeError::Agent`] for an agent
    /// before anything is read.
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
            plans: Vec::new(),
        };
        let removed: Vec<CommitId> = old
            .iter()
            .filter(|commit| !kept.contains(commit))
            .copied()
            .collect();
        if removed.is_empty() {
            // The clone holds nothing of the old history that the new one lacks: the purges
            // removed only commits that its fetches never brought. A commit of its own that
            // reached `main` on the hub by another branch is not part of that history.
            return Ok(plan);
        }
        plan.blobs = derive_blobs(objects, &kept, &removed).map_err(FollowPurgeError::Plan)?;
        plan.checks = check_rewrite(objects, &cuts, &old, &kept, &plan.blobs)?;
        for blob in &plan.blobs {
            let (blob, _) = self
                .check_purge(blob.object_id(), actor, authorizer)
                .map_err(FollowPurgeError::Plan)?;
            let (one, _) = self.plan_blob(blob, tags).map_err(FollowPurgeError::Plan)?;
            plan.plans.push(one);
        }
        Ok(plan)
    }

    /// Follows the purges of `main` on the hub of `remote`: plans with
    /// [`plan_follow`](Self::plan_follow), then purges each derived blob with
    /// [`apply_purge_with`](Self::apply_purge_with), in the order of the blob IDs.
    ///
    /// # Errors
    ///
    /// The errors of [`plan_follow`](Self::plan_follow), before anything is written, and
    /// [`FollowPurgeError::Apply`] if the purge of a blob is refused or stops: it names the purges that
    /// are made and the blobs that are left.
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
        let plan = self.plan_follow(remote, actor, authorizer, tags)?;
        let mut purged = Vec::with_capacity(plan.blobs.len());
        for (index, blob) in plan.blobs.iter().enumerate() {
            match self.apply_purge_with(blob.object_id(), actor, authorizer, tags) {
                Ok(one) => purged.push(one),
                Err(error) => {
                    // A purge that is finished but not flushed took its blob: it is not left.
                    let from = if finished(&error) { index + 1 } else { index };
                    return Err(FollowPurgeError::Apply {
                        remote: remote.clone(),
                        purged,
                        left: plan.blobs[from..].to_vec(),
                        error: Box::new(error),
                    });
                }
            }
        }
        Ok(FollowedPurge { plan, purged })
    }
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
    use crate::object::Blob;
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
        let last = FollowPurgeError::Apply {
            remote: remote.clone(),
            purged: Vec::new(),
            left: Vec::new(),
            error: Box::new(not_durable()),
        };
        assert!(last.made());
        let message = last.to_string();
        assert!(message.contains("entry 7"), "{message}");
        assert!(message.ends_with("no blob is left to purge"), "{message}");
        assert!(!message.contains("may run again"), "{message}");

        let later = Blob::new("later").id();
        let more = FollowPurgeError::Apply {
            remote,
            purged: Vec::new(),
            left: vec![later],
            error: Box::new(not_durable()),
        };
        let message = more.to_string();
        assert!(
            message.ends_with(&format!(
                "still to purge, each with `stemma purge BLOB --apply`: {later}"
            )),
            "{message}"
        );
    }
}
