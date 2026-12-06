//! The tests of the device flow of an account over a transport (ADR-030, STEMMA-341): the
//! requests travel through [`MemoryTransport`] opened for a hub, the side of the hub learns the
//! key of the token for a binding and no key for a removal or a poll, and the client polls with
//! the waits of the hub until it answers.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::Cursor;
use std::num::NonZeroU64;

use super::*;
use crate::protocol::account::tests::{example_handle, example_name, example_started};
use crate::protocol::account::{Handle, Refused, UserCode, VerificationUri};
use crate::protocol::record::tests::Seeded;
use crate::protocol::record::HubAddress;
use crate::protocol::sign_in::tests::example_challenge;
use crate::protocol::sign_in::{Challenge, SignedChallenge, Token, TokenAnswer};
use crate::signature::PublicKey;
use crate::transport::{
    sign_in, HubSide, MemoryTransport, NamespaceSide, Refusal, SignIn, SignInSide, SignedIn,
};

fn hub() -> HubAddress {
    HubAddress::try_new("https://hub.example").unwrap()
}

fn seconds(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

/// What the hub of these tests answers to a poll: the next answer of its script, or `expired`
/// once the script is used up.
type Step = Result<PollAnswer, ErrorMessage>;

/// The hub of these tests: it issues a token to every key that signs its challenge, answers a
/// start with [`example_started`] or with the refusal that a test sets, and answers the polls
/// with its script. It records what it was asked.
struct Hub {
    script: RefCell<VecDeque<Step>>,
    /// The error that the hub answers in place of a start, where a test sets one.
    refusing: Option<ErrorMessage>,
    /// The starts of a binding, with the key that the side learned for each.
    binds: RefCell<Vec<(BindStart, Option<PublicKey>)>>,
    /// The starts of a removal.
    removals: RefCell<Vec<RemovalStart>>,
    /// The handles of the polls.
    polls: RefCell<Vec<Handle>>,
    /// How many tokens were issued.
    issued: Cell<u32>,
}

impl Hub {
    fn new(script: impl IntoIterator<Item = Step>) -> Self {
        Self {
            script: RefCell::new(script.into_iter().collect()),
            refusing: None,
            binds: RefCell::default(),
            removals: RefCell::default(),
            polls: RefCell::default(),
            issued: Cell::new(0),
        }
    }

    fn refusing(error: ErrorMessage) -> Self {
        Self {
            refusing: Some(error),
            ..Self::new([])
        }
    }

    fn start(&self) -> Result<Started, Refusal> {
        match &self.refusing {
            Some(error) => Err(error.clone().into()),
            None => Ok(example_started()),
        }
    }
}

impl SignInSide for Hub {
    fn challenge(&self) -> Result<Challenge, Refusal> {
        Ok(Challenge::new(hub(), example_challenge().nonce().clone()))
    }

    fn token(&self, answer: &SignedChallenge) -> Result<TokenAnswer, Refusal> {
        answer
            .check(&hub(), |nonce| nonce == example_challenge().nonce())
            .map_err(|refused| Refusal::Failed(refused.to_string()))?;
        self.issued.set(self.issued.get() + 1);
        Ok(TokenAnswer::new(
            Token::try_new("dG9rZW4").unwrap(),
            seconds(300),
        ))
    }
}

impl HubSide for Hub {
    fn sign_in(&self) -> Option<&dyn SignInSide> {
        Some(self)
    }

    fn bind_account(
        &self,
        start: &BindStart,
        signed_in: Option<&PublicKey>,
    ) -> Result<Started, Refusal> {
        self.binds
            .borrow_mut()
            .push((start.clone(), signed_in.cloned()));
        self.start()
    }

    fn remove_key(&self, start: &RemovalStart) -> Result<Started, Refusal> {
        self.removals.borrow_mut().push(start.clone());
        self.start()
    }

    fn poll_account(&self, poll: &Poll) -> Result<PollAnswer, Refusal> {
        self.polls.borrow_mut().push(poll.handle().clone());
        self.script
            .borrow_mut()
            .pop_front()
            .unwrap_or(Err(ErrorMessage::AccountRefused(Refused::Expired)))
            .map_err(Refusal::from)
    }
}

// The hub of these tests answers no request of a namespace; the transport refuses the requests of
// a hub on a transport opened for a namespace before the side is asked.
impl NamespaceSide for Hub {}

/// A flow that records what it shows and how long it waits, and does not sleep.
#[derive(Default)]
struct Recorded {
    shown: Vec<(String, String, u64)>,
    waits: Vec<u64>,
}

impl DeviceFlow for Recorded {
    fn show(&mut self, started: &Started) -> io::Result<()> {
        self.shown.push((
            started.uri().to_string(),
            started.code().to_string(),
            started.expires().get(),
        ));
        Ok(())
    }

    fn wait(&mut self, duration: Duration) {
        self.waits.push(duration.as_secs());
    }
}

fn pending(value: u64) -> Step {
    Ok(PollAnswer::Pending(seconds(value)))
}

fn daniel() -> Seeded {
    Seeded::new(1)
}

fn signed_in_hub(script: impl IntoIterator<Item = Step>) -> MemoryTransport<Hub> {
    let mut transport = MemoryTransport::hub(Hub::new(script));
    let signer = daniel();
    sign_in(&mut transport, &hub(), &signer.public(), &signer).unwrap();
    transport
}

#[test]
fn a_binding_sends_its_start_with_the_key_of_the_token_and_polls_until_bound() {
    let mut transport = signed_in_hub([
        pending(5),
        pending(10),
        Ok(PollAnswer::Bound(example_name())),
    ]);
    let mut flow = Recorded::default();
    let start = BindStart::new(Some(example_name()));
    let bound = bind_key(&mut transport, &start, &mut flow).unwrap();
    assert_eq!(bound, example_name());

    let side = transport.side();
    // The side learned the key of the token, never the token.
    assert_eq!(*side.binds.borrow(), [(start, Some(daniel().public()))]);
    assert!(side.removals.borrow().is_empty());
    // Every poll carries the handle of the start.
    assert_eq!(*side.polls.borrow(), vec![example_handle(); 3]);
    // The answer is shown once, and the waits are the interval and then the seconds of each
    // `pending` (the hub absorbs a `slow_down` of the provider into them).
    assert_eq!(
        flow.shown,
        [(
            "https://id.example.org/device".to_owned(),
            "WDJB-MJHT".to_owned(),
            900
        )]
    );
    assert_eq!(flow.waits, [5, 5, 10]);
}

#[test]
fn a_binding_without_a_token_reaches_the_side_without_a_key() {
    // The hub over HTTP answers such a binding with 401; the side decides here.
    let mut transport = MemoryTransport::hub(Hub::new([Ok(PollAnswer::Bound(example_name()))]));
    let start = BindStart::new(None);
    bind_key(&mut transport, &start, &mut Recorded::default()).unwrap();
    assert_eq!(*transport.side().binds.borrow(), [(start, None)]);
}

#[test]
fn a_removal_needs_no_sign_in_and_polls_until_removed() {
    let mut transport = MemoryTransport::hub(Hub::new([
        pending(5),
        Ok(PollAnswer::Removed(example_name())),
    ]));
    let start = RemovalStart::new(daniel().public());
    let mut flow = Recorded::default();
    let removed = remove_key(&mut transport, &start, &mut flow).unwrap();
    assert_eq!(removed, example_name());
    assert_eq!(*transport.side().removals.borrow(), [start]);
    assert_eq!(transport.side().issued.get(), 0, "no sign-in was made");
    assert_eq!(flow.waits, [5, 5]);
}

#[test]
fn a_refusal_at_the_poll_ends_the_flow_with_its_reason() {
    for reason in [
        Refused::Expired,
        Refused::Denied,
        Refused::NameTaken(example_name()),
        Refused::NameDiffers(example_name()),
        Refused::NameMissing,
        Refused::KeyElsewhere,
        Refused::Provider,
    ] {
        let refusal = ErrorMessage::AccountRefused(reason.clone());
        let mut transport = signed_in_hub([pending(5), Err(refusal.clone())]);
        let error = bind_key(
            &mut transport,
            &BindStart::new(None),
            &mut Recorded::default(),
        )
        .unwrap_err();
        match error {
            AccountError::Refused(message) => assert_eq!(message, refusal, "{reason:?}"),
            other => panic!("{reason:?}: {other:?}"),
        }
        assert_eq!(transport.side().polls.borrow().len(), 2);
    }
    let mut transport = MemoryTransport::hub(Hub::new([Err(ErrorMessage::AccountRefused(
        Refused::NotBound,
    ))]));
    let error = remove_key(
        &mut transport,
        &RemovalStart::new(daniel().public()),
        &mut Recorded::default(),
    )
    .unwrap_err();
    assert!(
        matches!(
            &error,
            AccountError::Refused(ErrorMessage::AccountRefused(Refused::NotBound))
        ),
        "{error:?}"
    );
    assert!(
        error.to_string().starts_with("the hub refused: "),
        "{error}"
    );
}

#[test]
fn a_refusal_at_the_start_shows_nothing_and_polls_nothing() {
    for refusal in [
        ErrorMessage::KeyBlocked,
        ErrorMessage::AccountRefused(Refused::NoProvider),
        ErrorMessage::AccountRefused(Refused::Provider),
    ] {
        let mut transport = MemoryTransport::hub(Hub::refusing(refusal.clone()));
        let mut flow = Recorded::default();
        let error = bind_key(&mut transport, &BindStart::new(None), &mut flow).unwrap_err();
        assert!(
            matches!(&error, AccountError::Refused(m) if *m == refusal),
            "{error:?}"
        );
        assert!(flow.shown.is_empty() && flow.waits.is_empty());
        assert!(transport.side().polls.borrow().is_empty());
    }
}

#[test]
fn the_end_of_the_other_request_is_unexpected() {
    let mut transport = signed_in_hub([Ok(PollAnswer::Removed(example_name()))]);
    let error = bind_key(
        &mut transport,
        &BindStart::new(None),
        &mut Recorded::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        AccountError::Unexpected(PollAnswer::Removed(_))
    ));
    assert!(error.to_string().contains("where it was to be bound"));

    let mut transport = MemoryTransport::hub(Hub::new([Ok(PollAnswer::Bound(example_name()))]));
    let error = remove_key(
        &mut transport,
        &RemovalStart::new(daniel().public()),
        &mut Recorded::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        AccountError::Unexpected(PollAnswer::Bound(_))
    ));
    assert!(error.to_string().contains("where it was to be removed"));
}

