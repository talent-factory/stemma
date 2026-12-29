//! Process tests of `push` and of `pr merge` of a pull request of a hub (STEMMA-317) against a
//! local fixture: a bare repository served over HTTP on a loopback socket, which accepts uploads,
//! ref updates and anchors with the accepting side of the core and signs its receipts with a key
//! that `ssh-keygen` makes. The fixture names no hub; the end-to-end tests against a real hub
//! live in stemma-hub (ADR-022). Without `ssh-keygen` the tests are skipped, unless
//! STEMMA_REQUIRE_SSH_KEYGEN is set.

mod common;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use common::{ok, operations, run, track_ok, write, Dir, ACTOR};
use stemma_core::protocol::anchor::Anchor;
use stemma_core::protocol::held::Range;
use stemma_core::protocol::record::{read_record, Chain, HubAddress, HubKeys, RefUpdate};
use stemma_core::protocol::statement::Statement;
use stemma_core::protocol::{ErrorMessage, FetchRequest, FormerKeys, RepositoryId};
use stemma_core::receive::{Bounds, MAX_REQUEST_LEN};
use stemma_core::refs::BranchName;
use stemma_core::repository::{
    held_in, record_in, AcceptContext, AnchorDestination, ReadAccess, RecordDestination,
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
    /// 503 with `Retry-After: 7` to every request.
    Busy,
    /// 502 without a body to every request: a gateway in front of the hub failed (STEMMA-382).
    BadGateway,
    /// The answers of the accepting side, but every anchor fails with 500.
    NoAnchors,
    /// The answers of the accepting side, but the receipt of an accepted update is cut.
    CutReceipt,
    // The rename of a repository (ADR-027, STEMMA-329).
    /// The sign-in is answered, and every other request with 404 and the error `renamed`, which
    /// names `ns/project-2`. The sign-in does not look at the repository (ADR-023).
    Renamed,
    // The bounds of a receiver (STEMMA-354).
    /// The answers of the accepting side, but an upload is received with a bound of
    /// [`SMALL_OBJECT`] bytes for one object.
    Bounded,
}

