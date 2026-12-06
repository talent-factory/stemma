//! The requests of a client to a namespace (ADR-027, ADR-030, STEMMA-322): the one place that
//! holds what a client sends and what it checks in the answers, over any [`HubTransport`] or
//! [`NamespaceTransport`].
//!
//! - [`reserve_namespace`] sends a signed reservation and checks that the hub holds it as the
//!   first statement of the new namespace.
//! - [`namespace_state`] reads the whole list of the statements of a namespace (owners only) and
//!   folds it into the state of the namespace, as the hub does.
//! - [`act_on_namespace`] reads that list, signs an act of an owner after its last statement,
//!   and submits it ([`submit_namespace_statement`], which sends a signed statement and checks
//!   that the hub holds it): the grant and the withdrawal of a right, the rename of a
//!   repository or of the namespace, the deletion and the restoration of a repository, the
//!   freeze and its lifting, and "private only".
//! - [`create_repository`], [`namespace_repositories`], and [`namespace_overrides`] create a
//!   repository and read the two lists that a reader of the namespace may read.
//!
//! The procedures write nothing: no file, no configuration, and no entry of a log. A rename is
//! reported with its new name, and the client changes no configuration on its own (ADR-027).
//!
//! Whether the key that signed the held statements is the key of the hub is not checked here:
//! no remote pins a key for a namespace. The procedures check that every held statement of one
//! answer carries the same key of the hub, so that a list cannot mix the statements of two hubs.

use std::error::Error;
use std::fmt;
use std::io::{self, Read};

use super::{Answer, Body, HubTransport, NamespaceTransport, TransportError};
use crate::protocol::held::HeldParseError;
use crate::protocol::namespace::{
    fold, read_held_namespace, Act, CreatedRepository, FoldError, HeldNamespaceParseError,
    HeldNamespaceStatement, Name, NamespaceBody, NamespaceRefusal, NamespaceSealError,
    NamespaceState, NamespaceStatement, NewRepository, OverrideList, RepositoryList,
};
use crate::protocol::record::HubAddress;
use crate::protocol::{ErrorMessage, ParseError, RepositoryId};
use crate::signature::{PublicKey, Signer};

/// The longest answer and the longest error message that the procedures read, in bytes. It is
/// the bound of the client for the answers of a namespace (ADR-023): the longest answers are the
/// list of the statements and the list of the owner overrides, which grow with the namespace. An
/// answer that does not fit is refused as [`NamespaceError::TooLarge`].
pub const MAX_NAMESPACE_MESSAGE: u64 = 64 * 1024 * 1024;

/// Reserves a namespace with `reservation`, a signed statement of the kind
/// `namespace-reservation` (ADR-030, decision 10). Returns the reservation as the hub holds it:
/// number 1 of the new namespace, with the ID that the hub assigned.
///
/// The hub may ask for a sign-in with the key of the reservation first
/// ([`sign_in`](super::sign_in)); the reservation proves the account by its own signature.
/// Sending the same reservation again after a failure of the carrier is answered with the held
/// one while its namespace exists.
///
/// # Errors
///
/// [`NamespaceError::Kind`] if `reservation` is no reservation (nothing is sent),
/// [`NamespaceError::Changed`] if the hub holds another statement than the one sent,
/// [`NamespaceError::Number`] if it holds it under another number than 1, and the errors of
/// reading an answer that [`NamespaceError`] names.
pub fn reserve_namespace(
    transport: &mut dyn HubTransport,
    reservation: &NamespaceStatement,
) -> Result<HeldNamespaceStatement, NamespaceError> {
    if !matches!(reservation.body(), NamespaceBody::Reservation { .. }) {
        return Err(NamespaceError::Kind);
    }
    let answer = transport
        .reserve_namespace(&mut &reservation.encode()[..])
        .map_err(NamespaceError::Transport)?;
    let held = read_held_one(answer)?;
    if held.statement() != reservation {
        return Err(NamespaceError::Changed);
    }
    if held.number() != 1 {
        return Err(NamespaceError::Number {
            expected: 1,
            held: held.number(),
        });
    }
    Ok(held)
}

