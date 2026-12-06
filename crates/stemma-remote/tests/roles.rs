//! The roles of a transport above the repository (ADR-030): a transport opened for the hub or
//! for a namespace signs in below `<hub>/api` or `<hub>/<namespace>/api` with the procedure of
//! the core, sends its requests below that prefix (STEMMA-360), and sends no request of another
//! role.

mod support;

use std::io;
use std::num::NonZeroU64;
use std::time::Duration;

use ssh_key::private::Ed25519Keypair;
use ssh_key::{HashAlg, LineEnding, PrivateKey};
use stemma_core::protocol::namespace::Name;
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::sign_in::{Challenge, Nonce, Token, TokenAnswer};
use stemma_core::signature::{self, PublicKey, SignError, Signature, Signer};
use stemma_core::transport::{
    sign_in, Answer, HubTransport, NamespaceTransport, Transport, TransportError,
};
use stemma_remote::{
    ClientError, HttpTransport, Status, Timeouts, ERROR_MEDIA_TYPE, MESSAGE_MEDIA_TYPE,
};
use support::{example, message, response, Action, Responder, REPOSITORY_PATH};

/// A signer with a key from a fixed seed, so the test needs no key file and no `ssh-keygen`.
struct Seeded(PrivateKey);

impl Seeded {
    fn new() -> Self {
        Self(PrivateKey::from(Ed25519Keypair::from_seed(&[3; 32])))
    }

    fn public(&self) -> PublicKey {
        PublicKey::from_openssh(&self.0.public_key().to_openssh().unwrap()).unwrap()
    }
}

impl Signer for Seeded {
    fn sign(&self, message: &[u8]) -> Result<Signature, SignError> {
        let signed = self
            .0
            .sign(signature::NAMESPACE, HashAlg::Sha512, message)
            .unwrap();
        Ok(Signature::from_armored(&signed.to_pem(LineEnding::LF).unwrap()).unwrap())
    }
}

/// The address of the hub of a responder: its address without the path of the repository.
fn hub_of(responder: &Responder) -> HubAddress {
    let address = responder.address();
    HubAddress::try_new(address.strip_suffix(REPOSITORY_PATH).unwrap()).unwrap()
}

fn challenge_for(hub: &HubAddress) -> Vec<u8> {
    Challenge::new(hub.clone(), Nonce::try_new([7; 16]).unwrap()).encode()
}

fn token_answer() -> Vec<u8> {
    TokenAnswer::new(
        Token::try_new("dG9rZW4tb2YtYS1yb2xl").unwrap(),
        NonZeroU64::new(60).unwrap(),
    )
    .encode()
}

/// Runs a sign-in over `open(hub)` against a responder, and returns the paths it was sent to.
fn sign_in_paths(open: impl Fn(&HubAddress) -> HttpTransport) -> Vec<(String, String)> {
    let responder = Responder::start_with(|address| {
        let hub = HubAddress::try_new(address.strip_suffix(REPOSITORY_PATH).unwrap()).unwrap();
        vec![
            Action::Respond(message(&challenge_for(&hub))),
            Action::Respond(message(&token_answer())),
        ]
    });
    let hub = hub_of(&responder);
    let mut transport = open(&hub);
    let key = Seeded::new();
    let lifetime = sign_in(&mut transport, &hub, &key.public(), &key).unwrap();
    assert_eq!(lifetime, Duration::from_secs(60));
    assert!(transport.holds_token());
    let requests = responder.requests();
    // Neither request of the sign-in carries a token.
    assert!(requests
        .iter()
        .all(|request| request.header("authorization").is_none()));
    requests
        .into_iter()
        .map(|request| (request.method, request.path))
        .collect()
}

fn post(path: &str) -> (String, String) {
    ("POST".to_owned(), path.to_owned())
}