/// The bound of one object in [`Mode::Bounded`]: above the commits and trees of the tests, below
/// a file of 4 KiB.
const SMALL_OBJECT: u64 = 2048;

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
    path: PathBuf,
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

    /// The number of record entries on the hub.
    fn entries(&self) -> usize {
        read_record(&self.state.lock().unwrap().record.0)
            .unwrap()
            .len()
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
    let signing_in = path.ends_with("/challenge") || path.ends_with("/token");
    let (status, extra, kind, bytes) = if state.mode == Mode::Busy {
        (
            "503 Service Unavailable",
            "Retry-After: 7\r\n".to_owned(),
            "",
            Vec::new(),
        )
    } else if state.mode == Mode::BadGateway {
        ("502 Bad Gateway", String::new(), "", Vec::new())
    } else if state.mode == Mode::Renamed && !signing_in {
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

/// A failure of the fixture itself: the hub answers 500, and the reason goes to the output of
/// the test, so that a broken fixture does not look like a connection that broke off.
fn fixture_failure(what: &str, error: &dyn std::fmt::Display) -> Reply {
    eprintln!("the fixture could not {what}: {error}");
    failure()
}

/// The answer of the accepting side to `GET refs`, `POST fetch`, `POST objects`, `POST refs`,
/// and `POST anchors`.
fn serve(side: &Side<'_>, state: &mut State, method: &str, path: &str, body: &[u8]) -> Reply {
    let repository = Repository::open_bare(side.served).unwrap();
    state.time += 1;
    let time = state.time;
    let message = |bytes: Vec<u8>| ("200 OK", String::new(), MESSAGE, bytes);
    // The two reading requests of a fetch (STEMMA-325): the held statements and the record.
    if method == "POST" && path.ends_with("/range") {
        let Ok(range) = Range::parse(body) else {
            return failure();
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
            Err(_) => failure(),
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
        ("POST", "objects") => {
            let bounds = if state.mode == Mode::Bounded {
                Bounds::new(SMALL_OBJECT, MAX_REQUEST_LEN)
            } else {
                Bounds::default()
            };
            match repository.receive_objects(body, bounds) {
                Ok(_) => ("204 No Content", String::new(), "", Vec::new()),
                // A bound is 413 with `too-large`, a stream that cannot be read 400 (ADR-023).
                Err(error) => match error.answer() {
                    Some(answer) if error.exceeds_bound() => {
                        error_reply("413 Content Too Large", answer)
                    }
                    Some(answer) => error_reply("400 Bad Request", answer),
                    None => fixture_failure("receive the upload", &error),
                },
            }
        }
        ("POST", "refs") => {
            let Ok(update) = RefUpdate::parse(body) else {
                return failure();
            };
            let State {
                record,
                statements,
                mode,
                ..
            } = state;
            let context = AcceptContext::new(side.hub, repository_id(), record, time, side.signer)
                .with_statements(statements);
            match repository.accept_ref_update(&update, context) {
                Ok(receipt) if *mode == Mode::CutReceipt => {
                    let bytes = receipt.encode();
                    message(bytes[..bytes.len() / 2].to_vec())
                }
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
        ("POST", "anchors") if state.mode == Mode::NoAnchors => failure(),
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
        // The statements of a pull request, which the merge over the hub and the report on what
        // a key did read (STEMMA-314).
        ("POST", "statements") => {
            let Ok(statement) = Statement::parse(body) else {
                return failure();
            };
            let State {
                record, statements, ..
            } = state;
            let context = AcceptContext::new(side.hub, repository_id(), record, time, side.signer);
            match repository.accept_statement(&statement, context, statements) {
                Ok(held) => message(held.encode()),
                Err(error) => match error.answer() {
                    Some(answer) => error_reply("403 Forbidden", answer),
                    None => fixture_failure("accept the statement", &error),
                },
            }
        }
        ("POST", "range") => {
            let Ok(range) = Range::parse(body) else {
                return failure();
            };
            let bytes: Vec<u8> = if path.ends_with("/record/range") {
                match record_in(&mut state.record, &range, ReadAccess::Granted) {
                    Ok(entries) => entries.iter().flat_map(|entry| entry.encode()).collect(),
                    Err(error) => return fixture_failure("read the record", &error),
                }
            } else if path.ends_with("/statements/range") {
                match held_in(&mut state.statements, &range, ReadAccess::Granted) {
                    Ok(held) => held.iter().flat_map(|one| one.encode()).collect(),
                    Err(error) => return fixture_failure("read the statements", &error),
                }
            } else {
                return ("404 Not Found", String::new(), "", Vec::new());
            };
            message(bytes)
        }
        _ => ("404 Not Found", String::new(), "", Vec::new()),
    }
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
    place: Dir,
    _keys: Dir,
    copy: PathBuf,
    key: String,
}

impl World {
    /// A hub and a clone of it with the remote `origin`, whose first push made `main` on the
    /// hub. `None` without `ssh-keygen`.
    fn new() -> Option<Self> {
        Self::with(|_, _, _| Some(()))
    }

    /// [`new`](Self::new), where `setup` changes the clone before its first commit, with the
    /// directory of the keys and the key of Daniel: the hub refuses a later move of `main`
    /// without a pull request. `None` if `setup` says so.
    fn with(setup: impl FnOnce(&Path, &Path, &str) -> Option<()>) -> Option<Self> {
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
        setup(&copy, keys.path(), &key)?;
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
            place,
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

    /// A second clone of the hub, at `name`.
    fn clone_as(&self, name: &str) -> PathBuf {
        ok(
            self.place.path(),
            &["clone", "--actor", ACTOR, &self.hub.address, name],
        );
        self.place.path().join(name)
    }

    /// A commit on the current branch of `dir`.
    fn commit(&self, dir: &Path, text: &str) {
        write(dir, "file.txt", text);
        ok(dir, &["commit", "--actor", ACTOR, "-m", text]);
    }
}

/// The commit that the branch `name` names in `dir`, in full.
fn branch_commit(dir: &Path, name: &str) -> String {
    Repository::open(dir)
        .unwrap()
        .refs()
        .branch(&BranchName::try_new(name).unwrap())
        .unwrap()
        .unwrap_or_else(|| panic!("no branch {name}"))
        .to_string()
}

#[test]
fn the_first_push_makes_main_on_the_hub_and_writes_the_entry_push() {
    let Some(world) = World::new() else { return };
    let main = world.hub.branch("main").expect("the first push made main");
    assert_eq!(main, branch_commit(&world.copy, "main"));
    assert_eq!(world.hub.entries(), 1);
    let log = operations(&world.copy);
    assert!(
        log[0].contains("\"operation\":\"push\"") && log[0].contains("\"receipt\":{\"number\":1,"),
        "{log:?}"
    );
    // The push after it moves nothing and sends nothing.
    let again = world.push(&world.copy, &["main"]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert!(
        again.stdout.contains("Nothing to push to `origin`"),
        "{}",
        again.stdout
    );
    assert_eq!(world.hub.entries(), 1);
    let json = world.push(&world.copy, &["main", "--json"]);
    assert_eq!(
        json.stdout,
        "{\"schema\":1,\"remote\":\"origin\",\"pushed\":false,\"record_entry\":null,\
         \"entry\":null,\"commits\":0,\"objects\":0,\"references\":[],\"anchor\":null}\n"
    );
    assert!(json.stderr.is_empty(), "{}", json.stderr);
    // A second clone sees `main` where the push put it.
    let other = world.clone_as("other");
    assert_eq!(branch_commit(&other, "main"), main);
}

#[test]
fn a_push_creates_a_branch_and_a_tag_under_one_signature_and_deletes_them() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "feature\n");
    let main = branch_commit(copy, "main");
    ok(copy, &["tag", "--actor", ACTOR, "v1", &main]);
    let pushed = world.push(copy, &["feat", "tags/v1", "--json"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    assert!(pushed.stderr.is_empty(), "{}", pushed.stderr);
    let feat = branch_commit(copy, "feat");
    let json = pushed.stdout;
    assert!(
        json.starts_with("{\"schema\":1,\"remote\":\"origin\",\"pushed\":true,\"record_entry\":2,")
            && json.contains(&format!(
                "{{\"name\":\"heads/feat\",\"old\":null,\"new\":\"{feat}\"}}"
            ))
            && json.contains("{\"name\":\"tags/v1\",\"old\":null,")
            && json.contains("\"anchor\":{\"held\":true,\"error\":null}"),
        "{json}"
    );
    assert_eq!(world.hub.branch("feat"), Some(feat.clone()));
    assert_eq!(world.hub.entries(), 2, "one record entry for both moves");

    // A move of the branch and the deletion of the tag, in one more update.
    world.commit(copy, "feature 2\n");
    let moved = world.push(copy, &["heads/feat", "--delete", "v1"]);
    assert_eq!(moved.code, 0, "{}", moved.stderr);
    assert!(
        moved.stdout.starts_with(
            "Pushed to `origin` as record entry 3: 2 references, 1 commit uploaded.\n"
        ) && moved.stdout.contains("  heads/feat  ")
            && moved.stdout.contains("  tags/v1  deleted (was "),
        "{}",
        moved.stdout
    );
    let deleted = world.push(copy, &["--delete", "feat"]);
    assert_eq!(deleted.code, 0, "{}", deleted.stderr);
    assert_eq!(world.hub.branch("feat"), None);
    // A repeated deletion sends nothing: the remote reference is gone already.
    let again = world.push(copy, &["--delete", "feat"]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert!(again.stdout.contains("Nothing to push"), "{}", again.stdout);
    assert_eq!(world.hub.entries(), 4);
}

#[test]
fn a_move_without_a_fast_forward_by_the_write_owner_is_accepted_and_named() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "one\n");
    assert_eq!(world.push(copy, &["feat"]).code, 0);
    // `feat` starts again at `main` with another commit: no fast-forward.
    ok(copy, &["switch", "--actor", ACTOR, "main"]);
    ok(copy, &["branch", "--actor", ACTOR, "-d", "feat"]);
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "other\n");
    let moved = world.push(copy, &["feat"]);
    assert_eq!(moved.code, 0, "{}", moved.stderr);
    assert!(
        moved.stdout.contains("(no fast-forward)"),
        "{}",
        moved.stdout
    );
    assert_eq!(world.hub.branch("feat"), Some(branch_commit(copy, "feat")));
}

#[test]
fn a_stale_push_is_code_1_with_a_hint_to_fetch_and_moves_nothing() {
    let Some(world) = World::new() else { return };
    let other = world.clone_as("other");
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "one\n");
    assert_eq!(world.push(copy, &["feat"]).code, 0);
    // The other clone has not seen `feat` on the hub.
    ok(&other, &["branch", "--actor", ACTOR, "feat"]);
    ok(&other, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(&other, "two\n");
    let before = operations(&other).len();
    let stale = world.push(&other, &["feat"]);
    assert_eq!(stale.code, 1, "{}", stale.stderr);
    assert!(
        stale.stderr.contains("heads/feat")
            && stale.stderr.contains("nothing moved")
            && stale.stderr.contains("stemma fetch origin"),
        "{}",
        stale.stderr
    );
    assert_eq!(operations(&other).len(), before, "no entry");
    assert_eq!(world.hub.branch("feat"), Some(branch_commit(copy, "feat")));
}

/// With `--json` the stale update writes its cause last (ADR-039, decision 4): the update of the
/// other clone expected no `feat`, as it has no remote reference of it, and the hub names its
/// commit and its last record entry.
#[test]
fn a_stale_push_with_json_writes_the_cause_stale_with_the_remote() {
    let Some(world) = World::new() else { return };
    let other = world.clone_as("other");
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "one\n");
    assert_eq!(world.push(copy, &["feat"]).code, 0);
    ok(&other, &["branch", "--actor", ACTOR, "feat"]);
    ok(&other, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(&other, "two\n");

    let stale = world.push(&other, &["feat", "--json"]);

    assert_eq!(stale.code, 1, "{}", stale.stderr);
    let found = branch_commit(copy, "feat");
    let prefix = format!(
        "{{\"schema\":1,\"cause\":{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/feat\",\
         \"expected\":null,\"found\":\"{found}\",\"remote\":\"origin\",\"expected_entry\":null,\
         \"entry\":\"b3:"
    );
    assert!(
        stale.stdout.starts_with(&prefix)
            && stale.stdout.ends_with("\"}]}}\n")
            && stale.stdout.lines().count() == 1,
        "{}",
        stale.stdout
    );
    assert!(
        stale.stderr.contains("stemma fetch origin"),
        "{}",
        stale.stderr
    );
}

/// A clone that fetched `feat` before the hub moved it: the update expected the fetched commit
/// and entry, which the remote reference of the clone holds, and the hub names the new ones.
#[test]
fn a_stale_push_after_a_fetch_expects_the_fetched_commit_and_entry() {
    let Some(world) = World::new() else { return };
    let other = world.clone_as("other");
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "one\n");
    assert_eq!(world.push(copy, &["feat"]).code, 0);
    ok(&other, &["fetch", "--actor", ACTOR, "origin"]);
    let fetched = remote_feat(&other);
    ok(
        &other,
        &[
            "switch",
            "--actor",
            ACTOR,
            "-c",
            "feat",
            "remotes/origin/heads/feat",
        ],
    );
    world.commit(copy, "two\n");
    assert_eq!(world.push(copy, &["feat"]).code, 0);
    world.commit(&other, "three\n");

    let stale = world.push(&other, &["feat", "--json"]);

    assert_eq!(stale.code, 1, "{}", stale.stderr);
    let (commit, entry) = fetched;
    let found = branch_commit(copy, "feat");
    let prefix = format!(
        "{{\"schema\":1,\"cause\":{{\"kind\":\"stale\",\"refs\":[{{\"ref\":\"heads/feat\",\
         \"expected\":\"{commit}\",\"found\":\"{found}\",\"remote\":\"origin\",\
         \"expected_entry\":\"{entry}\",\"entry\":\"b3:"
    );
    assert!(
        stale.stdout.starts_with(&prefix) && stale.stdout.lines().count() == 1,
        "{}",
        stale.stdout
    );
    assert!(
        !stale.stdout.contains(&format!("\"entry\":\"{entry}\"")),
        "{}",
        stale.stdout
    );
}

/// The commit and the record entry of `remotes/origin/heads/feat` in `dir`.
fn remote_feat(dir: &Path) -> (String, String) {
    let name: stemma_core::remote::RemoteRefName = "remotes/origin/heads/feat".parse().unwrap();
    let remote = Repository::open(dir)
        .unwrap()
        .refs()
        .remote_ref(&name)
        .unwrap()
        .expect("the fetch brought `feat`");
    (remote.commit.to_string(), remote.entry.to_string())
}

#[test]
fn a_refusal_of_the_hub_is_code_1_with_its_typed_reason_and_writes_nothing() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    let main = world.hub.branch("main");
    // After the first push, `main` moves only through the merge of a pull request.
    world.commit(copy, "direct\n");
    let before = operations(copy).len();
    let refused = world.push(copy, &["main"]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused
            .stderr
            .contains("the hub refused: the ref update is refused: heads/main: "),
        "{}",
        refused.stderr
    );
    assert_eq!(operations(copy).len(), before);
    assert_eq!(world.hub.branch("main"), main);
}

#[test]
fn a_busy_hub_is_code_6_and_a_later_push_succeeds() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["tag", "--actor", ACTOR, "v1"]);
    world.hub.set(Mode::Busy);
    let busy = world.push(copy, &["v1"]);
    assert_eq!(busy.code, 6, "{}", busy.stderr);
    assert!(
        busy.stderr.contains("a later call can succeed")
            && busy
                .stderr
                .contains("`stemma fetch origin` says whether the hub holds the push"),
        "{}",
        busy.stderr
    );
    world.hub.set(Mode::Serve);
    let later = world.push(copy, &["v1"]);
    assert_eq!(later.code, 0, "{}", later.stderr);
}

/// Unlike a busy hub, a gateway that fails may have passed the update on to the hub: whether the
/// hub holds the push is not known, so the push is code 3 and not 6 (STEMMA-382).
#[test]
fn a_gateway_that_fails_during_the_push_is_code_3_and_a_later_push_succeeds() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["tag", "--actor", ACTOR, "v1"]);
    world.hub.set(Mode::BadGateway);
    let failed = world.push(copy, &["v1"]);
    assert_eq!(failed.code, 3, "{}", failed.stderr);
    assert!(
        failed.stderr.contains("status 502") && failed.stderr.contains("run `stemma fetch origin`"),
        "{}",
        failed.stderr
    );
    world.hub.set(Mode::Serve);
    let later = world.push(copy, &["v1"]);
    assert_eq!(later.code, 0, "{}", later.stderr);
}

