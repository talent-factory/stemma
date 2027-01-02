//! The network operations: `remote`, `clone`, and `fetch`, and the wiring of the HTTP client of
//! `stemma-remote` to the core that every operation on a hub shares (ADR-022, ADR-023, ADR-026,
//! ADR-028, amended by ADR-034).
//!
//! The core reads the list of references, pins and checks the key of the hub, writes the entries,
//! and moves the remote references; this module makes the transport from the configuration of the
//! remote, signs in where the remote asks for it, and maps every failure to its code.
//!
//! Exit codes (chapter 12, ADR-023): 1 for a refusal of the hub or of the core and for a hub that
//! gives no answer of the protocol with another status, 3 if an entry is written or a clone is
//! made and the rest could not finish, 5 for damage, and 6 for a lock that is held and for a hub
//! that is busy (503), limits the requests (429), or fails as a gateway (502): a later call can
//! succeed. A key of the hub that changed, a redirect, and a repository that the hub does not
//! serve are reported as such.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::oplog::Entry;
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::ErrorMessage;
use stemma_core::receive::FetchJournalError;
use stemma_core::refs::{BranchName, RefKind};
use stemma_core::remote::{HubKeyError, RemoteAddress, RemoteConfig, RemoteName};
use stemma_core::remote::{RemoteRef, RemoteRefName};
use stemma_core::repository::{
    broke_off, read_ref_list, AddedRemote, Changes, CloneError, FetchError, Fetched, InitError,
    InitOptions, PinError, RemoteConfigError, RemoteSetup, RemovedRemote, Repository, Revision,
    SwitchTarget, UnjudgedPurge,
};
use stemma_core::signature::{KeyFingerprint, PublicKey, SshKeygen};
use stemma_core::transport::{sign_in, SignInError, TransportError};
use stemma_core::{Actor, AllowAll};
use stemma_remote::{HttpTransport, Status, Timeouts};

use crate::cause::{of_fetch, of_pin, of_remote_config};
use crate::json::{json_or_null, quote, JSON_SCHEMA};
use crate::progress::{Observed, Progress, Silent};
use crate::review::not_flushed;
use crate::Cause;
use crate::{open, short_id, Error};

/// Why an operation of the network fails: the message, and the exit code that it ends with.
#[derive(Debug, Clone)]
pub struct NetworkError {
    message: String,
    code: u8,
    /// Boxed, so that the error stays small.
    cause: Option<Box<Cause>>,
    /// The limit of the hub that answered with 429, for a failure of code 6 (ADR-038,
    /// decision 8).
    hub_limit: Option<HubLimit>,
}

/// A hub limited the requests and answered 429 (ADR-023, ADR-038, decision 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubLimit {
    /// The seconds of `Retry-After` as the hub gave them, `None` if it gave no number of seconds.
    pub retry_after: Option<u64>,
}

impl NetworkError {
    /// A refusal: code 1.
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 1,
            cause: None,
            hub_limit: None,
        }
    }

    /// A failure of the given kind: code 5 for damage, 6 for a held lock, 1 otherwise.
    pub fn of_kind(message: impl Into<String>, kind: FailureKind) -> Self {
        Self {
            message: message.into(),
            code: crate::by_kind(kind),
            cause: None,
            hub_limit: None,
        }
    }

    /// The error with `context` before its message, and its code.
    #[must_use]
    pub fn in_context(self, context: &str) -> Self {
        Self {
            message: format!("{context}: {}", self.message),
            ..self
        }
    }

    /// An operation that has done its work but could not finish: code 3.
    pub fn incomplete(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 3,
            cause: None,
            hub_limit: None,
        }
    }

    /// The exit code of the failure.
    #[must_use]
    pub fn code(&self) -> u8 {
        self.code
    }

    /// The same failure with the given cause (ADR-039, decision 3), or without one for `None`.
    /// A cause is kept only with the code of its kind: a failure that ends with another code,
    /// such as 3 after a pointer moved, has none.
    #[must_use]
    pub(crate) fn with_cause(self, cause: Option<Cause>) -> Self {
        Self {
            cause: cause
                .filter(|cause| cause.code() == self.code)
                .map(Box::new),
            ..self
        }
    }

    /// The same failure as the answer to a 429 of a hub, with the seconds of its `Retry-After`
    /// (ADR-038, decision 8).
    #[must_use]
    pub(crate) fn with_hub_limit(self, retry_after: Option<u64>) -> Self {
        Self {
            hub_limit: Some(HubLimit { retry_after }),
            ..self
        }
    }

    /// The limit of the hub, if the failure is code 6 after a 429 (ADR-038, decision 8).
    #[must_use]
    pub fn hub_limit(&self) -> Option<&HubLimit> {
        self.hub_limit.as_ref().filter(|_| self.code == 6)
    }

    /// The cause of the failure, if it has one (ADR-039, decision 3).
    #[must_use]
    pub fn failure_cause(&self) -> Option<&Cause> {
        self.cause.as_deref()
    }

    /// The same failure with another message and the same exit code, for a command that
    /// reports it as part of another one (STEMMA-312).
    #[must_use]
    pub fn reworded(self, message: impl FnOnce(&str) -> String) -> Self {
        Self {
            message: message(&self.message),
            ..self
        }
    }
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The address of the hub that `address` lies on: the address without its last two components,
/// the namespace and the repository (ADR-026, ADR-027). A sign-in names it.
pub fn hub_of(address: &RemoteAddress) -> Option<String> {
    let text = address.as_str();
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|scheme| text.strip_prefix(scheme))?;
    let mut parts = rest.rsplitn(3, '/');
    let (_repository, _namespace, host) = (parts.next()?, parts.next()?, parts.next()?);
    if host.is_empty() {
        return None;
    }
    Some(text[..text.len() - rest.len() + host.len()].to_owned())
}

/// A transport to the repository of `config`, signed in if the configuration asks for it.
pub fn connect(config: &RemoteConfig, key: Option<&Path>) -> Result<HttpTransport, NetworkError> {
    connect_noting(config, key, "; nothing was written").map_err(|unconnected| unconnected.error)
}

