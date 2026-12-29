//! `op anchor` and `remote verify`: the anchors of the log on a hub and the check of its record
//! (ADR-026, STEMMA-313), and the check of the log against the anchors of a hub that
//! `op verify --hub` makes.
//!
//! The core builds, checks, and keeps; this module makes the transport from the configuration of
//! the remote, signs in where the remote asks for it, and maps every failure to its code.
//!
//! Exit codes (chapter 12): 5 for what the operations are there to find, a log that the hub
//! confirmed further or otherwise than it stands (a cut or rewritten tail, also an anchor that
//! the hub holds as contradicting), and a record of the hub that is cut, rewritten, or does not
//! hold; 6 for a lock that is held and a hub that is busy, limits the requests, or fails as a
//! gateway (502); 1 for every other failure, among them a refusal of the hub and a hub that gives
//! no answer of the protocol with another status. None of them writes an entry of the log;
//! `op anchor` keeps the confirmation (`anchors/<remote>`, ADR-009), so a failure after the hub
//! confirmed is 1 or 5 and never 3: the hub holds the anchor, and the next anchor or push sends
//! its own.

use std::path::{Path, PathBuf};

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

use crate::cause::{of_anchor, of_hub_check};
use crate::json::{quote, JSON_SCHEMA};
use crate::network::{
    connect, hub_address, key_hint, renamed, renamed_address, renamed_to, unchanged, with_status,
    NetworkError,
};
use crate::statements::named_remote;
use crate::{open, utc, Error};

// `op anchor`.

/// The arguments of `op anchor`.
#[derive(Debug, Clone)]
pub struct OpAnchorRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The key file of the actor: it signs the anchor and the sign-in of a remote that asks for
    /// one.
    pub key: PathBuf,
    /// The remote whose hub confirms the anchor.
    pub remote: RemoteName,
}

/// The anchor that the hub of a remote confirmed, as the clone keeps it.
#[derive(Debug, Clone)]
pub struct Anchored {
    /// The remote.
    pub remote: RemoteName,
    /// The confirmation of the hub.
    pub held: HeldAnchor,
}

/// Sends the anchor of the tip of the log to the hub of a remote and keeps the confirmation
/// (ADR-026), without a push.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`]; see [`anchor_failure`] for the codes.
pub fn op_anchor(request: &OpAnchorRequest) -> Result<Anchored, Error> {
    let repository = open(&request.repository)?;
    let config = named_remote(&repository, &request.remote)?;
    let hub = hub_address(&config)?;
    let mut transport = connect(&config, Some(&request.key))?;
    let signer = SshKeygen::new(&request.key);
    let held = repository
        .send_anchor_to(&request.remote, &hub, &mut transport, &signer)
        .map_err(|failure| {
            anchor_failure(&failure, &request.remote, &config.address, &transport)
        })?;
    Ok(Anchored {
        remote: request.remote.clone(),
        held,
    })
}

impl Anchored {
    /// One JSON object and a newline (ADR-018): `remote`, `log`, `entry`, `hash`, `anchor`,
    /// `record`, and `time`.
    #[must_use]
    pub fn json(&self) -> String {
        let held = &self.held;
        let tip = held.tip();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"log\":{},\"entry\":{},\"hash\":{},\
             \"anchor\":{},\"record\":{},\"time\":{}}}\n",
            quote(self.remote.as_str()),
            quote(&held.log().to_string()),
            tip.number,
            quote(&tip.hash.to_string()),
            held.number(),
            held.record(),
            quote(&utc(held.time()))
        )
    }
}

/// The exit code and the words of an anchor that the hub did not confirm, or whose
/// confirmation was not kept. A repository that the hub answers as renamed, to the anchor or to
/// the list of references that a changed key of the hub asks for, is named with its new address
/// (ADR-027).
pub fn anchor_failure(
    failure: &AnchorFailure,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    anchor_failure_without_cause(failure, remote, address, transport).with_cause(of_anchor(failure))
}

fn anchor_failure_without_cause(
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
                LogAnchorError::HubKey(inner) => key_hint(inner, remote),
                _ if error.kind() == FailureKind::Damaged => format!("; {check}"),
                _ => String::new(),
            };
            NetworkError::of_kind(format!("{failure}{hint}"), error.kind())
        }
        _ => with_status(failure.to_string(), FailureKind::Other, transport),
    }
}

// `remote verify`.

/// The arguments of `remote verify`.
#[derive(Debug, Clone)]
pub struct RemoteVerifyRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The key file for the sign-in of a remote that asks for one.
    pub key: Option<PathBuf>,
    /// The remote whose record is checked.
    pub remote: RemoteName,
}

