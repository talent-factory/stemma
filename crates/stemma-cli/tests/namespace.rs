//! Process tests of the commands of `namespace` (STEMMA-322, STEMMA-364) and of `remote
//! visibility` (STEMMA-364) against a scripted hub on a loopback socket: it answers each request
//! with the next step of its script, which may build the answer from the request, and records what
//! the client sent. The hub seals the statements it accepts with a key that `ssh-keygen` makes for
//! the test. The fixture is written for these tests with the standard library; the end-to-end
//! tests against a real hub live in stemma-hub (ADR-022).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use common::{run, Dir};
use stemma_core::change::ChangeId;
use stemma_core::object::{Commit, CommitId, Tree};
use stemma_core::protocol::namespace::{
    Act, CreatedRepository, HeldNamespaceStatement, ListedRepository, Name, NamespaceBody,
    NamespaceId, NamespaceLines, NamespaceStatement, NewRepository, Refused, RepositoryList, Right,
    SignedBy, Visibility,
};
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::sign_in::{Challenge, Nonce, Token, TokenAnswer};
use stemma_core::protocol::{ErrorMessage, Reason, RepositoryId};
use stemma_core::register::Identity;
use stemma_core::signature::SshKeygen;
use stemma_core::Actor;

const MESSAGE: &str = "application/vnd.stemma.message";
const ERROR: &str = "application/vnd.stemma.error";
/// Not a media type: the answer carries `WWW-Authenticate: Bearer` and no body (ADR-024).
const BEARER: &str = "bearer";

/// One answer: the status line, the media type (empty for none, [`BEARER`] for a 401 that asks
/// for a sign-in), and the body.
type Reply = (&'static str, &'static str, Vec<u8>);

/// One step of the script: the answer to the request that the hub received.
type Step = Box<dyn FnOnce(&Received) -> Reply + Send>;

/// One request as the hub received it.
#[derive(Debug, Clone)]
struct Received {
    method: String,
    path: String,
    bearer: bool,
    body: Vec<u8>,
}

/// The scripted hub: it answers each connection with the next step and closes it.
struct Hub {
    address: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Hub {
    /// Starts the hub with a script that `steps` builds from its address.
    fn start(steps: impl FnOnce(&HubAddress) -> Vec<Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let script = steps(&HubAddress::try_new(address.clone()).unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        thread::spawn(move || {
            for (step, stream) in script.into_iter().zip(listener.incoming()) {
                let Ok(stream) = stream else { return };
                let request = read_request(&stream);
                log.lock().unwrap().push(request.clone());
                let (status, kind, bytes) = step(&request);
                let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", bytes.len());
                if kind == BEARER {
                    head.push_str("WWW-Authenticate: Bearer\r\n");
                } else if !kind.is_empty() {
                    head.push_str(&format!("Content-Type: {kind}\r\n"));
                }
                head.push_str("Connection: close\r\n\r\n");
                let mut stream = stream;
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&bytes).unwrap();
                stream.flush().unwrap();
            }
        });
        Self { address, received }
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn paths(&self) -> Vec<(String, String, bool)> {
        self.received()
            .into_iter()
            .map(|r| (r.method, r.path, r.bearer))
            .collect()
    }
}

/// Reads one request with a body of a fixed length or in chunks.
fn read_request(stream: &std::net::TcpStream) -> Received {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let (method, path) = (
        parts.next().unwrap_or("").to_owned(),
        parts.next().unwrap_or("").to_owned(),
    );
    let (mut length, mut bearer, mut chunked) = (0usize, false, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header == "\r\n" || header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("authorization") {
                bearer = value.trim().starts_with("Bearer ");
            }
            if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.trim() == "chunked";
            }
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size).unwrap();
            let size = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk).unwrap();
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else {
        body.resize(length, 0);
        reader.read_exact(&mut body).unwrap();
    }
    Received {
        method,
        path,
        bearer,
        body,
    }
}

/// A step that answers `reply` whatever the request.
fn always(reply: Reply) -> Step {
    Box::new(move |_| reply)
}

fn message(bytes: Vec<u8>) -> Reply {
    ("200 OK", MESSAGE, bytes)
}

fn refused(status: &'static str, error: ErrorMessage) -> Reply {
    (status, ERROR, error.encode())
}

/// A 401 that asks for a sign-in.
fn unauthorized() -> Reply {
    ("401 Unauthorized", BEARER, Vec::new())
}

/// The two steps of a sign-in.
fn sign_in(hub: &HubAddress) -> [Step; 2] {
    let challenge = Challenge::new(hub.clone(), Nonce::try_new([7; 16]).unwrap());
    let token = TokenAnswer::new(
        Token::try_new("dG9rZW4tb2YtdGhlLWh1Yg").unwrap(),
        600.try_into().unwrap(),
    );
    [
        always(message(challenge.encode())),
        always(message(token.encode())),
    ]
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

/// The keys of a test: the owner who runs the commands and the hub that seals.
struct Keys {
    dir: Dir,
    owner: String,
    hub: String,
}

fn keys() -> Option<Keys> {
    let dir = Dir::new();
    let owner = generate_key(dir.path(), "daniel")?;
    let hub = generate_key(dir.path(), "hub")?;
    Some(Keys { dir, owner, hub })
}

fn name(text: &str) -> Name {
    Name::try_new(text).unwrap()
}

fn id() -> NamespaceId {
    "a1b2c3d4e5f60718293a4b5c6d7e8f90".parse().unwrap()
}

fn repository_id(byte: u8) -> RepositoryId {
    RepositoryId::from_bytes([byte; 16])
}

/// A commit for the `register` line of the hub.
fn register() -> CommitId {
    let tree = Tree::try_new(Vec::new()).unwrap().id();
    let author = Actor::human("daniel").unwrap();
    Commit::try_new(
        tree,
        Vec::new(),
        ChangeId::generate().unwrap(),
        author,
        0,
        "register",
    )
    .unwrap()
    .id()
}

/// Seals `statement` as number `number` with the key file of the hub.
fn seal(statement: NamespaceStatement, number: u64, hub_key: &str) -> HeldNamespaceStatement {
    let signed_by = if matches!(statement.body(), NamespaceBody::Reservation { .. }) {
        SignedBy::Account
    } else {
        SignedBy::Owner {
            register: register(),
            actor: Identity::human("daniel").unwrap(),
        }
    };
    let lines = NamespaceLines {
        namespace: id(),
        number,
        time: 1_764_000_000,
        signed_by,
    };
    HeldNamespaceStatement::seal(statement, lines, &SshKeygen::new(hub_key)).unwrap()
}

/// The held reservation of `course` on `hub`, signed by `key`.
fn reservation(hub: &HubAddress, key: &str) -> HeldNamespaceStatement {
    let body = NamespaceBody::Reservation {
        name: name("course"),
        account: name("daniel"),
        time: 1_764_000_000,
    };
    let statement = NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(key)).unwrap();
    seal(statement, 1, key)
}

