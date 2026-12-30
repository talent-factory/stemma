//! The commands of the review path: `pr`, `check`, and `lease` (ADR-004, ADR-019).
//!
//! The operations, and the mapping of the failures of the merge gate, of a check, and of the
//! lease to their exit codes, are in the layer (`stemma_api::pr`, `stemma_api::check`,
//! `stemma_api::lease`, and `stemma_api::review`; ADR-034, ADR-039). This module reads the
//! arguments, builds the request, and prints the result as text, or, for the commands of `pr` and
//! `check` and for `lease show`, with `--json` as the JSON of the layer.
//!
//! Exit codes follow the rest of the program: 1 for a refusal, 5 for damage, 6 for a lock that is
//! held (try again), and 3 if an entry is written and the rest of the command could not finish: a
//! proof of `lease override` that is not written, a lease file that is not replaced, or a merge
//! whose move is not flushed. What to do after 3 depends on the command: `pr merge` repeated
//! finishes the move, unless the message says that the pull request is merged and a worktree did
//! not follow `main` (then `switch main` in that worktree brings it along), and a repeated
//! `lease` command decides again from the lease file. The exception is a `lease override` that
//! replaced the lease file and could not prove its entry (`HOLD_WITHOUT_PROOF` of the layer). A
//! result that cannot be written after an entry is code 3 as well.

use std::ffi::OsString;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand};

use stemma_api as api;
use stemma_api::list::{bound, Keep};
use stemma_api::pr::{Delivery, Merge, Stated};
use stemma_core::lease::DEFAULT_MINUTES;
use stemma_core::oplog::CheckResult;
use stemma_core::policy::RiskLevel;
use stemma_core::pull::{NotCounted, PullState};
use stemma_core::remote::RemoteName;
use stemma_core::repository::{Behind, Followed, GateMerge, RemoteMerge, Revision};

use super::network::parse_remote_name;
use super::statements::{self, short_name, submissions_text, PrShowArgs, PrSubmitArgs};
use super::{
    actor, handled_text, mask_controls, parse_revision, saved_text, short_id, CliError, ACTOR_ENV,
};

pub(super) use stemma_api::review::ReviewError;

/// The directory of the repository and the actor, the two arguments that every command has.
#[derive(Debug, Args)]
pub(super) struct Common {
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
    /// environment sets STEMMA_ACTOR (the commands that only read ignore it)
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

/// The key that signs, for a command that makes a signed statement or writes an entry whose rule
/// depends on who acts.
#[derive(Debug, Args)]
pub(super) struct Signing {
    /// The key file of the actor, for `ssh-keygen -Y sign`: the private key, or the public key if
    /// `ssh-agent` holds it. Required in an enforcing repository, where the command signs; an
    /// open repository has no register and does not read it
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub(super) enum PrCommand {
    /// Open a pull request that would merge a branch into `main`
    Open(PrOpenArgs),
    /// End an open pull request without a merge
    Close(PrNumberArgs),
    /// Approve the head of an open pull request
    Approve(PrApproveArgs),
    /// Merge an open pull request into `main` through the merge gate
    Merge(PrMergeArgs),
    /// List the pull requests, in the order of their openings
    List(PrListArgs),
    /// Submit the statements of a pull request to its hub
    Submit(PrSubmitArgs),
    /// Show a pull request and its statements, with the lines of the hub
    Show(PrShowArgs),
}

/// Where the statement of a command goes besides this clone (STEMMA-312).
#[derive(Debug, Args)]
pub(super) struct Submitting {
    /// Make the statement for the hub of this remote and submit it at once. `pr approve` and
    /// `pr close` make it for the repository that the opening names, and take this option only
    /// to pick among the remotes of that repository
    #[arg(long, value_name = "NAME", value_parser = parse_remote_name)]
    remote: Option<RemoteName>,

    /// Make the statement for the hub, but do not submit it now; `pr submit` sends it later
    #[arg(long)]
    offline: bool,
}

/// The pull request that a command acts on.
#[derive(Debug, Args)]
pub(super) struct PullArg {
    /// The pull request: its number in this clone, as `pr list` shows it, or at least 8
    /// hexadecimal digits of the hash of its opening
    #[arg(value_name = "PULL")]
    pull: String,
}

#[derive(Debug, Args)]
pub(super) struct PrOpenArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    signing: Signing,

