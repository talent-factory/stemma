//! `pr open`, `pr close`, `pr approve`, `pr merge`, and `pr list`: the pull requests of the
//! review path (ADR-004, ADR-019, ADR-025).
//!
//! The core decides and writes the entry; the layer opens the repository, loads the register of
//! an enforcing repository, hands a signer to the core, which signs the statement of the command
//! (ADR-025) and checks the signature against the register before it writes anything, and
//! submits a statement for a hub after its entry ([`Delivery`]). `pr merge` of a pull request
//! whose opening names the repository of a hub lands it on `main` of that hub first
//! (STEMMA-317), through the remote that has the repository, and the local `main` follows the
//! receipt of the hub; a pull request of this clone only keeps the local gate. Either way the
//! worktree that has `main` checked out is brought to the new tip afterwards (STEMMA-261).
//!
//! Every command has its JSON object: [`Listed::json`] for `pr list`, [`Stated::opened_json`]
//! for `pr open`, [`PrActed::json`] for `pr close` and `pr approve`, and [`PrMerged::json`] for
//! `pr merge` (ADR-035, consequences; STEMMA-483).

use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use stemma_core::failure::FailureKind;
use stemma_core::oplog::Entry;
use stemma_core::policy::RiskLevel;
use stemma_core::protocol::statement::StatementHash;
use stemma_core::pull::{NotCounted, PullRequest, PullState, Recount};
use stemma_core::register::Mode;
use stemma_core::remote::{RemoteAddress, RemoteName};
use stemma_core::repository::{
    Behind, Followed, GateMerge, Handled, PullError, RemoteMerge, RemoteMergeError, Repository,
    Revision, Submission, WorktreeError,
};
use stemma_core::signature::SshKeygen;
use stemma_core::{Actor, AllowAll};
use stemma_remote::HttpTransport;

use crate::cause::of_push;
use crate::json::{json_number, json_value, quote, JSON_SCHEMA};
use crate::list::{bound, Bounded, Keep};
use crate::network::{connect, fetch_error, hub_address, read_public_key, NetworkError};
use crate::push::{anchor_json, busy, push_failure, warn_anchor};
use crate::review::{
    as_signer, branch_name, commit_of, gate_error, gate_failure, pull_error, register_of,
    register_of_hub, signer_of, ReviewError,
};
use crate::statements::{
    hashes_of_pull, named_remote, remote_of_pull, resolve_acted_on, send, short_name,
    submission_json, Destination,
};
use crate::status::conflicts_json;
use crate::{mask_controls, open, Cause, Error};

/// What became of the statement for a hub that a command made, after its entry was written.
#[derive(Debug)]
pub enum Delivery {
    /// `--offline` keeps the statement in the clone for now.
    Kept {
        /// The remote that it goes to, if a single remote has the repository of the hub.
        remote: Option<RemoteName>,
        /// The call that sends it later, such as `` `stemma pr submit 7` ``.
        later: String,
        /// Where it goes then: `` `NAME` `` for a remote, or the repository of the hub.
        to: String,
    },
    /// The statements went to the hub of `remote`, and these are its answers.
    Sent {
        /// The remote.
        remote: RemoteName,
        /// The answers of the hub, one for each statement, in the order of the submission; only
        /// those before the failure if it did not finish.
        submitted: Vec<Submission>,
        /// Whether the submission finished. One that did not ends with the failure of
        /// [`Stated::failure`].
        finished: bool,
    },
    /// Nothing was sent: the remote is not known, or the statements could not be collected.
    /// [`Stated::failure`] says why.
    NotSent,
}

/// The entry of a command that makes a statement, and what became of its submission.
#[derive(Debug)]
#[must_use = "`failure` may hold a code 3 that the caller reports after the result"]
pub struct Stated {
    /// The entry of the command. It counts in this clone, whatever became of the submission.
    pub entry: Entry,
    /// What became of the statement for a hub, or `None` for a statement of this clone only.
    pub delivery: Option<Delivery>,
    /// The failure to end with although the entry is written: a submission that did not finish,
    /// or a hub that refused the statement of the command. The refusal of an older statement is a
    /// line of [`Delivery::Sent`] only.
    pub failure: Option<Error>,
}

/// Where the statement of a command goes besides this clone (STEMMA-312).
#[derive(Debug, Clone, Default)]
pub struct Submitting {
    /// Make the statement for the hub of this remote and submit it at once. `pr approve` and
    /// `pr close` make it for the repository that the opening names, and take this only to pick
    /// among the remotes of that repository.
    pub remote: Option<RemoteName>,
    /// Make the statement for the hub, but do not submit it now; `pr submit` sends it later.
    pub offline: bool,
}

/// The arguments of `pr open`.
#[derive(Debug, Clone)]
pub struct PrOpenRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file of the actor; required in an enforcing repository, where the command signs.
    pub key: Option<PathBuf>,
    /// The branch to merge; its tip at this moment is the head of the pull request.
    pub branch: String,
    /// The reviewers, as actor lines of the register.
    pub reviewers: Vec<String>,
    /// A commit that the pull request repairs.
    pub repairs: Option<Revision>,
    /// Where the statement goes besides this clone.
    pub submitting: Submitting,
}

