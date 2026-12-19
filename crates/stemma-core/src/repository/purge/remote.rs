//! The purge of a hub from a clone: `stemma purge BLOB --remote <name>` (ADR-014, ADR-025,
//! STEMMA-389).
//!
//! The purge reaches the hub first, and only after the receipt does the local purge of ADR-014
//! run. The steps of [`Repository::purge_remote`]:
//!
//! 1. Before anything is sent: an agent is refused, the authorizer is asked for `purge` with the
//!    blob, the blob must be in the store, the reason must be one line, the authorizer is asked
//!    for `push` and `submit` to the remote, and the remote must hold a pinned key of the hub.
//! 2. A fetch, so that the plan starts from the state of the hub. It writes its entry `fetch`
//!    and moves the remote references as any fetch does.
//! 3. The plan of the local purge, in which the remote references of this remote may name
//!    commits that the purge rewrites. Its refusals (a local tag without `--move-tags`, a
//!    reference of another remote) end the command before anything of the purge is sent. An open
//!    pull request whose head it rewrites does not: it is named
//!    ([`RemotePurge::open_pulls`]), and it holds the local purge back (ADR-025). `main` of the
//!    hub must hold the blob, as a purge statement moves `main` only.
//! 4. The rewritten commits are written into the store; nothing names them yet. Then the guard
//!    of a purge that this clone has not followed walks their history. The commits that the
//!    local purge makes later are the same ones, as the rewrite of a history without one blob
//!    has one result (ADR-014).
//! 5. The purge statement (old tip, new tip, reason) is signed by the key of the owner, then come
//!    the upload, the submission of the statement, and the ref update: `main` to its rewritten
//!    tip with the hash of the statement as its evidence, every other branch of the hub that the
//!    purge rewrites to its rewritten version, and every such tag deleted, as a tag never moves
//!    on a hub.
//! 6. A branch that holds the blob only in commits of its own reaches no removed commit, so the
//!    lease of another actor still guards it (ADR-025). The clone cannot tell the write owner of
//!    a branch of the hub, as only the record does; the hub answers such a branch with `leased`
//!    and the holder and the end of the lease. The update is then sent once more without these
//!    branches, which the result names. No other refusal is repeated, and `Stale` ends the
//!    command: the person agreed to a plan for another tip, and the statement is bound to it.
//! 7. After the receipt, one entry `push` with the remote references and the line `purge`, as
//!    the entry `fetch` of a purge that it recognized (STEMMA-386), and the anchor of the log.
//! 8. The local purge of ADR-014 ([`Repository::apply_purge_with`]). A branch that was left out,
//!    or an open pull request whose head the purge rewrites, holds it back; its failure is part
//!    of the result, as the hub is purged, and `stemma purge BLOB --apply` does it later. A pull
//!    request whose branch forked from the removed history is void after the purge and holds
//!    nothing back.
//!
//! The level of this code is 3 by ADR-004 (proposed): it signs and rewrites the shared history.

use std::collections::{BTreeSet, HashSet};
use std::error::Error;
use std::fmt;

use super::super::fetch::{FetchError, Fetched};
use super::super::push::PIECE_BYTES;
use super::super::push::{authorize_push, AnchorFailure, PushError, PushTarget, Uploaded};
use super::super::submit::{authorize_submit, Outcome, SubmitError};
use super::super::Repository;
use super::{ApplyPurgeError, Planner, PurgeError, PurgePlan, Purged, TagPolicy};
use crate::object::{CommitId, ObjectId};
use crate::oplog::{Entry, ReceivedPurge};
use crate::protocol::anchor::HeldAnchor;
use crate::protocol::held::StatementRefusal;
use crate::protocol::record::{HubAddress, RecordEntry, SealError};
use crate::protocol::refusal::{RefusalReason, Refused};
use crate::protocol::statement::{
    is_reason, Body, Purge, Statement, StatementHash, StatementProblem,
};
use crate::protocol::{ErrorMessage, QualifiedName};
use crate::refs::{BranchName, RefKind};
use crate::register::Identity;
use crate::remote::{RemoteName, RemoteRefName};
use crate::signature::Signer;
use crate::store::StoreError;
use crate::{Actor, Authorizer};