// The rename of a repository (ADR-027, STEMMA-329).
/// A push to the old name of a renamed repository names the new name, ends with the code of a
/// refusal, and writes nothing; the text of a missing repository does not follow it.
#[test]
fn a_push_to_a_renamed_repository_names_the_new_name_and_writes_nothing() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["tag", "--actor", ACTOR, "v1"]);
    let before = operations(copy).len();
    let remotes = ok(copy, &["remote", "list"]).stdout;
    world.hub.set(Mode::Renamed);
    let refused = world.push(copy, &["v1"]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("its new name is ns/project-2")
            && refused
                .stderr
                .contains("nothing was pushed, and the remote `origin`")
            && refused.stderr.contains("stemma remote remove origin")
            && refused.stderr.contains("/ns/project-2")
            && !refused.stderr.contains("does not exist"),
        "{}",
        refused.stderr
    );
    assert_eq!(operations(copy).len(), before);
    assert_eq!(ok(copy, &["remote", "list"]).stdout, remotes);
}

// The bounds of a receiver (STEMMA-354).
/// An upload above the bound of one object on the hub is code 1 with the bound and its limit,
/// gives no advice to sign in or to try later, and moves nothing; a push of the same commits
/// fails again while the bound stays and passes once it is gone.
#[test]
fn a_push_above_a_bound_of_the_hub_is_code_1_with_the_bound_and_moves_nothing() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    // The bound lets the commits and trees of the tests through: only the file of 4 KiB is
    // above it.
    world.hub.set(Mode::Bounded);
    ok(copy, &["branch", "--actor", ACTOR, "small"]);
    ok(copy, &["switch", "--actor", ACTOR, "small"]);
    world.commit(copy, "small\n");
    let small = world.push(copy, &["small"]);
    assert_eq!(small.code, 0, "{}", small.stderr);
    world.hub.set(Mode::Serve);
    ok(copy, &["branch", "--actor", ACTOR, "big"]);
    ok(copy, &["switch", "--actor", ACTOR, "big"]);
    write(copy, "big.bin", &"x".repeat(4096));
    track_ok(copy, "big.bin");
    ok(copy, &["commit", "--actor", ACTOR, "-m", "big"]);
    let before = operations(copy).len();
    world.hub.set(Mode::Bounded);
    for _ in 0..2 {
        let refused = world.push(copy, &["big"]);
        assert_eq!(refused.code, 1, "{}", refused.stderr);
        assert!(
            refused.stderr.contains(&format!(
                "an object is larger than the limit of one object on the other side, \
                 {SMALL_OBJECT} bytes; a repetition fails again as long as the bound stays"
            )) && !refused.stderr.contains("--sign-in")
                && !refused.stderr.contains("a later call can succeed"),
            "{}",
            refused.stderr
        );
        assert_eq!(operations(copy).len(), before, "no entry");
        assert_eq!(world.hub.branch("big"), None);
    }
    world.hub.set(Mode::Serve);
    let pushed = world.push(copy, &["big"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    assert_eq!(world.hub.branch("big"), Some(branch_commit(copy, "big")));
}

#[test]
fn an_anchor_that_fails_is_a_warning_and_the_push_stands() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["tag", "--actor", ACTOR, "v1"]);
    world.hub.set(Mode::NoAnchors);
    let pushed = world.push(copy, &["v1"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    assert!(
        pushed
            .stderr
            .contains("stemma: warning: the push happened, but the anchor"),
        "{}",
        pushed.stderr
    );
    assert!(
        pushed.stdout.starts_with("Pushed to `origin`"),
        "{}",
        pushed.stdout
    );
    assert!(
        pushed.stderr.contains("the next push sends the anchor"),
        "{}",
        pushed.stderr
    );
    assert_eq!(world.hub.entries(), 2);
    // The JSON form names the missing anchor.
    let head = branch_commit(copy, "main");
    ok(copy, &["tag", "--actor", ACTOR, "v2", &head]);
    let json = world.push(copy, &["v2", "--json"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert!(
        json.stdout
            .contains("\"anchor\":{\"held\":false,\"error\":\""),
        "{}",
        json.stdout
    );
}

#[test]
fn a_receipt_that_cannot_be_read_is_code_3_and_a_fetch_settles_it() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["tag", "--actor", ACTOR, "v1"]);
    world.hub.set(Mode::CutReceipt);
    let before = operations(copy).len();
    let unknown = world.push(copy, &["v1"]);
    assert_eq!(unknown.code, 3, "{}", unknown.stderr);
    assert!(
        unknown
            .stderr
            .contains("whether the hub accepted the push is not known")
            && unknown.stderr.contains("stemma fetch origin"),
        "{}",
        unknown.stderr
    );
    assert_eq!(operations(copy).len(), before, "no entry");
    world.hub.set(Mode::Serve);
    let fetched = ok(copy, &["fetch", "--actor", ACTOR, "origin"]).stdout;
    assert!(
        fetched.contains("remotes/origin/tags/v1  new at"),
        "{fetched}"
    );
    let again = world.push(copy, &["v1"]);
    assert!(again.stdout.contains("Nothing to push"), "{}", again.stdout);
}

#[test]
fn the_arguments_of_push_are_checked_before_anything_is_sent() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    let entries = world.hub.entries();
    // No reference at all.
    let none = world.push(copy, &[]);
    assert_eq!(none.code, 1, "{}", none.stderr);
    assert!(
        none.stderr.contains("name at least one reference"),
        "{}",
        none.stderr
    );
    // A name that this clone does not have.
    let missing = world.push(copy, &["nothing"]);
    assert_eq!(missing.code, 1, "{}", missing.stderr);
    assert!(
        missing.stderr.contains("no branch and no tag `nothing`"),
        "{}",
        missing.stderr
    );
    // A name that is a branch and a tag.
    ok(copy, &["tag", "--actor", ACTOR, "main"]);
    let both = world.push(copy, &["main"]);
    assert_eq!(both.code, 1, "{}", both.stderr);
    assert!(
        both.stderr.contains("`heads/main` or `tags/main`"),
        "{}",
        both.stderr
    );
    // A remote that does not exist.
    let unknown = run(
        copy,
        &[
            "push",
            "--actor",
            ACTOR,
            "--key",
            &world.key,
            "elsewhere",
            "heads/main",
        ],
    );
    assert_eq!(unknown.code, 1, "{}", unknown.stderr);
    assert!(
        unknown.stderr.contains("there is no remote `elsewhere`"),
        "{}",
        unknown.stderr
    );
    // A deletion to a remote with a typo names the remote, not a missing remote reference.
    let typo = run(
        copy,
        &[
            "push",
            "--actor",
            ACTOR,
            "--key",
            &world.key,
            "elsewhere",
            "--delete",
            "main",
        ],
    );
    assert_eq!(typo.code, 1, "{}", typo.stderr);
    assert!(
        typo.stderr.contains("there is no remote `elsewhere`"),
        "{}",
        typo.stderr
    );
    // Without `--key`, the parser refuses.
    let keyless = run(copy, &["push", "--actor", ACTOR, "origin", "heads/main"]);
    assert_eq!(keyless.code, 2, "{}", keyless.stderr);
    assert_eq!(world.hub.entries(), entries);
}