/// A step that answers the list of the statements: the reservation alone.
fn statements(hub: &HubAddress, keys: &Keys) -> Step {
    always(message(reservation(hub, &keys.hub).encode()))
}

/// A step that seals the submitted statement as number `number`.
fn accept(number: u64, hub_key: String) -> Step {
    Box::new(move |request: &Received| {
        let statement = NamespaceStatement::parse(&request.body).unwrap();
        message(seal(statement, number, &hub_key).encode())
    })
}

fn listed() -> RepositoryList {
    RepositoryList::try_new(vec![
        ListedRepository::try_new(
            name("exercise-1"),
            repository_id(0x01),
            Visibility::Private,
            None,
        )
        .unwrap(),
        ListedRepository::try_new(
            name("exercise-2"),
            repository_id(0x02),
            Visibility::Public,
            Some(Reason::try_new("the exam runs until 12:00").unwrap()),
        )
        .unwrap(),
    ])
    .unwrap()
}

#[test]
fn list_without_a_key_asks_the_namespace_without_a_token() {
    let hub = Hub::start(|_| vec![always(message(listed().encode()))]);
    let result = run(
        Dir::new().path(),
        &["namespace", "list", &hub.address, "course"],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "exercise-1 {} private\nexercise-2 {} public frozen: the exam runs until 12:00\n",
            repository_id(0x01),
            repository_id(0x02)
        )
    );
    assert_eq!(
        hub.paths(),
        [(
            "GET".to_owned(),
            "/course/api/repositories".to_owned(),
            false
        )]
    );
}

#[test]
fn list_prints_one_json_object() {
    let hub = Hub::start(|_| vec![always(message(listed().encode()))]);
    let result = run(
        Dir::new().path(),
        &["namespace", "list", &hub.address, "course", "--json"],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "{{\"schema\":1,\"hub\":\"{}\",\"namespace\":\"course\",\"private_only\":null,\
             \"private_only_read\":\"skipped\",\"repositories\":[{{\"name\":\"exercise-1\",\"id\":\"{}\",\"visibility\":\"private\",\
             \"acts_as_private\":false,\"frozen\":null}},{{\"name\":\"exercise-2\",\"id\":\"{}\",\
             \"visibility\":\"public\",\"acts_as_private\":null,\
             \"frozen\":\"the exam runs until 12:00\"}}]}}\n",
            hub.address,
            repository_id(0x01),
            repository_id(0x02)
        )
    );
}

#[test]
fn a_hidden_or_renamed_namespace_ends_with_1_and_says_so() {
    let hub = Hub::start(|_| vec![always(refused("404 Not Found", ErrorMessage::NotReadable))]);
    let result = run(
        Dir::new().path(),
        &["namespace", "list", &hub.address, "course"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the namespace does not exist or may not be read with this sign-in"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|_| {
        vec![always(refused(
            "404 Not Found",
            ErrorMessage::NamespaceRenamed(name("course-archive")),
        ))]
    });
    let result = run(
        Dir::new().path(),
        &["namespace", "overrides", &hub.address, "course"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the namespace is now called course-archive"),
        "{}",
        result.stderr
    );
    assert_eq!(result.stdout, "");
}

#[test]
fn a_busy_hub_ends_with_6() {
    let hub = Hub::start(|_| vec![always(("503 Service Unavailable", "", Vec::new()))]);
    let result = run(
        Dir::new().path(),
        &["namespace", "list", &hub.address, "course"],
    );
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result.stderr.contains("a later call can succeed"),
        "{}",
        result.stderr
    );
}

#[test]
fn overrides_of_an_empty_list_say_so_without_a_second_request() {
    let hub = Hub::start(|_| vec![always(message(Vec::new()))]);
    let result = run(
        Dir::new().path(),
        &["namespace", "overrides", &hub.address, "course"],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.contains("has no owner override"),
        "{}",
        result.stdout
    );
    assert_eq!(hub.received().len(), 1);
    assert_eq!(hub.received()[0].path, "/course/api/overrides");
}

#[test]
fn grant_signs_in_reads_the_list_and_submits_after_its_last_statement() {
    let Some(keys) = keys() else { return };
    let hub_key = keys.hub.clone();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps.push(accept(2, hub_key));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "grant",
            &hub.address,
            "course",
            "student-1",
            "create",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "Granted the right create in course to the account student-1\n\
             Held by {} as statement 2\n",
            hub.address
        )
    );
    let paths: Vec<_> = hub
        .paths()
        .into_iter()
        .map(|(method, path, bearer)| format!("{method} {path} {bearer}"))
        .collect();
    assert_eq!(
        paths,
        [
            "POST /course/api/challenge false",
            "POST /course/api/token false",
            "GET /course/api/statements true",
            "POST /course/api/statements true",
        ]
    );
    let submitted = NamespaceStatement::parse(&hub.received()[3].body).unwrap();
    let NamespaceBody::Act {
        namespace, after, ..
    } = submitted.body()
    else {
        panic!("an act");
    };
    assert_eq!((*namespace, *after), (id(), 1));
}

#[test]
fn a_stale_statement_ends_with_6_and_a_refusal_with_1() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::Stale {
                last: 2.try_into().unwrap(),
            }),
        )));
        steps
    });
    let args = |hub: &Hub| {
        vec![
            "namespace".to_owned(),
            "private-only".to_owned(),
            hub.address.clone(),
            "course".to_owned(),
            "on".to_owned(),
            "--key".to_owned(),
            keys.owner.clone(),
        ]
    };
    let owned = args(&hub);
    let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
    let result = run(keys.dir.path(), &argv);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("another owner submitted a statement first"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::NotOwner {
                register: register(),
            }),
        )));
        steps
    });
    let owned = args(&hub);
    let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
    let result = run(keys.dir.path(), &argv);
    // The hub refuses already the reading of the list, so no statement was sent.
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );

    // A refusal of the statement itself changed nothing.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::NotOwner {
                register: register(),
            }),
        )));
        steps
    });
    let owned = args(&hub);
    let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
    let result = run(keys.dir.path(), &argv);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was changed"),
        "{}",
        result.stderr
    );
}

