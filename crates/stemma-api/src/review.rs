//! The failure of the review path ([`ReviewError`]), the functions that classify the errors of the
//! core that wrap the storage layers (code 5 for damage, 6 for a held lock), and the register that
//! HEAD or the hub of a remote judges a statement by (ADR-019, ADR-021, ADR-025).

use std::fmt;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::oplog::OpLogError;
use stemma_core::pull::TARGET;
use stemma_core::refs::{BranchName, RefKind};
use stemma_core::register::{Mode, Register};
use stemma_core::remote::{RemoteName, RemoteRefName};
use stemma_core::repository::{CheckError, GateError, LeaseError, PullError, Repository};
use stemma_core::statements::SetError;

/// Why an operation of the review path fails: the message, and the exit code that it ends with.
#[derive(Debug)]
pub struct ReviewError {
    message: String,
    code: u8,
}

impl ReviewError {
    /// A refusal: code 1.
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 1,
        }
    }

    /// A failure of the given kind: code 5 for damage, 6 for a held lock, 1 otherwise.
    pub fn of_kind(message: impl Into<String>, kind: FailureKind) -> Self {
        Self {
            message: message.into(),
            code: crate::by_kind(kind),
        }
    }

    /// An operation that has done its work but could not finish: code 3.
    pub fn incomplete(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 3,
        }
    }

    /// The exit code of the failure.
    #[must_use]
    pub fn code(&self) -> u8 {
        self.code
    }
}

impl fmt::Display for ReviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

// The core classifies the errors of the storage layers, but not the errors of the review path that
// wrap them. These functions look through the wrapping, so that damage ends with 5 and a held lock
// with 6 wherever it surfaces.

pub fn pull_kind(error: &PullError) -> FailureKind {
    match error {
        PullError::Refs(inner) => inner.kind(),
        PullError::Log(inner) => inner.kind(),
        PullError::History(inner) => inner.kind(),
        PullError::Store(inner) => inner.kind(),
        PullError::Lease(inner) => lease_kind(inner),
        PullError::Statements(inner) => set_kind(inner),
        PullError::Remote(inner) => inner.kind(),
        _ => FailureKind::Other,
    }
}

/// A file of the set that is no statement under the name of its hash is damage; a failure of
/// the file system is not.
pub fn set_kind(error: &SetError) -> FailureKind {
    match error {
        SetError::Malformed { .. }
        | SetError::WrongName { .. }
        | SetError::TooLarge { .. }
        | SetError::UnexpectedFile(_) => FailureKind::Damaged,
        _ => FailureKind::Other,
    }
}

pub fn check_kind(error: &CheckError) -> FailureKind {
    match error {
        CheckError::Refs(inner) => inner.kind(),
        CheckError::Log(inner) => inner.kind(),
        CheckError::Store(inner) => inner.kind(),
        CheckError::History(inner) => inner.kind(),
        CheckError::Statements(inner) => set_kind(inner),
        _ => FailureKind::Other,
    }
}

pub fn lease_kind(error: &LeaseError) -> FailureKind {
    match error {
        LeaseError::Refs(inner) => inner.kind(),
        LeaseError::Log(inner) => inner.kind(),
        LeaseError::Corrupt { .. } => FailureKind::Damaged,
        _ => FailureKind::Other,
    }
}

pub fn gate_kind(error: &GateError) -> FailureKind {
    match error {
        GateError::Refs(inner) => inner.kind(),
        GateError::Log(inner) => inner.kind(),
        GateError::Store(inner) => inner.kind(),
        GateError::History(inner) => inner.kind(),
        GateError::Merge(inner) => inner.kind(),
        GateError::Update(inner) => inner.kind(),
        GateError::Pull(inner) => pull_kind(inner),
        GateError::Check(inner) => check_kind(inner),
        GateError::Unfollowed(inner) => inner.kind(),
        GateError::Register(inner) => inner.kind(),
        _ => FailureKind::Other,
    }
}

/// A log error that says the entry may be in the log although its flush is not confirmed.
#[must_use]
pub fn not_flushed(error: &OpLogError) -> bool {
    matches!(error, OpLogError::NotFlushed { .. })
}

/// The failure of an operation of the pull requests: code 3 if the entry may be in the log
/// although its flush is not confirmed, code 1 for a statement that cannot be signed or is not
/// valid by the register (nothing is written then), and otherwise the code of its kind.
#[must_use]
pub fn pull_error(error: PullError) -> ReviewError {
    if matches!(&error, PullError::Log(inner) if not_flushed(inner)) {
        return ReviewError::incomplete(error.to_string());
    }
    // The statement is signed and checked against the register before the first write.
    if matches!(
        error,
        PullError::SignatureRequired
            | PullError::KeyNotActive
            | PullError::Sign(_)
            | PullError::Proof(_)
    ) {
        return ReviewError::refused(format!("{error}; nothing is written"));
    }
    ReviewError::of_kind(error.to_string(), pull_kind(&error))
}

/// The register of HEAD in an enforcing repository, or `None` in an open one.
///
/// # Errors
///
/// A register that cannot be read is damage (code 5).
pub fn register_of(repository: &Repository) -> Result<Option<Register>, ReviewError> {
    match Mode::of(repository) {
        Ok(Mode::Open) => Ok(None),
        Ok(Mode::Enforcing(register)) => Ok(Some(register)),
        Err(error) => Err(ReviewError::of_kind(
            format!("the actor register cannot be read: {error}"),
            FailureKind::Damaged,
        )),
    }
}

/// The register by which the hub of `remote` judges a statement or a merge: that of `T`, the tip
/// of `main` on the hub, as `remotes/REMOTE/heads/main` names it since the last fetch (chapter 8,
/// the gate of a hub). It does not depend on the commit that HEAD names (STEMMA-415). Without
/// that reference, or if `T` holds no register, which the hub never accepts, it is the register
/// of HEAD ([`register_of`]), and the hub decides.
///
/// # Errors
///
/// The failure to read the remote reference or the register, with its kind.
pub fn register_of_hub(
    repository: &Repository,
    remote: &RemoteName,
) -> Result<Option<Register>, ReviewError> {
    let main = RemoteRefName {
        remote: remote.clone(),
        kind: RefKind::Branch,
        name: BranchName::try_new(TARGET).expect("`main` is a branch name"),
    };
    let tip = repository
        .refs()
        .remote_ref(&main)
        .map_err(|error| ReviewError::of_kind(error.to_string(), error.kind()))?;
    let Some(tip) = tip else {
        return register_of(repository);
    };
    match Register::at_commit(repository.objects(), &tip.commit) {
        Ok(Some(register)) => Ok(Some(register)),
        Ok(None) => register_of(repository),
        Err(error) => Err(ReviewError::of_kind(
            format!("the actor register of `{main}` cannot be read: {error}"),
            error.kind(),
        )),
    }
}
