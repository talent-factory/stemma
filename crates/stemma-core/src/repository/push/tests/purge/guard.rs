//! Tests of the guard of a clone that has not followed a purge of `main` on its hub
//! (STEMMA-387, ADR-025): `merge`, `rebase`, `pr merge` and `push` refuse while they would bring
//! removed commits along, before they write a snapshot, a commit or a reference or send anything
//! (`pr merge` with a hub after the fetch of its attempt), also in a clone that never held the old
//! tip; a command that brings none along works as before, and after the local purge all of them
//! work again.

use super::*;
use crate::object::Blob;
use crate::policy::RiskLevel;
use crate::refs::RefKind;
use crate::remote::RemoteRefName;
use crate::repository::{
    MergeBranchError, Merged, RebaseError, Rebased, Revision, Unfollowed, UnfollowedError,
};

impl Purging {
    /// Mia deletes `feature`, whose head holds the blob of `docs/a.md` in a commit of its own,
    /// and the owner purges `main` of the hub to a commit on the root that does not hold it,
    /// deleting the branches `deleted` that reach a removed commit in the same update. Returns
    /// the new tip.
    fn purge_to_rewritten(&mut self, deleted: &[&str]) -> CommitId {
        let feature = self.move_to("heads/feature", None);
        self.send(vec![feature], &mia()).unwrap();
        let rewritten = self.rewritten(&register_of().encode());
        let statement = self.statement(rewritten, &daniel());
        self.submit(&statement).unwrap();
        let mut moves = vec![self.main_to(rewritten, Some(statement.hash()))];
        moves.extend(deleted.iter().map(|name| self.move_to(name, None)));
        self.send(moves, &daniel()).unwrap();
        rewritten
    }

    /// Fetches into `clone` from the hub.
    fn follow(&mut self, clone: &Repository) {
        clone
            .fetch(&origin(), &mut self.m.f.wire, &human("ana"), &AllowAll)
            .unwrap();
    }

    /// Lands a second pull request of Mia on `main` of the hub through the clone of Daniel, so
    /// that `main` moves past the merge, and returns its tip.
    pub(super) fn land_another(&mut self) -> CommitId {
        self.land_another_with(|_| {})
    }

    /// [`land_another`](Self::land_another), which calls `pushed` once the branch `second` is on
    /// the hub and before it is merged into `main`.
    pub(super) fn land_another_with(&mut self, pushed: impl FnOnce(&mut Self)) -> CommitId {
        let tip = self.merged;
        let head = self.child_of("mia", tip, "docs/b.md");
        self.m.f.set("second", head);
        let target = PushTarget::new(name("heads/second"), Some(head));
        self.m.f.push_by(&mia(), &[target], PIECE_BYTES).unwrap();
        pushed(self);
        let clone = self.m.f.clone.clone();
        let opening =
            Opening::try_new(Some(repository_id()), branch("second"), head, vec![], None).unwrap();
        let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
        let entry =
            PullEntry::open(now(), human("mia"), branch("second"), head, vec![], None).unwrap();
        let number = by_hand::pull_naming(&clone, &human("mia"), entry, &opening).number();
        self.hub().submit(&opening);
        let checked =
            Checked::try_new(Some(repository_id()), head, Some(tip), CheckResult::Pass).unwrap();
        let check = Statement::sign(Body::Check(checked), &ana()).unwrap();
        by_hand::check_naming(
            &clone,
            &human("ana"),
            now(),
            (head, Some(tip), CheckResult::Pass),
            &check,
        );
        self.hub().submit(&check);
        let approval = Approval::new(Some(repository_id()), opening.hash(), head);
        let approval = Statement::sign(Body::Approval(approval), &bot()).unwrap();
        let entry = PullEntry::approve(now(), bot_actor(), number, head).unwrap();
        by_hand::pull_naming(&clone, &bot_actor(), entry, &approval);
        self.hub().submit(&approval);
        let merged = clone
            .merge_gate_remote(
                number,
                &Mode::Enforcing(register_of()),
                &origin(),
                &address(),
                &mut self.m.f.wire,
                &daniel(),
                &human("daniel"),
                &AllowAll,
            )
            .unwrap()
            .commit;
        assert_eq!(self.hub().branch("main"), Some(merged));
        merged
    }
}

