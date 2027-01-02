//! The commands of the network: `remote`, `clone`, and `fetch` (ADR-022, ADR-023, ADR-026,
//! STEMMA-305).
//!
//! The operations, their JSON, and their exit codes are in the layer (`stemma_api::network`),
//! which wires the HTTP client of `stemma-remote` to the core; this module reads the arguments
//! and prints the result for a person or as JSON (ADR-018).
//!
//! Exit codes follow the rest of the program (chapter 12, ADR-023): 1 for a refusal of the hub or
//! of the core and for a hub that gives no answer of the protocol with another status, 3 if an
//! entry is written or a clone is made and the rest could not finish, 5 for damage, and 6 for a
//! lock that is held and for a hub that is busy (503), limits the requests (429), or fails as a
//! gateway (502): a later call can succeed. A key of the hub that changed, a redirect, and a
//! repository that the hub does not serve are reported as such.
//!
//! Which local branch follows which remote reference (ADR-008): `clone` makes the branch `main`
//! at `remotes/<remote>/heads/main` and checks it out, if the hub has `main`. `fetch` moves no
//! local branch; `merge` or `rebase` with the remote reference brings a branch along.

use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};

use stemma_api as api;
use stemma_api::list::{bound, Keep};
pub(super) use stemma_api::network::{count, hub_of, moved_refs, NetworkError};
use stemma_api::progress::{Progress, Silent};
use stemma_core::oplog::Entry;
use stemma_core::refs::RefKind;
use stemma_core::remote::{CaFile, RemoteAddress, RemoteName, RemoteRef};
use stemma_core::repository::{Fetched, RemoteSetup};
use stemma_core::signature::KeyFingerprint;

use super::{actor, short_id, CliError, ACTOR_ENV};

/// The name of the remote that `clone` and `fetch` take when none is given.
const ORIGIN: &str = "origin";

// The arguments.

/// The directory of the repository and the actor.
#[derive(Debug, Args)]
pub(super) struct Common {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    pub(super) repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR (`remote list` ignores it)
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    pub(super) actor: Option<OsString>,
}

/// The key of a sign-in.
#[derive(Debug, Args)]
pub(super) struct SignInKey {
    /// The key file of the actor for the sign-in of a remote that asks for one, for `ssh-keygen
    /// -Y sign`: the private key, whose public key is KEY_FILE.pub, or the public key if
    /// `ssh-agent` holds the private one
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,
}

/// What the first contact with a hub takes besides the address (ADR-026, ADR-028).
#[derive(Debug, Args)]
pub(super) struct FirstContact {
    /// The fingerprint that the key of the hub must have, as `ssh-keygen -l` shows it
    /// (`SHA256:...`), from a second channel; without it the first contact is taken on trust and
    /// the fingerprint is shown
    #[arg(long, value_name = "FINGERPRINT", value_parser = parse_fingerprint)]
    expect_key: Option<KeyFingerprint>,

    /// A file of PEM certificates whose roots replace the compiled-in roots for this remote; an
    /// absolute path
    #[arg(long, value_name = "FILE", value_parser = parse_ca_file)]
    ca_file: Option<CaFile>,

    /// The hub asks for a sign-in: every command signs in with --key first
    #[arg(long)]
    sign_in: bool,
}

impl FirstContact {
    fn setup(&self, address: RemoteAddress) -> RemoteSetup {
        let mut setup = RemoteSetup::new(address);
        setup.ca_file = self.ca_file.clone();
        setup.sign_in = self.sign_in;
        setup.expected = self.expect_key;
        setup
    }
}

#[derive(Debug, Subcommand)]
pub(super) enum RemoteCommand {
    /// Add a remote: read the list of references of the hub, pin the key of the hub, and write
    /// the configuration; moves no remote reference
    Add(RemoteAddArgs),
    /// List the remotes with their addresses and the fingerprints of their pinned keys
    List(RemoteListArgs),
    /// Remove a remote: its configuration and its remote references
    Remove(RemoteRemoveArgs),
    /// Pin a new key of the hub of a remote, after comparing its fingerprint on a second channel
    Pin(RemotePinArgs),
    // The full check of the record (STEMMA-313).
    /// Check the record of ref updates of the hub: its chains, the signatures of the hub, and
    /// every receipt of this log
    Verify(super::anchors::RemoteVerifyArgs),
    // The visibility of a repository (STEMMA-364).
    /// Make the repository of a remote public or private on its hub, as a human owner by the
    /// register at the tip of `main`
    Visibility(super::visibility::RemoteVisibilityArgs),
}

