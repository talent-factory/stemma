//! The command `stemma op calls`, run as a process (ADR-037, decision 10). The CLI writes no entry
//! of the call log, so the tests write them through the writer of the core.

mod common;

use std::fs;
use std::path::Path;

use common::{repository, run};
use stemma_core::calls::{Argument, Binding, CallOrigin, CallRecord, FsCallLog, ProcessId};
use stemma_core::oplog::OperationName;
use stemma_core::Actor;

fn origin(id: &str, session: &str, process: u8) -> CallOrigin {
    CallOrigin {
        actor: Actor::agent(id, "claude-opus-5-5", session, "daniel").unwrap(),
        process: ProcessId::from_bytes([process; 16]),
        binding: Binding::Claim,
        worktree: None,
    }
}

fn append(dir: &Path, origin: &CallOrigin, operation: &str, oplog: Vec<u64>) {
    let record = CallRecord::new(
        origin,
        1_767_000_000,
        OperationName::try_new(operation).unwrap(),
        vec![
            Argument::value("limit", "3").unwrap(),
            Argument::withheld("message").unwrap(),
        ],
        0,
        42,
        oplog,
    )
    .unwrap();
    FsCallLog::new(dir.join(".stemma")).append(record).unwrap();
}

#[test]
fn a_repository_without_calls_shows_nothing() {
    let dir = repository();
    let result = run(dir.path(), &["op", "calls"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "");
    // The command only reads: it makes no directory of the call log.
    assert!(!dir.path().join(".stemma/calls").exists());
}

#[test]
fn the_entries_are_listed_newest_first_and_filtered() {
    let dir = repository();
    let first = origin("claude-1", "s1", 1);
    let second = origin("claude-2", "s2", 2);
    append(dir.path(), &first, "commit", vec![2, 3]);
    append(dir.path(), &second, "log", Vec::new());
    append(dir.path(), &first, "log", Vec::new());

    let result = run(dir.path(), &["op", "calls"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let firsts: Vec<&str> = result
        .stdout
        .lines()
        .filter(|line| !line.starts_with(' '))
        .collect();
    assert_eq!(firsts.len(), 3, "{}", result.stdout);
    assert!(firsts[0].starts_with("3  ") && firsts[0].ends_with("  log  code 0  42 ms"));
    assert!(firsts[2].starts_with("1  ") && firsts[2].contains("  commit  "));
    assert!(
        result.stdout.contains(&format!(
            "    process {}  binding claim\n    arguments limit 3, message -\n    oplog 2-3\n",
            "01".repeat(16)
        )),
        "{}",
        result.stdout
    );

    let session = run(dir.path(), &["op", "calls", "--session", "s2"]);
    assert_eq!(
        session.stdout.lines().next().unwrap().split("  ").next(),
        Some("2")
    );
    let actor = run(
        dir.path(),
        &["op", "calls", "--actor", "claude-1", "-n", "1"],
    );
    assert_eq!(
        actor.stdout.lines().next().unwrap().split("  ").next(),
        Some("3")
    );
    let process = run(
        dir.path(),
        &["op", "calls", "--process", &"02".repeat(16), "--json"],
    );
    assert_eq!(process.code, 0, "{}", process.stderr);
    let lines: Vec<&str> = process.stdout.lines().collect();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("{\"schema\":1,\"number\":2,")
            && lines[0].contains("\"operation\":\"log\"")
            && lines[0].contains("{\"name\":\"message\",\"value\":null}"),
        "{}",
        lines[0]
    );
}

#[test]
fn a_process_that_is_not_an_identifier_is_a_usage_error() {
    let dir = repository();
    let result = run(dir.path(), &["op", "calls", "--process", "xyz"]);
    assert_eq!(result.code, 2, "{}", result.stderr);
}

#[test]
fn damage_of_the_chain_is_code_5() {
    let dir = repository();
    let first = origin("claude-1", "s1", 1);
    append(dir.path(), &first, "commit", Vec::new());
    append(dir.path(), &first, "log", Vec::new());
    let path = dir.path().join(".stemma/calls/000000000001");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("duration-ms 42", "duration-ms 43")).unwrap();
    let result = run(dir.path(), &["op", "calls"]);
    assert_eq!(result.code, 5, "{}", result.stderr);
    assert!(
        result.stderr.contains("entry 2") && result.stderr.contains("calls-tip"),
        "{}",
        result.stderr
    );
    assert_eq!(result.stdout, "");
}
