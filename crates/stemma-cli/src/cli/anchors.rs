//! The commands of the anchors (ADR-026, STEMMA-313): `op anchor`, which sends the anchor of the
//! tip of the log without a push, `remote verify`, the full check of the record of a hub, and the
//! part of `op verify --hub` that checks the log against the anchors that the hub holds.
//!
//! The core builds, checks, and keeps; this module makes the transport from the configuration
//! of the remote, signs in where the remote asks for it, and prints the result for humans or
//! as JSON (ADR-018).
//!
//! Exit codes (chapter 12): 0 when the check holds or the hub confirmed the anchor; 5 for what
//! the commands are there to find, a log that the hub confirmed further or otherwise than it
//! stands (a cut or rewritten tail, also an anchor that the hub holds as contradicting), and a
//! record of the hub that is cut, rewritten, or does not hold; 6 for a lock that is held and a
//! hub that is busy, limits the requests, or fails as a gateway (502); 1 for every other
//! failure, among them a refusal of the hub and a hub that gives no answer of the protocol with
//! another status. None
//! of them writes an entry of the log; `op anchor` keeps the confirmation (`anchors/<remote>`,
//! ADR-009), so a failure after the hub confirmed is 1 or 5 and never 3: the hub holds the
//! anchor, and the next anchor or push sends its own.

use std::io::Write;
use std::path::PathBuf;

use clap::Args;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::protocol::anchor::{AnchorRefusal, HeldAnchor};
use stemma_core::protocol::record::{RecordError, StandingError};
use stemma_core::protocol::ErrorMessage;
use stemma_core::register::ModeError;
use stemma_core::remote::{RemoteAddress, RemoteName};
use stemma_core::repository::{
    AnchorCheck, AnchorFailure, HubCheckError, LogAnchorError, RecordCheck, Repository,
};
use stemma_core::signature::SshKeygen;
use stemma_remote::HttpTransport;

use super::network::{connect, count, hub_address, key_hint, parse_remote_name, with_status};
use super::network::{renamed, renamed_address, renamed_to, unchanged, write_out, NetworkError};
use super::{open, CliError};
use crate::op_log::{quote, utc, JSON_SCHEMA};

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
/// (ADR-026), without a push.
pub(super) fn op_anchor(args: OpAnchorArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(&args.repository)?;
    let config = super::statements::named_remote(&repository, &args.remote)?;
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(&args.key))?;
    let signer = SshKeygen::new(&args.key);
    let held = repository
        .send_anchor_to(&args.remote, &hub, &mut transport, &signer)
        .map_err(|failure| anchor_failure(&failure, &args.remote, &config.address, &transport))?;
    let text = if args.json {
        anchor_json(&args.remote, &held)
    } else {
        anchor_text(&args.remote, &held)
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

fn anchor_json(remote: &RemoteName, held: &HeldAnchor) -> String {
    let tip = held.tip();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"log\":{},\"entry\":{},\"hash\":{},\
         \"anchor\":{},\"record\":{},\"time\":{}}}\n",
        quote(remote.as_str()),
        quote(&held.log().to_string()),
        tip.number,
        quote(&tip.hash.to_string()),
        held.number(),
        held.record(),
        quote(&utc(held.time()))
    )
}