#[derive(Debug, Args)]
pub(super) struct RemoteAddArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    contact: FirstContact,

    #[command(flatten)]
    key: SignInKey,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote, one component by the rules of a branch name
    #[arg(value_name = "NAME", value_parser = parse_remote_name)]
    name: RemoteName,

    /// The address of the repository on the hub: `https://<hub>/<namespace>/<repository>`
    #[arg(value_name = "ADDRESS", value_parser = parse_address)]
    address: RemoteAddress,
}

#[derive(Debug, Args)]
pub(super) struct RemoteListArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The number of remotes to list, the first ones by name; without it, every remote is listed
    #[arg(short = 'n', long, value_name = "N")]
    limit: Option<NonZeroUsize>,

    /// Write one JSON object per remote (ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct RemoteRemoveArgs {
    #[command(flatten)]
    common: Common,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "NAME", value_parser = parse_remote_name)]
    name: RemoteName,
}

#[derive(Debug, Args)]
pub(super) struct RemotePinArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    key: SignInKey,

    /// The fingerprint of the new key of the hub, from a second channel (`SHA256:...`)
    #[arg(long, value_name = "FINGERPRINT", value_parser = parse_fingerprint)]
    expect_key: KeyFingerprint,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "NAME", value_parser = parse_remote_name)]
    name: RemoteName,
}

#[derive(Debug, Args)]
pub(super) struct CloneArgs {
    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    #[command(flatten)]
    contact: FirstContact,

    #[command(flatten)]
    key: SignInKey,

    /// The name of the remote in the new repository
    #[arg(long, value_name = "NAME", default_value = ORIGIN, value_parser = parse_remote_name)]
    remote: RemoteName,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The address of the repository on the hub: `https://<hub>/<namespace>/<repository>`
    #[arg(value_name = "ADDRESS", value_parser = parse_address)]
    address: RemoteAddress,

    /// The directory of the new repository; by default the last component of the address, in
    /// the current directory
    #[arg(value_name = "DIRECTORY")]
    directory: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct FetchArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    key: SignInKey,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "REMOTE", default_value = ORIGIN, value_parser = parse_remote_name)]
    remote: RemoteName,
}

pub(super) fn parse_remote_name(text: &str) -> Result<RemoteName, String> {
    RemoteName::try_new(text).map_err(|error| error.to_string())
}

fn parse_fingerprint(text: &str) -> Result<KeyFingerprint, String> {
    text.parse().map_err(|_| {
        "expected `SHA256:` and the Base64 text of the digest, as `ssh-keygen -l` shows it"
            .to_owned()
    })
}

pub(super) fn parse_ca_file(text: &str) -> Result<CaFile, String> {
    CaFile::try_new(text).map_err(|error| error.to_string())
}

/// An address of a repository on a hub: a valid address of a remote with the hub and at least
/// two components after it, the namespace and the repository (ADR-027).
fn parse_address(text: &str) -> Result<RemoteAddress, String> {
    let address = RemoteAddress::try_new(text).map_err(|error| error.to_string())?;
    // A namespace or repository `.` or `..` names no repository, and the default directory of a
    // clone would be the current one or its parent.
    let dots = text
        .rsplit('/')
        .take(2)
        .any(|part| matches!(part, "." | ".."));
    if hub_of(&address).is_none() || dots {
        return Err(format!(
            "the address `{}` names no namespace and repository: expected \
             `https://<hub>/<namespace>/<repository>`",
            text.escape_debug()
        ));
    }
    Ok(address)
}

