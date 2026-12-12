//! The anchors of the operation log in a clone (ADR-026, STEMMA-300): the ID of the log, the
//! anchor that the clone signs, the last confirmation that it keeps, `op verify` against the
//! anchors that a hub holds, and the register as it counts in this log.
//!
//! Two files of the metadata directory belong to it (ADR-009, version 19 of the format):
//!
//! ```text
//! <root>/log-id               the ID of the log: `stemma-log-id 1` and 32 hex digits
//! <root>/anchors/<remote>     the last confirmation of the hub of a remote, as the hub sent it
//! ```
//!
//! `init` and `clone` write the ID; a repository from before gets it when it is first needed
//! ([`Repository::log_id`]). The confirmation is kept per remote, as each hub confirms the
//! anchors that it holds, and it is a held anchor in the state `confirmed`, which carries the
//! signature of the hub, so the file checks itself.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{raise_format, Repository, FORMAT_VERSION};
use crate::fault;
use crate::object::CommitId;
use crate::oplog::{Entry, EntryHash, OpLogError, Record, StubKind};
use crate::protocol::anchor::{Anchor, AnchorPayload, HeldAnchor, LogId, Point};
use crate::protocol::record::{HubAddress, HubKeys, SealError};
use crate::protocol::ParseError;
use crate::protocol::{FormerKeys, RefList};
use crate::refs::RefError;
use crate::register::{Identity, KeyEntry, KeyState, Register};
use crate::remote::{HubKeyError, RemoteError, RemoteName, RemoteRefName};
use crate::repository::FETCH;
use crate::signature::Signer;
use crate::store::{flush_directory, unique_temp_name, StoreError};

/// The name of the file of the ID of the log, in the metadata directory that every worktree
/// shares.
pub(super) const LOG_ID_FILE: &str = "log-id";

/// The first line of the file of the ID of the log.
const LOG_ID_HEADER: &str = "stemma-log-id 1";

/// The directory of the metadata directory that holds the last confirmation per remote.
const ANCHORS_DIR: &str = "anchors";

/// The longest file of a confirmation that is read. A held anchor is far below it.
const MAX_CONFIRMATION_LEN: u64 = 64 * 1024;

/// The first version of the format that knows the file `log-id` (ADR-009).
pub(super) const LOG_ID_SINCE: u32 = 19;

/// The content of the file of the ID of the log.
pub(super) fn log_id_content(log: LogId) -> String {
    format!("{LOG_ID_HEADER}\n{log}\n")
}

/// Reads the content of the file of the ID of the log, and nothing but what
/// [`log_id_content`] writes.
fn parse_log_id(bytes: &[u8]) -> Option<LogId> {
    let text = std::str::from_utf8(bytes).ok()?;
    let rest = text.strip_prefix(LOG_ID_HEADER)?.strip_prefix('\n')?;
    let id = rest.strip_suffix('\n')?;
    let log: LogId = id.parse().ok()?;
    (log_id_content(log) == text).then_some(log)
}

/// What [`Repository::verify_anchors`] found: the anchors of this log that the hub confirmed and
/// that the log still holds, and the contradicting anchors, which the hub keeps as evidence and
/// which every reader of the repository sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorCheck {
    /// How many confirmed anchors the log holds.
    pub confirmed: usize,
    /// The entry of the last confirmed anchor, or `None` if the hub confirmed none.
    pub last: Option<Point>,
    /// The anchors of this log that the hub holds as contradicting: a log of this ID that sent
    /// another hash for a number, or a smaller number, such as a restored backup. They block
    /// nothing; they are shown.
    pub contradictions: Vec<HeldAnchor>,
}