#[test]
fn a_hub_that_answers_pending_after_the_expiry_is_overdue() {
    // The code of the example counts 900 seconds, and the hub asks for 300 each time: the last
    // wait is cut at the expiry, and the poll there finds the hub still pending.
    let mut transport = signed_in_hub(std::iter::repeat_with(|| pending(300)).take(10));
    let mut flow = Recorded::default();
    let error = bind_key(&mut transport, &BindStart::new(None), &mut flow).unwrap_err();
    assert!(matches!(error, AccountError::Overdue), "{error:?}");
    assert_eq!(flow.waits, [5, 300, 300, 295]);
    assert_eq!(transport.side().polls.borrow().len(), 4);
}

#[test]
fn a_side_that_fails_leaves_a_transport_error() {
    struct Silent;
    impl HubSide for Silent {}
    let mut transport = MemoryTransport::hub(Silent);
    let error = bind_key(
        &mut transport,
        &BindStart::new(None),
        &mut Recorded::default(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            AccountError::Transport(TransportError::NoAnswer { .. })
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("this side binds no key"));
}

#[test]
fn a_request_that_the_reader_refuses_is_answered_with_malformed_and_the_side_is_not_asked() {
    let mut transport = MemoryTransport::hub(Hub::new([]));
    for request in [
        b"stemma-protocol 1\nname Daniel\n".as_slice(),
        b"stemma-protocol 1\n",
        b"stemma-protocol 2\nname -\n",
    ] {
        let Answer::Error(body) = transport.bind_account(&mut &request[..]).unwrap() else {
            panic!("an answer that is no error");
        };
        let mut bytes = Vec::new();
        let mut body = body;
        body.read_to_end(&mut bytes).unwrap();
        assert!(
            matches!(
                ErrorMessage::parse(&bytes).unwrap(),
                ErrorMessage::Malformed(_) | ErrorMessage::UnsupportedVersion(_)
            ),
            "{request:?}"
        );
    }
    assert!(matches!(
        transport
            .remove_key(&mut &b"stemma-protocol 1\nkey x\n"[..])
            .unwrap(),
        Answer::Error(_)
    ));
    assert!(matches!(
        transport
            .poll_account(&mut &b"stemma-protocol 1\nhandle =\n"[..])
            .unwrap(),
        Answer::Error(_)
    ));
    let side = transport.side();
    assert!(side.binds.borrow().is_empty());
    assert!(side.removals.borrow().is_empty());
    assert!(side.polls.borrow().is_empty());
}

#[test]
fn a_transport_of_another_role_refuses_the_requests_of_an_account() {
    let mut transport = MemoryTransport::namespace(Hub::new([]));
    let refused = |result: Result<Answer<'_>, TransportError>| match result {
        Err(TransportError::Carrier(error)) => {
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
            assert!(
                error.to_string().contains("opened for a namespace"),
                "{error}"
            );
        }
        other => panic!("{other:?}"),
    };
    refused(transport.bind_account(&mut &BindStart::new(None).encode()[..]));
    refused(transport.remove_key(&mut &RemovalStart::new(daniel().public()).encode()[..]));
    refused(transport.poll_account(&mut &Poll::new(example_handle()).encode()[..]));
    assert!(transport.side().binds.borrow().is_empty());
}