/// The arguments of `pr close` and `pr approve`.
#[derive(Debug, Clone)]
pub struct PrActRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file of the actor; required in an enforcing repository, where the command signs.
    pub key: Option<PathBuf>,
    /// The pull request: its number in this clone, or at least 8 hexadecimal digits of the hash
    /// of its opening.
    pub pull: String,
    /// Where the statement goes besides this clone.
    pub submitting: Submitting,
}

/// A pull request that `pr close` or `pr approve` acted on, and the entry of the command.
#[derive(Debug)]
pub struct PrActed {
    /// The pull request, as it was before the command.
    pub pull: PullRequest,
    /// The entry and its submission.
    pub stated: Stated,
}

/// The refusal of `--offline` without `--remote`: it says only where a statement for a hub goes,
/// so it needs the hub.
fn offline_alone() -> Error {
    ReviewError::refused(
        "`--offline` makes the statement for a hub without submitting it: pass `--remote NAME` \
         as well; nothing is written",
    )
    .into()
}

/// The destination of a statement of `pr open` or `check record`, which name the remote
/// themselves.
pub(crate) fn destination_named(
    repository: &Repository,
    submitting: &Submitting,
) -> Result<Option<Destination>, Error> {
    match &submitting.remote {
        Some(name) => Ok(Some(Destination::named(
            repository,
            name,
            submitting.offline,
        )?)),
        None if submitting.offline => Err(offline_alone()),
        None => Ok(None),
    }
}

/// The statement that an entry of `pr open`, `pr close`, `pr approve`, or `check record` names:
/// each of them makes one before its entry.
pub(crate) fn own_statement(entry: &Entry) -> StatementHash {
    entry
        .statement()
        .expect("the entry of a command that makes a statement names it")
}

/// Submits `hashes` to the remote of `destination` after `entry` was written, and returns what
/// became of them and the failure to end with if the submission did not finish or the hub
/// refused `own`, the statement of the command; the refusal of an older statement is an answer
/// only. `later` names the call of `pr submit` that sends them later.
///
/// A remote that asks for a sign-in needs one more touch of a token key. What is written is
/// said on the standard error stream before it, as who gives up there with Ctrl-C reads no
/// message after it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn submit_after(
    destination: &Destination,
    repository: &Repository,
    entry: &Entry,
    own: StatementHash,
    hashes: &[StatementHash],
    later: &str,
    key: Option<&Path>,
    who: &Actor,
) -> (Delivery, Option<Error>) {
    if destination.offline() {
        let to = destination.remote_name().map_or_else(
            || format!("a remote with the repository {}", destination.repository()),
            |name| format!("`{name}`"),
        );
        return (
            Delivery::Kept {
                remote: destination.remote_name().cloned(),
                later: later.to_owned(),
                to,
            },
            None,
        );
    }
    let (remote, config) = match destination.remote() {
        Ok(remote) => remote,
        Err(error) => return (Delivery::NotSent, Some(error)),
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
            let refused = submitted
                .iter()
                .any(|submission| submission.hash == own && submission.is_refused());
            let error = refused.then(|| {
                NetworkError::refused(format!(
                    "the hub of `{remote}` refused the statement; {written}"
                ))
                .into()
            });
            let delivery = Delivery::Sent {
                remote: remote.clone(),
                submitted,
                finished: true,
            };
            (delivery, error)
        }
        Err(unfinished) => {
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
            let delivery = Delivery::Sent {
                remote: remote.clone(),
                submitted: unfinished.submitted,
                finished: false,
            };
            (delivery, Some(error.into()))
        }
    }
}

/// [`Stated`] of an entry and its submission to `destination`, if there is one.
fn stated(entry: Entry, submitted: Option<(Delivery, Option<Error>)>) -> Stated {
    let (delivery, failure) = match submitted {
        Some((delivery, failure)) => (Some(delivery), failure),
        None => (None, None),
    };
    Stated {
        entry,
        delivery,
        failure,
    }
}

impl Delivery {
    /// The submission as a JSON object: `remote` (the remote, `null` if none was known), `sent`
    /// (whether the hub answered a statement, or the submission finished; false for `--offline`
    /// and for a submission that broke off before the first answer, such as a hub out of
    /// reach), `complete` (whether the submission finished), and `statements`, the answers of
    /// the hub as `pr submit --json` writes them.
    #[must_use]
    pub fn json(&self) -> String {
        let (remote, sent, complete, statements) = match self {
            Self::Kept { remote, .. } => (remote.as_ref(), false, false, String::new()),
            Self::Sent {
                remote,
                submitted,
                finished,
            } => (
                Some(remote),
                *finished || !submitted.is_empty(),
                *finished,
                submitted
                    .iter()
                    .map(submission_json)
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Self::NotSent => (None, false, false, String::new()),
        };
        format!(
            "{{\"remote\":{},\"sent\":{sent},\"complete\":{complete},\"statements\":[{statements}]}}",
            json_value(remote)
        )
    }
}

impl Stated {
    /// The fields of the entry and its submission, for the object of a command: `entry` (the
    /// number of the entry), `statement` (the hash of the statement that it made, `null` for
    /// none), and `submission` (`null` for a statement of this clone only, otherwise
    /// [`Delivery::json`]).
    pub(crate) fn fields(&self) -> String {
        format!(
            "\"entry\":{},\"statement\":{},\"submission\":{}",
            self.entry.number(),
            json_value(self.entry.statement().as_ref()),
            self.delivery
                .as_ref()
                .map_or_else(|| "null".to_owned(), Delivery::json)
        )
    }

