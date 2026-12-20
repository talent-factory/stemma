//! Tests of `purge --follow` (STEMMA-390, ADR-014): a clone derives the purged blobs from the old
//! and the new history and purges itself only if the rewrite of the old history gives the new
//! one, for one blob, for several blobs in two purges, after merges on the hub, and in a clone
//! that never held the old tip; a history that the owner rewrote in another way is refused.

use super::*;
use crate::failure::{Classify, FailureKind};
use crate::object::{Blob, BlobId};
use crate::remote::RemoteRefName;
use crate::repository::purge::{rewrite_into, Stop};
use crate::repository::{
    ApplyPurgeError, FollowPurgeCheck, FollowPurgeError, MovedAway, PurgeError, SnapshotError,
    TagPolicy,
};
use crate::{Actor, Decision};

impl Purging {
    /// Purges `main` of the hub from `old` to its rewrite without `blobs`, which is written into
    /// the store of the hub as the tool of the owner would upload it, and deletes the references
    /// `deleted` in the same update. Returns the new tip.
    fn purge_blobs(&mut self, old: CommitId, blobs: &[BlobId], deleted: &[&str]) -> CommitId {
        let new = rewrite_into(self.hub().repository.objects(), old, blobs);
        self.purge_main(old, new, deleted);
        new
    }

    /// Purges `main` of the hub from `old` to `new`, deleting the references `deleted` in the
    /// same update. Mia deletes `feature` first, if it is still there: it holds the blob in a
    /// commit of its own, so its lease stops the purge (ADR-025).
    fn purge_main(&mut self, old: CommitId, new: CommitId, deleted: &[&str]) {
        if self.hub().branch("feature").is_some() {
            let feature = self.move_to("heads/feature", None);
            self.send(vec![feature], &mia()).unwrap();
        }
        let purge = Purge::try_new(Some(repository_id()), old, new, REASON).unwrap();
        let statement = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
        self.submit(&statement).unwrap();
        let mut moves = vec![self.main_to(new, Some(statement.hash()))];
        moves.extend(deleted.iter().map(|name| self.move_to(name, None)));
        self.send(moves, &daniel()).unwrap();
    }

    /// Fetches into `clone` from the hub.
    fn fetch_from_hub(&mut self, clone: &Repository) {
        clone
            .fetch(&origin(), &mut self.m.f.wire, &human("ana"), &AllowAll)
            .unwrap();
    }

    /// Another clone of the hub, made now in `dir`, whose `main` starts at the merge.
    fn clone_at_merge(&mut self, dir: &TempDir) -> Repository {
        let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
        let (other, _) = Repository::clone_remote(
            dir.path().join("other"),
            &InitOptions::default(),
            &origin(),
            &RemoteSetup::new(address),
            &mut self.m.f.wire,
            &human("ana"),
            &AllowAll,
        )
        .unwrap();
        other
            .update_branch(
                &OperationName::try_new("branch").unwrap(),
                &branch("main"),
                None,
                self.merged,
                &human("ana"),
                &AllowAll,
            )
            .unwrap();
        other
    }
}

/// The blob of `docs/a.md`, which the pull request brought to `main`: the secret.
fn secret_a() -> BlobId {
    Blob::new("a\n").id()
}

/// The blob of `src/lib.rs`, which the root holds: a second secret.
fn secret_lib() -> BlobId {
    Blob::new("pub fn one() {}\n").id()
}

/// Plans `purge --follow origin` in `clone` as `person`, who owns its working copy.
fn plan(
    clone: &Repository,
    person: &str,
) -> Result<crate::repository::FollowPurgePlan, FollowPurgeError> {
    clone.plan_follow(&origin(), &human(person), &AllowAll, TagPolicy::Refuse)
}

/// Runs `purge --follow origin --apply` in `clone` as `person`.
fn follow(
    clone: &Repository,
    person: &str,
) -> Result<crate::repository::FollowedPurge, FollowPurgeError> {
    clone.apply_follow(&origin(), &human(person), &AllowAll, TagPolicy::Refuse)
}

fn main_of(clone: &Repository) -> Option<CommitId> {
    clone.refs().branch(&branch("main")).unwrap()
}

fn holds(clone: &Repository, blob: BlobId) -> bool {
    clone.objects().contains(&blob.object_id()).unwrap()
}