/// A transport of a hub that answers every request with the bytes of its script, as message or
/// error, so that the client meets an answer that a correct hub never sends.
struct Raw {
    answers: VecDeque<(bool, Vec<u8>)>,
}

impl Raw {
    fn next(&mut self) -> Result<Answer<'_>, TransportError> {
        let (message, bytes) = self.answers.pop_front().expect("a scripted answer");
        let body: Body<'_> = Box::new(Cursor::new(bytes));
        Ok(if message {
            Answer::Message(body)
        } else {
            Answer::Error(body)
        })
    }
}

impl SignIn for Raw {
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        unreachable!("the procedure of an account does not sign in")
    }

    fn answer_challenge(&mut self, _: &mut dyn Read) -> Result<SignedIn<'_>, TransportError> {
        unreachable!("the procedure of an account does not sign in")
    }
}

impl HubTransport for Raw {
    fn bind_account(&mut self, _: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.next()
    }

    fn remove_key(&mut self, _: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.next()
    }

    fn poll_account(&mut self, _: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.next()
    }
}

fn raw(answers: impl IntoIterator<Item = (bool, Vec<u8>)>) -> Result<Name, AccountError> {
    let mut transport = Raw {
        answers: answers.into_iter().collect(),
    };
    bind_key(
        &mut transport,
        &BindStart::new(None),
        &mut Recorded::default(),
    )
}