    /// The branch to merge; its tip at this moment is the head of the pull request
    #[arg(value_name = "BRANCH")]
    branch: String,

    /// A reviewer, an actor line of the register; repeat the flag for more than one
    #[arg(long = "reviewer", value_name = "ACTOR")]
    reviewers: Vec<String>,

    /// A commit that this pull request repairs (a revision: a commit ID, a branch, a tag, or a
    /// remote reference `remotes/REMOTE/heads/NAME` or `remotes/REMOTE/tags/NAME`)
    #[arg(long, value_name = "COMMIT", value_parser = parse_revision)]
    repairs: Option<Revision>,

    #[command(flatten)]
    submitting: Submitting,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct PrNumberArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    signing: Signing,

    #[command(flatten)]
    pull: PullArg,

    #[command(flatten)]
    submitting: Submitting,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct PrApproveArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    signing: Signing,

    #[command(flatten)]
    pull: PullArg,

    #[command(flatten)]
    submitting: Submitting,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct PrMergeArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    pull: PullArg,

    /// The risk level of the change, from 0 to 3, for a pull request of this clone only. The rule
    /// table of the gate asks for the checks that this level needs. The policy file does not
    /// derive the level yet, so the default is the strictest one, 3. A pull request of a hub is
    /// judged by the policy of the tip of `main` on the hub and takes no level
    #[arg(long, value_name = "LEVEL", value_parser = clap::value_parser!(u32).range(0..=3))]
    level: Option<u32>,

    /// The remote whose hub the pull request lands on, to pick among the remotes that have the
    /// repository that its opening names; a pull request of this clone only takes none
    #[arg(long, value_name = "NAME", value_parser = parse_remote_name)]
    remote: Option<RemoteName>,

    /// The key file of the actor, for a pull request of a hub: it signs the ref update that moves
    /// `main` on the hub, the anchor of the log, and the sign-in of a remote that asks for one
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct PrListArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    listing: Listing,
}

/// The options of a list in the order of its entries (`pr list`, `check list`).
#[derive(Debug, Args)]
pub(super) struct Listing {
    /// The number of items to list, the newest ones, still in their order; without it, every
    /// item is listed
    #[arg(short = 'n', long, value_name = "N")]
    limit: Option<NonZeroUsize>,

    /// Write one JSON object per item instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
pub(super) enum CheckCommand {
    /// Write the result of a check run for a commit
    Record(CheckRecordArgs),
    /// List the results of the checks, in the order of their entries
    List(CheckListArgs),
}

#[derive(Debug, Args)]
pub(super) struct CheckRecordArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    signing: Signing,

    /// The commit that was tested (a revision: a commit ID, a branch, a tag, or a remote
    /// reference `remotes/REMOTE/heads/NAME` or `remotes/REMOTE/tags/NAME`)
    #[arg(value_name = "COMMIT", value_parser = parse_revision)]
    commit: Revision,

    /// The result of the run
    #[arg(long, value_name = "RESULT", value_parser = ["pass", "fail"])]
    result: String,

    /// The tip of `main` that the commit was merged onto for the run; without it, the commit was
    /// tested as it is
    #[arg(long, value_name = "COMMIT", value_parser = parse_revision)]
    base: Option<Revision>,

    #[command(flatten)]
    submitting: Submitting,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct CheckListArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    listing: Listing,
}

#[derive(Debug, Subcommand)]
pub(super) enum LeaseCommand {
    /// Show who holds the lease of a branch
    Show(LeaseShowArgs),
    /// Take the lease of a branch: acquire it if it is free or expired, renew it if you hold it
    Take(LeaseTakeArgs),
    /// Give the lease back
    Release(LeaseBranchArgs),
    /// Take the lease from another actor (owner only), and say why
    Override(LeaseOverrideArgs),
}

#[derive(Debug, Args)]
pub(super) struct LeaseShowArgs {
    #[command(flatten)]
    common: Common,

