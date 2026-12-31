//! The server as a host runs it: the binary, with messages on its standard input.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use stemma_api::{commit, log, op_log, status};
use stemma_core::calls::{CallEntry, FsCallLog};
use stemma_core::repository::{InitOptions, Repository};
use stemma_core::{Actor, AllowAll};

const AGENT: &str = "agent claude-1 model=claude-opus-5-5 session=0d6f3c8e sponsor=daniel";

/// The tools that read without a snapshot, which the read-only mode offers, in their order.
const READS: [&str; 12] = [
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
];

/// The tools that take a snapshot or write to the working copy and the branches, in their order.
const LOCAL: [&str; 8] = [
    "status",
    "diff_working_copy",
    "track",
    "commit",
    "switch",
    "branch_create",
    "merge",
    "rebase",
];

/// The tools of pull requests, checks, and the exchange with a hub, in their order.
const HUB: [&str; 8] = [
    "pr_open",
    "pr_approve",
    "pr_close",
    "pr_merge",
    "pr_submit",
    "check_record",
    "fetch",
    "push",
];

/// A directory that is removed when the value is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stemma-mcp-{}-{}",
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

/// A repository of the agent with one tracked file and one commit.
fn repository() -> Scratch {
    let dir = Scratch::new();
    let repository =
        Repository::init(dir.path(), &InitOptions::default(), &agent(), &AllowAll).unwrap();
    fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &agent(), &AllowAll)
        .unwrap();
    let _first = repository.commit("first", &agent(), &AllowAll).unwrap();
    dir
}

/// Runs the server in `dir` with `args`, writes `messages` to its input, one per line, and
/// returns when it has ended at the end of the input.
fn serve(dir: &Path, actor: &str, args: &[&str], messages: &[Value]) -> Output {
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
            // A server that ended at its start closes its input; that is what the test looks at.
            let _ = writeln!(stdin, "{message}");
        }
    }
    child.wait_with_output().unwrap()
}

/// The answers of the server, one per line.
fn answers(output: &Output) -> Vec<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

fn request(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] = meta();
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
    assert_eq!(envelope["schema"], json!(1));
    // A successful call has no cause (ADR-039, decision 4).
    if envelope["code"] == json!(0) {
        assert!(envelope.get("cause").is_none(), "{envelope}");
    }
    envelope
}

fn calls(dir: &Path) -> Vec<CallEntry> {
    FsCallLog::new(dir.join(".stemma")).entries().unwrap()
}