/// Why [`connect_noting`] did not connect: the error, and whether the hub could not be reached
/// for the sign-in, or its answer broke off, so that a later call can succeed.
pub struct Unconnected {
    pub error: NetworkError,
    pub unreachable: bool,
}

impl From<NetworkError> for Unconnected {
    fn from(error: NetworkError) -> Self {
        Self {
            error,
            unreachable: false,
        }
    }
}

/// [`connect`] with `note` after the message of a failure that the remote or the hub causes:
/// what the failure leaves behind. A command that wrote an entry before it connects says so
/// itself (STEMMA-312).
pub fn connect_noting(
    config: &RemoteConfig,
    key: Option<&Path>,
    note: &str,
) -> Result<HttpTransport, Unconnected> {
    connect_as(config, key, note, config.sign_in)
}

/// [`connect`] that signs in with `key` whether or not the remote asks for a sign-in, for a
/// request that only a reader with a right may make, such as a visibility statement.
pub fn connect_signed_in(
    config: &RemoteConfig,
    key: &Path,
    note: &str,
) -> Result<HttpTransport, Unconnected> {
    connect_as(config, Some(key), note, true)
}

/// Opens the transport of the remote and signs in if `sign_in_now` says so.
pub fn connect_as(
    config: &RemoteConfig,
    key: Option<&Path>,
    note: &str,
    sign_in_now: bool,
) -> Result<HttpTransport, Unconnected> {
    let mut transport = HttpTransport::new(config, Timeouts::DEFAULT)
        .map_err(|error| NetworkError::refused(format!("{error}{note}")))?;
    if sign_in_now {
        let key = key.ok_or_else(|| {
            NetworkError::refused(format!(
                "the remote asks for a sign-in: pass `--key KEY_FILE`{note}"
            ))
        })?;
        let public = read_public_key(key)?;
        let hub = hub_of(&config.address).ok_or_else(|| {
            NetworkError::refused(format!(
                "the address `{}` of the remote names no namespace and repository, so the hub \
                 to sign in to is not known{note}",
                config.address
            ))
        })?;
        let called = HubAddress::try_new(hub.clone()).map_err(|error| {
            NetworkError::refused(format!("the address of the hub `{hub}`: {error}"))
        })?;
        if let Err(error) = sign_in(&mut transport, &called, &public, &SshKeygen::new(key)) {
            let unreachable = match &error {
                SignInError::Transport(TransportError::Carrier(_))
                | SignInError::Token(TransportError::Carrier(_)) => true,
                SignInError::Body(body) => broke_off(body),
                _ => false,
            };
            let message = format!("the sign-in failed: {error}{note}");
            // A 401 that answers the sign-in itself is not a remote that lacks one. To the signed
            // challenge it is a refused sign-in (ADR-024), and a new one can succeed, as a busy
            // hub's later call can: code 6. A 401 to the request for a challenge, which carries
            // no key, is not an answer of the protocol, and a new call meets it again.
            let error = match (&error, transport.last_status()) {
                (SignInError::Token(_), Some(Status::SignInNeeded)) => NetworkError::of_kind(
                    format!(
                        "{message}; the hub refused the sign-in, and a new sign-in can succeed"
                    ),
                    FailureKind::Locked,
                ),
                (_, Some(Status::SignInNeeded)) => NetworkError::refused(format!(
                    "{message}; the hub refused the request for a challenge, before a key was sent"
                )),
                _ => with_status(message, FailureKind::Other, &transport),
            };
            return Err(Unconnected { error, unreachable });
        }
    }
    Ok(transport)
}

/// The address of the hub of the remote `config` (ADR-026): what a ref update and an anchor name,
/// and what a sign-in is made to.
pub fn hub_address(config: &RemoteConfig) -> Result<HubAddress, NetworkError> {
    let hub = hub_of(&config.address).ok_or_else(|| {
        NetworkError::refused(format!(
            "the address `{}` of the remote names no namespace and repository, so its hub is not \
             known; nothing was sent",
            config.address
        ))
    })?;
    HubAddress::try_new(hub.clone()).map_err(|error| {
        NetworkError::refused(format!(
            "the address of the hub `{hub}`: {error}; nothing was sent"
        ))
    })
}

/// The public key of a key file: the file itself if it holds a public key, and otherwise the
/// file with `.pub` appended.
pub fn read_public_key(key: &Path) -> Result<PublicKey, NetworkError> {
    let read = |path: &Path| {
        std::fs::read_to_string(path).map_err(|error| {
            NetworkError::refused(format!(
                "cannot read the key file {}: {error}",
                path.display()
            ))
        })
    };
    let text = read(key)?;
    let first = match PublicKey::from_openssh(text.trim()) {
        Ok(public) => return Ok(public),
        Err(error) => error,
    };
    // The file holds no public key, so it is the private key, and its public key lies beside it.
    let mut public = key.as_os_str().to_owned();
    public.push(".pub");
    let public = PathBuf::from(public);
    let text = std::fs::read_to_string(&public).map_err(|error| {
        NetworkError::refused(format!(
            "the key file {} holds no public key ({first}), and {} cannot be read: {error}",
            key.display(),
            public.display()
        ))
    })?;
    PublicKey::from_openssh(text.trim()).map_err(|error| {
        NetworkError::refused(format!(
            "the key file {} holds no public key ({first}), and {} is none either: {error}",
            key.display(),
            public.display()
        ))
    })
}

