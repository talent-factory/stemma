//! `account bind` and `account remove-key`: bind a key to an account of a hub, and remove one
//! from it, through the device flow of the identity provider of the hub (ADR-024, ADR-030,
//! STEMMA-341).
//!
//! Each operation wires the HTTP client of `stemma-remote` to the procedure of the core
//! (`transport::bind_key`, `transport::remove_key`): it sends the start, hands the address and
//! the code that the human confirms at the identity provider to the [`DeviceFlow`] of the caller,
//! which also waits at the interval of the hub, and answers with the account. It needs no
//! repository, takes no actor, and writes nothing: no configuration, no file, and no entry of a
//! log.
//!
//! Exit codes (chapter 12): 1 for a refusal of the hub, among them an expired code and a denied
//! request, for a hub that gives no answer of the protocol, and for a key that cannot be read; 6
//! for a hub that could not reach its identity provider (502), that is busy (503), or that limits
//! the requests (429), and for a token that the hub refused: a later call can succeed.

use std::path::{Path, PathBuf};

use stemma_core::failure::FailureKind;
use stemma_core::protocol::account::{BindStart, Refused, RemovalStart};
use stemma_core::protocol::namespace::Name;
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::ErrorMessage;
use stemma_core::remote::CaFile;
use stemma_core::signature::{PublicKey, SshKeygen};
use stemma_core::transport::{bind_key, remove_key, sign_in, AccountError, SignInError};
use stemma_remote::{HttpTransport, Status, Timeouts};

pub use stemma_core::transport::DeviceFlow;

use crate::json::{quote, JSON_SCHEMA};
use crate::network::{read_public_key, NetworkError};
use crate::Error;

/// The hub of an account operation.
#[derive(Debug, Clone)]
pub struct Hub {
    /// The address of the hub, as the remotes on it begin.
    pub hub: HubAddress,
    /// A file of PEM certificates whose roots replace the compiled-in roots for the hub.
    pub ca_file: Option<CaFile>,
}

/// The arguments of `account bind`.
#[derive(Debug, Clone)]
pub struct BindRequest {
    /// The hub.
    pub hub: Hub,
    /// The key file of the key to bind, which signs in with `ssh-keygen -Y sign`.
    pub key: PathBuf,
    /// The name of the account; required for the first key of a human.
    pub name: Option<Name>,
}

/// The arguments of `account remove-key`.
#[derive(Debug, Clone)]
pub struct RemoveKeyRequest {
    /// The hub.
    pub hub: Hub,
    /// The public key to remove: a file that holds it, or the key itself as an OpenSSH line.
    pub key: String,
}

/// What a binding or a removal did.
#[derive(Debug, Clone)]
pub struct AccountResult {
    /// The address of the hub.
    pub hub: HubAddress,
    /// `bound` or `removed`.
    pub state: &'static str,
    /// The key.
    pub key: PublicKey,
    /// The account that the key was bound to or removed from.
    pub account: Name,
}

impl AccountResult {
    /// One JSON object and a newline (ADR-018): `hub`, `state` (`bound` or `removed`),
    /// `account`, `key` (in its OpenSSH form), and `fingerprint`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"state\":{},\"account\":{},\"key\":{},\
             \"fingerprint\":{}}}\n",
            quote(self.hub.as_str()),
            quote(self.state),
            quote(self.account.as_str()),
            quote(&self.key.to_openssh()),
            quote(&self.key.fingerprint().to_string())
        )
    }
}

fn open(hub: &Hub) -> Result<HttpTransport, NetworkError> {
    HttpTransport::hub(&hub.hub, hub.ca_file.as_ref(), Timeouts::DEFAULT)
        .map_err(|error| NetworkError::refused(format!("{error}; nothing was sent")))
}

/// `account bind`: signs in with the key, starts the binding, and waits for it through `flow`,
/// which shows the code to the human.
///
/// # Errors
///
/// [`Error::Network`] for a key that cannot be read, a failed sign-in, and a refused or failed
/// binding.
pub fn bind(request: &BindRequest, flow: &mut dyn DeviceFlow) -> Result<AccountResult, Error> {
    let key = read_public_key(&request.key)?;
    let mut transport = open(&request.hub)?;
    sign_in(
        &mut transport,
        &request.hub.hub,
        &key,
        &SshKeygen::new(&request.key),
    )
    .map_err(|error| sign_in_failure(&error, &transport))?;
    let start = BindStart::new(request.name.clone());
    let account =
        bind_key(&mut transport, &start, flow).map_err(|error| failure(&error, &transport))?;
    Ok(AccountResult {
        hub: request.hub.hub.clone(),
        state: "bound",
        key,
        account,
    })
}