/// The remote reference `main` of the hub, as a target of a rebase.
fn remote_main() -> Revision {
    Revision::Remote(RemoteRefName {
        remote: origin(),
        kind: RefKind::Branch,
        name: branch("main"),
    })
}

/// The refusal of the guard inside an error of a command.
fn refusal(error: &UnfollowedError) -> &Unfollowed {
    match error {
        UnfollowedError::Refused(found) => found,
        other => panic!("{other:?}"),
    }
}

/// What a refused command must leave as it was: the log, the branches, and the working-copy
/// commit of `clone`.
fn state_of(clone: &Repository) -> (usize, Vec<(BranchName, CommitId)>, CommitId) {
    (
        clone.oplog().entries().unwrap().len(),
        clone.refs().branches().unwrap(),
        clone.refs().working_copy().unwrap(),
    )
}

#[test]
fn a_rebase_of_the_old_main_onto_the_new_one_is_refused_before_anything_is_written() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    assert_eq!(clone.refs().branch(&branch("main")).unwrap(), Some(merged));
    let before = state_of(&clone);

    let error = clone
        .rebase(&remote_main(), &human("daniel"), &AllowAll)
        .unwrap_err();

    let RebaseError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        refusal(error),
        &Unfollowed {
            commit: merged,
            old: merged,
            new,
            owner: Identity::human("daniel").unwrap(),
        }
    );
    let message = error.to_string();
    assert!(message.contains("has not followed the purge"), "{message}");
    assert!(message.contains("stemma purge BLOB --apply"), "{message}");
    assert_eq!(state_of(&clone), before, "no snapshot and no entry");
}

#[test]
fn a_merge_that_brings_a_removed_commit_along_is_refused_before_anything_is_written() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    // A branch on the new history, merged into the old `main`.
    let fresh = p.child_of("daniel", new, "docs/fresh.md");
    p.m.f.set("fresh", fresh);
    let before = state_of(&clone);

    let error = clone
        .merge(&branch("fresh"), None, &human("daniel"), &AllowAll)
        .unwrap_err();

    let MergeBranchError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, merged);
    assert_eq!(state_of(&clone), before, "no snapshot and no entry");
}

#[test]
fn a_push_that_brings_a_removed_commit_along_is_refused_and_a_clean_one_goes_through() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    let record = p.hub().entries().len();

    // A branch that forked from the removed merge, the former tip: the hub would refuse it as
    // well, but the clone refuses it before it sends anything and names the way on.
    let side = p.child_of("daniel", merged, "docs/side.md");
    let error = p.m.f.push("heads/side", side).unwrap_err();
    let PushError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, side);
    assert_eq!(p.hub().entries().len(), record, "nothing was sent");
    assert_eq!(p.hub().branch("side"), None);

    // A branch on the new history brings no removed commit along.
    let fresh = p.child_of("daniel", new, "docs/fresh.md");
    p.m.f.push("heads/fresh", fresh).unwrap().unwrap();
    assert_eq!(p.hub().branch("fresh"), Some(fresh));
}

#[test]
fn a_pr_merge_of_a_branch_that_forked_from_the_removed_history_is_refused() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    // The person moved the local `main` to the new history, but kept a branch that forked from
    // the removed merge, and opened a pull request of it after the fetch.
    p.m.f.set("main", new);
    let head = p.child_of("mia", merged, "docs/side.md");
    p.m.f.set("side", head);
    let opening =
        Opening::try_new(Some(repository_id()), branch("side"), head, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("side"), head, vec![], None).unwrap();
    let number = by_hand::pull_naming(&clone, &human("mia"), entry, &opening).number();
    let record = p.hub().entries().len();

    let error = clone
        .merge_gate_remote(
            number,
            &Mode::Enforcing(register_of()),
            &origin(),
            &address(),
            &mut p.m.f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap_err();

    let RemoteMergeError::Gate(gate) = &error else {
        panic!("{error:?}");
    };
    let GateError::Unfollowed(error) = gate.as_ref() else {
        panic!("{gate:?}");
    };
    assert_eq!(refusal(error).commit, head);
    assert_eq!(p.hub().entries().len(), record, "nothing was sent");
    assert_eq!(clone.refs().branch(&branch("main")).unwrap(), Some(new));
}