/// A branch of the hub other than `main` that the purge rewrites, with its commit before and
/// after the purge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubBranch {
    /// The name of the branch on the hub.
    pub name: BranchName,
    /// Its commit before the purge.
    pub old: CommitId,
    /// Its rewritten commit.
    pub new: CommitId,
    /// Whether its commit before the purge reaches a commit that the purge removes from `main`.
    /// Such a branch moves whatever its lease says (ADR-025); one that holds the blob only in
    /// commits of its own moves only by its ordinary rule.
    pub reaches_removed: bool,
}

/// A branch of the hub that the update left out: it holds the blob only in commits of its own,
/// and another actor holds its lease. The secret stays on the hub in it, and the local purge
/// follows once it is moved or deleted (ADR-025).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    /// The name of the branch on the hub.
    pub name: BranchName,
    /// The write owner of the branch.
    pub holder: Identity,
    /// The end of the lease, in seconds since the Unix epoch, by the time of the hub.
    pub expires: i64,
}

/// What `purge --remote` does on the hub and in the clone: the plan of the local purge, in which
/// the remote references of the remote may name rewritten commits, and the moves of the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePurge {
    plan: PurgePlan,
    remote: RemoteName,
    main: (CommitId, CommitId),
    branches: Vec<HubBranch>,
    tags: Vec<(BranchName, CommitId)>,
    open_pulls: Vec<u64>,
}

impl RemotePurge {
    /// The plan of the local purge. Its rewrites hold those of the hub as well.
    pub fn plan(&self) -> &PurgePlan {
        &self.plan
    }

    /// The remote whose hub is purged.
    pub fn remote(&self) -> &RemoteName {
        &self.remote
    }

    /// The tip of `main` on the hub before the purge.
    pub fn old_main(&self) -> CommitId {
        self.main.0
    }

    /// The tip of `main` on the hub after the purge.
    pub fn new_main(&self) -> CommitId {
        self.main.1
    }

    /// The other branches of the hub that the purge rewrites, sorted by name.
    pub fn branches(&self) -> &[HubBranch] {
        &self.branches
    }

    /// The tags of the hub that the purge deletes, with their commits, sorted by name. A tag
    /// never moves on a hub; a later push can set it again.
    pub fn tags(&self) -> &[(BranchName, CommitId)] {
        &self.tags
    }

    /// The numbers of the open pull requests whose head the purge rewrites, sorted. They do not
    /// stop the purge of the hub; the local purge waits until a person has closed them
    /// (ADR-025). One whose branch forked from the removed history is void after the purge.
    pub fn open_pulls(&self) -> &[u64] {
        &self.open_pulls
    }

    /// The moves of the hub, each target once: `main` with the evidence, the branches unless
    /// `left_out` names them, and the deletions of the tags.
    fn targets(&self, evidence: StatementHash, left_out: &[LeftOut]) -> Vec<PushTarget> {
        let main = BranchName::try_new("main").expect("`main` is a branch name");
        let mut targets = vec![PushTarget {
            name: QualifiedName::new(RefKind::Branch, main),
            new: Some(self.main.1),
            evidence: Some(evidence),
        }];
        for branch in &self.branches {
            if left_out.iter().any(|left| left.name == branch.name) {
                continue;
            }
            targets.push(PushTarget::new(
                QualifiedName::new(RefKind::Branch, branch.name.clone()),
                Some(branch.new),
            ));
        }
        for (name, _) in &self.tags {
            targets.push(PushTarget::new(
                QualifiedName::new(RefKind::Tag, name.clone()),
                None,
            ));
        }
        targets
    }
}