#[test]
fn freeze_finds_the_repository_by_its_name_and_names_the_reason() {
    let Some(keys) = keys() else { return };
    let hub_key = keys.hub.clone();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(statements(hub, &keys));
        steps.push(accept(2, hub_key));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "freeze",
            &hub.address,
            "course",
            "exercise-1",
            "--reason",
            "the exam begins",
            "--key",
            &keys.owner,
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "{{\"schema\":1,\"hub\":\"{}\",\"namespace\":\"course\",\
             \"statement\":\"repository-freeze\",\"number\":2,\"repository\":\"{}\",\
             \"name\":null,\"reason\":\"the exam begins\"}}\n",
            hub.address,
            repository_id(0x01)
        )
    );
    let submitted = NamespaceStatement::parse(&hub.received()[4].body).unwrap();
    assert!(
        String::from_utf8(submitted.encode())
            .unwrap()
            .contains("reason the exam begins\n"),
        "{submitted:?}"
    );
}

#[test]
fn a_repository_that_the_list_does_not_name_sends_no_statement() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "delete",
            &hub.address,
            "course",
            "exercise-9",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("lists no repository exercise-9 for this sender"),
        "{}",
        result.stderr
    );
    assert_eq!(hub.received().len(), 3);
}

#[test]
fn a_second_grant_of_the_same_right_is_not_sent() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        // The list holds the grant already.
        let first = reservation(hub, &keys.hub);
        let body = NamespaceBody::Act {
            namespace: id(),
            after: 1,
            act: Act::Grant {
                account: name("student-1"),
                right: Right::Read,
            },
        };
        let grant =
            NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
        let mut list = first.encode();
        list.extend(seal(grant, 2, &keys.hub).encode());
        steps.push(always(message(list)));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "grant",
            &hub.address,
            "course",
            "student-1",
            "read",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );
    assert_eq!(hub.received().len(), 3);
}

#[test]
fn create_sends_a_private_repository_unless_public_is_asked() {
    let Some(keys) = keys() else { return };
    let created = CreatedRepository::new(repository_id(0x07));
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(created.encode())));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "create",
            &hub.address,
            "course",
            "exercise-3",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.starts_with(&format!(
            "Created the private repository course/exercise-3 ({})\n\
             Its address is {}/course/exercise-3; add it with `stemma remote add`.\n",
            repository_id(0x07),
            hub.address
        )),
        "{}",
        result.stdout
    );
    let received = hub.received();
    assert_eq!(received[2].path, "/course/api/repositories");
    assert!(received[2].bearer);
    assert_eq!(
        received[2].body,
        NewRepository::try_new(name("exercise-3"), Visibility::Private)
            .unwrap()
            .encode()
    );

    // A refusal of the hub names its reason.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::PrivateOnly),
        )));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "create",
            &hub.address,
            "course",
            "exercise-3",
            "--public",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("private repositories only"),
        "{}",
        result.stderr
    );
}

#[test]
fn reserve_signs_in_at_the_hub_and_sends_the_reservation() {
    let Some(keys) = keys() else { return };
    let hub_key = keys.hub.clone();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(accept(1, hub_key));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "reserve",
            &hub.address,
            "course",
            "--account",
            "daniel",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.starts_with(&format!(
            "Reserved the namespace course ({}) on {} for the account daniel\n",
            id(),
            hub.address
        )),
        "{}",
        result.stdout
    );
    // The founding commit: its three files, and that the hub refuses a first push without one.
    for line in [
        "The commit of the first push holds:\n",
        "  .stemma-actors/register   the register, with the key of the reservation as an owner\n",
        "  .stemma-policy            the policy of the namespace repository\n",
        "  .stemma-namespace-policy  the namespace policy",
        "The hub refuses a first push without one of them.\n",
    ] {
        assert!(result.stdout.contains(line), "{line}: {}", result.stdout);
    }
    let paths: Vec<_> = hub.paths().into_iter().map(|(_, path, _)| path).collect();
    assert_eq!(paths, ["/api/challenge", "/api/token", "/api/namespaces"]);
}

#[test]
fn show_prints_the_state_by_the_fold() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "show",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.starts_with(&format!(
            "namespace course ({}) on {}\nsigned by the hub key SHA256:",
            id(),
            hub.address
        )),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains("reserved by the account daniel; 1 statement; private only: off\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn invalid_names_and_a_freeze_without_a_reason_are_usage_errors() {
    let place = Dir::new();
    for args in [
        &["namespace", "list", "https://hub.example", "Course"][..],
        &["namespace", "list", "hub.example", "course"][..],
        &[
            "namespace",
            "freeze",
            "https://hub.example",
            "course",
            "exercise-1",
            "--key",
            "id",
        ][..],
        &[
            "namespace",
            "grant",
            "https://hub.example",
            "course",
            "student-1",
            "write",
            "--key",
            "id",
        ][..],
        &[
            "namespace",
            "create",
            "https://hub.example",
            "course",
            "api",
            "--key",
            "id",
        ][..],
        &[
            "namespace",
            "rename",
            "https://hub.example",
            "course",
            "namespace",
            "--key",
            "id",
        ][..],
        &[
            "namespace",
            "restore",
            "https://hub.example",
            "course",
            "exercise-1",
            "--key",
            "id",
        ][..],
    ] {
        let result = run(place.path(), args);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
    }
}

#[test]
fn a_reason_that_breaks_its_rule_is_a_usage_error_before_the_sign_in() {
    // The address answers nothing: a command that tried to sign in would fail with 1.
    for reason in ["", " leading space", "two\nlines", &"x".repeat(1025)] {
        let result = run(
            Dir::new().path(),
            &[
                "namespace",
                "freeze",
                "https://127.0.0.1:9",
                "course",
                "exercise-1",
                "--reason",
                reason,
                "--key",
                "id",
            ],
        );
        assert_eq!(result.code, 2, "{reason:?}: {}", result.stderr);
        assert!(
            result.stderr.contains("the reason is one line"),
            "{reason:?}: {}",
            result.stderr
        );
    }
}

