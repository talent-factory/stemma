//! The way a clone reaches the other side (ADR-022, ADR-030): the traits [`SignIn`],
//! [`Transport`], [`HubTransport`] and [`NamespaceTransport`], and the transport in memory that
//! the tests use ([`MemoryTransport`]).
//!
//! A transport is pure I/O. It carries the bytes of a request to the other side and hands the
//! bytes of the answer back, and it says whether the answer is the message that was asked for or
//! an error in its place ([`Answer`]). It reads no message: the caller writes a request with the
//! writers of [`protocol`](crate::protocol) and reads an answer with its readers. So a rule of a
//! `fetch` or a `push` lives in the core once, whatever carries the bytes, and can be tested
//! without a socket.
//!
//! [`Transport`] has one method per request to a repository (ADR-023). This version has the list of
//! references, the fetch, the upload, the ref update,
//! which is answered with its receipt ([`record`](crate::protocol::record), ADR-025), the
//! anchor of a log, and the request that reads the anchors of a log (ADR-026, STEMMA-313); the
//! slices that add a request add its method. The two requests of the sign-in (ADR-024) are a
//! trait of their own, [`SignIn`], which every transport has. The sign-in is the one place where
//! a transport reads a message: the token answer holds the token, which stays inside the
//! transport ([`SignIn::answer_challenge`]). The procedure of the client is [`sign_in`].
//! The upload of the objects that a ref update names and the sending of an anchor came with the
//! slice of `push` (STEMMA-309). The submission of a
//! signed statement and the two reading requests by a range of numbers, for the statements and
//! for the record, belong to the statements on a hub (ADR-025).
//!
//! Above the repository lie the requests to the hub as a whole and to a namespace (ADR-030),
//! with a trait each, [`HubTransport`] and [`NamespaceTransport`]. [`HubTransport`] carries the
//! three requests of an account (STEMMA-341): the start of a binding, the start of a removal, and
//! the poll, whose procedure is [`bind_key`] and [`remove_key`]. It carries the reservation of a
//! namespace as well; [`NamespaceTransport`] carries the statements of a namespace, the creation
//! of a repository, and the requests that read the list of its statements, of its repositories,
//! and of its owner overrides (STEMMA-360). The in-memory transport plays every role, with a side
//! for each ([`OtherSide`], [`HubSide`], [`NamespaceSide`]), and keeps the key that signed in,
//! which a method of the side of a hub or of a namespace receives for a request that carries the
//! token, never the token.
//!
//! The trait names nothing of a carrier: no address, no path, no status, no header, and no
//! compression. They belong to the implementation, as TLS and the token do (ADR-023): no method
//! takes or returns a token. Where the documentation of a method above the repository names a
//! path or a status, it is the mapping over HTTP of ADR-030, for orientation. What a
//! carrier knows beyond the two kinds of answer, it says in the words of
//! [`TransportError::NoAnswer`].
//!
//! Every body is a stream. A request is read from a reader and an answer is read from one, so an
//! object stream never has to lie in memory as a whole. The bounds for the size of a message are
//! set by the side that reads it (ADR-023).

use std::error::Error;
use std::fmt;
use std::io::{self, BufRead, Cursor, Read, Write};
use std::time::Duration;

use crate::protocol::record::{RecordEntry, RefUpdate};
use crate::protocol::sign_in::{Challenge, SignedChallenge, Token, TokenAnswer};
// The statements on a hub (STEMMA-299).
use crate::protocol::held::{HeldStatement, Range};
use crate::protocol::statement::Statement;
use crate::protocol::{ErrorMessage, FetchRequest, RefList};
// The accounts of a hub (ADR-030, STEMMA-341).
use crate::protocol::account::{BindStart, Poll, PollAnswer, RemovalStart, Started};
// The key of the sender above the repository (ADR-030, STEMMA-363).
use crate::signature::PublicKey;
// The requests of a namespace (ADR-030, STEMMA-360).
use crate::protocol::namespace::{
    CreatedRepository, HeldNamespaceStatement, NamespaceStatement, NewRepository, OverrideList,
    RepositoryList,
};
// The upload and the anchor of a push (STEMMA-309).
use crate::protocol::anchor::{Anchor, HeldAnchor};
// The anchors of a log (STEMMA-313).
use crate::protocol::anchor::AnchorsRequest;

mod sign_in;
// The accounts of a hub (ADR-030, STEMMA-341).
mod account;
// The requests of a client to a namespace (ADR-030, STEMMA-322).
mod namespace;

pub use account::{bind_key, remove_key, AccountError, DeviceFlow, MAX_ACCOUNT_MESSAGE};
pub use namespace::{
    act_on_namespace, create_repository, namespace_overrides, namespace_repositories,
    namespace_state, reserve_namespace, submit_namespace_statement, NamespaceError, NamespaceView,
    MAX_NAMESPACE_MESSAGE,
};
pub use sign_in::{sign_in, SignInError, MAX_SIGN_IN_MESSAGE};

/// The body of an answer, as a stream. It borrows the transport, so one request runs at a time.
///
/// A body that ends before the other side has sent all of it is reported by the carrier: its
/// reader returns an error, never an early end. No message carries a count or an end mark, so a
/// reader of the protocol cannot tell every early end: it refuses a cut inside a line or a frame
/// and a cut before a line that must be there, and reads a cut after a whole line or a whole
/// frame as a shorter message (ADR-023).
///
/// The caller may drop a body before its end, for example after a reader refused it. The next
/// request is allowed then, and the transport discards what was left.
pub type Body<'a> = Box<dyn BufRead + 'a>;

/// What the other side answered to a request. The transport tells the two cases apart, because
/// a small message has no line that names its type and an error begins with the same first line
/// as every message; the caller chooses the reader by the case.
pub enum Answer<'a> {
    /// The message that the request asks for.
    Message(Body<'a>),
    /// An error in its place, for the reader [`ErrorMessage::parse`].
    Error(Body<'a>),
}

impl fmt::Debug for Answer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A body is a stream that is not read yet, so only the case is shown.
        f.write_str(match self {
            Self::Message(_) => "Answer::Message(..)",
            Self::Error(_) => "Answer::Error(..)",
        })
    }
}