/// Submits `statement`, a signed statement of an owner (ADR-030, decision 10). Returns it as
/// the hub holds it. A statement that the hub holds already is answered with the held one, so
/// the caller may submit it again after a failure of the carrier.
///
/// # Errors
///
/// [`NamespaceError::Kind`] if `statement` is a reservation (nothing is sent),
/// [`NamespaceError::Changed`] if the hub holds another statement than the one sent, and the
/// errors of reading an answer that [`NamespaceError`] names.
pub fn submit_namespace_statement(
    transport: &mut dyn NamespaceTransport,
    statement: &NamespaceStatement,
) -> Result<HeldNamespaceStatement, NamespaceError> {
    if statement.body().namespace().is_none() {
        return Err(NamespaceError::Kind);
    }
    let answer = transport
        .submit_statement(&mut &statement.encode()[..])
        .map_err(NamespaceError::Transport)?;
    let held = read_held_one(answer)?;
    if held.statement() != statement {
        return Err(NamespaceError::Changed);
    }
    Ok(held)
}

/// What a client learns from the list of the statements of a namespace: the list, its state by
/// the fold, and the key of the hub that signed every held statement of it. Only
/// [`namespace_state`] makes one, so the three belong together.
#[derive(Debug, Clone)]
pub struct NamespaceView {
    held: Vec<HeldNamespaceStatement>,
    state: NamespaceState,
    hub_key: PublicKey,
}

impl NamespaceView {
    /// The held statements, in the order of the hub; never empty.
    pub fn held(&self) -> &[HeldNamespaceStatement] {
        &self.held
    }

    /// The fold of [`held`](Self::held).
    pub fn state(&self) -> &NamespaceState {
        &self.state
    }

    /// The key that signed every held statement.
    pub fn hub_key(&self) -> &PublicKey {
        &self.hub_key
    }
}

/// Reads the whole list of the statements of the namespace (owners only, ADR-030, decision 10)
/// and folds it as the hub at `hub` does ([`fold`]).
///
/// # Errors
///
/// [`NamespaceError::Held`] if the list cannot be read, [`NamespaceError::HubKeys`] if its held
/// statements are not all signed by one key, [`NamespaceError::Fold`] if it does not fold (an
/// empty list among them), and the errors of reading an answer that [`NamespaceError`] names.
/// A sender that is no owner is refused by the hub with `not-owner`
/// ([`NamespaceError::Refused`]). A list whose namespace is now called by another name than
/// `namespace`, the name under which it was asked for, is [`NamespaceError::OtherNamespace`]:
/// the hub answered with the list of another namespace.
pub fn namespace_state(
    transport: &mut dyn NamespaceTransport,
    hub: &HubAddress,
    namespace: &Name,
) -> Result<NamespaceView, NamespaceError> {
    let answer = transport.statements().map_err(NamespaceError::Transport)?;
    let held = read_held_namespace(&message(answer)?).map_err(NamespaceError::Held)?;
    let state = fold(hub, &held).map_err(NamespaceError::Fold)?;
    // The fold refuses an empty list, so there is a first one.
    let hub_key = held[0].hub_key();
    if held.iter().any(|one| one.hub_key() != hub_key) {
        return Err(NamespaceError::HubKeys);
    }
    if state.name() != namespace {
        return Err(NamespaceError::OtherNamespace(state.name().clone()));
    }
    Ok(NamespaceView {
        held,
        state,
        hub_key,
    })
}