#[test]
fn a_clone_follows_a_purge_of_one_blob_to_exactly_the_new_tip() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    assert!(clone.refuse_unfollowed(&[merged]).is_err());
    let entries = clone.oplog().entries().unwrap().len();

    let planned = plan(&clone, "daniel").unwrap();

    assert_eq!(planned.remote(), &origin());
    assert_eq!(planned.purges().len(), 1);
    assert_eq!(planned.blobs(), [secret_a()]);
    assert_eq!(
        planned.checks(),
        [FollowPurgeCheck {
            old: merged,
            rewritten: new,
            expected: Some(new),
        }]
    );
    assert_eq!(planned.plan().unwrap().purged_blobs(), [secret_a()]);
    // The fetch deleted `feature`, but a plan with blobs looks for no other reference.
    assert!(
        planned.moved_away().is_empty(),
        "{:?}",
        planned.moved_away()
    );
    // The plan writes nothing.
    assert_eq!(main_of(&clone), Some(merged));
    assert_eq!(clone.oplog().entries().unwrap().len(), entries);

    let followed = follow(&clone, "daniel").unwrap();

    assert!(followed.purged().is_some());
    assert_eq!(main_of(&clone), Some(new), "the same commits as the hub");
    assert!(!holds(&clone, secret_a()));
    assert!(clone.refuse_unfollowed(&[new]).is_ok(), "the guard ends");
    // The entries `fetch` that recorded the purge are stubs, so there is nothing left to follow.
    assert!(matches!(
        plan(&clone, "daniel"),
        Err(FollowPurgeError::NoPurge { remote }) if remote == origin()
    ));
}

#[test]
fn an_agent_may_not_follow_a_purge() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);

    let error = clone
        .apply_follow(&origin(), &bot_actor(), &AllowAll, TagPolicy::Refuse)
        .unwrap_err();

    assert!(matches!(error, FollowPurgeError::Plan(PurgeError::Agent)));
    assert!(!error.made());
    assert_eq!(main_of(&clone), Some(merged));
}

#[test]
fn a_clone_without_a_recorded_purge_has_nothing_to_follow() {
    let p = Purging::new();
    let clone = p.m.f.clone.clone();

    assert!(matches!(
        plan(&clone, "daniel"),
        Err(FollowPurgeError::NoPurge { .. })
    ));
}

#[test]
fn a_follow_takes_only_the_purges_that_the_fetches_of_its_remote_recorded() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    let upstream = RemoteName::try_new("upstream").unwrap();

    let error = clone
        .plan_follow(&upstream, &human("daniel"), &AllowAll, TagPolicy::Refuse)
        .unwrap_err();

    assert!(
        matches!(&error, FollowPurgeError::NoPurge { remote } if remote == &upstream),
        "{error:?}"
    );
    assert_eq!(plan(&clone, "daniel").unwrap().blobs(), [secret_a()]);
}

#[test]
fn a_clone_that_holds_none_of_the_removed_commits_has_nothing_to_purge() {
    let mut p = Purging::new();
    let merged = p.merged;
    let dir = TempDir::new();
    // Ana clones while `main` is at the merge; the purge removes only the blob of a commit that
    // `main` gained after it, so her clone holds nothing that the purge removed.
    let other = p.clone_at_merge(&dir);
    let old = p.land_another();
    let work = Blob::new("work\n").id();
    // Mia holds `second` by a lease, as its commit is hers: she deletes it first.
    let second = p.move_to("heads/second", None);
    p.send(vec![second], &mia()).unwrap();
    p.purge_blobs(old, &[work], &[]);
    p.fetch_from_hub(&other);
    let entries = other.oplog().entries().unwrap().len();

    let planned = plan(&other, "ana").unwrap();

    assert!(planned.blobs().is_empty(), "{:?}", planned.blobs());
    assert!(planned.checks().is_empty(), "{:?}", planned.checks());
    // The clone never held `second`. It held `feature`, which Mia deleted before the purge, and
    // a deleted branch looks like one that the purge moved: the warning is a hint (STEMMA-406).
    let names: Vec<String> = planned
        .moved_away()
        .iter()
        .map(|moved| moved.name.to_string())
        .collect();
    assert_eq!(names, ["remotes/origin/heads/feature"]);
    let followed = follow(&other, "ana").unwrap();
    assert!(followed.purged().is_none());
    assert_eq!(main_of(&other), Some(merged));
    assert_eq!(
        other.oplog().entries().unwrap().len(),
        entries,
        "nothing is written"
    );
    // No stub is made, so the answer stays the same.
    assert!(plan(&other, "ana").unwrap().blobs().is_empty());
}