fn tool_names(answer: &Value) -> Vec<String> {
    answer["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// A key of the server in `keys`, which no call uses: the repositories of these tests are
/// open, so it is not checked against a register.
fn open_key(keys: &Scratch) -> PathBuf {
    let key = keys.path().join("agent.pub");
    fs::write(
        &key,
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEgHWll+choVbi4Hmd5cwMUyTcbn6vHN1GJQho7FMhXd\n",
    )
    .unwrap();
    key
}

#[test]
fn the_list_has_every_tool_and_the_read_only_mode_only_those_with_read_only_hint() {
    let dir = repository();
    let list = request(1, "tools/list", json!({}));
    let keys = Scratch::new();
    let key = open_key(&keys);
    let all = answers(&serve(
        dir.path(),
        AGENT,
        &["--key", key.to_str().unwrap()],
        std::slice::from_ref(&list),
    ));
    assert_eq!(
        tool_names(&all[0]),
        [READS.as_slice(), LOCAL.as_slice(), HUB.as_slice()].concat()
    );
    // Without a key, `push`, which signs every call, is not offered, and a call of it is refused
    // as an unknown tool whose message names the option.
    let keyless = answers(&serve(
        dir.path(),
        AGENT,
        &[],
        &[
            list.clone(),
            call(
                2,
                "push",
                json!({ "remote": "hub", "references": ["main"] }),
            ),
        ],
    ));
    let mut signing = HUB.to_vec();
    signing.retain(|tool| *tool != "push");
    assert_eq!(
        tool_names(&keyless[0]),
        [READS.as_slice(), LOCAL.as_slice(), signing.as_slice()].concat()
    );
    assert_eq!(keyless[1]["error"]["code"], json!(-32602));
    assert!(keyless[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("without `--key`"));
    let read_only = answers(&serve(dir.path(), AGENT, &["--read-only"], &[list]));
    assert_eq!(tool_names(&read_only[0]), READS);
    for tool in read_only[0]["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["annotations"]["readOnlyHint"], json!(true), "{tool}");
        assert!(tool["outputSchema"].is_object(), "{tool}");
        assert!(tool["inputSchema"].is_object(), "{tool}");
    }
    for tool in all[0]["result"]["tools"].as_array().unwrap() {
        let schema = &tool["outputSchema"];
        assert_eq!(
            schema["properties"]["cause"]["type"],
            json!("object"),
            "{tool}"
        );
        // `cause` is optional and never part of `result`.
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("cause")));
        assert!(schema["properties"]["result"]["properties"]
            .get("cause")
            .is_none());
    }
    let status = &all[0]["result"]["tools"][READS.len()];
    assert_eq!(status["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(status["annotations"]["destructiveHint"], json!(false));
    assert!(status["description"]
        .as_str()
        .unwrap()
        .contains("retry later"));
    // A tool that the read-only mode does not list is unknown to it.
    let refused = answers(&serve(
        dir.path(),
        AGENT,
        &["--read-only"],
        &[call(2, "status", json!({}))],
    ));
    assert_eq!(refused[0]["error"]["code"], json!(-32602));
    assert!(calls(dir.path()).is_empty());
}

#[test]
fn the_envelope_carries_the_objects_of_json() {
    let dir = repository();
    // The objects that the command line writes with `--json`, before the calls change anything.
    let expected_log: Vec<Value> = log::log(&log::LogRequest {
        repository: dir.path().to_owned(),
        limit: None,
        first_parent: false,
    })
    .unwrap()
    .items()
    .map(|item| serde_json::from_str(&item.json()).unwrap())
    .collect();
    let expected_op_log: Vec<Value> = op_log::op_log(&op_log::OpLogRequest {
        repository: dir.path().to_owned(),
        limit: NonZeroUsize::new(100).unwrap(),
    })
    .unwrap()
    .items()
    .map(|item| serde_json::from_str(&item.json()).unwrap())
    .collect();
    let output = serve(
        dir.path(),
        AGENT,
        &[],
        &[
            call(1, "log", json!({})),
            call(2, "op_log", json!({})),
            call(3, "log", json!({ "limit": 1 })),
        ],
    );
    let answers = answers(&output);
    let log = envelope(&answers[0]);
    assert_eq!(log["code"], json!(0));
    assert_eq!(log["result"], json!(expected_log));
    assert_eq!(log["truncated"], json!(false));
    assert!(log.get("message").is_none());
    let op_log = envelope(&answers[1]);
    assert_eq!(op_log["result"], json!(expected_op_log));
    assert_eq!(op_log["truncated"], json!(false));
    let bounded = envelope(&answers[2]);
    assert_eq!(bounded["result"], json!(expected_log[..1]));
    assert_eq!(bounded["truncated"], json!(true));
}

#[test]
fn status_and_commit_answer_with_the_objects_of_json() {
    let dir = repository();
    fs::write(dir.path().join("a.txt"), "b\n").unwrap();
    let output = serve(
        dir.path(),
        AGENT,
        &[],
        &[
            call(1, "status", json!({})),
            call(2, "commit", json!({ "message": "second" })),
        ],
    );
    let answers = answers(&output);
    // The status after the calls is the same, as nothing changed since the commit; its
    // `changes` differ, so it is compared field by field with the object of `--json`.
    let status = envelope(&answers[0]);
    assert_eq!(status["code"], json!(0));
    assert_eq!(status["result"]["clean"], json!(false));
    assert_eq!(
        status["result"]["changes"],
        json!([{ "kind": "M", "path": "a.txt" }])
    );
    let commit = envelope(&answers[1]);
    assert_eq!(commit["code"], json!(0));
    let repository = Repository::open(dir.path()).unwrap();
    let head = repository.refs().resolve_head().unwrap().unwrap();
    assert_eq!(commit["result"]["commit"], json!(head.to_string()));
    assert_eq!(commit["result"]["resumed"], json!(false));
    // The object of `--json` for the state after the calls.
    let after = status::status(&status::StatusRequest {
        repository: dir.path().to_owned(),
        actor: agent(),
        take_over: false,
    })
    .unwrap();
    let after: Value = serde_json::from_str(&status::json(&after.result)).unwrap();
    assert_eq!(after["clean"], json!(true));
    let keys = |value: &Value| {
        value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&status["result"]), keys(&after));
    // The object that `commit --json` writes for this commit.
    assert_eq!(
        commit["result"],
        json!({ "schema": 1, "commit": head.to_string(), "branch": "main", "resumed": false })
    );
}

#[test]
fn every_call_writes_one_entry_of_the_call_log() {
    let dir = repository();
    // A key of the server, which no call here uses: the repository is open, so it is not
    // checked against a register.
    let keys = Scratch::new();
    let key = keys.path().join("agent.pub");
    fs::write(
        &key,
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEgHWll+choVbi4Hmd5cwMUyTcbn6vHN1GJQho7FMhXd\n",
    )
    .unwrap();
    let output = serve(
        dir.path(),
        AGENT,
        &["--key", key.to_str().unwrap()],
        &[
            call(1, "log", json!({ "limit": 7 })),
            // Arguments that do not match the tool: code 2, as a result.
            call(2, "log", json!({ "limit": "seven" })),
            call(3, "commit", json!({})),
            call(4, "op_log", json!({ "bogus": true })),
            // An unknown tool is an error of the protocol and writes no entry.
            call(5, "purge", json!({})),
            // A failure of the operation is a result with its code.
            call(6, "pr_show", json!({ "pull": "9" })),
            // Without `limit`, the entry has no argument.
            call(7, "op_log", json!({})),
        ],
    );
    let answers = answers(&output);
    assert_eq!(answers.len(), 7);
    for (answer, code) in [
        (&answers[1], 2),
        (&answers[2], 2),
        (&answers[3], 2),
        (&answers[5], 1),
    ] {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(code), "{envelope}");
        assert!(envelope["message"].is_string(), "{envelope}");
        assert!(envelope.get("result").is_none(), "{envelope}");
        // Neither invalid arguments nor an unknown pull request have a cause.
        assert!(envelope.get("cause").is_none(), "{envelope}");
    }
    assert_eq!(answers[4]["error"]["code"], json!(-32602));
    let entries = calls(dir.path());
    let summary: Vec<(String, u8, usize)> = entries
        .iter()
        .map(|entry| {
            (
                entry.operation().as_str().to_owned(),
                entry.code(),
                entry.arguments().len(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("log".to_owned(), 0, 1),
            ("log".to_owned(), 2, 0),
            ("commit".to_owned(), 2, 0),
            ("op-log".to_owned(), 2, 0),
            ("pr-show".to_owned(), 1, 1),
            ("op-log".to_owned(), 0, 0),
        ]
    );
    // The limit of the call, not the one more that the layer was asked for.
    assert_eq!(entries[0].arguments()[0].recorded(), Some("7"));
    // `pull` alone: the key of the server is no argument of a call without `remote`.
    assert_eq!(entries[4].arguments()[0].name(), "pull");
    // One process, one identifier, and the actor of the start.
    assert!(entries
        .iter()
        .all(|entry| entry.process() == entries[0].process()));
    assert!(entries.iter().all(|entry| entry.actor() == &agent()));
    assert_eq!(entries[0].binding(), &stemma_core::calls::Binding::Claim);
}

#[test]
fn protocol_errors_are_errors_of_json_rpc() {
    let dir = repository();
    let without_meta = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let mut old = request(2, "tools/list", json!({}));
    old["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
    let unknown = request(3, "resources/list", json!({}));
    let notification = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
    // An answer of the client is never answered.
    let response = json!({ "jsonrpc": "2.0", "id": 7, "result": {} });
    let discover = request(4, "server/discover", json!({}));
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir.path())
        .env("STEMMA_ACTOR", AGENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for message in [
            &without_meta,
            &old,
            &unknown,
            &notification,
            &response,
            &discover,
        ] {
            writeln!(stdin, "{message}").unwrap();
        }
        writeln!(stdin, "{{ not json").unwrap();
    }
    let answers = answers(&child.wait_with_output().unwrap());
    // The notification gets no answer.
    assert_eq!(answers.len(), 5);
    assert_eq!(answers[0]["error"]["code"], json!(-32602));
    assert_eq!(answers[1]["error"]["code"], json!(-32022));
    assert_eq!(
        answers[1]["error"]["data"],
        json!({ "supported": ["2026-07-28"], "requested": "2025-11-25" })
    );
    assert_eq!(answers[2]["error"]["code"], json!(-32601));
    assert_eq!(
        answers[3]["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert_eq!(
        answers[3]["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        json!("stemma-mcp")
    );
    assert_eq!(answers[4]["error"]["code"], json!(-32700));
}

/// Holds the lock of the references as another process would.
fn hold_the_lock(dir: &Path) {
    fs::write(
        dir.join(".stemma").join("refs.lock"),
        "stemma-lock 1\nhost other-host\npid 4711\ntoken 1-0-left\n",
    )
    .unwrap();
}

/// The cause in the line `{"schema":1,"cause":{...}}` that the command line writes for `error`
/// with `--json`.
fn cause_of_the_line(error: &stemma_api::Error) -> Value {
    let line = error.failure_cause().unwrap().line();
    let line: Value = serde_json::from_str(&line).unwrap();
    line["cause"].clone()
}

#[test]
fn a_failure_with_a_cause_carries_it_in_the_envelope_as_the_line_of_the_command_line() {
    let dir = repository();
    fs::write(dir.path().join("a.txt"), "b\n").unwrap();
    hold_the_lock(dir.path());
    // The directory as the layer below is given it, so that the path of the lock is the same.
    let output = serve(
        dir.path(),
        AGENT,
        &["-C", dir.path().to_str().unwrap()],
        &[
            call(1, "status", json!({})),
            call(2, "commit", json!({ "message": "second" })),
        ],
    );
    let answers = answers(&output);
    // The same failures through the layer, as the command line meets them.
    let status = status::status(&status::StatusRequest {
        repository: dir.path().to_owned(),
        actor: agent(),
        take_over: false,
    })
    .unwrap_err();
    let commit = commit::commit(&commit::CommitRequest {
        repository: dir.path().to_owned(),
        actor: agent(),
        message: "second".to_owned(),
        take_over: false,
    })
    .unwrap_err();
    for (answer, error) in [(&answers[0], &status.result), (&answers[1], &commit.result)] {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(6), "{envelope}");
        assert_eq!(envelope["cause"], cause_of_the_line(error), "{envelope}");
        assert_eq!(envelope["cause"]["kind"], json!("locked"), "{envelope}");
        assert!(envelope["cause"]["file"]
            .as_str()
            .unwrap()
            .ends_with("refs.lock"));
        // A command on another host made the lock, which waiting does not release.
        assert_eq!(envelope["cause"]["retry"], json!(false), "{envelope}");
        // The cause stands next to `result`, never in it: a failure has no result.
        assert!(envelope.get("result").is_none(), "{envelope}");
        assert!(envelope["message"]
            .as_str()
            .unwrap()
            .starts_with("stemma: "));
    }
    // Both calls are in the call log with code 6.
    let codes: Vec<u8> = calls(dir.path()).iter().map(|entry| entry.code()).collect();
    assert_eq!(codes, [6, 6]);
}

/// Holds the lock of the references as a running process does: the lock file and its guard,
/// which the server, a process of its own, finds held.
fn hold_the_guard(dir: &Path) -> fs::File {
    let stemma = dir.join(".stemma");
    fs::write(
        stemma.join("refs.lock"),
        format!(
            "stemma-lock 1\nhost this-host\npid {}\ntoken 1-0-held\n",
            std::process::id()
        ),
    )
    .unwrap();
    let guard = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(stemma.join("refs.lock.guard"))
        .unwrap();
    let start = Instant::now();
    loop {
        match guard.try_lock() {
            Ok(()) => return guard,
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("the guard cannot be held: {error}"),
        }
    }
}

#[test]
fn a_lock_that_a_running_process_holds_asks_for_a_retry() {
    let dir = repository();
    let guard = hold_the_guard(dir.path());
    let output = serve(
        dir.path(),
        AGENT,
        &["-C", dir.path().to_str().unwrap()],
        &[call(1, "status", json!({}))],
    );
    drop(guard);
    let answers = answers(&output);
    let envelope = envelope(&answers[0]);
    assert_eq!(envelope["code"], json!(6), "{envelope}");
    assert_eq!(envelope["cause"]["kind"], json!("locked"), "{envelope}");
    assert!(
        envelope["cause"]["file"]
            .as_str()
            .unwrap()
            .ends_with("refs.lock"),
        "{envelope}"
    );
    // Waiting can release the lock, so the agent calls again.
    assert_eq!(envelope["cause"]["retry"], json!(true), "{envelope}");
}

#[test]
fn a_held_lock_of_the_call_log_gives_the_cause_locked_with_its_file() {
    let dir = repository();
    // A command on another host made the lock of the call log, which waiting does not release.
    fs::write(
        dir.path().join(".stemma").join("calls.lock"),
        "stemma-lock 1\nhost other-host\npid 4711\ntoken 1-0-left\n",
    )
    .unwrap();
    let output = serve(dir.path(), AGENT, &[], &[call(1, "status", json!({}))]);
    let answers = answers(&output);
    let envelope = envelope(&answers[0]);
    assert_eq!(envelope["code"], json!(6), "{envelope}");
    assert_eq!(envelope["cause"]["kind"], json!("locked"), "{envelope}");
    assert!(
        envelope["cause"]["file"]
            .as_str()
            .unwrap()
            .ends_with("calls.lock"),
        "{envelope}"
    );
    // The lock names another host: waiting does not release it, so the agent reports at once.
    assert_eq!(envelope["cause"]["retry"], json!(false), "{envelope}");
    assert!(envelope.get("result").is_none(), "{envelope}");
    assert!(
        envelope["message"]
            .as_str()
            .unwrap()
            .contains("the call log is locked"),
        "{envelope}"
    );
    // The check before the operation refused the call, so it wrote no entry.
    fs::remove_file(dir.path().join(".stemma").join("calls.lock")).unwrap();
    assert!(calls(dir.path()).is_empty());
}

#[test]
fn a_working_copy_taken_over_after_the_start_gives_the_cause_not_owner() {
    let dir = repository();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir.path())
        .env("STEMMA_ACTOR", AGENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // The answer to `ping` shows that the checks of the start have passed.
    writeln!(stdin, "{}", request(1, "ping", json!({}))).unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["id"],
        json!(1)
    );
    // Another actor takes the working copy over while the server runs.
    let other: Actor = "human bob".parse().unwrap();
    fs::write(dir.path().join("a.txt"), "b\n").unwrap();
    let taken = status::status(&status::StatusRequest {
        repository: dir.path().to_owned(),
        actor: other.clone(),
        take_over: true,
    })
    .unwrap();
    assert!(taken.entry.is_some());
    writeln!(stdin, "{}", call(2, "status", json!({}))).unwrap();
    drop(stdin);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    assert!(child.wait().unwrap().success());
    let answer: Value = serde_json::from_str(rest.trim_end()).unwrap();
    let envelope = envelope(&answer);
    assert_eq!(envelope["code"], json!(1), "{envelope}");
    assert_eq!(
        envelope["cause"],
        json!({ "kind": "not-owner", "owner": other.to_string() })
    );
    assert!(envelope.get("result").is_none(), "{envelope}");
}

/// The output of a server that ended at its start.
fn refused(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn the_start_refuses_a_session_that_looks_like_a_link() {
    let dir = repository();
    let actor = "agent claude-1 model=m session=https://example.org/t/1 sponsor=daniel";
    let message = refused(&serve(dir.path(), actor, &["--read-only"], &[]));
    assert!(message.contains("link to a transcript"), "{message}");
    assert!(calls(dir.path()).is_empty());
}

#[test]
fn the_start_refuses_another_owner_unless_read_only() {
    let dir = repository();
    let other = "agent claude-2 model=m session=s2 sponsor=daniel";
    let message = refused(&serve(dir.path(), other, &[], &[]));
    assert!(
        message.contains("belongs to") && message.contains("stemma worktree add"),
        "{message}"
    );
    // A read-only server starts there, offers no tool that takes a snapshot, and refuses one by
    // name, without an entry in the call log.
    let list = request(1, "tools/list", json!({}));
    let answers = answers(&serve(
        dir.path(),
        other,
        &["--read-only"],
        &[list, call(2, "status", json!({}))],
    ));
    assert_eq!(tool_names(&answers[0]), READS);
    assert_eq!(answers[1]["error"]["code"], json!(-32602));
    assert!(answers[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--read-only"));
    assert!(calls(dir.path()).is_empty());
}

#[test]
fn the_binding_of_an_enforcing_repository_stands_in_every_entry() {
    use stemma_core::calls::Binding;
    use stemma_core::register::{enter_enforcing, Identity, Register};
    use stemma_core::signature::PublicKey;

    let daniel = "human daniel";
    let dir = Scratch::new();
    let repository = Repository::init(
        dir.path(),
        &InitOptions::default(),
        &daniel.parse().unwrap(),
        &AllowAll,
    )
    .unwrap();
    // A key pair, so that the server can prove at its start that it holds the key.
    let keys = Scratch::new();
    let key = keys.path().join("daniel");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "daniel", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    let line = fs::read_to_string(keys.path().join("daniel.pub")).unwrap();
    let public = PublicKey::from_openssh(line.trim()).unwrap();
    let register =
        Register::with_owner(Identity::human("daniel").unwrap(), public.clone()).unwrap();
    enter_enforcing(&repository, &register).unwrap();
    let log = || call(1, "log", json!({}));
    answers(&serve(
        dir.path(),
        daniel,
        &["--key", key.to_str().unwrap()],
        &[log()],
    ));
    answers(&serve(dir.path(), daniel, &["--read-only"], &[log()]));
    let message = refused(&serve(dir.path(), daniel, &[], &[log()]));
    assert!(message.contains("--read-only"), "{message}");
    // A copy of the line of the register is a public key alone: the server does not start, also
    // when it is read-only (ADR-036, decision 8).
    let copy = keys.path().join("copy.pub");
    fs::write(&copy, &line).unwrap();
    for extra in [&[][..], &["--read-only"][..]] {
        let mut args = vec!["--key", copy.to_str().unwrap()];
        args.extend_from_slice(extra);
        let message = refused(&serve(dir.path(), daniel, &args, &[log()]));
        assert!(
            message.contains("cannot prove that it holds the key"),
            "{message}"
        );
    }
    let bindings: Vec<Binding> = calls(dir.path())
        .iter()
        .map(|entry| entry.binding().clone())
        .collect();
    assert_eq!(
        bindings,
        [
            Binding::Key(public.fingerprint().to_string()),
            Binding::Entry
        ]
    );
}

#[test]
fn a_line_that_is_not_utf_8_gets_a_parse_error_and_the_server_goes_on() {
    let dir = repository();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir.path())
        .env("STEMMA_ACTOR", AGENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"\xff\"}\n")
            .unwrap();
        writeln!(stdin, "{}", request(2, "ping", json!({}))).unwrap();
    }
    let answers = answers(&child.wait_with_output().unwrap());
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0]["error"]["code"], json!(-32700));
    assert_eq!(answers[1]["id"], json!(2));
}

#[test]
fn the_start_refuses_a_key_on_a_hardware_token() {
    let dir = repository();
    let keys = Scratch::new();
    let key = keys.path().join("token.pub");
    fs::write(
        &key,
        "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFm09YGZYtVgeW\
         /T3vTXpKAbUH+xJ4DComHFmDyIvwd3AAAABHNzaDo=\n",
    )
    .unwrap();
    let message = refused(&serve(
        dir.path(),
        AGENT,
        &["--key", key.to_str().unwrap()],
        &[],
    ));
    assert!(message.contains("hardware token"), "{message}");
}

#[test]
fn the_start_needs_an_actor() {
    let dir = repository();
    let output = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir.path())
        .env_remove("STEMMA_ACTOR")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let message = refused(&output);
    assert!(message.contains("actor"), "{message}");
}

/// Lands `policy` as the policy file on `main`, the base commit of the limits.
fn land_policy(dir: &Path, policy: &str) {
    let repository = Repository::open(dir).unwrap();
    fs::write(dir.join(".stemma-policy"), policy).unwrap();
    repository
        .track(&[".stemma-policy".to_owned()], &agent(), &AllowAll)
        .unwrap();
    let _policy = repository.commit("policy", &agent(), &AllowAll).unwrap();
}

#[test]
fn a_call_over_the_limit_is_code_6_with_the_field_limit_and_two_processes_count_together() {
    let dir = repository();
    land_policy(dir.path(), "stemma-policy 3\nlimit actor calls 3 minute\n");
    // Two calls in the first process, then the process ends.
    let first = answers(&serve(
        dir.path(),
        AGENT,
        &[],
        &[call(1, "log", json!({})), call(2, "op_log", json!({}))],
    ));
    assert!(first
        .iter()
        .all(|answer| envelope(answer)["code"] == json!(0)));
    // A second process of the same actor counts on: the third call passes, and the fourth and
    // the fifth are refused.
    let second = answers(&serve(
        dir.path(),
        AGENT,
        &[],
        &[
            call(1, "log", json!({})),
            call(2, "commit", json!({ "message": "more" })),
            call(3, "log", json!({})),
        ],
    ));
    assert_eq!(envelope(&second[0])["code"], json!(0));
    for answer in &second[1..] {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(6), "{envelope}");
        assert!(envelope.get("result").is_none(), "{envelope}");
        let limit = &envelope["limit"];
        assert_eq!(limit["scope"], json!("actor"), "{envelope}");
        assert_eq!(limit["class"], json!("calls"), "{envelope}");
        assert_eq!(limit["allowed"], json!(3), "{envelope}");
        assert_eq!(limit["window"], json!(60), "{envelope}");
        let wait = limit["retry_after"].as_u64().unwrap();
        assert!((1..=60).contains(&wait), "{envelope}");
        let message = envelope["message"].as_str().unwrap();
        assert!(
            message.starts_with(
                "stemma: limit reached: 3 calls per minute for agent claude-1; retry in "
            ),
            "{message}"
        );
    }
    let entries = calls(dir.path());
    let summary: Vec<(String, u8, Option<String>)> = entries
        .iter()
        .map(|entry| {
            (
                entry.operation().as_str().to_owned(),
                entry.code(),
                entry.limited().map(|limited| limited.to_string()),
            )
        })
        .collect();
    let limited = Some("actor calls 3 minute".to_owned());
    assert_eq!(
        summary,
        [
            ("log".to_owned(), 0, None),
            ("op-log".to_owned(), 0, None),
            ("log".to_owned(), 0, None),
            ("commit".to_owned(), 6, limited.clone()),
            ("log".to_owned(), 6, limited),
        ]
    );
    // The refused commit did not run: the operation log has no entry of it.
    assert!(entries[3].oplog().is_empty());
    let history = log::log(&log::LogRequest {
        repository: dir.path().to_owned(),
        limit: None,
        first_parent: false,
    })
    .unwrap();
    assert!(history
        .items()
        .all(|item| !item.json().contains("\"more\"")));
}