/// A list of four statements: the reservation, a grant of `read` to `student-1`, a freeze of the
/// repository 0x01, and a deletion of the repository 0x03.
fn course(hub: &HubAddress, keys: &Keys) -> Vec<u8> {
    let acts = [
        Act::Grant {
            account: name("student-1"),
            right: Right::Read,
        },
        Act::Freeze {
            repository: repository_id(0x01),
            reason: "the exam runs until 12:00".to_owned(),
        },
        Act::Deletion {
            repository: repository_id(0x03),
        },
    ];
    let mut list = reservation(hub, &keys.hub).encode();
    for (index, act) in acts.into_iter().enumerate() {
        let after = index as u64 + 1;
        let body = NamespaceBody::Act {
            namespace: id(),
            after,
            act,
        };
        let statement =
            NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
        list.extend(seal(statement, after + 1, &keys.hub).encode());
    }
    list
}

#[test]
fn each_act_of_an_owner_sends_the_act_of_its_command() {
    let Some(keys) = keys() else { return };
    let restored = repository_id(0x03).to_string();
    let cases: [(&[&str], bool, Act, &str); 6] = [
        (
            &["withdraw", "student-1", "read"],
            false,
            Act::Withdrawal {
                account: name("student-1"),
                right: Right::Read,
            },
            "Withdrew the right read in course from the account student-1\n",
        ),
        (
            &["rename", "course-archive"],
            false,
            Act::NamespaceRename {
                name: name("course-archive"),
            },
            "Renamed the namespace course to course-archive; its address is now ",
        ),
        (
            &["rename-repository", "exercise-1", "task-1"],
            true,
            Act::RepositoryRename {
                repository: repository_id(0x01),
                name: name("task-1"),
            },
            "Renamed course/exercise-1 (",
        ),
        (
            &["delete", "exercise-2"],
            true,
            Act::Deletion {
                repository: repository_id(0x02),
            },
            "Deleted course/exercise-2 (",
        ),
        (
            &["unfreeze", "exercise-1"],
            true,
            Act::Lifting {
                repository: repository_id(0x01),
            },
            "Lifted the freeze of course/exercise-1 (",
        ),
        (
            &["restore", &restored],
            false,
            Act::Restoration {
                repository: repository_id(0x03),
            },
            "Restored the repository ",
        ),
    ];
    for (words, by_name, act, text) in cases {
        let hub_key = keys.hub.clone();
        let hub = Hub::start(|hub| {
            let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
            if by_name {
                steps.push(always(message(listed().encode())));
            }
            steps.push(always(message(course(hub, &keys))));
            steps.push(accept(5, hub_key));
            steps
        });
        let mut args = vec!["namespace", words[0], hub.address.as_str(), "course"];
        args.extend_from_slice(&words[1..]);
        args.extend_from_slice(&["--key", &keys.owner]);
        let result = run(keys.dir.path(), &args);
        assert_eq!(result.code, 0, "{words:?}: {}", result.stderr);
        assert!(
            result.stdout.starts_with(text),
            "{words:?}: {}",
            result.stdout
        );
        assert!(
            result
                .stdout
                .ends_with(&format!("Held by {} as statement 5\n", hub.address)),
            "{}",
            result.stdout
        );
        let received = hub.received();
        let submitted = NamespaceStatement::parse(&received.last().unwrap().body).unwrap();
        let NamespaceBody::Act {
            after, act: sent, ..
        } = submitted.body()
        else {
            panic!("an act");
        };
        assert_eq!((*after, sent), (4, &act), "{words:?}");
    }
}

#[test]
fn show_prints_grants_and_repositories_and_one_json_object() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(course(hub, &keys))));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "show",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    let lines: Vec<&str> = result.stdout.lines().skip(2).collect();
    assert_eq!(
        lines,
        [
            "reserved by the account daniel; 4 statements; private only: off".to_owned(),
            "grant student-1 read".to_owned(),
            format!(
                "repository {} frozen: the exam runs until 12:00",
                repository_id(0x01)
            ),
            format!("repository {} deleted", repository_id(0x03)),
        ]
    );

    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(course(hub, &keys))));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "show",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.contains(&format!(
            "\"namespace\":\"course\",\"id\":\"{}\",\"names\":[\"course\"],\
             \"released\":[],\"account\":\"daniel\",\"statements\":4,\"private_only\":false,\
             \"grants\":[{{\"account\":\"student-1\",\"rights\":[\"read\"]}}],\
             \"repositories\":[{{\"id\":\"{}\",\"names\":[],\"released\":[],\
             \"deleted\":false,\"frozen\":\"the exam runs until 12:00\"}},{{\"id\":\"{}\",\
             \"names\":[],\"released\":[],\"deleted\":true,\"frozen\":null}}]}}\n",
            id(),
            repository_id(0x01),
            repository_id(0x03)
        )),
        "{}",
        result.stdout
    );
}

#[test]
fn a_failure_before_the_statement_is_sent_says_so_and_one_after_it_does_not() {
    let Some(keys) = keys() else { return };
    let private_only = |hub: &Hub| {
        run(
            keys.dir.path(),
            &[
                "namespace",
                "private-only",
                &hub.address,
                "course",
                "on",
                "--key",
                &keys.owner,
            ],
        )
    };
    // The reading of the list fails: no statement was sent.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(("503 Service Unavailable", "", Vec::new())));
        steps
    });
    let result = private_only(&hub);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("may hold"), "{}", result.stderr);

    // The submission fails: the hub may hold the statement.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps.push(always(("503 Service Unavailable", "", Vec::new())));
        steps
    });
    let result = private_only(&hub);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result.stderr.contains("the hub may hold the statement"),
        "{}",
        result.stderr
    );
    assert_eq!(hub.received()[3].method, "POST");

    // The hub holds it under another key than the list.
    let other = generate_key(keys.dir.path(), "other").unwrap();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps.push(accept(2, other));
        steps
    });
    let result = private_only(&hub);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("holds the statement as number 2"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("compare the key of the hub"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_failed_reservation_says_how_to_learn_its_state() {
    let Some(keys) = keys() else { return };
    let reserve = |hub: &Hub| {
        run(
            keys.dir.path(),
            &[
                "namespace",
                "reserve",
                &hub.address,
                "course",
                "--account",
                "daniel",
                "--key",
                &keys.owner,
            ],
        )
    };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(("503 Service Unavailable", "", Vec::new())));
        steps
    });
    let result = reserve(&hub);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("a new call is then refused with `name-taken`"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|_| vec![always(("404 Not Found", "", Vec::new()))]);
    let result = reserve(&hub);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the hub takes no reservations at this address"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::NameTaken(name("course"))),
        )));
        steps
    });
    let result = reserve(&hub);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(result.stderr.contains("is taken"), "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was changed"),
        "{}",
        result.stderr
    );
}

