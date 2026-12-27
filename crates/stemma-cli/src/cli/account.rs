//! `account bind` and `account remove-key`: bind a key to an account of a hub, and remove one
//! from it, through the device flow of the identity provider of the hub (ADR-024, ADR-030,
//! STEMMA-341).
//!
//! The operations are [`api::account::bind`] and [`api::account::remove`], which wire the HTTP
//! client of `stemma-remote` to the procedure of the core. This module prints the address and the
//! code that the human confirms at the identity provider on standard error, waits at the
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
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand};

use stemma_api as api;
use stemma_core::protocol::account::Started;
use stemma_core::protocol::namespace::Name;
use stemma_core::protocol::record::HubAddress;
use stemma_core::remote::CaFile;
use stemma_core::transport::DeviceFlow;

use super::network::parse_ca_file;
use super::statements::write_out;
use super::CliError;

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

impl HubArgs {
    /// The hub of the request.
    fn hub(&self) -> api::account::Hub {
        api::account::Hub {
            hub: self.hub.clone(),
            ca_file: self.ca_file.clone(),
        }
    }
}

/// `account bind`: the operation is [`api::account::bind`].
fn bind(args: BindArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let mut flow = Terminal { action: "bind" };
    let bound = api::account::bind(
        &api::account::BindRequest {
            hub: args.hub.hub(),
            key: args.key,
            name: args.name,
        },
        &mut flow,
    )?;
    write_out(out, &result(&args.hub, &bound))
}

/// `account remove-key`: the operation is [`api::account::remove`].
fn remove(args: RemoveKeyArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let mut flow = Terminal { action: "remove" };
    let removed = api::account::remove(
        &api::account::RemoveKeyRequest {
            hub: args.hub.hub(),
            key: args.key,
        },
        &mut flow,
    )?;
    write_out(out, &result(&args.hub, &removed))
}

/// The result, as people read it or as one JSON object.
fn result(hub: &HubArgs, done: &api::account::AccountResult) -> String {
    if hub.json {
        return done.json();
    }
    let fingerprint = done.key.fingerprint();
    let account = &done.account;
    if done.state == "bound" {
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
