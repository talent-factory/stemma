//! The device flow of a client at a hub (ADR-024, ADR-030, STEMMA-341): the one place that holds
//! the order of the requests of an account, over any [`HubTransport`]. [`bind_key`] binds the key
//! of the token to an account, and [`remove_key`] removes a key from its account: each sends its
//! start, shows the human where to confirm and with which code, and polls with the handle until
//! the hub answers that it is done or refuses.
//!
//! The procedure writes nothing: no file, no configuration, and no entry of a log. An end before
//! the human confirms (an interrupt of the command) leaves nothing behind; the open request on the
//! hub expires. Once the human has confirmed, the hub may bind or remove the key at the next poll,
//! so an end after that point may leave the work done on the hub; a new call says the state.

use std::error::Error;
use std::fmt;
use std::io::{self, Read};
use std::time::Duration;

use super::{Answer, Body, HubTransport, TransportError};
use crate::protocol::account::{BindStart, Poll, PollAnswer, RemovalStart, Started};
use crate::protocol::namespace::Name;
use crate::protocol::{ErrorMessage, ParseError};

/// The longest answer and the longest error message that the procedure reads, in bytes. It is the
/// bound of the client for the answers of an account (ADR-023). The longest message is the answer
/// to a start, with a URI of at most 2048 bytes and a handle whose length the protocol leaves to
/// the hub: an answer whose handle does not fit is refused as [`AccountError::TooLarge`].
pub const MAX_ACCOUNT_MESSAGE: u64 = 16 * 1024;

/// What the device flow needs from the caller: a way to show the human the answer to the start,
/// and a way to wait between two polls. A command shows the URI and the code on standard error
/// and sleeps; a test records them and does not sleep.
pub trait DeviceFlow {
    /// Shows the human where to confirm ([`Started::uri`]) and with which code
    /// ([`Started::code`]), and how long the code counts. Called once, before the first wait. The
    /// handle is not for the human.
    ///
    /// # Errors
    ///
    /// The error of the output, if the human cannot be shown the code: the flow ends then, since
    /// nobody could confirm it ([`AccountError::Show`]).
    fn show(&mut self, started: &Started) -> io::Result<()>;

    /// Waits `duration` before the next poll.
    fn wait(&mut self, duration: Duration);
}

/// Binds the key of the token of `transport` to an account (ADR-030, decision 16): sends `start`,
/// shows the answer through `flow`, and polls until the hub answers `bound`. Returns the account
/// that the key is bound to.
///
/// The transport must be signed in with the key to bind ([`sign_in`](super::sign_in)): the hub
/// binds the key of the token. The client never sees a token of the identity provider.
///
/// # Errors
///
/// As [`remove_key`], with [`AccountError::RemovedInstead`] in place of
/// [`AccountError::BoundInstead`].
pub fn bind_key(
    transport: &mut dyn HubTransport,
    start: &BindStart,
    flow: &mut dyn DeviceFlow,
) -> Result<Name, AccountError> {
    let answer = transport
        .bind_account(&mut &start.encode()[..])
        .map_err(AccountError::Transport)?;
    let started = read_started(answer)?;
    match follow(transport, &started, flow)? {
        Done::Bound(name) => Ok(name),
        Done::Removed(name) => Err(AccountError::RemovedInstead(name)),
    }
}