#[test]
fn an_answer_that_cannot_be_read_is_an_error_of_the_flow() {
    let started = example_started().encode();
    assert!(matches!(
        raw([(true, b"stemma-protocol 1\nuri x\n".to_vec())]),
        Err(AccountError::Answer(_))
    ));
    assert!(matches!(
        raw([
            (true, started.clone()),
            (true, b"stemma-protocol 1\nslow_down 5\n".to_vec())
        ]),
        Err(AccountError::Answer(_))
    ));
    assert!(matches!(
        raw([(false, b"stemma-protocol 1\nerror nonsense\n".to_vec())]),
        Err(AccountError::Error(_))
    ));
    let long = vec![b'a'; usize::try_from(MAX_ACCOUNT_MESSAGE).unwrap() + 1];
    assert!(matches!(
        raw([(true, long.clone())]),
        Err(AccountError::TooLarge)
    ));
    // An error that is too long, such as the page of a proxy, is still said to be an error.
    let error = raw([(true, started), (false, long)]).unwrap_err();
    assert!(matches!(error, AccountError::ErrorTooLarge), "{error:?}");
    assert!(error
        .to_string()
        .starts_with("the hub answered with an error"));
}

#[test]
fn no_output_of_the_flow_shows_the_handle() {
    let handle = Handle::try_new("c2VjcmV0LWhhbmRsZQ").unwrap();
    let started = Started::new(
        VerificationUri::try_new("https://id.example.org/device").unwrap(),
        UserCode::try_new("ABCD").unwrap(),
        seconds(1),
        seconds(2),
        handle.clone(),
    );
    let error = raw([
        (true, started.encode()),
        (true, b"stemma-protocol 1\npending 1\n".to_vec()),
        (true, b"stemma-protocol 1\npending 1\n".to_vec()),
    ])
    .unwrap_err();
    assert!(matches!(error, AccountError::Overdue));
    for text in [
        format!("{error}"),
        format!("{error:?}"),
        format!("{started:?}"),
    ] {
        assert!(!text.contains(handle.expose()), "{text}");
    }
}

