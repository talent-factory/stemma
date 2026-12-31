//! The statements of a pull request on a hub (ADR-025, STEMMA-312): how an operation names a
//! pull request, how its statements reach the hub, and how the lines of the hub are read.
//!
//! **The name of a pull request.** A pull request is named by its number in this clone, as
//! `pr list` shows it, or by a prefix of at least [`MIN_PREFIX`] hexadecimal digits of the hash
//! of its opening. The number is short and holds in this clone only; the hash holds in every
//! clone and on the hub, offline as well. A text of decimal digits alone is a number; a prefix of
//! such digits alone takes `b3:`. A prefix that more than one pull request has is refused as
//! ambiguous, and so is a number that several pull requests share (STEMMA-325, STEMMA-331).
//!
//! **The submission.** A statement reaches a hub only if it names the repository of the hub. A
//! submission sends every statement of the pull request again: the hub answers one that it holds
//! already with its lines, so the repetition is safe.
//!
//! Exit codes of `pr submit` and `pr show` (chapter 12): they write nothing and end with 1 for a
//! refusal and a failure of the hub, an unreachable one among them, 5 for damage, and 6 for a hub
//! that is busy, limits the requests, or fails as a gateway.

use std::ffi::OsString;
use std::path::PathBuf;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::object::CommitId;
use stemma_core::protocol::held::HeldStatement;
use stemma_core::protocol::statement::{Body, Statement, StatementHash, StatementKind};
use stemma_core::protocol::{ErrorMessage, RepositoryId};
use stemma_core::pull::{PullRequest, PullState};
use stemma_core::register::Register;
use stemma_core::remote::{RemoteAddress, RemoteConfig, RemoteName};
use stemma_core::repository::{FetchError, Outcome, Repository, Submission, SubmitError};
use stemma_core::{Actor, AllowAll};
use stemma_remote::Status;

use crate::json::{quote, JSON_SCHEMA};
use crate::network::{
    connect, connect_noting, key_hint, renamed, renamed_to, unchanged, with_status, NetworkError,
};
use crate::review::{pull_error, pull_kind, register_of, register_of_hub};
use crate::{mask_controls, open, Error};

/// The fewest hexadecimal digits of the hash of an opening that name a pull request.
pub const MIN_PREFIX: usize = 8;

/// The digits of the hash of an opening that `pr list` and the messages show.
pub const SHOWN_DIGITS: usize = 12;

/// The name of a pull request for people: the first digits of the hash of its opening.
pub fn short_name(id: StatementHash) -> String {
    id.hex().chars().take(SHOWN_DIGITS).collect()
}

/// The configuration of the remote `name`.
pub fn named_remote(
    repository: &Repository,
    name: &RemoteName,
) -> Result<RemoteConfig, NetworkError> {
    repository
        .remote(name)
        .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?
        .ok_or_else(|| {
            NetworkError::refused(format!(
                "there is no remote `{name}`; add it with `remote add`"
            ))
        })
}

/// The remote whose hub holds the repository `id`: the one that `wanted` names, which must
/// have that repository, or the only one that has it.
pub fn remote_for(
    repository: &Repository,
    id: RepositoryId,
    wanted: Option<&RemoteName>,
) -> Result<(RemoteName, RemoteConfig), NetworkError> {
    if let Some(name) = wanted {
        let config = named_remote(repository, name)?;
        if config.repository != id {
            return Err(NetworkError::refused(format!(
                "the remote `{name}` has the repository {}, and the pull request is for {id}",
                config.repository
            )));
        }
        return Ok((name.clone(), config));
    }
    let mut found: Vec<(RemoteName, RemoteConfig)> = repository
        .remotes()
        .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?
        .into_iter()
        .filter(|(_, config)| config.repository == id)
        .collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(NetworkError::refused(format!(
            "no remote has the repository {id}; add it with `remote add`"
        ))),
        _ => Err(NetworkError::refused(format!(
            "more than one remote has the repository {id}; pass `--remote NAME`"
        ))),
    }
}

