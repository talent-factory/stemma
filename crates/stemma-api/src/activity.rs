//! `activity`: what a key did on the hub of a remote in a range of record numbers (ADR-003,
//! STEMMA-314), the tool after the theft of a key. The operation reads the record and the held
//! statements of the hub and lists the record entries that the key signed, the statements that
//! it signed, and the moves of `main` that rested on those statements
//! (`Repository::key_activity`). It writes nothing, takes no lock of the clone, and proposes
//! nothing: a revert or a purge stays with the humans.
//!
//! Exit codes (chapter 12): 1 for a refusal, a failure of the hub, an unreachable one among them,
//! and a hub that took a merge while the report read it; 5 for damage, of the clone or of the
//! record or the statements that the hub answered with; 6 for a hub that is busy, limits the
//! requests, or fails as a gateway (502).

use std::path::PathBuf;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::protocol::held::{HeldStatement, Range};
use stemma_core::remote::RemoteName;
use stemma_core::repository::{ActivityError, KeyActivity, KeyMove, RestedMove};
use stemma_core::signature::PublicKey;
use stemma_core::{Actor, AllowAll};

use crate::json::{quote, JSON_SCHEMA};
use crate::network::{connect, with_status, NetworkError};
use crate::statements::{held_json, hub_error, kind_name, named_remote};
use crate::{open, Error};

/// The arguments of `activity`.
#[derive(Debug, Clone)]
pub struct ActivityRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file for the sign-in, for a remote that asks for one.
    pub key: Option<PathBuf>,
    /// The remote whose hub holds the record.
    pub remote: RemoteName,
    /// The range of record numbers.
    pub range: Range,
    /// The public key that the report is about.
    pub public_key: PublicKey,
}

/// The report of `activity`.
#[derive(Debug)]
pub struct Activity {
    /// The remote.
    pub remote: RemoteName,
    /// What the key did in the range.
    pub report: KeyActivity,
}

/// Reads the record and the statements of the hub and reports what the key did in the range.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`].
pub fn activity(request: &ActivityRequest) -> Result<Activity, Error> {
    let repository = open(&request.repository)?;
    let config = named_remote(&repository, &request.remote)?;
    let mut transport = connect(&config, request.key.as_deref())?;
    let report = repository
        .key_activity(
            &request.remote,
            &request.public_key,
            request.range,
            &mut transport,
            &request.actor,
            &AllowAll,
        )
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
                    &request.remote,
                    &config.address,
                    &transport,
                    "nothing was read",
                ),
                ActivityError::Store(inner) => NetworkError::of_kind(message, inner.kind()),
                _ => with_status(message, FailureKind::Other, &transport),
            }
        })?;
    Ok(Activity {
        remote: request.remote.clone(),
        report,
    })
}

impl Activity {
    /// One JSON object and a newline (ADR-018); see [`json`].
    #[must_use]
    pub fn json(&self) -> String {
        json(&self.remote, &self.report)
    }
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

/// The report as one JSON object and a newline (ADR-018): `remote`, `key`, `fingerprint`,
/// `from`, `to`, `last`, `moves`, `statements`, and `rested`.
#[must_use]
pub fn json(remote: &RemoteName, report: &KeyActivity) -> String {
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
