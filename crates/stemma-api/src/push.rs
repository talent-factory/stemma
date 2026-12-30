//! `push`: moves branches and tags on the hub of a remote under one signature (ADR-008, ADR-023,
//! ADR-025, ADR-026, STEMMA-309).
//!
//! `push REMOTE [REFERENCE]... [--delete REFERENCE]...` moves one or several references on the hub
//! under one signature: it creates a branch or a tag, moves a branch, also without a
//! fast-forward if the hub counts the actor as its write owner, and deletes a branch or a tag.
//! The core uploads what the hub lacks, signs the ref update, checks the receipt against the
//! pinned key, and only then moves the remote references with one entry `push`; the anchor of
//! the new tip of the log follows. An anchor that fails is a warning on the standard error
//! stream: the push has happened.
//!
//! The operation does not read the references of the hub before the update to report a stale
//! state early (the open question of ADR-023): the hub answers a stale update with the state of
//! each stale reference (409), which is the same report one request later, and a read before it
//! would not keep another writer from moving in between.
//!
//! Exit codes (chapter 12): 1 for a refusal before a ref update was sent, for an upload that
//! failed on the carrier, for a refusal of the hub (403, with the typed reason, nothing written)
//! and for a stale update (409, with a hint to fetch); 3 if the hub may hold the push or holds it
//! and the clone did not record it, which a fetch settles, also when the clone failed on damage
//! after the receipt or a gateway answered the update with 502 and no error message of the
//! protocol (it may have passed the update on); 5 for damage before it; 6 for a lock that is
//! held, a hub that is busy (503) or limits the requests (429), and a gateway that fails (502)
//! before the update was sent.

use std::io::{self, Write};
use std::path::PathBuf;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::object::CommitId;
use stemma_core::oplog::Entry;
use stemma_core::protocol::anchor::HeldAnchor;
use stemma_core::protocol::record::{Move, RecordEntry};
use stemma_core::protocol::{ErrorMessage, QualifiedName};
use stemma_core::refs::{BranchName, RefKind};
use stemma_core::remote::{RemoteAddress, RemoteName, RemoteRefName};
use stemma_core::repository::{
    AnchorFailure, LogAnchorError, PushError, PushTarget, Pushed, Repository,
};
use stemma_core::signature::SshKeygen;
use stemma_core::{Actor, AllowAll};
use stemma_remote::{HttpTransport, Status};

use crate::cause::of_push;
use crate::json::{json_or_null, quote, JSON_SCHEMA};
use crate::mask_controls;
use crate::network::{
    connect, hub_address, key_hint, renamed, renamed_to, unchanged, with_status, NetworkError,
};
use crate::statements::named_remote;
use crate::{open, Error};

/// The arguments of `push`.
#[derive(Debug, Clone)]
pub struct PushRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file that signs the ref update, the anchor, and a sign-in.
    pub key: PathBuf,
    /// The name of the remote.
    pub remote: RemoteName,
    /// The references to push at their value in this clone: `heads/NAME`, `tags/NAME`, or a
    /// NAME that only a branch or only a tag has.
    pub references: Vec<String>,
    /// The references to delete on the hub, named as above by the remote references.
    pub delete: Vec<String>,
}

/// What `push` did.
#[derive(Debug)]
pub struct PushedTo {
    /// The remote.
    pub remote: RemoteName,
    /// The receipt, the upload, the entry, and the anchor, or `None` if there was nothing to
    /// push: the remote references have these values already, and those to delete are gone.
    pub pushed: Option<Pushed>,
}

