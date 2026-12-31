//! The tools that speak to a hub (STEMMA-483): `push`, `fetch`, the tools of pull requests, and
//! `check_record`, against a local fixture: a bare repository served over HTTP on a loopback
//! socket, which accepts uploads, ref updates, statements, and anchors with the accepting side of
//! the core and signs its receipts with a key that `ssh-keygen` makes. The fixture can answer
//! every request with 429 (ADR-038, decision 8) and can ask for a sign-in, whose token must appear
//! in no answer of the server (ADR-036, decision 6). It names no hub; the end-to-end tests against
//! a real hub live in stemma-hub (ADR-022). Without `ssh-keygen` the tests are skipped, unless
//! STEMMA_REQUIRE_SSH_KEYGEN is set.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};
use stemma_api::network::{remote_add, RemoteAddRequest};
use stemma_api::push::{push, PushRequest};
use stemma_api::register::{init, InitRequest};
use stemma_api::switch::{self, SwitchRequest};
use stemma_core::calls::FsCallLog;
use stemma_core::limit::Limited;
use stemma_core::protocol::anchor::Anchor;
use stemma_core::protocol::held::Range;
use stemma_core::protocol::record::{read_record, Chain, HubAddress, HubKeys, RefUpdate};
use stemma_core::protocol::sign_in::{Challenge, Nonce, Token, TokenAnswer};
use stemma_core::protocol::statement::Statement;
use stemma_core::protocol::{ErrorMessage, FetchRequest, FormerKeys, RepositoryId};
use stemma_core::refs::BranchName;
use stemma_core::remote::{RemoteAddress, RemoteName};
use stemma_core::repository::{
    held_in, record_in, AcceptContext, AnchorDestination, Changes, InitOptions, ReadAccess,
    RecordDestination, RemoteSetup, Repository, StatementDestination, SwitchTarget,
};
use stemma_core::serve::ListFacts;
use stemma_core::signature::{PublicKey, SshKeygen};
use stemma_core::{Actor, AllowAll};

/// The actor of the server and of the clone: the owner of the register.
const ACTOR: &str = "human daniel";

/// The token that the fixture issues for a sign-in: it must appear in no answer, no message, and
/// no file of the clone.
const TOKEN: &str = "s3cr3t-t0ken-of-the-hub-0123456789";

const MESSAGE: &str = "application/vnd.stemma.message";
const ERROR: &str = "application/vnd.stemma.error";

/// The seconds of `Retry-After` of a 429 of the fixture.
const RETRY_AFTER: u64 = 9;

/// A directory that is removed when the value is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stemma-mcp-hub-{}-{}",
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

/// What the fixture answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The answers of the accepting side.
    Serve,
    /// 429 with `Retry-After` to every request but those of a sign-in: the hub limits the
    /// requests (ADR-023).
    Limited,
}

/// A file of the hub in memory: its record, its statements, or its anchors.
#[derive(Default)]
struct Memory(Vec<u8>);

impl RecordDestination for Memory {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, entry: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(entry);
        Ok(())
    }
}

impl StatementDestination for Memory {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, held: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(held);
        Ok(())
    }
}

impl AnchorDestination for Memory {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, held: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(held);
        Ok(())
    }
}

struct State {
    mode: Mode,
    record: Memory,
    statements: Memory,
    anchors: Memory,
    time: i64,
    /// The tokens that the fixture issued.
    tokens: usize,
}

/// The repository of the hub: the same for the fixture and every request.
fn repository_id() -> RepositoryId {
    "22".repeat(16).parse().unwrap()
}

/// A bare repository without a reference, served at `http://127.0.0.1:<port>/ns/project`.
struct Hub {
    _dir: Scratch,
    path: PathBuf,
    address: String,
    state: Arc<Mutex<State>>,
}