    /// The branch
    #[arg(value_name = "BRANCH")]
    branch: String,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(super) struct LeaseBranchArgs {
    #[command(flatten)]
    common: Common,

    /// The branch
    #[arg(value_name = "BRANCH")]
    branch: String,
}

#[derive(Debug, Args)]
pub(super) struct LeaseTakeArgs {
    #[command(flatten)]
    common: Common,

    /// The branch
    #[arg(value_name = "BRANCH")]
    branch: String,

    /// How long the lease lasts, in minutes
    #[arg(long, value_name = "MINUTES", default_value_t = DEFAULT_MINUTES, value_parser = clap::value_parser!(u32).range(1..))]
    minutes: u32,
}

#[derive(Debug, Args)]
pub(super) struct LeaseOverrideArgs {
    #[command(flatten)]
    common: Common,

    #[command(flatten)]
    signing: Signing,

    /// The branch
    #[arg(value_name = "BRANCH")]
    branch: String,

    /// Why the lease is taken: one line, at most 1 KiB
    #[arg(long, value_name = "TEXT")]
    reason: String,

    /// How long the lease of the owner lasts, in minutes
    #[arg(long, value_name = "MINUTES", default_value_t = DEFAULT_MINUTES, value_parser = clap::value_parser!(u32).range(1..))]
    minutes: u32,
}

impl Submitting {
    fn request(&self) -> api::pr::Submitting {
        api::pr::Submitting {
            remote: self.remote.clone(),
            offline: self.offline,
        }
    }
}

/// Writes the result. A closed pipe is no failure unless an entry is written; a failed write
/// after an entry is code 3, as the entry stands.
fn write_out(out: &mut dyn Write, text: &str, made: Option<u64>) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe && made.is_none() => Ok(()),
        Err(error) => Err(match made {
            Some(entry) => ReviewError::incomplete(format!(
                "entry {entry} is written, but the result could not be written: {error}"
            )),
            None => ReviewError::refused(format!("cannot write the result: {error}")),
        }
        .into()),
        Ok(()) => Ok(()),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

pub(super) fn pr(command: PrCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        PrCommand::Open(args) => pr_open(args, out),
        PrCommand::Close(args) => pr_close(args, out),
        PrCommand::Approve(args) => pr_approve(args, out),
        PrCommand::Merge(args) => pr_merge(args, out),
        PrCommand::List(args) => pr_list(args, out),
        PrCommand::Submit(args) => statements::pr_submit(args, out),
        PrCommand::Show(args) => statements::pr_show(args, out),
    }
}

/// `pr open`: the operation is [`api::pr::pr_open`].
fn pr_open(args: PrOpenArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let branch = args.branch.clone();
    let json = args.json;
    let stated = api::pr::pr_open(&api::pr::PrOpenRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        key: args.signing.key,
        branch: args.branch,
        reviewers: args.reviewers,
        repairs: args.repairs,
        submitting: args.submitting.request(),
    })?;
    if json {
        let text = stated.opened_json(&branch);
        return finish(out, text, stated, false);
    }
    let entry = &stated.entry;
    let id = entry
        .statement()
        .map_or_else(String::new, |hash| format!(" ({})", short_name(hash)));
    // The layer refuses a branch whose name is not valid, so the text is the name.
    let text = format!(
        "Opened pull request {}{id} for branch {branch}.\n",
        entry.number()
    );
    finish(out, text, stated, true)
}

/// The lines of the submission of a statement for a hub.
fn delivery_text(delivery: &Delivery) -> String {
    match delivery {
        Delivery::Kept { later, to, .. } => {
            format!("The statement counts in this clone; {later} sends it to {to}.\n")
        }
        Delivery::Sent {
            remote,
            submitted,
            finished,
        } if *finished || !submitted.is_empty() => {
            let mut text = format!("Submitted to `{remote}`:\n");
            text.push_str(&submissions_text(submitted));
            text
        }
        Delivery::Sent { .. } | Delivery::NotSent => String::new(),
    }
}

