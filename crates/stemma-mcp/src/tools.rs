//! The tools of the server (ADR-035, decisions 1 to 3): their definitions, the parsing of their
//! arguments into a request of `stemma-api`, and their answers as an envelope (decision 6).
//!
//! Every call of a known tool goes through the writer of the call log (ADR-037, decision 2): a
//! call whose arguments do not match its tool writes its entry with code 2 and no argument, and
//! every other call writes its entry after the operation, before the answer.

use std::ffi::OsString;
use std::fmt::Display;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Instant;

use serde_json::{json, Map, Value};
use stemma_api::calls::{Arguments, Recorded};
use stemma_api::commit::{self, CommitRequest};
use stemma_api::log::{self, Log, LogRequest};
use stemma_api::op_log::{self, OpLog, OpLogRequest};
use stemma_api::statements::{self, PrShowRequest, PrShown};
use stemma_api::status::{self, StatusRequest};
use stemma_api::{Error, TakenOver};
use stemma_core::remote::RemoteName;

use crate::Server;

/// The default of `limit` in a tool, where the command line shows all items (ADR-035,
/// decision 8).
const DEFAULT_LIMIT: usize = 50;
/// The largest `limit` that a tool takes.
const MAX_LIMIT: usize = 500;

/// What every description of a tool says about the codes (ADR-035, decision 7; ADR-038,
/// decision 7).
const CODES: &str = "The answer is an envelope: `code` is the exit code of the command line \
     (0 success; 1 failure; 2 invalid arguments; 3 made, but not finished: read the message; 5 \
     damage, do not retry; 6 a lock is held or a limit is reached, retry later), `result` the \
     object of `--json`, `message` what the command line writes to its error stream, and \
     `limit`, with code 6 only, the limit that was reached and `retry_after` in seconds. A \
     failure that has a cause carries `cause` as well, never inside `result`: its `kind` and the \
     fields of that kind; for a kind you do not know, act on `code`.";

/// The next step for each kind of cause that the tools of this list can meet (ADR-039,
/// decision 8): recommendations, not rules of the core.
const CAUSE_STEPS: &str = "`locked`: call again after a short wait, a few times; then report. \
     `stale`: a reference moved between the read and the swap; for the reference \
     `working-copy`, another call saved the working copy first: call again; for a branch, read \
     it with `log` and rebase your work onto it or start a branch of your own, and report to \
     your human if no tool of yours can. `not-owner`: stop and report to your human; never take \
     over.";

/// A tool of the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// `log`: the history of the working copy.
    Log,
    /// `op_log`: the newest entries of the operation log.
    OpLog,
    /// `status`: saves the tracked files and reports the changes.
    Status,
    /// `commit`: records the working copy as a commit.
    Commit,
    /// `pr_show`: a pull request and its statements.
    PrShow,
}

impl Tool {
    /// Every tool, in the order of the list.
    pub const ALL: [Self; 5] = [
        Self::Log,
        Self::OpLog,
        Self::Status,
        Self::Commit,
        Self::PrShow,
    ];