/// The error of a command that spoke to a hub, with what the status of the last answer adds: a
/// busy hub, a limit on requests, a hub that fails as a gateway (502), and a token that the hub
/// no longer accepts are code 6, a redirect is named with its new address, and a repository that
/// the hub does not serve and a missing sign-in are said as such (ADR-023, ADR-024). A 404 is
/// read as a missing repository, as its body `not-readable` or a body that cannot be read says. A
/// caller that can meet the other bodies of a 404 reports them before: `renamed` ([`renamed_to`])
/// and `unknown-want` ([`fetch_error`]).
pub fn with_status(message: String, kind: FailureKind, transport: &HttpTransport) -> NetworkError {
    // The message of the transport names the status, the wait, and the new address already.
    match transport.last_status() {
        Some(status @ (Status::Busy(_) | Status::RateLimited(_) | Status::BadGateway))
            if kind == FailureKind::Other =>
        {
            let mut error = NetworkError::of_kind(
                format!("{message}; a later call can succeed"),
                FailureKind::Locked,
            );
            if let Status::RateLimited(wait) = status {
                error = error.with_hub_limit(wait.map(|wait| wait.as_secs()));
            }
            error
        }
        Some(Status::Redirect(..)) => {
            NetworkError::refused(format!("{message}; check the address of the remote"))
        }
        Some(Status::NotFound) => NetworkError::refused(format!(
            "{message}; the repository does not exist or may not be read with this sign-in"
        )),
        // A transport that holds a token signed in, so the hub no longer accepts that token. A
        // new call signs in again: code 6, unless the command already failed in another way.
        Some(Status::SignInNeeded) if transport.holds_token() => NetworkError::of_kind(
            format!(
                "{message}; the hub no longer accepts the token of the sign-in, and a new call \
                 signs in again"
            ),
            if kind == FailureKind::Other {
                FailureKind::Locked
            } else {
                kind
            },
        ),
        Some(Status::SignInNeeded) => NetworkError::refused(format!(
            "{message}; the hub asks for a sign-in: add the remote with `--sign-in` and pass \
             `--key KEY_FILE`"
        )),
        _ => NetworkError::of_kind(message, kind),
    }
}

// The rename of a repository (ADR-027, STEMMA-329).
/// The new address of a repository that the hub answered as renamed (ADR-027), if `answer` says
/// so: the hub of `address` with the new name, or the new name alone if the address names no hub.
/// The old name answers 404 with the error `renamed`; the advice of a rename replaces the text of
/// a repository that the hub does not serve.
pub fn renamed_to(answer: &ErrorMessage, address: &RemoteAddress) -> Option<String> {
    let ErrorMessage::Renamed(path) = answer else {
        return None;
    };
    Some(match hub_of(address) {
        Some(hub) => format!("{hub}/{path}"),
        None => path.to_string(),
    })
}

/// [`renamed_to`] for the error of a fetch or of a reading of the reference list.
pub fn renamed_address(error: &FetchError, address: &RemoteAddress) -> Option<String> {
    match error {
        FetchError::Refused(answer) => renamed_to(answer, address),
        _ => None,
    }
}

/// The refusal of a fetch whose `want` no branch and no tag of the hub reaches (ADR-023): the
/// hub answers 404 with the error `unknown-want`, which is no missing repository. A reference
/// that moved after the list was read leads there, so a new call, which reads the list again,
/// can succeed: code 6, as for a busy hub. `None` for every other error.
pub fn unknown_want(error: &FetchError) -> Option<NetworkError> {
    let FetchError::Refused(ErrorMessage::UnknownWant(_)) = error else {
        return None;
    };
    Some(NetworkError::of_kind(
        format!(
            "{error}; a reference of the hub may have moved since its list was read, and a \
             new call reads it again"
        ),
        FailureKind::Locked,
    ))
}

/// The refusal of a command whose hub answered that the repository was renamed: the message with
/// `advice`, which names the new address. The client changes no configuration on its own.
pub fn renamed(message: impl fmt::Display, advice: impl fmt::Display) -> NetworkError {
    NetworkError::refused(format!("{message}; {advice}"))
}

/// The command that pins the new key of a hub that changed its key.
pub fn key_hint(error: &HubKeyError, remote: &RemoteName) -> String {
    match error {
        HubKeyError::Changed { offered, .. } => {
            format!("; then run `stemma remote pin {remote} --expect-key {offered}`")
        }
        HubKeyError::NotPinned => format!(
            "; compare the fingerprint of the key of the hub on a second channel and run \
             `stemma remote pin {remote} --expect-key FINGERPRINT`"
        ),
        _ => String::new(),
    }
}

/// `1 remote reference`, `2 remote references`.
pub fn count(number: usize, noun: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{plural}")
}

/// The fingerprint of the pinned key of the hub of a remote, if one is pinned.
#[must_use]
pub fn fingerprint_of(config: &RemoteConfig) -> Option<KeyFingerprint> {
    config.hub_key.as_ref().map(PublicKey::fingerprint)
}

/// The failure of a change of the configuration of a remote: code 3 once its entry or file is
/// written, the hint to pin a changed key of the hub, and the kind of the failure otherwise.
pub fn remote_config_error(error: RemoteConfigError, remote: &RemoteName) -> NetworkError {
    let cause = of_remote_config(&error);
    remote_config_error_without_cause(error, remote).with_cause(cause)
}

fn remote_config_error_without_cause(
    error: RemoteConfigError,
    remote: &RemoteName,
) -> NetworkError {
    match &error {
        RemoteConfigError::Written { .. } => NetworkError::incomplete(format!(
            "{error}; look at `remote list`, and run the command again if it does not show the \
             change, which writes a second entry"
        )),
        RemoteConfigError::Log(inner) if not_flushed(inner) => NetworkError::incomplete(format!(
            "{error}; look at `op log`, and run the command again if the remote did not change"
        )),
        RemoteConfigError::Update(inner) if inner.entry().is_some() => {
            NetworkError::incomplete(format!("{error}; run `remote remove {remote}` again"))
        }
        RemoteConfigError::HubKey(inner) => {
            let hint = key_hint(inner, remote);
            NetworkError::refused(format!("{error}{hint}"))
        }
        _ => NetworkError::of_kind(error.to_string(), error.kind()),
    }
}

/// The failure of `remote pin`: code 3 once its entry is in the log.
pub fn pin_error(error: PinError) -> NetworkError {
    let cause = of_pin(&error);
    pin_error_without_cause(error).with_cause(cause)
}

fn pin_error_without_cause(error: PinError) -> NetworkError {
    let kind = match &error {
        PinError::Refs(inner) => inner.kind(),
        PinError::Remote(inner) => inner.kind(),
        PinError::Log(inner) => inner.kind(),
        _ => FailureKind::Other,
    };
    match &error {
        PinError::Log(inner) if not_flushed(inner) => NetworkError::incomplete(format!(
            "{error}; the entry is in the log: pin the key again"
        )),
        PinError::Io { .. } => NetworkError::incomplete(format!(
            "{error}; the entry is in the log and the old key may still be pinned: pin the key \
             again"
        )),
        _ => NetworkError::of_kind(error.to_string(), kind),
    }
}