/// The two requests of a sign-in (ADR-024, ADR-030), which [`sign_in`] runs over any transport.
///
/// Every transport has them, whatever it is opened for: a repository ([`Transport`]), a hub
/// ([`HubTransport`]), or a namespace ([`NamespaceTransport`]). Each of the three traits extends
/// this one, so the procedure of the client and its rule that a challenge is signed only for the
/// called address stand once ([`sign_in`]). The token that the second request yields stays inside
/// the transport: over HTTP it goes with the requests that follow, and the transport in memory
/// keeps the key that signed in instead, for the requests that the side of a hub or of a
/// namespace is to receive it with (ADR-030).
pub trait SignIn {
    /// Asks for a challenge, the first request of a sign-in. The message of the answer is a
    /// [`Challenge`].
    ///
    /// # Errors
    ///
    /// [`TransportError::Carrier`] if the carrier fails, and [`TransportError::NoAnswer`] if
    /// what comes back is no answer of the other side.
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError>;

    /// Sends the answer to a challenge, which `request` holds as [`SignedChallenge::encode`]
    /// writes it, the second request of a sign-in.
    ///
    /// The message of the answer is a [`TokenAnswer`], and it is the one message that the transport
    /// reads itself, with [`TokenAnswer::parse`]: it keeps the token for the requests that follow
    /// and hands over the lifetime alone ([`SignedIn::Accepted`]). The token replaces the one of an
    /// earlier sign-in. It is held in memory only: an implementation writes it to no file and to no
    /// log and puts it into no error. An error of the other side is handed over unread, as for
    /// every request ([`SignedIn::Error`]); the transport then keeps the token that it had, or
    /// none.
    ///
    /// # Errors
    ///
    /// [`TransportError::Request`] if `request` cannot be read, [`TransportError::Carrier`] if the
    /// carrier fails, also while the token answer is read, and [`TransportError::NoAnswer`] if what
    /// comes back is no answer of the other side, which includes a token answer that its reader
    /// refuses.
    fn answer_challenge(&mut self, request: &mut dyn Read) -> Result<SignedIn<'_>, TransportError>;
}

/// The requests of the protocol to one repository, as a clone sends them to the other side
/// (ADR-022, ADR-023).
///
/// The trait is synchronous: a method returns when the answer begins, and the body is read
/// afterwards by the caller. An implementation does I/O and nothing else. It does not read, check
/// or change a message, and it decides nothing about a repository. The one exception is the
/// token answer of a sign-in, which the implementation reads to keep the token
/// ([`SignIn::answer_challenge`]).
pub trait Transport: SignIn {
    /// Asks for the list of references. The message of the answer is a [`RefList`].
    ///
    /// # Errors
    ///
    /// [`TransportError::Carrier`] if the carrier fails, and [`TransportError::NoAnswer`] if
    /// what comes back is no answer of the other side.
    fn refs(&mut self) -> Result<Answer<'_>, TransportError>;

    /// Sends a fetch request, which `request` holds as [`FetchRequest::encode`] writes it. The
    /// message of the answer is an object stream
    /// ([`ObjectStreamReader`](crate::protocol::ObjectStreamReader)).
    ///
    /// # Errors
    ///
    /// [`TransportError::Request`] if `request` cannot be read, [`TransportError::Carrier`] if
    /// the carrier fails, and [`TransportError::NoAnswer`] if what comes back is no answer of the
    /// other side.
    fn fetch(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError>;

    // The ref update (ADR-025).

    /// Sends a ref update, which `request` holds as [`RefUpdate::encode`] writes it. The message
    /// of the answer is the receipt, one record entry ([`RecordEntry`]), which the caller checks
    /// before it moves a remote reference ([`RecordEntry::check_receipt`]). An update that is
    /// stale or refused is answered with an error ([`ErrorMessage::Stale`],
    /// [`ErrorMessage::Refused`]), and no reference of the update moved on the other side.
    ///
    /// # Errors
    ///
    /// [`TransportError::Request`] if `request` cannot be read, [`TransportError::Carrier`] if
    /// the carrier fails, and [`TransportError::NoAnswer`] if what comes back is no answer of the
    /// other side. After a failure of the carrier the caller does not know whether the update
    /// was accepted; the list of references says it.
    fn ref_update(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError>;

    // The statements on a hub (ADR-025, STEMMA-299): submitting one, and reading the statements
    // and the record by a range of numbers. The three methods have a body, which fails with
    // `TransportError::Carrier` of the kind `Unsupported`, so that a transport that was written
    // before them still builds; a transport that carries them replaces it.

    /// Submits a signed statement, which `request` holds as
    /// [`Statement::encode`](crate::protocol::statement::Statement::encode) writes it. The
    /// message of the answer is the statement as the other side holds it, with its lines
    /// ([`HeldStatement`]). A statement that the rules of the writer refuse is answered with
    /// [`ErrorMessage::StatementRefused`], and one to a repository of a namespace whose rules
    /// cannot be told with [`ErrorMessage::Refused`] (ADR-023, ADR-027).
    ///
    /// # Errors
    ///
    /// [`TransportError::Request`] if `request` cannot be read, [`TransportError::Carrier`] if
    /// the carrier fails, and [`TransportError::NoAnswer`] if what comes back is no answer of the
    /// other side. After a failure of the carrier the caller may submit the same statement
    /// again: the other side answers a statement that it holds with the lines it holds it with.
    fn submit_statement(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("submit a statement"))
    }

    /// Asks for the statements that the other side holds in a range of their numbers, which
    /// `request` holds as [`Range::encode`] writes it. The message of the answer is the held
    /// statements of the range one after the other, for the reader
    /// [`read_held`](crate::protocol::held::read_held). A repository that the requester may not
    /// read, or that does not exist, is answered with [`ErrorMessage::NotReadable`] (ADR-023).
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn statements(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("read the statements"))
    }