#[test]
fn create_says_that_the_hub_may_have_created_after_a_lost_answer_and_sends_public() {
    let Some(keys) = keys() else { return };
    let create = |hub: &Hub, public: bool| {
        let mut args = vec![
            "namespace",
            "create",
            hub.address.as_str(),
            "course",
            "exercise-3",
            "--key",
            keys.owner.as_str(),
        ];
        if public {
            args.push("--public");
        }
        run(keys.dir.path(), &args)
    };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(("503 Service Unavailable", "", Vec::new())));
        steps
    });
    let result = create(&hub, false);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the hub may have created the repository"),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("nothing was"), "{}", result.stderr);

    let created = CreatedRepository::new(repository_id(0x07));
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(created.encode())));
        steps
    });
    let result = create(&hub, true);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .starts_with("Created the public repository course/exercise-3 ("),
        "{}",
        result.stdout
    );
    assert_eq!(
        hub.received()[2].body,
        NewRepository::try_new(name("exercise-3"), Visibility::Public)
            .unwrap()
            .encode()
    );
}

#[test]
fn a_401_is_said_by_where_it_comes() {
    let Some(keys) = keys() else { return };
    let grant = |hub: &Hub| {
        run(
            keys.dir.path(),
            &[
                "namespace",
                "grant",
                &hub.address,
                "course",
                "student-1",
                "read",
                "--key",
                &keys.owner,
            ],
        )
    };
    // The request for a challenge: before a key was sent.
    let hub = Hub::start(|_| vec![always(unauthorized())]);
    let result = grant(&hub);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the hub refused the request for a challenge, before a key was sent"),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("pass `--key"), "{}", result.stderr);

    // The signed challenge: a refused sign-in, which a new one can mend.
    let hub = Hub::start(|hub| {
        let [challenge, _] = sign_in(hub);
        vec![challenge, always(unauthorized())]
    });
    let result = grant(&hub);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result.stderr.contains("the sign-in failed"),
        "{}",
        result.stderr
    );

    // The list after the sign-in: the token is no longer accepted, and nothing was sent.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(unauthorized()));
        steps
    });
    let result = grant(&hub);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the hub no longer accepts the token of the sign-in"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );

    // A reader without a key is asked for one.
    let hub = Hub::start(|_| vec![always(unauthorized())]);
    let result = run(
        Dir::new().path(),
        &["namespace", "list", &hub.address, "course"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("pass `--key KEY_FILE`"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_namespace_renamed_before_an_act_sends_nothing_and_names_the_new_name() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(refused(
            "404 Not Found",
            ErrorMessage::NamespaceRenamed(name("course-archive")),
        )));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "grant",
            &hub.address,
            "course",
            "student-1",
            "read",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the namespace is now called course-archive"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );
    // The sign-in and the list, and no submission.
    assert_eq!(hub.received().len(), 3);
}

#[test]
fn a_rename_names_the_new_name_in_json() {
    let Some(keys) = keys() else { return };
    let hub_key = keys.hub.clone();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(statements(hub, &keys));
        steps.push(accept(2, hub_key));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "rename",
            &hub.address,
            "course",
            "course-archive",
            "--key",
            &keys.owner,
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "{{\"schema\":1,\"hub\":\"{}\",\"namespace\":\"course\",\
             \"statement\":\"namespace-rename\",\"number\":2,\"repository\":null,\
             \"name\":\"course-archive\",\"reason\":null}}\n",
            hub.address
        )
    );
}

#[test]
fn a_sign_in_answered_with_the_new_name_says_it() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|_| {
        vec![always(refused(
            "404 Not Found",
            ErrorMessage::NamespaceRenamed(name("course-archive")),
        ))]
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "show",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the namespace is now called course-archive; call it by the new name"),
        "{}",
        result.stderr
    );
    assert!(
        !result.stderr.contains("does not exist"),
        "{}",
        result.stderr
    );
}

// The release of an old name (ADR-030, decision 20, STEMMA-364).

/// The list of a namespace that was reserved as `course` and renamed to `course-archive`.
fn renamed_course(hub: &HubAddress, keys: &Keys) -> Vec<u8> {
    let body = NamespaceBody::Act {
        namespace: id(),
        after: 1,
        act: Act::NamespaceRename {
            name: name("course-archive"),
        },
    };
    let statement =
        NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
    let mut list = reservation(hub, &keys.hub).encode();
    list.extend(seal(statement, 2, &keys.hub).encode());
    list
}

#[test]
fn release_frees_an_old_name_of_the_namespace() {
    let Some(keys) = keys() else { return };
    let hub_key = keys.hub.clone();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(renamed_course(hub, &keys))));
        steps.push(accept(3, hub_key));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "release",
            &hub.address,
            "course-archive",
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "Released the old name course of the namespace course-archive; it no longer \
             answers with the new name and is free at once\n\
             Held by {} as statement 3\n",
            hub.address
        )
    );
    let submitted = NamespaceStatement::parse(&hub.received()[3].body).unwrap();
    let NamespaceBody::Act { after, act, .. } = submitted.body() else {
        panic!("an act");
    };
    assert_eq!(
        (*after, act),
        (
            2,
            &Act::NameRelease {
                repository: None,
                name: name("course"),
            }
        )
    );
}

#[test]
fn release_with_repository_frees_an_old_name_of_that_repository() {
    let Some(keys) = keys() else { return };
    let hub_key = keys.hub.clone();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(statements(hub, &keys));
        steps.push(accept(2, hub_key));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "release",
            &hub.address,
            "course",
            "exercise-0",
            "--repository",
            "exercise-1",
            "--key",
            &keys.owner,
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "{{\"schema\":1,\"hub\":\"{}\",\"namespace\":\"course\",\
             \"statement\":\"name-release\",\"number\":2,\"repository\":\"{}\",\
             \"name\":\"exercise-0\",\"reason\":null}}\n",
            hub.address,
            repository_id(0x01)
        )
    );
    let submitted = NamespaceStatement::parse(&hub.received()[4].body).unwrap();
    let NamespaceBody::Act { act, .. } = submitted.body() else {
        panic!("an act");
    };
    assert_eq!(
        act,
        &Act::NameRelease {
            repository: Some(repository_id(0x01)),
            name: name("exercise-0"),
        }
    );
}

#[test]
fn a_release_of_the_current_name_is_not_sent_and_a_refusal_ends_with_1() {
    let Some(keys) = keys() else { return };
    // The fold knows the current name of the namespace, so nothing is sent.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(renamed_course(hub, &keys))));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "release",
            &hub.address,
            "course-archive",
            "course-archive",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(result.stderr.contains("no old name"), "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );
    assert_eq!(hub.received().len(), 3);
    // The name of a repository at its creation is data of the hub, which refuses.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(statements(hub, &keys));
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::NotOldName(name("exercise-1"))),
        )));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "release",
            &hub.address,
            "course",
            "exercise-1",
            "--repository",
            "exercise-1",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("`exercise-1` is no old name"),
        "{}",
        result.stderr
    );
    // An invalid old name is a usage error before the sign-in.
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "release",
            "https://hub.example",
            "course",
            "Course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 2, "{}", result.stderr);
}

#[test]
fn show_names_the_released_old_names() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let release = NamespaceBody::Act {
            namespace: id(),
            after: 2,
            act: Act::NameRelease {
                repository: None,
                name: name("course"),
            },
        };
        let statement =
            NamespaceStatement::sign(hub.clone(), release, &SshKeygen::new(&keys.owner)).unwrap();
        let mut list = renamed_course(hub, &keys);
        list.extend(seal(statement, 3, &keys.hub).encode());
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(list)));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "show",
            &hub.address,
            "course-archive",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.contains("\nreleased course\n"),
        "{}",
        result.stdout
    );
}

// The visibility of a repository (ADR-030, decision 22, STEMMA-364). The scripted hub serves the
// repository `course/exercise-1` of a clone in place of a namespace.

/// The repository of the remote of these tests.
fn visible() -> RepositoryId {
    repository_id(0x01)
}

/// The list of references of the remote: no reference, and the key of the hub.
fn refs_of(keys: &Keys) -> Vec<u8> {
    let key = std::fs::read_to_string(format!("{}.pub", keys.hub)).unwrap();
    let key = stemma_core::signature::PublicKey::from_openssh(key.trim()).unwrap();
    stemma_core::protocol::RefList::try_new(
        visible(),
        key,
        stemma_core::protocol::FormerKeys::none(),
        Vec::new(),
    )
    .unwrap()
    .encode()
}

/// A step that seals the submitted statement as number `number`, after the record entry 1.
fn hold(number: u64, hub_key: String) -> Step {
    Box::new(move |request: &Received| {
        let statement = stemma_core::protocol::statement::Statement::parse(&request.body).unwrap();
        let lines = stemma_core::protocol::held::HubLines {
            number,
            time: 1_764_000_000,
            register: register(),
            record: 1,
            actor: Identity::human("daniel").unwrap(),
        };
        let held = stemma_core::protocol::held::HeldStatement::seal(
            statement,
            lines,
            &SshKeygen::new(&hub_key),
        )
        .unwrap();
        message(held.encode())
    })
}

/// A clone with the remote `origin` at the scripted hub, which answers `steps` after the list of
/// references of `remote add`.
fn clone_with_remote(keys: &Keys, steps: impl FnOnce(&HubAddress) -> Vec<Step>) -> (Dir, Hub) {
    clone_with_remote_at(keys, "course/exercise-1", steps)
}

/// [`clone_with_remote`] with the repository at `path` on the scripted hub.
fn clone_with_remote_at(
    keys: &Keys,
    path: &str,
    steps: impl FnOnce(&HubAddress) -> Vec<Step>,
) -> (Dir, Hub) {
    let refs = refs_of(keys);
    let hub = Hub::start(|hub| {
        let mut all: Vec<Step> = vec![always(message(refs))];
        all.extend(steps(hub));
        all
    });
    let clone = common::repository();
    let address = format!("{}/{path}", hub.address);
    let added = run(
        clone.path(),
        &[
            "remote",
            "add",
            "origin",
            &address,
            "--actor",
            common::ACTOR,
        ],
    );
    assert_eq!(added.code, 0, "{}", added.stderr);
    (clone, hub)
}

#[test]
fn remote_visibility_signs_in_and_submits_after_the_last_visibility_statement() {
    let Some(keys) = keys() else { return };
    let refs = refs_of(&keys);
    let hub_key = keys.hub.clone();
    let (clone, hub) = clone_with_remote(&keys, |hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(refs)));
        steps.push(always(message(Vec::new())));
        steps.push(hold(1, hub_key));
        steps
    });
    let result = run(
        clone.path(),
        &[
            "remote",
            "visibility",
            "origin",
            "public",
            "--key",
            &keys.owner,
            "--actor",
            common::ACTOR,
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    let received = hub.received();
    let submitted =
        stemma_core::protocol::statement::Statement::parse(&received.last().unwrap().body).unwrap();
    let text = String::from_utf8(submitted.encode()).unwrap();
    assert!(
        text.contains(&format!(
            "statement visibility\nrepository {}\nvisibility public\nprevious -\n",
            visible()
        )),
        "{text}"
    );
    assert_eq!(
        result.stdout,
        format!(
            "{{\"schema\":1,\"remote\":\"origin\",\"repository\":\"{}\",\
             \"visibility\":\"public\",\"statement\":\"{}\",\"number\":1}}\n",
            visible(),
            submitted.hash()
        )
    );
    let paths: Vec<_> = hub
        .paths()
        .into_iter()
        .skip(1)
        .map(|(method, path, bearer)| format!("{method} {path} {bearer}"))
        .collect();
    assert_eq!(
        paths,
        [
            "POST /course/exercise-1/challenge false",
            "POST /course/exercise-1/token false",
            "GET /course/exercise-1/refs true",
            "POST /course/exercise-1/statements/range true",
            "POST /course/exercise-1/statements true",
        ]
    );
}

#[test]
fn remote_visibility_ends_with_1_for_a_refusal_and_6_for_a_later_statement() {
    let Some(keys) = keys() else { return };
    use stemma_core::protocol::held::StatementRefusal;
    for (refusal, code, said) in [
        (
            StatementRefusal::PrivateOnly,
            1,
            "the namespace takes private repositories only",
        ),
        // The hub refuses a namespace repository too, behind the check of the client
        // (STEMMA-414).
        (
            StatementRefusal::NamespaceRepository,
            1,
            "the namespace repository of a namespace, which is never public",
        ),
        (
            StatementRefusal::Unchanged,
            1,
            "has that visibility already",
        ),
        (
            StatementRefusal::Previous(None),
            1,
            "the statements of the hub went back",
        ),
        (
            StatementRefusal::Previous(Some(
                "b3:7e250d7dc625f59493d35286172f438b64d0eb9d8c5560a82e50cf0f5229121f"
                    .parse()
                    .unwrap(),
            )),
            6,
            "a later call",
        ),
    ] {
        let refs = refs_of(&keys);
        let (clone, _hub) = clone_with_remote(&keys, |hub| {
            let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
            steps.push(always(message(refs)));
            steps.push(always(message(Vec::new())));
            steps.push(always(refused(
                "403 Forbidden",
                ErrorMessage::StatementRefused(refusal),
            )));
            steps
        });
        let result = run(
            clone.path(),
            &[
                "remote",
                "visibility",
                "origin",
                "public",
                "--key",
                &keys.owner,
                "--actor",
                common::ACTOR,
            ],
        );
        assert_eq!(result.code, code, "{}", result.stderr);
        assert!(result.stderr.contains(said), "{}", result.stderr);
        assert!(result.stdout.is_empty(), "{}", result.stdout);
    }
    // A hub that holds another statement than the one it was sent may hold the one sent as well.
    let refs = refs_of(&keys);
    let hub_key = keys.hub.clone();
    let owner = keys.owner.clone();
    let (clone, _hub) = clone_with_remote(&keys, |hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(refs)));
        steps.push(always(message(Vec::new())));
        steps.push(Box::new(move |_: &Received| {
            let other = stemma_core::protocol::statement::Statement::sign(
                stemma_core::protocol::statement::Body::Visibility(
                    stemma_core::protocol::statement::VisibilityChange::new(
                        Some(visible()),
                        Visibility::Private,
                        None,
                    ),
                ),
                &SshKeygen::new(&owner),
            )
            .unwrap();
            let lines = stemma_core::protocol::held::HubLines {
                number: 1,
                time: 1_764_000_000,
                register: register(),
                record: 1,
                actor: Identity::human("daniel").unwrap(),
            };
            let held = stemma_core::protocol::held::HeldStatement::seal(
                other,
                lines,
                &SshKeygen::new(&hub_key),
            )
            .unwrap();
            message(held.encode())
        }));
        steps
    });
    let result = run(
        clone.path(),
        &[
            "remote",
            "visibility",
            "origin",
            "public",
            "--key",
            &keys.owner,
            "--actor",
            common::ACTOR,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("so the hub may hold it"),
        "{}",
        result.stderr
    );
    // A visibility other than public or private is a usage error.
    let clone = common::repository();
    let result = run(
        clone.path(),
        &[
            "remote",
            "visibility",
            "origin",
            "internal",
            "--key",
            &keys.owner,
            "--actor",
            common::ACTOR,
        ],
    );
    assert_eq!(result.code, 2, "{}", result.stderr);
}

#[test]
fn remote_visibility_ends_with_6_for_a_gateway_that_fails_before_the_statement_is_sent() {
    let Some(keys) = keys() else { return };
    // A 502 to the reading of the statements, before the statement is sent: a later call can
    // succeed (STEMMA-382). A 502 to the submission itself is 1, as the gateway may have passed
    // the statement on, and a later call is then refused with `unchanged`.
    for (sent, code, said) in [
        (false, 6, "a later call can succeed"),
        (true, 1, "so the hub may hold it"),
    ] {
        let refs = refs_of(&keys);
        let (clone, _hub) = clone_with_remote(&keys, |hub| {
            let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
            steps.push(always(message(refs)));
            if sent {
                steps.push(always(message(Vec::new())));
            }
            steps.push(always(("502 Bad Gateway", "", Vec::new())));
            steps
        });
        let result = run(
            clone.path(),
            &[
                "remote",
                "visibility",
                "origin",
                "public",
                "--key",
                &keys.owner,
                "--actor",
                common::ACTOR,
            ],
        );
        assert_eq!(result.code, code, "{}", result.stderr);
        assert!(result.stderr.contains(said), "{}", result.stderr);
        assert!(result.stdout.is_empty(), "{}", result.stdout);
    }
}

// A namespace repository is never public (ADR-027, STEMMA-410).
#[test]
fn remote_visibility_refuses_to_make_a_namespace_repository_public_before_the_sign_in() {
    let Some(keys) = keys() else { return };
    let refs = refs_of(&keys);
    let hub_key = keys.hub.clone();
    // The hub would answer a sign-in and a submission, so that a request after the list of
    // references of `remote add` would be recorded.
    let (clone, hub) = clone_with_remote_at(&keys, "course/namespace", |hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(refs)));
        steps.push(always(message(Vec::new())));
        steps.push(hold(1, hub_key));
        steps
    });
    let visibility = |visibility: &str| {
        run(
            clone.path(),
            &[
                "remote",
                "visibility",
                "origin",
                visibility,
                "--key",
                &keys.owner,
                "--actor",
                common::ACTOR,
            ],
        )
    };
    let result = visibility("public");
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("never public (ADR-027)")
            && result.stderr.contains("nothing was sent"),
        "{}",
        result.stderr
    );
    assert!(result.stdout.is_empty(), "{}", result.stdout);
    // The hub saw the list of references of `remote add` and nothing after it.
    assert_eq!(hub.paths().len(), 1, "{:?}", hub.paths());
    // A change to private is the hub's to answer.
    let result = visibility("private");
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        hub.paths()
            .last()
            .map(|(method, path, _)| format!("{method} {path}")),
        Some("POST /course/namespace/statements".to_owned())
    );
}

#[test]
fn list_says_that_a_public_repository_acts_as_private_for_an_owner() {
    let Some(keys) = keys() else { return };
    let private_only = |hub: &HubAddress, keys: &Keys| {
        let body = NamespaceBody::Act {
            namespace: id(),
            after: 1,
            act: Act::PrivateOnly { on: true },
        };
        let statement =
            NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
        let mut list = reservation(hub, &keys.hub).encode();
        list.extend(seal(statement, 2, &keys.hub).encode());
        list
    };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(always(message(private_only(hub, &keys))));
        steps
    });
    let args = [
        "namespace",
        "list",
        &hub.address,
        "course",
        "--key",
        &keys.owner,
    ];
    let result = run(keys.dir.path(), &args);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "exercise-1 {} private\n\
             exercise-2 {} public (acts as private: private only) frozen: the exam runs until \
             12:00\n",
            repository_id(0x01),
            repository_id(0x02)
        )
    );
    // A sender that is no owner does not learn the setting, and the list stands as it is.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::NotOwner {
                register: register(),
            }),
        )));
        steps
    });
    let mut args = args.to_vec();
    args[2] = &hub.address;
    args.push("--json");
    let result = run(keys.dir.path(), &args);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .contains("\"private_only\":null,\"private_only_read\":\"refused\",")
            && result
                .stdout
                .contains("\"visibility\":\"public\",\"acts_as_private\":null,"),
        "{}",
        result.stdout
    );
}

#[test]
fn list_as_owner_names_private_only_in_json_and_asks_nothing_more_without_a_public_repository() {
    let Some(keys) = keys() else { return };
    let statements_with = |hub: &HubAddress, keys: &Keys, on: bool| {
        let body = NamespaceBody::Act {
            namespace: id(),
            after: 1,
            act: Act::PrivateOnly { on },
        };
        let statement =
            NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
        let mut list = reservation(hub, &keys.hub).encode();
        list.extend(seal(statement, 2, &keys.hub).encode());
        list
    };
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(always(message(statements_with(hub, &keys, true))));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "list",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .contains("\"private_only\":true,\"private_only_read\":\"read\","),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains("\"visibility\":\"private\",\"acts_as_private\":false,")
            && result
                .stdout
                .contains("\"visibility\":\"public\",\"acts_as_private\":true,"),
        "{}",
        result.stdout
    );
    // A list of private repositories alone needs no second request.
    let private = RepositoryList::try_new(vec![ListedRepository::try_new(
        name("exercise-1"),
        repository_id(0x01),
        Visibility::Private,
        None,
    )
    .unwrap()])
    .unwrap();
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(private.encode())));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "list",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(hub.received().len(), 3);
    // A failure of the second reading, other than `not-owner`, fails the command.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(always(("503 Service Unavailable", "", Vec::new())));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "list",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(result.stdout.is_empty(), "{}", result.stdout);
    assert!(
        result
            .stderr
            .contains("the statements of the namespace, read for \"private only\""),
        "{}",
        result.stderr
    );
    // So does a list of statements that does not fold: here its act has the wrong number.
    let hub = Hub::start(|hub| {
        let body = NamespaceBody::Act {
            namespace: id(),
            after: 1,
            act: Act::PrivateOnly { on: true },
        };
        let statement =
            NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
        let mut list = reservation(hub, &keys.hub).encode();
        list.extend(seal(statement, 3, &keys.hub).encode());
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(always(message(list)));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "list",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
            "--json",
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(result.stdout.is_empty(), "{}", result.stdout);
    assert!(
        result
            .stderr
            .contains("the statements of the namespace, read for \"private only\""),
        "{}",
        result.stderr
    );
}

#[test]
fn show_names_released_names_of_the_namespace_and_a_repository_in_json() {
    let Some(keys) = keys() else { return };
    let hub = Hub::start(|hub| {
        let acts = [
            Act::NameRelease {
                repository: None,
                name: name("course"),
            },
            Act::NameRelease {
                repository: Some(repository_id(0x01)),
                name: name("exercise-0"),
            },
        ];
        let mut list = renamed_course(hub, &keys);
        for (index, act) in acts.into_iter().enumerate() {
            let after = index as u64 + 2;
            let body = NamespaceBody::Act {
                namespace: id(),
                after,
                act,
            };
            let statement =
                NamespaceStatement::sign(hub.clone(), body, &SshKeygen::new(&keys.owner)).unwrap();
            list.extend(seal(statement, after + 1, &keys.hub).encode());
        }
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(list.clone())));
        steps.extend(sign_in(hub));
        steps.push(always(message(list)));
        steps
    });
    let args = [
        "namespace",
        "show",
        &hub.address,
        "course-archive",
        "--key",
        &keys.owner,
    ];
    let result = run(keys.dir.path(), &args);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result.stdout.ends_with(&format!(
            "released exercise-0 of repository {}\n",
            repository_id(0x01)
        )),
        "{}",
        result.stdout
    );
    let mut json = args.to_vec();
    json.push("--json");
    let result = run(keys.dir.path(), &json);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .contains("\"names\":[\"course\",\"course-archive\"],\"released\":[\"course\"],"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains(&format!(
            "{{\"id\":\"{}\",\"names\":[],\"released\":[\"exercise-0\"],",
            repository_id(0x01)
        )),
        "{}",
        result.stdout
    );
}

#[test]
fn list_says_when_private_only_stays_unknown_to_a_signed_in_sender() {
    let Some(keys) = keys() else { return };
    // Without a register of the namespace repository, the hub answers `no-main`.
    let hub = Hub::start(|hub| {
        let mut steps = sign_in(hub).into_iter().collect::<Vec<_>>();
        steps.push(always(message(listed().encode())));
        steps.push(always(refused(
            "403 Forbidden",
            ErrorMessage::NamespaceRefused(Refused::NoMain),
        )));
        steps
    });
    let result = run(
        keys.dir.path(),
        &[
            "namespace",
            "list",
            &hub.address,
            "course",
            "--key",
            &keys.owner,
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .ends_with("private only: unknown; only owners read the statements of the namespace\n"),
        "{}",
        result.stdout
    );
    assert!(
        !result.stdout.contains("acts as private"),
        "{}",
        result.stdout
    );
}