/// The advice for a remote whose repository was renamed: its configuration stays as it is, and
/// following the rename is a decision of the user.
pub fn unchanged(remote: &RemoteName, new: &str, nothing: &str) -> String {
    format!(
        "{nothing}, and the remote `{remote}` keeps its address; to follow the rename, run \
         `stemma remote remove {remote}` and add it again with the address {new}"
    )
}

/// The error of a fetch from `remote` at `address`; a renamed repository is named with its new
/// address, and a `want` that the hub answers with `unknown-want` is code 6 ([`unknown_want`]).
pub fn fetch_error(
    error: FetchError,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    let cause = of_fetch(&error);
    fetch_error_without_cause(error, remote, address, transport).with_cause(cause)
}

fn fetch_error_without_cause(
    error: FetchError,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    if let Some(new) = renamed_address(&error, address) {
        return renamed(&error, unchanged(remote, &new, "nothing was fetched"));
    }
    if let Some(refused) = unknown_want(&error) {
        return refused;
    }
    let kind = error.kind();
    match &error {
        FetchError::JournalLeft { fetched, source } => {
            // The entry is written and the statements are judged, so the warning stands.
            warn_unjudged(remote, fetched);
            journal_left(source)
        }
        FetchError::Update(inner) if inner.entry().is_some() => {
            NetworkError::incomplete(format!("{error}; fetch again"))
        }
        FetchError::HubKey(inner) => {
            let hint = key_hint(inner, remote);
            NetworkError::refused(format!("{error}{hint}"))
        }
        _ => with_status(error.to_string(), kind, transport),
    }
}

/// The failure of a fetch that has happened but whose journal `fetch-pending` stayed
/// ([`FetchError::JournalLeft`]): code 3, and the message names the journal.
pub fn journal_left(source: &FetchJournalError) -> NetworkError {
    NetworkError::incomplete(format!(
        "the fetch has happened, but its journal `fetch-pending` stayed: {source}; the next \
         fetch reads it"
    ))
}

