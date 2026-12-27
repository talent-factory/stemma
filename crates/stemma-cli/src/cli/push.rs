//! The command `push`, and the merge of a pull request of a hub (ADR-008, ADR-023, ADR-025,
//! ADR-026, STEMMA-317).
//!
//! The operation of `push` is [`stemma_api::push::push`], with its failures and their exit codes;
//! this module reads the arguments, writes the result as text or as the JSON of the layer, and
//! ends with code 3 if a result that names a push cannot be written.
//!
//! `pr merge` of a pull request whose opening names the repository of a hub lands it on `main`
//! of that hub through [`Repository::merge_gate_remote`], with its bounded repetition on
//! `Stale`; a pull request of this clone only keeps the local gate. Exit codes of that merge: 1
//! for a refusal (after the fetch of its attempt), 3 if the hub may hold the merge or holds it
//! and the clone did not record it, and 6 for a hub that is busy and a `main` on the hub that
//! moved in every attempt of a merge.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use clap::Args;

use stemma_api as api;
use stemma_api::push::{busy, receipt_moves};
pub(super) use stemma_api::push::{push_failure, warn_anchor};
use stemma_core::failure::FailureKind;
use stemma_core::protocol::record::{Move, RecordEntry};
use stemma_core::remote::{RemoteAddress, RemoteName};
use stemma_core::repository::{Pushed, RemoteMerge, RemoteMergeError, Repository};
use stemma_core::signature::SshKeygen;
use stemma_core::AllowAll;
use stemma_remote::HttpTransport;

use super::network::{
    connect, count, fetch_error, hub_address, parse_remote_name, write_out, NetworkError,
};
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

// `pr merge` of a pull request of a hub.

/// Lands the pull request `pull` on `main` of the remote `remote` (ADR-019, ADR-025), and
/// returns the lines of the merge and the number of its entry `pr-merge`. The core finds it by
/// the hash of its opening (STEMMA-331), and the lines name its number. The caller brings the
/// worktree of `main` along.
pub(super) fn merge_remote(
    repository: &Repository,
    pull: &stemma_core::pull::PullRequest,
    mode: &stemma_core::register::Mode,
    remote: &RemoteName,
    key: &std::path::Path,
    who: &stemma_core::Actor,
) -> Result<(String, u64), CliError> {
    let number = pull.number();
    let config = super::statements::named_remote(repository, remote)?;
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(key))?;
    let signer = SshKeygen::new(key);
    let merged = repository
        .merge_gate_remote(
            pull.id(),
            mode,
            remote,
            &hub,
            &mut transport,
            &signer,
            who,
            &AllowAll,
        )
        .map_err(|error| remote_merge_error(error, number, remote, &config.address, &transport))?;
    if let Some(anchor) = &merged.anchor {
        warn_anchor(anchor, "the merge");
    }
    Ok((
        remote_merge_text(number, remote, &merged),
        merged.merged.number(),
    ))
}

fn remote_merge_text(number: u64, remote: &RemoteName, merged: &RemoteMerge) -> String {
    let mut text = match &merged.receipt {
        Some(receipt) if !merged.repaired => format!(
            "Merged pull request {number} into main on `{remote}` as record entry {}: {} on top \
             of {}.\n",
            receipt.number(),
            short_id(merged.commit),
            short_id(merged.tip)
        ),
        _ => format!(
            "Recorded the merge of pull request {number}: main on `{remote}` held the change \
             already, at {}.\n",
            short_id(merged.commit)
        ),
    };
    if merged.attempts > 1 {
        text.push_str(&format!(
            "main on the hub moved in between; the merge landed in attempt {}.\n",
            merged.attempts
        ));
    }
    if !merged.main_followed {
        text.push_str(&format!(
            "Another writer of this clone moved the local main in between, so it keeps its \
             value; `remotes/{remote}/heads/main` names {}.\n",
            short_id(merged.commit)
        ));
    }
    text
}

