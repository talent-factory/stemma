//! `stemma-mcp`: the MCP server of Stemma over stdio (ADR-035, decision 10).

use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use stemma_api::agent::{start, StartRequest};
use stemma_api::ACTOR_ENV;
use stemma_mcp::Server;

/// The MCP server of Stemma: offers the operations of one working copy as tools to an agent, over
/// stdio, in the revision 2026-07-28 of MCP.
///
/// A host starts it from its configuration, one entry per working copy and actor, for example
/// with the command `stemma-mcp` and the arguments `--actor "agent claude-1
/// model=claude-opus-5-5 session=<id> sponsor=daniel" -C /path/to/working-copy`. The process
/// reads one JSON-RPC message per line on its standard input and writes each answer as one line
/// on its standard output; warnings go to its standard error stream, the log of the host.
///
/// At its start it checks the session of the actor (no `:` or `/`), the key (none on a hardware
/// token), the binding in an enforcing repository, where the key signs a random nonce to prove
/// that the server holds it, and the owner of the working copy unless `--read-only` is given;
/// each failure ends it with code 1 and a message that names the case.
/// Every tool call writes an entry of the call log, which `stemma op calls` lists.
#[derive(Debug, Parser)]
#[command(name = "stemma-mcp", version, verbatim_doc_comment)]
struct Args {
    /// A directory of the working copy: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The actor of every call: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// The key file that signs and signs in for every call: the private key, or the public key
    /// of a key in the ssh-agent; in an enforcing repository it must be an active key of the
    /// actor that the server proves it holds, and a server that is not read-only needs it
    #[arg(long, value_name = "FILE")]
    key: Option<PathBuf>,

    /// Offer only the tools that change nothing (`readOnlyHint`); the server then starts without
    /// a key and on a working copy of another owner
    #[arg(long)]
    read_only: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let actor = match stemma_api::actor(args.actor) {
        Ok(actor) => actor,
        Err(error) => return fail(&error, 1),
    };
    let started = match start(&StartRequest {
        repository: args.repository.clone(),
        actor: actor.clone(),
        key: args.key.clone(),
        read_only: args.read_only,
    }) {
        Ok(started) => started,
        Err(error) => return fail(&error, error.code()),
    };
    let server = Server::new(
        args.repository,
        actor,
        args.key,
        args.read_only,
        started.writer,
    );
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        // Bytes, not a `String`: a line that is not UTF-8 is a malformed message, which gets a
        // parse error and does not end the server.
        match stdin.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => return fail(&format!("cannot read the input: {error}"), 1),
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        if let Some(answer) = server.handle(&line) {
            let written = writeln!(stdout, "{answer}").and_then(|()| stdout.flush());
            if let Err(error) = written {
                return fail(&format!("cannot write the answer: {error}"), 1);
            }
        }
    }
    ExitCode::SUCCESS
}

fn fail(error: &dyn std::fmt::Display, code: u8) -> ExitCode {
    // The one result that is dropped on purpose: if stderr is closed, there is no channel left.
    let _ = writeln!(io::stderr(), "stemma-mcp: {error}");
    ExitCode::from(code)
}