/// Acts as an owner of the namespace `namespace` (ADR-027): reads the list of its statements
/// ([`namespace_state`]), signs `act` for the hub at `hub` with the key of `signer`, after the
/// last held statement of the list, asks the fold whether it admits the statement, and submits
/// it ([`submit_namespace_statement`]). Returns the held statement and the state before it.
///
/// A statement that the fold does not admit (a right granted twice, a freeze of a frozen
/// repository, a name that the list gave before) is not sent: the hub would refuse it with the
/// same reason. The fold knows the repositories that statements of the list named: a restoration
/// of one it does not know as deleted, and a lifting of one it does not know as frozen, are
/// refused here as `redundant`. Whether another named repository exists is data of the hub,
/// which refuses an unknown one with `unknown-repository`.
///
/// # Errors
///
/// [`NamespaceError::List`] with the error of [`namespace_state`] if the list cannot be read or
/// folded, [`NamespaceError::Sign`] if `act` breaks a rule of a statement or the signer fails, and
/// [`NamespaceError::Admit`] if the fold does not admit it; in these three cases nothing was
/// sent. After the submission: the errors of [`submit_namespace_statement`], and
/// [`NamespaceError::HeldByOtherKey`] if the hub holds the statement under another key than the
/// one that signed the list, and [`NamespaceError::Number`] if it holds it under another number
/// than the one after the last of the list. Another owner who submitted a statement between the
/// reading and the submission makes the hub refuse this one as `stale`; a new call reads the list
/// again.
pub fn act_on_namespace(
    transport: &mut dyn NamespaceTransport,
    hub: &HubAddress,
    namespace: &Name,
    act: Act,
    signer: &dyn Signer,
) -> Result<(HeldNamespaceStatement, NamespaceView), NamespaceError> {
    let view = namespace_state(transport, hub, namespace)
        .map_err(|error| NamespaceError::List(Box::new(error)))?;
    let body = NamespaceBody::Act {
        namespace: view.state.id(),
        after: view.state.last(),
        act,
    };
    let statement =
        NamespaceStatement::sign(hub.clone(), body, signer).map_err(NamespaceError::Sign)?;
    view.state
        .admit(&statement)
        .map_err(NamespaceError::Admit)?;
    let held = submit_namespace_statement(transport, &statement)?;
    if held.hub_key() != view.hub_key {
        return Err(NamespaceError::HeldByOtherKey(held.number()));
    }
    let expected = view.state.last() + 1;
    if held.number() != expected {
        return Err(NamespaceError::Number {
            expected,
            held: held.number(),
        });
    }
    Ok((held, view))
}

/// Creates a repository in the namespace (ADR-030, decision 8). Returns the ID that the hub
/// assigned. A repetition by the same account with the same visibility, before the repository
/// has a `main`, is answered with the same ID, so the caller may send it again.
///
/// # Errors
///
/// The errors of reading an answer that [`NamespaceError`] names, with
/// [`NamespaceError::Answer`] for an answer that is no [`CreatedRepository`].
pub fn create_repository(
    transport: &mut dyn NamespaceTransport,
    request: &NewRepository,
) -> Result<RepositoryId, NamespaceError> {
    let answer = transport
        .create_repository(&mut &request.encode()[..])
        .map_err(NamespaceError::Transport)?;
    CreatedRepository::parse(&message(answer)?)
        .map(|created| created.id())
        .map_err(NamespaceError::Answer)
}

/// Reads the repositories of the namespace that the sender may read (ADR-030, decision 11).
///
/// # Errors
///
/// The errors of reading an answer that [`NamespaceError`] names, with
/// [`NamespaceError::Answer`] for an answer that is no [`RepositoryList`].
pub fn namespace_repositories(
    transport: &mut dyn NamespaceTransport,
) -> Result<RepositoryList, NamespaceError> {
    let answer = transport
        .repositories()
        .map_err(NamespaceError::Transport)?;
    RepositoryList::parse(&message(answer)?).map_err(NamespaceError::Answer)
}

/// Reads the owner overrides of the repositories of the namespace that the sender may read
/// (ADR-030, decision 12).
///
/// # Errors
///
/// The errors of reading an answer that [`NamespaceError`] names, with
/// [`NamespaceError::Overrides`] for an answer that is no [`OverrideList`].
pub fn namespace_overrides(
    transport: &mut dyn NamespaceTransport,
) -> Result<OverrideList, NamespaceError> {
    let answer = transport.overrides().map_err(NamespaceError::Transport)?;
    OverrideList::parse(&message(answer)?).map_err(NamespaceError::Overrides)
}

/// One held statement of a namespace in the answer, or the error in its place.
fn read_held_one(answer: Answer<'_>) -> Result<HeldNamespaceStatement, NamespaceError> {
    HeldNamespaceStatement::parse(&message(answer)?).map_err(NamespaceError::Answer)
}