/// What `purge --remote` did. The hub holds the purge in any case; the local purge may have
/// failed or been held back ([`local`](Self::local)).
#[derive(Debug)]
#[non_exhaustive]
pub struct RemotePurged {
    /// What the fetch at the start did.
    pub fetched: Fetched,
    /// The purge as it was planned after the fetch.
    pub purge: RemotePurge,
    /// The hash of the purge statement, which the hub holds with its reason.
    pub statement: StatementHash,
    /// The receipt of the hub.
    pub receipt: RecordEntry,
    /// The entry `push`, or `None` if a fetch in between had moved the remote references.
    pub entry: Option<Entry>,
    /// The branches that the update left out for their lease, sorted by name.
    pub left_out: Vec<LeftOut>,
    /// What the uploads carried.
    pub uploaded: Uploaded,
    /// The confirmation of the anchor that was sent after the entry, or why it is missing.
    pub anchor: Result<HeldAnchor, AnchorFailure>,
    /// The local purge, or why it failed. A branch that was left out, or an open pull request
    /// whose head the purge rewrites, holds it back; `stemma purge BLOB --apply` does it later
    /// and makes the same commits as the hub holds.
    pub local: Result<Purged, ApplyPurgeError>,
}

impl Repository {
    /// Plans `purge BLOB --remote <name>` from the remote references as the last fetch or push
    /// left them, and sends nothing (STEMMA-389). The plan of the local purge is the one of
    /// [`plan_purge_with`](Self::plan_purge_with), except that the remote references of
    /// `remote` may name commits that it rewrites; their rewritten commits are the moves of the
    /// hub.
    ///
    /// # Errors
    ///
    /// The errors of [`plan_purge_with`](Self::plan_purge_with), with
    /// [`PurgeError::RemoteReference`] only for a remote reference of another remote;
    /// [`RemotePurgeError::NotOnMain`] if `main` of the hub, as this clone knows it, does not
    /// hold the blob.
    pub fn plan_remote_purge(
        &self,
        blob: ObjectId,
        remote: &RemoteName,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
    ) -> Result<RemotePurge, RemotePurgeError> {
        self.require_oplog("purge")
            .map_err(|error| RemotePurgeError::Plan(PurgeError::Refs(error)))?;
        let (blob, _) = self
            .check_purge(blob, actor, authorizer)
            .map_err(RemotePurgeError::Plan)?;
        self.plan_remote(blob, remote, tags).map(|(purge, _)| purge)
    }

