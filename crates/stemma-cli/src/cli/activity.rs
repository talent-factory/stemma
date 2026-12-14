//! `activity`: what a key did on the hub of a remote in a range of record numbers (ADR-003,
//! STEMMA-314), the tool after the theft of a key. The command reads the record and the held
//! statements of the hub and lists the record entries that the key signed, the statements that
//! it signed, and the moves of `main` that rested on those statements
//! (`Repository::key_activity`). It writes nothing, takes no lock of the clone, and proposes
//! nothing: a revert or a purge stays with the humans.
//!
//! Exit codes (chapter 12): 0 for a report, also an empty one; 1 for a refusal, a failure of
//! the hub, an unreachable one among them, a key file that cannot be read, a range that is not
//! one, and a hub that took a merge while the report read it; 5 for damage, of the clone or of
//! the record or the statements that the hub answered with; 6 for a hub that is busy, limits
//! the requests, or fails as a gateway (502).

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write;
use std::path::PathBuf;

use clap::Args;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::protocol::held::{HeldStatement, Range};
use stemma_core::protocol::record::RecordEntry;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{ActivityError, KeyActivity, KeyMove, RestedMove};
use stemma_core::AllowAll;

use super::network::{connect, parse_remote_name, with_status, NetworkError};
use super::statements::{held_json, hub_error, kind_name, named_remote, short_name, write_out};
use super::{actor, mask_controls, open, read_public_key, short_id, CliError, ACTOR_ENV};
use crate::op_log::{quote, JSON_SCHEMA};

#[derive(Debug, Args)]
pub(super) struct ActivityArgs {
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

    /// The key file for the sign-in, for a remote that asks for one
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,

    /// Print the report as one JSON object (ADR-018)
    #[arg(long)]
    json: bool,

    /// The remote whose hub holds the record
    #[arg(long, value_name = "NAME", default_value = "origin", value_parser = parse_remote_name)]
    remote: RemoteName,

    /// The first record number of the range
    #[arg(long, value_name = "N", default_value_t = 1)]
    from: u64,

    /// The last record number of the range; without it, the range runs to the end of the record
    #[arg(long, value_name = "N")]
    to: Option<u64>,

    /// The file of the Ed25519 public key that the report is about (a `.pub` file), of the type
    /// `ssh-ed25519` or `sk-ssh-ed25519@openssh.com`
    #[arg(value_name = "PUBLIC_KEY_FILE")]
    public_key: PathBuf,
}

/// `activity`: reads the record and the statements of the hub and prints the report.
pub(super) fn activity(args: ActivityArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let range = Range::try_new(args.from, args.to).map_err(|_| {
        NetworkError::refused(format!(
            "`--from {}{}` is no range: record numbers count from 1, and `--to` does not lie \
             before `--from`; nothing was read",
            args.from,
            args.to.map_or_else(String::new, |to| format!(" --to {to}"))
        ))
    })?;
    let key = read_public_key(&args.public_key)?;
    let who = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let config = named_remote(&repository, &args.remote)?;
    let mut transport = connect(&config, args.key.as_deref())?;
    let report = repository
        .key_activity(&args.remote, &key, range, &mut transport, &who, &AllowAll)
        .map_err(|error| {
            let message = error.to_string();
            match error {
                // Damage that the hub answered with is exit 5, of the statements as of the
                // record.
                damaged if damaged.is_hub_damage() => {
                    with_status(message, FailureKind::Damaged, &transport)
                }
                ActivityError::Read(inner) => hub_error(
                    &inner,
                    &args.remote,
                    &config.address,
                    &transport,
                    "nothing was read",
                ),
                ActivityError::Store(inner) => NetworkError::of_kind(message, inner.kind()),
                _ => with_status(message, FailureKind::Other, &transport),
            }
        })?;
    let text = if args.json {
        json(&args.remote, &report)
    } else {
        human(&args.remote, &report)
    };
    write_out(out, &text)
}

/// The range as people read it.
fn range_text(range: &Range) -> String {
    match range.last() {
        Some(last) if last == range.first() => format!("record entry {last}"),
        Some(last) => format!("record entries {} to {last}", range.first()),
        None => format!("record entries from {} on", range.first()),
    }
}

/// One line of an entry: its number, its time, its actor, and its moves.
fn entry_line(entry: &RecordEntry) -> String {
    let moves: Vec<String> = entry
        .update()
        .payload()
        .moves()
        .iter()
        .map(|moved| {
            let commit = |commit: Option<_>| commit.map_or_else(|| "-".to_owned(), short_id);
            format!(
                "{} {} -> {}",
                mask_controls(&moved.name().to_string()),
                commit(moved.old_commit()),
                commit(moved.new_commit())
            )
        })
        .collect();
    format!(
        "{} at {} by {}: {}",
        entry.number(),
        entry.time(),
        mask_controls(&entry.actor().to_string()),
        moves.join(", ")
    )
}