#[test]
fn a_clone_whose_secret_reached_main_through_another_branch_is_warned() {
    let mut p = Purging::new();
    let merged = p.merged;
    let dir = TempDir::new();
    // Ana clones while `main` is at the merge. She fetches the branch `second` once it is on the
    // hub, but not the `main` that merges it: the commit with the blob reached `main` on the hub
    // through another branch (STEMMA-406).
    let other = p.clone_at_merge(&dir);
    let mut head = None;
    let old = p.land_another_with(|p| {
        p.fetch_from_hub(&other);
        head = p.hub().branch("second");
    });
    let head = head.unwrap();
    assert_eq!(main_of(&other), Some(merged));
    let work = Blob::new("work\n").id();
    assert!(holds(&other, work));
    // Mia deletes `second`, whose head holds the blob; the owner then purges `main`.
    let second = p.move_to("heads/second", None);
    p.send(vec![second], &mia()).unwrap();
    p.purge_blobs(old, &[work], &[]);
    p.fetch_from_hub(&other);
    let entries = other.oplog().entries().unwrap().len();

    let planned = plan(&other, "ana").unwrap();

    assert!(planned.blobs().is_empty(), "{:?}", planned.blobs());
    // `feature`, deleted in the same fetch, is named as well (see the test above).
    let [_, moved] = planned.moved_away() else {
        panic!("{:?}", planned.moved_away());
    };
    assert_eq!(
        moved,
        &MovedAway {
            name: RemoteRefName {
                remote: origin(),
                kind: crate::refs::RefKind::Branch,
                name: branch("second"),
            },
            old: head,
            new: None,
        }
    );
    let followed = follow(&other, "ana").unwrap();
    assert!(followed.purged().is_none());
    assert_eq!(followed.plan().moved_away(), planned.moved_away());
    assert!(holds(&other, work), "the follow purges nothing");
    assert_eq!(other.oplog().entries().unwrap().len(), entries);
}

/// The names of the remote references that the plan of `clone` names as moved away.
fn moved_away_names(clone: &Repository) -> Vec<String> {
    plan(clone, "ana")
        .unwrap()
        .moved_away()
        .iter()
        .map(|moved| moved.name.to_string())
        .collect()
}

#[test]
fn a_branch_that_a_fetch_before_the_recording_one_deleted_is_not_named() {
    let mut p = Purging::new();
    let dir = TempDir::new();
    let other = p.clone_at_merge(&dir);
    let old = p.land_another_with(|p| {
        p.fetch_from_hub(&other);
        // Mia deletes `feature`, and a fetch that records no purge deletes it in the clone,
        // while `main` is still at the merge.
        let feature = p.move_to("heads/feature", None);
        p.send(vec![feature], &mia()).unwrap();
        p.fetch_from_hub(&other);
    });
    let second = p.move_to("heads/second", None);
    p.send(vec![second], &mia()).unwrap();
    p.purge_blobs(old, &[Blob::new("work\n").id()], &[]);
    p.fetch_from_hub(&other);

    assert_eq!(moved_away_names(&other), ["remotes/origin/heads/second"]);
}

#[test]
fn a_branch_that_another_branch_still_reaches_is_not_named() {
    let mut p = Purging::new();
    let dir = TempDir::new();
    let other = p.clone_at_merge(&dir);
    let old = p.land_another_with(|p| {
        // Mia also keeps the head of `second` on `release`, which the purge leaves alone, so the
        // recording fetch does not move it.
        let head = p.hub().branch("second").unwrap();
        p.m.f.set("release", head);
        let target = PushTarget::new(name("heads/release"), Some(head));
        p.m.f.push_by(&mia(), &[target], PIECE_BYTES).unwrap();
        p.fetch_from_hub(&other);
    });
    let second = p.move_to("heads/second", None);
    p.send(vec![second], &mia()).unwrap();
    p.purge_blobs(old, &[Blob::new("work\n").id()], &[]);
    p.fetch_from_hub(&other);

    assert_eq!(moved_away_names(&other), ["remotes/origin/heads/feature"]);
}

#[test]
fn a_branch_that_only_moved_forward_is_not_named() {
    let mut p = Purging::new();
    let dir = TempDir::new();
    let other = p.clone_at_merge(&dir);
    let mut start = None;
    let old = p.land_another_with(|p| {
        // Mia starts `third`, and the clone fetches it with `second`, while `main` is still at
        // the merge.
        let commit = p.child_of("mia", p.merged, "docs/c.md");
        p.m.f.set("third", commit);
        let target = PushTarget::new(name("heads/third"), Some(commit));
        p.m.f.push_by(&mia(), &[target], PIECE_BYTES).unwrap();
        p.fetch_from_hub(&other);
        start = Some(commit);
    });
    // Mia goes on with `third`; the recording fetch moves it forward, so its old commit stays
    // in its history.
    let next = p.child_of("mia", start.unwrap(), "docs/d.md");
    p.m.f.set("third", next);
    let target = PushTarget::new(name("heads/third"), Some(next));
    p.m.f.push_by(&mia(), &[target], PIECE_BYTES).unwrap();
    let second = p.move_to("heads/second", None);
    p.send(vec![second], &mia()).unwrap();
    p.purge_blobs(old, &[Blob::new("work\n").id()], &[]);
    p.fetch_from_hub(&other);
    let third = RemoteRefName {
        remote: origin(),
        kind: crate::refs::RefKind::Branch,
        name: branch("third"),
    };
    assert_eq!(
        other
            .refs()
            .remote_ref(&third)
            .unwrap()
            .map(|reference| reference.commit),
        Some(next)
    );

    assert_eq!(
        moved_away_names(&other),
        [
            "remotes/origin/heads/feature",
            "remotes/origin/heads/second"
        ]
    );
}