    /// Purges a blob on the hub of `remote` first and then in this clone (ADR-014, ADR-025,
    /// STEMMA-389); the module documentation lists the steps. `reason` goes into the purge
    /// statement, which every reader of the repository sees, and `signer` signs it and the ref
    /// update. A remote that asks for a sign-in is signed in on `transport` by the caller first.
    ///
    /// # Errors
    ///
    /// Before anything is sent: [`RemotePurgeError::Plan`] for the errors of
    /// [`plan_purge_with`](Self::plan_purge_with) before the fetch, among them
    /// [`PurgeError::Agent`] for an agent; [`RemotePurgeError::Reason`] for a reason that is not
    /// one line; [`RemotePurgeError::Push`] for a refusal of the authorizer for `push` or a
    /// remote without a pinned key, and [`RemotePurgeError::Statement`] for a refusal of the
    /// authorizer for `submit`; [`RemotePurgeError::Fetch`] if the fetch fails.
    ///
    /// After the fetch, which wrote its entry, and before anything of the purge is sent:
    /// [`RemotePurgeError::Planned`] for the refusals and failures of the plan;
    /// [`RemotePurgeError::NotOnMain`] if `main` of the hub does not hold the blob;
    /// [`RemotePurgeError::Objects`] if the rewritten commits cannot be written;
    /// [`RemotePurgeError::Push`] for the guard of a purge that this clone has not followed and
    /// an entry that would be too large; [`RemotePurgeError::Sign`] if the statement cannot be
    /// signed.
    ///
    /// On the hub, with no reference of the hub and no local branch moved:
    /// [`RemotePurgeError::Push`] for the upload, a refusal of the hub, and a stale update;
    /// [`RemotePurgeError::Statement`] if the submission fails, and
    /// [`RemotePurgeError::StatementRefused`] if the hub refuses the statement. With the outcome
    /// on the hub not known, [`RemotePurgeError::Push`] with [`PushError::outcome_unknown`]: a
    /// fetch says whether the hub moved, and if it did, it records the purge and the clone is
    /// guarded from then on until its local purge.
    ///
    /// After the receipt: [`RemotePurgeError::Push`] with [`PushError::Unrecorded`]. A failure of
    /// the local purge is no error: [`RemotePurged::local`] holds it.
    #[allow(clippy::too_many_arguments)]
    pub fn purge_remote(
        &self,
        blob: ObjectId,
        remote: &RemoteName,
        hub: &HubAddress,
        reason: &str,
        transport: &mut dyn crate::transport::Transport,
        signer: &dyn Signer,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        tags: TagPolicy,
    ) -> Result<RemotePurged, RemotePurgeError> {
        self.require_oplog("purge")
            .map_err(|error| RemotePurgeError::Plan(PurgeError::Refs(error)))?;
        // Step 1: nothing is sent before an agent, the authorizer, the blob, the reason, and the
        // pinned key are judged.
        let (blob_id, _) = self
            .check_purge(blob, actor, authorizer)
            .map_err(RemotePurgeError::Plan)?;
        if !is_reason(reason) {
            return Err(RemotePurgeError::Reason(StatementProblem::Reason));
        }
        let allowed = authorize_push(remote, actor, authorizer).map_err(RemotePurgeError::Push)?;
        authorize_submit(remote, actor, authorizer).map_err(RemotePurgeError::Statement)?;
        self.pinned_remote(remote).map_err(RemotePurgeError::Push)?;

        // Step 2: the fetch.
        let fetched = self
            .fetch(remote, transport, actor, authorizer)
            .map_err(RemotePurgeError::Fetch)?;
        let fetch_entry = fetched.entry.as_ref().map(Entry::number);
        let planned = |error: RemotePurgeError| match error {
            RemotePurgeError::Plan(source) => RemotePurgeError::Planned {
                fetch_entry,
                source: Box::new(source),
            },
            other => other,
        };

        // Step 3: the plan, whose refusals end the command here.
        let (purge, planner) = self.plan_remote(blob_id, remote, tags).map_err(planned)?;
        let config = self.pinned_remote(remote).map_err(RemotePurgeError::Push)?;

        // Step 4: the rewritten commits, which nothing names yet, and the guard of a purge that
        // this clone has not followed, which walks their history in the store.
        let batch = self.objects().batch();
        for object in planner.new_objects(&purge.plan.rewrites) {
            object.put(&batch).map_err(RemotePurgeError::Objects)?;
        }
        batch.finish().map_err(RemotePurgeError::Objects)?;
        drop(planner);
        let tips: Vec<CommitId> = std::iter::once(purge.main.1)
            .chain(purge.branches.iter().map(|branch| branch.new))
            .collect();
        self.refuse_unfollowed(&tips)
            .map_err(|error| RemotePurgeError::Push(PushError::Unfollowed(error)))?;

        // Step 5: the statement, the upload, the submission, and the ref update.
        let body = Purge::try_new(Some(config.repository), purge.main.0, purge.main.1, reason)
            .map_err(RemotePurgeError::Reason)?;
        let statement =
            Statement::sign(Body::Purge(body), signer).map_err(RemotePurgeError::Sign)?;
        let mut left_out: Vec<LeftOut> = Vec::new();
        let moves = self
            .moves_of(remote, &purge.targets(statement.hash(), &left_out))
            .map_err(RemotePurgeError::Push)?;
        // For the size check only: the recorded line `purge` names the identity of the receipt
        // (`held.actor()`, step 7); the id of this human owner stands in for it (an agent was
        // refused in step 1).
        let identity = match actor.view() {
            crate::ActorRef::Human { id } => Identity::human(id).ok(),
            _ => None,
        };
        let line = identity.map(|actor| ReceivedPurge {
            old: purge.main.0,
            new: purge.main.1,
            actor,
        });
        self.require_entry_fits(remote, &moves, line.as_ref(), actor)
            .map_err(RemotePurgeError::Push)?;
        let mut uploaded = Uploaded::default();
        self.upload_moves(remote, &moves, transport, PIECE_BYTES, &mut uploaded)
            .map_err(RemotePurgeError::Push)?;
        let held = match self
            .submit_signed(remote, &statement, transport, actor, authorizer)
            .map_err(RemotePurgeError::Statement)?
        {
            Outcome::Held(held) => held,
            Outcome::Refused(refusal) => return Err(RemotePurgeError::StatementRefused(refusal)),
        };
        let receipt = match self.sign_and_send(
            &config,
            hub,
            moves,
            transport,
            signer,
            PIECE_BYTES,
            &mut uploaded,
        ) {
            Ok(receipt) => receipt,
            // Step 6: the branches that their lease keeps out, once.
            Err(PushError::Refused(ErrorMessage::Refused(Refused::References(refused))))
                if leased_only(&refused, &purge).is_some() =>
            {
                left_out = leased_only(&refused, &purge).unwrap_or_default();
                let moves = self
                    .moves_of(remote, &purge.targets(statement.hash(), &left_out))
                    .map_err(RemotePurgeError::Push)?;
                self.sign_and_send(
                    &config,
                    hub,
                    moves,
                    transport,
                    signer,
                    PIECE_BYTES,
                    &mut uploaded,
                )
                .map_err(RemotePurgeError::Push)?
            }
            Err(error) => return Err(RemotePurgeError::Push(error)),
        };

        // Step 7: the entry `push` with the line `purge`, and the anchor.
        let unrecorded = |source: PushError| {
            RemotePurgeError::Push(PushError::Unrecorded {
                receipt: Box::new(receipt.clone()),
                source: Box::new(source),
            })
        };
        let line = ReceivedPurge {
            old: purge.main.0,
            new: purge.main.1,
            actor: held.actor().clone(),
        };
        let lock = self
            .refs_store()
            .lock_writer(&allowed)
            .map_err(|error| unrecorded(PushError::Refs(error)))?;
        let (entry, _) = self
            .record_push(&lock, remote, &config, &receipt, None, Some(line), actor)
            .map_err(unrecorded)?;
        drop(lock);
        let anchor = self.send_anchor(remote, hub, transport, signer);

        // Step 8: the local purge.
        let local = self.apply_purge_with(blob, actor, authorizer, tags);
        Ok(RemotePurged {
            fetched,
            purge,
            statement: statement.hash(),
            receipt,
            entry,
            left_out,
            uploaded,
            anchor,
            local,
        })
    }

