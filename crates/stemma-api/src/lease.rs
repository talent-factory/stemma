//! `lease show`, `lease take`, `lease release`, and `lease override`: the lease of a branch
//! (ADR-004, ADR-039).
//!
//! A lease exists only in an enforcing repository whose register lists more than one identity.
//! `lease override` signs its entry itself and writes its proof (`prove`), after it tried the
//! key (`probe_key`). The failures map to their codes by [`lease_error`]: 3 if an entry may be
//! in the log without the lease file following it, and a repeated command decides again from the
//! lease file. The exception is a `lease override` that replaced the lease file and could not
//! prove its entry. The lease is taken over then, so a repeat is refused: `lease release` and
//! then `lease take` hold the branch without that entry ([`HOLD_WITHOUT_PROOF`]). Its key is
//! tried against the register before anything is written, but a token key needs a second touch
//! for the proof, which can be missing. `lease show` has its JSON object ([`Leased::json`]); the
//! others have their result types, and their objects come with their tools (ADR-035,
//! consequences).

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use stemma_core::lease::Lease;
use stemma_core::oplog::Entry;
use stemma_core::refs::BranchName;
use stemma_core::register::{self, Identity, ProofFile, Register};
use stemma_core::repository::{Claimed, Repository};
use stemma_core::signature::{self, PayloadKind, PublicKey, SshKeygen};
use stemma_core::{Actor, AllowAll};

use crate::calls::now;
use crate::json::{json_value, quote, JSON_SCHEMA};
use crate::review::{branch_name, lease_error, missing_key, register_of, ReviewError};
use crate::{open, Error};

/// How to go on after a `lease override` whose entry is written and has no proof.
pub const HOLD_WITHOUT_PROOF: &str = "The lease is yours already, and a repeat of `lease \
                                      override` is refused; to hold the branch without this \
                                      entry, run `lease release` and then `lease take`";

/// The arguments of `lease show`, which only reads and needs no actor.
#[derive(Debug, Clone)]
pub struct LeaseShowRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The branch.
    pub branch: String,
}

/// The arguments of `lease release`.
#[derive(Debug, Clone)]
pub struct LeaseReleaseRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The branch.
    pub branch: String,
}

/// The arguments of `lease take`.
#[derive(Debug, Clone)]
pub struct LeaseTakeRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The branch.
    pub branch: String,
    /// How long the lease lasts, in minutes.
    pub minutes: u32,
}

/// The arguments of `lease override`.
#[derive(Debug, Clone)]
pub struct LeaseOverrideRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it: an owner of the register.
    pub actor: Actor,
    /// The key file of the actor, which signs the entry.
    pub key: Option<PathBuf>,
    /// The branch.
    pub branch: String,
    /// Why the lease is taken: one line, at most 1 KiB.
    pub reason: String,
    /// How long the lease of the owner lasts, in minutes.
    pub minutes: u32,
}

/// A lease of a branch that a command read or wrote.
#[derive(Debug, Clone)]
pub struct Leased<T> {
    /// The branch.
    pub branch: BranchName,
    /// What the command read or wrote.
    pub result: T,
}

impl Leased<Option<Lease>> {
    /// The lease that `lease show` read, as one JSON object and a newline (`schema`, ADR-018):
    /// `branch`, `holder` (the actor line, `null` without a lease), `acquired` and `expires`
    /// (seconds since the Unix epoch, `null` without a lease), and `expired` (whether the lease
    /// has ended by now, so that the next writer takes it over; `false` without a lease).
    #[must_use]
    pub fn json(&self) -> String {
        let lease = self.result.as_ref();
        let time = |of: fn(&Lease) -> i64| {
            lease.map_or_else(|| "null".to_owned(), |lease| of(lease).to_string())
        };
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"branch\":{},\"holder\":{},\"acquired\":{},\
             \"expires\":{},\"expired\":{}}}\n",
            quote(self.branch.as_str()),
            json_value(lease.map(Lease::holder)),
            time(Lease::acquired),
            time(Lease::expires),
            lease.is_some_and(|lease| lease.is_expired(now()))
        )
    }
}