#[test]
fn a_journal_that_was_pending_before_the_follow_stops_it_before_its_purge() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    let journal = clone.metadata_dir().join(crate::refs::PURGE_JOURNAL);
    std::fs::write(&journal, b"journal").unwrap();

    // The dry run refuses as `--apply` does: its plan would not show what the journal does.
    let planned = plan(&clone, "daniel").unwrap_err();
    let error = follow(&clone, "daniel").unwrap_err();

    for error in [&planned, &error] {
        // A journal that cannot be read is pending: `--resume` and `--abort` report it.
        let FollowPurgeError::Pending { error: cause, .. } = error else {
            panic!("{error:?}");
        };
        assert!(
            matches!(**cause, ApplyPurgeError::Pending { .. }),
            "{cause:?}"
        );
        assert!(error.made(), "the journal keeps every writer out: code 3");
        let message = error.to_string();
        assert!(message.contains("purge-pending"), "{message}");
        assert!(
            message.contains("`stemma purge --follow origin` follows the purges that are still"),
            "{message}"
        );
    }
    assert_eq!(main_of(&clone), Some(merged));

    // Once the journal is gone, the follow runs again: no entry is a stub.
    std::fs::remove_file(&journal).unwrap();
    follow(&clone, "daniel").unwrap();
    assert!(!holds(&clone, secret_a()));
}

#[test]
fn a_clone_follows_two_purges_of_two_blobs_in_one_go() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let first = p.purge_blobs(merged, &[secret_a()], &[]);
    let second = p.purge_blobs(first, &[secret_lib()], &[]);
    p.fetch_from_hub(&clone);
    // The second purge removed the new tip of the first, so the clone never held it.
    assert_eq!(clone.objects().get_commit(&first).unwrap(), None);

    let planned = plan(&clone, "daniel").unwrap();

    assert_eq!(planned.purges().len(), 2);
    let mut blobs = vec![secret_a(), secret_lib()];
    blobs.sort();
    assert_eq!(planned.blobs(), blobs.as_slice());
    assert_eq!(
        planned.checks(),
        [FollowPurgeCheck {
            old: merged,
            rewritten: second,
            expected: None,
        }]
    );

    let followed = follow(&clone, "daniel").unwrap();

    let purged = followed.purged().expect("one purge of both blobs");
    assert_eq!(purged.plan().purged_blobs(), blobs.as_slice());
    assert_eq!(
        purged.entries().len(),
        1,
        "one `purge` entry for both blobs"
    );
    assert_eq!(main_of(&clone), Some(second));
    assert!(!holds(&clone, secret_a()));
    assert!(!holds(&clone, secret_lib()));
    assert!(clone.refuse_unfollowed(&[second]).is_ok());
}

#[test]
fn a_history_that_the_owner_rewrote_in_another_way_is_refused() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let rewritten = p.rewritten(&register_of().encode());
    p.purge_main(merged, rewritten, &[]);
    p.fetch_from_hub(&clone);
    let entries = clone.oplog().entries().unwrap().len();

    let error = follow(&clone, "daniel").unwrap_err();

    let FollowPurgeError::Mismatch(check) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(check.old, merged);
    assert_eq!(check.expected, Some(rewritten));
    assert_ne!(check.rewritten, rewritten);
    assert!(!error.made());
    let message = error.to_string();
    assert!(message.contains("new clone"), "{message}");
    assert!(message.contains("nothing was written"), "{message}");
    assert_eq!(main_of(&clone), Some(merged));
    assert!(holds(&clone, secret_a()), "nothing was purged");
    assert_eq!(clone.oplog().entries().unwrap().len(), entries);
}

#[test]
fn a_clone_follows_after_merges_on_the_hub_since_the_purge() {
    let mut p = Purging::new();
    let merged = p.merged;
    let dir = TempDir::new();
    let other = p.clone_at_merge(&dir);
    let new = p.purge_blobs(merged, &[secret_a()], &[]);
    // The owner follows at once, and a second pull request lands on the new `main`.
    let clone = p.m.f.clone.clone();
    p.fetch_from_hub(&clone);
    follow(&clone, "daniel").unwrap();
    p.merged = new;
    let later = p.land_another();
    p.fetch_from_hub(&other);
    assert_eq!(p.hub().branch("main"), Some(later));

    let planned = plan(&other, "ana").unwrap();

    // The rewrite is compared with the new tip of the purge, not with `main` of today.
    assert_eq!(
        planned.checks(),
        [FollowPurgeCheck {
            old: merged,
            rewritten: new,
            expected: Some(new),
        }]
    );
    assert_eq!(planned.blobs(), [secret_a()]);
    follow(&other, "ana").unwrap();
    assert_eq!(main_of(&other), Some(new));
    assert!(!holds(&other, secret_a()));
}

