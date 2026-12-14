//! The command `push`, and the merge of a pull request of a hub (ADR-008, ADR-023, ADR-025,
//! ADR-026, STEMMA-317).
//!
//! `push REMOTE [REFERENCE]... [--delete REFERENCE]...` moves one or several references on the hub
//! under one signature: it creates a branch or a tag, moves a branch, also without a
//! fast-forward if the hub counts the actor as its write owner, and deletes a branch or a tag.
//! The core uploads what the hub lacks, signs the ref update, checks the receipt against the
//! pinned key, and only then moves the remote references with one entry `push`; the anchor of
//! the new tip of the log follows. An anchor that fails is a warning: the push has happened.
//!
//! The command does not read the references of the hub before the update to report a stale
//! state early (the open question of ADR-023): the hub answers a stale update with the state of
//! each stale reference (409), which is the same report one request later, and a read before it
//! would not keep another writer from moving in between. A read first would cost one request in
//! every push, also in one without new objects, which otherwise sends only the ref update.
//!
//! `pr merge` of a pull request whose opening names the repository of a hub lands it on `main`
//! of that hub through [`Repository::merge_gate_remote`], with its bounded repetition on
//! `Stale`; a pull request of this clone only keeps the local gate.
//!
//! Exit codes (chapter 12): 1 for a refusal before a ref update was sent (for `pr merge` after
//! the fetch of its attempt), for an upload that failed on the carrier, for a refusal of the hub
//! (403, with the typed reason, nothing written) and for a stale update (409, with a hint to
//! fetch); 3 if the hub may hold the push or holds it and the clone did not record it, which a
//! fetch settles, also when the clone failed on damage after the receipt or a gateway answered
//! the update with 502 and no error message of the protocol (it may have passed the update on); 5 for damage before it; 6 for a lock
//! that is held, a hub that is busy (503) or limits the requests (429), a gateway that fails
//! (502) before the update was sent, and a `main` on the hub that moved in every attempt of a
//! merge.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use clap::Args;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::object::CommitId;
use stemma_core::oplog::Entry;
use stemma_core::protocol::anchor::HeldAnchor;
use stemma_core::protocol::record::{Move, RecordEntry};
use stemma_core::protocol::{ErrorMessage, QualifiedName};
use stemma_core::refs::{BranchName, RefKind};
use stemma_core::remote::{RemoteAddress, RemoteName, RemoteRefName};
use stemma_core::repository::{
    AnchorFailure, LogAnchorError, PushError, PushTarget, Pushed, RemoteMerge, RemoteMergeError,
    Repository,
};
use stemma_core::signature::SshKeygen;
use stemma_core::AllowAll;
use stemma_remote::{HttpTransport, Status};

use super::network::{
    connect, count, fetch_error, hub_address, json_or_null, key_hint, parse_remote_name, renamed,
    renamed_to, unchanged, with_status, write_out, NetworkError,
};
use super::{actor, mask_controls, open, short_id, CliError, ACTOR_ENV};
use crate::op_log::{quote, JSON_SCHEMA};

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
fn busy(transport: &HttpTransport) -> bool {
    matches!(
        transport.last_status(),
        Some(Status::Busy(_) | Status::RateLimited(_))
    )
}

