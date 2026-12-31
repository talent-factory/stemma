//! The MCP server of Stemma (ADR-035): the operations of `stemma-api` as tools, over stdio.
//!
//! The process is bound at its start to one working copy and one actor, and to the key and the
//! mode that its options give ([`stemma_api::agent::start`]); a request names none of them
//! (ADR-034, decision 5). It speaks the revision 2026-07-28 of MCP: no sessions and no
//! handshake, every request carries its protocol version in `_meta`. A message is one line of
//! JSON-RPC 2.0 on the standard input, and an answer one line on the standard output, which
//! carries nothing else; warnings go to the standard error stream, which a host keeps as its log.
//!
//! The server answers `server/discover`, `tools/list`, `tools/call`, and `ping`. An unknown tool
//! and a malformed request are protocol errors; every other failure of a tool is a result with
//! `isError` and the code of ADR-018 in its envelope (decisions 6 and 7).

mod tools;

use std::path::PathBuf;

use serde_json::{json, Map, Value};
use stemma_api::calls::CallWriter;
use stemma_core::Actor;

pub use tools::Tool;

/// The revision of MCP that the server speaks.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

const PARSE_ERROR: i64 = -32_700;
const INVALID_REQUEST: i64 = -32_600;
const METHOD_NOT_FOUND: i64 = -32_601;
const INVALID_PARAMS: i64 = -32_602;
const UNSUPPORTED_VERSION: i64 = -32_022;

/// A server bound to one working copy, one actor, its key, and its mode.
#[derive(Debug)]
pub struct Server {
    /// The working copy, as `-C` gives it.
    pub(crate) repository: PathBuf,
    /// The actor of every call.
    pub(crate) actor: Actor,
    /// The key that signs and signs in.
    pub(crate) key: Option<PathBuf>,
    /// Whether only the tools with `readOnlyHint` are offered.
    pub(crate) read_only: bool,
    /// The writer of the call log, which every tool call goes through (ADR-037).
    pub(crate) writer: CallWriter,
}

impl Server {
    /// A server for a process that passed its start checks.
    #[must_use]
    pub fn new(
        repository: PathBuf,
        actor: Actor,
        key: Option<PathBuf>,
        read_only: bool,
        writer: CallWriter,
    ) -> Self {
        Self {
            repository,
            actor,
            key,
            read_only,
            writer,
        }
    }

