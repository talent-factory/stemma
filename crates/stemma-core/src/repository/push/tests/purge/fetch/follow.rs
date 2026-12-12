//! Tests of the local purge of a clone after a purge of `main` on the hub (STEMMA-388, ADR-014):
//! a void pull request stops nothing, an entry `fetch` that received the opening of a pull
//! request whose head stays becomes a stub, and the next fetch names that opening again.

use super::*;
use crate::object::ObjectId;
use crate::repository::PurgeError;

/// The blob that the merge brought in and that the purge of the hub removed: `docs/a.md`.
fn secret() -> ObjectId {
    Blob::new("a\n").id().object_id()
}

/// Mia deletes the branch of her merged pull request on the hub. It holds the blob in a commit of
/// its own, which the purge of `main` does not remove, so it would stop the purge of a clone
/// (ADR-014).
fn delete_feature(p: &mut Purging) {
    let deletion = p.move_to("heads/feature", None);
    p.send(vec![deletion], &mia()).unwrap();
}

#[test]
fn a_clone_with_an_unrelated_open_pull_request_purges_and_gets_it_back_with_the_next_fetch() {
    let mut p = Purging::new();
    let root = p.root();
    // Mia forks from the root, which the purge keeps, and opens a pull request.
    let head = p.child_of("mia", root, "docs/side.md");
    p.create("heads/side", head, &mia());
    let opening =
        Opening::try_new(Some(repository_id()), branch("side"), head, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    p.submit(&opening).unwrap();
    // Ana clones: one entry `fetch` brings the old history and the opening.
    let dir = TempDir::new();
    let other = clone_in(&dir, &mut p.m.f.wire);
    let cloned = other.oplog().entries().unwrap();
    let with_opening = cloned
        .iter()
        .find(|entry| {
            entry.change().is_some_and(|change| {
                change
                    .received()
                    .iter()
                    .any(|received| received.hash == opening.hash())
            })
        })
        .unwrap()
        .number();
    assert!(holds_open(&other, &opening));
    delete_feature(&mut p);
    p.purge_to_root(vec![]);
    p.fetch_into(&other);
    let main = remote_ref_name(&origin(), &name("heads/main"));
    assert_eq!(
        other
            .refs()
            .remote_ref(&main)
            .unwrap()
            .map(|reference| reference.commit),
        Some(root)
    );

    let purged = other
        .apply_purge(secret(), &human("ana"), &AllowAll)
        .expect("an open pull request whose head the purge keeps stops nothing");

    // The entry that brought the opening became a stub, so the clone no longer knows it.
    assert!(
        purged.plan().entries().contains(&with_opening),
        "{:?}",
        purged.plan().entries()
    );
    assert!(!holds_open(&other, &opening));
    other.oplog().verify().unwrap();
    // The hub still holds it, and the next fetch names it again with an entry of its own.
    let fetched = p.fetch_into(&other);
    assert!(fetched.statements.contains(&opening.hash()));
    let entry = fetched.entry.unwrap();
    assert!(entry.number() > with_opening);
    assert!(holds_open(&other, &opening));
    let entries = other.oplog().entries().unwrap();
    other
        .verify_statements(&entries, Some(&register_of()))
        .unwrap();
}

#[test]
fn a_void_pull_request_does_not_stop_the_purge_of_the_clone() {
    let mut p = Purging::new();
    let (head, opening) = p.fork_and_open();
    // Daniel's clone opened the pull request itself: its entry `pr-open` names the fork.
    let entry = PullEntry::open(now(), human("mia"), branch("fork"), head, vec![], None).unwrap();
    let opened = by_hand::pull_naming(&p.m.f.clone, &human("mia"), entry, &opening).number();
    let own = p.m.f.clone.clone();
    assert!(holds_open(&own, &opening));
    delete_feature(&mut p);
    p.purge_to_root(vec![p.move_to("heads/fork", None)]);
    // Before the fetch the remote references still name the old history.
    let error = own
        .plan_purge(secret(), &human("daniel"), &AllowAll)
        .unwrap_err();
    assert!(
        matches!(error, PurgeError::RemoteReference { .. }),
        "{error:?}"
    );
    p.fetch_into(&own);
    assert!(!holds_open(&own, &opening));

    // The fetch recorded the purge, and the opening of the fork is void: it is neither open nor
    // an opening that cannot be read.
    let plan = own
        .plan_purge(secret(), &human("daniel"), &AllowAll)
        .expect("a void pull request stops nothing");

    assert!(plan.entries().contains(&opened), "{:?}", plan.entries());
}