    /// The name of the tool: the command in snake case (ADR-035, decision 1).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::OpLog => "op_log",
            Self::Status => "status",
            Self::Commit => "commit",
            Self::PrShow => "pr_show",
        }
    }

    /// The operation of the layer, as the line `operation` of the call log names it.
    fn operation(self) -> &'static str {
        match self {
            Self::Log => LogCall::OPERATION,
            Self::OpLog => OpLogCall::OPERATION,
            Self::Status => StatusRequest::OPERATION,
            Self::Commit => CommitRequest::OPERATION,
            Self::PrShow => PrShowRequest::OPERATION,
        }
    }

    /// `readOnlyHint`: whether the tool changes nothing. `status` takes a snapshot, so it is not
    /// read-only (ADR-035, decision 3).
    #[must_use]
    pub fn read_only(self) -> bool {
        matches!(self, Self::Log | Self::OpLog | Self::PrShow)
    }

    /// `openWorldHint`: whether the tool may speak to a hub.
    fn open_world(self) -> bool {
        matches!(self, Self::PrShow)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Log => "History",
            Self::OpLog => "Operation log",
            Self::Status => "Status of the working copy",
            Self::Commit => "Commit",
            Self::PrShow => "Show a pull request",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Log => {
                "The commits of the history from the working-copy commit, each before its \
                 parents, as `stemma log --json`. `limit` bounds the list (default 50, at most \
                 500), and `truncated` says whether more commits exist."
            }
            Self::OpLog => {
                "The newest entries of the operation log, newest first, as `stemma op log \
                 --json`. `limit` bounds the list (default 50, at most 500), and `truncated` \
                 says whether older entries exist. It writes nothing."
            }
            Self::Status => {
                "Saves the tracked files of the working copy as a snapshot and reports the \
                 conflicts, the changes, the untracked files, and the leftovers, as `stemma \
                 status --json`."
            }
            Self::Commit => {
                "Records the working copy as a commit on the current branch with `message`, as \
                 `stemma commit --json`. A change since the last call is part of the commit."
            }
            Self::PrShow => {
                "A pull request of this clone and its statements, as `stemma pr show --json`. \
                 `pull` is its number in this clone or a prefix of the hash of its opening. With \
                 `remote`, the hub of that remote is read as well, with the key of the server; \
                 nothing is written."
            }
        }
    }

    fn input_schema(self) -> Value {
        let limit = json!({
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_LIMIT,
            "default": DEFAULT_LIMIT,
            "description": "The number of items at most.",
        });
        let properties = match self {
            Self::Log => json!({
                "limit": limit,
                "first_parent": {
                    "type": "boolean",
                    "default": false,
                    "description": "Follow only the first parent of a merge.",
                },
            }),
            Self::OpLog => json!({ "limit": limit }),
            Self::Status => json!({}),
            Self::Commit => json!({
                "message": { "type": "string", "description": "The message of the commit." },
            }),
            Self::PrShow => json!({
                "pull": {
                    "type": "string",
                    "description": "The number of the pull request in this clone, or a prefix \
                                    of the hash of its opening.",
                },
                "remote": {
                    "type": "string",
                    "description": "The remote whose hub is read as well.",
                },
            }),
        };
        let required: &[&str] = match self {
            Self::Commit => &["message"],
            Self::PrShow => &["pull"],
            _ => &[],
        };
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }

    /// The schema of `result`: the object of `--json`, or the list of its objects.
    fn result_schema(self) -> Value {
        let object = |fields: &[&str]| {
            json!({
                "type": "object",
                "properties": { "schema": { "type": "integer", "const": 1 } },
                "required": fields,
            })
        };
        match self {
            Self::Log => json!({
                "type": "array",
                "items": object(&[
                    "schema", "commit", "working_copy", "parents", "change", "author", "time",
                    "message", "conflict",
                ]),
            }),
            Self::OpLog => json!({
                "type": "array",
                "items": object(&["schema", "number", "kind", "time", "actor"]),
            }),
            Self::Status => object(&[
                "schema",
                "clean",
                "conflicts",
                "changes",
                "untracked",
                "leftovers",
            ]),
            Self::Commit => object(&["schema", "commit", "branch", "resumed"]),
            Self::PrShow => object(&[
                "schema",
                "pull",
                "id",
                "branch",
                "head",
                "state",
                "opener",
                "repository",
                "remote",
                "statements",
            ]),
        }
    }

    /// The schema of the envelope of every answer (ADR-035, decision 6).
    fn output_schema(self) -> Value {
        let mut properties = json!({
            "schema": { "type": "integer", "const": 1 },
            "code": {
                "type": "integer",
                "description": "The exit code of the command line: 0 success; 1 failure; 2 \
                                invalid arguments; 3 made, but not finished: read the message; \
                                5 damage, do not retry; 6 a lock is held or a limit is reached, \
                                retry later.",
            },
            "result": self.result_schema(),
            "message": {
                "type": "string",
                "description": "What the command line writes to its error stream; present \
                                whenever `code` is not 0.",
            },
            "cause": {
                "type": "object",
                "properties": { "kind": { "type": "string" } },
                "required": ["kind"],
                "description": format!(
                    "The cause of a failure as data (ADR-039): `kind` and the fields of that \
                     kind, the object that the command line writes with `--json` in its line \
                     `{{\"schema\":1,\"cause\":{{...}}}}`; present only on a failure that has \
                     one and ends with the code of its kind. {CAUSE_STEPS}"
                ),
            },
        });
        properties["limit"] = json!({
            "type": "object",
            "description": "The limit that was reached, with code 6 only: `scope` is `actor`, \
                            `sponsor`, or `hub`; `class` (`calls` or `writes`), `allowed`, and \
                            `window` in seconds name a limit of this server; `retry_after` is \
                            the wait in seconds before a call can pass, absent if a hub named \
                            none.",
            "properties": {
                "scope": { "type": "string", "enum": ["actor", "sponsor", "hub"] },
                "class": { "type": "string", "enum": ["calls", "writes"] },
                "allowed": { "type": "integer", "minimum": 1 },
                "window": { "type": "integer", "enum": [60, 3600] },
                "retry_after": { "type": "integer", "minimum": 0 },
            },
            "required": ["scope"],
        });
        if matches!(self, Self::Log | Self::OpLog) {
            properties["truncated"] = json!({
                "type": "boolean",
                "description": "Whether more items exist than `limit`.",
            });
        }
        json!({
            "type": "object",
            "properties": properties,
            "required": ["schema", "code"],
        })
    }

    /// The definition of the tool in `tools/list`.
    #[must_use]
    pub fn definition(self) -> Value {
        let mut annotations = json!({
            "title": self.title(),
            "readOnlyHint": self.read_only(),
            "openWorldHint": self.open_world(),
        });
        if !self.read_only() {
            // No tool of this list removes anything: every earlier state stays in the store and
            // the operation log (ADR-035, decision 3).
            annotations["destructiveHint"] = json!(false);
        }
        // A tool that takes a snapshot can fail with a cause; its description names the steps.
        let description = if matches!(self, Self::Status | Self::Commit) {
            format!("{} {CODES} {CAUSE_STEPS}", self.summary())
        } else {
            format!("{} {CODES}", self.summary())
        };
        json!({
            "name": self.name(),
            "title": self.title(),
            "description": description,
            "inputSchema": self.input_schema(),
            "outputSchema": self.output_schema(),
            "annotations": annotations,
        })
    }

    /// Runs the tool with `arguments` and answers with its envelope.
    pub(crate) fn call(self, server: &Server, arguments: Option<&Value>) -> Value {
        let start = Instant::now();
        let parsed = Given::of(arguments).and_then(|given| self.parse(server, given));
        match parsed {
            Ok(request) => request.run(server),
            Err(problem) => {
                let mut envelope = Envelope::new(2);
                envelope.say(format!("invalid arguments: {problem}"));
                // The call changed nothing, so it keeps its code 2 if its entry cannot be written,
                // and the failure of the log is part of the message (ADR-037, decision 5).
                if let Err(error) = server.writer.unparsed(self.operation(), start) {
                    envelope.say(error);
                }
                envelope.value()
            }
        }
    }

    fn parse(self, server: &Server, mut given: Given) -> Result<Request, String> {
        let request = match self {
            Self::Log => Request::Log(LogCall {
                limit: given.limit()?,
                first_parent: given.flag("first_parent")?,
            }),
            Self::OpLog => Request::OpLog(OpLogCall {
                limit: given.limit()?,
            }),
            Self::Status => Request::Status(StatusRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                take_over: false,
            }),
            Self::Commit => Request::Commit(CommitRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                message: given.required_text("message")?,
                take_over: false,
            }),
            Self::PrShow => {
                let pull = given.required_text("pull")?;
                let remote = given
                    .text("remote")?
                    .map(|name| {
                        RemoteName::try_new(&name)
                            .map_err(|error| format!("`remote` is not a remote name: {error}"))
                    })
                    .transpose()?;
                // The key of the server signs in to the hub of `remote` only; without it, the
                // request has none, so the call log names no key that the call did not use.
                let key = remote.as_ref().and(server.key.clone());
                Request::PrShow(PrShowRequest {
                    repository: server.repository.clone(),
                    actor: Some(OsString::from(server.actor.to_string())),
                    key,
                    pull,
                    remote,
                })
            }
        };
        given.finish()?;
        Ok(request)
    }
}

