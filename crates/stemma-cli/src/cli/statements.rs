//! The statements of a pull request on a hub (ADR-025, STEMMA-312): how a command names a pull
//! request for people, how its statements reach the hub, and how the lines of the hub are read.
//!
//! **The name of a pull request.** A pull request is named by its number in this clone, as
//! `pr list` shows it, or by a prefix of at least
//! [`MIN_PREFIX`](api::statements::MIN_PREFIX) hexadecimal digits of the hash of its opening.
//! The number is short and holds in this clone only; the hash holds in every
//! clone and on the hub, offline as well, so two people speak of the same pull request with it.
//! The running number of the hub is not a name: it exists only once the hub holds the opening,
//! and it differs between hubs. A text of decimal digits alone is a number, so that a number
//! that does not exist names no other pull request by chance; a prefix of such digits alone
//! takes `b3:`. A prefix that more than one pull request has is refused as ambiguous, and so is
//! a number that several pull requests share: the openings that one fetch brought have the
//! number of its entry (STEMMA-325), and the refusal names their prefixes, which the writers
//! take (STEMMA-331).
//!
//! **The submission.** A statement reaches a hub only if it names the repository of the hub.
//! `pr open --remote NAME` and `check record --remote NAME` make it so; the approvals and the
//! closing of a pull request name the repository that its opening names. Such a statement is
//! submitted at once, after its entry is written, unless `--offline` says otherwise; one that
//! could not be submitted counts in the clone all the same, and `pr submit` sends it later. A
//! submission sends every statement of the pull request again: the hub answers one that it
//! holds already with its lines, so the repetition is safe, and the statements that an offline
//! clone made since reach the hub in their order.
//!
//! **The reading.** `pr show --remote NAME` reads the statements that the hub holds and shows
//! those of the pull request with the lines of the hub: its running number, its time, the last
//! record entry, and the identity that the register names.
//!
//! Exit codes (chapter 12): after an entry was written, 3 if the hub could not be reached or its
//! answer broke off, 1 if the hub refused the statement of the command (the refusal of an older
//! statement is a line only), and any other failure keeps its own code: 1, 5 for damage, 6 for
//! a hub that is busy, limits the requests, or fails as a gateway (502). `pr submit` and
//! `pr show` write nothing and end with 1 for a refusal and a failure of the hub, an unreachable
//! one among them, 5 for damage, and 6 for a hub that is busy, limits the requests, or fails as
//! a gateway.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::PathBuf;

use clap::Args;

use stemma_api as api;
pub(super) use stemma_api::statements::{
    hashes_of_pull, hub_error, kind_name, named_remote, remote_of_pull, resolve_acted_on,
    short_name, Destination,
};
use stemma_api::statements::{refusal_line, send};
use stemma_core::oplog::Entry;
use stemma_core::protocol::statement::StatementHash;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{Outcome, Repository, Submission};
use stemma_core::Actor;

use super::network::{parse_remote_name, read_public_key, NetworkError};
use super::{actor, mask_controls, short_id, CliError, ACTOR_ENV};

/// One line for each answer of the hub.
fn submissions_text(submitted: &[Submission]) -> String {
    let mut text = String::new();
    for submission in submitted {
        let name = short_name(submission.hash);
        let kind = kind_name(submission.kind);
        match &submission.outcome {
            Outcome::Held(held) => {
                let _ = writeln!(
                    text,
                    "  {kind} {name}: held as {} (record {}, {})",
                    held.number(),
                    held.record(),
                    mask_controls(&held.actor().to_string())
                );
            }
            Outcome::Refused(_) if !submission.is_refused() => {
                let _ = writeln!(
                    text,
                    "  {kind} {name}: held, and the pull request has ended on the hub (not-open)"
                );
            }
            Outcome::Refused(reason) => {
                let word = refusal_line(&submission.outcome).map_or_else(String::new, |(w, _)| w);
                let _ = writeln!(text, "  {kind} {name}: refused ({word}): {reason}");
            }
        }
    }
    text
}

// The arguments of `pr submit` and `pr show`.

/// The arguments that `pr submit` and `pr show` share.
#[derive(Debug, Args)]
pub(super) struct HubArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// The key file for the sign-in, for a remote that asks for one
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,

    /// Print the result as one JSON object (ADR-018)
    #[arg(long)]
    json: bool,

    /// The pull request: its number in this clone, or at least 8 hexadecimal digits of the
    /// hash of its opening
    #[arg(value_name = "PULL")]
    pull: String,
}

#[derive(Debug, Args)]
pub(super) struct PrSubmitArgs {
    #[command(flatten)]
    hub: HubArgs,

    /// The remote to submit to; without it, the remote whose repository the opening names
    #[arg(long, value_name = "NAME", value_parser = parse_remote_name)]
    remote: Option<RemoteName>,
}

#[derive(Debug, Args)]
pub(super) struct PrShowArgs {
    #[command(flatten)]
    hub: HubArgs,

    /// Read the statements that the hub of this remote holds, and show their lines; without
    /// it, the command shows what this clone holds and makes no request
    #[arg(long, value_name = "NAME", value_parser = parse_remote_name)]
    remote: Option<RemoteName>,
}

pub(super) fn write_out(out: &mut dyn Write, text: &str) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => {
            Err(NetworkError::refused(format!("cannot write the result: {error}")).into())
        }
        Ok(()) => Ok(()),
    }
}