    /// Asks for the entries of the record of ref updates in a range of their numbers, which
    /// `request` holds as [`Range::encode`] writes it. The message of the answer is the entries
    /// of the range one after the other, for the reader
    /// [`read_record`](crate::protocol::record::read_record). A repository that the requester
    /// may not read, or that does not exist, is answered with [`ErrorMessage::NotReadable`]
    /// (ADR-023).
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn record(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("read the record"))
    }

    // The upload and the anchor of a push (ADR-023, ADR-026, STEMMA-309). Both have a body that
    // fails with `TransportError::Carrier` of the kind `Unsupported`, as the statements do.

    /// Uploads an object stream, which `request` holds as an
    /// [`ObjectStreamWriter`](crate::protocol::ObjectStreamWriter) writes it: the first step of
    /// a push (ADR-023). The message of the answer is empty, and it comes once the other side has
    /// made every object of the stream durable. The objects stay unnamed until a ref update names
    /// them. The request is idempotent: a stream that was cut off is sent again.
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement). After a failure of the carrier the
    /// caller does not know which objects arrived, and sends the stream again.
    fn upload(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("upload objects"))
    }

    /// Sends a signed anchor of the operation log, which `request` holds as
    /// [`Anchor::encode`] writes it (ADR-026). The message of the answer is the anchor as the
    /// other side holds it ([`HeldAnchor`]), and a refused one is answered with
    /// [`ErrorMessage::AnchorRefused`].
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement). After a failure of the carrier the
    /// caller may send the same anchor again: the other side answers an anchor that it holds
    /// with its confirmation.
    fn anchor(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("send an anchor"))
    }

    // The anchors of a log (ADR-026, STEMMA-313). The method has a body that fails with
    // `TransportError::Carrier` of the kind `Unsupported`, as the statements do.

    /// Asks for the anchors that the other side holds for one log, which `request` holds as
    /// [`AnchorsRequest::encode`] writes it. The message of the answer is the held anchors of
    /// the log one after the other, for the reader
    /// [`read_held_anchors`](crate::protocol::anchor::read_held_anchors). A repository that the
    /// requester may not read is answered with [`ErrorMessage::NotReadable`].
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn anchors(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("read the anchors of a log"))
    }
}

// The requests above the repository (ADR-030, STEMMA-363).

/// The requests of a client to a hub as a whole, below `<hub>/api/` (ADR-030): those that name
/// no namespace, such as the reservation of a namespace and the steps of an account.
///
/// The methods follow the rules of [`Transport`]: one synchronous method per request, a body
/// that is a stream in both directions, and no message that the transport reads. Each has a body
/// that fails with [`TransportError::Carrier`] of the kind `Unsupported`, as the later methods of
/// [`Transport`] do, so that a transport that was written before them still builds.
pub trait HubTransport: SignIn {
    // The accounts of a hub (ADR-030, STEMMA-341).

    /// Starts to bind the key of the token to an account, with the start that `request` holds as
    /// [`BindStart::encode`] writes it. The request carries the token of a sign-in: the key to
    /// bind is the key that signed in. The message of the answer is a [`Started`]; a refusal is
    /// answered with [`ErrorMessage::AccountRefused`] or [`ErrorMessage::KeyBlocked`].
    ///
    /// # Errors
    ///
    /// [`TransportError::Request`] if `request` cannot be read, [`TransportError::Carrier`] if
    /// the carrier fails, and [`TransportError::NoAnswer`] if what comes back is no answer of the
    /// other side. The request binds nothing until the human confirms it, so the caller may
    /// start again.
    fn bind_account(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("start the binding of a key to an account"))
    }

    /// Starts to remove a key from its account, with the start that `request` holds as
    /// [`RemovalStart::encode`] writes it. The request carries no token, so that a lost key can
    /// be removed. The message of the answer is a [`Started`].
    ///
    /// # Errors
    ///
    /// As [`bind_account`](Self::bind_account).
    fn remove_key(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("start the removal of a key from its account"))
    }

    /// Asks for the state of a binding or a removal, with the poll that `request` holds as
    /// [`Poll::encode`] writes it. The request carries no token. The message of the answer is a
    /// [`PollAnswer`].
    ///
    /// # Errors
    ///
    /// As [`bind_account`](Self::bind_account). A poll may complete the request on the hub, and
    /// a poll after that answers the end again, so the caller may poll again.
    fn poll_account(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("poll a request of an account"))
    }

    // The requests of a namespace (ADR-030, STEMMA-360).

    /// Reserves a namespace with a signed reservation, which `request` holds as
    /// [`NamespaceStatement::encode`] writes it (`POST <hub>/api/namespaces`). The message of the
    /// answer is the reservation as the hub holds it, the first statement of the namespace
    /// ([`HeldNamespaceStatement`]). A refused one is answered with
    /// [`ErrorMessage::NamespaceRefused`], or with [`ErrorMessage::KeyBlocked`] first.
    ///
    /// # Errors
    ///
    /// As [`bind_account`](Self::bind_account). After a failure of the carrier the caller may
    /// send the same reservation again: the hub answers a reservation that it holds with the
    /// held one while its namespace exists.
    fn reserve_namespace(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("reserve a namespace"))
    }
}

/// The requests of a client to one namespace on a hub, below `<hub>/<namespace>/api/` (ADR-030),
/// such as the statements of the namespace and the list of its repositories.
///
/// The methods follow the rules of [`Transport`], and each has a body that fails with
/// [`TransportError::Carrier`] of the kind `Unsupported`, as those of [`HubTransport`] do. A
/// namespace that the sender does not see is answered as a private repository is: 401 without a
/// token, and [`ErrorMessage::NotReadable`] with one (decision 9). The old name of a renamed
/// namespace is answered with [`ErrorMessage::NamespaceRenamed`] (decision 14).
pub trait NamespaceTransport: SignIn {
    // The requests of a namespace (ADR-030, STEMMA-360).

