//! The tests of the requests of a namespace and of the reservation over the transport in memory
//! (ADR-030, STEMMA-360): each request is read by its reader before the side is asked, the side
//! receives the key that signed in and never the token, the answer travels as bytes, and a
//! transport carries the requests of its own role only.

use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::num::NonZeroU64;

use super::*;
use crate::protocol::examples;
use crate::protocol::namespace::requests::tests::{example_created, example_list, example_new};
use crate::protocol::namespace::tests::{example, example_held, example_held_reservation};
use crate::protocol::namespace::{NamespaceKind, Refused};
use crate::protocol::record::tests::Seeded;
use crate::protocol::record::HubAddress;
use crate::protocol::sign_in::{Nonce, Token};
use crate::protocol::FetchRequest;

fn hub() -> HubAddress {
    HubAddress::try_new("https://hub.example").unwrap()
}

fn daniel() -> Seeded {
    Seeded::new(0x52)
}

fn bytes_of(name: &str) -> &'static [u8] {
    examples::ALL
        .iter()
        .find(|example| example.name == name)
        .unwrap()
        .bytes
}

/// What the side of these tests was asked: the name of the request and the key it received.
type Asked = RefCell<Vec<(&'static str, Option<PublicKey>)>>;

/// A hub that answers every request above the repository with the checked-in examples, issues a
/// token to every signed challenge, and records what it was asked with which key.
#[derive(Default)]
struct Clerk {
    asked: Asked,
    /// The error that the hub answers in place of every message, where a test sets one.
    refusing: Option<ErrorMessage>,
}

impl Clerk {
    fn answer<T>(
        &self,
        request: &'static str,
        signed_in: Option<&PublicKey>,
        value: T,
    ) -> Result<T, Refusal> {
        self.asked.borrow_mut().push((request, signed_in.cloned()));
        match &self.refusing {
            Some(error) => Err(error.clone().into()),
            None => Ok(value),
        }
    }

    fn asked(&self) -> Vec<(&'static str, Option<PublicKey>)> {
        self.asked.borrow().clone()
    }
}

impl SignInSide for Clerk {
    fn challenge(&self) -> Result<Challenge, Refusal> {
        Ok(Challenge::new(hub(), Nonce::try_new([7; 16]).unwrap()))
    }

    fn token(&self, _answer: &SignedChallenge) -> Result<TokenAnswer, Refusal> {
        Ok(TokenAnswer::new(
            Token::try_new("dG9rZW4tb2YtYS1jbGVyaw").unwrap(),
            NonZeroU64::new(60).unwrap(),
        ))
    }
}

impl HubSide for Clerk {
    fn sign_in(&self) -> Option<&dyn SignInSide> {
        Some(self)
    }

    fn reserve_namespace(
        &self,
        reservation: &NamespaceStatement,
        signed_in: Option<&PublicKey>,
    ) -> Result<HeldNamespaceStatement, Refusal> {
        assert_eq!(reservation.kind(), NamespaceKind::Reservation);
        self.answer("reserve", signed_in, example_held_reservation())
    }
}

impl NamespaceSide for Clerk {
    fn sign_in(&self) -> Option<&dyn SignInSide> {
        Some(self)
    }

    fn submit_statement(
        &self,
        statement: &NamespaceStatement,
        signed_in: Option<&PublicKey>,
    ) -> Result<HeldNamespaceStatement, Refusal> {
        assert_eq!(statement, &example(NamespaceKind::Grant));
        self.answer("submit", signed_in, example_held())
    }

    fn statements(
        &self,
        signed_in: Option<&PublicKey>,
    ) -> Result<Vec<HeldNamespaceStatement>, Refusal> {
        self.answer(
            "statements",
            signed_in,
            vec![example_held_reservation(), example_held()],
        )
    }

    fn create_repository(
        &self,
        request: &NewRepository,
        signed_in: Option<&PublicKey>,
    ) -> Result<CreatedRepository, Refusal> {
        assert_eq!(request, &example_new());
        self.answer("create", signed_in, example_created())
    }

    fn repositories(&self, signed_in: Option<&PublicKey>) -> Result<RepositoryList, Refusal> {
        self.answer("repositories", signed_in, example_list())
    }

    fn overrides(&self, signed_in: Option<&PublicKey>) -> Result<OverrideList, Refusal> {
        self.answer("overrides", signed_in, OverrideList::default())
    }
}

impl OtherSide for Clerk {
    fn refs(&self) -> Result<RefList, Refusal> {
        Err(Refusal::Failed(
            "these tests ask for no references".to_owned(),
        ))
    }

    fn fetch(&self, _request: &FetchRequest, _stream: &mut dyn Write) -> Result<(), Refusal> {
        Err(Refusal::Failed("these tests ask for no objects".to_owned()))
    }
}

/// The message of an answer, or the error in its place, as bytes.
fn read(answer: Result<Answer<'_>, TransportError>) -> Result<Vec<u8>, Vec<u8>> {
    let mut bytes = Vec::new();
    match answer.unwrap() {
        Answer::Message(mut body) => {
            body.read_to_end(&mut bytes).unwrap();
            Ok(bytes)
        }
        Answer::Error(mut body) => {
            body.read_to_end(&mut bytes).unwrap();
            Err(bytes)
        }
    }
}

fn signed_in<S>(transport: &mut MemoryTransport<S>)
where
    MemoryTransport<S>: SignIn,
{
    sign_in(transport, &hub(), &daniel().public(), &daniel()).unwrap();
}

#[test]
fn the_requests_of_a_namespace_reach_the_side_with_the_key_that_signed_in() {
    let mut transport = MemoryTransport::namespace(Clerk::default());
    signed_in(&mut transport);
    let grant = example(NamespaceKind::Grant).encode();
    assert_eq!(
        read(NamespaceTransport::submit_statement(
            &mut transport,
            &mut grant.as_slice()
        )),
        Ok(bytes_of("held-namespace-statement").to_vec())
    );
    let list: Vec<u8> = [
        bytes_of("held-namespace-reservation"),
        bytes_of("held-namespace-statement"),
    ]
    .concat();
    assert_eq!(
        read(NamespaceTransport::statements(&mut transport)),
        Ok(list)
    );
    assert_eq!(
        read(transport.create_repository(&mut bytes_of("new-repository"))),
        Ok(bytes_of("created-repository").to_vec())
    );
    assert_eq!(
        read(transport.repositories()),
        Ok(bytes_of("repositories").to_vec())
    );
    // An empty list of overrides is an empty body.
    assert_eq!(read(transport.overrides()), Ok(Vec::new()));
    let key = Some(daniel().public());
    assert_eq!(
        transport.side().asked(),
        [
            ("submit", key.clone()),
            ("statements", key.clone()),
            ("create", key.clone()),
            ("repositories", key.clone()),
            ("overrides", key),
        ]
    );
}

#[test]
fn the_reservation_reaches_the_hub_and_a_sender_without_a_token_is_none() {
    let mut transport = MemoryTransport::hub(Clerk::default());
    let reservation = bytes_of("namespace-statement-namespace-reservation");
    assert_eq!(
        read(transport.reserve_namespace(&mut &reservation[..])),
        Ok(bytes_of("held-namespace-reservation").to_vec())
    );
    signed_in(&mut transport);
    read(transport.reserve_namespace(&mut &reservation[..])).unwrap();
    assert_eq!(
        transport.side().asked(),
        [("reserve", None), ("reserve", Some(daniel().public()))]
    );
}

#[test]
fn a_refusal_of_the_side_travels_as_an_error() {
    let refusal = ErrorMessage::NamespaceRefused(Refused::NotCreator);
    let mut transport = MemoryTransport::namespace(Clerk {
        refusing: Some(refusal.clone()),
        ..Clerk::default()
    });
    assert_eq!(
        read(transport.create_repository(&mut bytes_of("new-repository"))),
        Err(refusal.encode())
    );
    assert_eq!(read(transport.repositories()), Err(refusal.encode()));
}

#[test]
fn a_request_that_its_reader_refuses_is_malformed_and_the_side_is_not_asked() {
    let mut on_hub = MemoryTransport::hub(Clerk::default());
    let mut namespace = MemoryTransport::namespace(Clerk::default());
    let reserved = b"stemma-protocol 1\nname api\nvisibility public\n";
    for answer in [
        read(on_hub.reserve_namespace(&mut &b"stemma-protocol 1\n"[..])),
        read(NamespaceTransport::submit_statement(
            &mut namespace,
            &mut &b"stemma-protocol 1\n"[..],
        )),
        read(namespace.create_repository(&mut &reserved[..])),
    ] {
        let error = ErrorMessage::parse(&answer.unwrap_err()).unwrap();
        assert!(matches!(error, ErrorMessage::Malformed(_)), "{error:?}");
    }
    // Another protocol version is answered with the versions spoken here.
    let foreign = read(namespace.create_repository(&mut &b"stemma-protocol 2\n"[..]));
    assert!(matches!(
        ErrorMessage::parse(&foreign.unwrap_err()),
        Ok(ErrorMessage::UnsupportedVersion(_))
    ));
    assert!(on_hub.side().asked().is_empty());
    assert!(namespace.side().asked().is_empty());
}

/// A reader that fails, to show that a request of another role is refused before it is read.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("the request cannot be read"))
    }
}