#[test]
fn the_sign_in_lies_below_the_address_of_every_role() {
    let namespace = Name::try_new("talent-factory").unwrap();
    assert_eq!(
        sign_in_paths(|hub| HttpTransport::hub(hub, None, Timeouts::DEFAULT).unwrap()),
        [post("/api/challenge"), post("/api/token")]
    );
    assert_eq!(
        sign_in_paths(|hub| {
            HttpTransport::namespace(hub, &namespace, None, Timeouts::DEFAULT).unwrap()
        }),
        [
            post("/talent-factory/api/challenge"),
            post("/talent-factory/api/token")
        ]
    );
    assert_eq!(
        sign_in_paths(|hub| {
            let address = format!("{}{REPOSITORY_PATH}", hub.as_str());
            HttpTransport::new(&support::remote(&address, None), Timeouts::DEFAULT).unwrap()
        }),
        [
            post(&format!("{REPOSITORY_PATH}/challenge")),
            post(&format!("{REPOSITORY_PATH}/token"))
        ]
    );
}

#[test]
fn a_transport_above_the_repository_sends_no_request_of_a_repository() {
    let responder = Responder::start(vec![Action::Respond(message(b"unused"))]);
    let hub = hub_of(&responder);
    let namespace = Name::try_new("talent-factory").unwrap();
    for mut transport in [
        HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap(),
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap(),
    ] {
        for error in [
            transport.refs().unwrap_err(),
            transport.fetch(&mut &b"want"[..]).unwrap_err(),
            transport.upload(&mut &b"objects"[..]).unwrap_err(),
        ] {
            let TransportError::Carrier(io) = &error else {
                panic!("expected a failure of the carrier, got {error:?}");
            };
            assert_eq!(io.kind(), io::ErrorKind::Unsupported, "{error}");
        }
        assert_eq!(transport.last_status(), None);
    }
    assert!(responder.requests().is_empty(), "a request was sent");
    let mut transport = HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap();
    assert_eq!(
        transport.refs().unwrap_err().to_string(),
        "the transport failed: this transport is opened for a hub, which has no endpoint `refs`"
    );
}

#[test]
fn a_hub_with_http_towards_another_host_is_refused_for_every_role() {
    let hub = HubAddress::try_new("http://hub.example").unwrap();
    let namespace = Name::try_new("talent-factory").unwrap();
    for error in [
        HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap_err(),
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap_err(),
    ] {
        assert!(
            matches!(&error, ClientError::PlainHttp(address) if address == "http://hub.example"),
            "{error:?}"
        );
    }
}

// The accounts of a hub (ADR-030, STEMMA-341).

/// Reads an answer to its end, and says whether it is a message.
fn read_all(answer: stemma_core::transport::Answer<'_>) -> (bool, Vec<u8>) {
    use stemma_core::transport::Answer;
    let (is_message, mut body) = match answer {
        Answer::Message(body) => (true, body),
        Answer::Error(body) => (false, body),
    };
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut body, &mut bytes).unwrap();
    (is_message, bytes)
}