    /// The plan of `purge --remote` and the planner with the rewritten objects in memory.
    fn plan_remote(
        &self,
        blob: crate::object::BlobId,
        remote: &RemoteName,
        tags: TagPolicy,
    ) -> Result<(RemotePurge, Planner<'_>), RemotePurgeError> {
        let (plan, planner) = self
            .plan_blobs_for(&[blob], tags, Some(remote))
            .map_err(RemotePurgeError::Plan)?;
        let references = self
            .refs()
            .remote_refs()
            .map_err(|error| RemotePurgeError::Plan(PurgeError::Refs(error)))?;
        let main = BranchName::try_new("main").expect("`main` is a branch name");
        let rewritten = |commit: CommitId| {
            planner
                .commits
                .get(&commit)
                .copied()
                .filter(|new| *new != commit)
        };
        let ours: Vec<(&RemoteRefName, CommitId)> = references
            .iter()
            .filter(|(name, _)| name.remote == *remote)
            .map(|(name, reference)| (name, reference.commit))
            .collect();
        let old_main = ours
            .iter()
            .find(|(name, _)| name.kind == RefKind::Branch && name.name == main)
            .map(|(_, commit)| *commit);
        let Some((old, new)) = old_main.and_then(|old| rewritten(old).map(|new| (old, new))) else {
            return Err(RemotePurgeError::NotOnMain {
                remote: remote.clone(),
                main: old_main,
            });
        };
        let removed = removed_commits(&planner, old, &plan);
        let mut branches = Vec::new();
        let mut deleted = Vec::new();
        for (name, commit) in &ours {
            let Some(rewrite) = rewritten(*commit) else {
                continue;
            };
            match name.kind {
                RefKind::Branch if name.name == main => {}
                RefKind::Branch => branches.push(HubBranch {
                    name: name.name.clone(),
                    old: *commit,
                    new: rewrite,
                    reaches_removed: reaches(&planner, *commit, &removed),
                }),
                RefKind::Tag => deleted.push((name.name.clone(), *commit)),
            }
        }
        branches.sort_by(|a, b| a.name.cmp(&b.name));
        deleted.sort();
        let mut open_pulls = planner.held_open.clone();
        open_pulls.sort_unstable();
        open_pulls.dedup();
        let purge = RemotePurge {
            plan,
            remote: remote.clone(),
            main: (old, new),
            branches,
            tags: deleted,
            open_pulls,
        };
        Ok((purge, planner))
    }
}