/// What is wrong with the log against an anchor of a hub, or with a held anchor itself.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnchorFinding {
    /// The log ends before the entry of a confirmed anchor: its tail was cut. Carries the entry
    /// and the number of the last entry of the log.
    Cut {
        /// The entry of the anchor.
        anchor: Point,
        /// The number of the last entry of the log, or `None` for an empty log.
        last: Option<u64>,
    },
    /// The entry of a confirmed anchor has another hash, or is outside the hash chain: the log
    /// was rewritten. A stub keeps the hash of the entry that it replaces, so a purge is no
    /// rewrite. Carries the entry and the hash found.
    Rewritten {
        /// The entry of the anchor.
        anchor: Point,
        /// The hash of the entry in the log, or `None` for an entry outside the chain.
        found: Option<EntryHash>,
    },
    /// A held anchor is signed neither by the pinned key of the hub nor by a former key of the
    /// hub while it signed ([`HubKeys::held`]). Carries its position, from 1.
    HubKey {
        /// The position of the held anchor.
        position: usize,
    },
    /// A held anchor names another log or another repository. Carries its position, from 1.
    Other {
        /// The position of the held anchor.
        position: usize,
    },
    /// A held anchor does not carry the running number of its position in the list: the list
    /// misses an anchor or holds one twice. Carries the position, from 1.
    Order {
        /// The position of the held anchor.
        position: usize,
    },
    /// The list does not hold the confirmation that the clone keeps for the remote, at its
    /// number: a confirmed anchor was left out. Carries the entry of the kept confirmation.
    Withheld {
        /// The entry of the kept confirmation.
        kept: Point,
    },
}

impl fmt::Display for AnchorFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cut { anchor, last } => match last {
                Some(last) => write!(
                    f,
                    "the hub confirmed entry {} with the hash {}, and the log ends at entry \
                     {last}: its tail was cut",
                    anchor.number, anchor.hash
                ),
                None => write!(
                    f,
                    "the hub confirmed entry {} with the hash {}, and the log is empty",
                    anchor.number, anchor.hash
                ),
            },
            Self::Rewritten { anchor, found } => match found {
                Some(found) => write!(
                    f,
                    "the hub confirmed entry {} with the hash {}, and the entry has the hash \
                     {found}: the log was rewritten",
                    anchor.number, anchor.hash
                ),
                None => write!(
                    f,
                    "the hub confirmed entry {} with the hash {}, and the entry is outside the \
                     hash chain: the log was rewritten",
                    anchor.number, anchor.hash
                ),
            },
            Self::HubKey { position } => write!(
                f,
                "held anchor {position} is not signed by the pinned key of the hub"
            ),
            Self::Other { position } => write!(
                f,
                "held anchor {position} names another log or another repository"
            ),
            Self::Order { position } => write!(
                f,
                "held anchor {position} does not carry the number {position}: the list misses \
                 an anchor or holds one twice"
            ),
            Self::Withheld { kept } => write!(
                f,
                "the list does not hold the kept confirmation of entry {} with the hash {}",
                kept.number, kept.hash
            ),
        }
    }
}

impl Error for AnchorFinding {}

/// Why an operation on the anchors of the log of a clone failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum LogAnchorError {
    /// The repository is bare, or the lock of the references is held or fails.
    Refs(Box<RefError>),
    /// The log cannot be read, or its chain does not hold.
    OpLog(Box<OpLogError>),
    /// A file of the anchors cannot be read or written.
    Io {
        /// What was tried.
        operation: &'static str,
        /// The path.
        path: PathBuf,
        /// The error of the operating system.
        source: io::Error,
    },
    /// The repository could not be moved to the format that knows the ID of the log.
    Format(Box<StoreError>),
    /// The file of the ID of the log is not in canonical form.
    LogIdDamaged {
        /// The path of the file.
        path: PathBuf,
    },
    /// The file of the ID of the log is missing in a repository of version 19 or later, whose
    /// rise wrote it: it was removed.
    LogIdMissing {
        /// The path of the file.
        path: PathBuf,
    },
    /// The file of the last confirmation of a remote is not a held anchor.
    ConfirmationDamaged {
        /// The path of the file.
        path: PathBuf,
        /// What the reader reported.
        error: Box<ParseError>,
    },
    /// The configuration of a remote cannot be read.
    Remote(Box<RemoteError>),
    /// There is no remote of that name.
    NoRemote(RemoteName),
    /// The configuration of the remote holds no key of the hub, so no confirmation can be
    /// checked.
    HubKey(HubKeyError),
    /// The log has no entry in the hash chain, so there is nothing to anchor. Entries of
    /// versions 1 and 2 of the log stay uncovered by an anchor (ADR-026).
    Unchained,
    /// The log does not hold the entry of the last confirmation with its hash: found before the
    /// anchor is signed, so a local accident is found locally. Carries what is wrong.
    Diverged(AnchorFinding),
    /// The anchor could not be signed.
    Seal(Box<SealError>),
    /// A confirmation is refused: it is a contradicting anchor, it is not signed by the pinned
    /// key, it names another log or repository, or its entry is not in this log as it stands.
    Confirmation(AnchorFinding),
    /// The anchor is in the state `contradicts`, which confirms nothing.
    NotConfirmed,
    /// The confirmation names an earlier entry than the one that is kept: the kept number only
    /// grows.
    Older {
        /// The entry of the kept confirmation.
        kept: Point,
        /// The entry of the offered one.
        offered: Point,
    },
    /// The register of a commit that a `fetch` entry brought cannot be read.
    Register(Box<crate::register::ModeError>),
}