/// The remote that a pull request of the hub repository `id` lands on with `pr merge`
/// (STEMMA-317): the one that `wanted` names, or the only one that has the repository.
pub fn remote_of_pull(
    repository: &Repository,
    id: RepositoryId,
    wanted: Option<&RemoteName>,
) -> Result<RemoteName, NetworkError> {
    remote_for(repository, id, wanted).map(|(name, _)| name)
}

pub fn kind_name(kind: StatementKind) -> String {
    kind.to_string()
}

/// The lines of the hub for a held statement as a JSON object: `number`, `time`, `register`,
/// `record`, and `actor`.
#[must_use]
pub fn held_json(held: &HeldStatement) -> String {
    format!(
        "{{\"number\":{},\"time\":{},\"register\":{},\"record\":{},\"actor\":{}}}",
        held.number(),
        held.time(),
        quote(&held.register().to_string()),
        held.record(),
        quote(&held.actor().to_string())
    )
}

/// The error of a request to the hub of `remote` at `address`, with what the status of the last
/// answer adds, for a key of the hub that is not pinned or changed the command that pins it, and
/// for a renamed repository its new address with `nothing`, what the command left undone.
pub fn hub_error(
    error: &SubmitError,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &stemma_remote::HttpTransport,
    nothing: &str,
) -> NetworkError {
    let hint = match error {
        SubmitError::HubKey(inner) => key_hint(inner, remote),
        // A held answer that another key signed, after the statement was sent: the answer
        // itself is not to be trusted.
        SubmitError::Sent(inner) if matches!(inner.as_ref(), SubmitError::WrongHubKey(_)) => {
            "; compare the key of the hub on a second channel before you trust its answers"
                .to_owned()
        }
        _ => String::new(),
    };
    // The rename of a repository (STEMMA-329), also when it answers a later statement.
    let mut refused = error;
    while let SubmitError::After { source, .. } | SubmitError::Sent(source) = refused {
        refused = source;
    }
    let answer = match refused {
        SubmitError::Refused(answer) => Some(answer),
        SubmitError::List(inner) => match inner.as_ref() {
            FetchError::Refused(answer) => Some(answer),
            _ => None,
        },
        _ => None,
    };
    let message = format!("{error}{hint}");
    match answer.and_then(|answer| renamed_to(answer, address)) {
        Some(new) => {
            let nothing = if error.submitted().is_empty() {
                nothing
            } else {
                "the statements after the answered ones were not submitted"
            };
            renamed(message, unchanged(remote, &new, nothing))
        }
        // A gateway may have passed the sent statement on to the hub before it failed (502), as
        // for the update of a push: a later call is refused with `unchanged` if the hub holds
        // it, so this is no code 6, but the code of a hub that broke off after the statement.
        None if matches!(error, SubmitError::Sent(_))
            && transport.last_status() == Some(&Status::BadGateway) =>
        {
            NetworkError::refused(message)
        }
        None => with_status(message, submit_kind(error), transport),
    }
}

/// The kind of a failure of a submission: damage of the log, the set, or the configuration of
/// the remote is exit 5, a held lock exit 6.
pub fn submit_kind(error: &SubmitError) -> FailureKind {
    match error {
        SubmitError::Refs(inner) => inner.kind(),
        SubmitError::Pull(inner) => pull_kind(inner),
        SubmitError::Remote(inner) => inner.kind(),
        SubmitError::List(inner) => inner.kind(),
        SubmitError::Statements(_) | SubmitError::Missing(_) => FailureKind::Damaged,
        SubmitError::After { source, .. } | SubmitError::Sent(source) => submit_kind(source),
        _ => FailureKind::Other,
    }
}

