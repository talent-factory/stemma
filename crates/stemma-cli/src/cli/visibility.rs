//! `remote visibility`: a human owner makes the repository of a remote public or private on its
//! hub (ADR-030, decision 22, STEMMA-364).
//!
//! The operation, its JSON, and its exit codes are in the layer
//! (`stemma_api::visibility`); this module reads the arguments and prints the result.
//!
//! Exit codes (chapter 12): 0 when the hub holds the statement; 1 for a change to public of a
//! namespace repository, for a refusal of the hub (`namespace-repository`, `private-only`,
//! `unchanged`, `key`, `not-owner`, `no-main`, `frozen`, and `previous -`, which says that the
//! statements of the hub went back), a renamed repository, a statement that cannot be signed, a
//! hub that cannot be reached or gives no answer of the protocol with another status, and a
//! gateway that fails (502) after the statement was sent, as it may have passed the statement
//! on; 2 for a usage error; 5 for damage of the configuration of the remote; 6 for
//! `previous <hash>`, when another owner changed the visibility first, for a hub that is busy
//! (503), limits the requests (429), or fails as a gateway (502) before the statement was sent,
//! and for a sign-in that the hub refused: a later call can succeed.

use std::io::Write;
use std::path::PathBuf;

use clap::{Args, ValueEnum};

use stemma_core::protocol::namespace::Visibility;
use stemma_core::remote::RemoteName;

use super::network::{parse_remote_name, Common};
use super::statements::write_out;
use super::{actor, CliError};

/// A visibility on the command line.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum VisibilityArg {
    /// Everyone may read the repository, also without a token
    Public,
    /// Only who holds a right may read the repository
    Private,
}

impl From<VisibilityArg> for Visibility {
    fn from(visibility: VisibilityArg) -> Self {
        match visibility {
            VisibilityArg::Public => Self::Public,
            VisibilityArg::Private => Self::Private,
        }
    }
}

#[derive(Debug, Args)]
pub(super) struct RemoteVisibilityArgs {
    #[command(flatten)]
    common: Common,

    /// The key file of a human owner by the register at the tip of `main` on the hub, which
    /// signs in and signs the statement, with `ssh-keygen -Y sign`: the private key, whose public
    /// key is KEY_FILE.pub, or the public key if `ssh-agent` holds the private one
    #[arg(long, value_name = "KEY_FILE")]
    key: PathBuf,

    /// Write the result as JSON (ADR-018)
    #[arg(long)]
    json: bool,

    /// The name of the remote
    #[arg(value_name = "REMOTE", value_parser = parse_remote_name)]
    remote: RemoteName,

    /// The visibility to set
    #[arg(value_name = "VISIBILITY")]
    visibility: VisibilityArg,
}

/// `remote visibility`: signs and submits a visibility statement for the repository of the
/// remote, after the last one that the hub holds; the operation is
/// `stemma_api::visibility::remote_visibility`.
pub(super) fn remote_visibility(
    args: RemoteVisibilityArgs,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let set =
        stemma_api::visibility::remote_visibility(&stemma_api::visibility::VisibilityRequest {
            actor: actor(args.common.actor)?,
            repository: args.common.repository,
            key: args.key,
            remote: args.remote,
            visibility: Visibility::from(args.visibility),
        })?;
    let text = if args.json {
        set.json()
    } else {
        format!(
            "Set the visibility of the repository {} of the remote `{}` to {}\n\
             Held by the hub as statement {}; it reaches this clone with the next fetch\n",
            set.repository,
            set.remote,
            set.visibility,
            set.held.number()
        )
    };
    write_out(out, &text)
}
