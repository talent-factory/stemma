//! A repository: the metadata directory `.stemma/` with its object store and references
//! (ADR-009).
//!
//! The layout of `.stemma/` is:
//!
//! ```text
//! .stemma/
//! ├── format          "stemma-repository 28" and a newline; 2 to 27 before the cache of
//! │                   derived data
//! ├── log-id          "stemma-log-id 1" and the ID of the log, made by `init` (ADR-026)
//! ├── HEAD            "branch <name>" and a newline (the branch may not exist yet)
//! ├── working-copy    the ID of the working-copy commit and a newline (ADR-010)
//! ├── objects/        loose objects (ADR-007)
//! ├── refs/heads/     branches (ADR-008)
//! ├── refs/tags/      tags, made by the first tag (ADR-008)
//! ├── refs/remotes/   remote references, below `<remote>/heads/` and `<remote>/tags/` (ADR-008)
//! ├── remotes/        the configuration of the remotes, one file per remote (ADR-009)
//! ├── anchors/        the last confirmation of an anchor of the log, one file per remote (ADR-026)
//! ├── namespaces/     the namespace policy that a fetch kept, one file per remote (ADR-027)
//! ├── oplog/          the operation log: one numbered file per entry (ADR-011)
//! ├── oplog-tip       the number and the hash of the last entry of the log (ADR-011)
//! ├── leases/         one file per branch with a lease, made by the first one (ADR-004)
//! ├── proofs/         the proof of an entry that an actor signed, by its number (ADR-003)
//! ├── statements/     the signed statements, one file per statement, by its hash (ADR-025)
//! ├── purge-pending   the journal of a purge, only while it runs or after it stopped (ADR-014)
//! ├── fetch-pending   the journal of a fetch, only while it runs or after it stopped (ADR-023)
//! ├── derived/        the cache of derived data, made by its first entry (ADR-017)
//! ├── worktrees/      one state directory for each linked worktree (ADR-009)
//! │   └── <name>/     its own `HEAD` and `working-copy`, and `location`, the path of the worktree
//! └── tmp/            temporary files of the object store, the references, and the log
//!     └── receive-…/  those of one receiving operation, which holds no lock (ADR-023)
//! ```
//!
//! The directory of a linked worktree holds a file `.stemma` instead of a directory. The file
//! names the state directory of the worktree, and the state directory names the worktree back.
//!
//! A bare repository, as a hub holds it, has no working copy (ADR-009). Its directory is the
//! metadata directory itself, and it holds less:
//!
//! ```text
//! <directory>/
//! ├── format          "stemma-repository 28" and a newline
//! ├── bare            "stemma-bare" and a newline: the marker of a bare repository
//! ├── objects/        loose objects (ADR-007)
//! ├── refs/heads/     branches (ADR-008)
//! ├── refs/tags/      tags, made by the first tag (ADR-008)
//! ├── derived/        the cache of derived data, made by its first entry (ADR-017)
//! └── tmp/            temporary files of the object store, the references, and the cache
//!     └── receive-…/  those of one upload, which holds no lock (ADR-023)
//! ```
//!
//! It has no `HEAD`, no `working-copy`, no `oplog/` and `oplog-tip`, no `log-id`, no
//! `anchors/` and no `namespaces/`, no `leases/`, no
//! `worktrees/`, no `purge-pending`, and no `fetch-pending`. An operation that needs one of them
//! is refused with [`RefError::Bare`] before it reads or writes anything.

use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use std::time::{SystemTime, UNIX_EPOCH};

mod accept;
// The report on what a key did on a hub (STEMMA-314).
mod activity;
// The anchors of a log in a clone (ADR-026, STEMMA-300).
mod anchor;
// Blame on the cache of derived data (ADR-017, STEMMA-454).
mod blame;
mod bounds;
mod check;
mod checkout;
mod commit;
mod conflicted;
// The cache of derived data (ADR-017, STEMMA-454).
mod derived;
mod difference;
mod fetch;
mod follow;
mod gate;
// Generation numbers for the merge base on the cache of derived data (ADR-033, STEMMA-470).
mod generation;
// The checks of a clone against the hub of a remote (STEMMA-313).
mod hub_check;
mod lease;
mod merge_branch;
// The index of commit messages on the cache of derived data (ADR-017, STEMMA-454).
mod messages;
// The namespace policy (ADR-027, STEMMA-311).
mod namespace;
mod pin;
mod pull;
mod purge;
#[cfg(any(fuzzing, test))]
pub(crate) use purge::fuzz_journal;
mod rebase;
// The push and the merge with a remote (STEMMA-309).
mod push;
// Adding and removing a remote (STEMMA-305).
mod remote_config;
mod restore;
mod revision;
mod rewrite;
mod rules;
mod snapshot;
mod statements;
mod status;
// The submission of statements to a hub and their reading (STEMMA-312).
mod submit;
mod switch;
mod track;
// The guard of a clone that has not followed a purge of its hub (STEMMA-387).
mod unfollowed;
// The removal of unreachable objects on a bare repository (STEMMA-292).
mod unreachable;
mod verdict;
mod worktree;

pub use accept::{AcceptContext, AcceptError, CurrentVisibility, RecordDestination, RecordStep};
// The report on what a key did on a hub (STEMMA-314).
pub use activity::{ActivityError, KeyActivity, KeyMove, RestedMove, MAX_RECORD};
// The second entry of the accepting operation (STEMMA-299).
pub use accept::{
    held_in, last_visibility, record_in, statements_of_open_pulls, RangeError, ReadAccess,
    StatementDestination, StatementError,
};
// The preview of the verdict about `main` (STEMMA-452).
pub use accept::{MainPreview, PreviewContext, PreviewError};
// The anchors of a log (STEMMA-300).
use crate::protocol::anchor::LogId;
pub use accept::{anchors_in, AnchorDestination, AnchorError};
pub use anchor::{AnchorCheck, AnchorFinding, LogAnchorError};
// Blame on the cache of derived data (STEMMA-454).
pub use blame::{Blame, BlameError, BlameLine};
pub use bounds::Pause;
pub use check::CheckError;
pub use checkout::{remove_temp_files_for_exit, CheckoutError, CheckoutPlan, PlannedWrite};
pub use commit::{CommitError, Committed};
pub use conflicted::ConflictedFile;
pub use difference::{Comparison, Content, Diff, DiffError, FileDiff, Side, TextDiff};
pub use fetch::{
    read_ref_list, CloneError, FetchError, FetchStatementsError, Fetched, HubPurge, UnjudgedPurge,
    FETCH, MAX_REF_LIST,
};
pub use follow::{Behind, Followed};
pub use gate::{Dropped, DroppedReason, GateError, GateMerge, Retry, MAX_ATTEMPTS};
// The index of commit messages on the cache of derived data (STEMMA-454).
pub use messages::MessageSearchError;
// The checks of a clone against the hub of a remote (STEMMA-313).
pub use hub_check::{HubCheckError, RecordCheck, MAX_HUB_LIST};
pub use lease::{Claimed, LeaseError};
pub use merge_branch::{MergeBranchError, MergeKind, MergeResult, Merged};
// The namespace policy (ADR-027, STEMMA-311).
pub use namespace::{KeepNamespaceError, KeptNamespaceReadError, NamespaceError};
pub use pin::PinError;
pub use pull::{ListedPulls, PullError};
pub use purge::{
    Aborted, ApplyPurgeError, FollowPurgeCheck, FollowPurgeError, FollowPurgePlan, FollowedPurge,
    HubBranch, JournalError, LeftOut, MovedAway, PurgeError, PurgeFailure, PurgePlan, PurgeStep,
    Purged, RemotePurge, RemotePurgeError, RemotePurged, TagPolicy, UnjudgedFollow,
};
pub use push::{
    AnchorFailure, PushError, PushTarget, Pushed, RemoteMerge, RemoteMergeError, Uploaded,
    PIECE_ATTEMPTS, PIECE_BYTES,
};
pub use rebase::{RebaseError, Rebased, Replayed};
pub use remote_config::{AddedRemote, RemoteConfigError, RemoteSetup, RemovedRemote};
pub use restore::{RestoreError, RestorePlan, Restored};
pub use revision::{
    require_unreserved, NameError, ReservedPrefix, Revision, RevisionError, RevisionParseError,
    BRANCH_PREFIX, REMOTE_PREFIX, TAG_PREFIX,
};
pub use rewrite::{RewriteError, Rewritten};
pub use rules::{LevelError, PolicyError};
pub use snapshot::{SnapshotError, TakeOverAdvice, Unsupported};
pub use statements::{Disagreement, EvidenceError, StatementCheckError, StatementsVerified};
pub use status::{FileChange, FileChangeKind, Saved, Status, StatusError};
pub use submit::{broke_off, Outcome, Submission, SubmitError, MAX_HELD_LIST, SUBMIT};
pub use switch::{Changes, Handled, Planned, SwitchError, SwitchPlan, SwitchTarget, Switched};
pub use track::{normalize_path, normalize_path_in, TrackError, Tracking};
pub use unfollowed::{Unfollowed, UnfollowedError};
pub use unreachable::{RemovedObjects, UnreachableError};
pub use worktree::{AddedWorktree, RemovedWorktree, WorktreeBranch, WorktreeError, WorktreeInfo};

#[cfg(test)]
mod bare;

use crate::change::{ChangeId, GenerateError};
use crate::fault;
use crate::object::{Commit, CommitId, ObjectId, Tree, METADATA_DIR};
use crate::oplog::{
    Change, CheckEntry, Entry, FsOpLog, LeaseEntry, Moved, OpLogError, OperationName, PullEntry,
    Purge, RemoteConfigEntry, RemotePinEntry, TAKE_OVER,
};
use crate::refs::{
    encode_working_copy, BareLacks, BranchName, FsRefStore, Head, Logged, PurgeLock, RefError,
    RefStore, WriteLock, WORKTREES_DIR,
};
use crate::remote::{self, RemoteConfig, RemoteError, RemoteName, RemoteRef, RemoteRefName};
use crate::store::{
    create_dirs_synced as create_store_dirs, create_temp, flush_directory,
    sync_directory as flush_store_directory, unique_temp_name, FsObjectStore, ObjectStore,
    StoreError, INIT_STAGING_PREFIX,
};
use crate::verify::RefVerifyError;
use crate::{Actor, ActorRef, Allowed, Authorizer};

use worktree::POINTER_PREFIX;

/// The version of the repository format that `init` and `init_bare` write, and that a purge,
/// every new entry of the log, and the first entry of the cache move a repository to: version 28,
/// the cache of derived data in `derived/` (STEMMA-454, ADR-017, ADR-009). Version 27 was the
/// journal `stemma-purge 4` of a purge of several blobs (STEMMA-407, ADR-014, ADR-009). Version 26
/// was the line `purge` of the
/// entry `fetch` (STEMMA-386, ADR-011, ADR-009). Version 25 was the token key in the register, in a
/// signed statement, and in a signature (STEMMA-293, ADR-020, ADR-009). Version 24 was the line
/// `opening` of the entries `pr-close`, `pr-approve`, and `pr-merge` (STEMMA-331, ADR-011,
/// ADR-009). Version 23 was the lines `statement` and `merge` of the entry `fetch` (STEMMA-325,
/// ADR-011, ADR-009). Version 22 was the directory
/// `namespaces/` with the namespace policy that a fetch brought from each remote (STEMMA-311,
/// ADR-027, ADR-009). Version 21 was the entry `push` with the line `receipt` (STEMMA-309,
/// ADR-008, ADR-009, ADR-011). Version 20 was the entries `remote-add` and
/// `remote-remove`, which add and remove a remote (STEMMA-305, ADR-009, ADR-011). Version 19
/// was the file `log-id` with the ID of the log and the directory `anchors/` with the last
/// confirmation of an anchor per remote (STEMMA-300, ADR-026, ADR-009). Version 18 was the
/// entry `remote-pin`, which pins the key of the hub of a remote again (STEMMA-297, ADR-026,
/// ADR-011). Version 17 was the
/// line `remote` of an entry, which the entry `fetch` writes (STEMMA-295, ADR-008, ADR-011),
/// version 16 the signed
/// statements in `statements/` and the entries that name them (STEMMA-290, ADR-025, ADR-009,
/// ADR-011), version 15 the bare repository with its marker `bare` (STEMMA-284, ADR-009), version 14 the
/// configuration of the remotes and the
/// remote references (STEMMA-285, ADR-008, ADR-009), version 13 the line `former-owner` of the
/// entry `worktree-remove` (STEMMA-217, ADR-011). Version 12 was the kind in the stub (ADR-011,
/// ADR-014), version 11 was the entry `check` (ADR-019, ADR-011),
/// version 10 was the entry `pr-approve` (ADR-004, ADR-011), version 9 the pull request entries
/// `pr-open`, `pr-close`, and `pr-merge`, version 8 the lease of a branch (ADR-009).
const FORMAT_VERSION: u32 = 28;

/// The versions of the repository format that this code reads. Version 3 adds the stub and the
/// `purge` entry to the operation log and the journal `purge-pending` (ADR-014). A repository
/// moves to it with its first purge, before the journal is written, so that a program that knows
/// only version 2 refuses a log that it cannot read and does not write past a journal it does not
/// know. Version 4 adds the hash chain: entries of version 3 and the tip file of version 2. A
/// repository moves to it before its first entry in the chain, for the same reason: a program
/// that knows only version 3 would write entries outside the chain after it. Version 5 adds the
/// owner to the file `working-copy`: a repository moves to it with its next entry, and the actor
/// of the command that causes the rise becomes the owner, so that a program that knows only
/// version 4 refuses a file that it cannot read. Version 6 adds the lines `worktree` and
/// `location` to an entry of the log and the journal `stemma-purge 2`: a repository moves to it
/// with its next entry or purge, so that a program that knows only version 5 refuses a log or a
/// journal that it cannot read, instead of reporting damage. Version 7 adds the line `tags` to a
/// `purge` entry and the journal `stemma-purge 3` for a purge that moves tags (STEMMA-185), with
/// the same rise and for the same reason. Version 8 adds the four lease entries and the directory
/// `leases/`: a repository moves to it with its next entry or purge, the first lease entry among
/// them, so that a program that knows only version 7 refuses a log whose entries it cannot
/// read, instead of reporting damage. Version 9 adds the three pull request entries, version
/// 10 the entry `pr-approve` and the proofs of approvals, version 11 the entry `check`, and
/// version 12 the kind in the stub (`stemma-oplog 4`, STEMMA-256), and version 13 the line
/// `former-owner` of the entry `worktree-remove` (STEMMA-217), with the same rise and for the
/// same reason. Version 14 adds the directory `remotes/` with the configuration of the remotes
/// and the remote references below `refs/remotes/` (STEMMA-285): a program that knows only
/// version 13 would not count a remote reference as a root, so a purge of it could remove what
/// the reference names, and it refuses the repository instead. Version 15 adds the bare
/// repository (STEMMA-284): a directory with the marker
/// `bare` and without `HEAD`, `working-copy`, and the log. A bare repository is made in version
/// 15, so that a program that knows only version 14 refuses it with the unsupported version and
/// does not report a missing `HEAD` as damage; a repository with a working copy changes nothing
/// in its files and rises with its next entry or purge, as before. Version 16 adds the signed
/// statements (STEMMA-290, ADR-025): the directory `statements/`, the line `statement <hash>` of
/// the entries `pr-open`, `pr-close`, and `pr-approve`, and the entry `check` of version 2 with
/// that line. A program that knows only version 15 refuses such an entry as damage, so the
/// repository rises with its next entry or purge and that program refuses the repository
/// instead. A repository of an older version is read as it is: its entries of a pull request
/// and of a check stay entries of the chain, and `op verify` still checks their proof files, but
/// they name no statement and are no evidence any more. The evidence has one form (ADR-025),
/// so a pull request that was open is opened again, and a check is recorded again. Version 17
/// adds the line `remote` of an entry (STEMMA-295, ADR-011), with the old and the new state of a
/// remote reference, which the entry `fetch` and the restore of one write. A program that knows
/// only version 16 refuses such a line as damage, so the repository rises with its next entry or
/// purge, as before. Version 18 adds the entry `remote-pin` (STEMMA-297, ADR-026), which pins the
/// key of the hub of a remote again. A program that knows only version 17 reads it as a change
/// without a pointer, which is damage, so the repository rises with its next entry or purge.
/// Version 19 adds the file `log-id` and the directory `anchors/` (STEMMA-300, ADR-026). `init`
/// writes the ID; a repository of an older version rises to 19 when it gets its ID or keeps a
/// confirmation, and with its next entry or purge, and the rise writes the ID first, so every
/// repository of 19 with a log has it. A program that knows only version 18 keeps no
/// ID, so a second program of the same `.stemma` could give the log another one and the hub
/// would see two logs; it refuses the repository instead. A bare repository has no log.
/// Version 20 adds the entries `remote-add` and `remote-remove` (STEMMA-305, ADR-011), which add
/// and remove a remote with its configuration. A program that knows only version 19 reads such an
/// entry as a change without a pointer, which is damage, so the repository rises with its next
/// entry or purge. Version 21 adds the entry `push` (STEMMA-309, ADR-011), a change with the line
/// `receipt` of the hub. A program that knows only version 20 refuses the line as damage, so the
/// repository rises with its next entry or purge. Version 22 adds the directory
/// `namespaces/` (STEMMA-311, ADR-027): a fetch or a `remote add` keeps there the namespace
/// policy that the list of references names, and the local gate evaluates it beside the policy
/// of `main`. A program that knows only version 21 would merge without the namespace policy, so
/// the repository rises to 22 before a fetch or a `remote add` writes the first file, and with
/// its next entry or purge. Version 23 adds the lines `statement` and `merge` of the entry
/// `fetch` (STEMMA-325, ADR-011), the statements and the merges that a fetch received from a
/// hub. A program that knows only version 22 refuses the lines as damage, so the repository
/// rises with its next entry or purge. Version 24 adds the line `opening` of the entries
/// `pr-close`, `pr-approve`, and `pr-merge` (STEMMA-331, ADR-011), the hash of the opening of
/// their pull request, which tells apart the openings that one fetch brought. A program that
/// knows only version 23 refuses the line as damage, so the repository rises with its next
/// entry or purge. Version 25 adds no file and no line: a key of the type
/// `sk-ssh-ed25519@openssh.com` may stand in the register, which then has version 3, and wherever
/// else a key or a signature stands (STEMMA-293, ADR-020). A program that knows only version 24
/// refuses such a key as damage, so the repository rises with its next entry or purge. Version 26
/// adds the line `purge` of the entry `fetch` (STEMMA-386, ADR-011), the old and the new tip of a
/// purge of `main` that a fetch recognized on the hub, which the entry `push` of `purge --remote`
/// names as well (STEMMA-389). A program that knows only version 25
/// refuses the line as damage, so the repository rises with its next entry or purge. Version 27
/// adds the journal `stemma-purge 4` of a purge of several blobs, which `purge --follow` writes
/// (STEMMA-407, ADR-014). A program that knows only version 26 would read it as a damaged journal
/// and ask for a repair by hand, so the repository rises before the journal is written, as with
/// every purge, and that program refuses the repository instead. A bare repository writes no
/// entry, so it keeps the version it was made with, until a purge. Version 28 adds the cache of
/// derived data in `derived/` (STEMMA-454, ADR-017). A program that knows only version 27 would
/// purge without removing the cache, which can hold what the purge removes, and report success;
/// the repository rises before the first entry of the cache is written, with its next entry of
/// the log, and with its next purge, and that program refuses it instead. A bare repository rises
/// with the first entry of its cache as well.
const READ_VERSIONS: [u32; 27] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28,
];

/// The name that the temporary directory of `init_bare` starts with. It differs from
/// [`INIT_STAGING_PREFIX`], the one of `init`: a writer that takes the lock of the references
/// removes the directories of that name next to its `.stemma` as stale (ADR-009), and a bare
/// repository may be made in a directory that holds a `.stemma`.
const BARE_STAGING_PREFIX: &str = ".stemma-bare-";

/// The first version of the format that knows a bare repository: `init_bare` writes no lower
/// one, so `open_bare` reads no lower one either.
const BARE_SINCE: u32 = 15;

const _: () = assert!(BARE_SINCE <= FORMAT_VERSION);

/// The name of the file that marks a bare repository (ADR-009).
const BARE_MARKER: &str = "bare";

/// The content of the file [`BARE_MARKER`].
const BARE_MARKER_CONTENT: &str = "stemma-bare\n";

// A purge and every new entry of the log move a repository to `FORMAT_VERSION` (ADR-011,
// ADR-014). It is the highest that this code reads, so neither lowers a version.
const _: () = assert!(FORMAT_VERSION == READ_VERSIONS[READ_VERSIONS.len() - 1]);

/// The name that the file `format` starts with, followed by the version.
const FORMAT_PREFIX: &str = "stemma-repository ";

/// The longest `format` file that is read. A longer file is not in canonical form anyway.
const FORMAT_MAX_LEN: u64 = 64;

/// How many names are tried for the temporary directory of `init` before it gives up.
const STAGING_ATTEMPTS: usize = 16;

/// The versions of [`READ_VERSIONS`] as a phrase for a message: each run of versions that follow
/// each other as `a to b`, so a version that is left out is not named as supported.
fn supported_versions() -> String {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &version in &READ_VERSIONS {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == version => *last = version,
            _ => runs.push((version, version)),
        }
    }
    let runs: Vec<String> = runs
        .into_iter()
        .map(|(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first} to {last}")
            }
        })
        .collect();
    runs.join(" and ")
}

/// The content of the file `format` that `init` writes: the prefix, the version, and a newline.
fn format_content() -> String {
    format_of(FORMAT_VERSION)
}

/// The content of the file `format` for a version.
fn format_of(version: u32) -> String {
    format!("{FORMAT_PREFIX}{version}\n")
}

/// Moves the repository whose metadata directory is `dir` to `version` of the format, unless the
/// file `format` names it already. The new content goes to a temporary file in `tmp/`, is flushed,
/// and is renamed over the file, and the directory is flushed, so a reader sees the old or the new
/// version and never a mix. A purge and the writer of an entry call it (ADR-011, ADR-014). The
/// version is never lowered: a file that names `version` or a higher one is left alone.
///
/// If the directory cannot be flushed after the rename, the old content is put back the same way
/// and the error of the flush is returned. A later call then finds the old version and raises it
/// again, flush included; without that, it would find the new version, skip the flush, and let an
/// entry of the chain rest on a format file that a crash may undo. The callers write nothing
/// after an error, so the old version may stay on disk. If the old content cannot be put back
/// either, that error is returned instead, as it names the file that holds the new version.
fn raise_format(dir: &Path, version: u32) -> Result<(), StoreError> {
    raise_format_with(dir, version, &flush_store_directory)
}

/// [`raise_format`] with the flush of the directory as a parameter, so that a test can fail it.
fn raise_format_with(
    dir: &Path,
    version: u32,
    flush: &dyn Fn(&Path) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let path = dir.join("format");
    let current = fault::read(&path).map_err(|source| StoreError::Io {
        operation: "read the format file",
        path: path.clone(),
        source,
    })?;
    let found = parse_format(&current).and_then(|digits| digits.parse::<u32>().ok());
    if found.is_some_and(|found| found >= version) {
        return Ok(());
    }
    let temp_dir = dir.join("tmp");
    create_store_dirs(dir, &temp_dir)?;
    // Version 19 knows the ID of the log (ADR-026): a repository with a log gets it before the
    // file names 19, so that every repository of 19 has one. A bare repository has no log.
    let bare = exists(&dir.join(BARE_MARKER)).map_err(|source| StoreError::Io {
        operation: "inspect the marker of a bare repository",
        path: dir.join(BARE_MARKER),
        source,
    })?;
    if version >= anchor::LOG_ID_SINCE
        && found.is_none_or(|found| found < anchor::LOG_ID_SINCE)
        && !bare
    {
        anchor::ensure_log_id(dir)?;
    }
    replace_format(
        &temp_dir,
        &path,
        format_of(version).as_bytes(),
        "replace the format file",
    )?;
    flush(dir).or_else(|error| {
        replace_format(&temp_dir, &path, &current, "restore the format file")?;
        Err(error)
    })
}

/// Writes `content` to a new temporary file in `temp_dir`, flushes it, and renames it over the
/// format file at `path`. The directory is not flushed. `operation` names the rename in an error.
fn replace_format(
    temp_dir: &Path,
    path: &Path,
    content: &[u8],
    operation: &'static str,
) -> Result<(), StoreError> {
    let (mut file, mut temp) = create_temp(temp_dir, &mut unique_temp_name)?;
    let io = |operation: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| StoreError::Io {
            operation,
            path,
            source,
        }
    };
    file.write_all(content)
        .map_err(io("write the temporary file", &temp.path))?;
    file.sync_all()
        .map_err(io("flush the temporary file", &temp.path))?;
    drop(file);
    fault::rename(&temp.path, path).map_err(io(operation, path))?;
    temp.disarm();
    Ok(())
}

/// Reads the file `format` and returns the version as the decimal digits that it holds. It
/// accepts what [`format_content`] writes for any version, however large, and nothing else: the
/// prefix, decimal digits without a leading zero, and a newline. Returns `None` for any other
/// input. The version stays text so that a number too large for any integer is still reported
/// as an unsupported version and not as a damaged file.
fn parse_format(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    let digits = text.strip_prefix(FORMAT_PREFIX)?.strip_suffix('\n')?;
    let canonical = !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && (digits.len() == 1 || !digits.starts_with('0'));
    canonical.then_some(digits)
}

/// Reads the file `format` in the metadata directory `metadata_dir` and checks that this code reads
/// its version. With `owned` (Unix), the file is read through a handle on the directory that was
/// checked for its owner (see [`Repository::open_with`]). Returns the version.
fn check_format(metadata_dir: &Path, owned: bool) -> Result<u32, OpenError> {
    let format_path = metadata_dir.join("format");
    #[cfg(unix)]
    let bytes = if owned {
        read_format_owned(metadata_dir, &format_path)?
    } else {
        read_format(&format_path)?
    };
    #[cfg(not(unix))]
    let bytes = {
        let _ = owned;
        read_format(&format_path)?
    };
    let Some(found) = parse_format(&bytes) else {
        return Err(OpenError::MalformedFormat { path: format_path });
    };
    match READ_VERSIONS
        .iter()
        .find(|known| found == known.to_string())
    {
        Some(version) => Ok(*version),
        None => Err(OpenError::UnsupportedFormat {
            path: format_path,
            found: found.to_owned(),
        }),
    }
}

/// What [`Repository::init`] needs besides the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitOptions {
    initial_branch: BranchName,
}

impl InitOptions {
    /// Options for a repository whose HEAD points to `initial_branch`. The branch itself does not
    /// exist until the first commit.
    pub fn new(initial_branch: BranchName) -> Self {
        Self { initial_branch }
    }

    /// The branch that HEAD points to in a new repository.
    pub fn initial_branch(&self) -> &BranchName {
        &self.initial_branch
    }
}

impl Default for InitOptions {
    /// The initial branch is `main`.
    fn default() -> Self {
        Self::new(BranchName::try_new("main").expect("`main` is a valid branch name"))
    }
}

/// An open repository: the directory that contains `.stemma/`, with its object store, its
/// references, and its operation log.
///
/// The value holds paths only and no handle, so a clone is as good as the original. That is a
/// promise of this type: a field that makes a clone wrong, such as an open lock, has to remove
/// the `Clone` first. The one other field, the take-over of [`taking_over`](Self::taking_over),
/// is shared by the clones on purpose.
#[derive(Debug, Clone)]
pub struct Repository {
    /// The directory of the working copy: the one that holds `.stemma`, as a directory in the main
    /// worktree and as a pointer file in a linked one.
    path: PathBuf,
    /// The metadata directory that every worktree shares (ADR-009).
    shared: PathBuf,
    /// The name of the state directory if this is a linked worktree, `None` for the main one.
    worktree: Option<String>,
    objects: FsObjectStore,
    refs: FsRefStore,
    oplog: FsOpLog,
    /// Whether the repository is bare (ADR-009): `path` and `shared` are then the same
    /// directory, and there is no working copy, no `HEAD`, and no operation log.
    bare: bool,
    /// Set by [`taking_over`](Self::taking_over): the snapshots take the working copy over, and
    /// the entry of the take-over goes here. Clones share it, which is what a clone of a value
    /// that takes over should do.
    take_over: Option<Arc<Mutex<Option<Entry>>>>,
}