impl Hub {
    /// A hub whose receipts the key `hub` in `keys` signs. `None` without `ssh-keygen`.
    fn start(keys: &Path) -> Option<Self> {
        let key = generate_key(keys, "hub")?;
        let dir = Scratch::new();
        let path = dir.path().join("hub");
        let operator = Actor::human("operator").unwrap();
        Repository::init_bare(&path, &operator, &AllowAll).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        let address = format!("{hub}/ns/project");
        let state = Arc::new(Mutex::new(State {
            mode: Mode::Serve,
            record: Memory::default(),
            statements: Memory::default(),
            anchors: Memory::default(),
            time: 1_800_000_000,
            tokens: 0,
        }));
        let served = path.clone();
        let shared = Arc::clone(&state);
        let public = fs::read_to_string(format!("{key}.pub")).unwrap();
        let public = PublicKey::from_openssh(public.trim()).unwrap();
        thread::spawn(move || {
            let hub = HubAddress::try_new(hub).unwrap();
            let signer = SshKeygen::new(&key);
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let mut state = shared.lock().unwrap();
                let side = Side {
                    served: &served,
                    hub: &hub,
                    public: &public,
                    signer: &signer,
                };
                let _ = answer(stream, &side, &mut state);
            }
        });
        Some(Self {
            _dir: dir,
            path,
            address,
            state,
        })
    }

    fn set(&self, mode: Mode) {
        self.state.lock().unwrap().mode = mode;
    }

    /// The commit of the branch `name` on the hub.
    fn branch(&self, name: &str) -> Option<String> {
        let repository = Repository::open_bare(&self.path).unwrap();
        repository
            .refs()
            .branch(&BranchName::try_new(name).unwrap())
            .unwrap()
            .map(|commit| commit.to_string())
    }

    /// The number of statements that the hub holds.
    fn statements(&self) -> usize {
        let mut state = self.state.lock().unwrap();
        held_in(&mut state.statements, &Range::all(), ReadAccess::Granted)
            .unwrap()
            .len()
    }

    fn tokens(&self) -> usize {
        self.state.lock().unwrap().tokens
    }
}

/// What a request is answered from.
struct Side<'a> {
    served: &'a Path,
    hub: &'a HubAddress,
    public: &'a PublicKey,
    signer: &'a SshKeygen,
}

/// The status, the extra headers, the media type, and the body of an answer.
type Reply = (&'static str, String, &'static str, Vec<u8>);