#[test]
fn the_guard_works_in_a_clone_that_never_held_the_old_tip() {
    let mut p = Purging::new();
    let merged = p.merged;
    // Ana clones while `main` is at the merge; then `main` moves on, and the purge removes the
    // merge and the tip after it, which her clone never held.
    let dir = TempDir::new();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    let (other, _) = Repository::clone_remote(
        dir.path().join("other"),
        &InitOptions::default(),
        &origin(),
        &RemoteSetup::new(address),
        &mut p.m.f.wire,
        &human("ana"),
        &AllowAll,
    )
    .unwrap();
    // A clone starts without local branches: Ana begins her `main` at the merge.
    other
        .update_branch(
            &OperationName::try_new("branch").unwrap(),
            &branch("main"),
            None,
            merged,
            &human("ana"),
            &AllowAll,
        )
        .unwrap();
    let old = p.land_another();
    p.merged = old;
    let new = p.purge_to_rewritten(&["heads/second"]);
    p.follow(&other);
    assert_eq!(other.objects().get_commit(&old).unwrap(), None);
    assert_eq!(other.refs().branch(&branch("main")).unwrap(), Some(merged));
    let before = state_of(&other);

    let error = other
        .rebase(&remote_main(), &human("ana"), &AllowAll)
        .unwrap_err();

    let RebaseError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        refusal(error),
        &Unfollowed {
            commit: merged,
            old,
            new,
            owner: Identity::human("daniel").unwrap(),
        }
    );
    assert_eq!(state_of(&other), before);
}

#[test]
fn after_the_local_purge_every_command_works_again() {
    let mut p = Purging::new();
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    let blob = clone.objects().put_blob(&Blob::new("a\n")).unwrap();

    clone
        .apply_purge(blob.object_id(), &human("daniel"), &AllowAll)
        .unwrap();

    let main = clone.refs().branch(&branch("main")).unwrap().unwrap();
    assert_ne!(main, p.merged, "the local purge rewrote `main`");
    assert!(matches!(
        clone.rebase(&remote_main(), &human("daniel"), &AllowAll),
        Ok(Rebased::Done { .. })
    ));
    let fresh = p.child_of("daniel", new, "docs/fresh.md");
    p.m.f.set("fresh", fresh);
    assert!(matches!(
        clone.merge(&branch("fresh"), None, &human("daniel"), &AllowAll),
        Ok(Merged::Done { .. })
    ));
    let main = clone.refs().branch(&branch("main")).unwrap().unwrap();
    p.m.f.push("heads/followed", main).unwrap().unwrap();
    assert_eq!(p.hub().branch("followed"), Some(main));
}

/// A clone whose local `main` was moved to the new history after the fetch of the purge, with
/// the branch `stale` that forked from the removed merge; the old objects are still held.
fn moved_main_and_stale() -> (Purging, Repository, CommitId, CommitId) {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    p.m.f.set("main", new);
    let stale = p.child_of("mia", merged, "docs/stale.md");
    p.m.f.set("stale", stale);
    (p, clone, new, stale)
}

#[test]
fn a_merge_of_a_stale_branch_into_a_clean_one_is_refused_and_a_clean_merge_goes_through() {
    let (mut p, clone, new, stale) = moved_main_and_stale();
    let before = state_of(&clone);

    let error = clone
        .merge(&branch("stale"), None, &human("daniel"), &AllowAll)
        .unwrap_err();

    let MergeBranchError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, stale);
    assert_eq!(state_of(&clone), before);
    // A branch on the new history merges as before, while the old objects are still held.
    let fresh = p.child_of("daniel", new, "docs/fresh.md");
    p.m.f.set("fresh", fresh);
    assert!(matches!(
        clone.merge(&branch("fresh"), None, &human("daniel"), &AllowAll),
        Ok(Merged::Done { .. })
    ));
}

#[test]
fn a_rebase_onto_a_stale_branch_is_refused_and_a_clean_rebase_goes_through() {
    let (mut p, clone, new, stale) = moved_main_and_stale();
    let before = state_of(&clone);

    let error = clone
        .rebase(
            &Revision::Branch(branch("stale")),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap_err();

    let RebaseError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, stale);
    assert_eq!(state_of(&clone), before);
    // A rebase onto a branch on the new history works as before.
    let fresh = p.child_of("daniel", new, "docs/fresh.md");
    p.m.f.set("fresh", fresh);
    assert!(matches!(
        clone.rebase(
            &Revision::Branch(branch("fresh")),
            &human("daniel"),
            &AllowAll
        ),
        Ok(Rebased::Done { .. })
    ));
}