impl Repository {
    /// Creates a repository in `path`. Missing directories on the way are created.
    ///
    /// The call asks `authorizer` first (ADR-002); the operation is `init` and the target is the
    /// directory. If `.stemma` exists in `path`, even as an empty directory or as a link, the call
    /// fails before it creates anything but missing parent directories.
    ///
    /// The metadata directory is built under a temporary name next to its final place,
    /// `.stemma-init-<pid>-<n>-<random>`, and moved into place with one rename. A failure
    /// removes the temporary directory again, so it leaves no half-made `.stemma`. If that
    /// removal fails too, the error says so and names the directory, and a process that is
    /// killed in the middle leaves it behind. The next command that writes in the repository
    /// that then exists in `path` removes it under the lock of the references (ADR-009,
    /// STEMMA-31); otherwise it can be removed by hand. HEAD points to the initial branch of
    /// `options`, which does not exist yet.
    ///
    /// The check for an existing `.stemma` and the rename are two steps. If another process
    /// creates `.stemma` in between, the rename fails and the call returns
    /// [`InitError::AlreadyExists`]; a repository that the other process built is never changed.
    /// On Unix, an *empty* `.stemma` that appears in that window is replaced, because `rename`
    /// replaces an empty directory.
    ///
    /// The first entry of the operation log is written here: operation `init`, HEAD from nothing to
    /// the initial branch, and the actor. It is the only place where an entry is written without the
    /// lock of the references, because no other writer can see the directory yet.
    ///
    /// Everything that is created is flushed to disk, including missing parent directories.
    /// Platforms that cannot flush a directory give the atomicity but not the durability.
    ///
    /// # Errors
    ///
    /// Returns [`InitError::ReservedName`] if the initial branch starts with a reserved prefix
    /// (before the authorizer is asked), [`InitError::Denied`] if the authorizer refuses,
    /// [`InitError::AlreadyExists`] if `.stemma` exists in `path` (nothing is changed),
    /// [`InitError::Io`] if the storage fails (the temporary directory is removed),
    /// [`InitError::Log`] if the first entry could not be written (among others an actor that is
    /// too long for an entry), [`InitError::Leftover`] if a failure is followed by one to remove
    /// the temporary directory, and [`InitError::NotDurable`] if the repository is complete but
    /// the final flush failed. After `NotDurable`, [`Repository::open`] works.
    pub fn init(
        path: impl AsRef<Path>,
        options: &InitOptions,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Self, InitError> {
        let path = path.as_ref();
        require_unreserved(options.initial_branch.clone()).map_err(InitError::ReservedName)?;
        let target = path.join(METADATA_DIR);
        let Some(allowed) = Allowed::ask(
            authorizer,
            actor,
            &OperationName::try_new("init").expect("`init` is a valid operation name"),
            &path.display().to_string(),
        ) else {
            return Err(InitError::Denied {
                path: path.to_path_buf(),
            });
        };
        create_dirs_synced(path)?;
        if exists(&target).map_err(InitError::io("inspect", &target))? {
            return Err(InitError::AlreadyExists { path: target });
        }
        let staging = create_staging(path, &mut || {
            format!("{INIT_STAGING_PREFIX}{}", unique_temp_name())
        })?;
        install(&staging, &target, options, actor, &allowed)?;
        flush_directory(path).map_err(|source| InitError::NotDurable {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(Self::at(path))
    }

    /// Opens the repository in `path`, the directory that contains `.stemma/`. It checks the file
    /// `format` before it returns, which the stores do not do themselves (ADR-007). It does not
    /// check `HEAD`, `objects/`, or `refs/`; the stores report what is wrong with them when they
    /// are used.
    ///
    /// # Errors
    ///
    /// Returns [`OpenError::NotARepository`] if there is no `.stemma`,
    /// [`OpenError::NotADirectory`] if `.stemma` is a file or a link that leads nowhere,
    /// [`OpenError::MissingFormat`], [`OpenError::FormatNotRegular`],
    /// [`OpenError::MalformedFormat`], or [`OpenError::UnsupportedFormat`] if the file `format`
    /// is missing, is not a regular file (a directory, a FIFO, or a device, on Unix), is not in
    /// canonical form, or is of another version, [`OpenError::Bare`] if the metadata directory
    /// holds the marker of a bare repository, which [`open_bare`](Self::open_bare) opens (for a
    /// linked worktree: the directory that the worktrees share), [`OpenError::MalformedBareMarker`]
    /// if something else than that marker is at its name, and [`OpenError::Io`] if the storage
    /// fails.
    ///
    /// It checks no owner and follows a link at `.stemma` or at `format`;
    /// [`discover`](Self::discover) is the call that checks who owns the repository.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, OpenError> {
        Self::open_with(path.as_ref(), false)
    }

    /// Opens as [`open`](Self::open) does. With `owned` (Unix), it also holds `.stemma` as a
    /// handle without following a link, checks the owner of that handle, and reads `format`
    /// through it (ADR-009), so a `.stemma` that was swapped after the look at its path is
    /// refused before `format` is read. Only `format` is read through the handle: the stores of
    /// the result work by path, and a swap after this call is not seen. Without Unix, `owned`
    /// changes nothing.
    fn open_with(path: &Path, owned: bool) -> Result<Self, OpenError> {
        let metadata_dir = path.join(METADATA_DIR);
        match fs::metadata(&metadata_dir) {
            Ok(metadata) if metadata.is_dir() => {}
            // A file, and not a link to one, is the pointer of a linked worktree (ADR-009).
            Ok(metadata)
                if metadata.is_file()
                    && fs::symlink_metadata(&metadata_dir).is_ok_and(|m| m.is_file()) =>
            {
                return worktree::open_linked(path, owned);
            }
            Ok(_) => return Err(OpenError::NotADirectory { path: metadata_dir }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A link that leads nowhere is not "no `.stemma`": something is in the way.
                return Err(match fs::symlink_metadata(&metadata_dir) {
                    Ok(_) => OpenError::NotADirectory { path: metadata_dir },
                    Err(_) => OpenError::NotARepository {
                        path: path.to_path_buf(),
                    },
                });
            }
            // `path` is not a directory, so nothing can be inside it.
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                return Err(OpenError::NotARepository {
                    path: path.to_path_buf(),
                });
            }
            Err(error) => return Err(OpenError::io("inspect", &metadata_dir)(error)),
        }
        check_format(&metadata_dir, owned)?;
        if has_bare_marker(&metadata_dir)? {
            return Err(OpenError::Bare { path: metadata_dir });
        }
        Ok(Self::at(path))
    }

    /// Creates a bare repository in `path`: a repository without a working copy, as a hub holds
    /// it (ADR-009, ADR-022). `path` becomes the metadata directory itself and must not exist;
    /// missing directories above it are created. The new directory holds `format`, the marker
    /// `bare`, `objects/`, `refs/heads/`, and `tmp/`, and nothing else: no `HEAD`, no
    /// `working-copy`, and no operation log, so no first entry is written and `actor` is
    /// recorded nowhere. Whoever holds the bare repository records who made it; on a hub that is
    /// the record beside it (ADR-025).
    ///
    /// The call asks `authorizer` first, as [`init`](Self::init) does: the operation is `init`
    /// and the target is the directory. The directory is built under a temporary name next to
    /// its final place, `.stemma-bare-<pid>-<n>-<random>`, and moved into place with one rename,
    /// and everything that is created is flushed. A process that is killed in the middle leaves
    /// the temporary directory behind; no later command removes it, as it lies beside the
    /// repository and not in a working copy, so the one who holds the directory removes it. The
    /// name is not the one of [`init`](Self::init), so no writer of a repository in the same
    /// directory takes it for stale while it is built.
    ///
    /// The check for an existing `path` and the rename are two steps, as for
    /// [`init`](Self::init): on Unix an *empty* directory that appears at `path` in between is
    /// replaced, because `rename` replaces an empty directory. Missing directories above `path`
    /// that the call created stay after a failure.
    ///
    /// # Errors
    ///
    /// Returns [`InitError::Denied`] if the authorizer refuses, [`InitError::AlreadyExists`] if
    /// something is at `path`, even an empty directory or a link (nothing is changed),
    /// [`InitError::Io`] if the storage fails (the temporary directory is removed),
    /// [`InitError::Leftover`] if a failure is followed by one to remove the temporary
    /// directory, and [`InitError::NotDurable`] if the repository is complete but the final
    /// flush failed. After `NotDurable`, [`open_bare`](Self::open_bare) works.
    pub fn init_bare(
        path: impl AsRef<Path>,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Self, InitError> {
        let path = path.as_ref();
        let Some(allowed) = Allowed::ask(
            authorizer,
            actor,
            &OperationName::try_new("init").expect("`init` is a valid operation name"),
            &path.display().to_string(),
        ) else {
            return Err(InitError::Denied {
                path: path.to_path_buf(),
            });
        };
        if exists(path).map_err(InitError::io("inspect", path))? {
            return Err(InitError::AlreadyExists {
                path: path.to_path_buf(),
            });
        }
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        create_dirs_synced(parent)?;
        let staging = create_staging(parent, &mut || {
            format!("{BARE_STAGING_PREFIX}{}", unique_temp_name())
        })?;
        install_with(&staging, path, &allowed, fill_bare)?;
        flush_directory(parent).map_err(|source| InitError::NotDurable {
            path: parent.to_path_buf(),
            source,
        })?;
        Ok(Self::bare_at(path))
    }

    /// Opens the bare repository in `path`, the directory that [`init_bare`](Self::init_bare)
    /// made: the metadata directory itself, not a directory that contains `.stemma/`. It checks
    /// the file `format` and the marker `bare` before it returns, and nothing else; the stores
    /// report what is wrong with the rest when they are used. It checks no owner and follows a
    /// link at `path` and at `format`, as [`open`](Self::open) does; a link in the place of the
    /// marker is not followed and is [`OpenError::MalformedBareMarker`].
    ///
    /// The result has the object store and the references of the repository, and every operation
    /// that needs a working copy or the operation log is refused with [`RefError::Bare`]
    /// (see [`is_bare`](Self::is_bare)).
    ///
    /// # Errors
    ///
    /// Returns [`OpenError::Missing`] if `path` does not exist, [`OpenError::NotADirectory`] if
    /// it is no directory, the errors of the file `format` as [`open`](Self::open) does (a
    /// directory that contains `.stemma/` has no `format` of its own, so the root of a
    /// repository with a working copy is [`OpenError::MissingFormat`]),
    /// [`OpenError::NotBare`] if the directory has a `format` and no marker, as the `.stemma/`
    /// of a repository with a working copy does, [`OpenError::MalformedBareMarker`] if the
    /// marker is not the file that `init_bare` writes, [`OpenError::BareFormat`] if the marker
    /// stands beside a `format` of a version before 15, which `init_bare` never writes, and
    /// [`OpenError::Io`] if the storage fails.
    pub fn open_bare(path: impl AsRef<Path>) -> Result<Self, OpenError> {
        let path = path.as_ref();
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(OpenError::NotADirectory {
                    path: path.to_path_buf(),
                })
            }
            // A part of the path above is a file, so nothing can be there.
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                return Err(OpenError::Missing {
                    path: path.to_path_buf(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A link that leads nowhere is in the way, as for `open`.
                return Err(match fs::symlink_metadata(path) {
                    Ok(_) => OpenError::NotADirectory {
                        path: path.to_path_buf(),
                    },
                    Err(_) => OpenError::Missing {
                        path: path.to_path_buf(),
                    },
                });
            }
            Err(error) => return Err(OpenError::io("inspect", path)(error)),
        }
        let version = check_format(path, false)?;
        if !has_bare_marker(path)? {
            return Err(OpenError::NotBare {
                path: path.to_path_buf(),
            });
        }
        // The reader accepts what the writer writes: no bare repository was made in a version
        // before the marker existed, so such a directory was put together by hand.
        if version < BARE_SINCE {
            return Err(OpenError::BareFormat {
                path: path.join("format"),
                found: version.to_string(),
            });
        }
        Ok(Self::bare_at(path))
    }

    /// Opens the repository that `start` lies in: the one at `start`, as [`open`](Self::open)
    /// does, or else the nearest directory above it that contains `.stemma` (ADR-009). The
    /// result names the directory of `start` below the root, so that a path that a person gives
    /// relative to `start` can be turned into one relative to the root
    /// ([`normalize_path_in`]).
    ///
    /// Only a missing `.stemma` at `start` leads the search upwards. Anything else at `start`
    /// that is in the way, such as a `.stemma` that is a file or has a bad format, is the error
    /// of [`open`](Self::open), and so is anything wrong with the repository that the search
    /// finds. The search goes along the directories of the path of `start` with its links
    /// resolved, so a repository above it is found under its real path, and
    /// [`Discovered::through_link`] says whether that path left the path as it was given.
    /// [`Discovered::nested_git`] names, as a path with its links resolved, the nearest Git
    /// checkout between the start and the root, if there is one.
    ///
    /// A `.stemma` that the search finds must be one that the user who runs the command can
    /// trust. Otherwise a user could put a `.stemma` into a directory that others share, such as
    /// `/tmp`, and a command that runs in it or below it would work in that repository: a
    /// snapshot would save the files that its tree names into the store of the other user. On
    /// Unix the effective user of the process must own it ([`OpenError::OtherOwner`]), at `start`
    /// as well as above it, since `-C` defaults to the current directory and `cd /tmp` is as
    /// common as a directory below it. On Windows the owner SID of the `.stemma` must be the user
    /// SID or the default owner SID of the token of the process, at `start` as well as above it
    /// ([`OpenError::OtherOwner`]), and it must not be a link or a junction
    /// ([`OpenError::ReparsePoint`]). A `.stemma` above `start` must also not be at the root of a
    /// volume, where every user may create directories ([`OpenError::AtVolumeRoot`]); a `.stemma`
    /// at `start` is opened there, as the root of a volume is only reached by naming it
    /// (ADR-009).
    ///
    /// On Unix the owner is also checked on the handle that the open holds, and `format` is read
    /// through it, so a `.stemma` that is swapped after the look at its path is refused before
    /// `format` is read. A link in the place of `.stemma` or `format` is not followed, even when
    /// the user made it ([`OpenError::NotADirectory`], [`OpenError::FormatNotRegular`]).
    /// The stores of the result work by path again.
    ///
    /// # Errors
    ///
    /// Returns [`OpenError::Missing`] if `start` does not exist,
    /// [`OpenError::NotADirectoryToStartIn`] if it is not a directory,
    /// [`OpenError::NoRepositoryAbove`] if neither `start` nor a directory above it contains
    /// `.stemma`, [`OpenError::OtherOwner`] or [`OpenError::AtVolumeRoot`] as above,
    /// [`OpenError::NotUtf8`] if the path from the root to `start` has a part that is not UTF-8,
    /// [`OpenError::Io`] if the path cannot be resolved or a directory cannot be inspected, and
    /// the errors of [`open`](Self::open).
    pub fn discover(start: impl AsRef<Path>) -> Result<Discovered, OpenError> {
        Self::discover_with(start.as_ref(), &trusted)
    }

    /// [`discover`](Self::discover) with the check that a `.stemma` that it finds may be used,
    /// so that a test can stand in for another owner.
    fn discover_with(
        start: &Path,
        trusted: &dyn Fn(&Path) -> Result<(), OpenError>,
    ) -> Result<Discovered, OpenError> {
        let at_start = start.join(METADATA_DIR);
        // A first, cheap refusal on the path. `open_with` checks the owner again on the handle
        // that it holds (Unix). Anything else in the way is the error of `open`.
        if fs::symlink_metadata(&at_start).is_ok() {
            trusted(&at_start)?;
        }
        match Self::open_with(start, true) {
            Err(OpenError::NotARepository { .. }) => {}
            opened => {
                // And on the path after an open that succeeded, so that a `.stemma` that appeared
                // after the first look, or one that the first look could not inspect, is not used
                // unchecked; on Unix the handle was checked as well.
                if let Ok(repository) = &opened {
                    trusted(&at_start)?;
                    if repository.worktree.is_some() {
                        trusted(&repository.shared)?;
                    }
                }
                return opened.map(|repository| Discovered {
                    repository,
                    subdirectory: String::new(),
                    nested_git: None,
                    // `-C ..` from a link opens the directory above its target.
                    through_link: fs::canonicalize(start)
                        .is_ok_and(|real| !lies_below(start, &real)),
                });
            }
        }
        let real = match fs::canonicalize(start) {
            Ok(real) => real,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(OpenError::Missing {
                    path: start.to_path_buf(),
                })
            }
            Err(error) => return Err(OpenError::io("resolve the path of", start)(error)),
        };
        let metadata = fs::metadata(&real).map_err(OpenError::io("inspect", &real))?;
        if !metadata.is_dir() {
            return Err(OpenError::NotADirectoryToStartIn {
                path: start.to_path_buf(),
            });
        }
        // The nearest directory on the way up, from the start to just below the root, that holds
        // a `.git` (a file in a Git worktree, a directory in a nested clone).
        let mut nested_git = holds_git_entry(&real).then(|| real.clone());
        for root in real.ancestors().skip(1) {
            let metadata_dir = root.join(METADATA_DIR);
            match fs::symlink_metadata(&metadata_dir) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if nested_git.is_none() && holds_git_entry(root) {
                        nested_git = Some(root.to_path_buf());
                    }
                    continue;
                }
                Err(error) => return Err(OpenError::io("inspect", &metadata_dir)(error)),
            }
            // The owner first, so that a `.stemma` of another user at the root of a volume is
            // named for its owner and the `-C` call of `AtVolumeRoot` is not offered for it.
            trusted(&metadata_dir)?;
            #[cfg(windows)]
            refuse_volume_root(&metadata_dir)?;
            let below = real
                .strip_prefix(root)
                .expect("an ancestor of a path is a prefix of it");
            let parts = below
                .components()
                .map(|component| component.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| OpenError::NotUtf8 { path: real.clone() })?;
            let repository = Self::open_with(root, true)?;
            // As at the start: the path again after the open.
            trusted(&metadata_dir)?;
            if repository.worktree.is_some() {
                trusted(&repository.shared)?;
            }
            return Ok(Discovered {
                repository,
                subdirectory: parts.join("/"),
                nested_git,
                through_link: !lies_below(start, root),
            });
        }
        Err(OpenError::NoRepositoryAbove {
            path: start.to_path_buf(),
        })
    }

    fn at(path: &Path) -> Self {
        let metadata_dir = path.join(METADATA_DIR);
        Self {
            path: path.to_path_buf(),
            shared: metadata_dir.clone(),
            worktree: None,
            objects: FsObjectStore::new(&metadata_dir),
            refs: FsRefStore::new(&metadata_dir),
            oplog: FsOpLog::new(metadata_dir),
            bare: false,
            take_over: None,
        }
    }

    /// The bare repository whose metadata directory is `path` itself. Nothing is checked.
    fn bare_at(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            shared: path.to_path_buf(),
            worktree: None,
            objects: FsObjectStore::new(path),
            refs: FsRefStore::bare(path),
            oplog: FsOpLog::new(path),
            bare: true,
            take_over: None,
        }
    }

    /// The repository of the linked worktree in `path`, whose state directory is
    /// `shared/worktrees/<name>`. Nothing is checked.
    fn linked(path: &Path, shared: &Path, name: &str) -> Self {
        Self {
            path: path.to_path_buf(),
            shared: shared.to_path_buf(),
            worktree: Some(name.to_owned()),
            objects: FsObjectStore::new(shared),
            refs: FsRefStore::for_worktree(shared, shared.join(WORKTREES_DIR).join(name)),
            oplog: FsOpLog::new(shared),
            bare: false,
            take_over: None,
        }
    }

    /// The directory that contains `.stemma/`, as it was given to [`init`](Self::init) or
    /// [`open`](Self::open), or to [`discover`](Self::discover) when the repository is at the
    /// start. A relative path stays relative, so it follows a change of the working directory of
    /// the process. A repository that [`discover`](Self::discover) found above its start has
    /// the absolute path with its links resolved. For a bare repository it is the directory that
    /// was given to [`init_bare`](Self::init_bare) or [`open_bare`](Self::open_bare), which is
    /// the metadata directory itself.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The metadata directory `.stemma/`. A linked worktree has the one of the main worktree: the
    /// objects, the branches, the tags, the log, and the lock are shared (ADR-009). A bare
    /// repository has its own directory, the same as [`path`](Self::path).
    pub fn metadata_dir(&self) -> PathBuf {
        self.shared.clone()
    }

    /// Whether the repository is bare: opened by [`open_bare`](Self::open_bare) or made by
    /// [`init_bare`](Self::init_bare), without a working copy, `HEAD`, and operation log
    /// (ADR-009).
    ///
    /// On a bare repository these work: the object store ([`objects`](Self::objects)), reading
    /// the branches and the tags ([`refs`](Self::refs)), [`verify_refs`](Self::verify_refs),
    /// [`policy_of`](Self::policy_of), [`level_of_change`](Self::level_of_change), the upload
    /// of objects ([`receive_objects`](Self::receive_objects)) with the cleanup of what it
    /// leaves ([`remove_receive_leftovers`](Self::remove_receive_leftovers)), the
    /// connectivity check ([`check_connectivity`](Self::check_connectivity)), and the removal
    /// of unreachable objects
    /// ([`remove_unreachable_objects`](Self::remove_unreachable_objects)), blame on the cache of
    /// derived data ([`blame`](Self::blame) and [`blame_before`](Self::blame_before)), the search
    /// over the index of commit messages ([`search_messages`](Self::search_messages)), besides
    /// the functions of the crate that take an object store, such as the tree merge
    /// ([`crate::merge`]), the register of a commit
    /// ([`Register::at_commit`](crate::register::Register::at_commit)), and the verification of
    /// trees and commits ([`crate::verify`]). None of them takes the lock but the removal, and
    /// blame and the search for the writes of the cache only. The
    /// remotes and the remote references are read as well ([`remotes`](Self::remotes) and the
    /// references of [`refs`](Self::refs)); a bare repository has none. The accessors
    /// ([`path`](Self::path), [`metadata_dir`](Self::metadata_dir), and
    /// [`worktree_name`](Self::worktree_name)) answer as well.
    ///
    /// Every other operation of this type is refused with [`RefError::Bare`], inside the error
    /// of the operation, before it asks the authorizer and before it reads or writes anything.
    /// Four things are not operations in that sense: [`taking_over`](Self::taking_over) and
    /// [`taken_over`](Self::taken_over) only make and read a value;
    /// [`RefsView`] returns the refusal itself for `HEAD` and the working-copy commit and
    /// answers `is_locked`; and [`oplog`](Self::oplog) is handed out, so reading through it
    /// fails with an error of the storage and not with the refusal.
    /// A caller finds the refusal by matching the error of the operation that it called; the
    /// chain of [`Error::source`] leads to it for some of these errors only. The message of
    /// such an error is the refusal alone. It says that the call was the wrong one for this
    /// repository, and a later call does not succeed either.
    /// The error says what the operation needs ([`BareLacks`]): the working copy for the
    /// operations that read or change files, `HEAD`, or the working-copy commit (`snapshot`,
    /// `track`, `status`, `commit`, `diff`, `checkout`, `switch`, `restore`, `merge`, `rebase`,
    /// the rewrite of the working copy, `follow_main`, the worktrees, and the moves of `HEAD` and
    /// the working-copy commit), and the operation log for every other operation that writes an
    /// entry or reads the log (the moves of a branch and a tag, the leases, the pull requests,
    /// the checks, the gate, and the purge). A
    /// reference of a bare repository moves through the accepting operation (ADR-025), which
    /// writes the record of the hub in place of the log.
    pub fn is_bare(&self) -> bool {
        self.bare
    }

    /// Fails with [`RefError::Bare`] if the repository is bare: `operation` needs the working
    /// copy, `HEAD`, or the working-copy commit. The operations call it first, before they ask
    /// the authorizer.
    pub(crate) fn require_working_copy(&self, operation: &'static str) -> Result<(), RefError> {
        self.require(operation, BareLacks::WorkingCopy)
    }

    /// Fails with [`RefError::Bare`] if the repository is bare: `operation` writes an entry of
    /// the operation log, reads the log, or reads what is recorded through its entries, as the
    /// file of a lease in `leases/`. The operations call it first, before they ask the
    /// authorizer.
    pub(crate) fn require_oplog(&self, operation: &'static str) -> Result<(), RefError> {
        self.require(operation, BareLacks::OperationLog)
    }

    /// Fails if the repository is bare: the last check before an entry of the log is written.
    /// Every operation that writes one is refused at its start
    /// ([`require_working_copy`](Self::require_working_copy) or
    /// [`require_oplog`](Self::require_oplog)), so this holds only for code that came past
    /// that check, and for a directory that someone gave an `oplog/` by hand. The error is
    /// [`OpLogError::Io`] of the kind [`io::ErrorKind::Unsupported`], with [`RefError::Bare`] as
    /// the inner error.
    fn refuse_append(&self) -> Result<(), OpLogError> {
        self.require_oplog("write an entry of the operation log")
            .map_err(|error| OpLogError::Io {
                operation: "write an entry of the log in",
                path: self.shared.clone(),
                source: io::Error::new(io::ErrorKind::Unsupported, error),
            })
    }

    fn require(&self, operation: &'static str, lacks: BareLacks) -> Result<(), RefError> {
        if self.bare {
            return Err(RefError::Bare {
                path: self.path.clone(),
                operation,
                lacks,
            });
        }
        Ok(())
    }

    /// The name of this worktree if it is a linked one, `None` for the main worktree.
    pub fn worktree_name(&self) -> Option<&str> {
        self.worktree.as_deref()
    }

    /// The object store of this repository.
    pub fn objects(&self) -> &FsObjectStore {
        &self.objects
    }

    /// The same repository with a store that writes no file ([`FsObjectStore::overlay`]): what
    /// it writes stays in the memory of the returned value. The preview of the verdict about
    /// `main` judges through it (ADR-031).
    pub(crate) fn without_writes(&self) -> Self {
        Self {
            objects: self.objects.overlay(),
            ..self.clone()
        }
    }

    /// The references of this repository, for reading. A pointer is changed through
    /// [`update_branch`](Self::update_branch) and [`set_head`](Self::set_head), which write the
    /// entry of the log first (ADR-011) and use the object store of this repository. Through
    /// `Repository` no caller can therefore move a pointer past the log, or pair the references of
    /// this repository with the objects of another. This is a convention of the API, not a
    /// boundary: the files are plain files, and code that builds its own store on the same
    /// directory is not stopped.
    pub fn refs(&self) -> RefsView<'_> {
        RefsView { refs: &self.refs }
    }

    /// Checks that a detached HEAD, the working-copy commit, every branch, every tag, and every
    /// remote reference name a commit that the object store of this repository has. A bare
    /// repository has no HEAD and no working-copy commit, so the rest is checked. See
    /// [`FsRefStore::verify`].
    ///
    /// # Errors
    ///
    /// See [`FsRefStore::verify`].
    pub fn verify_refs(&self) -> Result<Vec<RefVerifyError>, RefError> {
        self.refs.verify(&self.objects)
    }

    /// The configuration of the remote with exactly this name, or `None` if the repository knows
    /// no such remote. The configuration lies in the metadata directory that every worktree
    /// shares, in one file per remote (ADR-009), and reading it needs no working copy.
    ///
    /// # Errors
    ///
    /// Returns [`RemoteError::Corrupt`] if the file is not in canonical form or if an entry of
    /// `remotes/` whose name does not start with a dot is no name of a remote, and
    /// [`RemoteError::Io`] if the storage fails or the entry is not a regular file (a link is not
    /// followed). A file that another change removes while it is read is `None`.
    pub fn remote(&self, name: &RemoteName) -> Result<Option<RemoteConfig>, RemoteError> {
        remote::read_one(&self.shared, name)
    }

    /// The configuration of every remote that the repository knows, sorted by name.
    ///
    /// # Errors
    ///
    /// As [`remote`](Self::remote).
    pub fn remotes(&self) -> Result<Vec<(RemoteName, RemoteConfig)>, RemoteError> {
        remote::read_all(&self.shared)
    }

    /// The store of the references, for the code of this crate that moves several pointers at once.
    pub(crate) fn refs_store(&self) -> &FsRefStore {
        &self.refs
    }

    /// The operation log of this repository. It can be read; the operations that change the
    /// repository add the entries, through `append` and `append_purge`, which take the lock of the
    /// references, and `init` writes the first one. A bare repository has no log (ADR-009): no
    /// operation of this type writes an entry there, and reading through this value fails with
    /// an error of the storage ([`OpLogError::Io`]) or finds no entry ([`OpLogError::Missing`]),
    /// because the directory `oplog/` does not exist; it is not the typed refusal of
    /// [`is_bare`](Self::is_bare), so a caller asks that first.
    pub fn oplog(&self) -> &FsOpLog {
        &self.oplog
    }

    /// Writes the entry of a change, as [`FsOpLog::append`] does, after it moved the repository
    /// to the current format; the caller holds the lock of the references. A repository of
    /// version 2 or 3 moves with its first new entry, which starts the chain (ADR-011). A
    /// repository whose file `working-copy` names no owner, as one from before version 5, gets
    /// the actor of the change as its owner after the entry is written, so the entry names the
    /// actor that it made the owner (ADR-010). The owner is recorded only once the entry stands,
    /// so a failed entry leaves no owner behind that no entry names. If the owner cannot be
    /// recorded, the entry stays valid and the working copy stays without an owner, as in
    /// version 4: the next entry records it. That costs one read of `working-copy` per entry.
    ///
    /// # Errors
    ///
    /// Returns [`OpLogError::Io`] if the format file cannot be raised and flushed, and what
    /// [`FsOpLog::append`] returns. No entry is written then. The format file holds the old
    /// version if the raise failed, unless that could not be put back either (see
    /// [`raise_format`]); once it is raised, it stays raised, even if the entry fails after it.
    pub(crate) fn append(&self, lock: &WriteLock, change: &Change) -> Result<Entry, OpLogError> {
        self.refuse_append()?;
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(OpLogError::from_store)?;
        // The entry names the linked worktree it was made in; an entry that names one already (the
        // add and the removal of a worktree) keeps it. The main worktree leaves the name out.
        let change = change
            .clone()
            .in_worktree(self.worktree.clone(), None)
            .map_err(OpLogError::Entry)?;
        let entry = self.oplog.append(&change)?;
        // Not an error of the change: the entry and its move stand without the owner.
        let _ = self.refs.adopt_owner(lock, change.actor());
        Ok(entry)
    }

    /// Writes the entry of a lease, as [`FsOpLog::append_lease`] does, after it moved the
    /// repository to the current format; the caller holds the lock of the references. A program
    /// that knows only an older format refuses the repository instead of reading an entry that it
    /// cannot place (ADR-009).
    ///
    /// # Errors
    ///
    /// Returns [`OpLogError::Io`] if the format file cannot be raised and flushed, and what
    /// [`FsOpLog::append_lease`] returns.
    pub(crate) fn append_lease(
        &self,
        _lock: &WriteLock,
        lease: &LeaseEntry,
    ) -> Result<Entry, OpLogError> {
        self.refuse_append()?;
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(OpLogError::from_store)?;
        self.oplog.append_lease(lease)
    }

    /// Writes the entry of a pull request, as [`FsOpLog::append_pull`] does, after it moved the
    /// repository to the current format; the caller holds the lock of the references.
    ///
    /// # Errors
    ///
    /// Returns [`OpLogError::Io`] if the format file cannot be raised and flushed, and what
    /// [`FsOpLog::append_pull`] returns.
    pub(crate) fn append_pull(
        &self,
        _lock: &WriteLock,
        pull: &PullEntry,
    ) -> Result<Entry, OpLogError> {
        self.refuse_append()?;
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(OpLogError::from_store)?;
        self.oplog.append_pull(pull)
    }

    /// Writes the entry of a check, as [`FsOpLog::append_check`] does, after it moved the
    /// repository to the current format; the caller holds the lock of the references.
    ///
    /// # Errors
    ///
    /// Returns [`OpLogError::Io`] if the format file cannot be raised and flushed, and what
    /// [`FsOpLog::append_check`] returns.
    pub(crate) fn append_check(
        &self,
        _lock: &WriteLock,
        check: &CheckEntry,
    ) -> Result<Entry, OpLogError> {
        self.refuse_append()?;
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(OpLogError::from_store)?;
        self.oplog.append_check(check)
    }

    /// Writes the entry that pins the key of a hub again, as [`FsOpLog::append_remote_pin`]
    /// does, after it moved the repository to the current format; the caller holds the lock of
    /// the references.
    ///
    /// # Errors
    ///
    /// Returns [`OpLogError::Io`] if the format file cannot be raised and flushed, and what
    /// [`FsOpLog::append_remote_pin`] returns.
    pub(crate) fn append_remote_pin(
        &self,
        _lock: &WriteLock,
        pin: &RemotePinEntry,
    ) -> Result<Entry, OpLogError> {
        self.refuse_append()?;
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(OpLogError::from_store)?;
        self.oplog.append_remote_pin(pin)
    }

    /// Writes the entry that adds or removes a remote, after the format is raised as for any
    /// entry (STEMMA-305). The caller holds the lock of the references.
    ///
    /// # Errors
    ///
    /// Returns [`OpLogError::Io`] if the format file cannot be raised and flushed, and what
    /// [`FsOpLog::append_remote_config`] returns.
    pub(crate) fn append_remote_config(
        &self,
        _lock: &WriteLock,
        entry: &RemoteConfigEntry,
    ) -> Result<Entry, OpLogError> {
        self.refuse_append()?;
        raise_format(&self.metadata_dir(), FORMAT_VERSION).map_err(OpLogError::from_store)?;
        self.oplog.append_remote_config(entry)
    }

    /// Writes the entries of a purge, as [`FsOpLog::append_purge`] does. The purge holds the lock
    /// of the references from its plan to its end, which this value proves.
    ///
    /// # Errors
    ///
    /// See [`FsOpLog::append_purge`].
    pub(crate) fn append_purge(
        &self,
        _lock: &PurgeLock,
        purge: Purge,
    ) -> Result<Vec<Entry>, OpLogError> {
        self.refuse_append()?;
        self.oplog.append_purge(purge)
    }

    /// Moves a branch to `new`, or creates it, if it is still at `expected` (`None` for a branch
    /// that does not exist), and records the move in the log.
    ///
    /// The order is the rule of ADR-011, and everything after the authorizer happens under the lock
    /// of the references: the branch is checked (a name that is in the way, a branch that is not at
    /// `expected`, a commit that is not in the object store of this repository), the entry is
    /// written and flushed, and only then does the branch move. No other change can come between
    /// the checks and the move, so a refusal, a conflict, a stale branch, or a missing commit write
    /// no entry, and an entry always describes a move that was going to be made. An entry can still
    /// name a move that did not happen: when the file system fails between the entry and the move
    /// ([`UpdateError::MoveFailed`]), and when the entry is not known to be flushed, so that the
    /// move is refused (`UpdateError::Log` with [`OpLogError::NotFlushed`]). Both carry the entry,
    /// and the pointer has not moved. The commit is looked up under the lock as well.
    ///
    /// Returns the entry, or `None` if `expected` is `Some(new)`, so that the branch is at `new`
    /// already: only a change writes an entry.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::ReservedName`] if the branch is made (`expected` is `None`) under a
    /// name that starts with a reserved prefix (ADR-008), [`UpdateError::Denied`] if the
    /// authorizer refuses, and [`UpdateError::Refs`] for what
    /// the checks find or for a failure of the references before an entry was written, among them
    /// [`RefError::Locked`] (another change is in progress: try again). If the entry could not be
    /// written the error is [`UpdateError::Log`], and the branch has not moved; an entry that is
    /// too large (the actor or a name is too long) is such an error, and nothing is written. An
    /// entry that was written belongs to [`UpdateError::MoveFailed`], [`UpdateError::NotDurable`],
    /// and [`UpdateError::Log`] with [`OpLogError::NotFlushed`].
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn update_branch(
        &self,
        operation: &OperationName,
        name: &BranchName,
        expected: Option<CommitId>,
        new: CommitId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Option<Entry>, UpdateError> {
        self.require_oplog("move a branch")?;
        if expected.is_none() {
            refuse_reserved(name)?;
        }
        let allowed = self.authorize(actor, authorizer, operation, name.as_str())?;
        let lock = self.refs.lock_writer(&allowed)?;
        let outcome =
            self.refs
                .update_branch_after(&lock, name, expected, new, &self.objects, || {
                    let change = Change::try_new(
                        now(),
                        actor.clone(),
                        operation.clone(),
                        None,
                        None,
                        vec![(name.clone(), Moved::from_to(expected, Some(new)))],
                    )
                    .map_err(OpLogError::Entry)?;
                    self.append(&lock, &change)
                })?;
        outcome.into_result()
    }

    /// Creates the branch `name` at `start` and records it in the log, as
    /// [`update_branch`](Self::update_branch) does for a branch that must not exist yet; HEAD
    /// stays where it is. The ID is a claim only, as for [`create_tag`](Self::create_tag): the
    /// store confirms under the lock that it names a commit.
    ///
    /// Returns the entry.
    ///
    /// # Errors
    ///
    /// As [`update_branch`](Self::update_branch); a branch that exists is
    /// [`RefError::Stale`] with `expected` `None`. A name that starts with a reserved prefix is
    /// [`UpdateError::ReservedName`] (ADR-008), checked before the authorizer is asked. A refusal
    /// writes no entry.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn create_branch(
        &self,
        operation: &OperationName,
        name: &BranchName,
        start: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        self.require_oplog("create a branch")?;
        let start = CommitId::new(start);
        Ok(self
            .update_branch(operation, name, None, start, actor, authorizer)?
            .expect("a branch that is created is a change"))
    }

    /// Creates the tag `name` at `commit` and records it in the log, in the order of
    /// [`update_branch`](Self::update_branch) and under the same lock: the tag is checked (a name
    /// that is in the way, a tag that exists, a commit that is not in the object store), the entry
    /// is written and flushed, and only then is the tag made (ADR-008, ADR-011). The old value of
    /// the tag in the entry is `-`, because a tag never moves. The entry says who set the tag
    /// and when.
    ///
    /// Returns the entry.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::ReservedName`] for a name that starts with a reserved prefix
    /// (ADR-008), before the authorizer is asked, [`UpdateError::Denied`] if the authorizer
    /// refuses, [`UpdateError::Refs`] for what the checks find
    /// ([`RefError::TagExists`] for a tag that exists, at this commit or at
    /// another; [`RefError::Locked`]), and [`UpdateError::Log`], [`UpdateError::MoveFailed`], and
    /// [`UpdateError::NotDurable`], as for [`update_branch`](Self::update_branch). A refusal
    /// writes no entry.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn create_tag(
        &self,
        operation: &OperationName,
        name: &BranchName,
        commit: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        self.require_oplog("create a tag")?;
        refuse_reserved(name)?;
        // A claim only: the store confirms the kind under the lock, and an ID that names no commit
        // is refused there (`RefError::MissingCommit`, `RefError::NotACommit`).
        let commit = CommitId::new(commit);
        let allowed = self.authorize(actor, authorizer, operation, name.as_str())?;
        let lock = self.refs.lock_writer(&allowed)?;
        let outcome = self
            .refs
            .create_tag_after(&lock, name, commit, &self.objects, || {
                let change = Change::try_new_with_tags(
                    now(),
                    actor.clone(),
                    operation.clone(),
                    None,
                    None,
                    vec![],
                    vec![(name.clone(), Moved::from_to(None, Some(commit)))],
                )
                .map_err(OpLogError::Entry)?;
                self.append(&lock, &change)
            })?;
        // `create_tag_after` refuses an existing tag and never reports "unchanged".
        Ok(outcome
            .into_result()?
            .expect("create_tag_after never reports an unchanged tag"))
    }

    /// Deletes the tag `name` if it still is at `expected`, and records it in the log, in the
    /// order of [`create_tag`](Self::create_tag) and under the same lock: the tag is checked (a
    /// name that is in the way, a tag that is not at `expected`), the entry is written and
    /// flushed, and only then is the tag deleted (ADR-008, ADR-011). A tag never moves, so a tag
    /// that was set wrongly is deleted and set again; the entry has the commit of the tag as its
    /// old value and `-` as its new one, and says who deleted the tag and when.
    ///
    /// Returns the entry.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::Denied`] if the authorizer refuses, [`UpdateError::Refs`] for what
    /// the checks find ([`RefError::StaleTag`] for a tag that is not at `expected` or does not
    /// exist, [`RefError::Conflict`] for a name that another entry holds, [`RefError::Locked`],
    /// [`RefError::PurgePending`], and [`RefError::Corrupt`]), and [`UpdateError::Log`],
    /// [`UpdateError::MoveFailed`], and
    /// [`UpdateError::NotDurable`], as for [`update_branch`](Self::update_branch). A refusal
    /// writes no entry.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn delete_tag(
        &self,
        operation: &OperationName,
        name: &BranchName,
        expected: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        self.require_oplog("delete a tag")?;
        // A claim only: a tag is at `expected` or the call is `StaleTag`, so an ID that names no
        // commit finds no tag.
        let expected = CommitId::new(expected);
        let allowed = self.authorize(actor, authorizer, operation, name.as_str())?;
        let lock = self.refs.lock_writer(&allowed)?;
        let outcome = self.refs.delete_tag_after(&lock, name, expected, || {
            let change = Change::try_new_with_tags(
                now(),
                actor.clone(),
                operation.clone(),
                None,
                None,
                vec![],
                vec![(name.clone(), Moved::from_to(Some(expected), None))],
            )
            .map_err(OpLogError::Entry)?;
            self.append(&lock, &change)
        })?;
        // `delete_tag_after` refuses a tag that is not at `expected` and never reports "unchanged".
        Ok(outcome
            .into_result()?
            .expect("delete_tag_after never reports an unchanged tag"))
    }

    /// Deletes the branch `name` if it still is at `expected`, and records it in the log, in the
    /// order of [`update_branch`](Self::update_branch) and under the same lock: the branch is
    /// checked (a name that is in the way, a branch that is not at `expected`, the branch that
    /// HEAD names), the entry is written and flushed, and only then is the branch deleted
    /// (ADR-008, ADR-011). There is no check that the commits of the branch are reachable from
    /// another branch, and no force flag: the entry has the commit as its old value and `-` as
    /// its new one, so `op restore` brings the branch back.
    ///
    /// Returns the entry.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::Denied`] if the authorizer refuses, [`UpdateError::Refs`] for what
    /// the checks find ([`RefError::HeadBranch`] for the branch of HEAD, [`RefError::Stale`] for
    /// a branch that is not at `expected` or does not exist, [`RefError::Conflict`],
    /// [`RefError::Locked`], [`RefError::PurgePending`], and [`RefError::Corrupt`]), and
    /// [`UpdateError::Log`], [`UpdateError::MoveFailed`], and [`UpdateError::NotDurable`], as for
    /// [`update_branch`](Self::update_branch). A refusal writes no entry.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn delete_branch(
        &self,
        operation: &OperationName,
        name: &BranchName,
        expected: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        self.require_oplog("delete a branch")?;
        // A claim only: a branch is at `expected` or the call is `Stale`, so an ID that names no
        // commit finds no branch.
        let expected = CommitId::new(expected);
        let allowed = self.authorize(actor, authorizer, operation, name.as_str())?;
        let lock = self.refs.lock_writer(&allowed)?;
        let outcome = self.refs.delete_branch_after(&lock, name, expected, || {
            let change = Change::try_new(
                now(),
                actor.clone(),
                operation.clone(),
                None,
                None,
                vec![(name.clone(), Moved::from_to(Some(expected), None))],
            )
            .map_err(OpLogError::Entry)?;
            self.append(&lock, &change)
        })?;
        // `delete_branch_after` refuses a branch that is not at `expected`, so it never reports
        // "unchanged".
        Ok(outcome
            .into_result()?
            .expect("delete_branch_after never reports an unchanged branch"))
    }

    /// Renames the branch `old` to `new` if `old` still is at `expected`, and records it in one
    /// entry of the log, in the order of [`update_branch`](Self::update_branch) and under the same
    /// lock. A HEAD that names `old` follows in the same entry. The new name must not exist.
    ///
    /// The moves are made in this order: the branch `new` is created, HEAD follows, and the
    /// branch `old` is deleted, so that a stop between two moves loses no commit
    /// ([`UpdateError::PartlyMoved`]). The authorizer is asked for both names, `old` first, and
    /// both have to be allowed: the rename takes a branch away from one name and gives it to
    /// another.
    ///
    /// Returns the entry.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::ReservedName`] if `new` starts with a reserved prefix (ADR-008;
    /// `old` is not checked, so a branch that has such a name already can be renamed away),
    /// [`UpdateError::Denied`] if the authorizer refuses, [`UpdateError::Refs`] for what
    /// the checks find ([`RefError::Stale`] for an `old` that is not at `expected` or does not
    /// exist, [`RefError::BranchExists`] for a `new` that exists, [`RefError::Conflict`] for a
    /// name that another entry holds, among them `a` and `a/b` renamed into each other,
    /// [`RefError::Locked`], [`RefError::PurgePending`], and [`RefError::Corrupt`]), and
    /// [`UpdateError::Log`], [`UpdateError::MoveFailed`], [`UpdateError::PartlyMoved`], and
    /// [`UpdateError::NotDurable`], as for [`update_branch`](Self::update_branch). A refusal
    /// writes no entry.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn rename_branch(
        &self,
        operation: &OperationName,
        old: &BranchName,
        new: &BranchName,
        expected: ObjectId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        self.require_oplog("rename a branch")?;
        refuse_reserved(new)?;
        let expected = CommitId::new(expected);
        let allowed = self.authorize(actor, authorizer, operation, old.as_str())?;
        // The proof of the second question is not needed: the lock takes one, and the first
        // stands for both once both are allowed.
        let _second = self.authorize(actor, authorizer, operation, new.as_str())?;
        let lock = self.refs.lock_writer(&allowed)?;
        let outcome = self
            .refs
            .rename_branch_after(&lock, old, new, expected, |follows| {
                let head = follows.then(|| {
                    Moved::from_to(
                        Some(Head::Branch(old.clone())),
                        Some(Head::Branch(new.clone())),
                    )
                });
                let change = Change::try_new(
                    now(),
                    actor.clone(),
                    operation.clone(),
                    head,
                    None,
                    vec![
                        (new.clone(), Moved::from_to(None, Some(expected))),
                        (old.clone(), Moved::from_to(Some(expected), None)),
                    ],
                )
                .map_err(OpLogError::Entry)?;
                self.append(&lock, &change)
            })?;
        // `rename_branch_after` refuses an `old` that is not at `expected`, so it never reports
        // "unchanged".
        Ok(outcome
            .into_result()?
            .expect("rename_branch_after never reports an unchanged branch"))
    }

    /// Points HEAD to a branch, which need not exist yet, or to a commit, if HEAD still is
    /// `expected`, and records the change in the log, in the order of
    /// [`update_branch`](Self::update_branch) and under the same lock. The old value in the entry
    /// is the one that the change replaces: it is read under the lock, and it is `expected`.
    ///
    /// Unlike [`RefStore::set_head`], which replaces HEAD whatever it was, this reads HEAD first,
    /// so a HEAD that is missing or damaged is an error and is not replaced.
    ///
    /// Returns the entry, or `None` if HEAD has the value already.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::Denied`], [`UpdateError::Refs`] (a commit that is not in the store, an
    /// unreadable HEAD, [`RefError::StaleHead`], [`RefError::Locked`]), [`UpdateError::Log`],
    /// [`UpdateError::MoveFailed`], and [`UpdateError::NotDurable`], as for
    /// [`update_branch`](Self::update_branch).
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn set_head(
        &self,
        operation: &OperationName,
        expected: &Head,
        head: &Head,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Option<Entry>, UpdateError> {
        self.require_working_copy("move HEAD")?;
        let allowed = self.authorize(actor, authorizer, operation, "HEAD")?;
        let lock = self.refs.lock_writer(&allowed)?;
        let outcome = self
            .refs
            .set_head_after(&lock, expected, head, &self.objects, |old| {
                let change = Change::try_new(
                    now(),
                    actor.clone(),
                    operation.clone(),
                    Some(Moved::from_to(Some(old.clone()), Some(head.clone()))),
                    None,
                    vec![],
                )
                .map_err(OpLogError::Entry)?;
                self.append(&lock, &change)
            })?;
        outcome.into_result()
    }

    /// Moves the working-copy commit from `expected` to `new` and records the move in the log, in
    /// the order of [`update_branch`](Self::update_branch) and under the same lock: the commit has
    /// to be in the object store, the working-copy commit has to be at `expected`, the entry is
    /// written and flushed, and only then does the pointer move (ADR-010, ADR-011).
    ///
    /// Returns the entry, or `None` if `expected` is `new`: only a change writes an entry.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateError::Denied`] if the authorizer refuses, [`UpdateError::Refs`] for what
    /// the checks find ([`RefError::StaleWorkingCopy`], [`RefError::NoWorkingCopy`], a commit that
    /// is not in the store, [`RefError::Locked`]), and [`UpdateError::Log`],
    /// [`UpdateError::MoveFailed`], and [`UpdateError::NotDurable`], as for
    /// [`update_branch`](Self::update_branch).
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn update_working_copy(
        &self,
        operation: &OperationName,
        expected: CommitId,
        new: CommitId,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Option<Entry>, UpdateError> {
        self.require_working_copy("move the working-copy commit")?;
        let allowed = self.authorize(actor, authorizer, operation, "working-copy")?;
        let lock = self.refs.lock_writer(&allowed)?;
        self.move_working_copy(&lock, operation, expected, new, actor)
    }

    /// The move of [`update_working_copy`](Self::update_working_copy) without the question to the
    /// authorizer, for a caller that has asked already and holds the lock.
    fn move_working_copy(
        &self,
        lock: &WriteLock,
        operation: &OperationName,
        expected: CommitId,
        new: CommitId,
        actor: &Actor,
    ) -> Result<Option<Entry>, UpdateError> {
        let outcome =
            self.refs
                .update_working_copy_after(lock, expected, new, &self.objects, || {
                    let change = Change::try_new(
                        now(),
                        actor.clone(),
                        operation.clone(),
                        None,
                        Some(Moved::from_to(Some(expected), Some(new))),
                        vec![],
                    )
                    .map_err(OpLogError::Entry)?;
                    self.append(lock, &change)
                })?;
        outcome.into_result()
    }

    /// The same repository, whose snapshots take the working copy over (ADR-010): a command of
    /// this value that takes a snapshot makes its actor the owner, with an entry of the operation
    /// `take-over`, instead of being refused as another actor. The take-over is decided before the
    /// snapshot reads a file (an agent is refused, and the authorizer is asked for `take-over`
    /// with the target `working-copy`) and made after the snapshot has read the files, just
    /// before its move, so a command whose own checks fail first does not take over. An actor that
    /// owns the working copy already takes nothing over. Taking over is level 3 of ADR-004: it
    /// decides whose changes a snapshot may save, so only a human may do it.
    ///
    /// The value shares with its clones the place where [`taken_over`](Self::taken_over) finds the
    /// entry.
    #[must_use]
    pub fn taking_over(&self) -> Self {
        Self {
            take_over: Some(Arc::new(Mutex::new(None))),
            ..self.clone()
        }
    }

    /// The entry of the take-over that a snapshot of this value made, if one did (see
    /// [`taking_over`](Self::taking_over)). It is there even if the command failed after it.
    pub fn taken_over(&self) -> Option<Entry> {
        self.take_over.as_ref().and_then(|cell| {
            cell.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
    }

    /// Checks that `actor` may save the working copy whose owner is `owner` (ADR-010), and returns
    /// whether the snapshot has to take it over first. A working copy without an owner, from
    /// before format 5, may be saved by any actor.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotError::NotOwner`] if another actor owns the working copy and this value
    /// does not take it over, and [`SnapshotError::AgentTakeOver`] if it would and `actor` is an
    /// agent.
    pub(crate) fn check_owner(
        &self,
        actor: &Actor,
        owner: Option<&Actor>,
    ) -> Result<bool, SnapshotError> {
        if owner == Some(actor) {
            return Ok(false);
        }
        if self.take_over.is_none() {
            return match owner {
                Some(owner) => Err(SnapshotError::NotOwner {
                    owner: Box::new(owner.clone()),
                    actor: Box::new(actor.clone()),
                    advice: TakeOverAdvice::Option,
                }),
                None => Ok(false),
            };
        }
        if matches!(actor.view(), ActorRef::Agent { .. }) {
            return Err(SnapshotError::AgentTakeOver);
        }
        Ok(true)
    }

    /// Asks the authorizer for the take-over of the working copy, and returns its operation.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotError::TakeOver`] with [`UpdateError::Denied`] if it refuses.
    pub(crate) fn ask_take_over(
        &self,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<OperationName, SnapshotError> {
        let operation =
            OperationName::try_new(TAKE_OVER).expect("`take-over` is a valid operation name");
        // The command holds the lock already, as `snapshot_locked` does, so only the question
        // is asked.
        let _ = self
            .authorize(actor, authorizer, &operation, "working-copy")
            .map_err(|error| SnapshotError::TakeOver(Box::new(error)))?;
        Ok(operation)
    }

    /// Makes `actor` the owner of the working copy under the lock, in the order of
    /// [`update_working_copy`](Self::update_working_copy): the entry of `take-over`, which names
    /// no pointer and has `actor` as its actor, is written and flushed, and only then does the
    /// file `working-copy` name the new owner (ADR-011). The entry goes to
    /// [`taken_over`](Self::taken_over) as soon as it is written.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotError::TakeOver`] with the errors of
    /// [`update_working_copy`](Self::update_working_copy).
    pub(crate) fn take_over_locked(
        &self,
        lock: &WriteLock,
        operation: &OperationName,
        actor: &Actor,
    ) -> Result<(), SnapshotError> {
        let outcome = self
            .refs
            .set_owner_after(lock, actor, || {
                let change =
                    Change::try_new(now(), actor.clone(), operation.clone(), None, None, vec![])
                        .map_err(OpLogError::Entry)?;
                let entry = self.append(lock, &change)?;
                if let Some(cell) = &self.take_over {
                    *cell
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(entry.clone());
                }
                Ok::<_, OpLogError>(entry)
            })
            .map_err(|error| SnapshotError::TakeOver(Box::new(UpdateError::Refs(error))))?;
        outcome
            .into_result()
            .map_err(|error| SnapshotError::TakeOver(Box::new(error)))?;
        Ok(())
    }

    /// Asks the authorizer, and returns the proof that it allowed some operation, which the locks of
    /// the references require.
    fn authorize(
        &self,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        operation: &OperationName,
        target: &str,
    ) -> Result<Allowed, UpdateError> {
        Allowed::ask(authorizer, actor, operation, target).ok_or_else(|| UpdateError::Denied {
            operation: operation.to_string(),
            target: target.to_owned(),
        })
    }
}

/// The references of a repository, for reading. See [`Repository::refs`].
#[derive(Debug, Clone, Copy)]
pub struct RefsView<'a> {
    refs: &'a FsRefStore,
}

impl RefsView<'_> {
    /// What HEAD points to. See [`RefStore::head`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::head`].
    pub fn head(&self) -> Result<Head, RefError> {
        self.refs.head()
    }

    /// The commit of a branch, or `None` if there is no such branch. See [`RefStore::branch`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::branch`].
    pub fn branch(&self, name: &BranchName) -> Result<Option<CommitId>, RefError> {
        self.refs.branch(name)
    }

    /// All branches with their commits, sorted by name. See [`RefStore::branches`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::branches`].
    pub fn branches(&self) -> Result<Vec<(BranchName, CommitId)>, RefError> {
        self.refs.branches()
    }

    /// The commit of a tag, or `None` if there is no such tag. See [`RefStore::tag`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::tag`].
    pub fn tag(&self, name: &BranchName) -> Result<Option<CommitId>, RefError> {
        self.refs.tag(name)
    }

    /// All tags with their commits, sorted by name. See [`RefStore::tags`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::tags`].
    pub fn tags(&self) -> Result<Vec<(BranchName, CommitId)>, RefError> {
        self.refs.tags()
    }

    /// What a remote reference holds, or `None` if there is none with this name. See
    /// [`RefStore::remote_ref`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::remote_ref`].
    pub fn remote_ref(&self, name: &RemoteRefName) -> Result<Option<RemoteRef>, RefError> {
        self.refs.remote_ref(name)
    }

    /// All remote references, sorted by name. See [`RefStore::remote_refs`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::remote_refs`].
    pub fn remote_refs(&self) -> Result<Vec<(RemoteRefName, RemoteRef)>, RefError> {
        self.refs.remote_refs()
    }

    /// Whether a writer holds the lock of the references, so that an operation may be between its
    /// entry in the log and the move of a pointer. A lock that a crashed writer left counts as held
    /// until the next writer of this host takes it over or a person removes it (ADR-008).
    ///
    /// # Errors
    ///
    /// Returns [`RefError::Io`] if the lock file cannot be inspected.
    pub fn is_locked(&self) -> Result<bool, RefError> {
        self.refs.is_locked()
    }

    /// The working-copy commit (ADR-010). See [`FsRefStore::working_copy`].
    ///
    /// # Errors
    ///
    /// See [`FsRefStore::working_copy`].
    pub fn working_copy(&self) -> Result<CommitId, RefError> {
        self.refs.working_copy()
    }

    /// The owner of the working copy (ADR-010). See [`FsRefStore::working_copy_owner`].
    ///
    /// # Errors
    ///
    /// See [`FsRefStore::working_copy_owner`].
    pub fn working_copy_owner(&self) -> Result<Option<Actor>, RefError> {
        self.refs.working_copy_owner()
    }

    /// The commit that HEAD leads to. See [`RefStore::resolve_head`].
    ///
    /// # Errors
    ///
    /// See [`RefStore::resolve_head`].
    pub fn resolve_head(&self) -> Result<Option<CommitId>, RefError> {
        self.refs.resolve_head()
    }
}

/// The time now, in seconds since the Unix epoch (UTC), as an entry of the log claims it. A clock
/// before 1970 gives a negative value. A value that does not fit `i64` is clamped to its limit; the
/// time is a claim and proves nothing, and the order of the entries is the order of their numbers.
fn now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_secs()).map_or(i64::MIN, |s| -s),
    }
}

