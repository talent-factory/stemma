//! Process tests of the commands of the anchors (STEMMA-313): `op anchor`, `op verify --hub`,
//! and `remote verify`, against a local fixture: a bare repository served over HTTP on a
//! loopback socket, which accepts uploads, ref updates, and anchors with the accepting side of
//! the core, reads its record and the anchors of a log, and signs with a key that `ssh-keygen`
//! makes. The fixture is the one of the tests of `push`, with the two reading requests and two
//! modes that cut or rewrite the record it serves. The end-to-end tests against a real hub live
//! in stemma-hub (ADR-022). Without `ssh-keygen` the tests are skipped, unless
//! STEMMA_REQUIRE_SSH_KEYGEN is set.

mod common;

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use common::{ok, run, track_ok, write, Dir, ACTOR};

use stemma_core::protocol::anchor::{Anchor, AnchorsRequest, HeldAnchor};
use stemma_core::protocol::held::Range;
use stemma_core::protocol::record::{
    read_record, Acceptance, Chain, HubAddress, HubKeys, RecordEntry, RefUpdate,
};
use stemma_core::protocol::{ErrorMessage, FetchRequest, FormerKeys, RepositoryId};
use stemma_core::receive::Bounds;
use stemma_core::repository::{
    anchors_in, record_in, AcceptContext, AnchorDestination, ReadAccess, RecordDestination,
    Repository, StatementDestination,
};
use stemma_core::serve::ListFacts;
use stemma_core::signature::{PublicKey, SshKeygen};
use stemma_core::{Actor, AllowAll};

const MESSAGE: &str = "application/vnd.stemma.message";
const ERROR: &str = "application/vnd.stemma.error";

/// What the fixture answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The answers of the accepting side.
    Serve,
    /// The record without its last entry, behind a list of references that still names it.
    CutRecord,
    /// The record with its last entry written again, with another time and the key of the hub.
    RewriteLast,
    /// 404 with the error `renamed`, which names `ns/project-2`, for every request (ADR-027).
    Renamed,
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
}

/// The repository of the hub: the same for the fixture and every request.
fn repository_id() -> RepositoryId {
    "22".repeat(16).parse().unwrap()
}

/// A bare repository without a reference, served at `http://127.0.0.1:<port>/ns/project`.
struct Hub {
    _dir: Dir,
    address: String,
    state: Arc<Mutex<State>>,
}