/// The pull request that `text` names: its number in this clone, or a prefix of at least
/// [`MIN_PREFIX`] hexadecimal digits of the hash of its opening, with or without `b3:`.
///
/// # Errors
///
/// A text that names no pull request, none, or several, and a log that cannot be read.
pub fn resolve_pull(
    repository: &Repository,
    register: Option<&Register>,
    text: &str,
) -> Result<PullRequest, Error> {
    let pulls = repository.pull_requests(register).map_err(pull_error)?;
    let prefixed = text.strip_prefix("b3:");
    let digits = prefixed.unwrap_or(text);
    let decimal = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    // Decimal digits alone are a number; a prefix of them takes `b3:`.
    let hex = (prefixed.is_some() || !decimal)
        && digits.len() >= MIN_PREFIX
        && digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !decimal && !hex {
        return Err(NetworkError::refused(format!(
            "`{}` names no pull request: give its number in this clone, as `pr list` shows \
             it, or at least {MIN_PREFIX} lowercase hexadecimal digits of the hash of its \
             opening (with `b3:` before digits that are all decimal)",
            mask_controls(text)
        ))
        .into());
    }
    let number: Option<u64> = if decimal { text.parse().ok() } else { None };
    let found: Vec<&PullRequest> = pulls
        .iter()
        .filter(|pull| {
            Some(pull.number()) == number || (hex && pull.id().hex().starts_with(digits))
        })
        .collect();
    match found.as_slice() {
        [pull] => Ok((*pull).clone()),
        [] => Err(NetworkError::refused(format!(
            "there is no pull request `{}`; `pr list` shows them{}",
            mask_controls(text),
            if decimal && text.len() >= MIN_PREFIX {
                ", and a prefix of the hash of only decimal digits takes `b3:`"
            } else {
                ""
            }
        ))
        .into()),
        // A prefix of the hash, or a number that the openings of one fetch share.
        several => {
            let names: Vec<String> = several
                .iter()
                .map(|pull| format!("{} ({})", pull.number(), short_name(pull.id())))
                .collect();
            let message = if decimal {
                format!(
                    "several pull requests have the number {}, as one fetch brought them: {}; \
                     name one by at least {MIN_PREFIX} digits of the hash of its opening",
                    several[0].number(),
                    names.join(", ")
                )
            } else {
                format!(
                    "`{}` names more than one pull request: {}; give more digits of the hash",
                    mask_controls(text),
                    names.join(", ")
                )
            };
            Err(NetworkError::refused(message).into())
        }
    }
}

/// Resolves the pull request that a command acts on, as [`resolve_pull`] does: with the register
/// of HEAD, and, if that fails, with the register of the tip of `main` on the hub of each remote,
/// or of `wanted` ([`register_of_hub`]). A hub places an opening by that register, so an opener
/// that only it holds, such as an agent registered after the local `main`, is found too
/// (STEMMA-415). Only a pull request for the repository of that remote counts; a try that fails
/// there is skipped. Without one, the error of the first try stands, unless the remotes or a
/// register of a hub cannot be read: that error is returned instead.
///
/// # Errors
///
/// As [`resolve_pull`], and a remote or a register of a hub that cannot be read.
pub fn resolve_acted_on(
    repository: &Repository,
    text: &str,
    wanted: Option<&RemoteName>,
) -> Result<PullRequest, Error> {
    let first = resolve_pull(repository, register_of(repository)?.as_ref(), text);
    let Err(error) = first else {
        return first;
    };
    let remotes = match wanted {
        Some(name) => vec![(name.clone(), named_remote(repository, name)?)],
        None => repository
            .remotes()
            .map_err(|error| NetworkError::of_kind(error.to_string(), error.kind()))?,
    };
    for (name, config) in remotes {
        let register = register_of_hub(repository, &name)?;
        if let Ok(pull) = resolve_pull(repository, register.as_ref(), text) {
            if pull.repository() == Some(config.repository) {
                return Ok(pull);
            }
        }
    }
    Err(error)
}

/// The word and the facts of a refusal, as the `refused` line of the wire carries them.
#[must_use]
pub fn refusal_line(outcome: &Outcome) -> Option<(String, String)> {
    let Outcome::Refused(reason) = outcome else {
        return None;
    };
    let encoded = ErrorMessage::StatementRefused(reason.clone()).encode();
    let text = String::from_utf8_lossy(&encoded).into_owned();
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("refused "))
        .unwrap_or("")
        .to_owned();
    let (word, facts) = line.split_once(' ').unwrap_or((line.as_str(), "-"));
    Some((word.to_owned(), facts.to_owned()))
}