/// `account remove-key`: starts the removal of the key without a sign-in, and waits for it
/// through `flow`, which shows the code to the human.
///
/// # Errors
///
/// [`Error::Network`] for a key that cannot be read and a refused or failed removal.
pub fn remove(
    request: &RemoveKeyRequest,
    flow: &mut dyn DeviceFlow,
) -> Result<AccountResult, Error> {
    let key = read_key(&request.key)?;
    let mut transport = open(&request.hub)?;
    let start = RemovalStart::new(key.clone());
    let account =
        remove_key(&mut transport, &start, flow).map_err(|error| failure(&error, &transport))?;
    Ok(AccountResult {
        hub: request.hub.hub.clone(),
        state: "removed",
        key,
        account,
    })
}

/// The key of `remove-key`: a file that exists is read as a key file, whatever its name. Every
/// other text that holds a space is read as an OpenSSH line, `<type> <base64>`, so that a key of
/// another type or a damaged line is reported as such and not as a file that is missing; a text
/// without a space names a file.
fn read_key(text: &str) -> Result<PublicKey, NetworkError> {
    let path = Path::new(text);
    let line = text.trim();
    if path.exists() || !line.contains(char::is_whitespace) {
        return read_public_key(path);
    }
    PublicKey::from_openssh(line).map_err(|error| {
        NetworkError::refused(format!(
            "the key `{}` is no file and cannot be read as a key line: {error}; nothing was sent",
            line.escape_debug()
        ))
    })
}

/// A failure that a later call can mend: code 6.
fn later(message: String) -> NetworkError {
    NetworkError::of_kind(
        format!("{message}; a later call can succeed"),
        FailureKind::Locked,
    )
}

/// The failure of the sign-in that a binding begins with.
fn sign_in_failure(error: &SignInError, transport: &HttpTransport) -> NetworkError {
    let message = format!("the sign-in failed: {error}; nothing was bound");
    match (error, transport.last_status()) {
        // A 401 to the signed challenge is a refused sign-in (ADR-024), and a new one can succeed.
        (SignInError::Token(_), Some(Status::SignInNeeded)) => later(message),
        _ => by_status(message, transport),
    }
}

/// The failure of a binding or a removal. A refusal for a provider that the hub could not reach
/// is code 6, as its status 502 is; every other refusal of an account is code 1.
///
/// A refusal of the hub and a code that could not be shown leave nothing changed. Every other
/// failure may come after the human confirmed, when the hub may have finished at a poll whose
/// answer was lost; the message says so.
fn failure(error: &AccountError, transport: &HttpTransport) -> NetworkError {
    let note = match error {
        AccountError::Refused(_) | AccountError::Show(_) => "nothing was changed",
        _ => {
            "if the code was confirmed, the hub may have finished the request; a new call says \
             the state"
        }
    };
    let message = format!("{error}; {note}");
    match error {
        AccountError::Refused(ErrorMessage::AccountRefused(Refused::Provider)) => later(message),
        _ => by_status(message, transport),
    }
}

/// The failure with what the status of the last answer adds (ADR-023): a hub that is busy,
/// limits the requests, could not reach its provider, or no longer accepts the token is code 6,
/// a redirect and a hub that serves no accounts are said as such, and everything else is code 1.
fn by_status(message: String, transport: &HttpTransport) -> NetworkError {
    match transport.last_status() {
        Some(Status::Busy(_) | Status::RateLimited(_) | Status::BadGateway) => later(message),
        Some(Status::SignInNeeded) if transport.holds_token() => later(format!(
            "{message}; the hub no longer accepts the token of the sign-in"
        )),
        Some(Status::Redirect(..)) => {
            NetworkError::refused(format!("{message}; check the address of the hub"))
        }
        Some(Status::NotFound) => NetworkError::refused(format!(
            "{message}; the hub serves no accounts at this address"
        )),
        _ => NetworkError::refused(message),
    }
}