fn push_kind(error: &PushError) -> FailureKind {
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
pub(super) fn push_failure(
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
        PushError::Stale(_) => NetworkError::refused(format!(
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
fn receipt_moves(receipt: &RecordEntry) -> &[Move] {
    receipt.update().payload().moves()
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
pub(super) fn warn_anchor(anchor: &Result<HeldAnchor, AnchorFailure>, what: &str) {
    let Err(failure) = anchor else { return };
    eprintln!(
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
fn anchor_hint(failure: &AnchorFailure) -> &'static str {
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

fn anchor_json(anchor: Option<&Result<HeldAnchor, AnchorFailure>>) -> String {
    match anchor {
        None => "null".to_owned(),
        Some(Ok(_)) => "{\"held\":true,\"error\":null}".to_owned(),
        Some(Err(failure)) => format!(
            "{{\"held\":false,\"error\":{}}}",
            quote(&failure.to_string())
        ),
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

fn pushed_json(remote: &RemoteName, pushed: Option<&Pushed>) -> String {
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

/// Pushes references to a remote (ADR-023, ADR-025): one ref update under one signature, then
/// the entry `push` and the anchor of the log.
pub(super) fn push(args: PushArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let who = actor(args.actor)?;
    if args.references.is_empty() && args.delete.is_empty() {
        return Err(NetworkError::refused(
            "name at least one reference to push, or one to delete with `--delete`",
        )
        .into());
    }
    let repository = open(&args.repository)?;
    // The remote first, so that a name with a typo is named as such and not as a missing remote
    // reference.
    let config = super::statements::named_remote(&repository, &args.remote)?;
    let mut targets = Vec::new();
    for text in &args.references {
        targets.push(pushed_target(&repository, text)?);
    }
    for text in &args.delete {
        targets.extend(deleted_target(&repository, &args.remote, text)?);
    }
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(&args.key))?;
    let signer = SshKeygen::new(&args.key);
    let pushed = repository
        .push(
            &args.remote,
            &hub,
            &targets,
            &mut transport,
            &signer,
            &who,
            &AllowAll,
        )
        .map_err(|error| {
            push_failure(
                error.to_string(),
                &error,
                &args.remote,
                &config.address,
                &transport,
            )
        })?;
    let entry = pushed
        .as_ref()
        .and_then(|pushed| pushed.entry.as_ref())
        .map(Entry::number);
    if let Some(pushed) = &pushed {
        warn_anchor(&pushed.anchor, "the push");
    }
    let text = match (&pushed, args.json) {
        (_, true) => pushed_json(&args.remote, pushed.as_ref()),
        (Some(pushed), false) => pushed_text(&args.remote, pushed),
        (None, false) => format!(
            "Nothing to push to `{}`: its remote references have these values already, and \
             those to delete are gone.\n",
            args.remote
        ),
    };
    match &pushed {
        // The hub holds the push, but a fetch had moved the remote references, so no entry names
        // it here: a result that cannot be written is the only report of it.
        Some(pushed) if entry.is_none() => {
            match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
                Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
                    Err(NetworkError::incomplete(format!(
                        "the hub holds the push as record entry {}, but the result could not be \
                     written: {error}; `stemma fetch {}` shows the remote references",
                        pushed.receipt.number(),
                        args.remote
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

    fn code_and_text(error: &CliError) -> (ExitCode, String) {
        match error {
            CliError::Network(inner) => (inner.exit_code(), inner.to_string()),
            CliError::Review(inner) => (inner.exit_code(), inner.to_string()),
            other => panic!("unexpected error {other:?}"),
        }
    }

    fn pushed(error: PushError) -> (ExitCode, String) {
        let failure = push_failure(
            error.to_string(),
            &error,
            &origin(),
            &address(),
            &transport(),
        );
        (failure.exit_code(), failure.to_string())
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
        let (code, text) = pushed(PushError::Stale(stale));
        assert_eq!(code, ExitCode::from(1));
        assert!(text.contains("run `stemma fetch origin`"), "{text}");

        let (code, text) = pushed(PushError::HubKey(HubKeyError::NotPinned));
        assert_eq!(code, ExitCode::from(1));
        assert!(text.contains("stemma remote pin origin"), "{text}");

        let (code, text) = pushed(PushError::NoSuchRemote(origin()));
        assert_eq!(code, ExitCode::from(1));
        assert!(text.contains("add it with `remote add`"), "{text}");

        // A blocked key and an exceeded bound are refusals with their reason and no advice to
        // sign in again or to retry (STEMMA-354).
        let (code, text) = pushed(PushError::Refused(ErrorMessage::KeyBlocked));
        assert_eq!(code, ExitCode::from(1));
        assert!(text.contains("ask the operator of the hub"), "{text}");
        assert!(!text.contains("--sign-in"), "{text}");
        let (code, text) = pushed(PushError::Refused(ErrorMessage::TooLarge {
            bound: Bound::Quota,
            limit: 1024,
        }));
        assert_eq!(code, ExitCode::from(1));
        assert!(
            text.contains("quota of the repository") && text.contains("1024 bytes"),
            "{text}"
        );

        // The hub may hold the push: code 3, and the fetch that settles it.
        let (code, text) = pushed(no_answer());
        assert_eq!(code, ExitCode::from(3));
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
