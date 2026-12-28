//! The `stemma` command line. It is a thin layer over `stemma-api`: it reads the arguments, calls
//! the operation in the layer, and prints the result with the types of `stemma-core` (ADR-002,
//! ADR-009, ADR-034).

mod cli;
mod op_log;

use std::process::ExitCode;

fn main() -> ExitCode {
    cli::main()
}
