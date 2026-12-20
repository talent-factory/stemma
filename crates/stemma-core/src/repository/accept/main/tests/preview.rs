//! The preview of the verdict about `main` (ADR-031, STEMMA-452): it reaches the verdict that
//! the gate on a hub reaches for a move of `main`, and writes nothing.

use std::fs;
use std::path::Path;

use super::*;
use crate::merge::merge_commits;
use crate::repository::{MainPreview, PreviewContext, PreviewError, ReadAccess};

/// The files below the directory of a repository with their contents, then the bytes of the
/// record and of the statements.
type Written = (Vec<(String, Vec<u8>)>, Vec<u8>, Vec<u8>);

impl Hub {
    /// The preview for the pull request of `pull`, as a reader with `access` asks for it.
    fn preview_as(
        &self,
        pull: StatementHash,
        access: ReadAccess,
    ) -> Result<MainPreview, PreviewError> {
        let mut record = self.record.borrow_mut();
        let mut statements = self.statements.borrow_mut();
        let namespace = self.namespace.borrow();
        let mut context = PreviewContext::new(
            repository_id(),
            &mut *record,
            &mut *statements,
            self.time.get(),
        );
        if let Some(namespace) = namespace.as_ref() {
            context = context.with_namespace(namespace);
        }
        self.repository.preview_main(pull, context, access)
    }

    /// The preview for a reader who may read the repository.
    fn preview(&self, pull: StatementHash) -> MainPreview {
        self.preview_as(pull, ReadAccess::Granted).unwrap()
    }

    /// The files below the directory of the repository, with their contents, and the record
    /// and the statements: everything that a write of the preview would change.
    fn written(&self) -> Written {
        fn walk(dir: &Path, found: &mut Vec<(String, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.push((path.display().to_string(), fs::read(&path).unwrap()));
                }
            }
        }
        let mut found = Vec::new();
        walk(self.repository.path(), &mut found);
        found.sort();
        (
            found,
            self.record.borrow().0.clone(),
            self.statements.borrow().0.clone(),
        )
    }
}

impl Gated {
    /// The preview for the pull request of the test.
    fn preview(&self) -> MainPreview {
        self.wire.side().preview(self.pull)
    }

    /// The reason of a preview that refuses.
    fn preview_refused(&self) -> GateRefusal {
        match self.preview() {
            MainPreview::Refused { tip, reason } => {
                assert_eq!(tip, Some(self.tip()));
                reason
            }
            other => panic!("{other:?}"),
        }
    }

    /// Lets another change of `src/other.rs` land first, so that the merge of the head onto the
    /// new tip is a tree that the store does not hold.
    fn move_main_on(&mut self) {
        let register = register_of().encode();
        let mut files = base_files(&register, POLICY);
        files.push(("src/other.rs", "pub fn other() {}\n"));
        self.land_files("other", &files, &[bot(), cat(), daniel()], None);
    }
}

#[test]
fn a_preview_names_the_tree_that_the_gate_then_accepts() {
    let mut g = gated();
    g.move_main_on();
    g.approve(g.head, &bot());
    g.check(g.head, Some(g.tip()), CheckResult::Pass);
    let before = g.wire.side().written();

    let preview = g.preview();

    let MainPreview::Merge { tip, tree } = preview else {
        panic!("{preview:?}");
    };
    assert_eq!(tip, g.tip());
    // Nothing was written: no object of the merge, no record entry, and no statement.
    assert_eq!(g.wire.side().written(), before);
    let store = g.wire.side().repository.objects();
    assert!(!store.contains(&tree.object_id()).unwrap());
    // The agent builds the merge itself, and the gate accepts it with that tree.
    let merged = merge_commits(store, tip, g.head).unwrap().simplify();
    assert_eq!(merged.terms(), [tree]);
    let commit = Commit::try_new(
        tree,
        vec![tip],
        ChangeId::generate().unwrap(),
        Actor::human("daniel").unwrap(),
        2,
        "Merge pull request",
    )
    .unwrap();
    let commit = store.put_commit(&commit).unwrap();
    assert_eq!(verdict(g.land(commit)), None);
    // The pull request is merged now, which the next preview sees.
    assert_eq!(g.preview_refused(), GateRefusal::NotOpen);
}

#[test]
fn a_preview_refuses_with_the_reason_of_the_gate() {
    let mut g = gated();
    let merged = g.merge();
    // No check and no approval: the gate refuses for want of a result that counts.
    let expected = GateRefusal::NotChecked {
        level: RiskLevel::Zero,
        source: LevelSource::Paths,
    };
    assert_eq!(g.preview_refused(), expected);
    assert_eq!(refused(g.land(merged)), expected);
    g.check(g.head, Some(g.root), CheckResult::Pass);
    let expected = GateRefusal::NotApproved {
        level: RiskLevel::Zero,
        source: LevelSource::Paths,
        agents: 0,
        agents_needed: 1,
        humans: 0,
        humans_needed: 0,
    };
    assert_eq!(g.preview_refused(), expected);
    assert_eq!(refused(g.land(merged)), expected);
    g.approve(g.head, &bot());
    assert!(matches!(g.preview(), MainPreview::Merge { .. }));
}