/// Writes the result of a command. A closed pipe is no failure, also after an entry: `op log`
/// names the entry of every one of these commands.
pub(super) fn write_out(
    out: &mut dyn Write,
    text: &str,
    made: Option<u64>,
) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(match made {
            Some(entry) => NetworkError::incomplete(format!(
                "entry {entry} is written, but the result could not be written: {error}"
            )),
            None => NetworkError::refused(format!("cannot write the result: {error}")),
        }
        .into()),
        Ok(()) => Ok(()),
    }
}

/// Writes the result of a command and then reports `late`, the failure of a step after the
/// result existed, with its code (ADR-034, decision 2): a script reads the result before it sees
/// the error. A result that could not be written is named after `late`.
fn write_then_late(
    out: &mut dyn Write,
    text: &str,
    made: Option<u64>,
    late: Option<NetworkError>,
) -> Result<(), CliError> {
    let written = write_out(out, text, made);
    match (late, written) {
        (None, written) => written,
        (Some(late), Ok(())) => Err(late.into()),
        (Some(late), Err(error)) => Err(late
            .reworded(|message| format!("{message}; and {error}"))
            .into()),
    }
}

// `remote`.

pub(super) fn remote(command: RemoteCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        RemoteCommand::Add(args) => remote_add(args, out),
        RemoteCommand::List(args) => remote_list(args, out),
        RemoteCommand::Remove(args) => remote_remove(args, out),
        RemoteCommand::Pin(args) => remote_pin(args, out),
        RemoteCommand::Verify(args) => super::anchors::remote_verify(args, out),
        RemoteCommand::Visibility(args) => super::visibility::remote_visibility(args, out),
    }
}

// `fetch`.

fn fetched_text(remote: &RemoteName, fetched: &Fetched) -> String {
    let moved = moved_refs(fetched);
    // A closing on the hub moves no reference, and its statement is new all the same.
    let (statements, merges) = (fetched.statements.len(), fetched.merges.len());
    if moved.is_empty() && statements == 0 && merges == 0 && fetched.purges.is_empty() {
        return format!("Nothing new from `{remote}`.\n");
    }
    let mut text = format!(
        "Fetched from `{remote}`: {}, {} received.\n",
        count(moved.len(), "remote reference"),
        count(fetched.received.commits as usize, "commit")
    );
    for (name, old, new) in moved {
        let side = |value: Option<RemoteRef>| value.map(|value| short_id(value.commit));
        let line = match (side(old), side(new)) {
            (None, Some(new)) => format!("  {name}  new at {new}\n"),
            (Some(old), None) => format!("  {name}  deleted (was {old})\n"),
            (Some(old), Some(new)) if old == new => format!("  {name}  {new}, new record entry\n"),
            (Some(old), Some(new)) => format!("  {name}  {old} -> {new}\n"),
            (None, None) => continue,
        };
        text.push_str(&line);
    }
    if statements > 0 || merges > 0 {
        text.push_str(&format!(
            "  {} and {} of pull requests\n",
            count(statements, "statement"),
            count(merges, "merge")
        ));
    }
    // A purge of `main` on the hub (STEMMA-386): the clone keeps the removed commits until it
    // purges itself.
    for purge in &fetched.purges {
        text.push_str(&format!(
            "  `main` was purged on `{remote}` by {}: {} -> {}\n    reason: {}\n",
            purge.owner,
            short_id(purge.old),
            short_id(purge.new),
            purge.reason.escape_debug()
        ));
    }
    if !fetched.purges.is_empty() {
        text.push_str(
            "  This clone still holds the removed commits until it is purged as well; statements \
             about\n  them no longer count, and merge, rebase, pr merge and push refuse to bring \
             them along.\n",
        );
    }
    text
}

// `clone`.

/// `remote add`: the operation is [`api::network::remote_add`].
fn remote_add(args: RemoteAddArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let added = api::network::remote_add(&api::network::RemoteAddRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        setup: args.contact.setup(args.address),
        key: args.key.key,
        name: args.name,
    })?;
    let text = if args.json {
        added.json()
    } else {
        format!(
            "Added the remote `{}` at {}.\n{}",
            added.name,
            added.added.config.address,
            fingerprint_text(&added.added.fingerprint, added.expected)
        )
    };
    write_out(out, &text, Some(added.added.entry.number()))
}