/// Removes a key from its account (ADR-030, decision 16): sends `start`, which names the key,
/// shows the answer through `flow`, and polls until the hub answers `removed`. Returns the account
/// that the key was removed from.
///
/// No sign-in is needed, so that a lost key can be removed: the identity provider proves the
/// human, and the hub removes the key from the account of that human.
///
/// # Errors
///
/// [`AccountError::Transport`] if a request gets no answer, [`AccountError::Refused`] if the hub
/// answers the start or a poll with an error (a refusal of the account, among them `expired`
/// and `denied`, a blocked key, or a message that it cannot read), [`AccountError::Body`] and
/// [`AccountError::TooLarge`] if an answer cannot be read to its end or is longer than
/// [`MAX_ACCOUNT_MESSAGE`], [`AccountError::ErrorBody`] and [`AccountError::ErrorTooLarge`] if
/// the body of an error cannot be read to its end or is longer than that,
/// [`AccountError::Answer`] and [`AccountError::Error`] if the reader of the answer or of the
/// error refuses it, [`AccountError::Show`] if the answer to the start cannot be shown,
/// [`AccountError::BoundInstead`] if a poll is answered with `bound`, and
/// [`AccountError::Overdue`] if the hub still answers `pending` after the code expired.
pub fn remove_key(
    transport: &mut dyn HubTransport,
    start: &RemovalStart,
    flow: &mut dyn DeviceFlow,
) -> Result<Name, AccountError> {
    let answer = transport
        .remove_key(&mut &start.encode()[..])
        .map_err(AccountError::Transport)?;
    let started = read_started(answer)?;
    match follow(transport, &started, flow)? {
        Done::Removed(name) => Ok(name),
        Done::Bound(name) => Err(AccountError::BoundInstead(name)),
    }
}

/// How the hub ended a binding or a removal: the answers to a poll other than `pending`.
enum Done {
    Bound(Name),
    Removed(Name),
}

/// The answer to a start, or the error in its place.
fn read_started(answer: Answer<'_>) -> Result<Started, AccountError> {
    match answer {
        Answer::Message(body) => Started::parse(&read(body)?).map_err(AccountError::Answer),
        Answer::Error(body) => Err(refused(body)),
    }
}

/// Shows the answer to a start and polls until the hub answers anything but `pending`. The first
/// poll waits the interval of the start, and every later one the seconds of the `pending` before
/// it, but no wait reaches past the expiry that the hub named in its answer to the start, so a
/// wait that it names in a `pending` cannot hold the client longer than the code counts; the
/// expiry itself is the hub's and is not bounded here. The waits are counted: a hub that still answers `pending` once they reach
/// the expiry is overdue, since it answers `expired` then.
fn follow(
    transport: &mut dyn HubTransport,
    started: &Started,
    flow: &mut dyn DeviceFlow,
) -> Result<Done, AccountError> {
    flow.show(started).map_err(AccountError::Show)?;
    let expires = Duration::from_secs(started.expires().get());
    let poll = Poll::new(started.handle().clone()).encode();
    let mut wait = Duration::from_secs(started.interval().get());
    let mut waited = Duration::ZERO;
    loop {
        // `waited` is below `expires` here: the loop ends at a `pending` once it is not.
        wait = wait.min(expires.saturating_sub(waited));
        flow.wait(wait);
        waited = waited.saturating_add(wait);
        let answer = match transport
            .poll_account(&mut &poll[..])
            .map_err(AccountError::Transport)?
        {
            Answer::Message(body) => {
                PollAnswer::parse(&read(body)?).map_err(AccountError::Answer)?
            }
            Answer::Error(body) => return Err(refused(body)),
        };
        match answer {
            PollAnswer::Pending(_) if waited >= expires => return Err(AccountError::Overdue),
            PollAnswer::Pending(seconds) => wait = Duration::from_secs(seconds.get()),
            PollAnswer::Bound(name) => return Ok(Done::Bound(name)),
            PollAnswer::Removed(name) => return Ok(Done::Removed(name)),
        }
    }
}

/// Reads a small answer to its end, up to the bound of this side.
fn read(body: Body<'_>) -> Result<Vec<u8>, AccountError> {
    let mut bytes = Vec::new();
    body.take(MAX_ACCOUNT_MESSAGE + 1)
        .read_to_end(&mut bytes)
        .map_err(AccountError::Body)?;
    if bytes.len() as u64 > MAX_ACCOUNT_MESSAGE {
        return Err(AccountError::TooLarge);
    }
    Ok(bytes)
}

/// The error that the hub answered, or why it cannot be read. A body that cannot be read to its
/// end, or that is too long, is said to be the body of an error, so that the caller still learns
/// that the hub refused.
fn refused(body: Body<'_>) -> AccountError {
    match read(body) {
        Ok(bytes) => match ErrorMessage::parse(&bytes) {
            Ok(message) => AccountError::Refused(message),
            Err(error) => AccountError::Error(error),
        },
        Err(AccountError::Body(error)) => AccountError::ErrorBody(error),
        Err(_) => AccountError::ErrorTooLarge,
    }
}

