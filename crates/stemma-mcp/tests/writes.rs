//! The reads with a snapshot and the writes to the working copy and the branches (ADR-035,
//! decision 3): each tool answers with the object that its command writes with `--json`, which
//! the layer encodes for both, and a conflict after a merge or a rebase is a result with code 0
//! and its paths (ADR-039, decision 7).
//!
//! A write cannot be run twice on one repository, so each test builds two repositories in the
//! same way: the tools run on the first, the layer on the second, and the objects are compared
//! with the commit IDs masked, which differ by the time of their commits.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};
use stemma_api::branch::{self, BranchRequest};
use stemma_api::switch::{self, MergeRequest, RebaseRequest, SwitchRequest};
use stemma_api::track::{self, DiffRequest, TrackRequest};
use stemma_core::calls::FsCallLog;
use stemma_core::refs::BranchName;
use stemma_core::repository::{
    Changes, Comparison, InitOptions, Repository, Revision, SwitchTarget,
};
use stemma_core::{Actor, AllowAll};

const AGENT: &str = "agent claude-1 model=claude-opus-5-5 session=0d6f3c8e sponsor=daniel";

/// A directory that is removed when the value is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stemma-mcp-writes-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn agent() -> Actor {
    AGENT.parse().unwrap()
}

fn name(text: &str) -> BranchName {
    BranchName::try_new(text).unwrap()
}

/// A repository of the agent whose branches conflict: the first commit has `a.txt` with the lines
/// `a`, `b`, `c`; `main` changes `b` to `Y`, and `feature`, checked out, changes it to `B`.
fn twin() -> Scratch {
    let dir = Scratch::new();
    let path = dir.path();
    let repository = Repository::init(path, &InitOptions::default(), &agent(), &AllowAll).unwrap();
    fs::write(path.join("a.txt"), "a\nb\nc\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &agent(), &AllowAll)
        .unwrap();
    let _ = repository.commit("first", &agent(), &AllowAll).unwrap();
    branch::create(&BranchRequest {
        repository: path.to_owned(),
        actor: agent(),
        name: name("feature"),
        start: None,
    })
    .unwrap();
    fs::write(path.join("a.txt"), "a\nY\nc\n").unwrap();
    let _ = repository.commit("main", &agent(), &AllowAll).unwrap();
    switch::switch(&switch_request(
        path,
        SwitchTarget::Existing(name("feature")),
    ))
    .unwrap();
    fs::write(path.join("a.txt"), "a\nB\nc\n").unwrap();
    let _ = repository.commit("feature", &agent(), &AllowAll).unwrap();
    dir
}

fn switch_request(path: &Path, target: SwitchTarget) -> SwitchRequest {
    SwitchRequest {
        repository: path.to_owned(),
        actor: agent(),
        target,
        changes: Changes::Carry,
        take_over: false,
    }
}

/// Runs the server in `dir`, writes `messages` to its input, one per line, and returns the
/// answers, one per line, once it has ended at the end of the input.
fn serve(dir: &Path, messages: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir)
        .env("STEMMA_ACTOR", AGENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for message in messages {
            writeln!(stdin, "{message}").unwrap();
        }
    }
    let output: Output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn call(id: u64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": arguments,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        },
    })
}

/// The envelope of the answer to a tool call, checked against its text and `isError`.
fn envelope(answer: &Value) -> &Value {
    let result = &answer["result"];
    let envelope = &result["structuredContent"];
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, envelope);
    assert_eq!(result["isError"], json!(envelope["code"] != json!(0)));
    envelope
}

/// The envelope of a call that succeeded, without a message.
fn succeeded(answer: &Value) -> &Value {
    let envelope = envelope(answer);
    assert_eq!(envelope["code"], json!(0), "{envelope}");
    assert!(envelope.get("message").is_none(), "{envelope}");
    envelope
}

