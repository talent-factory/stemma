//! The purge of `main` on a hub (ADR-014, ADR-025, STEMMA-310): the one move of `main` after the
//! first push that is no move from its tip `T` to a merge `M`.
//!
//! A human owner by the register of `T` submits a signed purge statement (the old tip, the new
//! tip, a reason), which the hub holds and shows to every reader of the repository, and sends the
//! ref update whose evidence line names its hash. The accepting operation applies no gate to the
//! move. It asks who sends it, whether the statement fits the move, and what the new history
//! carries: a register and a policy that every later update reads, the sender as an owner in that
//! register, and no tag and no branch that keeps the old history (STEMMA-384). The lease of
//! another actor does not stop the move or the deletion of a branch that reaches the old history
//! in the update of a purge ([`Removal::exempt`]). From the entry on, a statement that lies before
//! it and names a commit that reaches a commit that the purge removed no longer counts
//! ([`voided_by_purges`](super::statement::voided_by_purges)), and no branch and no tag is set to
//! a commit that reaches a former tip of `main` which the present `main` does not reach, or a
//! commit that a purge removed ([`Repository::former_tip_reached`]). The hub fixes both while it
//! accepts the purge (STEMMA-399, [`Repository::fix_purge`]).
//! The old objects leave the store with the removal of unreachable objects (ADR-007), whose roots
//! are the references alone.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::statement::{reached_from, reaches_past, StatementError};
use super::{main_reference, AcceptError, Record, Sender};
use crate::conflict::AnyCommit;
use crate::history::{self, HistoryError};
use crate::object::CommitId;
use crate::protocol::held::HeldStatement;
use crate::protocol::record::{Move, RecordEntry};
use crate::protocol::refusal::{PurgeRefusal, RefusalReason};
use crate::protocol::statement::{Body, Purge};
use crate::protocol::{QualifiedName, Reason};
use crate::pull::TARGET;
use crate::refs::{BranchName, RefKind};
use crate::register::{Identity, ModeError};
use crate::repository::Repository;
use crate::store::ObjectStore;

/// The held purge statement that the evidence of a move of `main` names, or `None` if it names
/// none: the move then goes through the gate on a hub.
pub(super) fn purge_of<'a>(moved: &Move, held: &'a [HeldStatement]) -> Option<&'a HeldStatement> {
    let evidence = moved.evidence()?;
    held.iter()
        .find(|held| held.hash() == evidence && matches!(held.statement().body(), Body::Purge(_)))
}

/// The purge statement that names the move of `main` in `moves` as its evidence and fits it:
/// it names the old and the new commit of the move. `None` if `moves` holds no such move.
pub(super) fn purge_in<'a>(moves: &[Move], held: &'a [HeldStatement]) -> Option<&'a Purge> {
    let main = main_reference();
    let moved = moves.iter().find(|moved| moved.name() == &main)?;
    let Body::Purge(purge) = purge_of(moved, held)?.statement().body() else {
        return None;
    };
    (moved.old_commit() == Some(purge.old_tip()) && moved.new_commit() == Some(purge.new_tip()))
        .then_some(purge)
}

/// What a purge removes from `main`: the commits that the old tip reaches and the new tip does
/// not.
pub(super) struct Removal {
    /// The commits that the new tip reaches.
    kept: HashSet<CommitId>,
    /// The commits that the purge removes.
    removed: HashSet<CommitId>,
}

impl Removal {
    /// The commits that the new tip reaches.
    pub(super) fn kept(&self) -> &HashSet<CommitId> {
        &self.kept
    }

    /// The commits that the purge removes.
    pub(super) fn removed(&self) -> &HashSet<CommitId> {
        &self.removed
    }

    /// The removal of `purge`, read from the store, which holds the old tip while `main` names it.
    ///
    /// # Errors
    ///
    /// [`AcceptError::History`] if the history of the old or the new tip cannot be read, or the
    /// store does not hold the old tip, which `main` names: that is damage, not a purge that
    /// removes nothing.
    pub(super) fn of(store: &dyn ObjectStore, purge: &Purge) -> Result<Self, AcceptError> {
        let history = |error: HistoryError| AcceptError::History(Box::new(error));
        history::read_commit(store, purge.old_tip(), None).map_err(history)?;
        let kept = reached_from(store, purge.new_tip()).map_err(history)?;
        let removed = reached_from(store, purge.old_tip())
            .map_err(history)?
            .into_iter()
            .filter(|commit| !kept.contains(commit))
            .collect();
        Ok(Self { kept, removed })
    }

    /// Whether `tip` reaches a commit that the purge removes. The walk stops at a commit that
    /// the new tip reaches: its history is kept.
    ///
    /// # Errors
    ///
    /// [`AcceptError::History`] if the history of `tip` cannot be read.
    pub(super) fn reaches(
        &self,
        store: &dyn ObjectStore,
        tip: CommitId,
    ) -> Result<bool, AcceptError> {
        // The store of a hub holds every commit that a reference reaches, so an absent one is
        // damage.
        reaches_past(store, tip, &self.kept, &self.removed, |_, error| Err(error))
            .map_err(|error| AcceptError::History(Box::new(error)))
    }