/// The line that names the pinned key: confirmed by the expected fingerprint, or to be compared.
fn fingerprint_text(fingerprint: &KeyFingerprint, expected: bool) -> String {
    if expected {
        format!("The key of the hub has the expected fingerprint {fingerprint} and is pinned.\n")
    } else {
        format!(
            "Pinned the key of the hub with the fingerprint {fingerprint}; compare it on a second \
             channel.\n"
        )
    }
}

/// Lists the remotes, sorted by name: the name, the address, and the fingerprint of the pinned
/// key (or `-`), and the CA file and the sign-in where they are set.
fn remote_list(args: RemoteListArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let remotes = bound(
        api::network::remote_list(&args.repository)?,
        args.limit,
        Keep::First,
    );
    for remote in remotes.items {
        let text = if args.json {
            remote.json()
        } else {
            let config = &remote.config;
            let fingerprint = remote.fingerprint().map(|key| key.to_string());
            let mut line = format!(
                "{} {} {}",
                remote.name,
                config.address,
                fingerprint.as_deref().unwrap_or("-")
            );
            if let Some(file) = &config.ca_file {
                line.push_str(&format!(" ca-file={file}"));
            }
            if config.sign_in {
                line.push_str(" sign-in");
            }
            line.push('\n');
            line
        };
        match out.write_all(text.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(error) => {
                return Err(NetworkError::refused(format!("cannot write the list: {error}")).into())
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// `remote remove`: the operation is [`api::network::remote_remove`].
fn remote_remove(args: RemoteRemoveArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let removed = api::network::remote_remove(&api::network::RemoteRemoveRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        name: args.name,
    })?;
    let text = if args.json {
        removed.json()
    } else {
        format!(
            "Removed the remote `{}` and its {}.\n",
            removed.name,
            count(removed.removed.refs.len(), "remote reference")
        )
    };
    write_out(out, &text, Some(removed.removed.entry.number()))
}

/// `remote pin`: the operation is [`api::network::remote_pin`].
fn remote_pin(args: RemotePinArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let pinned = api::network::remote_pin(&api::network::RemotePinRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        name: args.name,
        expect_key: args.expect_key,
        key: args.key.key,
    })?;
    let number = pinned.entry.as_ref().map(Entry::number);
    let text = if args.json {
        pinned.json()
    } else if pinned.entry.is_some() {
        format!(
            "Pinned the key {} for the hub of the remote `{}`.\n",
            pinned.fingerprint, pinned.name
        )
    } else {
        format!(
            "The key {} is pinned for the remote `{}` already.\n",
            pinned.fingerprint, pinned.name
        )
    };
    write_out(out, &text, number)
}

/// How often the meter redraws the bytes received.
const METER_EVERY: Duration = Duration::from_millis(100);

/// The progress of `clone` and `fetch` (STEMMA-502): a [`Meter`] on the standard error of a
/// terminal that redraws a line, else nothing, so that a script or an agent sees the output that
/// it saw before; see [`shows_meter`].
fn progress(json: bool) -> Box<dyn Progress> {
    let term = std::env::var_os("TERM");
    if shows_meter(
        json,
        cfg!(unix),
        io::stderr().is_terminal(),
        term.as_deref(),
    ) {
        Box::new(Meter::new(io::stderr(), METER_EVERY))
    } else {
        Box::new(Silent)
    }
}

/// Whether the meter is shown: without `--json`, on a terminal, on Unix, and not with the `TERM`
/// `dumb`. The meter redraws its line with an escape sequence, which a Windows console shows as
/// text unless it is told to process them, and which a dumb terminal such as the shell of Emacs
/// shows as text; as for `diff`, both get nothing for now.
fn shows_meter(json: bool, unix: bool, terminal: bool, term: Option<&OsStr>) -> bool {
    !json && unix && terminal && term != Some(OsStr::new("dumb"))
}

/// Shows what a fetch or a clone does for a person who waits: the address before anything is
/// sent, the bytes received in one line that is redrawn at most every `every`, their total, and
/// the checkout of a clone. A line that cannot be written is dropped: the result does not depend
/// on it.
struct Meter<W: Write> {
    out: W,
    every: Duration,
    drawn: Option<Instant>,
}

impl<W: Write> Meter<W> {
    fn new(out: W, every: Duration) -> Self {
        Self {
            out,
            every,
            drawn: None,
        }
    }
}

/// `bytes` in the unit that suits them: bytes below one kibibyte, else kibibytes or mebibytes
/// with one decimal.
fn size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    // The precision lost above 2^53 bytes does not show in one decimal.
    #[allow(clippy::cast_precision_loss)]
    let (value, unit) = match bytes {
        0..KIB => return format!("{bytes} B"),
        KIB..MIB => (bytes as f64 / KIB as f64, "KiB"),
        _ => (bytes as f64 / MIB as f64, "MiB"),
    };
    format!("{value:.1} {unit}")
}

impl<W: Write> Progress for Meter<W> {
    fn fetching(&mut self, address: &RemoteAddress) {
        let _ = writeln!(self.out, "Fetching from {address} ...");
    }

    fn receiving(&mut self, bytes: u64) {
        let now = Instant::now();
        if self
            .drawn
            .is_some_and(|drawn| now.duration_since(drawn) < self.every)
        {
            return;
        }
        self.drawn = Some(now);
        // `\r` and "erase to the end of the line" redraw the line in place.
        let _ = write!(self.out, "\r\x1b[KReceiving objects: {}", size(bytes));
        let _ = self.out.flush();
    }

    fn received(&mut self, bytes: u64, took: Duration, whole: bool) {
        let seconds = took.as_secs_f64();
        // The error of a stream that was not whole follows on its own line and says what
        // happened.
        let what = if whole { "Received" } else { "Stopped after" };
        let _ = writeln!(
            self.out,
            "\r\x1b[K{what} {} in {seconds:.1} s.",
            size(bytes)
        );
    }

    fn checking_out(&mut self, branch: &str) {
        let _ = writeln!(self.out, "Checking out `{branch}` ...");
    }
}

/// `fetch`: the operation is [`api::network::fetch`].
pub(super) fn fetch(args: FetchArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let request = api::network::FetchRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        remote: args.remote,
        key: args.key.key,
    };
    let fetched = api::network::fetch_reporting(&request, &mut *progress(args.json))?;
    let text = if args.json {
        fetched.json()
    } else {
        fetched_text(&fetched.remote, &fetched.fetched)
    };
    // A late failure is reported after the result, with its code (ADR-034, decision 2).
    let entry = fetched.fetched.entry.as_ref().map(Entry::number);
    write_then_late(out, &text, entry, fetched.late)
}