/// Reads one request and answers it, then closes the connection.
fn answer(stream: TcpStream, side: &Side<'_>, state: &mut State) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (
        parts.next().unwrap_or("").to_owned(),
        parts.next().unwrap_or("").to_owned(),
    );
    let mut length = 0usize;
    let mut chunked = false;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header == "\r\n" || header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("transfer-encoding") && value.trim() == "chunked" {
                chunked = true;
            }
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size)?;
            let size = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk)?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else {
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    }
    let (status, extra, kind, bytes) = if path.ends_with("/challenge") {
        // A sign-in (ADR-024): the fixture does not check the signed challenge.
        let nonce = Nonce::try_new([7; 16]).unwrap();
        (
            "200 OK",
            String::new(),
            MESSAGE,
            Challenge::new(side.hub.clone(), nonce).encode(),
        )
    } else if path.ends_with("/token") {
        state.tokens += 1;
        let token = Token::try_new(TOKEN).unwrap();
        let answer = TokenAnswer::new(token, NonZeroU64::new(600).unwrap());
        ("200 OK", String::new(), MESSAGE, answer.encode())
    } else if state.mode == Mode::Limited {
        (
            "429 Too Many Requests",
            format!("Retry-After: {RETRY_AFTER}\r\n"),
            "",
            Vec::new(),
        )
    } else {
        serve(side, state, &method, &path, &body)
    };
    let mut stream = stream;
    let mut head = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\n",
        bytes.len()
    );
    if !kind.is_empty() {
        head.push_str(&format!("Content-Type: {kind}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()
}

fn error_reply(status: &'static str, message: ErrorMessage) -> Reply {
    (status, String::new(), ERROR, message.encode())
}

/// A failure of the fixture itself: the hub answers 500, and the reason goes to the output of
/// the test, so that a broken fixture does not look like a connection that broke off.
fn failure(what: &str, error: &dyn std::fmt::Display) -> Reply {
    eprintln!("the fixture could not {what}: {error}");
    ("500 Internal Server Error", String::new(), "", Vec::new())
}

/// The answer of the accepting side to `GET refs`, `POST fetch`, `POST objects`, `POST refs`,
/// `POST statements`, `POST anchors`, and the reads of a range.
fn serve(side: &Side<'_>, state: &mut State, method: &str, path: &str, body: &[u8]) -> Reply {
    let repository = Repository::open_bare(side.served).unwrap();
    state.time += 1;
    let time = state.time;
    let message = |bytes: Vec<u8>| ("200 OK", String::new(), MESSAGE, bytes);
    if method == "POST" && path.ends_with("/range") {
        let Ok(range) = Range::parse(body) else {
            return failure("read a range", &"the range cannot be read");
        };
        let read = if path.ends_with("/statements/range") {
            held_in(&mut state.statements, &range, ReadAccess::Granted)
                .map(|held| held.iter().flat_map(|one| one.encode()).collect())
        } else {
            record_in(&mut state.record, &range, ReadAccess::Granted)
                .map(|entries| entries.iter().flat_map(|one| one.encode()).collect())
        };
        return match read {
            Ok(bytes) => message(bytes),
            Err(error) => failure("read a range", &error),
        };
    }
    match (method, path.rsplit('/').next().unwrap_or("")) {
        ("GET", "refs") => {
            let mut chain = Chain::new(repository_id());
            for entry in read_record(&state.record.0).unwrap() {
                chain.accept(&entry).unwrap();
            }
            let keys = HubKeys::try_new(side.public.clone(), FormerKeys::none()).unwrap();
            let facts = ListFacts::of_chain(&chain, &keys);
            match repository.answer_refs(&facts) {
                Ok(list) => message(list.encode()),
                Err(error) => failure("list the references", &error),
            }
        }
        ("POST", "fetch") => {
            let request = FetchRequest::parse(body).unwrap();
            let mut stream = Vec::new();
            match repository.answer_fetch(&request, &mut stream) {
                Ok(_) => message(stream),
                Err(error) => match error.answer() {
                    Some(answer) => error_reply("400 Bad Request", answer),
                    None => failure("answer the fetch", &error),
                },
            }
        }
        ("POST", "objects") => match repository.receive_objects(body, Default::default()) {
            Ok(_) => ("204 No Content", String::new(), "", Vec::new()),
            Err(error) => match error.answer() {
                Some(answer) => error_reply("400 Bad Request", answer),
                None => failure("receive the upload", &error),
            },
        },
        ("POST", "refs") => {
            let Ok(update) = RefUpdate::parse(body) else {
                return failure("read the ref update", &"it cannot be read");
            };
            let State {
                record, statements, ..
            } = state;
            let context = AcceptContext::new(side.hub, repository_id(), record, time, side.signer)
                .with_statements(statements);
            match repository.accept_ref_update(&update, context) {
                Ok(receipt) => message(receipt.encode()),
                Err(error) => match error.answer() {
                    Some(ErrorMessage::Stale(stale)) => {
                        error_reply("409 Conflict", ErrorMessage::Stale(stale))
                    }
                    Some(ErrorMessage::Refused(refused)) if refused.wants_upload() => {
                        error_reply("422 Unprocessable Entity", ErrorMessage::Refused(refused))
                    }
                    Some(answer) => error_reply("403 Forbidden", answer),
                    None => failure("accept the ref update", &error),
                },
            }
        }
        ("POST", "anchors") => {
            let Ok(anchor) = Anchor::parse(body) else {
                return failure("read the anchor", &"it cannot be read");
            };
            let State {
                record, anchors, ..
            } = state;
            let context = AcceptContext::new(side.hub, repository_id(), record, time, side.signer);
            match repository.accept_anchor(&anchor, context, anchors) {
                Ok(held) => message(held.encode()),
                Err(error) => match error.answer() {
                    Some(answer) => error_reply("403 Forbidden", answer),
                    None => failure("accept the anchor", &error),
                },
            }
        }
        ("POST", "statements") => {
            let Ok(statement) = Statement::parse(body) else {
                return failure("read the statement", &"it cannot be read");
            };
            let State {
                record, statements, ..
            } = state;
            let context = AcceptContext::new(side.hub, repository_id(), record, time, side.signer);
            match repository.accept_statement(&statement, context, statements) {
                Ok(held) => message(held.encode()),
                Err(error) => match error.answer() {
                    Some(answer) => error_reply("403 Forbidden", answer),
                    None => failure("accept the statement", &error),
                },
            }
        }
        _ => ("404 Not Found", String::new(), "", Vec::new()),
    }
}

/// Makes an Ed25519 key pair in `dir` with `ssh-keygen` and returns the path of the private key.
/// `None` if `ssh-keygen` is not on the path (the test is skipped, unless
/// STEMMA_REQUIRE_SSH_KEYGEN is set).
fn generate_key(dir: &Path, name: &str) -> Option<String> {
    let file = dir.join(name);
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&file)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !made {
        assert!(
            std::env::var_os("STEMMA_REQUIRE_SSH_KEYGEN").is_none(),
            "STEMMA_REQUIRE_SSH_KEYGEN is set, but `ssh-keygen` does not work"
        );
        eprintln!("SKIPPED: `ssh-keygen` is not on the path");
        return None;
    }
    Some(file.to_str().unwrap().to_owned())
}

fn actor() -> Actor {
    ACTOR.parse().unwrap()
}

fn origin() -> RemoteName {
    RemoteName::try_new("origin").unwrap()
}

/// Runs the server in `dir` as `human daniel`, with `key` if there is one, writes `messages` to
/// its input, and returns its output once it has ended at the end of the input.
fn serve_in(dir: &Path, key: Option<&str>, messages: &[Value]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stemma-mcp"));
    if let Some(key) = key {
        command.args(["--key", key]);
    }
    let mut child = command
        .current_dir(dir)
        .env("STEMMA_ACTOR", ACTOR)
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
    output
}

/// The world of a test: the hub, and a clone in the enforcing mode whose owner `human daniel`
/// signs with the key `daniel`, with the remote `origin` and `main` pushed to the hub.
struct World {
    hub: Hub,
    _place: Scratch,
    _keys: Scratch,
    copy: PathBuf,
    key: String,
}

impl World {
    /// `None` without `ssh-keygen`.
    fn new() -> Option<Self> {
        let keys = Scratch::new();
        let hub = Hub::start(keys.path())?;
        let key = generate_key(keys.path(), "daniel")?;
        let place = Scratch::new();
        let copy = place.path().join("copy");
        fs::create_dir(&copy).unwrap();
        init(&InitRequest {
            repository: copy.clone(),
            actor: actor(),
            initial_branch: BranchName::try_new("main").unwrap(),
            owner_key: Some(PathBuf::from(format!("{key}.pub"))),
        })
        .unwrap();
        let repository = Repository::open(&copy).unwrap();
        fs::write(copy.join("file.txt"), "hello\n").unwrap();
        // The hub refuses the first push of an enforcing repository without a policy.
        fs::write(
            copy.join(".stemma-policy"),
            "stemma-policy 1\nlevel 0 docs/\n",
        )
        .unwrap();
        repository
            .track(
                &[
                    ".stemma-actors/register".to_owned(),
                    ".stemma-policy".to_owned(),
                    "file.txt".to_owned(),
                ],
                &actor(),
                &AllowAll,
            )
            .unwrap();
        let _first = repository.commit("first", &actor(), &AllowAll).unwrap();
        remote_add(&RemoteAddRequest {
            repository: copy.clone(),
            actor: actor(),
            name: origin(),
            setup: RemoteSetup::new(RemoteAddress::try_new(&hub.address).unwrap()),
            key: None,
        })
        .unwrap();
        let world = Self {
            hub,
            _place: place,
            _keys: keys,
            copy,
            key,
        };
        world.push("main");
        Some(world)
    }

    /// Pushes the branch `name` to the hub, without the server.
    fn push(&self, name: &str) {
        push(&PushRequest {
            repository: self.copy.clone(),
            actor: actor(),
            key: PathBuf::from(&self.key),
            remote: origin(),
            references: vec![name.to_owned()],
            delete: Vec::new(),
        })
        .unwrap();
    }

    /// The branch `feat` with one commit of its own, checked out.
    fn feature(&self) {
        switch::switch(&SwitchRequest {
            repository: self.copy.clone(),
            actor: actor(),
            target: SwitchTarget::Create {
                name: BranchName::try_new("feat").unwrap(),
                start: None,
            },
            changes: Changes::Carry,
            take_over: false,
        })
        .unwrap();
        fs::write(self.copy.join("file.txt"), "feature\n").unwrap();
        let _feature = Repository::open(&self.copy)
            .unwrap()
            .commit("feature", &actor(), &AllowAll)
            .unwrap();
    }

    /// Runs the server in the clone with the key of daniel, writes `messages` to its input, and
    /// returns its output once it has ended at the end of the input.
    fn serve(&self, messages: &[Value]) -> Output {
        serve_in(&self.copy, Some(&self.key), messages)
    }

    /// The commit of the branch `name` in the clone.
    fn branch(&self, name: &str) -> String {
        Repository::open(&self.copy)
            .unwrap()
            .refs()
            .branch(&BranchName::try_new(name).unwrap())
            .unwrap()
            .unwrap()
            .to_string()
    }

    /// The entries of the call log of the clone.
    fn calls(&self) -> Vec<stemma_core::calls::CallEntry> {
        FsCallLog::new(self.copy.join(".stemma")).entries().unwrap()
    }
}

/// The answers of the server, one per line.
fn answers(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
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

/// Every file below `dir`, read as bytes.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    found
}

#[test]
fn push_and_fetch_answer_with_the_objects_of_json() {
    let Some(world) = World::new() else { return };
    world.feature();
    let answered = answers(&world.serve(&[
        list_tools(),
        call(
            1,
            "push",
            json!({ "remote": "origin", "references": ["feat"] }),
        ),
        call(2, "fetch", json!({ "remote": "origin" })),
        // `push --delete` is left out (ADR-035, decision 2).
        call(
            3,
            "push",
            json!({ "remote": "origin", "references": ["feat"], "delete": ["feat"] }),
        ),
        call(4, "push", json!({ "remote": "origin", "references": [] })),
    ]));
    let required = required(&answered);
    let answered = &answered[1..];
    let pushed = envelope(&answered[0]);
    assert_eq!(pushed["code"], json!(0), "{pushed}");
    fits(&required, "push", &pushed);
    let result = &pushed["result"];
    assert_eq!(result["remote"], json!("origin"));
    assert_eq!(result["pushed"], json!(true));
    assert_eq!(result["references"][0]["new"], json!(world.branch("feat")));
    assert_eq!(world.hub.branch("feat"), Some(world.branch("feat")));
    let fetched = envelope(&answered[1]);
    assert_eq!(fetched["code"], json!(0), "{fetched}");
    fits(&required, "fetch", &fetched);
    assert_eq!(fetched["result"]["remote"], json!("origin"));
    // The push moved the remote reference already, so the fetch brings nothing new.
    assert_eq!(fetched["result"]["references"], json!([]), "{fetched}");
    for refused in &answered[2..] {
        let refused = envelope(refused);
        assert_eq!(refused["code"], json!(2), "{refused}");
    }
    let operations: Vec<String> = world
        .calls()
        .iter()
        .map(|entry| entry.operation().to_string())
        .collect();
    assert_eq!(operations, ["push", "fetch", "push", "push"]);
}

#[test]
fn a_pull_request_of_a_hub_goes_through_the_tools() {
    let Some(world) = World::new() else { return };
    world.feature();
    // The hub holds a statement for a branch that it has.
    world.push("feat");
    let answered = answers(&world.serve(&[
        call(
            1,
            "pr_open",
            json!({ "branch": "feat", "remote": "origin" }),
        ),
        call(
            2,
            "check_record",
            json!({ "commit": "feat", "result": "pass", "base": "main", "remote": "origin" }),
        ),
        call(3, "pr_list", json!({})),
    ]));
    let opened = envelope(&answered[0]);
    assert_eq!(opened["code"], json!(0), "{opened}");
    let result = &opened["result"];
    let pull = result["pull"].as_u64().unwrap();
    assert_eq!(result["branch"], json!("feat"));
    assert_eq!(result["entry"], json!(pull));
    assert_eq!(result["submission"]["remote"], json!("origin"));
    assert_eq!(result["submission"]["sent"], json!(true));
    assert_eq!(result["submission"]["complete"], json!(true));
    let listed = &envelope(&answered[2])["result"][0];
    assert_eq!(result["statement"], listed["id"]);
    assert_eq!(listed["repository"], json!(repository_id().to_string()));
    let recorded = envelope(&answered[1]);
    assert_eq!(recorded["code"], json!(0), "{recorded}");
    assert_eq!(recorded["result"]["commit"], json!(world.branch("feat")));
    assert_eq!(recorded["result"]["base"], json!(world.branch("main")));
    assert_eq!(recorded["result"]["submission"]["complete"], json!(true));
    // The opening and the check went to the hub.
    assert_eq!(world.hub.statements(), 2);
    // `pr_submit` sends them again; the hub holds them already.
    let pull = pull.to_string();
    let answered = answers(&world.serve(&[
        call(4, "pr_submit", json!({ "pull": pull })),
        // The hub path of `pr_merge` gets the key of the server.
        call(5, "pr_merge", json!({ "pull": pull })),
        call(6, "pr_merge", json!({ "pull": pull, "level": 0 })),
    ]));
    let submitted = envelope(&answered[0]);
    assert_eq!(submitted["code"], json!(0), "{submitted}");
    assert_eq!(submitted["result"]["complete"], json!(true));
    assert_eq!(submitted["result"]["remote"], json!("origin"));
    // The gate judges the change and may refuse it; the call log shows that the key of the
    // server went along, as a pull request of a hub needs it.
    let _merged = envelope(&answered[1]);
    let merge = world
        .calls()
        .into_iter()
        .find(|entry| entry.operation().to_string() == "pr-merge")
        .unwrap();
    assert!(
        merge
            .arguments()
            .iter()
            .any(|argument| argument.name() == "key" && argument.recorded().is_none()),
        "{:?}",
        merge.arguments()
    );
    let level = envelope(&answered[2]);
    assert_eq!(level["code"], json!(2), "{level}");
}

#[test]
fn a_429_after_the_entry_names_pr_submit_as_the_tool_to_call() {
    let Some(world) = World::new() else { return };
    world.feature();
    world.push("feat");
    world.hub.set(Mode::Limited);
    let answered = answers(&world.serve(&[
        call(
            1,
            "pr_open",
            json!({ "branch": "feat", "remote": "origin" }),
        ),
        call(2, "fetch", json!({ "remote": "origin" })),
        call(
            3,
            "check_record",
            json!({ "commit": "feat", "result": "pass", "remote": "origin" }),
        ),
    ]));
    let opened = envelope(&answered[0]);
    assert_eq!(opened["code"], json!(6), "{opened}");
    assert_eq!(
        opened["limit"],
        json!({ "scope": "hub", "retry_after": RETRY_AFTER, "retry_tool": "pr_submit" })
    );
    // The entry is written: the result stands, with the submission that did not finish.
    // The message names the pull request by the hash of its opening, which every clone knows.
    let opening = opened["result"]["statement"].as_str().unwrap().to_owned();
    assert_eq!(opened["result"]["submission"]["complete"], json!(false));
    let message = opened["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("`pr_submit` with `pull` \"{opening}\""))
            && message.contains("do not call `pr_open`"),
        "{message}"
    );
    // A tool whose call made no statement retries itself: no `retry_tool`.
    let fetched = envelope(&answered[1]);
    assert_eq!(fetched["code"], json!(6), "{fetched}");
    assert_eq!(
        fetched["limit"],
        json!({ "scope": "hub", "retry_after": RETRY_AFTER })
    );
    // A check belongs to no pull request: the message names one whose head is the commit.
    let recorded = envelope(&answered[2]);
    assert_eq!(recorded["code"], json!(6), "{recorded}");
    assert_eq!(recorded["limit"]["retry_tool"], json!("pr_submit"));
    assert_eq!(recorded["result"]["submission"]["sent"], json!(false));
    let message = recorded["message"].as_str().unwrap();
    assert!(
        message.contains("do not call `check_record`")
            && message.contains("for a pull request whose head is this commit"),
        "{message}"
    );
    let calls = world.calls();
    assert_eq!(calls.len(), 3);
    for entry in &calls {
        assert_eq!(entry.code(), 6);
        assert_eq!(entry.limited(), Some(Limited::Hub));
    }
    // Once the hub takes requests again, `pr_submit` sends the opening.
    world.hub.set(Mode::Serve);
    let answered = answers(&world.serve(&[call(4, "pr_submit", json!({ "pull": opening }))]));
    let submitted = envelope(&answered[0]);
    assert_eq!(submitted["code"], json!(0), "{submitted}");
    // The opening and the check of its head.
    assert_eq!(world.hub.statements(), 2);
}