#[test]
fn pr_merge_of_a_pull_request_of_a_hub_needs_a_key_takes_no_level_and_never_merges_locally() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    std::fs::create_dir(copy.join("docs")).unwrap();
    write(copy, "docs/feature.md", "feature\n");
    track_ok(copy, "docs/feature.md");
    ok(copy, &["commit", "--actor", ACTOR, "-m", "feature"]);
    ok(
        copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "--key",
            &world.key,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    let main = branch_commit(copy, "main");
    ok(
        copy,
        &[
            "check",
            "record",
            "--actor",
            ACTOR,
            "--key",
            &world.key,
            "--result",
            "pass",
            "--base",
            &main,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    let listed = ok(copy, &["pr", "list"]).stdout;
    let number = listed.split_whitespace().next().unwrap().to_owned();
    let number = number.as_str();
    let keyless = run(copy, &["pr", "merge", "--actor", ACTOR, number]);
    assert_eq!(keyless.code, 1, "{}", keyless.stderr);
    assert!(
        keyless.stderr.contains("pass `--key KEY_FILE`"),
        "{}",
        keyless.stderr
    );
    let level = run(
        copy,
        &[
            "pr", "merge", "--actor", ACTOR, "--key", &world.key, "--level", "0", number,
        ],
    );
    assert_eq!(level.code, 1, "{}", level.stderr);
    assert!(
        level.stderr.contains("leave out `--level`"),
        "{}",
        level.stderr
    );
    let elsewhere = run(
        copy,
        &[
            "pr", "merge", "--actor", ACTOR, "--key", &world.key, "--remote", "nowhere", number,
        ],
    );
    assert_eq!(elsewhere.code, 1, "{}", elsewhere.stderr);
    // The local verdict judges on the tip of the hub first, and refuses before anything is
    // sent: the policy asks for the approval of an agent. (A merge that lands is in the test
    // of `activity` below; its repetition on `Stale` is tested against the transport in memory
    // in the core.)
    let entries = world.hub.entries();
    let merged = run(
        copy,
        &["pr", "merge", "--actor", ACTOR, "--key", &world.key, number],
    );
    assert_eq!(merged.code, 1, "{}", merged.stderr);
    assert!(
        merged.stderr.contains("needs 1 approvals of agents"),
        "{}",
        merged.stderr
    );
    assert_eq!(world.hub.entries(), entries);
    assert_eq!(branch_commit(copy, "main"), main);
    assert_eq!(world.hub.branch("main"), Some(main.clone()));
    // A busy hub is code 6 for the merge too.
    world.hub.set(Mode::Busy);
    let busy = run(
        copy,
        &["pr", "merge", "--actor", ACTOR, "--key", &world.key, number],
    );
    assert_eq!(busy.code, 6, "{}", busy.stderr);
    // The old name of a renamed repository: the fetch before the merge names the new name, and
    // main stays where it was (STEMMA-329).
    world.hub.set(Mode::Renamed);
    let renamed = run(
        copy,
        &["pr", "merge", "--actor", ACTOR, "--key", &world.key, number],
    );
    assert_eq!(renamed.code, 1, "{}", renamed.stderr);
    assert!(
        renamed.stderr.contains("its new name is ns/project-2")
            && renamed.stderr.contains("stemma remote remove origin")
            && renamed.stderr.contains("/ns/project-2")
            && !renamed.stderr.contains("does not exist"),
        "{}",
        renamed.stderr
    );
    assert_eq!(branch_commit(copy, "main"), main);
}

#[test]
fn pr_merge_of_a_pull_request_of_a_hub_refuses_a_local_main_that_the_hub_lacks() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "feature\n");
    ok(
        copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "--key",
            &world.key,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    let listed = ok(copy, &["pr", "list"]).stdout;
    let number = listed.split_whitespace().next().unwrap().to_owned();
    // A commit on the local `main` that the hub does not have.
    ok(copy, &["switch", "--actor", ACTOR, "main"]);
    world.commit(copy, "direct\n");
    let local = branch_commit(copy, "main");
    let hub_main = world.hub.branch("main");
    let entries = world.hub.entries();
    let merged = run(
        copy,
        &[
            "pr", "merge", "--actor", ACTOR, "--key", &world.key, &number,
        ],
    );
    assert_eq!(merged.code, 1, "{}", merged.stderr);
    assert!(
        merged
            .stderr
            .contains("holds commits that `main` on the hub"),
        "{}",
        merged.stderr
    );
    assert_eq!(branch_commit(copy, "main"), local);
    assert_eq!(world.hub.branch("main"), hub_main);
    assert_eq!(world.hub.entries(), entries);
    assert!(
        !operations(copy)
            .iter()
            .any(|entry| entry.contains("\"operation\":\"pr-merge\"")),
        "no pr-merge"
    );
}

#[test]
fn pr_merge_of_a_pull_request_of_this_clone_only_takes_neither_key_nor_remote() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "feature\n");
    ok(
        copy,
        &["pr", "open", "--actor", ACTOR, "--key", &world.key, "feat"],
    );
    let listed = ok(copy, &["pr", "list"]).stdout;
    let number = listed.split_whitespace().next().unwrap().to_owned();
    let main = branch_commit(copy, "main");
    for extra in [["--key", world.key.as_str()], ["--remote", "origin"]] {
        let mut args = vec!["pr", "merge", "--actor", ACTOR, &number];
        args.extend_from_slice(&extra);
        let merged = run(copy, &args);
        assert_eq!(merged.code, 1, "{}", merged.stderr);
        assert!(
            merged.stderr.contains("counts in this clone only")
                && merged.stderr.contains("neither `--remote` nor `--key`"),
            "{}",
            merged.stderr
        );
    }
    assert_eq!(branch_commit(copy, "main"), main);
    assert!(ok(copy, &["pr", "list"]).stdout.contains("open"));
}

