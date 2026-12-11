//! `account bind` and `account remove-key`: bind a key to an account of a hub, and remove one
//! from it, through the device flow of the identity provider of the hub (ADR-024, ADR-030,
//! STEMMA-341).
//!
//! Each command wires the HTTP client of `stemma-remote` to the procedure of the core
//! (`transport::bind_key`, `transport::remove_key`): it sends the start, prints the address and
//! the code that the human confirms at the identity provider on standard error, polls at the
//! interval of the hub, and prints the account on standard output. It needs no repository, takes
//! no actor, and writes nothing: no configuration, no file, and no entry of a log. An interrupt
//! (Ctrl-C) ends it with 130; before the human confirms it has no effect, and the open request on
//! the hub expires. After the confirmation the hub may finish at the next poll, and a new call says
//! the state.
//!
//! Exit codes (chapter 12): 0 for a key that is bound or removed; 1 for a refusal of the hub,
//! among them an expired code and a denied request, for a hub that gives no answer of the
//! protocol, and for a key that cannot be read; 6 for a hub that could not reach its identity
//! provider (502), that is busy (503), or that limits the requests (429), and for a token that
//! the hub refused: a later call can succeed.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};

use stemma_core::failure::FailureKind;
use stemma_core::protocol::account::{BindStart, Refused, RemovalStart, Started};
use stemma_core::protocol::namespace::Name;
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::ErrorMessage;
use stemma_core::remote::CaFile;
use stemma_core::signature::{PublicKey, SshKeygen};
use stemma_core::transport::{
    bind_key, remove_key, sign_in, AccountError, DeviceFlow, SignInError,
};
use stemma_remote::{HttpTransport, Status, Timeouts};

use super::network::{parse_ca_file, read_public_key, NetworkError};
use super::statements::write_out;
use super::CliError;
use crate::op_log::{quote, JSON_SCHEMA};

#[derive(Debug, Subcommand)]
pub(super) enum AccountCommand {
    /// Bind a key to an account of a hub: sign in with the key, confirm at the identity provider
    /// of the hub with the code shown, and wait until the hub has bound it
    Bind(BindArgs),
    /// Remove a key from its account on a hub, also a lost one: confirm at the identity provider
    /// of the hub with the code shown, and wait until the hub has removed it
    RemoveKey(RemoveKeyArgs),
}

/// What both commands take besides the key.
#[derive(Debug, Args)]
pub(super) struct HubArgs {
    /// The address of the hub, as the remotes on it begin (`https://hub.example`)
    #[arg(value_name = "HUB", value_parser = parse_hub)]
    hub: HubAddress,

    /// A file of PEM certificates whose roots replace the compiled-in roots for the hub; an
    /// absolute path
    #[arg(long, value_name = "FILE", value_parser = parse_ca_file)]
    ca_file: Option<CaFile>,

    /// Print the result as one JSON object (ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct BindArgs {
    #[command(flatten)]
    hub: HubArgs,

    /// The key file of the key to bind, for the sign-in with `ssh-keygen -Y sign`: the private
    /// key, whose public key is KEY_FILE.pub, or the public key if `ssh-agent` holds the private
    /// one
    #[arg(long, value_name = "KEY_FILE")]
    key: PathBuf,

    /// The name of the account; required for the first key of a human, and the name of their
    /// account if given later
    #[arg(long, value_name = "NAME", value_parser = parse_name)]
    name: Option<Name>,
}

#[derive(Debug, Args)]
pub(super) struct RemoveKeyArgs {
    #[command(flatten)]
    hub: HubArgs,

    /// The public key to remove: a file that holds it (or the private key beside KEY.pub), or
    /// the key itself as `ssh-ed25519 <base64>` or `sk-ssh-ed25519@openssh.com <base64>`;
    /// nothing is signed with it
    #[arg(value_name = "KEY")]
    key: String,
}

fn parse_hub(text: &str) -> Result<HubAddress, String> {
    HubAddress::try_new(text).map_err(|error| error.to_string())
}

fn parse_name(text: &str) -> Result<Name, String> {
    Name::try_new(text).map_err(|error| error.to_string())
}

/// Runs a command of an account.
pub(super) fn account(command: AccountCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        AccountCommand::Bind(args) => bind(args, out),
        AccountCommand::RemoveKey(args) => remove(args, out),
    }
}

/// The device flow of a command: the address and the code go to standard error, and the wait is
/// a sleep.
struct Terminal {
    /// What the human confirms: `bind` or `remove`.
    action: &'static str,
}

impl DeviceFlow for Terminal {
    fn show(&mut self, started: &Started) -> io::Result<()> {
        // The URI and the code are visible ASCII by their types, so they need no masking. A
        // standard error that cannot be written ends the command: nobody could confirm the code.
        writeln!(
            io::stderr(),
            "To {} the key, open {} and enter the code {} (valid for {} s).\n\
             Waiting for the confirmation; Ctrl-C before it ends the command without effect.",
            self.action,
            started.uri(),
            started.code(),
            started.expires()
        )
    }

    fn wait(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

fn open(hub: &HubArgs) -> Result<HttpTransport, NetworkError> {
    HttpTransport::hub(&hub.hub, hub.ca_file.as_ref(), Timeouts::DEFAULT)
        .map_err(|error| NetworkError::refused(format!("{error}; nothing was sent")))
}

/// `account bind`: signs in with the key, starts the binding, and waits for it.
fn bind(args: BindArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let key = read_public_key(&args.key)?;
    let mut transport = open(&args.hub)?;
    sign_in(
        &mut transport,
        &args.hub.hub,
        &key,
        &SshKeygen::new(&args.key),
    )
    .map_err(|error| sign_in_failure(&error, &transport))?;
    let start = BindStart::new(args.name);
    let mut flow = Terminal { action: "bind" };
    let account =
        bind_key(&mut transport, &start, &mut flow).map_err(|error| failure(&error, &transport))?;
    let text = result(&args.hub, "bound", &key, &account);
    write_out(out, &text)
}

/// `account remove-key`: starts the removal of the key without a sign-in, and waits for it.
fn remove(args: RemoveKeyArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let key = read_key(&args.key)?;
    let mut transport = open(&args.hub)?;
    let start = RemovalStart::new(key.clone());
    let mut flow = Terminal { action: "remove" };
    let account = remove_key(&mut transport, &start, &mut flow)
        .map_err(|error| failure(&error, &transport))?;
    let text = result(&args.hub, "removed", &key, &account);
    write_out(out, &text)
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

/// The result, as people read it or as one JSON object.
fn result(hub: &HubArgs, state: &str, key: &PublicKey, account: &Name) -> String {
    let fingerprint = key.fingerprint().to_string();
    if hub.json {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"state\":{},\"account\":{},\"key\":{},\
             \"fingerprint\":{}}}\n",
            quote(hub.hub.as_str()),
            quote(state),
            quote(account.as_str()),
            quote(&key.to_openssh()),
            quote(&fingerprint)
        )
    } else if state == "bound" {
        format!(
            "Bound the key {fingerprint} to the account {account} on {}\n",
            hub.hub
        )
    } else {
        format!(
            "Removed the key {fingerprint} from the account {account} on {}\n",
            hub.hub
        )
    }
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