    /// Submits a statement of an owner, which `request` holds as
    /// [`NamespaceStatement::encode`] writes it (`POST <hub>/<namespace>/api/statements`). The
    /// message of the answer is the statement as the hub holds it ([`HeldNamespaceStatement`]),
    /// and a refused one is answered with [`ErrorMessage::NamespaceRefused`].
    ///
    /// # Errors
    ///
    /// As [`HubTransport::reserve_namespace`]. After a failure of the carrier the caller may
    /// submit the same statement again: the hub answers a statement that it holds with the held
    /// one.
    fn submit_statement(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("submit a statement of a namespace"))
    }

    /// Asks for the whole list of the statements of the namespace
    /// (`GET <hub>/<namespace>/api/statements`), which the hub answers to owners only. The message
    /// of the answer is the held statements in the order of their numbers, for the reader
    /// [`read_held_namespace`](crate::protocol::namespace::read_held_namespace); another sender
    /// is answered with [`ErrorMessage::NamespaceRefused`] and `not-owner`.
    ///
    /// # Errors
    ///
    /// [`TransportError::Carrier`] if the carrier fails, and [`TransportError::NoAnswer`] if
    /// what comes back is no answer of the other side.
    fn statements(&mut self) -> Result<Answer<'_>, TransportError> {
        Err(not_carried("read the statements of a namespace"))
    }

    /// Creates a repository, which `request` names as [`NewRepository::encode`] writes it
    /// (`POST <hub>/<namespace>/api/repositories`). The message of the answer is the ID that
    /// the hub assigned ([`CreatedRepository`]), and a refused one is answered with
    /// [`ErrorMessage::NamespaceRefused`].
    ///
    /// # Errors
    ///
    /// As [`HubTransport::reserve_namespace`]. After a failure of the carrier the caller may
    /// send the same request again: before the repository has a `main`, the hub answers it with
    /// the same ID.
    fn create_repository(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let _ = request;
        Err(not_carried("create a repository"))
    }

    /// Asks for the repositories of the namespace that the sender may read
    /// (`GET <hub>/<namespace>/api/repositories`). The message of the answer is a
    /// [`RepositoryList`].
    ///
    /// # Errors
    ///
    /// As [`statements`](Self::statements).
    fn repositories(&mut self) -> Result<Answer<'_>, TransportError> {
        Err(not_carried("list the repositories of a namespace"))
    }

    /// Asks for the owner overrides of the repositories of the namespace that the sender may
    /// read (`GET <hub>/<namespace>/api/overrides`). The message of the answer is an
    /// [`OverrideList`].
    ///
    /// # Errors
    ///
    /// As [`statements`](Self::statements).
    fn overrides(&mut self) -> Result<Answer<'_>, TransportError> {
        Err(not_carried("list the owner overrides of a namespace"))
    }
}

/// The failure of a transport that does not carry a request (STEMMA-299): its carrier cannot
/// send it, which no retry mends, so the kind of the error is
/// [`Unsupported`](io::ErrorKind::Unsupported).
fn not_carried(request: &str) -> TransportError {
    TransportError::Carrier(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("this transport does not carry the request to {request}"),
    ))
}

/// What the other side answered to a signed challenge ([`SignIn::answer_challenge`]).
pub enum SignedIn<'a> {
    /// A token, which the transport keeps. Carries its lifetime, counted from the answer.
    Accepted(Duration),
    /// An error in place of the token answer, for the reader [`ErrorMessage::parse`].
    Error(Body<'a>),
}

impl fmt::Debug for SignedIn<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Accepted(lifetime) => write!(f, "SignedIn::Accepted({lifetime:?})"),
            // A body is a stream that is not read yet, so only the case is shown.
            Self::Error(_) => f.write_str("SignedIn::Error(..)"),
        }
    }
}

/// Why a request got no answer. An error that the other side answers is no failure of the
/// transport: it is [`Answer::Error`].
#[derive(Debug)]
#[non_exhaustive]
pub enum TransportError {
    /// The body of the request could not be read from its reader, which is on this side: for an
    /// upload it is the local store. Whether anything reached the other side is not known.
    Request(io::Error),
    /// The carrier failed: the other side was not reached, or the connection broke before the
    /// answer began.
    Carrier(io::Error),
    /// Something came back that is no answer of the other side in the protocol: the other side
    /// failed before it could answer, or something between the two sides answered in its place.
    NoAnswer {
        /// What came back, in the words of the carrier.
        detail: String,
    },
}

impl TransportError {
    /// The error of the reader of the request or of the carrier, if that is what failed.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Request(error) | Self::Carrier(error) => Some(error),
            Self::NoAnswer { .. } => None,
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(error) => write!(f, "the request could not be read: {error}"),
            Self::Carrier(error) => write!(f, "the transport failed: {error}"),
            Self::NoAnswer { detail } => {
                write!(f, "the other side gave no answer of the protocol: {detail}")
            }
        }
    }
}

impl Error for TransportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            // The message includes the message of the cause, so the source is the cause of the
            // cause (see the crate documentation).
            Self::Request(error) | Self::Carrier(error) => error.source(),
            Self::NoAnswer { .. } => None,
        }
    }
}

/// The other side of a [`MemoryTransport`]: what a repository answers to each request, through
/// the operations of the core.
///
/// The methods take the values of [`protocol`](crate::protocol): the transport reads the bytes of
/// a request before it asks. A small answer is returned as a value, which the transport encodes;
/// an object stream is written by this side itself, and the transport passes its bytes on as
/// they are. The answering operation of the core for `refs` and `fetch` is the implementation
/// [`Answering`](crate::serve::Answering), for the tests that fetch from a repository. A side
/// answers a ref update by calling the accepting operation
/// ([`Repository::accept_ref_update`](crate::repository::Repository::accept_ref_update)) with
/// its record and its signer, as the side of the tests of that operation does; this module holds
/// no such side. A test may implement the trait itself to answer what a correct side never
/// answers.
pub trait OtherSide {
    /// Answers the list of references.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers, or the failure that kept it from
    /// answering.
    fn refs(&self) -> Result<RefList, Refusal>;

    /// Answers a fetch request: writes the object stream, with its first line, to `stream`.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers, or the failure that kept it from
    /// answering. What was written to `stream` before is discarded.
    fn fetch(&self, request: &FetchRequest, stream: &mut dyn Write) -> Result<(), Refusal>;

    // The ref update (ADR-025).