/// `text` with every commit ID (`b3:` and its hexadecimal digits) replaced by `b3:…`.
fn mask(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("b3:") {
        out.push_str(&rest[..at]);
        out.push_str("b3:…");
        let after = &rest[at + 3..];
        let digits = after.bytes().take_while(u8::is_ascii_hexdigit).count();
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// `value` with the commit IDs of its strings masked.
fn masked(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask(text)),
        Value::Array(items) => items.iter().map(masked).collect(),
        Value::Object(fields) => fields
            .iter()
            .map(|(name, value)| (name.clone(), masked(value)))
            .collect(),
        other => other.clone(),
    }
}

/// The object of a line of `--json`, masked.
fn object(line: &str) -> Value {
    masked(&serde_json::from_str(line).unwrap())
}

fn revision(text: &str) -> Revision {
    text.parse().unwrap()
}

fn operations(dir: &Path) -> Vec<String> {
    FsCallLog::new(dir.join(".stemma"))
        .entries()
        .unwrap()
        .iter()
        .map(|entry| entry.operation().to_string())
        .collect()
}

#[test]
fn every_write_answers_with_the_object_of_json() {
    let (tools, layer) = (twin(), twin());
    for dir in [&tools, &layer] {
        fs::write(dir.path().join("c.txt"), "c\n").unwrap();
    }
    let answers = serve(
        tools.path(),
        &[
            call(1, "track", json!({ "paths": ["c.txt"] })),
            call(2, "diff_working_copy", json!({ "paths": ["c.txt"] })),
            call(
                3,
                "branch_create",
                json!({ "name": "side", "start": "main" }),
            ),
            call(4, "switch", json!({ "name": "side" })),
            call(5, "merge", json!({ "branch": "feature" })),
            call(
                6,
                "switch",
                json!({ "name": "fix", "create": true, "start": "main" }),
            ),
            call(7, "switch", json!({ "name": "tags/main", "detach": true })),
        ],
    );

    // The same steps through the layer, as the command line runs them with `--json`.
    let path = layer.path();
    let tracked = track::track(&TrackRequest {
        repository: path.to_owned(),
        actor: agent(),
        paths: vec!["c.txt".to_owned()],
        take_over: false,
    })
    .unwrap();
    let diff = track::diff(&DiffRequest {
        repository: path.to_owned(),
        actor: agent(),
        comparison: Comparison::WithParent,
        paths: vec!["c.txt".to_owned()],
        take_over: false,
    })
    .unwrap();
    let start = branch::create(&BranchRequest {
        repository: path.to_owned(),
        actor: agent(),
        name: name("side"),
        start: Some(revision("main")),
    })
    .unwrap();
    let switched =
        switch::switch(&switch_request(path, SwitchTarget::Existing(name("side")))).unwrap();
    let merged = switch::merge(&MergeRequest {
        repository: path.to_owned(),
        actor: agent(),
        branch: name("feature"),
        message: None,
        take_over: false,
    })
    .unwrap();
    // The status after the merge, which lists the paths in conflict.
    let after_merge = stemma_api::status::status(&stemma_api::status::StatusRequest {
        repository: path.to_owned(),
        actor: agent(),
        take_over: false,
    })
    .unwrap();
    let after_merge = object(&stemma_api::status::json(&after_merge.result));
    let created = switch::switch(&switch_request(
        path,
        SwitchTarget::Create {
            name: name("fix"),
            start: Some(revision("main")),
        },
    ))
    .unwrap();
    // A tag `main` does not exist: detaching at `tags/main` fails in both.
    let detached = switch::switch(&switch_request(
        path,
        SwitchTarget::Detach(revision("tags/main")),
    ))
    .unwrap_err();
    let expected = [
        object(&track::tracked_json(&tracked.result.added)),
        object(&track::diff_json(&diff.result)),
        object(&branch::created_json(&name("side"), start)),
        object(&switch::switched_json(&switched.result)),
        object(&switch::merged_json(&merged.result)),
        object(&switch::switched_json(&created.result)),
    ];
    for (answer, expected) in answers.iter().zip(&expected) {
        let envelope = succeeded(answer);
        assert_eq!(&masked(&envelope["result"]), expected, "{envelope}");
    }

    assert_eq!(expected[0]["added"], json!(["c.txt"]));
    assert_eq!(expected[1]["files"][0]["path"], json!("c.txt"));
    assert!(expected[1]["entry"].is_null(), "track saved c.txt already");
    assert_eq!(expected[3]["changes"], json!("carried"));
    // The merge holds a conflict: a result with code 0 and the paths that `status` lists.
    let merge = &expected[4];
    assert_eq!(merge["kind"], json!("merge-commit"));
    assert_eq!(merge["conflicts"], json!([{ "path": "a.txt", "sides": 2 }]));
    assert_eq!(merge["conflicts"], after_merge["conflicts"]);
    assert_eq!(expected[5]["branch"], json!("fix"));

    // A failure is code 1 with the message of the command line, and no result.
    let failed = envelope(&answers[6]);
    assert_eq!(failed["code"], json!(detached.result.code()), "{failed}");
    assert!(failed.get("result").is_none(), "{failed}");
    assert_eq!(
        failed["message"],
        json!(format!("stemma: {}", detached.result))
    );

    // Every call has its entry in the call log, under the operation of its tool.
    assert_eq!(
        operations(tools.path()),
        [
            "track",
            "diff-working-copy",
            "branch-create",
            "switch",
            "merge",
            "switch",
            "switch"
        ]
    );
}