/// The arguments of a call, taken one by one; [`Given::finish`] refuses the rest.
struct Given(Map<String, Value>);

impl Given {
    fn of(arguments: Option<&Value>) -> Result<Self, String> {
        match arguments {
            None | Some(Value::Null) => Ok(Self(Map::new())),
            Some(Value::Object(map)) => Ok(Self(map.clone())),
            Some(_) => Err("`arguments` is not a JSON object".to_owned()),
        }
    }

    /// `limit` as given, or `None` without it.
    fn limit(&mut self) -> Result<Option<usize>, String> {
        match self.0.remove("limit") {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok())
                .filter(|limit| (1..=MAX_LIMIT).contains(limit))
                .map(Some)
                .ok_or_else(|| format!("`limit` is not an integer from 1 to {MAX_LIMIT}")),
        }
    }

    fn flag(&mut self, name: &str) -> Result<bool, String> {
        match self.0.remove(name) {
            None => Ok(false),
            Some(Value::Bool(set)) => Ok(set),
            Some(_) => Err(format!("`{name}` is not a boolean")),
        }
    }

    fn text(&mut self, name: &str) -> Result<Option<String>, String> {
        match self.0.remove(name) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(format!("`{name}` is not a string")),
        }
    }

    fn required_text(&mut self, name: &str) -> Result<String, String> {
        self.text(name)?
            .ok_or_else(|| format!("`{name}` is required"))
    }

    fn finish(self) -> Result<(), String> {
        match self.0.keys().next() {
            None => Ok(()),
            Some(name) => Err(format!("the tool has no argument `{name}`")),
        }
    }
}

