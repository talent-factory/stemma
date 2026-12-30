//! `check record` and `check list`: the results of the checks that the merge gate asks for
//! (ADR-004, ADR-019, ADR-025).
//!
//! `check record` hands a signer to the core, which signs the statement of the check and checks
//! the signature against the register before it writes anything; with `--remote` the statement
//! goes to the hub after its entry ([`Delivery`](crate::pr::Delivery)). `check list` has its JSON
//! object ([`json`]), and `check record` has [`Recorded::json`] (ADR-035, consequences;
//! STEMMA-483).

use std::path::{Path, PathBuf};

use stemma_core::check::Check;
use stemma_core::object::CommitId;
use stemma_core::oplog::CheckResult;
use stemma_core::repository::Revision;
use stemma_core::{Actor, AllowAll};

use crate::json::{json_value, quote, JSON_SCHEMA};
use crate::pr::{destination_named, own_statement, submit_after, Stated, Submitting};
use crate::review::{as_signer, check_error, commit_of, register_of, signer_of};
use crate::{open, Error};

/// The arguments of `check record`.
#[derive(Debug, Clone)]
pub struct CheckRecordRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file of the actor; required in an enforcing repository, where the command signs.
    pub key: Option<PathBuf>,
    /// The commit that was tested.
    pub commit: Revision,
    /// The result of the run.
    pub result: CheckResult,
    /// The tip of `main` that the commit was merged onto for the run; `None` if the commit was
    /// tested as it is.
    pub base: Option<Revision>,
    /// Where the statement goes besides this clone.
    pub submitting: Submitting,
}

/// The result of `check record`: the commit that was tested, and the entry of the check.
#[derive(Debug)]
pub struct Recorded {
    /// The commit that the revision named.
    pub commit: CommitId,
    /// The result of the run.
    pub result: CheckResult,
    /// The tip of `main` that the commit was merged onto for the run, as the revision named it;
    /// `None` if the commit was tested as it is.
    pub base: Option<CommitId>,
    /// The entry and its submission.
    pub stated: Stated,
}

/// Writes the result of a check run for a commit, and submits its statement to the hub if
/// `--remote` names one, unless `--offline` keeps it in the clone.
///
/// # Errors
///
/// A revision that names no commit, a refusal of the destination, and the failure of the core
/// ([`check_error`]): nothing is written then, except for an entry that is not known to be
/// flushed (code 3).
pub fn check_record(request: &CheckRecordRequest) -> Result<Recorded, Error> {
    let who = &request.actor;
    let repository = open(&request.repository)?;
    let commit = commit_of(&repository, &request.commit)?;
    let base = request
        .base
        .as_ref()
        .map(|revision| commit_of(&repository, revision))
        .transpose()?;
    let destination = destination_named(&repository, &request.submitting)?;
    let register = match &destination {
        Some(destination) => destination.register(&repository)?,
        None => register_of(&repository)?,
    };
    let key = request.key.as_deref();
    let signer = signer_of(register.as_ref(), key)?;
    if let Some(destination) = &destination {
        destination.check_ready(signer.is_some(), key)?;
    }
    let entry = match &destination {
        Some(destination) => repository.record_check_for(
            destination.repository(),
            commit,
            base,
            request.result,
            who,
            register.as_ref(),
            as_signer(&signer),
            &AllowAll,
        ),
        None => repository.record_check(
            commit,
            base,
            request.result,
            who,
            register.as_ref(),
            as_signer(&signer),
            &AllowAll,
        ),
    }
    .map_err(check_error)?;
    // A check belongs to no pull request, so a later submission names it by a pull request
    // of its commit: `pr submit` sends the checks of the heads of a pull request (the head of
    // its opening or one that an approval names), and no command sends a check of another
    // commit.
    let later = "only `stemma pr submit PULL` of a pull request whose head is this commit";
    let (delivery, failure) = match destination {
        Some(destination) => {
            let own = own_statement(&entry);
            let (delivery, failure) = submit_after(
                &destination,
                &repository,
                &entry,
                own,
                &[own],
                later,
                key,
                who,
            );
            (Some(delivery), failure)
        }
        None => (None, None),
    };
    Ok(Recorded {
        commit,
        result: request.result,
        base,
        stated: Stated {
            entry,
            delivery,
            failure,
        },
    })
}

impl Recorded {
    /// The result of `check record` as one JSON object and a newline (ADR-018): `commit`,
    /// `result` (`pass` or `fail`), `base` (`null` for a run on the commit as it is), as
    /// `check list --json` names them, and the fields of the entry and its submission that
    /// `pr open --json` has: `entry`, `statement`, and `submission`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"commit\":{},\"result\":{},\"base\":{},{}}}\n",
            quote(&self.commit.to_string()),
            quote(self.result.name()),
            json_value(self.base.as_ref()),
            self.stated.fields()
        )
    }
}

/// The results of the checks, in the order of their entries. It only reads.
///
/// # Errors
///
/// A repository that cannot be opened, and a failure to read the checks ([`check_error`]).
pub fn checks(repository: &Path) -> Result<Vec<Check>, Error> {
    let repository = open(repository)?;
    Ok(repository.checks().map_err(check_error)?)
}

/// A check of `check list` as one JSON object and a newline (`schema`, ADR-018): `number` (the
/// number of its entry), `time` (seconds since the Unix epoch), `result` (`pass` or `fail`),
/// `commit`, `base` (the tip of `main` that the commit was merged onto for the run, `null` for a
/// run on the commit as it is), `writer` (the actor line), and `stand_in` (true for a failing run
/// that stands in for a statement that could not be read).
#[must_use]
pub fn json(check: &Check) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"time\":{},\"result\":{},\"commit\":{},\
         \"base\":{},\"writer\":{},\"stand_in\":{}}}\n",
        check.number(),
        check.time(),
        quote(check.result().name()),
        quote(&check.commit().to_string()),
        json_value(check.base()),
        quote(&check.writer().to_string()),
        check.is_stand_in()
    )
}
