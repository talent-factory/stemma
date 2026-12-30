//! The writer of the call log (ADR-037): one entry for every call of the agent interface.
//!
//! The writer is part of the layer, and a caller opens it when it asks for it: the MCP adapter
//! opens the layer with it, the CLI without it (decision 2). The actor, its binding, the
//! identifier of the process, and the worktree are fixed when the writer is opened, as the
//! process fixes them at its start (decision 3); a request carries none of them.
//!
//! [`CallWriter::call`] checks the log before the operation, runs it, and writes the entry after
//! it, before the answer (decision 5). The arguments of the entry come from the request through
//! [`Recorded`], which gives each field a class (decision 6).
//!
//! After the check, and before the operation, the writer counts the calls of its actor in the
//! call log against the limits of the policy (ADR-038): a call over a limit is refused with code
//! 6 ([`Error::Limited`]), its operation does not run, and its entry carries the line `limited`.
//! Which operation counts as a write is fixed here ([`is_write`], ADR-038, decision 3).

use std::fmt::Display;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use stemma_core::calls::{
    Argument, Binding, CallEntry, CallEntryError, CallLogError, CallOrigin, CallRecord, FsCallLog,
    ProcessId,
};
use stemma_core::limit::{self, Class, Exceeded, Limited, Limits};
use stemma_core::oplog::{capture_written, OperationName};
use stemma_core::repository::Repository;
use stemma_core::Actor;

use crate::error::LimitMet;
use crate::{discover, Error, TakenOver};

/// The operations of the layer that count as reads for the limits (ADR-038, decision 3): the
/// tools of the group "Reads" of ADR-035, among them the two reads that take a snapshot,
/// `status` and `diff-working-copy`. Every other operation counts as a write, also one that a
/// later program adds and this one does not know, until its slice names its class here.
const READS: [&str; 15] = [
    "status",
    "diff-working-copy",
    "log",
    "op-log",
    "op-calls",
    "pr-show",
    // The reads without a snapshot of STEMMA-137.
    "op-verify",
    "branch-list",
    "tag-list",
    "worktree-list",
    "remote-list",
    "lease-show",
    "pr-list",
    "check-list",
    "diff-commits",
];

/// Whether the operation of the layer counts as a write for the limits (ADR-038, decision 3).
#[must_use]
pub fn is_write(operation: &str) -> bool {
    !READS.contains(&operation)
}

/// The failure of an operation, as far as its entry in the call log records it.
pub trait Failed {
    /// Whether a hub answered the call with 429 and the failure is code 6 (ADR-038, decision 8):
    /// the entry carries the line `limited hub`.
    fn hub_limited(&self) -> bool;
}

impl Failed for Error {
    fn hub_limited(&self) -> bool {
        matches!(self.limit(), Some(LimitMet::Hub(_)))
    }
}

impl Failed for Box<TakenOver<Error>> {
    fn hub_limited(&self) -> bool {
        self.result.hub_limited()
    }
}

/// A request whose call the call log records: the name of the operation of the layer and the
/// class of every field (ADR-037, decision 6; ADR-038, decision 3).
///
/// The repository and the actor of a request are fixed by the process (ADR-034, decision 5), so
/// they are no arguments of a call. Every other field is named in
/// [`arguments`](Self::arguments): with its value through [`Arguments::value`] if its class is
/// recordable (the ID of a commit, the name of a branch, a tag, a remote, or a worktree, a number,
/// a flag, a value of a fixed set), and through [`Arguments::withheld`] otherwise (a path, a
/// message, a URL, other free text, file content, the ID of a blob or a tree, a credential). An
/// implementation takes the request apart with a pattern that names every field, so that a new
/// field does not compile until its slice gives it a class; until a slice names it recordable,
/// it is withheld.
pub trait Recorded {
    /// The operation of the layer, as the line `operation` names it: the name of the command for
    /// a command with one form (`commit`, `op-log`), and the form for a command with several.
    const OPERATION: &'static str;

    /// Whether the operation may change something without an entry of the operation log, such as
    /// a statement that it sends to a hub. Such an operation that succeeded counts as a change
    /// when its entry in the call log fails (ADR-037, decision 5), and is answered with code 3.
    /// An operation that only reads, or whose changes are all in the operation log, says
    /// `false`; the default is `true`, so that an operation without a class counts as a write,
    /// as ADR-038 (decision 3) counts it.
    const WRITES: bool = true;

    /// Names every argument that was given, with its class.
    fn arguments(&self, arguments: &mut Arguments);
}

/// The arguments of one call, as [`Recorded::arguments`] names them.
#[derive(Debug, Default)]
pub struct Arguments(Vec<Result<Argument, CallEntryError>>);

impl Arguments {
    /// An argument whose class is recordable, with its value. A value that cannot stand on the
    /// line is recorded without it (see [`Argument::value`]).
    pub fn value(&mut self, name: &str, value: impl Display) {
        self.0.push(Argument::value(name, value.to_string()));
    }

    /// An argument whose class is not recordable: it is recorded as given, without its value.
    pub fn withheld(&mut self, name: &str) {
        self.0.push(Argument::withheld(name));
    }

    /// An argument that may be absent: recorded with its value if it was given.
    pub fn value_if_given<T: Display>(&mut self, name: &str, value: Option<T>) {
        if let Some(value) = value {
            self.value(name, value);
        }
    }

    /// An argument that may be absent: recorded without its value if it was given.
    pub fn withheld_if_given<T>(&mut self, name: &str, value: Option<T>) {
        if value.is_some() {
            self.withheld(name);
        }
    }

    /// A flag: recorded as `true` if it is set, and left out otherwise, as it was not given.
    pub fn flag(&mut self, name: &str, set: bool) {
        if set {
            self.value(name, "true");
        }
    }

    /// A list: recorded without its values if it is not empty.
    pub fn withheld_list<T>(&mut self, name: &str, values: &[T]) {
        if !values.is_empty() {
            self.withheld(name);
        }
    }

    fn into_list(self) -> Result<Vec<Argument>, CallEntryError> {
        self.0.into_iter().collect()
    }
}

/// The arguments of a request, as its entry records them.
///
/// # Errors
///
/// Returns [`CallEntryError::Invalid`] for a name of an argument that cannot stand on the line.
pub fn arguments_of<R: Recorded>(request: &R) -> Result<Vec<Argument>, CallEntryError> {
    let mut arguments = Arguments::default();
    request.arguments(&mut arguments);
    arguments.into_list()
}

