//! The commands of the anchors (ADR-026, STEMMA-313): `op anchor`, which sends the anchor of the
//! tip of the log without a push, `remote verify`, the full check of the record of a hub, and the
//! part of `op verify --hub` that checks the log against the anchors that the hub holds.
//!
//! The operations, their JSON, and their exit codes are in the layer
//! (`stemma_api::anchors`); this module reads the arguments and prints the result for humans or
//! as JSON (ADR-018).
//!
//! Exit codes (chapter 12): 0 when the check holds or the hub confirmed the anchor; 5 for what
//! the commands are there to find, a log that the hub confirmed further or otherwise than it
//! stands (a cut or rewritten tail, also an anchor that the hub holds as contradicting), and a
//! record of the hub that is cut, rewritten, or does not hold; 6 for a lock that is held and a
//! hub that is busy, limits the requests, or fails as a gateway (502); 1 for every other
//! failure, among them a refusal of the hub and a hub that gives no answer of the protocol with
//! another status. None of them writes an entry of the log; `op anchor` keeps the confirmation
//! (`anchors/<remote>`, ADR-009), so a failure after the hub confirmed is 1 or 5 and never 3:
//! the hub holds the anchor, and the next anchor or push sends its own.

use std::io::Write;
use std::path::PathBuf;

use clap::Args;

use stemma_api::utc;
use stemma_core::protocol::anchor::HeldAnchor;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{AnchorCheck, RecordCheck, Repository};

use super::network::{count, parse_remote_name, write_out};
use super::CliError;

/// The name of the remote that the commands take when none is given.
const ORIGIN: &str = "origin";

#[derive(Debug, Args)]
pub(super) struct OpAnchorArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The key file of the actor, for `ssh-keygen -Y sign`: the private key, or the public key
    /// if `ssh-agent` holds it. It signs the anchor and the sign-in of a remote that asks for one
    #[arg(long, value_name = "KEY_FILE")]
    key: PathBuf,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "REMOTE", default_value = ORIGIN, value_parser = parse_remote_name)]
    remote: RemoteName,
}

#[derive(Debug, Args)]
pub(super) struct RemoteVerifyArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The key file of the actor for the sign-in of a remote that asks for one, for `ssh-keygen
    /// -Y sign`: the private key, whose public key is KEY_FILE.pub, or the public key if
    /// `ssh-agent` holds the private one
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "REMOTE", default_value = ORIGIN, value_parser = parse_remote_name)]
    remote: RemoteName,
}

// `op anchor`.

/// Sends the anchor of the tip of the log to the hub of a remote and keeps the confirmation
/// (ADR-026), without a push; the operation is `stemma_api::anchors::op_anchor`.
pub(super) fn op_anchor(args: OpAnchorArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let anchored = stemma_api::anchors::op_anchor(&stemma_api::anchors::OpAnchorRequest {
        repository: args.repository,
        key: args.key,
        remote: args.remote,
    })?;
    let text = if args.json {
        anchored.json()
    } else {
        anchor_text(&anchored.remote, &anchored.held)
    };
    write_out(out, &text, None)
}

fn anchor_text(remote: &RemoteName, held: &HeldAnchor) -> String {
    let tip = held.tip();
    format!(
        "The hub of `{remote}` confirmed entry {} of the log as anchor {} of the log {}, after \
         record entry {}, at {}.\nanchor {}:{}\n",
        tip.number,
        held.number(),
        held.log(),
        held.record(),
        utc(held.time()),
        tip.number,
        tip.hash
    )
}

// `remote verify`.

/// The full check of the record of the hub of a remote (ADR-025, ADR-026); the operation is
/// `stemma_api::anchors::remote_verify`.
pub(super) fn remote_verify(args: RemoteVerifyArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let verified = stemma_api::anchors::remote_verify(&stemma_api::anchors::RemoteVerifyRequest {
        repository: args.repository,
        key: args.key,
        remote: args.remote,
    })?;
    let text = if args.json {
        verified.json()
    } else {
        record_text(&verified.remote, &verified.check)
    };
    write_out(out, &text, None)
}