/// A repository with a lease needs a register that lists more than one identity: in an open
/// repository, and in one with a single identity, no lease applies and none is written.
fn require_leases(register: Option<&Register>) -> Result<&Register, ReviewError> {
    register
        .filter(|register| stemma_core::lease::applies(Some(register), false))
        .ok_or_else(|| {
            ReviewError::refused(
                "no lease applies: a lease exists only in an enforcing repository whose register \
                 lists more than one identity",
            )
        })
}

/// The lease of a branch, or `None` if it has none. An expired lease is returned as it is. It
/// only reads.
///
/// # Errors
///
/// A name that is no branch name, a repository that cannot be opened, and the failure to read
/// the lease file ([`lease_error`]).
pub fn lease_show(request: &LeaseShowRequest) -> Result<Leased<Option<Lease>>, Error> {
    let branch = branch_name(&request.branch)?;
    let repository = open(&request.repository)?;
    let lease = repository.lease(&branch).map_err(lease_error)?;
    Ok(Leased {
        branch,
        result: lease,
    })
}

/// Takes the lease of a branch: acquires it if it is free or expired, renews it if the actor
/// holds it. A renewal writes no entry.
///
/// # Errors
///
/// A refusal where no lease applies, and the failure of the core ([`lease_error`]).
pub fn lease_take(request: &LeaseTakeRequest) -> Result<Leased<Claimed>, Error> {
    let branch = branch_name(&request.branch)?;
    let repository = open(&request.repository)?;
    let register = register_of(&repository)?;
    require_leases(register.as_ref())?;
    let claimed = repository
        .claim_lease(&branch, &request.actor, request.minutes, &AllowAll)
        .map_err(lease_error)?;
    Ok(Leased {
        branch,
        result: claimed,
    })
}

/// Gives the lease of a branch back, and returns the entry of the release.
///
/// # Errors
///
/// A refusal where no lease applies, and the failure of the core ([`lease_error`]).
pub fn lease_release(request: &LeaseReleaseRequest) -> Result<Leased<Entry>, Error> {
    let who = &request.actor;
    let branch = branch_name(&request.branch)?;
    let repository = open(&request.repository)?;
    let register = register_of(&repository)?;
    require_leases(register.as_ref())?;
    let entry = repository
        .release_lease(&branch, who, &AllowAll)
        .map_err(lease_error)?;
    Ok(Leased {
        branch,
        result: entry,
    })
}

/// Takes the lease of a branch from another actor (owner only), and proves the entry with the
/// key of the actor. The key is tried before the entry is written; a token key is touched once
/// more for the proof, and what is written is said on the standard error stream before that
/// touch, as who gives up there with Ctrl-C reads no message after it.
///
/// # Errors
///
/// A refusal where no lease applies or the key does not prove the actor (nothing is written
/// then), the failure of the core ([`lease_error`]), and a proof that is not written (code 3,
/// [`HOLD_WITHOUT_PROOF`]).
pub fn lease_override(request: &LeaseOverrideRequest) -> Result<Leased<Entry>, Error> {
    let who = &request.actor;
    let branch = branch_name(&request.branch)?;
    let repository = open(&request.repository)?;
    let register = register_of(&repository)?;
    let register = require_leases(register.as_ref())?;
    let key = request.key.as_deref();
    let public = probe_key(Some(register), key, who)?;
    let claimed = repository
        .override_lease(
            &branch,
            who,
            register,
            request.minutes,
            &request.reason,
            &AllowAll,
        )
        .map_err(lease_error)?;
    let entry = claimed.entry.expect("an override writes an entry");
    if public.is_some_and(|public| public.is_token_key()) {
        // Said before the second touch: who gives up there with Ctrl-C reads no message after.
        // Not `eprintln!`, which panics if the standard error is closed.
        let _ = writeln!(
            io::stderr(),
            "The lease of {branch} is yours with entry {}, and the next touch proves the entry. \
             Without it the entry does not count; to hold the branch without this entry, run \
             `lease release` and then `lease take`.",
            entry.number()
        );
    }
    prove(&repository, Some(register), key, who, &entry)?;
    Ok(Leased {
        branch,
        result: entry,
    })
}

