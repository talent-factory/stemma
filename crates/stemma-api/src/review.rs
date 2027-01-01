//! The failure of the review path ([`ReviewError`]), the functions that classify the errors of the
//! core that wrap the storage layers (code 5 for damage, 6 for a held lock), the mapping of the
//! failures of the merge gate, of a check, and of the lease to their codes (ADR-018, ADR-039), and
//! the register that HEAD or the hub of a remote judges a statement by (ADR-019, ADR-021,
//! ADR-025).
//!
//! The codes of the review path: 1 for a refusal, 5 for damage, 6 for a lock that is held or a
//! `main` that moves while the gate works (try again), and 3 if an entry is written and the rest
//! of the operation could not finish: an entry of `pr` or `check` that is not known to be flushed,
//! a proof of `lease override` that is not written, a lease file that is not replaced, a merge
//! whose move is not flushed, or a worktree of `main` that did not follow the merge.

use std::fmt;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::object::CommitId;
use stemma_core::oplog::OpLogError;
use stemma_core::pull::TARGET;
use stemma_core::refs::{BranchName, RefError, RefKind};
use stemma_core::register::{Mode, Register};
use stemma_core::remote::{RemoteName, RemoteRefName};
use stemma_core::repository::{CheckError, GateError, LeaseError, PullError, Repository, Revision};
use stemma_core::signature::{self, SshKeygen};
use stemma_core::statements::SetError;
use stemma_core::store::{ObjectStore, StoreError};

use crate::cause::{of_check, of_gate, of_lease, of_pull};
use crate::Cause;

/// Why an operation of the review path fails: the message, and the exit code that it ends with.
#[derive(Debug)]
pub struct ReviewError {
    message: String,
    code: u8,
    /// Boxed, so that the error stays small.
    cause: Option<Box<Cause>>,
}

impl ReviewError {
    /// A refusal: code 1.
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 1,
            cause: None,
        }
    }

    /// A failure of the given kind: code 5 for damage, 6 for a held lock, 1 otherwise.
    pub fn of_kind(message: impl Into<String>, kind: FailureKind) -> Self {
        Self {
            message: message.into(),
            code: crate::by_kind(kind),
            cause: None,
        }
    }

    /// An operation that has done its work but could not finish: code 3.
    pub fn incomplete(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 3,
            cause: None,
        }
    }

    /// The exit code of the failure.
    #[must_use]
    pub fn code(&self) -> u8 {
        self.code
    }

    /// The same failure with the given cause (ADR-039, decision 3), or without one for `None`.
    /// A cause is kept only with the code of its kind: a failure that ends with another code,
    /// such as 3 after a pointer moved, has none.
    #[must_use]
    pub(crate) fn with_cause(self, cause: Option<Cause>) -> Self {
        Self {
            cause: cause
                .filter(|cause| cause.code() == self.code)
                .map(Box::new),
            ..self
        }
    }

    /// The cause of the failure, if it has one (ADR-039, decision 3).
    #[must_use]
    pub fn failure_cause(&self) -> Option<&Cause> {
        self.cause.as_deref()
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
    let cause = of_pull(&error);
    pull_error_without_cause(error).with_cause(cause)
}