#[test]
fn a_damaged_tag_does_not_stop_the_push_of_the_branch_of_the_same_name() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    std::fs::create_dir_all(copy.join(".stemma/refs/tags")).unwrap();
    std::fs::write(copy.join(".stemma/refs/tags/feat"), "not a tag\n").unwrap();
    // The kind is named, so only the branch is read.
    let pushed = world.push(copy, &["heads/feat"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    assert_eq!(world.hub.branch("feat"), Some(branch_commit(copy, "main")));
    // A bare name reads both kinds, and the damaged tag stops it before anything is sent.
    let entries = world.hub.entries();
    let bare = world.push(copy, &["feat"]);
    assert_ne!(bare.code, 0, "{}", bare.stdout);
    assert_eq!(world.hub.entries(), entries);
}

// The report on what a key did on a hub (STEMMA-314). The rules of the report are tested against
// the transport in memory in the core; here the command runs against the hub over HTTP.

#[test]
fn activity_lists_the_entries_that_a_key_signed_in_a_range_and_changes_nothing() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "topic"]);
    let pushed = world.push(copy, &["topic"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    let public = format!("{}.pub", world.key);
    let before = operations(copy);

    let all = ok(copy, &["activity", "--actor", ACTOR, "--json", &public]).stdout;
    let late = ok(
        copy,
        &[
            "activity", "--actor", ACTOR, "--from", "2", "--to", "2", &public,
        ],
    )
    .stdout;

    assert!(all.contains("\"from\":1,\"to\":null,\"last\":2"), "{all}");
    assert!(all.contains("\"number\":1,"), "{all}");
    assert!(all.contains("\"number\":2,"), "{all}");
    assert!(all.contains("\"name\":\"heads/topic\""), "{all}");
    assert!(all.contains("\"checkable\":true,\"gone\":[]"), "{all}");
    assert!(all.contains("\"statements\":[],\"rested\":[]"), "{all}");
    assert!(late.contains("in the record entry 2 of `origin`"), "{late}");
    assert!(late.contains("  2 at "), "{late}");
    assert!(!late.contains("  1 at "), "{late}");
    assert!(late.contains("heads/topic - -> "), "{late}");
    // The report writes nothing.
    assert_eq!(operations(copy), before);
}

#[test]
fn activity_of_a_key_without_entries_is_empty_and_its_failures_keep_their_codes() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    let keys = Dir::new();
    let Some(other) = generate_key(keys.path(), "other") else {
        return;
    };
    let other = format!("{other}.pub");

    let empty = ok(copy, &["activity", "--actor", ACTOR, &other]).stdout;
    let no_range = run(copy, &["activity", "--actor", ACTOR, "--from", "0", &other]);
    let backwards = run(
        copy,
        &[
            "activity", "--actor", ACTOR, "--from", "3", "--to", "2", &other,
        ],
    );
    let no_file = run(copy, &["activity", "--actor", ACTOR, "missing.pub"]);
    let no_remote = run(
        copy,
        &["activity", "--actor", ACTOR, "--remote", "nowhere", &other],
    );
    world.hub.set(Mode::Busy);
    let busy = run(copy, &["activity", "--actor", ACTOR, &other]);

    assert_eq!(empty.matches("  none\n").count(), 3, "{empty}");
    assert!(
        empty.contains("the last entry of the record is 1"),
        "{empty}"
    );
    for failed in [&no_range, &backwards, &no_file, &no_remote] {
        assert_eq!(failed.code, 1, "{}", failed.stderr);
    }
    assert!(
        no_range.stderr.contains("is no range"),
        "{}",
        no_range.stderr
    );
    assert!(no_file.stderr.contains("missing.pub"), "{}", no_file.stderr);
    assert!(no_remote.stderr.contains("nowhere"), "{}", no_remote.stderr);
    assert_eq!(busy.code, 6, "{}", busy.stderr);
}

