//! `purge BLOB --remote NAME`: the purge of a hub from a clone (ADR-014, ADR-025, STEMMA-389).
//!
//! Without `--apply` the operation plans by the remote references that the last fetch or push
//! left, and sends and writes nothing ([`plan_remote_purge`]). With `--apply` the core fetches,
//! plans again, purges `main` of the hub with a signed purge statement, records the entry
//! `push`, and then purges the clone ([`purge_remote`]). The wiring of the HTTP client of
//! `stemma-remote` is here (ADR-034, decision 7).
//!
//! Codes (chapter 12): 1 for a refusal before the receipt, with no reference of the hub and no
//! local branch moved (an agent, a tag, a reference of another remote, a reason that is not one
//! line, a refused statement, a refusal of the hub, a stale update); 3 once the hub holds the
//! purge, or may hold it, and the clone has not followed: the clone did not record the receipt,
//! the outcome on the hub is not known, or the local purge failed or was held back; 5 for damage
//! and 6 for a lock, or a hub that is busy, limits the requests, or fails as a gateway (502)
//! before the update was sent; a 502 to the update itself is 3, as for `push`. The fetch before
//! the purge keeps the codes of `fetch`, the submission of the statement those of `submit`, and
//! the update those of `push`. `purge --remote` has no `--json` yet (ADR-035, consequences).

use std::path::PathBuf;

use stemma_core::failure::Classify;
use stemma_core::object::ObjectId;
use stemma_core::remote::{RemoteAddress, RemoteName};
use stemma_core::repository::{
    ApplyPurgeError, PushError, RemotePurge, RemotePurgeError, RemotePurged, TagPolicy,
};
use stemma_core::signature::SshKeygen;
use stemma_core::{Actor, AllowAll};
use stemma_remote::HttpTransport;

use crate::cause::of_push;
use crate::network::{connect, fetch_error, hub_address, NetworkError};
use crate::push::{push_failure, warn_anchor};
use crate::statements::{hub_error, named_remote};
use crate::{open, Error};

/// The arguments of `purge BLOB --remote NAME`.
#[derive(Debug, Clone)]
pub struct RemotePurgeRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it: an owner of the register of the hub.
    pub actor: Actor,
    /// The blob to purge.
    pub blob: ObjectId,
    /// The remote whose hub is purged first.
    pub remote: RemoteName,
    /// Whether a tag that reaches the blob is moved (`--move-tags`) instead of refused.
    pub move_tags: bool,
}

/// What `purge --remote --apply` needs besides the plan.
#[derive(Debug, Clone)]
pub struct RemotePurgeApply {
    /// Why the blob is purged: one line, which the purge statement carries.
    pub reason: String,
    /// The key file of the actor, which signs the statement, the ref update, the anchor, and the
    /// sign-in of a remote that asks for one.
    pub key: PathBuf,
}

/// The result of `purge --remote --apply`: what the hub and the clone did, and the failure to end
/// with if the clone has not followed the purge of the hub.
#[derive(Debug)]
pub struct RemotePurgeDone {
    /// What the purge did on the hub and in the clone.
    pub purged: RemotePurged,
    /// The failure of the local purge after the hub holds the purge (code 3), as
    /// [`local_failure`] words it; `None` if the clone is purged.
    pub failure: Option<NetworkError>,
}

fn tag_policy(move_tags: bool) -> TagPolicy {
    if move_tags {
        TagPolicy::Move
    } else {
        TagPolicy::Refuse
    }
}

/// Plans the purge of the hub of `remote` and of the clone, by the remote references of the last
/// fetch or push. It sends and writes nothing.
///
/// # Errors
///
/// A repository that cannot be opened, and a refusal of the plan, with the words and the code of
/// the local purge.
pub fn plan_remote_purge(request: &RemotePurgeRequest) -> Result<RemotePurge, Error> {
    let repository = open(&request.repository)?;
    repository
        .plan_remote_purge(
            request.blob,
            &request.remote,
            &request.actor,
            &AllowAll,
            tag_policy(request.move_tags),
        )
        .map_err(|error| failure(error, &request.remote, request.blob, None))
}