#[test]
fn a_clone_without_the_old_tip_checks_its_own_tip_against_the_new_history() {
    let mut p = Purging::new();
    let merged = p.merged;
    let dir = TempDir::new();
    // Ana clones while `main` is at the merge; then `main` moves on, and the purge rewrites the
    // tip after it, which her clone never held.
    let other = p.clone_at_merge(&dir);
    let old = p.land_another();
    let new = p.purge_blobs(old, &[secret_a()], &["heads/second"]);
    p.fetch_from_hub(&other);
    assert_eq!(other.objects().get_commit(&old).unwrap(), None);

    let planned = plan(&other, "ana").unwrap();

    let [check] = planned.checks() else {
        panic!("{:?}", planned.checks());
    };
    assert_eq!(check.old, merged);
    assert_eq!(check.expected, None, "the clone does not hold the old tip");
    assert_ne!(check.rewritten, merged);
    assert_eq!(planned.blobs(), [secret_a()]);

    follow(&other, "ana").unwrap();

    assert_eq!(main_of(&other), Some(check.rewritten));
    assert!(!holds(&other, secret_a()));
    assert!(other.refuse_unfollowed(&[check.rewritten, new]).is_ok());
}

#[test]
fn a_clone_that_fetched_between_two_purges_follows_both() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let first = p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    let second = p.purge_blobs(first, &[secret_lib()], &[]);
    p.fetch_from_hub(&clone);
    // The clone holds the new tip of the first purge, which still names the second blob.
    assert!(clone.objects().get_commit(&first).unwrap().is_some());

    let planned = plan(&clone, "daniel").unwrap();

    let mut blobs = vec![secret_a(), secret_lib()];
    blobs.sort();
    assert_eq!(planned.blobs(), blobs.as_slice());
    assert_eq!(
        planned.checks(),
        [
            FollowPurgeCheck {
                old: merged,
                rewritten: second,
                expected: Some(first),
            },
            FollowPurgeCheck {
                old: first,
                rewritten: second,
                expected: Some(second),
            },
        ]
    );
    follow(&clone, "daniel").unwrap();
    assert_eq!(main_of(&clone), Some(second));
    assert!(!holds(&clone, secret_a()));
    assert!(!holds(&clone, secret_lib()));
}

#[test]
fn a_clone_without_the_old_tip_refuses_a_history_that_was_rewritten_in_another_way() {
    let mut p = Purging::new();
    let merged = p.merged;
    let dir = TempDir::new();
    let other = p.clone_at_merge(&dir);
    let old = p.land_another();
    let rewritten = p.rewritten(&register_of().encode());
    p.purge_main(old, rewritten, &["heads/second"]);
    p.fetch_from_hub(&other);

    let error = follow(&other, "ana").unwrap_err();

    let FollowPurgeError::Mismatch(check) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(check.old, merged);
    assert_eq!(check.expected, None);
    assert!(
        error.to_string().contains("not in the new history"),
        "{error}"
    );
    assert_eq!(main_of(&other), Some(merged));
    assert!(holds(&other, secret_a()));
}

/// Allows everything but the second request to purge `blob`: the first comes from the plan, the
/// second from the purge itself.
struct RefuseSecondPurgeOf {
    blob: String,
    asked: std::cell::Cell<u32>,
}

impl Authorizer for RefuseSecondPurgeOf {
    fn authorize(&self, _actor: &Actor, operation: &OperationName, target: &str) -> Decision {
        if operation.as_str() != "purge" || target != self.blob {
            return Decision::Allow;
        }
        self.asked.set(self.asked.get() + 1);
        if self.asked.get() >= 2 {
            Decision::Deny
        } else {
            Decision::Allow
        }
    }
}

/// The clone of a hub whose `main` was purged twice, of two blobs, after the fetch that recorded
/// both purges. Returns the clone, the old tip, the new tip, and the blobs, sorted.
fn purged_twice(p: &mut Purging) -> (Repository, CommitId, CommitId, [BlobId; 2]) {
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let first = p.purge_blobs(merged, &[secret_a()], &[]);
    let second = p.purge_blobs(first, &[secret_lib()], &[]);
    p.fetch_from_hub(&clone);
    let mut blobs = [secret_a(), secret_lib()];
    blobs.sort();
    (clone, merged, second, blobs)
}