/// The agent of the report, sponsored by Daniel.
const AGENT: &str = "agent bot model=m session=s sponsor=daniel";

/// [`World::new`] with the agent `bot` in the register of the first commit, sponsored by Daniel,
/// and the key of the bot. `None` without `ssh-keygen`.
fn world_with_bot() -> Option<(World, String)> {
    let mut bot = None;
    let world = World::with(|copy, keys, owner| {
        let key = generate_key(keys, "bot")?;
        let cosigned = ok(
            copy,
            &[
                "register", "cosign", owner, "--agent", "bot", "--actor", ACTOR,
            ],
        );
        let signature = keys.join("bot.sig");
        std::fs::write(&signature, &cosigned.stdout).unwrap();
        ok(
            copy,
            &[
                "register",
                "add-agent",
                &format!("{key}.pub"),
                "--agent",
                "bot",
                "--sponsor",
                "daniel",
                "--cosign",
                signature.to_str().unwrap(),
                "--actor",
                ACTOR,
            ],
        );
        bot = Some(key);
        Some(())
    })?;
    Some((world, bot?))
}

#[test]
fn activity_names_the_approval_of_an_agent_and_the_merge_that_rested_on_it() {
    // The bot is in the register of the first commit, as Daniel sponsors it.
    let Some((world, bot)) = world_with_bot() else {
        return;
    };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    std::fs::create_dir(copy.join("docs")).unwrap();
    write(copy, "docs/feature.md", "feature\n");
    track_ok(copy, "docs/feature.md");
    ok(copy, &["commit", "--actor", ACTOR, "-m", "feature"]);
    let pushed = world.push(copy, &["feat"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    ok(copy, &["lease", "take", "feat", "--actor", ACTOR]);
    let opened = run(
        copy,
        &[
            "pr", "open", "--actor", ACTOR, "--key", &world.key, "feat", "--remote", "origin",
        ],
    );
    assert_eq!(opened.code, 0, "{}", opened.stderr);
    let main = branch_commit(copy, "main");
    let checked = run(
        copy,
        &[
            "check", "record", "--actor", ACTOR, "--key", &world.key, "--result", "pass", "--base",
            &main, "feat", "--remote", "origin",
        ],
    );
    assert_eq!(checked.code, 0, "{}", checked.stderr);
    let listed = ok(copy, &["pr", "list"]).stdout;
    let number = listed.split_whitespace().next().unwrap().to_owned();
    let approved = run(
        copy,
        &["pr", "approve", "--actor", AGENT, "--key", &bot, &number],
    );
    assert_eq!(approved.code, 0, "{}", approved.stderr);
    let merged = run(
        copy,
        &[
            "pr", "merge", "--actor", ACTOR, "--key", &world.key, &number,
        ],
    );
    assert_eq!(merged.code, 0, "{}", merged.stderr);
    let public = format!("{bot}.pub");

    let before = operations(copy);

    let json = ok(copy, &["activity", "--actor", ACTOR, "--json", &public]).stdout;
    let text = ok(copy, &["activity", "--actor", ACTOR, &public]).stdout;
    let owner = ok(
        copy,
        &[
            "activity",
            "--actor",
            ACTOR,
            "--json",
            &format!("{}.pub", world.key),
        ],
    )
    .stdout;
    let written = operations(copy);
    // The report takes no lock: it runs while another writer holds the one of the clone.
    common::hold_the_lock(copy);
    let locked = run(copy, &["activity", "--actor", ACTOR, &public]);

    // The bot signed no entry and one approval, and the merge, entry 3, rested on it.
    let approval = value_after(&json, "\"statements\":[{\"hash\":");
    let opening = value_after(&json, "\"evidence\":");
    assert!(json.contains("\"last\":3,\"moves\":[],"), "{json}");
    assert!(
        json.contains("\"kind\":\"pr-approval\",\"held\":{\"number\":3,"),
        "{json}"
    );
    assert!(
        json.contains("\"record\":2,\"actor\":\"agent bot\"}}]"),
        "{json}"
    );
    assert!(
        json.contains(&format!(
            "\"checkable\":true,\"gone\":[]}},\"evidence\":\"{opening}\",\
             \"statements\":[\"{approval}\"]}}]}}"
        )),
        "{json}"
    );
    assert!(
        json.contains("\"rested\":[{\"entry\":{\"number\":3,"),
        "{json}"
    );
    assert!(
        text.contains(&format!("  pr-approval {}: held as 3 ", &approval[3..15])),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "heads/main {} -> ",
            &value_after(&json, "\"old\":")[3..15]
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            ", evidence {}, on {}\n",
            &opening[3..15],
            &approval[3..15]
        )),
        "{text}"
    );
    // Daniel opened, checked, and merged: the merge rests on his opening and his check.
    assert!(owner.contains("\"kind\":\"pr-opening\""), "{owner}");
    assert!(owner.contains("\"kind\":\"check-result\""), "{owner}");
    assert_eq!(
        value_after(&owner, "\"rested\":[{\"entry\":{\"number\":"),
        "3"
    );
    // The report writes nothing, and a held lock does not stop it.
    assert_eq!(written, before);
    assert_eq!(locked.code, 0, "{}", locked.stderr);
    assert_eq!(locked.stdout, text);
}