fn remote_merge_error(
    error: RemoteMergeError,
    number: u64,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> CliError {
    let message = error.to_string();
    match error {
        RemoteMergeError::Gate(inner) => super::review::gate_failure(*inner, number),
        RemoteMergeError::Fetch(inner) => fetch_error(*inner, remote, address, transport)
            .reworded(|text| format!("the fetch before the merge failed: {text}"))
            .into(),
        RemoteMergeError::Push(inner) => {
            push_failure(message, &inner, remote, address, transport).into()
        }
        RemoteMergeError::Unknown(_) if busy(transport) => NetworkError::of_kind(
            format!(
                "{message}; the hub is busy, and a later call can succeed and records the merge \
                 if the hub holds it"
            ),
            FailureKind::Locked,
        )
        .into(),
        RemoteMergeError::Diverged { .. } => NetworkError::refused(message).into(),
        RemoteMergeError::Contended { .. } => {
            NetworkError::of_kind(format!("{message}; try again"), FailureKind::Locked).into()
        }
        // The hub may hold the merge: the next merge of the pull request fetches and records it.
        RemoteMergeError::Unknown(_) => NetworkError::incomplete(message).into(),
        // The hub holds the merge, and the clone did not record it; the entry `push` may have
        // moved the local `main` already, without the worktree that has it checked out.
        RemoteMergeError::Unrecorded { .. } | RemoteMergeError::PullNotRecorded { .. } => {
            NetworkError::incomplete(with_entry(message, &error)).into()
        }
        // A variant that a later core adds: it is said, and taken as incomplete.
        _ => NetworkError::incomplete(message).into(),
    }
}

/// `message` with the entry that the failed merge wrote, if it wrote one. The entry names the
/// move; whether the move happened, the message of the cause says. Only a local `main` that is
/// known to have followed (`PullNotRecorded` with `main_followed`) leaves a worktree behind.
fn with_entry(message: String, error: &RemoteMergeError) -> String {
    let Some(entry) = error.entry() else {
        return message;
    };
    let followed = matches!(
        error,
        RemoteMergeError::PullNotRecorded {
            main_followed: true,
            ..
        }
    );
    let worktree = if followed {
        ", and a worktree that has `main` checked out follows with `stemma switch main` there"
    } else {
        ""
    };
    format!(
        "{message}; entry {} of the log names the move{worktree}",
        entry.number()
    )
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use stemma_core::remote::HubKeyError;
    use stemma_core::repository::{PushError, RemoteSetup};
    use stemma_core::transport::TransportError;
    use stemma_remote::Timeouts;

    use super::*;

    fn address() -> RemoteAddress {
        RemoteAddress::try_new("https://hub.example/ns/project").unwrap()
    }

    /// A transport that has sent nothing, so that no status of an answer counts.
    fn transport() -> HttpTransport {
        HttpTransport::new(
            &RemoteSetup::new(address()).provisional(),
            Timeouts::DEFAULT,
        )
        .unwrap()
    }

    fn origin() -> RemoteName {
        RemoteName::try_new("origin").unwrap()
    }

    fn code_and_text(error: &CliError) -> (ExitCode, String) {
        match error.api() {
            Some(stemma_api::Error::Network(inner)) => {
                (ExitCode::from(inner.code()), inner.to_string())
            }
            Some(stemma_api::Error::Review(inner)) => {
                (ExitCode::from(inner.code()), inner.to_string())
            }
            _ => panic!("unexpected error {error:?}"),
        }
    }

    fn no_answer() -> PushError {
        PushError::Transport(TransportError::NoAnswer {
            detail: "the connection closed".to_owned(),
        })
    }
    #[test]
    fn each_failure_of_a_merge_with_a_hub_has_its_exit_code() {
        let merged = |error: RemoteMergeError| {
            code_and_text(&remote_merge_error(
                error,
                9,
                &origin(),
                &address(),
                &transport(),
            ))
        };
        let (code, _) = merged(RemoteMergeError::Contended {
            number: 9,
            attempts: 8,
        });
        assert_eq!(code, ExitCode::from(6));

        let (code, text) = merged(RemoteMergeError::Unknown(Box::new(no_answer())));
        assert_eq!(code, ExitCode::from(3));
        assert!(text.contains("records it"), "{text}");

        // A refusal of the hub inside the merge keeps the code of the push.
        let (code, text) = merged(RemoteMergeError::Push(Box::new(PushError::HubKey(
            HubKeyError::NotPinned,
        ))));
        assert_eq!(code, ExitCode::from(1));
        assert!(text.contains("stemma remote pin origin"), "{text}");
    }
}