/// The bound of a list: the `limit` of the call, or [`DEFAULT_LIMIT`].
fn bound(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT)
}

/// The arguments of `log` as the tool takes them. The layer is asked for one commit more than
/// `limit`, to know whether the list is cut off; the call log records the `limit` of the call.
#[derive(Debug)]
struct LogCall {
    /// The `limit` of the call, if it gave one; [`bound`] is the bound that applies.
    limit: Option<usize>,
    first_parent: bool,
}

impl Recorded for LogCall {
    const OPERATION: &'static str = LogRequest::OPERATION;
    const WRITES: bool = false;

    fn arguments(&self, arguments: &mut Arguments) {
        let Self {
            limit,
            first_parent,
        } = self;
        arguments.value_if_given("limit", *limit);
        arguments.flag("first-parent", *first_parent);
    }
}

impl LogCall {
    /// Asks the layer for one commit more than `limit`.
    // The error is the one of the layer, which its own operations return unboxed as well.
    #[allow(clippy::result_large_err)]
    fn run(&self, repository: &Path) -> Result<Log, Error> {
        log::log(&LogRequest {
            repository: repository.to_owned(),
            limit: NonZeroUsize::new(bound(self.limit) + 1),
            first_parent: self.first_parent,
        })
    }
}

/// The arguments of `op_log` as the tool takes them, as for [`LogCall`].
#[derive(Debug)]
struct OpLogCall {
    /// The `limit` of the call, if it gave one; [`bound`] is the bound that applies.
    limit: Option<usize>,
}

impl Recorded for OpLogCall {
    const OPERATION: &'static str = OpLogRequest::OPERATION;
    const WRITES: bool = false;

    fn arguments(&self, arguments: &mut Arguments) {
        let Self { limit } = self;
        arguments.value_if_given("limit", *limit);
    }
}