/// The record of the hub of a remote, as the full check found it.
#[derive(Debug, Clone)]
pub struct RecordVerified {
    /// The remote.
    pub remote: RemoteName,
    /// What the check covered.
    pub check: RecordCheck,
}

/// The full check of the record of the hub of a remote (ADR-025, ADR-026): from the first
/// receipt of the log, the chain, the signatures of the hub, and every receipt of the log.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`]; see [`check_failure`] for the codes.
pub fn remote_verify(request: &RemoteVerifyRequest) -> Result<RecordVerified, Error> {
    let repository = open(&request.repository)?;
    let config = named_remote(&repository, &request.remote)?;
    let mut transport = connect(&config, request.key.as_deref())?;
    let check = repository
        .verify_record(&request.remote, &mut transport)
        .map_err(|error| check_failure(&error, &request.remote, &config.address, &transport))?;
    Ok(RecordVerified {
        remote: request.remote.clone(),
        check,
    })
}

impl RecordVerified {
    /// One JSON object and a newline (ADR-018); see [`record_json`].
    #[must_use]
    pub fn json(&self) -> String {
        record_json(&self.remote, &self.check)
    }
}

/// The check of a record as one JSON object and a newline (ADR-018): `remote`, `first`, `last`,
/// `entries`, `receipts`, and `unchecked`, the entries whose actor the clone could not check.
#[must_use]
pub fn record_json(remote: &RemoteName, check: &RecordCheck) -> String {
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
pub fn check_failure(
    error: &HubCheckError,
    remote: &RemoteName,
    address: &RemoteAddress,
    transport: &HttpTransport,
) -> NetworkError {
    check_failure_without_cause(error, remote, address, transport).with_cause(of_hub_check(error))
}

fn check_failure_without_cause(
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

/// The log against the anchors that the hub of `remote` holds for it (ADR-026), for
/// `op verify --hub REMOTE`. `key` signs in where the remote asks for it.
///
/// # Errors
///
/// [`Error::Network`]; see [`check_failure`] for the codes.
pub fn verify_hub(
    repository: &Repository,
    remote: &RemoteName,
    key: Option<&Path>,
) -> Result<AnchorCheck, Error> {
    let config = named_remote(repository, remote)?;
    let mut transport = connect(&config, key)?;
    Ok(repository
        .verify_anchors_at(remote, &mut transport)
        .map_err(|error| check_failure(&error, remote, &config.address, &transport))?)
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
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(1));
        let text = failure.to_string();
        assert!(
            text.contains("https://hub.example/ns/project-2")
                && text.contains("nothing was anchored")
                && !text.contains("does not exist"),
            "{text}"
        );
        let error = HubCheckError::List(Box::new(FetchError::Refused(renamed())));
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(1));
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
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(5));
        assert!(
            failure.to_string().contains("do not trust the hub"),
            "{failure}"
        );
        // Damage of the log of this clone is not laid on the hub.
        let error = HubCheckError::Log(Box::new(LogAnchorError::LogIdDamaged {
            path: "log-id".into(),
        }));
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(5));
        let text = failure.to_string();
        assert!(
            text.contains("the clone failed, not the hub") && !text.contains("do not trust"),
            "{text}"
        );
        let error = HubCheckError::NoSuchRemote(origin());
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(1));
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
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(5));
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
            assert_eq!(ExitCode::from(failure.code()), ExitCode::from(code));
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
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(5));
        assert!(failure.to_string().contains("do not trust"), "{failure}");
    }

    fn hash(byte: &str) -> stemma_core::oplog::EntryHash {
        format!("b3:{}", byte.repeat(32)).parse().unwrap()
    }

    #[test]
    fn a_remote_without_a_pinned_key_and_a_refusal_of_the_hub_are_exit_code_1() {
        let error = HubCheckError::HubKey(stemma_core::remote::HubKeyError::NotPinned);
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(1));
        assert!(
            failure
                .to_string()
                .contains("run `stemma remote pin origin --expect-key FINGERPRINT`"),
            "{failure}"
        );
        let error = HubCheckError::Refused(ErrorMessage::NotReadable);
        let failure = check_failure(&error, &origin(), &address(), &transport());
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(1));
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
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(1));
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
            ExitCode::from(anchor_failure(&failure, &origin(), &address(), &transport()).code()),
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
        assert_eq!(ExitCode::from(failure.code()), ExitCode::from(5));
        assert!(
            failure
                .to_string()
                .contains("`stemma op verify --hub origin`"),
            "{failure}"
        );
    }
}