#[test]
fn the_local_gate_refuses_a_pull_request_of_a_stale_branch() {
    let (_p, clone, new, stale) = moved_main_and_stale();
    let opening =
        Opening::try_new(Some(repository_id()), branch("stale"), stale, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("stale"), stale, vec![], None).unwrap();
    let number = by_hand::pull_naming(&clone, &human("mia"), entry, &opening).number();
    let before = state_of(&clone);

    let error = clone
        .merge_gate(number, RiskLevel::Zero, None, &human("daniel"), &AllowAll)
        .unwrap_err();

    let GateError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, stale);
    assert_eq!(state_of(&clone), before);
    assert_eq!(clone.refs().branch(&branch("main")).unwrap(), Some(new));
}

#[test]
fn the_local_gate_refuses_a_clean_pull_request_onto_the_old_main() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    // The local `main` still names the old history; the branch of the pull request is clean.
    let head = p.child_of("mia", new, "docs/clean.md");
    p.m.f.set("clean", head);
    let opening =
        Opening::try_new(Some(repository_id()), branch("clean"), head, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("clean"), head, vec![], None).unwrap();
    let number = by_hand::pull_naming(&clone, &human("mia"), entry, &opening).number();

    let error = clone
        .merge_gate(number, RiskLevel::Zero, None, &human("daniel"), &AllowAll)
        .unwrap_err();

    let GateError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, merged);
}

#[test]
fn a_second_remote_that_still_names_the_old_history_does_not_turn_the_guard_off() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    // The same hub under a second name, fetched before the purge and not after it.
    let backup = RemoteName::try_new("backup").unwrap();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    clone
        .add_remote(
            &backup,
            &RemoteSetup::new(address),
            &mut p.m.f.wire,
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    clone
        .fetch(&backup, &mut p.m.f.wire, &human("daniel"), &AllowAll)
        .unwrap();
    p.purge_to_rewritten(&[]);
    p.follow(&clone);
    let backup_main = RemoteRefName {
        remote: backup,
        kind: RefKind::Branch,
        name: branch("main"),
    };
    assert_eq!(
        clone
            .refs()
            .remote_ref(&backup_main)
            .unwrap()
            .map(|r| r.commit),
        Some(merged)
    );

    let error = clone
        .rebase(&remote_main(), &human("daniel"), &AllowAll)
        .unwrap_err();

    let RebaseError::Unfollowed(error) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(refusal(error).commit, merged);
}

#[test]
fn a_pr_merge_with_a_hub_names_the_purge_while_the_local_main_is_on_the_old_history() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_to_rewritten(&[]);
    p.follow(&clone);
    // A clean pull request; the local `main` is still the removed merge.
    let head = p.child_of("mia", new, "docs/clean.md");
    p.m.f.set("clean", head);
    let opening =
        Opening::try_new(Some(repository_id()), branch("clean"), head, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("clean"), head, vec![], None).unwrap();
    let number = by_hand::pull_naming(&clone, &human("mia"), entry, &opening).number();

    let error = clone
        .merge_gate_remote(
            number,
            &Mode::Enforcing(register_of()),
            &origin(),
            &address(),
            &mut p.m.f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap_err();

    // Not `Diverged`: the refusal names the purge and the way on.
    let RemoteMergeError::Gate(gate) = &error else {
        panic!("{error:?}");
    };
    let GateError::Unfollowed(error) = gate.as_ref() else {
        panic!("{gate:?}");
    };
    assert_eq!(refusal(error).commit, merged);
}

#[test]
fn a_merge_that_is_up_to_date_on_the_old_main_is_not_refused() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    p.purge_to_rewritten(&[]);
    p.follow(&clone);
    // A branch that the old `main` holds already: the merge moves nothing, as a rebase onto it.
    p.m.f.set("held", p.root());
    assert_eq!(clone.refs().branch(&branch("main")).unwrap(), Some(merged));

    assert!(matches!(
        clone.merge(&branch("held"), None, &human("daniel"), &AllowAll),
        Ok(Merged::UpToDate { .. })
    ));
    assert!(matches!(
        clone.rebase(
            &Revision::Branch(branch("held")),
            &human("daniel"),
            &AllowAll
        ),
        Ok(Rebased::UpToDate)
    ));
    assert_eq!(clone.refs().branch(&branch("main")).unwrap(), Some(merged));
}