/// The remote references that a fetch moved, created, or deleted, from its entry.
pub fn moved_refs(fetched: &Fetched) -> Vec<(RemoteRefName, Option<RemoteRef>, Option<RemoteRef>)> {
    fetched
        .entry
        .as_ref()
        .and_then(Entry::change)
        .map(|change| {
            change
                .remotes()
                .iter()
                .map(|(name, moved)| {
                    (
                        name.clone(),
                        moved.before().copied(),
                        moved.after().copied(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Warns on the error output once for each purge of `main` on the hub that the fetch could not
/// judge (STEMMA-466). The fetch has happened, so the exit code stays 0.
pub fn warn_unjudged(remote: &RemoteName, fetched: &Fetched) {
    for purge in &fetched.unjudged {
        // A warning that cannot be written is dropped on purpose: the result does not depend on it.
        let _ = writeln!(io::stderr(), "{}", unjudged_warning(remote, purge));
    }
}

/// The warning of [`warn_unjudged`] for one purge.
pub fn unjudged_warning(remote: &RemoteName, purge: &UnjudgedPurge) -> String {
    format!(
        "stemma: warning: this clone lacks a parent below a tip of the purge of `main` on \
         `{remote}` from {} to {} (record entry {}), so the fetch could not judge which \
         statements the purge voids; here, every statement before it that names a commit outside \
         the kept history no longer counts, and an open pull request may be missing from `pr \
         list`. A new clone of the hub restores the full verdict",
        short_id(purge.old),
        short_id(purge.new),
        purge.entry
    )
}

/// The fetch as one JSON object and a newline (ADR-018): `remote`, `entry`, `commits`,
/// `objects`, `references`, `statements`, `merges`, `purges`, and `unjudged`.
#[must_use]
pub fn fetched_json(remote: &RemoteName, fetched: &Fetched) -> String {
    let references: Vec<String> = moved_refs(fetched)
        .into_iter()
        .map(|(name, old, new)| {
            let side = |value: Option<RemoteRef>| json_or_null(value.map(|v| v.commit.to_string()));
            format!(
                "{{\"name\":{},\"old\":{},\"new\":{}}}",
                quote(&name.to_string()),
                side(old),
                side(new)
            )
        })
        .collect();
    let hashes = |hashes: &[stemma_core::protocol::statement::StatementHash]| {
        hashes
            .iter()
            .map(|hash| quote(&hash.to_string()))
            .collect::<Vec<_>>()
            .join(",")
    };
    // The purges of `main` on the hub that the fetch recorded (STEMMA-386).
    let purges: Vec<String> = fetched
        .purges
        .iter()
        .map(|purge| {
            format!(
                "{{\"entry\":{},\"old\":{},\"new\":{},\"owner\":{},\"reason\":{}}}",
                purge.entry,
                quote(&purge.old.to_string()),
                quote(&purge.new.to_string()),
                quote(&purge.owner.to_string()),
                quote(&purge.reason)
            )
        })
        .collect();
    // The purges that the fetch could not judge (STEMMA-466).
    let unjudged: Vec<String> = fetched
        .unjudged
        .iter()
        .map(|purge| {
            format!(
                "{{\"entry\":{},\"old\":{},\"new\":{}}}",
                purge.entry,
                quote(&purge.old.to_string()),
                quote(&purge.new.to_string())
            )
        })
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"entry\":{},\"commits\":{},\"objects\":{},\
         \"references\":[{}],\"statements\":[{}],\"merges\":[{}],\"purges\":[{}],\
         \"unjudged\":[{}]}}\n",
        quote(remote.as_str()),
        fetched
            .entry
            .as_ref()
            .map_or_else(|| "null".to_owned(), |entry| entry.number().to_string()),
        fetched.received.commits,
        fetched.received.objects,
        references.join(","),
        hashes(&fetched.statements),
        hashes(&fetched.merges),
        purges.join(","),
        unjudged.join(",")
    )
}

/// The directory that `clone` makes when none is given: the last component of the address,
/// which the parser of the address made sure is neither `.` nor `..`.
pub fn default_directory(address: &RemoteAddress) -> PathBuf {
    let last = address
        .as_str()
        .rsplit('/')
        .next()
        .expect("split yields one part at least");
    PathBuf::from(last)
}

/// Refuses a target of `clone` that exists and is not an empty directory: the clone would mix
/// with what is there, and the switch to `main` would take it into a snapshot.
pub fn refuse_used_directory(directory: &Path) -> Result<(), NetworkError> {
    let used = match std::fs::read_dir(directory) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => true,
        Err(error) => {
            return Err(NetworkError::refused(format!(
                "cannot read the directory `{}`: {error}; nothing was made",
                directory.display()
            )))
        }
    };
    if used {
        return Err(NetworkError::refused(format!(
            "`{}` exists and is not an empty directory; nothing was made",
            directory.display()
        )));
    }
    Ok(())
}

/// The error of a clone. Its fetch runs after the repository is made, so a failure there,
/// `unknown-want` too, is an unfinished clone ([`CloneError::After`]), and a fetch there goes on.
/// A repository that is complete but whose directory could not be flushed
/// ([`InitError::NotDurable`]) is made as well, without its remote (STEMMA-395).
pub fn clone_error(
    error: CloneError,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    if let CloneError::Before(fetch) = &error {
        if let Some(new) = renamed_address(fetch, address) {
            return renamed(&error, format!("nothing was made; clone the address {new}"));
        }
    }
    let kind = error.kind();
    match &error {
        CloneError::After { .. } => NetworkError::incomplete(error.to_string()),
        CloneError::Before(FetchError::HubKey(_)) => {
            NetworkError::refused(format!("{error}; nothing was made"))
        }
        CloneError::Before(_) => with_status(format!("{error}; nothing was made"), kind, transport),
        // The repository is complete and its directory stays, so code 1 ("nothing was made")
        // would be wrong; its remote was never configured (STEMMA-395).
        CloneError::Init(InitError::NotDurable { .. }) => NetworkError::incomplete(format!(
            "{error}; its remote is not configured: remove the directory and clone again"
        )),
        _ => NetworkError::of_kind(error.to_string(), kind),
    }
}

// The operations of `remote`, `fetch`, and `clone`.

/// The arguments of `remote add`.
#[derive(Debug, Clone)]
pub struct RemoteAddRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the remote.
    pub name: RemoteName,
    /// The address, the expected key, the CA file, and the sign-in of the first contact.
    pub setup: RemoteSetup,
    /// The key file for a sign-in.
    pub key: Option<PathBuf>,
}

/// What `remote add` made.
#[derive(Debug)]
pub struct RemoteAdded {
    /// The name of the remote.
    pub name: RemoteName,
    /// Whether the key of the hub was checked against an expected fingerprint.
    pub expected: bool,
    /// The configuration, the pinned fingerprint, and the entry.
    pub added: AddedRemote,
}

/// Adds a remote (ADR-026): the first contact reads the list of references, pins the key of the
/// hub against the expected fingerprint, and writes the entry `remote-add` and the
/// configuration. No remote reference moves; `fetch` brings them.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`].
pub fn remote_add(request: &RemoteAddRequest) -> Result<RemoteAdded, Error> {
    let repository = open(&request.repository)?;
    // A name that is taken is refused before the hub is contacted or signed in to; the core
    // checks it again under the lock.
    let taken = repository
        .remote(&request.name)
        .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?;
    if taken.is_some() {
        let error = RemoteConfigError::Exists(request.name.clone());
        return Err(NetworkError::refused(format!("{error}; nothing was written")).into());
    }
    let setup = &request.setup;
    let mut transport = connect(&setup.provisional(), request.key.as_deref())?;
    let added = match repository.add_remote(
        &request.name,
        setup,
        &mut transport,
        &request.actor,
        &AllowAll,
    ) {
        Ok(added) => added,
        Err(RemoteConfigError::List(error)) => {
            if let Some(new) = renamed_address(&error, &setup.address) {
                let advice = format!("nothing was written; add the remote with the address {new}");
                return Err(renamed(error, advice).into());
            }
            let kind = error.kind();
            return Err(
                with_status(format!("{error}; nothing was written"), kind, &transport).into(),
            );
        }
        Err(error) => return Err(remote_config_error(error, &request.name).into()),
    };
    Ok(RemoteAdded {
        name: request.name.clone(),
        expected: setup.expected.is_some(),
        added,
    })
}

impl RemoteAdded {
    /// One JSON object and a newline (ADR-018): `remote`, `address`, `repository`,
    /// `fingerprint`, `expected`, and `entry`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"address\":{},\"repository\":{},\
             \"fingerprint\":{},\"expected\":{},\"entry\":{}}}\n",
            quote(self.name.as_str()),
            quote(self.added.config.address.as_str()),
            quote(&self.added.config.repository.to_string()),
            quote(&self.added.fingerprint.to_string()),
            self.expected,
            self.added.entry.number()
        )
    }
}

/// One remote of `remote list`.
#[derive(Debug, Clone)]
pub struct ListedRemote {
    /// The name of the remote.
    pub name: RemoteName,
    /// Its configuration.
    pub config: RemoteConfig,
}

/// The remotes, sorted by name. It only reads.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`].
pub fn remote_list(repository: &Path) -> Result<Vec<ListedRemote>, Error> {
    let repository = open(repository)?;
    let remotes = repository
        .remotes()
        .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?;
    Ok(remotes
        .into_iter()
        .map(|(name, config)| ListedRemote { name, config })
        .collect())
}

impl ListedRemote {
    /// The fingerprint of the pinned key of the hub, if one is pinned.
    #[must_use]
    pub fn fingerprint(&self) -> Option<KeyFingerprint> {
        fingerprint_of(&self.config)
    }

    /// One JSON object and a newline (ADR-018): `remote`, `address`, `repository`,
    /// `fingerprint`, `ca_file`, and `sign_in`.
    #[must_use]
    pub fn json(&self) -> String {
        let config = &self.config;
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"address\":{},\"repository\":{},\
             \"fingerprint\":{},\"ca_file\":{},\"sign_in\":{}}}\n",
            quote(self.name.as_str()),
            quote(config.address.as_str()),
            quote(&config.repository.to_string()),
            json_or_null(self.fingerprint().map(|key| key.to_string())),
            json_or_null(config.ca_file.as_ref().map(ToString::to_string)),
            config.sign_in
        )
    }
}

/// The arguments of `remote remove`.
#[derive(Debug, Clone)]
pub struct RemoteRemoveRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the remote.
    pub name: RemoteName,
}