/// Stops `purge --follow origin --apply` in `clone` after `stop`, as a crash would.
fn follow_until(clone: &Repository, stop: Stop) {
    let stopped = clone
        .apply_follow_until(
            &origin(),
            &human("daniel"),
            &AllowAll,
            TagPolicy::Refuse,
            Some(stop),
        )
        .unwrap();
    assert!(stopped.is_none(), "the purge stopped");
}

fn journal_exists(clone: &Repository) -> bool {
    clone
        .metadata_dir()
        .join(crate::refs::PURGE_JOURNAL)
        .exists()
}

/// Allows everything but `purge` of `blob`, and records every blob that it is asked to purge.
struct RefusePurgeOf {
    blob: String,
    asked: std::cell::RefCell<Vec<String>>,
}

impl Authorizer for RefusePurgeOf {
    fn authorize(&self, _actor: &Actor, operation: &OperationName, target: &str) -> Decision {
        if operation.as_str() != "purge" {
            return Decision::Allow;
        }
        self.asked.borrow_mut().push(target.to_owned());
        if target == self.blob {
            Decision::Deny
        } else {
            Decision::Allow
        }
    }
}

fn store_ids(clone: &Repository) -> std::collections::BTreeSet<crate::object::ObjectId> {
    clone.objects().ids().unwrap().into_iter().collect()
}

#[test]
fn resume_and_abort_of_a_follow_ask_the_authorizer_for_every_blob() {
    for abort in [false, true] {
        let mut p = Purging::new();
        let (clone, merged, second, blobs) = purged_twice(&mut p);
        follow_until(&clone, Stop::Journal);
        let authorizer = RefusePurgeOf {
            blob: blobs[1].to_string(),
            asked: std::cell::RefCell::new(Vec::new()),
        };

        let error = if abort {
            clone
                .abort_purge(&human("daniel"), &authorizer)
                .map(|_| ())
                .unwrap_err()
        } else {
            clone
                .resume_purge(&human("daniel"), &authorizer)
                .map(|_| ())
                .unwrap_err()
        };

        assert!(
            matches!(
                &error,
                crate::repository::ApplyPurgeError::Plan(PurgeError::Update(
                    crate::repository::UpdateError::Denied { target, .. }
                )) if *target == blobs[1].to_string()
            ),
            "{error:?}"
        );
        assert_eq!(
            *authorizer.asked.borrow(),
            [blobs[0].to_string(), blobs[1].to_string()],
            "each blob of the journal is asked, in the order of the IDs"
        );
        assert!(journal_exists(&clone), "the journal stays");
        assert!(holds(&clone, blobs[0]));
        assert!(holds(&clone, blobs[1]));
        assert_eq!(main_of(&clone), Some(merged));

        // The refusal released the lock: with the authorizer's leave, the call goes on.
        if abort {
            clone.abort_purge(&human("daniel"), &AllowAll).unwrap();
            follow(&clone, "daniel").unwrap();
        } else {
            clone.resume_purge(&human("daniel"), &AllowAll).unwrap();
        }
        assert_eq!(main_of(&clone), Some(second));
        assert!(!holds(&clone, blobs[0]));
        assert!(!holds(&clone, blobs[1]));
    }
}

#[test]
fn a_follow_that_stops_at_any_step_is_finished_for_every_blob_by_one_resume() {
    for stop in [Stop::Journal, Stop::Entry, Stop::Moves, Stop::Delete] {
        let mut p = Purging::new();
        let (clone, _, second, blobs) = purged_twice(&mut p);

        follow_until(&clone, stop);

        assert!(journal_exists(&clone), "{stop:?}");
        let resumed = clone.resume_purge(&human("daniel"), &AllowAll).unwrap();
        assert_eq!(resumed.plan().purged_blobs(), blobs.as_slice(), "{stop:?}");
        assert!(!journal_exists(&clone), "{stop:?}");
        assert!(!holds(&clone, blobs[0]), "{stop:?}");
        assert!(!holds(&clone, blobs[1]), "{stop:?}");
        assert_eq!(main_of(&clone), Some(second), "{stop:?}");
        assert!(clone.refuse_unfollowed(&[second]).is_ok(), "{stop:?}");
    }
}