#[test]
fn the_token_of_a_sign_in_appears_in_no_answer_and_no_file() {
    let Some(world) = World::new() else { return };
    world.feature();
    let config = world.copy.join(".stemma/remotes/origin");
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains("sign-in no\n"), "{text}");
    fs::write(&config, text.replace("sign-in no\n", "sign-in yes\n")).unwrap();
    let first = world.serve(&[
        call(1, "fetch", json!({ "remote": "origin" })),
        call(
            2,
            "push",
            json!({ "remote": "origin", "references": ["feat"] }),
        ),
        call(
            3,
            "pr_open",
            json!({ "branch": "feat", "remote": "origin" }),
        ),
    ]);
    let answered = answers(&first);
    let pull = envelope(&answered[2])["result"]["pull"].to_string();
    let second = world.serve(&[
        call(4, "pr_show", json!({ "pull": pull, "remote": "origin" })),
        call(5, "pr_submit", json!({ "pull": pull })),
    ]);
    for answer in answered.iter().chain(&answers(&second)) {
        let envelope = envelope(answer);
        assert_eq!(envelope["code"], json!(0), "{envelope}");
    }
    // Every request that reached the hub signed in for itself, and the token went nowhere.
    assert!(world.hub.tokens() >= 5, "{}", world.hub.tokens());
    for output in [&first, &second] {
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(!out.contains(TOKEN) && !err.contains(TOKEN), "{out}\n{err}");
    }
    for (path, bytes) in files(&world.copy.join(".stemma")) {
        let needle = TOKEN.as_bytes();
        assert!(
            !bytes.windows(needle.len()).any(|window| window == needle),
            "{}",
            path.display()
        );
    }
}