/// The answer of the hub to one statement as a JSON object: `hash`, `kind`, `held`, `ended`,
/// and `refused`.
#[must_use]
pub fn submission_json(submission: &Submission) -> String {
    let held = match &submission.outcome {
        Outcome::Held(held) => held_json(held),
        Outcome::Refused(_) => "null".to_owned(),
    };
    // An opening that the hub holds for a pull request that ended there is no refusal
    // (`Submission::is_refused`): `ended` says so, and `refused` is null.
    let ended = matches!(submission.outcome, Outcome::Refused(_)) && !submission.is_refused();
    let refused = match (&submission.outcome, refusal_line(&submission.outcome)) {
        _ if ended => "null".to_owned(),
        (Outcome::Refused(reason), Some((word, facts))) => format!(
            "{{\"reason\":{},\"facts\":{},\"message\":{}}}",
            quote(&word),
            quote(&facts),
            quote(&reason.to_string())
        ),
        _ => "null".to_owned(),
    };
    format!(
        "{{\"hash\":{},\"kind\":{},\"held\":{held},\"ended\":{ended},\"refused\":{refused}}}",
        quote(&submission.hash.to_string()),
        quote(&kind_name(submission.kind))
    )
}

/// The hashes of the statements of `pull` that this clone counts.
///
/// # Errors
///
/// The statements of the pull request cannot be read.
pub fn hashes_of_pull(
    repository: &Repository,
    register: Option<&Register>,
    pull: &PullRequest,
) -> Result<Vec<StatementHash>, NetworkError> {
    let statements = repository
        .statements_of_pull(pull.id(), register)
        .map_err(|error| NetworkError::of_kind(error.to_string(), submit_kind(&error)))?;
    Ok(statements.iter().map(Statement::hash).collect())
}

/// Whether the hub refused one of the statements, other than an opening that it holds for a
/// pull request that ended ([`Submission::is_refused`]).
#[must_use]
pub fn any_refused(submitted: &[Submission]) -> bool {
    submitted.iter().any(Submission::is_refused)
}

/// Why a submission did not finish: the error to report, and whether the hub could not be
/// reached or did not answer whole, so that a later call can succeed.
pub struct Unfinished {
    /// The answers of the hub before the failure.
    pub submitted: Vec<Submission>,
    /// The failure.
    pub error: NetworkError,
    /// Whether the hub could not be reached or did not answer whole.
    pub unreachable: bool,
}

/// Connects to the remote and submits the statements. `note` follows the message of a failure
/// to connect, as [`connect_noting`] takes it.
///
/// # Errors
///
/// [`Unfinished`]: the answers before the failure, the failure, and whether a later call can
/// succeed.
pub fn send(
    repository: &Repository,
    remote: &RemoteName,
    config: &RemoteConfig,
    hashes: &[StatementHash],
    key: Option<&std::path::Path>,
    who: &Actor,
    note: &str,
) -> Result<Vec<Submission>, Unfinished> {
    let mut transport = connect_noting(config, key, note).map_err(|unconnected| Unfinished {
        submitted: Vec::new(),
        error: unconnected.error,
        unreachable: unconnected.unreachable,
    })?;
    repository
        .submit_statements(remote, hashes, &mut transport, who, &AllowAll)
        .map_err(|error| Unfinished {
            submitted: error.submitted().to_vec(),
            unreachable: error.is_unreachable(),
            error: hub_error(
                &error,
                remote,
                &config.address,
                &transport,
                "nothing was submitted",
            ),
        })
}

/// Where a statement that was just made goes: the repository of its hub, the remote of that
/// hub, and whether `--offline` keeps it in the clone for now. The remote is known unless
/// `--offline` was given and no single remote has the repository, so that a pull request of a
/// hub can be approved and closed in a clone without its remote.
pub struct Destination {
    repository: RepositoryId,
    remote: Option<(RemoteName, RemoteConfig)>,
    offline: bool,
}