    /// The tools that this process offers: all of them, or with `--read-only` those with
    /// `readOnlyHint` (ADR-035, decision 9); without `--key`, none that signs every call
    /// ([`Tool::needs_key`]). The list is fixed for the life of the process.
    pub fn tools(&self) -> impl Iterator<Item = Tool> + '_ {
        Tool::ALL
            .into_iter()
            .filter(|tool| !self.read_only || tool.read_only())
            .filter(|tool| self.key.is_some() || !tool.needs_key())
    }

    /// Answers one line of the input: the answer as one line of JSON, or `None` for a
    /// notification, which gets no answer. A line that is not JSON, also one that is not UTF-8,
    /// is answered with a parse error.
    #[must_use]
    pub fn handle(&self, line: &[u8]) -> Option<String> {
        let answer = match serde_json::from_slice::<Value>(line) {
            Ok(message) => self.message(&message)?,
            Err(error) => failure(&Value::Null, PARSE_ERROR, &format!("parse error: {error}")),
        };
        Some(answer.to_string())
    }

    fn message(&self, message: &Value) -> Option<Value> {
        let Some(object) = message.as_object() else {
            return Some(failure(
                &Value::Null,
                INVALID_REQUEST,
                "a message is a JSON object",
            ));
        };
        let id = object.get("id");
        let method = object.get("method").and_then(Value::as_str);
        let is_response = object.contains_key("result") || object.contains_key("error");
        let Some(id) = id else {
            // A notification gets no answer.
            return None;
        };
        if method.is_none() && is_response {
            // An answer of the client is never answered (JSON-RPC 2.0).
            return None;
        }
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Some(failure(
                &Value::Null,
                INVALID_REQUEST,
                "the `id` of a request is a string or an integer",
            ));
        }
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(failure(id, INVALID_REQUEST, "`jsonrpc` is not \"2.0\""));
        }
        let Some(method) = method else {
            return Some(failure(id, INVALID_REQUEST, "a request has a `method`"));
        };
        let empty = Map::new();
        let params = match object.get("params") {
            None => &empty,
            Some(Value::Object(params)) => params,
            Some(_) => {
                return Some(failure(id, INVALID_PARAMS, "`params` is a JSON object"));
            }
        };
        if let Err(answer) = check_meta(id, params) {
            return Some(answer);
        }
        let result = match method {
            "server/discover" => Ok(self.discover()),
            "tools/list" => Ok(self.list()),
            "tools/call" => self.call(params),
            "ping" => Ok(json!({ "resultType": "complete" })),
            other => Err((METHOD_NOT_FOUND, format!("the method `{other}` is unknown"))),
        };
        Some(match result {
            Ok(mut result) => {
                result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            }
            Err((code, message)) => failure(id, code, &message),
        })
    }

    fn discover(&self) -> Value {
        json!({
            "resultType": "complete",
            "supportedVersions": [PROTOCOL_VERSION],
            "capabilities": { "tools": {} },
            "instructions": INSTRUCTIONS,
            // The answer depends on the options of this process only.
            "ttlMs": 0,
            "cacheScope": "private",
        })
    }

    fn list(&self) -> Value {
        let tools: Vec<Value> = self.tools().map(Tool::definition).collect();
        json!({
            "resultType": "complete",
            "tools": tools,
            // The list is fixed for the life of the process (ADR-035, decision 9), but a host
            // may start the next process with other options.
            "ttlMs": 0,
            "cacheScope": "private",
        })
    }

    fn call(&self, params: &Map<String, Value>) -> Result<Value, (i64, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((INVALID_PARAMS, "`tools/call` needs a `name`".to_owned()));
        };
        let Some(tool) = self.tools().find(|tool| tool.name() == name) else {
            let hidden = Tool::ALL.iter().find(|tool| tool.name() == name);
            let message = if hidden.is_some_and(|tool| !self.read_only || tool.read_only()) {
                format!("the tool `{name}` is not offered by a server started without `--key`")
            } else if hidden.is_some() {
                format!("the tool `{name}` is not offered by a server started with `--read-only`")
            } else {
                format!("the tool `{name}` is unknown")
            };
            return Err((INVALID_PARAMS, message));
        };
        let envelope = tool.call(self, params.get("arguments"));
        let text = envelope.to_string();
        let is_error = envelope["code"] != json!(0);
        Ok(json!({
            "resultType": "complete",
            "content": [{ "type": "text", "text": text }],
            "structuredContent": envelope,
            "isError": is_error,
        }))
    }
}

/// Checks the fields of `_meta` that every request carries (revision 2026-07-28).
fn check_meta(id: &Value, params: &Map<String, Value>) -> Result<(), Value> {
    let meta = params.get("_meta").and_then(Value::as_object);
    let version = meta
        .and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"))
        .and_then(Value::as_str);
    let capabilities = meta
        .and_then(|meta| meta.get("io.modelcontextprotocol/clientCapabilities"))
        .is_some_and(Value::is_object);
    let Some(version) = version else {
        return Err(failure(
            id,
            INVALID_PARAMS,
            "the request has no `io.modelcontextprotocol/protocolVersion` in `_meta`",
        ));
    };
    if version != PROTOCOL_VERSION {
        return Err(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": UNSUPPORTED_VERSION,
                "message": "Unsupported protocol version",
                "data": { "supported": [PROTOCOL_VERSION], "requested": version },
            },
        }));
    }
    if !capabilities {
        return Err(failure(
            id,
            INVALID_PARAMS,
            "the request has no `io.modelcontextprotocol/clientCapabilities` in `_meta`",
        ));
    }
    Ok(())
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

fn server_info() -> Value {
    json!({ "name": "stemma-mcp", "version": env!("CARGO_PKG_VERSION") })
}

/// What the server tells a host about itself in `server/discover`.
const INSTRUCTIONS: &str = "Stemma version control, bound to one working copy and one actor. \
     Every tool answers with an envelope: `code` is the exit code of the command line (0 \
     success, 1 failure, 2 invalid arguments, 3 made but not finished: read the message, 5 \
     damage: do not retry, 6 a lock is held or a limit is reached: retry later, but report at \
     once on `locked` with `retry` false), `result` the \
     object of `--json`, `message` what the command line writes to its error stream, `limit`, \
     with code 6 only, the limit that was reached, `retry_after` in seconds, and, after a 429 of \
     a hub to a tool that wrote its statement first, `retry_tool`, the tool to call instead of \
     the same one, and `cause`, on a failure that has one, its `kind` and the fields of that kind \
     (the description of each tool that writes, and the description of `cause` in the output \
     schema of every tool, name the kinds and the next step for each), so \
     that the cases of one code differ without reading the message; for a kind you do not know, \
     act on `code`. Calls are limited per actor, as the policy of the repository sets it.";