#[test]
fn a_refusal_of_one_blob_purges_none_and_the_follow_can_run_again() {
    let mut p = Purging::new();
    let (clone, merged, second, blobs) = purged_twice(&mut p);
    let authorizer = RefuseSecondPurgeOf {
        blob: blobs[1].to_string(),
        asked: std::cell::Cell::new(0),
    };

    let error = clone
        .apply_follow(&origin(), &human("daniel"), &authorizer, TagPolicy::Refuse)
        .unwrap_err();

    let FollowPurgeError::Apply { error: cause, .. } = &error else {
        panic!("the purge is refused: {error:?}");
    };
    assert!(!cause.pending(), "a refusal leaves no journal");
    assert!(!error.made(), "nothing is written");
    assert!(error.to_string().contains("may run again"), "{error}");
    // Neither blob is purged, and the guard still knows the old history.
    assert!(holds(&clone, blobs[0]));
    assert!(holds(&clone, blobs[1]));
    assert_eq!(main_of(&clone), Some(merged));
    assert!(
        clone.refuse_unfollowed(&[merged]).is_err(),
        "the guard holds"
    );

    follow(&clone, "daniel").unwrap();

    assert_eq!(main_of(&clone), Some(second), "the same commits as the hub");
    assert!(!holds(&clone, secret_a()));
    assert!(!holds(&clone, secret_lib()));
}

#[test]
fn a_follow_that_stops_before_its_entry_keeps_the_guard_and_is_undone_whole() {
    let mut p = Purging::new();
    let (clone, merged, second, blobs) = purged_twice(&mut p);
    let before = store_ids(&clone);

    follow_until(&clone, Stop::Objects);

    assert!(journal_exists(&clone));
    // Nothing of the history moved: both blobs are there, and the entries `fetch` that recorded
    // the purges are no stubs, so the guard of STEMMA-387 still refuses the old history.
    assert_eq!(main_of(&clone), Some(merged));
    assert!(holds(&clone, blobs[0]));
    assert!(holds(&clone, blobs[1]));
    assert!(
        clone.refuse_unfollowed(&[merged]).is_err(),
        "the guard holds"
    );

    let aborted = clone.abort_purge(&human("daniel"), &AllowAll).unwrap();

    assert_eq!(aborted.plan().purged_blobs(), blobs.as_slice());
    assert!(!journal_exists(&clone));
    assert_eq!(
        store_ids(&clone),
        before,
        "the abort removed every new object"
    );
    assert!(
        clone.refuse_unfollowed(&[merged]).is_err(),
        "the guard holds"
    );
    // The follow runs again from the start.
    follow(&clone, "daniel").unwrap();
    assert_eq!(main_of(&clone), Some(second));
    assert!(!holds(&clone, blobs[0]));
    assert!(!holds(&clone, blobs[1]));
}

#[test]
fn a_follow_names_the_paths_of_the_plan_under_its_lock_with_the_snapshot() {
    let mut p = Purging::new();
    let (clone, _, _, blobs) = purged_twice(&mut p);
    // A tracked file holds the secret since the last snapshot: only the snapshot of the purge
    // saves it, so only the plan under the lock names its path.
    let copy = clone.path().join("copy.md");
    std::fs::write(&copy, "not yet\n").unwrap();
    clone
        .track(&["copy.md".to_owned()], &human("daniel"), &AllowAll)
        .unwrap();
    std::fs::write(&copy, "a\n").unwrap();

    let mut paths = Vec::new();
    let stopped = clone
        .apply_purge_blobs(
            &blobs,
            &human("daniel"),
            &AllowAll,
            TagPolicy::Refuse,
            Some(Stop::Stubs),
            &mut paths,
        )
        .unwrap();

    assert!(stopped.is_none(), "the purge stopped");
    assert_eq!(paths, ["copy.md", "docs/a.md", "src/lib.rs"]);
}

#[test]
fn a_follow_that_stops_halfway_is_finished_for_every_blob_by_one_resume() {
    let mut p = Purging::new();
    let (clone, merged, second, blobs) = purged_twice(&mut p);

    // After the stubs and before the delete set: the point at which the purges one after another
    // had purged the first blob and not the second.
    follow_until(&clone, Stop::Stubs);

    assert!(journal_exists(&clone));
    assert_eq!(
        main_of(&clone),
        Some(second),
        "the pointers moved for both blobs"
    );
    let journal =
        std::fs::read_to_string(clone.metadata_dir().join(crate::refs::PURGE_JOURNAL)).unwrap();
    assert!(journal.starts_with("stemma-purge 4\n"), "{journal}");
    for blob in blobs {
        assert!(journal.contains(&format!("\nblob {blob}\n")), "{journal}");
    }
    // The stubs are written, so the purges are no longer recorded; the journal refuses a second
    // follow and its dry run alike, instead of reporting no purge, and as its entry is written,
    // only `--resume` is named.
    for error in [
        plan(&clone, "daniel").unwrap_err(),
        follow(&clone, "daniel").unwrap_err(),
    ] {
        assert!(
            matches!(
                &error,
                FollowPurgeError::Pending { error, .. }
                    if matches!(**error, ApplyPurgeError::PastNoReturn { .. })
            ),
            "{error:?}"
        );
        assert!(error.made(), "the journal keeps every writer out: code 3");
        assert!(
            error.secret_paths().is_empty(),
            "not the purge of this call"
        );
        let message = error.to_string();
        assert!(message.contains("stemma purge --resume"), "{message}");
        assert!(!message.contains("--abort"), "{message}");
    }

    let resumed = clone.resume_purge(&human("daniel"), &AllowAll).unwrap();

    assert_eq!(resumed.plan().purged_blobs(), blobs.as_slice());
    assert!(!journal_exists(&clone));
    assert!(!holds(&clone, blobs[0]), "one resume purges every blob");
    assert!(!holds(&clone, blobs[1]));
    assert_eq!(main_of(&clone), Some(second), "the same commits as the hub");
    assert!(clone.refuse_unfollowed(&[second]).is_ok(), "the guard ends");
    assert_eq!(
        clone.objects().get_commit(&merged).unwrap(),
        None,
        "the old tip is gone"
    );
}

