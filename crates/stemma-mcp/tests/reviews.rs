//! The tools of pull requests and checks on a pull request of this clone (STEMMA-483): each
//! answers with the object that its command writes with `--json`, which the tests read back
//! through the lists of the layer and the history.
//!
//! The agent works in the main worktree and opens its pull requests there; the human reviewer
//! approves, checks, and merges from a worktree of its own, as the start of a server refuses a
//! working copy of another owner.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};
use stemma_api::check;
use stemma_api::pr;
use stemma_api::switch::{self, SwitchRequest};
use stemma_api::worktree::{self, WorktreeAddRequest};
use stemma_core::calls::FsCallLog;
use stemma_core::refs::BranchName;
use stemma_core::repository::{Changes, InitOptions, Repository, SwitchTarget, WorktreeBranch};
use stemma_core::{Actor, AllowAll};

const AGENT: &str = "agent claude-1 model=claude-opus-5-5 session=0d6f3c8e sponsor=daniel";
/// The owner of the second worktree, a reviewer independent of the change of the agent.
const REVIEWER: &str = "human eve";
/// An Ed25519 public key, made for tests; nobody here holds its private half. A server in an
/// open repository signs nothing, but takes it at its start as any server does.
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIjwWEZ4603dDnTO8ilPzaYzYG5PnbKb6TxOzauTQ9du";

/// A directory that is removed when the value is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stemma-mcp-reviews-{}-{}",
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

fn reviewer() -> Actor {
    REVIEWER.parse().unwrap()
}

fn name(text: &str) -> BranchName {
    BranchName::try_new(text).unwrap()
}

/// An open repository of the agent: one commit on `main`, and the branches `feature` and `other`
/// with a commit each; `feature` is checked out. The worktree `review` of the reviewer is at
/// [`review`].
fn repository() -> Scratch {
    let dir = Scratch::new();
    let path = dir.path().join("work");
    fs::create_dir(&path).unwrap();
    let who = agent();
    let repository = Repository::init(&path, &InitOptions::default(), &who, &AllowAll).unwrap();
    fs::write(path.join("a.txt"), "a\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &who, &AllowAll)
        .unwrap();
    let _first = repository.commit("first", &who, &AllowAll).unwrap();
    for (branch, text) in [("other", "other\n"), ("feature", "feature\n")] {
        switch::switch(&SwitchRequest {
            repository: path.clone(),
            actor: who.clone(),
            target: SwitchTarget::Create {
                name: name(branch),
                start: Some(stemma_core::repository::Revision::Branch(name("main"))),
            },
            changes: Changes::Carry,
            take_over: false,
        })
        .unwrap();
        fs::write(path.join("a.txt"), text).unwrap();
        let _commit = repository.commit(text, &who, &AllowAll).unwrap();
    }
    let _added = worktree::add(&WorktreeAddRequest {
        repository: path.clone(),
        actor: who,
        path: review(&dir),
        branch: WorktreeBranch::Create(name("review")),
        owner: Some(reviewer()),
    })
    .unwrap();
    for place in [path, review(&dir)] {
        fs::write(place.join("key.pub"), format!("{KEY}\n")).unwrap();
    }
    dir
}

/// The main worktree of the agent.
fn work(dir: &Scratch) -> PathBuf {
    dir.path().join("work")
}

/// The worktree of the reviewer.
fn review(dir: &Scratch) -> PathBuf {
    dir.path().join("review")
}

/// Runs the server in `dir` as `actor` with the key of the repository, writes `messages` to its
/// input, one per line, and returns the answers, one per line.
fn serve(dir: &Path, actor: &str, messages: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"))
        .current_dir(dir)
        .env("STEMMA_ACTOR", actor)
        .args(["--key", "key.pub"])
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
    let output = child.wait_with_output().unwrap();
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
fn envelope(answer: &Value) -> Value {
    let result = &answer["result"];
    let envelope = result["structuredContent"].clone();
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, envelope);
    assert_eq!(result["isError"], json!(envelope["code"] != json!(0)));
    envelope
}

/// The fields that the `outputSchema` of each tool names as required in `result`, from
/// `tools/list` of a server in `dir`.
fn required(answers: &[Value]) -> std::collections::HashMap<String, Vec<String>> {
    answers[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            let fields = tool["outputSchema"]["properties"]["result"]["required"]
                .as_array()
                .map(|fields| {
                    fields
                        .iter()
                        .map(|field| field.as_str().unwrap().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            (tool["name"].as_str().unwrap().to_owned(), fields)
        })
        .collect()
}

/// Checks that the `result` of `envelope`, the answer of `tool`, has every field that the
/// schema of the tool requires, so that a client that checks the contract takes it.
fn fits(required: &std::collections::HashMap<String, Vec<String>>, tool: &str, envelope: &Value) {
    for field in &required[tool] {
        assert!(
            envelope["result"].get(field).is_some(),
            "{tool}: no `{field}` in {envelope}"
        );
    }
}

fn list_tools() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "tools/list",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        },
    })
}