/// What `remote remove` did.
#[derive(Debug)]
pub struct RemoteRemoved {
    /// The name of the remote.
    pub name: RemoteName,
    /// The deleted remote references and the entry.
    pub removed: RemovedRemote,
}

/// Removes a remote: the entry `remote-remove` names the configuration and the remote references,
/// which are deleted after it. The hub is not asked.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`].
pub fn remote_remove(request: &RemoteRemoveRequest) -> Result<RemoteRemoved, Error> {
    let repository = open(&request.repository)?;
    let removed = repository
        .remove_remote(&request.name, &request.actor, &AllowAll)
        .map_err(|error| remote_config_error(error, &request.name))?;
    Ok(RemoteRemoved {
        name: request.name.clone(),
        removed,
    })
}

impl RemoteRemoved {
    /// One JSON object and a newline (ADR-018): `remote`, `references` (their number), and
    /// `entry`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"references\":{},\"entry\":{}}}\n",
            quote(self.name.as_str()),
            self.removed.refs.len(),
            self.removed.entry.number()
        )
    }
}

/// The arguments of `remote pin`.
#[derive(Debug, Clone)]
pub struct RemotePinRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the remote.
    pub name: RemoteName,
    /// The fingerprint of the new key, from a second channel.
    pub expect_key: KeyFingerprint,
    /// The key file for a sign-in.
    pub key: Option<PathBuf>,
}

/// What `remote pin` did.
#[derive(Debug)]
pub struct RemotePinned {
    /// The name of the remote.
    pub name: RemoteName,
    /// The fingerprint of the pinned key.
    pub fingerprint: KeyFingerprint,
    /// The entry `remote-pin`, or `None` if the key was pinned already.
    pub entry: Option<Entry>,
}

/// Pins the key that the hub names now, after a human compared its fingerprint on a second
/// channel (ADR-026): the entry `remote-pin` with the old and the new key. An agent is refused.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`].
pub fn remote_pin(request: &RemotePinRequest) -> Result<RemotePinned, Error> {
    let repository = open(&request.repository)?;
    let config = repository
        .remote(&request.name)
        .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?
        .ok_or_else(|| NetworkError::refused(format!("there is no remote `{}`", request.name)))?;
    let mut transport = connect(&config, request.key.as_deref())?;
    let list = read_ref_list(&mut transport).map_err(|error| {
        if let Some(new) = renamed_address(&error, &config.address) {
            return renamed(error, unchanged(&request.name, &new, "nothing was pinned"));
        }
        let kind = error.kind();
        with_status(format!("{error}; nothing was pinned"), kind, &transport)
    })?;
    let entry = repository
        .pin_hub_key_again(
            &request.name,
            &list,
            &request.expect_key,
            &request.actor,
            &AllowAll,
        )
        .map_err(pin_error)?;
    Ok(RemotePinned {
        name: request.name.clone(),
        fingerprint: request.expect_key,
        entry,
    })
}

impl RemotePinned {
    /// One JSON object and a newline (ADR-018): `remote`, `fingerprint`, and `entry` (`null` if
    /// the key was pinned already).
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"fingerprint\":{},\"entry\":{}}}\n",
            quote(self.name.as_str()),
            quote(&self.fingerprint.to_string()),
            self.entry
                .as_ref()
                .map_or_else(|| "null".to_owned(), |entry| entry.number().to_string())
        )
    }
}

/// The arguments of `fetch`.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The remote.
    pub remote: RemoteName,
    /// The key file for a sign-in.
    pub key: Option<PathBuf>,
}

/// What `fetch` brought.
#[derive(Debug)]
pub struct FetchedFrom {
    /// The remote.
    pub remote: RemoteName,
    /// The entry, the received objects, the statements, and the purges of the hub.
    pub fetched: Fetched,
    /// The failure of a step after the fetch had happened, which the caller reports after the
    /// result with the code of [`FetchedFrom::code`] (ADR-034, decision 2): the journal
    /// `fetch-pending` that could not be removed (STEMMA-485).
    pub late: Option<NetworkError>,
}

/// Fetches from a remote (ADR-008, ADR-023): moves its remote references to the state of the
/// hub, with one entry `fetch`. No local branch moves. A purge of `main` on the hub that the
/// fetch could not judge is warned about on the standard error stream (STEMMA-466). A fetch that
/// has happened but whose journal stayed is a result with [`FetchedFrom::late`], code 3.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`]. A failure after the entry that left no result of the
/// core (a move that failed after its entry) is code 3 as well.
pub fn fetch(request: &FetchRequest) -> Result<FetchedFrom, Error> {
    fetch_reporting(request, &mut Silent)
}

/// [`fetch`] that tells `progress` what it is doing while it runs (STEMMA-502).
///
/// # Errors
///
/// As [`fetch`].
pub fn fetch_reporting(
    request: &FetchRequest,
    progress: &mut dyn Progress,
) -> Result<FetchedFrom, Error> {
    let repository = open(&request.repository)?;
    let config = repository
        .remote(&request.remote)
        .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?
        .ok_or_else(|| {
            NetworkError::refused(format!(
                "there is no remote `{}`; add it with `remote add`",
                request.remote
            ))
        })?;
    progress.fetching(&config.address);
    let mut transport = connect(&config, request.key.as_deref())?;
    let mut observed = Observed::new(&mut transport, progress);
    let result = repository.fetch(&request.remote, &mut observed, &request.actor, &AllowAll);
    observed.finish_fetch(&result);
    let (fetched, late) = match result {
        Ok(fetched) => (fetched, None),
        // The fetch has happened: its entry and its references are the result (ADR-034).
        Err(FetchError::JournalLeft { fetched, source }) => (*fetched, Some(journal_left(&source))),
        Err(error) => {
            return Err(fetch_error(error, &request.remote, &config.address, &transport).into())
        }
    };
    warn_unjudged(&request.remote, &fetched);
    Ok(FetchedFrom {
        remote: request.remote.clone(),
        fetched,
        late,
    })
}