fn pull_error_without_cause(error: PullError) -> ReviewError {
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
/// A register that cannot be read is damage (code 5), except one in an open conflict (code 1).
pub fn register_of(repository: &Repository) -> Result<Option<Register>, ReviewError> {
    match Mode::of(repository) {
        Ok(Mode::Open) => Ok(None),
        Ok(Mode::Enforcing(register)) => Ok(Some(register)),
        Err(error) => Err(ReviewError::of_kind(
            format!("the actor register cannot be read: {error}"),
            match error {
                stemma_core::register::ModeError::Conflicted => FailureKind::Other,
                _ => FailureKind::Damaged,
            },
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

/// The failure of the merge gate (ADR-019, ADR-039): code 6 for a held lock or a `main` that moved
/// in every attempt (`Contended`), code 3 if the entry of the move is written and the rest did not
/// finish (`MoveFailed`, `PullNotRecorded`, `NotDurable`, or an entry that is not known to be
/// flushed), and otherwise the code of its kind: 5 for damage, 1 for a refusal.
#[must_use]
pub fn gate_error(error: GateError) -> ReviewError {
    let cause = of_gate(&error);
    gate_error_without_cause(error).with_cause(cause)
}

fn gate_error_without_cause(error: GateError) -> ReviewError {
    // A lock that is held, or a `main` that moves while the gate works: try again.
    if matches!(&error, GateError::Contended { .. }) {
        return ReviewError::of_kind(error.to_string(), FailureKind::Locked);
    }
    // The repair path records the merge itself, so its flush error arrives as `Pull`.
    let unflushed = match &error {
        GateError::Log(inner) | GateError::Pull(PullError::Log(inner)) => not_flushed(inner),
        _ => false,
    };
    if unflushed
        || matches!(
            error,
            GateError::MoveFailed { .. }
                | GateError::PullNotRecorded { .. }
                | GateError::NotDurable { .. }
        )
    {
        return ReviewError::incomplete(error.to_string());
    }
    ReviewError::of_kind(error.to_string(), gate_kind(&error))
}

/// [`gate_error`] for the merge with a hub, whose local verdict fails as the local gate does.
/// In a repair, where the hub holds the change already, the move of the local `main` with its
/// entry `gate-merge` can fail after that entry: an entry is written and the rest did not finish,
/// so the code is 3. `pr-merge` is not written, so the next `pr merge` of pull request `number`
/// records the merge, whatever the message of the move says about repeating it.
#[must_use]
pub fn gate_failure(error: GateError, number: u64) -> ReviewError {
    match &error {
        GateError::Update(inner) if inner.entry().is_some() => ReviewError::incomplete(format!(
            "{error}; pull request {number} is not recorded as merged yet: `stemma pr merge \
             {number}` records it, and moves nothing again if `main` holds the change"
        )),
        _ => gate_error(error),
    }
}

/// The failure of `check record` or of the list of the checks: code 3 for an entry that is not
/// known to be flushed, 1 for a statement that cannot be signed or is not valid by the register
/// (nothing is written then), and otherwise the code of its kind.
#[must_use]
pub fn check_error(error: CheckError) -> ReviewError {
    let cause = of_check(&error);
    check_error_without_cause(error).with_cause(cause)
}

fn check_error_without_cause(error: CheckError) -> ReviewError {
    if matches!(&error, CheckError::Log(inner) if not_flushed(inner)) {
        return ReviewError::incomplete(format!(
            "{error}; look at `check list`, and repeat the command if the entry is not there"
        ));
    }
    // The statement is signed and checked against the register before the first write.
    if matches!(
        error,
        CheckError::SignatureRequired
            | CheckError::KeyNotActive
            | CheckError::Sign(_)
            | CheckError::Proof(_)
    ) {
        return ReviewError::refused(format!("{error}; nothing is written"));
    }
    ReviewError::of_kind(error.to_string(), check_kind(&error))
}

/// The failure of an operation on a lease (ADR-004, ADR-039): code 3 for a failed write of the
/// lease file or an entry that is not known to be flushed, as an entry may be in the log without
/// the lease file following it, and otherwise the code of its kind: 5 for a lease file that is
/// damaged, 6 for a held lock, 1 for a refusal. A failed read wrote nothing.
#[must_use]
pub fn lease_error(error: LeaseError) -> ReviewError {
    let cause = of_lease(&error);
    lease_error_without_cause(error).with_cause(cause)
}

fn lease_error_without_cause(error: LeaseError) -> ReviewError {
    // Only a failed write can follow an entry; a failed read wrote nothing.
    let wrote = match &error {
        LeaseError::Io { operation, .. } => !operation.starts_with("read"),
        LeaseError::Log(inner) => not_flushed(inner),
        _ => false,
    };
    if wrote {
        return ReviewError::incomplete(format!(
            "{error}; an entry may be in the log without the lease file following it: repeat \
             the command, which decides again from the lease file"
        ));
    }
    ReviewError::of_kind(error.to_string(), lease_kind(&error))
}

/// The branch that `text` names, or a refusal.
pub(crate) fn branch_name(text: &str) -> Result<BranchName, ReviewError> {
    BranchName::try_new(text)
        .map_err(|error| ReviewError::refused(format!("branch {text:?}: {error}")))
}

/// The commit that a revision names: a commit ID that the store holds, the tip of a branch or
/// a tag, or the commit of a remote reference. A bare name that is both a branch and a tag is
/// refused; `heads/` or `tags/` decide.
pub(crate) fn commit_of(
    repository: &Repository,
    revision: &Revision,
) -> Result<CommitId, ReviewError> {
    let refs = repository.refs();
    let read = |error: RefError| ReviewError::of_kind(error.to_string(), error.kind());
    let found = match revision {
        Revision::Commit(id) => repository
            .objects()
            .resolve_commit(id)
            .map_err(|error: StoreError| ReviewError::of_kind(error.to_string(), error.kind()))?,
        Revision::Branch(name) => refs.branch(name).map_err(read)?,
        Revision::Tag(name) => refs.tag(name).map_err(read)?,
        Revision::Remote(name) => refs
            .remote_ref(name)
            .map_err(read)?
            .map(|reference| reference.commit),
        Revision::Name(name) => match (
            refs.branch(name).map_err(read)?,
            refs.tag(name).map_err(read)?,
        ) {
            (Some(_), Some(_)) => {
                return Err(ReviewError::refused(format!(
                    "{name} is a branch and a tag; write `heads/{name}` or `tags/{name}`"
                )))
            }
            (branch, tag) => branch.or(tag),
        },
    };
    found.ok_or_else(|| ReviewError::refused(format!("{revision} names no commit")))
}

/// The refusal of a command that signs in an enforcing repository and got no key.
pub(crate) fn missing_key() -> ReviewError {
    ReviewError::refused(
        "this repository is enforcing, so the command signs: pass `--key KEY_FILE`; nothing is \
         written",
    )
}

/// The signer of a command that makes a signed statement: the key of `--key` in an enforcing
/// repository, where it is required, and none in an open one, which does not read the key.
pub(crate) fn signer_of(
    register: Option<&Register>,
    key: Option<&std::path::Path>,
) -> Result<Option<SshKeygen>, ReviewError> {
    match (register, key) {
        (None, _) => Ok(None),
        (Some(_), Some(key)) => Ok(Some(SshKeygen::new(key))),
        (Some(_), None) => Err(missing_key()),
    }
}

/// The signer as the core takes it.
pub(crate) fn as_signer(signer: &Option<SshKeygen>) -> Option<&dyn signature::Signer> {
    signer
        .as_ref()
        .map(|signer| signer as &dyn signature::Signer)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use stemma_core::lease::LeaseFileError;
    use stemma_core::oplog::Entry;
    use stemma_core::refs::{LockHolder, RefParseError};
    use stemma_core::repository::{InitOptions, Retry, UpdateError};
    use stemma_core::{Actor, AllowAll};

    use super::*;

    /// Entry 1 of a repository made for the test: a real entry, which the failures after an
    /// entry carry.
    fn entry() -> Entry {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "stemma-api-review-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let actor: Actor = "human alice".parse().unwrap();
        let options = InitOptions::new(BranchName::try_new("main").unwrap());
        let repository = Repository::init(&dir, &options, &actor, &AllowAll).unwrap();
        let entry = repository.oplog().entries().unwrap().remove(0);
        let _ = std::fs::remove_dir_all(&dir);
        entry
    }

    fn locked() -> RefError {
        RefError::Locked {
            path: PathBuf::from("refs.lock"),
            holder: LockHolder::ThisProcess,
        }
    }

    fn corrupt() -> RefError {
        RefError::Corrupt {
            path: PathBuf::from("heads/main"),
            source: RefParseError::NotUtf8 { valid_up_to: 0 },
        }
    }

    fn unflushed() -> OpLogError {
        OpLogError::NotFlushed {
            entry: Box::new(entry()),
            path: PathBuf::from("oplog"),
            source: io::Error::other("the disk failed"),
        }
    }

    #[test]
    fn each_failure_of_the_gate_has_its_exit_code() {
        // A held lock or a `main` that moved in every attempt: try again.
        let contended = GateError::Contended {
            number: 3,
            attempts: 8,
            last: Retry::Stale,
        };
        assert_eq!(gate_error(contended).code(), 6);
        assert_eq!(gate_error(GateError::Refs(locked())).code(), 6);
        // Damage of the references.
        assert_eq!(gate_error(GateError::Refs(corrupt())).code(), 5);
        // A refusal.
        assert_eq!(gate_error(GateError::NoMain).code(), 1);
        // An entry is written, and the rest did not finish.
        assert_eq!(gate_error(GateError::Log(unflushed())).code(), 3);
        assert_eq!(
            gate_error(GateError::Pull(PullError::Log(unflushed()))).code(),
            3
        );
        // Code 3 comes first, also when the cause is damage.
        let move_failed = GateError::MoveFailed {
            entry: Box::new(entry()),
            source: corrupt(),
        };
        assert_eq!(gate_error(move_failed).code(), 3);
    }

    #[test]
    fn a_move_of_the_local_main_that_failed_after_its_entry_is_code_3_and_names_the_pull() {
        let update = UpdateError::MoveFailed {
            entry: Box::new(entry()),
            source: corrupt(),
        };
        let failed = gate_failure(GateError::Update(update), 7);
        assert_eq!(failed.code(), 3);
        assert!(
            failed
                .to_string()
                .contains("`stemma pr merge 7` records it"),
            "{failed}"
        );
        // Without an entry it is the failure of the gate.
        let failed = gate_failure(GateError::Update(UpdateError::Refs(locked())), 7);
        assert_eq!(failed.code(), 6);
    }

    #[test]
    fn each_failure_of_a_lease_has_its_exit_code() {
        let io = |operation| LeaseError::Io {
            operation,
            path: PathBuf::from("leases/main"),
            source: io::Error::other("the disk failed"),
        };
        // A failed read wrote nothing; a failed write may follow an entry.
        assert_eq!(lease_error(io("read the lease file")).code(), 1);
        let wrote = lease_error(io("replace the lease file"));
        assert_eq!(wrote.code(), 3);
        assert!(
            wrote
                .to_string()
                .contains("decides again from the lease file"),
            "{wrote}"
        );
        assert_eq!(lease_error(LeaseError::Log(unflushed())).code(), 3);
        assert_eq!(lease_error(LeaseError::Refs(locked())).code(), 6);
        let damaged = LeaseError::Corrupt {
            path: PathBuf::from("leases/main"),
            source: LeaseFileError::Shape,
        };
        assert_eq!(lease_error(damaged).code(), 5);
        let refused = LeaseError::NoLease {
            branch: BranchName::try_new("main").unwrap(),
        };
        assert_eq!(lease_error(refused).code(), 1);
    }

    #[test]
    fn each_failure_of_a_check_has_its_exit_code() {
        let unsigned = check_error(CheckError::SignatureRequired);
        assert_eq!(unsigned.code(), 1);
        assert!(
            unsigned.to_string().ends_with("nothing is written"),
            "{unsigned}"
        );
        let unflushed = check_error(CheckError::Log(unflushed()));
        assert_eq!(unflushed.code(), 3);
        assert!(
            unflushed.to_string().contains("`check list`"),
            "{unflushed}"
        );
        assert_eq!(check_error(CheckError::Refs(locked())).code(), 6);
        assert_eq!(check_error(CheckError::Refs(corrupt())).code(), 5);
    }
}