/// The objects of `pr list --json`, as the layer writes them.
fn pulls(dir: &Path) -> Vec<Value> {
    pr::pr_list(dir, None)
        .unwrap()
        .items
        .iter()
        .map(|listed| serde_json::from_str(&listed.json()).unwrap())
        .collect()
}

/// The objects of `check list --json`, as the layer writes them.
fn checks(dir: &Path) -> Vec<Value> {
    check::checks(dir)
        .unwrap()
        .iter()
        .map(|found| serde_json::from_str(&check::json(found)).unwrap())
        .collect()
}

fn branch(dir: &Path, name: &str) -> String {
    Repository::open(dir)
        .unwrap()
        .refs()
        .branch(&BranchName::try_new(name).unwrap())
        .unwrap()
        .unwrap()
        .to_string()
}

#[test]
fn a_pull_request_of_this_clone_is_opened_approved_checked_and_merged_through_the_tools() {
    let dir = repository();
    let path = &work(&dir);
    let main = branch(path, "main");
    let feature = branch(path, "feature");
    let required = required(&serve(path, AGENT, &[list_tools()]));
    let opened = serve(
        path,
        AGENT,
        &[
            call(1, "pr_open", json!({ "branch": "feature" })),
            call(2, "pr_open", json!({ "branch": "other" })),
        ],
    );
    let listed = pulls(path);
    for (answer, listed) in opened.iter().zip(&listed) {
        let answer = envelope(answer);
        assert_eq!(answer["code"], json!(0), "{answer}");
        fits(&required, "pr_open", &answer);
        let result = &answer["result"];
        assert_eq!(result["pull"], listed["pull"]);
        assert_eq!(result["entry"], listed["pull"]);
        assert_eq!(result["statement"], listed["id"]);
        assert_eq!(result["branch"], listed["branch"]);
        // A pull request of this clone sends nothing.
        assert_eq!(result["submission"], Value::Null);
    }
    let pull = listed[0]["pull"].to_string();
    let other = listed[1]["pull"].to_string();
    // The reviewer approves the first pull request, records the checks on the tip of `main`,
    // and merges it. The server holds a key, which `pr merge` refuses for a pull request of
    // this clone: the tool does not pass it then.
    let reviewed = serve(
        &review(&dir),
        REVIEWER,
        &[
            call(3, "pr_approve", json!({ "pull": pull })),
            call(
                4,
                "check_record",
                json!({ "commit": "feature", "result": "pass", "base": "main" }),
            ),
            call(5, "pr_merge", json!({ "pull": pull })),
        ],
    );
    let approved = envelope(&reviewed[0]);
    assert_eq!(approved["code"], json!(0), "{approved}");
    for field in ["pull", "id", "branch", "head"] {
        assert_eq!(approved["result"][field], listed[0][field], "{field}");
    }
    assert_eq!(approved["result"]["submission"], Value::Null);
    fits(&required, "pr_approve", &approved);
    let recorded = envelope(&reviewed[1]);
    assert_eq!(recorded["code"], json!(0), "{recorded}");
    fits(&required, "check_record", &recorded);
    let found = checks(path).pop().unwrap();
    assert_eq!(recorded["result"]["commit"], found["commit"]);
    assert_eq!(recorded["result"]["commit"], json!(feature));
    assert_eq!(recorded["result"]["result"], found["result"]);
    assert_eq!(recorded["result"]["base"], found["base"]);
    assert_eq!(recorded["result"]["base"], json!(main));
    assert_eq!(recorded["result"]["entry"], found["number"]);
    let merged = envelope(&reviewed[2]);
    assert_eq!(merged["code"], json!(0), "{merged}");
    fits(&required, "pr_merge", &merged);
    let result = &merged["result"];
    assert_eq!(result["pull"].to_string(), pull);
    assert_eq!(result["tip"], json!(main));
    assert_eq!(result["commit"], json!(branch(path, "main")));
    assert_eq!(result["remote"], Value::Null);
    assert_eq!(result["record_entry"], Value::Null);
    assert_eq!(result["main_followed"], json!(true));
    // No worktree has `main` checked out.
    assert_eq!(result["followed"]["state"], json!("no-worktree"));
    // The agent closes its other pull request.
    let closed = serve(
        path,
        AGENT,
        &[call(6, "pr_close", json!({ "pull": other }))],
    );
    let closed = envelope(&closed[0]);
    assert_eq!(closed["code"], json!(0), "{closed}");
    fits(&required, "pr_close", &closed);
    for field in ["pull", "id", "branch", "head"] {
        assert_eq!(closed["result"][field], listed[1][field], "{field}");
    }
    let states: Vec<Value> = pulls(path)
        .into_iter()
        .map(|pull| pull["state"].clone())
        .collect();
    assert_eq!(states, [json!("merged"), json!("closed")]);
    // The call log names each operation, with the classes of its arguments.
    let entries = FsCallLog::new(path.join(".stemma")).entries().unwrap();
    assert_eq!(entries.len(), 6);
    let operations: Vec<String> = entries
        .iter()
        .map(|entry| entry.operation().to_string())
        .collect();
    assert_eq!(
        operations,
        [
            "pr-open",
            "pr-open",
            "pr-approve",
            "check-record",
            "pr-merge",
            "pr-close"
        ]
    );
    let arguments = |index: usize| -> Vec<(String, Option<String>)> {
        entries[index]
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
    let named = |index: usize, name: &str| {
        arguments(index)
            .into_iter()
            .find(|(given, _)| given == name)
            .map(|(_, value)| value)
    };
    assert_eq!(named(0, "branch"), Some(Some("feature".to_owned())));
    // The pull request and the revisions are text as given, which is withheld.
    assert_eq!(named(2, "pull"), Some(None));
    assert_eq!(named(3, "commit"), Some(None));
    assert_eq!(named(3, "result"), Some(Some("pass".to_owned())));
    // The merge of a pull request of this clone names no key.
    assert_eq!(named(4, "key"), None, "{:?}", arguments(4));
    assert_eq!(named(5, "key"), Some(None));
}

#[test]
fn the_arguments_that_widen_a_call_are_refused_with_code_2() {
    let dir = repository();
    let answers = serve(
        &work(&dir),
        AGENT,
        &[
            call(
                1,
                "pr_open",
                json!({ "branch": "feature", "offline": true }),
            ),
            call(2, "pr_merge", json!({ "pull": "1", "level": 0 })),
            call(3, "pr_close", json!({ "pull": "1", "take_over": true })),
            call(
                4,
                "check_record",
                json!({ "commit": "feature", "result": "maybe" }),
            ),
            call(5, "check_record", json!({ "result": "pass" })),
            call(
                6,
                "push",
                json!({ "remote": "origin", "references": ["feature"], "delete": ["x"] }),
            ),
            call(7, "push", json!({ "remote": "origin" })),
            call(8, "fetch", json!({})),
            call(
                9,
                "pr_open",
                json!({ "branch": "feature", "key": "other.pub" }),
            ),
        ],
    );
    for answer in &answers {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(2), "{envelope}");
        assert!(
            envelope["message"]
                .as_str()
                .unwrap()
                .starts_with("stemma: invalid arguments: "),
            "{envelope}"
        );
    }
    // Nothing was opened.
    assert!(pulls(&work(&dir)).is_empty());
}
