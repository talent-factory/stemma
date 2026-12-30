//! `op verify`: checks the hash chain of the operation log, an anchor kept outside the repository,
//! the proofs of the entries against the actor register, the signed statements, and, with a hub,
//! the anchors that the hub holds for the log (ADR-025, ADR-026). It only reads.

use std::path::PathBuf;

use stemma_core::oplog;
use stemma_core::register::{self, Mode};
use stemma_core::remote::RemoteName;
use stemma_core::repository::{AnchorCheck, StatementsVerified};

use crate::anchor::Anchor;
use crate::json::{json_number, json_value, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `op verify`.
#[derive(Debug, Clone)]
pub struct VerifyRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// An anchor that an earlier `op verify` printed: the entry with its number must still have
    /// its hash.
    pub anchor: Option<Anchor>,
    /// The remote whose hub holds the anchors to check the log against.
    pub hub: Option<RemoteName>,
    /// The key file of the actor for the sign-in of a remote that asks for one.
    pub key: Option<PathBuf>,
}

/// What `op verify` checked. Every check held; a check that fails is an [`Error`].
#[derive(Debug)]
pub struct Verified {
    /// How many entries the log holds.
    pub entries: usize,
    /// The number of the first entry in the hash chain, or `None` if no entry is in it yet.
    pub chain_start: Option<u64>,
    /// The anchor of the request, which still holds.
    pub anchor: Option<Anchor>,
    /// How many proofs of log entries hold against the register, in an enforcing repository.
    pub proofs: Option<usize>,
    /// What the check of the signed statements found.
    pub statements: StatementsVerified,
    /// The check against the anchors of the hub, if one was asked for.
    pub hub: Option<AnchorCheck>,
    /// The anchor of the newest entry, if it is in the hash chain.
    pub last: Option<Anchor>,
}

impl Verified {
    /// What the local checks found, as one JSON object and a newline (`schema`, ADR-018):
    /// `entries`, `chain_start` (`null` if no entry is in the hash chain yet), `checked` (the
    /// anchor of the request, `<number>:<hash>`, which holds, or `null`), `proofs` (`null` in an
    /// open repository), `statements` (an object with `statements`, `unnamed`, `unsigned`, and
    /// `unproven`), and `anchor` (the anchor of the newest entry, or `null` if it is not in the
    /// chain). The check against the anchors of a hub has no object yet (ADR-035, decision 5).
    #[must_use]
    pub fn json(&self) -> String {
        let statements = &self.statements;
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"entries\":{},\"chain_start\":{},\"checked\":{},\
             \"proofs\":{},\"statements\":{{\"statements\":{},\"unnamed\":{},\"unsigned\":{},\
             \"unproven\":{}}},\"anchor\":{}}}\n",
            self.entries,
            json_number(self.chain_start),
            json_value(self.anchor.as_ref()),
            json_number(self.proofs),
            statements.statements,
            statements.unnamed,
            statements.unsigned,
            statements.unproven,
            json_value(self.last.as_ref())
        )
    }
}

/// Checks the log, the anchor, the register, the statements, and the anchors of the hub, in this
/// order; the first check that fails ends the call.
///
/// # Errors
///
/// [`Error::Open`]; [`Error::OpLog`] and [`Error::EmptyLog`] for the log; [`Error::AnchorMissing`],
/// [`Error::AnchorUnchained`], and [`Error::AnchorMismatch`] for the anchor; [`Error::LogId`] and
/// [`Error::RegisterDamaged`] for the register, the proofs, and the statements; and
/// [`Error::Network`] for the hub.
pub fn verify(request: &VerifyRequest) -> Result<Verified, Error> {
    let repository = open(&request.repository)?;
    let entries = repository.oplog().verify().map_err(Error::OpLog)?;
    let last = entries.last().ok_or(Error::EmptyLog)?;
    if let Some(anchor) = request.anchor {
        let entry = entries
            .iter()
            .find(|entry| entry.number() == anchor.number)
            .ok_or(Error::AnchorMissing {
                number: anchor.number,
            })?;
        let found = entry.hash().ok_or(Error::AnchorUnchained {
            number: anchor.number,
        })?;
        if found != anchor.hash {
            return Err(Error::AnchorMismatch { anchor, found });
        }
    }
    let (register, proofs) = match Mode::of(&repository) {
        Ok(Mode::Open) => (None, None),
        Ok(Mode::Enforcing(register)) => {
            // A bound of another log counts from the `fetch` entry that brought it (ADR-026).
            let register = repository
                .register_for_log(&register, &entries)
                .map_err(Error::LogId)?;
            let proofs = register::check_proofs(&repository.metadata_dir(), &register, &entries)
                .map_err(|error| Error::RegisterDamaged(error.to_string()))?;
            (Some(register), Some(proofs))
        }
        Err(error) => return Err(Error::RegisterDamaged(error.to_string())),
    };
    let statements = repository
        .verify_statements(&entries, register.as_ref())
        .map_err(|error| Error::RegisterDamaged(error.to_string()))?;
    let hub = match &request.hub {
        Some(remote) => Some(crate::anchors::verify_hub(
            &repository,
            remote,
            request.key.as_deref(),
        )?),
        None => None,
    };
    Ok(Verified {
        entries: entries.len(),
        chain_start: oplog::chain_start(&entries),
        anchor: request.anchor,
        proofs,
        statements,
        hub,
        last: last.hash().map(|hash| Anchor {
            number: last.number(),
            hash,
        }),
    })
}
