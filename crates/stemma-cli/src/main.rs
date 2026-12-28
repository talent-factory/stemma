//! The `stemma` command line. It is a thin layer over `stemma-api` and `stemma-core`: it reads the
//! arguments, calls the operation in the layer (or, for a command without `--json`, the core), and
//! prints the result (ADR-002, ADR-009, ADR-034).

mod cli;
mod op_log;

use std::process::ExitCode;

fn main() -> ExitCode {
    cli::main()
}