#[test]
fn the_requests_of_an_account_lie_below_api_account_and_only_the_binding_carries_the_token() {
    let started = example("account-started");
    let pending = example("account-pending");
    let bound = example("account-bound");
    let responder = Responder::start_with(|address| {
        let hub = HubAddress::try_new(address.strip_suffix(REPOSITORY_PATH).unwrap()).unwrap();
        vec![
            Action::Respond(message(&challenge_for(&hub))),
            Action::Respond(message(&token_answer())),
            Action::Respond(message(started)),
            Action::Respond(message(pending)),
            Action::Respond(message(started)),
            Action::Respond(message(bound)),
        ]
    });
    let hub = hub_of(&responder);
    let mut transport = HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap();
    let key = Seeded::new();
    sign_in(&mut transport, &hub, &key.public(), &key).unwrap();
    let bind = example("account-bind");
    let removal = example("account-remove-key");
    let poll = example("account-poll");
    // The transport holds a token from here on, and sends it with the binding alone.
    assert_eq!(
        read_all(transport.bind_account(&mut &bind[..]).unwrap()),
        (true, started.to_vec())
    );
    assert_eq!(
        read_all(transport.poll_account(&mut &poll[..]).unwrap()),
        (true, pending.to_vec())
    );
    assert_eq!(
        read_all(transport.remove_key(&mut &removal[..]).unwrap()),
        (true, started.to_vec())
    );
    assert_eq!(
        read_all(transport.poll_account(&mut &poll[..]).unwrap()),
        (true, bound.to_vec())
    );
    let requests = &responder.requests()[2..];
    let sent: Vec<_> = requests
        .iter()
        .map(|request| {
            (
                request.method.as_str(),
                request.path.as_str(),
                request.header("authorization").is_some(),
                request.body.as_slice(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            ("POST", "/api/account/bind", true, bind),
            ("POST", "/api/account/poll", false, poll),
            ("POST", "/api/account/remove-key", false, removal),
            ("POST", "/api/account/poll", false, poll),
        ]
    );
}

#[test]
fn a_failure_of_the_identity_provider_is_a_502_whose_error_is_handed_over() {
    let error = example("error-account-refused-provider");
    let responder = Responder::start(vec![Action::Respond(response(
        502,
        &[("Content-Type", ERROR_MEDIA_TYPE)],
        error,
    ))]);
    let hub = hub_of(&responder);
    let mut transport = HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap();
    let removal = example("account-remove-key");
    assert_eq!(
        read_all(transport.remove_key(&mut &removal[..]).unwrap()),
        (false, error.to_vec())
    );
    assert_eq!(transport.last_status(), Some(&Status::BadGateway));
}

#[test]
fn a_transport_of_another_role_sends_no_request_of_an_account() {
    let responder = Responder::start(vec![]);
    let hub = hub_of(&responder);
    let namespace = Name::try_new("talent-factory").unwrap();
    let address = format!("{}{REPOSITORY_PATH}", hub.as_str());
    for mut transport in [
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap(),
        HttpTransport::new(&support::remote(&address, None), Timeouts::DEFAULT).unwrap(),
    ] {
        for error in [
            transport.bind_account(&mut &b"x"[..]).unwrap_err(),
            transport.remove_key(&mut &b"x"[..]).unwrap_err(),
            transport.poll_account(&mut &b"x"[..]).unwrap_err(),
        ] {
            let TransportError::Carrier(io) = &error else {
                panic!("expected a failure of the carrier, got {error:?}");
            };
            assert_eq!(io.kind(), io::ErrorKind::Unsupported, "{error}");
        }
    }
    assert!(responder.requests().is_empty(), "a request was sent");
}

// The requests of a namespace (ADR-030, STEMMA-360).

fn body(answer: Answer<'_>) -> Vec<u8> {
    let Answer::Message(mut body) = answer else {
        panic!("expected a message");
    };
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut body, &mut bytes).unwrap();
    bytes
}

#[test]
fn the_requests_of_a_namespace_are_gets_and_posts_below_its_prefix() {
    let answers = [
        "held-namespace-statement",
        "held-namespace-statement",
        "created-repository",
        "repositories",
        "held-namespace-reservation",
    ];
    let responder = Responder::start(
        answers
            .iter()
            .map(|name| Action::Respond(message(example(name))))
            .collect(),
    );
    let hub = hub_of(&responder);
    let namespace = Name::try_new("talent-factory").unwrap();
    let mut transport =
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap();
    let grant = example("namespace-statement-namespace-grant");
    let submitted = NamespaceTransport::submit_statement(&mut transport, &mut &grant[..]);
    assert_eq!(body(submitted.unwrap()), example(answers[0]));
    let listed = NamespaceTransport::statements(&mut transport).unwrap();
    assert_eq!(body(listed), example(answers[1]));
    let created = transport
        .create_repository(&mut example("new-repository"))
        .unwrap();
    assert_eq!(body(created), example(answers[2]));
    assert_eq!(body(transport.repositories().unwrap()), example(answers[3]));
    let mut on_hub = HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap();
    let reservation = example("namespace-statement-namespace-reservation");
    let reserved = on_hub.reserve_namespace(&mut &reservation[..]).unwrap();
    assert_eq!(body(reserved), example(answers[4]));
    let requests = responder.requests();
    let sent: Vec<(&str, &str)> = requests
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        sent,
        [
            ("POST", "/talent-factory/api/statements"),
            ("GET", "/talent-factory/api/statements"),
            ("POST", "/talent-factory/api/repositories"),
            ("GET", "/talent-factory/api/repositories"),
            ("POST", "/api/namespaces"),
        ]
    );
    // A POST carries a message of the core; a GET carries no body.
    for (request, sent) in requests.iter().zip([
        Some(grant),
        None,
        Some(example("new-repository")),
        None,
        Some(reservation),
    ]) {
        match sent {
            Some(sent) => {
                assert_eq!(request.body, sent, "{}", request.path);
                assert_eq!(request.header("content-type"), Some(MESSAGE_MEDIA_TYPE));
            }
            None => assert!(request.body.is_empty(), "{}", request.path),
        }
    }
}