impl fmt::Display for LogAnchorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refs(error) => error.fmt(f),
            Self::OpLog(error) => error.fmt(f),
            Self::Io {
                operation,
                path,
                source,
            } => write!(f, "cannot {operation} {}: {source}", path.display()),
            Self::Format(error) => error.fmt(f),
            Self::LogIdDamaged { path } => write!(
                f,
                "{} is not `{LOG_ID_HEADER}` and the ID of the log",
                path.display()
            ),
            Self::LogIdMissing { path } => write!(
                f,
                "{} is missing; a repository of format {LOG_ID_SINCE} or later always has it, so \
                 it was removed",
                path.display()
            ),
            Self::ConfirmationDamaged { path, error } => {
                write!(f, "{} is not a held anchor: {error}", path.display())
            }
            Self::Remote(error) => error.fmt(f),
            Self::NoRemote(name) => write!(f, "there is no remote `{name}`"),
            Self::HubKey(error) => error.fmt(f),
            Self::Unchained => f.write_str(
                "no entry of the log is in the hash chain yet, so there is no anchor; the next \
                 entry starts it",
            ),
            Self::Diverged(finding) => write!(
                f,
                "the log does not agree with its last confirmed anchor, so no anchor is sent: \
                 {finding}"
            ),
            Self::Seal(error) => write!(f, "cannot sign the anchor: {error}"),
            Self::Confirmation(finding) => write!(f, "the confirmation is refused: {finding}"),
            Self::NotConfirmed => f.write_str(
                "the anchor is held as contradicting the log on the hub, which confirms nothing",
            ),
            Self::Older { kept, offered } => write!(
                f,
                "the confirmation names entry {}, before entry {} of the kept one",
                offered.number, kept.number
            ),
            Self::Register(error) => write!(
                f,
                "cannot read the register of a commit that a fetch brought: {error}"
            ),
        }
    }
}

// Each message is or includes the message of its cause.
impl Error for LogAnchorError {}

impl From<RefError> for LogAnchorError {
    fn from(error: RefError) -> Self {
        Self::Refs(Box::new(error))
    }
}

impl From<OpLogError> for LogAnchorError {
    fn from(error: OpLogError) -> Self {
        Self::OpLog(Box::new(error))
    }
}

impl From<RemoteError> for LogAnchorError {
    fn from(error: RemoteError) -> Self {
        Self::Remote(Box::new(error))
    }
}

fn io_error(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> LogAnchorError {
    let path = path.to_path_buf();
    move |source| LogAnchorError::Io {
        operation,
        path,
        source,
    }
}

/// Reads a small file, or `None` if there is none. A file over the limit is read to one byte
/// past it, which no reader takes, so it is reported as damage by the reader and not as a failure
/// to read.
fn read_small(path: &Path, operation: &'static str) -> Result<Option<Vec<u8>>, LogAnchorError> {
    let file = match fault::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(operation, path)(error)),
    };
    let mut bytes = Vec::new();
    io::Read::read_to_end(
        &mut io::Read::take(file, MAX_CONFIRMATION_LEN + 1),
        &mut bytes,
    )
    .map_err(io_error(operation, path))?;
    Ok(Some(bytes))
}

/// Writes `bytes` as the file `name` of `dir`: into a temporary file of `scratch`, flushed, and
/// renamed into place, and the directory is flushed, so a reader sees the old or the new file.
fn write_atomic(
    dir: &Path,
    scratch: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), LogAnchorError> {
    for made in [scratch, dir] {
        match fault::create_dir(made) {
            Ok(()) => {
                let parent = made.parent().unwrap_or(made);
                flush_directory(parent).map_err(io_error("flush the directory", parent))?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("make the directory", made)(error)),
        }
    }
    let temp = scratch.join(unique_temp_name());
    let written = (|| {
        let mut file = fault::create_new(&temp)?;
        io::Write::write_all(&mut file, bytes)?;
        file.sync_all()
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(io_error("write the temporary file", &temp)(error));
    }
    let path = dir.join(name);
    if let Err(error) = fault::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(io_error("move the file into place at", &path)(error));
    }
    flush_directory(dir).map_err(io_error("flush the directory", dir))
}