#[test]
fn a_conflict_after_a_rebase_is_code_0_with_its_paths() {
    let (tools, layer) = (twin(), twin());
    let answers = serve(
        tools.path(),
        &[
            call(1, "rebase", json!({ "target": "main" })),
            call(2, "status", json!({})),
            call(3, "rebase", json!({ "target": "main" })),
        ],
    );
    let rebased = switch::rebase(&RebaseRequest {
        repository: layer.path().to_owned(),
        actor: agent(),
        target: revision("main"),
        take_over: false,
    })
    .unwrap();
    let expected = object(&switch::rebased_json(&rebased.result));
    let rebase = succeeded(&answers[0]);
    assert_eq!(masked(&rebase["result"]), expected, "{rebase}");
    let conflicts = json!([{ "path": "a.txt", "sides": 2 }]);
    assert_eq!(rebase["result"]["branch"], json!("feature"));
    assert_eq!(rebase["result"]["replayed"][0]["conflicts"], conflicts);
    assert_eq!(rebase["result"]["conflicts"], conflicts);
    // `status` lists the same paths in the same fields.
    let status = succeeded(&answers[1]);
    assert_eq!(status["result"]["conflicts"], conflicts);
    // The branch has the target now: nothing is written.
    let again = succeeded(&answers[2]);
    assert_eq!(again["result"]["up_to_date"], json!(true), "{again}");
    assert!(again["result"]["entry"].is_null(), "{again}");
}

#[test]
fn arguments_that_the_command_line_refuses_are_code_2() {
    let dir = twin();
    let entries = || {
        Repository::open(dir.path())
            .unwrap()
            .oplog()
            .entries()
            .unwrap()
            .len()
    };
    let before = entries();
    let calls = [
        ("switch", json!({ "name": "tags/v1" })),
        ("switch", json!({ "name": "x", "start": "main" })),
        (
            "switch",
            json!({ "name": "x", "create": true, "detach": true }),
        ),
        ("switch", json!({ "name": "main", "discard": true })),
        ("track", json!({ "paths": [] })),
        ("track", json!({})),
        (
            "diff_working_copy",
            json!({ "commits": ["b3:00", "b3:01"] }),
        ),
        ("branch_create", json!({ "name": "" })),
        ("merge", json!({ "branch": "feature", "take_over": true })),
        ("rebase", json!({})),
    ];
    let messages: Vec<Value> = calls
        .iter()
        .zip(1..)
        .map(|((tool, arguments), id)| call(id, tool, arguments.clone()))
        .collect();
    for (answer, (tool, arguments)) in serve(dir.path(), &messages).iter().zip(&calls) {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(2), "{tool} {arguments}: {envelope}");
        assert!(
            envelope["message"]
                .as_str()
                .unwrap()
                .starts_with("stemma: invalid arguments: "),
            "{envelope}"
        );
    }
    assert_eq!(entries(), before, "no call wrote an entry");
}