/// The answer of an operation whose call reached the operation, with what became of its entry.
#[derive(Debug)]
pub struct Called<T, E> {
    /// The result of the operation, or its failure.
    pub result: Result<T, E>,
    /// The failure to write the entry, if the operation ran but its entry could not be written
    /// although the check before it passed. The code of the answer is then 3 if the call changed
    /// something ([`Error::CallNotRecorded`], see [`CallWriter::call`]); a failed operation that
    /// changed nothing keeps its own code, and this is only part of its message
    /// ([`Error::CallLog`]), which the caller has to show with the failure.
    pub unrecorded: Option<Error>,
    /// A warning that belongs to the answer: the limits of the policy could not be read, so the
    /// defaults held for this call (ADR-038, decision 6). The caller shows it with the answer.
    pub warning: Option<String>,
}

impl<T, E> Called<T, E> {
    /// The exit code of the answer: 3 if the entry of a call that changed something could not be
    /// written, and otherwise `code`, the code of the result or failure of the operation.
    pub fn code(&self, code: impl FnOnce(&Result<T, E>) -> u8) -> u8 {
        match &self.unrecorded {
            Some(error @ Error::CallNotRecorded(_)) => error.code(),
            _ => code(&self.result),
        }
    }
}

/// The writer of the call log of one process, bound to one working copy and one actor.
#[derive(Debug)]
pub struct CallWriter {
    log: FsCallLog,
    origin: CallOrigin,
    /// The directory that the writer was opened for, from which the policy is read per call.
    dir: PathBuf,
}

impl CallWriter {
    /// Opens the writer for the repository that `dir` lies in, as [`discover`] finds it. The log
    /// lies in the metadata directory, one for all worktrees; a call in a linked worktree carries
    /// its name. Nothing is written here.
    ///
    /// # Errors
    ///
    /// [`Error::Open`] if there is no repository or it cannot be opened.
    pub fn open(
        dir: &Path,
        actor: Actor,
        binding: Binding,
        process: ProcessId,
    ) -> Result<Self, Error> {
        let repository = discover(dir)?.repository;
        Ok(Self {
            log: FsCallLog::new(repository.metadata_dir()),
            origin: CallOrigin {
                actor,
                process,
                binding,
                worktree: repository.worktree_name().map(str::to_owned),
            },
            dir: dir.to_owned(),
        })
    }

    /// What every entry of this writer holds about the process.
    pub fn origin(&self) -> &CallOrigin {
        &self.origin
    }

    /// Runs one call (ADR-037, decision 5). Before the operation runs, the log is checked: damage
    /// refuses the call with code 5, a lock of the call log that stays held with code 6 and the
    /// cause `locked`, a failure of the storage with code 1, and the operation does not run, also
    /// for a write. Then the calls of the actor are counted against the limits
    /// (ADR-038, decision 2): a call over a limit writes its entry with code 6 and the line
    /// `limited`, and is refused with [`Error::Limited`] without running. Damage that the count
    /// finds in the entries of the window refuses the call as well ([`Error::LimitCount`]).
    ///
    /// After the operation, and before the answer, the entry is written with the arguments of the
    /// request, the code that `code` gives for the outcome, the duration, and the numbers of the
    /// entries of the operation log that the operation wrote, as the core reports them
    /// ([`capture_written`]).
    ///
    /// If the entry cannot be written although the check passed: an operation that changed
    /// something is answered with its result or failure and code 3 ([`Called::unrecorded`]); it
    /// changed something if it wrote entries of the operation log, or if it succeeded and its
    /// request says [`Recorded::WRITES`]. A read is answered with the failure of the log and
    /// without its result, and a failed operation that changed nothing keeps its failure. An
    /// entry that is in place but not known to be flushed counts as written, with a warning on
    /// the standard error stream.
    ///
    /// # Errors
    ///
    /// [`Error::CallLog`] if the check fails or the entry of a read cannot be written,
    /// [`Error::LimitCount`] if the call log cannot be read for the count, and
    /// [`Error::Limited`] for a call over a limit.
    pub fn call<R: Recorded, T, E: Failed>(
        &self,
        request: &R,
        code: impl FnOnce(&Result<T, E>) -> u8,
        run: impl FnOnce(&R) -> Result<T, E>,
    ) -> Result<Called<T, E>, Error> {
        let start = Instant::now();
        self.log.check().map_err(Error::CallLog)?;
        let (exceeded, warning) = self.exceeded(R::OPERATION)?;
        if let Some(exceeded) = exceeded {
            let limited = Some(Limited::Local(exceeded.limit()));
            let recorded =
                arguments_of(request)
                    .map_err(CallLogError::Entry)
                    .and_then(|arguments| {
                        self.append(R::OPERATION, arguments, 6, limited, start, Vec::new())
                    });
            let unrecorded = match recorded {
                Ok(_) => None,
                Err(error @ CallLogError::NotFlushed { .. }) => {
                    // A warning that cannot be written is dropped on purpose, as below.
                    let _ = writeln!(io::stderr(), "stemma: warning: {error}");
                    None
                }
                Err(error) => Some(error),
            };
            return Err(Error::Limited {
                exceeded,
                unrecorded,
                warning,
            });
        }
        let (result, written) = capture_written(|| run(request));
        let answered = code(&result);
        let limited = result
            .as_ref()
            .err()
            .filter(|failure| failure.hub_limited())
            .map(|_| Limited::Hub);
        let recorded = arguments_of(request)
            .map_err(CallLogError::Entry)
            .and_then(|arguments| {
                self.append(
                    R::OPERATION,
                    arguments,
                    answered,
                    limited,
                    start,
                    written.clone(),
                )
            });
        let error = match recorded {
            Ok(_) => {
                return Ok(Called {
                    result,
                    unrecorded: None,
                    warning,
                })
            }
            // The entry is in place, with the code of this answer; only its flush is not known.
            // The call is recorded, and the answer stays as it is, as the operation log counts
            // such an entry as written.
            Err(error @ CallLogError::NotFlushed { .. }) => {
                // A warning that cannot be written is dropped on purpose, the answer does not
                // depend on it.
                let _ = writeln!(io::stderr(), "stemma: warning: {error}");
                return Ok(Called {
                    result,
                    unrecorded: None,
                    warning,
                });
            }
            Err(error) => error,
        };
        if !written.is_empty() || (R::WRITES && result.is_ok()) {
            return Ok(Called {
                result,
                unrecorded: Some(Error::CallNotRecorded(error)),
                warning,
            });
        }
        match result {
            Ok(_) => Err(Error::CallLog(error)),
            Err(failure) => Ok(Called {
                result: Err(failure),
                unrecorded: Some(Error::CallLog(error)),
                warning,
            }),
        }
    }