#[test]
fn a_preview_of_a_conflict_writes_nothing_and_refuses() {
    let mut g = gated_with(POLICY, &[("src/lib.rs", "pub fn two() {}\n")]);
    let register = register_of().encode();
    let mut files = base_files(&register, POLICY);
    files.retain(|(path, _)| *path != "src/lib.rs");
    files.push(("src/lib.rs", "pub fn three() {}\n"));
    g.land_files("other", &files, &[bot(), cat(), daniel()], None);
    g.approve_all();
    g.check(g.head, Some(g.tip()), CheckResult::Pass);
    let before = g.wire.side().written();

    assert_eq!(g.preview_refused(), GateRefusal::Conflict);
    assert_eq!(g.wire.side().written(), before);
}

#[test]
fn a_preview_names_a_change_that_main_holds_already() {
    let mut g = gated();
    let moved = to(&g.wire, "heads/same", Some(g.root), None);
    push(&mut g.wire, &mia(), vec![moved]).unwrap();
    let opening = Opening::try_new(
        Some(repository_id()),
        crate::refs::BranchName::try_new("same").unwrap(),
        g.root,
        Vec::new(),
        None,
    )
    .unwrap();
    g.pull = submit(&mut g.wire, Body::Opening(opening), &mia());

    assert_eq!(g.preview(), MainPreview::Landed { tip: g.root });
}

#[test]
fn a_preview_of_an_unknown_pull_or_a_moved_branch_refuses() {
    let mut g = gated();
    let unknown = Statement::sign(
        Body::Approval(Approval::new(Some(repository_id()), g.pull, g.head)),
        &bot(),
    )
    .unwrap()
    .hash();
    assert!(matches!(
        g.wire.side().preview(unknown),
        MainPreview::Refused {
            reason: GateRefusal::NoPull,
            ..
        }
    ));
    let moved = to(&g.wire, "heads/feature", None, None);
    push(&mut g.wire, &mia(), vec![moved]).unwrap();
    assert_eq!(g.preview_refused(), GateRefusal::BranchMoved { head: None });
}

#[test]
fn a_preview_counts_the_bounds_by_the_time_of_the_hub() {
    let mut g = gated_with(
        "stemma-policy 1\nlevel 0 docs/\nmax-unverified 1\n",
        &[("docs/a.md", "a\n")],
    );
    g.approve(g.head, &bot());
    g.check(g.head, Some(g.root), CheckResult::Pass);
    assert_eq!(
        g.preview_refused(),
        GateRefusal::Unverified { count: 1, max: 1 }
    );
    g.check(g.root, None, CheckResult::Pass);
    assert!(matches!(g.preview(), MainPreview::Merge { .. }));
}

#[test]
fn a_preview_counts_the_namespace_policy() {
    // The policy of `T` gives `docs/` level 0; the namespace policy gives every path level 2.
    let mut g = gated();
    g.approve(g.head, &bot());
    g.check(g.head, Some(g.root), CheckResult::Pass);
    assert!(matches!(g.preview(), MainPreview::Merge { .. }));
    *g.wire.side().namespace.borrow_mut() = Some(namespace_of("stemma-policy 1\n"));
    let reason = g.preview_refused();
    assert!(
        matches!(
            reason,
            GateRefusal::NotApproved {
                level: RiskLevel::Two,
                ..
            }
        ),
        "{reason:?}"
    );
}

#[test]
fn a_reader_who_may_not_read_gets_the_same_answer_for_every_pull() {
    let g = gated();
    let error = g
        .wire
        .side()
        .preview_as(g.pull, ReadAccess::Denied)
        .unwrap_err();
    assert!(matches!(error, PreviewError::NotReadable));
    assert_eq!(error.answer(), Some(ErrorMessage::NotReadable));
}

#[test]
fn a_hub_without_main_holds_no_pull_request() {
    let hub = Hub::new();
    let pull = Statement::sign(
        Body::Approval(Approval::new(
            Some(repository_id()),
            StatementHash::from_digest(blake3::hash(b"none")),
            hub.commit("mia", &[("a", "a\n")], vec![]),
        )),
        &mia(),
    )
    .unwrap()
    .hash();
    assert_eq!(
        hub.preview(pull),
        MainPreview::Refused {
            tip: None,
            reason: GateRefusal::NoPull,
        }
    );
}

#[test]
fn a_repository_with_a_working_copy_has_no_preview() {
    let dir = TempDir::new();
    let owner = Actor::human("operator").unwrap();
    let repository = Repository::init(
        dir.path().join("clone"),
        &InitOptions::default(),
        &owner,
        &AllowAll,
    )
    .unwrap();
    let mut record = Memory::default();
    let mut statements = Memory::default();
    let context = PreviewContext::new(repository_id(), &mut record, &mut statements, START);
    let pull = Statement::sign(
        Body::Approval(Approval::new(
            Some(repository_id()),
            StatementHash::from_digest(blake3::hash(b"none")),
            commit_in(repository.objects(), "mia", &[("a", "a\n")], vec![]),
        )),
        &mia(),
    )
    .unwrap()
    .hash();
    let error = repository
        .preview_main(pull, context, ReadAccess::Granted)
        .unwrap_err();
    assert!(
        matches!(&error, PreviewError::Hub(inner) if matches!(**inner, crate::repository::AcceptError::NotBare { .. }))
    );
    assert_eq!(error.answer(), None);
}