#[test]
fn a_refusal_for_a_missing_key_names_the_start_of_the_server() {
    let Some(world) = World::new() else { return };
    // An open clone, whose server starts without a key, with a remote that asks for a sign-in.
    let place = Scratch::new();
    let open = place.path().to_owned();
    let _repository =
        Repository::init(&open, &InitOptions::default(), &actor(), &AllowAll).unwrap();
    remote_add(&RemoteAddRequest {
        repository: open.clone(),
        actor: actor(),
        name: origin(),
        setup: RemoteSetup::new(RemoteAddress::try_new(&world.hub.address).unwrap()),
        key: None,
    })
    .unwrap();
    let config = open.join(".stemma/remotes/origin");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text.replace("sign-in no\n", "sign-in yes\n")).unwrap();
    let answered = answers(&serve_in(
        &open,
        None,
        &[
            call(1, "fetch", json!({ "remote": "origin" })),
            // A remote that does not exist fails for another reason, which no key mends.
            call(2, "fetch", json!({ "remote": "nowhere" })),
        ],
    ));
    let message = |answer: &Value| envelope(answer)["message"].as_str().unwrap().to_owned();
    let refused = message(&answered[0]);
    assert_eq!(envelope(&answered[0])["code"], json!(1), "{refused}");
    assert!(refused.contains("`--key KEY_FILE`"), "{refused}");
    assert!(refused.contains("started without `--key`"), "{refused}");
    let other = message(&answered[1]);
    assert_ne!(envelope(&answered[1])["code"], json!(0), "{other}");
    assert!(!other.contains("started without `--key`"), "{other}");
}