    /// Writes the entry of a call whose arguments do not match its tool, which the adapter
    /// refuses with code 2 before the layer (ADR-037, decision 2): the operation of the tool, no
    /// argument, and code 2. `start` is when the call came in.
    ///
    /// # Errors
    ///
    /// [`Error::CallLog`] if the entry cannot be written.
    pub fn unparsed(&self, operation: &str, start: Instant) -> Result<CallEntry, Error> {
        self.append(operation, Vec::new(), 2, None, start, Vec::new())
            .map_err(Error::CallLog)
    }

    /// The limit that a call of `operation` by the actor of the writer would exceed now, counted
    /// from the call log back to the start of the longest window (ADR-038, decision 2), and the
    /// warning if the limits of the policy could not be read.
    fn exceeded(&self, operation: &str) -> Result<(Option<Exceeded>, Option<String>), Error> {
        let (limits, warning) = self.limits();
        let now = now();
        let after = now.saturating_sub(i64::from(limits.longest().seconds()));
        let entries = match self.log.recent(after) {
            Ok(entries) => entries,
            Err(error) => return Err(Error::LimitCount { error, warning }),
        };
        let class = if is_write(operation) {
            Class::Writes
        } else {
            Class::Calls
        };
        let exceeded = limit::exceeded(
            &limits,
            &self.origin.actor,
            class,
            now,
            &entries,
            |operation| is_write(operation.as_str()),
        );
        Ok((exceeded, warning))
    }

    /// The limits of the policy of the base commit, read for every call (ADR-038, decision 6). A
    /// policy that cannot be read leaves the defaults in force, with a warning that the answer
    /// carries: the limit of an actor is never off, and a read is not refused for a policy that
    /// only the operations that it judges need.
    fn limits(&self) -> (Limits, Option<String>) {
        let read = Repository::discover(&self.dir)
            .map_err(|error| error.to_string())
            .and_then(|found| found.repository.limits().map_err(|error| error.to_string()));
        match read {
            Ok(limits) => (limits, None),
            Err(error) => (
                Limits::default(),
                Some(format!(
                    "warning: the limits of the policy cannot be read, so the defaults hold: \
                     {error}"
                )),
            ),
        }
    }

    fn append(
        &self,
        operation: &str,
        arguments: Vec<Argument>,
        code: u8,
        limited: Option<Limited>,
        start: Instant,
        oplog: Vec<u64>,
    ) -> Result<CallEntry, CallLogError> {
        let operation = OperationName::try_new(operation).map_err(|_| {
            CallLogError::Entry(CallEntryError::Invalid {
                what: "the name of the operation is not valid",
            })
        })?;
        // The time and the duration are taken under the lock of the call log, so that the time
        // grows with the number and the start of the call is its time less its duration.
        self.log.append_with(|| {
            let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            CallRecord::new(
                &self.origin,
                now(),
                operation,
                arguments,
                code,
                duration_ms,
                oplog,
            )
            .map(|record| record.with_limited(limited))
        })
    }
}

/// The time now in seconds since the Unix epoch, negative before it: the time of an entry of the
/// call log and of the start of a prune.
pub(crate) fn now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_secs()).map_or(i64::MIN, |secs| -secs),
    }
}

pub use classes::act_arguments;

/// The classes of the arguments of the requests of the layer (ADR-037, decision 6).
mod classes {
    use stemma_core::repository::{Changes, Revision, SwitchTarget};

    use std::path::Path;

    use super::{Arguments, Recorded};
    use crate::branch::BranchRequest;
    use crate::check::CheckRecordRequest;
    use crate::commit::CommitRequest;
    use crate::lease::LeaseShowRequest;
    use crate::log::LogRequest;
    use crate::network::FetchRequest;
    use crate::op_calls::OpCallsRequest;
    use crate::op_log::OpLogRequest;
    use crate::pr::{PrActRequest, PrMergeRequest, PrOpenRequest, Submitting};
    use crate::push::PushRequest;
    use crate::statements::{PrShowRequest, PrSubmitRequest};
    use crate::status::StatusRequest;
    use crate::switch::{MergeRequest, RebaseRequest, SwitchRequest};
    use crate::track::{self, TrackRequest};
    use crate::verify::VerifyRequest;

    /// A revision as given: a name of a branch, a tag, or a remote reference is recordable; the
    /// ID of a commit is recordable when the store of `repository` holds it as a commit, as for
    /// `diff_commits`, and withheld otherwise, so that the ID of a blob or a tree given by
    /// mistake is not kept (ADR-037, decision 6).
    fn revision(arguments: &mut Arguments, repository: &Path, name: &str, revision: &Revision) {
        match revision {
            Revision::Commit(id) if track::holds_commits(repository, &[*id]) => {
                arguments.value(name, revision);
            }
            Revision::Commit(_) => arguments.withheld(name),
            Revision::Name(_) | Revision::Branch(_) | Revision::Tag(_) | Revision::Remote(_) => {
                arguments.value(name, revision);
            }
        }
    }