impl OpLogCall {
    /// Asks the layer for one entry more than `limit`.
    // The error is the one of the layer, which its own operations return unboxed as well.
    #[allow(clippy::result_large_err)]
    fn run(&self, repository: &Path) -> Result<OpLog, Error> {
        op_log::op_log(&OpLogRequest {
            repository: repository.to_owned(),
            limit: NonZeroUsize::MIN.saturating_add(bound(self.limit)),
        })
    }
}

/// A call whose arguments were parsed.
enum Request {
    Log(LogCall),
    OpLog(OpLogCall),
    Status(StatusRequest),
    Commit(CommitRequest),
    PrShow(PrShowRequest),
}

impl Request {
    // The error is the one of the layer, which its own operations return unboxed as well.
    #[allow(clippy::result_large_err)]
    fn run(&self, server: &Server) -> Value {
        let writer = &server.writer;
        let envelope = match self {
            Self::Log(call) => {
                let code = |result: &Result<Log, Error>| plain_code(result);
                answer(
                    writer.call(call, code, |call| call.run(&server.repository)),
                    code,
                    |log, envelope| {
                        envelope.list(log.items().map(|item| item.json()), bound(call.limit));
                    },
                )
            }
            Self::OpLog(call) => {
                let code = |result: &Result<OpLog, Error>| plain_code(result);
                answer(
                    writer.call(call, code, |call| call.run(&server.repository)),
                    code,
                    |log, envelope| {
                        envelope.list(log.items().map(|item| item.json()), bound(call.limit));
                    },
                )
            }
            Self::Status(request) => answer(
                writer.call(request, taken_over_code(status::code), status::status),
                taken_over_code(status::code),
                |reported, envelope| {
                    let status = &reported.result;
                    envelope.object(&status::json(status));
                    if let Some(saved) = &status.snapshot {
                        if let Some(late) = &saved.late {
                            envelope.say(format!(
                                "the tracked files were saved as entry {} of the operation log, \
                                 but flushing failed: {late}; the saved state may not survive a \
                                 crash, and running the command again does not make it durable",
                                saved.entry.number()
                            ));
                        }
                    }
                },
            ),
            Self::Commit(request) => answer(
                writer.call(request, taken_over_code(commit::code), commit::commit),
                taken_over_code(commit::code),
                |committed, envelope| {
                    let result = &committed.result;
                    envelope.object(&commit::json(result));
                    if result.resumed {
                        envelope.say(
                            "warning: this call finished a commit that had stopped; its message \
                             was not used, and what changed since the stop is not in that commit",
                        );
                    }
                    if let Some(late) = &result.late {
                        envelope.say(format!(
                            "committed {} on {}, but flushing failed: {late}; the commit may not \
                             survive a crash, and it must not be repeated",
                            result.commit, result.branch
                        ));
                    }
                },
            ),
            Self::PrShow(request) => {
                let code = |result: &Result<PrShown, Error>| plain_code(result);
                answer(
                    writer.call(request, code, statements::pr_show),
                    code,
                    |shown, envelope| envelope.object(&shown.json()),
                )
            }
        };
        envelope.value()
    }
}

/// The code of an operation whose success is code 0.
fn plain_code<T>(result: &Result<T, Error>) -> u8 {
    result.as_ref().map_or_else(Error::code, |_| 0)
}

/// The code of an operation that may take the working copy over, from the code of its result.
fn taken_over_code<T>(
    of: impl Fn(&T) -> u8 + Copy,
) -> impl Fn(&Result<TakenOver<T>, Box<TakenOver<Error>>>) -> u8 + Copy {
    move |result| match result {
        Ok(done) => of(&done.result),
        Err(failure) => failure.result.code(),
    }
}

/// A failure that [`answer`] can name in the message.
trait Failure {
    fn error(&self) -> &Error;
}

impl Failure for Error {
    fn error(&self) -> &Error {
        self
    }
}