#[test]
fn no_wait_reaches_past_the_expiry_of_the_code() {
    // A hub that names waits of years holds the client no longer than the code counts: the
    // interval and each `pending` are cut at the expiry, and the poll at the expiry is the last.
    let started = Started::new(
        VerificationUri::try_new("https://id.example.org/device").unwrap(),
        UserCode::try_new("ABCD").unwrap(),
        seconds(u64::MAX),
        seconds(900),
        example_handle(),
    );
    let mut transport = Raw {
        answers: [
            (true, started.encode()),
            (true, PollAnswer::Pending(seconds(u64::MAX)).encode()),
        ]
        .into_iter()
        .collect(),
    };
    let mut flow = Recorded::default();
    let error = bind_key(&mut transport, &BindStart::new(None), &mut flow).unwrap_err();
    assert!(matches!(error, AccountError::Overdue), "{error:?}");
    assert_eq!(flow.waits, [900]);

    let started = Started::new(
        VerificationUri::try_new("https://id.example.org/device").unwrap(),
        UserCode::try_new("ABCD").unwrap(),
        seconds(5),
        seconds(12),
        example_handle(),
    );
    let mut transport = Raw {
        answers: [
            (true, started.encode()),
            (true, PollAnswer::Pending(seconds(1000)).encode()),
            (true, PollAnswer::Pending(seconds(1000)).encode()),
        ]
        .into_iter()
        .collect(),
    };
    let mut flow = Recorded::default();
    let error = bind_key(&mut transport, &BindStart::new(None), &mut flow).unwrap_err();
    assert!(matches!(error, AccountError::Overdue), "{error:?}");
    assert_eq!(flow.waits, [5, 7]);
}

#[test]
fn a_flow_that_cannot_show_the_code_sends_no_poll() {
    struct Closed;
    impl DeviceFlow for Closed {
        fn show(&mut self, _: &Started) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
        fn wait(&mut self, _: Duration) {
            panic!("no wait after a failed show");
        }
    }
    let mut transport = signed_in_hub([Ok(PollAnswer::Bound(example_name()))]);
    let error = bind_key(&mut transport, &BindStart::new(None), &mut Closed).unwrap_err();
    assert!(matches!(error, AccountError::Show(_)), "{error:?}");
    assert!(transport.side().polls.borrow().is_empty());
}
