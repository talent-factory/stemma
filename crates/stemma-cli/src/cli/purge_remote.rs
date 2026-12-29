//! `stemma purge BLOB --remote <name>`: the purge of a hub from a clone (ADR-014, ADR-025,
//! STEMMA-389).
//!
//! The operation, its failures, and their exit codes are in the layer
//! ([`stemma_api::purge_remote`]); this module builds the request and writes the plan or the
//! result as text. Without `--apply` the command shows the plan by the remote references that
//! the last fetch or push left, and sends and writes nothing. With `--apply` the core fetches,
//! plans again, purges `main` of the hub with a signed purge statement, records the entry
//! `push`, and then purges the clone. The reason and the key are asked for only with `--apply`.
//!
//! Exit codes (chapter 12): 1 for a refusal before the receipt, with no reference of the hub and
//! no local branch moved; 3 once the hub holds the purge, or may hold it, and the clone has not
//! followed, and also for a result that cannot be written once the hub holds the purge; 5 for
//! damage and 6 for a lock, or a hub that is busy, limits the requests, or fails as a gateway
//! (502) before the update was sent. The layer documents each case.

use std::io::{self, Write};
use std::path::PathBuf;

use stemma_api as api;
use stemma_core::object::ObjectId;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{RemotePurge, RemotePurged};
use stemma_core::Actor;

use super::network::NetworkError;
use super::{blobs_named, plan_lines, purged_text, short_id, warn_scratch_left, CliError};
use crate::op_log::utc;

/// The arguments of `purge --remote` that the parser checked.
pub(super) struct RemoteArgs<'a> {
    pub(super) blob: ObjectId,
    pub(super) remote: RemoteName,
    pub(super) apply: bool,
    pub(super) move_tags: bool,
    pub(super) reason: Option<&'a str>,
    pub(super) key: Option<&'a std::path::Path>,
}

/// Runs `purge BLOB --remote <name>`, or shows its plan: the operation is
/// [`api::purge_remote::purge_remote`] or [`api::purge_remote::plan_remote_purge`].
pub(super) fn purge_remote(
    repository: PathBuf,
    actor: Actor,
    args: RemoteArgs<'_>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let request = api::purge_remote::RemotePurgeRequest {
        repository,
        actor,
        blob: args.blob,
        remote: args.remote,
        move_tags: args.move_tags,
    };
    if !args.apply {
        let purge = api::purge_remote::plan_remote_purge(&request)?;
        let text = plan_text(&purge, args.move_tags);
        return match out.write_all(text.as_bytes()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(error) => Err(CliError::PurgeOutput(error)),
        };
    }
    let (Some(reason), Some(key)) = (args.reason, args.key) else {
        unreachable!("the caller asks for `--reason` and `--key` with `--apply`");
    };
    let done = api::purge_remote::purge_remote(
        &request,
        &api::purge_remote::RemotePurgeApply {
            reason: reason.to_owned(),
            key: key.to_path_buf(),
        },
    )?;
    let purged = &done.purged;
    if let Ok(local) = &purged.local {
        warn_scratch_left(local);
    }
    let text = purged_remote_text(purged, &request.remote);
    let written = match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Some(error),
        _ => None,
    };
    match (done.failure, written) {
        // The failure of the local purge, which the hub holds already, comes first.
        (Some(failure), Some(error)) => Err(failure
            .reworded(|text| format!("{text}; the result could not be written either: {error}"))
            .into()),
        (Some(failure), None) => Err(failure.into()),
        (None, Some(error)) => Err(NetworkError::incomplete(format!(
            "the hub holds the purge as record entry {} and this clone is purged, but the result \
             could not be written: {error}; `stemma op log` shows the entries",
            purged.receipt.number()
        ))
        .into()),
        (None, None) => Ok(()),
    }
}