/// Pushes references to a remote (ADR-023, ADR-025): one ref update under one signature, then
/// the entry `push` and the anchor of the log. A missing anchor is warned about on the standard
/// error stream ([`warn_anchor`]).
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`]; the latter with code 3 if the hub may hold the push
/// or holds it and the clone did not record it ([`push_failure`]).
pub fn push(request: &PushRequest) -> Result<PushedTo, Error> {
    if request.references.is_empty() && request.delete.is_empty() {
        return Err(NetworkError::refused(
            "name at least one reference to push, or one to delete with `--delete`",
        )
        .into());
    }
    let repository = open(&request.repository)?;
    // The remote first, so that a name with a typo is named as such and not as a missing remote
    // reference.
    let config = named_remote(&repository, &request.remote)?;
    let mut targets = Vec::new();
    for text in &request.references {
        targets.push(pushed_target(&repository, text)?);
    }
    for text in &request.delete {
        targets.extend(deleted_target(&repository, &request.remote, text)?);
    }
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(&request.key))?;
    let signer = SshKeygen::new(&request.key);
    let pushed = repository
        .push(
            &request.remote,
            &hub,
            &targets,
            &mut transport,
            &signer,
            &request.actor,
            &AllowAll,
        )
        .map_err(|error| {
            push_failure(
                error.to_string(),
                &error,
                &request.remote,
                &config.address,
                &transport,
            )
            .with_cause(of_push(&error, &request.remote))
        })?;
    if let Some(pushed) = &pushed {
        warn_anchor(&pushed.anchor, "the push");
    }
    Ok(PushedTo {
        remote: request.remote.clone(),
        pushed,
    })
}

impl PushedTo {
    /// The number of the entry `push`, if one names the push: a fetch that moved the remote
    /// references in between leaves none.
    #[must_use]
    pub fn entry(&self) -> Option<u64> {
        self.pushed
            .as_ref()
            .and_then(|pushed| pushed.entry.as_ref())
            .map(Entry::number)
    }

    /// One JSON object and a newline (ADR-018); see [`pushed_json`].
    #[must_use]
    pub fn json(&self) -> String {
        pushed_json(&self.remote, self.pushed.as_ref())
    }
}

/// The reference that `text` names: its kind if it begins with `heads/` or `tags/`, and the name.
fn split(text: &str) -> Result<(Option<RefKind>, BranchName), NetworkError> {
    let (kind, name) = if let Some(name) = text.strip_prefix("heads/") {
        (Some(RefKind::Branch), name)
    } else if let Some(name) = text.strip_prefix("tags/") {
        (Some(RefKind::Tag), name)
    } else {
        (None, text)
    };
    let name = BranchName::try_new(name).map_err(|error| {
        NetworkError::refused(format!(
            "`{}` names no reference: {error}; nothing was sent",
            mask_controls(text)
        ))
    })?;
    Ok((kind, name))
}

/// The one kind of which `branch` and `tag` say that it exists, or the error for none and for
/// both.
fn one_kind(
    text: &str,
    branch: bool,
    tag: bool,
    none: impl FnOnce() -> String,
) -> Result<RefKind, NetworkError> {
    match (branch, tag) {
        (true, false) => Ok(RefKind::Branch),
        (false, true) => Ok(RefKind::Tag),
        (false, false) => Err(NetworkError::refused(none())),
        (true, true) => Err(NetworkError::refused(format!(
            "`{0}` is a branch and a tag: write `heads/{0}` or `tags/{0}`; nothing was sent",
            mask_controls(text)
        ))),
    }
}

fn refs_error(error: impl std::fmt::Display + Classify) -> NetworkError {
    NetworkError::of_kind(error.to_string(), error.kind())
}

/// The move of a reference of this clone to its value here.
fn pushed_target(repository: &Repository, text: &str) -> Result<PushTarget, NetworkError> {
    let (kind, name) = split(text)?;
    let refs = repository.refs();
    // Only the kind that is named is read, so that a damaged reference of the other kind does
    // not stop the push.
    let read = |kind: RefKind| {
        if kind == RefKind::Tag {
            refs.tag(&name)
        } else {
            refs.branch(&name)
        }
        .map_err(refs_error)
    };
    let (kind, value) = match kind {
        Some(kind) => (kind, read(kind)?),
        None => {
            let branch = read(RefKind::Branch)?;
            let tag = read(RefKind::Tag)?;
            let kind = one_kind(text, branch.is_some(), tag.is_some(), || {
                format!(
                    "there is no branch and no tag `{}` in this clone; nothing was sent",
                    mask_controls(text)
                )
            })?;
            (kind, if kind == RefKind::Tag { tag } else { branch })
        }
    };
    let qualified = QualifiedName::new(kind, name);
    let commit = value.ok_or_else(|| {
        NetworkError::refused(format!(
            "this clone has no `{qualified}` to push; `--delete {qualified}` deletes it on the \
             hub; nothing was sent"
        ))
    })?;
    Ok(PushTarget::new(qualified, Some(commit)))
}

/// The deletion of a reference that a remote reference of `remote` names, or `None` if no remote
/// reference of `remote` has the name: by the last state that this clone saw, the hub has no
/// such reference, so the deletion is done already and a repeated push sends nothing for it.
fn deleted_target(
    repository: &Repository,
    remote: &RemoteName,
    text: &str,
) -> Result<Option<PushTarget>, NetworkError> {
    let (kind, name) = split(text)?;
    let remote_ref = |kind: RefKind| {
        let reference = RemoteRefName {
            remote: remote.clone(),
            kind,
            name: name.clone(),
        };
        repository
            .refs()
            .remote_ref(&reference)
            .map(|value| value.is_some())
            .map_err(refs_error)
    };
    let kind = match kind {
        Some(kind) if remote_ref(kind)? => kind,
        Some(_) => return Ok(None),
        None => {
            let (branch, tag) = (remote_ref(RefKind::Branch)?, remote_ref(RefKind::Tag)?);
            if !branch && !tag {
                return Ok(None);
            }
            one_kind(text, branch, tag, String::new)?
        }
    };
    Ok(Some(PushTarget::new(QualifiedName::new(kind, name), None)))
}

/// Whether the last answer said that the hub is busy or limits the requests: the hub did not
/// take the request, and a later call can succeed.
#[must_use]
pub fn busy(transport: &HttpTransport) -> bool {
    matches!(
        transport.last_status(),
        Some(Status::Busy(_) | Status::RateLimited(_))
    )
}

/// The kind of a failed push: the kind of the failure of the store, the references, the log,
/// or the configuration of the remote that it wraps.
#[must_use]
pub fn push_kind(error: &PushError) -> FailureKind {
    match error {
        PushError::Refs(inner) => inner.kind(),
        PushError::Update(inner) => inner.kind(),
        PushError::Remote(inner) => inner.kind(),
        PushError::Objects(inner) => inner
            .store_error()
            .map_or(FailureKind::Other, Classify::kind),
        PushError::Unrecorded { source, .. } => push_kind(source),
        PushError::Unfollowed(inner) => inner.kind(),
        _ => FailureKind::Other,
    }
}

/// The exit code and the words of a failed push, with `message` as its first words: the
/// message of the push itself, or of the merge that pushed.
#[must_use]
pub fn push_failure(
    message: String,
    error: &PushError,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    match error {
        // The hub took the update, and the clone did not record it.
        PushError::Unrecorded { .. } => NetworkError::incomplete(message),
        // A busy hub answers before it reads the update.
        _ if error.outcome_unknown() && busy(transport) => NetworkError::of_kind(
            format!(
                "{message}; the hub is busy, a later call can succeed, and `stemma fetch \
                 {remote}` says whether the hub holds the push"
            ),
            FailureKind::Locked,
        ),
        _ if error.outcome_unknown() => {
            NetworkError::incomplete(format!("{message}; run `stemma fetch {remote}`"))
        }
        PushError::Stale { .. } => NetworkError::refused(format!(
            "{message}: run `stemma fetch {remote}`, look at the remote references, and push \
             again what still holds"
        )),
        PushError::HubKey(inner) => {
            NetworkError::refused(format!("{message}{}", key_hint(inner, remote)))
        }
        PushError::NoSuchRemote(_) => {
            NetworkError::refused(format!("{message}; add it with `remote add`"))
        }
        // The rename of a repository (STEMMA-329).
        PushError::Refused(answer) => match renamed_to(answer, address) {
            Some(new) => renamed(message, unchanged(remote, &new, "nothing was pushed")),
            None => with_status(message, push_kind(error), transport),
        },
        _ => with_status(message, push_kind(error), transport),
    }
}

/// The moves of a receipt: the name, the old commit, and the new commit.
#[must_use]
pub fn receipt_moves(receipt: &RecordEntry) -> &[Move] {
    receipt.update().payload().moves()
}

fn moves_json(receipt: &RecordEntry) -> String {
    let moves: Vec<String> = receipt_moves(receipt)
        .iter()
        .map(|moved| {
            let side = |commit: Option<CommitId>| json_or_null(commit.map(|c| c.to_string()));
            format!(
                "{{\"name\":{},\"old\":{},\"new\":{}}}",
                quote(&moved.name().to_string()),
                side(moved.old_commit()),
                side(moved.new_commit())
            )
        })
        .collect();
    format!("[{}]", moves.join(","))
}

/// The warning of an anchor that is missing after a push or a merge that happened (ADR-026).
pub fn warn_anchor(anchor: &Result<HeldAnchor, AnchorFailure>, what: &str) {
    let Err(failure) = anchor else { return };
    // A warning that cannot be written is dropped on purpose: `eprintln!` would panic on a closed
    // stderr, after the hub already holds the push and before its result is written.
    let _ = writeln!(
        io::stderr(),
        "stemma: warning: {what} happened, but the anchor of the log is missing: {failure}; {}",
        anchor_hint(failure)
    );
}

/// What to do about a missing anchor. A confirmation that does not hold (a contradiction, a key
/// that is not the pinned one, an older entry) is a fault of what the hub answered, the signal
/// that anchors exist for. A failure of the log, its ID, or a kept confirmation of the clone
/// comes back with every push until it is mended. A blocked key comes back with every request
/// until the operator lifts the block (STEMMA-354). Any other failure passes with the next push,
/// which sends the anchor of its own tip.
pub fn anchor_hint(failure: &AnchorFailure) -> &'static str {
    if let AnchorFailure::Refused(ErrorMessage::KeyBlocked) = failure {
        return "the hub has blocked the key: ask the operator of the hub before the next push";
    }
    let (AnchorFailure::Log(error) | AnchorFailure::NotKept(error)) = failure else {
        return "the next push sends the anchor of its own tip";
    };
    match **error {
        LogAnchorError::Confirmation(_)
        | LogAnchorError::NotConfirmed
        | LogAnchorError::Older { .. } => {
            "the confirmation of the hub does not hold: do not trust the hub until `stemma op \
             verify` and a fetch agree"
        }
        LogAnchorError::Refs(_)
        | LogAnchorError::OpLog(_)
        | LogAnchorError::Io { .. }
        | LogAnchorError::Format(_)
        | LogAnchorError::LogIdDamaged { .. }
        | LogAnchorError::LogIdMissing { .. }
        | LogAnchorError::ConfirmationDamaged { .. }
        | LogAnchorError::Diverged(_) => {
            "the clone failed, not the hub: `stemma op verify` checks the log"
        }
        _ => "the next push sends the anchor of its own tip",
    }
}

/// The anchor after a move of a hub: `null` for none sent, otherwise `held` and `error`.
pub(crate) fn anchor_json(anchor: Option<&Result<HeldAnchor, AnchorFailure>>) -> String {
    match anchor {
        None => "null".to_owned(),
        Some(Ok(_)) => "{\"held\":true,\"error\":null}".to_owned(),
        Some(Err(failure)) => format!(
            "{{\"held\":false,\"error\":{}}}",
            quote(&failure.to_string())
        ),
    }
}

/// The push as one JSON object and a newline (ADR-018): `remote`, `pushed`, `record_entry`,
/// `entry`, `commits`, `objects`, `references` (the moves of the receipt), and `anchor`. A push
/// that had nothing to send has `pushed` false and the other fields empty.
#[must_use]
pub fn pushed_json(remote: &RemoteName, pushed: Option<&Pushed>) -> String {
    let Some(pushed) = pushed else {
        return format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"pushed\":false,\"record_entry\":null,\
             \"entry\":null,\"commits\":0,\"objects\":0,\"references\":[],\"anchor\":null}}\n",
            quote(remote.as_str())
        );
    };
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"pushed\":true,\"record_entry\":{},\
         \"entry\":{},\"commits\":{},\"objects\":{},\"references\":{},\"anchor\":{}}}\n",
        quote(remote.as_str()),
        pushed.receipt.number(),
        pushed
            .entry
            .as_ref()
            .map_or_else(|| "null".to_owned(), |entry| entry.number().to_string()),
        pushed.uploaded.sent.commits,
        pushed.uploaded.sent.objects,
        moves_json(&pushed.receipt),
        anchor_json(Some(&pushed.anchor))
    )
}

#[cfg(test)]
mod tests {
    use stemma_core::protocol::record::{Stale, StaleReference};
    use stemma_core::protocol::Bound;
    use stemma_core::remote::HubKeyError;
    use stemma_core::repository::RemoteSetup;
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

    fn pushed(error: PushError) -> (u8, String) {
        let failure = push_failure(
            error.to_string(),
            &error,
            &origin(),
            &address(),
            &transport(),
        );
        (failure.code(), failure.to_string())
    }

    fn no_answer() -> PushError {
        PushError::Transport(TransportError::NoAnswer {
            detail: "the connection closed".to_owned(),
        })
    }

    #[test]
    fn each_failure_of_a_push_has_its_exit_code_and_its_next_step() {
        let name: QualifiedName = "heads/feat".parse().unwrap();
        let stale = Stale::try_new(vec![StaleReference {
            name,
            entry: None,
            commit: None,
        }])
        .unwrap();
        let (code, text) = pushed(PushError::Stale {
            stale,
            sent: Vec::new(),
        });
        assert_eq!(code, 1);
        assert!(text.contains("run `stemma fetch origin`"), "{text}");

        let (code, text) = pushed(PushError::HubKey(HubKeyError::NotPinned));
        assert_eq!(code, 1);
        assert!(text.contains("stemma remote pin origin"), "{text}");

        let (code, text) = pushed(PushError::NoSuchRemote(origin()));
        assert_eq!(code, 1);
        assert!(text.contains("add it with `remote add`"), "{text}");

        // A blocked key and an exceeded bound are refusals with their reason and no advice to
        // sign in again or to retry (STEMMA-354).
        let (code, text) = pushed(PushError::Refused(ErrorMessage::KeyBlocked));
        assert_eq!(code, 1);
        assert!(text.contains("ask the operator of the hub"), "{text}");
        assert!(!text.contains("--sign-in"), "{text}");
        let (code, text) = pushed(PushError::Refused(ErrorMessage::TooLarge {
            bound: Bound::Quota,
            limit: 1024,
        }));
        assert_eq!(code, 1);
        assert!(
            text.contains("quota of the repository") && text.contains("1024 bytes"),
            "{text}"
        );

        // The hub may hold the push: code 3, and the fetch that settles it.
        let (code, text) = pushed(no_answer());
        assert_eq!(code, 3);
        assert!(
            text.contains("is not known") && text.contains("stemma fetch origin"),
            "{text}"
        );
    }

    #[test]
    fn the_hint_of_a_missing_anchor_tells_the_hub_from_the_clone() {
        let hub = anchor_hint(&AnchorFailure::NotKept(Box::new(
            LogAnchorError::NotConfirmed,
        )));
        assert!(hub.contains("do not trust the hub"), "{hub}");
        let clone = anchor_hint(&AnchorFailure::Log(Box::new(LogAnchorError::Unchained)));
        assert!(clone.contains("next push"), "{clone}");
        let carrier = anchor_hint(&AnchorFailure::Transport(TransportError::NoAnswer {
            detail: "gone".to_owned(),
        }));
        assert!(carrier.contains("next push"), "{carrier}");
        // A blocked key does not pass with the next push (STEMMA-354).
        let blocked = anchor_hint(&AnchorFailure::Refused(ErrorMessage::KeyBlocked));
        assert!(blocked.contains("ask the operator"), "{blocked}");
    }
}