/// Tags `commit` in `clone` as `name`.
fn tag(clone: &Repository, name: &str, commit: CommitId) {
    use crate::refs::{FsRefStore, RefStore};
    FsRefStore::new(clone.metadata_dir())
        .create_tag(
            &crate::refs::BranchName::try_new(name).unwrap(),
            commit,
            clone.objects(),
            &crate::allowed::Allowed::granted(),
        )
        .unwrap();
}

fn tag_of(clone: &Repository, name: &str) -> Option<CommitId> {
    clone
        .refs()
        .tag(&crate::refs::BranchName::try_new(name).unwrap())
        .unwrap()
}

#[test]
fn a_tag_on_the_old_history_refuses_the_follow_unless_it_may_move() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    tag(&clone, "v1", merged);
    let entries = clone.oplog().entries().unwrap().len();

    let refused = follow(&clone, "daniel").unwrap_err();

    assert!(
        matches!(
            &refused,
            FollowPurgeError::Plan(PurgeError::TaggedCommit { .. })
        ),
        "{refused:?}"
    );
    assert!(!refused.made());
    assert_eq!(main_of(&clone), Some(merged), "nothing is written");
    assert_eq!(clone.oplog().entries().unwrap().len(), entries);
    assert!(holds(&clone, secret_a()));

    clone
        .apply_follow(&origin(), &human("daniel"), &AllowAll, TagPolicy::Move)
        .unwrap();

    assert_eq!(main_of(&clone), Some(new));
    assert_eq!(
        tag_of(&clone, "v1"),
        Some(new),
        "the tag moves to the rewrite"
    );
    assert!(!holds(&clone, secret_a()));
}

#[test]
fn a_missing_new_tip_is_damage_and_not_another_rewrite() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let new = p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    std::fs::remove_file(clone.objects().object_path(&new.object_id())).unwrap();

    let error = plan(&clone, "daniel").unwrap_err();

    assert!(
        matches!(
            &error,
            FollowPurgeError::Plan(PurgeError::Read(SnapshotError::Missing { id, .. }))
                if *id == new.object_id()
        ),
        "{error:?}"
    );
    assert_eq!(error.kind(), FailureKind::Damaged);
}

#[test]
fn a_local_branch_on_the_old_history_is_rewritten_with_it() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    // Work of the clone that the hub never saw: a commit on the merge, which still names the
    // secret in its tree, on a branch of its own.
    let register = register_of().encode();
    let files =
        p.m.f
            .files_with(&register, &[("docs/a.md", "a\n"), ("notes.md", "mine\n")]);
    let topic = p.m.f.commit("daniel", &files, vec![merged]);
    p.m.f.set("topic", topic);
    let new = p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    assert!(
        clone.refuse_unfollowed(&[topic]).is_err(),
        "the guard holds"
    );

    let planned = plan(&clone, "daniel").unwrap();

    assert_eq!(planned.blobs(), [secret_a()]);
    let moved = planned
        .plan()
        .unwrap()
        .rewrites()
        .iter()
        .any(|(old, _)| *old == topic);
    assert!(moved, "the plan rewrites the commit of the branch");

    follow(&clone, "daniel").unwrap();

    let rewritten = clone.refs().branch(&branch("topic")).unwrap().unwrap();
    assert_ne!(rewritten, topic, "the branch moved to the rewrite");
    let commit = clone.objects().get_commit(&rewritten).unwrap().unwrap();
    assert_eq!(
        commit.parents(),
        [new],
        "it sits on the new history of the hub"
    );
    assert_eq!(main_of(&clone), Some(new));
    assert!(!holds(&clone, secret_a()));
    assert!(
        holds(&clone, Blob::new("mine\n").id()),
        "the work of the clone stays"
    );
    assert!(
        clone.refuse_unfollowed(&[rewritten]).is_ok(),
        "the guard ends"
    );
}