/// Whether the fetch of a clone brought the remote reference `main`, which a new clone has only
/// if the hub has `main`.
fn hub_has_main(fetched: &Fetched) -> bool {
    moved_refs(fetched).iter().any(|(name, _, new)| {
        new.is_some() && name.kind == RefKind::Branch && name.name.as_str() == "main"
    })
}

/// `clone`: the operation is [`api::network::clone`].
pub(super) fn clone(args: CloneArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let request = api::network::CloneRequest {
        actor: actor(args.actor)?,
        setup: args.contact.setup(args.address),
        key: args.key.key,
        remote: args.remote,
        directory: args.directory,
    };
    let cloned = api::network::clone_reporting(&request, &mut *progress(args.json))?;
    let text = if args.json {
        cloned.json()
    } else {
        let mut text = format!(
            "Cloned {} into `{}`: {}, {}.\n",
            cloned.address,
            cloned.directory.display(),
            count(moved_refs(&cloned.fetched).len(), "remote reference"),
            count(cloned.fetched.received.commits as usize, "commit")
        );
        if let Some(fingerprint) = &cloned.fingerprint {
            text.push_str(&fingerprint_text(fingerprint, cloned.expected));
        }
        match &cloned.main {
            Some(upstream) => {
                text.push_str(&format!("The branch `main` starts at `{upstream}`.\n"));
            }
            // The hub has `main`, and a step after the clone failed: its error names the way.
            None if hub_has_main(&cloned.fetched) => {}
            None => text.push_str("The hub has no `main`, so no local branch is made.\n"),
        }
        text
    };
    // The clone is made: a result that cannot be written is code 3. A closed pipe is none, as
    // the directory names the clone.
    let written = match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => None,
        Err(error) => Some(format!("the result could not be written: {error}")),
        Ok(()) => None,
    };
    // A late failure is reported after the result, with its code (ADR-034, decision 2).
    match (cloned.late, written) {
        (None, None) => Ok(()),
        (None, Some(what)) => {
            Err(api::network::Cloned::incomplete(&cloned.directory, &what).into())
        }
        (Some(late), None) => Err(late.into()),
        (Some(late), Some(what)) => Err(late
            .reworded(|message| format!("{message}; and {what}"))
            .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitCode;
    use stemma_api::network::{default_directory, fetched_json, read_public_key, unjudged_warning};
    use stemma_core::repository::UnjudgedPurge;
    use stemma_core::signature::PublicKey;

    #[test]
    fn the_hub_of_an_address_is_the_address_without_namespace_and_repository() {
        let hub = |text: &str| hub_of(&RemoteAddress::try_new(text).unwrap());
        assert_eq!(
            hub("https://hub.example/talent-factory/stemma").as_deref(),
            Some("https://hub.example")
        );
        assert_eq!(
            hub("http://127.0.0.1:8080/base/ns/repo").as_deref(),
            Some("http://127.0.0.1:8080/base")
        );
        assert_eq!(hub("https://hub.example/stemma"), None);
        assert_eq!(hub("https://hub.example"), None);
    }

    #[test]
    fn the_public_key_of_a_key_file_is_the_file_or_the_file_with_pub() {
        const KEY: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIjwWEZ4603dDnTO8ilPzaYzYG5PnbKb6TxOzauTQ9du";
        let dir = std::env::temp_dir().join(format!("stemma-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let public = dir.join("id.pub");
        std::fs::write(&public, format!("{KEY} daniel\n")).unwrap();
        let private = dir.join("id");
        std::fs::write(&private, "-----BEGIN OPENSSH PRIVATE KEY-----\n").unwrap();
        let expected = PublicKey::from_openssh(KEY).unwrap();
        assert_eq!(read_public_key(&public).unwrap(), expected);
        assert_eq!(read_public_key(&private).unwrap(), expected);
        // A missing file is named with the error of the file system.
        let missing = read_public_key(&dir.join("none")).unwrap_err().to_string();
        assert!(missing.contains("cannot read the key file"), "{missing}");
        std::fs::remove_file(&public).unwrap();
        let error = read_public_key(&private).unwrap_err().to_string();
        assert!(error.contains("id.pub"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_fetch_that_brought_statements_alone_names_them_in_both_forms() {
        use stemma_core::protocol::statement::StatementHash;
        let hash =
            |byte: &str| -> StatementHash { format!("b3:{}", byte.repeat(32)).parse().unwrap() };
        let remote = RemoteName::try_new("origin").unwrap();
        let mut fetched = Fetched::default();
        assert_eq!(
            fetched_text(&remote, &fetched),
            "Nothing new from `origin`.\n"
        );
        let json = fetched_json(&remote, &fetched);
        assert!(json.contains("\"statements\":[],\"merges\":[]"), "{json}");

        // A closing on the hub moves no reference, and it is new all the same.
        fetched.statements = vec![hash("51"), hash("52")];
        fetched.merges = vec![hash("51")];
        let text = fetched_text(&remote, &fetched);
        assert!(
            text.starts_with("Fetched from `origin`: 0 remote references"),
            "{text}"
        );
        assert!(
            text.ends_with("  2 statements and 1 merge of pull requests\n"),
            "{text}"
        );
        let json = fetched_json(&remote, &fetched);
        let (first, second) = (hash("51").to_string(), hash("52").to_string());
        assert!(
            json.contains(&format!(
                "\"statements\":[\"{first}\",\"{second}\"],\"merges\":[\"{first}\"]"
            )),
            "{json}"
        );
    }

    #[test]
    fn a_fetch_that_recognized_a_purge_reports_it_in_both_forms() {
        use stemma_core::register::Identity;
        use stemma_core::repository::HubPurge;
        // Commit IDs are made by the core alone; an entry of the log that names two gives them.
        let (old, new) = ("1d".repeat(32), "4f".repeat(32));
        let entry = Entry::parse(
            format!(
                "stemma-oplog 3\nnumber 7\ntime 1700000000\nactor human ana\nprevious -\n\
                 operation fetch\npurge b3:{old} b3:{new} human daniel\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let tips = &entry.change().unwrap().purges()[0];
        let remote = RemoteName::try_new("origin").unwrap();
        let mut fetched = Fetched::default();
        fetched.purges = vec![HubPurge {
            entry: 7,
            old: tips.old,
            new: tips.new,
            owner: Identity::human("daniel").unwrap(),
            reason: "a key \"leaked\"".to_owned(),
        }];
        let text = fetched_text(&remote, &fetched);
        assert!(
            text.contains(&format!(
                "  `main` was purged on `origin` by human daniel: {} -> {}\n    reason: a key \\\"leaked\\\"\n",
                short_id(tips.old),
                short_id(tips.new)
            )),
            "{text}"
        );
        assert!(text.contains("still holds the removed commits"), "{text}");
        let json = fetched_json(&remote, &fetched);
        assert!(
            json.ends_with(&format!(
                "\"purges\":[{{\"entry\":7,\"old\":\"{}\",\"new\":\"{}\",\
                 \"owner\":\"human daniel\",\"reason\":\"a key \\\"leaked\\\"\"}}],\
                 \"unjudged\":[]}}\n",
                tips.old, tips.new
            )),
            "{json}"
        );
    }

    #[test]
    fn a_fetch_that_could_not_judge_a_purge_warns_and_names_it_in_the_json() {
        // Commit IDs are made by the core alone; an entry of the log that names two gives them.
        let (old, new) = ("1d".repeat(32), "4f".repeat(32));
        let entry = Entry::parse(
            format!(
                "stemma-oplog 3\nnumber 7\ntime 1700000000\nactor human ana\nprevious -\n\
                 operation fetch\npurge b3:{old} b3:{new} human daniel\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let tips = &entry.change().unwrap().purges()[0];
        let remote = RemoteName::try_new("origin").unwrap();
        let purge = UnjudgedPurge {
            entry: 4,
            old: tips.old,
            new: tips.new,
        };
        let warning = unjudged_warning(&remote, &purge);
        assert!(
            warning.starts_with(&format!(
                "stemma: warning: this clone lacks a parent below a tip of the purge of `main` \
                 on `origin` from {} to {} (record entry 4)",
                short_id(tips.old),
                short_id(tips.new)
            )),
            "{warning}"
        );
        assert!(warning.contains("`pr list`"), "{warning}");
        assert!(
            warning.ends_with("A new clone of the hub restores the full verdict"),
            "{warning}"
        );
        let mut fetched = Fetched::default();
        fetched.unjudged = vec![purge];
        // The warning stands beside the result; the text of the fetch stays as it was.
        assert_eq!(
            fetched_text(&remote, &fetched),
            "Nothing new from `origin`.\n"
        );
        let json = fetched_json(&remote, &fetched);
        assert!(
            json.ends_with(&format!(
                "\"unjudged\":[{{\"entry\":4,\"old\":\"{}\",\"new\":\"{}\"}}]}}\n",
                tips.old, tips.new
            )),
            "{json}"
        );
    }

    /// A writer that fails every write with `kind`.
    struct Failing(io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(self.0))
        }
    }

    /// A late failure is reported after the result, also when the result cannot be written or
    /// the pipe closed (ADR-034, decision 2, STEMMA-485).
    #[test]
    fn a_late_failure_stands_whether_or_not_the_result_was_written() {
        let late = || Some(NetworkError::incomplete("the journal stayed"));
        let error = write_then_late(&mut Vec::new(), "result\n", Some(7), late()).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::from(3));
        assert_eq!(error.to_string(), "the journal stayed");
        let mut failing = Failing(io::ErrorKind::PermissionDenied);
        let error = write_then_late(&mut failing, "result\n", Some(7), late()).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let text = error.to_string();
        assert!(
            text.starts_with(
                "the journal stayed; and entry 7 is written, but the result could \
                 not be written"
            ),
            "{text}"
        );
        let mut closed = Failing(io::ErrorKind::BrokenPipe);
        let error = write_then_late(&mut closed, "result\n", Some(7), late()).unwrap_err();
        assert_eq!(error.to_string(), "the journal stayed");
        assert!(write_then_late(&mut closed, "result\n", Some(7), None).is_ok());
    }

    #[test]
    fn the_meter_names_the_address_redraws_the_bytes_and_ends_the_line() {
        let mut meter = Meter::new(Vec::new(), Duration::ZERO);
        meter.fetching(&parse_address("https://hub.example/ns/repo").unwrap());
        meter.receiving(512 * 1024);
        meter.receiving(3 * 1024 * 1024);
        meter.received(3 * 1024 * 1024, Duration::from_millis(2340), true);
        meter.checking_out("main");
        let text = String::from_utf8(meter.out).unwrap();
        assert_eq!(
            text,
            "Fetching from https://hub.example/ns/repo ...\n\
             \r\x1b[KReceiving objects: 512.0 KiB\
             \r\x1b[KReceiving objects: 3.0 MiB\
             \r\x1b[KReceived 3.0 MiB in 2.3 s.\n\
             Checking out `main` ...\n"
        );
    }

    #[test]
    fn the_meter_says_stopped_for_a_stream_that_was_not_whole() {
        let mut meter = Meter::new(Vec::new(), Duration::ZERO);
        meter.received(1024 * 1024, Duration::from_secs(1), false);
        let text = String::from_utf8(meter.out).unwrap();
        assert_eq!(text, "\r\x1b[KStopped after 1.0 MiB in 1.0 s.\n");
    }

    #[test]
    fn the_meter_redraws_no_more_often_than_it_is_told() {
        let mut meter = Meter::new(Vec::new(), Duration::from_secs(3600));
        meter.receiving(1024 * 1024);
        meter.receiving(2 * 1024 * 1024);
        let text = String::from_utf8(meter.out).unwrap();
        assert_eq!(text, "\r\x1b[KReceiving objects: 1.0 MiB");
    }

    #[test]
    fn a_size_takes_the_unit_that_suits_it() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1024), "1.0 KiB");
        assert_eq!(size(5 * 1024 + 512), "5.5 KiB");
        assert_eq!(size(1024 * 1024 - 1), "1024.0 KiB");
        assert_eq!(size(1024 * 1024), "1.0 MiB");
        assert_eq!(size(69_606_487), "66.4 MiB");
    }

    #[test]
    fn the_meter_is_shown_on_a_unix_terminal_only_without_json_and_a_dumb_term() {
        let xterm = Some(OsStr::new("xterm-256color"));
        assert!(shows_meter(false, true, true, xterm));
        assert!(shows_meter(false, true, true, None));
        assert!(!shows_meter(true, true, true, xterm));
        assert!(!shows_meter(false, false, true, xterm));
        assert!(!shows_meter(false, true, false, xterm));
        assert!(!shows_meter(false, true, true, Some(OsStr::new("dumb"))));
    }

    #[test]
    fn the_default_directory_is_the_last_component_of_the_address() {
        let address = RemoteAddress::try_new("https://hub.example/ns/stemma").unwrap();
        assert_eq!(default_directory(&address), PathBuf::from("stemma"));
    }

    #[test]
    fn an_address_whose_namespace_or_repository_is_a_dot_is_refused() {
        for text in [
            "https://hub.example/ns/.",
            "https://hub.example/ns/..",
            "https://hub.example/../stemma",
        ] {
            assert!(parse_address(text).is_err(), "{text}");
        }
        assert!(parse_address("https://hub.example/ns/.stemma").is_ok());
    }
}