impl Destination {
    /// The remote `name`, for `pr open --remote` and `check record --remote`.
    ///
    /// # Errors
    ///
    /// A remote that does not exist or cannot be read.
    pub fn named(repository: &Repository, name: &RemoteName, offline: bool) -> Result<Self, Error> {
        let config = named_remote(repository, name)?;
        Ok(Self {
            repository: config.repository,
            remote: Some((name.clone(), config)),
            offline,
        })
    }

    /// The remote of the hub of `pull`, for `pr approve`, `pr close` and `pr submit`, or `None`
    /// for a pull request of this clone only, which takes neither `--remote` nor `--offline`.
    /// With `--offline` and without `--remote`, a clone in which no single remote has the
    /// repository writes the statement all the same.
    ///
    /// # Errors
    ///
    /// A refusal of `--remote` or `--offline` for a pull request of this clone only, and a remote
    /// that is not found.
    pub fn of_pull(
        repository: &Repository,
        pull: &PullRequest,
        wanted: Option<&RemoteName>,
        offline: bool,
    ) -> Result<Option<Self>, Error> {
        let Some(id) = pull.repository() else {
            if wanted.is_some() || offline {
                return Err(NetworkError::refused(format!(
                    "pull request {} counts in this clone only: its opening names no \
                     repository of a hub, so its statements go to no hub; nothing is written",
                    pull.number()
                ))
                .into());
            }
            return Ok(None);
        };
        let remote = match remote_for(repository, id, wanted) {
            Ok(remote) => Some(remote),
            Err(_) if offline && wanted.is_none() => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Some(Self {
            repository: id,
            remote,
            offline,
        }))
    }

    /// The repository of the hub, which the statement names.
    #[must_use]
    pub fn repository(&self) -> RepositoryId {
        self.repository
    }

    /// The name of the remote that the statement goes to, if one is known: its reference of the
    /// branch gives the head of a pull request where the clone has no such branch (STEMMA-418).
    #[must_use]
    pub fn remote_name(&self) -> Option<&RemoteName> {
        self.remote.as_ref().map(|(name, _)| name)
    }

    /// The register by which the hub judges the statement: that of the tip of `main` on the hub
    /// ([`register_of_hub`]), not that of HEAD (STEMMA-415). Without a known remote, with
    /// `--offline`, it is the register of HEAD.
    ///
    /// # Errors
    ///
    /// A register or a remote reference that cannot be read.
    pub fn register(&self, repository: &Repository) -> Result<Option<Register>, Error> {
        let register = match &self.remote {
            Some((name, _)) => register_of_hub(repository, name)?,
            None => register_of(repository)?,
        };
        Ok(register)
    }

    /// Whether `--offline` keeps the statement in the clone for now.
    #[must_use]
    pub fn offline(&self) -> bool {
        self.offline
    }

    /// The remote and its configuration, for a submission now.
    ///
    /// # Errors
    ///
    /// A refusal if no single remote has the repository.
    pub fn remote(&self) -> Result<(&RemoteName, &RemoteConfig), Error> {
        self.remote
            .as_ref()
            .map(|(name, config)| (name, config))
            .ok_or_else(|| {
                NetworkError::refused(format!(
                    "no single remote has the repository {}; pass `--remote NAME`",
                    self.repository
                ))
                .into()
            })
    }

    /// Refuses before the entry is written what the hub could never accept or what no
    /// submission could reach it with: a statement without a signature (a repository without a
    /// register), and for a submission at once a hub key that is not pinned or a remote that
    /// asks for a sign-in when no key is given; `--offline` needs neither.
    ///
    /// # Errors
    ///
    /// The refusals above; nothing is written then.
    pub fn check_ready(&self, signed: bool, key: Option<&std::path::Path>) -> Result<(), Error> {
        if !signed {
            return Err(NetworkError::refused(
                "a hub accepts signed statements only, and this repository has no register \
                 that signs them: leave out `--remote` and `--offline`; nothing is written",
            )
            .into());
        }
        if self.offline {
            return Ok(());
        }
        let (remote, config) = self.remote()?;
        if config.pinned_key().is_err() {
            return Err(NetworkError::refused(format!(
                "the remote `{remote}` has no pinned key of the hub: compare the fingerprint on \
                 a second channel and run `stemma remote pin {remote} --expect-key FINGERPRINT`, \
                 or pass `--offline`; nothing is written"
            ))
            .into());
        }
        if config.sign_in && key.is_none() {
            return Err(NetworkError::refused(format!(
                "the remote `{remote}` asks for a sign-in: pass `--key KEY_FILE`, or `--offline` \
                 to submit later; nothing is written"
            ))
            .into());
        }
        Ok(())
    }
}

