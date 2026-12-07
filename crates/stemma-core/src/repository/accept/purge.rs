//! The purge of `main` on a hub (ADR-014, ADR-025, STEMMA-310): the one move of `main` after the
//! first push that is no move from its tip `T` to a merge `M`.
//!
//! A human owner by the register of `T` submits a signed purge statement (the old tip, the new
//! tip, a reason), which the hub holds and shows to every reader of the repository, and sends the
//! ref update whose evidence line names its hash. The accepting operation applies no gate to the
//! move. It asks who sends it, whether the statement fits the move, and what the new history
//! carries: a register and a policy that every later update reads, the sender as an owner in that
//! register, and no tag that keeps the old history. From the entry on, a statement that lies
//! before it and names a commit that the purge removed no longer counts
//! ([`voided_by_purges`](super::statement::voided_by_purges)).
//! The old objects leave the store with the removal of unreachable objects (ADR-007), whose roots
//! are the references alone.

use std::collections::{BTreeMap, HashSet};

use super::statement::reached_from;
use super::{AcceptError, Record, Sender};
use crate::conflict::AnyCommit;
use crate::history::{self, HistoryError};
use crate::object::CommitId;
use crate::protocol::held::HeldStatement;
use crate::protocol::record::Move;
use crate::protocol::refusal::{PurgeRefusal, RefusalReason};
use crate::protocol::statement::{Body, Purge};
use crate::protocol::Reason;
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

impl Repository {
    /// The purge of `main` on a hub (see the module): `held` is the purge statement that the
    /// evidence of `moved` names, and `moves` all moves of the update. The inner error refuses
    /// the reference; the outer one is a failure of the hub.
    ///
    /// The checks, in this order: the sender is a human owner by the register of `T`, the
    /// statement is signed by the sender, it names the old and the new commit of the move, no
    /// record entry named it before, the register and the policy of the new tip can be used (and
    /// in a namespace repository, `namespace`, its namespace policy), that
    /// register holds the sender as an owner, and no tag that stays after the update reaches a
    /// commit that the purge removes.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Register`], [`AcceptError::Policy`], and [`AcceptError::Namespace`] if the
    /// register, the policy, or the namespace policy of the new tip cannot be read from the store, and [`AcceptError::History`] if the history
    /// of the old tip, the new tip, or a tag cannot be read.
    pub(super) fn purge_on_hub(
        &self,
        moved: &Move,
        held: &HeldStatement,
        sender: &Sender,
        record: &Record,
        moves: &[Move],
        namespace: bool,
    ) -> Result<Result<(), RefusalReason>, AcceptError> {
        let refuse = |verdict: PurgeRefusal| Ok(Err(RefusalReason::Purge(verdict)));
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
        if let Some(tag) = self.tag_in_the_way(purge, moves)? {
            return refuse(PurgeRefusal::Tag(tag));
        }
        Ok(Ok(()))
    }

    /// The first tag that stays after the update and reaches a commit that the purge removes
    /// from `main`: one that the old tip reaches and the new tip does not. A tag that the update
    /// deletes does not stay, and one that it sets does.
    fn tag_in_the_way(
        &self,
        purge: &Purge,
        moves: &[Move],
    ) -> Result<Option<BranchName>, AcceptError> {
        let history = |error: HistoryError| AcceptError::History(Box::new(error));
        let mut tags: BTreeMap<BranchName, CommitId> = self.refs().tags()?.into_iter().collect();
        for moved in moves
            .iter()
            .filter(|moved| moved.name().kind() == RefKind::Tag)
        {
            match moved.new_commit() {
                Some(commit) => tags.insert(moved.name().name().clone(), commit),
                None => tags.remove(moved.name().name()),
            };
        }
        if tags.is_empty() {
            return Ok(None);
        }
        let store = self.objects();
        let kept = reached_from(store, purge.new_tip()).map_err(history)?;
        let removed: HashSet<CommitId> = reached_from(store, purge.old_tip())
            .map_err(history)?
            .into_iter()
            .filter(|commit| !kept.contains(commit))
            .collect();
        for (name, tip) in tags {
            // The walk stops at a commit that the new tip reaches: its history is kept.
            let mut seen = HashSet::new();
            let mut stack = vec![(tip, None)];
            while let Some((id, child)) = stack.pop() {
                if kept.contains(&id) || !seen.insert(id) {
                    continue;
                }
                if removed.contains(&id) {
                    return Ok(Some(name));
                }
                let commit = history::read_commit(store, id, child).map_err(history)?;
                stack.extend(commit.parents().iter().map(|&parent| (parent, Some(id))));
            }
        }
        Ok(None)
    }
}