/// Reasons why [`Repository::update_branch`], [`Repository::set_head`], and the operations that
/// build on them (`snapshot`, `track`, `commit`, `create_branch`, `rename_branch`,
/// `delete_branch`) fail. Two questions tell them apart: is there an
/// entry in the log (`entry()`), and did a pointer move? An entry exists for
/// [`MoveFailed`](Self::MoveFailed) (no pointer moved), [`PartlyMoved`](Self::PartlyMoved) (some of
/// the pointers moved, not all), [`NotDurable`](Self::NotDurable) (the pointers moved), and a [`Log`](Self::Log)
/// error with [`OpLogError::NotFlushed`] (none moved). [`pointer_moved`](Self::pointer_moved)
/// answers the second question.
#[derive(Debug)]
#[non_exhaustive]
pub enum UpdateError {
    /// The authorizer refused the operation. No entry was written.
    Denied {
        /// The name of the operation.
        operation: String,
        /// The branch, or `HEAD`.
        target: String,
    },
    /// The name of a new branch or tag starts with a reserved prefix (ADR-008). It comes from
    /// `update_branch` for a new branch (and so `create_branch`), `create_tag`, `rename_branch`
    /// (the new name only), and through
    /// [`Repository::switch`] and [`Repository::add_worktree`] for a new branch. No entry was
    /// written and nothing moved.
    ReservedName(ReservedPrefix),
    /// The checks refused, or the references failed before an entry was written: a name that is in
    /// the way, a branch that is not where the caller saw it, a commit that is not in the store,
    /// an unreadable HEAD, a lock that is held. No entry was written and nothing moved.
    Refs(RefError),
    /// The entry could not be written, and the pointer has not moved. If the error is
    /// [`OpLogError::NotFlushed`], the entry is in the log anyway and `entry()` returns it: it names
    /// a move that did not happen, and a second attempt writes another entry. Any other error
    /// means that no entry was written.
    Log(OpLogError),
    /// The entry was written, but the move failed. The file system failed after the checks, so the
    /// entry names a move that did not happen; the old value in it was true when it was written.
    /// The exception is the deletion of a tag that a process without the lock removed after the
    /// checks ([`RefError::StaleTag`] with `found` `None`): the tag is gone, as the entry says.
    /// Read the pointer before a retry in any case.
    MoveFailed {
        /// The entry that is in the log.
        entry: Box<Entry>,
        /// Why the pointer did not move.
        source: RefError,
    },
    /// The entry was written and the first pointer moved, but a later one did not: the file
    /// system failed between the moves (a `commit` has two pointers, a rename of a branch three).
    /// `op log` shows the entry as not taken (`!`), although the first pointer did move. Do not
    /// repeat the change; read the pointers. After a `commit` that stopped here, the next
    /// `commit` finishes it; a rename that stopped here has the commit under both names, and
    /// `op restore` of its entry puts the old state back.
    PartlyMoved {
        /// The entry that is in the log.
        entry: Box<Entry>,
        /// Why the next pointer did not move.
        source: RefError,
    },
    /// The entry was written and the pointer moved, but a directory could not be flushed to disk, so
    /// the change may not survive a crash. Do not repeat the change: read the pointer.
    NotDurable {
        /// The entry that is in the log.
        entry: Box<Entry>,
        /// The error of the flush.
        source: RefError,
    },
}

impl UpdateError {
    /// Returns the error of the file system, if there is one inside. The chain of
    /// [`Error::source`] does not lead to it (see the crate documentation).
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Refs(error)
            | Self::MoveFailed { source: error, .. }
            | Self::PartlyMoved { source: error, .. }
            | Self::NotDurable { source: error, .. } => error.io_error(),
            Self::Log(error) => error.io_error(),
            Self::Denied { .. } | Self::ReservedName(_) => None,
        }
    }

    /// Whether a pointer moved although the call failed. [`NotDurable`](Self::NotDurable) and
    /// [`PartlyMoved`](Self::PartlyMoved) moved at least one; in every other case the pointers are where they
    /// were, and the change can be repeated (with a second entry if the first one stays). The
    /// exceptions are a tag or a branch whose file vanished after the check
    /// ([`MoveFailed`](Self::MoveFailed) with [`RefError::StaleTag`] or [`RefError::Stale`] and
    /// no `found`): it is gone, and a repeat finds nothing.
    pub fn pointer_moved(&self) -> bool {
        matches!(self, Self::NotDurable { .. } | Self::PartlyMoved { .. })
    }

    /// The entry that was written, if the error leaves one in the log.
    pub fn entry(&self) -> Option<&Entry> {
        match self {
            Self::MoveFailed { entry, .. }
            | Self::PartlyMoved { entry, .. }
            | Self::NotDurable { entry, .. } => Some(entry),
            Self::Log(OpLogError::NotFlushed { entry, .. }) => Some(entry),
            _ => None,
        }
    }
}

impl<E: Into<UpdateError>> Logged<Entry, E> {
    /// The result of an update: the entry if the pointer moved, `None` if it had the value, and an
    /// error that says whether an entry exists otherwise.
    fn into_result(self) -> Result<Option<Entry>, UpdateError> {
        match self {
            Self::Unchanged => Ok(None),
            Self::Moved(entry) => Ok(Some(entry)),
            Self::StepFailed(error) => Err(error.into()),
            Self::MoveFailed(entry, source) => Err(UpdateError::MoveFailed {
                entry: Box::new(entry),
                source,
            }),
            Self::NotFlushed(entry, source) => Err(UpdateError::NotDurable {
                entry: Box::new(entry),
                source,
            }),
            Self::PartlyMoved(entry, source) => Err(UpdateError::PartlyMoved {
                entry: Box::new(entry),
                source,
            }),
        }
    }
}

impl From<OpLogError> for UpdateError {
    fn from(error: OpLogError) -> Self {
        Self::Log(error)
    }
}

impl From<RefError> for UpdateError {
    fn from(error: RefError) -> Self {
        Self::Refs(error)
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied { operation, target } => {
                write!(f, "not allowed to {operation} `{target}`")
            }
            Self::Refs(error) => error.fmt(f),
            Self::Log(OpLogError::NotFlushed {
                entry,
                path,
                source,
            }) => write!(
                f,
                "entry {} of the operation log was written, but flushing `{}` failed: {source}; the \
                 pointer did not move, and repeating the change writes another entry",
                entry.number(),
                path.display()
            ),
            Self::Log(error) => error.fmt(f),
            Self::ReservedName(error) => error.fmt(f),
            Self::MoveFailed { entry, source } => {
                // A tag that vanished after the checks is where the entry puts it.
                let tail = if matches!(source, RefError::StaleTag { found: None, .. }) {
                    "the tag is gone, so the entry is true"
                } else {
                    "the entry names a move that did not happen"
                };
                write!(
                    f,
                    "entry {} of the operation log was written, but the move failed: {source}; \
                     {tail}",
                    entry.number()
                )
            }
            Self::PartlyMoved { entry, source } => write!(
                f,
                "entry {} of the operation log was written and the first pointer moved, but a \
                 later one did not: {source}; do not repeat the change, read the pointers",
                entry.number()
            ),
            Self::NotDurable { entry, source } => write!(
                f,
                "the change was made and written as entry {} of the operation log, but flushing \
                 failed: {source}; it may not survive a crash, and it must not be repeated",
                entry.number()
            ),
        }
    }
}

impl Error for UpdateError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Refs(error)
            | Self::MoveFailed { source: error, .. }
            | Self::PartlyMoved { source: error, .. }
            | Self::NotDurable { source: error, .. } => error.source(),
            Self::Log(error) => error.source(),
            // The message is that of the inner error already (`Display`), so it is no cause.
            Self::ReservedName(error) => error.source(),
            Self::Denied { .. } => None,
        }
    }
}

/// Applies [`require_unreserved`] (ADR-008) at the entry points that make a name: `update_branch`
/// (for a new branch, so `create_branch` too), `create_tag`, `rename_branch`, `switch`, and `add_worktree`, so that every caller gets the rule
/// and not only the command line. A new entry point that makes a name must call it. The ref store
/// stores and does not decide.
pub(crate) fn refuse_reserved(name: &BranchName) -> Result<(), UpdateError> {
    require_unreserved(name.clone())
        .map(drop)
        .map_err(UpdateError::ReservedName)
}

/// Reads the file `format`, at most [`FORMAT_MAX_LEN`] bytes of it. It must be a regular file or
/// a link to one; anything else is [`OpenError::FormatNotRegular`].
fn read_format(path: &Path) -> Result<Vec<u8>, OpenError> {
    read_format_file(open_format(path, false)?, path)
}