// `pr submit` and `pr show`.

/// The arguments of `pr submit`.
#[derive(Debug, Clone)]
pub struct PrSubmitRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file for the sign-in, for a remote that asks for one.
    pub key: Option<PathBuf>,
    /// The pull request: its number in this clone, or a prefix of the hash of its opening.
    pub pull: String,
    /// The remote to submit to; without it, the remote whose repository the opening names.
    pub remote: Option<RemoteName>,
}

/// What `pr submit` sent and what the hub answered.
#[derive(Debug)]
pub struct PrSubmitted {
    /// The pull request.
    pub pull: PullRequest,
    /// The remote that it was submitted to.
    pub remote: RemoteName,
    /// The answers of the hub, one for each statement it answered.
    pub submitted: Vec<Submission>,
    /// The failure that stopped the submission, if one did: the answers before it stand. A
    /// refusal of a statement by the hub is an answer, not such a failure; the verdict of the
    /// whole call, refusals included, is [`PrSubmitted::into_failure`].
    pub failure: Option<NetworkError>,
}

/// `pr submit`: sends every statement of the pull request to its hub, as the hub would count
/// them by the register of the tip of its `main`. It writes nothing into the clone. A failure of
/// the submission is part of the result ([`PrSubmitted::failure`]), so that the answers before
/// it are reported with it.
///
/// # Errors
///
/// All before the submission: [`Error::Open`]; [`Error::Network`] for a pull request that is not
/// found or counts in this clone only, and for a remote that cannot be read; [`Error::Review`] for
/// a register or a log that cannot be read.
pub fn pr_submit(request: &PrSubmitRequest) -> Result<PrSubmitted, Error> {
    let repository = open(&request.repository)?;
    let pull = resolve_acted_on(&repository, &request.pull, request.remote.as_ref())?;
    let destination = Destination::of_pull(&repository, &pull, request.remote.as_ref(), false)?
        .ok_or_else(|| {
            NetworkError::refused(format!(
                "pull request {} counts in this clone only: its opening names no repository \
                 of a hub; open it again with `pr open --remote NAME` to bring it to a hub",
                pull.number()
            ))
        })?;
    let (remote, config) = destination.remote()?;
    // The statements that the hub would count: by the register of the tip of its `main`.
    let register = destination.register(&repository)?;
    let hashes = hashes_of_pull(&repository, register.as_ref(), &pull)?;
    let result = send(
        &repository,
        remote,
        config,
        &hashes,
        request.key.as_deref(),
        &request.actor,
        "; nothing was written",
    );
    let (submitted, failure) = match result {
        Ok(submitted) => (submitted, None),
        Err(unfinished) => (unfinished.submitted, Some(unfinished.error)),
    };
    Ok(PrSubmitted {
        remote: remote.clone(),
        pull,
        submitted,
        failure,
    })
}

impl PrSubmitted {
    /// The failure to end with after the answers are written: the failure of the submission, or
    /// a refusal of the hub of one of the statements ([`any_refused`]).
    #[must_use]
    pub fn into_failure(self) -> Option<NetworkError> {
        self.verdict()
    }

    /// The failure that [`PrSubmitted::into_failure`] gives, without taking the result apart, for
    /// a caller that reports the answers with it (the MCP server, STEMMA-483).
    #[must_use]
    pub fn verdict(&self) -> Option<NetworkError> {
        if let Some(failure) = &self.failure {
            return Some(failure.clone());
        }
        any_refused(&self.submitted).then(|| {
            NetworkError::refused(format!("the hub of `{}` refused a statement", self.remote))
        })
    }