#[test]
fn a_write_meets_the_limit_of_writes_and_a_read_passes() {
    let dir = repository();
    land_policy(dir.path(), "stemma-policy 3\nlimit actor writes 1 minute\n");
    fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
    let answers = answers(&serve(
        dir.path(),
        AGENT,
        &[],
        &[
            call(1, "commit", json!({ "message": "one" })),
            call(2, "commit", json!({ "message": "two" })),
            // `status` takes a snapshot, and counts as a read.
            call(3, "status", json!({})),
            call(4, "log", json!({})),
        ],
    ));
    assert_eq!(envelope(&answers[0])["code"], json!(0));
    let refused = envelope(&answers[1]);
    assert_eq!(refused["code"], json!(6), "{refused}");
    assert_eq!(refused["limit"]["class"], json!("writes"), "{refused}");
    assert_eq!(refused["limit"]["allowed"], json!(1), "{refused}");
    for answer in &answers[2..] {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(0), "{envelope}");
        assert!(envelope.get("limit").is_none(), "{envelope}");
    }
}

#[test]
fn the_tools_name_the_field_limit_in_their_schema() {
    let answers = answers(&serve(
        repository().path(),
        AGENT,
        &[],
        &[request(1, "tools/list", json!({}))],
    ));
    for tool in answers[0]["result"]["tools"].as_array().unwrap() {
        let limit = &tool["outputSchema"]["properties"]["limit"];
        assert_eq!(limit["required"], json!(["scope"]), "{tool}");
        assert!(tool["description"]
            .as_str()
            .unwrap()
            .contains("a limit is reached"));
    }
}

