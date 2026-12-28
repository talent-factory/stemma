//! `purge` in the clone: plans or applies the purge of a blob, finishes or undoes one that
//! stopped, and follows the purges of `main` on a hub (ADR-014). The core refuses an agent before
//! it reads the history.

use std::path::PathBuf;

use stemma_core::object::ObjectId;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{
    Aborted, FollowPurgePlan, FollowedPurge, PurgePlan, Purged, TagPolicy,
};
use stemma_core::{Actor, AllowAll};

use crate::{open, Error};

/// The arguments of `purge BLOB`.
#[derive(Debug, Clone)]
pub struct PurgeRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The blob to purge.
    pub blob: ObjectId,
    /// Whether a tag that points to a rewritten commit is refused or moved (`--move-tags`).
    pub tags: TagPolicy,
}

/// The arguments of `purge --resume` and `purge --abort`.
#[derive(Debug, Clone)]
pub struct StoppedPurgeRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
}

/// The arguments of `purge --follow REMOTE`.
#[derive(Debug, Clone)]
pub struct FollowRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The remote whose hub purged `main`.
    pub remote: RemoteName,
    /// Whether a tag that points to a rewritten commit is refused or moved (`--move-tags`).
    pub tags: TagPolicy,
}

/// What the purge of a blob would do. Nothing is written, not even a snapshot.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::Purge`].
pub fn plan(request: &PurgeRequest) -> Result<PurgePlan, Error> {
    open(&request.repository)?
        .plan_purge_with(request.blob, &request.actor, &AllowAll, request.tags)
        .map_err(Error::Purge)
}

/// Purges the blob: takes a snapshot, rewrites the history, replaces the entries by stubs, and
/// deletes the objects. If it stops, its journal finishes it ([`resume`]) or, before its entry,
/// undoes it ([`abort`]).
///
/// # Errors
///
/// [`Error::Open`] and [`Error::ApplyPurge`]; the code of the latter is 3 once the journal is
/// written.
pub fn apply(request: &PurgeRequest) -> Result<Purged, Error> {
    open(&request.repository)?
        .apply_purge_with(request.blob, &request.actor, &AllowAll, request.tags)
        .map_err(Error::ApplyPurge)
}

/// Finishes a purge that stopped, from its journal.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::ApplyPurge`].
pub fn resume(request: &StoppedPurgeRequest) -> Result<Purged, Error> {
    open(&request.repository)?
        .resume_purge(&request.actor, &AllowAll)
        .map_err(Error::ApplyPurge)
}

/// Undoes a purge that stopped before its entry was written.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::ApplyPurge`].
pub fn abort(request: &StoppedPurgeRequest) -> Result<Aborted, Error> {
    open(&request.repository)?
        .abort_purge(&request.actor, &AllowAll)
        .map_err(Error::ApplyPurge)
}

/// What following the purges of `main` on the hub of the remote would do. Nothing is written.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::FollowPurge`].
pub fn plan_follow(request: &FollowRequest) -> Result<FollowPurgePlan, Error> {
    open(&request.repository)?
        .plan_follow(&request.remote, &request.actor, &AllowAll, request.tags)
        .map_err(Error::FollowPurge)
}

/// Follows the purges of `main` on the hub of the remote: the derived blobs are purged together
/// in one purge (STEMMA-407). If it stops, its journal finishes it, or before its entry undoes
/// it, as a whole; [`stemma_core::repository::FollowPurgeError::secret_paths`] names the paths
/// that held a secret, which the journal does not keep.
///
/// # Errors
///
/// [`Error::Open`] and [`Error::FollowPurge`]; the code of the latter is 3 if something was
/// written.
pub fn follow(request: &FollowRequest) -> Result<FollowedPurge, Error> {
    open(&request.repository)?
        .apply_follow(&request.remote, &request.actor, &AllowAll, request.tags)
        .map_err(Error::FollowPurge)
}