    /// The result of `pr open` as one JSON object and a newline (ADR-018): `pull` (the number of
    /// the new pull request, which is the number of its entry), `branch`, and the fields of
    /// [`Stated`]: `entry`, `statement` (the hash of the opening, the `id` of `pr list`), and
    /// `submission`. A submission that did not finish is part of the object; the command ends
    /// with its failure after it.
    #[must_use]
    pub fn opened_json(&self, branch: &str) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"pull\":{},\"branch\":{},{}}}\n",
            self.entry.number(),
            quote(branch),
            self.fields()
        )
    }
}

impl PrActed {
    /// The result of `pr close` or `pr approve` as one JSON object and a newline (ADR-018):
    /// `pull`, `id`, `branch`, and `head` of the pull request, as `pr list --json` names them,
    /// and the fields of [`Stated`]: `entry`, `statement`, and `submission`.
    #[must_use]
    pub fn json(&self) -> String {
        let pull = &self.pull;
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"pull\":{},\"id\":{},\"branch\":{},\"head\":{},{}}}\n",
            pull.number(),
            quote(&pull.id().to_string()),
            quote(pull.branch().as_str()),
            quote(&pull.head().to_string()),
            self.stated.fields()
        )
    }
}

/// Opens a pull request that would merge `branch` into `main`, and submits its opening to the
/// hub if `--remote` names one, unless `--offline` keeps it in the clone.
///
/// # Errors
///
/// A refusal of the arguments or the destination, and the failure of the core (`pull_error`):
/// nothing is written then.
pub fn pr_open(request: &PrOpenRequest) -> Result<Stated, Error> {
    let who = &request.actor;
    let branch = branch_name(&request.branch)?;
    let mut reviewers = Vec::new();
    for text in &request.reviewers {
        reviewers.push(
            text.parse::<Actor>()
                .map_err(|error| ReviewError::refused(format!("--reviewer {text:?}: {error}")))?,
        );
    }
    let repository = open(&request.repository)?;
    let repairs = request
        .repairs
        .as_ref()
        .map(|revision| commit_of(&repository, revision))
        .transpose()?;
    let destination = destination_named(&repository, &request.submitting)?;
    let register = match &destination {
        Some(destination) => destination.register(&repository)?,
        None => register_of(&repository)?,
    };
    let key = request.key.as_deref();
    let signer = signer_of(register.as_ref(), key)?;
    if let Some(destination) = &destination {
        destination.check_ready(signer.is_some(), key)?;
    }
    let entry = match &destination {
        Some(destination) => repository.open_pull_for(
            destination.repository(),
            &branch,
            who,
            reviewers,
            repairs,
            register.as_ref(),
            as_signer(&signer),
            &AllowAll,
        ),
        None => repository.open_pull(
            &branch,
            who,
            reviewers,
            repairs,
            register.as_ref(),
            as_signer(&signer),
            &AllowAll,
        ),
    }
    .map_err(pull_error)?;
    let later = format!("`stemma pr submit {}`", entry.number());
    let submitted = destination.map(|destination| {
        let own = own_statement(&entry);
        submit_after(
            &destination,
            &repository,
            &entry,
            own,
            &[own],
            &later,
            key,
            who,
        )
    });
    Ok(stated(entry, submitted))
}

/// Submits the statements of `pull` to `destination` after a command wrote `entry`: every
/// statement of the pull request, so that what an offline clone made before goes along. A
/// failure to collect them names the entry, which is written.
fn submit_pull_after(
    repository: &Repository,
    register: Option<&stemma_core::register::Register>,
    pull: &PullRequest,
    destination: Option<&Destination>,
    key: Option<&Path>,
    who: &Actor,
    entry: &Entry,
) -> Option<(Delivery, Option<Error>)> {
    let destination = destination?;
    // The hash names the pull request even where its number is one that the openings of a
    // fetch share (STEMMA-331).
    let later = format!("`stemma pr submit {}`", short_name(pull.id()));
    let hashes = match hashes_of_pull(repository, register, pull) {
        Ok(hashes) => hashes,
        Err(error) => {
            // The failure keeps its own code: damage of the log or of the set is 5, as it is
            // for the `pr submit` that would collect them again.
            let error = error.reworded(|inner| {
                format!(
                    "entry {} is written and counts in this clone, but its statements could \
                     not be collected for the hub: {inner}; {later} sends them once that is \
                     fixed",
                    entry.number()
                )
            });
            return Some((Delivery::NotSent, Some(error.into())));
        }
    };
    Some(submit_after(
        destination,
        repository,
        entry,
        own_statement(entry),
        &hashes,
        &later,
        key,
        who,
    ))
}

