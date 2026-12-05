//! The roles of a transport above the repository (ADR-030): a transport opened for the hub or
//! for a namespace signs in below `<hub>/api` or `<hub>/<namespace>/api` with the procedure of
//! the core, and sends no request of a repository.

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
use stemma_core::transport::{sign_in, Transport, TransportError};
use stemma_remote::{ClientError, HttpTransport, Timeouts};
use support::{message, Action, Responder, REPOSITORY_PATH};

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
