//! Process tests of `remote`, `clone`, and `fetch` (STEMMA-305) against a local fixture: a
//! repository made by the program, served over HTTP on a loopback socket by the answering side of
//! the core (`stemma_core::serve::Answering`). The fixture is written for these tests with the
//! standard library and names no hub; the end-to-end tests against a real hub live in stemma-hub
//! (ADR-022).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use common::{ok, operations, repository, run, run_failing, track_ok, write, Dir, ACTOR};
use stemma_core::protocol::record::{HubAddress, HubKeys};
use stemma_core::protocol::sign_in::{Challenge, Nonce, Token, TokenAnswer};
use stemma_core::protocol::{ErrorMessage, FetchRequest, FormerKeys, RepositoryId};
use stemma_core::repository::Repository;
use stemma_core::serve::{Answering, ListFacts};
use stemma_core::signature::PublicKey;
use stemma_core::transport::{OtherSide, Refusal};

/// Two Ed25519 public keys, made for tests; nobody here holds their private halves.
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIjwWEZ4603dDnTO8ilPzaYzYG5PnbKb6TxOzauTQ9du";
const OTHER_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMt6BisKCOOMdkWowXYqXUrS1zKF4aE6QenzZ1SSB/Md";

const MESSAGE: &str = "application/vnd.stemma.message";
const ERROR: &str = "application/vnd.stemma.error";

/// What the fixture answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The answers of the answering side.
    Serve,
    /// 503 with `Retry-After: 7` to every request.
    Busy,
    /// 301 to another address.
    Redirect,
    /// 404 with the error `not-readable`.
    NotReadable,
    /// The answers of [`Mode::Serve`], but 404 with the error `unknown-want` for the first
    /// `want` of a fetch request, as for a reference that moved after the list was read.
    UnknownWant,
    // The rename of a repository (ADR-027, STEMMA-329).
    /// 404 with the error `renamed`, which names `ns/project-2` ([`RENAMED_TO`]).
    Renamed,
    // A refused sign-in (ADR-024).
    /// 401 with `WWW-Authenticate: Bearer` and without a body to every request, also to the
    /// request for a challenge.
    Unauthorized,
    /// A challenge for the request `challenge`, and 401 as in [`Mode::Unauthorized`] for every
    /// other request: the hub refuses the signed challenge.
    RefuseSignIn,
    /// A challenge and a token for the two requests of a sign-in, and 401 as in
    /// [`Mode::Unauthorized`] for every other request: the hub does not accept the token that
    /// it issued.
    DropToken,
    // The rules of a namespace that cannot be told (ADR-027, STEMMA-370).
    /// The answers of [`Mode::Serve`], but 409 with the error `refused` and
    /// `update namespace-rules` ([`NAMESPACE_RULES`]) for a statement.
    NamespaceRules,
}

/// The reason of the refusal that the fixture answers in [`Mode::NamespaceRules`].
const NAMESPACE_RULES: &str =
    "the tip of `main` of the namespace repository has no .stemma-namespace-policy";

/// The new name that the fixture answers in [`Mode::Renamed`].
const RENAMED_TO: &str = "ns/project-2";

struct State {
    key: &'static str,
    mode: Mode,
}

/// A repository with one commit on `main`, served at `http://127.0.0.1:<port>/ns/<name>`.
struct Hub {
    dir: Dir,
    address: String,
    state: Arc<Mutex<State>>,
}

impl Hub {
    fn start() -> Self {
        Self::start_on("main")
    }

    /// A hub whose one commit is on the branch `branch`.
    fn start_on(branch: &str) -> Self {
        let dir = Dir::new();
        ok(
            dir.path(),
            &["init", "--actor", ACTOR, "--initial-branch", branch],
        );
        write(dir.path(), "file.txt", "hello\n");
        track_ok(dir.path(), "file.txt");
        ok(dir.path(), &["commit", "--actor", ACTOR, "-m", "first"]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        let address = format!("{hub}/ns/project");
        let state = Arc::new(Mutex::new(State {
            key: KEY,
            mode: Mode::Serve,
        }));
        let served: PathBuf = dir.path().to_path_buf();
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (key, mode) = {
                    let state = shared.lock().unwrap();
                    (state.key, state.mode)
                };
                let _ = answer(stream, &served, &hub, key, mode);
            }
        });
        Self {
            dir,
            address,
            state,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn set(&self, key: &'static str, mode: Mode) {
        let mut state = self.state.lock().unwrap();
        state.key = key;
        state.mode = mode;
    }

    /// A commit on `main` of the hub.
    fn commit(&self, text: &str) {
        write(self.path(), "file.txt", text);
        ok(self.path(), &["commit", "--actor", ACTOR, "-m", text]);
    }
}

