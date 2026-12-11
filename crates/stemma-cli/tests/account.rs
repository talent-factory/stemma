//! Process tests of `account bind` and `account remove-key` (STEMMA-341) against a scripted hub on
//! a loopback socket: it answers each request with the next answer of its script and records what
//! the client sent. The fixture is written for these tests with the standard library and names no
//! identity provider; the end-to-end tests against a real hub live in stemma-hub (ADR-022).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use common::{run, Dir};
use stemma_core::protocol::account::{Handle, UserCode, VerificationUri};
use stemma_core::protocol::account::{Poll, PollAnswer, Refused, RemovalStart, Started};
use stemma_core::protocol::namespace::Name;
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::sign_in::{Challenge, Nonce, Token, TokenAnswer};
use stemma_core::protocol::ErrorMessage;
use stemma_core::signature::PublicKey;

/// An Ed25519 public key, made for tests; nobody here holds its private half.
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIjwWEZ4603dDnTO8ilPzaYzYG5PnbKb6TxOzauTQ9du";

const MESSAGE: &str = "application/vnd.stemma.message";
const ERROR: &str = "application/vnd.stemma.error";

/// The handle of the scripted hub.
const HANDLE: &str = "aGFuZGxlLW9mLXRoZS1odWI";

/// In place of the media type of a reply: no body, and `WWW-Authenticate: Bearer`.
const BEARER: &str = "bearer";

/// One answer of the script: the status line, the media type (empty for none, [`BEARER`] for a
/// 401 of a token), and the body.
type Reply = (&'static str, &'static str, Vec<u8>);

/// One request as the hub received it.
#[derive(Debug, Clone)]
struct Received {
    method: String,
    path: String,
    bearer: bool,
    body: Vec<u8>,
}

