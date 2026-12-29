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

use std::fmt::Display;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use stemma_core::calls::{
    Argument, Binding, CallEntry, CallEntryError, CallLogError, CallOrigin, CallRecord, FsCallLog,
    ProcessId,
};
use stemma_core::oplog::{capture_written, OperationName};
use stemma_core::Actor;

use crate::{discover, Error};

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
        })
    }

    /// What every entry of this writer holds about the process.
    pub fn origin(&self) -> &CallOrigin {
        &self.origin
    }

    /// Runs one call (ADR-037, decision 5). Before the operation runs, the log is checked: damage
    /// refuses the call with code 5, a failure of the storage with code 1, and the operation does
    /// not run, also for a write. After the operation, and before the answer, the entry is written
    /// with the arguments of the request, the code that `code` gives for the outcome, the
    /// duration, and the numbers of the entries of the operation log that the operation wrote,
    /// as the core reports them ([`capture_written`]).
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
    /// [`Error::CallLog`] if the check fails, or if the entry of a read cannot be written.
    pub fn call<R: Recorded, T, E>(
        &self,
        request: &R,
        code: impl FnOnce(&Result<T, E>) -> u8,
        run: impl FnOnce(&R) -> Result<T, E>,
    ) -> Result<Called<T, E>, Error> {
        let start = Instant::now();
        self.log.check().map_err(Error::CallLog)?;
        let (result, written) = capture_written(|| run(request));
        let answered = code(&result);
        let recorded = arguments_of(request)
            .map_err(CallLogError::Entry)
            .and_then(|arguments| {
                self.append(R::OPERATION, arguments, answered, start, written.clone())
            });
        let error = match recorded {
            Ok(_) => {
                return Ok(Called {
                    result,
                    unrecorded: None,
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
                });
            }
            Err(error) => error,
        };
        if !written.is_empty() || (R::WRITES && result.is_ok()) {
            return Ok(Called {
                result,
                unrecorded: Some(Error::CallNotRecorded(error)),
            });
        }
        match result {
            Ok(_) => Err(Error::CallLog(error)),
            Err(failure) => Ok(Called {
                result: Err(failure),
                unrecorded: Some(Error::CallLog(error)),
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
        self.append(operation, Vec::new(), 2, start, Vec::new())
            .map_err(Error::CallLog)
    }

    fn append(
        &self,
        operation: &str,
        arguments: Vec<Argument>,
        code: u8,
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

/// The classes of the arguments of the requests of the layer (ADR-037, decision 6).
mod classes {
    use super::{Arguments, Recorded};
    use crate::commit::CommitRequest;
    use crate::log::LogRequest;
    use crate::network::FetchRequest;
    use crate::op_calls::OpCallsRequest;
    use crate::op_log::OpLogRequest;
    use crate::push::PushRequest;
    use crate::statements::{PrShowRequest, PrSubmitRequest};
    use crate::status::StatusRequest;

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
            repository: dir,
            actor: Some(OsString::from(SECRET)),
            key: Some(key()),
            pull: SECRET.to_owned(),
            remote: Some(origin()),
        };
        assert_eq!(listed(&show), expected);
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