/// Writes the line of a command that wrote an entry, with the lines of its submission if
/// `delivery` asks for them (the object of `--json` holds its submission itself), and ends with
/// the failure of the submission if it did not finish or the hub refused the statement of the
/// command.
fn finish(
    out: &mut dyn Write,
    mut text: String,
    stated: Stated,
    delivery: bool,
) -> Result<(), CliError> {
    if let (true, Some(submitted)) = (delivery, &stated.delivery) {
        text.push_str(&delivery_text(submitted));
    }
    match stated.failure {
        Some(error) => {
            // The error names the entry, and is what the command ends with; a failed write of
            // the lines before it does not replace it.
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            Err(error.into())
        }
        None => write_out(out, &text, Some(stated.entry.number())),
    }
}

/// The request of `pr close` and `pr approve`.
fn act_request(
    common: Common,
    signing: Signing,
    pull: PullArg,
    submitting: &Submitting,
) -> Result<api::pr::PrActRequest, CliError> {
    Ok(api::pr::PrActRequest {
        actor: actor(common.actor)?,
        repository: common.repository,
        key: signing.key,
        pull: pull.pull,
        submitting: submitting.request(),
    })
}

/// `pr close`: the operation is [`api::pr::pr_close`].
fn pr_close(args: PrNumberArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let request = act_request(args.common, args.signing, args.pull, &args.submitting)?;
    let closed = api::pr::pr_close(&request)?;
    if args.json {
        let text = closed.json();
        return finish(out, text, closed.stated, false);
    }
    let text = format!(
        "Closed pull request {} ({}).\n",
        closed.pull.number(),
        short_name(closed.pull.id())
    );
    finish(out, text, closed.stated, true)
}

/// `pr approve`: the operation is [`api::pr::pr_approve`].
fn pr_approve(args: PrApproveArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let request = act_request(args.common, args.signing, args.pull, &args.submitting)?;
    let approved = api::pr::pr_approve(&request)?;
    if args.json {
        let text = approved.json();
        return finish(out, text, approved.stated, false);
    }
    let text = format!(
        "Approved the head of pull request {} ({}).\n",
        approved.pull.number(),
        short_name(approved.pull.id())
    );
    finish(out, text, approved.stated, true)
}

/// The line of a merge by the local gate.
fn local_merge_text(number: u64, merged: &GateMerge) -> String {
    if merged.repaired {
        format!(
            "Recorded the merge of pull request {}: main held the change already, at {}.\n",
            number,
            short_id(merged.commit)
        )
    } else {
        format!(
            "Merged pull request {} into main: {} on top of {}.\n",
            number,
            short_id(merged.commit),
            short_id(merged.tip)
        )
    }
}

/// The lines of a merge with a hub.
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