#[test]
fn approve_and_merge_judge_by_the_register_of_the_hub_and_not_by_head() {
    // The pull request needs the approval of an agent, and the bot gives it with the key that
    // the register of `main` on the hub holds. HEAD names a branch whose register revokes that
    // key: the clone judges as the hub does, by the register of the tip of `main` on the hub,
    // whatever branch is checked out (STEMMA-415).
    let Some((world, bot)) = world_with_bot() else {
        return;
    };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    std::fs::create_dir(copy.join("docs")).unwrap();
    write(copy, "docs/feature.md", "feature\n");
    track_ok(copy, "docs/feature.md");
    ok(copy, &["commit", "--actor", ACTOR, "-m", "feature"]);
    let pushed = world.push(copy, &["feat"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    ok(copy, &["lease", "take", "feat", "--actor", ACTOR]);
    let opened = run(
        copy,
        &[
            "pr", "open", "--actor", ACTOR, "--key", &world.key, "feat", "--remote", "origin",
        ],
    );
    assert_eq!(opened.code, 0, "{}", opened.stderr);
    let main = branch_commit(copy, "main");
    let listed = ok(copy, &["pr", "list"]).stdout;
    let number = listed.split_whitespace().next().unwrap().to_owned();

    // A branch whose register revokes the key of the bot, checked out.
    ok(copy, &["switch", "--actor", ACTOR, "main"]);
    ok(copy, &["branch", "--actor", ACTOR, "revoke"]);
    ok(copy, &["switch", "--actor", ACTOR, "revoke"]);
    ok(
        copy,
        &[
            "register",
            "revoke",
            &format!("{bot}.pub"),
            "--identity",
            "agent bot",
            "--actor",
            ACTOR,
        ],
    );
    ok(
        copy,
        &[
            "commit",
            "--actor",
            ACTOR,
            "-m",
            "revoke the key of the bot",
        ],
    );

    // The bot records the check and approves with its old key: the hub holds both.
    let checked = run(
        copy,
        &[
            "check", "record", "--actor", AGENT, "--key", &bot, "--result", "pass", "--base",
            &main, "feat", "--remote", "origin",
        ],
    );
    assert_eq!(checked.code, 0, "{}", checked.stderr);
    let approved = run(
        copy,
        &["pr", "approve", "--actor", AGENT, "--key", &bot, &number],
    );
    assert_eq!(approved.code, 0, "{}", approved.stderr);
    assert!(
        approved.stdout.contains("pr-approval") && approved.stdout.contains("held as"),
        "{}",
        approved.stdout
    );

    // Daniel merges with HEAD still on the branch of the revocation: the approval counts.
    let entries = world.hub.entries();
    let merged = run(
        copy,
        &[
            "pr", "merge", "--actor", ACTOR, "--key", &world.key, &number,
        ],
    );
    assert_eq!(merged.code, 0, "{}", merged.stderr);
    assert_eq!(world.hub.entries(), entries + 1);
    assert_ne!(world.hub.branch("main"), Some(main));
    assert_eq!(world.hub.branch("main"), Some(branch_commit(copy, "main")));
}

#[test]
fn a_key_that_only_the_register_of_head_holds_signs_nothing_for_the_hub() {
    // The other direction (STEMMA-415): a branch that adds a key to the register does not make
    // it count before it is on `main` of the hub. The clone refuses the statement before it
    // writes an entry, as the hub would refuse it.
    let Some((world, _bot)) = world_with_bot() else {
        return;
    };
    let Some(added) = generate_key(world._keys.path(), "bot2") else {
        return;
    };
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "keys"]);
    ok(copy, &["switch", "--actor", ACTOR, "keys"]);
    ok(
        copy,
        &[
            "register",
            "add-key",
            &format!("{added}.pub"),
            "--identity",
            "agent bot",
            "--actor",
            ACTOR,
        ],
    );
    ok(
        copy,
        &["commit", "--actor", ACTOR, "-m", "a second key of the bot"],
    );
    let main = branch_commit(copy, "main");
    let entries = world.hub.entries();
    let before = operations(copy);
    let checked = run(
        copy,
        &[
            "check", "record", "--actor", AGENT, "--key", &added, "--result", "pass", "--base",
            &main, "keys", "--remote", "origin",
        ],
    );
    assert_eq!(checked.code, 1, "{}", checked.stderr);
    assert!(
        checked
            .stderr
            .contains("the key of the signature is not a key of the actor; nothing is written"),
        "{}",
        checked.stderr
    );
    assert_eq!(operations(copy), before);
    assert_eq!(world.hub.entries(), entries);
}