    /// The branches other than `main` that `moves` moves or deletes and whose commit before the
    /// update reaches a commit that the purge removes (STEMMA-384). In the update of a purge the
    /// hub does not ask for their write ownership: the lease of another actor does not hold up the
    /// removal of a secret.
    ///
    /// # Errors
    ///
    /// [`AcceptError::History`] if the history of such a branch cannot be read.
    pub(super) fn exempt(
        &self,
        store: &dyn ObjectStore,
        moves: &[Move],
    ) -> Result<BTreeSet<QualifiedName>, AcceptError> {
        let mut exempt = BTreeSet::new();
        for moved in moves {
            let name = moved.name();
            if name.kind() != RefKind::Branch || name.name().as_str() == TARGET {
                continue;
            }
            if let Some(old) = moved.old_commit() {
                if self.reaches(store, old)? {
                    exempt.insert(name.clone());
                }
            }
        }
        Ok(exempt)
    }
}

impl Repository {
    /// The purge of `main` on a hub (see the module): `held` is the purge statement that the
    /// evidence of the move of `main` names, and `moves` all moves of the update, that one among
    /// them. `removal` is what the purge removes where the caller read it already. The inner
    /// error refuses the reference; the outer one is a failure of the hub.
    ///
    /// The checks, in this order: the sender is a human owner by the register of `T`, the
    /// statement is signed by the sender, it names the old and the new commit of the move, no
    /// record entry named it before, the register and the policy of the new tip can be used (and
    /// in a namespace repository, `namespace`, its namespace), that register holds the sender as
    /// an owner, and no tag and no branch other than `main` that stays after the update reaches a
    /// commit that the purge removes.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Register`], [`AcceptError::Policy`], and [`AcceptError::Namespace`] if the
    /// register, the policy, or the namespace of the new tip cannot be read from the store, and
    /// [`AcceptError::History`] if the history of the old tip, the new tip, a tag, or a branch
    /// cannot be read.
    pub(super) fn purge_on_hub(
        &self,
        held: &HeldStatement,
        sender: &Sender,
        record: &Record,
        moves: &[Move],
        namespace: bool,
        removal: Option<&Removal>,
    ) -> Result<Result<(), RefusalReason>, AcceptError> {
        let refuse = |verdict: PurgeRefusal| Ok(Err(RefusalReason::Purge(verdict)));
        let main = main_reference();
        let Some(moved) = moves.iter().find(|moved| moved.name() == &main) else {
            return refuse(PurgeRefusal::Tips);
        };
        let Body::Purge(purge) = held.statement().body() else {
            unreachable!("the evidence names a held purge statement")
        };
        let actor = sender.verified.actor();
        if !sender.register_of().is_owner(actor) {
            return refuse(PurgeRefusal::NotOwner);
        }
        if held.actor() != &Identity::of(actor) {
            return refuse(PurgeRefusal::Signer);
        }
        if moved.old_commit() != Some(purge.old_tip())
            || moved.new_commit() != Some(purge.new_tip())
        {
            return refuse(PurgeRefusal::Tips);
        }
        let hash = held.hash();
        let used =
            record.entries.iter().any(|entry| {
                entry.update().payload().moves().iter().any(|earlier| {
                    earlier.name() == moved.name() && earlier.evidence() == Some(hash)
                })
            });
        if used {
            return refuse(PurgeRefusal::Used);
        }
        // A commit that records an open conflict has no one tree to read a register from, and
        // `main` never holds one (ADR-019).
        match self.objects().get_any_commit(&purge.new_tip()) {
            Ok(Some(AnyCommit::Commit2(_))) => {
                let reason = Reason::from_message(&"the new tip records an open conflict");
                return refuse(PurgeRefusal::Unusable(reason));
            }
            Ok(_) => {}
            Err(error) => return Err(AcceptError::Register(Box::new(ModeError::Store(error)))),
        }
        let register = match self.usable(&purge.new_tip(), "the new tip", namespace)? {
            Ok(register) => register,
            Err(reason) => return refuse(PurgeRefusal::Unusable(reason)),
        };
        if !register.is_owner(actor) {
            return refuse(PurgeRefusal::OwnerMissing);
        }
        let read;
        let removal = match removal {
            Some(removal) => removal,
            None => {
                read = Removal::of(self.objects(), purge)?;
                &read
            }
        };
        if let Some(tag) = self.in_the_way(removal, moves, RefKind::Tag)? {
            return refuse(PurgeRefusal::Tag(tag));
        }
        if let Some(branch) = self.in_the_way(removal, moves, RefKind::Branch)? {
            return refuse(PurgeRefusal::Branch(branch));
        }
        Ok(Ok(()))
    }