impl Hub {
    /// A hub whose receipts the key `hub` in `keys` signs. `None` without `ssh-keygen`.
    fn start(keys: &Dir) -> Option<Self> {
        let key = generate_key(keys.path(), "hub")?;
        let dir = Dir::new();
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
        }));
        let served = path.clone();
        let shared = Arc::clone(&state);
        let public = std::fs::read_to_string(format!("{key}.pub")).unwrap();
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
            address,
            state,
        })
    }

    fn set(&self, mode: Mode) {
        self.state.lock().unwrap().mode = mode;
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
    let (status, extra, kind, bytes) = if state.mode == Mode::Renamed {
        (
            "404 Not Found",
            String::new(),
            ERROR,
            b"stemma-protocol 1\nerror renamed\nname ns/project-2\n".to_vec(),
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

fn failure() -> Reply {
    ("500 Internal Server Error", String::new(), "", Vec::new())
}

/// The answer of the accepting side to `GET refs`, `POST fetch`, `POST objects`, `POST refs`,
/// and `POST anchors`.
fn serve(side: &Side<'_>, state: &mut State, method: &str, path: &str, body: &[u8]) -> Reply {
    let repository = Repository::open_bare(side.served).unwrap();
    state.time += 1;
    let time = state.time;
    let message = |bytes: Vec<u8>| ("200 OK", String::new(), MESSAGE, bytes);
    // The two reading requests of the anchors (STEMMA-313).
    if method == "POST" && path.ends_with("/record/range") {
        return message(record_range(side, state, body));
    }
    if method == "POST" && path.ends_with("/anchors/log") {
        let request = AnchorsRequest::parse(body).unwrap();
        let held = anchors_in(
            &mut state.anchors,
            request.log(),
            repository_id(),
            ReadAccess::Granted,
        )
        .unwrap()
        .unwrap_or_default();
        return message(held.iter().flat_map(HeldAnchor::encode).collect());
    }
    match (method, path.rsplit('/').next().unwrap_or("")) {
        ("GET", "refs") => {
            let mut chain = Chain::new(repository_id());
            for entry in read_record(&state.record.0).unwrap() {
                chain.accept(&entry).unwrap();
            }
            let keys = HubKeys::try_new(side.public.clone(), FormerKeys::none()).unwrap();
            let facts = ListFacts::of_chain(&chain, &keys);
            let listed = repository.answer_refs(&facts);
            match listed {
                Ok(list) => message(list.encode()),
                Err(_) => failure(),
            }
        }
        ("POST", "fetch") => {
            let request = FetchRequest::parse(body).unwrap();
            let mut stream = Vec::new();
            match repository.answer_fetch(&request, &mut stream) {
                Ok(_) => message(stream),
                Err(error) => match error.answer() {
                    Some(answer) => error_reply("400 Bad Request", answer),
                    None => failure(),
                },
            }
        }
        ("POST", "objects") => match repository.receive_objects(body, Bounds::default()) {
            Ok(_) => ("204 No Content", String::new(), "", Vec::new()),
            Err(_) => failure(),
        },
        ("POST", "refs") => {
            let Ok(update) = RefUpdate::parse(body) else {
                return failure();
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
                    None => failure(),
                },
            }
        }
        ("POST", "anchors") => {
            let Ok(anchor) = Anchor::parse(body) else {
                return failure();
            };
            let State {
                record, anchors, ..
            } = state;
            let context = AcceptContext::new(side.hub, repository_id(), record, time, side.signer);
            match repository.accept_anchor(&anchor, context, anchors) {
                Ok(held) => message(held.encode()),
                Err(error) => match error.answer() {
                    Some(answer) => error_reply("403 Forbidden", answer),
                    None => failure(),
                },
            }
        }
        _ => ("404 Not Found", String::new(), "", Vec::new()),
    }
}

/// The answer to `POST record/range`: the entries of the range, cut or rewritten by the mode.
fn record_range(side: &Side<'_>, state: &mut State, body: &[u8]) -> Vec<u8> {
    let range = Range::parse(body).unwrap();
    let mut entries = record_in(&mut state.record, &range, ReadAccess::Granted).unwrap();
    match state.mode {
        Mode::Serve => {}
        Mode::Renamed => unreachable!("`answer` refuses every request of a renamed repository"),
        Mode::CutRecord => {
            entries.pop();
        }
        Mode::RewriteLast => {
            // The whole record up to the last entry, so that the chain can write it again.
            let all = read_record(&state.record.0).unwrap();
            let (last, before) = all.split_last().unwrap();
            let mut chain = Chain::new(repository_id());
            for entry in before {
                chain.accept(entry).unwrap();
            }
            let acceptance = Acceptance {
                time: last.time() + 60,
                register: last.register(),
                policies: last.policies().to_vec(),
                fast_forward: BTreeSet::new(),
                actor: last.actor().clone(),
            };
            let rewritten = chain
                .append(last.update(), acceptance, side.signer, &mut Vec::new())
                .unwrap();
            entries.pop();
            entries.push(rewritten);
        }
    }
    entries.iter().flat_map(RecordEntry::encode).collect()
}

/// Makes an Ed25519 key pair in `dir` with `ssh-keygen` and returns the path of the private key.
/// `None` if `ssh-keygen` is not on the path (the test is skipped, unless
/// STEMMA_REQUIRE_SSH_KEYGEN is set).
fn generate_key(dir: &Path, name: &str) -> Option<String> {
    let file = dir.join(name);
    let made = std::process::Command::new("ssh-keygen")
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

/// The world of a test: the hub, a clone in the enforcing mode whose owner `human daniel` signs
/// with the key `daniel`, and the directories they live in.
struct World {
    hub: Hub,
    _place: Dir,
    _keys: Dir,
    copy: PathBuf,
    key: String,
}

impl World {
    /// A hub and a clone of it with the remote `origin`, whose first push made `main` on the
    /// hub. `None` without `ssh-keygen`.
    fn new() -> Option<Self> {
        let keys = Dir::new();
        let hub = Hub::start(&keys)?;
        let key = generate_key(keys.path(), "daniel")?;
        let place = Dir::new();
        let copy = place.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        ok(&copy, &["init", "--actor", ACTOR]);
        ok(
            &copy,
            &[
                "enforce",
                "--actor",
                ACTOR,
                "--owner-key",
                &format!("{key}.pub"),
            ],
        );
        track_ok(&copy, ".stemma-actors/register");
        write(&copy, "file.txt", "hello\n");
        track_ok(&copy, "file.txt");
        // Level 0 for the documentation, so that a pull request of it needs no approval.
        write(&copy, ".stemma-policy", "stemma-policy 1\nlevel 0 docs/\n");
        track_ok(&copy, ".stemma-policy");
        ok(&copy, &["commit", "--actor", ACTOR, "-m", "first"]);
        ok(
            &copy,
            &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
        );
        let world = Self {
            hub,
            _place: place,
            _keys: keys,
            copy,
            key,
        };
        let first = world.push(&world.copy, &["main"]);
        assert_eq!(first.code, 0, "{}", first.stderr);
        Some(world)
    }

    /// `push origin` with the key of daniel and `args` in `dir`.
    fn push(&self, dir: &Path, args: &[&str]) -> common::Run {
        let mut all = vec!["push", "--actor", ACTOR, "--key", &self.key, "origin"];
        all.extend_from_slice(args);
        run(dir, &all)
    }

    /// A commit on the current branch of `dir`.
    fn commit(&self, dir: &Path, text: &str) {
        write(dir, "file.txt", text);
        ok(dir, &["commit", "--actor", ACTOR, "-m", text]);
    }
}

/// `args` in `dir` with the key of daniel after the command words `command`.
fn with_key(world: &World, command: &[&str], args: &[&str]) -> common::Run {
    let mut all = command.to_vec();
    all.extend_from_slice(&["--key", &world.key]);
    all.extend_from_slice(args);
    run(&world.copy, &all)
}

/// A new entry of the log of the clone, which no anchor covers yet.
fn new_entry(world: &World, branch: &str) {
    ok(&world.copy, &["branch", "--actor", ACTOR, branch]);
}

/// The number and the hash of the last entry of the log of `dir`.
fn tip(dir: &Path) -> (u64, String) {
    let entries = Repository::open(dir).unwrap().oplog().entries().unwrap();
    let last = entries.last().unwrap();
    (last.number(), last.hash().unwrap().to_string())
}

/// Cuts the log of `dir` after the entry `keep`, as a restored backup does.
fn cut(dir: &Path, keep: u64) {
    let repository = Repository::open(dir).unwrap();
    let entries = repository.oplog().entries().unwrap();
    let oplog = repository.metadata_dir().join("oplog");
    for entry in entries.iter().filter(|entry| entry.number() > keep) {
        std::fs::remove_file(oplog.join(format!("{:012}", entry.number()))).unwrap();
    }
    let last = entries.iter().find(|entry| entry.number() == keep).unwrap();
    std::fs::write(
        repository.metadata_dir().join("oplog-tip"),
        format!(
            "stemma-oplog-tip 2\nnumber {keep}\nhash {}\n",
            last.hash().unwrap()
        ),
    )
    .unwrap();
}

// `op anchor` and `op verify --hub`.

#[test]
fn op_anchor_sends_the_anchor_without_a_push_and_op_verify_counts_it() {
    let Some(world) = World::new() else { return };
    new_entry(&world, "topic");
    let (number, hash) = tip(&world.copy);
    let anchored = with_key(&world, &["op", "anchor"], &["origin"]);
    assert_eq!(anchored.code, 0, "{}", anchored.stderr);
    assert!(
        anchored.stdout.starts_with(&format!(
            "The hub of `origin` confirmed entry {number} of the log as anchor 2 of the log "
        )) && anchored
            .stdout
            .ends_with(&format!("anchor {number}:{hash}\n")),
        "{}",
        anchored.stdout
    );
    // The same tip again: the same confirmation, as JSON.
    let json = with_key(&world, &["op", "anchor"], &["--json"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert!(
        json.stdout
            .starts_with("{\"schema\":1,\"remote\":\"origin\",\"log\":\"")
            && json.stdout.contains(&format!(
                "\"entry\":{number},\"hash\":\"{hash}\",\"anchor\":2,\"record\":1,\"time\":\""
            )),
        "{}",
        json.stdout
    );

    let verified = run(&world.copy, &["op", "verify", "--hub", "origin"]);
    assert_eq!(verified.code, 0, "{}", verified.stderr);
    assert!(
        verified.stdout.contains(&format!(
            "The hub of `origin` confirmed 2 anchors of this log, the last one of entry \
             {number}, and the log holds every entry of them with its hash.\n"
        )) && verified
            .stdout
            .ends_with(&format!("anchor {number}:{hash}\n")),
        "{}",
        verified.stdout
    );
}

#[test]
fn a_cut_log_is_found_against_the_hub_and_its_next_anchor_contradicts() {
    let Some(world) = World::new() else { return };
    let (before, _) = tip(&world.copy);
    new_entry(&world, "topic");
    let (confirmed, confirmed_hash) = tip(&world.copy);
    let anchored = with_key(&world, &["op", "anchor"], &[]);
    assert_eq!(anchored.code, 0, "{}", anchored.stderr);
    cut(&world.copy, before);

    let verified = run(&world.copy, &["op", "verify", "--hub", "origin"]);
    assert_eq!(verified.code, 5, "{}", verified.stdout);
    assert!(
        verified.stderr.contains(&format!(
            "the hub confirmed entry {confirmed} with the hash {confirmed_hash}, and the log \
             ends at entry {before}: its tail was cut"
        )),
        "{}",
        verified.stderr
    );
    // The clone finds it before it signs.
    let refused = with_key(&world, &["op", "anchor"], &[]);
    assert_eq!(refused.code, 5, "{}", refused.stdout);
    assert!(
        refused
            .stderr
            .contains("does not agree with its last confirmed anchor"),
        "{}",
        refused.stderr
    );

    // Without the kept confirmation the clone signs, and the hub names the anchor it holds.
    let repository = Repository::open(&world.copy).unwrap();
    std::fs::remove_file(repository.metadata_dir().join("anchors").join("origin")).unwrap();
    new_entry(&world, "other");
    let contradicts = with_key(&world, &["op", "anchor"], &[]);
    assert_eq!(contradicts.code, 5, "{}", contradicts.stdout);
    assert!(
        contradicts.stderr.contains(&format!(
            "the hub of `origin` holds the anchor as contradicting: it confirmed entry \
             {confirmed} of this log with the hash {confirmed_hash}"
        )) && contradicts.stderr.contains("stemma op verify --hub origin"),
        "{}",
        contradicts.stderr
    );
    // Plain `op verify` without the hub still holds: the chain of the log is whole.
    let local = run(&world.copy, &["op", "verify"]);
    assert_eq!(local.code, 0, "{}", local.stderr);
}

#[test]
fn op_verify_takes_a_key_only_with_a_hub() {
    let Some(world) = World::new() else { return };
    let usage = run(&world.copy, &["op", "verify", "--key", &world.key]);
    assert_eq!(usage.code, 2, "{}", usage.stderr);
    let unknown = run(&world.copy, &["op", "verify", "--hub", "upstream"]);
    assert_eq!(unknown.code, 1, "{}", unknown.stderr);
}

// `remote verify`.

#[test]
fn remote_verify_checks_the_record_and_finds_every_receipt() {
    let Some(world) = World::new() else { return };
    ok(&world.copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(&world.copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(&world.copy, "feature\n");
    let pushed = world.push(&world.copy, &["feat"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);

    let checked = run(&world.copy, &["remote", "verify", "origin"]);
    assert_eq!(checked.code, 0, "{}", checked.stderr);
    assert_eq!(
        checked.stdout,
        "Checked 2 record entries of `origin`, from entry 1 to 2: the chains and the \
         signatures of the hub hold.\n2 receipts of this log are in the record with their \
         hashes.\n"
    );
    let json = run(&world.copy, &["remote", "verify", "--json"]);
    assert_eq!(
        json.stdout,
        "{\"schema\":1,\"remote\":\"origin\",\"first\":1,\"last\":2,\"entries\":2,\
         \"receipts\":2,\"unchecked\":[]}\n"
    );
}

#[test]
fn remote_verify_finds_a_hub_that_cut_or_rewrote_its_record() {
    let Some(world) = World::new() else { return };
    ok(&world.copy, &["branch", "--actor", ACTOR, "feat"]);
    let pushed = world.push(&world.copy, &["feat"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);

    world.hub.set(Mode::CutRecord);
    let cut = run(&world.copy, &["remote", "verify", "origin"]);
    assert_eq!(cut.code, 5, "{}", cut.stdout);
    assert!(
        cut.stderr
            .contains("the log names the receipt of record entry 2")
            && cut
                .stderr
                .contains("which ends at entry 1, does not hold it: the record was cut")
            && cut.stderr.contains("do not trust the hub of `origin`"),
        "{}",
        cut.stderr
    );
    assert!(cut.stdout.is_empty(), "{}", cut.stdout);

    world.hub.set(Mode::RewriteLast);
    let rewritten = run(&world.copy, &["remote", "verify", "origin"]);
    assert_eq!(rewritten.code, 5, "{}", rewritten.stdout);
    assert!(
        rewritten.stderr.contains("the hub rewrote its record"),
        "{}",
        rewritten.stderr
    );

    world.hub.set(Mode::Serve);
    let whole = run(&world.copy, &["remote", "verify", "origin"]);
    assert_eq!(whole.code, 0, "{}", whole.stderr);
}

// The rename of a repository (ADR-027, STEMMA-358).
/// The old name of a renamed repository: `op anchor`, `remote verify`, and `op verify --hub`
/// name the new address, end with the code of a refusal, do not say that the repository is
/// missing, and change no configuration.
#[test]
fn a_renamed_repository_is_named_with_its_new_address_by_the_anchor_commands() {
    let Some(world) = World::new() else { return };
    new_entry(&world, "topic");
    let remotes = ok(&world.copy, &["remote", "list"]).stdout;
    let new = world.hub.address.replace("ns/project", "ns/project-2");
    world.hub.set(Mode::Renamed);
    let names_new = |run: &common::Run, nothing: &str| {
        assert_eq!(run.code, 1, "{}", run.stderr);
        assert!(
            run.stderr.contains("its new name is ns/project-2")
                && run.stderr.contains(&new)
                && run.stderr.contains(&format!(
                    "{nothing}, and the remote `origin` keeps its address"
                ))
                && run.stderr.contains("stemma remote remove origin")
                && !run.stderr.contains("does not exist"),
            "{}",
            run.stderr
        );
        assert!(run.stdout.is_empty(), "{}", run.stdout);
    };

    let anchored = with_key(&world, &["op", "anchor"], &["origin"]);
    names_new(&anchored, "nothing was anchored");
    let checked = run(&world.copy, &["remote", "verify", "origin"]);
    names_new(&checked, "nothing was checked");
    let verified = run(&world.copy, &["op", "verify", "--hub", "origin"]);
    names_new(&verified, "nothing was checked");
    assert_eq!(ok(&world.copy, &["remote", "list"]).stdout, remotes);
}