/// Which of the two acts on a pull request `act_on_pull` makes.
#[derive(Clone, Copy)]
enum Act {
    Close,
    Approve,
}

/// Closes or approves a pull request, by the register that the hub judges its statement by when
/// its opening names the repository of a hub (STEMMA-415), and submits its statements there.
fn act_on_pull(request: &PrActRequest, act: Act) -> Result<PrActed, Error> {
    let who = &request.actor;
    let repository = open(&request.repository)?;
    let pull = resolve_acted_on(
        &repository,
        &request.pull,
        request.submitting.remote.as_ref(),
    )?;
    // The destination is known before the entry, so a remote that is missing refuses first.
    let destination = Destination::of_pull(
        &repository,
        &pull,
        request.submitting.remote.as_ref(),
        request.submitting.offline,
    )?;
    // A statement for a hub is made by the register that the hub judges it by (STEMMA-415).
    let register = match &destination {
        Some(destination) => destination.register(&repository)?,
        None => register_of(&repository)?,
    };
    let key = request.key.as_deref();
    let signer = signer_of(register.as_ref(), key)?;
    if let Some(destination) = &destination {
        destination.check_ready(signer.is_some(), key)?;
    }
    let entry = match act {
        Act::Close => repository.close_pull(
            pull.id(),
            who,
            register.as_ref(),
            as_signer(&signer),
            &AllowAll,
        ),
        Act::Approve => repository.approve_pull_from(
            pull.id(),
            destination.as_ref().and_then(Destination::remote_name),
            who,
            register.as_ref(),
            as_signer(&signer),
            &AllowAll,
        ),
    }
    .map_err(pull_error)?;
    let submitted = submit_pull_after(
        &repository,
        register.as_ref(),
        &pull,
        destination.as_ref(),
        key,
        who,
        &entry,
    );
    Ok(PrActed {
        pull,
        stated: stated(entry, submitted),
    })
}

/// Ends an open pull request without a merge, and submits its statements to the hub if its
/// opening names the repository of one.
///
/// # Errors
///
/// A pull request that is not found, a refusal of the destination, and the failure of the core
/// (`pull_error`): nothing is written then.
pub fn pr_close(request: &PrActRequest) -> Result<PrActed, Error> {
    act_on_pull(request, Act::Close)
}

/// Approves the head of an open pull request, and submits its statements to the hub if its
/// opening names the repository of one.
///
/// # Errors
///
/// As [`pr_close`].
pub fn pr_approve(request: &PrActRequest) -> Result<PrActed, Error> {
    act_on_pull(request, Act::Approve)
}

/// The arguments of `pr merge`.
#[derive(Debug, Clone)]
pub struct PrMergeRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The pull request: its number in this clone, or at least 8 hexadecimal digits of the hash
    /// of its opening.
    pub pull: String,
    /// The risk level of the change, for a pull request of this clone only; by default the
    /// strictest one, 3.
    pub level: Option<RiskLevel>,
    /// The remote whose hub the pull request lands on, to pick among the remotes that have the
    /// repository that its opening names.
    pub remote: Option<RemoteName>,
    /// The key file of the actor, for a pull request of a hub.
    pub key: Option<PathBuf>,
}

/// How the pull request was merged.
#[derive(Debug)]
pub enum Merge {
    /// By the local gate, for a pull request of this clone only.
    Local(GateMerge),
    /// On `main` of the hub of `remote`, which the local `main` followed.
    Hub {
        /// The remote.
        remote: RemoteName,
        /// What the merge with the hub did.
        merged: Box<RemoteMerge>,
    },
}

/// The result of `pr merge`: the merge, and what became of the worktree that has `main` checked
/// out.
#[derive(Debug)]
#[must_use = "`failure` may hold a code 3 that the caller reports after the result"]
pub struct PrMerged {
    /// The number of the pull request in this clone.
    pub number: u64,
    /// How it was merged.
    pub merge: Merge,
    /// The number of the entry `pr-merge`.
    pub entry: u64,
    /// The name of the worktree of the call: `main` for the main worktree. `op restore` of the
    /// entry of the switch runs in the worktree that moved.
    pub here: String,
    /// What became of the worktree that has `main` checked out, or why it could not be looked
    /// for.
    pub followed: Result<Followed, WorktreeError>,
    /// The failure to end with although the pull request is merged (code 3): the worktree that
    /// has `main` checked out wrote an entry and did not finish, its move is not known to be on
    /// disk, or it could not be looked for. Repeating `pr merge` does not help then; `switch
    /// main` in that worktree brings it along.
    pub failure: Option<Error>,
}