    /// One JSON object and a newline (ADR-018): `pull`, `id`, `remote`, `complete` (false if the
    /// submission did not finish; a refused statement shows in its `refused`), and `statements`,
    /// the answers of the hub, each with `hash`, `kind`, `held` (the lines of the hub, or
    /// `null`), `ended`, and `refused`.
    #[must_use]
    pub fn json(&self) -> String {
        let items: Vec<String> = self.submitted.iter().map(submission_json).collect();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"pull\":{},\"id\":{},\"remote\":{},\
             \"complete\":{},\"statements\":[{}]}}\n",
            self.pull.number(),
            quote(&self.pull.id().to_string()),
            quote(self.remote.as_str()),
            self.failure.is_none(),
            items.join(",")
        )
    }
}

/// The arguments of `pr show`.
#[derive(Debug, Clone)]
pub struct PrShowRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The text of the actor, as `--actor` or `STEMMA_ACTOR` gives it. Only a reading of the hub
    /// needs it, so it is read only with `remote`, after the pull request is found, as on the
    /// command line.
    pub actor: Option<OsString>,
    /// The key file for the sign-in, for a remote that asks for one.
    pub key: Option<PathBuf>,
    /// The pull request: its number in this clone, or a prefix of the hash of its opening.
    pub pull: String,
    /// The remote whose hub is read; without it, only this clone is read.
    pub remote: Option<RemoteName>,
}

/// One statement of a pull request in [`PrShown`].
#[derive(Debug, Clone, Copy)]
pub struct ShownStatement<'a> {
    /// The hash of the statement.
    pub hash: StatementHash,
    /// Its kind.
    pub kind: StatementKind,
    /// Whether this clone holds it; one that only the hub holds is `false`.
    pub in_clone: bool,
    /// The lines of the hub, if the hub was read and holds it.
    pub held: Option<&'a HeldStatement>,
}

/// The pull request of `pr show` with its statements.
#[derive(Debug)]
pub struct PrShown {
    /// The pull request.
    pub pull: PullRequest,
    /// The remote whose hub was read, if one was.
    pub remote: Option<RemoteName>,
    hashes: Vec<StatementHash>,
    kinds: Vec<StatementKind>,
    held: Option<Vec<HeldStatement>>,
}

/// `pr show`: the pull request and its statements, with the lines of the hub if `remote` names
/// one. It writes nothing.
///
/// # Errors
///
/// [`Error::Open`], the failures of the actor ([`crate::actor`]) with `remote`,
/// [`Error::Network`], and [`Error::Review`].
pub fn pr_show(request: &PrShowRequest) -> Result<PrShown, Error> {
    let repository = open(&request.repository)?;
    let register = register_of(&repository)?;
    let pull = resolve_pull(&repository, register.as_ref(), &request.pull)?;
    let statements = repository
        .statements_of_pull(pull.id(), register.as_ref())
        .map_err(|error| NetworkError::of_kind(error.to_string(), submit_kind(&error)))?;
    let hashes: Vec<StatementHash> = statements.iter().map(Statement::hash).collect();
    let kinds: Vec<StatementKind> = statements.iter().map(Statement::kind).collect();
    let mut heads = vec![*pull.head()];
    for statement in &statements {
        if let Body::Approval(approval) = statement.body() {
            heads.push(approval.head());
        }
    }
    let held: Option<Vec<HeldStatement>> = match &request.remote {
        None => None,
        Some(name) => {
            let who = crate::actor(request.actor.clone())?;
            let config = named_remote(&repository, name)?;
            if pull.repository() != Some(config.repository) {
                return Err(NetworkError::refused(format!(
                    "the remote `{name}` has the repository {}, and pull request {} is {}",
                    config.repository,
                    pull.number(),
                    pull.repository().map_or_else(
                        || "for this clone only".to_owned(),
                        |id| format!("for {id}")
                    )
                ))
                .into());
            }
            let mut transport = connect(&config, request.key.as_deref())?;
            let all = repository
                .held_statements(name, &mut transport, &who, &AllowAll)
                .map_err(|error| {
                    hub_error(
                        &error,
                        name,
                        &config.address,
                        &transport,
                        "nothing was read",
                    )
                })?;
            Some(
                all.into_iter()
                    .filter(|h| of_pull(h, &pull, &heads))
                    .collect(),
            )
        }
    };
    Ok(PrShown {
        pull,
        remote: request.remote.clone(),
        hashes,
        kinds,
        held,
    })
}