/// The commits that the purge removes from `main` of the hub: those that the old tip reaches
/// and that are rewritten. Every commit of the old history that the purge does not rewrite stays
/// reachable from the new tip, as a rewritten commit keeps its parents, rewritten or not.
fn removed_commits(planner: &Planner<'_>, old: CommitId, plan: &PurgePlan) -> HashSet<CommitId> {
    let rewritten: HashSet<CommitId> = plan.rewrites().iter().map(|(old, _)| *old).collect();
    let mut removed = HashSet::new();
    let mut seen = HashSet::new();
    let mut stack = vec![old];
    while let Some(commit) = stack.pop() {
        if !seen.insert(commit) {
            continue;
        }
        if rewritten.contains(&commit) {
            removed.insert(commit);
        }
        if let Some((_, parents)) = planner.commit_links.get(&commit) {
            stack.extend(parents.iter().copied());
        }
    }
    removed
}

/// Whether the history of `commit` holds a commit of `removed`. The planner walked every root,
/// so it knows the parents of each commit of the history.
fn reaches(planner: &Planner<'_>, commit: CommitId, removed: &HashSet<CommitId>) -> bool {
    let mut seen = HashSet::new();
    let mut stack = vec![commit];
    while let Some(next) = stack.pop() {
        if removed.contains(&next) {
            return true;
        }
        if !seen.insert(next) {
            continue;
        }
        if let Some((_, parents)) = planner.commit_links.get(&next) {
            stack.extend(parents.iter().copied());
        }
    }
    false
}

/// The branches of a refusal if every refused reference is a branch of the purge other than
/// `main` that holds the blob only in commits of its own, refused for its lease; otherwise
/// `None`, and the refusal ends the command.
fn leased_only(
    refused: &crate::protocol::refusal::RefusedReferences,
    purge: &RemotePurge,
) -> Option<Vec<LeftOut>> {
    let mut left = Vec::new();
    for reference in refused.references() {
        let RefusalReason::Leased { holder, expires } = reference.reason() else {
            return None;
        };
        let name = reference.name();
        let branch = purge.branches.iter().find(|branch| {
            name.kind() == RefKind::Branch && *name.name() == branch.name && !branch.reaches_removed
        })?;
        left.push(LeftOut {
            name: branch.name.clone(),
            holder: holder.clone(),
            expires: *expires,
        });
    }
    let names: BTreeSet<&BranchName> = left.iter().map(|left| &left.name).collect();
    (names.len() == left.len() && !left.is_empty()).then_some(left)
}

/// Why `purge --remote` failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemotePurgeError {
    /// The plan of the local purge failed or refused, before anything was sent: an agent, the
    /// authorizer, the blob, a tag, a reference of another remote, or a failure to read (see
    /// [`PurgeError`]). An open pull request does not refuse it ([`RemotePurge::open_pulls`]).
    Plan(PurgeError),
    /// The plan of the local purge failed or refused after the fetch, which wrote its entry
    /// (`fetch_entry`, if anything moved). Nothing of the purge was sent.
    Planned {
        /// The number of the entry `fetch` of step 2, if it wrote one.
        fetch_entry: Option<u64>,
        /// What the plan found.
        source: Box<PurgeError>,
    },
    /// The reason is not one line of 1 to 1024 bytes without a control character and without a
    /// space at its ends. Nothing was sent.
    Reason(StatementProblem),
    /// The fetch at the start failed. Nothing of the purge was sent.
    Fetch(FetchError),
    /// `main` of the hub does not hold the blob, or this clone has no remote reference `main` of
    /// the remote. A purge statement moves `main` only; a branch of the hub that holds the blob
    /// is moved or deleted with `push`. Nothing was sent after the fetch.
    NotOnMain {
        /// The remote.
        remote: RemoteName,
        /// The commit of its remote reference `main`, if there is one.
        main: Option<CommitId>,
    },
    /// The rewritten commits could not be written into the store. Nothing was sent after the
    /// fetch.
    Objects(StoreError),
    /// The purge statement could not be signed. Nothing of the purge was sent; the rewritten
    /// commits are in the store of the clone only.
    Sign(SealError),
    /// The authorizer refused `submit` before anything was sent, or the submission of the purge
    /// statement failed. With [`SubmitError::Sent`] the hub may hold it; it is bound to the old
    /// tip and moves nothing without the ref update.
    Statement(SubmitError),
    /// The hub refused the purge statement, for this reason. Nothing moved.
    StatementRefused(StatementRefusal),
    /// The push of the purge failed: before anything was sent, on the hub with nothing moved, with
    /// the outcome not known, or after the receipt ([`PushError::Unrecorded`]). A stale update is
    /// not repeated.
    Push(PushError),
}