    /// Answers a ref update with its receipt, the record entry that was written for it. A side
    /// that accepts none need not implement the method: it fails, as a hub that does not know
    /// the request does.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers ([`ErrorMessage::Stale`],
    /// [`ErrorMessage::Refused`]), or the failure that kept it from answering.
    fn ref_update(&self, update: &RefUpdate) -> Result<RecordEntry, Refusal> {
        let _ = update;
        Err(Refusal::Failed(
            "this side accepts no ref update".to_owned(),
        ))
    }

    // The sign-in (ADR-024).

    /// The part of this side that answers a sign-in, or `None` for a side without one, such as
    /// a repository that is reached without a hub. The method as it is given here returns
    /// `None`: both requests of a sign-in then fail, whatever the request holds, nothing is
    /// issued, and the transport reports [`TransportError::NoAnswer`]. A side that knows its
    /// senders returns itself, as a [`SignInSide`]. The answer must not change while the side
    /// lives: the transport asks once for each request.
    fn sign_in(&self) -> Option<&dyn SignInSide> {
        None
    }

    // The statements on a hub (ADR-025, STEMMA-299). A side answers them by calling the
    // accepting operation for a statement
    // ([`Repository::accept_statement`](crate::repository::Repository::accept_statement)) and
    // the readers of a range ([`held_in`](crate::repository::held_in),
    // [`record_in`](crate::repository::record_in)) with its destinations. A side that answers
    // none of them need not implement the methods: they fail, as a hub that does not know the
    // request does.

    /// Answers a submitted statement with the statement as this side holds it.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers
    /// ([`ErrorMessage::StatementRefused`]), or the failure that kept it from answering.
    fn submit_statement(&self, statement: &Statement) -> Result<HeldStatement, Refusal> {
        let _ = statement;
        Err(Refusal::Failed("this side accepts no statement".to_owned()))
    }

    /// Answers the held statements of a range, in the order of their numbers.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers ([`ErrorMessage::NotReadable`]),
    /// or the failure that kept it from answering.
    fn statements(&self, range: &Range) -> Result<Vec<HeldStatement>, Refusal> {
        let _ = range;
        Err(Refusal::Failed("this side holds no statement".to_owned()))
    }

    /// Answers the entries of the record of a range, in the order of their numbers.
    ///
    /// # Errors
    ///
    /// As [`statements`](Self::statements).
    fn record(&self, range: &Range) -> Result<Vec<RecordEntry>, Refusal> {
        let _ = range;
        Err(Refusal::Failed("this side keeps no record".to_owned()))
    }

    // The upload and the anchor of a push (STEMMA-309). A side answers an upload by calling the
    // receiving operation of a hub
    // ([`Repository::receive_objects`](crate::repository::Repository::receive_objects)), and an
    // anchor by calling
    // [`Repository::accept_anchor`](crate::repository::Repository::accept_anchor). A side that
    // answers neither need not implement the methods.

    /// Answers an upload: reads the object stream from `stream`, with its first line, and
    /// returns once its objects are durable.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers, or the failure that kept it from
    /// answering, such as a stream that its reader refuses.
    fn upload(&self, stream: &mut dyn BufRead) -> Result<(), Refusal> {
        let _ = stream;
        Err(Refusal::Failed("this side accepts no upload".to_owned()))
    }

    /// Answers an anchor with the anchor as this side holds it.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers
    /// ([`ErrorMessage::AnchorRefused`]), or the failure that kept it from answering.
    fn anchor(&self, anchor: &Anchor) -> Result<HeldAnchor, Refusal> {
        let _ = anchor;
        Err(Refusal::Failed("this side accepts no anchor".to_owned()))
    }

    // The anchors of a log (STEMMA-313). A side answers them by calling the reader of the list
    // ([`anchors_in`](crate::repository::anchors_in)) with its destination.

    /// Answers the held anchors of one log, in the order of their numbers.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers ([`ErrorMessage::NotReadable`]),
    /// or the failure that kept it from answering.
    fn anchors(&self, request: &AnchorsRequest) -> Result<Vec<HeldAnchor>, Refusal> {
        let _ = request;
        Err(Refusal::Failed("this side holds no anchor".to_owned()))
    }
}

/// The answers of an [`OtherSide`] to the two requests of a sign-in (ADR-024). They are one
/// trait, so that a side has both methods or none. Whether a method answers or refuses is still
/// the side's: a side that issues a challenge is expected to answer it.
pub trait SignInSide {
    /// Answers a challenge for a sign-in.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers, or the failure that kept it from
    /// answering.
    fn challenge(&self) -> Result<Challenge, Refusal>;

    /// Answers a signed challenge with a token and its lifetime. The signature of `answer`
    /// verifies for its key; whether the address and the nonce count is the question of this
    /// side ([`SignedChallenge::check`]). A hub issues the token after `check` alone and asks no
    /// register: the rights of the key are checked on every request that carries the token
    /// (ADR-024, "The token is issued without the register").
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers, or the failure that kept it from
    /// answering.
    fn token(&self, answer: &SignedChallenge) -> Result<TokenAnswer, Refusal>;
}

// The sides above the repository (ADR-030, STEMMA-363).

/// The other side of a [`MemoryTransport`] that is opened for a hub
/// ([`MemoryTransport::hub`]): what a hub answers to the requests below `<hub>/api/` (ADR-030).
///
/// It has one method per request of a hub. A request that carries the token takes the key of the
/// sender as `signed_in: Option<&PublicKey>`: the key whose signed challenge the token of the
/// transport was issued for, or `None` without a token ([`MemoryTransport::signed_in`]). The side
/// never sees the token (ADR-022). A request that carries no token, such as the removal of a key
/// and the poll (ADR-030, decision 15), takes no key. A side that does not answer a request need
/// not implement its method: the default fails with [`Refusal::Failed`], as a hub that does not
/// know the request does.
pub trait HubSide {
    /// The part of this side that answers a sign-in, or `None` for a side without one, as for
    /// [`OtherSide::sign_in`].
    fn sign_in(&self) -> Option<&dyn SignInSide> {
        None
    }