/// Opens `format` for reading without waiting for a writer, so that a FIFO in its place cannot
/// block the open, and without taking a terminal as the controlling one (Unix). With `no_follow`
/// a link in its place is refused (Unix).
fn open_format(path: &Path, no_follow: bool) -> Result<fs::File, OpenError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOCTTY;
        if no_follow {
            flags |= rustix::fs::OFlags::NOFOLLOW;
        }
        options.custom_flags(flags.bits() as i32);
    }
    #[cfg(not(unix))]
    let _ = no_follow;
    fault::open_with(&options, path).map_err(|error| format_open_error(error, path, no_follow))
}

/// The error for a `format` that cannot be opened. An entry that is there but leads nowhere is in
/// the way and not missing, as for `.stemma`. A link that `no_follow` refused is not a regular
/// file; the system says so by `ELOOP`, or `EMLINK` on FreeBSD. Any other failure keeps its cause.
fn format_open_error(error: io::Error, path: &Path, no_follow: bool) -> OpenError {
    let not_regular = || OpenError::FormatNotRegular {
        path: path.to_path_buf(),
    };
    if error.kind() == io::ErrorKind::NotFound {
        return if fs::symlink_metadata(path).is_ok() {
            not_regular()
        } else {
            OpenError::MissingFormat {
                path: path.to_path_buf(),
            }
        };
    }
    #[cfg(unix)]
    if no_follow
        && error.raw_os_error().is_some_and(|code| {
            code == rustix::io::Errno::LOOP.raw_os_error()
                || code == rustix::io::Errno::MLINK.raw_os_error()
        })
    {
        return not_regular();
    }
    #[cfg(not(unix))]
    let _ = no_follow;
    OpenError::io("open the format file", path)(error)
}

/// Reads `format` through the handle of `.stemma` that is checked for its owner: the handle is
/// opened without following a link, its owner must be the effective user of the process, and
/// `format` is opened relative to it, without following a link (Unix, ADR-009). `path` names
/// `format` in errors and is opened only where the directory cannot be held.
#[cfg(unix)]
fn read_format_owned(metadata_dir: &Path, path: &Path) -> Result<Vec<u8>, OpenError> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt;
    let user = rustix::process::geteuid().as_raw();
    // `O_PATH` holds a directory that the user may search but not read, which a read-only open
    // cannot, where the system has it.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    let flags = OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    let flags = OFlags::NOFOLLOW | OFlags::DIRECTORY;
    let directory = match OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(metadata_dir)
    {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(OpenError::NotARepository {
                path: metadata_dir.parent().unwrap_or(metadata_dir).to_path_buf(),
            });
        }
        // A directory that can be searched but not read, where the system has no `O_PATH`.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return read_format_searchable(metadata_dir, path, user);
        }
        // `ENOTDIR` for a file in the place of `.stemma`, `ELOOP` (`EMLINK` on FreeBSD) for a
        // link that `O_NOFOLLOW` refused. Any other failure keeps its cause.
        Err(error)
            if error.raw_os_error().is_some_and(|code| {
                [
                    rustix::io::Errno::NOTDIR,
                    rustix::io::Errno::LOOP,
                    rustix::io::Errno::MLINK,
                ]
                .iter()
                .any(|errno| code == errno.raw_os_error())
            }) =>
        {
            return Err(OpenError::NotADirectory {
                path: metadata_dir.to_path_buf(),
            });
        }
        Err(error) => {
            return Err(OpenError::io("open the metadata directory", metadata_dir)(
                error,
            ))
        }
    };
    read_format_from(&directory, user, metadata_dir, path)
}

/// The part of [`read_format_owned`] after the open: the owner is read from `directory`, the
/// handle, and not from the path, and `user` is the owner that is trusted.
#[cfg(unix)]
fn read_format_from(
    directory: &fs::File,
    user: u32,
    metadata_dir: &Path,
    path: &Path,
) -> Result<Vec<u8>, OpenError> {
    use rustix::fs::{openat, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;
    let owner = directory
        .metadata()
        .map_err(OpenError::io("inspect", metadata_dir))?
        .uid();
    if owner != user {
        return Err(OpenError::OtherOwner {
            found: metadata_dir.to_path_buf(),
        });
    }
    let flags =
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::NOCTTY | OFlags::CLOEXEC;
    match openat(directory, "format", flags, Mode::empty()) {
        Ok(fd) => read_format_file(fs::File::from(fd), path),
        Err(errno) => Err(format_open_error(errno.into(), path, true)),
    }
}

/// [`read_format_owned`] for a `.stemma` that the user may search but not read, which a system
/// without `O_PATH` cannot hold. The directory is looked at by its path and must belong to
/// `user`; `format` is opened by its path without following a link and must belong to `user` and
/// have no other name (a hard link in a directory of another user would pass the owner test);
/// and the directory must still be the one that was looked at once `format` is read. This is
/// weaker than the handle, which no swap can escape: a swap to another directory and back
/// between the looks is not seen (Unix, ADR-009).
#[cfg(unix)]
fn read_format_searchable(
    metadata_dir: &Path,
    path: &Path,
    user: u32,
) -> Result<Vec<u8>, OpenError> {
    use std::os::unix::fs::MetadataExt;
    let look =
        || fs::symlink_metadata(metadata_dir).map_err(OpenError::io("inspect", metadata_dir));
    let before = look()?;
    if !before.is_dir() {
        return Err(OpenError::NotADirectory {
            path: metadata_dir.to_path_buf(),
        });
    }
    if before.uid() != user {
        return Err(OpenError::OtherOwner {
            found: metadata_dir.to_path_buf(),
        });
    }
    let file = open_format(path, true)?;
    let metadata = file
        .metadata()
        .map_err(OpenError::io("inspect the format file", path))?;
    if metadata.uid() != user {
        return Err(OpenError::FormatOwner {
            path: path.to_path_buf(),
        });
    }
    if metadata.nlink() != 1 {
        return Err(OpenError::FormatShared {
            path: path.to_path_buf(),
        });
    }
    let bytes = read_format_file(file, path)?;
    let after = look()?;
    if (after.dev(), after.ino(), after.uid()) != (before.dev(), before.ino(), before.uid()) {
        return Err(OpenError::Changed {
            found: metadata_dir.to_path_buf(),
        });
    }
    Ok(bytes)
}

/// Reads an opened `format`: a regular file, at most [`FORMAT_MAX_LEN`] bytes of it. Anything
/// else, such as a directory, a FIFO, or a device, is not read.
fn read_format_file(file: fs::File, path: &Path) -> Result<Vec<u8>, OpenError> {
    let metadata = file
        .metadata()
        .map_err(OpenError::io("inspect the format file", path))?;
    if !metadata.is_file() {
        return Err(OpenError::FormatNotRegular {
            path: path.to_path_buf(),
        });
    }
    let mut bytes = Vec::new();
    file.take(FORMAT_MAX_LEN + 1)
        .read_to_end(&mut bytes)
        .map_err(OpenError::io("read the format file", path))?;
    if bytes.len() as u64 > FORMAT_MAX_LEN {
        return Err(OpenError::MalformedFormat {
            path: path.to_path_buf(),
        });
    }
    Ok(bytes)
}

/// Creates `dir` and every missing directory above it, and flushes the new directory entries.
fn create_dirs_synced(dir: &Path) -> Result<(), InitError> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut current = dir;
    loop {
        match fs::symlink_metadata(current) {
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(current);
                match current.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => current = parent,
                    _ => break,
                }
            }
            Err(error) => return Err(InitError::io("inspect", current)(error)),
        }
    }
    for created in missing.iter().rev() {
        match fault::create_dir(created) {
            Ok(()) => {}
            // Another process was faster. Whether it is a directory shows when it is used.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(InitError::io("create the directory", created)(error)),
        }
    }
    // The topmost new directory is an entry in an existing one, and every new directory holds
    // the entry of the next one.
    if let Some(topmost) = missing.last() {
        let parent = match topmost.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        flush_directory(parent).map_err(InitError::io("flush the directory", parent))?;
    }
    for created in &missing {
        flush_directory(created).map_err(InitError::io("flush the directory", created))?;
    }
    Ok(())
}

/// Creates a new directory in `dir` under a name from `next_name`. If the name is taken, it asks
/// for the next one, up to [`STAGING_ATTEMPTS`] times. A directory that exists already is never
/// touched, and the caller owns the one that is returned.
fn create_staging(dir: &Path, next_name: &mut dyn FnMut() -> String) -> Result<PathBuf, InitError> {
    let operation = "create the new directory";
    let mut last = dir.to_path_buf();
    for _ in 0..STAGING_ATTEMPTS {
        let staging = dir.join(next_name());
        match fault::create_dir(&staging) {
            Ok(()) => return Ok(staging),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last = staging,
            Err(error) => return Err(InitError::io(operation, &staging)(error)),
        }
    }
    Err(InitError::Io {
        operation,
        path: last,
        source: io::Error::new(io::ErrorKind::AlreadyExists, "every name was taken"),
    })
}

/// Fills `staging`, which this call created, and moves it to `target`. If either step fails, it
/// removes `staging`, and it reports a removal that fails as well.
fn install(
    staging: &Path,
    target: &Path,
    options: &InitOptions,
    actor: &Actor,
    allowed: &Allowed,
) -> Result<(), InitError> {
    install_with(staging, target, allowed, |staging| {
        fill(staging, options, actor)
    })
}

/// [`install`] with the step that fills `staging` as a parameter: `fill` for a repository with a
/// working copy, [`fill_bare`] for a bare one.
fn install_with(
    staging: &Path,
    target: &Path,
    _allowed: &Allowed,
    fill: impl FnOnce(&Path) -> Result<(), InitError>,
) -> Result<(), InitError> {
    let result = fill(staging).and_then(|()| move_into_place(staging, target));
    match result {
        Ok(()) => Ok(()),
        Err(error) => match fault::remove_dir_all(staging) {
            Ok(()) => Err(error),
            // The directory is gone already: a writer of a repository that another `init` made
            // here in the meantime removed it as stale (ADR-009), which happens to a directory
            // of `init` only. Nothing is left behind.
            Err(source) if source.kind() == io::ErrorKind::NotFound => Err(error),
            Err(source) => Err(InitError::Leftover {
                path: staging.to_path_buf(),
                error: Box::new(error),
                source,
            }),
        },
    }
}

/// Renames `staging` to `target`. A rename that fails while `target` exists means that something
/// was created there since the check: a directory is not moved onto a non-empty one. Windows
/// replaces a file by the directory instead of failing, so a target that is not a directory is
/// refused up front.
fn move_into_place(staging: &Path, target: &Path) -> Result<(), InitError> {
    if fs::symlink_metadata(target).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(InitError::AlreadyExists {
            path: target.to_path_buf(),
        });
    }
    match fault::rename(staging, target) {
        Ok(()) => Ok(()),
        Err(error) => match exists(target) {
            Ok(true) => Err(InitError::AlreadyExists {
                path: target.to_path_buf(),
            }),
            _ => Err(InitError::io(
                "move the new directory into place at",
                target,
            )(error)),
        },
    }
}

/// Stores the first working-copy commit in the object store below `dir`: the empty tree, no
/// parents, a new change ID, and the actor of `init` as the author.
fn first_working_copy(dir: &Path, actor: &Actor) -> Result<CommitId, InitError> {
    let store = FsObjectStore::new(dir);
    let tree = store
        .put_tree(&Tree::try_new(Vec::new()).expect("an empty tree is valid"))
        .map_err(|error| InitError::Store(Box::new(error)))?;
    let change = ChangeId::generate().map_err(InitError::ChangeId)?;
    let commit = Commit::try_new(tree, Vec::new(), change, actor.clone(), now(), "")
        .expect("a commit without parents has no duplicate parent");
    store
        .put_commit(&commit)
        .map_err(|error| InitError::Store(Box::new(error)))
}

/// Builds the content of `.stemma/` in `dir`, which exists and is empty.
fn fill(dir: &Path, options: &InitOptions, actor: &Actor) -> Result<(), InitError> {
    write_new(&dir.join("format"), format_content().as_bytes())?;
    // The ID of the log (ADR-026): a log belongs to one `.stemma`, and the hub keeps its
    // anchors by this ID.
    let log_id = dir.join(anchor::LOG_ID_FILE);
    let log = LogId::generate().map_err(InitError::io("make the ID of the log for", &log_id))?;
    write_new(&log_id, anchor::log_id_content(log).as_bytes())?;
    let objects = dir.join("objects");
    let tmp = dir.join("tmp");
    let oplog = dir.join("oplog");
    let refs = dir.join("refs");
    let heads = refs.join("heads");
    for created in [&objects, &tmp, &oplog, &refs, &heads] {
        fault::create_dir(created).map_err(InitError::io("create the directory", created))?;
    }
    let head = Head::Branch(options.initial_branch.clone());
    // The working copy starts as an empty commit with a change ID of its own (ADR-010): no file is
    // tracked yet, and a snapshot always replaces a commit that exists.
    let working_copy = first_working_copy(dir, actor)?;
    // The first entry of the log: HEAD and the working-copy commit come into being. It is written
    // before the pointers, as for every pointer (ADR-011); the directory is renamed as a whole, so
    // all appear together.
    let init = OperationName::try_new("init").expect("`init` is a valid operation name");
    let change = Change::try_new(
        now(),
        actor.clone(),
        init,
        Some(Moved::from_to(None, Some(head.clone()))),
        Some(Moved::from_to(None, Some(working_copy))),
        vec![],
    )
    .map_err(|error| InitError::Log(OpLogError::Entry(error)))?;
    match FsOpLog::new(dir).append(&change) {
        Ok(_) => {}
        // The directory of the log is flushed below, with the others, and the staging directory is
        // renamed as a whole; an entry that is not known to be flushed yet is no reason to stop.
        Err(OpLogError::NotFlushed { .. }) => {}
        Err(error) => return Err(InitError::Log(error)),
    }
    write_new(
        &dir.join("working-copy"),
        &encode_working_copy(&working_copy, Some(actor)),
    )?;
    write_new(&dir.join("HEAD"), &head.encode())?;
    for flushed in [&refs, &heads, &oplog, dir] {
        flush_directory(flushed).map_err(InitError::io("flush the directory", flushed))?;
    }
    Ok(())
}

/// Builds the content of a bare repository in `dir`, which exists and is empty: the format, the
/// marker, and the directories of the two stores (ADR-009). It writes no `HEAD`, no working-copy
/// commit, and no entry of a log.
fn fill_bare(dir: &Path) -> Result<(), InitError> {
    write_new(&dir.join("format"), format_content().as_bytes())?;
    write_new(&dir.join(BARE_MARKER), BARE_MARKER_CONTENT.as_bytes())?;
    let objects = dir.join("objects");
    let tmp = dir.join("tmp");
    let refs = dir.join("refs");
    let heads = refs.join("heads");
    for created in [&objects, &tmp, &refs, &heads] {
        fault::create_dir(created).map_err(InitError::io("create the directory", created))?;
    }
    for flushed in [&refs, dir] {
        flush_directory(flushed).map_err(InitError::io("flush the directory", flushed))?;
    }
    Ok(())
}

/// Whether the metadata directory `dir` holds the marker of a bare repository (ADR-009): a
/// regular file `bare` with the content that [`fill_bare`] writes. A link is not followed.
///
/// # Errors
///
/// Returns [`OpenError::MalformedBareMarker`] if something else is at the name: a directory, a
/// link, or a file with another content. A repository is bare or it is not, and a marker that
/// cannot be read must not decide it either way. Returns [`OpenError::Io`] if the marker cannot
/// be inspected, opened, or read.
fn has_bare_marker(dir: &Path) -> Result<bool, OpenError> {
    let path = dir.join(BARE_MARKER);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(OpenError::MalformedBareMarker { path }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(OpenError::io("inspect", &path)(error)),
    }
    let file = fs::File::open(&path).map_err(OpenError::io("open", &path))?;
    // The name may stand for something else since the look above; the handle says what is read.
    let opened = file.metadata().map_err(OpenError::io("inspect", &path))?;
    if !opened.is_file() {
        return Err(OpenError::MalformedBareMarker { path });
    }
    let mut bytes = Vec::new();
    // One byte more than the marker holds shows a file that is longer.
    file.take(BARE_MARKER_CONTENT.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(OpenError::io("read", &path))?;
    if bytes == BARE_MARKER_CONTENT.as_bytes() {
        Ok(true)
    } else {
        Err(OpenError::MalformedBareMarker { path })
    }
}

/// Writes a file that must not exist yet, and flushes it to disk.
fn write_new(path: &Path, content: &[u8]) -> Result<(), InitError> {
    let write = || -> io::Result<()> {
        let mut file = fault::create_new(path)?;
        file.write_all(content)?;
        file.sync_all()
    };
    write().map_err(InitError::io("write the file", path))
}

/// Whether something (a file, a directory, or a link) is at `path`.
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reasons why [`Repository::init`] and [`Repository::init_bare`] fail.
#[derive(Debug)]
#[non_exhaustive]
pub enum InitError {
    /// The authorizer refused the operation.
    Denied {
        /// The directory that was to become a repository.
        path: PathBuf,
    },
    /// The directory contains `.stemma` already, or, for a bare repository, something is at the
    /// path that was to become it. Nothing was changed.
    AlreadyExists {
        /// The existing `.stemma`; for a bare repository the path that is taken.
        path: PathBuf,
    },
    /// The storage failed. The cause is the field `source`, and its message ends the message of
    /// this error. Use [`InitError::io_error`] to reach it. The temporary directory is removed.
    Io {
        /// What was being done, for example "write the file".
        operation: &'static str,
        /// The file or directory involved. It can be inside the temporary directory
        /// `.stemma-init-…`, which becomes `.stemma`, or `.stemma-bare-…`, which becomes the
        /// bare repository.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
    /// The repository is complete, but flushing its directory to disk failed, so a crash can
    /// lose it. [`Repository::open`] opens it, or [`Repository::open_bare`] a bare one; the call
    /// does not undo it.
    NotDurable {
        /// The directory that could not be flushed: the one that holds `.stemma`, or the one
        /// that holds the bare repository.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
    /// The initial branch starts with a reserved prefix (ADR-008). Such a branch could not be
    /// reached by its plain name. Nothing was asked and nothing was changed.
    ReservedName(ReservedPrefix),
    /// The first entry of the log could not be written.
    Log(OpLogError),
    /// The first working-copy commit could not be stored.
    Store(Box<StoreError>),
    /// The change ID of the first working-copy commit could not be made.
    ChangeId(GenerateError),
    /// An operation failed, and the temporary directory could not be removed afterwards. It is
    /// named here and can be removed by hand; the next command that writes in a repository in the
    /// same directory also removes it (ADR-009, STEMMA-31). The directory of
    /// [`Repository::init_bare`] has another name, which no command removes.
    Leftover {
        /// The temporary directory that stayed behind.
        path: PathBuf,
        /// The error that made `init` fail.
        error: Box<InitError>,
        /// The error of the file system when the directory was removed.
        source: io::Error,
    },
}

impl InitError {
    fn io<'a>(operation: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> InitError + 'a {
        move |source| InitError::Io {
            operation,
            path: path.to_path_buf(),
            source,
        }
    }

    /// Returns the error of the file system if this is [`InitError::Io`], [`InitError::NotDurable`],
    /// the error of a [`InitError::Log`], [`InitError::Store`], or [`InitError::ChangeId`], or the
    /// error of a [`InitError::Leftover`]. The chain of [`Error::source`] does not lead to it (see
    /// the crate documentation).
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io { source, .. } | Self::NotDurable { source, .. } => Some(source),
            Self::Log(error) => error.io_error(),
            Self::Store(error) => error.io_error(),
            Self::ChangeId(error) => Some(error.io_error()),
            Self::Leftover { error, .. } => error.io_error(),
            Self::Denied { .. } | Self::AlreadyExists { .. } | Self::ReservedName(_) => None,
        }
    }
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied { path } => {
                write!(
                    f,
                    "not allowed to create a repository in `{}`",
                    path.display()
                )
            }
            Self::AlreadyExists { path } => {
                write!(
                    f,
                    "`{}` exists already; nothing was changed",
                    path.display()
                )
            }
            Self::ReservedName(error) => error.fmt(f),
            Self::Io {
                operation,
                path,
                source,
            } => write!(f, "could not {operation} `{}`: {source}", path.display()),
            Self::Log(error) => write!(
                f,
                "could not write the first entry of the operation log: {error}"
            ),
            Self::Store(error) => {
                write!(f, "could not store the first working-copy commit: {error}")
            }
            Self::ChangeId(error) => write!(
                f,
                "could not make the change ID of the first working-copy commit: {error}"
            ),
            Self::NotDurable { path, source } => write!(
                f,
                "the repository was created in `{}`, but flushing that directory failed: \
                 {source}; the repository is complete, but a crash may lose it",
                path.display()
            ),
            Self::Leftover {
                path,
                error,
                source,
            } => write!(
                f,
                "{error}; the unfinished directory `{}` could not be removed either: {source}",
                path.display()
            ),
        }
    }
}

impl Error for InitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            // The message includes that of the I/O error, so the source is its own cause.
            Self::Io { source, .. } | Self::NotDurable { source, .. } => source.source(),
            Self::Log(error) => error.source(),
            Self::Store(error) => error.source(),
            Self::ChangeId(error) => error.source(),
            // The message includes the message of both causes. The cause of the first one is the
            // first link that it does not print yet.
            Self::Leftover { error, .. } => error.source(),
            Self::Denied { .. } | Self::AlreadyExists { .. } => None,
            // The message is that of the inner error already (`Display`), so it is no cause.
            Self::ReservedName(error) => error.source(),
        }
    }
}

/// A repository that [`Repository::discover`] found, and where the search started in it.
#[derive(Debug)]
#[non_exhaustive]
pub struct Discovered {
    /// The repository.
    pub repository: Repository,
    /// The directory where the search started, relative to the root and with `/` between its
    /// parts, as a path of [`Repository::track`] has it: empty if the search started at the
    /// root.
    pub subdirectory: String,
    /// The nearest directory between the start and the root, the start included and the root
    /// not, that holds a `.git`: the start lies in a Git worktree or a nested clone inside the
    /// repository (STEMMA-132). The command then works in the repository of the root, and the
    /// files of that checkout appear there as paths of the root. `None` if there is none, and
    /// always if the repository is at the start.
    pub nested_git: Option<PathBuf>,
    /// Whether the search reached the repository through a link: no directory of the path of
    /// the start, as the shell reads it, is the root. A command that runs in a link to a
    /// directory of another repository then works in that one, which a person may not expect.
    /// Without the `PWD` of a shell, a link that led to the directory of the process is not seen,
    /// and a link to the root itself does not count (see the search in
    /// [`Repository::discover`]).
    pub through_link: bool,
}

/// Whether `dir` may hold a `.git`: a file (Git worktree), a directory (clone), or a link, which
/// is not followed. Only a clear `NotFound` says no; any other error is read as "present", so
/// that an entry that cannot be inspected still raises the advisory warning.
fn holds_git_entry(dir: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(dir.join(".git")),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    )
}

/// Whether a directory of `start`, as the shell reads its path, is `root` once resolved: the
/// path is made absolute, and `.` and `..` are applied to its names before any link is resolved,
/// as `cd` does by default. Then a link anywhere on the way counts, also one that a `..` follows:
/// from a link `~/link` to `/b/repo/sub`, `~/link/..` is `~` for the shell and not `/b/repo`.
///
/// A relative `start` is taken from the directory of the process as the shell names it, in `PWD`,
/// if that names the same directory. Without such a `PWD`, as when a program starts the command in
/// a directory of its own, only the directory with its links resolved is known, and a link that
/// led there cannot be seen. A link to the root of a repository itself is no detour either: the
/// root is a directory of the path then.
fn lies_below(start: &Path, root: &Path) -> bool {
    let absolute = if start.is_absolute() {
        start.to_path_buf()
    } else {
        let Ok(current) = std::env::current_dir() else {
            return false;
        };
        let logical = std::env::var_os("PWD")
            .map(PathBuf::from)
            .filter(|pwd| pwd.is_absolute())
            .filter(|pwd| fs::canonicalize(pwd).ok() == fs::canonicalize(&current).ok());
        logical.unwrap_or(current).join(start)
    };
    let mut logical = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                logical.pop();
            }
            other => logical.push(other),
        }
    }
    logical
        .ancestors()
        .any(|ancestor| fs::canonicalize(ancestor).is_ok_and(|real| real == root))
}

/// Whether the `.stemma` that the search found may be used: on Unix the effective user of the
/// process owns it, as Git checks for `safe.directory`. The owner of the entry itself counts, so
/// a link that another user made is not followed.
#[cfg(unix)]
fn trusted(metadata_dir: &Path) -> Result<(), OpenError> {
    use std::os::unix::fs::MetadataExt;
    let owner = fs::symlink_metadata(metadata_dir)
        .map_err(OpenError::io("inspect", metadata_dir))?
        .uid();
    if owner == rustix::process::geteuid().as_raw() {
        Ok(())
    } else {
        Err(OpenError::OtherOwner {
            found: metadata_dir.to_path_buf(),
        })
    }
}

/// Whether the `.stemma` that the search found may be used: the user of the token of the process,
/// or its default owner, owns it, as Git for Windows checks for `safe.directory` (STEMMA-73).
/// A link or a junction in its place is refused ([`OpenError::ReparsePoint`]), since the API of
/// Windows would name the owner of its target. A file system that records no owner, such as FAT,
/// is an error of the inspection and not another owner.
#[cfg(windows)]
fn trusted(metadata_dir: &Path) -> Result<(), OpenError> {
    // The API follows a link or a junction, so the owner it names would be the one of the target
    // and not of the entry that another user may have made: such an entry is not used. `std`
    // counts the reparse points that name another path (symbolic links, junctions) as links, and
    // not those of a cloud service or of deduplication. The entry may still be swapped between
    // this look and the owner call, as the owner is checked on the path and not on a handle
    // (ADR-009).
    let is_link = fs::symlink_metadata(metadata_dir)
        .map_err(OpenError::io("inspect", metadata_dir))?
        .file_type()
        .is_symlink();
    if is_link {
        return Err(OpenError::ReparsePoint {
            found: metadata_dir.to_path_buf(),
        });
    }
    if windows_owner::is_the_user(metadata_dir)
        .map_err(OpenError::io("inspect the owner of", metadata_dir))?
    {
        Ok(())
    } else {
        Err(OpenError::OtherOwner {
            found: metadata_dir.to_path_buf(),
        })
    }
}

/// Refuses a `.stemma` at the root of a volume, where every user may create directories by
/// default, even when the user owns it: the search asks for it above the start only, as `-C`
/// reaches the root of a volume by naming it.
#[cfg(windows)]
fn refuse_volume_root(metadata_dir: &Path) -> Result<(), OpenError> {
    let at_volume_root = metadata_dir
        .parent()
        .is_some_and(|root| root.parent().is_none());
    if at_volume_root {
        Err(OpenError::AtVolumeRoot {
            found: metadata_dir.to_path_buf(),
        })
    } else {
        Ok(())
    }
}