/// `pr merge`: the operation is [`api::pr::pr_merge`]; this prints the merge and what became
/// of the worktree that has `main` checked out. A worktree that stays behind is a line, and the
/// command still ends with 0; a failure of that step after the merge (code 3) comes after the
/// lines of the merge.
fn pr_merge(args: PrMergeArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let json = args.json;
    let merged = api::pr::pr_merge(&api::pr::PrMergeRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        pull: args.pull.pull,
        level: args.level.map(|level| {
            RiskLevel::from_number(level).expect("the parser limits the level to 0..=3")
        }),
        remote: args.remote,
        key: args.key,
    })?;
    let number = merged.number;
    if json {
        let text = merged.json();
        return match merged.failure {
            // The message of the error names the entry of the merge, as below.
            Some(error) => {
                let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
                Err(error.into())
            }
            None => write_out(out, &text, Some(merged.entry)),
        };
    }
    let mut text = match &merged.merge {
        Merge::Local(done) => local_merge_text(number, done),
        Merge::Hub { remote, merged } => remote_merge_text(number, remote, merged),
    };
    let stays = "it stays on the old tip, and `stemma switch main` there brings it along";
    // `op restore` of the entry of the switch runs in the worktree that moved.
    let undo = |worktree: &str, path: &std::path::Path, entry: u64| {
        if worktree == merged.here {
            format!("To undo it: stemma op restore {entry}\n")
        } else {
            format!(
                "To undo it: stemma op restore {entry} -C {}\n",
                mask_controls(&path.display().to_string())
            )
        }
    };
    match &merged.followed {
        // A worktree that could not be looked for is the failure of the layer.
        Ok(Followed::NoWorktree | Followed::UpToDate { .. }) | Err(_) => {}
        Ok(Followed::Done {
            worktree,
            path,
            snapshot,
            entry,
            handled,
        }) => text.push_str(&format!(
            "{}Brought the working copy of the worktree {} to the tip of main as entry {}\n{}{}",
            saved_text(snapshot.as_deref()),
            mask_controls(worktree),
            entry.number(),
            handled_text(handled, true),
            undo(worktree, path, entry.number())
        )),
        // The switch wrote an entry and did not finish, or it is made and a flush is not known:
        // the failure of the layer says so, and a switch that is made names its entry here.
        Ok(Followed::Behind {
            worktree,
            path,
            reason: Behind::Failed(error),
        }) if error.entry().is_some() || error.snapshot().is_some() => {
            if let (true, Some(entry)) = (error.made(), error.entry()) {
                text.push_str(&format!(
                    "{}Brought the working copy of the worktree {} to the tip of main as entry \
                     {}\n{}",
                    saved_text(error.snapshot()),
                    mask_controls(worktree),
                    entry.number(),
                    undo(worktree, path, entry.number())
                ));
            }
        }
        Ok(Followed::Behind {
            worktree,
            path,
            reason,
        }) => {
            // Nothing of the second step was written: the worktree stays as it was.
            let why = match reason {
                Behind::Failed(error) => format!("but it did not follow: {error}"),
                other => format!("and {other}"),
            };
            text.push_str(&format!(
                "The worktree {} at {} has main checked out, {why}; {stays}.\n",
                mask_controls(worktree),
                mask_controls(&path.display().to_string())
            ));
        }
        Ok(Followed::Unknown { damaged }) => text.push_str(&format!(
            "The state of these worktrees cannot be read: {}. One of them may have main checked \
             out and stay on the old tip; `stemma worktree list` says what is damaged.\n",
            mask_controls(&damaged.join(", "))
        )),
    }
    match merged.failure {
        // The message of the error names the entry of the merge too, so a failure to write the
        // result is not reported on top of it.
        Some(error) => {
            let _ = out.write_all(text.as_bytes());
            Err(error.into())
        }
        None => write_out(out, &text, Some(merged.entry)),
    }
}

/// `pr list`: the operation is [`api::pr::pr_list`].
fn pr_list(args: PrListArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let listing = args.listing;
    let pulls = api::pr::pr_list(&args.common.repository, listing.limit)?;
    let mut text = String::new();
    for listed in pulls.items {
        if listing.json {
            text.push_str(&listed.json());
            continue;
        }
        let pull = &listed.pull;
        let state = match pull.state() {
            PullState::Open => "open",
            PullState::Closed { .. } => "closed",
            PullState::Merged { .. } => "merged",
        };
        let approvals = match &listed.approvals {
            None => String::new(),
            Some(Err(error)) => format!(" approvals unknown ({error})"),
            Some(Ok(recount)) => {
                let void = recount.void().len();
                let older = recount
                    .void()
                    .iter()
                    .filter(|(_, why)| matches!(why, NotCounted::OtherHead))
                    .count();
                if void == 0 {
                    format!(" approvals {}", recount.count())
                } else {
                    format!(
                        " approvals {} ({void} void, {older} for an older head)",
                        recount.count()
                    )
                }
            }
        };
        let hub = if pull.repository().is_some() {
            " hub"
        } else {
            ""
        };
        text.push_str(&format!(
            "{} {state} {} {} by {}{approvals} id {}{hub}\n",
            pull.number(),
            mask_controls(pull.branch().as_str()),
            short_id(*pull.head()),
            mask_controls(&pull.opener().to_string()),
            short_name(pull.id()),
        ));
    }
    write_out(out, &text, None)
}

pub(super) fn check(command: CheckCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        CheckCommand::Record(args) => check_record(args, out),
        CheckCommand::List(args) => check_list(args, out),
    }
}