/// The bytes of a message, or the error that the hub answered in its place.
fn message(answer: Answer<'_>) -> Result<Vec<u8>, NamespaceError> {
    match answer {
        Answer::Message(body) => read(body),
        Answer::Error(body) => Err(refused(body)),
    }
}

/// Reads an answer to its end, up to the bound of this side.
fn read(body: Body<'_>) -> Result<Vec<u8>, NamespaceError> {
    let mut bytes = Vec::new();
    body.take(MAX_NAMESPACE_MESSAGE + 1)
        .read_to_end(&mut bytes)
        .map_err(NamespaceError::Body)?;
    if bytes.len() as u64 > MAX_NAMESPACE_MESSAGE {
        return Err(NamespaceError::TooLarge);
    }
    Ok(bytes)
}

/// The error that the hub answered, or why it cannot be read. A body that cannot be read to its
/// end, or that is too long, is said to be the body of an error, so that the caller still learns
/// that the hub refused.
fn refused(body: Body<'_>) -> NamespaceError {
    match read(body) {
        Ok(bytes) => match ErrorMessage::parse(&bytes) {
            Ok(message) => NamespaceError::Refused(message),
            Err(error) => NamespaceError::ErrorParse(error),
        },
        Err(NamespaceError::Body(error)) => NamespaceError::ErrorBody(error),
        Err(NamespaceError::TooLarge) => NamespaceError::ErrorTooLarge,
        Err(other) => other,
    }
}

/// Why a request of a namespace did not end with the answer that it asks for.
#[derive(Debug)]
#[non_exhaustive]
pub enum NamespaceError {
    /// A request got no answer.
    Transport(TransportError),
    /// The body of an answer could not be read to its end.
    Body(io::Error),
    /// An answer is longer than [`MAX_NAMESPACE_MESSAGE`].
    TooLarge,
    /// The reader of a held statement, a created repository, or a list of repositories refused
    /// the answer.
    Answer(ParseError),
    /// The reader of the list of the statements refused it.
    Held(HeldNamespaceParseError),
    /// The reader of the list of the owner overrides refused it.
    Overrides(HeldParseError),
    /// The hub answered with an error: [`ErrorMessage::NamespaceRefused`] for a refusal of the
    /// namespace, [`ErrorMessage::NamespaceRenamed`] for the old name of a renamed namespace,
    /// [`ErrorMessage::NotReadable`] for a namespace that the sender does not see, or another
    /// error.
    Refused(ErrorMessage),
    /// The hub answered with an error, and the reader of the error refused it.
    ErrorParse(ParseError),
    /// The hub answered with an error whose body could not be read to its end.
    ErrorBody(io::Error),
    /// The hub answered with an error longer than [`MAX_NAMESPACE_MESSAGE`].
    ErrorTooLarge,
    /// The list of the statements does not fold.
    Fold(FoldError),
    /// The held statements of an answer are not all signed by one key of the hub.
    HubKeys,
    /// The list of the statements is that of the namespace now called by this name, not of the
    /// namespace that was asked for.
    OtherNamespace(Name),
    /// The list of the statements could not be read or folded before an act of an owner, with
    /// the error of [`namespace_state`]; nothing was sent.
    List(Box<NamespaceError>),
    /// The hub holds the statement, under this number, but signed it with another key than the
    /// list that the statement follows.
    HeldByOtherKey(u64),
    /// The statement cannot be signed: a value breaks a rule, or the signer fails.
    Sign(NamespaceSealError),
    /// The fold of the list does not admit the statement; nothing was sent.
    Admit(NamespaceRefusal),
    /// The procedure was given a statement of the wrong kind for its request; nothing was sent.
    Kind,
    /// The hub answered with another held statement than the one sent.
    Changed,
    /// The hub holds the statement that was sent, but under another number than the expected
    /// one: 1 for a reservation, the one after the last of the list for an act.
    Number {
        /// The number that the statement should have.
        expected: u64,
        /// The number under which the hub holds it.
        held: u64,
    },
}