/// The exit code and the words of an anchor that the hub did not confirm, or whose
/// confirmation was not kept. A repository that the hub answers as renamed, to the anchor or to
/// the list of references that a changed key of the hub asks for, is named with its new address
/// (ADR-027).
fn anchor_failure(
    failure: &AnchorFailure,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    let new = match failure {
        AnchorFailure::Refused(answer) => renamed_to(answer, address),
        AnchorFailure::Answer(inner) => renamed_address(inner, address),
        _ => None,
    };
    // Before every other arm: the fallback reads a 404 as a missing repository.
    if let Some(new) = new {
        return renamed(failure, unchanged(remote, &new, "nothing was anchored"));
    }
    let check = format!("`stemma op verify --hub {remote}` checks the log against its anchors");
    match failure {
        // The hub holds this log further or otherwise than it stands here: the signal that
        // anchors exist for. The hub keeps the contradicting anchor as evidence.
        AnchorFailure::Refused(ErrorMessage::AnchorRefused(AnchorRefusal::Contradicts {
            held,
        })) => NetworkError::of_kind(
            format!(
                "the hub of `{remote}` holds the anchor as contradicting: it confirmed entry {} \
                 of this log with the hash {}, and the log does not continue it; {check}",
                held.number, held.hash
            ),
            FailureKind::Damaged,
        ),
        AnchorFailure::Refused(ErrorMessage::AnchorRefused(AnchorRefusal::Key { .. })) => {
            NetworkError::refused(format!(
                "{failure}; the register at the tip of `main` on the hub holds no active key of \
                 this signature"
            ))
        }
        AnchorFailure::Log(error) | AnchorFailure::NotKept(error) => {
            let hint = match &**error {
                stemma_core::repository::LogAnchorError::HubKey(inner) => key_hint(inner, remote),
                _ if error.kind() == FailureKind::Damaged => format!("; {check}"),
                _ => String::new(),
            };
            NetworkError::of_kind(format!("{failure}{hint}"), error.kind())
        }
        _ => with_status(failure.to_string(), FailureKind::Other, transport),
    }
}

// `remote verify`.