impl Failure for Box<TakenOver<Error>> {
    fn error(&self) -> &Error {
        &self.result
    }
}

/// The envelope of a call that went through the writer of the call log.
fn answer<T, E: Failure>(
    called: Result<stemma_api::calls::Called<T, E>, Error>,
    code: impl FnOnce(&Result<T, E>) -> u8,
    success: impl FnOnce(&T, &mut Envelope),
) -> Envelope {
    let called = match called {
        Ok(called) => called,
        // The log could not take the entry: the operation did not run, or a read is answered
        // without its result (ADR-037, decision 5).
        // A limit refused the call, and the operation did not run (ADR-038, decision 7).
        Err(error) => {
            let mut envelope = Envelope::new(error.code());
            envelope.limit(&error);
            envelope.fail(&error);
            return envelope;
        }
    };
    let mut envelope = Envelope::new(called.code(code));
    match &called.result {
        Ok(result) => success(result, &mut envelope),
        Err(failure) => {
            envelope.limit(failure.error());
            envelope.fail(failure.error());
        }
    }
    if let Some(unrecorded) = &called.unrecorded {
        envelope.say(unrecorded);
    }
    if let Some(warning) = &called.warning {
        envelope.say(warning);
    }
    envelope
}

/// The answer of a tool: `{"schema", "code", "result", "message", "truncated", "cause",
/// "limit"}` (ADR-035, decision 6; ADR-038, decision 7; ADR-039, decision 4).
#[derive(Debug)]
struct Envelope {
    code: u8,
    result: Option<Value>,
    messages: Vec<String>,
    truncated: Option<bool>,
    /// The cause of the failure, next to `result` and never inside it.
    cause: Option<Value>,
    /// The limit that the call met, with code 6 only (ADR-038, decision 7).
    limit: Option<Value>,
}

impl Envelope {
    fn new(code: u8) -> Self {
        Self {
            code,
            result: None,
            messages: Vec::new(),
            truncated: None,
            cause: None,
            limit: None,
        }
    }

    /// The field `limit` for a failure that met a limit: the local one or that of a hub. It
    /// stands with code 6 only (ADR-038, decision 7): a call that changed something and whose
    /// entry failed is code 3, and its envelope carries no `limit`.
    fn limit(&mut self, error: &Error) {
        if self.code != 6 {
            return;
        }
        if let Some(limit) = error.limit() {
            match serde_json::from_str(&limit.json()) {
                Ok(value) => self.limit = Some(value),
                Err(error) => self.unreadable(&error),
            }
        }
    }

    /// A line of the message, as the command line writes it to its error stream.
    fn say(&mut self, text: impl Display) {
        self.messages.push(format!("stemma: {text}"));
    }

    /// The failure `error`: its line of the message, and its cause if it has one, the same object
    /// that the command line writes with `--json` (ADR-034, decision 2). A cause stands only with
    /// the code of its kind, as [`Error::failure_cause`] gives it: when the entry of the call
    /// could not be written and the answer ends with code 3, the code decides, and the envelope
    /// has none.
    fn fail(&mut self, error: &Error) {
        self.say(error);
        if let Some(cause) = error
            .failure_cause()
            .filter(|cause| cause.code() == self.code)
        {
            // `Cause::json` quotes every string itself, so a failure here is a fault of the
            // program, as in `unreadable`.
            match serde_json::from_str(&cause.json()) {
                Ok(value) => self.cause = Some(value),
                Err(error) => self.say(format!("the cause of the failure is not JSON: {error}")),
            }
        }
    }

    /// The object of `--json` as the result.
    fn object(&mut self, text: &str) {
        match serde_json::from_str(text) {
            Ok(value) => self.result = Some(value),
            Err(error) => self.unreadable(&error),
        }
    }

    /// At most `limit` objects of `--json` as the result, and whether one more exists.
    fn list(&mut self, lines: impl Iterator<Item = String>, limit: usize) {
        let mut items = Vec::new();
        let mut truncated = false;
        for line in lines {
            if items.len() == limit {
                truncated = true;
                break;
            }
            match serde_json::from_str(&line) {
                Ok(value) => items.push(value),
                Err(error) => return self.unreadable(&error),
            }
        }
        self.result = Some(Value::Array(items));
        self.truncated = Some(truncated);
    }