/// Whether a path is owned by the user of the process, through `windows-sys`.
#[cfg(windows)]
mod windows_owner {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TokenOwner, TokenUser, OWNER_SECURITY_INFORMATION, PSID,
        TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Whether the owner SID of `path` is the user of the token of the process or its default
    /// owner. The default owner is the group of administrators for an elevated process, which
    /// is the owner of what such a process creates.
    pub(super) fn is_the_user(path: &Path) -> io::Result<bool> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut owner: PSID = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        // SAFETY: `wide` ends in a NUL; the out pointers are valid for writes. On success
        // `descriptor` is a block that `LocalFree` releases and that `owner` points into.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = owned_by_token(owner);
        // SAFETY: `descriptor` came from `GetNamedSecurityInfoW` and is released once.
        unsafe { LocalFree(descriptor) };
        result
    }

    /// Whether `owner` equals the user SID or the default owner SID of the token of the process.
    fn owned_by_token(owner: PSID) -> io::Result<bool> {
        if owner.is_null() {
            // A file system without owners, such as FAT: no other user is to blame, but nothing
            // proves that this one owns it, so the check fails with that cause.
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the file system records no owner",
            ));
        }
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: the pseudo handle of the process needs no release; `token` is valid for writes.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let sids = token_sid(token, TokenUser).and_then(|user| {
            token_sid(token, TokenOwner).map(|default_owner| (user, default_owner))
        });
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        let (user, default_owner) = sids?;
        // SAFETY: `owner` lies in the descriptor that the caller still holds, and the SIDs of
        // the token in the buffers that `user` and `default_owner` keep alive.
        Ok(
            unsafe {
                EqualSid(owner, user.sid()) != 0 || EqualSid(owner, default_owner.sid()) != 0
            },
        )
    }

    /// A buffer that holds a `TOKEN_USER` or `TOKEN_OWNER`, aligned for either, and so the SID
    /// that points into it.
    struct TokenSid(Vec<u64>);

    impl TokenSid {
        /// Both structures start with the pointer to the SID, as `TOKEN_USER` holds it as the
        /// first field of its `SID_AND_ATTRIBUTES`.
        fn sid(&self) -> PSID {
            // SAFETY: `token_sid` filled the buffer with one of the two structures, whose first
            // field is a pointer, and `Vec<u64>` is aligned for it.
            unsafe { *self.0.as_ptr().cast::<PSID>() }
        }
    }

    // The two structures must start with that pointer for `sid` to read either.
    const _: () = {
        assert!(std::mem::offset_of!(TOKEN_USER, User) == 0);
        assert!(std::mem::offset_of!(TOKEN_OWNER, Owner) == 0);
    };

    fn token_sid(token: HANDLE, class: i32) -> io::Result<TokenSid> {
        let mut length = 0;
        // SAFETY: a call without a buffer only reports the length that is needed.
        unsafe { GetTokenInformation(token, class, ptr::null_mut(), 0, &mut length) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (length as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `buffer` holds at least `length` bytes.
        let read = unsafe {
            GetTokenInformation(
                token,
                class,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(TokenSid(buffer))
    }
}

/// Reasons why [`Repository::open`], [`Repository::discover`], and [`Repository::open_bare`]
/// fail.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenError {
    /// The directory has no `.stemma`.
    NotARepository {
        /// The directory that was to be opened.
        path: PathBuf,
    },
    /// Neither the directory nor one above it has `.stemma` ([`Repository::discover`]).
    NoRepositoryAbove {
        /// The directory where the search started.
        path: PathBuf,
    },
    /// The directory where the search was to start does not exist ([`Repository::discover`]).
    Missing {
        /// The directory.
        path: PathBuf,
    },
    /// The search was to start at something that is not a directory, such as a file
    /// ([`Repository::discover`]).
    NotADirectoryToStartIn {
        /// The path.
        path: PathBuf,
    },
    /// The path from the root of the repository to the directory where the search started has a
    /// part that is not UTF-8, so no path of the tree starts there ([`Repository::discover`]).
    NotUtf8 {
        /// The directory where the search started, with its links resolved.
        path: PathBuf,
    },
    /// The search found a `.stemma` in the directory where it started or above it, but the user
    /// who runs the command does not own it, or on Unix cannot be shown to (a `format` with
    /// another owner or a second name), so it is not opened (Unix and Windows,
    /// [`Repository::discover`]).
    OtherOwner {
        /// The `.stemma` that was found.
        found: PathBuf,
    },
    /// The search found a `.stemma` at the root of a volume, where every user may create
    /// directories, so it is not opened (Windows, [`Repository::discover`]).
    AtVolumeRoot {
        /// The `.stemma` that was found.
        found: PathBuf,
    },
    /// The search found a `.stemma` that is a link or a junction, so the owner that the system
    /// names is the one of its target and not of the entry, and it is not opened (Windows,
    /// [`Repository::discover`]).
    ReparsePoint {
        /// The `.stemma` that was found.
        found: PathBuf,
    },
    /// `.stemma` exists, but it is neither a directory nor the pointer file of a worktree: it is
    /// another file, or a link that leads nowhere.
    NotADirectory {
        /// The `.stemma` that is in the way.
        path: PathBuf,
    },
    /// The file `.stemma` of a linked worktree is not in canonical form: it is not UTF-8, is
    /// long, or does not name a state directory `worktrees/<name>` of a `.stemma` by an absolute
    /// path (ADR-009).
    MalformedPointer {
        /// The pointer file.
        path: PathBuf,
    },
    /// The state directory that the pointer file of a linked worktree names does not exist. The
    /// worktree was removed from the repository, or the repository was moved.
    MissingWorktreeState {
        /// The pointer file.
        path: PathBuf,
        /// The state directory that it names.
        state: PathBuf,
    },
    /// The state directory of a linked worktree names another directory than the one that holds
    /// the pointer file: the worktree was moved or copied (ADR-009).
    WorktreeMoved {
        /// The directory of the worktree, with its links resolved.
        path: PathBuf,
        /// The state directory that the pointer file names.
        state: PathBuf,
        /// The directory that the state directory names, or `None` if its file `location` is
        /// missing or not readable as a path.
        recorded: Option<String>,
    },
    /// `.stemma` has no file `format`.
    MissingFormat {
        /// The file that is missing.
        path: PathBuf,
    },
    /// The file `format` is not a regular file: on Unix it is a directory, a FIFO, a device, a
    /// link that leads nowhere, or, for [`Repository::discover`], a link. It is not read, so a
    /// FIFO cannot block the open.
    FormatNotRegular {
        /// The file.
        path: PathBuf,
    },
    /// The file `format` belongs to another user than the one who runs the command, in a `.stemma`
    /// that the user may search but not read (Unix without `O_PATH`, [`Repository::discover`]).
    FormatOwner {
        /// The file.
        path: PathBuf,
    },
    /// The file `format` has another name too, in a `.stemma` that the user may search but not
    /// read (Unix without `O_PATH`, [`Repository::discover`]): a hard link in a directory of
    /// another user would pass the test of the owner, so it cannot be shown to belong here.
    FormatShared {
        /// The file.
        path: PathBuf,
    },
    /// The `.stemma` was replaced while it was opened, so it is not used (Unix without `O_PATH`,
    /// [`Repository::discover`]).
    Changed {
        /// The `.stemma` that was found.
        found: PathBuf,
    },
    /// The file `format` is not in canonical form: not UTF-8, longer than 64 bytes, or not the
    /// name, one version in decimal digits without a leading zero, and a newline.
    MalformedFormat {
        /// The file.
        path: PathBuf,
    },
    /// The file `format` is in canonical form, but it names another version than this code
    /// supports. The version can be larger than any integer.
    UnsupportedFormat {
        /// The file.
        path: PathBuf,
        /// The version that the file names, in decimal digits.
        found: String,
    },
    /// The metadata directory is the one of a bare repository: it holds the marker `bare`
    /// (ADR-009). [`Repository::open`] and [`Repository::discover`] open a repository with a
    /// working copy; a bare one is opened with [`Repository::open_bare`].
    Bare {
        /// The metadata directory.
        path: PathBuf,
    },
    /// The directory is a metadata directory without the marker `bare`
    /// ([`Repository::open_bare`]): the `.stemma/` of a repository with a working copy, which
    /// [`Repository::open`] opens from the directory that contains it.
    NotBare {
        /// The directory that was to be opened.
        path: PathBuf,
    },
    /// The marker `bare` is not the file that [`Repository::init_bare`] writes: it is no regular
    /// file, or it holds something else than `stemma-bare` and a newline.
    MalformedBareMarker {
        /// The marker.
        path: PathBuf,
    },
    /// The marker `bare` stands beside a `format` of a version that knows no bare repository
    /// ([`Repository::open_bare`]). [`Repository::init_bare`] never writes that, so the
    /// directory was put together by hand.
    BareFormat {
        /// The file `format`.
        path: PathBuf,
        /// The version that the file names, in decimal digits.
        found: String,
    },
    /// The storage failed. The cause is the field `source`, and its message ends the message of
    /// this error. Use [`OpenError::io_error`] to reach it.
    Io {
        /// What was being done, for example "read the format file".
        operation: &'static str,
        /// The file or directory involved.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
}

impl OpenError {
    fn io<'a>(operation: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> OpenError + 'a {
        move |source| OpenError::Io {
            operation,
            path: path.to_path_buf(),
            source,
        }
    }

    /// Returns the error of the file system if this is [`OpenError::Io`]. The chain of
    /// [`Error::source`] does not lead to it (see the crate documentation).
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::NotARepository { .. }
            | Self::NoRepositoryAbove { .. }
            | Self::Missing { .. }
            | Self::NotADirectoryToStartIn { .. }
            | Self::NotUtf8 { .. }
            | Self::OtherOwner { .. }
            | Self::AtVolumeRoot { .. }
            | Self::ReparsePoint { .. }
            | Self::NotADirectory { .. }
            | Self::MalformedPointer { .. }
            | Self::MissingWorktreeState { .. }
            | Self::WorktreeMoved { .. }
            | Self::MissingFormat { .. }
            | Self::FormatNotRegular { .. }
            | Self::FormatOwner { .. }
            | Self::FormatShared { .. }
            | Self::Changed { .. }
            | Self::MalformedFormat { .. }
            | Self::UnsupportedFormat { .. }
            | Self::Bare { .. }
            | Self::NotBare { .. }
            | Self::BareFormat { .. }
            | Self::MalformedBareMarker { .. } => None,
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotARepository { path } => write!(
                f,
                "`{}` is not a repository: there is no `{METADATA_DIR}`",
                path.display()
            ),
            Self::NoRepositoryAbove { path } => write!(
                f,
                "`{}` is not in a repository: there is no `{METADATA_DIR}` in it or in a directory \
                 above it",
                path.display()
            ),
            Self::Missing { path } => write!(f, "`{}` does not exist", path.display()),
            Self::NotADirectoryToStartIn { path } => write!(
                f,
                "`{}` is not a directory; name a directory of a repository",
                path.display()
            ),
            Self::NotUtf8 { path } => write!(
                f,
                "`{}` has a part that is not UTF-8 below the root of its repository, so no path of \
                 the repository starts there; run the command from a directory above it",
                path.display()
            ),
            Self::OtherOwner { found } => write!(
                f,
                "`{}` belongs to another user than the one who runs the command, so it is not \
                 used; run the command as the user who owns it",
                found.display()
            ),
            Self::AtVolumeRoot { found } => write!(
                f,
                "`{}` is at the root of a volume, where every user may create directories, so it \
                 is not used; name its directory with `-C {}` to open it anyway",
                found.display(),
                found.parent().unwrap_or(found).display()
            ),
            Self::ReparsePoint { found } => write!(
                f,
                "`{}` is a link or a junction, so its owner cannot be checked and it is not \
                 used; replace it with the directory itself",
                found.display()
            ),
            Self::NotADirectory { path } => write!(
                f,
                "`{}` exists, but it is not a directory (a file, or a link that leads nowhere)",
                path.display()
            ),
            Self::Bare { path } => write!(
                f,
                "`{}` is a bare repository: it has no working copy, and this command needs one",
                path.display()
            ),
            Self::BareFormat { path, found } => write!(
                f,
                "the format file `{}` names version {found}, but a bare repository has version \
                 {BARE_SINCE} or a later one",
                path.display()
            ),
            Self::NotBare { path } => write!(
                f,
                "`{}` is not a bare repository: it has no marker `{BARE_MARKER}`",
                path.display()
            ),
            Self::MalformedBareMarker { path } => write!(
                f,
                "the marker `{}` of a bare repository is not in canonical form: it should be a \
                 file that holds `stemma-bare` and a newline",
                path.display()
            ),
            Self::MalformedPointer { path } => write!(
                f,
                "the file `{}` of a worktree is not in canonical form: it should hold \
                 `{POINTER_PREFIX}` and the absolute path of the state directory, which is \
                 `.stemma/worktrees/<name>` of the main worktree",
                path.display()
            ),
            Self::MissingWorktreeState { path, state } => write!(
                f,
                "the worktree of `{}` has no state directory `{}`: it was removed from the \
                 repository or the repository was moved",
                path.display(),
                state.display()
            ),
            Self::WorktreeMoved {
                path,
                state,
                recorded,
            } => {
                write!(
                    f,
                    "the worktree `{}` does not match its state directory `{}`, which belongs to ",
                    path.display(),
                    state.display()
                )?;
                match recorded {
                    Some(recorded) => write!(f, "`{recorded}`")?,
                    None => f.write_str("no directory that can be read")?,
                }
                f.write_str(": it was moved or copied; move it back, or add the worktree again")
            }
            Self::MissingFormat { path } => {
                write!(f, "the repository has no format file `{}`", path.display())
            }
            Self::FormatNotRegular { path } => write!(
                f,
                "the format file `{}` is not a regular file, so it is not read",
                path.display()
            ),
            Self::FormatOwner { path } => write!(
                f,
                "the format file `{}` belongs to another user than the one who runs the command, \
                 so it is not used; run the command as the user who owns it",
                path.display()
            ),
            Self::FormatShared { path } => write!(
                f,
                "the format file `{}` has another name too, so it cannot be shown to belong to \
                 this repository; give its directory read permission to open it anyway",
                path.display()
            ),
            Self::Changed { found } => write!(
                f,
                "`{}` was replaced while it was opened, so it is not used; run the command again",
                found.display()
            ),
            Self::MalformedFormat { path } => write!(
                f,
                "the format file `{}` is not in canonical form (expected `{}`)",
                path.display(),
                format_content().trim_end()
            ),
            Self::UnsupportedFormat { path, found } => write!(
                f,
                "the format file `{}` names version {found}, but this code supports versions {}",
                path.display(),
                supported_versions()
            ),
            Self::Io {
                operation,
                path,
                source,
            } => write!(f, "could not {operation} `{}`: {source}", path.display()),
        }
    }
}

impl Error for OpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            // The message includes that of the I/O error, so the source is its own cause.
            Self::Io { source, .. } => source.source(),
            Self::NotARepository { .. }
            | Self::NoRepositoryAbove { .. }
            | Self::Missing { .. }
            | Self::NotADirectoryToStartIn { .. }
            | Self::NotUtf8 { .. }
            | Self::OtherOwner { .. }
            | Self::AtVolumeRoot { .. }
            | Self::ReparsePoint { .. }
            | Self::NotADirectory { .. }
            | Self::MalformedPointer { .. }
            | Self::MissingWorktreeState { .. }
            | Self::WorktreeMoved { .. }
            | Self::MissingFormat { .. }
            | Self::FormatNotRegular { .. }
            | Self::FormatOwner { .. }
            | Self::FormatShared { .. }
            | Self::Changed { .. }
            | Self::MalformedFormat { .. }
            | Self::UnsupportedFormat { .. }
            | Self::Bare { .. }
            | Self::NotBare { .. }
            | Self::BareFormat { .. }
            | Self::MalformedBareMarker { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Barrier;
    use std::thread;

    use super::*;
    use crate::change::ChangeId;
    use crate::failure::{Classify, FailureKind};
    use crate::object::{Blob, ObjectId};
    use crate::store::ObjectStore;
    use crate::testutil::TempDir;
    use crate::AllowAll;
    use crate::Decision;

    struct DenyAll;

    impl Authorizer for DenyAll {
        fn authorize(&self, _actor: &Actor, _operation: &OperationName, _target: &str) -> Decision {
            Decision::Deny
        }
    }

    fn actor() -> Actor {
        Actor::human("daniel").unwrap()
    }

    fn init(path: &Path) -> Result<Repository, InitError> {
        Repository::init(path, &InitOptions::default(), &actor(), &AllowAll)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn set_format(dir: &Path, content: impl AsRef<[u8]>) {
        fs::write(dir.join(".stemma").join("format"), content).unwrap();
    }

    #[test]
    fn init_refuses_a_reserved_initial_branch_before_anything() {
        for name in ["heads/x", "tags/x"] {
            let dir = TempDir::new();
            let options = InitOptions::new(BranchName::try_new(name).unwrap());
            // `DenyAll` would give `Denied`: the name is refused before the authorizer is asked.
            let error = Repository::init(dir.path(), &options, &actor(), &DenyAll).unwrap_err();
            assert!(
                matches!(&error, InitError::ReservedName(reserved) if reserved.name == name),
                "{error}"
            );
            assert!(names(dir.path()).is_empty(), "{name}");
            // The message names the prefix already, so the error has no cause of its own.
            assert!(Error::source(&error).is_none(), "{name}");
        }
    }

    #[test]
    fn init_creates_the_layout() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let meta = dir.path().join(".stemma");
        assert_eq!(
            names(&meta),
            [
                "HEAD",
                "format",
                "log-id",
                "objects",
                "oplog",
                "oplog-tip",
                "refs",
                "tmp",
                "working-copy"
            ]
        );
        assert_eq!(
            fs::read(meta.join("format")).unwrap(),
            b"stemma-repository 28\n"
        );
        assert_eq!(fs::read(meta.join("HEAD")).unwrap(), b"branch main\n");
        let first = FsOpLog::new(&meta).read(1).unwrap();
        assert_eq!(
            fs::read_to_string(meta.join("oplog-tip")).unwrap(),
            format!(
                "stemma-oplog-tip 2\nnumber 1\nhash {}\n",
                first.hash().unwrap()
            )
        );
        for directory in ["objects", "tmp", "oplog", "refs", "refs/heads"] {
            assert!(meta.join(directory).is_dir(), "{directory}");
        }
        assert_eq!(names(&meta.join("refs")), ["heads"]);
        assert_eq!(repository.path(), dir.path());
        assert_eq!(repository.metadata_dir(), meta);
    }

    #[test]
    fn the_references_of_a_new_repository_verify_and_a_removed_commit_is_found() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        assert!(repository.verify_refs().unwrap().is_empty());
        let id = repository.refs().working_copy().unwrap();
        fs::remove_file(repository.objects().object_path(&id.object_id())).unwrap();
        let errors = repository.verify_refs().unwrap();
        assert_eq!(errors.len(), 1);
        assert!(matches!(
            &errors[0],
            crate::verify::VerifyError::Missing { at: crate::oplog::Pointer::WorkingCopy, id: missing }
                if *missing == id.object_id()
        ));
    }

    #[test]
    fn init_makes_an_empty_working_copy_commit_with_a_change_id_of_its_own() {
        let first = TempDir::new();
        let second = TempDir::new();
        let a = init(first.path()).unwrap();
        let b = init(second.path()).unwrap();
        let id = a.refs().working_copy().unwrap();
        assert_eq!(
            fs::read(a.metadata_dir().join("working-copy")).unwrap(),
            format!("{id}\nowner human daniel\n").into_bytes()
        );
        let raw = a
            .objects()
            .get_expecting(&id.object_id(), crate::object::Kind::Commit)
            .unwrap()
            .unwrap();
        let commit = Commit::parse(raw.body()).unwrap();
        assert_eq!(commit.tree(), Tree::try_new(Vec::new()).unwrap().id());
        assert!(commit.parents().is_empty());
        assert_eq!(commit.author(), &actor());
        assert_eq!(commit.message(), "");
        let other = b.refs().working_copy().unwrap();
        let other = Commit::parse(
            b.objects()
                .get_expecting(&other.object_id(), crate::object::Kind::Commit)
                .unwrap()
                .unwrap()
                .body(),
        )
        .unwrap();
        assert_ne!(commit.change(), other.change());
    }

    #[test]
    fn a_repository_without_the_working_copy_file_reports_it() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        fs::remove_file(repository.metadata_dir().join("working-copy")).unwrap();
        let error = repository.refs().working_copy().unwrap_err();
        assert!(matches!(error, RefError::NoWorkingCopy { .. }), "{error}");
        assert!(error.to_string().contains("working-copy"), "{error}");
    }

    /// A commit on top of the working-copy commit with the empty tree, to move the pointer to.
    fn next_commit(repository: &Repository, message: &str) -> CommitId {
        let current = repository.refs().working_copy().unwrap();
        let commit = Commit::try_new(
            Tree::try_new(Vec::new()).unwrap().id(),
            vec![current],
            ChangeId::generate().unwrap(),
            actor(),
            1,
            message,
        )
        .unwrap();
        repository.objects().put_commit(&commit).unwrap()
    }

    fn operation(name: &str) -> OperationName {
        OperationName::try_new(name).unwrap()
    }

    #[test]
    fn the_working_copy_commit_moves_and_the_entry_names_both_values() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let old = repository.refs().working_copy().unwrap();
        let new = next_commit(&repository, "x");
        let entry = repository
            .update_working_copy(&operation("snapshot"), old, new, &actor(), &AllowAll)
            .unwrap()
            .unwrap();
        assert_eq!(repository.refs().working_copy().unwrap(), new);
        assert_eq!(entry.number(), 2);
        let moved = entry.change().unwrap().working_copy().unwrap();
        assert_eq!((moved.before(), moved.after()), (Some(&old), Some(&new)));
        assert!(
            entry.change().unwrap().head().is_none()
                && entry.change().unwrap().branches().is_empty()
        );
    }

    #[test]
    fn a_move_to_the_value_it_has_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let old = repository.refs().working_copy().unwrap();
        let entry = repository
            .update_working_copy(&operation("snapshot"), old, old, &actor(), &AllowAll)
            .unwrap();
        assert!(entry.is_none());
        assert_eq!(repository.oplog().numbers().unwrap(), [1]);
    }

    #[test]
    fn a_stale_working_copy_move_writes_no_entry_and_does_not_move() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let old = repository.refs().working_copy().unwrap();
        let new = next_commit(&repository, "x");
        let elsewhere = next_commit(&repository, "y");
        let error = repository
            .update_working_copy(&operation("snapshot"), elsewhere, new, &actor(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(
                error,
                UpdateError::Refs(RefError::StaleWorkingCopy { expected, found })
                    if expected == elsewhere && found == old
            ),
            "{error}"
        );
        assert_eq!(repository.refs().working_copy().unwrap(), old);
        assert_eq!(repository.oplog().numbers().unwrap(), [1]);
    }

    #[test]
    fn a_working_copy_move_to_a_commit_that_is_not_stored_is_refused() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let old = repository.refs().working_copy().unwrap();
        let missing = CommitId::new(
            "b3:1111111111111111111111111111111111111111111111111111111111111111"
                .parse::<ObjectId>()
                .unwrap(),
        );
        let error = repository
            .update_working_copy(&operation("snapshot"), old, missing, &actor(), &AllowAll)
            .unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::MissingCommit(id)) if id == missing),
            "{error}"
        );
        assert_eq!(repository.oplog().numbers().unwrap(), [1]);
    }

    #[test]
    fn a_denied_working_copy_move_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let old = repository.refs().working_copy().unwrap();
        let new = next_commit(&repository, "x");
        fs::write(dir.path().join(".stemma/refs.lock"), "other").unwrap();
        let error = repository
            .update_working_copy(&operation("snapshot"), old, new, &actor(), &DenyAll)
            .unwrap_err();
        assert!(matches!(error, UpdateError::Denied { .. }), "{error}");
        assert_eq!(
            fs::read(dir.path().join(".stemma/refs.lock")).unwrap(),
            b"other",
            "a refusal leaves a foreign lock alone"
        );
        assert_eq!(repository.refs().working_copy().unwrap(), old);
        assert_eq!(repository.oplog().numbers().unwrap(), [1]);
    }

    #[test]
    fn init_can_be_denied_and_leaves_no_working_copy() {
        let dir = TempDir::new();
        let error =
            Repository::init(dir.path(), &InitOptions::default(), &actor(), &DenyAll).unwrap_err();
        assert!(matches!(error, InitError::Denied { .. }), "{error}");
        assert_eq!(names(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn init_leaves_nothing_but_the_metadata_directory() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        assert_eq!(names(dir.path()), [".stemma"]);
    }

    #[test]
    fn init_in_a_directory_with_files_leaves_them_alone() {
        let dir = TempDir::new();
        fs::write(dir.path().join("README.md"), b"keep").unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src").join("main.rs"), b"fn main() {}").unwrap();
        init(dir.path()).unwrap();
        assert_eq!(names(dir.path()), [".stemma", "README.md", "src"]);
        assert_eq!(fs::read(dir.path().join("README.md")).unwrap(), b"keep");
        assert_eq!(names(&dir.path().join("src")), ["main.rs"]);
    }

    #[test]
    fn head_points_to_a_branch_that_does_not_exist_yet() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let main = BranchName::try_new("main").unwrap();
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(main.clone())
        );
        assert_eq!(repository.refs().branch(&main).unwrap(), None);
        assert_eq!(repository.refs().resolve_head().unwrap(), None);
        assert!(repository.refs().branches().unwrap().is_empty());
    }

    #[test]
    fn init_uses_the_initial_branch() {
        let dir = TempDir::new();
        let options = InitOptions::new(BranchName::try_new("trunk/main").unwrap());
        let repository = Repository::init(dir.path(), &options, &actor(), &AllowAll).unwrap();
        assert_eq!(
            fs::read(dir.path().join(".stemma").join("HEAD")).unwrap(),
            b"branch trunk/main\n"
        );
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(BranchName::try_new("trunk/main").unwrap())
        );
        assert_eq!(options.initial_branch().as_str(), "trunk/main");
    }

    #[test]
    fn init_creates_missing_directories() {
        let dir = TempDir::new();
        let path = dir.path().join("a").join("b");
        init(&path).unwrap();
        assert!(path.join(".stemma").is_dir());
    }

    #[test]
    fn a_second_init_fails_and_changes_nothing() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let marker = dir.path().join(".stemma").join("marker");
        fs::write(&marker, b"keep").unwrap();
        let error = init(dir.path()).unwrap_err();
        assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        assert_eq!(fs::read(&marker).unwrap(), b"keep");
        assert_eq!(names(dir.path()), [".stemma"]);
    }

    #[test]
    fn init_refuses_an_existing_metadata_directory_even_if_empty() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join(".stemma")).unwrap();
        let error = init(dir.path()).unwrap_err();
        assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        assert_eq!(names(&dir.path().join(".stemma")), Vec::<String>::new());
        assert_eq!(names(dir.path()), [".stemma"]);
    }

    #[cfg(unix)]
    #[test]
    fn init_refuses_a_link_at_the_metadata_directory() {
        use std::os::unix::fs::symlink;
        let dangling = TempDir::new();
        symlink("nowhere", dangling.path().join(".stemma")).unwrap();
        let error = init(dangling.path()).unwrap_err();
        assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        assert!(fs::symlink_metadata(dangling.path().join(".stemma"))
            .unwrap()
            .file_type()
            .is_symlink());

        let valid = TempDir::new();
        let elsewhere = TempDir::new();
        symlink(elsewhere.path(), valid.path().join(".stemma")).unwrap();
        let error = init(valid.path()).unwrap_err();
        assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        assert_eq!(names(elsewhere.path()), Vec::<String>::new());
    }

    #[test]
    fn init_fails_if_the_path_is_a_file() {
        let dir = TempDir::new();
        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        let error = init(&file).unwrap_err();
        assert!(matches!(error, InitError::Io { .. }), "{error}");
        assert!(error.io_error().is_some());
        assert_eq!(fs::read(&file).unwrap(), b"x");
    }

    #[test]
    fn init_in_a_directory_that_cannot_be_written_reports_the_cause() {
        let scratch = TempDir::new();
        let parent = scratch.path().join("sealed");
        fs::create_dir(&parent).unwrap();
        let denied = fault::deny_writes_in(&parent);
        let error = init(&parent).unwrap_err();
        drop(denied);
        assert!(
            matches!(error, InitError::Io { operation, .. } if operation == "create the new directory"),
            "{error}"
        );
        assert_eq!(names(&parent), Vec::<String>::new());
    }

    #[test]
    fn a_denied_init_creates_nothing() {
        let dir = TempDir::new();
        let path = dir.path().join("new");
        let error =
            Repository::init(&path, &InitOptions::default(), &actor(), &DenyAll).unwrap_err();
        assert!(matches!(error, InitError::Denied { .. }), "{error}");
        assert!(!path.exists());
    }

    #[test]
    fn the_authorizer_is_asked_before_the_directory_is_inspected() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let error =
            Repository::init(dir.path(), &InitOptions::default(), &actor(), &DenyAll).unwrap_err();
        assert!(matches!(error, InitError::Denied { .. }), "{error}");
    }

    #[test]
    fn init_asks_the_authorizer_with_the_actor_the_operation_and_the_directory() {
        struct Recorder(RefCell<Vec<(String, String, String)>>);
        impl Authorizer for Recorder {
            fn authorize(
                &self,
                actor: &Actor,
                operation: &OperationName,
                target: &str,
            ) -> Decision {
                self.0.borrow_mut().push((
                    format!("{actor:?}"),
                    operation.to_string(),
                    target.into(),
                ));
                Decision::Allow
            }
        }
        let dir = TempDir::new();
        let recorder = Recorder(RefCell::new(Vec::new()));
        Repository::init(dir.path(), &InitOptions::default(), &actor(), &recorder).unwrap();
        assert_eq!(
            *recorder.0.borrow(),
            [(
                format!("{:?}", actor()),
                "init".to_string(),
                dir.path().display().to_string()
            )]
        );
    }

    #[test]
    fn concurrent_inits_give_one_repository_and_no_leftovers() {
        let dir = TempDir::new();
        let barrier = Barrier::new(8);
        let results: Vec<Result<Repository, InitError>> = thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        init(dir.path())
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        for error in results.iter().filter_map(|r| r.as_ref().err()) {
            assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        }
        assert_eq!(names(dir.path()), [".stemma"]);
        Repository::open(dir.path()).unwrap();
    }

    #[test]
    fn the_staging_directory_is_never_one_that_exists() {
        let dir = TempDir::new();
        let taken = dir.path().join("taken");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("marker"), b"keep").unwrap();
        let mut names_to_try = vec!["fresh".to_string(), "taken".to_string()];
        let staging = create_staging(dir.path(), &mut || names_to_try.pop().unwrap()).unwrap();
        assert_eq!(staging, dir.path().join("fresh"));
        assert_eq!(fs::read(taken.join("marker")).unwrap(), b"keep");
    }

    #[test]
    fn creating_the_staging_directory_gives_up_if_every_name_is_taken() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("taken")).unwrap();
        let error = create_staging(dir.path(), &mut || "taken".to_string()).unwrap_err();
        assert!(matches!(error, InitError::Io { .. }), "{error}");
        assert_eq!(names(dir.path()), ["taken"]);
    }

    #[test]
    fn a_failed_fill_removes_the_staging_directory() {
        let dir = TempDir::new();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        // `fill` writes a file that must not exist yet, so it fails at the first step.
        fs::write(staging.join("format"), b"x").unwrap();
        let target = dir.path().join(".stemma");
        let error = install(
            &staging,
            &target,
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        assert!(
            matches!(error, InitError::Io { operation, .. } if operation == "write the file"),
            "{error}"
        );
        assert!(!staging.exists());
        assert!(!target.exists());
    }

    #[test]
    fn a_rename_onto_a_non_empty_directory_is_already_exists_and_removes_the_staging() {
        let dir = TempDir::new();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let target = dir.path().join(".stemma");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("marker"), b"keep").unwrap();
        let error = install(
            &staging,
            &target,
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        assert!(!staging.exists());
        assert_eq!(fs::read(target.join("marker")).unwrap(), b"keep");
    }

    #[test]
    fn a_rename_onto_a_file_is_already_exists() {
        let dir = TempDir::new();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let target = dir.path().join(".stemma");
        fs::write(&target, b"keep").unwrap();
        let error = install(
            &staging,
            &target,
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        assert!(matches!(error, InitError::AlreadyExists { .. }), "{error}");
        assert!(!staging.exists());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn a_failed_rename_without_a_target_keeps_its_own_error() {
        let dir = TempDir::new();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let target = dir.path().join("missing").join(".stemma");
        let error = install(
            &staging,
            &target,
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        assert!(
            matches!(error, InitError::Io { operation, .. } if operation.starts_with("move")),
            "{error}"
        );
        assert!(!staging.exists());
    }

    #[test]
    fn a_staging_directory_that_cannot_be_removed_is_reported() {
        let dir = TempDir::new();
        let staging = dir.path().join("staging");
        let stuck = staging.join("stuck");
        fs::create_dir_all(&stuck).unwrap();
        fs::write(stuck.join("file"), b"x").unwrap();
        fs::write(staging.join("format"), b"x").unwrap();
        let denied = fault::deny_writes_in(&stuck);
        let error = install(
            &staging,
            &dir.path().join(".stemma"),
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        drop(denied);
        match &error {
            InitError::Leftover { path, error, .. } => {
                assert_eq!(path, &staging);
                assert!(matches!(**error, InitError::Io { .. }), "{error}");
            }
            other => panic!("not a leftover: {other}"),
        }
        let message = error.to_string();
        assert!(message.contains("could not write the file"), "{message}");
        assert!(message.contains("could not be removed either"), "{message}");
        assert!(message.contains(staging.to_str().unwrap()), "{message}");
        assert!(error.io_error().is_some());
        // The removal stopped at the denied name: what came before it went, the rest stays.
        assert!(!staging.join("format").exists());
        assert!(stuck.join("file").exists());
    }

    #[test]
    fn open_returns_what_init_made() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let repository = Repository::open(dir.path()).unwrap();
        assert_eq!(repository.path(), dir.path());
        assert_eq!(repository.refs().resolve_head().unwrap(), None);
    }

    #[test]
    fn the_object_store_of_a_repository_works_after_init_and_after_open() {
        let dir = TempDir::new();
        let id = init(dir.path())
            .unwrap()
            .objects()
            .put_blob(&Blob::new(b"hello".to_vec()))
            .unwrap();
        let repository = Repository::open(dir.path()).unwrap();
        let stored = repository.objects().get(&ObjectId::from(id)).unwrap();
        assert!(stored.is_some());
        assert_eq!(
            names(&dir.path().join(".stemma").join("tmp")),
            Vec::<String>::new()
        );
        assert_eq!(names(dir.path()), [".stemma"]);
    }

    #[test]
    fn a_change_removes_the_directory_of_an_interrupted_init() {
        // A killed `init` leaves `.stemma-init-…` next to `.stemma` (ADR-009). A change of a
        // repository there holds the lock, so no `init` can still build it, and it is removed.
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let stale = dir.path().join(".stemma-init-1-0-0123456789abcdef");
        fs::create_dir_all(stale.join("objects")).unwrap();
        fs::write(stale.join("format"), b"stemma-repository 2\n").unwrap();
        // A file with the prefix is not what `init` makes, and it stays.
        let file = dir.path().join(".stemma-init-file");
        fs::write(&file, b"x").unwrap();
        // Nor is a directory of the working copy whose name only starts like it.
        let content = dir.path().join(".stemma-init-notes");
        fs::create_dir(&content).unwrap();
        fs::write(content.join("plan.md"), b"mine").unwrap();
        let near = dir.path().join(".stemma-init-1-1-0123456789ABCDEF");
        fs::create_dir(&near).unwrap();
        // A file whose name is exactly one of `init` is no directory of `init`.
        let exact_file = dir.path().join(".stemma-init-1-2-0123456789abcdef");
        fs::write(&exact_file, b"x").unwrap();
        let old = repository.refs().working_copy().unwrap();
        let new = next_commit(&repository, "x");
        repository
            .update_working_copy(&operation("snapshot"), old, new, &actor(), &AllowAll)
            .unwrap();
        assert!(!stale.exists());
        assert!(file.exists());
        assert_eq!(fs::read(content.join("plan.md")).unwrap(), b"mine");
        assert!(near.is_dir());
        assert!(exact_file.is_file());
        assert_eq!(
            names(&dir.path().join(".stemma").join("tmp")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_cleanup_that_cannot_remove_a_directory_does_not_stop_the_change() {
        // The cleanup is best effort (ADR-011): what cannot be removed stays, and the move is made.
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let stale = dir.path().join(".stemma-init-1-0-0123456789abcdef");
        let sealed = stale.join("objects");
        fs::create_dir_all(&sealed).unwrap();
        fs::write(sealed.join("object"), b"x").unwrap();
        // A second stale directory shows that the cleanup ran and went on after the first.
        let free = dir.path().join(".stemma-init-2-0-0123456789abcdef");
        fs::create_dir_all(free.join("objects")).unwrap();
        let denied = fault::deny_writes_in(&sealed);
        let old = repository.refs().working_copy().unwrap();
        let new = next_commit(&repository, "x");
        let result =
            repository.update_working_copy(&operation("snapshot"), old, new, &actor(), &AllowAll);
        let left = sealed.join("object").exists();
        drop(denied);
        result.unwrap();
        assert_eq!(repository.refs().working_copy().unwrap(), new);
        assert!(left, "what cannot be removed stays");
        assert!(!free.exists(), "the cleanup ran and removed what it could");
    }

    #[cfg(unix)]
    #[test]
    fn the_cleanup_does_not_follow_a_link_named_like_the_directory_of_init() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let target = dir.path().join("kept");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("file"), b"x").unwrap();
        let link = dir.path().join(".stemma-init-1-0-0123456789abcdef");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let old = repository.refs().working_copy().unwrap();
        let new = next_commit(&repository, "x");
        repository
            .update_working_copy(&operation("snapshot"), old, new, &actor(), &AllowAll)
            .unwrap();
        assert!(fs::symlink_metadata(&link).is_ok(), "the link stays");
        assert!(target.join("file").exists());
    }

    #[test]
    fn an_init_whose_directory_was_removed_under_it_reports_the_failure_and_no_leftover() {
        // A writer of a repository that another `init` made here may remove the directory of a
        // running `init` as stale (ADR-009). The `init` fails, and nothing is left behind.
        let dir = TempDir::new();
        let staging = dir.path().join(".stemma-init-1-0-0123456789abcdef");
        let error = install(
            &staging,
            &dir.path().join(".stemma"),
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        assert!(!matches!(error, InitError::Leftover { .. }), "{error}");
        assert!(!staging.exists());
    }

    #[test]
    fn open_without_a_metadata_directory_fails() {
        let dir = TempDir::new();
        let error = Repository::open(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::NotARepository { .. }), "{error}");
        let error = Repository::open(dir.path().join("missing")).unwrap_err();
        assert!(matches!(error, OpenError::NotARepository { .. }), "{error}");
    }

    #[test]
    fn discover_finds_the_repository_at_the_start_or_above_it() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let found = Repository::discover(dir.path()).unwrap();
        assert_eq!(
            found.repository.path(),
            dir.path(),
            "at the start, the path stays as given"
        );
        assert_eq!(found.subdirectory, "");
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        let found = Repository::discover(dir.path().join("a/b")).unwrap();
        assert_eq!(
            found.repository.path(),
            fs::canonicalize(dir.path()).unwrap()
        );
        assert_eq!(found.subdirectory, "a/b");
        // The nearest one wins: a repository inside a repository.
        init(&dir.path().join("a")).unwrap();
        let found = Repository::discover(dir.path().join("a/b")).unwrap();
        assert_eq!(
            found.repository.path(),
            fs::canonicalize(dir.path().join("a")).unwrap()
        );
        assert_eq!(found.subdirectory, "b");
    }

    #[test]
    fn discover_does_not_search_past_a_metadata_directory_that_is_in_the_way() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/.stemma"), b"x").unwrap();
        let error = Repository::discover(dir.path().join("sub")).unwrap_err();
        assert!(matches!(error, OpenError::NotADirectory { .. }), "{error}");
        // What the search finds above is opened strictly, too.
        let dir = TempDir::new();
        fs::create_dir_all(dir.path().join(".stemma")).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let error = Repository::discover(dir.path().join("sub")).unwrap_err();
        assert!(matches!(error, OpenError::MissingFormat { .. }), "{error}");
    }

    #[test]
    fn discover_without_a_repository_says_that_it_searched_above() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let start = dir.path().join("sub");
        let error = Repository::discover(&start).unwrap_err();
        assert!(
            matches!(&error, OpenError::NoRepositoryAbove { path } if *path == start),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "`{}` is not in a repository: there is no `.stemma` in it or in a directory above \
                 it",
                start.display()
            )
        );
    }

    #[test]
    fn discover_names_a_start_that_is_missing_or_not_a_directory() {
        // Inside a repository, so that a search would find it: the message must not say that
        // there is none.
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let missing = dir.path().join("sub/missing");
        let error = Repository::discover(&missing).unwrap_err();
        assert!(
            matches!(&error, OpenError::Missing { path } if *path == missing),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!("`{}` does not exist", missing.display())
        );
        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        let error = Repository::discover(&file).unwrap_err();
        assert!(
            matches!(&error, OpenError::NotADirectoryToStartIn { path } if *path == file),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "`{}` is not a directory; name a directory of a repository",
                file.display()
            )
        );
    }

    #[test]
    fn discover_checks_a_repository_above_and_one_at_the_start() {
        // The check stands for another owner: it refuses every `.stemma` it is shown.
        let refuse = |found: &Path| {
            Err(OpenError::OtherOwner {
                found: found.to_path_buf(),
            })
        };
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let error = Repository::discover_with(&dir.path().join("sub"), &refuse).unwrap_err();
        let found = fs::canonicalize(dir.path()).unwrap().join(METADATA_DIR);
        assert!(
            matches!(&error, OpenError::OtherOwner { found: at } if *at == found),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "`{}` belongs to another user than the one who runs the command, so it is not \
                 used; run the command as the user who owns it",
                found.display()
            )
        );
        // At the start, as after `cd /tmp`, the check names the `.stemma` as it was given.
        let at_start = Repository::discover_with(dir.path(), &refuse);
        let found = dir.path().join(METADATA_DIR);
        assert!(
            matches!(&at_start, Err(OpenError::OtherOwner { found: at }) if *at == found),
            "{:?}",
            at_start.err()
        );
    }

    #[test]
    fn discover_does_not_check_a_start_without_a_repository() {
        // Without `.stemma` at the start, the search goes on upwards and checks only what it
        // finds, so a refusing check that is never asked changes nothing.
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let refuse =
            |found: &Path| -> Result<(), OpenError> { panic!("asked for `{}`", found.display()) };
        let error = Repository::discover_with(&dir.path().join("sub"), &refuse).unwrap_err();
        assert!(
            matches!(error, OpenError::NoRepositoryAbove { .. }),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_that_the_user_who_runs_the_command_owns_is_trusted() {
        use std::os::unix::fs::MetadataExt;
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let metadata_dir = dir.path().join(METADATA_DIR);
        trusted(&metadata_dir).unwrap();
        // `/` belongs to root, so it stands for another owner unless the tests run as root.
        let root = Path::new("/");
        if fs::metadata(root).unwrap().uid() != rustix::process::geteuid().as_raw() {
            assert!(matches!(trusted(root), Err(OpenError::OtherOwner { .. })));
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs root: run with `sudo -E cargo test -- --ignored`"]
    fn discover_trusts_by_the_user_who_runs_the_command_and_not_by_the_start() {
        // Changing the owner needs root, as on a machine where another user made the repository.
        use std::os::unix::fs::lchown;
        assert_eq!(
            rustix::process::geteuid().as_raw(),
            0,
            "the test needs root"
        );
        let other = Some(65534);
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        // A directory of another user in one's own repository, such as `build` after `sudo make`.
        lchown(&sub, other, other).unwrap();
        Repository::discover(&sub).unwrap();
        // A repository of another user, also when the start belongs to that user.
        lchown(dir.path().join(METADATA_DIR), other, other).unwrap();
        let error = Repository::discover(&sub).unwrap_err();
        assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
        lchown(&sub, Some(0), Some(0)).unwrap();
        let error = Repository::discover(&sub).unwrap_err();
        assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
        // At the start, as after `cd /tmp`, it is refused as well.
        let error = Repository::discover(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn the_owner_of_a_found_link_counts_and_not_that_of_its_target() {
        // A link that this user made to `/`, which belongs to root: the link is trusted, as its
        // owner is this user, and the open that follows decides what it leads to.
        let dir = TempDir::new();
        let link = dir.path().join(METADATA_DIR);
        std::os::unix::fs::symlink("/", &link).unwrap();
        trusted(&link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_repository_at_the_root_of_a_volume_is_refused() {
        for root in [r"C:\.stemma", r"\\?\C:\.stemma", r"\\server\share\.stemma"] {
            assert!(
                matches!(
                    refuse_volume_root(Path::new(root)),
                    Err(OpenError::AtVolumeRoot { .. })
                ),
                "{root}"
            );
        }
        refuse_volume_root(Path::new(r"C:\x\.stemma")).unwrap();
        refuse_volume_root(Path::new(r"\\?\C:\x\.stemma")).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_user_owns_what_the_user_creates() {
        let dir = TempDir::new();
        trusted(dir.path()).unwrap();
        assert!(matches!(
            trusted(&dir.path().join("missing")),
            Err(OpenError::Io { .. })
        ));
    }

    #[cfg(windows)]
    #[test]
    fn a_directory_that_the_system_owns_is_not_trusted() {
        // The directory of Windows belongs to TrustedInstaller or to the administrators of the
        // system, which is neither the user of a normal token nor its default owner.
        let windows = std::env::var_os("SystemRoot").expect("Windows sets SystemRoot");
        let error = trusted(Path::new(&windows)).unwrap_err();
        assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_in_the_place_of_a_repository_is_refused_whoever_owns_the_target() {
        // On Unix a link that the user made is followed to nothing and counts by its own owner;
        // here the API names the owner of the target, so the junction is refused outright.
        let dir = TempDir::new();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        let junction = dir.path().join("junction");
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "mklink /J failed");
        let error = trusted(&junction).unwrap_err();
        assert!(matches!(error, OpenError::ReparsePoint { .. }), "{error}");
        // The target itself is the user's own.
        trusted(&target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_at_the_metadata_directory_above_stops_the_search() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("sub")).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.path().join(METADATA_DIR)).unwrap();
        let error = Repository::discover(dir.path().join("sub")).unwrap_err();
        assert!(matches!(error, OpenError::NotADirectory { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn discover_through_a_link_searches_along_the_real_path_and_says_so() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new();
        let repo = dir.path().join("repo");
        init(&repo).unwrap();
        fs::create_dir(repo.join("sub")).unwrap();
        // Without a link, the search says nothing.
        let found = Repository::discover(repo.join("sub")).unwrap();
        assert!(!found.through_link);
        // A link from outside into the repository: the repository is found, through the link.
        symlink(repo.join("sub"), dir.path().join("link")).unwrap();
        let found = Repository::discover(dir.path().join("link")).unwrap();
        assert_eq!(found.repository.path(), fs::canonicalize(&repo).unwrap());
        assert_eq!(found.subdirectory, "sub");
        assert!(found.through_link);
        // A link in the repository that leads out of it is outside it.
        fs::create_dir(dir.path().join("outside")).unwrap();
        symlink(dir.path().join("outside"), repo.join("out")).unwrap();
        let error = Repository::discover(repo.join("out")).unwrap_err();
        assert!(
            matches!(error, OpenError::NoRepositoryAbove { .. }),
            "{error}"
        );
        // A `..` after a link leads up from the link for the shell, but the system goes up from
        // its target: `link/../other` is `repo/other` for the system and a directory beside the
        // link for the shell, so the repository is reached through the link.
        fs::create_dir(repo.join("other")).unwrap();
        let found = Repository::discover(dir.path().join("link/../other")).unwrap();
        assert_eq!(found.subdirectory, "other");
        assert!(found.through_link);
        let deep = dir.path().join("deep");
        fs::create_dir(&deep).unwrap();
        symlink(repo.join("sub"), deep.join("link")).unwrap();
        let found = Repository::discover(deep.join("link/..")).unwrap();
        assert_eq!(found.repository.path(), deep.join("link/.."));
        assert!(
            found.through_link,
            "the shell reads `deep/link/..` as `deep`"
        );
    }

    #[test]
    fn discover_names_the_nearest_git_checkout_below_the_root() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        // The `.git` of the root itself is the normal case and says nothing.
        fs::create_dir(dir.path().join(".git")).unwrap();
        let task = dir.path().join("task");
        fs::create_dir_all(task.join("src")).unwrap();
        let found = Repository::discover(&task).unwrap();
        assert_eq!(found.nested_git, None);
        fs::write(task.join(".git"), "gitdir: x\n").unwrap();
        let real = fs::canonicalize(&task).unwrap();
        let found = Repository::discover(&task).unwrap();
        assert_eq!(found.nested_git, Some(real.clone()));
        let found = Repository::discover(task.join("src")).unwrap();
        assert_eq!(found.nested_git, Some(real));
        assert_eq!(found.subdirectory, "task/src");
        // At the root, there is no search and no checkout.
        assert_eq!(Repository::discover(dir.path()).unwrap().nested_git, None);
    }

    #[test]
    fn discover_names_the_nearest_of_two_nested_git_checkouts() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let outer = dir.path().join("vendor");
        let inner = outer.join("lib");
        fs::create_dir_all(inner.join("src")).unwrap();
        fs::write(outer.join(".git"), "gitdir: x\n").unwrap();
        fs::create_dir(inner.join(".git")).unwrap();
        let real_inner = fs::canonicalize(&inner).unwrap();
        // The nearest wins, from the checkout itself and from below it.
        for start in [inner.clone(), inner.join("src")] {
            let found = Repository::discover(start).unwrap();
            assert_eq!(found.nested_git, Some(real_inner.clone()));
        }
        // Without the inner one, the outer is the nearest.
        fs::remove_dir(inner.join(".git")).unwrap();
        let found = Repository::discover(&inner).unwrap();
        assert_eq!(found.nested_git, Some(fs::canonicalize(&outer).unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn discover_names_a_git_checkout_by_its_real_path_when_started_through_a_link() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let task = dir.path().join("task");
        fs::create_dir(&task).unwrap();
        fs::write(task.join(".git"), "gitdir: x\n").unwrap();
        let elsewhere = TempDir::new();
        std::os::unix::fs::symlink(&task, elsewhere.path().join("link")).unwrap();
        let found = Repository::discover(elsewhere.path().join("link")).unwrap();
        assert_eq!(found.nested_git, Some(fs::canonicalize(&task).unwrap()));
        assert!(found.through_link);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_above_the_repository_or_to_its_root_is_no_detour() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new();
        let repo = dir.path().join("data/repo");
        init(&repo).unwrap();
        fs::create_dir(repo.join("sub")).unwrap();
        // A link above the repository, as `~/proj` to `/data/proj`: the root is on the way.
        symlink(dir.path().join("data"), dir.path().join("alias")).unwrap();
        let found = Repository::discover(dir.path().join("alias/repo/sub")).unwrap();
        assert!(!found.through_link);
        assert_eq!(found.subdirectory, "sub");
        // A link to the root itself: the root is on the way as well.
        symlink(&repo, dir.path().join("root")).unwrap();
        let found = Repository::discover(dir.path().join("root/sub")).unwrap();
        assert!(!found.through_link);
        let found = Repository::discover(dir.path().join("root")).unwrap();
        assert!(!found.through_link);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn discover_refuses_a_start_whose_path_in_the_repository_is_not_utf8() {
        // A part that is not UTF-8 must not become another name, such as one with U+FFFD that a
        // directory beside it may really have.
        use std::os::unix::ffi::OsStrExt;
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        fs::create_dir(&odd).unwrap();
        fs::create_dir(dir.path().join("caf\u{fffd}")).unwrap();
        let error = Repository::discover(&odd).unwrap_err();
        assert!(matches!(error, OpenError::NotUtf8 { .. }), "{error}");
    }

    #[test]
    fn open_of_a_file_is_not_a_repository() {
        let dir = TempDir::new();
        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        let error = Repository::open(&file).unwrap_err();
        assert!(matches!(error, OpenError::NotARepository { .. }), "{error}");
    }

    #[test]
    fn open_with_a_file_at_the_metadata_directory_fails() {
        let dir = TempDir::new();
        fs::write(dir.path().join(".stemma"), b"x").unwrap();
        let error = Repository::open(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::NotADirectory { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn open_with_a_dangling_link_at_the_metadata_directory_fails() {
        let dir = TempDir::new();
        std::os::unix::fs::symlink("nowhere", dir.path().join(".stemma")).unwrap();
        let error = Repository::open(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::NotADirectory { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn open_and_discover_refuse_a_format_that_is_a_fifo_without_waiting_for_a_writer() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join(".stemma")).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(dir.path().join(".stemma").join("format"))
            .status()
            .unwrap();
        assert!(status.success());
        // A call that waits for a writer would hang the test, so it runs in a thread that the
        // test gives up on.
        let (sender, receiver) = std::sync::mpsc::channel();
        let path = dir.path().to_path_buf();
        thread::spawn(move || {
            let _ = sender.send((Repository::open(&path), Repository::discover(&path)));
        });
        let (opened, discovered) = receiver
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the open of a FIFO as `format` did not return");
        for error in [opened.unwrap_err(), discovered.unwrap_err()] {
            assert!(
                matches!(error, OpenError::FormatNotRegular { .. }),
                "{error}"
            );
            assert!(error.to_string().contains("not a regular file"), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_as_format_is_not_a_regular_file() {
        let dir = TempDir::new();
        fs::create_dir_all(dir.path().join(".stemma").join("format")).unwrap();
        let error = Repository::open(dir.path()).unwrap_err();
        assert!(
            matches!(error, OpenError::FormatNotRegular { .. }),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_device_as_format_is_not_read() {
        let error = read_format(Path::new("/dev/null")).unwrap_err();
        assert!(
            matches!(error, OpenError::FormatNotRegular { .. }),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_refuses_a_link_as_format_and_open_follows_it() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let format = dir.path().join(".stemma").join("format");
        let elsewhere = dir.path().join("elsewhere");
        fs::rename(&format, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &format).unwrap();
        let error = Repository::discover(dir.path()).unwrap_err();
        assert!(
            matches!(error, OpenError::FormatNotRegular { .. }),
            "{error}"
        );
        Repository::open(dir.path()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn discover_reports_a_missing_format() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        fs::remove_file(dir.path().join(".stemma").join("format")).unwrap();
        let error = Repository::discover(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::MissingFormat { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_as_format_is_in_the_way_and_not_missing() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let format = dir.path().join(".stemma").join("format");
        fs::remove_file(&format).unwrap();
        std::os::unix::fs::symlink("nowhere", &format).unwrap();
        for error in [
            Repository::open(dir.path()).unwrap_err(),
            Repository::discover(dir.path()).unwrap_err(),
        ] {
            assert!(
                matches!(error, OpenError::FormatNotRegular { .. }),
                "{error}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_owner_of_the_handle_is_trusted_and_no_other() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let metadata_dir = dir.path().join(METADATA_DIR);
        let format = metadata_dir.join("format");
        let user = rustix::process::geteuid().as_raw();
        let handle = fs::File::open(&metadata_dir).unwrap();
        let bytes = read_format_from(&handle, user, &metadata_dir, &format).unwrap();
        assert_eq!(bytes, fs::read(&format).unwrap());
        // Another user is trusted: the handle belongs to somebody else.
        let error =
            read_format_from(&handle, user.wrapping_add(1), &metadata_dir, &format).unwrap_err();
        assert!(
            matches!(&error, OpenError::OtherOwner { found } if *found == metadata_dir),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_owner_is_read_from_the_handle_and_not_from_the_path() {
        use std::os::unix::fs::MetadataExt;
        let user = rustix::process::geteuid().as_raw();
        if fs::metadata("/").unwrap().uid() == user {
            eprintln!("skipped: `/` belongs to the user who runs the tests (root)");
            return;
        }
        // The handle is `/`, which belongs to root; the path names a directory of the user.
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let metadata_dir = dir.path().join(METADATA_DIR);
        let format = metadata_dir.join("format");
        let root = fs::File::open("/").unwrap();
        let error = read_format_from(&root, user, &metadata_dir, &format).unwrap_err();
        assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_metadata_directory_that_is_searched_but_not_read_is_read_by_its_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let metadata_dir = dir.path().join(METADATA_DIR);
        let format = metadata_dir.join("format");
        let user = rustix::process::geteuid().as_raw();
        assert_eq!(
            read_format_searchable(&metadata_dir, &format, user).unwrap(),
            fs::read(&format).unwrap()
        );
        // The directory of another user is refused, and so is the format of another user.
        let error =
            read_format_searchable(&metadata_dir, &format, user.wrapping_add(1)).unwrap_err();
        assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
        // A second name for `format`, as another user could make with a hard link, is refused.
        let alias = dir.path().join("alias");
        fs::hard_link(&format, &alias).unwrap();
        let error = read_format_searchable(&metadata_dir, &format, user).unwrap_err();
        assert!(matches!(error, OpenError::FormatShared { .. }), "{error}");
        fs::remove_file(&alias).unwrap();
        // `discover` reaches the same result with the directory closed for reading, by the
        // handle (`O_PATH`) or by the path, by system.
        fs::set_permissions(&metadata_dir, fs::Permissions::from_mode(0o300)).unwrap();
        let found = Repository::discover(dir.path());
        fs::set_permissions(&metadata_dir, fs::Permissions::from_mode(0o755)).unwrap();
        found.unwrap();
    }

    #[test]
    fn the_path_is_looked_at_again_after_the_open_at_the_start_and_above_it() {
        use std::cell::Cell;
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        // The first look passes and the second refuses, as for a `.stemma` that was swapped
        // between the look and the open.
        for start in [dir.path().to_path_buf(), dir.path().join("sub")] {
            let calls = Cell::new(0);
            let second_refuses = |found: &Path| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Ok(())
                } else {
                    Err(OpenError::OtherOwner {
                        found: found.to_path_buf(),
                    })
                }
            };
            let error = Repository::discover_with(&start, &second_refuses).unwrap_err();
            assert!(matches!(error, OpenError::OtherOwner { .. }), "{error}");
            assert_eq!(calls.get(), 2, "{}", start.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn discover_does_not_follow_a_link_in_the_place_of_the_metadata_directory() {
        let real = TempDir::new();
        init(real.path()).unwrap();
        let dir = TempDir::new();
        std::os::unix::fs::symlink(real.path().join(".stemma"), dir.path().join(".stemma"))
            .unwrap();
        let error = Repository::discover(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::NotADirectory { .. }), "{error}");
        // `open` stays as it was: it does not check owners, and follows the link.
        Repository::open(dir.path()).unwrap();
    }

    #[test]
    fn open_without_a_format_file_fails() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join(".stemma")).unwrap();
        let error = Repository::open(dir.path()).unwrap_err();
        assert!(matches!(error, OpenError::MissingFormat { .. }), "{error}");
    }

    #[test]
    fn open_rejects_another_version() {
        for version in [
            "0",
            "1",
            "29",
            "99",
            "4294967295",
            "4294967296",
            "99999999999999999999",
        ] {
            let dir = TempDir::new();
            init(dir.path()).unwrap();
            set_format(dir.path(), format!("stemma-repository {version}\n"));
            let error = Repository::open(dir.path()).unwrap_err();
            assert!(
                matches!(&error, OpenError::UnsupportedFormat { found, .. } if found == version),
                "{version}: {error}"
            );
            assert!(error.to_string().contains(version), "{error}");
        }
    }

    #[test]
    fn a_repository_of_an_older_format_moves_to_the_chain_with_its_next_entry() {
        use crate::oplog::{Chain, Record};
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        // A repository of format 2: its first entry is written before the chain, and its tip
        // names no hash.
        let meta = dir.path().join(METADATA_DIR);
        let first = repository.oplog().read(1).unwrap();
        let Record::Change(change) = first.record().clone() else {
            panic!("a change");
        };
        let old = Entry::of(1, Record::Change(change)).unwrap();
        fs::write(meta.join("oplog/000000000001"), old.encode()).unwrap();
        fs::write(meta.join("oplog-tip"), "stemma-oplog-tip 1\nnumber 1\n").unwrap();
        set_format(dir.path(), "stemma-repository 2\n");
        let repository = Repository::open(dir.path()).unwrap();
        assert_eq!(repository.oplog().entries().unwrap(), [old]);

        let entry = repository
            .set_head(
                &OperationName::try_new("checkout").unwrap(),
                &repository.refs().head().unwrap(),
                &Head::Branch(BranchName::try_new("other").unwrap()),
                &actor(),
                &AllowAll,
            )
            .unwrap()
            .unwrap();
        assert_eq!(entry.chain(), Chain::Start);
        assert_eq!(
            fs::read_to_string(meta.join("format")).unwrap(),
            "stemma-repository 28\n"
        );
        assert_eq!(repository.oplog().entries().unwrap().len(), 2);
    }

    #[test]
    fn a_repository_of_version_5_rises_to_6_with_its_next_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        set_format(dir.path(), "stemma-repository 5\n");
        let repository = Repository::open(dir.path()).unwrap_or(repository);

        repository
            .set_head(
                &OperationName::try_new("checkout").unwrap(),
                &repository.refs().head().unwrap(),
                &Head::Branch(BranchName::try_new("other").unwrap()),
                &actor(),
                &AllowAll,
            )
            .unwrap()
            .unwrap();

        // A program that knows only version 5 refuses what the entry may now carry.
        assert_eq!(
            fs::read_to_string(dir.path().join(METADATA_DIR).join("format")).unwrap(),
            "stemma-repository 28\n"
        );
    }

    // The owner of the working copy (ADR-010)

    fn alice() -> Actor {
        Actor::human("alice").unwrap()
    }

    /// Turns a new repository into one of format 4: no owner in `working-copy`.
    fn make_format_4(dir: &Path, repository: &Repository) {
        let id = repository.refs().working_copy().unwrap();
        fs::write(
            dir.join(METADATA_DIR).join("working-copy"),
            format!("{id}\n"),
        )
        .unwrap();
        set_format(dir, "stemma-repository 4\n");
    }

    #[test]
    fn init_makes_its_actor_the_owner() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(actor())
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(".stemma/format")).unwrap(),
            "stemma-repository 28\n"
        );
    }

    #[test]
    fn a_repository_of_version_4_rises_with_its_next_entry_and_its_actor_becomes_the_owner() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        make_format_4(dir.path(), &repository);
        let repository = Repository::open(dir.path()).unwrap();
        assert_eq!(repository.refs().working_copy_owner().unwrap(), None);
        // Without an owner, any actor may save the working copy; nothing changed, so no entry
        // is written and the repository stays at 4.
        assert_eq!(repository.snapshot(&alice(), &AllowAll).unwrap(), None);
        assert_eq!(
            fs::read_to_string(dir.path().join(".stemma/format")).unwrap(),
            "stemma-repository 4\n"
        );

        fs::write(dir.path().join("a.txt"), "a").unwrap();
        let entry = repository
            .track(&["a.txt".to_owned()], &alice(), &AllowAll)
            .unwrap()
            .entry
            .unwrap();

        assert_eq!(entry.change().unwrap().actor(), &alice());
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(alice())
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(".stemma/format")).unwrap(),
            "stemma-repository 28\n"
        );
        // The move of the working-copy commit kept the owner.
        let id = repository.refs().working_copy().unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".stemma/working-copy")).unwrap(),
            format!("{id}\nowner human alice\n")
        );
    }

    fn agent() -> Actor {
        Actor::agent("claude", "opus-5-5", "s1", "daniel").unwrap()
    }

    /// Allows everything but the take-over.
    struct DenyTakeOver;

    impl Authorizer for DenyTakeOver {
        fn authorize(&self, _actor: &Actor, operation: &OperationName, _target: &str) -> Decision {
            if operation.as_str() == "take-over" {
                Decision::Deny
            } else {
                Decision::Allow
            }
        }
    }

    #[test]
    fn a_snapshot_of_another_actor_is_refused_and_writes_nothing() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        let before = repository.oplog().entries().unwrap().len();

        let error = repository
            .track(&["a.txt".to_owned()], &alice(), &AllowAll)
            .unwrap_err();

        let TrackError::Snapshot(SnapshotError::NotOwner {
            owner,
            actor: refused,
            ..
        }) = &error
        else {
            panic!("refused as not the owner: {error:?}");
        };
        assert_eq!((&**owner, &**refused), (&actor(), &alice()));
        let message = error.to_string();
        assert!(
            message.starts_with("the working copy belongs to `human daniel`"),
            "{message}"
        );
        assert!(message.contains("--take-over"), "{message}");
        assert_eq!(repository.oplog().entries().unwrap().len(), before);
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(actor())
        );
    }

    #[test]
    fn taking_over_writes_an_entry_without_a_pointer_and_makes_the_actor_the_owner() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let commit = repository.refs().working_copy().unwrap();
        let taking = repository.taking_over();

        // Nothing changed, so the snapshot writes no entry of its own; the take-over does.
        assert_eq!(taking.snapshot(&alice(), &AllowAll).unwrap(), None);

        let entry = taking.taken_over().unwrap();
        let change = entry.change().unwrap();
        assert_eq!(change.operation().as_str(), "take-over");
        assert_eq!(change.actor(), &alice());
        assert_eq!(change.head(), None);
        assert_eq!(change.working_copy(), None);
        assert!(change.branches().is_empty());
        assert_eq!(repository.oplog().read(entry.number()).unwrap(), entry);
        assert!(repository.oplog().verify().is_ok());
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(alice())
        );
        assert_eq!(repository.refs().working_copy().unwrap(), commit);
        assert_eq!(repository.taken_over(), None);
        // The new owner may save the working copy, and the old one may not any more.
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        let tracked = repository
            .track(&["a.txt".to_owned()], &alice(), &AllowAll)
            .unwrap();
        assert_eq!(tracked.entry.unwrap().change().unwrap().actor(), &alice());
        assert!(matches!(
            repository.snapshot(&actor(), &AllowAll),
            Err(SnapshotError::NotOwner { .. })
        ));
        // Taking over what one owns already changes nothing.
        let entries = repository.oplog().entries().unwrap().len();
        let again = repository.taking_over();
        assert_eq!(again.snapshot(&alice(), &AllowAll).unwrap(), None);
        assert_eq!(again.taken_over(), None);
        assert_eq!(repository.oplog().entries().unwrap().len(), entries);
    }

    #[test]
    fn taking_over_asks_the_authorizer_and_a_refusal_changes_nothing() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        struct Recorder(RefCell<Vec<(Actor, String, String)>>);
        impl Authorizer for Recorder {
            fn authorize(
                &self,
                actor: &Actor,
                operation: &OperationName,
                target: &str,
            ) -> Decision {
                self.0
                    .borrow_mut()
                    .push((actor.clone(), operation.to_string(), target.into()));
                Decision::Allow
            }
        }
        let entries = repository.oplog().entries().unwrap().len();

        let error = repository
            .taking_over()
            .snapshot(&alice(), &DenyTakeOver)
            .unwrap_err();
        assert!(
            matches!(&error, SnapshotError::TakeOver(update)
                if matches!(&**update, UpdateError::Denied { operation, target }
                    if operation == "take-over" && target == "working-copy")),
            "{error:?}"
        );
        assert!(error
            .to_string()
            .starts_with("could not take the working copy over"));
        assert_eq!(repository.oplog().entries().unwrap().len(), entries);
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(actor())
        );

        let recorder = Recorder(RefCell::new(Vec::new()));
        repository
            .taking_over()
            .snapshot(&alice(), &recorder)
            .unwrap();
        assert_eq!(
            recorder.0.into_inner(),
            [
                (alice(), "snapshot".to_owned(), "working-copy".to_owned()),
                (alice(), "take-over".to_owned(), "working-copy".to_owned())
            ]
        );
    }

    #[test]
    fn an_agent_may_not_take_the_working_copy_over() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let entries = repository.oplog().entries().unwrap().len();

        let error = repository
            .taking_over()
            .snapshot(&agent(), &AllowAll)
            .unwrap_err();

        assert!(matches!(error, SnapshotError::AgentTakeOver), "{error:?}");
        assert!(
            error.to_string().contains("a human has to do it"),
            "{error}"
        );
        assert_eq!(repository.oplog().entries().unwrap().len(), entries);
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(actor())
        );
        // Without the take-over, the agent is refused as any other actor.
        assert!(matches!(
            repository.snapshot(&agent(), &AllowAll),
            Err(SnapshotError::NotOwner { .. })
        ));
    }

    #[test]
    fn a_command_whose_own_check_fails_does_not_take_over() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let entries = repository.oplog().entries().unwrap().len();
        let taking = repository.taking_over();

        let error = taking
            .track(&["missing.txt".to_owned()], &alice(), &AllowAll)
            .unwrap_err();

        assert!(
            !matches!(error, TrackError::Snapshot(SnapshotError::TakeOver(_))),
            "{error}"
        );
        assert_eq!(taking.taken_over(), None);
        assert_eq!(repository.oplog().entries().unwrap().len(), entries);
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(actor())
        );
    }

    #[test]
    fn a_commit_after_a_take_over_names_its_caller_and_not_the_actor_of_init() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        let taking = repository.taking_over();

        let committed = taking.commit("Add a", &alice(), &AllowAll).unwrap_err();
        // Nothing is tracked yet, so there is nothing to commit; the take-over stands.
        assert!(taking.taken_over().is_some(), "{committed}");
        repository
            .track(&["a.txt".to_owned()], &alice(), &AllowAll)
            .unwrap();
        let committed = repository.commit("Add a", &alice(), &AllowAll).unwrap();

        let named = snapshot::read_commit(repository.objects(), committed.commit).unwrap();
        assert_eq!(named.author(), &alice());
        assert_eq!(committed.entry.change().unwrap().actor(), &alice());
    }

    #[test]
    fn taking_over_a_working_copy_of_format_4_raises_the_format() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        make_format_4(dir.path(), &repository);
        let repository = Repository::open(dir.path()).unwrap().taking_over();

        repository.snapshot(&alice(), &AllowAll).unwrap();

        let entry = repository.taken_over().unwrap();
        assert_eq!(entry.change().unwrap().actor(), &alice());
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(alice())
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(".stemma/format")).unwrap(),
            "stemma-repository 28\n"
        );
    }

    #[test]
    fn an_entry_that_fails_leaves_no_owner_that_no_entry_names() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        make_format_4(dir.path(), &repository);
        let repository = Repository::open(dir.path()).unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        // An actor too long for an entry: the snapshot gets to its entry, which is refused.
        let long = Actor::human("a".repeat(70_000)).unwrap();

        let error = repository
            .track(&["a.txt".to_owned()], &long, &AllowAll)
            .unwrap_err();

        assert!(error.to_string().contains("entry"), "{error}");
        assert_eq!(repository.refs().working_copy_owner().unwrap(), None);
        // The next entry that stands makes its actor the owner.
        repository
            .track(&["a.txt".to_owned()], &alice(), &AllowAll)
            .unwrap();
        assert_eq!(
            repository.refs().working_copy_owner().unwrap(),
            Some(alice())
        );
    }

    #[test]
    fn the_newest_take_over_is_judged_by_the_owner_and_an_older_one_is_unknown() {
        use crate::oplog::{outcomes, Current, Outcome};
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        repository
            .taking_over()
            .snapshot(&alice(), &AllowAll)
            .unwrap();
        let bob = Actor::human("bob").unwrap();
        repository.taking_over().snapshot(&bob, &AllowAll).unwrap();
        let entries = repository.oplog().entries().unwrap();
        let head = repository.refs().head().unwrap();
        let commit = repository.refs().working_copy().unwrap();
        let judge = |owner: Option<Option<Actor>>, settled: bool| {
            let current = Current::new(head.clone(), [], settled).with_working_copy(Some(commit));
            let current = match owner {
                Some(owner) => current.with_owner(owner),
                None => current,
            };
            let all = outcomes(&entries, Some(&current));
            (all[1], all[2])
        };

        assert_eq!(
            judge(Some(Some(bob.clone())), true),
            (Outcome::Unknown, Outcome::Took)
        );
        // The file names another owner: the move of the owner did not happen.
        assert_eq!(
            judge(Some(Some(alice())), true),
            (Outcome::Unknown, Outcome::NotTaken)
        );
        assert_eq!(
            judge(Some(Some(alice())), false),
            (Outcome::Unknown, Outcome::Unknown)
        );
        assert_eq!(judge(None, true), (Outcome::Unknown, Outcome::Unknown));
    }

    #[test]
    fn a_format_is_raised_and_never_lowered() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let meta = dir.path().join(METADATA_DIR);
        let read = || fs::read_to_string(meta.join("format")).unwrap();
        raise_format(&meta, 3).unwrap();
        assert_eq!(read(), "stemma-repository 28\n");
        set_format(dir.path(), "stemma-repository 2\n");
        raise_format(&meta, 3).unwrap();
        assert_eq!(read(), "stemma-repository 3\n");
        raise_format(&meta, 4).unwrap();
        assert_eq!(read(), "stemma-repository 4\n");
        raise_format(&meta, 5).unwrap();
        assert_eq!(read(), "stemma-repository 5\n");
        raise_format(&meta, 6).unwrap();
        assert_eq!(read(), "stemma-repository 6\n");
        raise_format(&meta, 7).unwrap();
        assert_eq!(read(), "stemma-repository 7\n");
        raise_format(&meta, 8).unwrap();
        assert_eq!(read(), "stemma-repository 8\n");
        raise_format(&meta, 9).unwrap();
        assert_eq!(read(), "stemma-repository 9\n");
        raise_format(&meta, 10).unwrap();
        assert_eq!(read(), "stemma-repository 10\n");
        raise_format(&meta, 11).unwrap();
        assert_eq!(read(), "stemma-repository 11\n");
        raise_format(&meta, 12).unwrap();
        assert_eq!(read(), "stemma-repository 12\n");
        raise_format(&meta, 13).unwrap();
        assert_eq!(read(), "stemma-repository 13\n");
        raise_format(&meta, 14).unwrap();
        assert_eq!(read(), "stemma-repository 14\n");
        raise_format(&meta, 15).unwrap();
        assert_eq!(read(), "stemma-repository 15\n");
        raise_format(&meta, 16).unwrap();
        assert_eq!(read(), "stemma-repository 16\n");
        raise_format(&meta, 17).unwrap();
        assert_eq!(read(), "stemma-repository 17\n");
        raise_format(&meta, 18).unwrap();
        assert_eq!(read(), "stemma-repository 18\n");
        raise_format(&meta, 19).unwrap();
        assert_eq!(read(), "stemma-repository 19\n");
        raise_format(&meta, 20).unwrap();
        assert_eq!(read(), "stemma-repository 20\n");
        raise_format(&meta, 21).unwrap();
        assert_eq!(read(), "stemma-repository 21\n");
        raise_format(&meta, 22).unwrap();
        assert_eq!(read(), "stemma-repository 22\n");
        raise_format(&meta, 23).unwrap();
        assert_eq!(read(), "stemma-repository 23\n");
        raise_format(&meta, 24).unwrap();
        assert_eq!(read(), "stemma-repository 24\n");
        raise_format(&meta, 25).unwrap();
        assert_eq!(read(), "stemma-repository 25\n");
        raise_format(&meta, 26).unwrap();
        assert_eq!(read(), "stemma-repository 26\n");
        raise_format(&meta, 27).unwrap();
        assert_eq!(read(), "stemma-repository 27\n");
        raise_format(&meta, 28).unwrap();
        assert_eq!(read(), "stemma-repository 28\n");
    }

    #[test]
    fn a_format_whose_directory_cannot_be_flushed_is_put_back_and_raised_again() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let meta = dir.path().join(METADATA_DIR);
        let read = || fs::read_to_string(meta.join("format")).unwrap();
        set_format(dir.path(), "stemma-repository 2\n");
        let failing = |dir: &Path| {
            Err(StoreError::Io {
                operation: "flush the directory",
                path: dir.to_path_buf(),
                source: io::Error::other("injected"),
            })
        };
        match raise_format_with(&meta, 3, &failing) {
            Err(StoreError::Io {
                operation, path, ..
            }) => {
                assert_eq!(operation, "flush the directory");
                assert_eq!(path, meta);
            }
            other => panic!("expected the error of the flush, got {other:?}"),
        }
        // The old version is back, and no temporary file stays.
        assert_eq!(read(), "stemma-repository 2\n");
        assert_eq!(fs::read_dir(meta.join("tmp")).unwrap().count(), 0);
        // The next call does not take the format for raised: it raises it and flushes.
        let flushed = std::cell::Cell::new(0);
        let counting = |dir: &Path| {
            flushed.set(flushed.get() + 1);
            flush_store_directory(dir)
        };
        raise_format_with(&meta, 3, &counting).unwrap();
        assert_eq!(read(), "stemma-repository 3\n");
        assert_eq!(flushed.get(), 1);
    }

    #[test]
    fn open_reads_versions_2_to_5_and_init_writes_version_6() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let format = fs::read_to_string(dir.path().join(".stemma/format")).unwrap();
        assert_eq!(format, "stemma-repository 28\n");
        for version in ["2", "3", "4", "5"] {
            set_format(dir.path(), format!("stemma-repository {version}\n"));
            Repository::open(dir.path()).unwrap();
        }
    }

    #[test]
    fn open_rejects_a_format_that_is_not_canonical() {
        let long_digits = format!("stemma-repository 1{}\n", "0".repeat(100));
        let cases: Vec<&[u8]> = vec![
            b"",
            b"\n",
            b"stemma-repository 1",
            b"stemma-repository 1\n\n",
            b"stemma-repository 01\n",
            b"stemma-repository +1\n",
            b"stemma-repository  1\n",
            b"stemma-repository 1 \n",
            b"Stemma-repository 1\n",
            b"stemma-repository 1\r\n",
            "stemma-repository \u{0661}\n".as_bytes(),
            "stemma-repository \u{ff11}\n".as_bytes(),
            b"stemma-repository \xff\n",
            long_digits.as_bytes(),
        ];
        for content in cases {
            // The length limit is a rule of reading the file, not of the parser.
            if content.len() <= FORMAT_MAX_LEN as usize {
                assert_eq!(parse_format(content), None, "{content:?}");
            }
            let dir = TempDir::new();
            init(dir.path()).unwrap();
            set_format(dir.path(), content);
            let error = Repository::open(dir.path()).unwrap_err();
            assert!(
                matches!(error, OpenError::MalformedFormat { .. }),
                "{content:?}: {error}"
            );
        }
    }

    #[test]
    fn parse_format_returns_the_digits_of_what_format_content_writes() {
        assert_eq!(
            parse_format(format_content().as_bytes()),
            Some(FORMAT_VERSION.to_string().as_str())
        );
        assert_eq!(parse_format(b"stemma-repository 0\n"), Some("0"));
        assert_eq!(parse_format(b"stemma-repository 10\n"), Some("10"));
    }

    #[test]
    fn init_writes_a_format_that_open_accepts() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        let written = fs::read(dir.path().join(".stemma").join("format")).unwrap();
        assert_eq!(written, format_content().as_bytes());
        Repository::open(dir.path()).unwrap();
    }

    /// An error with a cause, to see where the chain of causes starts.
    #[derive(Debug)]
    struct Outer;

    impl fmt::Display for Outer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("outer")
        }
    }

    impl Error for Outer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&Deepest)
        }
    }

    #[derive(Debug)]
    struct Deepest;

    impl fmt::Display for Deepest {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("deepest")
        }
    }

    impl Error for Deepest {}

    fn failure() -> io::Error {
        io::Error::other(Outer)
    }

    #[test]
    fn init_errors_follow_the_convention_for_messages_and_causes() {
        let path = PathBuf::from("/x/.stemma");
        let io_error = InitError::Io {
            operation: "write the file",
            path: path.clone(),
            source: failure(),
        };
        assert_eq!(
            io_error.to_string(),
            "could not write the file `/x/.stemma`: outer"
        );
        // The chain starts with the cause of the cause: the message prints `outer` already.
        assert_eq!(io_error.source().unwrap().to_string(), "deepest");
        assert_eq!(io_error.io_error().unwrap().to_string(), "outer");

        let not_durable = InitError::NotDurable {
            path: PathBuf::from("/x"),
            source: failure(),
        };
        let message = not_durable.to_string();
        assert!(
            message.contains("`/x`") && message.contains("outer"),
            "{message}"
        );
        assert!(message.contains("complete"), "{message}");
        assert_eq!(not_durable.source().unwrap().to_string(), "deepest");
        assert!(not_durable.io_error().is_some());

        let leftover = InitError::Leftover {
            path: PathBuf::from("/x/.stemma-init-1"),
            error: Box::new(io_error),
            source: failure(),
        };
        let message = leftover.to_string();
        assert!(message.starts_with("could not write the file"), "{message}");
        assert!(message.contains("`/x/.stemma-init-1`"), "{message}");
        assert!(message.ends_with("outer"), "{message}");
        assert_eq!(leftover.source().unwrap().to_string(), "deepest");

        for error in [
            InitError::Denied { path: path.clone() },
            InitError::AlreadyExists { path: path.clone() },
        ] {
            assert!(error.to_string().contains("/x"), "{error}");
            assert!(error.source().is_none());
            assert!(error.io_error().is_none());
        }
    }

    #[test]
    fn open_errors_follow_the_convention_for_messages_and_causes() {
        let path = PathBuf::from("/x/.stemma/format");
        let io_error = OpenError::Io {
            operation: "read the format file",
            path: path.clone(),
            source: failure(),
        };
        assert_eq!(
            io_error.to_string(),
            "could not read the format file `/x/.stemma/format`: outer"
        );
        assert_eq!(io_error.source().unwrap().to_string(), "deepest");
        assert_eq!(io_error.io_error().unwrap().to_string(), "outer");

        let cases = [
            (
                OpenError::NotARepository { path: path.clone() },
                "not a repository",
            ),
            (
                OpenError::NotADirectory { path: path.clone() },
                "not a directory",
            ),
            (
                OpenError::MissingFormat { path: path.clone() },
                "no format file",
            ),
            (
                OpenError::MalformedFormat { path: path.clone() },
                "stemma-repository 28",
            ),
            (
                OpenError::UnsupportedFormat {
                    path: path.clone(),
                    found: "29".to_string(),
                },
                "version 29, but this code supports versions 2 to 28",
            ),
        ];
        for (error, text) in cases {
            let message = error.to_string();
            assert!(
                message.contains("/x/.stemma") && message.contains(text),
                "{message}"
            );
            assert!(error.source().is_none());
            assert!(error.io_error().is_none());
        }
    }

    // The operation log

    use crate::change::sample_change;
    use crate::object::{Commit, Tree};
    use crate::oplog::EntryError;
    use crate::refs::Logged;

    fn op(name: &str) -> OperationName {
        OperationName::try_new(name).unwrap()
    }

    fn branch(name: &str) -> BranchName {
        BranchName::try_new(name).unwrap()
    }

    /// Stores a commit with no parents and returns its ID.
    fn store_commit(repository: &Repository, message: &str) -> CommitId {
        let tree = repository
            .objects()
            .put_tree(&Tree::try_new(vec![]).unwrap())
            .unwrap();
        let commit = Commit::try_new(tree, vec![], sample_change(), actor(), 1, message).unwrap();
        repository.objects().put_commit(&commit).unwrap()
    }

    fn numbers(repository: &Repository) -> Vec<u64> {
        repository.oplog().numbers().unwrap()
    }

    fn update(
        repository: &Repository,
        name: &str,
        expected: Option<CommitId>,
        new: CommitId,
    ) -> Result<Option<Entry>, UpdateError> {
        repository.update_branch(
            &op("commit"),
            &branch(name),
            expected,
            new,
            &actor(),
            &AllowAll,
        )
    }

    #[test]
    fn init_writes_the_first_entry_of_the_log() {
        let before = now();
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let after = now();
        assert_eq!(numbers(&repository), [1]);
        let entry = repository.oplog().read(1).unwrap();
        let change = entry.change().unwrap();
        assert_eq!(change.operation().as_str(), "init");
        assert_eq!(change.actor(), &actor());
        assert!(
            (before..=after).contains(&change.time()),
            "{}",
            change.time()
        );
        let head = change.head().unwrap();
        assert_eq!(head.before(), None);
        assert_eq!(head.after(), Some(&Head::Branch(branch("main"))));
        let working_copy = change.working_copy().unwrap();
        assert_eq!(working_copy.before(), None);
        assert_eq!(
            working_copy.after(),
            Some(&repository.refs().working_copy().unwrap())
        );
        assert!(change.branches().is_empty());
        // The entry is the one that a later open sees, and nothing else is in the directories.
        assert_eq!(
            Repository::open(dir.path())
                .unwrap()
                .oplog()
                .entries()
                .unwrap(),
            [entry]
        );
        assert_eq!(
            names(&dir.path().join(".stemma").join("tmp")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_first_entry_names_the_initial_branch_and_the_actor_of_an_agent() {
        let dir = TempDir::new();
        let agent = Actor::agent("a1", "opus-5-5", "s1", "daniel").unwrap();
        let options = InitOptions::new(branch("trunk/main"));
        let repository = Repository::init(dir.path(), &options, &agent, &AllowAll).unwrap();
        let entry = repository.oplog().read(1).unwrap();
        assert_eq!(entry.change().unwrap().actor(), &agent);
        assert_eq!(
            entry.change().unwrap().head().unwrap().after(),
            Some(&Head::Branch(branch("trunk/main")))
        );
    }

    #[test]
    fn a_refused_init_writes_no_log() {
        let dir = TempDir::new();
        let path = dir.path().join("new");
        let _ = Repository::init(&path, &InitOptions::default(), &actor(), &DenyAll).unwrap_err();
        assert!(!path.exists());
    }

    #[test]
    fn a_branch_that_is_created_and_moved_is_recorded_with_old_and_new() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let (a, b) = (
            store_commit(&repository, "a"),
            store_commit(&repository, "b"),
        );
        let created = update(&repository, "main", None, a).unwrap().unwrap();
        let moved = update(&repository, "main", Some(a), b).unwrap().unwrap();
        assert_eq!((created.number(), moved.number()), (2, 3));
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(b));
        for (entry, old, new) in [(&created, None, a), (&moved, Some(a), b)] {
            let change = entry.change().unwrap();
            assert_eq!(change.operation().as_str(), "commit");
            assert_eq!(change.actor(), &actor());
            assert!(change.head().is_none() && change.working_copy().is_none());
            let [(name, pair)] = change.branches() else {
                panic!("one branch")
            };
            assert_eq!(name, &branch("main"));
            assert_eq!(
                (pair.before().copied(), pair.after().copied()),
                (old, Some(new))
            );
        }
        assert_eq!(repository.oplog().entries().unwrap()[1..], [created, moved]);
    }

    #[test]
    fn a_branch_that_is_not_where_the_caller_saw_it_writes_no_entry_and_does_not_move() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let (a, b) = (
            store_commit(&repository, "a"),
            store_commit(&repository, "b"),
        );
        update(&repository, "main", None, a).unwrap();
        let before = numbers(&repository);
        for expected in [None, Some(b)] {
            let error = update(&repository, "main", expected, b).unwrap_err();
            assert!(
                matches!(&error, UpdateError::Refs(RefError::Stale { found: Some(f), .. }) if *f == a),
                "{error}"
            );
        }
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
    }

    #[test]
    fn a_commit_that_is_not_in_the_store_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let elsewhere = TempDir::new();
        let other = init(elsewhere.path()).unwrap();
        let foreign = store_commit(&other, "in another repository");
        let before = numbers(&repository);
        let error = update(&repository, "main", None, foreign).unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::MissingCommit(_))),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
    }

    #[test]
    fn a_move_to_the_value_that_a_branch_has_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        update(&repository, "main", None, a).unwrap();
        let before = numbers(&repository);
        assert_eq!(update(&repository, "main", Some(a), a).unwrap(), None);
        assert_eq!(numbers(&repository), before);
    }

    #[test]
    fn a_tag_is_made_and_the_entry_says_who_set_it() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let before = numbers(&repository);
        let entry = repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(a));
        assert_eq!(numbers(&repository).len(), before.len() + 1);
        let change = entry.change().unwrap();
        assert_eq!(change.operation().as_str(), "tag");
        assert_eq!(change.actor(), &actor());
        assert!(change.head().is_none() && change.working_copy().is_none());
        assert!(change.branches().is_empty());
        let [(name, moved)] = change.tags() else {
            panic!("one tag expected");
        };
        assert_eq!(name, &branch("v1"));
        assert_eq!((moved.before(), moved.after()), (None, Some(&a)));
        assert_eq!(repository.oplog().entries().unwrap().last(), Some(&entry));
    }

    #[test]
    fn a_tag_that_exists_is_refused_without_an_entry_whatever_the_commit() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let (a, b) = (
            store_commit(&repository, "a"),
            store_commit(&repository, "b"),
        );
        let tag = |commit: CommitId| {
            repository.create_tag(
                &op("tag"),
                &branch("v1"),
                commit.object_id(),
                &actor(),
                &AllowAll,
            )
        };
        tag(a).unwrap();
        let before = numbers(&repository);
        for commit in [a, b] {
            let error = tag(commit).unwrap_err();
            assert!(
                matches!(&error, UpdateError::Refs(RefError::TagExists { found, .. }) if *found == a),
                "{error}"
            );
        }
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(a));
    }

    #[test]
    fn a_tag_at_a_missing_commit_or_a_refused_tag_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let elsewhere = TempDir::new();
        let foreign = store_commit(&init(elsewhere.path()).unwrap(), "elsewhere");
        let a = store_commit(&repository, "a");
        let before = numbers(&repository);
        let error = repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                foreign.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::MissingCommit(_))),
            "{error}"
        );
        let error = repository
            .create_tag(&op("tag"), &branch("v1"), a.object_id(), &actor(), &DenyAll)
            .unwrap_err();
        assert!(matches!(error, UpdateError::Denied { .. }), "{error}");
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), None);
    }

    #[test]
    fn a_tag_is_deleted_and_the_entry_says_who_deleted_it() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        let before = numbers(&repository);
        let entry = repository
            .delete_tag(
                &op("untag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), None);
        assert_eq!(numbers(&repository).len(), before.len() + 1);
        let change = entry.change().unwrap();
        assert_eq!(change.operation().as_str(), "untag");
        assert_eq!(change.actor(), &actor());
        assert!(change.head().is_none() && change.working_copy().is_none());
        assert!(change.branches().is_empty());
        let [(name, moved)] = change.tags() else {
            panic!("one tag expected");
        };
        assert_eq!(name, &branch("v1"));
        assert_eq!((moved.before(), moved.after()), (Some(&a), None));
        assert_eq!(repository.oplog().entries().unwrap().last(), Some(&entry));
        // The name is free again, and the tag can be set at another commit.
        let b = store_commit(&repository, "b");
        repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                b.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(b));
    }

    #[test]
    fn an_authorizer_that_allows_tag_but_not_untag_keeps_the_tag() {
        struct DenyUntag;

        impl Authorizer for DenyUntag {
            fn authorize(
                &self,
                _actor: &Actor,
                operation: &OperationName,
                _target: &str,
            ) -> Decision {
                if operation.as_str() == "untag" {
                    Decision::Deny
                } else {
                    Decision::Allow
                }
            }
        }

        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &DenyUntag,
            )
            .unwrap();
        let before = numbers(&repository);
        let error = repository
            .delete_tag(
                &op("untag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &DenyUntag,
            )
            .unwrap_err();
        assert!(matches!(error, UpdateError::Denied { .. }), "{error}");
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(a));
    }

    #[test]
    fn a_tag_stays_if_the_entry_of_its_deletion_cannot_be_written() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        // The entry of the tag is lost; the tip file still names it.
        fs::remove_file(dir.path().join(".stemma/oplog/000000000002")).unwrap();

        let error = repository
            .delete_tag(
                &op("untag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(&error, UpdateError::Log(OpLogError::TipAhead { .. })),
            "{error}"
        );
        assert!(!error.pointer_moved());
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(a));
    }

    #[test]
    fn a_tag_that_is_not_where_the_caller_saw_it_is_not_deleted_and_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let (a, b) = (
            store_commit(&repository, "a"),
            store_commit(&repository, "b"),
        );
        repository
            .create_tag(
                &op("tag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        let before = numbers(&repository);
        let delete = |name: &str, expected: CommitId, authorizer: &dyn Authorizer| {
            repository.delete_tag(
                &op("untag"),
                &branch(name),
                expected.object_id(),
                &actor(),
                authorizer,
            )
        };
        let error = delete("v1", b, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::StaleTag { found: Some(found), .. }) if *found == a),
            "{error}"
        );
        let error = delete("other", a, &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                UpdateError::Refs(RefError::StaleTag { found: None, .. })
            ),
            "{error}"
        );
        let error = delete("v1", a, &DenyAll).unwrap_err();
        assert!(matches!(error, UpdateError::Denied { .. }), "{error}");
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(a));
    }

    // The branches: create, delete, rename (STEMMA-166)

    /// The change that an entry records.
    fn change_of(entry: &Entry) -> &Change {
        let crate::oplog::Record::Change(change) = entry.record() else {
            panic!("a change: {entry:?}");
        };
        change
    }

    fn create(repository: &Repository, name: &str, start: CommitId) -> Result<Entry, UpdateError> {
        repository.create_branch(
            &op("branch"),
            &branch(name),
            start.object_id(),
            &actor(),
            &AllowAll,
        )
    }

    fn create_with(
        repository: &Repository,
        name: &str,
        start: CommitId,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        repository.create_branch(
            &op("branch"),
            &branch(name),
            start.object_id(),
            &actor(),
            authorizer,
        )
    }

    fn delete(
        repository: &Repository,
        name: &str,
        expected: CommitId,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        repository.delete_branch(
            &op("branch"),
            &branch(name),
            expected.object_id(),
            &actor(),
            authorizer,
        )
    }

    fn rename(
        repository: &Repository,
        old: &str,
        new: &str,
        expected: CommitId,
        authorizer: &dyn Authorizer,
    ) -> Result<Entry, UpdateError> {
        repository.rename_branch(
            &op("branch"),
            &branch(old),
            &branch(new),
            expected.object_id(),
            &actor(),
            authorizer,
        )
    }

    /// A repository whose branch `main` is at a commit, with the branch `topic` at the same one.
    fn with_main_and_topic() -> (TempDir, Repository, CommitId) {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        update(&repository, "main", None, a).unwrap();
        (dir, repository, a)
    }

    #[test]
    fn a_new_name_with_a_reserved_prefix_is_refused_without_an_entry() {
        let (_dir, repository, a) = with_main_and_topic();
        let before = numbers(&repository);
        for name in [
            "heads/x",
            "tags/x",
            "heads/a/b",
            "remotes/x",
            "remotes/o/heads/x",
        ] {
            let errors = [
                create(&repository, name, a).unwrap_err(),
                rename(&repository, "topic", name, a, &AllowAll).unwrap_err(),
                repository
                    .create_tag(
                        &op("tag"),
                        &branch(name),
                        a.object_id(),
                        &actor(),
                        &AllowAll,
                    )
                    .unwrap_err(),
            ];
            for error in errors {
                assert!(
                    matches!(&error, UpdateError::ReservedName(reserved) if reserved.name == name),
                    "{error}"
                );
                assert_eq!(error.kind(), FailureKind::Other);
            }
        }
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("heads/x")).unwrap(), None);
        assert_eq!(repository.refs().tag(&branch("tags/x")).unwrap(), None);
    }

    #[test]
    fn a_reserved_name_is_refused_before_the_authorizer_is_asked() {
        let (_dir, repository, a) = with_main_and_topic();
        let denied = |result: Result<Entry, UpdateError>| {
            let error = result.unwrap_err();
            assert!(matches!(error, UpdateError::ReservedName(_)), "{error}");
        };
        denied(repository.create_branch(
            &op("branch"),
            &branch("heads/x"),
            a.object_id(),
            &actor(),
            &DenyAll,
        ));
        denied(rename(&repository, "topic", "tags/x", a, &DenyAll));
        denied(repository.create_tag(
            &op("tag"),
            &branch("tags/x"),
            a.object_id(),
            &actor(),
            &DenyAll,
        ));
        // A plain name is still the business of the authorizer.
        let error = create_with(&repository, "plain", a, &DenyAll).unwrap_err();
        assert!(matches!(error, UpdateError::Denied { .. }), "{error}");
    }

    #[test]
    fn update_branch_refuses_a_reserved_name_only_when_it_makes_the_branch() {
        let (_dir, repository, a) = with_main_and_topic();
        let b = store_commit(&repository, "b");
        let error = update(&repository, "heads/x", None, a).unwrap_err();
        assert!(matches!(error, UpdateError::ReservedName(_)), "{error}");
        // A branch of an older repository that has such a name moves, is renamed away, and is
        // deleted: the rule is for new names (ADR-008).
        repository
            .refs
            .update_branch(
                &branch("heads/x"),
                None,
                a,
                repository.objects(),
                &Allowed::granted(),
            )
            .unwrap();
        update(&repository, "heads/x", Some(a), b).unwrap();
        rename(&repository, "heads/x", "plain", b, &AllowAll).unwrap();
        rename(&repository, "plain", "heads/y", b, &AllowAll).unwrap_err();
        repository
            .refs
            .update_branch(
                &branch("tags/old"),
                None,
                a,
                repository.objects(),
                &Allowed::granted(),
            )
            .unwrap();
        delete(&repository, "tags/old", a, &AllowAll).unwrap();
    }

    #[test]
    fn the_configuration_of_the_remotes_is_read_from_the_shared_metadata_directory() {
        use crate::remote::{RemoteAddress, RemoteConfig, RemoteName};
        let (_dir, repository, _) = with_main_and_topic();
        let origin: RemoteName = "origin".parse().unwrap();
        assert!(repository.remotes().unwrap().is_empty());
        assert_eq!(repository.remote(&origin).unwrap(), None);

        let config = RemoteConfig::new(
            RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap(),
            "0123456789abcdef0123456789abcdef".parse().unwrap(),
        );
        let remotes = repository.metadata_dir().join("remotes");
        fs::create_dir(&remotes).unwrap();
        fs::write(remotes.join("origin"), config.encode()).unwrap();
        assert_eq!(repository.remote(&origin).unwrap(), Some(config.clone()));
        assert_eq!(repository.remotes().unwrap(), [(origin.clone(), config)]);

        fs::write(remotes.join("origin"), "stemma-remote 2\n").unwrap();
        let error = repository.remote(&origin).unwrap_err();
        assert!(
            matches!(error, crate::remote::RemoteError::Corrupt { .. }),
            "{error}"
        );
        assert_eq!(error.kind(), FailureKind::Damaged);
    }

    #[test]
    fn a_name_that_only_contains_a_reserved_prefix_is_accepted() {
        let (_dir, repository, a) = with_main_and_topic();
        create(&repository, "feat/heads/x", a).unwrap();
        create(&repository, "headsup", a).unwrap();
        repository
            .create_tag(
                &op("tag"),
                &branch("tags"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
            .unwrap();
    }

    #[test]
    fn a_branch_is_created_without_switching_and_its_entry_names_the_branch_only() {
        let (_dir, repository, a) = with_main_and_topic();
        let head = repository.refs().head().unwrap();
        let entry = create(&repository, "topic", a).unwrap();
        assert_eq!(change_of(&entry).operation().as_str(), "branch");
        assert!(change_of(&entry).head().is_none());
        assert_eq!(
            change_of(&entry).branches(),
            [(branch("topic"), Moved::from_to(None, Some(a)))]
        );
        assert_eq!(repository.refs().branch(&branch("topic")).unwrap(), Some(a));
        assert_eq!(repository.refs().head().unwrap(), head);

        // A branch that exists is stale: it has to be new.
        let before = numbers(&repository);
        let error = create(&repository, "topic", a).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::Stale { expected: None, found: Some(found), .. }) if *found == a),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
    }

    #[test]
    fn deleting_a_branch_writes_one_entry_and_restore_brings_it_back() {
        let (_dir, repository, a) = with_main_and_topic();
        create(&repository, "topic", a).unwrap();

        let entry = delete(&repository, "topic", a, &AllowAll).unwrap();
        assert_eq!(change_of(&entry).operation().as_str(), "branch");
        assert_eq!(
            change_of(&entry).branches(),
            [(branch("topic"), Moved::from_to(Some(a), None))]
        );
        assert_eq!(repository.refs().branch(&branch("topic")).unwrap(), None);

        // The delete has no force flag and no check of merging; `op restore` is the way back.
        repository
            .restore(entry.number(), false, &actor(), &AllowAll)
            .unwrap();
        assert_eq!(repository.refs().branch(&branch("topic")).unwrap(), Some(a));
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
    }

    #[test]
    fn the_branch_of_head_is_not_deleted_and_a_refusal_writes_no_entry() {
        let (_dir, repository, a) = with_main_and_topic();
        let b = store_commit(&repository, "b");
        create(&repository, "topic", a).unwrap();
        let before = numbers(&repository);

        let error = delete(&repository, "main", a, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::HeadBranch { name }) if name.as_str() == "main"),
            "{error}"
        );
        // A stale tip and a missing branch are stale, before the rule about HEAD.
        let error = delete(&repository, "topic", b, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::Stale { found: Some(found), .. }) if *found == a),
            "{error}"
        );
        let error = delete(&repository, "gone", a, &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                UpdateError::Refs(RefError::Stale { found: None, .. })
            ),
            "{error}"
        );
        let error = delete(&repository, "topic", a, &DenyAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Denied { target, .. } if target == "topic"),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
        assert_eq!(repository.refs().branch(&branch("topic")).unwrap(), Some(a));
        assert!(!error.pointer_moved());
    }

    #[test]
    fn a_branch_that_head_names_but_that_has_no_commit_is_stale_and_not_the_branch_of_head() {
        // `init` leaves HEAD on `main` with no commit: there is nothing to delete.
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let error = delete(&repository, "main", a, &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                UpdateError::Refs(RefError::Stale { found: None, .. })
            ),
            "{error}"
        );
    }

    #[test]
    fn a_detached_head_does_not_protect_a_branch() {
        let (_dir, repository, a) = with_main_and_topic();
        repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Detached(a),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        delete(&repository, "main", a, &AllowAll).unwrap();
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
    }

    #[test]
    fn renaming_the_branch_of_head_moves_head_in_the_same_entry() {
        let (_dir, repository, a) = with_main_and_topic();
        let entry = rename(&repository, "main", "trunk", a, &AllowAll).unwrap();
        assert_eq!(change_of(&entry).operation().as_str(), "branch");
        assert_eq!(
            change_of(&entry).head(),
            Some(&Moved::from_to(
                Some(Head::Branch(branch("main"))),
                Some(Head::Branch(branch("trunk")))
            ))
        );
        assert_eq!(
            change_of(&entry).branches(),
            [
                (branch("main"), Moved::from_to(Some(a), None)),
                (branch("trunk"), Moved::from_to(None, Some(a))),
            ]
        );
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("trunk"))
        );
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
        assert_eq!(repository.refs().branch(&branch("trunk")).unwrap(), Some(a));
        assert_eq!(numbers(&repository).len(), 3);

        // The restore puts all three pointers back with one entry of its own.
        repository
            .restore(entry.number(), false, &actor(), &AllowAll)
            .unwrap();
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
        assert_eq!(repository.refs().branch(&branch("trunk")).unwrap(), None);
    }

    #[test]
    fn renaming_another_branch_leaves_head_alone() {
        let (_dir, repository, a) = with_main_and_topic();
        create(&repository, "topic", a).unwrap();
        let entry = rename(&repository, "topic", "feature/x", a, &AllowAll).unwrap();
        assert!(change_of(&entry).head().is_none());
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
        assert_eq!(repository.refs().branch(&branch("topic")).unwrap(), None);
        assert_eq!(
            repository.refs().branch(&branch("feature/x")).unwrap(),
            Some(a)
        );
    }

    #[test]
    fn a_rename_that_cannot_be_made_is_refused_and_writes_no_entry() {
        let (_dir, repository, a) = with_main_and_topic();
        let b = store_commit(&repository, "b");
        create(&repository, "topic", b).unwrap();
        create(&repository, "a/b", a).unwrap();
        let before = numbers(&repository);

        // The new name exists, at any commit; renaming a branch to itself is the same case.
        let error = rename(&repository, "main", "topic", a, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::BranchExists { name, found }) if name.as_str() == "topic" && *found == b),
            "{error}"
        );
        let error = rename(&repository, "main", "main", a, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::BranchExists { .. })),
            "{error}"
        );
        // A stale tip and a missing branch are stale.
        let error = rename(&repository, "main", "x", b, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::Stale { found: Some(found), .. }) if *found == a),
            "{error}"
        );
        let error = rename(&repository, "gone", "x", a, &AllowAll).unwrap_err();
        assert!(
            matches!(
                &error,
                UpdateError::Refs(RefError::Stale { found: None, .. })
            ),
            "{error}"
        );
        // A name in the way of the new one: `a/b` is below the directory `a`, and `topic` is a
        // file where a directory of `topic/y` would go.
        for new in ["a", "topic/y"] {
            let error = rename(&repository, "main", new, a, &AllowAll).unwrap_err();
            assert!(
                matches!(&error, UpdateError::Refs(RefError::Conflict { .. })),
                "{new}: {error}"
            );
        }
        // The authorizer is asked for both names, and either refusal stops the rename.
        let error = rename(&repository, "main", "x", a, &DenyAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Denied { target, .. } if target == "main"),
            "{error}"
        );
        struct DenyNew;
        impl Authorizer for DenyNew {
            fn authorize(&self, _: &Actor, _: &OperationName, target: &str) -> Decision {
                if target == "x" {
                    Decision::Deny
                } else {
                    Decision::Allow
                }
            }
        }
        let error = rename(&repository, "main", "x", a, &DenyNew).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Denied { target, .. } if target == "x"),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
    }

    #[test]
    fn names_in_each_others_way_are_a_conflict_for_a_rename_and_a_delete() {
        let (_dir, repository, a) = with_main_and_topic();
        create(&repository, "a/b", a).unwrap();
        let before = numbers(&repository);
        for (old, new) in [("a/b", "a"), ("main", "a/b/c")] {
            let error = rename(&repository, old, new, a, &AllowAll).unwrap_err();
            assert!(
                matches!(&error, UpdateError::Refs(RefError::Conflict { .. })),
                "{old} to {new}: {error}"
            );
        }
        // `a` is only a directory of branches: there is nothing to delete under that name.
        let error = delete(&repository, "a", a, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::Conflict { .. })),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
    }

    #[test]
    fn an_empty_directory_where_the_new_branch_goes_is_removed_by_a_rename() {
        let (_dir, repository, a) = with_main_and_topic();
        let leftover = repository.metadata_dir().join("refs/heads/trunk");
        fs::create_dir_all(&leftover).unwrap();
        rename(&repository, "main", "trunk", a, &AllowAll).unwrap();
        assert_eq!(repository.refs().branch(&branch("trunk")).unwrap(), Some(a));
    }

    #[test]
    fn a_rename_that_stops_before_the_last_move_keeps_the_commit_under_the_new_name() {
        use crate::fault;
        use crate::oplog::{outcomes, Current, Outcome};
        let (_dir, repository, a) = with_main_and_topic();
        create(&repository, "dir/old", a).unwrap();
        let heads = repository.metadata_dir().join("refs").join("heads");
        // The file of `dir/old` cannot be removed, which is the last of the moves.
        let denied = fault::deny_writes_in(&heads.join("dir"));
        let error = rename(&repository, "dir/old", "new", a, &AllowAll).unwrap_err();
        drop(denied);
        assert!(matches!(&error, UpdateError::PartlyMoved { .. }), "{error}");
        assert!(error.pointer_moved());
        assert_eq!(error.entry().map(Entry::number), Some(4));
        // The new branch exists and the old one is still there: no commit is lost.
        assert_eq!(repository.refs().branch(&branch("new")).unwrap(), Some(a));
        assert_eq!(
            repository.refs().branch(&branch("dir/old")).unwrap(),
            Some(a)
        );

        // The log judges the entry as not taken while the old branch is still there, and as taken
        // once the old branch is gone.
        let judge = |branches: Vec<(BranchName, CommitId)>| {
            let entries = repository.oplog().entries().unwrap();
            let current = Current::new(Head::Branch(branch("main")), branches, true);
            outcomes(&entries[3..], Some(&current))
        };
        let both = vec![
            (branch("main"), a),
            (branch("dir/old"), a),
            (branch("new"), a),
            (branch("topic"), a),
        ];
        assert_eq!(judge(both), [Outcome::NotTaken]);
        let settled = vec![
            (branch("main"), a),
            (branch("new"), a),
            (branch("topic"), a),
        ];
        assert_eq!(judge(settled), [Outcome::Took]);
    }

    #[test]
    fn a_delete_that_cannot_remove_the_file_keeps_the_branch_and_its_entry() {
        use crate::fault;
        let (_dir, repository, a) = with_main_and_topic();
        create(&repository, "dir/old", a).unwrap();
        let heads = repository.metadata_dir().join("refs").join("heads");
        let denied = fault::deny_writes_in(&heads.join("dir"));
        let error = delete(&repository, "dir/old", a, &AllowAll).unwrap_err();
        drop(denied);
        assert!(matches!(&error, UpdateError::MoveFailed { .. }), "{error}");
        assert!(!error.pointer_moved());
        // The entry is written before the file is removed, and the branch is still there.
        assert_eq!(error.entry().map(Entry::number), Some(4));
        assert_eq!(
            repository.refs().branch(&branch("dir/old")).unwrap(),
            Some(a)
        );
    }

    #[test]
    fn a_rename_that_cannot_make_the_new_branch_moves_nothing() {
        use crate::fault;
        let (_dir, repository, a) = with_main_and_topic();
        let heads = repository.metadata_dir().join("refs").join("heads");
        let denied = fault::deny_writes_in(&heads);
        let error = rename(&repository, "main", "trunk", a, &AllowAll).unwrap_err();
        drop(denied);
        assert!(matches!(&error, UpdateError::MoveFailed { .. }), "{error}");
        assert!(!error.pointer_moved());
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
    }

    #[test]
    fn a_refused_operation_writes_no_entry_and_does_not_move() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let before = numbers(&repository);
        fs::write(dir.path().join(".stemma/refs.lock"), "other").unwrap();
        let error = repository
            .update_branch(&op("commit"), &branch("main"), None, a, &actor(), &DenyAll)
            .unwrap_err();
        assert!(
            matches!(&error, UpdateError::Denied { operation, target } if operation == "commit" && target == "main"),
            "{error}"
        );
        assert_eq!(error.to_string(), "not allowed to commit `main`");
        let error = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Branch(branch("x")),
                &actor(),
                &DenyAll,
            )
            .unwrap_err();
        assert!(matches!(error, UpdateError::Denied { .. }), "{error}");
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
        assert_eq!(
            fs::read(dir.path().join(".stemma/refs.lock")).unwrap(),
            b"other",
            "a refusal leaves a foreign lock alone"
        );
    }

    #[test]
    fn a_lost_last_entry_stops_every_operation_before_a_pointer_moves() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let b = store_commit(&repository, "b");
        assert!(update(&repository, "main", None, a).unwrap().is_some());
        // The entry of the move to `a` is lost; the tip file still names it.
        let lost = dir.path().join(".stemma/oplog/000000000002");
        fs::remove_file(&lost).unwrap();
        let head = repository.refs().head().unwrap();

        let error = update(&repository, "main", Some(a), b).unwrap_err();
        assert!(
            matches!(&error, UpdateError::Log(OpLogError::TipAhead { .. })),
            "{error}"
        );
        assert!(error.entry().is_none());
        let moved = repository.set_head(
            &op("checkout"),
            &repository.refs().head().unwrap(),
            &Head::Branch(branch("x")),
            &actor(),
            &AllowAll,
        );

        assert!(matches!(
            moved,
            Err(UpdateError::Log(OpLogError::TipAhead { .. }))
        ));
        // The branch is where the lost entry put it, and no pointer moved on, no entry was added.
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
        assert_eq!(repository.refs().head().unwrap(), head);
        assert_eq!(
            fs::read_dir(dir.path().join(".stemma/oplog"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn a_lock_that_is_held_writes_no_entry_and_moves_nothing() {
        // The lock is taken before the entry is written, so a change that meets a lock leaves no
        // entry that names a move that was never going to be made.
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        fs::write(
            dir.path().join(".stemma").join("refs.lock"),
            b"another writer",
        )
        .unwrap();
        let before = numbers(&repository);
        let error = update(&repository, "main", None, a).unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::Locked { .. })),
            "{error}"
        );
        assert!(error.entry().is_none());
        let error = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Branch(branch("x")),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::Locked { .. })),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
    }

    #[test]
    fn a_move_that_fails_after_the_entry_leaves_the_entry_and_says_so() {
        // The entry comes first: with the directory of the branches refusing new names, the entry
        // is written and the move fails. If the order were the other one, nothing would be written.
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let heads = repository.metadata_dir().join("refs").join("heads");
        let denied = fault::deny_writes_in(&heads);
        let result = update(&repository, "main", None, a);
        drop(denied);
        let error = result.unwrap_err();
        let UpdateError::MoveFailed { entry, source } = &error else {
            panic!("not a failed move: {error}");
        };
        assert_eq!(entry.number(), 2);
        assert!(source.io_error().is_some());
        assert_eq!(error.entry().map(Entry::number), Some(2));
        let message = error.to_string();
        assert!(
            message.contains("entry 2") && message.contains("names a move that did not happen"),
            "{message}"
        );
        assert!(error.io_error().is_some());
        // The entry is in the log and names the move; the branch did not move.
        assert_eq!(numbers(&repository), [1, 2]);
        let read = repository.oplog().read(2).unwrap();
        let [(name, pair)] = read.change().unwrap().branches() else {
            panic!("one branch")
        };
        assert_eq!(name, &branch("main"));
        assert_eq!((pair.before(), pair.after()), (None, Some(&a)));
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
    }

    #[test]
    fn a_tag_that_fails_after_the_entry_leaves_the_entry_and_a_retry_makes_the_tag() {
        use crate::fault;
        use crate::oplog::{outcomes, Current, Outcome};
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let tags = repository.metadata_dir().join("refs").join("tags");
        fs::create_dir_all(&tags).unwrap();
        let denied = fault::deny_writes_in(&tags);
        let tag = || {
            repository.create_tag(
                &op("tag"),
                &branch("v1"),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
        };
        let result = tag();
        drop(denied);
        // The entry is written first; the file is not, and the error carries the entry.
        let error = result.unwrap_err();
        assert!(matches!(&error, UpdateError::MoveFailed { .. }), "{error}");
        assert_eq!(error.entry().map(Entry::number), Some(2));
        assert_eq!(numbers(&repository), [1, 2]);
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), None);

        // The log says that the tag was not made, and a retry makes it with a second entry.
        let judge = |entries: &[Entry]| {
            let current = Current::new(Head::Branch(branch("main")), [], true)
                .with_tags(repository.refs().tags().unwrap());
            outcomes(entries, Some(&current))
        };
        let entries = repository.oplog().entries().unwrap();
        assert_eq!(judge(&entries[1..]), [Outcome::NotTaken]);
        let retry = tag().unwrap();
        assert_eq!(retry.number(), 3);
        assert_eq!(repository.refs().tag(&branch("v1")).unwrap(), Some(a));
        let entries = repository.oplog().entries().unwrap();
        assert_eq!(judge(&entries[1..]), [Outcome::NotTaken, Outcome::Took]);
    }

    #[test]
    fn a_tag_name_in_the_way_is_refused_without_an_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let tag = |name: &str| {
            repository.create_tag(
                &op("tag"),
                &branch(name),
                a.object_id(),
                &actor(),
                &AllowAll,
            )
        };
        tag("release/1").unwrap();
        let before = numbers(&repository);
        let error = tag("release").unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::Conflict { .. })),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().tag(&branch("release")).unwrap(), None);
    }

    #[test]
    fn the_outcomes_of_a_step_that_ran_become_errors_that_carry_the_entry() {
        let entry = || {
            Entry::try_new(
                9,
                Change::try_new(
                    1,
                    actor(),
                    op("commit"),
                    None,
                    None,
                    vec![(
                        branch("main"),
                        Moved::from_to(None, Some(CommitId::new("b3:1d719c9e1d926eb0f33467406bf50911eca1d59f976105abd3eb5ccfaabdeed9".parse().unwrap()))),
                    )],
                )
                .unwrap(),
            )
            .unwrap()
        };
        let disk = || io::Error::other("disk");
        let not_flushed = || RefError::NotFlushed {
            path: PathBuf::from("/x/refs"),
            source: disk(),
        };
        let io_failure = || RefError::Io {
            operation: "write the reference",
            path: PathBuf::from("/x/refs/heads/main"),
            source: disk(),
        };
        type Outcome = Logged<Entry, OpLogError>;
        assert!(matches!(Outcome::Unchanged.into_result(), Ok(None)));
        let moved = Outcome::Moved(entry()).into_result().unwrap().unwrap();
        assert_eq!(moved.number(), 9);
        let failed = Outcome::StepFailed(OpLogError::Full)
            .into_result()
            .unwrap_err();
        assert!(
            matches!(&failed, UpdateError::Log(OpLogError::Full)),
            "{failed}"
        );
        assert!(failed.entry().is_none());
        let move_failed = Outcome::MoveFailed(entry(), io_failure())
            .into_result()
            .unwrap_err();
        assert!(matches!(&move_failed, UpdateError::MoveFailed { .. }));
        assert_eq!(move_failed.entry().map(Entry::number), Some(9));
        assert!(
            move_failed.to_string().contains("did not happen"),
            "{move_failed}"
        );
        let durable = Outcome::NotFlushed(entry(), not_flushed())
            .into_result()
            .unwrap_err();
        assert!(matches!(&durable, UpdateError::NotDurable { .. }));
        assert_eq!(durable.entry().map(Entry::number), Some(9));
        let message = durable.to_string();
        assert!(
            message.contains("was made") && message.contains("must not be repeated"),
            "{message}"
        );
        assert!(durable.io_error().is_some());
        // An entry that is not known to be flushed is in the log, and the pointer did not move.
        let unflushed = UpdateError::Log(OpLogError::NotFlushed {
            entry: Box::new(entry()),
            path: PathBuf::from("/x/oplog"),
            source: disk(),
        });
        assert_eq!(unflushed.entry().map(Entry::number), Some(9));
        assert!(!unflushed.pointer_moved());
        let message = unflushed.to_string();
        assert!(
            message.contains("entry 9")
                && message.contains("pointer did not move")
                && message.contains("repeating the change writes another entry"),
            "{message}"
        );
        assert!(unflushed.io_error().is_some());
        // The answers to the two questions for every outcome.
        assert!(durable.pointer_moved() && !move_failed.pointer_moved() && !failed.pointer_moved());
        // Any other error of the log means that no entry was written.
        assert!(UpdateError::Log(OpLogError::Full).entry().is_none());
        assert!(UpdateError::Log(OpLogError::EntryTooLarge { size: 70_000 })
            .entry()
            .is_none());
        assert!(UpdateError::Denied {
            operation: "x".into(),
            target: "y".into()
        }
        .entry()
        .is_none());
    }

    #[test]
    fn a_name_that_is_in_the_way_is_a_conflict_before_any_entry_is_written() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let (a, b) = (
            store_commit(&repository, "a"),
            store_commit(&repository, "b"),
        );
        update(&repository, "main", None, a).unwrap();
        update(&repository, "x/y", None, a).unwrap();
        let before = numbers(&repository);
        // `main` is a branch, so `main/z` cannot be one; `x/y` is a branch, so `x` cannot be.
        for name in ["main/z", "x"] {
            let error = update(&repository, name, None, b).unwrap_err();
            assert!(
                matches!(&error, UpdateError::Refs(RefError::Conflict { .. })),
                "{name}: {error}"
            );
            assert!(error.entry().is_none(), "{name}");
        }
        assert_eq!(numbers(&repository), before);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), Some(a));
        assert_eq!(repository.refs().branches().unwrap().len(), 2);
    }

    #[test]
    fn head_changes_are_chained_the_old_value_is_the_previous_new_value() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let names: Vec<BranchName> = (0..6).map(|n| branch(&format!("b{n}"))).collect();
        let barrier = std::sync::Barrier::new(names.len());
        let entries: Vec<Entry> = std::thread::scope(|scope| {
            let handles: Vec<_> = names
                .iter()
                .map(|name| {
                    let (repository, barrier) = (&repository, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        // A deadline and not a count of tries: how long a writer waits depends on
                        // the load of the machine, since each holder of the lock flushes to disk.
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(60);
                        while std::time::Instant::now() < deadline {
                            match repository.set_head(
                                &op("checkout"),
                                &repository.refs().head().unwrap(),
                                &Head::Branch(name.clone()),
                                &actor(),
                                &AllowAll,
                            ) {
                                Ok(entry) => return entry.expect("every value is new"),
                                // Another writer holds the lock, or finished a change between the
                                // read of HEAD and the lock: read again and try again.
                                Err(UpdateError::Refs(
                                    RefError::Locked { .. } | RefError::StaleHead { .. },
                                )) => {
                                    std::thread::yield_now();
                                }
                                Err(error) => panic!("{error}"),
                            }
                        }
                        panic!("the lock was never free: a lock file may have leaked");
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // Entry 1 is `init`; the others came in the order of their numbers, and each one names as its
        // old value what the one before it set. The log does not lie about its own history.
        let mut entries = entries;
        entries.sort_by_key(Entry::number);
        assert_eq!(
            entries.iter().map(Entry::number).collect::<Vec<_>>(),
            (2..=7).collect::<Vec<_>>()
        );
        let mut previous = Head::Branch(branch("main"));
        for entry in &entries {
            let head = entry.change().unwrap().head().unwrap();
            assert_eq!(head.before(), Some(&previous), "entry {}", entry.number());
            previous = head.after().unwrap().clone();
        }
        assert_eq!(repository.refs().head().unwrap(), previous);
        assert_eq!(numbers(&repository), (1..=7).collect::<Vec<_>>());
    }

    #[test]
    fn a_damaged_head_is_an_error_and_is_not_replaced() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let head = dir.path().join(".stemma").join("HEAD");
        fs::write(&head, b"not a head\n").unwrap();
        let before = numbers(&repository);
        let error = repository
            .set_head(
                &op("checkout"),
                &Head::Branch(branch("main")),
                &Head::Branch(branch("x")),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(&error, UpdateError::Refs(RefError::Corrupt { .. })),
            "{error}"
        );
        assert_eq!(fs::read(&head).unwrap(), b"not a head\n");
        assert_eq!(numbers(&repository), before);
    }

    #[test]
    fn a_pointer_does_not_move_if_the_entry_cannot_be_written() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let log = dir.path().join(".stemma").join("oplog");
        fs::remove_dir_all(&log).unwrap();
        fs::write(&log, b"not a directory").unwrap();
        let error = update(&repository, "main", None, a).unwrap_err();
        assert!(
            matches!(error, UpdateError::Log(OpLogError::Io { .. })),
            "{error}"
        );
        assert!(error.io_error().is_some());
        assert!(error.entry().is_none() && !error.pointer_moved());
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
        let error = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Branch(branch("x")),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(matches!(error, UpdateError::Log(_)), "{error}");
        assert_eq!(
            repository.refs().head().unwrap(),
            Head::Branch(branch("main"))
        );
    }

    #[test]
    fn head_is_recorded_with_the_value_it_had() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let to_branch = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Branch(branch("dev")),
                &actor(),
                &AllowAll,
            )
            .unwrap()
            .unwrap();
        let detached = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Detached(a),
                &actor(),
                &AllowAll,
            )
            .unwrap()
            .unwrap();
        assert_eq!(repository.refs().head().unwrap(), Head::Detached(a));
        let first = to_branch.change().unwrap().head().unwrap();
        assert_eq!(first.before(), Some(&Head::Branch(branch("main"))));
        assert_eq!(first.after(), Some(&Head::Branch(branch("dev"))));
        let second = detached.change().unwrap().head().unwrap();
        assert_eq!(second.before(), Some(&Head::Branch(branch("dev"))));
        assert_eq!(second.after(), Some(&Head::Detached(a)));
        // The commit that HEAD named is a root of the log.
        assert!(detached.change().unwrap().commits().contains(&a));
    }

    #[test]
    fn a_head_that_is_unchanged_or_names_a_missing_commit_writes_no_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let before = numbers(&repository);
        let same = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Branch(branch("main")),
                &actor(),
                &AllowAll,
            )
            .unwrap();
        assert_eq!(same, None);
        let elsewhere = TempDir::new();
        let foreign = store_commit(&init(elsewhere.path()).unwrap(), "x");
        let error = repository
            .set_head(
                &op("checkout"),
                &repository.refs().head().unwrap(),
                &Head::Detached(foreign),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(error, UpdateError::Refs(RefError::MissingCommit(_))),
            "{error}"
        );
        assert_eq!(numbers(&repository), before);
    }

    #[test]
    fn set_head_from_a_value_that_is_not_the_current_one_changes_nothing_and_logs_nothing() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let a = store_commit(&repository, "a");
        let seen = repository.refs().head().unwrap();
        repository
            .set_head(
                &op("checkout"),
                &seen,
                &Head::Detached(a),
                &actor(),
                &AllowAll,
            )
            .unwrap()
            .unwrap();
        let before = numbers(&repository);
        // A second caller still holds `seen`: its change must not replace the first one.
        let error = repository
            .set_head(
                &op("checkout"),
                &seen,
                &Head::Branch(branch("x")),
                &actor(),
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(
                &error,
                UpdateError::Refs(RefError::StaleHead { expected, found })
                    if expected == &seen && found == &Head::Detached(a)
            ),
            "{error}"
        );
        assert_eq!(repository.refs().head().unwrap(), Head::Detached(a));
        assert_eq!(numbers(&repository), before);
    }

    #[test]
    fn the_references_can_be_read_through_the_view() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let (a, b) = (
            store_commit(&repository, "a"),
            store_commit(&repository, "b"),
        );
        update(&repository, "main", None, a).unwrap();
        update(&repository, "dev", None, b).unwrap();
        let view = repository.refs();
        assert_eq!(view.head().unwrap(), Head::Branch(branch("main")));
        assert_eq!(view.branch(&branch("dev")).unwrap(), Some(b));
        assert_eq!(
            view.branches().unwrap(),
            [(branch("dev"), b), (branch("main"), a)]
        );
        assert_eq!(view.resolve_head().unwrap(), Some(a));
    }

    #[test]
    fn concurrent_updates_of_one_branch_leave_one_winner_and_one_entry() {
        let dir = TempDir::new();
        let repository = init(dir.path()).unwrap();
        let commits: Vec<CommitId> = (0..6)
            .map(|n| store_commit(&repository, &format!("c{n}")))
            .collect();
        let barrier = std::sync::Barrier::new(commits.len());
        let results: Vec<Result<Option<Entry>, UpdateError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = commits
                .iter()
                .map(|&commit| {
                    let (repository, barrier) = (&repository, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        update(repository, "main", None, commit)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let winners: Vec<&Entry> = results
            .iter()
            .filter_map(|r| r.as_ref().ok().and_then(Option::as_ref))
            .collect();
        assert_eq!(winners.len(), 1, "{results:?}");
        for error in results.iter().filter_map(|r| r.as_ref().err()) {
            assert!(
                matches!(
                    error,
                    UpdateError::Refs(RefError::Stale { .. } | RefError::Locked { .. })
                ),
                "{error}"
            );
            // A loser leaves no entry: the lock is held from the check to the move.
            assert!(error.entry().is_none(), "{error}");
        }
        // The log holds `init` and the one move, no entry for a try that lost.
        assert_eq!(numbers(&repository), [1, 2]);
        let moved = repository.refs().branch(&branch("main")).unwrap().unwrap();
        let entry = repository.oplog().read(2).unwrap();
        assert_eq!(&entry, winners[0]);
        assert_eq!(
            entry.change().unwrap().branches()[0].1.after(),
            Some(&moved)
        );
        assert!(commits.contains(&moved));
    }

    #[test]
    fn a_repository_of_the_format_before_the_log_is_refused() {
        let dir = TempDir::new();
        init(dir.path()).unwrap();
        set_format(dir.path(), "stemma-repository 1\n");
        let error = Repository::open(dir.path()).unwrap_err();
        assert!(
            matches!(&error, OpenError::UnsupportedFormat { found, .. } if found == "1"),
            "{error}"
        );
    }

    #[test]
    fn an_error_of_the_log_during_init_is_reported_and_leaves_nothing() {
        let dir = TempDir::new();
        let staging = dir.path().join("staging");
        fs::create_dir(&staging).unwrap();
        // `oplog` is a file, so the directory cannot be made.
        fs::write(staging.join("oplog"), b"x").unwrap();
        let error = install(
            &staging,
            &dir.path().join(".stemma"),
            &InitOptions::default(),
            &actor(),
            &Allowed::granted(),
        )
        .unwrap_err();
        assert!(!staging.exists());
        assert!(!dir.path().join(".stemma").exists());
        assert!(
            error.to_string().contains("oplog") || error.io_error().is_some(),
            "{error}"
        );
        // The message of a failed entry names the log.
        let log = InitError::Log(OpLogError::Entry(EntryError::NoChange));
        assert!(
            log.to_string().contains("first entry of the operation log"),
            "{log}"
        );
        assert!(log.io_error().is_none() && log.source().is_none());
    }

    #[test]
    fn the_constants_that_init_relies_on_are_valid() {
        assert_eq!(OperationName::try_new("init").unwrap().as_str(), "init");
        assert_eq!(InitOptions::default().initial_branch().as_str(), "main");
    }

    #[test]
    fn an_actor_that_is_too_long_for_an_entry_is_refused_and_nothing_is_created() {
        // The reader refuses an entry above its limit, so the writer must refuse it first, or a
        // log would hold an entry that nobody can read.
        let dir = TempDir::new();
        let path = dir.path().join("new");
        let actor = Actor::human("a".repeat(70_000)).unwrap();
        let error =
            Repository::init(&path, &InitOptions::default(), &actor, &AllowAll).unwrap_err();
        assert!(
            matches!(&error, InitError::Log(OpLogError::EntryTooLarge { .. })),
            "{error}"
        );
        assert!(!path.join(".stemma").exists());
        assert_eq!(names(&path), Vec::<String>::new());
        // The same for a move of an existing repository: no entry, and the pointer stays.
        let repository = init(&dir.path().join("ok")).unwrap();
        let a = store_commit(&repository, "a");
        let error = repository
            .update_branch(&op("commit"), &branch("main"), None, a, &actor, &AllowAll)
            .unwrap_err();
        assert!(
            matches!(&error, UpdateError::Log(OpLogError::EntryTooLarge { .. })),
            "{error}"
        );
        assert!(error.entry().is_none() && !error.pointer_moved());
        assert_eq!(numbers(&repository), [1]);
        assert_eq!(repository.refs().branch(&branch("main")).unwrap(), None);
        assert!(repository.oplog().entries().is_ok());
    }
}