/// The tip of `main` in the repository of `dir`.
fn main_tip(dir: &Path) -> String {
    Repository::open(dir)
        .unwrap()
        .refs()
        .branch(&name("main"))
        .unwrap()
        .unwrap()
        .to_string()
}

#[test]
fn below_the_root_track_takes_its_paths_from_the_root_and_a_diff_takes_one_commit() {
    let (tools, layer) = (twin(), twin());
    for dir in [&tools, &layer] {
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/x.txt"), "x\n").unwrap();
    }
    // The server runs in `sub`, and the paths are still those of the answers, from the root.
    let answers = serve(
        &tools.path().join("sub"),
        &[
            call(1, "track", json!({ "paths": ["sub/x.txt"] })),
            call(
                2,
                "diff_working_copy",
                json!({ "commits": [main_tip(tools.path())] }),
            ),
            call(3, "switch", json!({ "name": "main", "detach": true })),
        ],
    );
    let path = layer.path();
    let tracked = track::track(&TrackRequest {
        repository: path.to_owned(),
        actor: agent(),
        paths: vec!["sub/x.txt".to_owned()],
        take_over: false,
    })
    .unwrap();
    let main = main_tip(path);
    let diff = track::diff(&DiffRequest {
        repository: path.to_owned(),
        actor: agent(),
        comparison: Comparison::WithWorkingCopy(&main),
        paths: Vec::new(),
        take_over: false,
    })
    .unwrap();
    let detached = switch::switch(&switch_request(
        path,
        SwitchTarget::Detach(revision("main")),
    ))
    .unwrap();
    let expected = [
        object(&track::tracked_json(&tracked.result.added)),
        object(&track::diff_json(&diff.result)),
        object(&switch::switched_json(&detached.result)),
    ];
    for (answer, expected) in answers.iter().zip(&expected) {
        let envelope = succeeded(answer);
        assert_eq!(&masked(&envelope["result"]), expected, "{envelope}");
    }
    assert_eq!(expected[0]["added"], json!(["sub/x.txt"]));
    // `main` and the working copy differ in `a.txt` and `sub/x.txt`.
    assert_eq!(expected[1]["files"].as_array().unwrap().len(), 2);
    assert!(expected[2]["branch"].is_null(), "a detached HEAD");
    // The store holds the commit, so the call log records it.
    let entries = FsCallLog::new(tools.path().join(".stemma"))
        .entries()
        .unwrap();
    let commits = entries[1]
        .arguments()
        .iter()
        .find(|argument| argument.name() == "commits")
        .unwrap();
    assert_eq!(commits.recorded(), Some(main_tip(tools.path()).as_str()));
}

#[test]
fn the_descriptions_name_the_steps_of_the_causes_of_each_tool() {
    let dir = twin();
    let list = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        } },
    });
    let answers = serve(dir.path(), &[list]);
    let description = |tool: &str| {
        answers[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|definition| definition["name"] == tool)
            .unwrap()["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for tool in ["diff_working_copy", "track", "switch", "merge", "rebase"] {
        let text = description(tool);
        for kind in ["`locked`", "`stale`", "`not-owner`"] {
            assert!(text.contains(kind), "{tool}: {text}");
        }
    }
    assert!(description("switch").contains("`checked-out`"));
    assert!(description("switch").contains("choose another name"));
    assert!(!description("merge").contains("`checked-out`"));
    let branch_create = description("branch_create");
    assert!(branch_create.contains("`locked`") && branch_create.contains("`stale`"));
    assert!(!branch_create.contains("`not-owner`"), "{branch_create}");
    // Every tool meets `locked` at the lock of the call log, so every description and every
    // description of `cause` tells a lock that waiting releases from one that it does not.
    for definition in answers[0]["result"]["tools"].as_array().unwrap() {
        let text = definition["description"].as_str().unwrap();
        assert!(
            text.contains("`retry` false"),
            "{}: {text}",
            definition["name"]
        );
        let cause = definition["outputSchema"]["properties"]["cause"]["description"]
            .as_str()
            .unwrap();
        assert!(cause.contains("report to your human at once"), "{cause}");
        assert!(
            cause.contains("with `retry` true") && cause.contains("call again"),
            "{cause}"
        );
    }
    // A read names no write tool in the steps of its causes: a server with `--read-only`
    // offers none of them.
    for definition in answers[0]["result"]["tools"].as_array().unwrap() {
        if definition["annotations"]["readOnlyHint"] != json!(true) {
            continue;
        }
        let cause = definition["outputSchema"]["properties"]["cause"]["description"]
            .as_str()
            .unwrap();
        assert!(cause.contains("`stale`"), "{cause}");
        for write in ["`rebase`", "`branch_create`", "`switch`"] {
            assert!(!cause.contains(write), "{}: {cause}", definition["name"]);
        }
    }
}