    // The accounts of a hub (ADR-030, STEMMA-341).

    /// Answers the start of a binding of the key `signed_in` with the answer that the human
    /// confirms at the identity provider.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers
    /// ([`ErrorMessage::AccountRefused`], [`ErrorMessage::KeyBlocked`], and a 401 of a request
    /// without a token, which travels as a failure here), or the failure that kept it from
    /// answering.
    fn bind_account(
        &self,
        start: &BindStart,
        signed_in: Option<&PublicKey>,
    ) -> Result<Started, Refusal> {
        let _ = (start, signed_in);
        Err(Refusal::Failed("this side binds no key".to_owned()))
    }

    /// Answers the start of a removal of a key.
    ///
    /// # Errors
    ///
    /// As [`bind_account`](Self::bind_account).
    fn remove_key(&self, start: &RemovalStart) -> Result<Started, Refusal> {
        let _ = start;
        Err(Refusal::Failed("this side removes no key".to_owned()))
    }

    /// Answers a poll of a binding or a removal.
    ///
    /// # Errors
    ///
    /// As [`bind_account`](Self::bind_account).
    fn poll_account(&self, poll: &Poll) -> Result<PollAnswer, Refusal> {
        let _ = poll;
        Err(Refusal::Failed(
            "this side knows no request of an account".to_owned(),
        ))
    }

    // The requests of a namespace (ADR-030, STEMMA-360).

    /// Answers a reservation with the reservation as this side holds it.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers
    /// ([`ErrorMessage::NamespaceRefused`], [`ErrorMessage::KeyBlocked`]), or the failure that
    /// kept it from answering.
    fn reserve_namespace(
        &self,
        reservation: &NamespaceStatement,
        signed_in: Option<&PublicKey>,
    ) -> Result<HeldNamespaceStatement, Refusal> {
        let _ = (reservation, signed_in);
        Err(Refusal::Failed(
            "this side reserves no namespace".to_owned(),
        ))
    }
}

/// The other side of a [`MemoryTransport`] that is opened for a namespace
/// ([`MemoryTransport::namespace`]): what a hub answers to the requests below
/// `<hub>/<namespace>/api/` (ADR-030).
///
/// The methods of the requests take the key of the sender as those of [`HubSide`] do, and a
/// side that does not answer a request need not implement its method.
pub trait NamespaceSide {
    /// The part of this side that answers a sign-in, or `None` for a side without one, as for
    /// [`OtherSide::sign_in`].
    fn sign_in(&self) -> Option<&dyn SignInSide> {
        None
    }

    // The requests of a namespace (ADR-030, STEMMA-360).

    /// Answers a statement of an owner with the statement as this side holds it.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: the error message that this side answers
    /// ([`ErrorMessage::NamespaceRefused`], [`ErrorMessage::NotReadable`]), or the failure that
    /// kept it from answering.
    fn submit_statement(
        &self,
        statement: &NamespaceStatement,
        signed_in: Option<&PublicKey>,
    ) -> Result<HeldNamespaceStatement, Refusal> {
        let _ = (statement, signed_in);
        Err(Refusal::Failed("this side accepts no statement".to_owned()))
    }

    /// Answers the whole list of the held statements of the namespace, in the order of their
    /// numbers.
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn statements(
        &self,
        signed_in: Option<&PublicKey>,
    ) -> Result<Vec<HeldNamespaceStatement>, Refusal> {
        let _ = signed_in;
        Err(Refusal::Failed("this side holds no statement".to_owned()))
    }

    /// Answers the creation of a repository with its ID.
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn create_repository(
        &self,
        request: &NewRepository,
        signed_in: Option<&PublicKey>,
    ) -> Result<CreatedRepository, Refusal> {
        let _ = (request, signed_in);
        Err(Refusal::Failed(
            "this side creates no repository".to_owned(),
        ))
    }

    /// Answers the list of the repositories that the sender may read.
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn repositories(&self, signed_in: Option<&PublicKey>) -> Result<RepositoryList, Refusal> {
        let _ = signed_in;
        Err(Refusal::Failed("this side lists no repository".to_owned()))
    }

    /// Answers the list of the owner overrides of the repositories that the sender may read.
    ///
    /// # Errors
    ///
    /// As [`submit_statement`](Self::submit_statement).
    fn overrides(&self, signed_in: Option<&PublicKey>) -> Result<OverrideList, Refusal> {
        let _ = signed_in;
        Err(Refusal::Failed("this side lists no override".to_owned()))
    }
}

/// What the transport reports for a side without a sign-in, in place of a challenge and of a
/// token answer.
const NO_SIGN_IN: &str = "this side has no sign-in";

/// What a [`MemoryTransport`] was opened for (ADR-030).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Repository,
    Hub,
    Namespace,
}

impl Role {
    /// The role in the words of a message.
    fn describe(self) -> &'static str {
        match self {
            Self::Repository => "a repository",
            Self::Hub => "a hub",
            Self::Namespace => "a namespace",
        }
    }
}

/// The accessor of the part of a side that answers a sign-in, by the role that a
/// [`MemoryTransport`] was opened for.
type SignInOf<S> = for<'a> fn(&'a S) -> Option<&'a dyn SignInSide>;

/// Why an [`OtherSide`] did not answer with the message that was asked for.
#[derive(Debug)]
#[non_exhaustive]
pub enum Refusal {
    /// It answers this error, which travels as [`Answer::Error`].
    Error(ErrorMessage),
    /// It failed before it could answer, for example because its store could not be read. The
    /// text reaches the caller as [`TransportError::NoAnswer`].
    Failed(String),
}

impl From<ErrorMessage> for Refusal {
    fn from(message: ErrorMessage) -> Self {
        Self::Error(message)
    }
}