/// The full check of the record of the hub of a remote (ADR-025, ADR-026): from the first
/// receipt of the log, the chain, the signatures of the hub, and every receipt of the log.
pub(super) fn remote_verify(args: RemoteVerifyArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(&args.repository)?;
    let config = super::statements::named_remote(&repository, &args.remote)?;
    let mut transport = connect(&config, args.key.as_deref())?;
    let check = repository
        .verify_record(&args.remote, &mut transport)
        .map_err(|error| check_failure(&error, &args.remote, &config.address, &transport))?;
    let text = if args.json {
        record_json(&args.remote, &check)
    } else {
        record_text(&args.remote, &check)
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

fn record_json(remote: &RemoteName, check: &RecordCheck) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"first\":{},\"last\":{},\"entries\":{},\
         \"receipts\":{},\"unchecked\":[{}]}}\n",
        quote(remote.as_str()),
        check.first,
        check.last,
        check.entries,
        check.receipts,
        check
            .unchecked
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// The exit code and the words of a check against a hub that failed or found something. A
/// repository that the hub answers as renamed, to the list of references or to a reading
/// request, is named with its new address (ADR-027).
fn check_failure(
    error: &HubCheckError,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    let new = match error {
        HubCheckError::Refused(answer) => renamed_to(answer, address),
        HubCheckError::List(inner) => renamed_address(inner, address),
        _ => None,
    };
    // Before every other arm: the fallback reads a 404 as a missing repository.
    if let Some(new) = new {
        return renamed(error, unchanged(remote, &new, "nothing was checked"));
    }
    match error {
        HubCheckError::HubKey(inner) => {
            NetworkError::refused(format!("{error}{}", key_hint(inner, remote)))
        }
        HubCheckError::NoSuchRemote(_) => {
            NetworkError::refused(format!("{error}; add it with `remote add`"))
        }
        // The store of this clone cannot read the register of an entry: no finding about the
        // hub, whatever its kind (a corrupt object is damage, a failed read is not).
        HubCheckError::Chain(RecordError::Standing {
            source: StandingError::Unreadable(ModeError::Store(_) | ModeError::Io(_)),
            ..
        }) => NetworkError::of_kind(
            format!("{error}; the clone failed, not the hub: its store cannot read the register"),
            error.kind(),
        ),
        // The log of this clone no longer holds an entry that the hub confirmed. The local
        // check of `op verify` passed before, so it is no help here.
        HubCheckError::Log(inner)
            if matches!(
                **inner,
                LogAnchorError::Confirmation(_) | LogAnchorError::Diverged(_)
            ) && error.kind() == FailureKind::Damaged =>
        {
            NetworkError::of_kind(
                format!(
                    "{error}; the log of this clone lost or changed an entry after the hub \
                     confirmed it"
                ),
                FailureKind::Damaged,
            )
        }
        // What the hub served does not hold.
        HubCheckError::Chain(_)
        | HubCheckError::ReceiptMissing { .. }
        | HubCheckError::ReceiptRewritten { .. }
        | HubCheckError::ListDisagrees { .. }
            if error.kind() == FailureKind::Damaged =>
        {
            NetworkError::of_kind(
                format!("{error}; do not trust the hub of `{remote}` until it is cleared up"),
                FailureKind::Damaged,
            )
        }
        // The log of this clone, or a file of it, is damaged.
        _ if error.kind() == FailureKind::Damaged => NetworkError::of_kind(
            format!("{error}; the clone failed, not the hub: `stemma op verify` checks the log"),
            FailureKind::Damaged,
        ),
        _ => with_status(error.to_string(), error.kind(), transport),
    }
}

// `op verify --hub`.

/// The lines of `op verify --hub REMOTE`: the log against the anchors that the hub of `remote`
/// holds for it (ADR-026). `key` signs in where the remote asks for it.
pub(super) fn verify_hub(
    repository: &Repository,
    remote: &RemoteName,
    key: Option<&std::path::Path>,
) -> Result<String, CliError> {
    let config = super::statements::named_remote(repository, remote)?;
    let mut transport = connect(&config, key)?;
    let check = repository
        .verify_anchors_at(remote, &mut transport)
        .map_err(|error| check_failure(&error, remote, &config.address, &transport))?;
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
    use std::process::ExitCode;

    use stemma_core::object::ObjectId;
    use stemma_core::oplog::Receipt;
    use stemma_core::protocol::anchor::Point;
    use stemma_core::repository::AnchorFinding;
    use stemma_core::repository::FetchError;
    use stemma_core::repository::RemoteSetup;
    use stemma_core::store::{CorruptReason, ReadError, StoreError};
    use stemma_remote::Timeouts;

    use super::*;

    fn address() -> RemoteAddress {
        RemoteAddress::try_new("https://hub.example/ns/project").unwrap()
    }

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

    /// A rename that the hub answers to the list of references, which `op anchor` reads after
    /// the hub changed its key, is named with its new address as well (STEMMA-358).
    #[test]
    fn a_renamed_answer_to_the_list_names_the_new_address() {
        let renamed = || {
            ErrorMessage::parse(b"stemma-protocol 1\nerror renamed\nname ns/project-2\n").unwrap()
        };
        let failure = AnchorFailure::Answer(Box::new(FetchError::Refused(renamed())));
        let failure = anchor_failure(&failure, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(1));
        let text = failure.to_string();
        assert!(
            text.contains("https://hub.example/ns/project-2")
                && text.contains("nothing was anchored")
                && !text.contains("does not exist"),
            "{text}"
        );
        let error = HubCheckError::List(Box::new(FetchError::Refused(renamed())));
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(1));
        let text = failure.to_string();
        assert!(
            text.contains("https://hub.example/ns/project-2")
                && text.contains("nothing was checked"),
            "{text}"
        );
    }

    #[test]
    fn a_record_that_the_hub_cut_is_exit_code_5_and_a_missing_remote_1() {
        let receipt = Receipt {
            number: 4,
            hash: format!("b3:{}", "07".repeat(32)).parse().unwrap(),
        };
        let error = HubCheckError::ReceiptMissing { receipt, last: 3 };
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(5));
        assert!(
            failure.to_string().contains("do not trust the hub"),
            "{failure}"
        );
        // Damage of the log of this clone is not laid on the hub.
        let error = HubCheckError::Log(Box::new(LogAnchorError::LogIdDamaged {
            path: "log-id".into(),
        }));
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(5));
        let text = failure.to_string();
        assert!(
            text.contains("the clone failed, not the hub") && !text.contains("do not trust"),
            "{text}"
        );
        let error = HubCheckError::NoSuchRemote(origin());
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(1));
        assert!(failure.to_string().contains("remote add"), "{failure}");
    }

    #[test]
    fn a_log_cut_after_the_hub_confirmed_it_does_not_point_back_to_op_verify() {
        let anchor = Point {
            number: 9,
            hash: format!("b3:{}", "07".repeat(32)).parse().unwrap(),
        };
        let error =
            HubCheckError::Log(Box::new(LogAnchorError::Confirmation(AnchorFinding::Cut {
                anchor,
                last: Some(7),
            })));
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(5));
        let text = failure.to_string();
        assert!(
            text.contains("lost or changed an entry after the hub confirmed it")
                && !text.contains("`stemma op verify`")
                && !text.contains("do not trust"),
            "{text}"
        );
    }

    #[test]
    fn a_store_of_the_clone_that_cannot_read_a_register_is_not_laid_on_the_hub() {
        let unreadable = |source: ModeError| {
            HubCheckError::Chain(RecordError::Standing {
                number: 3,
                source: StandingError::Unreadable(source),
            })
        };
        // A failed read is exit code 1, a corrupt object exit code 5; neither blames the hub.
        let failed = unreadable(ModeError::Io(std::io::Error::other("disk")));
        let corrupt = unreadable(ModeError::Store(ReadError::Store(Box::new(
            StoreError::Corrupt {
                id: format!("b3:{}", "07".repeat(32))
                    .parse::<ObjectId>()
                    .unwrap(),
                path: "objects/07".into(),
                reason: CorruptReason::NoHeaderEnd,
            },
        ))));
        for (error, code) in [(failed, 1), (corrupt, 5)] {
            let failure = check_failure(&error, &origin(), &address(), &transport());
            assert_eq!(failure.exit_code(), ExitCode::from(code));
            let text = failure.to_string();
            assert!(
                text.contains("the clone failed, not the hub") && !text.contains("do not trust"),
                "{text}"
            );
        }
        // A register commit that holds no register is what the hub named: a finding.
        let error = HubCheckError::Chain(RecordError::Standing {
            number: 3,
            source: StandingError::NoRegister,
        });
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(5));
        assert!(failure.to_string().contains("do not trust"), "{failure}");
    }

    fn hash(byte: &str) -> stemma_core::oplog::EntryHash {
        format!("b3:{}", byte.repeat(32)).parse().unwrap()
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

    #[test]
    fn a_remote_without_a_pinned_key_and_a_refusal_of_the_hub_are_exit_code_1() {
        let error = HubCheckError::HubKey(stemma_core::remote::HubKeyError::NotPinned);
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(1));
        assert!(
            failure
                .to_string()
                .contains("run `stemma remote pin origin --expect-key FINGERPRINT`"),
            "{failure}"
        );
        let error = HubCheckError::Refused(ErrorMessage::NotReadable);
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(1));
        assert!(!failure.to_string().contains("do not trust"), "{failure}");
    }

    #[test]
    fn an_anchor_after_the_hub_confirmed_it_fails_with_1_or_5_and_never_3() {
        let point = |number, byte| Point {
            number,
            hash: hash(byte),
        };
        // A key that the register on the hub does not hold: a refusal, exit code 1.
        let message = format!(
            "stemma-protocol 1\nerror anchor-refused\nrefused key b3:{}\n",
            "0a".repeat(32)
        );
        let message = ErrorMessage::parse(message.as_bytes()).unwrap();
        assert!(matches!(
            message,
            ErrorMessage::AnchorRefused(AnchorRefusal::Key { .. })
        ));
        let failure = AnchorFailure::Refused(message);
        let failure = anchor_failure(&failure, &origin(), &address(), &transport());
        assert_eq!(failure.exit_code(), ExitCode::from(1));
        assert!(
            failure
                .to_string()
                .contains("holds no active key of this signature"),
            "{failure}"
        );
        // The hub confirmed, and the clone kept a later confirmation: exit code 1.
        let older = LogAnchorError::Older {
            kept: point(9, "09"),
            offered: point(7, "07"),
        };
        let failure = AnchorFailure::NotKept(Box::new(older));
        assert_eq!(
            anchor_failure(&failure, &origin(), &address(), &transport()).exit_code(),
            ExitCode::from(1)
        );
        // The hub confirmed an entry that the log no longer holds: exit code 5, with the check
        // against the anchors of the hub.
        let cut = LogAnchorError::Confirmation(AnchorFinding::Cut {
            anchor: point(9, "09"),
            last: Some(7),
        });
        let failure = anchor_failure(
            &AnchorFailure::NotKept(Box::new(cut)),
            &origin(),
            &address(),
            &transport(),
        );
        assert_eq!(failure.exit_code(), ExitCode::from(5));
        assert!(
            failure
                .to_string()
                .contains("`stemma op verify --hub origin`"),
            "{failure}"
        );
    }
}