/// Why a binding or a removal did not end with `bound` or `removed`. No variant holds the handle.
#[derive(Debug)]
#[non_exhaustive]
pub enum AccountError {
    /// A request got no answer.
    Transport(TransportError),
    /// The body of an answer could not be read to its end.
    Body(io::Error),
    /// An answer is longer than [`MAX_ACCOUNT_MESSAGE`].
    TooLarge,
    /// The reader of the answer to the start or to a poll refused it.
    Answer(ParseError),
    /// The hub answered the start or a poll with an error: [`ErrorMessage::AccountRefused`] for a
    /// refusal of the account, [`ErrorMessage::KeyBlocked`] for a blocked key, or another error.
    Refused(ErrorMessage),
    /// The hub answered with an error, and the reader of the error refused it.
    Error(ParseError),
    /// The hub answered with an error whose body could not be read to its end.
    ErrorBody(io::Error),
    /// The hub answered with an error longer than [`MAX_ACCOUNT_MESSAGE`], such as the page of a
    /// proxy.
    ErrorTooLarge,
    /// The answer to the start could not be shown to the human ([`DeviceFlow::show`]); no poll
    /// was sent.
    Show(io::Error),
    /// A poll of a binding was answered with `removed`: the key was removed from this account.
    RemovedInstead(Name),
    /// A poll of a removal was answered with `bound`: the key is bound to this account.
    BoundInstead(Name),
    /// The hub still answered `pending` after the code expired, where it answers `expired`.
    Overdue,
}

impl AccountError {
    /// The error of the carrier or of the body of an answer, if that is what failed.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Transport(error) => error.io_error(),
            Self::Body(error) | Self::ErrorBody(error) | Self::Show(error) => Some(error),
            Self::ErrorTooLarge
            | Self::TooLarge
            | Self::Answer(_)
            | Self::Refused(_)
            | Self::Error(_)
            | Self::RemovedInstead(_)
            | Self::BoundInstead(_)
            | Self::Overdue => None,
        }
    }
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(f, "a request of the account got no answer: {error}"),
            Self::Body(error) => write!(f, "cannot read an answer of the hub: {error}"),
            Self::TooLarge => write!(
                f,
                "an answer of the hub is longer than {MAX_ACCOUNT_MESSAGE} bytes"
            ),
            Self::Answer(error) => write!(f, "cannot read the answer of the hub: {error}"),
            Self::Refused(message) => write!(f, "the hub refused: {message}"),
            Self::Error(error) => write!(f, "cannot read the error of the hub: {error}"),
            Self::ErrorBody(error) => write!(
                f,
                "the hub answered with an error whose body cannot be read: {error}"
            ),
            Self::ErrorTooLarge => write!(
                f,
                "the hub answered with an error longer than {MAX_ACCOUNT_MESSAGE} bytes"
            ),
            Self::Show(error) => write!(
                f,
                "cannot show the address and the code of the identity provider: {error}"
            ),
            Self::BoundInstead(name) => write!(
                f,
                "the hub answered that the key is bound to the account {name}, where it was to \
                 be removed"
            ),
            Self::RemovedInstead(name) => write!(
                f,
                "the hub answered that the key is removed from the account {name}, where it was \
                 to be bound"
            ),
            Self::Overdue => f.write_str(
                "the hub still answers that the request is pending after its code expired",
            ),
        }
    }
}

impl Error for AccountError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            // Each message includes the message of its cause, so the source is the cause of the
            // cause (see the crate documentation).
            Self::Transport(error) => error.source(),
            Self::Body(error) | Self::ErrorBody(error) | Self::Show(error) => error.source(),
            Self::Answer(error) | Self::Error(error) => error.source(),
            Self::Refused(message) => message.source(),
            Self::TooLarge
            | Self::ErrorTooLarge
            | Self::RemovedInstead(_)
            | Self::BoundInstead(_)
            | Self::Overdue => None,
        }
    }
}

#[cfg(test)]
mod tests;