#[test]
fn a_switch_without_changes_reports_the_conflicts_that_its_target_records() {
    let (tools, layer) = (twin(), twin());
    // `main` ends with a merge commit that records the conflict in `a.txt`; the working copy
    // is clean on `feature` again.
    for dir in [&tools, &layer] {
        let path = dir.path();
        switch::switch(&switch_request(path, SwitchTarget::Existing(name("main")))).unwrap();
        switch::merge(&MergeRequest {
            repository: path.to_owned(),
            actor: agent(),
            branch: name("feature"),
            message: None,
            take_over: false,
        })
        .unwrap();
        switch::switch(&switch_request(
            path,
            SwitchTarget::Existing(name("feature")),
        ))
        .unwrap();
    }
    let answers = serve(
        tools.path(),
        &[call(1, "switch", json!({ "name": "main" }))],
    );
    let switched = switch::switch(&switch_request(
        layer.path(),
        SwitchTarget::Existing(name("main")),
    ))
    .unwrap();
    let expected = object(&switch::switched_json(&switched.result));
    // The message may hold a warning: the limits cannot read the policy from a `main` whose tip
    // records a conflict, which this test does not cover.
    let envelope = envelope(&answers[0]);
    assert_eq!(envelope["code"], json!(0), "{envelope}");
    assert_eq!(masked(&envelope["result"]), expected, "{envelope}");
    assert_eq!(expected["changes"], json!("none"));
    assert_eq!(
        expected["conflicts"],
        json!([{ "path": "a.txt", "sides": 2 }])
    );
}

#[test]
fn the_server_starts_on_a_merge_commit_that_records_a_conflict() {
    // HEAD names the merge commit, a commit2; the server reads the mode of the repository from
    // it at its start (STEMMA-499: it ended with "is a commit2, not a commit").
    let dir = twin();
    let path = dir.path();
    switch::switch(&switch_request(path, SwitchTarget::Existing(name("main")))).unwrap();
    switch::merge(&MergeRequest {
        repository: path.to_owned(),
        actor: agent(),
        branch: name("feature"),
        message: None,
        take_over: false,
    })
    .unwrap();
    let answers = serve(
        path,
        &[
            call(1, "status", json!({})),
            call(2, "op_verify", json!({})),
        ],
    );
    let status = succeeded(&answers[0]);
    let conflicts = json!([{ "path": "a.txt", "sides": 2 }]);
    assert_eq!(status["result"]["conflicts"], conflicts, "{status}");
    succeeded(&answers[1]);
}

#[test]
fn a_new_branch_with_a_reserved_prefix_is_refused_as_by_the_command_line() {
    let dir = twin();
    let answers = serve(
        dir.path(),
        &[
            call(1, "switch", json!({ "name": "heads/x", "create": true })),
            call(2, "switch", json!({ "name": "tags/x", "create": true })),
        ],
    );
    for answer in &answers {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(1), "{envelope}");
        assert!(
            !envelope["message"]
                .as_str()
                .unwrap()
                .contains("invalid arguments"),
            "{envelope}"
        );
    }
    // The message is the refusal of the core for that name; the command line ends with 1 too.
    let refused = switch::switch(&switch_request(
        dir.path(),
        SwitchTarget::Create {
            name: name("heads/x"),
            start: None,
        },
    ))
    .unwrap_err();
    assert_eq!(
        envelope(&answers[0])["message"],
        json!(format!("stemma: {}", refused.result))
    );
}