impl PrMerged {
    /// The result of `pr merge` as one JSON object and a newline (ADR-018): `pull` (its number in
    /// this clone), `entry` (the entry `pr-merge`), `commit` (the commit that `main` names now),
    /// `tip` (the tip of `main` that it was merged onto), `repaired` (whether the call only
    /// recorded a merge that `main` held already), `attempts`, `remote` (the remote of a pull
    /// request of a hub, `null` for one of this clone), `record_entry` (the record entry of the
    /// hub, `null` for a pull request of this clone and for a repair), `main_followed` (whether
    /// the local `main` names `commit`), `anchor` (for a pull request of a hub the anchor that
    /// followed the merge, `{"held", "error"}` as `push --json` writes it, `null` for a pull
    /// request of this clone and for a repair), and `followed`: what became of the worktree that
    /// has `main` checked out, an object with `state` (`no-worktree`, `up-to-date`, `done`,
    /// `behind`, `unknown`, or `failed`; `done` also for a switch that is made and whose flush is
    /// not known), `worktree` (its name, or `null`), `path` (its directory, where `op restore`
    /// of `entry` runs, or `null`), `entry` (the entry of its switch, or `null`), `snapshot` (the
    /// entry that saved its changes first, or `null`), `handled` (for `done`: `nothing`,
    /// `carried`, or `discarded`, what became of the changes of its working-copy commit; `null`
    /// for a switch whose flush is not known, and for every other state), `conflicts` (each path
    /// that the carry left as an open conflict, with `path` and `sides` as `status --json` lists
    /// it), and `reason` (why it stays behind, did not finish, or could not be looked for, or
    /// `null`).
    #[must_use]
    pub fn json(&self) -> String {
        let (commit, tip, repaired, attempts, remote, record_entry, main_followed, anchor) =
            match &self.merge {
                Merge::Local(merged) => (
                    merged.commit,
                    merged.tip,
                    merged.repaired,
                    merged.attempts,
                    None,
                    None,
                    true,
                    None,
                ),
                Merge::Hub { remote, merged } => (
                    merged.commit,
                    merged.tip,
                    merged.repaired,
                    merged.attempts,
                    Some(remote),
                    merged.receipt.as_ref().map(|receipt| receipt.number()),
                    merged.main_followed,
                    merged.anchor.as_ref(),
                ),
            };
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"pull\":{},\"entry\":{},\"commit\":{},\"tip\":{},\
             \"repaired\":{repaired},\"attempts\":{attempts},\"remote\":{},\"record_entry\":{},\
             \"main_followed\":{main_followed},\"anchor\":{},\"followed\":{}}}\n",
            self.number,
            self.entry,
            quote(&commit.to_string()),
            quote(&tip.to_string()),
            json_value(remote),
            json_number(record_entry),
            anchor_json(anchor),
            followed_json(&self.followed)
        )
    }
}

/// What became of the worktree that has `main` checked out, as the field `followed` of
/// [`PrMerged::json`]. A switch that is made and whose flush is not known counts as `done`, as
/// the command says, since it is not to be repeated; the failure of [`PrMerged::failure`] says
/// the rest.
fn followed_json(followed: &Result<Followed, WorktreeError>) -> String {
    let number = |entry: Option<&Entry>| entry.map(Entry::number);
    let mut shown = Shown::default();
    let state = match followed {
        Ok(Followed::NoWorktree) => "no-worktree",
        Ok(Followed::UpToDate { worktree }) => {
            shown.worktree = Some(worktree);
            "up-to-date"
        }
        Ok(Followed::Done {
            worktree,
            path,
            entry,
            snapshot,
            handled,
        }) => {
            shown.worktree = Some(worktree);
            shown.path = Some(path);
            shown.entry = Some(entry.number());
            shown.snapshot = number(snapshot.as_deref());
            shown.handled = Some(handled);
            "done"
        }
        Ok(Followed::Behind {
            worktree,
            path,
            reason,
        }) => {
            shown.worktree = Some(worktree);
            shown.path = Some(path);
            shown.reason = Some(reason.to_string());
            match reason {
                Behind::Failed(error) => {
                    shown.entry = number(error.entry());
                    shown.snapshot = number(error.snapshot());
                    if error.made() {
                        "done"
                    } else {
                        "behind"
                    }
                }
                _ => "behind",
            }
        }
        Ok(Followed::Unknown { damaged }) => {
            shown.reason = Some(format!(
                "the state of these worktrees cannot be read: {}",
                damaged.join(", ")
            ));
            "unknown"
        }
        Err(error) => {
            shown.reason = Some(error.to_string());
            "failed"
        }
    };
    let (handled, conflicts) = match shown.handled {
        None => ("null".to_owned(), conflicts_json(&[])),
        Some(Handled::Nothing) => (quote("nothing"), conflicts_json(&[])),
        Some(Handled::Discarded) => (quote("discarded"), conflicts_json(&[])),
        Some(Handled::Carried { conflicts }) => (quote("carried"), conflicts_json(conflicts)),
    };
    format!(
        "{{\"state\":\"{state}\",\"worktree\":{},\"path\":{},\"entry\":{},\"snapshot\":{},\
         \"handled\":{handled},\"conflicts\":{conflicts},\"reason\":{}}}",
        shown.worktree.map_or_else(|| "null".to_owned(), quote),
        shown.path.map_or_else(
            || "null".to_owned(),
            |path| quote(&path.display().to_string())
        ),
        json_number(shown.entry),
        json_number(shown.snapshot),
        shown
            .reason
            .map_or_else(|| "null".to_owned(), |reason| quote(&reason))
    )
}

