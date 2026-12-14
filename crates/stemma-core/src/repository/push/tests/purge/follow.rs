//! Tests of `purge --follow` (STEMMA-390, ADR-014): a clone derives the purged blobs from the old
//! and the new history and purges itself only if the rewrite of the old history gives the new
//! one, for one blob, for several blobs in two purges, after merges on the hub, and in a clone
//! that never held the old tip; a history that the owner rewrote in another way is refused.

use super::*;
use crate::failure::{Classify, FailureKind};
use crate::object::{Blob, BlobId};
use crate::repository::purge::rewrite_into;
use crate::repository::{FollowPurgeCheck, FollowPurgeError, PurgeError, SnapshotError, TagPolicy};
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
    assert_eq!(planned.plans().len(), 1);
    assert_eq!(planned.plans()[0].blob(), secret_a());
    // The plan writes nothing.
    assert_eq!(main_of(&clone), Some(merged));
    assert_eq!(clone.oplog().entries().unwrap().len(), entries);

    let followed = follow(&clone, "daniel").unwrap();

    assert_eq!(followed.purged().len(), 1);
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
    assert!(error.to_string().contains("stopped halfway"), "{error}");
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
    let followed = follow(&other, "ana").unwrap();
    assert!(followed.purged().is_empty());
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
fn a_journal_that_was_pending_before_the_follow_stops_it_before_the_first_purge() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    p.purge_blobs(merged, &[secret_a()], &[]);
    p.fetch_from_hub(&clone);
    let journal = clone.metadata_dir().join(crate::refs::PURGE_JOURNAL);
    std::fs::write(&journal, b"journal").unwrap();

    let error = follow(&clone, "daniel").unwrap_err();

    let FollowPurgeError::Apply {
        purged,
        left,
        error: cause,
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert!(purged.is_empty());
    assert_eq!(left, &[secret_a()]);
    assert!(cause.pending());
    assert!(error.made(), "the journal keeps every writer out: code 3");
    let message = error.to_string();
    assert!(
        message.contains("`stemma purge --follow origin --apply` follows again"),
        "{message}"
    );
    assert!(message.contains(&secret_a().to_string()), "{message}");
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

    assert_eq!(followed.purged().len(), 2);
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
/// second from the purge of the blob itself, after the purges of the blobs before it.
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

#[test]
fn a_follow_that_stops_halfway_names_the_blobs_that_are_left() {
    let mut p = Purging::new();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let first = p.purge_blobs(merged, &[secret_a()], &[]);
    let second = p.purge_blobs(first, &[secret_lib()], &[]);
    p.fetch_from_hub(&clone);
    let mut blobs = [secret_a(), secret_lib()];
    blobs.sort();
    let authorizer = RefuseSecondPurgeOf {
        blob: blobs[1].to_string(),
        asked: std::cell::Cell::new(0),
    };

    let error = clone
        .apply_follow(&origin(), &human("daniel"), &authorizer, TagPolicy::Refuse)
        .unwrap_err();

    let FollowPurgeError::Apply {
        purged,
        left,
        error: cause,
        ..
    } = &error
    else {
        panic!("the purge of the second blob fails: {error:?}");
    };
    assert_eq!(purged.len(), 1);
    assert_eq!(purged[0].plan().blob(), blobs[0]);
    assert_eq!(left, &[blobs[1]], "the failed blob is left");
    assert!(!cause.pending(), "a refusal leaves no journal");
    assert!(error.made(), "the first purge is made");
    let message = error.to_string();
    assert!(message.contains("still to purge"), "{message}");
    assert!(message.contains(&blobs[1].to_string()), "{message}");
    assert!(!holds(&clone, blobs[0]));
    assert!(holds(&clone, blobs[1]));
    // The first purge made stubs of the entries `fetch`: a second call finds nothing, and the
    // error was the only place that named the blob that is left.
    assert!(matches!(
        plan(&clone, "daniel"),
        Err(FollowPurgeError::NoPurge { .. })
    ));

    clone
        .apply_purge_with(
            blobs[1].object_id(),
            &human("daniel"),
            &AllowAll,
            TagPolicy::Refuse,
        )
        .unwrap();

    assert_eq!(main_of(&clone), Some(second), "the same commits as the hub");
    assert!(!holds(&clone, secret_a()));
    assert!(!holds(&clone, secret_lib()));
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
    let moved = planned.plans()[0]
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
