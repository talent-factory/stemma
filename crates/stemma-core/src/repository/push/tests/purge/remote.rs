//! Tests of `purge BLOB --remote` (STEMMA-389, ADR-014, ADR-025): the clone purges `main` of the
//! hub first and then itself, with the same commits; a branch of the hub that reaches a removed
//! commit moves, one that holds the blob in commits of its own and another lease is left out, a
//! tag on the old history is deleted, and every refusal before the receipt moves nothing.

use super::*;
use crate::object::ObjectId;
use crate::protocol::held::StatementRefusal;
use crate::repository::{ApplyPurgeError, PurgeError, RemotePurgeError, RemotePurged, TagPolicy};

/// The blob that the merge brought to `main`: `docs/a.md`.
fn secret() -> ObjectId {
    Blob::new("a\n").id().object_id()
}

impl Purging {
    /// Runs `purge --remote` from Daniel's clone, with `actor` and `signer`.
    fn purge_remote_by(
        &mut self,
        actor: &Actor,
        signer: &Seeded,
        tags: TagPolicy,
    ) -> Result<RemotePurged, RemotePurgeError> {
        let clone = self.m.f.clone.clone();
        clone.purge_remote(
            secret(),
            &origin(),
            &address(),
            REASON,
            &mut self.m.f.wire,
            signer,
            actor,
            &AllowAll,
            tags,
        )
    }

    fn purge_remote(&mut self) -> Result<RemotePurged, RemotePurgeError> {
        self.purge_remote_by(&human("daniel"), &daniel(), TagPolicy::Refuse)
    }

    /// Mia deletes `feature` on the hub, which holds the blob in a commit of its own.
    fn delete_feature(&mut self) {
        let deletion = self.move_to("heads/feature", None);
        self.send(vec![deletion], &mia()).unwrap();
    }

    /// The number of entries in the log of Daniel's clone.
    fn log_len(&self) -> usize {
        self.m.f.clone.oplog().entries().unwrap().len()
    }
}

#[test]
fn the_hub_is_purged_first_and_the_local_purge_makes_the_commits_that_the_hub_holds() {
    let mut p = Purging::new();
    p.delete_feature();
    let merged = p.merged;

    let purged = p.purge_remote().unwrap();

    // The hub moved `main` past the gate, with the purge statement as its evidence.
    let new = purged.purge.new_main();
    assert_eq!(purged.purge.old_main(), merged);
    assert_eq!(p.hub().branch("main"), Some(new));
    let moved = purged
        .receipt
        .update()
        .payload()
        .moves()
        .iter()
        .find(|moved| moved.name() == &name("heads/main"))
        .unwrap();
    assert_eq!(moved.evidence(), Some(purged.statement));
    // The local purge made the same commits: `main` of the clone is the one of the hub.
    let local = purged.local.as_ref().unwrap();
    assert!(local.plan().rewrites().contains(&(merged, new)));
    assert_eq!(p.m.f.local("main"), Some(new));
    assert_eq!(p.m.f.remote("heads/main").unwrap().commit, new);
    assert!(purged.left_out.is_empty());
    let store = p.m.f.clone.objects();
    assert_eq!(store.get_commit(&merged).unwrap(), None);
    assert!(!store.contains(&secret()).unwrap());
    // The entry `push` named the purge, and the local purge made a stub of it, as it names the
    // old tip.
    let entry = purged.entry.as_ref().unwrap();
    let line = &entry.change().unwrap().purges()[0];
    assert_eq!((line.old, line.new), (merged, new));
    assert_eq!(line.actor, Identity::human("daniel").unwrap());
    assert!(
        local.plan().entries().contains(&entry.number()),
        "{:?}",
        local.plan().entries()
    );
    p.m.f.clone.oplog().verify().unwrap();
    // The clone is no longer guarded: it pushes the new history.
    p.m.f.clone.refuse_unfollowed(&[new]).unwrap();
}