#[test]
fn the_tools_of_a_hub_are_open_world_and_name_their_next_steps() {
    let keys = Scratch::new();
    let key = open_key(&keys);
    let answers = answers(&serve(
        repository().path(),
        AGENT,
        &["--key", key.to_str().unwrap()],
        &[request(1, "tools/list", json!({}))],
    ));
    let tools = answers[0]["result"]["tools"].as_array().unwrap();
    let tool = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == json!(name))
            .unwrap_or_else(|| panic!("no tool {name}"))
    };
    for name in HUB {
        let annotations = &tool(name)["annotations"];
        assert_eq!(annotations["readOnlyHint"], json!(false), "{name}");
        assert_eq!(annotations["openWorldHint"], json!(true), "{name}");
        // `push` and `pr_close` take something back that cannot be had again (ADR-035,
        // decision 3).
        assert_eq!(
            annotations["destructiveHint"],
            json!(name == "push" || name == "pr_close"),
            "{name}"
        );
        // Neither `--offline`, `--level`, `--delete`, `--take-over`, nor a key is an argument
        // (decision 2).
        let properties = tool(name)["inputSchema"]["properties"].as_object().unwrap();
        for left_out in ["offline", "level", "delete", "take_over", "key", "actor"] {
            assert!(!properties.contains_key(left_out), "{name}: {left_out}");
        }
    }
    for name in ["status", "commit"] {
        assert_eq!(tool(name)["annotations"]["openWorldHint"], json!(false));
        assert_eq!(tool(name)["annotations"]["destructiveHint"], json!(false));
    }
    let description = |name: &str| tool(name)["description"].as_str().unwrap().to_owned();
    // The tools that make a statement name `pr_submit` for a failure after their entry
    // (ADR-038, decision 8).
    for name in ["pr_open", "pr_approve", "pr_close", "check_record"] {
        assert!(description(name).contains("call `pr_submit`"), "{name}");
    }
    // A check belongs to no pull request: its description names the one whose head it is.
    assert!(description("check_record").contains("whose head is this commit"));
    assert!(!description("check_record").contains("for the pull request"));
    // The next step for each kind of cause (ADR-039, decision 8).
    assert!(description("pr_open").contains("`no-lease`"));
    for kind in [
        "`gate-conflict`",
        "`not-checked`",
        "`pull-moved`",
        "`gate-contended`",
        "`stale` with `remote`",
    ] {
        assert!(description("pr_merge").contains(kind), "{kind}");
        assert!(
            tool("pr_merge")["outputSchema"]["properties"]["cause"]["description"]
                .as_str()
                .unwrap()
                .contains(kind),
            "{kind}"
        );
    }
    for kind in ["`stale` with `remote`", "`lease-held` with `remote`"] {
        assert!(description("push").contains(kind), "{kind}");
    }
    assert!(tool("push")["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .contains(&json!("references")));
}
