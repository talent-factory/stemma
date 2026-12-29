//! The command `push` (ADR-008, ADR-023, ADR-025, ADR-026).
//!
//! The operation of `push` is [`stemma_api::push::push`], with its failures and their exit codes;
//! this module reads the arguments, writes the result as text or as the JSON of the layer, and
//! ends with code 3 if a result that names a push cannot be written. The merge of a pull request
//! of a hub is [`stemma_api::pr::pr_merge`] (STEMMA-317).

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use clap::Args;

use stemma_api as api;
use stemma_api::push::receipt_moves;
use stemma_core::protocol::record::{Move, RecordEntry};
use stemma_core::remote::RemoteName;
use stemma_core::repository::Pushed;

use super::network::{count, parse_remote_name, write_out, NetworkError};
use super::{actor, short_id, CliError, ACTOR_ENV};

#[derive(Debug, Args)]
pub(super) struct PushArgs {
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

    /// The key file of the actor, for `ssh-keygen -Y sign`: the private key, or the public key
    /// if `ssh-agent` holds it. It signs the ref update, the anchor of the log, and the sign-in of
    /// a remote that asks for one
    #[arg(long, value_name = "KEY_FILE")]
    key: PathBuf,

    /// A reference to delete on the hub: `heads/NAME`, `tags/NAME`, or a NAME that only one
    /// remote reference of the remote has; may be given more than once
    #[arg(long, value_name = "REFERENCE")]
    delete: Vec<String>,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "REMOTE", value_parser = parse_remote_name)]
    remote: RemoteName,

    /// A reference to push at its value in this clone: `heads/NAME` for a branch, `tags/NAME`
    /// for a tag, or a NAME that only a branch or only a tag of this clone has
    #[arg(value_name = "REFERENCE")]
    references: Vec<String>,
}

/// One line for a move of the receipt; the record says whether a move of a branch was a
/// fast-forward (ADR-025).
fn move_line(receipt: &RecordEntry, moved: &Move) -> String {
    let name = moved.name();
    match (moved.old_commit(), moved.new_commit()) {
        (None, Some(new)) => format!("  {name}  new at {}\n", short_id(new)),
        (Some(old), None) => format!("  {name}  deleted (was {})\n", short_id(old)),
        (Some(old), Some(new)) => {
            let forced = if receipt.is_fast_forward(name) == Some(false) {
                " (no fast-forward)"
            } else {
                ""
            };
            format!("  {name}  {} -> {}{forced}\n", short_id(old), short_id(new))
        }
        (None, None) => String::new(),
    }
}

fn pushed_text(remote: &RemoteName, pushed: &Pushed) -> String {
    let moves = receipt_moves(&pushed.receipt);
    let mut text = format!(
        "Pushed to `{remote}` as record entry {}: {}, {} uploaded.\n",
        pushed.receipt.number(),
        count(moves.len(), "reference"),
        count(pushed.uploaded.sent.commits as usize, "commit")
    );
    for moved in moves {
        text.push_str(&move_line(&pushed.receipt, moved));
    }
    if pushed.entry.is_none() {
        text.push_str(
            "A fetch moved the remote references in between; they keep the state it brought.\n",
        );
    }
    text
}

/// `push`: the operation is [`api::push::push`].
pub(super) fn push(args: PushArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let pushed = api::push::push(&api::push::PushRequest {
        actor: actor(args.actor)?,
        repository: args.repository,
        key: args.key,
        remote: args.remote,
        references: args.references,
        delete: args.delete,
    })?;
    let entry = pushed.entry();
    let text = match (&pushed.pushed, args.json) {
        (_, true) => pushed.json(),
        (Some(done), false) => pushed_text(&pushed.remote, done),
        (None, false) => format!(
            "Nothing to push to `{}`: its remote references have these values already, and \
             those to delete are gone.\n",
            pushed.remote
        ),
    };
    match &pushed.pushed {
        // The hub holds the push, but a fetch had moved the remote references, so no entry names
        // it here: a result that cannot be written is the only report of it.
        Some(done) if entry.is_none() => {
            match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
                Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
                    Err(NetworkError::incomplete(format!(
                        "the hub holds the push as record entry {}, but the result could not be \
                     written: {error}; `stemma fetch {}` shows the remote references",
                        done.receipt.number(),
                        pushed.remote
                    ))
                    .into())
                }
                _ => Ok(()),
            }
        }
        _ => write_out(out, &text, entry),
    }
}