/// `check record`: the operation is [`api::check::check_record`].
fn check_record(args: CheckRecordArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let result = if args.result == "pass" {
        CheckResult::Pass
    } else {
        CheckResult::Fail
    };
    let json = args.json;
    let recorded = api::check::check_record(&api::check::CheckRecordRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        key: args.signing.key,
        commit: args.commit,
        result,
        base: args.base,
        submitting: args.submitting.request(),
    })?;
    if json {
        let text = recorded.json();
        return finish(out, text, recorded.stated, false);
    }
    let text = format!(
        "Recorded {} for {} in entry {}.\n",
        result.name(),
        short_id(recorded.commit),
        recorded.stated.entry.number()
    );
    finish(out, text, recorded.stated, true)
}

/// `check list`: the operation is [`api::check::checks`].
fn check_list(args: CheckListArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let listing = args.listing;
    let checks = bound(
        api::check::checks(&args.common.repository)?,
        listing.limit,
        Keep::Last,
    );
    let mut text = String::new();
    for check in &checks.items {
        if listing.json {
            text.push_str(&api::check::json(check));
            continue;
        }
        let base = check.base().map_or_else(
            || "as it is".to_owned(),
            |base| format!("on {}", short_id(*base)),
        );
        text.push_str(&format!(
            "{} {} {} {base} by {}\n",
            check.number(),
            check.result().name(),
            short_id(*check.commit()),
            mask_controls(&check.writer().to_string()),
        ));
    }
    write_out(out, &text, None)
}

pub(super) fn lease(command: LeaseCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        LeaseCommand::Show(args) => lease_show(args, out),
        LeaseCommand::Take(args) => lease_take(args, out),
        LeaseCommand::Release(args) => lease_release(args, out),
        LeaseCommand::Override(args) => lease_override(args, out),
    }
}

fn minutes_left(expires: i64) -> i64 {
    ((expires - now()).max(0) + 59) / 60
}

/// `lease show`: the operation is [`api::lease::lease_show`].
fn lease_show(args: LeaseShowArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let shown = api::lease::lease_show(&api::lease::LeaseShowRequest {
        repository: args.common.repository,
        branch: args.branch,
    })?;
    if args.json {
        return write_out(out, &shown.json(), None);
    }
    let branch = &shown.branch;
    let text = match &shown.result {
        None => format!("{branch} has no lease.\n"),
        Some(lease) if lease.is_expired(now()) => format!(
            "{branch}: the lease of {} has expired; the next writer takes it over.\n",
            mask_controls(&lease.holder().to_string())
        ),
        Some(lease) => format!(
            "{branch} is held by {}, for {} more minutes.\n",
            mask_controls(&lease.holder().to_string()),
            minutes_left(lease.expires())
        ),
    };
    write_out(out, &text, None)
}

/// `lease take`: the operation is [`api::lease::lease_take`].
fn lease_take(args: LeaseTakeArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let taken = api::lease::lease_take(&api::lease::LeaseTakeRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        branch: args.branch,
        minutes: args.minutes,
    })?;
    let what = match &taken.result.entry {
        None => "Renewed",
        Some(_) => "Took",
    };
    let text = format!(
        "{what} the lease of {} for {} minutes.\n",
        taken.branch, args.minutes
    );
    let entry = taken.result.entry.as_ref().map(|entry| entry.number());
    write_out(out, &text, entry)
}

/// `lease release`: the operation is [`api::lease::lease_release`].
fn lease_release(args: LeaseBranchArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let released = api::lease::lease_release(&api::lease::LeaseReleaseRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        branch: args.branch,
    })?;
    let text = format!("Released the lease of {}.\n", released.branch);
    write_out(out, &text, Some(released.result.number()))
}

/// `lease override`: the operation is [`api::lease::lease_override`].
fn lease_override(args: LeaseOverrideArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let taken = api::lease::lease_override(&api::lease::LeaseOverrideRequest {
        actor: actor(args.common.actor)?,
        repository: args.common.repository,
        key: args.signing.key,
        branch: args.branch,
        reason: args.reason,
        minutes: args.minutes,
    })?;
    let text = format!(
        "Took the lease of {} over for {} minutes.\n",
        taken.branch, args.minutes
    );
    write_out(out, &text, Some(taken.result.number()))
}