    // The local writes of ADR-035, decision 3: every change that they make has its entry in the
    // operation log, so none changes anything without one (`WRITES` is false); ADR-038 counts
    // them as writes all the same (`is_write`).
    impl Recorded for TrackRequest {
        const OPERATION: &'static str = "track";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                paths,
                take_over,
            } = self;
            arguments.withheld_list("paths", paths);
            arguments.flag("take-over", *take_over);
        }
    }

    impl Recorded for SwitchRequest {
        const OPERATION: &'static str = "switch";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository,
                actor: _,
                target,
                changes,
                take_over,
            } = self;
            match target {
                SwitchTarget::Existing(name) => arguments.value("name", name),
                SwitchTarget::Create { name, start } => {
                    arguments.value("name", name);
                    arguments.flag("create", true);
                    if let Some(start) = start {
                        revision(arguments, repository, "start", start);
                    }
                }
                SwitchTarget::Detach(target) => {
                    revision(arguments, repository, "name", target);
                    arguments.flag("detach", true);
                }
            }
            arguments.flag("discard", matches!(changes, Changes::Discard));
            arguments.flag("take-over", *take_over);
        }
    }

    impl Recorded for BranchRequest {
        const OPERATION: &'static str = "branch-create";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository,
                actor: _,
                name,
                start,
            } = self;
            arguments.value("name", name);
            if let Some(start) = start {
                revision(arguments, repository, "start", start);
            }
        }
    }

    impl Recorded for MergeRequest {
        const OPERATION: &'static str = "merge";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                branch,
                message,
                take_over,
            } = self;
            arguments.value("branch", branch);
            arguments.withheld_if_given("message", message.as_ref());
            arguments.flag("take-over", *take_over);
        }
    }

    impl Recorded for RebaseRequest {
        const OPERATION: &'static str = "rebase";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository,
                actor: _,
                target,
                take_over,
            } = self;
            revision(arguments, repository, "target", target);
            arguments.flag("take-over", *take_over);
        }
    }

    impl Recorded for CommitRequest {
        const OPERATION: &'static str = "commit";

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                message: _,
                take_over,
            } = self;
            arguments.withheld("message");
            arguments.flag("take-over", *take_over);
        }
    }

    impl Recorded for StatusRequest {
        const OPERATION: &'static str = "status";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                take_over,
            } = self;
            arguments.flag("take-over", *take_over);
        }
    }

    impl Recorded for LogRequest {
        const OPERATION: &'static str = "log";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                limit,
                first_parent,
            } = self;
            arguments.value_if_given("limit", *limit);
            arguments.flag("first-parent", *first_parent);
        }
    }

    impl Recorded for OpLogRequest {
        const OPERATION: &'static str = "op-log";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                limit,
            } = self;
            arguments.value("limit", limit);
        }
    }

    impl Recorded for OpCallsRequest {
        const OPERATION: &'static str = "op-calls";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                limit,
                session,
                actor,
                process,
            } = self;
            arguments.value("limit", limit);
            // The session and the actor of the filter are free text as given; the process is
            // an identifier of a fixed form.
            arguments.withheld_if_given("session", session.as_ref());
            arguments.withheld_if_given("actor", actor.as_ref());
            arguments.value_if_given("process", *process);
        }
    }

    impl Recorded for FetchRequest {
        const OPERATION: &'static str = "fetch";
        // A fetch changes the clone alone, and every change of a pointer is in the operation log.
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                remote,
                key,
            } = self;
            arguments.value("remote", remote);
            arguments.withheld_if_given("key", key.as_ref());
        }
    }

    impl Recorded for PushRequest {
        const OPERATION: &'static str = "push";

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                key: _,
                remote,
                references,
                delete,
            } = self;
            arguments.withheld("key");
            arguments.value("remote", remote);
            // The references are the text as given, which the operation resolves later.
            arguments.withheld_list("references", references);
            arguments.withheld_list("delete", delete);
        }
    }

    impl Recorded for PrSubmitRequest {
        const OPERATION: &'static str = "pr-submit";

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                key,
                pull: _,
                remote,
            } = self;
            arguments.withheld_if_given("key", key.as_ref());
            // The pull request as given: a number or a branch, which the operation resolves.
            arguments.withheld("pull");
            arguments.value_if_given("remote", remote.as_ref());
        }
    }

    /// The branch as given: a name of a branch is recordable, any other text is not.
    fn branch(arguments: &mut Arguments, name: &str, branch: &str) {
        if crate::review::branch_name(branch).is_ok() {
            arguments.value(name, branch);
        } else {
            arguments.withheld(name);
        }
    }

    /// Where the statement goes: the remote is a name, `--offline` a flag.
    fn submitting(arguments: &mut Arguments, submitting: &Submitting) {
        let Submitting { remote, offline } = submitting;
        arguments.value_if_given("remote", remote.as_ref());
        arguments.flag("offline", *offline);
    }

    impl Recorded for PrOpenRequest {
        const OPERATION: &'static str = "pr-open";

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                key,
                branch: given,
                reviewers,
                repairs,
                submitting: to,
            } = self;
            arguments.withheld_if_given("key", key.as_ref());
            branch(arguments, "branch", given);
            // A reviewer is an actor line, free text as given.
            arguments.withheld_list("reviewers", reviewers);
            // A revision as given, which the operation resolves.
            arguments.withheld_if_given("repairs", repairs.as_ref());
            submitting(arguments, to);
        }
    }

    /// The arguments of `pr close` and `pr approve`, which [`PrActRequest`] serves both: a
    /// caller that records them names the operation itself (`pr-close` or `pr-approve`).
    pub fn act_arguments(request: &PrActRequest, arguments: &mut Arguments) {
        let PrActRequest {
            repository: _,
            actor: _,
            key,
            pull: _,
            submitting: to,
        } = request;
        arguments.withheld_if_given("key", key.as_ref());
        // The pull request as given: a number or a prefix of a hash, which the operation
        // resolves.
        arguments.withheld("pull");
        submitting(arguments, to);
    }

    impl Recorded for PrMergeRequest {
        const OPERATION: &'static str = "pr-merge";

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                pull: _,
                level,
                remote,
                key,
            } = self;
            arguments.withheld("pull");
            arguments.value_if_given("level", level.map(|level| level.number()));
            arguments.value_if_given("remote", remote.as_ref());
            arguments.withheld_if_given("key", key.as_ref());
        }
    }

    impl Recorded for CheckRecordRequest {
        const OPERATION: &'static str = "check-record";

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                key,
                commit: _,
                result,
                base,
                submitting: to,
            } = self;
            arguments.withheld_if_given("key", key.as_ref());
            // The commit and the base are revisions as given, which the operation resolves.
            arguments.withheld("commit");
            arguments.value("result", result.name());
            arguments.withheld_if_given("base", base.as_ref());
            submitting(arguments, to);
        }
    }

    impl Recorded for VerifyRequest {
        const OPERATION: &'static str = "op-verify";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                anchor,
                hub,
                key,
            } = self;
            // An anchor is the hash of an entry, which no slice has named recordable yet.
            arguments.withheld_if_given("anchor", anchor.as_ref());
            arguments.value_if_given("hub", hub.as_ref());
            arguments.withheld_if_given("key", key.as_ref());
        }
    }

    impl Recorded for LeaseShowRequest {
        const OPERATION: &'static str = "lease-show";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                branch,
            } = self;
            self::branch(arguments, "branch", branch);
        }
    }

    impl Recorded for PrShowRequest {
        const OPERATION: &'static str = "pr-show";
        const WRITES: bool = false;

        fn arguments(&self, arguments: &mut Arguments) {
            let Self {
                repository: _,
                actor: _,
                key,
                pull: _,
                remote,
            } = self;
            arguments.withheld_if_given("key", key.as_ref());
            arguments.withheld("pull");
            arguments.value_if_given("remote", remote.as_ref());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::num::NonZeroUsize;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use stemma_core::calls::{Binding, CallOrigin, FsCallLog, ProcessId};
    use stemma_core::repository::{InitOptions, Repository};
    use stemma_core::{Actor, AllowAll};

    use super::*;
    use crate::commit::{self, CommitRequest};
    use crate::log::{self as history, LogRequest};
    use crate::op_calls::{self, OpCallsRequest};

    /// A directory that is removed when the value is dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "stemma-api-calls-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn agent() -> Actor {
        Actor::agent("claude-1", "claude-opus-5-5", "0d6f3c8e", "daniel").unwrap()
    }

    fn repository() -> Scratch {
        let dir = Scratch::new();
        let repository =
            Repository::init(&dir.0, &InitOptions::default(), &agent(), &AllowAll).unwrap();
        fs::write(dir.0.join("plan.txt"), "a secret plan\n").unwrap();
        repository
            .track(&["plan.txt".to_owned()], &agent(), &AllowAll)
            .unwrap();
        dir
    }

    fn writer(dir: &Scratch) -> CallWriter {
        CallWriter::open(
            &dir.0,
            agent(),
            Binding::Claim,
            ProcessId::from_bytes([7; 16]),
        )
        .unwrap()
    }

    fn commit_request(dir: &Scratch) -> CommitRequest {
        CommitRequest {
            repository: dir.0.clone(),
            actor: agent(),
            message: "a secret plan".to_owned(),
            take_over: false,
        }
    }

    fn log_request(dir: &Scratch) -> LogRequest {
        LogRequest {
            repository: dir.0.clone(),
            limit: NonZeroUsize::new(3),
            first_parent: false,
        }
    }

    fn entries(dir: &Scratch) -> Vec<CallEntry> {
        FsCallLog::new(dir.0.join(".stemma")).entries().unwrap()
    }

    fn commit_code(result: &Result<TakenOverCommit, Box<crate::TakenOver<Error>>>) -> u8 {
        match result {
            Ok(done) => commit::code(&done.result),
            Err(failure) => failure.result.code(),
        }
    }

    type TakenOverCommit = crate::TakenOver<stemma_core::repository::Committed>;

    /// Damage that makes the next entry fail: a name in `calls/` that is no entry.
    fn damage(dir: &Scratch) {
        let calls = dir.0.join(".stemma").join("calls");
        fs::create_dir_all(&calls).unwrap();
        fs::write(calls.join("notes"), "x").unwrap();
    }

    #[test]
    fn a_write_records_its_arguments_by_class_and_its_entries_of_the_operation_log() {
        let dir = repository();
        let writer = writer(&dir);
        let called = writer
            .call(&commit_request(&dir), commit_code, commit::commit)
            .unwrap();
        if let Err(failure) = &called.result {
            panic!("{}", failure.result);
        }
        assert!(called.unrecorded.is_none());
        let entries = entries(&dir);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.operation().as_str(), "commit");
        assert_eq!(entry.code(), 0);
        assert_eq!(entry.actor(), &agent());
        assert_eq!(entry.binding(), &Binding::Claim);
        let arguments: Vec<(&str, Option<&str>)> = entry
            .arguments()
            .iter()
            .map(|argument| (argument.name(), argument.recorded()))
            .collect();
        assert_eq!(arguments, vec![("message", None)]);
        assert!(!entry.oplog().is_empty());
        let file = fs::read_to_string(dir.0.join(".stemma/calls/000000000001")).unwrap();
        assert!(!file.contains("secret"), "{file}");
    }

    #[test]
    fn a_read_records_its_values_and_no_entry_of_the_operation_log() {
        let dir = repository();
        let writer = writer(&dir);
        let called = writer
            .call(
                &log_request(&dir),
                |result| result.as_ref().map_or_else(Error::code, |_| 0),
                history::log,
            )
            .unwrap();
        assert!(called.result.is_ok());
        let entry = &entries(&dir)[0];
        assert_eq!(entry.operation().as_str(), "log");
        assert_eq!(entry.arguments().len(), 1);
        assert_eq!(entry.arguments()[0].recorded(), Some("3"));
        assert!(entry.oplog().is_empty());
    }

    #[test]
    fn damage_refuses_the_call_before_the_operation_runs() {
        let dir = repository();
        let writer = writer(&dir);
        damage(&dir);
        let mut ran = false;
        let error = writer
            .call(&commit_request(&dir), commit_code, |request| {
                ran = true;
                commit::commit(request)
            })
            .unwrap_err();
        assert!(!ran);
        assert_eq!(error.code(), 5);
        assert!(matches!(error, Error::CallLog(_)));
    }

    #[test]
    fn a_write_whose_entry_fails_is_answered_with_code_3() {
        let dir = repository();
        let writer = writer(&dir);
        let called = writer
            .call(&commit_request(&dir), commit_code, |request| {
                let result = commit::commit(request);
                damage(&dir);
                result
            })
            .unwrap();
        assert!(called.result.is_ok());
        assert!(matches!(called.unrecorded, Some(Error::CallNotRecorded(_))));
        assert_eq!(called.code(commit_code), 3);
    }

    #[test]
    fn a_read_whose_entry_fails_is_answered_with_the_failure_of_the_log() {
        let dir = repository();
        let writer = writer(&dir);
        let error = writer
            .call(
                &log_request(&dir),
                |result| result.as_ref().map_or_else(Error::code, |_| 0),
                |request| {
                    let result = history::log(request);
                    damage(&dir);
                    result
                },
            )
            .unwrap_err();
        assert!(matches!(error, Error::CallLog(_)));
        assert_eq!(error.code(), 5);
    }

    #[test]
    fn a_failure_that_changed_nothing_keeps_its_code() {
        let dir = repository();
        let writer = writer(&dir);
        let called = writer
            .call(
                &log_request(&dir),
                |result: &Result<(), Error>| result.as_ref().map_or_else(Error::code, |()| 0),
                |_| {
                    damage(&dir);
                    Err(Error::NoCommitToTag)
                },
            )
            .unwrap();
        // The failure of the log is code 5; the failure of the operation, code 1, stays.
        assert!(matches!(called.unrecorded, Some(Error::CallLog(_))));
        assert!(matches!(called.result, Err(Error::NoCommitToTag)));
        assert_eq!(
            called.code(|result| result.as_ref().map_or_else(Error::code, |()| 0)),
            1
        );
    }

    #[test]
    fn a_failed_write_that_wrote_entries_of_the_operation_log_is_code_3() {
        let dir = repository();
        let writer = writer(&dir);
        let code = |result: &Result<TakenOverCommit, Error>| {
            result.as_ref().map_or_else(Error::code, |_| 0)
        };
        let called = writer
            .call(&commit_request(&dir), code, |request| {
                let made = commit::commit(request).map_err(|failure| failure.result)?;
                damage(&dir);
                // A failure after the commit, which is in the operation log.
                drop(made);
                Err(Error::NoCommitToTag)
            })
            .unwrap();
        assert!(matches!(called.result, Err(Error::NoCommitToTag)));
        assert!(matches!(called.unrecorded, Some(Error::CallNotRecorded(_))));
        assert_eq!(called.code(code), 3);
    }

    #[test]
    fn a_write_to_a_hub_whose_entry_fails_is_code_3() {
        let dir = repository();
        let writer = writer(&dir);
        let request = crate::push::PushRequest {
            repository: dir.0.clone(),
            actor: agent(),
            key: PathBuf::from("key"),
            remote: stemma_core::remote::RemoteName::try_new("origin").unwrap(),
            references: vec!["main".to_owned()],
            delete: Vec::new(),
        };
        let code = |result: &Result<(), Error>| result.as_ref().map_or_else(Error::code, |()| 0);
        // No entry of the operation log: the change is on the hub alone.
        let called = writer
            .call(&request, code, |_| {
                damage(&dir);
                Ok(())
            })
            .unwrap();
        assert!(matches!(called.unrecorded, Some(Error::CallNotRecorded(_))));
        assert_eq!(called.code(code), 3);
    }

    /// The arguments of every request with a class, each optional field given, a flag set, and a
    /// secret in every field whose value must stay out of the log.
    #[test]
    fn every_request_records_its_arguments_by_class() {
        use std::ffi::OsString;

        use stemma_core::remote::RemoteName;

        use crate::network::FetchRequest;
        use crate::op_log::OpLogRequest;
        use crate::push::PushRequest;
        use crate::statements::{PrShowRequest, PrSubmitRequest};
        use crate::status::StatusRequest;

        const SECRET: &str = "s3cr3t";
        let dir = PathBuf::from(SECRET);
        let key = || PathBuf::from(SECRET);
        let origin = || RemoteName::try_new("origin").unwrap();
        fn listed<R: Recorded>(request: &R) -> Vec<(String, Option<String>)> {
            let arguments = arguments_of(request).unwrap();
            let record = CallRecord::new(
                &CallOrigin {
                    actor: Actor::human("daniel").unwrap(),
                    process: ProcessId::from_bytes([1; 16]),
                    binding: Binding::Claim,
                    worktree: None,
                },
                0,
                OperationName::try_new(R::OPERATION).unwrap(),
                arguments,
                0,
                0,
                Vec::new(),
            )
            .unwrap();
            let entry = CallEntry::linked(1, None, record).unwrap();
            let text = String::from_utf8(entry.encode()).unwrap();
            assert!(!text.contains("s3cr3t"), "{text}");
            entry
                .arguments()
                .iter()
                .map(|argument| {
                    (
                        argument.name().to_owned(),
                        argument.recorded().map(str::to_owned),
                    )
                })
                .collect()
        }
        let value = |name: &str, value: &str| (name.to_owned(), Some(value.to_owned()));
        let withheld = |name: &str| (name.to_owned(), None);

        let commit = CommitRequest {
            repository: dir.clone(),
            actor: agent(),
            message: SECRET.to_owned(),
            take_over: true,
        };
        assert_eq!(
            listed(&commit),
            vec![withheld("message"), value("take-over", "true")]
        );
        let status = StatusRequest {
            repository: dir.clone(),
            actor: agent(),
            take_over: false,
        };
        assert_eq!(listed(&status), Vec::new());
        let log = LogRequest {
            repository: dir.clone(),
            limit: NonZeroUsize::new(7),
            first_parent: true,
        };
        assert_eq!(
            listed(&log),
            vec![value("first-parent", "true"), value("limit", "7")]
        );
        let op_log = OpLogRequest {
            repository: dir.clone(),
            limit: NonZeroUsize::new(9).unwrap(),
        };
        assert_eq!(listed(&op_log), vec![value("limit", "9")]);
        let op_calls = OpCallsRequest {
            repository: dir.clone(),
            limit: NonZeroUsize::new(4).unwrap(),
            session: Some(SECRET.to_owned()),
            actor: Some(SECRET.to_owned()),
            process: Some(ProcessId::from_bytes([0xab; 16])),
        };
        assert_eq!(
            listed(&op_calls),
            vec![
                withheld("actor"),
                value("limit", "4"),
                value("process", &"ab".repeat(16)),
                withheld("session"),
            ]
        );
        let fetch = FetchRequest {
            repository: dir.clone(),
            actor: agent(),
            remote: origin(),
            key: Some(key()),
        };
        assert_eq!(
            listed(&fetch),
            vec![withheld("key"), value("remote", "origin")]
        );
        let push = PushRequest {
            repository: dir.clone(),
            actor: agent(),
            key: key(),
            remote: origin(),
            references: vec![SECRET.to_owned()],
            delete: vec![SECRET.to_owned()],
        };
        assert_eq!(
            listed(&push),
            vec![
                withheld("delete"),
                withheld("key"),
                withheld("references"),
                value("remote", "origin"),
            ]
        );
        let submit = PrSubmitRequest {
            repository: dir.clone(),
            actor: agent(),
            key: Some(key()),
            pull: SECRET.to_owned(),
            remote: Some(origin()),
        };
        let expected = vec![withheld("key"), withheld("pull"), value("remote", "origin")];
        assert_eq!(listed(&submit), expected);
        let show = PrShowRequest {
            repository: dir.clone(),
            actor: Some(OsString::from(SECRET)),
            key: Some(key()),
            pull: SECRET.to_owned(),
            remote: Some(origin()),
        };
        assert_eq!(listed(&show), expected);
        let verify = crate::verify::VerifyRequest {
            repository: dir.clone(),
            anchor: Some(format!("3:b3:{}", "ab".repeat(32)).parse().unwrap()),
            hub: Some(origin()),
            key: Some(key()),
        };
        assert_eq!(
            listed(&verify),
            vec![withheld("anchor"), value("hub", "origin"), withheld("key")]
        );
        let lease = crate::lease::LeaseShowRequest {
            repository: dir.clone(),
            branch: "main".to_owned(),
        };
        assert_eq!(listed(&lease), vec![value("branch", "main")]);

        // The local writes of STEMMA-482: names are recorded, paths and messages are withheld,
        // and so is a commit ID that the store does not hold as a commit.
        use stemma_core::refs::BranchName;
        use stemma_core::repository::{Changes, Revision, SwitchTarget};
        let branch = |text: &str| BranchName::try_new(text).unwrap();
        let revision = |text: &str| text.parse::<Revision>().unwrap();
        let id = format!("b3:{}", "ab".repeat(32));
        let track = crate::track::TrackRequest {
            repository: dir.clone(),
            actor: agent(),
            paths: vec![SECRET.to_owned()],
            take_over: false,
        };
        assert_eq!(listed(&track), vec![withheld("paths")]);
        let switch = |target, changes| crate::switch::SwitchRequest {
            repository: dir.clone(),
            actor: agent(),
            target,
            changes,
            take_over: true,
        };
        assert_eq!(
            listed(&switch(
                SwitchTarget::Create {
                    name: branch("fix"),
                    start: Some(revision(&id)),
                },
                Changes::Carry,
            )),
            vec![
                value("create", "true"),
                value("name", "fix"),
                withheld("start"),
                value("take-over", "true"),
            ]
        );
        assert_eq!(
            listed(&switch(
                SwitchTarget::Detach(revision("tags/v1")),
                Changes::Discard
            )),
            vec![
                value("detach", "true"),
                value("discard", "true"),
                value("name", "tags/v1"),
                value("take-over", "true"),
            ]
        );
        let created = crate::branch::BranchRequest {
            repository: dir.clone(),
            actor: agent(),
            name: branch("side"),
            start: Some(revision("main")),
        };
        assert_eq!(
            listed(&created),
            vec![value("name", "side"), value("start", "main")]
        );
        let merge = crate::switch::MergeRequest {
            repository: dir.clone(),
            actor: agent(),
            branch: branch("feature"),
            message: Some(SECRET.to_owned()),
            take_over: false,
        };
        assert_eq!(
            listed(&merge),
            vec![value("branch", "feature"), withheld("message")]
        );
        let rebase = |target: &str| crate::switch::RebaseRequest {
            repository: dir.clone(),
            actor: agent(),
            target: revision(target),
            take_over: false,
        };
        assert_eq!(listed(&rebase("main")), vec![value("target", "main")]);
        assert_eq!(listed(&rebase(&id)), vec![withheld("target")]);

        // Text that names no branch is withheld, although the call fails anyway.
        let lease = crate::lease::LeaseShowRequest {
            repository: dir,
            branch: format!("not a branch: {SECRET}"),
        };
        assert_eq!(listed(&lease), vec![withheld("branch")]);
    }

    #[test]
    fn the_reads_of_adr_038_are_reads_and_every_other_operation_a_write() {
        use crate::network::FetchRequest;
        use crate::push::PushRequest;
        use crate::statements::{PrShowRequest, PrSubmitRequest};
        use crate::status::StatusRequest;
        for read in [
            StatusRequest::OPERATION,
            LogRequest::OPERATION,
            crate::op_log::OpLogRequest::OPERATION,
            OpCallsRequest::OPERATION,
            PrShowRequest::OPERATION,
            "diff-working-copy",
        ] {
            assert!(!is_write(read), "{read}");
        }
        for write in [
            CommitRequest::OPERATION,
            PushRequest::OPERATION,
            FetchRequest::OPERATION,
            PrSubmitRequest::OPERATION,
            "branch-create",
            "a-tool-of-a-later-program",
        ] {
            assert!(is_write(write), "{write}");
        }
    }

    #[test]
    fn a_call_over_the_limit_does_not_run_and_writes_the_line_limited() {
        let dir = repository();
        let writer = writer(&dir);
        // The default of 30 writes per minute, filled by calls of the same agent in another
        // process; the entries of another actor do not count.
        let log = FsCallLog::new(dir.0.join(".stemma"));
        let other = CallOrigin {
            process: ProcessId::from_bytes([9; 16]),
            ..writer.origin().clone()
        };
        let stranger = CallOrigin {
            actor: Actor::agent("codex-1", "gpt", "1", "daniel").unwrap(),
            ..other.clone()
        };
        let record = |origin: &CallOrigin| {
            CallRecord::new(
                origin,
                now(),
                OperationName::try_new("commit").unwrap(),
                Vec::new(),
                0,
                1,
                Vec::new(),
            )
            .unwrap()
        };
        for _ in 0..29 {
            log.append(record(&other)).unwrap();
            log.append(record(&stranger)).unwrap();
        }
        let before = entries(&dir).len();
        let called = writer
            .call(&commit_request(&dir), commit_code, commit::commit)
            .unwrap();
        assert_eq!(called.code(commit_code), 0);
        log.append(record(&other)).unwrap();
        let refused = writer
            .call(&commit_request(&dir), commit_code, commit::commit)
            .unwrap_err();
        assert_eq!(refused.code(), 6);
        let Some(LimitMet::Local(exceeded)) = refused.limit() else {
            panic!("{refused}");
        };
        assert_eq!(exceeded.limit().to_string(), "actor writes 30 minute");
        assert!(
            refused
                .to_string()
                .starts_with("limit reached: 30 writes per minute for agent claude-1; retry in "),
            "{refused}"
        );
        let json = refused.limit().unwrap().json();
        assert!(
            json.starts_with(
                r#"{"scope":"actor","class":"writes","allowed":30,"window":60,"retry_after":"#
            ),
            "{json}"
        );
        let all = entries(&dir);
        assert_eq!(all.len(), before + 3);
        let last = all.last().unwrap();
        assert_eq!(last.code(), 6);
        assert_eq!(
            last.limited().map(|l| l.to_string()).as_deref(),
            Some("actor writes 30 minute")
        );
        assert!(last.oplog().is_empty());
        assert_eq!(last.arguments().len(), 1);
        let line = op_calls::json(last);
        assert!(
            line.contains("\"code\":6,\"limited\":\"actor writes 30 minute\",\"duration_ms\":"),
            "{line}"
        );
        let passed = op_calls::json(&all[all.len() - 2]);
        assert!(passed.contains("\"limited\":null,"), "{passed}");
        // A read passes: the writes do not limit it, and 120 calls are far.
        let read = writer
            .call(&log_request(&dir), plain, history::log)
            .unwrap();
        assert_eq!(read.code(plain), 0);
    }

    #[test]
    fn damage_in_the_window_refuses_the_call_without_an_entry() {
        let dir = repository();
        let writer = writer(&dir);
        for _ in 0..4 {
            let read = writer
                .call(&log_request(&dir), plain, history::log)
                .unwrap();
            assert_eq!(read.code(plain), 0);
        }
        // The second entry is changed; the check before the call reads the tip and its link to
        // the third entry, so it passes, and only the count meets the broken link.
        let path = dir
            .0
            .join(".stemma")
            .join("calls")
            .join(format!("{:012}", 2));
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replacen("operation log", "operation status", 1)).unwrap();
        let calls = dir.0.join(".stemma").join("calls");
        let files = || fs::read_dir(&calls).unwrap().count();
        let before = (
            files(),
            format!("{:?}", history::log(&log_request(&dir)).unwrap()),
        );
        let refused = writer
            .call(&commit_request(&dir), commit_code, commit::commit)
            .unwrap_err();
        assert!(matches!(refused, Error::LimitCount { .. }), "{refused}");
        assert_eq!(refused.code(), 5);
        assert_eq!(refused.limit(), None);
        assert!(
            refused.to_string().contains("stemma op prune-calls"),
            "{refused}"
        );
        // No entry was written, and the operation did not run.
        assert_eq!(
            (
                files(),
                format!("{:?}", history::log(&log_request(&dir)).unwrap())
            ),
            before
        );
    }

    fn plain<T>(result: &Result<T, Error>) -> u8 {
        result.as_ref().map_or_else(Error::code, |_| 0)
    }

    #[test]
    fn a_429_of_a_hub_writes_the_line_limited_hub_and_counts() {
        let dir = repository();
        let writer = writer(&dir);
        let failed = writer
            .call(&log_request(&dir), plain, |_| -> Result<(), Error> {
                Err(crate::network::NetworkError::of_kind(
                    "the hub limits the requests",
                    stemma_core::failure::FailureKind::Locked,
                )
                .with_hub_limit(Some(12))
                .into())
            })
            .unwrap();
        let error = failed.result.as_ref().unwrap_err();
        assert_eq!(error.code(), 6);
        assert_eq!(
            error.limit().unwrap().json(),
            r#"{"scope":"hub","retry_after":12}"#
        );
        let last = entries(&dir).pop().unwrap();
        assert_eq!(last.limited(), Some(Limited::Hub));
        assert_eq!(last.code(), 6);
        // Without `Retry-After`, the field has no wait; with another code, there is no limit.
        let bare =
            crate::network::NetworkError::of_kind("x", stemma_core::failure::FailureKind::Locked)
                .with_hub_limit(None);
        assert_eq!(
            Error::from(bare).limit().unwrap().json(),
            r#"{"scope":"hub"}"#
        );
        let damaged =
            crate::network::NetworkError::of_kind("x", stemma_core::failure::FailureKind::Damaged)
                .with_hub_limit(Some(3));
        assert_eq!(Error::from(damaged).limit(), None);
    }

    #[test]
    fn a_policy_that_cannot_be_read_leaves_the_defaults() {
        let dir = repository();
        let writer = writer(&dir);
        assert_eq!(writer.limits(), (Limits::default(), None));
        let repository = Repository::open(&dir.0).unwrap();
        fs::write(
            dir.0.join(".stemma-policy"),
            "stemma-policy 3\nlimit actor calls 5 minute\n",
        )
        .unwrap();
        repository
            .track(&[".stemma-policy".to_owned()], &agent(), &AllowAll)
            .unwrap();
        let _policy = repository.commit("policy", &agent(), &AllowAll).unwrap();
        // A changed limit acts from the next request.
        let (limits, warning) = writer.limits();
        assert_eq!(warning, None);
        assert!(limits
            .iter()
            .any(|limit| limit.to_string() == "actor calls 5 minute"));
        fs::write(dir.0.join(".stemma-policy"), "stemma-policy 9\n").unwrap();
        let _broken = repository.commit("broken", &agent(), &AllowAll).unwrap();
        let (limits, warning) = writer.limits();
        assert_eq!(limits, Limits::default());
        assert!(warning.is_some_and(|warning| warning.contains("the defaults hold")));
    }

    #[test]
    fn a_commit_id_given_as_a_revision_is_recorded_when_the_store_holds_it_as_a_commit() {
        use stemma_core::repository::{Revision, SwitchTarget};
        let dir = repository();
        let committed = Repository::open(&dir.0)
            .unwrap()
            .commit("plan", &agent(), &AllowAll)
            .unwrap();
        let commit = committed.commit.to_string();
        let recorded = |target: &str| {
            let request = crate::switch::RebaseRequest {
                repository: dir.0.clone(),
                actor: agent(),
                target: target.parse::<Revision>().unwrap(),
                take_over: false,
            };
            arguments_of(&request).unwrap()[0]
                .recorded()
                .map(str::to_owned)
        };
        assert_eq!(recorded(&commit), Some(commit.clone()));
        // An ID that the store does not hold as a commit is withheld.
        assert_eq!(recorded(&format!("b3:{}", "ab".repeat(32))), None);
        // The same rule holds for the start of a new branch and the target of a detach.
        let switch = crate::switch::SwitchRequest {
            repository: dir.0.clone(),
            actor: agent(),
            target: SwitchTarget::Detach(commit.parse().unwrap()),
            changes: stemma_core::repository::Changes::Carry,
            take_over: false,
        };
        let arguments = arguments_of(&switch).unwrap();
        let name = arguments.iter().find(|a| a.name() == "name").unwrap();
        assert_eq!(name.recorded(), Some(commit.as_str()));
    }

    #[test]
    fn arguments_that_do_not_parse_are_recorded_with_code_2() {
        let dir = repository();
        let entry = writer(&dir).unparsed("commit", Instant::now()).unwrap();
        assert_eq!(entry.code(), 2);
        assert!(entry.arguments().is_empty());
    }

    #[test]
    fn op_calls_lists_the_newest_first_and_filters() {
        let dir = repository();
        let first = writer(&dir);
        let other = CallWriter::open(
            &dir.0,
            Actor::agent("claude-2", "m", "s2", "daniel").unwrap(),
            Binding::Entry,
            ProcessId::from_bytes([8; 16]),
        )
        .unwrap();
        let read =
            |result: &Result<history::Log, Error>| result.as_ref().map_or_else(Error::code, |_| 0);
        first.call(&log_request(&dir), read, history::log).unwrap();
        other.call(&log_request(&dir), read, history::log).unwrap();
        first.call(&log_request(&dir), read, history::log).unwrap();
        let request = |session: Option<&str>, process: Option<ProcessId>| OpCallsRequest {
            repository: dir.0.clone(),
            limit: NonZeroUsize::new(10).unwrap(),
            session: session.map(str::to_owned),
            actor: None,
            process,
        };
        let all = op_calls::op_calls(&request(None, None)).unwrap();
        let numbers: Vec<u64> = all.entries().iter().map(CallEntry::number).collect();
        assert_eq!(numbers, vec![3, 2, 1]);
        let session = op_calls::op_calls(&request(Some("s2"), None)).unwrap();
        assert_eq!(session.entries().len(), 1);
        let process =
            op_calls::op_calls(&request(None, Some(ProcessId::from_bytes([7; 16])))).unwrap();
        assert_eq!(process.entries().len(), 2);
        let line = op_calls::json(&all.entries()[2]);
        assert!(
            line.starts_with("{\"schema\":1,\"number\":1,")
                && line.contains("\"previous\":null")
                && line.contains("\"arguments\":[{\"name\":\"limit\",\"value\":\"3\"}]")
                && line.ends_with("\"oplog\":[]}\n"),
            "{line}"
        );
    }
}
