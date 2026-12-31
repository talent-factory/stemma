//! The reads without a snapshot (ADR-035, decision 3): each tool answers with the objects that
//! its command writes with `--json`, which the layer encodes for both, and a list keeps the items
//! that decision 8 names.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};
use stemma_api::check::{self, CheckRecordRequest};
use stemma_api::pr::{self, PrOpenRequest, Submitting};
use stemma_api::switch::{self, SwitchRequest};
use stemma_api::track::{self, DiffRequest};
use stemma_api::{branch, lease, network, tag, verify, worktree};
use stemma_core::calls::FsCallLog;
use stemma_core::object::CommitId;
use stemma_core::oplog::CheckResult;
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
            "stemma-mcp-reads-{}-{}",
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

/// A repository of the agent with something for every read: `main` at the first commit, the
/// branch `feature` at the second, checked out, the branch `zeta` and the tag `v1` at the first,
/// a pull request of `feature`, and two check results, a failure of the first commit and then a
/// pass of the second.
struct Fixture {
    dir: Scratch,
    first: CommitId,
    second: CommitId,
}

fn fixture() -> Fixture {
    let dir = Scratch::new();
    let path = dir.path().to_owned();
    let repository = Repository::init(&path, &InitOptions::default(), &agent(), &AllowAll).unwrap();
    fs::write(path.join("a.txt"), "a\nb\nc\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &agent(), &AllowAll)
        .unwrap();
    let first = repository
        .commit("first", &agent(), &AllowAll)
        .unwrap()
        .commit;
    switch::switch(&SwitchRequest {
        repository: path.clone(),
        actor: agent(),
        target: SwitchTarget::Create {
            name: name("feature"),
            start: None,
        },
        changes: Changes::Carry,
        take_over: false,
    })
    .unwrap();
    fs::write(path.join("a.txt"), "a\nB\nc\n").unwrap();
    let second = repository
        .commit("second", &agent(), &AllowAll)
        .unwrap()
        .commit;
    branch::create(&branch::BranchRequest {
        repository: path.clone(),
        actor: agent(),
        name: name("zeta"),
        start: Some(Revision::Commit(first.object_id())),
    })
    .unwrap();
    tag::tag(&tag::TagRequest {
        repository: path.clone(),
        actor: agent(),
        name: name("v1"),
        commit: Some(first.object_id()),
    })
    .unwrap();
    let _opened = pr::pr_open(&PrOpenRequest {
        repository: path.clone(),
        actor: agent(),
        key: None,
        branch: "feature".to_owned(),
        reviewers: Vec::new(),
        repairs: None,
        submitting: Submitting::default(),
    })
    .unwrap();
    for (commit, result) in [(first, CheckResult::Fail), (second, CheckResult::Pass)] {
        check::check_record(&CheckRecordRequest {
            repository: path.clone(),
            actor: agent(),
            key: None,
            commit: Revision::Commit(commit.object_id()),
            result,
            base: None,
            submitting: Submitting::default(),
        })
        .unwrap();
    }
    Fixture { dir, first, second }
}

/// Runs the server in `dir` with `args`, writes `messages` to its input, one per line, and
/// returns the answers, one per line, once it has ended at the end of the input.
fn serve(dir: &Path, args: &[&str], messages: &[Value]) -> Vec<Value> {
    serve_as(dir, AGENT, args, messages)
}

/// [`serve`] with another actor.
fn serve_as(dir: &Path, actor: &str, args: &[&str], messages: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir)
        .env("STEMMA_ACTOR", actor)
        .args(args)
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

fn request(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn call(id: u64, tool: &str, arguments: Value) -> Value {
    request(
        id,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    )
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

/// The objects of lines of `--json`.
fn objects<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Value> {
    lines
        .into_iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn object(line: &str) -> Value {
    serde_json::from_str(line).unwrap()
}

/// The objects that the commands write with `--json` and without `--limit`, read before the
/// calls.
struct Expected {
    branches: Vec<Value>,
    tags: Vec<Value>,
    worktrees: Vec<Value>,
    remotes: Vec<Value>,
    pulls: Vec<Value>,
    checks: Vec<Value>,
    lease: Value,
    verified: Value,
    diff: Value,
}

fn expected(fixture: &Fixture) -> Expected {
    let path = fixture.dir.path();
    let mut branches = branch::list(path).unwrap();
    let rows = std::mem::take(&mut branches.rows);
    let branch_lines: Vec<String> = rows.iter().map(|row| branches.json(row).unwrap()).collect();
    let tag_lines: Vec<String> = tag::tags(path)
        .unwrap()
        .iter()
        .map(tag::Tag::json)
        .collect();
    let worktree_lines: Vec<String> = worktree::list(path)
        .unwrap()
        .iter()
        .map(worktree::json)
        .collect();
    let remote_lines: Vec<String> = network::remote_list(path)
        .unwrap()
        .iter()
        .map(network::ListedRemote::json)
        .collect();
    let pull_lines: Vec<String> = pr::pr_list(path, None)
        .unwrap()
        .items
        .iter()
        .map(pr::Listed::json)
        .collect();
    let check_lines: Vec<String> = check::checks(path)
        .unwrap()
        .iter()
        .map(check::json)
        .collect();
    let lease = lease::lease_show(&lease::LeaseShowRequest {
        repository: path.to_owned(),
        branch: "feature".to_owned(),
    })
    .unwrap()
    .json();
    let verified = verify::verify(&verify::VerifyRequest {
        repository: path.to_owned(),
        anchor: None,
        hub: None,
        key: None,
    })
    .unwrap()
    .json();
    let (old, new) = (fixture.first.to_string(), fixture.second.to_string());
    let diff = track::diff(&DiffRequest {
        repository: path.to_owned(),
        actor: agent(),
        comparison: Comparison::Commits(&old, &new),
        paths: Vec::new(),
        take_over: false,
    })
    .unwrap();
    Expected {
        branches: objects(branch_lines.iter().map(String::as_str)),
        tags: objects(tag_lines.iter().map(String::as_str)),
        worktrees: objects(worktree_lines.iter().map(String::as_str)),
        remotes: objects(remote_lines.iter().map(String::as_str)),
        pulls: objects(pull_lines.iter().map(String::as_str)),
        checks: objects(check_lines.iter().map(String::as_str)),
        lease: object(&lease),
        verified: object(&verified),
        diff: object(&track::diff_json(&diff.result)),
    }
}

#[test]
fn every_read_answers_with_the_objects_of_json() {
    let fixture = fixture();
    let expected = expected(&fixture);
    let commits = json!([fixture.first.to_string(), fixture.second.to_string()]);
    let answers = serve(
        fixture.dir.path(),
        &[],
        &[
            call(1, "branch_list", json!({})),
            call(2, "tag_list", json!({})),
            call(3, "worktree_list", json!({})),
            call(4, "remote_list", json!({})),
            call(5, "pr_list", json!({})),
            call(6, "check_list", json!({})),
            call(7, "lease_show", json!({ "branch": "feature" })),
            call(8, "op_verify", json!({})),
            call(9, "diff_commits", json!({ "commits": commits })),
        ],
    );
    let lists = [
        &expected.branches,
        &expected.tags,
        &expected.worktrees,
        &expected.remotes,
        &expected.pulls,
        &expected.checks,
    ];
    for (answer, items) in answers.iter().zip(lists) {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(0), "{envelope}");
        assert_eq!(&envelope["result"], &json!(items), "{envelope}");
        assert_eq!(envelope["truncated"], json!(false), "{envelope}");
        assert!(envelope.get("message").is_none(), "{envelope}");
    }
    // The fixture has something in every list but the remotes.
    assert_eq!(expected.branches.len(), 3);
    assert_eq!(expected.branches[0]["branch"], json!("feature"));
    assert_eq!(expected.branches[0]["current"], json!(true));
    assert_eq!(expected.tags.len(), 1);
    assert_eq!(expected.worktrees[0]["branch"], json!("feature"));
    assert_eq!(expected.pulls[0]["state"], json!("open"));
    assert_eq!(expected.pulls[0]["approvals"]["count"], json!(0));
    assert_eq!(expected.checks.len(), 2);
    for (answer, value) in
        answers[6..]
            .iter()
            .zip([&expected.lease, &expected.verified, &expected.diff])
    {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(0), "{envelope}");
        assert_eq!(&envelope["result"], value, "{envelope}");
        assert!(envelope.get("truncated").is_none(), "{envelope}");
    }
    assert_eq!(expected.lease["holder"], json!(null));
    assert!(expected.verified["anchor"].is_string());
    let file = &expected.diff["files"][0];
    assert_eq!(file["path"], json!("a.txt"));
    let lines = &file["hunks"][0]["lines"];
    assert_eq!(
        lines[1],
        json!({ "kind": "delete", "old": 2, "new": null, "text": "b\n" })
    );
    assert_eq!(
        lines[2],
        json!({ "kind": "insert", "old": null, "new": 2, "text": "B\n" })
    );
}

#[test]
fn a_bound_keeps_the_first_items_by_name_and_the_newest_entries() {
    let fixture = fixture();
    let expected = expected(&fixture);
    // A second pull request, of `gamma` at the second commit, opened after the one of `feature`.
    let path = fixture.dir.path().to_owned();
    branch::create(&branch::BranchRequest {
        repository: path.clone(),
        actor: agent(),
        name: name("gamma"),
        start: Some(Revision::Commit(fixture.second.object_id())),
    })
    .unwrap();
    let _opened = pr::pr_open(&PrOpenRequest {
        repository: path,
        actor: agent(),
        key: None,
        branch: "gamma".to_owned(),
        reviewers: Vec::new(),
        repairs: None,
        submitting: Submitting::default(),
    })
    .unwrap();
    let (first, second) = (fixture.first.to_string(), fixture.second.to_string());
    let answers = serve(
        fixture.dir.path(),
        &[],
        &[
            call(1, "branch_list", json!({ "limit": 1 })),
            call(2, "check_list", json!({ "limit": 1 })),
            call(3, "tag_list", json!({ "limit": 1 })),
            call(4, "pr_list", json!({ "limit": 500 })),
            call(5, "check_list", json!({ "limit": 501 })),
            call(6, "pr_list", json!({ "limit": 1 })),
            call(
                7,
                "diff_commits",
                json!({ "commits": [first, second], "paths": ["a.txt"] }),
            ),
        ],
    );
    let branches = envelope(&answers[0]);
    assert_eq!(branches["result"], json!(expected.branches[..1]));
    assert_eq!(branches["truncated"], json!(true));
    // The newest result, the pass of the second commit.
    let checks = envelope(&answers[1]);
    assert_eq!(checks["result"], json!(expected.checks[1..]));
    assert_eq!(checks["result"][0]["result"], json!("pass"));
    assert_eq!(checks["truncated"], json!(true));
    let tags = envelope(&answers[2]);
    assert_eq!(tags["result"], json!(expected.tags));
    assert_eq!(tags["truncated"], json!(false));
    let all_pulls = envelope(&answers[3]);
    assert_eq!(all_pulls["truncated"], json!(false));
    assert_eq!(envelope(&answers[4])["code"], json!(2));
    // The newest pull request, not the first.
    let pulls = envelope(&answers[5]);
    assert_eq!(pulls["result"].as_array().unwrap().len(), 1, "{pulls}");
    assert_eq!(pulls["result"][0]["branch"], json!("gamma"));
    assert_eq!(pulls["truncated"], json!(true));
    // The kept pull request, approvals included, is the newest of the full list: the bound
    // inside the layer does not change what the tool answers.
    let newest = all_pulls["result"].as_array().unwrap().last().unwrap();
    assert_eq!(&pulls["result"][0], newest);
    assert!(newest["approvals"].is_object(), "{newest}");
    let diff = envelope(&answers[6]);
    assert_eq!(diff["result"]["files"][0]["path"], json!("a.txt"), "{diff}");
    assert_eq!(diff["result"]["differs"], json!(true));
}

#[test]
fn diff_commits_takes_its_paths_from_the_root_when_the_server_runs_below_it() {
    let fixture = fixture();
    let below = fixture.dir.path().join("sub");
    fs::create_dir(&below).unwrap();
    let (first, second) = (fixture.first.to_string(), fixture.second.to_string());
    let answers = serve(
        &below,
        &[],
        &[call(
            1,
            "diff_commits",
            json!({ "commits": [first, second], "paths": ["a.txt"] }),
        )],
    );
    let diff = envelope(&answers[0]);
    assert_eq!(diff["code"], json!(0), "{diff}");
    assert_eq!(diff["result"]["files"][0]["path"], json!("a.txt"), "{diff}");
}

#[test]
fn arguments_that_do_not_fit_are_code_2_and_a_failure_keeps_its_code() {
    let fixture = fixture();
    let first = fixture.first.to_string();
    let unknown = format!("b3:{}", "ab".repeat(32));
    let verified = verify::verify(&verify::VerifyRequest {
        repository: fixture.dir.path().to_owned(),
        anchor: None,
        hub: None,
        key: None,
    })
    .unwrap();
    let anchor = verified.last.unwrap().to_string();
    let answers = serve(
        fixture.dir.path(),
        &[],
        &[
            call(1, "diff_commits", json!({ "commits": [first] })),
            call(2, "diff_commits", json!({ "commits": [first, "main"] })),
            call(3, "op_verify", json!({ "anchor": "seven" })),
            call(4, "lease_show", json!({})),
            call(5, "op_verify", json!({ "anchor": anchor })),
            call(6, "lease_show", json!({ "branch": "no such/../name" })),
            call(
                7,
                "diff_commits",
                json!({ "commits": [first, first], "paths": ["a.txt"] }),
            ),
            // An ID that names no commit of the store, as the ID of a blob would.
            call(8, "diff_commits", json!({ "commits": [first, unknown] })),
            call(9, "diff_commits", json!({})),
        ],
    );
    for answer in &answers[..4] {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(2), "{envelope}");
        assert!(envelope.get("result").is_none(), "{envelope}");
    }
    let checked = envelope(&answers[4]);
    assert_eq!(checked["code"], json!(0), "{checked}");
    assert_eq!(checked["result"]["checked"], json!(anchor));
    let refused = envelope(&answers[5]);
    assert_eq!(refused["code"], json!(1), "{refused}");
    let same = envelope(&answers[6]);
    assert_eq!(same["result"]["differs"], json!(false), "{same}");
    assert_eq!(same["result"]["files"], json!([]), "{same}");
    let foreign = envelope(&answers[7]);
    assert_ne!(foreign["code"], json!(0), "{foreign}");
    let missing = envelope(&answers[8]);
    assert_eq!(missing["code"], json!(2), "{missing}");
    assert!(
        missing["message"]
            .to_string()
            .contains("`commits` is required"),
        "{missing}"
    );
    // Every call has its entry, with the operation of its form and the classes of its
    // arguments: the commits with their values, the paths and the anchor without.
    let entries = FsCallLog::new(fixture.dir.path().join(".stemma"))
        .entries()
        .unwrap();
    let foreign_code = u8::try_from(foreign["code"].as_u64().unwrap()).unwrap();
    let summary: Vec<(&str, u8)> = entries
        .iter()
        .map(|entry| (entry.operation().as_str(), entry.code()))
        .collect();
    assert_eq!(
        summary,
        [
            ("diff-commits", 2),
            ("diff-commits", 2),
            ("op-verify", 2),
            ("lease-show", 2),
            ("op-verify", 0),
            ("lease-show", 1),
            ("diff-commits", 0),
            ("diff-commits", foreign_code),
            ("diff-commits", 2),
        ]
    );
    let arguments = |number: usize| -> Vec<(String, Option<String>)> {
        entries[number]
            .arguments()
            .iter()
            .map(|argument| {
                (
                    argument.name().to_owned(),
                    argument.recorded().map(str::to_owned),
                )
            })
            .collect()
    };
    assert_eq!(arguments(4), [("anchor".to_owned(), None)]);
    // Text that names no branch, and an ID that names no commit, are withheld.
    assert_eq!(arguments(5), [("branch".to_owned(), None)]);
    assert_eq!(arguments(7), [("commits".to_owned(), None)]);
    assert_eq!(
        arguments(6),
        [
            ("commits".to_owned(), Some(format!("{first},{first}"))),
            ("paths".to_owned(), None),
        ]
    );
}

#[test]
fn the_read_only_mode_offers_every_read_without_a_snapshot() {
    let fixture = fixture();
    let answers = serve(
        fixture.dir.path(),
        &["--read-only"],
        &[request(1, "tools/list", json!({}))],
    );
    let tools = answers[0]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "log",
            "op_log",
            "op_verify",
            "branch_list",
            "tag_list",
            "worktree_list",
            "remote_list",
            "lease_show",
            "pr_list",
            "pr_show",
            "check_list",
            "diff_commits",
        ]
    );
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], json!(true), "{name}");
        assert_eq!(
            tool["annotations"]["openWorldHint"],
            json!(name == "pr_show"),
            "{name}"
        );
        let list = tool["inputSchema"]["properties"].get("limit").is_some();
        assert_eq!(
            tool["outputSchema"]["properties"]
                .get("truncated")
                .is_some(),
            list,
            "{name}"
        );
    }
}

#[test]
fn a_read_only_server_reads_the_working_copy_of_another_owner() {
    let fixture = fixture();
    let other = "agent claude-2 model=m session=s2 sponsor=daniel";
    let commits = json!([fixture.first.to_string(), fixture.second.to_string()]);
    let answers = serve_as(
        fixture.dir.path(),
        other,
        &["--read-only"],
        &[
            call(1, "diff_commits", json!({ "commits": commits })),
            call(2, "branch_list", json!({})),
        ],
    );
    for answer in &answers {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(0), "{envelope}");
    }
    assert_eq!(envelope(&answers[0])["result"]["differs"], json!(true));
}