/// Checks that `entries` hold the entry of `point` with its hash.
fn holds(entries: &[Entry], point: Point) -> Result<(), AnchorFinding> {
    let last = entries.last().map(Entry::number);
    let Some(entry) = entries.iter().find(|entry| entry.number() == point.number) else {
        return Err(AnchorFinding::Cut {
            anchor: point,
            last,
        });
    };
    match entry.hash() {
        Some(hash) if hash == point.hash => Ok(()),
        found => Err(AnchorFinding::Rewritten {
            anchor: point,
            found,
        }),
    }
}

/// Checks the anchors of the log `log` that a hub holds against `entries` (ADR-026): every held
/// anchor names the log and the repository and is held by a key of `keys`, and every confirmed
/// one names an entry that the log holds with that hash.
fn check_anchors(
    entries: &[Entry],
    log: LogId,
    repository: crate::protocol::RepositoryId,
    keys: &HubKeys,
    held: &[HeldAnchor],
) -> Result<AnchorCheck, AnchorFinding> {
    let mut check = AnchorCheck {
        confirmed: 0,
        last: None,
        contradictions: Vec::new(),
    };
    for (index, anchor) in held.iter().enumerate() {
        let position = index + 1;
        if !keys.held(anchor) {
            return Err(AnchorFinding::HubKey { position });
        }
        if anchor.log() != log || anchor.anchor().payload().repository() != repository {
            return Err(AnchorFinding::Other { position });
        }
        if anchor.is_confirmed() {
            holds(entries, anchor.tip())?;
            check.confirmed += 1;
            if check
                .last
                .is_none_or(|last| last.number < anchor.tip().number)
            {
                check.last = Some(anchor.tip());
            }
        } else {
            check.contradictions.push(anchor.clone());
        }
    }
    Ok(check)
}

/// The keys of the hub of `config` (ADR-026): the pinned key with the former keys of `list`, which
/// must name the pinned key as its current one, or the pinned key alone without a list.
fn hub_keys(
    config: &crate::remote::RemoteConfig,
    list: Option<&RefList>,
) -> Result<HubKeys, LogAnchorError> {
    match list {
        Some(list) => config.hub_keys(list),
        None => config.pinned_key().map(|key| {
            HubKeys::try_new(key.clone(), FormerKeys::none())
                .expect("no former key needs a signature")
        }),
    }
    .map_err(LogAnchorError::HubKey)
}

impl Repository {
    /// The path of a file of the metadata directory that every worktree shares.
    fn shared_path(&self, name: &str) -> PathBuf {
        self.shared.join(name)
    }