/// Reads one request and answers it, then closes the connection.
fn answer(
    stream: TcpStream,
    served: &Path,
    hub: &str,
    key: &str,
    mode: Mode,
) -> std::io::Result<()> {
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
    // The fixture accepts no statement (STEMMA-326 maps the requests to HTTP): it closes the
    // connection without an answer, a failure of the carrier, so that a submission does not
    // finish. It holds no statement and no record, so it answers the two reading requests of a
    // fetch with nothing (STEMMA-325).
    if matches!(mode, Mode::Serve) && path.ends_with("/statements") {
        return Ok(());
    }
    // A hub that cannot tell the rules of the namespace of the repository answers a statement
    // with 409 (ADR-023, "Mapping to HTTP"; STEMMA-370). A real hub answers the list of
    // references so as well; the fixture serves the list, so that the statement reaches the
    // hub, as when the rules break after the list was read.
    let rules_untold =
        matches!(mode, Mode::NamespaceRules) && method == "POST" && path.ends_with("/statements");
    let (status, extra, kind, bytes): (&str, String, &str, Vec<u8>) = match mode {
        Mode::Busy => (
            "503 Service Unavailable",
            "Retry-After: 7\r\n".into(),
            "",
            Vec::new(),
        ),
        Mode::Redirect => (
            "301 Moved Permanently",
            "Location: https://elsewhere.example/ns/project\r\n".into(),
            "",
            Vec::new(),
        ),
        Mode::NotReadable => (
            "404 Not Found",
            String::new(),
            ERROR,
            ErrorMessage::NotReadable.encode(),
        ),
        Mode::UnknownWant if path.ends_with("/fetch") => {
            let request = FetchRequest::parse(&body).unwrap();
            let want = *request.want().iter().next().unwrap();
            (
                "404 Not Found",
                String::new(),
                ERROR,
                ErrorMessage::UnknownWant(want).encode(),
            )
        }
        Mode::UnknownWant => serve(served, key, &method, &path, &body),
        // The rules of a namespace that cannot be told (STEMMA-370).
        Mode::NamespaceRules if rules_untold => (
            "409 Conflict",
            String::new(),
            ERROR,
            format!("stemma-protocol 1\nerror refused\nupdate namespace-rules {NAMESPACE_RULES}\n")
                .into_bytes(),
        ),
        Mode::NamespaceRules => serve(served, key, &method, &path, &body),
        // The rename of a repository (STEMMA-329).
        Mode::Renamed => (
            "404 Not Found",
            String::new(),
            ERROR,
            format!("stemma-protocol 1\nerror renamed\nname {RENAMED_TO}\n").into_bytes(),
        ),
        // A refused sign-in (ADR-024).
        Mode::RefuseSignIn | Mode::DropToken if path.ends_with("/challenge") => {
            let hub = HubAddress::try_new(hub.to_owned()).unwrap();
            let nonce = Nonce::try_new([7; 16]).unwrap();
            (
                "200 OK",
                String::new(),
                MESSAGE,
                Challenge::new(hub, nonce).encode(),
            )
        }
        Mode::DropToken if path.ends_with("/token") => {
            let token = Token::try_new("abcdefgh12345678").unwrap();
            let answer = TokenAnswer::new(token, NonZeroU64::new(600).unwrap());
            ("200 OK", String::new(), MESSAGE, answer.encode())
        }
        Mode::Unauthorized | Mode::RefuseSignIn | Mode::DropToken => (
            "401 Unauthorized",
            "WWW-Authenticate: Bearer\r\n".into(),
            "",
            Vec::new(),
        ),
        Mode::Serve => serve(served, key, &method, &path, &body),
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

/// The answer of the answering side of the core to `GET .../refs` and `POST .../fetch`.
fn serve(
    served: &Path,
    key: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> (&'static str, String, &'static str, Vec<u8>) {
    let repository = Repository::open(served).unwrap();
    let keys = HubKeys::try_new(PublicKey::from_openssh(key).unwrap(), FormerKeys::none()).unwrap();
    let id: RepositoryId = "11".repeat(16).parse().unwrap();
    let entry = format!("b3:{}", "a1".repeat(32)).parse().unwrap();
    let facts = ListFacts::new(id, &keys, move |_| Some(entry));
    let side = Answering::new(&repository, facts);
    let result = match (method, path.rsplit('/').next()) {
        ("GET", Some("refs")) => side.refs().map(|list| list.encode()),
        ("POST", Some("fetch")) => {
            let request = FetchRequest::parse(body).unwrap();
            let mut stream = Vec::new();
            side.fetch(&request, &mut stream).map(|()| stream)
        }
        ("POST", Some("range")) => Ok(Vec::new()),
        _ => return ("404 Not Found", String::new(), "", Vec::new()),
    };
    match result {
        Ok(bytes) => ("200 OK", String::new(), MESSAGE, bytes),
        // A `want` that no reference reaches travels with 404 (ADR-023, "Mapping to HTTP").
        Err(Refusal::Error(message @ ErrorMessage::UnknownWant(_))) => {
            ("404 Not Found", String::new(), ERROR, message.encode())
        }
        Err(Refusal::Error(message)) => ("400 Bad Request", String::new(), ERROR, message.encode()),
        Err(_) => ("500 Internal Server Error", String::new(), "", Vec::new()),
    }
}

fn fingerprint(key: &str) -> String {
    PublicKey::from_openssh(key)
        .unwrap()
        .fingerprint()
        .to_string()
}

#[test]
fn a_clone_pins_the_key_fetches_and_makes_main_at_the_remote_reference() {
    let hub = Hub::start();
    let place = Dir::new();
    let result = run(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    // The progress shows on a terminal alone (STEMMA-502): a pipe sees none.
    assert_eq!(result.stderr, "");
    assert!(
        result.stdout.contains(&fingerprint(KEY)),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains("The branch `main` starts at `remotes/origin/heads/main`."),
        "{}",
        result.stdout
    );
    let copy = place.path().join("copy");
    // The files of `main` are checked out, and `main` stands where the hub has it.
    assert_eq!(
        std::fs::read_to_string(copy.join("file.txt")).unwrap(),
        "hello\n"
    );
    let branches = ok(&copy, &["branch"]).stdout;
    assert!(branches.contains("main"), "{branches}");
    let list = ok(&copy, &["remote", "list"]).stdout;
    assert_eq!(
        list,
        format!("origin {} {}\n", hub.address, fingerprint(KEY))
    );
    // The entries: `init`, `fetch`, and the switch to `main`.
    let entries = operations(&copy);
    assert!(entries
        .iter()
        .any(|entry| entry.contains("\"operation\":\"fetch\"")));
}

#[test]
fn a_clone_refuses_an_unexpected_key_and_makes_nothing() {
    let hub = Hub::start();
    let place = Dir::new();
    let result = run(
        place.path(),
        &[
            "clone",
            "--actor",
            ACTOR,
            "--expect-key",
            &fingerprint(OTHER_KEY),
            &hub.address,
            "copy",
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(result.stderr.contains("was expected"), "{}", result.stderr);
    assert!(!place.path().join("copy").exists());
    // The expected key is taken, and the output says so.
    let result = run(
        place.path(),
        &[
            "clone",
            "--actor",
            ACTOR,
            "--expect-key",
            &fingerprint(KEY),
            "--json",
            &hub.address,
            "copy",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.starts_with("{\"schema\":1,"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("\"expected\":true"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("\"branch\":\"main\""),
        "{}",
        result.stdout
    );
}

#[test]
fn remote_add_fetch_and_remove_write_their_entries_and_move_no_local_branch() {
    let hub = Hub::start();
    let local = repository();
    let added = run(
        local.path(),
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "--json",
            "origin",
            &hub.address,
        ],
    );
    assert_eq!(added.code, 0, "{}", added.stderr);
    assert!(
        added
            .stdout
            .contains(&format!("\"fingerprint\":\"{}\"", fingerprint(KEY))),
        "{}",
        added.stdout
    );
    assert!(operations(local.path())[0].contains("\"operation\":\"remote-add\""));
    // A second remote of that name is refused.
    let again = run(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("exists already"), "{}", again.stderr);

    let fetched = ok(local.path(), &["fetch", "--actor", ACTOR]);
    // The progress shows on a terminal alone (STEMMA-502): a pipe sees none.
    assert_eq!(fetched.stderr, "");
    assert!(
        fetched.stdout.contains("remotes/origin/heads/main  new at"),
        "{}",
        fetched.stdout
    );
    // Nothing new: no entry.
    let count = operations(local.path()).len();
    let nothing = ok(local.path(), &["fetch", "--actor", ACTOR, "origin"]);
    assert_eq!(nothing.stdout, "Nothing new from `origin`.\n");
    assert_eq!(operations(local.path()).len(), count);
    // A new commit on the hub moves the remote reference, and no local branch.
    hub.commit("second\n");
    let json = ok(local.path(), &["fetch", "--actor", ACTOR, "--json"]).stdout;
    assert!(
        json.contains("\"name\":\"remotes/origin/heads/main\""),
        "{json}"
    );
    assert!(!ok(local.path(), &["branch"]).stdout.contains("main"));
    // The remote reference is a revision that a local branch can start at.
    ok(
        local.path(),
        &[
            "switch",
            "--actor",
            ACTOR,
            "-c",
            "work",
            "remotes/origin/heads/main",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(local.path().join("file.txt")).unwrap(),
        "second\n"
    );

    let removed = ok(
        local.path(),
        &["remote", "remove", "--actor", ACTOR, "origin"],
    );
    assert_eq!(
        removed.stdout,
        "Removed the remote `origin` and its 1 remote reference.\n"
    );
    let entry = &operations(local.path())[0];
    assert!(entry.contains("\"operation\":\"remote-remove\""), "{entry}");
    assert!(
        entry.contains("\"name\":\"remotes/origin/heads/main\""),
        "{entry}"
    );
    assert_eq!(ok(local.path(), &["remote", "list"]).stdout, "");
    let gone = run(local.path(), &["fetch", "--actor", ACTOR]);
    assert_eq!(gone.code, 1);
    assert!(
        gone.stderr.contains("there is no remote `origin`"),
        "{}",
        gone.stderr
    );
    // `op restore` does not undo the removal.
    let number = entry
        .split("\"number\":")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .unwrap();
    let restore = run(local.path(), &["op", "restore", "--actor", ACTOR, number]);
    assert_eq!(restore.code, 1, "{}", restore.stderr);
    assert!(
        restore.stderr.contains("adds or removes a remote"),
        "{}",
        restore.stderr
    );
}

#[test]
fn a_changed_key_of_the_hub_is_refused_until_a_human_pins_it_again() {
    let hub = Hub::start();
    let local = repository();
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    hub.set(OTHER_KEY, Mode::Serve);
    let refused = run(local.path(), &["fetch", "--actor", ACTOR]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains(&format!(
            "stemma remote pin origin --expect-key {}",
            fingerprint(OTHER_KEY)
        )),
        "{}",
        refused.stderr
    );
    // A wrong fingerprint pins nothing; an agent may not pin; the human with the fingerprint does.
    let wrong = run(
        local.path(),
        &[
            "remote",
            "pin",
            "--actor",
            ACTOR,
            "--expect-key",
            &fingerprint(KEY),
            "origin",
        ],
    );
    assert_eq!(wrong.code, 1, "{}", wrong.stderr);
    let agent = run(
        local.path(),
        &[
            "remote",
            "pin",
            "--actor",
            "agent a1 model=m session=s1 sponsor=daniel",
            "--expect-key",
            &fingerprint(OTHER_KEY),
            "origin",
        ],
    );
    assert_eq!(agent.code, 1, "{}", agent.stderr);
    let pinned = ok(
        local.path(),
        &[
            "remote",
            "pin",
            "--actor",
            ACTOR,
            "--expect-key",
            &fingerprint(OTHER_KEY),
            "origin",
        ],
    );
    assert!(
        pinned.stdout.starts_with("Pinned the key"),
        "{}",
        pinned.stdout
    );
    ok(local.path(), &["fetch", "--actor", ACTOR]);
}

#[test]
fn a_busy_hub_is_code_6_and_a_redirect_and_a_missing_repository_are_named() {
    let hub = Hub::start();
    let local = repository();
    hub.set(KEY, Mode::Busy);
    let busy = run(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    assert_eq!(busy.code, 6, "{}", busy.stderr);
    assert!(
        busy.stderr.contains("retry after 7 s") && busy.stderr.contains("a later call can succeed"),
        "{}",
        busy.stderr
    );

    hub.set(KEY, Mode::Redirect);
    let redirect = run(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    assert_eq!(redirect.code, 1, "{}", redirect.stderr);
    assert!(
        redirect
            .stderr
            .contains("redirect to `https://elsewhere.example/ns/project`"),
        "{}",
        redirect.stderr
    );

    hub.set(KEY, Mode::NotReadable);
    let missing = run(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    assert_eq!(missing.code, 1, "{}", missing.stderr);
    assert!(
        missing
            .stderr
            .contains("the repository does not exist or may not be read with this sign-in"),
        "{}",
        missing.stderr
    );
    // Nothing was written by any of them.
    assert_eq!(ok(local.path(), &["remote", "list"]).stdout, "");
    assert_eq!(operations(local.path()).len(), 1);
}

// The rename of a repository (ADR-027, STEMMA-329).
/// The old name of a renamed repository: `remote add`, `fetch`, `remote pin` and `clone` name the
/// new address, end with the code of a refusal, and change no configuration.
#[test]
fn a_renamed_repository_is_named_with_its_new_address_and_nothing_changes() {
    let hub = Hub::start();
    let local = repository();
    let new = hub.address.replace("ns/project", RENAMED_TO);
    let names_new = |stderr: &str| {
        assert!(
            stderr.contains(&format!("its new name is {RENAMED_TO}")) && stderr.contains(&new),
            "{stderr}"
        );
        assert!(!stderr.contains("does not exist"), "{stderr}");
    };

    hub.set(KEY, Mode::Renamed);
    let added = run(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    assert_eq!(added.code, 1, "{}", added.stderr);
    names_new(&added.stderr);
    assert!(
        added.stderr.contains("nothing was written"),
        "{}",
        added.stderr
    );
    assert_eq!(ok(local.path(), &["remote", "list"]).stdout, "");
    assert_eq!(operations(local.path()).len(), 1);

    // A remote added before the rename keeps its address after a fetch and a pinning.
    hub.set(KEY, Mode::Serve);
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    let listed = ok(local.path(), &["remote", "list"]).stdout;
    let entries = operations(local.path()).len();
    hub.set(KEY, Mode::Renamed);
    let fetched = run(local.path(), &["fetch", "--actor", ACTOR]);
    assert_eq!(fetched.code, 1, "{}", fetched.stderr);
    names_new(&fetched.stderr);
    assert!(
        fetched.stderr.contains("stemma remote remove origin"),
        "{}",
        fetched.stderr
    );
    let pinned = run(
        local.path(),
        &[
            "remote",
            "pin",
            "--actor",
            ACTOR,
            "--expect-key",
            &fingerprint(KEY),
            "origin",
        ],
    );
    assert_eq!(pinned.code, 1, "{}", pinned.stderr);
    names_new(&pinned.stderr);
    assert!(
        pinned.stderr.contains("nothing was pinned"),
        "{}",
        pinned.stderr
    );
    assert_eq!(ok(local.path(), &["remote", "list"]).stdout, listed);
    assert_eq!(operations(local.path()).len(), entries);

    let place = Dir::new();
    let cloned = run(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    assert_eq!(cloned.code, 1, "{}", cloned.stderr);
    names_new(&cloned.stderr);
    assert!(
        cloned.stderr.contains("nothing was made"),
        "{}",
        cloned.stderr
    );
    assert!(!place.path().join("copy").exists());
}

/// A fetch whose `want` the hub answers with 404 and `unknown-want` (ADR-023) names the commit,
/// ends with code 6, and does not say that the repository is missing. A clone fetches after it
/// made the repository, so it ends with code 3 and the advice to fetch there.
#[test]
fn a_404_with_unknown_want_is_no_missing_repository() {
    let hub = Hub::start();
    let local = repository();
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    let entries = operations(local.path()).len();
    let moved = |stderr: &str| {
        assert!(
            stderr.contains("no branch and no tag that reaches the wanted commit")
                && stderr.contains("may have moved since its list was read")
                && stderr.contains("a new call reads it again"),
            "{stderr}"
        );
        assert!(!stderr.contains("does not exist"), "{stderr}");
    };

    hub.set(KEY, Mode::UnknownWant);
    let fetched = run(local.path(), &["fetch", "--actor", ACTOR]);
    assert_eq!(fetched.code, 6, "{}", fetched.stderr);
    moved(&fetched.stderr);
    assert_eq!(operations(local.path()).len(), entries);

    let place = Dir::new();
    let cloned = run(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    assert_eq!(cloned.code, 3, "{}", cloned.stderr);
    assert!(
        cloned.stderr.contains("wanted commit") && cloned.stderr.contains("a fetch there goes on"),
        "{}",
        cloned.stderr
    );
    assert!(
        !cloned.stderr.contains("does not exist"),
        "{}",
        cloned.stderr
    );

    // The next fetch reads the list again and succeeds.
    hub.set(KEY, Mode::Serve);
    ok(local.path(), &["fetch", "--actor", ACTOR]);
}

#[test]
fn the_arguments_of_the_network_commands_are_checked_by_the_parser() {
    let local = repository();
    for args in [
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "origin",
            "https://hub.example/project",
        ][..],
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "a/b",
            "https://hub.example/ns/project",
        ],
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "--expect-key",
            "MD5:00",
            "origin",
            "https://hub.example/ns/project",
        ],
        &["remote", "pin", "--actor", ACTOR, "origin"],
    ] {
        let result = run(local.path(), args);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
    }
    // `http://` towards another host than a loopback address is refused before any request.
    let plain = run(
        local.path(),
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "origin",
            "http://hub.example/ns/project",
        ],
    );
    assert_eq!(plain.code, 1, "{}", plain.stderr);
    assert!(plain.stderr.contains("loopback"), "{}", plain.stderr);
    // A remote that asks for a sign-in needs a key.
    let sign_in = run(
        local.path(),
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "--sign-in",
            "origin",
            "https://hub.example/ns/project",
        ],
    );
    assert_eq!(sign_in.code, 1, "{}", sign_in.stderr);
    assert!(
        sign_in.stderr.contains("--key KEY_FILE"),
        "{}",
        sign_in.stderr
    );
}

#[test]
fn after_a_fetch_a_rebase_on_the_remote_reference_brings_main_along() {
    let hub = Hub::start();
    let place = Dir::new();
    ok(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    let copy = place.path().join("copy");
    hub.commit("second\n");
    ok(&copy, &["fetch", "--actor", ACTOR]);
    // The fetch moved no local branch: the files are those of the first commit.
    assert_eq!(
        std::fs::read_to_string(copy.join("file.txt")).unwrap(),
        "hello\n"
    );
    ok(
        &copy,
        &["rebase", "--actor", ACTOR, "remotes/origin/heads/main"],
    );
    assert_eq!(
        std::fs::read_to_string(copy.join("file.txt")).unwrap(),
        "second\n"
    );
}

#[test]
fn a_clone_of_a_hub_without_main_makes_no_local_branch() {
    let hub = Hub::start_on("dev");
    let place = Dir::new();
    let result = ok(
        place.path(),
        &["clone", "--actor", ACTOR, "--json", &hub.address, "copy"],
    );
    assert!(
        result.stdout.contains("\"branch\":null"),
        "{}",
        result.stdout
    );
    let copy = place.path().join("copy");
    assert!(!ok(&copy, &["branch"]).stdout.contains("main"));
    let text = ok(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "again"],
    );
    assert!(
        text.stdout
            .contains("The hub has no `main`, so no local branch is made."),
        "{}",
        text.stdout
    );
}

#[test]
fn a_clone_into_an_existing_repository_is_refused_and_changes_nothing() {
    let hub = Hub::start();
    let place = repository();
    let before = operations(place.path());
    let result = run(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "."],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert_eq!(operations(place.path()), before);
    assert_eq!(ok(place.path(), &["remote", "list"]).stdout, "");
}

#[test]
fn a_clone_into_a_directory_that_is_not_empty_is_refused_and_leaves_it_alone() {
    let hub = Hub::start();
    let place = Dir::new();
    write(place.path(), "copy/notes.txt", "mine\n");
    let result = run(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("is not an empty directory"),
        "{}",
        result.stderr
    );
    assert!(!place.path().join("copy/.stemma").exists());
    let notes = std::fs::read_to_string(place.path().join("copy/notes.txt")).unwrap();
    assert_eq!(notes, "mine\n");
    // An empty directory is taken.
    std::fs::create_dir(place.path().join("empty")).unwrap();
    ok(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "empty"],
    );
    assert!(place.path().join("empty/.stemma").exists());
}

#[test]
fn a_clone_whose_directory_cannot_be_flushed_is_code_3_and_names_the_way_back() {
    let hub = Hub::start();
    let place = Dir::new();
    // An empty directory is taken, and it exists, so only the last flush of `init` meets it.
    let copy = place.path().join("copy");
    std::fs::create_dir(&copy).unwrap();
    let args = ["clone", "--actor", ACTOR, &hub.address, "copy"];
    let failed = run_failing(place.path(), &args, &[("read", &copy)]);
    assert_eq!(failed.code, 3, "{}", failed.stderr);
    assert!(
        failed.stderr.contains("flushing that directory failed")
            && failed
                .stderr
                .contains("remove the directory and clone again"),
        "{}",
        failed.stderr
    );
    assert!(
        !failed.stderr.contains("nothing was made"),
        "{}",
        failed.stderr
    );
    assert!(copy.join(".stemma").exists());
    let names: Vec<_> = std::fs::read_dir(&copy)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [".stemma"], "no temporary directory stays");
    assert_eq!(ok(&copy, &["remote", "list"]).stdout, "");
    // A second call refuses the directory; once it is removed, the clone goes through.
    let refused = run(place.path(), &args);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    std::fs::remove_dir_all(&copy).unwrap();
    ok(place.path(), &args);
    assert!(ok(&copy, &["remote", "list"]).stdout.starts_with("origin "));
}

#[test]
fn a_fetch_whose_journal_stays_writes_its_result_and_ends_with_code_3() {
    let hub = Hub::start();
    let place = Dir::new();
    ok(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    let copy = place.path().join("copy");
    let metadata = copy.join(".stemma");
    for json in [true, false] {
        hub.commit(if json { "second\n" } else { "third\n" });
        let before = operations(&copy).len();
        // The journal `fetch-pending` lies directly in `.stemma`, and the flush of that directory
        // after its removal is the last step of the fetch. A journal that is there already is
        // not flushed when it is opened, so the rule denies that last step and nothing before it.
        std::fs::write(metadata.join("fetch-pending"), "stemma-fetch 1\n").unwrap();
        let mut args = vec!["fetch", "--actor", ACTOR];
        if json {
            args.push("--json");
        }
        let failed = run_failing(&copy, &args, &[("read", &metadata)]);
        assert_eq!(failed.code, 3, "{}", failed.stderr);
        // The rule met the last step, the flush after the journal was removed.
        assert!(
            failed
                .stderr
                .contains("the fetch has happened, but its journal `fetch-pending` stayed")
                && failed.stderr.contains("could not flush the directory")
                && failed.stderr.contains("the next fetch reads it"),
            "{}",
            failed.stderr
        );
        // The result comes first: one JSON object, or the text, with the moved reference.
        if json {
            assert_eq!(failed.stdout.lines().count(), 1, "{}", failed.stdout);
            assert!(
                failed.stdout.starts_with("{\"schema\":")
                    && failed
                        .stdout
                        .contains("\"name\":\"remotes/origin/heads/main\""),
                "{}",
                failed.stdout
            );
        } else {
            assert!(
                failed
                    .stdout
                    .starts_with("Fetched from `origin`: 1 remote reference"),
                "{}",
                failed.stdout
            );
        }
        // The entry is written, and the next fetch finds nothing new.
        assert_eq!(operations(&copy).len(), before + 1);
        let nothing = ok(&copy, &["fetch", "--actor", ACTOR]);
        assert_eq!(nothing.stdout, "Nothing new from `origin`.\n");
        assert!(!metadata.join("fetch-pending").exists());
    }
}

#[test]
fn a_clone_whose_branch_main_cannot_be_made_writes_its_result_and_ends_with_code_3() {
    let hub = Hub::start();
    // A file in a directory: the checkout of `main` makes the directory and a name in it, which
    // the rule denies; the clone itself writes nothing there.
    write(hub.dir.path(), "sub/file.txt", "below\n");
    track_ok(hub.dir.path(), "sub/file.txt");
    ok(hub.dir.path(), &["commit", "--actor", ACTOR, "-m", "sub"]);
    let place = Dir::new();
    for json in [true, false] {
        let name = if json { "json" } else { "text" };
        let copy = place.path().join(name);
        let mut args = vec!["clone", "--actor", ACTOR];
        if json {
            args.push("--json");
        }
        args.extend([hub.address.as_str(), name]);
        let failed = run_failing(place.path(), &args, &[("write", &copy.join("sub"))]);
        assert_eq!(failed.code, 3, "{}", failed.stderr);
        assert!(
            failed.stderr.contains(&format!(
                "the clone in `{name}` is made, but the branch `main` could not be made at \
                 `remotes/origin/heads/main`"
            )) && failed
                .stderr
                .contains("run `switch -c main remotes/origin/heads/main` there"),
            "{}",
            failed.stderr
        );
        if json {
            assert_eq!(failed.stdout.lines().count(), 1, "{}", failed.stdout);
            assert!(
                failed.stdout.contains(&format!(
                    "\"fingerprint\":\"{}\",\"expected\":false,\"references\":1",
                    fingerprint(KEY)
                )) && failed.stdout.ends_with("\"branch\":null}\n"),
                "{}",
                failed.stdout
            );
        } else {
            assert!(
                failed
                    .stdout
                    .starts_with(&format!("Cloned {} into `{name}`", hub.address))
                    && failed.stdout.contains(&fingerprint(KEY))
                    && !failed.stdout.contains("The hub has no `main`"),
                "{}",
                failed.stdout
            );
        }
        // The clone is there with its remote; the way back that the error names finishes it.
        assert!(ok(&copy, &["remote", "list"]).stdout.starts_with("origin "));
        ok(
            &copy,
            &[
                "switch",
                "--actor",
                ACTOR,
                "-c",
                "main",
                "remotes/origin/heads/main",
            ],
        );
        assert_eq!(
            std::fs::read_to_string(copy.join("sub/file.txt")).unwrap(),
            "below\n"
        );
    }
}

#[test]
fn a_taken_name_is_refused_before_the_hub_is_asked_for_a_sign_in() {
    let hub = Hub::start();
    let local = repository();
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    let before = operations(local.path());
    let result = run(
        local.path(),
        &[
            "remote",
            "add",
            "--actor",
            ACTOR,
            "--sign-in",
            "origin",
            &hub.address,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("the remote `origin` exists already"),
        "{}",
        result.stderr
    );
    assert_eq!(operations(local.path()), before);
}

#[test]
fn a_fetch_from_a_remote_that_asks_for_a_sign_in_needs_a_key() {
    let hub = Hub::start();
    let local = repository();
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    let config = local.path().join(".stemma/remotes/origin");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("sign-in no\n"), "{text}");
    std::fs::write(&config, text.replace("sign-in no\n", "sign-in yes\n")).unwrap();
    let before = operations(local.path());
    let result = run(local.path(), &["fetch", "--actor", ACTOR]);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("--key KEY_FILE"),
        "{}",
        result.stderr
    );
    assert_eq!(operations(local.path()), before);
}

// A refused sign-in (ADR-024).
/// A 401 says what is missing: a remote without a sign-in is told to add one; a remote that signs
/// in is told that the hub refused the sign-in (code 6, a new one can succeed), that the hub
/// refused the request for a challenge, or that it no longer accepts the token (code 6). None of
/// them is told to add the sign-in that it has, and none writes an entry.
#[test]
fn a_401_names_a_missing_sign_in_a_refused_one_and_a_dropped_token_apart() {
    let hub = Hub::start();
    let local = repository();
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    hub.set(KEY, Mode::Unauthorized);
    let before = operations(local.path());
    let missing = run(local.path(), &["fetch", "--actor", ACTOR]);
    assert_eq!(missing.code, 1, "{}", missing.stderr);
    assert!(
        missing.stderr.contains(
            "the hub asks for a sign-in: add the remote with `--sign-in` and pass `--key KEY_FILE`"
        ),
        "{}",
        missing.stderr
    );

    let keys = Dir::new();
    let Some(key) = generate_key(keys.path(), "daniel") else {
        return;
    };
    let config = local.path().join(".stemma/remotes/origin");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("sign-in no\n"), "{text}");
    std::fs::write(&config, text.replace("sign-in no\n", "sign-in yes\n")).unwrap();
    let cases = [
        (
            Mode::Unauthorized,
            1,
            "the hub refused the request for a challenge, before a key was sent",
        ),
        (
            Mode::RefuseSignIn,
            6,
            "the hub refused the sign-in, and a new sign-in can succeed",
        ),
        (
            Mode::DropToken,
            6,
            "the hub no longer accepts the token of the sign-in, and a new call signs in again",
        ),
    ];
    for (mode, code, advice) in cases {
        hub.set(KEY, mode);
        let result = run(local.path(), &["fetch", "--actor", ACTOR, "--key", &key]);
        assert_eq!(result.code, code, "{mode:?}: {}", result.stderr);
        assert!(
            result.stderr.contains(advice) && !result.stderr.contains("--sign-in"),
            "{mode:?}: {}",
            result.stderr
        );
        assert_eq!(operations(local.path()), before, "{mode:?}");
    }
}

#[test]
fn the_json_forms_of_list_remove_and_pin_name_their_fields() {
    let hub = Hub::start();
    let local = repository();
    ok(
        local.path(),
        &["remote", "add", "--actor", ACTOR, "origin", &hub.address],
    );
    let list = ok(local.path(), &["remote", "list", "--json"]).stdout;
    assert_eq!(
        list,
        format!(
            "{{\"schema\":1,\"remote\":\"origin\",\"address\":\"{}\",\
             \"repository\":\"{}\",\"fingerprint\":\"{}\",\"ca_file\":null,\
             \"sign_in\":false}}\n",
            hub.address,
            "11".repeat(16),
            fingerprint(KEY)
        )
    );
    // Pinning the key that is pinned already writes no entry.
    let count = operations(local.path()).len();
    let pin = ok(
        local.path(),
        &[
            "remote",
            "pin",
            "--actor",
            ACTOR,
            "--json",
            "--expect-key",
            &fingerprint(KEY),
            "origin",
        ],
    )
    .stdout;
    assert_eq!(
        pin,
        format!(
            "{{\"schema\":1,\"remote\":\"origin\",\"fingerprint\":\"{}\",\"entry\":null}}\n",
            fingerprint(KEY)
        )
    );
    assert_eq!(operations(local.path()).len(), count);
    let removed = ok(
        local.path(),
        &["remote", "remove", "--actor", ACTOR, "--json", "origin"],
    )
    .stdout;
    assert_eq!(
        removed,
        format!(
            "{{\"schema\":1,\"remote\":\"origin\",\"references\":0,\"entry\":{}}}\n",
            count + 1
        )
    );
}

#[test]
fn a_configuration_that_cannot_be_written_after_its_entry_is_code_3_and_a_repeat_finishes() {
    let hub = Hub::start();
    let local = repository();
    let remotes = local.path().join(".stemma/remotes");
    std::fs::create_dir_all(&remotes).unwrap();
    let args = ["remote", "add", "--actor", ACTOR, "origin", &hub.address];
    let failed = run_failing(local.path(), &args, &[("write", &remotes)]);
    assert_eq!(failed.code, 3, "{}", failed.stderr);
    assert!(
        failed.stderr.contains("run the command again"),
        "{}",
        failed.stderr
    );
    assert!(operations(local.path())[0].contains("\"operation\":\"remote-add\""));
    assert_eq!(ok(local.path(), &["remote", "list"]).stdout, "");
    ok(local.path(), &args);
    ok(local.path(), &["fetch", "--actor", ACTOR]);
    // The removal deletes the references and then fails on the configuration.
    let args = ["remote", "remove", "--actor", ACTOR, "origin"];
    let failed = run_failing(local.path(), &args, &[("write", &remotes)]);
    assert_eq!(failed.code, 3, "{}", failed.stderr);
    assert!(ok(local.path(), &["remote", "list"])
        .stdout
        .starts_with("origin "));
    let removed = ok(local.path(), &args);
    assert_eq!(
        removed.stdout,
        "Removed the remote `origin` and its 0 remote references.\n"
    );
    assert_eq!(ok(local.path(), &["remote", "list"]).stdout, "");
    ok(local.path(), &["op", "verify"]);
}

// The statements of a pull request on a hub (STEMMA-312). The fixture accepts no statement: it
// closes the connection without an answer, so a submission here does not finish, and the tests
// of the submission itself run against the transport in memory in the core. It answers the
// reading requests with nothing (STEMMA-325).

/// A clone of the hub with the branch `feat` one commit ahead of `main`.
fn clone_with_feature(hub: &Hub, place: &Dir) -> PathBuf {
    ok(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    let copy = place.path().join("copy");
    ok(&copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(&copy, &["switch", "--actor", ACTOR, "feat"]);
    write(&copy, "feature.txt", "feature\n");
    track_ok(&copy, "feature.txt");
    ok(&copy, &["commit", "--actor", ACTOR, "-m", "feature"]);
    copy
}

/// The number in this clone of the only pull request, as `pr list` shows it.
fn listed_number(copy: &Path) -> String {
    let listed = ok(copy, &["pr", "list"]).stdout;
    listed.split_whitespace().next().unwrap().to_owned()
}

/// The digits of the name that `pr list` shows for the only pull request.
fn listed_id(copy: &Path) -> String {
    let listed = ok(copy, &["pr", "list"]).stdout;
    listed
        .split(" id ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("{listed}"))
        .to_owned()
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

/// A clone of the hub as [`clone_with_feature`] makes it, in the enforcing mode, with the
/// identities `human daniel` (owner) and `human mia`, so that its statements are signed, as a
/// hub accepts them only: the clone and the private keys of daniel and of mia. `None` without
/// `ssh-keygen`.
fn signed_clone_with_feature(
    hub: &Hub,
    place: &Dir,
    keys: &Dir,
) -> Option<(PathBuf, String, String)> {
    let daniel = generate_key(keys.path(), "daniel")?;
    let mia = generate_key(keys.path(), "mia")?;
    ok(
        place.path(),
        &["clone", "--actor", ACTOR, &hub.address, "copy"],
    );
    let copy = place.path().join("copy");
    ok(
        &copy,
        &[
            "enforce",
            "--actor",
            ACTOR,
            "--owner-key",
            &format!("{daniel}.pub"),
        ],
    );
    track_ok(&copy, ".stemma-actors/register");
    ok(&copy, &["commit", "--actor", ACTOR, "-m", "enforce"]);
    ok(
        &copy,
        &[
            "register",
            "add-human",
            &format!("{mia}.pub"),
            "--human",
            "mia",
            "--actor",
            ACTOR,
        ],
    );
    track_ok(&copy, ".stemma-actors/register");
    ok(&copy, &["commit", "--actor", ACTOR, "-m", "register"]);
    ok(&copy, &["branch", "--actor", ACTOR, "feat"]);
    ok(&copy, &["switch", "--actor", ACTOR, "feat"]);
    write(&copy, "feature.txt", "feature\n");
    track_ok(&copy, "feature.txt");
    ok(&copy, &["commit", "--actor", ACTOR, "-m", "feature"]);
    ok(&copy, &["lease", "take", "feat", "--actor", ACTOR]);
    Some((copy, daniel, mia))
}

/// With a remote that asks for a sign-in, a token key needs one more touch after the entry is
/// written. Who gives up there with Ctrl-C reads no message after it, so it is said before.
#[cfg(unix)]
#[test]
fn an_opening_says_before_the_touch_for_the_sign_in_that_its_entry_is_written() {
    use std::os::unix::fs::PermissionsExt;
    let hub = Hub::start();
    let (place, keys) = (Dir::new(), Dir::new());
    let Some((copy, daniel, _)) = signed_clone_with_feature(&hub, &place, &keys) else {
        return;
    };
    let config = copy.join(".stemma/remotes/origin");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("sign-in no\n"), "{text}");
    std::fs::write(&config, text.replace("sign-in no\n", "sign-in yes\n")).unwrap();
    hub.set(KEY, Mode::DropToken);
    // No test can sign any payload with a token key through `ssh-keygen`. The script in its place
    // therefore signs the opening with the key in the file, and then puts a token key in the
    // public key file, so that the sign-in meets one; there it fails.
    let script = format!(
        "#!/bin/sh\nif grep -q '^sk-' '{daniel}.pub'; then cat > /dev/null; exit 255; fi\n\
         PATH='{path}' ssh-keygen \"$@\" || exit 1\nprintf '%s\\n' '{token}' > '{daniel}.pub'\n",
        path = std::env::var("PATH").unwrap(),
        token = common::NO_TOUCH_KEY,
    );
    let program = keys.path().join("ssh-keygen");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let args = [
        "pr", "open", "--actor", ACTOR, "--key", &daniel, "feat", "--remote", "origin",
    ];
    let opened = common::stemma(&copy, &args, |command| {
        command.env("PATH", common::path_with(keys.path()));
    });
    assert_ne!(opened.code, 0, "{}", opened.stderr);
    let lines: Vec<_> = opened.stderr.lines().collect();
    assert!(
        matches!(lines[..], [written, touch, failed]
            if written.starts_with("Now entry")
                && written.contains("counts in this clone")
                && written.contains("stemma pr submit")
                && touch.starts_with("Touch the hardware token")
                && failed.contains("did not finish")),
        "{}",
        opened.stderr
    );
    assert!(ok(&copy, &["pr", "list"]).stdout.contains(" hub\n"));
}

#[test]
fn an_opening_for_a_hub_counts_in_the_clone_when_it_cannot_be_submitted() {
    let hub = Hub::start();
    let (place, keys) = (Dir::new(), Dir::new());
    let Some((copy, daniel, mia)) = signed_clone_with_feature(&hub, &place, &keys) else {
        return;
    };
    let opened = run(
        &copy,
        &[
            "pr", "open", "--actor", ACTOR, "--key", &daniel, "feat", "--remote", "origin",
        ],
    );
    // The entry is written, and the submission did not finish: exit 3.
    assert_eq!(opened.code, 3, "{}", opened.stderr);
    assert!(
        opened.stdout.contains("Opened pull request"),
        "{}",
        opened.stdout
    );
    assert!(
        opened.stderr.contains("counts in this clone")
            && opened.stderr.contains("stemma pr submit"),
        "{}",
        opened.stderr
    );
    let listed = ok(&copy, &["pr", "list"]).stdout;
    assert!(listed.contains(" hub\n"), "{listed}");
    let id = listed_id(&copy);
    assert_eq!(id.len(), 12, "{id}");
    // The pull request is named by its hash as well as by its number; a name of decimal digits
    // alone is a number, so a prefix of such digits takes `b3:`.
    let prefix = if id[..8].bytes().all(|byte| byte.is_ascii_digit()) {
        format!("b3:{}", &id[..8])
    } else {
        id[..8].to_owned()
    };
    let shown = ok(&copy, &["pr", "show", &prefix]).stdout;
    assert!(
        shown.contains(&format!("({id}), open")) && shown.contains(&"11".repeat(16)),
        "{shown}"
    );
    let shown = ok(&copy, &["pr", "show", &format!("b3:{id}"), "--json"]).stdout;
    assert!(
        shown.contains(&format!("\"repository\":\"{}\"", "11".repeat(16)))
            && shown.contains("\"kind\":\"pr-opening\",\"in_clone\":true,\"held\":null"),
        "{shown}"
    );
    // `pr submit` makes another attempt and writes nothing.
    let before = operations(&copy).len();
    let submitted = run(
        &copy,
        &["pr", "submit", "--actor", ACTOR, "--key", &daniel, &prefix],
    );
    assert_eq!(submitted.code, 1, "{}", submitted.stderr);
    assert_eq!(operations(&copy).len(), before);
    // The old name of a renamed repository: the submission names the new name and writes
    // nothing (STEMMA-329).
    hub.set(KEY, Mode::Renamed);
    let renamed = run(
        &copy,
        &["pr", "submit", "--actor", ACTOR, "--key", &daniel, &prefix],
    );
    assert_eq!(renamed.code, 1, "{}", renamed.stderr);
    assert!(
        renamed
            .stderr
            .contains(&format!("its new name is {RENAMED_TO}"))
            && renamed.stderr.contains("/ns/project-2")
            && renamed
                .stderr
                .contains("nothing was submitted, and the remote `origin`")
            && renamed.stderr.contains("stemma remote remove origin")
            && !renamed.stderr.contains("does not exist"),
        "{}",
        renamed.stderr
    );
    assert_eq!(operations(&copy).len(), before);
    // `pr show --remote` only reads the statements of the hub.
    let shown = run(
        &copy,
        &[
            "pr", "show", "--actor", ACTOR, "--key", &daniel, "--remote", "origin", &prefix,
        ],
    );
    assert_eq!(shown.code, 1, "{}", shown.stderr);
    assert!(
        shown
            .stderr
            .contains("nothing was read, and the remote `origin`")
            && shown.stderr.contains("/ns/project-2"),
        "{}",
        shown.stderr
    );
    hub.set(KEY, Mode::Serve);
    // An approval follows the opening to the hub, and counts here all the same.
    let approved = run(
        &copy,
        &[
            "pr",
            "approve",
            "--actor",
            "human mia",
            "--key",
            &mia,
            &prefix,
            "--offline",
        ],
    );
    assert_eq!(approved.code, 0, "{}", approved.stderr);
    assert!(
        approved.stdout.contains("`stemma pr submit"),
        "{}",
        approved.stdout
    );
    let listed = ok(&copy, &["pr", "list"]).stdout;
    assert!(listed.contains("approvals 1"), "{listed}");
}

/// A reviewer lists and approves a pull request of a hub whose head this clone knows only as the
/// remote reference `remotes/origin/heads/feat`, as a fetch leaves it, without a local branch
/// of that name (STEMMA-418). The opener, who wrote its commit, is still refused.
#[test]
fn a_pull_request_whose_head_is_only_a_remote_reference_is_listed_and_approved() {
    let hub = Hub::start();
    let (place, keys) = (Dir::new(), Dir::new());
    let Some((copy, daniel, mia)) = signed_clone_with_feature(&hub, &place, &keys) else {
        return;
    };
    ok(
        &copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    let number = listed_number(&copy);
    let tip = Repository::open(&copy)
        .unwrap()
        .refs()
        .branch(&"feat".parse().unwrap())
        .unwrap()
        .unwrap()
        .to_string();
    let heads = copy.join(".stemma/refs/remotes/origin/heads");
    std::fs::create_dir_all(&heads).unwrap();
    let entry = format!("b3:{}", "e".repeat(64));
    std::fs::write(heads.join("feat"), format!("{tip}\nentry {entry}\n")).unwrap();
    ok(&copy, &["switch", "--actor", ACTOR, "main"]);
    ok(&copy, &["branch", "-d", "feat", "--actor", ACTOR]);

    let listed = ok(&copy, &["pr", "list"]).stdout;
    assert!(
        listed.contains(" feat ") && listed.contains("approvals 0"),
        "{listed}"
    );
    let before = operations(&copy).len();
    let own = run(
        &copy,
        &[
            "pr",
            "approve",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            &number,
            "--offline",
        ],
    );
    assert_eq!(own.code, 1, "{}", own.stderr);
    assert!(
        own.stderr.contains("no approval of your own work"),
        "{}",
        own.stderr
    );
    assert_eq!(operations(&copy).len(), before);
    let approved = run(
        &copy,
        &[
            "pr",
            "approve",
            "--actor",
            "human mia",
            "--key",
            &mia,
            &number,
            "--offline",
        ],
    );
    assert_eq!(approved.code, 0, "{}", approved.stderr);
    let listed = ok(&copy, &["pr", "list"]).stdout;
    assert!(listed.contains("approvals 1"), "{listed}");
}

// The rules of a namespace that cannot be told (ADR-027, STEMMA-370).

#[test]
fn a_statement_refused_for_the_rules_of_the_namespace_names_the_owners_and_writes_nothing() {
    let hub = Hub::start();
    let (place, keys) = (Dir::new(), Dir::new());
    let Some((copy, daniel, _)) = signed_clone_with_feature(&hub, &place, &keys) else {
        return;
    };
    ok(
        &copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    let number = listed_number(&copy);
    hub.set(KEY, Mode::NamespaceRules);
    let before = operations(&copy).len();
    let submitted = run(
        &copy,
        &["pr", "submit", "--actor", ACTOR, "--key", &daniel, &number],
    );
    // The hub answered and took nothing: exit 1, as for a ref update with the same answer, and
    // the words of the refusal, without the advice of a stale update.
    assert_eq!(submitted.code, 1, "{}", submitted.stderr);
    assert!(
        submitted.stderr.contains(&format!(
            "the hub refused: the rules of the namespace of the repository cannot be told: \
             {NAMESPACE_RULES}; the owners of the namespace must repair its namespace policy"
        )) && !submitted.stderr.contains("stemma fetch"),
        "{}",
        submitted.stderr
    );
    assert_eq!(operations(&copy).len(), before);
    let listed = ok(&copy, &["pr", "list"]).stdout;
    assert!(listed.contains(" hub\n"), "{listed}");
}

#[test]
fn an_offline_opening_is_made_for_the_hub_and_its_pull_request_ends_without_the_remote() {
    let hub = Hub::start();
    let (place, keys) = (Dir::new(), Dir::new());
    let Some((copy, daniel, _)) = signed_clone_with_feature(&hub, &place, &keys) else {
        return;
    };
    let opened = run(
        &copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    assert_eq!(opened.code, 0, "{}", opened.stderr);
    assert!(
        opened
            .stdout
            .contains("counts in this clone; `stemma pr submit"),
        "{}",
        opened.stdout
    );
    let number = listed_number(&copy);
    let shown = ok(&copy, &["pr", "show", &number]).stdout;
    assert!(shown.contains("For the repository"), "{shown}");
    // A check for the hub, offline as well.
    let checked = run(
        &copy,
        &[
            "check",
            "record",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            "feat",
            "--result",
            "pass",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    assert_eq!(checked.code, 0, "{}", checked.stderr);
    let shown = ok(&copy, &["pr", "show", &number]).stdout;
    assert!(shown.contains("  check-result "), "{shown}");
    // Without the remote, the pull request is closed with `--offline`, and refused without it.
    ok(&copy, &["remote", "remove", "--actor", ACTOR, "origin"]);
    let before = operations(&copy).len();
    let closed = run(
        &copy,
        &["pr", "close", "--actor", ACTOR, "--key", &daniel, &number],
    );
    assert_eq!(closed.code, 1, "{}", closed.stderr);
    assert!(
        closed.stderr.contains("no remote has the repository"),
        "{}",
        closed.stderr
    );
    assert_eq!(operations(&copy).len(), before);
    let closed = run(
        &copy,
        &[
            "pr",
            "close",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            &number,
            "--offline",
        ],
    );
    assert_eq!(closed.code, 0, "{}", closed.stderr);
    assert!(
        closed
            .stdout
            .contains("sends it to a remote with the repository"),
        "{}",
        closed.stdout
    );
    assert_eq!(operations(&copy).len(), before + 1);
}

#[test]
fn the_statements_of_a_pull_request_of_this_clone_only_go_to_no_hub() {
    let hub = Hub::start();
    let place = Dir::new();
    let copy = clone_with_feature(&hub, &place);
    ok(&copy, &["pr", "open", "--actor", ACTOR, "feat"]);
    let number = listed_number(&copy);
    let shown = ok(&copy, &["pr", "show", &number]).stdout;
    assert!(shown.contains("For this clone only."), "{shown}");
    let submitted = run(&copy, &["pr", "submit", "--actor", ACTOR, &number]);
    assert_eq!(submitted.code, 1, "{}", submitted.stderr);
    assert!(
        submitted.stderr.contains("counts in this clone only"),
        "{}",
        submitted.stderr
    );
    let before = operations(&copy).len();
    let approved = run(
        &copy,
        &[
            "pr",
            "approve",
            "--actor",
            "human mia",
            &number,
            "--remote",
            "origin",
        ],
    );
    assert_eq!(approved.code, 1, "{}", approved.stderr);
    assert_eq!(operations(&copy).len(), before, "nothing is written");
    let closed = run(
        &copy,
        &["pr", "close", "--actor", ACTOR, &number, "--offline"],
    );
    assert_eq!(closed.code, 1, "{}", closed.stderr);
    assert!(
        closed.stderr.contains("nothing is written"),
        "{}",
        closed.stderr
    );
    assert_eq!(operations(&copy).len(), before, "nothing is written");
    // `--offline` without a hub, and a name that is no name, are refused before anything.
    let refused = run(
        &copy,
        &["pr", "open", "--actor", ACTOR, "feat", "--offline"],
    );
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    // An open repository signs nothing, and a hub takes signed statements only.
    let refused = run(
        &copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("signed statements only"),
        "{}",
        refused.stderr
    );
    // Decimal digits alone are a number, never a prefix of a hash, which takes `b3:`.
    let refused = run(&copy, &["pr", "show", "12345678"]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(refused.stderr.contains("takes `b3:`"), "{}", refused.stderr);
    for name in ["abc", "1a", "zzzzzzzzzz", "99"] {
        let refused = run(&copy, &["pr", "show", name]);
        assert_eq!(refused.code, 1, "{name}: {}", refused.stderr);
    }
    assert_eq!(operations(&copy).len(), before);
}

#[test]
fn before_its_entry_a_hub_key_that_is_not_pinned_refuses_and_after_it_a_busy_hub_is_6() {
    let hub = Hub::start();
    let (place, keys) = (Dir::new(), Dir::new());
    let Some((copy, daniel, mia)) = signed_clone_with_feature(&hub, &place, &keys) else {
        return;
    };
    // A remote without a pinned key of the hub: nothing is written.
    let config = copy.join(".stemma/remotes/origin");
    let text = std::fs::read_to_string(&config).unwrap();
    let unpinned: String = text
        .lines()
        .map(|line| {
            if line.starts_with("hub-key ") {
                "hub-key -".to_owned()
            } else {
                line.to_owned()
            }
        })
        .map(|line| line + "\n")
        .collect();
    std::fs::write(&config, unpinned).unwrap();
    let before = operations(&copy).len();
    let opened = run(
        &copy,
        &[
            "pr", "open", "--actor", ACTOR, "--key", &daniel, "feat", "--remote", "origin",
        ],
    );
    assert_eq!(opened.code, 1, "{}", opened.stderr);
    assert!(
        opened.stderr.contains("stemma remote pin origin")
            && opened.stderr.contains("nothing is written"),
        "{}",
        opened.stderr
    );
    assert_eq!(operations(&copy).len(), before);
    // `--offline` needs no pinned key.
    let opened = run(
        &copy,
        &[
            "pr",
            "open",
            "--actor",
            ACTOR,
            "--key",
            &daniel,
            "feat",
            "--remote",
            "origin",
            "--offline",
        ],
    );
    assert_eq!(opened.code, 0, "{}", opened.stderr);
    std::fs::write(&config, text).unwrap();
    // A busy hub is no unreachable one: the approval is written, and the command ends with 6.
    hub.set(KEY, Mode::Busy);
    let number = listed_number(&copy);
    let before = operations(&copy).len();
    let approved = run(
        &copy,
        &[
            "pr",
            "approve",
            "--actor",
            "human mia",
            "--key",
            &mia,
            &number,
        ],
    );
    assert_eq!(approved.code, 6, "{}", approved.stderr);
    assert!(
        approved.stderr.contains("counts in this clone")
            && approved.stderr.contains("a later call can succeed"),
        "{}",
        approved.stderr
    );
    assert_eq!(operations(&copy).len(), before + 1);
}

/// What a progress heard from an operation, in order (STEMMA-502).
#[derive(Default)]
struct Heard(Vec<String>);

impl stemma_api::progress::Progress for Heard {
    fn fetching(&mut self, address: &stemma_core::remote::RemoteAddress) {
        self.0.push(format!("fetching {address}"));
    }

    fn receiving(&mut self, bytes: u64) {
        self.0.push(format!("receiving {bytes}"));
    }

    fn received(&mut self, bytes: u64, _took: std::time::Duration, whole: bool) {
        self.0.push(format!("received {bytes} whole={whole}"));
    }

    fn checking_out(&mut self, branch: &str) {
        self.0.push(format!("checking out {branch}"));
    }
}

/// Checks the order of the events of one fetch: `fetching` the address, then `receiving` with
/// growing counts, then one `received` of the whole stream with the last count. Returns the rest.
fn one_fetch<'h>(heard: &'h [String], address: &str) -> &'h [String] {
    assert_eq!(heard[0], format!("fetching {address}"), "{heard:?}");
    let counts: Vec<u64> = heard[1..]
        .iter()
        .map_while(|event| event.strip_prefix("receiving ")?.parse().ok())
        .collect();
    assert!(!counts.is_empty(), "{heard:?}");
    assert!(counts.windows(2).all(|pair| pair[0] < pair[1]), "{heard:?}");
    let last = counts[counts.len() - 1];
    assert_eq!(
        heard[1 + counts.len()],
        format!("received {last} whole=true"),
        "{heard:?}"
    );
    &heard[2 + counts.len()..]
}

#[test]
fn clone_and_fetch_tell_their_progress_in_order() {
    use stemma_api::network::{clone_reporting, fetch_reporting, CloneRequest, FetchRequest};
    use stemma_core::remote::{RemoteAddress, RemoteName};
    use stemma_core::repository::RemoteSetup;

    let hub = Hub::start();
    let place = Dir::new();
    let copy = place.path().join("copy");
    let actor: stemma_core::Actor = ACTOR.parse().unwrap();
    let origin = RemoteName::try_new("origin").unwrap();
    let mut heard = Heard::default();
    clone_reporting(
        &CloneRequest {
            actor: actor.clone(),
            setup: RemoteSetup::new(RemoteAddress::try_new(&hub.address).unwrap()),
            key: None,
            remote: origin.clone(),
            directory: Some(copy.clone()),
        },
        &mut heard,
    )
    .unwrap();
    assert_eq!(
        one_fetch(&heard.0, &hub.address),
        ["checking out main".to_owned()]
    );

    hub.commit("second\n");
    let mut heard = Heard::default();
    let fetched = fetch_reporting(
        &FetchRequest {
            repository: copy,
            actor,
            remote: origin,
            key: None,
        },
        &mut heard,
    )
    .unwrap();
    assert_eq!(fetched.fetched.received.commits, 1);
    assert!(
        one_fetch(&heard.0, &hub.address).is_empty(),
        "{:?}",
        heard.0
    );
}