/// The fields of [`followed_json`] that a state has; `None` where it has nothing to name.
#[derive(Default)]
struct Shown<'a> {
    worktree: Option<&'a str>,
    path: Option<&'a Path>,
    entry: Option<u64>,
    snapshot: Option<u64>,
    handled: Option<&'a Handled>,
    reason: Option<String>,
}

/// Whether the pull request `pull` lands on `main` of a hub: whether its opening names the
/// repository of a hub. The MCP server passes its key to `pr merge` only then, as the command
/// refuses `--key` for a pull request of this clone (ADR-035, decision 2).
///
/// # Errors
///
/// A repository that cannot be opened, and a pull request that is not found.
pub fn lands_on_hub(
    repository: &Path,
    pull: &str,
    remote: Option<&RemoteName>,
) -> Result<bool, Error> {
    let repository = open(repository)?;
    let pull = resolve_acted_on(&repository, pull, remote)?;
    Ok(pull.repository().is_some())
}

/// Merges a pull request through the gate, and then brings the worktree that has `main` checked
/// out to the new tip (STEMMA-261). The gate moves the branch only; the second step is a switch
/// to `main` in that worktree, with an entry of its own. A worktree stays behind, and the
/// operation still succeeds, whenever the second step wrote nothing: the working copy belongs to
/// another actor, its directory cannot be opened, or the switch was refused (a file in the way, a
/// held lock, a command of the worktree that stopped). The merge is complete then. If the switch
/// wrote an entry and failed after it, or is made and not known to be on disk,
/// [`PrMerged::failure`] holds code 3.
///
/// A pull request whose opening names the repository of a hub lands on `main` of that hub first
/// (STEMMA-317): the merge goes through the remote that has the repository, and the local `main`
/// follows the receipt of the hub. It is never merged by the local gate, which would give the
/// local `main` a commit that the hub does not have.
///
/// # Errors
///
/// A refusal of the arguments, the failure of the gate ([`gate_error`]), and the failure of the
/// merge with a hub ([`remote_merge_error`]).
pub fn pr_merge(request: &PrMergeRequest) -> Result<PrMerged, Error> {
    let who = &request.actor;
    let repository = open(&request.repository)?;
    let pull = resolve_acted_on(&repository, &request.pull, request.remote.as_ref())?;
    let number = pull.number();
    let (merge, entry) = match pull.repository() {
        Some(id) => {
            if request.level.is_some() {
                return Err(ReviewError::refused(format!(
                    "pull request {number} is for the repository {id} of a hub, whose policy at \
                     the tip of `main` sets the level: leave out `--level`; nothing was sent"
                ))
                .into());
            }
            let key = request.key.as_deref().ok_or_else(|| {
                ReviewError::refused(format!(
                    "pull request {number} lands on `main` of a hub, which takes a ref update \
                     signed by the actor: pass `--key KEY_FILE`; nothing was sent"
                ))
            })?;
            let remote = remote_of_pull(&repository, id, request.remote.as_ref())?;
            // The core resolves the pull request again before its first fetch, by the register
            // of `T` as this clone knows it, and judges by that of `T` after each fetch.
            let mode = match register_of_hub(&repository, &remote)? {
                Some(register) => Mode::Enforcing(register),
                None => Mode::Open,
            };
            let merged = merge_remote(&repository, &pull, &mode, &remote, key, who)?;
            let entry = merged.merged.number();
            (
                Merge::Hub {
                    remote,
                    merged: Box::new(merged),
                },
                entry,
            )
        }
        None => {
            if request.remote.is_some() || request.key.is_some() {
                return Err(ReviewError::refused(format!(
                    "pull request {number} counts in this clone only: its opening names no \
                     repository of a hub, so it takes neither `--remote` nor `--key`; nothing was \
                     written"
                ))
                .into());
            }
            let level = request
                .level
                .unwrap_or(RiskLevel::from_number(3).expect("3 is a level"));
            let register = register_of(&repository)?;
            let merged = repository
                .merge_gate(pull.id(), level, register.as_ref(), who, &AllowAll)
                .map_err(gate_error)?;
            let entry = merged.merged.number();
            (Merge::Local(merged), entry)
        }
    };
    let here = repository.worktree_name().unwrap_or("main").to_owned();
    let followed = repository.follow_main(who, &AllowAll);
    let failure = follow_failure(number, entry, &followed).map(Error::from);
    Ok(PrMerged {
        number,
        merge,
        entry,
        here,
        followed,
        failure,
    })
}