    /// The ID of the operation log (ADR-026): read from the file `log-id`, which `init` and
    /// `clone` write. A repository from before gets its ID when it is first needed: under the
    /// lock of the references the file is read again, and the repository moves to version 19,
    /// whose rise writes a random ID before the file `format` names 19 (ADR-009). From version
    /// 19 on a missing file is damage. Every worktree shares the log and so its ID.
    ///
    /// # Errors
    ///
    /// [`LogAnchorError::LogIdDamaged`] for a file that is not in canonical form,
    /// [`LogAnchorError::LogIdMissing`] for one that is missing in a repository of version 19 or
    /// later,
    /// [`LogAnchorError::Refs`] for the lock, [`LogAnchorError::Format`] if the format cannot
    /// be raised, and [`LogAnchorError::Io`] if the file cannot be read or written or the
    /// random source fails.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn log_id(&self) -> Result<LogId, LogAnchorError> {
        self.require_oplog("read the ID of the log")?;
        if let Some(log) = self.read_log_id()? {
            return Ok(log);
        }
        let _lock = self.refs_store().lock_held()?;
        if let Some(log) = self.read_log_id()? {
            return Ok(log);
        }
        // From version 19 on every repository has the file: the rise to 19 writes it
        // (`raise_format`). A file that is missing then was removed, which would give the log
        // another identity without a word.
        let path = self.shared_path(LOG_ID_FILE);
        if knows_log_id(&self.shared) {
            return Err(LogAnchorError::LogIdMissing { path });
        }
        raise_format(&self.shared, FORMAT_VERSION)
            .map_err(|error| LogAnchorError::Format(Box::new(error)))?;
        self.read_log_id()?
            .ok_or(LogAnchorError::LogIdDamaged { path })
    }

    /// The ID of the log if the file names one, without making one.
    fn read_log_id(&self) -> Result<Option<LogId>, LogAnchorError> {
        let path = self.shared_path(LOG_ID_FILE);
        match read_small(&path, "read the ID of the log in")? {
            None => Ok(None),
            Some(bytes) => parse_log_id(&bytes)
                .map(Some)
                .ok_or(LogAnchorError::LogIdDamaged { path }),
        }
    }

    /// The last confirmation of the hub of `remote` that the clone keeps, or `None` before the
    /// first one. It is checked against the pinned key when it is kept, and its own signatures
    /// when it is read.
    ///
    /// # Errors
    ///
    /// [`LogAnchorError::Io`] if the file cannot be read, and
    /// [`LogAnchorError::ConfirmationDamaged`] if it is not a held anchor.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn last_confirmation(
        &self,
        remote: &RemoteName,
    ) -> Result<Option<HeldAnchor>, LogAnchorError> {
        self.require_oplog("read the last confirmation of an anchor")?;
        let path = self.shared.join(ANCHORS_DIR).join(remote.as_str());
        match read_small(&path, "read the confirmation in")? {
            None => Ok(None),
            Some(bytes) => HeldAnchor::parse(&bytes).map(Some).map_err(|error| {
                LogAnchorError::ConfirmationDamaged {
                    path,
                    error: Box::new(error),
                }
            }),
        }
    }

    /// The anchor of the last entry of the log for the hub of `remote` (ADR-026), signed by
    /// `signer`, the key of the actor. `hub` is the address under which the hub is called, which
    /// the anchor binds, as a ref update does.
    ///
    /// Before it signs, the log is checked against the last confirmation that the clone keeps
    /// for the remote: the log must still hold that entry with its hash, so an accident (a
    /// restored backup, a cut tail) is found here and not sent. The anchor names that
    /// confirmation, so the hub holds it as evidence beside the new tip.
    ///
    /// # Errors
    ///
    /// [`LogAnchorError::NoRemote`] and [`LogAnchorError::Remote`] for the configuration, the
    /// errors of [`log_id`](Self::log_id) and of
    /// [`last_confirmation`](Self::last_confirmation), [`LogAnchorError::OpLog`] if the log or
    /// its chain cannot be read, [`LogAnchorError::Unchained`] if its last entry is outside the
    /// chain, [`LogAnchorError::Diverged`] if it does not hold the last confirmation,
    /// [`LogAnchorError::HubKey`] and [`LogAnchorError::Confirmation`] if the kept confirmation
    /// is not one of a key of the hub, this log, and the repository of the remote, and
    /// [`LogAnchorError::Seal`] if the signer fails.
    ///
    /// `list` is a list of references that the hub just sent, for its former keys
    /// ([`RemoteConfig::hub_keys`](crate::remote::RemoteConfig::hub_keys)): a confirmation kept
    /// before the hub changed its key is checked against the key it had then. Without a list
    /// the kept confirmation must be one of the pinned key.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn anchor(
        &self,
        remote: &RemoteName,
        hub: HubAddress,
        signer: &dyn Signer,
        list: Option<&RefList>,
    ) -> Result<Anchor, LogAnchorError> {
        self.require_oplog("anchor the log")?;
        let config = self
            .remote(remote)?
            .ok_or_else(|| LogAnchorError::NoRemote(remote.clone()))?;
        let log = self.log_id()?;
        let entries = self.oplog().verify()?;
        let last = entries.last().ok_or(LogAnchorError::Unchained)?;
        let tip = Point {
            number: last.number(),
            hash: last.hash().ok_or(LogAnchorError::Unchained)?,
        };
        let confirmed = match self.last_confirmation(remote)? {
            Some(kept) => {
                // The kept file is checked again as when it was kept: a file of another hub,
                // log, or repository confirms nothing here.
                let keys = hub_keys(&config, list)?;
                let kept_one = std::slice::from_ref(&kept);
                match check_anchors(&entries, log, config.repository, &keys, kept_one) {
                    Ok(_) => {}
                    Err(
                        finding @ (AnchorFinding::Cut { .. } | AnchorFinding::Rewritten { .. }),
                    ) => {
                        return Err(LogAnchorError::Diverged(finding));
                    }
                    Err(finding) => return Err(LogAnchorError::Confirmation(finding)),
                }
                Some(kept.tip())
            }
            None => None,
        };
        let key = signer
            .public_key()
            .map_err(|error| LogAnchorError::Seal(Box::new(SealError::Sign(error))))?;
        let payload = AnchorPayload::try_new(hub, config.repository, log, tip, confirmed, key)
            .expect("the log holds the confirmed entry, so it lies at or before the tip");
        payload
            .sign(signer)
            .map_err(|error| LogAnchorError::Seal(Box::new(error)))
    }

    /// Keeps `held`, the confirmation that the hub of `remote` answered to an anchor, as the last
    /// confirmation of the remote (ADR-026). It is checked first: it is confirmed, signed by the
    /// pinned key of the hub, names this log and the repository of the remote, its entry is in
    /// the log with its hash, and it names no earlier entry than the kept one. Under the lock of
    /// the references the repository moves to the format that knows the file (ADR-009), and the
    /// file `anchors/<remote>` is replaced as a whole.
    ///
    /// # Errors
    ///
    /// [`LogAnchorError::NotConfirmed`] for a contradicting anchor,
    /// [`LogAnchorError::HubKey`] if the remote has no pinned key,
    /// [`LogAnchorError::Confirmation`] for another key, log, or repository, or an entry that
    /// the log does not hold, [`LogAnchorError::Older`], the errors of the configuration, the
    /// log, and its ID, and [`LogAnchorError::Refs`], [`LogAnchorError::Format`], and
    /// [`LogAnchorError::Io`] for the write.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn keep_confirmation(
        &self,
        remote: &RemoteName,
        held: &HeldAnchor,
    ) -> Result<(), LogAnchorError> {
        self.require_oplog("keep the confirmation of an anchor")?;
        if !held.is_confirmed() {
            return Err(LogAnchorError::NotConfirmed);
        }
        let config = self
            .remote(remote)?
            .ok_or_else(|| LogAnchorError::NoRemote(remote.clone()))?;
        // A confirmation that the hub answers now is one of its current key.
        let keys = hub_keys(&config, None)?;
        let log = self.log_id()?;
        let entries = self.oplog().verify()?;
        check_anchors(
            &entries,
            log,
            config.repository,
            &keys,
            std::slice::from_ref(held),
        )
        .map_err(LogAnchorError::Confirmation)?;
        let _lock = self.refs_store().lock_held()?;
        if let Some(kept) = self.last_confirmation(remote)? {
            if held.tip().number < kept.tip().number {
                return Err(LogAnchorError::Older {
                    kept: kept.tip(),
                    offered: held.tip(),
                });
            }
        }
        raise_format(&self.shared, FORMAT_VERSION)
            .map_err(|error| LogAnchorError::Format(Box::new(error)))?;
        write_atomic(
            &self.shared.join(ANCHORS_DIR),
            &self.shared.join("tmp"),
            remote.as_str(),
            &held.encode(),
        )
    }

    /// `op verify` against the anchors that the hub of `remote` holds for this log (ADR-026):
    /// `held` is the answer to the request that reads them. Every held anchor must be held by a
    /// key of the hub ([`HubKeys::held`]) and name this log and the repository; every confirmed
    /// one must name an entry that the log holds with that hash. A stub keeps the hash of the entry that it
    /// replaces, so an anchor stays checkable after a purge. The contradicting anchors are
    /// returned, as the hub shows them to every reader.
    ///
    /// Only who holds the log can make this check; the hub sees no entry. Entries of versions 1
    /// and 2 of the log are outside the chain, so no anchor covers them.
    ///
    /// # Errors
    ///
    /// [`LogAnchorError::Confirmation`] with the first finding: a cut tail
    /// ([`AnchorFinding::Cut`]), a rewritten entry ([`AnchorFinding::Rewritten`]), a held
    /// anchor of another key, log, or repository, a list out of order ([`AnchorFinding::Order`]),
    /// or a list without the confirmation that the clone keeps ([`AnchorFinding::Withheld`]).
    /// The errors of the configuration, the pinned key, the log, its ID, and
    /// [`last_confirmation`](Self::last_confirmation) otherwise.
    ///
    /// `list` is a list of references that the hub just sent, for its former keys, as for
    /// [`anchor`](Self::anchor): an anchor that the hub held before it changed its key is
    /// checked against the key it had then. Without a list every anchor must be one of the
    /// pinned key.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn verify_anchors(
        &self,
        remote: &RemoteName,
        held: &[HeldAnchor],
        list: Option<&RefList>,
    ) -> Result<AnchorCheck, LogAnchorError> {
        self.require_oplog("verify the log against the anchors of a hub")?;
        let config = self
            .remote(remote)?
            .ok_or_else(|| LogAnchorError::NoRemote(remote.clone()))?;
        let keys = hub_keys(&config, list)?;
        let log = self.log_id()?;
        let entries = self.oplog().verify()?;
        let check = check_anchors(&entries, log, config.repository, &keys, held)
            .map_err(LogAnchorError::Confirmation)?;
        // The hub refuses a list out of order as damaged (`read_list`); the reader does so too,
        // or a relay could leave out the anchor that shows a cut tail.
        if let Some(position) = held
            .iter()
            .zip(1..)
            .find_map(|(anchor, position)| (anchor.number() != position).then_some(position))
        {
            return Err(LogAnchorError::Confirmation(AnchorFinding::Order {
                position: usize::try_from(position).unwrap_or(usize::MAX),
            }));
        }
        // The list keeps every anchor, so it holds the kept confirmation at its number; a list
        // without it left a confirmed anchor out.
        if let Some(kept) = self.last_confirmation(remote)? {
            let at = usize::try_from(kept.number())
                .ok()
                .and_then(|number| number.checked_sub(1))
                .and_then(|index| held.get(index));
            if at != Some(&kept) {
                return Err(LogAnchorError::Confirmation(AnchorFinding::Withheld {
                    kept: kept.tip(),
                }));
            }
        }
        Ok(check)
    }

    /// The register as it counts for the entries of this log (ADR-026): a bound that the
    /// register names for another log is the number of the first `fetch` entry of `entries`
    /// that brought a commit whose register shows the key retired or revoked in that log, so
    /// the entries before it count and the ones from it on do not; a retirement that a later
    /// fetch turned into a revocation counts from the first fetch. If no `fetch` entry brought
    /// it, no entry of this log stands before the bound. A bound of this log and a bound without
    /// a log keep their number.
    ///
    /// A purge replaces the entries `fetch` that named the history it rewrites by stubs, and a
    /// stub does not say what it replaced, so the `fetch` entry that brought the bound first may
    /// be one of them (ADR-014). A stub that does not replace an approval, and that lies after
    /// the last `fetch` entry that moved a remote reference through which the first one brought
    /// the bound, and before that first one, therefore counts as the place of the bound: the
    /// earliest such stub, so that the bound does not move later. Such an earlier move lacks the
    /// bound, so a stub before it cannot have brought it through that reference, and an older
    /// purge moves no bound. Another remote, or another branch with an older register, says
    /// nothing about the bound. A stub that brought it through another reference of the same
    /// remote is not found this way, and the bound then moves later. `entries` are the entries of
    /// the log, which the caller verified. The ID of the log is read, not made: a log of a version
    /// before 19 without one has every bound with a log as one of another log.
    ///
    /// # Errors
    ///
    /// [`LogAnchorError::LogIdDamaged`], [`LogAnchorError::LogIdMissing`], and
    /// [`LogAnchorError::Io`] for the file of the ID, and
    /// [`LogAnchorError::Register`] if the register of a fetched commit cannot be read, which
    /// includes a fetched commit that the store no longer holds.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn register_for_log(
        &self,
        register: &Register,
        entries: &[Entry],
    ) -> Result<Register, LogAnchorError> {
        self.require_oplog("read the register for the log")?;
        let own = self.read_log_id()?;
        if own.is_none() && knows_log_id(&self.shared) {
            // Without its ID every bound of this log would count as one of another log.
            return Err(LogAnchorError::LogIdMissing {
                path: self.shared_path(LOG_ID_FILE),
            });
        }
        let foreign = register
            .entries()
            .iter()
            .flat_map(|entry| entry.keys())
            .any(|held| held.log.is_some() && held.log != own);
        if !foreign {
            return Ok(register.clone());
        }
        // The fetched commits in the order of the log, each with the number of its entry and the
        // remote reference that the entry moved to it.
        let mut fetched: Vec<(u64, &RemoteRefName, CommitId)> = Vec::new();
        for entry in entries {
            let Record::Change(change) = entry.record() else {
                continue;
            };
            if change.operation().as_str() != FETCH {
                continue;
            }
            for (name, moved) in change.remotes() {
                if let Some(reference) = moved.after() {
                    fetched.push((entry.number(), name, reference.commit));
                }
            }
        }
        let mut registers: HashMap<CommitId, Option<Register>> = HashMap::new();
        for (_, _, commit) in &fetched {
            if registers.contains_key(commit) {
                continue;
            }
            // A fetched commit stays in the store: a purge refuses to rewrite what a remote
            // reference names, and it replaces every entry that names a commit that it rewrites
            // (ADR-014), so a missing one is damage and no reason to look on.
            let read = Register::at_commit(self.objects(), commit)
                .map_err(|error| LogAnchorError::Register(Box::new(error)))?;
            registers.insert(*commit, read);
        }
        // The stubs that can stand in the place of an entry `fetch`: those of any entry but an
        // approval, and those of a purge before STEMMA-256, which do not say what they replaced.
        let stubs: Vec<u64> = entries
            .iter()
            .filter(|entry| match entry.record() {
                Record::Stub(stub) => stub.replaced() != Some(StubKind::Approval),
                _ => false,
            })
            .map(Entry::number)
            .collect();
        let brought = |identity: &Identity, held: &KeyEntry| -> u64 {
            let shows = |commit: &CommitId| {
                registers
                    .get(commit)
                    .and_then(Option::as_ref)
                    .and_then(|fetched| fetched.entry(identity))
                    .is_some_and(|entry| {
                        entry.keys().iter().any(|other| {
                            other.key == held.key
                                && other.log == held.log
                                && other.state != KeyState::Active
                        })
                    })
            };
            let Some(first) = fetched
                .iter()
                .find(|(_, _, commit)| shows(commit))
                .map(|(number, _, _)| *number)
            else {
                return 1;
            };
            // The remote references through which the first entry brought the bound. Every move
            // before `first` lacks it, but only an earlier move of one of these references tells
            // that the bound was not there yet: another remote, or another branch with an older
            // register, says nothing about it.
            let through: Vec<&RemoteRefName> = fetched
                .iter()
                .filter(|(number, _, commit)| *number == first && shows(commit))
                .map(|(_, name, _)| *name)
                .collect();
            let quiet = fetched
                .iter()
                .filter(|(number, name, _)| *number < first && through.contains(name))
                .map(|(number, _, _)| *number)
                .max();
            stubs
                .iter()
                .copied()
                .find(|stub| *stub < first && quiet.is_none_or(|quiet| *stub > quiet))
                .unwrap_or(first)
        };
        Ok(register.for_log(own, brought))
    }
}

