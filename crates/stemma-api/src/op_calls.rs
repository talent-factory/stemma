//! `op calls`: the newest entries of the call log, and the JSON of one entry as one line for a
//! program (ADR-037, decision 10; ADR-018). `op prune-calls`: a human prunes the call log from
//! the front (decision 9).

use std::num::NonZeroUsize;
use std::path::PathBuf;

use stemma_core::calls::{CallEntry, FsCallLog, ProcessId, Pruned};
use stemma_core::{Actor, ActorRef, AllowAll};

use crate::calls::now;
use crate::json::{json_or_null, quote, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `op calls`.
#[derive(Debug, Clone)]
pub struct OpCallsRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The number of entries, after the filters.
    pub limit: NonZeroUsize,
    /// Only the entries of an agent with this session.
    pub session: Option<String>,
    /// Only the entries of an actor with this identifier, a human or an agent.
    pub actor: Option<String>,
    /// Only the entries of this process.
    pub process: Option<ProcessId>,
}

/// The entries of `op calls`, newest first.
#[derive(Debug)]
pub struct OpCalls {
    entries: Vec<CallEntry>,
}

/// Reads the call log and keeps the newest entries that pass the filters. It has no actor, like
/// `op log`, and takes no lock. Every entry is read and the chain is checked from entry 1 to the
/// tip, so damage anywhere fails the call before any entry is returned. A repository without
/// a call log has no entries.
///
/// # Errors
///
/// [`Error::Open`], and [`Error::CallLog`] if the log cannot be read or is damaged.
pub fn op_calls(request: &OpCallsRequest) -> Result<OpCalls, Error> {
    let repository = open(&request.repository)?;
    let entries = FsCallLog::new(repository.metadata_dir())
        .entries()
        .map_err(Error::CallLog)?;
    let entries = entries
        .into_iter()
        .rev()
        .filter(|entry| matches(entry, request))
        .take(request.limit.get())
        .collect();
    Ok(OpCalls { entries })
}

/// The arguments of `op prune-calls`.
#[derive(Debug, Clone)]
pub struct PruneCallsRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who prunes: a human, as the core refuses an agent.
    pub actor: Actor,
    /// The number of the entry that becomes the first one; the entries before it are removed.
    pub first: u64,
}

/// Prunes the call log from the front (ADR-037, decision 9): entry `first` becomes the first
/// entry, and the older ones are removed. The core refuses an agent and asks the authorizer; the
/// time of the prune is the time now. A prune with the first entry that the log has already
/// removes what a prune that stopped left.
///
/// # Errors
///
/// [`Error::Open`], and [`Error::PruneCalls`]: code 1 for an agent, a refusal, an empty log, a
/// number outside the log, a lock file that cannot be made, and a failure of the storage before
/// the start is in place; 3 for a failure of the storage after it; 5 for damage, also damage that
/// the removal finds after the start is in place; and 6 for a lock that stays held.
pub fn prune_calls(request: &PruneCallsRequest) -> Result<Pruned, Error> {
    let repository = open(&request.repository)?;
    FsCallLog::new(repository.metadata_dir())
        .prune(request.first, &request.actor, &AllowAll, now())
        .map_err(Error::PruneCalls)
}

/// Whether the entry passes the filters of the request.
fn matches(entry: &CallEntry, request: &OpCallsRequest) -> bool {
    let (id, session) = match entry.actor().view() {
        ActorRef::Human { id } => (id, None),
        ActorRef::Agent { id, session, .. } => (id, Some(session)),
        // A kind of actor that this program does not know passes when no filter names an actor
        // or a session, so that the listing without filters is the whole log.
        _ => {
            return request.actor.is_none()
                && request.session.is_none()
                && request
                    .process
                    .is_none_or(|wanted| wanted == entry.process())
        }
    };
    request.actor.as_deref().is_none_or(|wanted| wanted == id)
        && request
            .session
            .as_deref()
            .is_none_or(|wanted| Some(wanted) == session)
        && request
            .process
            .is_none_or(|wanted| wanted == entry.process())
}

impl OpCalls {
    /// The entries, newest first.
    pub fn entries(&self) -> &[CallEntry] {
        &self.entries
    }
}

/// The entry as one JSON object and a newline (`schema`, ADR-018): `number`, `time` (seconds
/// since the Unix epoch), `actor`, `previous` (the hash of the entry before it, `null` for entry
/// 1), `process`, `binding` (`key <fingerprint>`, `entry`, or `claim`), `worktree` (`null` for
/// the main one), `operation`, `arguments` (a list of objects with `name` and `value`, which is
/// `null` for a value that is not recorded), `code`, `limited` (the limit that the call met as the
/// line `limited` names it, such as `actor writes 30 minute` or `hub`, and `null` for none,
/// ADR-038), `duration_ms`, and `oplog` (a list of ranges of the numbers of the operation log,
/// each a list of the first and the last number).
#[must_use]
pub fn json(entry: &CallEntry) -> String {
    let arguments: Vec<String> = entry
        .arguments()
        .iter()
        .map(|argument| {
            format!(
                "{{\"name\":{},\"value\":{}}}",
                quote(argument.name()),
                json_or_null(argument.recorded().map(str::to_owned))
            )
        })
        .collect();
    let oplog: Vec<String> = entry
        .oplog()
        .iter()
        .map(|(start, end)| format!("[{start},{end}]"))
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"time\":{},\"actor\":{},\"previous\":{},\
         \"process\":{},\"binding\":{},\"worktree\":{},\"operation\":{},\"arguments\":[{}],\
         \"code\":{},\"limited\":{},\"duration_ms\":{},\"oplog\":[{}]}}\n",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        json_or_null(entry.previous().map(|hash| hash.to_string())),
        quote(&entry.process().to_string()),
        quote(&entry.binding().to_string()),
        json_or_null(entry.worktree().map(str::to_owned)),
        quote(entry.operation().as_str()),
        arguments.join(","),
        entry.code(),
        json_or_null(entry.limited().map(|limited| limited.to_string())),
        entry.duration_ms(),
        oplog.join(",")
    )
}