/// Tries the key before an entry is written: a key that cannot sign, or that the register does not
/// accept as an active key of `actor`, is a refusal that leaves the log and the lease file alone,
/// not an entry without a proof. The probe is signed in the namespace of an approval, because the
/// register checks a new approval against the keys of the actor without an entry number. Returns
/// the key, or `None` in an open repository, where nothing is tried.
fn probe_key(
    register: Option<&Register>,
    key: Option<&Path>,
    actor: &Actor,
) -> Result<Option<PublicKey>, ReviewError> {
    let Some(register) = register else {
        return Ok(None);
    };
    let key = key.ok_or_else(missing_key)?;
    let refuse = |why: String| ReviewError::refused(format!("{why}; nothing is written"));
    let probe = b"probe";
    let signature = signature::sign(&SshKeygen::new(key), PayloadKind::Approval, probe)
        .map_err(|error| refuse(format!("the key cannot sign: {error}")))?;
    let verified = register
        .verify_approval(actor, probe, &signature, None)
        .map_err(|error| refuse(format!("the key does not prove {actor}: {error}")))?;
    if !register.is_active_key(&Identity::of(actor), verified.key()) {
        return Err(refuse(format!("the key of {actor} is not active")));
    }
    Ok(Some(verified.key().clone()))
}

/// Signs the hash of the entry with the key of `actor`, checks the signature and the key against
/// the register, and only then writes the proof file, as the core asks the caller of an entry whose
/// rule depends on who acts. Every failure is code 3, because the entry is written already. A
/// token key needs a second touch here, after the one of [`probe_key`], so a missing signature is
/// no rare case, and its message says how to go on. The entry is that of `lease override`.
/// Nothing is done in an open repository.
fn prove(
    repository: &Repository,
    register: Option<&Register>,
    key: Option<&Path>,
    actor: &Actor,
    entry: &Entry,
) -> Result<(), ReviewError> {
    let Some(register) = register else {
        return Ok(());
    };
    let key = key.ok_or_else(missing_key)?;
    let hash = entry.hash().ok_or_else(|| {
        ReviewError::incomplete(format!(
            "entry {} is written, but it has no hash to sign",
            entry.number()
        ))
    })?;
    let signature = signature::sign(
        &SshKeygen::new(key),
        PayloadKind::LogEntry,
        hash.to_string().as_bytes(),
    )
    .map_err(|error| {
        ReviewError::incomplete(format!(
            "entry {} is written, but cannot be signed: {error}; without a proof the entry does \
             not count. {HOLD_WITHOUT_PROOF}",
            entry.number()
        ))
    })?;
    // The reader refuses a proof that the register does not accept, and so does the writer: a
    // wrong key must not leave a file that `op verify` reports as damage.
    let verified = register
        .verify_log_entry(
            actor,
            entry.number(),
            hash.to_string().as_bytes(),
            &signature,
        )
        .map_err(|error| {
            ReviewError::incomplete(format!(
                "entry {} is written, but the key does not prove it for {actor}: {error}; no \
                 proof is written, and the entry does not count. {HOLD_WITHOUT_PROOF}",
                entry.number()
            ))
        })?;
    if !register.is_active_key(&Identity::of(actor), verified.key()) {
        return Err(ReviewError::incomplete(format!(
            "entry {} is written, but the key of {actor} is not active; no proof is written, \
             and the entry does not count. {HOLD_WITHOUT_PROOF}",
            entry.number()
        )));
    }
    let proof = ProofFile {
        actor: actor.clone(),
        signature,
    };
    register::write_proof(&repository.metadata_dir(), entry.number(), &proof).map_err(|error| {
        ReviewError::incomplete(format!(
            "entry {} is written, but its proof is not: {error}. {HOLD_WITHOUT_PROOF}",
            entry.number()
        ))
    })
}
