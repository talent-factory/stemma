//! `remote visibility`: a human owner makes the repository of a remote public or private on its
//! hub (ADR-030, decision 22, STEMMA-364).
//!
//! The command signs in to the repository of the remote with `--key`, whether or not the remote
//! asks for a sign-in, reads the statements that the hub holds, takes the last visibility
//! statement among them as the previous one, signs a visibility statement with the same key, and
//! submits it. The held answer is checked against the pinned key of the hub and the repository ID
//! of the remote, as for every submission. Nothing is written into the clone: the held statement
//! reaches it with the next fetch. A namespace repository is never public (ADR-027, STEMMA-410):
//! a change to public of a remote whose address names one is refused before the sign-in, and a
//! hub that names the namespace repository to its accepting operation refuses it as well with
//! `namespace-repository` (STEMMA-414), whatever the address says.
//!
//! Exit codes (chapter 12): 0 when the hub holds the statement; 1 for a change to public of a
//! namespace repository, for a refusal of the hub (`namespace-repository`, `private-only`,
//! `unchanged`, `key`, `not-owner`, `no-main`, `frozen`, and `previous -`, which says that the
//! statements of the hub went back), a renamed repository, a statement that cannot be signed, a
//! hub that cannot be reached or gives no answer of the protocol with another status, and a
//! gateway that fails (502) after the statement was sent, as it may have passed the statement
//! on; 2 for a usage error; 5 for damage of the configuration of the remote; 6 for
//! `previous <hash>`, when another owner changed the visibility first, for a hub that is busy
//! (503), limits the requests (429), or fails as a gateway (502) before the statement was sent,
//! and for a sign-in that the hub refused: a later call can succeed.

use std::path::PathBuf;

use stemma_core::failure::FailureKind;
use stemma_core::protocol::held::{HeldStatement, StatementRefusal};
use stemma_core::protocol::namespace::Visibility;
use stemma_core::protocol::RepositoryId;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{Outcome, SubmitError};
use stemma_core::signature::SshKeygen;
use stemma_core::{Actor, AllowAll};

use crate::json::{quote, JSON_SCHEMA};
use crate::network::{connect_signed_in, NetworkError};
use crate::statements::{hub_error, named_remote};
use crate::{open, Error};

/// The arguments of `remote visibility`.
#[derive(Debug, Clone)]
pub struct VisibilityRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The key file of a human owner, which signs in and signs the statement.
    pub key: PathBuf,
    /// The remote.
    pub remote: RemoteName,
    /// The visibility to set.
    pub visibility: Visibility,
}

/// The visibility statement that the hub holds.
#[derive(Debug)]
pub struct VisibilitySet {
    /// The remote.
    pub remote: RemoteName,
    /// The repository of the remote.
    pub repository: RepositoryId,
    /// The visibility that was set.
    pub visibility: Visibility,
    /// The statement as the hub holds it.
    pub held: Box<HeldStatement>,
}

/// Signs and submits a visibility statement for the repository of the remote, after the last
/// one that the hub holds.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Network`].
pub fn remote_visibility(request: &VisibilityRequest) -> Result<VisibilitySet, Error> {
    let repository = open(&request.repository)?;
    let config = named_remote(&repository, &request.remote)?;
    let visibility = request.visibility;
    // A namespace repository is never public (ADR-027, STEMMA-410): the core refuses it too,
    // but only after the sign-in, which is a request of its own.
    if visibility == Visibility::Public && config.address.names_namespace_repository() {
        return Err(NetworkError::refused(format!(
            "{}; nothing was sent",
            SubmitError::NamespaceRepository
        ))
        .into());
    }
    let mut transport = connect_signed_in(&config, &request.key, "; nothing was sent")
        .map_err(|unconnected| unconnected.error)?;
    let submission = repository
        .submit_visibility(
            &request.remote,
            visibility,
            &SshKeygen::new(&request.key),
            &mut transport,
            &request.actor,
            &AllowAll,
        )
        // A rename is an answer before the statement is sent, so nothing was changed; the
        // message of `Sent` says what a new call shows.
        .map_err(|error| {
            hub_error(
                &error,
                &request.remote,
                &config.address,
                &transport,
                "nothing was changed",
            )
        })?;
    let held = match submission.outcome {
        Outcome::Held(held) => held,
        // The hub holds no visibility statement although the reading named one: its statements
        // went back, which no other owner causes and no later call mends.
        Outcome::Refused(refusal @ StatementRefusal::Previous(None)) => {
            return Err(NetworkError::refused(format!(
                "{refusal}; the statements of the hub went back since they were read, and \
                 nothing was changed"
            ))
            .into())
        }
        Outcome::Refused(refusal @ StatementRefusal::Previous(Some(_))) => {
            return Err(NetworkError::of_kind(
                format!(
                    "{refusal}; another owner changed the visibility first, and nothing was \
                     changed; a later call reads the statements again and can succeed"
                ),
                FailureKind::Locked,
            )
            .into())
        }
        // The hub refuses the change to public of a namespace repository also when a hub of
        // before holds the same statement, so this answer does not say that nothing changed.
        Outcome::Refused(refusal @ StatementRefusal::NamespaceRepository) => {
            return Err(NetworkError::refused(format!(
                "{refusal}; the hub holds no new statement, and the visibility statements that \
                 it holds show whether an earlier one made the repository public"
            ))
            .into())
        }
        Outcome::Refused(refusal) => {
            return Err(NetworkError::refused(format!("{refusal}; nothing was changed")).into())
        }
    };
    Ok(VisibilitySet {
        remote: request.remote.clone(),
        repository: config.repository,
        visibility,
        held,
    })
}

impl VisibilitySet {
    /// One JSON object and a newline (ADR-018): `remote`, `repository`, `visibility`,
    /// `statement`, and `number`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"remote\":{},\"repository\":{},\"visibility\":{},\
             \"statement\":{},\"number\":{}}}\n",
            quote(self.remote.as_str()),
            quote(&self.repository.to_string()),
            quote(self.visibility.name()),
            quote(&self.held.hash().to_string()),
            self.held.number()
        )
    }
}