/// Purges the hub of `remote` and then the clone. A missing anchor is a warning on the standard
/// error stream ([`warn_anchor`]).
///
/// # Errors
///
/// A refusal or a failure before the hub holds the purge, and the failures of the fetch, the
/// statement, and the update (see the module documentation). A failure of the local purge after
/// the hub holds it is [`RemotePurgeDone::failure`].
pub fn purge_remote(
    request: &RemotePurgeRequest,
    apply: &RemotePurgeApply,
) -> Result<RemotePurgeDone, Error> {
    let repository = open(&request.repository)?;
    let remote = &request.remote;
    let config = named_remote(&repository, remote)?;
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(&apply.key))?;
    let signer = SshKeygen::new(&apply.key);
    let purged = repository
        .purge_remote(
            request.blob,
            remote,
            &hub,
            &apply.reason,
            &mut transport,
            &signer,
            &request.actor,
            &AllowAll,
            tag_policy(request.move_tags),
        )
        .map_err(|error| match error {
            RemotePurgeError::Fetch(error) => {
                fetch_error(error, remote, &config.address, &transport)
                    .in_context("the fetch before the purge failed, nothing of the purge was sent")
                    .into()
            }
            other => failure(
                other,
                remote,
                request.blob,
                Some((&config.address, &transport)),
            ),
        })?;
    warn_anchor(&purged.anchor, "the purge of the hub");
    let failure = purged
        .local
        .as_ref()
        .err()
        .map(|error| local_failure(error, &purged, request.blob));
    Ok(RemotePurgeDone { purged, failure })
}

/// The error of a purge that the hub holds while the clone has not followed: code 3, which has
/// precedence over 5 and 6 once the hub holds the purge. A refusal of the plan, or a failure
/// before the journal, also after a snapshot of the working copy, is finished by `purge BLOB
/// --apply`; a journal names its own way on (`--resume`), which the error says. A purge that was
/// made but not made durable is named as made.
#[must_use]
pub fn local_failure(
    error: &ApplyPurgeError,
    purged: &RemotePurged,
    blob: ObjectId,
) -> NetworkError {
    let way = if before_journal(error) {
        format!("; run `stemma purge {blob} --apply` once that is resolved")
    } else {
        String::new()
    };
    let state = if error.made() && !error.pending() {
        "this clone is purged, but not durably"
    } else {
        "this clone is not purged yet"
    };
    NetworkError::incomplete(format!(
        "the hub holds the purge as record entry {}, but {state}: {error}{way}",
        purged.receipt.number()
    ))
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

/// The code and the words of a failed `purge --remote`. A refusal of the plan before the fetch
/// keeps the words and the code of the local purge; a failure of the push keeps those of `push`
/// ([`push_failure`]), with words of its own for a purge that the hub holds and for a stale
/// update. `hub` is the address and the transport of the purge, `None` for the plan.
fn failure(
    error: RemotePurgeError,
    remote: &RemoteName,
    blob: ObjectId,
    hub: Option<(&RemoteAddress, &HttpTransport)>,
) -> Error {
    let message = error.to_string();
    match error {
        RemotePurgeError::Plan(inner) => Error::Purge(inner),
        RemotePurgeError::Planned { source, .. } => {
            NetworkError::of_kind(message, source.kind()).into()
        }
        RemotePurgeError::Push(PushError::Unrecorded { .. }) => NetworkError::incomplete(format!(
            "{message}; run `stemma fetch {remote}` and then `stemma purge {blob} --apply`"
        ))
        .into(),
        RemotePurgeError::Push(inner @ PushError::Stale { .. }) => NetworkError::refused(format!(
            "{message}: the hub moved since the fetch, and the purge statement is bound to the \
             old tip; run the command again to plan with the new state"
        ))
        .with_cause(of_push(&inner, remote))
        .into(),
        RemotePurgeError::Push(inner) => match hub {
            Some((address, transport)) => {
                let failed = push_failure(message, &inner, remote, address, transport)
                    .with_cause(of_push(&inner, remote));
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
        // The words, the hints, and the code of `submit`: a busy hub is 6, damage 5.
        RemotePurgeError::Statement(inner) => match hub {
            Some((address, transport)) => hub_error(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cause::tests::{commit, hash, stale_json, stale_push};

    /// A stale answer to the update of the purge names what the update sent, as for `push`.
    #[test]
    fn a_stale_purge_names_what_its_update_sent() {
        let origin = RemoteName::try_new("origin").unwrap();
        let blob: ObjectId = format!("b3:{}", "ef".repeat(32)).parse().unwrap();
        let (old, found) = (commit(1), commit(2));
        let (previous, entry) = (hash("ab"), hash("cd"));
        let error = failure(
            RemotePurgeError::Push(stale_push(old, previous, found, entry)),
            &origin,
            blob,
            None,
        );
        assert_eq!(error.code(), 1);
        assert!(
            error.to_string().contains("run the command again"),
            "{error}"
        );
        assert_eq!(
            error.failure_cause().unwrap().json(),
            stale_json(old, previous, found, entry)
        );
    }
}