/// What follows the line of an entry whose commits this clone does not hold.
fn gone_text(moved: &KeyMove) -> String {
    if moved.checkable() {
        return String::new();
    }
    let commits: Vec<String> = moved.gone.iter().map(|commit| short_id(*commit)).collect();
    format!(
        "; no longer checkable here: this clone does not hold {} (a purge may have removed \
         them)",
        commits.join(", ")
    )
}

fn statement_line(held: &HeldStatement) -> String {
    format!(
        "{} {}: held as {} at {} (record {}, {})",
        kind_name(held.statement().kind()),
        short_name(held.hash()),
        held.number(),
        held.time(),
        held.record(),
        mask_controls(&held.actor().to_string())
    )
}

fn human(remote: &RemoteName, report: &KeyActivity) -> String {
    let last = match report.last {
        0 => "the record of the hub has no entry".to_owned(),
        last => format!("the last entry of the record is {last}"),
    };
    let mut text = format!(
        "The key {} in the {} of `{remote}`; {last}.\n",
        report.key.fingerprint(),
        range_text(&report.range),
    );
    text.push_str("Record entries that the key signed:\n");
    if report.moves.is_empty() {
        text.push_str("  none\n");
    }
    for moved in &report.moves {
        let _ = writeln!(text, "  {}{}", entry_line(&moved.entry), gone_text(moved));
    }
    text.push_str("Statements that the key signed:\n");
    if report.statements.is_empty() {
        text.push_str("  none\n");
    }
    for held in &report.statements {
        let _ = writeln!(text, "  {}", statement_line(held));
    }
    text.push_str("Moves of `main` that rested on them:\n");
    if report.rested.is_empty() {
        text.push_str("  none\n");
    }
    for rested in &report.rested {
        let on: Vec<String> = rested
            .statements
            .iter()
            .map(|hash| short_name(*hash))
            .collect();
        let _ = writeln!(
            text,
            "  {}, evidence {}, on {}{}",
            entry_line(&rested.moved.entry),
            short_name(rested.evidence),
            on.join(", "),
            gone_text(&rested.moved)
        );
    }
    text.push_str("Nothing was changed; a revert or a purge is for the humans to decide.\n");
    text
}

fn entry_json(moved: &KeyMove) -> String {
    let entry = &moved.entry;
    let refs: Vec<String> = entry
        .update()
        .payload()
        .moves()
        .iter()
        .map(|one| {
            let or_null =
                |value: Option<String>| value.map_or_else(|| "null".to_owned(), |v| quote(&v));
            format!(
                "{{\"name\":{},\"old\":{},\"new\":{},\"evidence\":{}}}",
                quote(&one.name().to_string()),
                or_null(one.old_commit().map(|c| c.to_string())),
                or_null(one.new_commit().map(|c| c.to_string())),
                or_null(one.evidence().map(|e| e.to_string()))
            )
        })
        .collect();
    let gone: Vec<String> = moved.gone.iter().map(|c| quote(&c.to_string())).collect();
    format!(
        "{{\"number\":{},\"hash\":{},\"time\":{},\"actor\":{},\"refs\":[{}],\
         \"checkable\":{},\"gone\":[{}]}}",
        entry.number(),
        quote(&entry.hash().to_string()),
        entry.time(),
        quote(&entry.actor().to_string()),
        refs.join(","),
        moved.checkable(),
        gone.join(",")
    )
}

fn statement_json(held: &HeldStatement) -> String {
    format!(
        "{{\"hash\":{},\"kind\":{},\"held\":{}}}",
        quote(&held.hash().to_string()),
        quote(&kind_name(held.statement().kind())),
        held_json(held)
    )
}

fn rested_json(rested: &RestedMove) -> String {
    let on: Vec<String> = rested
        .statements
        .iter()
        .map(|hash| quote(&hash.to_string()))
        .collect();
    format!(
        "{{\"entry\":{},\"evidence\":{},\"statements\":[{}]}}",
        entry_json(&rested.moved),
        quote(&rested.evidence.to_string()),
        on.join(",")
    )
}

fn json(remote: &RemoteName, report: &KeyActivity) -> String {
    let moves: Vec<String> = report.moves.iter().map(entry_json).collect();
    let statements: Vec<String> = report.statements.iter().map(statement_json).collect();
    let rested: Vec<String> = report.rested.iter().map(rested_json).collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"key\":{},\"fingerprint\":{},\
         \"from\":{},\"to\":{},\"last\":{},\"moves\":[{}],\"statements\":[{}],\
         \"rested\":[{}]}}\n",
        quote(remote.as_str()),
        quote(&report.key.to_openssh()),
        quote(&report.key.fingerprint().to_string()),
        report.range.first(),
        report
            .range
            .last()
            .map_or_else(|| "null".to_owned(), |last| last.to_string()),
        report.last,
        moves.join(","),
        statements.join(","),
        rested.join(",")
    )
}