/// The scripted hub: it answers each connection with the next reply and closes it.
struct Hub {
    address: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Hub {
    /// Starts the hub with a script that `replies` builds from its address.
    fn start(replies: impl FnOnce(&HubAddress) -> Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let script = replies(&HubAddress::try_new(address.clone()).unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        thread::spawn(move || {
            for (reply, stream) in script.into_iter().zip(listener.incoming()) {
                let Ok(stream) = stream else { return };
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
                // The client streams a body in chunks.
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
                log.lock().unwrap().push(Received {
                    method,
                    path,
                    bearer,
                    body,
                });
                let (status, kind, bytes) = reply;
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
}

fn handle() -> Handle {
    Handle::try_new(HANDLE).unwrap()
}

/// The answer to a start: poll after one second, the code counts 600 seconds.
fn started() -> Reply {
    let started = Started::new(
        VerificationUri::try_new("https://id.example.org/device").unwrap(),
        UserCode::try_new("WDJB-MJHT").unwrap(),
        1.try_into().unwrap(),
        600.try_into().unwrap(),
        handle(),
    );
    ("200 OK", MESSAGE, started.encode())
}

fn answer(state: PollAnswer) -> Reply {
    ("200 OK", MESSAGE, state.encode())
}

fn daniel() -> Name {
    Name::try_new("daniel").unwrap()
}

fn refused(status: &'static str, reason: Refused) -> Reply {
    (status, ERROR, ErrorMessage::AccountRefused(reason).encode())
}

fn fingerprint() -> String {
    PublicKey::from_openssh(KEY)
        .unwrap()
        .fingerprint()
        .to_string()
}

fn remove(hub: &Hub, place: &Path, extra: &[&str]) -> common::Run {
    let mut args = vec!["account", "remove-key", hub.address.as_str(), KEY];
    args.extend_from_slice(extra);
    run(place, &args)
}

#[test]
fn remove_key_shows_the_code_polls_without_a_token_and_names_the_account() {
    let hub = Hub::start(|_| {
        vec![
            started(),
            answer(PollAnswer::Pending(1.try_into().unwrap())),
            answer(PollAnswer::Removed(daniel())),
        ]
    });
    let place = Dir::new();
    let result = remove(&hub, place.path(), &[]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "Removed the key {} from the account daniel on {}\n",
            fingerprint(),
            hub.address
        )
    );
    assert!(
        result
            .stderr
            .contains("open https://id.example.org/device and enter the code WDJB-MJHT"),
        "{}",
        result.stderr
    );
    // The handle is not for the human.
    assert!(!result.stderr.contains(HANDLE), "{}", result.stderr);
    let received = hub.received();
    let key = PublicKey::from_openssh(KEY).unwrap();
    let poll = Poll::new(handle()).encode();
    let sent: Vec<_> = received
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str(), r.bearer, r.body.clone()))
        .collect();
    assert_eq!(
        sent,
        [
            (
                "POST",
                "/api/account/remove-key",
                false,
                RemovalStart::new(key).encode()
            ),
            ("POST", "/api/account/poll", false, poll.clone()),
            ("POST", "/api/account/poll", false, poll),
        ]
    );
    // Nothing was written where the command ran.
    assert_eq!(std::fs::read_dir(place.path()).unwrap().count(), 0);
}

#[test]
fn remove_key_prints_one_json_object_and_reads_a_key_file() {
    let hub = Hub::start(|_| vec![started(), answer(PollAnswer::Removed(daniel()))]);
    let place = Dir::new();
    let file = place.path().join("lost.pub");
    std::fs::write(&file, format!("{KEY} laptop\n")).unwrap();
    let result = run(
        place.path(),
        &[
            "account",
            "remove-key",
            &hub.address,
            file.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!(
            "{{\"schema\":1,\"hub\":\"{}\",\"state\":\"removed\",\"account\":\"daniel\",\
             \"key\":\"{KEY}\",\"fingerprint\":\"{}\"}}\n",
            hub.address,
            fingerprint()
        )
    );
}

/// The key of a lost hardware token is given in the same way as that of a file.
#[test]
fn remove_key_takes_a_token_key_on_the_command_line() {
    let hub = Hub::start(|_| vec![started(), answer(PollAnswer::Removed(daniel()))]);
    let place = Dir::new();
    let key = common::NO_TOUCH_KEY;
    let result = run(place.path(), &["account", "remove-key", &hub.address, key]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let key = PublicKey::from_openssh(key).unwrap();
    assert!(
        result.stdout.contains(&key.fingerprint().to_string()),
        "{}",
        result.stdout
    );
    assert_eq!(hub.received()[0].body, RemovalStart::new(key).encode());
}

#[test]
fn a_refusal_at_the_poll_ends_with_1_and_its_reason() {
    for (reason, words) in [
        (Refused::Expired, "the code expired"),
        (Refused::Denied, "denied at the identity provider"),
        (Refused::NotBound, "bound to no account of this human"),
    ] {
        let hub = Hub::start(|_| vec![started(), refused("403 Forbidden", reason.clone())]);
        let result = remove(&hub, Dir::new().path(), &[]);
        assert_eq!(result.code, 1, "{reason:?}: {}", result.stderr);
        assert!(result.stderr.contains(words), "{}", result.stderr);
        assert!(
            result.stderr.contains("nothing was changed"),
            "{}",
            result.stderr
        );
        assert_eq!(result.stdout, "");
    }
}

#[test]
fn a_provider_that_the_hub_cannot_reach_and_a_busy_hub_end_with_6() {
    let hub = Hub::start(|_| vec![refused("502 Bad Gateway", Refused::Provider)]);
    let result = remove(&hub, Dir::new().path(), &[]);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("could not reach its identity provider"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("a later call can succeed"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|_| vec![("503 Service Unavailable", "", Vec::new())]);
    let result = remove(&hub, Dir::new().path(), &[]);
    assert_eq!(result.code, 6, "{}", result.stderr);

    // A hub without a provider is a refusal: a later call does not help.
    let hub = Hub::start(|_| vec![refused("403 Forbidden", Refused::NoProvider)]);
    let result = remove(&hub, Dir::new().path(), &[]);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("no identity provider"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_key_that_cannot_be_read_sends_nothing() {
    let hub = Hub::start(|_| vec![started()]);
    let place = Dir::new();
    let result = run(
        place.path(),
        &["account", "remove-key", &hub.address, "no-such-key.pub"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("cannot read the key file"),
        "{}",
        result.stderr
    );
    assert!(hub.received().is_empty());
}

#[test]
fn an_invalid_hub_or_name_is_a_usage_error() {
    let place = Dir::new();
    let result = run(place.path(), &["account", "remove-key", "hub.example", KEY]);
    assert_eq!(result.code, 2, "{}", result.stderr);
    let result = run(
        place.path(),
        &[
            "account",
            "bind",
            "https://hub.example",
            "--key",
            "id",
            "--name",
            "Daniel",
        ],
    );
    assert_eq!(result.code, 2, "{}", result.stderr);
    assert!(result.stderr.contains("--name"), "{}", result.stderr);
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

fn sign_in(hub: &HubAddress) -> [Reply; 2] {
    let challenge = Challenge::new(hub.clone(), Nonce::try_new([7; 16]).unwrap());
    let token = TokenAnswer::new(
        Token::try_new("dG9rZW4tb2YtdGhlLWh1Yg").unwrap(),
        600.try_into().unwrap(),
    );
    [
        ("200 OK", MESSAGE, challenge.encode()),
        ("200 OK", MESSAGE, token.encode()),
    ]
}

#[test]
fn bind_signs_in_sends_the_token_with_the_start_alone_and_names_the_account() {
    let keys = Dir::new();
    let Some(key) = generate_key(keys.path(), "daniel") else {
        return;
    };
    let hub = Hub::start(|hub| {
        let mut replies = sign_in(hub).to_vec();
        replies.extend([started(), answer(PollAnswer::Bound(daniel()))]);
        replies
    });
    let result = run(
        keys.path(),
        &[
            "account",
            "bind",
            &hub.address,
            "--key",
            &key,
            "--name",
            "daniel",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    let public = std::fs::read_to_string(format!("{key}.pub")).unwrap();
    let fingerprint = PublicKey::from_openssh(public.trim())
        .unwrap()
        .fingerprint()
        .to_string();
    assert_eq!(
        result.stdout,
        format!(
            "Bound the key {fingerprint} to the account daniel on {}\n",
            hub.address
        )
    );
    assert!(
        result.stderr.contains("To bind the key"),
        "{}",
        result.stderr
    );
    let received = hub.received();
    let sent: Vec<_> = received
        .iter()
        .map(|r| (r.path.as_str(), r.bearer))
        .collect();
    assert_eq!(
        sent,
        [
            ("/api/challenge", false),
            ("/api/token", false),
            ("/api/account/bind", true),
            ("/api/account/poll", false),
        ]
    );
    assert_eq!(received[2].body, b"stemma-protocol 1\nname daniel\n");
}

#[test]
fn bind_without_a_name_and_a_refused_name_ends_with_1() {
    let keys = Dir::new();
    let Some(key) = generate_key(keys.path(), "daniel") else {
        return;
    };
    let hub = Hub::start(|hub| {
        let mut replies = sign_in(hub).to_vec();
        replies.extend([started(), refused("403 Forbidden", Refused::NameMissing)]);
        replies
    });
    let result = run(
        keys.path(),
        &["account", "bind", &hub.address, "--key", &key],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(result.stderr.contains("pass a name"), "{}", result.stderr);
    assert_eq!(hub.received()[2].body, b"stemma-protocol 1\nname -\n");
}

#[test]
fn a_hub_without_accounts_and_a_hub_that_limits_say_so() {
    let hub = Hub::start(|_| vec![("404 Not Found", "", Vec::new())]);
    let result = remove(&hub, Dir::new().path(), &[]);
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("the hub serves no accounts at this address"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|_| vec![("429 Too Many Requests", "", Vec::new())]);
    let result = remove(&hub, Dir::new().path(), &[]);
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result.stderr.contains("a later call can succeed"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_key_line_of_another_type_is_reported_as_such_and_nothing_is_sent() {
    let hub = Hub::start(|_| vec![started()]);
    let result = run(
        Dir::new().path(),
        &[
            "account",
            "remove-key",
            &hub.address,
            "ssh-rsa AAAAB3NzaC1yc2E",
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("cannot be read as a key line"),
        "{}",
        result.stderr
    );
    assert!(hub.received().is_empty());
    // A type without the prefix `ssh-` is a key line as well.
    let result = run(
        Dir::new().path(),
        &[
            "account",
            "remove-key",
            &hub.address,
            "ecdsa-sha2-nistp256 AAAAE2VjZHNh",
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("cannot be read as a key line"),
        "{}",
        result.stderr
    );
    assert!(hub.received().is_empty());
}

#[test]
fn a_key_file_is_read_whatever_its_name() {
    let hub = Hub::start(|_| vec![started(), answer(PollAnswer::Removed(daniel()))]);
    let place = Dir::new();
    std::fs::create_dir(place.path().join("ssh-keys")).unwrap();
    std::fs::write(place.path().join("ssh-keys/old.pub"), format!("{KEY}\n")).unwrap();
    let result = run(
        place.path(),
        &["account", "remove-key", &hub.address, "ssh-keys/old.pub"],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
}

#[test]
fn a_refused_sign_in_ends_with_6_and_a_blocked_key_with_1() {
    let keys = Dir::new();
    let Some(key) = generate_key(keys.path(), "daniel") else {
        return;
    };
    let hub = Hub::start(|hub| {
        let [challenge, _] = sign_in(hub);
        vec![challenge, ("401 Unauthorized", BEARER, Vec::new())]
    });
    let result = run(
        keys.path(),
        &["account", "bind", &hub.address, "--key", &key],
    );
    // A refused sign-in (ADR-024): a new one can succeed.
    assert_eq!(result.code, 6, "{}", result.stderr);
    assert!(
        result.stderr.contains("nothing was bound"),
        "{}",
        result.stderr
    );

    let hub = Hub::start(|hub| {
        let mut replies = sign_in(hub).to_vec();
        replies.push(("403 Forbidden", ERROR, ErrorMessage::KeyBlocked.encode()));
        replies
    });
    let result = run(
        keys.path(),
        &["account", "bind", &hub.address, "--key", &key],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    assert!(
        result.stderr.contains("blocked the key"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("nothing was changed"),
        "{}",
        result.stderr
    );
}