/// The failure of the step after a merge that brings the worktree of `main` along (code 3), or
/// `None` if that step wrote nothing or finished: the switch wrote an entry and did not finish,
/// it is made and a flush is not known, or the worktree could not be looked for. The message
/// names the entry `entry` of the merge of pull request `number`.
#[must_use]
pub fn follow_failure(
    number: u64,
    entry: u64,
    followed: &Result<Followed, WorktreeError>,
) -> Option<ReviewError> {
    let failed = |message: String| {
        ReviewError::incomplete(format!(
            "pull request {number} is merged (entry {entry}), but {message}"
        ))
    };
    match followed {
        // The switch wrote an entry and did not finish, or it is made and a flush is not known.
        Ok(Followed::Behind {
            worktree,
            reason: Behind::Failed(error),
            ..
        }) if error.entry().is_some() || error.snapshot().is_some() => {
            let name = mask_controls(worktree);
            if error.made() {
                Some(failed(format!(
                    "the worktree {name} followed `main`, and that is not known to be on disk: \
                     {error}"
                )))
            } else {
                Some(failed(format!(
                    "the worktree {name} did not follow `main`: {error}; `stemma switch main` \
                     there brings it along"
                )))
            }
        }
        Ok(_) => None,
        Err(error) => Some(failed(format!(
            "the worktree that has `main` checked out could not be looked for: {error}; \
             `stemma switch main` there brings it along"
        ))),
    }
}

/// Lands the pull request `pull` on `main` of the remote `remote` (ADR-019, ADR-025). The core
/// finds it by the hash of its opening (STEMMA-331). A missing anchor is a warning on the
/// standard error stream ([`warn_anchor`]). The caller brings the worktree of `main` along.
fn merge_remote(
    repository: &Repository,
    pull: &PullRequest,
    mode: &Mode,
    remote: &RemoteName,
    key: &Path,
    who: &Actor,
) -> Result<RemoteMerge, Error> {
    let number = pull.number();
    let config = named_remote(repository, remote)?;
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
    Ok(merged)
}