/// Submits `hashes` to the remote of `destination` after `entry` was written, and returns the lines to print after the
/// line of the command, and the error to end with if the submission did not finish or the
/// hub refused `own`, the statement of the command; the refusal of an older statement is a
/// line only. `later` names the call of `pr submit` that sends them later.
///
/// A remote that asks for a sign-in needs one more touch of a token key. What is written is
/// said before it, as who gives up there with Ctrl-C reads no message after it.
#[allow(clippy::too_many_arguments)]
pub(super) fn submit_after(
    destination: &Destination,
    repository: &Repository,
    entry: &Entry,
    own: StatementHash,
    hashes: &[StatementHash],
    later: &str,
    key: Option<&std::path::Path>,
    who: &Actor,
) -> (String, Option<CliError>) {
    if destination.offline() {
        let to = destination.remote_name().map_or_else(
            || format!("a remote with the repository {}", destination.repository()),
            |name| format!("`{name}`"),
        );
        return (
            format!("The statement counts in this clone; {later} sends it to {to}.\n"),
            None,
        );
    }
    let (remote, config) = match destination.remote() {
        Ok(remote) => remote,
        Err(error) => return (String::new(), Some(error.into())),
    };
    let written = format!(
        "entry {} is written and counts in this clone",
        entry.number()
    );
    let token = key
        .filter(|_| config.sign_in)
        .and_then(|key| read_public_key(key).ok())
        .is_some_and(|key| key.is_token_key());
    if token {
        // Not `eprintln!`, which panics if the standard error is closed.
        let _ = writeln!(
            io::stderr(),
            "Now {written}; the next touch is for the sign-in to `{remote}` only. Without \
             it, {later} sends the statement later."
        );
    }
    match send(repository, remote, config, hashes, key, who, "") {
        Ok(submitted) => {
            let mut text = format!("Submitted to `{remote}`:\n");
            text.push_str(&submissions_text(&submitted));
            let refused = submitted
                .iter()
                .any(|submission| submission.hash == own && submission.is_refused());
            let error = refused.then(|| {
                NetworkError::refused(format!(
                    "the hub of `{remote}` refused the statement; {written}"
                ))
                .into()
            });
            (text, error)
        }
        Err(unfinished) => {
            let mut text = String::new();
            if !unfinished.submitted.is_empty() {
                text = format!("Submitted to `{remote}`:\n");
                text.push_str(&submissions_text(&unfinished.submitted));
            }
            let message = |inner: &str, when: &str| {
                format!(
                    "{written}, but the submission to `{remote}` did not finish: {inner}; \
                     {later} sends it {when}"
                )
            };
            // Only a hub that could not be reached is exit 3; any other failure keeps its
            // own code, as a repeat would fail the same way until it is fixed, such as a
            // blocked key or a bound of the hub (STEMMA-354).
            let error = if unfinished.unreachable {
                NetworkError::incomplete(message(&unfinished.error.to_string(), "later"))
            } else {
                unfinished
                    .error
                    .reworded(|inner| message(inner, "once the cause is fixed"))
            };
            (text, Some(error.into()))
        }
    }
}

/// `pr submit`: the operation is [`api::statements::pr_submit`]; this prints the answer of the
/// hub to each statement.
pub(super) fn pr_submit(args: PrSubmitArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let submitted = api::statements::pr_submit(&api::statements::PrSubmitRequest {
        actor: actor(args.hub.actor)?,
        repository: args.hub.repository,
        key: args.hub.key,
        pull: args.hub.pull,
        remote: args.remote,
    })?;
    let text = if args.hub.json {
        submitted.json()
    } else {
        let mut text = format!(
            "Pull request {} ({}) to `{}`:\n",
            submitted.pull.number(),
            short_name(submitted.pull.id()),
            submitted.remote
        );
        text.push_str(&submissions_text(&submitted.submitted));
        text
    };
    if submitted.failure.is_some() {
        // The error is what the command ends with; a failed write of the answers before it
        // does not replace it.
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    } else {
        write_out(out, &text)?;
    }
    match submitted.into_failure() {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

/// `pr show`: the operation is [`api::statements::pr_show`]; this prints the pull request and
/// its statements, with the lines of the hub if `--remote` names one.
pub(super) fn pr_show(args: PrShowArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let shown = api::statements::pr_show(&api::statements::PrShowRequest {
        repository: args.hub.repository,
        actor: args.hub.actor,
        key: args.hub.key,
        pull: args.hub.pull,
        remote: args.remote,
    })?;
    let text = if args.hub.json {
        shown.json()
    } else {
        let pull = &shown.pull;
        let mut text = format!(
            "Pull request {} ({}), {}: {} at {} by {}\n",
            pull.number(),
            short_name(pull.id()),
            shown.state(),
            mask_controls(pull.branch().as_str()),
            short_id(*pull.head()),
            mask_controls(&pull.opener().to_string())
        );
        match pull.repository() {
            Some(id) => {
                let _ = writeln!(text, "For the repository {id} of a hub.");
            }
            None => text.push_str("For this clone only.\n"),
        }
        for statement in shown.statements() {
            if statement.in_clone {
                let hub = match (shown.read_hub(), statement.held) {
                    (false, _) => String::new(),
                    (true, None) => ": not on the hub".to_owned(),
                    (true, Some(held)) => format!(
                        ": held as {} at {} (record {}, {})",
                        held.number(),
                        held.time(),
                        held.record(),
                        mask_controls(&held.actor().to_string())
                    ),
                };
                let _ = writeln!(
                    text,
                    "  {} {}{hub}",
                    kind_name(statement.kind),
                    short_name(statement.hash)
                );
            } else if let Some(held) = statement.held {
                let _ = writeln!(
                    text,
                    "  {} {}: only on the hub, held as {} at {} (record {}, {})",
                    kind_name(statement.kind),
                    short_name(statement.hash),
                    held.number(),
                    held.time(),
                    held.record(),
                    mask_controls(&held.actor().to_string())
                );
            }
        }
        text
    };
    write_out(out, &text)
}