    /// The first reference of `kind` other than `main` that stays after the update and reaches a
    /// commit that the purge removes from `main`. A reference that the update deletes does not
    /// stay, and one that it sets or moves stays at its new commit.
    fn in_the_way(
        &self,
        removal: &Removal,
        moves: &[Move],
        kind: RefKind,
    ) -> Result<Option<BranchName>, AcceptError> {
        let refs = self.refs();
        let stored = match kind {
            RefKind::Tag => refs.tags()?,
            RefKind::Branch => refs.branches()?,
        };
        let mut tips: BTreeMap<BranchName, CommitId> = stored.into_iter().collect();
        for moved in moves.iter().filter(|moved| moved.name().kind() == kind) {
            match moved.new_commit() {
                Some(commit) => tips.insert(moved.name().name().clone(), commit),
                None => tips.remove(moved.name().name()),
            };
        }
        tips.retain(|name, _| kind == RefKind::Tag || name.as_str() != TARGET);
        for (name, tip) in tips {
            if removal.reaches(self.objects(), tip)? {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    // The removed history does not come back (STEMMA-384).

    /// The first former tip of `main`, or commit that a purge removed, that `tip` reaches and
    /// that `main` at `present` does not, or `None`. The former tips are the commits that `main`
    /// held by the record (`entries`), so that part of the rule needs no state of the hub and
    /// holds after the old objects left the store. The removed commits below the former tips are
    /// those that the hub fixed for each purge ([`removed_by_purges`](Self::removed_by_purges)):
    /// the record names the tips of `main` and not the commits below them, and a branch on a
    /// commit that forked there reaches no former tip. Only a purge leaves a former tip that
    /// `main` does not reach, so without an entry that moved `main` other than by a fast-forward
    /// nothing is walked.
    ///
    /// Its limit: a purge that the hub accepted before it fixed the removed commits, and whose
    /// old tip the store no longer held when they were first asked for, is known by its former
    /// tips alone.
    ///
    /// # Errors
    ///
    /// [`AcceptError::History`] if the history of `present` or of `tip` cannot be read, and the
    /// errors of [`removed_by_purges`](Self::removed_by_purges).
    pub(super) fn former_tip_reached(
        &self,
        held: &[HeldStatement],
        entries: &[RecordEntry],
        present: Option<CommitId>,
        tip: CommitId,
        cache: &mut Option<FormerTips>,
    ) -> Result<Option<CommitId>, AcceptError> {
        let history = |error: HistoryError| AcceptError::History(Box::new(error));
        let store = self.objects();
        if cache.is_none() {
            let mut former = FormerTips::of(store, entries, present)?;
            if !former.unreached.is_empty() {
                let removed = self
                    .removed_by_purges(held, entries, &former.present)
                    .map_err(StatementError::into_accept)?;
                let present = &former.present;
                former.unreached.extend(
                    removed
                        .into_iter()
                        .filter(|commit| !present.contains(commit)),
                );
            }
            *cache = Some(former);
        }
        let former = cache.as_ref().expect("the former tips were read");
        if former.unreached.is_empty() {
            return Ok(None);
        }
        let mut seen = HashSet::new();
        let mut stack = vec![(tip, None)];
        while let Some((id, child)) = stack.pop() {
            if former.present.contains(&id) || !seen.insert(id) {
                continue;
            }
            if former.unreached.contains(&id) {
                return Ok(Some(id));
            }
            let commit = history::read_commit(store, id, child).map_err(history)?;
            stack.extend(commit.parents().iter().map(|&parent| (parent, Some(id))));
        }
        Ok(None)
    }
}

/// The former tips of `main` that the present `main` does not reach, read once per update.
pub(super) struct FormerTips {
    /// The commits that the present `main` reaches; empty where no entry moved `main` other than
    /// by a fast-forward, or `main` has no tip.
    present: HashSet<CommitId>,
    /// The former tips of `main` that the present `main` does not reach, and the commits that
    /// the purges removed, as far as the hub fixed them.
    unreached: HashSet<CommitId>,
}

impl FormerTips {
    fn of(
        store: &dyn ObjectStore,
        entries: &[RecordEntry],
        present: Option<CommitId>,
    ) -> Result<Self, AcceptError> {
        let none = Self {
            present: HashSet::new(),
            unreached: HashSet::new(),
        };
        let main = main_reference();
        // The first push creates `main`, which the record counts as no fast-forward; only a move
        // from one commit to another can leave a former tip behind.
        let rewound = entries.iter().any(|entry| {
            entry.is_fast_forward(&main) == Some(false)
                && entry.update().payload().moves().iter().any(|moved| {
                    moved.name() == &main
                        && moved.old_commit().is_some()
                        && moved.new_commit().is_some()
                })
        });
        let Some(present) = present.filter(|_| rewound) else {
            return Ok(none);
        };
        let reached =
            reached_from(store, present).map_err(|error| AcceptError::History(Box::new(error)))?;
        let unreached = entries
            .iter()
            .flat_map(|entry| entry.update().payload().moves())
            .filter(|moved| moved.name() == &main)
            .flat_map(|moved| [moved.old_commit(), moved.new_commit()])
            .flatten()
            .filter(|commit| !reached.contains(commit))
            .collect();
        Ok(Self {
            present: reached,
            unreached,
        })
    }
}