impl RemotePurgeError {
    /// Whether it is not known whether the hub holds the purge: the update got no answer or its
    /// receipt could not be checked. A fetch says it. A purge that the hub holds and the clone
    /// did not record carries its [`receipt`](Self::receipt).
    pub fn outcome_unknown(&self) -> bool {
        matches!(self, Self::Push(error) if error.outcome_unknown())
    }

    /// The receipt of the hub, if the hub accepted the purge and the clone did not record it.
    pub fn receipt(&self) -> Option<&RecordEntry> {
        match self {
            Self::Push(error) => error.receipt(),
            _ => None,
        }
    }
}

impl fmt::Display for RemotePurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(error) => error.fmt(f),
            Self::Planned {
                fetch_entry,
                source,
            } => {
                f.write_str("could not plan the purge: ")?;
                source.reason(f)?;
                match fetch_entry {
                    Some(entry) => write!(
                        f,
                        "; nothing of the purge was sent, and the fetch before it wrote entry \
                         {entry}"
                    ),
                    None => f.write_str("; nothing of the purge was sent"),
                }
            }
            Self::Reason(problem) => write!(
                f,
                "the reason of the purge cannot be used: {problem}; nothing was sent"
            ),
            Self::Fetch(error) => write!(
                f,
                "the fetch before the purge failed: {error}; nothing of the purge was sent"
            ),
            Self::NotOnMain { remote, main: None } => write!(
                f,
                "this clone knows no `main` of `{remote}`; a purge of the hub moves `main`, and \
                 nothing of the purge was sent"
            ),
            Self::NotOnMain {
                remote,
                main: Some(main),
            } => write!(
                f,
                "`main` of `{remote}` at {main} does not hold the blob: a purge of the hub moves \
                 `main` only, so move or delete a branch or a tag of the hub that holds it with \
                 `stemma push`; nothing of the purge was sent"
            ),
            Self::Objects(error) => write!(
                f,
                "the rewritten commits could not be written: {error}; nothing of the purge was \
                 sent"
            ),
            Self::Sign(error) => write!(
                f,
                "the purge statement could not be signed: {error}; nothing moved on the hub"
            ),
            Self::Statement(error) => write!(
                f,
                "the purge statement could not be submitted: {error}; nothing moved on the hub"
            ),
            Self::StatementRefused(refusal) => write!(
                f,
                "the hub refused the purge statement: {refusal}; no reference of the hub and no \
                 branch of this clone moved"
            ),
            Self::Push(error @ PushError::Unrecorded { receipt, .. }) => write!(
                f,
                "the hub holds the purge as record entry {}, but this clone did not record it: \
                 {error}",
                receipt.number()
            ),
            Self::Push(error) => write!(f, "the purge of the hub failed: {error}"),
        }
    }
}

impl Error for RemotePurgeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Plan(error) => error.source(),
            Self::Planned { source, .. } => source.source(),
            Self::Fetch(error) => Some(error),
            Self::Objects(error) => Some(error),
            Self::Sign(error) => Some(error),
            Self::Statement(error) => Some(error),
            Self::Push(error) => Some(error),
            Self::Reason(_) | Self::NotOnMain { .. } | Self::StatementRefused(_) => None,
        }
    }
}