/// The failure of the merge of pull request `number` with the hub of `remote` (STEMMA-317): 1 for
/// a refusal (after the fetch of its attempt), 3 if the hub may hold the merge or holds it and
/// the clone did not record it, and 6 for a hub that is busy and a `main` on the hub that moved
/// in every attempt of a merge. The local verdict fails as the local gate does
/// ([`gate_failure`]), the fetch as `fetch`, and the push as `push`.
#[must_use]
pub fn remote_merge_error(
    error: RemoteMergeError,
    number: u64,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> Error {
    let message = error.to_string();
    match error {
        RemoteMergeError::Gate(inner) => gate_failure(*inner, number).into(),
        RemoteMergeError::Fetch(inner) => fetch_error(*inner, remote, address, transport)
            .reworded(|text| format!("the fetch before the merge failed: {text}"))
            .into(),
        RemoteMergeError::Push(inner) => push_failure(message, &inner, remote, address, transport)
            .with_cause(of_push(&inner, remote))
            .into(),
        RemoteMergeError::Unknown(_) if busy(transport) => NetworkError::of_kind(
            format!(
                "{message}; the hub is busy, and a later call can succeed and records the merge \
                 if the hub holds it"
            ),
            FailureKind::Locked,
        )
        .into(),
        RemoteMergeError::Diverged { .. } => NetworkError::refused(message).into(),
        RemoteMergeError::Contended { number, attempts } => {
            NetworkError::of_kind(format!("{message}; try again"), FailureKind::Locked)
                .with_cause(Some(Cause::GateContended {
                    pull: number,
                    attempts,
                }))
                .into()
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

/// A pull request of `pr list`, and the recount of the approvals of an open one.
#[derive(Debug)]
pub struct Listed {
    /// The pull request.
    pub pull: PullRequest,
    /// The approvals that count for its head now, for an open pull request; `None` for one that
    /// has ended. A recount that fails is no failure of the list.
    pub approvals: Option<Result<Recount, PullError>>,
}

impl Listed {
    /// The pull request as one JSON object and a newline (`schema`, ADR-018): `pull` (its number
    /// in this clone), `id` (the hash of its opening), `branch`, `head`, `state` (`open`,
    /// `closed`, or `merged`), `opener` (the actor line), `repository` (the repository of the hub
    /// that the opening names, `null` for a pull request of this clone only), and `approvals`:
    /// `null` for a pull request that has ended, otherwise an object with `count` (the approvals
    /// that count for the head now), `void` (those that do not), `other_head` (those of them for
    /// an older head), and `error` (`null`, or the text of a recount that failed, with the three
    /// numbers `null`).
    #[must_use]
    pub fn json(&self) -> String {
        let pull = &self.pull;
        let state = match pull.state() {
            PullState::Open => "open",
            PullState::Closed { .. } => "closed",
            PullState::Merged { .. } => "merged",
        };
        let approvals = match &self.approvals {
            None => "null".to_owned(),
            Some(Err(error)) => format!(
                "{{\"count\":null,\"void\":null,\"other_head\":null,\"error\":{}}}",
                quote(&error.to_string())
            ),
            Some(Ok(recount)) => format!(
                "{{\"count\":{},\"void\":{},\"other_head\":{},\"error\":null}}",
                recount.count(),
                recount.void().len(),
                recount
                    .void()
                    .iter()
                    .filter(|(_, why)| matches!(why, NotCounted::OtherHead))
                    .count()
            ),
        };
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"pull\":{},\"id\":{},\"branch\":{},\"head\":{},\
             \"state\":\"{state}\",\"opener\":{},\"repository\":{},\"approvals\":{approvals}}}\n",
            pull.number(),
            quote(&pull.id().to_string()),
            quote(pull.branch().as_str()),
            quote(&pull.head().to_string()),
            quote(&pull.opener().to_string()),
            pull.repository()
                .map_or_else(|| "null".to_owned(), |id| quote(&id.to_string())),
        )
    }
}

/// The pull requests, in the order of their openings, with the approvals of the open ones. It
/// only reads. With a `limit`, only the newest `limit` pull requests are kept (`Keep::Last`,
/// ADR-035, decision 8), and only the open ones among them have their approvals recounted.
///
/// # Errors
///
/// A repository that cannot be opened, a register that cannot be read, and a failure to read the
/// pull requests (`pull_error`).
pub fn pr_list(repository: &Path, limit: Option<NonZeroUsize>) -> Result<Bounded<Listed>, Error> {
    let repository = open(repository)?;
    let register = register_of(&repository)?;
    // The list and the recounts come from one reading of the log; the bound is taken before
    // the recount, so that only the kept pull requests are recounted.
    let mut truncated = false;
    let listed = repository
        .pull_requests_recounted(register.as_ref(), |pulls| {
            let kept = bound(pulls, limit, Keep::Last);
            truncated = kept.truncated;
            kept.items
        })
        .map_err(pull_error)?;
    Ok(Bounded {
        items: listed
            .into_iter()
            .map(|(pull, approvals)| Listed { pull, approvals })
            .collect(),
        truncated,
    })
}

#[cfg(test)]
mod tests {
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

    fn no_answer() -> PushError {
        PushError::Transport(TransportError::NoAnswer {
            detail: "the connection closed".to_owned(),
        })
    }

    /// A refusal of the hub keeps its cause through the merge, and a stale answer names what the
    /// update sent. The gate of the core starts another attempt after a stale answer instead
    /// (`gate-contended` in the end); the stale half guards a gate that passes it on.
    #[test]
    fn a_refused_push_of_a_merge_with_a_hub_keeps_its_cause() {
        use stemma_core::protocol::refusal::{
            RefusalReason, Refused, RefusedReference, RefusedReferences,
        };
        use stemma_core::protocol::ErrorMessage;
        use stemma_core::register::Identity;

        use crate::cause::tests::{commit, hash, stale_json, stale_push};

        let merge = |error: PushError| {
            remote_merge_error(
                RemoteMergeError::Push(Box::new(error)),
                9,
                &origin(),
                &address(),
                &transport(),
            )
        };
        let leased = RefusedReferences::try_new(vec![RefusedReference::try_new(
            "heads/feat".parse().unwrap(),
            RefusalReason::Leased {
                holder: Identity::human("alice").unwrap(),
                expires: 1_700_000_000,
            },
        )
        .unwrap()])
        .unwrap();
        let refused = merge(PushError::Refused(ErrorMessage::Refused(
            Refused::References(leased),
        )));
        assert_eq!(refused.code(), 1);
        assert_eq!(
            refused.failure_cause().map(|cause| cause.kind()),
            Some("lease-held")
        );
        let (old, found) = (commit(1), commit(2));
        let (previous, entry) = (hash("ab"), hash("cd"));
        let stale = merge(stale_push(old, previous, found, entry));
        assert_eq!(stale.code(), 1);
        assert_eq!(
            stale.failure_cause().unwrap().json(),
            stale_json(old, previous, found, entry)
        );
    }

    #[test]
    fn each_failure_of_a_merge_with_a_hub_has_its_exit_code() {
        let merged = |error: RemoteMergeError| {
            let failed = remote_merge_error(error, 9, &origin(), &address(), &transport());
            (failed.code(), failed.to_string())
        };
        let (code, _) = merged(RemoteMergeError::Contended {
            number: 9,
            attempts: 8,
        });
        assert_eq!(code, 6);
        let contended = remote_merge_error(
            RemoteMergeError::Contended {
                number: 9,
                attempts: 8,
            },
            9,
            &origin(),
            &address(),
            &transport(),
        );
        assert_eq!(
            contended.failure_cause().map(|cause| cause.json()),
            Some("{\"kind\":\"gate-contended\",\"pull\":9,\"attempts\":8}".to_owned())
        );

        let (code, text) = merged(RemoteMergeError::Unknown(Box::new(no_answer())));
        assert_eq!(code, 3);
        assert!(text.contains("records it"), "{text}");

        // A refusal of the hub inside the merge keeps the code of the push.
        let (code, text) = merged(RemoteMergeError::Push(Box::new(PushError::HubKey(
            HubKeyError::NotPinned,
        ))));
        assert_eq!(code, 1);
        assert!(text.contains("stemma remote pin origin"), "{text}");
    }

    #[test]
    fn a_worktree_that_could_not_be_looked_for_after_a_merge_is_code_3() {
        let failed = follow_failure(
            4,
            12,
            &Err(WorktreeError::Refs(stemma_core::refs::RefError::NoHead {
                path: PathBuf::from("HEAD"),
            })),
        )
        .expect("a failure");
        assert_eq!(failed.code(), 3);
        assert!(
            failed
                .to_string()
                .starts_with("pull request 4 is merged (entry 12), but"),
            "{failed}"
        );
        assert!(follow_failure(4, 12, &Ok(Followed::NoWorktree)).is_none());
    }
}