impl FetchedFrom {
    /// The exit code of a fetch that has happened (ADR-034, decision 2): 3 if a step after it
    /// failed ([`FetchedFrom::late`]), and 0 otherwise.
    #[must_use]
    pub fn code(&self) -> u8 {
        self.late.as_ref().map_or(0, NetworkError::code)
    }

    /// One JSON object and a newline (ADR-018); see [`fetched_json`].
    #[must_use]
    pub fn json(&self) -> String {
        fetched_json(&self.remote, &self.fetched)
    }
}

/// The arguments of `clone`.
#[derive(Debug, Clone)]
pub struct CloneRequest {
    /// Who runs it.
    pub actor: Actor,
    /// The address, the expected key, the CA file, and the sign-in of the first contact.
    pub setup: RemoteSetup,
    /// The key file for a sign-in.
    pub key: Option<PathBuf>,
    /// The name of the remote in the new repository.
    pub remote: RemoteName,
    /// The directory of the new repository; by default the last component of the address.
    pub directory: Option<PathBuf>,
}

/// What `clone` made.
#[derive(Debug)]
pub struct Cloned {
    /// The directory of the new repository.
    pub directory: PathBuf,
    /// The name of the remote.
    pub remote: RemoteName,
    /// The address of the repository on the hub, as the request gave it.
    pub address: RemoteAddress,
    /// The configuration of the remote, or `None` if it could not be read after the clone
    /// ([`Cloned::late`]).
    pub config: Option<RemoteConfig>,
    /// The fingerprint of the pinned key of the hub, or `None` if the configuration could not be
    /// read or holds no key ([`Cloned::late`]).
    pub fingerprint: Option<KeyFingerprint>,
    /// Whether the key was checked against an expected fingerprint.
    pub expected: bool,
    /// What the fetch of the clone brought.
    pub fetched: Fetched,
    /// The remote reference that the branch `main` starts at, or `None` if the hub has no `main`
    /// or the branch could not be made ([`Cloned::late`]).
    pub main: Option<RemoteRefName>,
    /// The failure of a step after the clone was made, which the caller reports after the result
    /// with the code of [`Cloned::code`] (ADR-034, decision 2): reading its remote, its key, or
    /// its remote reference `main`, or making the branch `main` (STEMMA-485).
    pub late: Option<NetworkError>,
}

impl Cloned {
    /// The failure of a clone that is made, but whose `what` could not finish: code 3.
    #[must_use]
    pub fn incomplete(directory: &Path, what: &str) -> NetworkError {
        NetworkError::incomplete(format!(
            "the clone in `{}` is made, but {what}",
            directory.display()
        ))
    }

    /// The exit code of a clone that is made (ADR-034, decision 2): 3 if a step after it failed
    /// ([`Cloned::late`]), and 0 otherwise.
    #[must_use]
    pub fn code(&self) -> u8 {
        self.late.as_ref().map_or(0, NetworkError::code)
    }

    /// One JSON object and a newline (ADR-018): `directory`, `remote`, `address`, `repository`,
    /// `fingerprint`, `expected`, `references` (their number), `commits`, and `branch` (`main`,
    /// or `null` if the hub has no `main` or the branch could not be made). `repository` and
    /// `fingerprint` are `null` if the configuration of the remote could not be read after the
    /// clone, and `fingerprint` alone if the configuration holds no key.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"directory\":{},\"remote\":{},\"address\":{},\
             \"repository\":{},\"fingerprint\":{},\"expected\":{},\"references\":{},\
             \"commits\":{},\"branch\":{}}}\n",
            quote(&self.directory.display().to_string()),
            quote(self.remote.as_str()),
            quote(self.address.as_str()),
            json_or_null(
                self.config
                    .as_ref()
                    .map(|config| config.repository.to_string())
            ),
            json_or_null(self.fingerprint.map(|key| key.to_string())),
            self.expected,
            moved_refs(&self.fetched).len(),
            self.fetched.received.commits,
            match &self.main {
                Some(upstream) => quote(upstream.name.as_str()),
                None => "null".to_owned(),
            }
        )
    }
}

/// Clones a repository of a hub (ADR-023, ADR-026): reads the list, pins the key of the hub,
/// makes the repository with the remote, fetches, and makes the branch `main` at
/// `remotes/<remote>/heads/main` with its files, if the hub has `main`. A step after the clone is
/// made that fails is part of the result ([`Cloned::late`], code 3): the clone exists. So is a
/// journal `fetch-pending` that the fetch of the clone left.
///
/// # Errors
///
/// [`Error::Network`]; its code is 3 if the repository is made and its fetch failed before it
/// happened, or if its directory could not be flushed.
pub fn clone(request: &CloneRequest) -> Result<Cloned, Error> {
    clone_reporting(request, &mut Silent)
}