/// Whether the metadata directory `dir` is of version 19 or later, whose rise writes the file
/// `log-id`, so that a missing one was removed.
fn knows_log_id(dir: &Path) -> bool {
    format_version(dir).is_some_and(|version| version >= LOG_ID_SINCE)
}

/// The version that the file `format` in `dir` names, or `None` if it cannot be read as one.
fn format_version(dir: &Path) -> Option<u32> {
    let bytes = fault::read(&dir.join("format")).ok()?;
    super::parse_format(&bytes)?.parse().ok()
}

/// Writes the file `log-id` with a new ID into the metadata directory `dir` if it has none: the
/// rise of a repository to version 19 calls it before the file `format` names 19, so that every
/// repository of version 19 has its ID. The caller holds the lock of the references.
pub(super) fn ensure_log_id(dir: &Path) -> Result<(), StoreError> {
    let path = dir.join(LOG_ID_FILE);
    let to_store = |error: LogAnchorError| match error {
        LogAnchorError::Io {
            operation,
            path,
            source,
        } => StoreError::Io {
            operation,
            path,
            source,
        },
        other => StoreError::Io {
            operation: "write the ID of the log",
            path: path.clone(),
            source: io::Error::other(other.to_string()),
        },
    };
    if read_small(&path, "read the ID of the log in")
        .map_err(to_store)?
        .is_some()
    {
        return Ok(());
    }
    let log = LogId::generate().map_err(|source| StoreError::Io {
        operation: "make the ID of the log for",
        path: path.clone(),
        source,
    })?;
    write_atomic(
        dir,
        &dir.join("tmp"),
        LOG_ID_FILE,
        log_id_content(log).as_bytes(),
    )
    .map_err(to_store)
}

#[cfg(test)]
mod tests;