/// A transport in memory, for tests: it joins the caller to a side in the same process
/// ([`OtherSide`], [`HubSide`], or [`NamespaceSide`]), with no socket and no second server
/// (ADR-022).
///
/// Between the two sides travel bytes, as over a network. A request is read to its end and
/// parsed by the strict reader of the protocol, as a hub parses it, which for a ref update
/// includes the check of its signature. A list of references, a receipt, and an
/// error are encoded by their writers; an object stream is passed on as the other side wrote it,
/// unread. So the caller reads an answer with the reader that it uses for every transport. A
/// request that the reader refuses is answered with the error of the protocol
/// ([`ErrorMessage`]): `unsupported-version` for another protocol version, `malformed` for
/// everything else, and the other side is not asked.
///
/// The answer is complete before the method returns, and it is held in memory. This transport
/// compresses nothing and sets no bound for the size of a request.
///
/// A sign-in runs as over a network too: the token answer of the other side is encoded and read
/// back with [`TokenAnswer::parse`], and its token is kept ([`holds_token`](Self::holds_token)).
/// With the token the transport keeps the key of the signed challenge that it was issued for
/// ([`signed_in`](Self::signed_in)). That key, and never the token, is what the side of a hub or
/// of a namespace learns about the sender (ADR-022, ADR-030). The `Debug` form shows no token.
///
/// The transport is opened for one role, as one over HTTP is opened for one address (ADR-030):
/// for a repository ([`new`](Self::new)), a hub ([`hub`](Self::hub)), or a namespace
/// ([`namespace`](Self::namespace)). The role decides which part of the side answers the
/// sign-in. A transport refuses every request of another role than its own with
/// [`TransportError::Carrier`] of the kind [`Unsupported`](io::ErrorKind::Unsupported), before it
/// reads the request and even if the side answers it, as the transport over HTTP does.
#[derive(Debug)]
pub struct MemoryTransport<S> {
    side: S,
    /// What the transport was opened for.
    role: Role,
    /// The part of the side that answers the sign-in, by the role of the transport.
    sign_in: SignInOf<S>,
    /// The token of the last sign-in that was issued, with the key of the signed challenge that
    /// it was issued for: the two change together.
    session: Option<(Token, PublicKey)>,
}

impl<S: OtherSide> MemoryTransport<S> {
    /// A transport to the repository that `side` answers for, not signed in.
    pub fn new(side: S) -> Self {
        Self::opened(side, Role::Repository, <S as OtherSide>::sign_in)
    }
}

impl<S: HubSide> MemoryTransport<S> {
    /// A transport to the hub that `side` answers for, not signed in (ADR-030).
    pub fn hub(side: S) -> Self {
        Self::opened(side, Role::Hub, <S as HubSide>::sign_in)
    }
}

impl<S: NamespaceSide> MemoryTransport<S> {
    /// A transport to the namespace that `side` answers for, not signed in (ADR-030).
    pub fn namespace(side: S) -> Self {
        Self::opened(side, Role::Namespace, <S as NamespaceSide>::sign_in)
    }
}

impl<S> MemoryTransport<S> {
    fn opened(side: S, role: Role, sign_in: SignInOf<S>) -> Self {
        Self {
            side,
            role,
            sign_in,
            session: None,
        }
    }

    /// Whether the transport holds a token, because a sign-in was answered with one. It says
    /// nothing about the lifetime: the transport has no clock, and a sign-in that is refused
    /// later leaves the token of the earlier one where it is.
    pub fn holds_token(&self) -> bool {
        self.session.is_some()
    }

    /// The key whose signed challenge the token of the transport was issued for, or `None`
    /// without a token. It changes with the token: a sign-in that is answered with a token
    /// replaces it, and one that is refused leaves it. This is the key that the methods of a
    /// [`HubSide`] and of a [`NamespaceSide`] receive as `signed_in` (ADR-030).
    pub fn signed_in(&self) -> Option<&PublicKey> {
        self.session.as_ref().map(|(_, key)| key)
    }

    /// The other side.
    pub fn side(&self) -> &S {
        &self.side
    }

    /// Refuses a request of `role` on a transport that was opened for another role, as the
    /// transport over HTTP does, before the request is read.
    fn carries(&self, role: Role) -> Result<(), TransportError> {
        if self.role == role {
            return Ok(());
        }
        Err(not_carried(&format!(
            "{}: it is opened for {}",
            role.describe(),
            self.role.describe()
        )))
    }

    /// The part of the side that answers a sign-in, or the refusal of a side without one.
    fn sign_in_side(&self) -> Result<&dyn SignInSide, Refusal> {
        (self.sign_in)(&self.side).ok_or_else(|| Refusal::Failed(NO_SIGN_IN.to_owned()))
    }
}

/// The answer of the other side as it travels: the encoded message, the encoded error, or no
/// answer.
fn answer<'a>(result: Result<Vec<u8>, Refusal>) -> Result<Answer<'a>, TransportError> {
    match result {
        Ok(message) => Ok(Answer::Message(Box::new(Cursor::new(message)))),
        Err(Refusal::Error(error)) => Ok(Answer::Error(Box::new(Cursor::new(error.encode())))),
        Err(Refusal::Failed(detail)) => Err(TransportError::NoAnswer { detail }),
    }
}

impl<S> SignIn for MemoryTransport<S> {
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        answer(
            self.sign_in_side()
                .and_then(SignInSide::challenge)
                .map(|challenge| challenge.encode()),
        )
    }

    fn answer_challenge(&mut self, request: &mut dyn Read) -> Result<SignedIn<'_>, TransportError> {
        let bytes = read_request(request)?;
        // The side is asked for its sign-in before the request is parsed: one without it parses
        // no request.
        let issued = self
            .sign_in_side()
            .and_then(|side| match SignedChallenge::parse(&bytes) {
                Ok(signed) => side
                    .token(&signed)
                    .map(|answer| (answer, signed.key().clone())),
                Err(error) => Err(ErrorMessage::from(&error).into()),
            });
        match issued {
            Ok((answer, key)) => {
                // The token answer travels as bytes and is read by the reader of every transport.
                let answer = TokenAnswer::parse(&answer.encode()).map_err(|error| {
                    TransportError::NoAnswer {
                        detail: format!("the token answer of the sign-in cannot be read: {error}"),
                    }
                })?;
                let lifetime = answer.lifetime();
                self.session = Some((answer.into_token(), key));
                Ok(SignedIn::Accepted(lifetime))
            }
            Err(Refusal::Error(error)) => {
                Ok(SignedIn::Error(Box::new(Cursor::new(error.encode()))))
            }
            Err(Refusal::Failed(detail)) => Err(TransportError::NoAnswer { detail }),
        }
    }
}

