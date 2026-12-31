//! A command with `--json` that fails with a cause writes `{"schema":1,"cause":{...}}` as its last
//! line on the standard output, and the message on the standard error stream (ADR-039, decision
//! 4). Without `--json` the standard output stays empty. The kinds that only commands without
//! `--json` meet (`checked-out`, `lease-held` of a local lease, `no-lease`, and those of the merge
//! gate) are tested on the line of the CLI in its unit tests; `stale` of a hub in `push.rs`, and
//! the mapping of every kind, `lease-held` of a hub among them, in `stemma_api::cause`.

mod common;

use std::path::Path;

use common::{hold_the_lock, ok, operations, repository, run, track_ok, write, ACTOR};
use stemma_core::oplog::OperationName;
use stemma_core::refs::BranchName;
use stemma_core::repository::Repository;
use stemma_core::{Actor, AllowAll};

/// Another actor than [`ACTOR`], which owns the repositories of [`repository`].
const OTHER: &str = "human bob";

/// The last line of the standard output, with its line break.
fn last_line(stdout: &str) -> String {
    stdout
        .lines()
        .last()
        .map(|line| format!("{line}\n"))
        .unwrap_or_default()
}

#[test]
fn a_held_lock_writes_the_cause_locked_with_json_and_nothing_without() {
    let dir = repository();
    write(dir.path(), "a.txt", "one");
    track_ok(dir.path(), "a.txt");
    ok(dir.path(), &["commit", "-m", "one", "--actor", ACTOR]);
    write(dir.path(), "a.txt", "two");
    hold_the_lock(dir.path());
    let entries = operations(dir.path()).len();

    for command in [
        &["commit", "-m", "two"][..],
        &["status"][..],
        &["tag", "v1"][..],
    ] {
        let mut args = command.to_vec();
        args.extend(["--actor", ACTOR]);
        let plain = run(dir.path(), &args);
        args.push("--json");
        let json = run(dir.path(), &args);

        assert_eq!(plain.code, 6, "{command:?}: {}", plain.stderr);
        assert_eq!(plain.stdout, "", "{command:?}");
        assert_eq!(json.code, 6, "{command:?}: {}", json.stderr);
        assert!(
            json.stdout
                .starts_with(r#"{"schema":1,"cause":{"kind":"locked","file":""#)
                && json.stdout.ends_with("refs.lock\",\"retry\":false}}\n")
                && json.stdout.lines().count() == 1,
            "{command:?}: {}",
            json.stdout
        );
        // The message stays on the standard error stream, the same with and without `--json`.
        assert_eq!(json.stderr, plain.stderr, "{command:?}");
        assert!(json.stderr.starts_with("stemma: "), "{}", json.stderr);
    }
    assert_eq!(operations(dir.path()).len(), entries);
}

#[test]
fn a_snapshot_of_another_actor_writes_the_cause_not_owner() {
    let dir = repository();
    write(dir.path(), "a.txt", "one");
    track_ok(dir.path(), "a.txt");
    write(dir.path(), "a.txt", "two");

    for command in [&["commit", "-m", "two"][..], &["status"][..]] {
        let mut args = command.to_vec();
        args.extend(["--actor", OTHER, "--json"]);
        let result = run(dir.path(), &args);

        assert_eq!(result.code, 1, "{command:?}: {}", result.stderr);
        assert_eq!(
            result.stdout,
            format!(
                "{{\"schema\":1,\"cause\":{{\"kind\":\"not-owner\",\"owner\":\"{ACTOR}\"}}}}\n"
            ),
            "{command:?}"
        );
        assert!(
            result.stderr.contains("the working copy belongs to"),
            "{}",
            result.stderr
        );
    }
}

/// Moves `main` from its tip to the working-copy commit, as another process would between the
/// snapshot and the commit of a call: the next commit finds the branch past its parent.
fn move_main_past_the_parent(dir: &Path) -> (String, String) {
    let repository = Repository::open(dir).unwrap();
    let main = BranchName::try_new("main").unwrap();
    let tip = repository.refs().branch(&main).unwrap().unwrap();
    let working_copy = repository.refs().working_copy().unwrap();
    let actor: Actor = ACTOR.parse().unwrap();
    repository
        .update_branch(
            &OperationName::try_new("branch").unwrap(),
            &main,
            Some(tip),
            working_copy,
            &actor,
            &AllowAll,
        )
        .unwrap();
    (tip.to_string(), working_copy.to_string())
}

#[test]
fn a_commit_whose_branch_moved_writes_the_cause_stale_with_the_parents() {
    let dir = repository();
    write(dir.path(), "a.txt", "one");
    track_ok(dir.path(), "a.txt");
    ok(dir.path(), &["commit", "-m", "one", "--actor", ACTOR]);
    let (parent, moved) = move_main_past_the_parent(dir.path());
    write(dir.path(), "a.txt", "two");

    let result = run(
        dir.path(),
        &["commit", "-m", "two", "--actor", ACTOR, "--json"],
    );

    assert_eq!(result.code, 1, "{}", result.stderr);
    assert_eq!(
        last_line(&result.stdout),
        format!(
            "{{\"schema\":1,\"cause\":{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/main\",\
             \"expected\":[\"{parent}\"],\"found\":\"{moved}\"}}]}}}}\n"
        )
    );
    assert!(
        result
            .stderr
            .contains("committing would leave out what the branch has"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_failure_without_a_cause_writes_nothing_with_json() {
    let dir = repository();
    // Nothing to commit: a refusal of code 1 that is none of the cases of ADR-039.
    let result = run(
        dir.path(),
        &["commit", "-m", "empty", "--actor", ACTOR, "--json"],
    );

    assert_eq!(result.code, 1, "{}", result.stderr);
    assert_eq!(result.stdout, "");
}