fn record_text(remote: &RemoteName, check: &RecordCheck) -> String {
    let mut text = if check.entries == 0 {
        format!(
            "The record of `{remote}` holds no entry from entry {}.\n",
            check.first
        )
    } else {
        format!(
            "Checked {} of `{remote}`, from entry {} to {}: the chains and the signatures of \
             the hub hold.\n",
            entries(check.entries, "record entry", "record entries"),
            check.first,
            check.last
        )
    };
    text.push_str(&format!(
        "{} of this log {} in the record with {}.\n",
        receipts(check.receipts),
        if check.receipts == 1 { "is" } else { "are" },
        if check.receipts == 1 {
            "its hash"
        } else {
            "their hashes"
        }
    ));
    if !check.unchecked.is_empty() {
        let one = check.unchecked.len() == 1;
        text.push_str(&format!(
            "{} {} a register commit that this clone does not hold, so {} not \
             checked: {}.\n",
            entries(check.unchecked.len(), "entry", "entries"),
            if one { "names" } else { "name" },
            if one {
                "its actor is"
            } else {
                "their actors are"
            },
            numbers(&check.unchecked)
        ));
    }
    text
}

/// `1 entry`, `2 entries`.
fn entries(number: usize, one: &str, more: &str) -> String {
    format!("{number} {}", if number == 1 { one } else { more })
}

/// `1 receipt`, `2 receipts`, `No receipt`.
fn receipts(number: usize) -> String {
    if number == 0 {
        "No receipt".to_owned()
    } else {
        count(number, "receipt")
    }
}

fn numbers(list: &[u64]) -> String {
    list.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

// `op verify --hub`.

/// The lines of `op verify --hub REMOTE`: the log against the anchors that the hub of `remote`
/// holds for it (ADR-026). `key` signs in where the remote asks for it.
pub(super) fn verify_hub(
    repository: &Repository,
    remote: &RemoteName,
    key: Option<&std::path::Path>,
) -> Result<String, CliError> {
    let check = stemma_api::anchors::verify_hub(repository, remote, key)?;
    Ok(hub_text(remote, &check))
}

fn hub_text(remote: &RemoteName, check: &AnchorCheck) -> String {
    let mut text = match check.last {
        None => format!("The hub of `{remote}` holds no confirmed anchor of this log.\n"),
        Some(last) => format!(
            "The hub of `{remote}` confirmed {} of this log, the last one of entry {}, and the \
             log holds every entry of them with its hash.\n",
            count(check.confirmed, "anchor"),
            last.number
        ),
    };
    if !check.contradictions.is_empty() {
        text.push_str(&format!(
            "It holds {} of this log as contradicting; they block nothing:\n",
            count(check.contradictions.len(), "anchor")
        ));
        for held in &check.contradictions {
            let tip = held.tip();
            text.push_str(&format!(
                "  anchor {}: entry {} with the hash {}, at {}\n",
                held.number(),
                tip.number,
                tip.hash,
                utc(held.time())
            ));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use stemma_api::anchors::record_json;

    use super::*;

    fn origin() -> RemoteName {
        RemoteName::try_new("origin").unwrap()
    }

    #[test]
    fn the_entries_that_the_clone_cannot_check_are_named_in_text_and_json() {
        let check = |unchecked: Vec<u64>| RecordCheck {
            first: 2,
            last: 6,
            entries: 5,
            receipts: 1,
            unchecked,
        };
        let one = record_text(&origin(), &check(vec![4]));
        assert!(
            one.contains("Checked 5 record entries of `origin`, from entry 2 to 6")
                && one.contains("1 receipt of this log is in the record with its hash.")
                && one.contains(
                    "1 entry names a register commit that this clone does not hold, so its \
                     actor is not checked: 4."
                ),
            "{one}"
        );
        let two = record_text(&origin(), &check(vec![4, 6]));
        assert!(
            two.contains("2 entries name a register commit")
                && two.contains("their actors are not checked: 4, 6."),
            "{two}"
        );
        assert!(!record_text(&origin(), &check(Vec::new())).contains("register commit"));
        let json = record_json(&origin(), &check(vec![4, 6]));
        assert!(
            json.contains("\"remote\":\"origin\",\"first\":2,\"last\":6,\"entries\":5,")
                && json.ends_with("\"receipts\":1,\"unchecked\":[4,6]}\n"),
            "{json}"
        );
    }
}