#[test]
fn a_pull_request_that_only_the_register_of_the_hub_places_is_found() {
    // Daniel's second key is in the register of `main` on the hub; the branch that HEAD names
    // retires it. An opening signed with it counts on the hub, so `pr close` and `pr submit`
    // find the pull request by the register of the hub when the one of HEAD places none
    // (STEMMA-415).
    let mut second = None;
    let Some(world) = World::with(|copy, keys, _| {
        let key = generate_key(keys, "daniel2")?;
        ok(
            copy,
            &[
                "register",
                "add-key",
                &format!("{key}.pub"),
                "--actor",
                ACTOR,
            ],
        );
        second = Some(key);
        Some(())
    }) else {
        return;
    };
    let second = second.unwrap();
    let copy = &world.copy;
    ok(copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(copy, &["switch", "--actor", ACTOR, "feat"]);
    world.commit(copy, "feature\n");
    let pushed = world.push(copy, &["feat"]);
    assert_eq!(pushed.code, 0, "{}", pushed.stderr);
    ok(copy, &["switch", "--actor", ACTOR, "main"]);
    ok(copy, &["branch", "--actor", ACTOR, "retire"]);
    ok(copy, &["switch", "--actor", ACTOR, "retire"]);
    ok(
        copy,
        &[
            "register",
            "retire",
            &format!("{second}.pub"),
            "--actor",
            ACTOR,
        ],
    );
    ok(
        copy,
        &["commit", "--actor", ACTOR, "-m", "retire the second key"],
    );

    let opened = run(
        copy,
        &[
            "pr", "open", "--actor", ACTOR, "--key", &second, "feat", "--remote", "origin",
        ],
    );
    assert_eq!(opened.code, 0, "{}", opened.stderr);
    // The register of HEAD does not place the opening, so `pr list` does not show it.
    assert_eq!(ok(copy, &["pr", "list"]).stdout, "");
    let number = opened
        .stdout
        .strip_prefix("Opened pull request ")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap()
        .to_owned();
    let submitted = run(
        copy,
        &["pr", "submit", "--actor", ACTOR, "--key", &second, &number],
    );
    assert_eq!(submitted.code, 0, "{}", submitted.stderr);
    let closed = run(
        copy,
        &["pr", "close", "--actor", ACTOR, "--key", &second, &number],
    );
    assert_eq!(closed.code, 0, "{}", closed.stderr);
    assert!(
        closed
            .stdout
            .contains(&format!("Closed pull request {number} ")),
        "{}",
        closed.stdout
    );
}

/// The value after the first `key` in `json`: a string without its quotes, or a number.
fn value_after(json: &str, key: &str) -> String {
    let rest = &json[json
        .find(key)
        .unwrap_or_else(|| panic!("no {key} in {json}"))
        + key.len()..];
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    rest.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
        .collect()
}

// The purge of the hub from a clone, `purge BLOB --remote` (STEMMA-389).

/// The ID of the blob with `text`, as `purge` takes it.
fn blob_of(text: &str) -> String {
    stemma_core::object::Blob::new(text).id().to_string()
}

#[test]
fn purge_remote_shows_its_plan_then_purges_the_hub_first_and_the_clone_after_it() {
    let Some(world) = World::new() else { return };
    let copy = &world.copy;
    let secret = blob_of("hello\n");
    let old = world.hub.branch("main").unwrap();

    // The plan sends nothing and writes nothing.
    let plan = run(
        copy,
        &["purge", &secret, "--remote", "origin", "--actor", ACTOR],
    );
    assert_eq!(plan.code, 0, "{}", plan.stderr);
    assert!(
        plan.stdout.starts_with(&format!(
            "Would purge blob {secret} on `origin` first and then in this clone; nothing is sent \
             or written\n"
        )),
        "{}",
        plan.stdout
    );
    assert!(
        plan.stdout.contains(&format!("    heads/main  {old} -> ")),
        "{}",
        plan.stdout
    );
    assert!(
        plan.stdout
            .contains("Run it with --apply --reason TEXT --key KEY_FILE"),
        "{}",
        plan.stdout
    );
    assert_eq!(world.hub.entries(), 1);
    // `--apply` without the reason and the key is an error of the arguments.
    let usage = run(
        copy,
        &[
            "purge", &secret, "--remote", "origin", "--apply", "--actor", ACTOR,
        ],
    );
    assert_eq!(usage.code, 2, "{}", usage.stderr);
    assert!(usage.stderr.contains("--reason"), "{}", usage.stderr);
    // An agent is refused before anything is sent.
    let agent = run(
        copy,
        &[
            "purge",
            &secret,
            "--remote",
            "origin",
            "--apply",
            "--reason",
            "a key was committed",
            "--key",
            &world.key,
            "--actor",
            "agent bot model=m session=s sponsor=daniel",
        ],
    );
    assert_eq!(agent.code, 1, "{}", agent.stderr);
    assert!(
        agent.stderr.contains("an agent may not purge"),
        "{}",
        agent.stderr
    );
    assert_eq!(world.hub.entries(), 1);

    let purged = run(
        copy,
        &[
            "purge",
            &secret,
            "--remote",
            "origin",
            "--apply",
            "--reason",
            "a key was committed",
            "--key",
            &world.key,
            "--actor",
            ACTOR,
        ],
    );

    assert_eq!(purged.code, 0, "{}", purged.stderr);
    assert!(
        purged.stdout.starts_with(&format!(
            "Purged blob {secret} on `origin` as record entry 2, with the purge statement b3:"
        )),
        "{}",
        purged.stdout
    );
    assert!(
        purged.stdout.contains("Purged this clone of blob"),
        "{}",
        purged.stdout
    );
    assert!(purged.stdout.contains("replace it"), "{}", purged.stdout);
    // The hub and the clone hold the same rewritten `main`.
    let new = world.hub.branch("main").unwrap();
    assert_ne!(new, old);
    assert_eq!(branch_commit(copy, "main"), new);
    assert_eq!(world.hub.entries(), 2);
    // The blob is gone, so the same call refuses and changes nothing.
    let again = run(
        copy,
        &["purge", &secret, "--remote", "origin", "--actor", ACTOR],
    );
    assert_eq!(again.code, 1, "{}", again.stderr);
}

// Another clone follows the purge of the hub, `purge --follow` (STEMMA-390).

#[test]
fn another_clone_follows_the_purge_of_the_hub_with_purge_follow() {
    let Some(world) = World::new() else { return };
    let other = world.clone_as("other");
    let secret = blob_of("hello\n");
    let purged = run(
        &world.copy,
        &[
            "purge",
            &secret,
            "--remote",
            "origin",
            "--apply",
            "--reason",
            "a key was committed",
            "--key",
            &world.key,
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(purged.code, 0, "{}", purged.stderr);
    let new = world.hub.branch("main").unwrap();
    let old = branch_commit(&other, "main");
    assert_ne!(old, new);
    ok(&other, &["fetch", "--actor", ACTOR, "origin"]);

    // The plan writes nothing.
    let entries = operations(&other).len();
    let plan = run(&other, &["purge", "--follow", "origin", "--actor", ACTOR]);

    assert_eq!(plan.code, 0, "{}", plan.stderr);
    let lines: Vec<&str> = plan.stdout.lines().collect();
    assert_eq!(
        lines[0],
        "Would follow the purges of `main` on origin; nothing is written"
    );
    assert!(
        lines.contains(&format!("    purge {old} -> {new} by human daniel").as_str()),
        "{}",
        plan.stdout
    );
    assert!(
        lines.contains(&format!("    rewrite {old} -> {new} (the new tip of the purge)").as_str()),
        "{}",
        plan.stdout
    );
    assert!(
        lines.contains(&format!("    blob {secret}").as_str()),
        "{}",
        plan.stdout
    );
    assert_eq!(
        lines.last(),
        Some(
            &"Run it with --follow origin --apply; one purge takes every blob, and a purge \
              cannot be undone"
        )
    );
    assert_eq!(branch_commit(&other, "main"), old, "nothing is written");
    assert_eq!(operations(&other).len(), entries);

    let followed = run(
        &other,
        &["purge", "--follow", "origin", "--apply", "--actor", ACTOR],
    );

    assert_eq!(followed.code, 0, "{}", followed.stderr);
    assert!(
        followed
            .stdout
            .starts_with("Followed the purges of `main` on origin: purged 1 blob\n"),
        "{}",
        followed.stdout
    );
    assert!(
        followed.stdout.contains(&format!("Purged blob {secret}")),
        "{}",
        followed.stdout
    );
    assert_eq!(
        branch_commit(&other, "main"),
        new,
        "the same commits as the hub"
    );
    // The entries `fetch` are stubs now: there is no purge left to follow.
    let again = run(&other, &["purge", "--follow", "origin", "--actor", ACTOR]);
    assert_eq!(again.code, 1, "{}", again.stderr);
    assert!(
        again
            .stderr
            .contains("no fetch from `origin` recorded a purge"),
        "{}",
        again.stderr
    );
}