// The roles above the repository (ADR-030, STEMMA-363, STEMMA-341, STEMMA-360). A request of a
// hub or of a namespace is read by its reader, as a hub reads it, and the side receives the key
// that signed in where the request carries the token.

// The requests of an account (STEMMA-341). The removal and the poll carry no token, so the side
// gets no key for them, as a hub over HTTP gets none.
impl<S: HubSide> HubTransport for MemoryTransport<S> {
    fn bind_account(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Hub)?;
        let bytes = read_request(request)?;
        let start = match BindStart::parse(&bytes) {
            Ok(start) => start,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        let signed_in = self.signed_in();
        answer(
            self.side
                .bind_account(&start, signed_in)
                .map(|started| started.encode()),
        )
    }

    fn remove_key(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Hub)?;
        let bytes = read_request(request)?;
        let start = match RemovalStart::parse(&bytes) {
            Ok(start) => start,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(self.side.remove_key(&start).map(|started| started.encode()))
    }

    fn poll_account(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Hub)?;
        let bytes = read_request(request)?;
        let poll = match Poll::parse(&bytes) {
            Ok(poll) => poll,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(self.side.poll_account(&poll).map(|state| state.encode()))
    }

    // The reservation of a namespace (STEMMA-360).
    fn reserve_namespace(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Hub)?;
        let bytes = read_request(request)?;
        let reservation = match NamespaceStatement::parse(&bytes) {
            Ok(reservation) => reservation,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        let signed_in = self.signed_in();
        answer(
            self.side
                .reserve_namespace(&reservation, signed_in)
                .map(|held| held.encode()),
        )
    }
}

impl<S: NamespaceSide> NamespaceTransport for MemoryTransport<S> {
    fn submit_statement(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Namespace)?;
        let bytes = read_request(request)?;
        let statement = match NamespaceStatement::parse(&bytes) {
            Ok(statement) => statement,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        let signed_in = self.signed_in();
        answer(
            self.side
                .submit_statement(&statement, signed_in)
                .map(|held| held.encode()),
        )
    }

    fn statements(&mut self) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Namespace)?;
        answer(self.side.statements(self.signed_in()).map(|held| {
            held.iter()
                .flat_map(HeldNamespaceStatement::encode)
                .collect()
        }))
    }

    fn create_repository(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Namespace)?;
        let bytes = read_request(request)?;
        let request = match NewRepository::parse(&bytes) {
            Ok(request) => request,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        let signed_in = self.signed_in();
        answer(
            self.side
                .create_repository(&request, signed_in)
                .map(|created| created.encode()),
        )
    }

    fn repositories(&mut self) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Namespace)?;
        answer(
            self.side
                .repositories(self.signed_in())
                .map(|list| list.encode()),
        )
    }

    fn overrides(&mut self) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Namespace)?;
        answer(
            self.side
                .overrides(self.signed_in())
                .map(|list| list.encode()),
        )
    }
}

impl<S: OtherSide> Transport for MemoryTransport<S> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        answer(self.side.refs().map(|list| list.encode()))
    }

    fn fetch(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let mut bytes = Vec::new();
        request
            .read_to_end(&mut bytes)
            .map_err(TransportError::Request)?;
        let request = match FetchRequest::parse(&bytes) {
            Ok(request) => request,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        let mut stream = Vec::new();
        answer(self.side.fetch(&request, &mut stream).map(|()| stream))
    }

    fn ref_update(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let mut bytes = Vec::new();
        request
            .read_to_end(&mut bytes)
            .map_err(TransportError::Request)?;
        let update = match RefUpdate::parse(&bytes) {
            Ok(update) => update,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(self.side.ref_update(&update).map(|entry| entry.encode()))
    }

    // The statements on a hub (STEMMA-299).

    fn submit_statement(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let bytes = read_request(request)?;
        let statement = match Statement::parse(&bytes) {
            Ok(statement) => statement,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(
            self.side
                .submit_statement(&statement)
                .map(|held| held.encode()),
        )
    }

    fn statements(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let bytes = read_request(request)?;
        let range = match Range::parse(&bytes) {
            Ok(range) => range,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(
            self.side
                .statements(&range)
                .map(|held| held.iter().flat_map(HeldStatement::encode).collect()),
        )
    }

    fn record(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let bytes = read_request(request)?;
        let range = match Range::parse(&bytes) {
            Ok(range) => range,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(
            self.side
                .record(&range)
                .map(|entries| entries.iter().flat_map(RecordEntry::encode).collect()),
        )
    }

    // The upload and the anchor of a push (STEMMA-309).

    fn upload(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        // The stream is passed on as it is: the side reads it with the reader of the protocol,
        // as a hub does.
        let bytes = read_request(request)?;
        answer(self.side.upload(&mut bytes.as_slice()).map(|()| Vec::new()))
    }

    fn anchor(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let bytes = read_request(request)?;
        let anchor = match Anchor::parse(&bytes) {
            Ok(anchor) => anchor,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(self.side.anchor(&anchor).map(|held| held.encode()))
    }

    // The anchors of a log (STEMMA-313).

    fn anchors(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.carries(Role::Repository)?;
        let bytes = read_request(request)?;
        let request = match AnchorsRequest::parse(&bytes) {
            Ok(request) => request,
            Err(error) => return answer(Err(ErrorMessage::from(&error).into())),
        };
        answer(
            self.side
                .anchors(&request)
                .map(|held| held.iter().flat_map(HeldAnchor::encode).collect()),
        )
    }
}

/// The bytes of a request, read to its end (STEMMA-299).
fn read_request(request: &mut dyn Read) -> Result<Vec<u8>, TransportError> {
    let mut bytes = Vec::new();
    request
        .read_to_end(&mut bytes)
        .map_err(TransportError::Request)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;

// The requests of a namespace (ADR-030, STEMMA-360).
#[cfg(test)]
mod namespace_tests;