/// [`clone`] that tells `progress` what it is doing while it runs (STEMMA-502).
///
/// # Errors
///
/// As [`clone`].
pub fn clone_reporting(
    request: &CloneRequest,
    progress: &mut dyn Progress,
) -> Result<Cloned, Error> {
    let directory = request
        .directory
        .clone()
        .unwrap_or_else(|| default_directory(&request.setup.address));
    refuse_used_directory(&directory)?;
    let setup = &request.setup;
    progress.fetching(&setup.address);
    let mut transport = connect(&setup.provisional(), request.key.as_deref())?;
    let mut observed = Observed::new(&mut transport, &mut *progress);
    let made = Repository::clone_remote(
        &directory,
        &InitOptions::default(),
        &request.remote,
        setup,
        &mut observed,
        &request.actor,
        &AllowAll,
    );
    observed.finish_clone(&made);
    // What did not finish after the clone was made, each as the end of "the clone ... is made,
    // but ...".
    let mut unfinished = Vec::new();
    let (repository, fetched) = match made {
        Ok((repository, fetched)) => (Some(repository), fetched),
        // The fetch of the clone has happened and only its journal stayed: the clone and its
        // fetch are the result, as for `fetch` (ADR-034, decision 2).
        Err(CloneError::After {
            path,
            configured: true,
            source,
        }) => match *source {
            FetchError::JournalLeft { fetched, source } => {
                unfinished.push(format!(
                    "its fetch has happened, and its journal `fetch-pending` stayed: {source}; a \
                     fetch there reads it"
                ));
                let repository = match open(&path) {
                    Ok(repository) => Some(repository),
                    Err(error) => {
                        unfinished.push(format!(
                            "the new repository cannot be opened: {error}; the branch `main` is \
                             not made"
                        ));
                        None
                    }
                };
                (repository, *fetched)
            }
            other => {
                let error = CloneError::After {
                    path,
                    configured: true,
                    source: Box::new(other),
                };
                return Err(clone_error(error, &setup.address, &transport).into());
            }
        },
        Err(error) => return Err(clone_error(error, &setup.address, &transport).into()),
    };
    warn_unjudged(&request.remote, &fetched);
    let mut cloned = Cloned {
        directory,
        remote: request.remote.clone(),
        address: setup.address.clone(),
        config: None,
        fingerprint: None,
        expected: setup.expected.is_some(),
        fetched,
        main: None,
        late: None,
    };
    if let Some(repository) = &repository {
        if let Err(what) = finish_clone(repository, &request.actor, progress, &mut cloned) {
            unfinished.push(what);
        }
    }
    if !unfinished.is_empty() {
        cloned.late = Some(Cloned::incomplete(
            &cloned.directory,
            &unfinished.join("; and "),
        ));
    }
    Ok(cloned)
}

/// The steps of [`clone`] after the clone is made: reads its remote and the key of its hub into
/// `cloned`, and makes the branch `main` if the hub has `main`. The first step that fails ends
/// it with what did not finish, which [`clone`] reports with code 3.
fn finish_clone(
    repository: &Repository,
    actor: &Actor,
    progress: &mut dyn Progress,
    cloned: &mut Cloned,
) -> Result<(), String> {
    let remote = cloned.remote.clone();
    let main = BranchName::try_new("main").expect("`main` is a branch name");
    let upstream = RemoteRefName {
        remote: remote.clone(),
        kind: RefKind::Branch,
        name: main.clone(),
    };
    // A step before the branch `main` stops it as well; the way to make it by hand is named.
    let no_main = format!(
        "; the branch `main` is not made: if the hub has `main`, run `switch -c main {upstream}` \
         there"
    );
    let config = repository
        .remote(&remote)
        .map_err(|error| format!("its remote cannot be read: {error}{no_main}"))?
        .ok_or_else(|| format!("its remote `{remote}` is gone{no_main}"))?;
    let fingerprint = fingerprint_of(&config);
    cloned.config = Some(config);
    cloned.fingerprint = fingerprint;
    if fingerprint.is_none() {
        return Err(format!("its remote `{remote}` holds no key{no_main}"));
    }
    let has_main = repository
        .refs()
        .remote_ref(&upstream)
        .map_err(|error| {
            format!(
                "its remote reference `{upstream}` cannot be read: {error}; run `switch -c main \
                 {upstream}` there"
            )
        })?
        .is_some();
    if has_main {
        progress.checking_out(main.as_str());
        let target = SwitchTarget::Create {
            name: main,
            start: Some(Revision::Remote(upstream.clone())),
        };
        // The directory was empty, so the new repository has no change to carry; what the switch
        // did is what the output says.
        let _switched = repository
            .switch(&target, Changes::Carry, actor, &AllowAll)
            .map_err(|error| {
                format!(
                    "the branch `main` could not be made at `{upstream}`: {error}; run `switch \
                     -c main {upstream}` there"
                )
            })?;
        cloned.main = Some(upstream);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> RemoteName {
        RemoteName::try_new("origin").unwrap()
    }

    /// A fetch that has happened but whose journal stayed is a result with code 3 (ADR-034,
    /// decision 2, STEMMA-485): the object is written, and the message names the journal.
    #[test]
    fn a_fetch_whose_journal_stayed_is_a_result_with_code_3() {
        let source = FetchJournalError::Io {
            operation: "remove the journal of the fetch",
            path: PathBuf::from(".stemma/fetch-pending"),
            source: io::Error::from(io::ErrorKind::PermissionDenied),
        };
        let late = journal_left(&source);
        assert_eq!(late.code(), 3);
        let text = late.to_string();
        assert!(
            text.starts_with("the fetch has happened, but its journal `fetch-pending` stayed")
                && text.contains("`.stemma/fetch-pending`")
                && text.ends_with("the next fetch reads it"),
            "{text}"
        );
        let mut fetched = FetchedFrom {
            remote: origin(),
            fetched: Fetched::default(),
            late: None,
        };
        assert_eq!(fetched.code(), 0);
        fetched.late = Some(late);
        assert_eq!(fetched.code(), 3);
        let json = fetched.json();
        assert_eq!(json.lines().count(), 1, "{json}");
        assert!(json.contains("\"remote\":\"origin\""), "{json}");
    }

    /// A clone whose remote could not be read after it was made is a result with code 3, whose
    /// JSON names what is unknown as `null` (STEMMA-485).
    #[test]
    fn a_clone_whose_later_step_failed_is_a_result_with_code_3() {
        let address = RemoteAddress::try_new("https://hub.example/ns/project").unwrap();
        let directory = PathBuf::from("project");
        let mut cloned = Cloned {
            directory: directory.clone(),
            remote: origin(),
            address,
            config: None,
            fingerprint: None,
            expected: false,
            fetched: Fetched::default(),
            main: None,
            late: None,
        };
        assert_eq!(cloned.code(), 0);
        cloned.late = Some(Cloned::incomplete(
            &directory,
            "its remote `origin` is gone",
        ));
        assert_eq!(cloned.code(), 3);
        assert_eq!(
            cloned.late.as_ref().unwrap().to_string(),
            "the clone in `project` is made, but its remote `origin` is gone"
        );
        let json = cloned.json();
        assert_eq!(json.lines().count(), 1, "{json}");
        assert!(
            json.contains(
                "\"address\":\"https://hub.example/ns/project\",\"repository\":null,\
                 \"fingerprint\":null,\"expected\":false"
            ) && json.ends_with("\"branch\":null}\n"),
            "{json}"
        );
    }
}