impl NamespaceError {
    /// The error of the carrier or of the body of an answer, if that is what failed.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Transport(error) => error.io_error(),
            Self::Body(error) | Self::ErrorBody(error) => Some(error),
            Self::List(error) => error.io_error(),
            _ => None,
        }
    }

    /// Whether no statement reached the hub: the list before it could not be read or folded,
    /// the statement could not be signed, the fold refused it, or the procedure was given a
    /// statement of the wrong kind. Every other error comes from the request itself, which may
    /// have reached the hub.
    pub fn nothing_sent(&self) -> bool {
        matches!(
            self,
            Self::List(_) | Self::Sign(_) | Self::Admit(_) | Self::Kind
        )
    }

    /// Whether the hub answered the request with an error: one that the reader took
    /// ([`Refused`](Self::Refused)), or one whose body could not be parsed, could not be read, or
    /// was too long. The hub then did not do what was asked. Every other error leaves that open,
    /// except those of [`nothing_sent`](Self::nothing_sent). It does not look into
    /// [`List`](Self::List), which is a read before anything was sent; a caller that wants the
    /// refusal of that read unwraps it.
    pub fn hub_refused(&self) -> bool {
        matches!(
            self,
            Self::Refused(_) | Self::ErrorParse(_) | Self::ErrorBody(_) | Self::ErrorTooLarge
        )
    }
}

impl fmt::Display for NamespaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => {
                write!(f, "a request of the namespace got no answer: {error}")
            }
            Self::Body(error) => write!(f, "cannot read an answer of the hub: {error}"),
            Self::TooLarge => write!(
                f,
                "an answer of the hub is longer than {MAX_NAMESPACE_MESSAGE} bytes"
            ),
            Self::Answer(error) => write!(f, "cannot read the answer of the hub: {error}"),
            Self::Held(error) => {
                write!(f, "cannot read the statements of the namespace: {error}")
            }
            Self::Overrides(error) => write!(f, "cannot read the owner overrides: {error}"),
            Self::Refused(message) => write!(f, "the hub refused: {message}"),
            Self::ErrorParse(error) => write!(f, "cannot read the error of the hub: {error}"),
            Self::ErrorBody(error) => write!(
                f,
                "the hub answered with an error whose body cannot be read: {error}"
            ),
            Self::ErrorTooLarge => write!(
                f,
                "the hub answered with an error longer than {MAX_NAMESPACE_MESSAGE} bytes"
            ),
            Self::Fold(error) => {
                write!(f, "the statements of the namespace do not fold: {error}")
            }
            Self::HubKeys => f.write_str(
                "the statements of the namespace are not all signed by one key of the hub",
            ),
            Self::OtherNamespace(name) => write!(
                f,
                "the hub answered with the statements of the namespace {name}, not of the one \
                 asked for"
            ),
            Self::List(error) => write!(f, "{error}"),
            Self::HeldByOtherKey(number) => write!(
                f,
                "the hub holds the statement as number {number}, but signed it with another key \
                 than the list of the namespace"
            ),
            Self::Sign(error) => write!(f, "cannot sign the statement: {error}"),
            Self::Admit(refusal) => write!(
                f,
                "the statements of the namespace do not admit this one: {refusal}"
            ),
            Self::Kind => f.write_str("this request does not take a statement of this kind"),
            Self::Changed => {
                f.write_str("the hub answered with another statement than the one sent")
            }
            Self::Number { expected, held } => write!(
                f,
                "the hub holds the statement as number {held}, not as number {expected}"
            ),
        }
    }
}

impl Error for NamespaceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            // Each message includes the message of its cause, so the source is the cause of the
            // cause (see the crate documentation).
            Self::Transport(error) => error.source(),
            Self::Body(error) | Self::ErrorBody(error) => error.source(),
            Self::Answer(error) | Self::ErrorParse(error) => error.source(),
            Self::Held(error) => error.source(),
            Self::Overrides(error) => error.source(),
            Self::Refused(message) => message.source(),
            Self::Fold(error) => error.source(),
            Self::Sign(error) => error.source(),
            Self::List(error) => error.source(),
            Self::TooLarge
            | Self::ErrorTooLarge
            | Self::HubKeys
            | Self::OtherNamespace(_)
            | Self::HeldByOtherKey(_)
            | Self::Number { .. }
            | Self::Admit(_)
            | Self::Kind
            | Self::Changed => None,
        }
    }
}

#[cfg(test)]
mod tests;
