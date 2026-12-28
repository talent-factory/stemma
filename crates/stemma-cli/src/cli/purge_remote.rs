//! `stemma purge BLOB --remote <name>`: the purge of a hub from a clone (ADR-014, ADR-025,
//! STEMMA-389).
//!
//! Without `--apply` the command shows the plan by the remote references that the last fetch
//! or push left, and sends and writes nothing. With `--apply` the core fetches, plans again,
//! purges `main` of the hub with a signed purge statement, records the entry `push`, and then
//! purges the clone. The reason and the key are asked for only with `--apply`.
//!
//! Exit codes (chapter 12): 1 for a refusal before the receipt, with no reference of the hub and
//! no local branch moved (an agent, a tag, a reference of another remote, a reason that is not
//! one line, a refused statement, a refusal of the hub, a stale update); 3 once the hub holds the
//! purge, or may hold it, and the clone has not followed: the clone did not record the receipt,
//! the outcome on the hub is not known, or the local purge failed or was held back; 5 for damage
//! and 6 for a lock, or a hub that is busy, limits the requests, or fails as a gateway (502)
//! before the update was sent; a 502 to the update itself is 3, as for `push`. The fetch before
//! the purge keeps the codes of `fetch`, the submission of the statement those of `submit`, and
//! the update those of `push`.

use std::io::{self, Write};

use stemma_core::failure::Classify;
use stemma_core::object::ObjectId;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{
    ApplyPurgeError, PushError, RemotePurge, RemotePurgeError, RemotePurged, Repository, TagPolicy,
};
use stemma_core::signature::SshKeygen;
use stemma_core::{Actor, AllowAll};

use stemma_core::remote::RemoteAddress;
use stemma_remote::HttpTransport;

use super::network::{connect, fetch_error, hub_address, NetworkError};
use super::push::{push_failure, warn_anchor};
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

/// Runs `purge BLOB --remote <name>`, or shows its plan.
pub(super) fn purge_remote(
    repository: &Repository,
    actor: &Actor,
    args: RemoteArgs<'_>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let tags = if args.move_tags {
        TagPolicy::Move
    } else {
        TagPolicy::Refuse
    };
    if !args.apply {
        let purge = repository
            .plan_remote_purge(args.blob, &args.remote, actor, &AllowAll, tags)
            .map_err(|error| failure(error, &args.remote, args.blob, None))?;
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
    let config = super::statements::named_remote(repository, &args.remote)?;
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(key))?;
    let signer = SshKeygen::new(key);
    let purged = repository
        .purge_remote(
            args.blob,
            &args.remote,
            &hub,
            reason,
            &mut transport,
            &signer,
            actor,
            &AllowAll,
            tags,
        )
        .map_err(|error| match error {
            RemotePurgeError::Fetch(error) => {
                fetch_error(error, &args.remote, &config.address, &transport)
                    .in_context("the fetch before the purge failed, nothing of the purge was sent")
                    .into()
            }
            other => failure(
                other,
                &args.remote,
                args.blob,
                Some((&config.address, &transport)),
            ),
        })?;
    warn_anchor(&purged.anchor, "the purge of the hub");
    if let Ok(local) = &purged.local {
        warn_scratch_left(local);
    }
    let text = purged_remote_text(&purged, &args.remote);
    let written = match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Some(error),
        _ => None,
    };
    match (&purged.local, written) {
        (Err(error), written) => Err(local_failure(error, &purged, args.blob, written)),
        (Ok(_), Some(error)) => Err(NetworkError::incomplete(format!(
            "the hub holds the purge as record entry {} and this clone is purged, but the result \
             could not be written: {error}; `stemma op log` shows the entries",
            purged.receipt.number()
        ))
        .into()),
        (Ok(_), None) => Ok(()),
    }
}

/// The error of a purge that the hub holds while the clone has not followed: exit code 3, which
/// has precedence over 5 and 6 once the hub holds the purge. A refusal of the plan, or a failure
/// before the journal, also after a snapshot of the working copy, is finished by `purge BLOB
/// --apply`; a journal names its own way on (`--resume`), which the error says. A purge that was
/// made but not made durable is named as made. `written` is a failure to write the result.
fn local_failure(
    error: &ApplyPurgeError,
    purged: &RemotePurged,
    blob: ObjectId,
    written: Option<io::Error>,
) -> CliError {
    let way = if before_journal(error) {
        format!("; run `stemma purge {blob} --apply` once that is resolved")
    } else {
        String::new()
    };
    let unwritten = written.map_or_else(String::new, |error| {
        format!("; the result could not be written either: {error}")
    });
    let state = if error.made() && !error.pending() {
        "this clone is purged, but not durably"
    } else {
        "this clone is not purged yet"
    };
    NetworkError::incomplete(format!(
        "the hub holds the purge as record entry {}, but {state}: {error}{way}{unwritten}",
        purged.receipt.number()
    ))
    .into()
}

/// Whether the local purge failed before it wrote a journal, also after a snapshot of the working
/// copy: `purge BLOB --apply` starts it again.
fn before_journal(error: &ApplyPurgeError) -> bool {
    match error {
        ApplyPurgeError::Plan(_) | ApplyPurgeError::Snapshot(_) | ApplyPurgeError::Start(_) => true,
        ApplyPurgeError::AfterSnapshot { source, .. } => before_journal(source),
        _ => false,
    }
}

/// The exit code and the words of a failed `purge --remote`. A refusal of the plan before the
/// fetch keeps the words and the exit code of the local purge; a failure of the push keeps those
/// of `push` ([`push_failure`]), with words of its own for a purge that the hub holds and for a
/// stale update. `hub` is the address and the transport of the purge, `None` for the plan.
fn failure(
    error: RemotePurgeError,
    remote: &RemoteName,
    blob: ObjectId,
    hub: Option<(&RemoteAddress, &HttpTransport)>,
) -> CliError {
    let message = error.to_string();
    match error {
        RemotePurgeError::Plan(inner) => stemma_api::Error::Purge(inner).into(),
        RemotePurgeError::Planned { source, .. } => {
            NetworkError::of_kind(message, source.kind()).into()
        }
        RemotePurgeError::Push(PushError::Unrecorded { .. }) => NetworkError::incomplete(format!(
            "{message}; run `stemma fetch {remote}` and then `stemma purge {blob} --apply`"
        ))
        .into(),
        RemotePurgeError::Push(PushError::Stale(_)) => NetworkError::refused(format!(
            "{message}: the hub moved since the fetch, and the purge statement is bound to the \
             old tip; run the command again to plan with the new state"
        ))
        .into(),
        RemotePurgeError::Push(inner) => match hub {
            Some((address, transport)) => {
                let failed = push_failure(message, &inner, remote, address, transport);
                if inner.outcome_unknown() {
                    failed.reworded(|text| {
                        format!(
                            "{text}; if the hub holds the purge, the fetch records it, and \
                             `stemma purge {blob} --apply` follows it"
                        )
                    })
                } else {
                    failed
                }
            }
            None => NetworkError::refused(message),
        }
        .into(),
        RemotePurgeError::Objects(inner) => NetworkError::of_kind(message, inner.kind()).into(),
        // The words, the hints, and the exit code of `submit`: a busy hub is 6, damage 5.
        RemotePurgeError::Statement(inner) => match hub {
            Some((address, transport)) => super::statements::hub_error(
                &inner,
                remote,
                address,
                transport,
                "nothing of the purge was sent",
            ),
            None => NetworkError::refused(message),
        }
        .into(),
        _ => NetworkError::refused(message).into(),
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