/// Whether a held statement is one of `pull`: its opening, an approval or the closing that
/// names it, or a check of one of `heads`.
fn of_pull(held: &HeldStatement, pull: &PullRequest, heads: &[CommitId]) -> bool {
    match held.statement().body() {
        Body::Opening(_) => held.hash() == pull.id(),
        Body::Approval(approval) => approval.pull() == pull.id(),
        Body::Closing(closing) => closing.pull() == pull.id(),
        Body::Check(check) => heads.contains(&check.commit()),
        _ => false,
    }
}

impl PrShown {
    /// Whether the hub was read.
    #[must_use]
    pub fn read_hub(&self) -> bool {
        self.held.is_some()
    }

    /// The state of the pull request: `open`, `closed`, or `merged`.
    #[must_use]
    pub fn state(&self) -> &'static str {
        match self.pull.state() {
            PullState::Open => "open",
            PullState::Closed { .. } => "closed",
            PullState::Merged { .. } => "merged",
        }
    }

    fn held_of(&self, hash: &StatementHash) -> Option<&HeldStatement> {
        self.held
            .as_ref()
            .and_then(|held| held.iter().find(|held| held.hash() == *hash))
    }

    /// The statements: those of this clone in their order, then those that only the hub holds.
    pub fn statements(&self) -> impl Iterator<Item = ShownStatement<'_>> {
        let in_clone = self
            .hashes
            .iter()
            .zip(&self.kinds)
            .map(|(hash, kind)| ShownStatement {
                hash: *hash,
                kind: *kind,
                in_clone: true,
                held: self.held_of(hash),
            });
        let only_on_hub = self
            .held
            .iter()
            .flatten()
            .filter(|held| !self.hashes.contains(&held.hash()))
            .map(|held| ShownStatement {
                hash: held.hash(),
                kind: held.statement().kind(),
                in_clone: false,
                held: Some(held),
            });
        in_clone.chain(only_on_hub)
    }

    /// One JSON object and a newline (ADR-018): `pull`, `id`, `branch`, `head`, `state`,
    /// `opener`, `repository`, `remote`, and `statements`, each with `hash`, `kind`, `in_clone`,
    /// and `held` (the lines of the hub, or `null`).
    #[must_use]
    pub fn json(&self) -> String {
        let pull = &self.pull;
        let items: Vec<String> = self
            .statements()
            .map(|statement| {
                format!(
                    "{{\"hash\":{},\"kind\":{},\"in_clone\":{},\"held\":{}}}",
                    quote(&statement.hash.to_string()),
                    quote(&kind_name(statement.kind)),
                    statement.in_clone,
                    statement.held.map_or_else(|| "null".to_owned(), held_json)
                )
            })
            .collect();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"pull\":{},\"id\":{},\"branch\":{},\"head\":{},\
             \"state\":\"{}\",\"opener\":{},\"repository\":{},\"remote\":{},\
             \"statements\":[{}]}}\n",
            pull.number(),
            quote(&pull.id().to_string()),
            quote(pull.branch().as_str()),
            quote(&pull.head().to_string()),
            self.state(),
            quote(&pull.opener().to_string()),
            pull.repository()
                .map_or_else(|| "null".to_owned(), |id| quote(&id.to_string())),
            self.remote
                .as_ref()
                .map_or_else(|| "null".to_owned(), |name| quote(name.as_str())),
            items.join(",")
        )
    }
}