#[test]
fn the_overrides_are_a_get_below_the_prefix_of_the_namespace() {
    let responder = Responder::start(vec![Action::Respond(support::response(204, &[], b""))]);
    let hub = hub_of(&responder);
    let namespace = Name::try_new("talent-factory").unwrap();
    let mut transport =
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap();
    // An empty list of overrides is an empty body.
    assert!(body(transport.overrides().unwrap()).is_empty());
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/talent-factory/api/overrides");
}

#[test]
fn a_transport_sends_no_request_of_another_role() {
    let responder = Responder::start(vec![Action::Respond(message(b"unused"))]);
    let hub = hub_of(&responder);
    let namespace = Name::try_new("talent-factory").unwrap();
    let address = format!("{}{REPOSITORY_PATH}", hub.as_str());
    let unsupported = |result: Result<Answer<'_>, TransportError>| {
        let error = result.unwrap_err();
        let TransportError::Carrier(io) = &error else {
            panic!("expected a failure of the carrier, got {error:?}");
        };
        assert_eq!(io.kind(), io::ErrorKind::Unsupported, "{error}");
    };
    for mut transport in [
        HttpTransport::hub(&hub, None, Timeouts::DEFAULT).unwrap(),
        HttpTransport::new(&support::remote(&address, None), Timeouts::DEFAULT).unwrap(),
    ] {
        unsupported(NamespaceTransport::submit_statement(
            &mut transport,
            &mut &b"x"[..],
        ));
        unsupported(NamespaceTransport::statements(&mut transport));
        unsupported(transport.create_repository(&mut &b"x"[..]));
        unsupported(transport.repositories());
        unsupported(transport.overrides());
    }
    for mut transport in [
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap(),
        HttpTransport::new(&support::remote(&address, None), Timeouts::DEFAULT).unwrap(),
    ] {
        unsupported(transport.reserve_namespace(&mut &b"x"[..]));
    }
    assert!(responder.requests().is_empty(), "a request was sent");
}

#[test]
fn a_request_of_a_namespace_carries_the_token_and_hands_its_error_over() {
    let errors = [
        (403, "error-namespace-refused", Status::Forbidden),
        (404, "error-namespace-renamed", Status::NotFound),
        (413, "error-too-large-namespace", Status::TooLarge),
    ];
    let responder = Responder::start_with(|address| {
        let hub = HubAddress::try_new(address.strip_suffix(REPOSITORY_PATH).unwrap()).unwrap();
        let mut actions = vec![
            Action::Respond(message(&challenge_for(&hub))),
            Action::Respond(message(&token_answer())),
        ];
        for (status, name, _) in &errors {
            let (status, name) = (*status, *name);
            actions.push(Action::Respond(support::response(
                status,
                &[("Content-Type", ERROR_MEDIA_TYPE)],
                example(name),
            )));
        }
        actions
    });
    let hub = hub_of(&responder);
    let namespace = Name::try_new("talent-factory").unwrap();
    let mut transport =
        HttpTransport::namespace(&hub, &namespace, None, Timeouts::DEFAULT).unwrap();
    let key = Seeded::new();
    sign_in(&mut transport, &hub, &key.public(), &key).unwrap();
    for (_, name, status) in &errors {
        let Answer::Error(mut body) = transport.repositories().unwrap() else {
            panic!("expected an error for {name}");
        };
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut body, &mut bytes).unwrap();
        drop(body);
        assert_eq!(bytes, example(name));
        assert_eq!(transport.last_status(), Some(status), "{name}");
    }
    let requests = responder.requests();
    assert_eq!(requests.len(), 5);
    for request in &requests[2..] {
        assert_eq!(request.path, "/talent-factory/api/repositories");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer dG9rZW4tb2YtYS1yb2xl")
        );
    }
}