#[test]
fn a_branch_with_the_blob_in_commits_of_its_own_and_another_lease_is_left_out() {
    let mut p = Purging::new();
    let head = p.m.head;
    let merged = p.merged;

    let purged = p.purge_remote().unwrap();

    // `main` is clean at once; `feature` keeps the blob on the hub, and the result names Mia and
    // the end of her lease.
    assert_eq!(p.hub().branch("main"), Some(purged.purge.new_main()));
    assert_eq!(p.hub().branch("feature"), Some(head));
    let [left] = purged.left_out.as_slice() else {
        panic!("{:?}", purged.left_out);
    };
    assert_eq!(left.name, branch("feature"));
    assert_eq!(left.holder, Identity::human("mia").unwrap());
    assert!(left.expires > START);
    let [hub_branch] = purged.purge.branches() else {
        panic!("{:?}", purged.purge.branches());
    };
    assert!(!hub_branch.reaches_removed);
    // The local purge waits for the branch; the clone stays guarded and holds the old tip.
    match &purged.local {
        Err(ApplyPurgeError::Plan(PurgeError::RemoteReference { references })) => {
            assert_eq!(references.len(), 1, "{references:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(p.m.f.local("main"), Some(merged));
    assert!(p.m.f.clone.refuse_unfollowed(&[merged]).is_err());

    // Mia deletes the branch; a fetch and `purge BLOB --apply` finish the purge of the clone with
    // the commits of the hub.
    p.delete_feature();
    let clone = p.m.f.clone.clone();
    clone
        .fetch(&origin(), &mut p.m.f.wire, &human("daniel"), &AllowAll)
        .unwrap();
    clone
        .apply_purge(secret(), &human("daniel"), &AllowAll)
        .unwrap();
    assert_eq!(p.m.f.local("main"), p.hub().branch("main"));
}

#[test]
fn a_branch_that_reaches_a_removed_commit_moves_whatever_its_lease() {
    let mut p = Purging::new();
    p.delete_feature();
    let fork = p.child_of("mia", p.merged, "docs/fork.md");
    p.create("heads/fork", fork, &mia());

    let purged = p.purge_remote().unwrap();

    let [moved] = purged.purge.branches() else {
        panic!("{:?}", purged.purge.branches());
    };
    assert_eq!((moved.old, moved.reaches_removed), (fork, true));
    assert_eq!(p.hub().branch("fork"), Some(moved.new));
    assert!(purged.left_out.is_empty());
    purged.local.unwrap();
    assert_eq!(p.m.f.remote("heads/fork").unwrap().commit, moved.new);
}

#[test]
fn a_tag_of_the_hub_on_the_old_history_is_deleted() {
    let mut p = Purging::new();
    p.delete_feature();
    let merged = p.merged;
    p.create("tags/v1", merged, &daniel());

    let purged = p.purge_remote().unwrap();

    assert_eq!(purged.purge.tags(), [(branch("v1"), merged)]);
    assert_eq!(p.hub().repository.refs().tag(&branch("v1")).unwrap(), None);
    assert_eq!(p.m.f.remote("tags/v1"), None);
    purged.local.unwrap();
}

#[test]
fn an_agent_is_refused_before_anything_is_sent() {
    let mut p = Purging::new();
    let before = (
        p.hub().updates.get(),
        p.hub().uploads.borrow().len(),
        p.log_len(),
    );

    let error = p
        .purge_remote_by(&bot_actor(), &bot(), TagPolicy::Refuse)
        .unwrap_err();

    assert!(
        matches!(error, RemotePurgeError::Plan(PurgeError::Agent)),
        "{error:?}"
    );
    let after = (
        p.hub().updates.get(),
        p.hub().uploads.borrow().len(),
        p.log_len(),
    );
    assert_eq!(before, after, "no fetch, no upload, no update");
}

#[test]
fn a_local_tag_without_move_tags_refuses_before_the_hub_moves() {
    let mut p = Purging::new();
    p.delete_feature();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let operation = OperationName::try_new("tag").unwrap();
    clone
        .create_tag(
            &operation,
            &branch("v1"),
            merged.object_id(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    let updates = p.hub().updates.get();

    let error = p.purge_remote().unwrap_err();

    assert!(
        matches!(&error, RemotePurgeError::Planned { source, .. }
            if matches!(**source, PurgeError::TaggedCommit { .. })),
        "{error:?}"
    );
    assert_eq!(p.hub().updates.get(), updates);
    assert_eq!(p.hub().branch("main"), Some(merged));
    // With `--move-tags` the purge goes through, and the tag moves with the local purge.
    let purged = p
        .purge_remote_by(&human("daniel"), &daniel(), TagPolicy::Move)
        .unwrap();
    assert_eq!(
        clone.refs().tag(&branch("v1")).unwrap(),
        Some(purged.purge.new_main())
    );
}

#[test]
fn a_refused_statement_moves_nothing_on_the_hub_or_in_the_clone() {
    let mut p = Purging::new();
    p.delete_feature();
    let merged = p.merged;

    // Mia is no owner by the register of `main`.
    let error = p
        .purge_remote_by(&human("mia"), &mia(), TagPolicy::Refuse)
        .unwrap_err();

    assert!(
        matches!(
            error,
            RemotePurgeError::StatementRefused(StatementRefusal::NotOwner)
        ),
        "{error:?}"
    );
    assert_eq!(p.hub().branch("main"), Some(merged));
    assert_eq!(p.m.f.local("main"), Some(merged));
    assert_eq!(p.m.f.remote("heads/main").unwrap().commit, merged);
}

#[test]
fn a_stale_update_ends_the_command_and_is_not_repeated() {
    let mut p = Purging::new();
    p.delete_feature();
    let fork = p.child_of("mia", p.merged, "docs/fork.md");
    p.create("heads/fork", fork, &mia());
    let merged = p.merged;
    // Mia deletes the fork after the fetch and before the update arrives.
    let deletion = p.move_to("heads/fork", None);
    let update =
        RefUpdatePayload::try_new(address(), repository_id(), vec![deletion], mia().public())
            .unwrap()
            .sign(&mia())
            .unwrap();
    *p.hub().before_update.borrow_mut() = Some(Box::new(move |hub: &Hub| {
        hub.accept(&update).unwrap();
    }));
    let updates = p.hub().updates.get();

    let error = p.purge_remote().unwrap_err();

    assert!(
        matches!(error, RemotePurgeError::Push(PushError::Stale { .. })),
        "{error:?}"
    );
    assert_eq!(p.hub().updates.get(), updates + 1, "sent once");
    assert_eq!(p.hub().branch("main"), Some(merged));
    assert_eq!(p.m.f.local("main"), Some(merged));

    // The way that the error names: the command again. The hub holds the statement of the first
    // run, which is the same statement, and the second run purges the hub and the clone.
    let purged = p.purge_remote().unwrap();
    assert_eq!(p.hub().branch("main"), Some(purged.purge.new_main()));
    purged.local.unwrap();
    assert_eq!(p.m.f.local("main"), Some(purged.purge.new_main()));
}

#[test]
fn a_hub_whose_main_does_not_hold_the_blob_is_not_purged() {
    let mut p = Purging::new();
    p.delete_feature();
    let clone = p.m.f.clone.clone();
    // A blob that only a local branch holds.
    let register = register_of().encode();
    let files = p.m.f.files_with(&register, &[("docs/local.md", "local\n")]);
    let local = p.m.f.commit("daniel", &files, vec![p.root()]);
    p.m.f.set("local", local);
    let updates = p.hub().updates.get();

    let error = clone
        .purge_remote(
            Blob::new("local\n").id().object_id(),
            &origin(),
            &address(),
            REASON,
            &mut p.m.f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            TagPolicy::Refuse,
        )
        .unwrap_err();

    assert!(
        matches!(error, RemotePurgeError::NotOnMain { main: Some(_), .. }),
        "{error:?}"
    );
    assert_eq!(p.hub().updates.get(), updates);
}

#[test]
fn the_plan_shows_the_moves_of_the_hub_and_sends_nothing() {
    let p = Purging::new();
    let (head, merged) = (p.m.head, p.merged);
    let updates = p.hub().updates.get();
    let entries = p.log_len();

    let plan =
        p.m.f
            .clone
            .plan_remote_purge(
                secret(),
                &origin(),
                &human("daniel"),
                &AllowAll,
                TagPolicy::Refuse,
            )
            .unwrap();

    assert_eq!(plan.old_main(), merged);
    assert!(plan.plan().rewrites().contains(&(merged, plan.new_main())));
    let [feature] = plan.branches() else {
        panic!("{:?}", plan.branches());
    };
    assert_eq!((feature.old, feature.reaches_removed), (head, false));
    assert_eq!(p.hub().updates.get(), updates);
    assert_eq!(p.log_len(), entries);
}

#[test]
fn a_purge_that_the_clone_cannot_record_is_followed_by_a_fetch_and_purge_apply() {
    let mut p = Purging::new();
    p.delete_feature();
    let merged = p.merged;
    let clone = p.m.f.clone.clone();
    let config = clone.metadata_dir().join("remotes").join("origin");
    // The remote is changed while the hub accepts, so the entry `push` cannot be written.
    let mut after = After::new(&mut p.m.f.wire, |_: &mut Wire| {
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, text.replace("sign-in no", "sign-in yes")).unwrap();
    });

    let error = clone
        .purge_remote(
            secret(),
            &origin(),
            &address(),
            REASON,
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            TagPolicy::Refuse,
        )
        .unwrap_err();
    drop(after);

    let receipt = error
        .receipt()
        .unwrap_or_else(|| panic!("the hub holds the purge: {error:?}"))
        .number();
    assert!(
        error
            .to_string()
            .contains(&format!("record entry {receipt}")),
        "{error}"
    );
    let new = p.hub().branch("main").unwrap();
    assert_ne!(new, merged);
    assert_eq!(p.m.f.local("main"), Some(merged));
    assert_eq!(p.m.f.remote("heads/main").unwrap().commit, merged);
    // The way on: the fetch records the purge, and `purge BLOB --apply` makes the commits of the
    // hub.
    let config_text = std::fs::read_to_string(clone.metadata_dir().join("remotes/origin"))
        .unwrap()
        .replace("sign-in yes", "sign-in no");
    std::fs::write(clone.metadata_dir().join("remotes/origin"), config_text).unwrap();
    let fetched = clone
        .fetch(&origin(), &mut p.m.f.wire, &human("daniel"), &AllowAll)
        .unwrap();
    assert_eq!(fetched.purges.len(), 1);
    clone
        .apply_purge(secret(), &human("daniel"), &AllowAll)
        .unwrap();
    assert_eq!(p.m.f.local("main"), Some(new));
}

#[test]
fn a_reference_of_another_remote_refuses_before_anything_of_the_purge_is_sent() {
    let mut p = Purging::new();
    p.delete_feature();
    let merged = p.merged;
    let root = p.m.f.clone.metadata_dir();
    crate::testutil::write_remote_ref(&root, "upstream/heads/main", merged);
    let (updates, uploads) = (p.hub().updates.get(), p.hub().uploads.borrow().len());

    let error = p.purge_remote().unwrap_err();

    let RemotePurgeError::Planned { source, .. } = &error else {
        panic!("{error:?}");
    };
    assert!(
        matches!(**source, PurgeError::RemoteReference { .. }),
        "{source:?}"
    );
    assert!(
        error.to_string().contains("nothing of the purge was sent"),
        "{error}"
    );
    assert_eq!(p.hub().updates.get(), updates);
    assert_eq!(p.hub().uploads.borrow().len(), uploads);
    assert_eq!(p.hub().branch("main"), Some(merged));
}

#[test]
fn a_reason_of_more_than_one_line_and_a_refused_submission_send_nothing() {
    struct NoSubmit;
    impl crate::Authorizer for NoSubmit {
        fn authorize(&self, _: &Actor, operation: &OperationName, _: &str) -> crate::Decision {
            if operation.as_str() == "submit" {
                crate::Decision::Deny
            } else {
                crate::Decision::Allow
            }
        }
    }
    let mut p = Purging::new();
    let before = (
        p.hub().updates.get(),
        p.hub().uploads.borrow().len(),
        p.log_len(),
    );
    let clone = p.m.f.clone.clone();

    let error = clone
        .purge_remote(
            secret(),
            &origin(),
            &address(),
            "two\nlines",
            &mut p.m.f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            TagPolicy::Refuse,
        )
        .unwrap_err();
    assert!(matches!(error, RemotePurgeError::Reason(_)), "{error:?}");
    let error = clone
        .purge_remote(
            secret(),
            &origin(),
            &address(),
            REASON,
            &mut p.m.f.wire,
            &daniel(),
            &human("daniel"),
            &NoSubmit,
            TagPolicy::Refuse,
        )
        .unwrap_err();
    assert!(
        matches!(
            error,
            RemotePurgeError::Statement(crate::repository::SubmitError::Denied { .. })
        ),
        "{error:?}"
    );

    let after = (
        p.hub().updates.get(),
        p.hub().uploads.borrow().len(),
        p.log_len(),
    );
    assert_eq!(before, after, "no fetch, no upload, no update");
}

#[test]
fn an_open_pull_request_on_a_branch_with_the_blob_does_not_stop_the_purge_of_the_hub() {
    let mut p = Purging::new();
    let head = p.m.head;
    // Mia goes on from the branch that brought the blob and opens a pull request of it.
    let more = p.child_of("mia", head, "docs/more.md");
    p.create("heads/more", more, &mia());
    let opening =
        Opening::try_new(Some(repository_id()), branch("more"), more, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("more"), more, vec![], None).unwrap();
    let number = by_hand::pull_naming(&p.m.f.clone, &human("mia"), entry, &opening).number();

    let purged = p.purge_remote().unwrap();

    // `main` of the hub is purged; the pull request is named, and the local purge waits.
    assert_eq!(p.hub().branch("main"), Some(purged.purge.new_main()));
    assert_eq!(purged.purge.open_pulls(), [number]);
    assert!(purged.local.is_err(), "{:?}", purged.local);
}

#[test]
fn an_open_pull_request_that_forked_from_a_removed_commit_does_not_hold_the_clone_back() {
    let mut p = Purging::new();
    p.delete_feature();
    let fork = p.child_of("mia", p.merged, "docs/fork.md");
    p.create("heads/fork", fork, &mia());
    let opening =
        Opening::try_new(Some(repository_id()), branch("fork"), fork, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("fork"), fork, vec![], None).unwrap();
    let number = by_hand::pull_naming(&p.m.f.clone, &human("mia"), entry, &opening).number();

    let purged = p.purge_remote().unwrap();

    // The plan names the pull request; the purge of the hub voids it, as its branch forked from
    // a removed commit, so the local purge does not wait for it (ADR-025).
    assert_eq!(purged.purge.open_pulls(), [number]);
    purged.local.unwrap();
    assert_eq!(p.m.f.local("main"), p.hub().branch("main"));
}