/// The lines of the hub: `main`, the other branches, and the tags that the purge deletes.
fn hub_lines(purge: &RemotePurge) -> String {
    let mut text = format!(
        "    heads/main  {} -> {}\n",
        purge.old_main(),
        purge.new_main()
    );
    for branch in purge.branches() {
        let note = if branch.reaches_removed {
            ""
        } else {
            "  (holds the blob in commits of its own: moves only if the lease allows it)"
        };
        text.push_str(&format!(
            "    heads/{}  {} -> {}{note}\n",
            branch.name, branch.old, branch.new
        ));
    }
    for (name, commit) in purge.tags() {
        text.push_str(&format!("    tags/{name}  deleted (was {commit})\n"));
    }
    text
}

/// The lines of the open pull requests whose head the purge rewrites: they do not stop the purge
/// of the hub, and the local purge waits for each one that the purge does not void (ADR-025).
fn open_pull_lines(purge: &RemotePurge) -> String {
    purge
        .open_pulls()
        .iter()
        .map(|number| {
            format!(
                "Pull request {number} is open with a head that the purge rewrites; unless the \
                 purge of the hub voids it, the purge of this clone waits until it is closed\n"
            )
        })
        .collect()
}

/// What `purge --remote` would do.
fn plan_text(purge: &RemotePurge, move_tags: bool) -> String {
    let options = if move_tags {
        "--apply --move-tags --reason TEXT --key KEY_FILE"
    } else {
        "--apply --reason TEXT --key KEY_FILE"
    };
    format!(
        "Would purge {} on `{}` first and then in this clone; nothing is sent or written\n\
         By the remote references of the last fetch; the purge fetches and plans again\n\
         On the hub:\n{}In this clone:\n{}{}Run it with {options}; a purge cannot be undone, and \
         the secret has to be replaced in any case\n",
        blobs_named(purge.plan()),
        purge.remote(),
        hub_lines(purge),
        plan_lines(purge.plan()),
        open_pull_lines(purge),
    )
}

/// What `purge --remote` did.
fn purged_remote_text(purged: &RemotePurged, remote: &RemoteName) -> String {
    let purge = &purged.purge;
    let mut text = String::new();
    // What the fetch before the purge found: a purge of another owner, as `fetch` reports it.
    for found in &purged.fetched.purges {
        text.push_str(&format!(
            "The fetch found that `main` was purged on `{remote}` by {}: {} -> {}\n    \
             reason: {}\n",
            found.owner,
            short_id(found.old),
            short_id(found.new),
            found.reason.escape_debug()
        ));
    }
    text.push_str(&format!(
        "Purged {} on `{remote}` as record entry {}, with the purge statement {}\n",
        blobs_named(purge.plan()),
        purged.receipt.number(),
        purged.statement
    ));
    for moved in purged.receipt.update().payload().moves() {
        match (moved.old_commit(), moved.new_commit()) {
            (Some(old), Some(new)) => text.push_str(&format!(
                "    {}  {} -> {}\n",
                moved.name(),
                short_id(old),
                short_id(new)
            )),
            (Some(old), None) => text.push_str(&format!(
                "    {}  deleted (was {})\n",
                moved.name(),
                short_id(old)
            )),
            _ => {}
        }
    }
    match &purged.entry {
        Some(entry) => text.push_str(&format!(
            "Recorded as entry {} of the operation log\n",
            entry.number()
        )),
        None => text.push_str(
            "A fetch moved the remote references in between; they keep the state it brought\n",
        ),
    }
    for left in &purged.left_out {
        text.push_str(&format!(
            "Left out heads/{}: it holds the blob in commits of its own, and {} holds its lease \
             until {}; the secret stays on the hub in it until it is moved or deleted there\n",
            left.name,
            left.holder,
            utc(left.expires)
        ));
    }
    text.push_str(&open_pull_lines(purge));
    match &purged.local {
        Ok(local) => {
            let (_, lines) = purged_text("Purged this clone of", local);
            text.push_str(&lines);
        }
        Err(error) if error.made() && !error.pending() => {
            text.push_str("This clone is purged, but not durably; see the error below\n")
        }
        Err(_) => text.push_str("This clone is not purged yet; see the error below\n"),
    }
    text.push_str(
        "A secret that reached a hub counts as compromised: replace it. Every other clone keeps \
         it until it purges itself\n",
    );
    text
}