    /// The layer wrote an object that is not JSON, which is a fault of the program: the layer
    /// writes every object with its own encoder. The entry of the call is written by then and
    /// keeps the code of the operation; the answer says code 1 at least and has no result.
    fn unreadable(&mut self, error: &serde_json::Error) {
        self.code = self.code.max(1);
        self.say(format!("the result of the operation is not JSON: {error}"));
    }

    fn value(self) -> Value {
        let mut envelope = json!({
            "schema": stemma_api::json::JSON_SCHEMA,
            "code": self.code,
        });
        if let Some(result) = self.result {
            envelope["result"] = result;
        }
        if !self.messages.is_empty() {
            envelope["message"] = json!(self.messages.join("\n"));
        }
        if let Some(truncated) = self.truncated {
            envelope["truncated"] = json!(truncated);
        }
        if let Some(cause) = self.cause {
            envelope["cause"] = cause;
        }
        if let Some(limit) = self.limit {
            envelope["limit"] = limit;
        }
        envelope
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use stemma_api::calls::{is_write, Called};
    use stemma_core::calls::CallLogError;
    use stemma_core::refs::{LockHolder, RefError};
    use stemma_core::repository::UpdateError;

    use super::*;

    /// The envelope of a call that failed on a held lock, whose entry met `unrecorded`.
    fn answered(unrecorded: Error) -> Value {
        let called: Called<(), Error> = Called {
            result: Err(locked()),
            unrecorded: Some(unrecorded),
            warning: None,
        };
        answer(Ok(called), plain_code, |(), _| {}).value()
    }

    /// A failure of `tag` on a held lock, whose cause is `locked` with code 6.
    fn locked() -> Error {
        Error::Tag(UpdateError::Refs(RefError::Locked {
            path: PathBuf::from(".stemma/refs.lock"),
            holder: LockHolder::ThisProcess,
        }))
    }

    #[test]
    fn a_failure_carries_its_cause_only_with_the_code_of_its_kind() {
        let error = locked();
        let mut envelope = Envelope::new(error.code());
        envelope.fail(&error);
        let value = envelope.value();
        assert_eq!(
            value["cause"],
            json!({ "kind": "locked", "file": ".stemma/refs.lock" })
        );
        assert!(value.get("result").is_none(), "{value}");
        // The call changed something and its entry could not be written: the answer ends with
        // 3, and the code decides, so it has no cause; the message still names the failure.
        let unwritten = || CallLogError::Io {
            operation: "write",
            path: PathBuf::from(".stemma/calls/1"),
            source: io::Error::other("disk full"),
        };
        let value = answered(Error::CallNotRecorded(unwritten()));
        assert_eq!(value["code"], json!(3), "{value}");
        assert!(value.get("cause").is_none(), "{value}");
        assert!(value["message"].as_str().unwrap().contains("refs.lock"));
        // The call changed nothing: it keeps its code and its cause, and the failure of the log
        // is a further line of the message.
        let value = answered(Error::CallLog(unwritten()));
        assert_eq!(value["code"], json!(6), "{value}");
        assert_eq!(value["cause"]["kind"], json!("locked"), "{value}");
        assert!(value["message"].as_str().unwrap().starts_with("stemma: "));
    }

    #[test]
    fn every_tool_is_counted_in_the_class_of_adr_038() {
        for tool in Tool::ALL {
            // `status` is a read of ADR-038, though it takes a snapshot and so has no
            // `readOnlyHint`; `commit` is the one write among the tools.
            assert_eq!(
                is_write(tool.operation()),
                tool == Tool::Commit,
                "{}",
                tool.name()
            );
            if tool.read_only() {
                assert!(!is_write(tool.operation()), "{}", tool.name());
            }
        }
    }
}