fn unsupported(result: Result<Answer<'_>, TransportError>, role: &str) {
    let failure = result.unwrap_err();
    let TransportError::Carrier(error) = &failure else {
        panic!("expected a failure of the carrier, got {failure:?}");
    };
    assert_eq!(error.kind(), io::ErrorKind::Unsupported, "{failure}");
    assert!(failure.to_string().contains(role), "{failure}");
}

#[test]
fn a_transport_carries_the_requests_of_its_own_role_only() {
    // `Clerk` answers every role, and each transport still refuses the requests of the others.
    for (mut transport, role) in [
        (MemoryTransport::new(Clerk::default()), "a repository"),
        (MemoryTransport::hub(Clerk::default()), "a hub"),
    ] {
        unsupported(
            NamespaceTransport::submit_statement(&mut transport, &mut Broken),
            role,
        );
        unsupported(NamespaceTransport::statements(&mut transport), role);
        unsupported(transport.create_repository(&mut Broken), role);
        unsupported(transport.repositories(), role);
        unsupported(transport.overrides(), role);
        assert!(transport.side().asked().is_empty());
    }
    for (mut transport, role) in [
        (MemoryTransport::new(Clerk::default()), "a repository"),
        (MemoryTransport::namespace(Clerk::default()), "a namespace"),
    ] {
        unsupported(transport.reserve_namespace(&mut Broken), role);
        assert!(transport.side().asked().is_empty());
    }
}

#[test]
fn a_side_that_answers_no_request_above_the_repository_fails() {
    struct Silent;
    impl HubSide for Silent {}
    impl NamespaceSide for Silent {}
    let mut on_hub = MemoryTransport::hub(Silent);
    let reservation = bytes_of("namespace-statement-namespace-reservation");
    assert!(matches!(
        on_hub.reserve_namespace(&mut &reservation[..]),
        Err(TransportError::NoAnswer { .. })
    ));
    let mut namespace = MemoryTransport::namespace(Silent);
    let grant = bytes_of("namespace-statement-namespace-grant");
    for result in [
        NamespaceTransport::submit_statement(&mut namespace, &mut &grant[..]).map(|_| ()),
        NamespaceTransport::statements(&mut namespace).map(|_| ()),
        namespace
            .create_repository(&mut bytes_of("new-repository"))
            .map(|_| ()),
        namespace.repositories().map(|_| ()),
        namespace.overrides().map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(TransportError::NoAnswer { .. })),
            "{result:?}"
        );
    }
}
