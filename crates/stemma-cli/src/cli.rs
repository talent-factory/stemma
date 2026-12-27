//! Arguments, the actor, and the commands.
//!
//! Exit codes: 0 for success, 1 for a command that fails, 2 for arguments that are wrong (the code
//! of the argument parser), 4 for `diff --exit-code` when a file differs, 5 for damage, 6 for a
//! held lock (both below), and 3 for a command that has done its work but could not finish: the
//! repository or the change exists, but flushing it to disk failed, or (for `track`, `commit`,
//! `tag`, `branch`, and `op restore`) writing the result failed after the work was made, or a
//! `commit` moved one of its two pointers and not the other, or a `branch -m` moved some of its
//! pointers and not all. A script must not remove or repeat what such a command made; only the
//! next `commit` after a half-made one finishes it, and the message of that call is not used.
//! The exception is an `op restore` that moved some pointers and not all: it is code 3, and the
//! same `op restore` run again moves the rest. Running `status` again is safe, but it
//! finds nothing to save and so does not make an unflushed snapshot durable.
//!
//! A `purge` that stopped after its journal was written is code 3 as well, and so is a
//! `purge --apply` that finds the journal of another purge and an `--abort` that is refused after
//! the entry of the purge: until `purge --resume` (or `--abort`) has run, no other command
//! writes. A `purge --apply`, `--resume`, or `--abort` that has done its work but could not flush
//! the removal of the journal, or whose result cannot be written, is code 3 too; a closed pipe is
//! no failure there, as the log names the entry of a purge, an abort leaves the repository as it
//! was before the purge, and nothing can undo either.
//!
//! A command that only reads (`log`, `op log`, `status`, `tag` and `branch` without a name, `op
//! restore --dry-run`, `switch --dry-run`, and `purge` without `--apply`, `--resume`, or `--abort`)
//! has made nothing by its output, so a failed write of its output is code 1; some of the output
//! may already be written, and a script discards it. A closed pipe is not a failure, and it does
//! not hide an error of flushing that comes after the output. The one exception is a closed pipe
//! after an `op restore` that was made: the output is the only place that names its entry, so it is
//! code 3. An `op restore` writes its result before an error that follows a restore that was made,
//! as `commit` does.
//!
//! Two more codes split code 1 (ADR-018, [`FailureKind`]). Code 5 is damage: the log, a
//! reference file, or an object is not as it must be, or the chain does not match an anchor; a
//! retry does not help. Code 6 is a held lock, or a log whose writer lost every number race; a
//! later call can succeed. Code 4 is not among them: `diff --exit-code` ends with it when a file
//! differs. Code 3 takes precedence when a result exists but is incomplete or not durable (a
//! pointer moved only partly, a flush failed, the output that alone names the result could not be
//! written), whatever the cause was; a snapshot that came first and was followed by another
//! failure keeps the code of that failure. Most errors of `init` and of opening a repository stay
//! at 1.
//!
//! `switch` and `rebase` follow `op restore`: a stop after their entry is code 1 and the same call
//! run again finishes it, a stop after some of the pointers is code 3, and the snapshot that came
//! first stays in the log when a later step fails.
//!
//! `worktree remove` follows them: a stop after its snapshot and before its own entry keeps the
//! code of the stop, a stop after its entry is code 3, and so is a failed flush of that snapshot.
//!
//! Codes 1, 5, and 6 can leave two traces. A write that fails after its entry is in the operation
//! log (`track`, `commit`, `tag`, `branch`, `op restore`, `UpdateError::MoveFailed`) leaves an entry for a move that
//! did not happen, which `op log` marks as such. For `op restore` the files may be written then,
//! and no pointer moved: the same call run again completes it. And a command that saves the
//! tracked files first leaves that entry (`snapshot`) when it fails afterwards: `commit` when it
//! is refused for nothing to commit or for a branch that moved, or cannot read the log to tell a
//! stopped commit from a restored working copy, `status` when it cannot read the
//! repository or write its output, `op restore` when a later step fails, and `purge --apply`
//! when the purge cannot be planned or started after it, and `worktree remove` when it is refused
//! (untracked files without `--force`, say) after the files were saved. The message of such a
//! failure names the entry, and repeating the command is safe.
//!
//! A snapshot that moved the pointer and could not flush it, or that moved one pointer and stopped,
//! is code 3: for `worktree remove` with the entry of the snapshot, for `status` after the
//! status is written, for `commit` without a commit (it can be repeated), for `op restore` after
//! the restore is made, for `purge --apply` before the purge, and for `track` as the other flush
//! errors.
//!
//! A failing command prints `stemma: <message>`, a complete message (see the crate documentation
//! of `stemma-core`). The argument parser prints its own errors.

use std::collections::BTreeSet;
use std::env;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::{self, Path, PathBuf};
use std::process::{self, ExitCode, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use clap::error::ErrorKind;
use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand};

// The accounts of a hub (STEMMA-341).
mod account;
// The report on what a key did on a hub (STEMMA-314).
mod activity;
// The commands above a repository (STEMMA-322).
mod namespace;
// The commands of the anchors (STEMMA-313).
mod anchors;
mod network;
mod purge_remote;
mod push;
mod review;
// The statements of a pull request on a hub (STEMMA-312).
mod statements;
// The visibility of a repository (STEMMA-364).
mod visibility;

use crate::op_log::{self, JSON_SCHEMA};
use stemma_core::conflict::AnyCommit;
use stemma_core::diff::Edit;
use stemma_core::failure::{Classify, FailureKind};
use stemma_core::history::{self, HistoryError, Parents};
use stemma_core::moved::{moved_lines, MovedLines};
use stemma_core::object::{CommitId, ObjectId, METADATA_DIR};
use stemma_core::oplog::{self, EntryHash, OpLogError};
use stemma_core::refs::{BranchName, Head, RefError};
use stemma_core::register::{self, Bound, Identity, IdentityKind, Mode, Register, Role};
use stemma_core::repository::{
    normalize_path_in, ApplyPurgeError, Changes, CommitError, Committed, Comparison, Content, Diff,
    DiffError, Discovered, FollowPurgeError, FollowPurgePlan, Handled, InitError, InitOptions,
    MergeBranchError, MergeKind, Merged, MovedAway, OpenError, Planned, PurgeError, PurgePlan,
    Purged, RebaseError, Rebased, Repository, ReservedPrefix, RestoreError, RestorePlan, Revision,
    RevisionError, SnapshotError, StatementsVerified, Status, StatusError, SwitchError, SwitchPlan,
    SwitchTarget, Switched, TagPolicy, TrackError, Tracking, UpdateError, WorktreeBranch,
    WorktreeError, BRANCH_PREFIX, REMOTE_PREFIX, TAG_PREFIX,
};
use stemma_core::signature::{self, PayloadKind, PublicKey, Signature, SshKeygen};
use stemma_core::{Actor, ActorParseError, AllowAll};

/// How many of the files that `worktree remove --force` deleted with the directory the output
/// lists; it names the number of the others.
const DISCARDED_LISTED: usize = 20;

/// The name of the environment variable that holds the actor.
const ACTOR_ENV: &str = "STEMMA_ACTOR";

#[derive(Debug, Parser)]
#[command(
    name = "stemma",
    version,
    about = "A version control system for humans and agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create an empty repository
    Init(InitArgs),
    /// Take an existing open repository to the enforcing mode; there is no way back
    Enforce(EnforceArgs),
    /// Track files: from now on a snapshot saves them
    Track(TrackArgs),
    /// Name the working-copy commit and start a new one
    Commit(CommitArgs),
    /// Change the branch that HEAD names, or detach HEAD; the working-copy changes move along, or
    /// --discard drops them
    Switch(SwitchArgs),
    /// Replay the commits of the current branch on a target, and move the branch to the result
    Rebase(RebaseArgs),
    /// Merge a branch into the branch that HEAD names: a fast-forward if HEAD's branch is behind,
    /// nothing if the branch is merged already, otherwise a merge commit
    Merge(MergeArgs),
    /// Show what the working copy changes and which files are not tracked
    Status(StatusArgs),
    /// Show the changes between two commits, or between a commit and the working copy
    Diff(DiffArgs),
    /// Show the commits that lead to the working-copy commit, children before parents
    Log(LogArgs),
    /// Create a tag, a name for a commit that never moves, or delete one; without a name, list the
    /// tags
    Tag(TagArgs),
    /// Create a branch, rename one, or delete one; without arguments, list the branches
    Branch(BranchArgs),
    /// Show the operation log
    Op {
        #[command(subcommand)]
        command: OpCommand,
    },
    /// Change the actor register of an enforcing repository: add, retire, or revoke a key, or add
    /// a human or an agent
    Register {
        #[command(subcommand)]
        command: RegisterCommand,
    },
    /// Open, close, approve, and merge pull requests, and list them
    Pr {
        #[command(subcommand)]
        command: review::PrCommand,
    },
    /// Write and list the results of checks
    Check {
        #[command(subcommand)]
        command: review::CheckCommand,
    },
    /// Show, take, release, and override the lease of a branch
    Lease {
        #[command(subcommand)]
        command: review::LeaseCommand,
    },
    /// Remove a secret from the history and the log; without --apply, only show what it would do
    Purge(PurgeArgs),
    /// Add a second working copy of the repository on its own branch, list the worktrees, or remove
    /// one
    Worktree {
        #[command(subcommand)]
        command: WorktreeCommand,
    },
    // The network (STEMMA-305).
    /// Add, list, and remove the remotes, and pin a new key of the hub of one
    Remote {
        #[command(subcommand)]
        command: network::RemoteCommand,
    },
    /// Make a new repository from one on a hub, with the remote `origin` and the branch `main`
    Clone(network::CloneArgs),
    /// Bring the remote references of a remote to the state of its hub; moves no local branch
    Fetch(network::FetchArgs),
    /// Create, move, or delete branches, and create or delete tags, on the hub of a remote,
    /// under one signature; moves the remote references after the receipt of the hub
    Push(push::PushArgs),
    // The report on what a key did on a hub (STEMMA-314).
    /// List what a key did on the hub of a remote in a range of record numbers: the record
    /// entries and the statements that it signed, and the moves of `main` that rested on them;
    /// changes nothing
    Activity(activity::ActivityArgs),
    // The accounts of a hub (ADR-030, STEMMA-341).
    /// Bind a key to an account of a hub, or remove one from it, through the identity provider
    /// of the hub; needs no repository and writes nothing
    Account {
        #[command(subcommand)]
        command: account::AccountCommand,
    },
    // The commands above a repository (ADR-027, ADR-030, STEMMA-322).
    /// Reserve a namespace on a hub, create its repositories, list them and their owner
    /// overrides, and, as an owner of the namespace, show its state, grant and withdraw rights,
    /// rename it, rename, delete, restore, freeze, and unfreeze repositories, and set "private
    /// only"; needs no repository and writes nothing
    Namespace {
        #[command(subcommand)]
        command: namespace::NamespaceCommand,
    },
}

#[derive(Debug, Subcommand)]
enum RegisterCommand {
    /// Add a key to an identity, for a rotation: the new key first, then retire the old one
    AddKey(RegisterKeyArgs),
    /// Retire a key: it signs nothing new, and what it signed before stays valid
    Retire(RegisterKeyArgs),
    /// Revoke a key that may be compromised: only the log entries before it count, and its
    /// approvals are void
    Revoke(RegisterKeyArgs),
    /// Add an agent with its own entry: its key, its role, and its human sponsor with their
    /// co-signature (made by `register cosign`)
    AddAgent(RegisterAddAgentArgs),
    /// Sign, as the sponsor, the entry of an agent; the signature goes to the standard output
    Cosign(RegisterCosignArgs),
    /// Add a further human with an entry of their own: their key and their role
    AddHuman(RegisterAddHumanArgs),
}

#[derive(Debug, Args)]
struct RegisterAddHumanArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The file of the Ed25519 public key of the new human (a `.pub` file), of the type
    /// `ssh-ed25519` or `sk-ssh-ed25519@openssh.com` (the type for a key on a hardware token)
    #[arg(value_name = "KEY_FILE")]
    key_file: PathBuf,

    /// The identifier of the new human, who has no entry in the register yet
    #[arg(long, value_name = "ID")]
    human: String,

    /// The role of the new human: `member` or `owner`
    #[arg(long, value_name = "ROLE", default_value = "member")]
    role: String,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. Only an owner adds a human
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Args)]
struct RegisterAddAgentArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The file of the Ed25519 public key of the agent (a `.pub` file), of the type
    /// `ssh-ed25519` or `sk-ssh-ed25519@openssh.com` (the type for a key on a hardware token)
    #[arg(value_name = "KEY_FILE")]
    key_file: PathBuf,

    /// The identifier of the agent: one entry for each lasting agent identity
    #[arg(long, value_name = "ID")]
    agent: String,

    /// The identifier of the human sponsor, who has an entry in the register
    #[arg(long, value_name = "ID")]
    sponsor: String,

    /// The role of the agent; it cannot exceed the role of the sponsor, and an agent is never an
    /// owner
    #[arg(long, value_name = "ROLE", default_value = "member")]
    role: String,

    /// The file with the co-signature that `register cosign` made
    #[arg(long, value_name = "SIGNATURE_FILE")]
    cosign: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. Only an owner adds an agent
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Args)]
struct RegisterCosignArgs {
    /// The key file of the sponsor for `ssh-keygen -Y sign`: the private key, or the public key
    /// if `ssh-agent` holds it
    #[arg(value_name = "KEY_FILE")]
    key_file: PathBuf,

    /// The identifier of the agent
    #[arg(long, value_name = "ID")]
    agent: String,

    /// The role of the agent in its entry
    #[arg(long, value_name = "ROLE", default_value = "member")]
    role: String,

    /// The sponsor, a human: `human <id>`; the default is the actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Args)]
struct RegisterKeyArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The file of an Ed25519 public key (a `.pub` file), of the type
    /// `ssh-ed25519` or `sk-ssh-ed25519@openssh.com` (the type for a key on a hardware token)
    #[arg(value_name = "KEY_FILE")]
    key_file: PathBuf,

    /// The identity that holds the key, as `human <id>` or `agent <id>`; the default is the
    /// actor. Only an owner changes the entry of another identity
    #[arg(long, value_name = "IDENTITY")]
    identity: Option<String>,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Subcommand)]
enum WorktreeCommand {
    /// Add a worktree in PATH with a branch checked out; a branch is checked out in one worktree
    /// only
    Add(WorktreeAddArgs),
    /// List the worktrees: name, path, branch, and owner
    List(WorktreeListArgs),
    /// Remove a linked worktree: its directory and its state; its branch and commits stay
    Remove(WorktreeRemoveArgs),
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("target").required(true).multiple(false).args(["branch", "new_branch"])
))]
#[command(override_usage = "stemma worktree add [OPTIONS] <PATH> <BRANCH|--branch <NEW>>")]
struct WorktreeAddArgs {
    /// The directory of the new worktree: it does not exist, or it is empty. It may not lie in
    /// another worktree or hold one
    #[arg(value_name = "PATH")]
    path: PathBuf,

    /// The existing branch to check out; no other worktree may have it checked out
    #[arg(value_name = "BRANCH")]
    branch: Option<BranchName>,

    /// Make the branch NEW at the commit that HEAD leads to, and check it out
    #[arg(short = 'b', long = "branch", value_name = "NEW")]
    new_branch: Option<BranchName>,

    /// The owner of the new working copy, `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; by default the actor
    #[arg(long, value_name = "ACTOR")]
    owner: Option<OsString>,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Args)]
struct WorktreeRemoveArgs {
    /// The name of the worktree, or the path of its directory; `worktree list` shows both
    #[arg(value_name = "WORKTREE")]
    worktree: String,

    /// Also remove the files in the directory that the working-copy commit does not track
    #[arg(long)]
    force: bool,

    /// Remove the state of a worktree whose directory is gone and whose owner is another actor;
    /// only a human may. `status --take-over` cannot run in a directory that is gone. The entry
    /// names the former owner. With a directory, run `status --take-over` there first
    #[arg(long)]
    take_over: bool,

    /// A directory of the repository: the one that contains `.stemma`, or one below it. The
    /// command may not run in the worktree that it removes
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Args)]
struct WorktreeListArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,
}

#[derive(Debug, Args)]
struct TagArgs {
    /// The name of the tag, with the rules of a branch name; without it, the tags are listed
    #[arg(value_name = "NAME")]
    name: Option<BranchName>,

    /// Delete the tag NAME instead of creating it, for a tag that was set wrongly; the tag can be
    /// set again afterwards
    #[arg(short = 'd', long, requires = "name", conflicts_with = "commit")]
    delete: bool,

    /// The ID of the commit to tag, `b3:` and 64 hexadecimal digits; by default the commit that
    /// HEAD leads to (the tip of its branch)
    #[arg(value_name = "COMMIT", requires = "name")]
    commit: Option<ObjectId>,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required to create or
    /// delete a tag unless the environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Write JSON objects instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BranchArgs {
    /// The name of the branch to create, with the rules of a branch name; without it, the
    /// branches are listed. The new branch is not switched to
    #[arg(value_name = "NAME", conflicts_with_all = ["rename", "delete"])]
    name: Option<BranchName>,

    /// Where the new branch starts, as for `switch -c`: a branch, a tag, a remote reference
    /// (`remotes/REMOTE/heads/NAME` or `remotes/REMOTE/tags/NAME`), or a commit (`b3:` and 64
    /// hexadecimal digits); by default the commit that HEAD leads to (the tip of its branch). A
    /// name that is a branch and a tag is refused: write `heads/NAME` or `tags/NAME`
    #[arg(value_name = "START", requires = "name", value_parser = parse_revision)]
    start: Option<Revision>,

    /// Rename the branch OLD to NEW. A HEAD that names OLD names NEW afterwards; NEW must not
    /// exist
    #[arg(
        short = 'm',
        long = "move",
        num_args = 2,
        action = clap::ArgAction::Set,
        value_names = ["OLD", "NEW"],
        conflicts_with = "delete"
    )]
    rename: Option<Vec<BranchName>>,

    /// Delete the branch NAME, whether it is merged or not; never the branch that HEAD names.
    /// `op restore` brings the branch back
    #[arg(short = 'd', long, value_name = "NAME")]
    delete: Option<BranchName>,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required to create,
    /// rename, or delete a branch unless the environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Args)]
struct PurgeArgs {
    /// The ID of the blob that holds the secret, `b3:` and 64 hexadecimal digits
    #[arg(
        value_name = "BLOB",
        required_unless_present_any = ["resume", "abort", "follow"],
        conflicts_with_all = ["resume", "abort", "follow"]
    )]
    blob: Option<ObjectId>,

    /// Follow the purges of `main` on the hub of this remote that a fetch recorded: derive the
    /// blobs from the old and the new history, and purge them all in one purge only if the
    /// rewrite gives the new history
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with_all = ["resume", "abort", "remote"]
    )]
    follow: Option<stemma_core::remote::RemoteName>,

    /// Purge: rewrite the history, replace the entries by stubs, and delete the objects; a purge
    /// cannot be undone
    #[arg(long, conflicts_with_all = ["resume", "abort"])]
    apply: bool,

    /// Set each tag that points to a rewritten commit again at the commit that the purge leaves;
    /// without it, such a tag refuses the purge. A tag never moves otherwise
    #[arg(long, conflicts_with_all = ["resume", "abort"])]
    move_tags: bool,

    /// Finish a purge that stopped, from its journal
    #[arg(long, conflicts_with = "abort")]
    resume: bool,

    /// Undo a purge that stopped before its entry was written
    #[arg(long)]
    abort: bool,

    /// Purge the hub of this remote first and then this clone: `main` of the hub moves to its
    /// rewritten tip with a signed purge statement, the other references of the hub that hold
    /// the blob move or are deleted, and the local purge follows the receipt
    #[arg(
        long,
        value_name = "REMOTE",
        value_parser = network::parse_remote_name,
        conflicts_with_all = ["resume", "abort"]
    )]
    remote: Option<stemma_core::remote::RemoteName>,

    /// The reason of a purge of the hub, which every reader of the repository sees; one line.
    /// Required with `--remote` and `--apply`
    #[arg(long, value_name = "TEXT", requires = "remote")]
    reason: Option<String>,

    /// The key file of the owner who purges the hub, for `ssh-keygen -Y sign`: it signs the
    /// purge statement, the ref update, the anchor, and the sign-in. Required with `--remote`
    /// and `--apply`
    #[arg(long, value_name = "KEY_FILE", requires = "remote")]
    key: Option<PathBuf>,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>`; an agent may not purge. Required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,
}

#[derive(Debug, Subcommand)]
enum OpCommand {
    /// List the entries of the operation log, newest first
    Log(OpLogArgs),
    /// Put back the state before an entry: HEAD, the working copy, and the branches it moved
    Restore(OpRestoreArgs),
    /// Check the hash chain of the whole log, and print the anchor of its last entry if that is in
    /// the chain
    Verify(OpVerifyArgs),
    // The anchors (STEMMA-313).
    /// Send the anchor of the last entry of the log to the hub of a remote, without a push, and
    /// keep its confirmation
    Anchor(anchors::OpAnchorArgs),
}

#[derive(Debug, Args)]
struct OpVerifyArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// An anchor that an earlier `op verify` printed, `<number>:<hash>`, kept outside the
    /// repository: the entry with the number must still have the hash
    #[arg(long, value_name = "NUMBER:HASH")]
    anchor: Option<Anchor>,

    // The anchors of a hub (STEMMA-313).
    /// Check the log also against the anchors that the hub of this remote holds for it
    #[arg(long, value_name = "REMOTE", value_parser = network::parse_remote_name)]
    hub: Option<stemma_core::remote::RemoteName>,

    /// The key file of the actor for the sign-in of a remote that asks for one, with `--hub`
    #[arg(long, value_name = "KEY_FILE", requires = "hub")]
    key: Option<PathBuf>,
}

/// An entry and the hash that it had when `op verify` printed it (ADR-011). Its text is
/// `<number>:<hash>`, which `op verify` prints and `--anchor` reads.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    number: u64,
    hash: EntryHash,
}

impl fmt::Display for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.number, self.hash)
    }
}

impl FromStr for Anchor {
    type Err = String;

    /// Reads the canonical form only, as `Display` writes it.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (number, hash) = text
            .split_once(':')
            .ok_or_else(|| "expected `<number>:<hash>`, such as `12:b3:…`".to_owned())?;
        let number = number
            .parse::<u64>()
            .ok()
            // The canonical form only: no sign, no leading zero, and not 0.
            .filter(|parsed| *parsed >= 1 && parsed.to_string() == number)
            .ok_or_else(|| format!("`{number}` is not the number of an entry"))?;
        let hash = EntryHash::from_str(hash).map_err(|error| format!("invalid hash: {error}"))?;
        Ok(Self { number, hash })
    }
}

#[derive(Debug, Args)]
struct OpRestoreArgs {
    /// The number of the entry whose old values are put back; `op log` lists the numbers
    #[arg(value_name = "NUMBER")]
    number: u64,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Restore although the log and the references do not show whether the entry took effect
    #[arg(long)]
    force: bool,

    /// Show what would be restored and write nothing, not even a snapshot of the working copy
    #[arg(long)]
    dry_run: bool,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. The snapshot and the restore are made by this actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long, conflicts_with = "dry_run")]
    take_over: bool,
}

#[derive(Debug, Args)]
struct OpLogArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The number of entries to show; only their files are read, but all file names are listed
    #[arg(short = 'n', long, value_name = "N", default_value = "20")]
    limit: NonZeroUsize,

    /// Write one JSON object per line instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct LogArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The number of commits to show; without it, every commit is shown
    #[arg(short = 'n', long, value_name = "N")]
    limit: Option<NonZeroUsize>,

    /// Follow only the first parent of each commit, so that a merge hides the history it brought in
    #[arg(long)]
    first_parent: bool,

    /// Write one JSON object per line instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct TrackArgs {
    /// The files and directories to track, relative to the directory of `-C`; a directory
    /// stands for the files below it, `.` for the directory of `-C`, and `..` leads up to the root
    /// of the repository
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<String>,

    /// A directory of the repository: the one that contains `.stemma`, or one below it; the
    /// paths are relative to it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long)]
    take_over: bool,
}

#[derive(Debug, Args)]
struct CommitArgs {
    /// The message of the commit; it must have a character that is not white space
    #[arg(short = 'm', long, value_name = "MESSAGE")]
    message: String,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long)]
    take_over: bool,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SwitchArgs {
    /// The branch to change to; with `-c` the name of the new branch; with `--detach` the branch,
    /// the tag, the remote reference (`remotes/REMOTE/heads/NAME` or `remotes/REMOTE/tags/NAME`),
    /// or the commit (`b3:` and 64 hexadecimal digits) that HEAD is detached at. With
    /// `--detach`, a name that is a branch and a tag is refused: write `heads/NAME` or `tags/NAME`.
    /// If HEAD names the branch already and another command moved it (the merge gate moves
    /// `main`), the working copy is brought to its tip
    #[arg(value_name = "NAME", value_parser = parse_revision)]
    target: Revision,

    /// With `-c`: where the new branch starts, a branch, a tag, or a commit (`b3:` and 64
    /// hexadecimal digits); by default the commit that HEAD leads to. A name that is a branch and
    /// a tag is refused: write `heads/NAME` or `tags/NAME`. A remote reference is
    /// `remotes/REMOTE/heads/NAME` or `remotes/REMOTE/tags/NAME`
    #[arg(value_name = "START", value_parser = parse_revision, requires = "create")]
    start: Option<Revision>,

    /// Make the branch NAME and change to it
    #[arg(short = 'c', long = "create", conflicts_with = "detach")]
    create: bool,

    /// Detach HEAD at the commit, so that it names the commit and not a branch
    #[arg(long)]
    detach: bool,

    /// Leave the changes of the working copy behind instead of carrying them to the target: the
    /// directory is brought to the target, and the saved changes stay in the log
    #[arg(long)]
    discard: bool,

    /// Show what would move and what would become of the changes, and write nothing, not even a
    /// snapshot of the working copy
    #[arg(long)]
    dry_run: bool,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. The snapshot and the switch are made by this actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long, conflicts_with = "dry_run")]
    take_over: bool,
}

#[derive(Debug, Args)]
struct RebaseArgs {
    /// The branch, the tag, or the commit (`b3:` and 64 hexadecimal digits) to replay the current
    /// branch on. A name that is a branch and a tag is refused: write `heads/NAME` or `tags/NAME`.
    /// A remote reference is `remotes/REMOTE/heads/NAME` or `remotes/REMOTE/tags/NAME`
    #[arg(value_name = "TARGET", value_parser = parse_revision)]
    target: Revision,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. The snapshot and the rebase are made by this actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long)]
    take_over: bool,
}

#[derive(Debug, Args)]
struct MergeArgs {
    /// The branch to merge into the branch that HEAD names
    #[arg(value_name = "BRANCH")]
    branch: BranchName,

    /// The message of the merge commit; by default `Merge BRANCH into CURRENT`. A fast-forward
    /// makes no commit and does not use it
    #[arg(short = 'm', long = "message", value_name = "MESSAGE")]
    message: Option<String>,

    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. The snapshot and the merge are made by this actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long)]
    take_over: bool,
}

/// Reads a revision argument: a commit ID, `heads/NAME`, `tags/NAME`, a remote reference
/// (`remotes/REMOTE/heads/NAME`, `remotes/REMOTE/tags/NAME`), or a name that the core looks up as
/// a branch and as a tag (ADR-008). `switch` reads its target with the same rule, and
/// decides afterwards which forms its mode accepts.
fn parse_revision(text: &str) -> Result<Revision, String> {
    text.parse::<Revision>().map_err(|error| error.to_string())
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. The snapshot that the command takes is made by this actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long)]
    take_over: bool,

    /// Write one JSON object instead of text (the schema of ADR-018)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct DiffArgs {
    /// A directory of the repository: the one that contains `.stemma`, or one below it
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR. The snapshot of the working copy is made by this actor
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Take the working copy over from its owner first: ask for the operation `take-over`, write
    /// its entry, and make the actor the owner, so that a working copy of another actor is saved
    #[arg(long)]
    take_over: bool,

    /// Exit with 4 when a file differs, and with 0 otherwise. Git uses 1 here; stemma keeps 1 for
    /// failures
    #[arg(long = "exit-code")]
    exit_code: bool,

    /// Browse the files and hunks in a terminal interface instead of printing the diff;
    /// it needs a terminal on standard output and is not available on Windows yet. Press `q` to
    /// leave. The mouse wheel scrolls and a click on a file selects it; to select text, hold
    /// Shift (Option in iTerm2)
    #[arg(long)]
    tui: bool,

    /// The commits to compare, by identifier (`b3:` and 64 hexadecimal digits), then the files
    /// and directories to show. No commit compares the working copy with its parent, one compares
    /// that commit with the working copy, and two compare the first with the second. No path shows
    /// every file that differs; a directory shows everything below it. Without `--`, the leading
    /// operands that start with `b3:` are commits, and the first other operand and all after it
    /// are paths; with `--`, everything before it is a commit and everything after it a path
    // The unbalanced brackets are deliberate: clap writes the usage as `[COMMIT]... [--] [PATH]...`.
    #[arg(value_name = "COMMIT]... [--] [PATH")]
    operands: Vec<String>,

    /// The paths that follow `--`
    #[arg(last = true, hide = true)]
    after_separator: Vec<String>,
}

#[derive(Debug, Args)]
struct InitArgs {
    /// The directory of the repository; it is created if it does not exist
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// The branch that HEAD points to; the branch exists after the first commit
    #[arg(long, value_name = "NAME", default_value = "main")]
    initial_branch: BranchName,

    /// Who runs the command: `human <id>` or
    /// `agent <id> model=<model> session=<session> sponsor=<sponsor>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// Start an enforcing repository: the file of an Ed25519 public key (a `.pub` file), of
    /// the type `ssh-ed25519` or `sk-ssh-ed25519@openssh.com` (the type for a key on a hardware
    /// token), that makes the actor, who must be a human, the owner of the actor register. The
    /// register is written to the working copy and goes into the first commit. There is no way
    /// back to the open mode
    #[arg(long, value_name = "FILE")]
    owner_key: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct EnforceArgs {
    /// The directory of the repository, or a directory below its root
    #[arg(
        short = 'C',
        long = "repository",
        value_name = "DIR",
        default_value = "."
    )]
    repository: PathBuf,

    /// Who runs the command, and becomes the owner: `human <id>`; required unless the
    /// environment sets STEMMA_ACTOR
    #[arg(long, env = ACTOR_ENV, value_name = "ACTOR")]
    actor: Option<OsString>,

    /// The file of an Ed25519 public key (a `.pub` file), of the type `ssh-ed25519` or
    /// `sk-ssh-ed25519@openssh.com` (the type for a key on a hardware token), that makes the
    /// actor, who must be a human, the owner of the actor register
    #[arg(long, value_name = "FILE", required = true)]
    owner_key: PathBuf,
}

/// Why a command fails.
#[derive(Debug)]
enum CliError {
    /// A command of the review path (`pr`, `check`, `lease`) failed; the error holds the message
    /// and the exit code.
    Review(review::ReviewError),
    /// A command of the network (`remote`, `clone`, `fetch`) failed; the error holds the message
    /// and the exit code.
    Network(network::NetworkError),
    /// There is no actor, neither as a flag nor in the environment.
    MissingActor,
    /// The flag or the variable is set, but empty. An empty flag does not fall back to the
    /// variable.
    EmptyActor,
    /// The text of the actor is not a valid actor line.
    Actor(ActorParseError),
    /// The flag or the variable holds bytes that are not UTF-8.
    ActorNotUtf8,
    /// The core refused or could not create the repository, or created it and could not make it
    /// durable ([`InitError::NotDurable`]).
    Init(InitError),
    /// The repository cannot be opened.
    Open(OpenError),
    /// The core refused the paths or could not track them. Nothing is tracked, except for
    /// [`TrackError::NotDurable`]; a failed move leaves an entry in the log that names a move that
    /// did not happen (`UpdateError::MoveFailed`).
    Track(TrackError),
    /// A path that `track` refused because it is not spelled as on disk, in a command that runs
    /// below the root: the hint of the core is relative to the root, and the paths of the call are
    /// relative to the directory, so the message names both. The second hint is added only if the
    /// path of the core lies below the directory; made by [`below_the_root`].
    TrackSpelling {
        /// The refusal of the core, a [`TrackError::Spelling`] with a hint.
        error: Box<TrackError>,
        /// The directory of the call, relative to the root.
        subdirectory: String,
    },
    /// The files are tracked, but the result could not be written to the output.
    TrackOutput {
        /// The files that are tracked now and were not before, as in [`Tracking::added`].
        added: Vec<String>,
        /// The error of the output.
        source: io::Error,
        /// The error of the flush, if the pointer was not flushed either.
        not_durable: Option<Box<UpdateError>>,
    },
    /// The core refused the commit or could not make it. Nothing is committed, except for what
    /// [`CommitError::pointer_moved`] says; the snapshot before it may have made an entry.
    Commit(CommitError),
    /// The commit is made, but a directory could not be flushed (`Committed::late`).
    CommitNotDurable {
        /// The commit and the branch, as the output would have named them.
        committed: String,
        /// The error of the flush.
        source: Box<RefError>,
        /// The error of the output, if the result could not be written either.
        output: Option<io::Error>,
    },
    /// The commit is made, but the result could not be written to the output.
    CommitOutput {
        /// The commit and the branch, as the output would have named them.
        committed: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The core could not report the status. If it saved the tracked files before it failed, the
    /// message names the entry of that snapshot ([`StatusError::saved`]), and a failure of
    /// flushing it is part of the message and of the exit code.
    Status(StatusError),
    /// The status was reported, but the snapshot that came first could not be flushed to disk.
    StatusNotDurable {
        /// The number of the entry of the snapshot.
        entry: u64,
        /// The error of the flush.
        source: Box<RefError>,
        /// The error of the output, if the status could not be written either. A closed pipe is
        /// not recorded here.
        output: Option<io::Error>,
    },
    /// The status could not be written to the output.
    StatusOutput {
        /// The error of the output.
        source: io::Error,
        /// The number of the entry of the snapshot that the call made, if one.
        entry: Option<u64>,
    },
    /// The diff could not be read. The message says which operand failed, or what the snapshot
    /// of the working copy or the store did.
    Diff(DiffError),
    /// `diff --tui` was asked for, but the standard output is not a terminal, or the platform has
    /// no interface yet. Nothing was read or saved; the exit code is 1.
    TuiUnavailable,
    /// The terminal interface of `diff --tui` failed: it could not be set up, drawn on, read from,
    /// or restored.
    Tui {
        /// The error of the terminal.
        source: io::Error,
        /// The number of the entry of the snapshot that the call made, if one.
        entry: Option<u64>,
    },
    /// The diff could not be written to the output.
    DiffOutput {
        /// The error of the output.
        source: io::Error,
        /// The number of the entry of the snapshot that the call made, if one.
        entry: Option<u64>,
    },
    /// The restore was refused or stopped. [`RestoreError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Restore(RestoreError),
    /// The switch was refused or stopped. [`SwitchError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Switch(SwitchError),
    /// The merge was refused or stopped. [`MergeBranchError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Merge(MergeBranchError),
    /// The merge was made or was not needed, but the result could not be written to the output.
    MergeOutput {
        /// The entry of the merge, if one was made.
        merged: Option<u64>,
        /// The entry of the snapshot that came first, if one was made.
        snapshot: Option<u64>,
        /// The error of the output.
        source: io::Error,
    },
    /// The switch was made or was not needed, but the result could not be written to the output.
    SwitchOutput {
        /// The entry of the switch, if one was made.
        switched: Option<u64>,
        /// The entry of the snapshot that came first, if one was made.
        snapshot: Option<u64>,
        /// The error of the output.
        source: io::Error,
    },
    /// The rebase was refused or stopped. [`RebaseError::pointer_moved`] says whether a pointer
    /// moved; the error says what is in the log and what state the files are in.
    Rebase(RebaseError),
    /// The rebase was made or was not needed, but the result could not be written to the output.
    RebaseOutput {
        /// The entry of the rebase, if one was made.
        rebased: Option<u64>,
        /// The entry of the snapshot that came first, if one was made.
        snapshot: Option<u64>,
        /// The error of the output.
        source: io::Error,
    },
    /// The restore was made or planned, but the result could not be written to the output.
    RestoreOutput {
        /// The entry of the restore, if one was made.
        restored: Option<u64>,
        /// The entry of the snapshot that came first, if one was made.
        snapshot: Option<u64>,
        /// The error of the output.
        source: io::Error,
    },
    /// The purge was refused, or it could not be planned. Nothing was written.
    Purge(PurgeError),
    /// The plan of a purge could not be written to the output. Nothing was written to the
    /// repository.
    PurgeOutput(io::Error),
    /// The purge, its resume, or its abort was refused or stopped.
    /// [`ApplyPurgeError::pending`] says whether its journal stays.
    ApplyPurge(ApplyPurgeError),
    /// `purge --follow` was refused, or it stopped; [`FollowPurgeError::made`] says whether
    /// something was written: a purge, a journal, or a moved pointer.
    FollowPurge(FollowPurgeError),
    /// The purge, its resume, or its abort was made, but the result could not be written.
    PurgedOutput {
        /// What was made, as the first line of the output says it.
        made: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The core refused the tag or could not make or delete it. An entry of the log can name a
    /// tag that was not made or not deleted ([`UpdateError::MoveFailed`]).
    Tag(UpdateError),
    /// `tag` could not read the references.
    TagRefs(RefError),
    /// `tag` has no commit to tag: no commit is given and the branch of HEAD has none yet.
    NoCommitToTag,
    /// `tag --delete` names a tag that does not exist, or a name that is only a directory of tags.
    NoSuchTag(BranchName),
    /// The tags were read, but the output could not be written.
    TagWrite {
        /// The tag that was being written.
        name: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The tag is deleted and recorded in the log, but the result could not be written to the
    /// output. A script must not repeat the command: the tag is gone.
    TagDeleteOutput {
        /// The tag and its commit, as the output would have named them.
        deleted: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The tag is made and recorded in the log, but the result could not be written to the output.
    /// A script must not repeat the command: the tag exists and never moves.
    TagOutput {
        /// The tag and its commit, as the output would have named them.
        made: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The core refused the branch or could not create, rename, or delete it. An entry of the log
    /// can name a move that was not made ([`UpdateError::MoveFailed`]) or made in part
    /// ([`UpdateError::PartlyMoved`]).
    Branch(UpdateError),
    /// `branch` could not read the references.
    BranchRefs(RefError),
    /// The START of `branch NAME START` leads to no commit: no such branch, tag, remote
    /// reference, or commit, or a name that is a branch and a tag.
    BranchStart(RevisionError),
    /// `branch` has no commit to start from: no start is given and the branch of HEAD has none yet.
    NoCommitToBranch,
    /// `branch -d` or `branch -m` names a branch that does not exist, or a name that is only a
    /// directory of branches.
    NoSuchBranch(BranchName),
    /// `switch -c` got a qualified form (`heads/NAME`, `tags/NAME`, `remotes/...`) as the name of
    /// a new branch (ADR-008). The core refuses a plain name with such a prefix as
    /// [`UpdateError::ReservedName`].
    ReservedName(ReservedPrefix),
    /// The branches were read, but the output could not be written.
    BranchWrite {
        /// The branch that was being written.
        name: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The branch is created, renamed, or deleted and recorded in the log, but the result could
    /// not be written to the output. A script must not repeat the command.
    BranchOutput {
        /// What was made, as the output would have said it.
        made: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The core refused the worktree or could not add or list it. An entry of the log can name a
    /// worktree that was not added ([`WorktreeError::pointer_moved`] says whether a pointer moved).
    Worktree(WorktreeError),
    /// The worktree is added and recorded in the log, but the result could not be written to the
    /// output. A script must not repeat the command: the worktree exists.
    WorktreeOutput {
        /// What was made, as the output would have said it.
        made: String,
        /// The error of the output.
        source: io::Error,
    },
    /// The worktrees were read, but the output could not be written.
    WorktreeWrite(io::Error),
    /// The history cannot be read: a commit is absent, damaged, or the store failed.
    History(HistoryError),
    /// `log` could not read the working-copy pointer.
    LogRefs(RefError),
    /// The commits were read, but the output could not be written.
    LogWrite {
        /// The commit that was being written.
        commit: CommitId,
        /// The error of the output.
        source: io::Error,
    },
    /// The operation log cannot be read.
    OpLog(OpLogError),
    /// `op log` found damage in the entry before the oldest shown one, so the link of the shown
    /// entry to it cannot be checked. Other reasons only give a warning.
    OpLogUnchecked {
        /// The number of the entry that cannot be read.
        number: u64,
        /// What is wrong with it.
        reason: String,
    },
    /// `op log` found damage in the references that decide the outcome of the entries. Other
    /// reasons only give a warning.
    OpLogRefs(RefError),
    /// The entry that an anchor names is not in the log.
    AnchorMissing {
        /// The number of the entry.
        number: u64,
    },
    /// The entry that an anchor names was written before the chain, so it has no hash.
    AnchorUnchained {
        /// The number of the entry.
        number: u64,
    },
    /// The entry that an anchor names has another hash now.
    AnchorMismatch {
        /// The anchor.
        anchor: Anchor,
        /// The hash that the entry has now.
        found: EntryHash,
    },
    /// The log was checked, but the result could not be written.
    VerifyOutput(io::Error),
    /// The arguments or files of a register command are wrong, or the register refuses the
    /// change. Nothing is changed.
    Register(String),
    /// The register, a proof, or a signed statement is not valid or not accepted: damage
    /// (code 5).
    RegisterDamaged(String),
    /// The ID of the log, or the register as it counts for the log, could not be read: the code
    /// follows the kind of the failure (ADR-026).
    LogId(stemma_core::repository::LogAnchorError),
    /// The repository or the register file was made or changed, but the register could not be
    /// written completely or the result could not be written (code 3): a script must not run
    /// `init` again.
    RegisterNotWritten(String),
    /// The operation log has no entry at all. `init` writes entry 1, so entries were lost or the
    /// repository was tampered with.
    EmptyLog,
    /// The entries were read, but the output could not be written.
    Write {
        /// The number of the entry that was being written.
        entry: u64,
        /// The error of the output.
        source: io::Error,
    },
    /// The command has done its work, but the result could not be written to the output.
    Output {
        /// What the command made.
        created: PathBuf,
        /// The error of the output.
        source: io::Error,
        /// The error of the flush, if the directory was not flushed either.
        not_durable: Option<Box<InitError>>,
    },
}

/// The exit code of a failure of the given kind (ADR-018): 6 if a lock is held, 5 if the repository
/// is damaged, 1 otherwise. Code 4 is taken by `diff --exit-code`.
fn by_kind(kind: FailureKind) -> ExitCode {
    match kind {
        FailureKind::Locked => ExitCode::from(6),
        FailureKind::Damaged => ExitCode::from(5),
        FailureKind::Other => ExitCode::FAILURE,
    }
}

impl CliError {
    /// The snapshot error that the error of a command carries, if it carries one.
    fn snapshot(&self) -> Option<&SnapshotError> {
        match self {
            Self::Track(TrackError::Snapshot(error))
            | Self::Commit(CommitError::Snapshot(error))
            | Self::Status(StatusError::Snapshot(error))
            | Self::Diff(DiffError::Snapshot(error))
            | Self::Restore(RestoreError::Snapshot(error))
            | Self::Switch(SwitchError::Snapshot(error))
            | Self::Rebase(RebaseError::Snapshot(error))
            | Self::Merge(MergeBranchError::Snapshot(error))
            | Self::ApplyPurge(ApplyPurgeError::Snapshot(error)) => Some(error),
            _ => None,
        }
    }

    /// The exit code of the error (see the module documentation).
    fn exit_code(&self) -> ExitCode {
        // The order of the arms matters: the arms for code 3 come first, so that a result that is
        // incomplete or not durable ends with 3 whatever the cause was, and the arms that call
        // `by_kind` come after them.
        match self {
            Self::Init(InitError::NotDurable { .. })
            | Self::Track(TrackError::NotDurable { .. })
            | Self::Output { .. }
            | Self::TrackOutput { .. }
            | Self::CommitNotDurable { .. }
            | Self::CommitOutput { .. }
            | Self::TagOutput { .. }
            | Self::TagDeleteOutput { .. }
            | Self::BranchOutput { .. }
            | Self::WorktreeOutput { .. }
            | Self::StatusNotDurable { .. }
            | Self::PurgedOutput { .. }
            | Self::RegisterNotWritten(_)
            | Self::RestoreOutput {
                restored: Some(_), ..
            }
            | Self::RestoreOutput {
                snapshot: Some(_), ..
            }
            | Self::SwitchOutput {
                switched: Some(_), ..
            }
            | Self::SwitchOutput {
                snapshot: Some(_), ..
            }
            | Self::RebaseOutput {
                rebased: Some(_), ..
            }
            | Self::RebaseOutput {
                snapshot: Some(_), ..
            }
            | Self::MergeOutput {
                merged: Some(_), ..
            }
            | Self::MergeOutput {
                snapshot: Some(_), ..
            } => ExitCode::from(3),
            // The take-over is made, but not flushed; the command stopped there.
            error
                if matches!(
                    error.snapshot(),
                    Some(SnapshotError::TakeOver(update))
                        if matches!(**update, UpdateError::NotDurable { .. })
                ) =>
            {
                ExitCode::from(3)
            }
            Self::Restore(error) if error.pointer_moved() => ExitCode::from(3),
            Self::Switch(error) if error.pointer_moved() => ExitCode::from(3),
            Self::Rebase(error) if error.pointer_moved() => ExitCode::from(3),
            Self::Merge(error) if error.pointer_moved() => ExitCode::from(3),
            Self::Tag(error) if error.pointer_moved() => ExitCode::from(3),
            Self::Branch(error) if error.pointer_moved() => ExitCode::from(3),
            // The entry of the snapshot that came first does not make the code 3: the failure after
            // it keeps its own code, as for `commit` and `op restore`, unless the flush of the
            // snapshot failed.
            Self::Worktree(error) if error.pointer_moved() || error.wrote_its_entry() => {
                ExitCode::from(3)
            }
            Self::Commit(error) if pointer_moved(error) => ExitCode::from(3),
            Self::Status(error) if error.not_durable() => ExitCode::from(3),
            Self::Diff(error) if error.not_durable() => ExitCode::from(3),
            Self::ApplyPurge(error) if error.made() => ExitCode::from(3),
            Self::FollowPurge(error) if error.made() => ExitCode::from(3),
            Self::ApplyPurge(ApplyPurgeError::Snapshot(SnapshotError::Update(error)))
                if error.pointer_moved() =>
            {
                ExitCode::from(3)
            }
            Self::Review(error) => error.exit_code(),
            Self::Network(error) => error.exit_code(),
            Self::Init(error) => by_kind(error.kind()),
            Self::Open(error) => by_kind(error.kind()),
            Self::Track(error) => by_kind(error.kind()),
            Self::TrackSpelling { error, .. } => by_kind(error.kind()),
            Self::Commit(error) => by_kind(error.kind()),
            Self::Status(error) => by_kind(error.kind()),
            Self::Diff(error) => by_kind(error.kind()),
            Self::Restore(error) => by_kind(error.kind()),
            Self::Switch(error) => by_kind(error.kind()),
            Self::Rebase(error) => by_kind(error.kind()),
            Self::Merge(error) => by_kind(error.kind()),
            Self::History(error) => by_kind(error.kind()),
            Self::Tag(error) => by_kind(error.kind()),
            Self::TagRefs(error) => by_kind(error.kind()),
            Self::Branch(error) => by_kind(error.kind()),
            Self::BranchRefs(error) => by_kind(error.kind()),
            Self::BranchStart(error) => by_kind(error.kind()),
            Self::Worktree(error) => by_kind(error.kind()),
            // `init` writes the file, so a repository without it lost it: damage, as for `op log`.
            Self::LogRefs(RefError::NoWorkingCopy { .. }) => ExitCode::from(5),
            Self::LogRefs(error) => by_kind(error.kind()),
            Self::OpLog(error) => by_kind(error.kind()),
            Self::OpLogUnchecked { .. } => by_kind(FailureKind::Damaged),
            Self::OpLogRefs(error) => by_kind(error.kind()),
            Self::Purge(error) => by_kind(error.kind()),
            Self::ApplyPurge(error) => by_kind(error.kind()),
            Self::FollowPurge(error) => by_kind(error.kind()),
            Self::LogId(error) => by_kind(error.kind()),
            Self::AnchorMissing { .. }
            | Self::AnchorUnchained { .. }
            | Self::AnchorMismatch { .. }
            | Self::RegisterDamaged(_)
            | Self::EmptyLog => ExitCode::from(5),
            Self::MissingActor
            | Self::EmptyActor
            | Self::ActorNotUtf8
            | Self::Actor(_)
            | Self::StatusOutput { .. }
            | Self::TuiUnavailable
            | Self::Tui { .. }
            | Self::DiffOutput { .. }
            | Self::RestoreOutput { .. }
            | Self::SwitchOutput { .. }
            | Self::RebaseOutput { .. }
            | Self::MergeOutput { .. }
            | Self::PurgeOutput(_)
            | Self::VerifyOutput(_)
            | Self::Register(_)
            | Self::LogWrite { .. }
            | Self::NoCommitToTag
            | Self::NoSuchTag(_)
            | Self::TagWrite { .. }
            | Self::NoCommitToBranch
            | Self::NoSuchBranch(_)
            | Self::ReservedName(_)
            | Self::BranchWrite { .. }
            | Self::WorktreeWrite(_)
            | Self::Write { .. } => ExitCode::FAILURE,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Review(error) => error.fmt(f),
            Self::Network(error) => error.fmt(f),
            Self::MissingActor => write!(
                f,
                "no actor: pass `--actor \"human <id>\"` or set {ACTOR_ENV}; an agent is \
                 `agent <id> model=<model> session=<session> sponsor=<sponsor>`"
            ),
            Self::EmptyActor => write!(
                f,
                "the actor is empty: `--actor` or {ACTOR_ENV} is set to an empty value; pass \
                 `human <id>` or `agent <id> model=<model> session=<session> sponsor=<sponsor>`"
            ),
            Self::Actor(error) => write!(f, "invalid actor: {error}"),
            Self::ActorNotUtf8 => write!(
                f,
                "the actor is not valid UTF-8: `--actor` or {ACTOR_ENV} holds bytes that are not \
                 UTF-8"
            ),
            Self::Init(error) => error.fmt(f),
            Self::Open(error @ OpenError::NoRepositoryAbove { .. }) => write!(
                f,
                "{error}; run the command in a repository or below it, name a directory of one \
                 with `-C`, or make one with `stemma init`"
            ),
            Self::Open(error) => error.fmt(f),
            Self::Track(error) => error.fmt(f),
            Self::TrackSpelling {
                error,
                subdirectory,
            } => {
                error.fmt(f)?;
                match &**error {
                    TrackError::Spelling {
                        on_disk: Some(on_disk),
                        ..
                    } => match on_disk.strip_prefix(&format!("{subdirectory}/")) {
                        Some(here) => write!(
                            f,
                            "; from `{}`, write `{}`",
                            escape_path(subdirectory),
                            escape_path(here)
                        ),
                        None => Ok(()),
                    },
                    _ => Ok(()),
                }
            }
            Self::TrackOutput {
                added,
                source,
                not_durable,
            } => {
                write!(
                    f,
                    "tracked the files, but could not write the result: {source}"
                )?;
                if !added.is_empty() {
                    let names: Vec<String> = added.iter().map(|path| escape_path(path)).collect();
                    write!(f, "; new: {}", names.join(", "))?;
                }
                match not_durable {
                    Some(error) => write!(f, "; flushing failed as well: {error}"),
                    None => Ok(()),
                }
            }
            Self::Commit(CommitError::Snapshot(SnapshotError::Update(
                UpdateError::NotDurable { entry, source },
            ))) => write!(
                f,
                "saved the working copy as entry {} of the operation log, but flushing failed: \
                 {source}; the commit was not made, and `stemma commit` can be run again",
                entry.number()
            ),
            Self::Commit(error)
                if matches!(
                    error.failure(),
                    CommitError::Update(UpdateError::PartlyMoved { .. })
                ) =>
            {
                write!(
                    f,
                    "{error}; `stemma commit` run again finishes the commit, and the message of \
                     that call is not used"
                )
            }
            Self::Commit(error) => error.fmt(f),
            Self::CommitNotDurable {
                committed,
                source,
                output,
            } => {
                write!(
                    f,
                    "committed {committed}, but flushing failed: {source}; the commit may not \
                     survive a crash, and it must not be repeated"
                )?;
                match output {
                    Some(error) => write!(f, "; the result could not be written either: {error}"),
                    None => Ok(()),
                }
            }
            Self::CommitOutput { committed, source } => write!(
                f,
                "committed {committed}, but could not write the result: {source}"
            ),
            Self::Status(error) => error.fmt(f),
            Self::Diff(error) => error.fmt(f),
            Self::TuiUnavailable if cfg!(unix) => f.write_str(
                "`diff --tui` needs a terminal on standard output; use `diff` without `--tui` \
                 for scripts",
            ),
            Self::TuiUnavailable => f.write_str(
                "`diff --tui` is not available on this platform yet; use `diff` without `--tui`",
            ),
            Self::Tui { source, entry } => {
                write!(f, "the terminal interface failed: {source}")?;
                match entry {
                    Some(entry) => write!(
                        f,
                        "; the working copy was saved first as entry {entry} of the operation log"
                    ),
                    None => Ok(()),
                }
            }
            Self::DiffOutput { source, entry } => {
                write!(f, "the diff could not be written: {source}")?;
                match entry {
                    Some(entry) => write!(
                        f,
                        "; the working copy was saved first as entry {entry} of the operation log"
                    ),
                    None => Ok(()),
                }
            }
            Self::StatusNotDurable {
                entry,
                source,
                output,
            } => {
                write!(
                    f,
                    "the tracked files were saved as entry {entry} of the operation log, but \
                     flushing failed: {source}; the saved state may not survive a crash, and \
                     running the command again does not make it durable"
                )?;
                match output {
                    Some(error) => write!(f, "; the status could not be written either: {error}"),
                    None => Ok(()),
                }
            }
            Self::StatusOutput { source, entry } => {
                write!(f, "could not write the status: {source}")?;
                match entry {
                    Some(entry) => write!(
                        f,
                        "; the tracked files were saved first as entry {entry} of the operation \
                         log"
                    ),
                    None => Ok(()),
                }
            }
            Self::Restore(error) => error.fmt(f),
            Self::Switch(error) => error.fmt(f),
            Self::Rebase(error) => error.fmt(f),
            Self::RebaseOutput {
                rebased,
                snapshot,
                source,
            } => {
                match rebased {
                    Some(entry) => write!(f, "rebased as entry {entry} of the operation log")?,
                    None => write!(f, "nothing was rebased")?,
                }
                if let Some(saved) = snapshot {
                    write!(f, " (the working copy was saved first as entry {saved})")?;
                }
                write!(f, ", but the result could not be written: {source}")?;
                match rebased {
                    Some(entry) => write!(f, "; to undo it run `stemma op restore {entry}`"),
                    None => Ok(()),
                }
            }
            Self::Merge(error) => error.fmt(f),
            Self::MergeOutput {
                merged,
                snapshot,
                source,
            } => {
                match merged {
                    Some(entry) => write!(f, "merged as entry {entry} of the operation log")?,
                    None => write!(f, "nothing was merged")?,
                }
                if let Some(saved) = snapshot {
                    write!(f, " (the working copy was saved first as entry {saved})")?;
                }
                write!(f, ", but the result could not be written: {source}")?;
                match merged {
                    Some(entry) => write!(f, "; to undo it run `stemma op restore {entry}`"),
                    None => Ok(()),
                }
            }
            Self::SwitchOutput {
                switched,
                snapshot,
                source,
            } => {
                match switched {
                    Some(entry) => write!(f, "switched as entry {entry} of the operation log")?,
                    None => write!(f, "nothing was switched")?,
                }
                if let Some(saved) = snapshot {
                    write!(f, " (the working copy was saved first as entry {saved})")?;
                }
                write!(f, ", but the result could not be written: {source}")?;
                match switched {
                    Some(entry) => write!(f, "; to undo it run `stemma op restore {entry}`"),
                    None => Ok(()),
                }
            }
            Self::RestoreOutput {
                restored,
                snapshot,
                source,
            } => {
                match (restored, snapshot) {
                    (Some(entry), _) => {
                        write!(f, "restored as entry {entry} of the operation log")?
                    }
                    (None, Some(_)) => write!(f, "nothing was restored")?,
                    (None, None) => write!(f, "nothing was restored or written")?,
                }
                if let Some(saved) = snapshot {
                    write!(f, " (the working copy was saved first as entry {saved})")?;
                }
                write!(f, ", but the result could not be written: {source}")?;
                match restored {
                    Some(entry) => write!(f, "; to undo it run `stemma op restore {entry}`"),
                    None => Ok(()),
                }
            }
            Self::Worktree(error) => error.fmt(f),
            Self::WorktreeOutput { made, source } => {
                write!(f, "{made}, but the result could not be written: {source}")
            }
            Self::WorktreeWrite(source) => {
                write!(f, "could not write the list of the worktrees: {source}")
            }
            Self::Purge(error) => error.fmt(f),
            Self::PurgeOutput(source) => write!(
                f,
                "could not write the plan of the purge, and nothing was written: {source}"
            ),
            Self::ApplyPurge(error) => error.fmt(f),
            Self::FollowPurge(error) => error.fmt(f),
            Self::PurgedOutput { made, source } => {
                write!(f, "{made}, but the result could not be written: {source}")
            }
            Self::OpLog(error) => error.fmt(f),
            Self::OpLogUnchecked { number, reason } => write!(
                f,
                "the link of the oldest shown entry to entry {number} cannot be checked, as the \
                 entry is damaged: {reason}; `stemma op verify` checks the whole log"
            ),
            Self::History(error) => {
                write!(f, "could not read the history: {error}")?;
                if error.kind() == FailureKind::Damaged {
                    write!(
                        f,
                        "; the object store lost a commit or holds a damaged one, so a person \
                         restores it from a copy of the repository"
                    )?;
                }
                Ok(())
            }
            Self::LogRefs(error) => {
                write!(f, "could not read the working-copy commit: {error}")?;
                if matches!(error, RefError::NoWorkingCopy { .. }) {
                    write!(f, "; `init` writes the file, so it was removed or lost")?;
                }
                Ok(())
            }
            Self::Tag(error) => error.fmt(f),
            Self::TagRefs(error) => write!(f, "could not read the references: {error}"),
            Self::NoCommitToTag => f.write_str(
                "there is no commit to tag: the branch of HEAD has none yet; name a commit",
            ),
            Self::TagOutput { made, source } => write!(
                f,
                "the tag {made} is made, but the result could not be written to standard output: \
                 {source}"
            ),
            Self::TagDeleteOutput { deleted, source } => write!(
                f,
                "the tag {deleted} is deleted, but the result could not be written to standard \
                 output: {source}"
            ),
            Self::NoSuchTag(name) => write!(f, "there is no tag `{name}` to delete"),
            Self::Branch(error) => error.fmt(f),
            Self::BranchRefs(error) => write!(f, "could not read the references: {error}"),
            Self::BranchStart(error) => write!(f, "the start of the branch: {error}"),
            Self::NoCommitToBranch => f.write_str(
                "there is no commit to start the branch from: the branch of HEAD has none yet; \
                 name a start (a branch, a tag, a remote reference, or a commit)",
            ),
            Self::NoSuchBranch(name) => write!(f, "there is no branch `{name}`"),
            Self::ReservedName(error) => error.fmt(f),
            Self::BranchOutput { made, source } => write!(
                f,
                "the branch change is made ({made}), but the result could not be written to \
                 standard output: {source}"
            ),
            Self::BranchWrite { name, source } => write!(
                f,
                "could not write the branch {name} to standard output: {source}"
            ),
            Self::TagWrite { name, source } => {
                write!(
                    f,
                    "could not write the tag {name} to standard output: {source}"
                )
            }
            Self::LogWrite { commit, source } => {
                write!(
                    f,
                    "could not write commit {commit} to standard output: {source}"
                )
            }
            Self::OpLogRefs(error) => write!(
                f,
                "could not read the references, so the outcome of the newest entries is not \
                 known: {error}"
            ),
            Self::AnchorMissing { number } => write!(
                f,
                "the anchor names entry {number}, but the log has no such entry: the entry was \
                 lost, or the anchor belongs to another repository"
            ),
            Self::AnchorUnchained { number } => write!(
                f,
                "the anchor names entry {number}, but that entry was written before the hash \
                 chain and has no hash: the entry was replaced, or the anchor belongs to another \
                 repository"
            ),
            Self::AnchorMismatch { anchor, found } => write!(
                f,
                "entry {} has the hash {found}, not the hash {} of the anchor: the log was \
                 changed and its chain computed again since the anchor was taken",
                anchor.number, anchor.hash
            ),
            Self::VerifyOutput(source) => write!(
                f,
                "checked the operation log, but could not write the result: {source}"
            ),
            Self::Register(message)
            | Self::RegisterDamaged(message)
            | Self::RegisterNotWritten(message) => f.write_str(message),
            Self::LogId(error) => error.fmt(f),
            Self::EmptyLog => write!(
                f,
                "the operation log is empty: `init` always writes entry 1, so entries were lost \
                 or the repository was tampered with"
            ),
            Self::Write { entry, source } => write!(
                f,
                "could not write entry {entry} to standard output: {source}"
            ),
            Self::Output {
                created,
                source,
                not_durable,
            } => {
                write!(
                    f,
                    "created `{}`, but could not write the result: {source}",
                    created.display()
                )?;
                match not_durable {
                    Some(error) => write!(f, "; flushing failed as well: {error}"),
                    None => Ok(()),
                }
            }
        }
    }
}

impl Error for CliError {}

/// Runs the command and writes its result to `out`. The exit code is success, unless the command
/// reports a result of its own (`diff --exit-code`).
fn run(cli: Cli, out: &mut dyn Write) -> Result<ExitCode, CliError> {
    match cli.command {
        Command::Init(args) => init(args, out).map(|()| ExitCode::SUCCESS),
        Command::Enforce(args) => enforce(args, out).map(|()| ExitCode::SUCCESS),
        Command::Track(args) => track(args, out).map(|()| ExitCode::SUCCESS),
        Command::Commit(args) => commit(args, out).map(|()| ExitCode::SUCCESS),
        Command::Switch(args) => switch(args, out).map(|()| ExitCode::SUCCESS),
        Command::Rebase(args) => rebase(args, out).map(|()| ExitCode::SUCCESS),
        Command::Merge(args) => merge(args, out).map(|()| ExitCode::SUCCESS),
        Command::Status(args) => status(args, out).map(|()| ExitCode::SUCCESS),
        Command::Diff(args) => diff(args, out),
        Command::Log(args) => show_log(args, out).map(|()| ExitCode::SUCCESS),
        Command::Op {
            command: OpCommand::Log(args),
        } => show_op_log(args, out).map(|()| ExitCode::SUCCESS),
        Command::Op {
            command: OpCommand::Restore(args),
        } => restore(args, out).map(|()| ExitCode::SUCCESS),
        Command::Op {
            command: OpCommand::Verify(args),
        } => verify_op_log(args, out).map(|()| ExitCode::SUCCESS),
        Command::Op {
            command: OpCommand::Anchor(args),
        } => anchors::op_anchor(args, out).map(|()| ExitCode::SUCCESS),
        Command::Tag(args) => tag(args, out).map(|()| ExitCode::SUCCESS),
        Command::Branch(args) => branch(args, out).map(|()| ExitCode::SUCCESS),
        Command::Register { command } => register_command(command, out).map(|()| ExitCode::SUCCESS),
        Command::Pr { command } => review::pr(command, out).map(|()| ExitCode::SUCCESS),
        Command::Check { command } => review::check(command, out).map(|()| ExitCode::SUCCESS),
        Command::Lease { command } => review::lease(command, out).map(|()| ExitCode::SUCCESS),
        Command::Purge(args) => purge(args, out).map(|()| ExitCode::SUCCESS),
        Command::Remote { command } => network::remote(command, out).map(|()| ExitCode::SUCCESS),
        Command::Clone(args) => network::clone(args, out).map(|()| ExitCode::SUCCESS),
        Command::Fetch(args) => network::fetch(args, out).map(|()| ExitCode::SUCCESS),
        Command::Push(args) => push::push(args, out).map(|()| ExitCode::SUCCESS),
        Command::Activity(args) => activity::activity(args, out).map(|()| ExitCode::SUCCESS),
        Command::Account { command } => account::account(command, out).map(|()| ExitCode::SUCCESS),
        Command::Namespace { command } => {
            namespace::namespace(command, out).map(|()| ExitCode::SUCCESS)
        }
        Command::Worktree {
            command: WorktreeCommand::Add(args),
        } => worktree_add(args, out).map(|()| ExitCode::SUCCESS),
        Command::Worktree {
            command: WorktreeCommand::List(args),
        } => worktree_list(args, out).map(|()| ExitCode::SUCCESS),
        Command::Worktree {
            command: WorktreeCommand::Remove(args),
        } => worktree_remove(args, out).map(|()| ExitCode::SUCCESS),
    }
}

/// Adds a worktree (ADR-009): a second working copy with its own HEAD, working-copy commit, and
/// owner, on a branch that no other worktree has checked out. The core asks the authorizer for
/// `worktree-add` and writes one entry; the working copy of the calling worktree is neither read nor saved.
fn worktree_add(args: WorktreeAddArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let branch = match (args.branch, args.new_branch) {
        (Some(name), None) => WorktreeBranch::Existing(name),
        (None, Some(name)) => WorktreeBranch::Create(name),
        // The argument group takes exactly one of the two.
        _ => unreachable!("the parser requires exactly one of the branch and `-b`"),
    };
    let actor = actor(args.actor)?;
    let owner = match args.owner {
        Some(text) => Some(self::actor(Some(text))?),
        None => None,
    };
    let repository = open(&args.repository)?;
    let added = repository
        .add_worktree(&args.path, &branch, owner.as_ref(), &actor, &AllowAll)
        .map_err(CliError::Worktree)?;
    let text = format!(
        "Added the worktree {} in {} on {} branch {} as entry {}\nOwner: {}\n",
        added.name,
        escape_path(&added.path.display().to_string()),
        if added.created { "the new" } else { "the" },
        added.branch,
        added.entry.number(),
        added.owner
    );
    match out.write_all(text.as_bytes()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::WorktreeOutput {
            made: format!(
                "added the worktree {} as entry {}",
                added.name,
                added.entry.number()
            ),
            source,
        }),
        Ok(()) => Ok(()),
    }
}

/// Removes a linked worktree (ADR-009): the files of its directory are saved in a snapshot first,
/// then the directory and the state of the worktree go, and one entry names the worktree, its
/// directory, HEAD, and the working-copy commit. The branch and the commits stay. The core asks
/// the authorizer for `worktree-remove`, and again for the snapshot.
fn worktree_remove(args: WorktreeRemoveArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let removed = repository
        .remove_worktree(
            &args.worktree,
            args.force,
            args.take_over,
            &actor,
            &AllowAll,
        )
        .map_err(CliError::Worktree)?;
    let mut text = format!(
        "Removed the worktree {} in {} as entry {}\n",
        removed.name,
        escape_path(&removed.path.display().to_string()),
        removed.entry.number()
    );
    if let Some(saved) = &removed.snapshot {
        text.push_str(&format!(
            "The files were saved first as entry {}\n",
            saved.number()
        ));
    }
    if !removed.discarded.is_empty() {
        text.push_str(&format!(
            "Also removed {} that no commit holds:\n",
            match removed.discarded.len() {
                1 => "1 file".to_owned(),
                count => format!("{count} files"),
            }
        ));
        for path in removed.discarded.iter().take(DISCARDED_LISTED) {
            text.push_str(&format!("    {}\n", escape_path(path)));
        }
        if let Some(left_out @ 1..) = removed.discarded.len().checked_sub(DISCARDED_LISTED) {
            text.push_str(&format!("    and {left_out} more\n"));
        }
    }
    if let Some(former) = &removed.former_owner {
        text.push_str(&format!(
            "The working copy belonged to {former}; the entry names it as the former owner\n"
        ));
    }
    if removed.directory_missing {
        text.push_str("The directory was gone already; only the state was removed\n");
    }
    text.push_str(&format!(
        "The working-copy commit {} is named by the entry; the branch stays\n",
        removed.working_copy
    ));
    match out.write_all(text.as_bytes()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::WorktreeOutput {
            made: format!(
                "removed the worktree {} as entry {}",
                removed.name,
                removed.entry.number()
            ),
            source,
        }),
        Ok(()) => Ok(()),
    }
}

/// Lists the worktrees, the main one first: the name, the path, the branch of HEAD (or
/// `(detached <short id>)`), and the owner, in columns padded to the longest value. The command only
/// reads.
fn worktree_list(args: WorktreeListArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(&args.repository)?;
    let rows: Vec<[String; 4]> = repository
        .worktrees()
        .map_err(CliError::Worktree)?
        .into_iter()
        .map(|info| {
            let branch = match &info.head {
                Head::Branch(name) => name.to_string(),
                Head::Detached(commit) => format!("(detached {})", short_id(*commit)),
            };
            [
                mask_controls(&info.name),
                escape_path(&info.path.display().to_string()),
                mask_controls(&branch),
                info.owner
                    .map_or_else(|| "-".to_owned(), |owner| mask_controls(&owner.to_string())),
            ]
        })
        .collect();
    let width = |column: usize| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    };
    let (name_width, path_width, branch_width) = (width(0), width(1), width(2));
    for row in &rows {
        let text = format!(
            "{:<name_width$}  {:<path_width$}  {:<branch_width$}  {}",
            row[0], row[1], row[2], row[3]
        );
        match out.write_all(format!("{}\n", text.trim_end()).as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(source) => return Err(CliError::WorktreeWrite(source)),
            Ok(()) => {}
        }
    }
    Ok(())
}

/// The repository of a command that takes a snapshot, which takes the working copy over if
/// `--take-over` asks for it (ADR-010). The core makes the take-over after the checks of the
/// command and after the files are read, just before the snapshot moves the working-copy commit.
fn taking_over(repository: Repository, wanted: bool) -> Repository {
    if wanted {
        repository.taking_over()
    } else {
        repository
    }
}

/// Names the entry of a take-over on standard error when the command ends, also when it fails
/// after the take-over, so that the output of the command stays as it is. An actor that owns the
/// working copy already writes no entry and gets no note.
struct TakeOverNote<'a>(&'a Repository);

impl Drop for TakeOverNote<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.0.taken_over() {
            // A note that cannot be written is dropped on purpose, as in `main`.
            let _ = writeln!(
                io::stderr(),
                "stemma: took the working copy over as entry {}",
                entry.number()
            );
        }
    }
}

/// Changes the branch that HEAD names, makes a branch and changes to it (`-c`), or detaches HEAD
/// (`--detach`) (ADR-010). A switch to the branch that HEAD names brings the working copy to the
/// tip of that branch if another command moved the branch (the merge gate moves `main`), and is
/// "already on" otherwise. The core takes the snapshot first. A working-copy commit that holds
/// changes is carried to the target, or, with `--discard`, left behind. Without a snapshot,
/// `--dry-run` shows what would move. The result is written before an error that follows a switch
/// that was made (exit code 3), so that a script finds the entry that undoes it. A closed pipe is
/// no failure for "already on" or for a plan, and it is one after a switch, because the output is
/// the only place that names the entry.
fn switch(args: SwitchArgs, out: &mut dyn Write) -> Result<(), CliError> {
    fn switch_usage_error(message: &str) -> ! {
        Cli::command()
            .bin_name("stemma")
            .find_subcommand_mut("switch")
            .expect("the switch command exists")
            .error(ErrorKind::ValueValidation, message)
            .exit()
    }

    // A usage error comes first, as for the errors of the parser: before the actor is read or the
    // repository is looked for.
    let target = match (args.detach, args.create, args.target) {
        (true, _, revision) => SwitchTarget::Detach(revision),
        (false, true, Revision::Name(name)) => SwitchTarget::Create {
            name,
            start: args.start,
        },
        // A qualified form as the name of a new branch is a reserved prefix (ADR-008).
        (false, true, Revision::Branch(name)) => return Err(reserved(BRANCH_PREFIX, &name)),
        (false, true, Revision::Tag(name)) => return Err(reserved(TAG_PREFIX, &name)),
        (false, true, Revision::Remote(name)) => {
            return Err(CliError::ReservedName(ReservedPrefix {
                name: name.to_string(),
                prefix: REMOTE_PREFIX,
            }))
        }
        (false, false, Revision::Name(name) | Revision::Branch(name)) => {
            SwitchTarget::Existing(name)
        }
        (false, _, Revision::Tag(name)) => switch_usage_error(&format!(
            "tags/{name} is a tag and not a branch name; `--detach` detaches HEAD at it"
        )),
        (false, _, Revision::Remote(name)) => switch_usage_error(&format!(
            "{name} is a remote reference and not a branch name; `--detach` detaches HEAD at it"
        )),
        (false, _, Revision::Commit(id)) => switch_usage_error(&format!(
            "{id} is a commit and not a branch name; `--detach` detaches HEAD at it"
        )),
    };
    let changes = if args.discard {
        Changes::Discard
    } else {
        Changes::Carry
    };
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    if args.dry_run {
        return match repository
            .plan_switch(&target, changes, &actor, &AllowAll)
            .map_err(CliError::Switch)?
        {
            Planned::AlreadyOn(name) => {
                write_switch(out, &format!("Already on {name}\n"), None, None)
            }
            Planned::Would(plan) => {
                write_switch(out, &plan_switch_text(&target, &plan), None, None)
            }
        };
    }
    match repository.switch(&target, changes, &actor, &AllowAll) {
        Ok(Switched::AlreadyOn(name)) => {
            write_switch(out, &format!("Already on {name}\n"), None, None)
        }
        Ok(Switched::Done {
            snapshot,
            entry,
            handled,
            ..
        }) => write_switch(
            out,
            &switched_text(&target, snapshot.as_deref(), &handled, &entry),
            Some(entry.number()),
            snapshot.as_deref().map(oplog::Entry::number),
        ),
        Err(error) => {
            if error.made() {
                if let Some(entry) = error.entry() {
                    // The message of the error names the entries too, so a failure to write is
                    // not reported on top of it.
                    let _ = out.write_all(
                        switched_text(&target, error.snapshot(), &Handled::Nothing, entry)
                            .as_bytes(),
                    );
                }
            }
            Err(CliError::Switch(error))
        }
    }
}

/// Writes the result of a switch. `switched` and `snapshot` are the entries that the call made.
fn write_switch(
    out: &mut dyn Write,
    text: &str,
    switched: Option<u64>,
    snapshot: Option<u64>,
) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        // The reader of a pipe has had enough, and nothing was made that only this text names.
        Err(error)
            if error.kind() == io::ErrorKind::BrokenPipe
                && switched.is_none()
                && snapshot.is_none() =>
        {
            Ok(())
        }
        Err(source) => Err(CliError::SwitchOutput {
            switched,
            snapshot,
            source,
        }),
    }
}

/// What a switch did: the snapshot, the move, what became of the changes, and how to undo it.
/// An error after the switch was made does not know what became of the changes.
fn switched_text(
    target: &SwitchTarget,
    snapshot: Option<&oplog::Entry>,
    handled: &Handled,
    entry: &oplog::Entry,
) -> String {
    // HEAD named the branch already: the switch only brought the working copy to its tip.
    let head_stays = entry.change().is_some_and(|change| change.head().is_none());
    let what = match target {
        SwitchTarget::Existing(name) if head_stays => {
            format!("Brought the working copy to the tip of branch {name}")
        }
        SwitchTarget::Existing(name) => format!("Switched to branch {name}"),
        SwitchTarget::Create { name, .. } => format!("Switched to a new branch {name}"),
        SwitchTarget::Detach(revision) => format!("Detached HEAD at {}", qualified(revision)),
    };
    format!(
        "{}{what} as entry {}\n{}To undo it: stemma op restore {}\n",
        saved_text(snapshot),
        entry.number(),
        handled_text(handled, true),
        entry.number()
    )
}

/// Replays the commits of the current branch on a target (ADR-010). The core takes the snapshot
/// first. As for `switch`, the result is written before an error that follows a rebase that was
/// made (exit code 3), so that a script finds the entry that undoes it. A closed pipe is no
/// failure for "up to date", and it is one after a rebase, because the output is the only place
/// that names the entry.
fn rebase(args: RebaseArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    match repository.rebase(&args.target, &actor, &AllowAll) {
        Ok(Rebased::UpToDate) => write_rebase(
            out,
            &format!("Already up to date with {}\n", qualified(&args.target)),
            None,
            None,
        ),
        Ok(done @ Rebased::Done { .. }) => {
            let Rebased::Done {
                snapshot, entry, ..
            } = &done
            else {
                unreachable!("matched above")
            };
            write_rebase(
                out,
                &rebased_text(&args.target, &done),
                Some(entry.number()),
                snapshot.as_deref().map(oplog::Entry::number),
            )
        }
        Err(error) => {
            if error.made() {
                if let Some(entry) = error.entry() {
                    // The message of the error names the entries too, so a failure to write is
                    // not reported on top of it.
                    let text = format!(
                        "{}Rebased onto {} as entry {}\nTo undo it: stemma op restore {}\n",
                        saved_text(error.snapshot()),
                        qualified(&args.target),
                        entry.number(),
                        entry.number()
                    );
                    let _ = out.write_all(text.as_bytes());
                }
            }
            Err(CliError::Rebase(error))
        }
    }
}

/// Writes the result of a rebase. `rebased` and `snapshot` are the entries that the call made.
fn write_rebase(
    out: &mut dyn Write,
    text: &str,
    rebased: Option<u64>,
    snapshot: Option<u64>,
) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        // The reader of a pipe has had enough, and nothing was made that only this text names.
        Err(error)
            if error.kind() == io::ErrorKind::BrokenPipe
                && rebased.is_none()
                && snapshot.is_none() =>
        {
            Ok(())
        }
        Err(source) => Err(CliError::RebaseOutput {
            rebased,
            snapshot,
            source,
        }),
    }
}

/// What a rebase did: the snapshot, the move, the commits it replayed with their conflicts, the
/// conflicts of the working copy, and how to undo it.
fn rebased_text(target: &Revision, done: &Rebased) -> String {
    let Rebased::Done {
        snapshot,
        entry,
        branch,
        replayed,
        conflicts,
        ..
    } = done
    else {
        return String::new();
    };
    let mut text = saved_text(snapshot.as_deref());
    let count = replayed.len();
    text.push_str(&format!(
        "Rebased {branch} onto {} as entry {}: {count} commit{} replayed\n",
        qualified(target),
        entry.number(),
        if count == 1 { "" } else { "s" }
    ));
    for commit in replayed {
        for file in &commit.conflicts {
            text.push_str(&format!(
                "Commit {} has an open conflict in {} ({} sides)\n",
                commit.commit, file.path, file.sides
            ));
        }
    }
    for path in conflicts {
        text.push_str(&format!(
            "The working copy has an open conflict in {path}\n"
        ));
    }
    text.push_str(&format!(
        "To undo it: stemma op restore {}\n",
        entry.number()
    ));
    text
}

/// The lines about the changes of the working copy: carried (with the paths in conflict), or left
/// behind. Nothing for a working copy without changes. `done` picks the tense.
fn handled_text(handled: &Handled, done: bool) -> String {
    match handled {
        Handled::Nothing => String::new(),
        Handled::Discarded if done => {
            "Left the changes behind; the log keeps them, and `op restore` brings them back\n"
                .to_owned()
        }
        Handled::Discarded => "    discard the changes of the working copy\n".to_owned(),
        Handled::Carried { conflicts } => {
            let mut text = if done {
                "Carried the changes of the working copy to the new base\n".to_owned()
            } else {
                "    carry the changes of the working copy to the new base\n".to_owned()
            };
            for path in conflicts {
                text.push_str(&format!(
                    "{}conflict {}\n",
                    if done { "C " } else { "    " },
                    escape_path(path)
                ));
            }
            text
        }
    }
}

/// What a switch would do: the pointers, the changes, and the files.
fn plan_switch_text(target: &SwitchTarget, plan: &SwitchPlan) -> String {
    use crate::op_log::{value, HeadValue};
    let mut text = format!(
        "Would {}; nothing is written\n",
        match target {
            SwitchTarget::Existing(name) if plan.head_stays() => {
                format!("bring the working copy to the tip of branch {name}")
            }
            SwitchTarget::Existing(name) => format!("switch to branch {name}"),
            SwitchTarget::Create { name, .. } => format!("switch to a new branch {name}"),
            SwitchTarget::Detach(revision) => format!("detach HEAD at {}", qualified(revision)),
        }
    );
    if plan.repeats() {
        text.push_str("    finish the switch that stopped\n");
    }
    text.push_str(&format!(
        "    head  {}\n",
        value(Some(&HeadValue(plan.head())))
    ));
    if let Some((name, commit)) = plan.created() {
        text.push_str(&format!(
            "    branch {}  (none) -> {}\n",
            name.to_string().escape_debug(),
            value(Some(commit))
        ));
    }
    text.push_str(&format!("    base  {}\n", value(Some(&plan.commit()))));
    text.push_str(&handled_text(plan.handled(), false));
    for write in plan.checkout().writes() {
        text.push_str(&format!("    write {}\n", escape_path(write.path())));
    }
    for path in plan.checkout().removals() {
        text.push_str(&format!("    remove {}\n", escape_path(path)));
    }
    if !plan.repeats() {
        text.push_str(
            "A real run saves unsaved changes first; the plan is made from the saved working copy\n",
        );
    }
    text
}

/// Merges a branch into the branch that HEAD names (ADR-010): a fast-forward if HEAD's branch is
/// behind, nothing if the branch is merged already, otherwise a merge commit. A conflict is no
/// failure; the commit records it, and the output lists its paths. The core takes the snapshot
/// first and carries the working-copy commit onto the new tip. The result is written before an
/// error that follows a merge that was made (exit code 3), so that a script finds the entry that
/// undoes it. A closed pipe is no failure for "already up to date" without a snapshot entry, and
/// it is one after a merge or a snapshot entry, because the output is the only place that names
/// the entry.
fn merge(args: MergeArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    match repository.merge(&args.branch, args.message.as_deref(), &actor, &AllowAll) {
        Ok(Merged::UpToDate { snapshot }) => write_merge(
            out,
            &format!(
                "{}Already up to date with {}\n",
                saved_text(snapshot.as_deref()),
                args.branch
            ),
            None,
            snapshot.as_deref().map(oplog::Entry::number),
        ),
        Ok(done @ Merged::Done { .. }) => {
            let Merged::Done {
                snapshot, entry, ..
            } = &done
            else {
                unreachable!("the pattern is `Done`")
            };
            write_merge(
                out,
                &merged_text(&done),
                Some(entry.number()),
                snapshot.as_deref().map(oplog::Entry::number),
            )
        }
        Err(error) => {
            if error.made() {
                if let (Some(entry), Some(result)) = (error.entry(), error.result()) {
                    // The message of the error names the entries too, so a failure to write is
                    // not reported on top of it.
                    let text = merge_result_text(
                        error.snapshot(),
                        entry,
                        (&result.branch, &args.branch),
                        (result.kind, result.commit),
                        &result.conflicts,
                    );
                    let _ = out.write_all(text.as_bytes());
                }
            }
            Err(CliError::Merge(error))
        }
    }
}

/// Writes the result of a merge. `merged` and `snapshot` are the entries that the call made.
fn write_merge(
    out: &mut dyn Write,
    text: &str,
    merged: Option<u64>,
    snapshot: Option<u64>,
) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        // The reader of a pipe has had enough, and nothing was made that only this text names.
        Err(error)
            if error.kind() == io::ErrorKind::BrokenPipe
                && merged.is_none()
                && snapshot.is_none() =>
        {
            Ok(())
        }
        Err(source) => Err(CliError::MergeOutput {
            merged,
            snapshot,
            source,
        }),
    }
}

/// What a merge did: the snapshot, the move, the conflicts, and how to undo it.
fn merged_text(done: &Merged) -> String {
    let Merged::Done {
        snapshot,
        entry,
        branch,
        merged,
        kind,
        commit,
        conflicts,
        ..
    } = done
    else {
        return String::new();
    };
    merge_result_text(
        snapshot.as_deref(),
        entry,
        (branch, merged),
        (*kind, *commit),
        conflicts,
    )
}

/// The text of a merge that was made, from its parts: `branches` are the branch that moved and
/// the branch that was merged in.
fn merge_result_text(
    snapshot: Option<&oplog::Entry>,
    entry: &oplog::Entry,
    branches: (&BranchName, &BranchName),
    (kind, commit): (MergeKind, CommitId),
    conflicts: &[String],
) -> String {
    let (branch, merged) = branches;
    let what = match kind {
        MergeKind::FastForward => {
            format!("Fast-forwarded {branch} to {merged} (commit {commit})")
        }
        MergeKind::MergeCommit => format!("Merged {merged} into {branch} (commit {commit})"),
    };
    let mut text = format!(
        "{}{what} as entry {}\n",
        saved_text(snapshot),
        entry.number()
    );
    if !conflicts.is_empty() {
        text.push_str("Conflicts:\n");
        for path in conflicts {
            text.push_str(&format!("C {}\n", escape_path(path)));
        }
    }
    text.push_str(&format!(
        "To undo it: stemma op restore {}\n",
        entry.number()
    ));
    text
}

/// Purges a blob (ADR-014), or shows what that would do. The core refuses an agent before it
/// reads the history. Without `--apply` the command writes nothing, not even a snapshot, and a
/// closed pipe is not a failure. With `--apply` the purge is made: it takes a snapshot, rewrites
/// the history, replaces the entries by stubs, and deletes the objects; `--resume` finishes a
/// purge that stopped, and `--abort` undoes one that stopped before its entry was written.
fn purge(args: PurgeArgs, out: &mut dyn Write) -> Result<(), CliError> {
    // A usage error comes first, as for the errors of the parser: a purge of the hub needs the
    // reason and the key of the owner (STEMMA-389).
    if args.remote.is_some() && args.apply && (args.reason.is_none() || args.key.is_none()) {
        Cli::command()
            .bin_name("stemma")
            .find_subcommand_mut("purge")
            .expect("the purge command exists")
            .error(
                ErrorKind::MissingRequiredArgument,
                "`--remote` with `--apply` needs `--reason <TEXT>` and `--key <KEY_FILE>`",
            )
            .exit()
    }
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    if let Some(remote) = args.remote {
        let blob = args
            .blob
            .expect("the parser requires the blob without --resume or --abort");
        let remote_args = purge_remote::RemoteArgs {
            blob,
            remote,
            apply: args.apply,
            move_tags: args.move_tags,
            reason: args.reason.as_deref(),
            key: args.key.as_deref(),
        };
        return purge_remote::purge_remote(&repository, &actor, remote_args, out);
    }
    let (made, text) = if args.resume {
        let purged = repository
            .resume_purge(&actor, &AllowAll)
            .map_err(CliError::ApplyPurge)?;
        warn_scratch_left(&purged);
        purged_text("Finished the purge of", &purged)
    } else if args.abort {
        let aborted = repository
            .abort_purge(&actor, &AllowAll)
            .map_err(CliError::ApplyPurge)?;
        let made = format!(
            "Undid the purge of {}; removed {} new objects",
            blobs_named(aborted.plan()),
            aborted.removed().len()
        );
        (made.clone(), format!("{made}\n"))
    } else {
        let tags = if args.move_tags {
            TagPolicy::Move
        } else {
            TagPolicy::Refuse
        };
        if let Some(remote) = args.follow {
            return follow_purge(&repository, &remote, &actor, tags, args.apply, out);
        }
        let blob = args
            .blob
            .expect("the parser requires the blob without --resume, --abort, or --follow");
        if !args.apply {
            let plan = repository
                .plan_purge_with(blob, &actor, &AllowAll, tags)
                .map_err(CliError::Purge)?;
            return match out.write_all(purge_text(&plan, args.move_tags).as_bytes()) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                Err(error) => Err(CliError::PurgeOutput(error)),
            };
        }
        let purged = repository
            .apply_purge_with(blob, &actor, &AllowAll, tags)
            .map_err(CliError::ApplyPurge)?;
        warn_scratch_left(&purged);
        purged_text("Purged", &purged)
    };
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::PurgedOutput { made, source }),
    }
}

/// Follows the purges of `main` on the hub of `remote` (ADR-014), or shows what that would do.
/// Without `apply` it writes nothing; with it, the derived blobs are purged together in one purge
/// (STEMMA-407). If it stops, its journal finishes it, or before its entry undoes it, as a whole.
/// A closed pipe is not a failure.
fn follow_purge(
    repository: &Repository,
    remote: &stemma_core::remote::RemoteName,
    actor: &Actor,
    tags: TagPolicy,
    apply: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    if !apply {
        let plan = repository
            .plan_follow(remote, actor, &AllowAll, tags)
            .map_err(CliError::FollowPurge)?;
        if plan.blobs().is_empty() {
            warn_moved_away(&plan);
        }
        let text = follow_text(&plan, tags == TagPolicy::Move);
        return match out.write_all(text.as_bytes()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(error) => Err(CliError::PurgeOutput(error)),
        };
    }
    let followed = match repository.apply_follow(remote, actor, &AllowAll, tags) {
        Ok(followed) => followed,
        Err(error) => {
            // The purge left its journal or is finished: `--resume` cannot name the paths, as
            // the journal keeps none, so they are named now, before the error. An output that
            // cannot be written leaves the error to report.
            let _ = out.write_all(secret_paths_text(STOPPED_AT, error.secret_paths()).as_bytes());
            return Err(CliError::FollowPurge(error));
        }
    };
    let plan = followed.plan();
    let made = if plan.blobs().is_empty() {
        warn_moved_away(plan);
        nothing_to_follow(plan)
    } else {
        let count = plan.blobs().len();
        let noun = if count == 1 { "blob" } else { "blobs" };
        format!(
            "Followed the purges of `main` on {}: purged {count} {noun}",
            plan.remote()
        )
    };
    let mut text = format!("{made}\n");
    if let Some(purged) = followed.purged() {
        warn_scratch_left(purged);
        text.push_str(&purged_text("Purged", purged).1);
    }
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::PurgedOutput { made, source }),
    }
}

/// The line of a clone that holds none of the commits that the purges removed from the history
/// that its fetches brought. A commit of its own that reached `main` on the hub by a push of
/// another branch is not part of that history, so the line names the way out for it. Where the
/// recording fetch moved another branch away from a commit that the clone still holds, the
/// warnings of [`warn_moved_away`] name it, and the line does not claim that there is nothing
/// to purge (STEMMA-406).
fn nothing_to_follow(plan: &FollowPurgePlan) -> String {
    if plan.moved_away().is_empty() {
        format!(
            "Nothing to purge: this clone holds no commit that the purges of `main` on {} \
             removed from what its fetches brought; a commit of its own that reached `main` on \
             the hub by another branch is purged with `stemma purge BLOB --apply`",
            plan.remote()
        )
    } else {
        format!(
            "Nothing derived: this clone holds no commit that the purges of `main` on {} removed \
             from what its fetches of `main` brought, but see the warning about the other \
             remote branches; nothing is written",
            plan.remote()
        )
    }
}

/// Warns, on the standard error, of every other remote branch that the fetch which recorded a
/// purge moved away from a commit that the clone still holds and nothing reaches any more: a
/// commit of the clone that reached `main` on the hub through it may hold a purged blob that
/// `--follow` does not see (STEMMA-406).
fn warn_moved_away(plan: &FollowPurgePlan) {
    for moved in plan.moved_away() {
        // A warning that cannot be written is dropped on purpose, as in `main`.
        let _ = writeln!(io::stderr(), "{}", moved_away_warning(moved));
    }
}

/// The warning of [`warn_moved_away`] for one remote reference.
fn moved_away_warning(moved: &MovedAway) -> String {
    let how = match moved.new {
        Some(new) => format!("moved `{}` from {} to {new}", moved.name, moved.old),
        None => format!("deleted `{}`, which named {}", moved.name, moved.old),
    };
    format!(
        "stemma: warning: the fetch that recorded the purge {how}; this clone still holds that \
         commit, and the new history of `main` lacks it. If a commit of this clone reached \
         `main` on the hub through that branch, its secret is not purged by `--follow`: purge \
         it with `stemma purge BLOB --apply` and the blob ID from the owner"
    )
}

/// What `purge --follow` would do: a first line, one line for each purge of the hub, for each
/// check of the rewrite, and for each blob, and a last line that says how to make it. A clone
/// that holds none of the blobs gets the one line of [`nothing_to_follow`].
fn follow_text(plan: &FollowPurgePlan, move_tags: bool) -> String {
    if plan.blobs().is_empty() {
        return format!("{}\n", nothing_to_follow(plan));
    }
    let mut text = format!(
        "Would follow the purges of `main` on {}; nothing is written\n",
        plan.remote()
    );
    for purge in plan.purges() {
        text.push_str(&format!(
            "    purge {} -> {} by {}\n",
            purge.old, purge.new, purge.actor
        ));
    }
    for check in plan.checks() {
        let against = match check.expected {
            Some(_) => "the new tip of the purge",
            None => "in the new history",
        };
        text.push_str(&format!(
            "    rewrite {} -> {} ({against})\n",
            check.old, check.rewritten
        ));
    }
    for blob in plan.blobs() {
        text.push_str(&format!("    blob {blob}\n"));
    }
    let tags = if move_tags { " --move-tags" } else { "" };
    text.push_str(&format!(
        "Run it with --follow {} --apply{tags}; one purge takes every blob, and a purge \
         cannot be undone\n",
        plan.remote()
    ));
    text
}

/// Warns about each scratch file in `tmp/` that the purge could not remove: it may hold the secret
/// after a failed write (ADR-014). The purge itself succeeded, so this is no error.
fn warn_scratch_left(purged: &Purged) {
    for path in purged.scratch_left() {
        // A warning that cannot be written is dropped on purpose, as in `main`.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: could not remove the scratch file `{}`; it may hold the secret, \
             remove it by hand",
            path.display()
        );
    }
}

/// What a purge would do: a first line, the lines of [`plan_lines`], and a last line that says how
/// to make it. The last line repeats `--move-tags` if it was given, because the purge refuses to
/// move a tag without it.
fn purge_text(plan: &PurgePlan, move_tags: bool) -> String {
    let options = if move_tags {
        "--apply --move-tags"
    } else {
        "--apply"
    };
    format!(
        "Would purge {}; nothing is written\n{}Run it with {options}; \
         a purge cannot be undone\n",
        blobs_named(plan),
        plan_lines(plan),
    )
}

/// The blobs of a purge for a line of the output: `blob <id>`, or `blobs <id>, <id>` for the
/// purge of several blobs that `purge --follow` makes (STEMMA-407).
pub(crate) fn blobs_named(plan: &PurgePlan) -> String {
    blobs_text(plan.purged_blobs())
}

/// [`blobs_named`] for a list of blobs.
fn blobs_text(blobs: &[stemma_core::object::BlobId]) -> String {
    let ids: Vec<String> = blobs.iter().map(ToString::to_string).collect();
    match ids.as_slice() {
        [one] => format!("blob {one}"),
        more => format!("blobs {}", more.join(", ")),
    }
}

/// What a purge did: the snapshot that came first, a line with the blob or blobs and the `purge`
/// entries, the lines of [`plan_lines`], and the paths at which the history held them, with the
/// advice to exclude them: a file that is still there is untracked now, but `track .` would save
/// the secret again (ADR-014). `done` says what was done: the purge, or its end. Returns the line
/// with the entries as well, for an error of the output.
fn purged_text(done: &str, purged: &Purged) -> (String, String) {
    let numbers: Vec<String> = purged
        .entries()
        .iter()
        .map(|entry| entry.number().to_string())
        .collect();
    let entries = match numbers.as_slice() {
        [one] => format!("entry {one}"),
        more => format!("entries {}", more.join(", ")),
    };
    let made = format!(
        "{done} {} as {entries} of the operation log",
        blobs_named(purged.plan())
    );
    let mut text = format!(
        "{}{made}\n{}",
        saved_text(purged.snapshot()),
        plan_lines(purged.plan())
    );
    text.push_str(&secret_paths_text(PURGED_AT, purged.paths()));
    (made, text)
}

/// The first line of [`secret_paths_text`] for a purge that is finished.
const PURGED_AT: &str = "The secret was at these paths; a file that is still there is untracked \
                         now, but `track .` saves it again, so name it in `.stemmaignore` or \
                         remove it:";

/// The first line of [`secret_paths_text`] for a purge that failed and left its journal or is
/// finished: `--resume` cannot name the paths.
const STOPPED_AT: &str = "The secret was at these paths; once the purge is finished, a file that \
                          is still there is untracked, but `track .` saves it again, so name it \
                          in `.stemmaignore` or remove it:";

/// The paths at which the history held a purged blob after the line `first`, which advises to
/// exclude them, or nothing if there is no path.
fn secret_paths_text(first: &str, paths: &[String]) -> String {
    let mut text = String::new();
    if !paths.is_empty() {
        text.push_str(first);
        text.push('\n');
        for path in paths {
            text.push_str(&format!("    path {}\n", escape_path(path)));
        }
    }
    text
}

/// One line for each commit, pointer, and object of a purge, and one line for the stubs.
fn plan_lines(plan: &PurgePlan) -> String {
    use crate::op_log::{value, HeadValue};
    let mut text = String::new();
    for (old, new) in plan.rewrites() {
        text.push_str(&format!("    rewrite {old} -> {new}\n"));
    }
    // The worktree is named only if it is a linked one, so that a repository with the main
    // worktree alone reads as before.
    let at = |worktree: &str| {
        if worktree == "main" {
            String::new()
        } else {
            format!(" of the worktree {}", mask_controls(worktree))
        }
    };
    for (worktree, head) in plan.heads() {
        text.push_str(&format!(
            "    head{}  {} -> {}\n",
            at(worktree),
            value(head.before().map(HeadValue).as_ref()),
            value(head.after().map(HeadValue).as_ref())
        ));
    }
    for (worktree, moved) in plan.working_copies() {
        text.push_str(&format!(
            "    working-copy{}  {} -> {}\n",
            at(worktree),
            value(moved.before()),
            value(moved.after())
        ));
    }
    for (name, moved) in plan.branches() {
        text.push_str(&format!(
            "    branch {}  {} -> {}\n",
            name.to_string().escape_debug(),
            value(moved.before()),
            value(moved.after())
        ));
    }
    for (name, moved) in plan.tags() {
        text.push_str(&format!(
            "    tag {}  {} -> {}\n",
            name.to_string().escape_debug(),
            value(moved.before()),
            value(moved.after())
        ));
    }
    if !plan.entries().is_empty() {
        text.push_str(&format!("    stub entries {}\n", ranges(plan.entries())));
    }
    for commit in plan.deleted_commits() {
        text.push_str(&format!("    delete commit {commit}\n"));
    }
    for tree in plan.deleted_trees() {
        text.push_str(&format!("    delete tree {tree}\n"));
    }
    for blob in plan.deleted_blobs() {
        text.push_str(&format!("    delete blob {blob}\n"));
    }
    for blob in plan.purged_blobs() {
        text.push_str(&format!("    delete blob {blob}\n"));
    }
    text
}

/// Numbers in ascending order as ranges: `3, 5-7`.
fn ranges(numbers: &[u64]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut index = 0;
    while index < numbers.len() {
        let start = numbers[index];
        let mut end = start;
        while index + 1 < numbers.len() && numbers[index + 1] == end + 1 {
            index += 1;
            end = numbers[index];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        index += 1;
    }
    parts.join(", ")
}

/// Puts back the old values of an entry, or shows what that would do. The core plans first, so a
/// missing commit or a file in the way is an error before anything is written, and it saves the
/// working directory in a snapshot before it changes it.
///
/// The result is written before an error that follows a restore that was made (exit code 3), as
/// `commit` does, so that a script finds the entry that undoes it. A closed pipe is no failure for
/// a plan or for nothing to restore; after a restore it is, because the output is the only place
/// that names the entry.
fn restore(args: OpRestoreArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    if args.dry_run {
        let plan = repository
            .plan_restore(args.number, args.force, &actor, &AllowAll)
            .map_err(CliError::Restore)?;
        return write_restore(out, &plan_text(args.number, plan.as_ref()), None, None);
    }
    match repository.restore(args.number, args.force, &actor, &AllowAll) {
        Ok(result) => write_restore(
            out,
            &restored_text(args.number, result.snapshot(), result.entry()),
            result.entry().map(oplog::Entry::number),
            result.snapshot().map(oplog::Entry::number),
        ),
        Err(error) => {
            if error.pointer_moved() {
                // The message of the error names the entries too, so a failure to write is not
                // reported on top of it.
                let _ = out.write_all(made_text(args.number, &error).as_bytes());
            }
            Err(CliError::Restore(error))
        }
    }
}

/// Writes the result of a restore or a plan. `restored` and `snapshot` are the entries that the
/// call made.
fn write_restore(
    out: &mut dyn Write,
    text: &str,
    restored: Option<u64>,
    snapshot: Option<u64>,
) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        // The reader of a pipe has had enough, and nothing was made that only this text names.
        Err(error)
            if error.kind() == io::ErrorKind::BrokenPipe
                && restored.is_none()
                && snapshot.is_none() =>
        {
            Ok(())
        }
        Err(source) => Err(CliError::RestoreOutput {
            restored,
            snapshot,
            source,
        }),
    }
}

/// The line that says there is nothing to move.
fn nothing_to_restore(number: u64) -> String {
    format!("Nothing to restore: every pointer of entry {number} has its old value already\n")
}

/// What a restore would do: the pointers, the files, and a note about unsaved changes.
fn plan_text(number: u64, plan: Option<&RestorePlan>) -> String {
    use crate::op_log::{value, HeadValue};
    let Some(plan) = plan else {
        return nothing_to_restore(number);
    };
    let mut text = format!("Would restore the state before entry {number}; nothing is written\n");
    if let Some(head) = plan.head() {
        text.push_str(&format!(
            "    head  {} -> {}\n",
            value(head.before().map(HeadValue).as_ref()),
            value(head.after().map(HeadValue).as_ref())
        ));
    }
    if let Some(moved) = plan.working_copy() {
        text.push_str(&format!(
            "    working-copy  {} -> {}\n",
            value(moved.before()),
            value(moved.after())
        ));
    }
    for (name, moved) in plan.branches() {
        text.push_str(&format!(
            "    branch {}  {} -> {}\n",
            name.to_string().escape_debug(),
            value(moved.before()),
            value(moved.after())
        ));
    }
    for (name, moved) in plan.remotes() {
        text.push_str(&format!(
            "    remote {}  {} -> {}\n",
            name.to_string().escape_debug(),
            value(moved.before().map(|reference| &reference.commit)),
            value(moved.after().map(|reference| &reference.commit))
        ));
    }
    if let Some(checkout) = plan.checkout().filter(|checkout| !checkout.is_empty()) {
        for write in checkout.writes() {
            text.push_str(&format!("    write {}\n", escape_path(write.path())));
        }
        for path in checkout.removals() {
            text.push_str(&format!("    remove {}\n", escape_path(path)));
        }
        text.push_str(
            "A real run saves unsaved changes first; the files above are replaced all the same\n",
        );
    }
    text
}

/// The line that names the snapshot that came first.
fn saved_text(snapshot: Option<&oplog::Entry>) -> String {
    snapshot.map_or_else(String::new, |entry| {
        format!("Saved the working copy first as entry {}\n", entry.number())
    })
}

/// What a restore did: the snapshot, the entry of the restore, and how to undo it.
fn restored_text(
    number: u64,
    snapshot: Option<&oplog::Entry>,
    entry: Option<&oplog::Entry>,
) -> String {
    let saved = saved_text(snapshot);
    match entry {
        Some(entry) => format!(
            "{saved}Restored the state before entry {number} as entry {}\nTo undo it: stemma op \
             restore {}\n",
            entry.number(),
            entry.number()
        ),
        None => format!("{saved}{}", nothing_to_restore(number)),
    }
}

/// What a restore that was made or half made has done, for the output before its error. If only
/// the snapshot before it moved a pointer and the restore itself failed, the text names only the
/// snapshot: the restore moved nothing that its entry could undo.
fn made_text(number: u64, error: &RestoreError) -> String {
    if let RestoreError::AfterSnapshot { source, .. } = error {
        if !source.pointer_moved() {
            return saved_text(error.snapshot());
        }
    }
    match (error.half_made(), error.entry()) {
        (true, Some(entry)) => format!(
            "{}Half made: entry {} of the restore moved some of the pointers of entry {number}\n\
             To finish it, before any other command: stemma op restore {number}\n",
            saved_text(error.snapshot()),
            entry.number()
        ),
        _ => restored_text(number, error.snapshot(), error.entry()),
    }
}

/// Lists the newest entries. The names of all files are listed, which finds a gap or a foreign
/// file; only the files of the entries that are shown are read, so damage in an older entry goes
/// unnoticed. Everything is read before anything is written, so an entry that is damaged gives an
/// error and no partial list.
///
/// The values of HEAD and of the branches that the entries name are read after the entries. With
/// the chain of the entries they decide whether each move took effect (see `oplog::outcomes`). If
/// the references cannot be read, the command warns and shows what the chain decides. A writer
/// may be between its entry and its move while the references are read: the lock is looked at
/// before and after, and the log is listed again, and if anything shows a writer, a pointer that
/// still has its old value is not called a failed move.
fn show_op_log(args: OpLogArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(&args.repository)?;
    let log = repository.oplog();
    let numbers = log.numbers().map_err(CliError::OpLog)?;
    if numbers.is_empty() {
        return Err(CliError::EmptyLog);
    }
    // The shown entries are the newest ones, so every later entry of a pointer is among them, and
    // only the last entry of a pointer needs its value now. The purge entry of a shown stub comes
    // after it, so it is shown too, and `tail` checks the stubs.
    let window = log.window(args.limit.get()).map_err(CliError::OpLog)?;
    if let Some((number, error)) = window.unchecked() {
        if error.kind() == FailureKind::Damaged {
            return Err(CliError::OpLogUnchecked {
                number,
                reason: error.to_string(),
            });
        }
        // A warning that cannot be written is dropped on purpose, as in `main`.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: the link of the oldest shown entry to entry {number} was not \
             checked, nor the tip file if it names that entry, as the entry cannot be read: \
             {error}; `stemma op verify` checks the whole log"
        );
    }
    let entries = window.into_entries();
    let pending = oplog::pending_stubs(&entries);
    let names: BTreeSet<&BranchName> = entries
        .iter()
        .filter_map(oplog::Entry::change)
        .flat_map(|change| change.branches().iter().map(|(name, _)| name))
        .collect();
    let tag_names: BTreeSet<&BranchName> = entries
        .iter()
        .filter_map(oplog::Entry::change)
        .flat_map(|change| change.tags().iter().map(|(name, _)| name))
        .collect();
    let read = || -> Result<_, RefError> {
        let refs = repository.refs();
        let locked_before = refs.is_locked()?;
        let head = refs.head()?;
        // A missing file is not a pointer that does not exist: `init` records one, so the log
        // cannot say what the file held and the outcome of the working-copy entries stays unknown.
        let (working_copy, owner) = match (refs.working_copy(), refs.working_copy_owner()) {
            (Ok(commit), Ok(owner)) => (Some(commit), owner),
            (Err(RefError::NoWorkingCopy { .. }), _) => (None, None),
            (Err(error), _) | (_, Err(error)) => return Err(error),
        };
        let mut branches = Vec::new();
        for name in &names {
            if let Some(commit) = refs.branch(name)? {
                branches.push(((*name).clone(), commit));
            }
        }
        let mut tags = Vec::new();
        for name in &tag_names {
            if let Some(commit) = refs.tag(name)? {
                tags.push(((*name).clone(), commit));
            }
        }
        let remotes = refs.remote_refs()?;
        let locked_after = refs.is_locked()?;
        Ok((
            head,
            working_copy,
            owner,
            (branches, tags, remotes),
            locked_before || locked_after,
        ))
    };
    let current = match read() {
        Ok((head, working_copy, owner, (branches, tags, remotes), locked)) => {
            let unchanged = log.numbers().map_err(CliError::OpLog)? == numbers;
            let current = oplog::Current::new(head, branches, !locked && unchanged)
                .in_worktree(repository.worktree_name().unwrap_or("main"))
                .with_tags(tags)
                .with_remotes(remotes);
            Some(match working_copy {
                Some(commit) => current.with_working_copy(Some(commit)).with_owner(owner),
                None => {
                    // A warning that cannot be written is dropped on purpose, as in `main`.
                    let _ = writeln!(
                        io::stderr(),
                        "stemma: warning: there is no working-copy commit, so the outcome of its \
                         moves is not known"
                    );
                    current
                }
            })
        }
        Err(error) if error.kind() == FailureKind::Damaged => {
            return Err(CliError::OpLogRefs(error));
        }
        Err(error) => {
            // A warning that cannot be written is dropped on purpose, as in `main`.
            let _ = writeln!(
                io::stderr(),
                "stemma: warning: could not read the references, so the outcome of the newest \
                 entries is not known: {error}"
            );
            None
        }
    };
    let outcomes = oplog::outcomes(&entries, current.as_ref());
    for (entry, outcome) in entries.iter().zip(outcomes).rev() {
        let pending = pending.contains(&entry.number());
        let written = if args.json {
            writeln!(out, "{}", op_log::json(entry, outcome, pending))
        } else {
            write!(out, "{}", op_log::text(entry, outcome, pending))
        };
        match written {
            // The reader of a pipe, such as `head`, has had enough: that is not a failure.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(source) => {
                return Err(CliError::Write {
                    entry: entry.number(),
                    source,
                });
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// Shows the commits that lead to the working-copy commit, children before parents. The walk
/// starts at the working-copy commit, which is `@`: on a branch it is the child of the branch tip
/// (ADR-010), so the tip and all of its ancestors follow. It only reads and takes no snapshot, so
/// it needs no actor. A closed pipe is not a failure.
fn show_log(args: LogArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(&args.repository)?;
    let working_copy = repository
        .refs()
        .working_copy()
        .map_err(CliError::LogRefs)?;
    let commits = history::ancestors(
        repository.objects(),
        working_copy,
        if args.first_parent {
            Parents::First
        } else {
            Parents::All
        },
        args.limit.map(NonZeroUsize::get),
    )
    .map_err(CliError::History)?;
    for (id, commit) in &commits {
        let current = *id == working_copy;
        let text = if args.json {
            log_json(*id, commit, current)
        } else {
            log_text(*id, commit, current)
        };
        match out.write_all(text.as_bytes()) {
            // The reader of a pipe, such as `head`, has had enough: that is not a failure.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(source) => {
                return Err(CliError::LogWrite {
                    commit: *id,
                    source,
                })
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// One commit for a person: the mark and the ID, then the change, the parents (`-` for none), the
/// author, and the time. A message follows after a blank line, every line indented by four spaces.
/// A blank line ends the block, so a commit with an empty message, such as the working-copy commit
/// after `init`, has the header and one blank line. A `commit2` (an open conflict) is marked in the
/// header line with `conflict (N sides)`.
fn log_text(id: CommitId, commit: &AnyCommit, current: bool) -> String {
    let parents = commit
        .parents()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let mut text = format!(
        "{} {id}{}\n  change   {}\n  parents  {}\n  author   {}\n  time     {}\n",
        if current { '@' } else { 'o' },
        conflict_note(conflict_sides(commit), " conflict"),
        commit.change(),
        if parents.is_empty() { "-" } else { &parents },
        mask_controls(&commit.author().to_string()),
        op_log::utc(commit.timestamp())
    );
    // Split at `\n` only, so that the `\r` of a message with CRLF stays and is masked, as the JSON
    // form keeps it. Trailing newlines end the last line and are no lines of their own.
    let message = commit.message().trim_end_matches('\n');
    if !message.is_empty() {
        text.push('\n');
        for line in message.split('\n') {
            text.push_str("    ");
            text.push_str(&mask_controls(line));
            text.push('\n');
        }
    }
    text.push('\n');
    text
}

/// The number of sides of the conflict that a commit records, or `None` if it records none. Terms
/// that cancel are not counted.
fn conflict_sides(commit: &AnyCommit) -> Option<usize> {
    let sum = commit.tree_sum().simplify();
    (!sum.is_resolved()).then(|| sum.sides())
}

/// Whether `mask_controls` writes the character as `\u{..}`: the controls of Unicode (C0, DEL, and
/// C1) except the tab, and the characters that change how a terminal lays out or reads the text:
/// the separators U+2028 and U+2029, the direction marks U+200E, U+200F, and U+061C, and the
/// embeddings, overrides, and isolates of the bidirectional algorithm (U+202A to U+202E and
/// U+2066 to U+2069), which can make a line read other than it is stored.
fn is_masked(c: char) -> bool {
    (c.is_control() && c != '\t')
        || matches!(
            c,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'
                | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// The text with every character that [`is_masked`] selects written as `\u{..}`. The author and
/// the message come from the commit, so they must not steer the terminal of the reader. Other
/// characters, such as umlauts and the tab, stay as they are.
fn mask_controls(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    for c in text.chars() {
        if is_masked(c) {
            masked.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            masked.push(c);
        }
    }
    masked
}

/// One commit as one JSON object and a newline (`schema`, ADR-018): `commit`, `working_copy`
/// (true for `@`), `parents` (a list of IDs), `change`, `author`, `time` (seconds since the Unix
/// epoch, as the commit claims), `message` (verbatim), and `conflict`: `null`, or an object with
/// `sides` for a commit that records an open conflict.
fn log_json(id: CommitId, commit: &AnyCommit, current: bool) -> String {
    let parents: Vec<String> = commit
        .parents()
        .iter()
        .map(|parent| op_log::quote(&parent.to_string()))
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"commit\":{},\"working_copy\":{current},\"parents\":[{}],\
         \"change\":{},\"author\":{},\"time\":{},\"message\":{},\"conflict\":{}}}\n",
        op_log::quote(&id.to_string()),
        parents.join(","),
        op_log::quote(&commit.change().to_string()),
        op_log::quote(&commit.author().to_string()),
        commit.timestamp(),
        op_log::quote(commit.message()),
        conflict_sides(commit).map_or_else(
            || "null".to_owned(),
            |sides| format!("{{\"sides\":{sides}}}")
        )
    )
}

/// Checks the hash chain of the whole log and the tip file (see `FsOpLog::verify`), and the
/// anchor if one is given, the proofs of an enforcing repository, and the signed statements with
/// the entries that name them (ADR-025, `Repository::verify_statements`), and prints the anchor
/// of the last entry (ADR-011). The chain shows that
/// the entries agree with one another; whoever can write `.stemma` can compute it again, so only
/// an anchor kept outside the repository shows that the log was not rewritten. It only reads, and
/// a closed pipe is not a failure.
fn verify_op_log(args: OpVerifyArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(&args.repository)?;
    let entries = repository.oplog().verify().map_err(CliError::OpLog)?;
    let last = entries.last().ok_or(CliError::EmptyLog)?;
    if let Some(anchor) = args.anchor {
        let entry = entries
            .iter()
            .find(|entry| entry.number() == anchor.number)
            .ok_or(CliError::AnchorMissing {
                number: anchor.number,
            })?;
        let found = entry.hash().ok_or(CliError::AnchorUnchained {
            number: anchor.number,
        })?;
        if found != anchor.hash {
            return Err(CliError::AnchorMismatch { anchor, found });
        }
    }
    let start = oplog::chain_start(&entries);
    let mut text = format!("Checked {} entries of the operation log", entries.len());
    match start {
        Some(1) => text.push_str(": the hash chain holds.\n"),
        Some(start) => text.push_str(&format!(
            ": the hash chain holds from entry {start}; entries 1 to {} were written before it \
             and are not covered.\n",
            start - 1
        )),
        None => text.push_str(
            ": no entry is in the hash chain yet, so there is no anchor; the next entry starts \
             it.\n",
        ),
    }
    if let Some(anchor) = args.anchor {
        text.push_str(&format!(
            "Entry {} still has the hash of the anchor.\n",
            anchor.number
        ));
    }
    let register = match Mode::of(&repository) {
        Ok(Mode::Open) => None,
        Ok(Mode::Enforcing(register)) => {
            // A bound of another log counts from the `fetch` entry that brought it (ADR-026).
            let register = repository
                .register_for_log(&register, &entries)
                .map_err(CliError::LogId)?;
            let proofs = register::check_proofs(&repository.metadata_dir(), &register, &entries)
                .map_err(|error| CliError::RegisterDamaged(error.to_string()))?;
            text.push_str(&format!(
                "The actor register is valid, and {proofs} proofs of log entries hold against \
                 it.\n"
            ));
            Some(register)
        }
        Err(error) => return Err(CliError::RegisterDamaged(error.to_string())),
    };
    let verified = repository
        .verify_statements(&entries, register.as_ref())
        .map_err(|error| CliError::RegisterDamaged(error.to_string()))?;
    if verified.statements > 0 {
        text.push_str(&statements_text(verified, register.is_some()));
    }
    // The anchors that the hub holds for this log (ADR-026, STEMMA-313).
    if let Some(remote) = &args.hub {
        text.push_str(&anchors::verify_hub(
            &repository,
            remote,
            args.key.as_deref(),
        )?);
    }
    if let Some(hash) = last.hash() {
        let anchor = Anchor {
            number: last.number(),
            hash,
        };
        text.push_str(&format!("anchor {anchor}\n"));
    }
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::VerifyOutput(source)),
        Ok(()) => Ok(()),
    }
}

/// What `op verify` says about the signed statements of a repository that holds some.
fn statements_text(verified: StatementsVerified, enforcing: bool) -> String {
    let mut text = format!(
        "Checked {} signed statements: each is valid, and every entry that names one agrees \
         with it",
        verified.statements
    );
    text.push_str(if enforcing {
        ", and the signatures hold against the actor register.\n"
    } else {
        ".\n"
    });
    if verified.unnamed > 0 {
        text.push_str(&format!(
            "{} of them are named by no entry and count for nothing.\n",
            verified.unnamed
        ));
    }
    if verified.unsigned > 0 {
        text.push_str(&format!(
            "{} entries name a statement without a signature; an opening, an approval, or a \
             check result among them does not count in an enforcing repository.\n",
            verified.unsigned
        ));
    }
    if verified.unproven > 0 {
        text.push_str(&format!(
            "{} statements that a fetch brought do not hold against the actor register of this \
             clone; an opening among them makes no pull request here, and an approval or a \
             check result does not count. The register of the hub may be newer.\n",
            verified.unproven
        ));
    }
    text
}

/// Opens the repository that the directory of `-C` lies in (ADR-009): the directory itself, or
/// the nearest one above it that contains `.stemma`.
fn open(dir: &Path) -> Result<Repository, CliError> {
    discover(dir).map(|found| found.repository)
}

/// Finds the repository as [`open`] does, and warns if the search reached it through a link or
/// from inside a Git checkout below the root: a command in a link to a directory of another
/// repository works in that one, and a command in a Git worktree works in the repository above
/// it.
fn discover(dir: &Path) -> Result<Discovered, CliError> {
    let found = Repository::discover(dir).map_err(CliError::Open)?;
    if found.through_link {
        // A warning that cannot be written is dropped on purpose, as in `main`.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: `{}` leads through a link into the repository at `{}`",
            dir.display(),
            found.repository.path().display()
        );
    }
    if let Some(checkout) = &found.nested_git {
        // The files of the checkout are paths of the root, and a `track` or `commit` would write
        // them into its history unless `.stemmaignore` excludes the directory. Dropped on
        // purpose when it cannot be written, as above.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: `{}` lies in the Git checkout `{}` inside the repository at `{}`; \
             the command works in that repository",
            dir.display(),
            checkout.display(),
            found.repository.path().display()
        );
    }
    Ok(found)
}

/// Tracks the files and lists the ones that are new. `track` saves the tracked files as well, so
/// it is the snapshot that ADR-010 asks for before a command that changes something; `op log`
/// only reads and takes none.
fn track(args: TrackArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let Discovered {
        repository,
        subdirectory,
        ..
    } = discover(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    let paths: Vec<String> = args
        .paths
        .iter()
        .map(|path| normalize_path_in(&subdirectory, path))
        .collect();
    let result = repository.track(&paths, &actor, &AllowAll);
    finish_track(result, out).map_err(|error| below_the_root(error, &subdirectory))
}

/// The failure of a `track` that ran in `subdirectory` of the root: a refusal for the spelling of a
/// path becomes [`CliError::TrackSpelling`], so that its message names the path from there too.
/// Any other failure, and every failure at the root, stays as it is.
fn below_the_root(error: CliError, subdirectory: &str) -> CliError {
    match error {
        CliError::Track(error @ TrackError::Spelling { .. }) if !subdirectory.is_empty() => {
            CliError::TrackSpelling {
                error: Box::new(error),
                subdirectory: subdirectory.to_owned(),
            }
        }
        other => other,
    }
}

/// Writes what `track` did. If the files are tracked but a directory could not be flushed, the
/// list is written first, like the announcement of `init`, so that a script finds what exists
/// before it reads the error. If the list cannot be written, the error names the files and keeps
/// the flush error (`CliError::TrackOutput`). A closed pipe ends the output quietly, as it does
/// for `op log`; the flush error is still returned.
fn finish_track(result: Result<Tracking, TrackError>, out: &mut dyn Write) -> Result<(), CliError> {
    let (added, late) = match result {
        Ok(tracking) => (tracking.added, None),
        Err(TrackError::NotDurable { added, error }) => (added, Some(error)),
        Err(error) => return Err(CliError::Track(error)),
    };
    match out.write_all(track_text(&added).as_bytes()) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
        Err(source) => {
            return Err(CliError::TrackOutput {
                added,
                source,
                not_durable: late,
            });
        }
    }
    late.map_or(Ok(()), |error| {
        Err(CliError::Track(TrackError::NotDurable { added, error }))
    })
}

/// One line for each file that is tracked now and was not before, or one line that says there is
/// none. A name with a control character is written escaped, as in the other output.
fn track_text(added: &[String]) -> String {
    if added.is_empty() {
        return "No new files to track\n".to_owned();
    }
    added
        .iter()
        .map(|path| format!("tracked {}\n", escape_path(path)))
        .collect()
}

/// Whether the failed `commit` moved a pointer: the error says so itself, or it is the snapshot
/// before the commit that moved the working-copy commit and could not flush it.
fn pointer_moved(error: &CommitError) -> bool {
    error.pointer_moved()
        || matches!(
            error,
            CommitError::Snapshot(SnapshotError::Update(update)) if update.pointer_moved()
        )
}

/// Names the working-copy commit and starts a new one. The core saves the tracked files first, so
/// a change since the last command is part of the commit.
fn commit(args: CommitArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    let result = repository
        .commit(&args.message, &actor, &AllowAll)
        .map_err(CliError::Commit)?;
    if result.resumed {
        // A warning that cannot be written is dropped on purpose, as in `main`.
        let _ = writeln!(
            io::stderr(),
            "stemma: warning: this call finished a commit that had stopped; its message was not \
             used, and what changed since the stop is not in that commit"
        );
    }
    finish_commit_as(result, args.json, out)
}

/// The text form of [`finish_commit_as`], for tests.
#[cfg(test)]
fn finish_commit(result: Committed, out: &mut dyn Write) -> Result<(), CliError> {
    finish_commit_as(result, false, out)
}

/// Writes what `commit` did, as text or as the JSON object of ADR-018. If a directory could not
/// be flushed, the result is written first, so that a script can read the commit ID from the
/// output before it sees the error. A closed pipe ends the output quietly.
fn finish_commit_as(result: Committed, json: bool, out: &mut dyn Write) -> Result<(), CliError> {
    let text = if json {
        commit_json(&result)
    } else {
        commit_text(&result)
    };
    let committed = format!("{} on {}", result.commit, result.branch);
    let late = result.late;
    match out.write_all(text.as_bytes()) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
        Err(source) => {
            return Err(match late {
                Some(late) => CliError::CommitNotDurable {
                    committed,
                    source: Box::new(late),
                    output: Some(source),
                },
                None => CliError::CommitOutput { committed, source },
            });
        }
    }
    match late {
        Some(source) => Err(CliError::CommitNotDurable {
            committed,
            source: Box::new(source),
            output: None,
        }),
        None => Ok(()),
    }
}

/// The revision as the person wrote it: a branch given as `heads/NAME` keeps its prefix, because the
/// plain name can be a tag as well.
fn qualified(revision: &Revision) -> String {
    match revision {
        Revision::Branch(name) => format!("{BRANCH_PREFIX}{name}"),
        other => other.to_string(),
    }
}

/// The error for a qualified form (`prefix` and `name`) given as the name of a new branch.
fn reserved(prefix: &'static str, name: &BranchName) -> CliError {
    CliError::ReservedName(ReservedPrefix {
        name: format!("{prefix}{name}"),
        prefix,
    })
}

/// Creates the tag `NAME` at a commit, deletes it with `--delete`, or lists the tags if no name is
/// given (ADR-008). Creating writes the operation `tag` and deleting the operation `untag` to the
/// operation log (the core asks the authorizer for it, and the command passes `AllowAll` until the
/// policy of phase 4 exists); listing only reads. A tag that exists is refused, at this commit or
/// at another, because a tag never moves: a tag that was set wrongly is deleted and set again.
fn tag(args: TagArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let Some(name) = args.name else {
        return list_tags(&args.repository, args.json, out);
    };
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    if args.delete {
        return delete_tag(&repository, &name, &actor, args.json, out);
    }
    let commit = match args.commit {
        Some(id) => id,
        None => repository
            .refs()
            .resolve_head()
            .map_err(CliError::TagRefs)?
            .ok_or(CliError::NoCommitToTag)?
            .object_id(),
    };
    let operation = oplog::OperationName::try_new("tag").expect("`tag` is an operation name");
    repository
        .create_tag(&operation, &name, commit, &actor, &AllowAll)
        .map_err(CliError::Tag)?;
    let text = if args.json {
        tag_json(&name, commit)
    } else {
        format!("Tagged {name} at {commit}\n")
    };
    match out.write_all(text.as_bytes()) {
        // The reader of a pipe, such as `head`, has had enough: that is not a failure.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::TagOutput {
            made: format!("{name} at {commit}"),
            source,
        }),
        Ok(()) => Ok(()),
    }
}

/// Deletes the tag `name` at the commit that it has now. The commit goes to the core as the value
/// that the tag is expected to have, so a tag that was deleted and set again at another commit
/// since is not deleted by mistake.
fn delete_tag(
    repository: &Repository,
    name: &BranchName,
    actor: &Actor,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let commit = repository
        .refs()
        .tag(name)
        .map_err(CliError::TagRefs)?
        .ok_or_else(|| CliError::NoSuchTag(name.clone()))?;
    let operation = oplog::OperationName::try_new("untag").expect("`untag` is an operation name");
    repository
        .delete_tag(&operation, name, commit.object_id(), actor, &AllowAll)
        .map_err(CliError::Tag)?;
    let text = if json {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"tag\":{},\"commit\":{},\"deleted\":true}}\n",
            op_log::quote(name.as_str()),
            op_log::quote(&commit.to_string())
        )
    } else {
        format!("Deleted {name}, which was at {commit}\n")
    };
    match out.write_all(text.as_bytes()) {
        // The reader of a pipe, such as `head`, has had enough: that is not a failure.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::TagDeleteOutput {
            deleted: format!("{name}, which was at {commit}"),
            source,
        }),
        Ok(()) => Ok(()),
    }
}

/// The JSON object of a tag (ADR-018).
fn tag_json(name: &BranchName, commit: impl fmt::Display) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"tag\":{},\"commit\":{}}}\n",
        op_log::quote(name.as_str()),
        op_log::quote(&commit.to_string())
    )
}

/// Lists the tags with their commits, sorted by name.
fn list_tags(dir: &Path, json: bool, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(dir)?;
    let tags = repository.refs().tags().map_err(CliError::TagRefs)?;
    for (name, commit) in tags {
        let text = if json {
            tag_json(&name, commit)
        } else {
            format!("{name} {commit}\n")
        };
        match out.write_all(text.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(source) => {
                return Err(CliError::TagWrite {
                    name: name.to_string(),
                    source,
                })
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// Creates the branch `NAME` without switching to it, renames one with `--move`, deletes one with
/// `--delete`, or lists the branches if no argument is given (ADR-008). Every change writes one
/// entry with the operation `branch` to the operation log (the core asks the authorizer for it,
/// and the command passes `AllowAll` until the policy of phase 4 exists); listing only reads.
fn branch(args: BranchArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let operation =
        || oplog::OperationName::try_new("branch").expect("`branch` is an operation name");
    if let Some(name) = &args.delete {
        let actor = actor(args.actor)?;
        let repository = open(&args.repository)?;
        let tip = repository
            .refs()
            .branch(name)
            .map_err(CliError::BranchRefs)?
            .ok_or_else(|| CliError::NoSuchBranch(name.clone()))?;
        // The tip goes to the core as the value that the branch is expected to have, so a branch
        // that moved since is not deleted by mistake.
        let entry = repository
            .delete_branch(&operation(), name, tip.object_id(), &actor, &AllowAll)
            .map_err(CliError::Branch)?;
        let text = format!(
            "Deleted branch {name}, which was at {tip}\nTo bring it back: stemma op restore {}\n",
            entry.number()
        );
        return finish_branch(&text, &format!("{name}, which was at {tip}"), out);
    }
    if args.rename.as_ref().is_some_and(|names| names.len() != 2) {
        unreachable!("the argument parser takes exactly two names for --move");
    }
    if let Some([old, new]) = args.rename.as_deref() {
        let actor = actor(args.actor)?;
        let repository = open(&args.repository)?;
        let tip = repository
            .refs()
            .branch(old)
            .map_err(CliError::BranchRefs)?
            .ok_or_else(|| CliError::NoSuchBranch(old.clone()))?;
        let entry = repository
            .rename_branch(&operation(), old, new, tip.object_id(), &actor, &AllowAll)
            .map_err(CliError::Branch)?;
        let text = format!(
            "Renamed branch {old} to {new}, at {tip}\nTo undo it: stemma op restore {}\n",
            entry.number()
        );
        return finish_branch(&text, &format!("{old} to {new}, at {tip}"), out);
    }
    let Some(name) = args.name else {
        return list_branches(&args.repository, out);
    };
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    // A branch that exists is a taken name, not a moved branch: say so before the core does, and
    // before the start, so that the more basic error comes first.
    if let Some(found) = repository
        .refs()
        .branch(&name)
        .map_err(CliError::BranchRefs)?
    {
        return Err(CliError::Branch(UpdateError::Refs(
            RefError::BranchExists { name, found },
        )));
    }
    let start = match &args.start {
        Some(revision) => repository
            .revision_commit(revision)
            .map_err(CliError::BranchStart)?,
        None => repository
            .refs()
            .resolve_head()
            .map_err(CliError::BranchRefs)?
            .ok_or(CliError::NoCommitToBranch)?,
    }
    .object_id();
    repository
        .create_branch(&operation(), &name, start, &actor, &AllowAll)
        .map_err(CliError::Branch)?;
    finish_branch(
        &format!("Created branch {name} at {start}\n"),
        &format!("{name} at {start}"),
        out,
    )
}

/// Writes the result of a change of a branch. The change is made and recorded already, so a
/// failed write is code 3; a closed pipe is no failure.
fn finish_branch(text: &str, made: &str, out: &mut dyn Write) -> Result<(), CliError> {
    match out.write_all(text.as_bytes()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(source) => Err(CliError::BranchOutput {
            made: made.to_owned(),
            source,
        }),
        Ok(()) => Ok(()),
    }
}

/// The first 12 hexadecimal digits of a commit ID, for a list that a person reads.
fn short_id(id: CommitId) -> String {
    let text = id.to_string();
    let digits = text.split_once(':').map_or(text.as_str(), |(_, rest)| rest);
    digits.chars().take(12).collect()
}

/// Lists the branches, sorted by name, one line each: `*` for the branch of HEAD and a space for
/// the others, the name, the short ID of the commit, and the first line of its message. A detached
/// HEAD is a first line `(detached <short id>)`, in the place of a name, for the commit that HEAD
/// names. The names are padded to the longest one.
fn list_branches(dir: &Path, out: &mut dyn Write) -> Result<(), CliError> {
    let repository = open(dir)?;
    let refs = repository.refs();
    let head = refs.head().map_err(CliError::BranchRefs)?;
    let mut rows: Vec<(bool, String, CommitId)> = Vec::new();
    if let Head::Detached(commit) = &head {
        rows.push((true, format!("(detached {})", short_id(*commit)), *commit));
    }
    for (name, commit) in refs.branches().map_err(CliError::BranchRefs)? {
        let current = head == Head::Branch(name.clone());
        rows.push((current, name.to_string(), commit));
    }
    let width = rows
        .iter()
        .map(|(_, label, _)| label.chars().count())
        .max()
        .unwrap_or(0);
    for (current, label, commit) in rows {
        let commits = history::ancestors(repository.objects(), commit, Parents::First, Some(1))
            .map_err(CliError::History)?;
        let message = commits.first().map_or("", |(_, found)| found.message());
        let subject = mask_controls(message.lines().next().unwrap_or(""));
        let text = format!(
            "{} {label:<width$} {} {subject}",
            if current { '*' } else { ' ' },
            short_id(commit)
        );
        let text = format!("{}\n", text.trim_end());
        match out.write_all(text.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(source) => {
                return Err(CliError::BranchWrite {
                    name: label,
                    source,
                })
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// Reports what the working copy changes and which files are not tracked. The core saves the
/// tracked files first, so the status is of the working copy as it is now.
fn status(args: StatusArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    let result = repository
        .status(&actor, &AllowAll)
        .map_err(CliError::Status)?;
    finish_status_as(result, args.json, out)
}

/// Shows the changes between two sides, named as `op log` names them. The core saves the tracked
/// files first when a side is the working copy. When the real stdout is a terminal, the text is
/// coloured and goes through the pager instead of `out`; `out` then takes it only if the pager
/// cannot run. With `--tui` on a Unix terminal, the terminal interface replaces both: nothing is
/// written to `out`, and the interface does not start when no file differs. With paths, only the
/// files that they select are shown; they are relative to the directory of the command.
fn diff(args: DiffArgs, out: &mut dyn Write) -> Result<ExitCode, CliError> {
    // A usage error comes first, as for the errors of the parser: before the actor is read or the
    // repository is looked for.
    let (commits, paths) = split_operands(&args.operands, &args.after_separator);
    let comparison = match commits {
        [] => Comparison::WithParent,
        [commit] => Comparison::WithWorkingCopy(commit.as_str()),
        [first, second] => Comparison::Commits(first.as_str(), second.as_str()),
        // The parser cannot count the commits, because it does not know them from the paths.
        _ => Cli::command()
            .bin_name("stemma")
            .find_subcommand_mut("diff")
            .expect("the diff command exists")
            .error(
                ErrorKind::TooManyValues,
                "the diff takes at most two commits; a path that starts with `b3:` follows `--`",
            )
            .exit(),
    };
    // Checked before the diff is read, so that a refused `--tui` does not save the working copy.
    if args.tui && !(cfg!(unix) && io::stdout().is_terminal()) {
        return Err(CliError::TuiUnavailable);
    }
    let actor = actor(args.actor)?;
    let Discovered {
        repository,
        subdirectory,
        ..
    } = discover(&args.repository)?;
    let repository = taking_over(repository, args.take_over);
    let _note = TakeOverNote(&repository);
    let paths: Vec<String> = paths
        .iter()
        .map(|path| normalize_path_in(&subdirectory, path))
        .collect();
    let result = repository
        .diff_paths(&actor, &AllowAll, comparison, &paths)
        .map_err(CliError::Diff)?;
    let differs = !result.files().is_empty();
    if args.tui {
        // Without a difference there is nothing to browse, so the interface does not start.
        if differs {
            // The flag first, then the look at `TERMINATING`: the handler sets `TERMINATING` and
            // then looks at the flag, so one of the two sees the other and the interface never
            // turns on raw mode behind a handler that has gone on to end the process.
            TUI_ACTIVE.store(true, Ordering::SeqCst);
            let ran = if TERMINATING.load(Ordering::SeqCst) {
                Ok(())
            } else {
                stemma_tui::run(&result, &TUI_STOP)
            };
            TUI_ACTIVE.store(false, Ordering::SeqCst);
            // A signal ended the interface; the handler ends the process with its exit code.
            while TERMINATING.load(Ordering::SeqCst) {
                std::thread::park();
            }
            ran.map_err(|source| CliError::Tui {
                source,
                entry: result.saved_entry(),
            })?;
        }
        return Ok(if args.exit_code && differs {
            ExitCode::from(4)
        } else {
            ExitCode::SUCCESS
        });
    }
    // A terminal gets colour and a pager; a pipe or a file gets plain text for scripts. Windows
    // gets plain text for now: the console needs escape processing and a shell for the pager.
    let terminal = cfg!(unix) && io::stdout().is_terminal();
    let text = diff_text(&result, terminal);
    let written = if terminal {
        write_paged(&text, out)
    } else {
        out.write_all(text.as_bytes())
    };
    match written {
        // A closed pipe ends the output quietly, as for `status`; the exit code is still the
        // result of the diff.
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
        Err(source) => {
            return Err(CliError::DiffOutput {
                source,
                entry: result.saved_entry(),
            })
        }
    }
    Ok(if args.exit_code && differs {
        ExitCode::from(4)
    } else {
        ExitCode::SUCCESS
    })
}

/// Splits the operands of `diff` into the commits and the paths. With `--` and at least one path
/// behind it, every operand before it is a commit, even one that does not look like it, so that
/// the core names it; and every operand behind it is a path, even one that looks like an
/// identifier. Otherwise (no `--`, or nothing behind it) the commits are the leading operands that
/// start with `b3:` (in any case, so that a mistyped `B3:` is named as a commit and not as a
/// missing path), and the first other operand and all after it are paths. More than two commits
/// are refused by the caller, so a third `b3:` operand is never taken for a path.
fn split_operands<'a>(
    operands: &'a [String],
    after_separator: &'a [String],
) -> (&'a [String], &'a [String]) {
    if !after_separator.is_empty() {
        return (operands, after_separator);
    }
    let commits = operands
        .iter()
        .take_while(|operand| {
            operand
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("b3:"))
        })
        .count();
    operands.split_at(commits)
}

/// The text of a diff: each file that differs, with its line `diff` and a header that names the
/// two sides, as in git. A side is written as `op log` writes it, and a file that is not on a side
/// is `/dev/null`. The header has no time stamp, because the time changes with every call
/// (ADR-010). A binary file then says `Binary files <old> and <new> differ`, and a text file above
/// the size limit says `Files <old> and <new> differ and are too large to compare`. Any other text
/// file has the `@@` line of each hunk, followed by its lines marked with a space, `-`, or `+`.
/// A path is written with [`escape_path`]. With `colour`, the `diff`, `---`, and `+++` lines are
/// bold, the `@@` lines cyan, and the removed and added lines red and green, as git colours them.
/// A removed line that moved to another place is bold magenta, and an added line that came from
/// another place is bold cyan, as with `git diff --color-moved` (see [`moved_lines`]). The marks
/// and the hunks stay the same; the plain text without colour shows no move. The other lines stay
/// plain.
fn diff_text(diff: &Diff, colour: bool) -> String {
    let [bold, cyan, red, green, reset] =
        [BOLD, CYAN, RED, GREEN, RESET].map(|code| paint(colour, code));
    let [moved_from_colour, moved_to_colour] =
        [MOVED_FROM, MOVED_TO].map(|code| paint(colour, code));
    // The moves are only displayed in colour, so a diff without colour does not look for them.
    let moved = if colour {
        moved_lines(diff)
    } else {
        MovedLines::default()
    };
    let mut text = String::new();
    for (file_index, file) in diff.files().iter().enumerate() {
        let path = escape_path(file.path());
        let old_name = match diff.old_side() {
            Some(side) if file.old_exists() => format!("{side} {path}"),
            _ => "/dev/null".to_owned(),
        };
        let new_name = if file.new_exists() {
            format!("{} {path}", diff.new_side())
        } else {
            "/dev/null".to_owned()
        };
        let note = if file.conflict() { " (conflict)" } else { "" };
        text.push_str(&format!("{bold}diff {path}{note}{reset}\n"));
        let text_diff = match file.content() {
            Content::Binary => {
                text.push_str(&format!("Binary files {old_name} and {new_name} differ\n"));
                continue;
            }
            Content::TooLarge => {
                text.push_str(&format!(
                    "Files {old_name} and {new_name} differ and are too large to compare\n"
                ));
                continue;
            }
            Content::Text(text_diff) => text_diff,
            // A kind of content that this version of the command does not know how to show.
            _ => {
                text.push_str("The content of this file cannot be shown\n");
                continue;
            }
        };
        text.push_str(&format!(
            "{bold}--- {old_name}{reset}\n{bold}+++ {new_name}{reset}\n"
        ));
        let (old_lines, new_lines) = (text_diff.old_lines(), text_diff.new_lines());
        for hunk in text_diff.hunks() {
            text.push_str(&format!(
                "{cyan}@@ -{} +{} @@{reset}\n",
                range(hunk.old_start, hunk.old_len),
                range(hunk.new_start, hunk.new_len)
            ));
            for edit in &hunk.edits {
                match *edit {
                    Edit::Equal { old, .. } => push_line(&mut text, "", ' ', &old_lines[old]),
                    Edit::Delete { old } => {
                        let code = if moved.is_moved_from(file_index, old) {
                            moved_from_colour
                        } else {
                            red
                        };
                        push_line(&mut text, code, '-', &old_lines[old]);
                    }
                    Edit::Insert { new } => {
                        let code = if moved.is_moved_to(file_index, new) {
                            moved_to_colour
                        } else {
                            green
                        };
                        push_line(&mut text, code, '+', &new_lines[new]);
                    }
                }
            }
        }
    }
    text
}

// The escape sequences of the colours of a diff, with the values that git uses. They are used
// through `paint`, which yields nothing when the colour is off.
const BOLD: &str = "\x1b[1m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const MOVED_FROM: &str = "\x1b[1;35m";
const MOVED_TO: &str = "\x1b[1;36m";
const RESET: &str = "\x1b[m";

/// The escape sequence `code` when `colour` is on, and nothing otherwise.
fn paint(colour: bool, code: &'static str) -> &'static str {
    if colour {
        code
    } else {
        ""
    }
}

/// Set while the pager runs, so that the interrupt handler leaves the process alone for `SIGINT`.
/// A Ctrl-C reaches the pager as well as this process; the pager handles it, and this process
/// must not end before the pager does, or the shell and the pager would fight over the terminal
/// (the same as in other tools). The diff has finished its work on the references before the
/// pager starts. `SIGTERM` and `SIGHUP` are not waited out; `handle_interrupt` ends the pager.
static PAGING: AtomicBool = AtomicBool::new(false);

/// Set while the terminal interface of `diff --tui` runs, from before it turns on raw mode until
/// after it has given the terminal back. A signal that ends the command then waits for the
/// interface to end (`TUI_STOP`) before the process exits, because the end of the process runs no
/// destructor that would turn raw mode and the alternate screen off. The handler does not touch
/// the terminal itself: the main thread holds the lock of standard output for the whole command, so
/// a write from the handler would wait for it for ever. While the interface runs, raw mode
/// delivers a typed Ctrl-C as a key and the interface ends by itself; a `SIGINT` that arrives all
/// the same, such as `kill -INT`, takes the path of any other signal.
static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Asks the interface of `diff --tui` to end. The handler of a signal sets it; the interface
/// looks at it between two keys.
static TUI_STOP: AtomicBool = AtomicBool::new(false);

/// The process ID of the shell that runs the pager while the pager runs, and 0 otherwise.
static PAGER: AtomicU32 = AtomicU32::new(0);

/// Set when a termination signal has begun to end the command. The main thread then does not
/// end the process on its own once the pager is gone, so that the handler gives the exit code.
/// A signal that arrives at the very moment the pager ends by itself may still lose this race;
/// either exit code is defensible then.
static TERMINATING: AtomicBool = AtomicBool::new(false);

/// Marks the pager as running until it is dropped.
struct Paging;

impl Paging {
    fn begin() -> Self {
        PAGING.store(true, Ordering::SeqCst);
        Paging
    }

    /// Records the process ID of the shell that runs the pager, so that `handle_interrupt` can
    /// signal it. Until then (between the start of the shell and this call) a signal finds no
    /// pager to end.
    fn attach(&self, pid: u32) {
        PAGER.store(pid, Ordering::SeqCst);
    }

    /// Forgets the process ID, once the shell has been waited for and its number may be reused.
    fn detach(&self) {
        PAGER.store(0, Ordering::SeqCst);
    }
}

impl Drop for Paging {
    fn drop(&mut self) {
        PAGER.store(0, Ordering::SeqCst);
        PAGING.store(false, Ordering::SeqCst);
    }
}

/// Writes the text through the pager, which is the command in `PAGER`, or `less` if `PAGER` is
/// unset or empty. Unlike git, it does not look at `GIT_PAGER` or `core.pager`. The shell runs the
/// command, and the pager gets `LESS=FRX` unless `LESS` is set. If the shell cannot start, or
/// cannot run the command (exit code 126 or 127, as for a mistyped `PAGER`), the text goes to
/// `out` and a note to stderr, so that the diff is never lost. A pager that quits before it has
/// read all the text is not an error, and neither is any other exit code.
fn write_paged(text: &str, out: &mut dyn Write) -> io::Result<()> {
    let pager = env::var("PAGER")
        .ok()
        .filter(|pager| !pager.is_empty())
        .unwrap_or_else(|| "less".to_owned());
    let less = env::var("LESS").unwrap_or_else(|_| "FRX".to_owned());
    let paging = Paging::begin();
    let spawned = process::Command::new("sh")
        .arg("-c")
        .arg(&pager)
        .env("LESS", less)
        .stdin(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            // No pager runs, so an interrupt must end the command as usual.
            drop(paging);
            let _ = writeln!(
                io::stderr(),
                "stemma: the pager `{pager}` could not be started ({error}); the diff follows \
                 without it"
            );
            return out.write_all(text.as_bytes());
        }
    };
    paging.attach(child.id());
    let mut input = child.stdin.take().expect("the input of the pager is piped");
    let written = input.write_all(text.as_bytes());
    drop(input);
    // The pager is always waited for, also after a failed write, so that it does not outlive this
    // process and keep the terminal.
    let status = child
        .wait()
        .map_err(|error| io::Error::new(error.kind(), format!("the pager `{pager}`: {error}")));
    paging.detach();
    drop(paging);
    // A termination signal ended the pager; the handler ends the process with its exit code.
    while TERMINATING.load(Ordering::SeqCst) {
        std::thread::park();
    }
    let status = status?;
    if matches!(status.code(), Some(126 | 127)) {
        // Usually nothing was read: the shell found no command to run. The shell has said so on stderr.
        let _ = writeln!(
            io::stderr(),
            "stemma: the pager `{pager}` could not be run; the diff follows without it"
        );
        return out.write_all(text.as_bytes());
    }
    match written {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
        _ => Ok(()),
    }
}

/// The range of a hunk in an `@@` line: its first line, counted from one, and its length. An
/// empty range names the line before it, as unified diffs do, so a new file has `0,0`.
fn range(start: usize, len: usize) -> String {
    match len {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{len}", start + 1),
    }
}

/// Appends one line of a hunk with its mark, wrapped in `style` (empty for plain text). The reset
/// comes before the line end, so that a colour does not run into the next line. A last line
/// without a line end gets the marker that git writes after it.
fn push_line(text: &mut String, style: &str, mark: char, line: &str) {
    let (content, line_end) = match line.strip_suffix('\n') {
        Some(content) => (content, "\n"),
        None => (line, "\n\\ No newline at end of file\n"),
    };
    text.push_str(style);
    text.push(mark);
    text.push_str(content);
    text.push_str(paint(!style.is_empty(), RESET));
    text.push_str(line_end);
}

/// The text form of [`finish_status_as`], for tests.
#[cfg(test)]
fn finish_status(status: Status, out: &mut dyn Write) -> Result<(), CliError> {
    finish_status_as(status, false, out)
}

/// Writes the status, as text or as the JSON object of ADR-018. If the snapshot could not be
/// flushed, the status is written first and the error comes after it. A closed pipe ends the
/// output quietly, as for `op log`, and the error of flushing stays.
fn finish_status_as(status: Status, json: bool, out: &mut dyn Write) -> Result<(), CliError> {
    let text = if json {
        status_json(&status)
    } else {
        status_text(&status)
    };
    let entry = status.snapshot.as_ref().map(|saved| saved.entry.number());
    let late = status.snapshot.and_then(|saved| saved.late);
    match out.write_all(text.as_bytes()) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
        Err(source) => {
            return Err(match (late, entry) {
                (Some(late), Some(entry)) => CliError::StatusNotDurable {
                    entry,
                    source: Box::new(late),
                    output: Some(source),
                },
                _ => CliError::StatusOutput { source, entry },
            });
        }
    }
    match (late, entry) {
        (Some(source), Some(entry)) => Err(CliError::StatusNotDurable {
            entry,
            source: Box::new(source),
            output: None,
        }),
        _ => Ok(()),
    }
}

/// The text of the status: the conflicts with their number of sides, the changes with their
/// letters, the untracked files, and the files that an interrupted checkout left, each section
/// only if it has files, or one line if there are none. A path is written with [`escape_path`].
fn status_text(status: &Status) -> String {
    if status.conflicts.is_empty()
        && status.changes.is_empty()
        && status.untracked.is_empty()
        && status.leftovers.is_empty()
    {
        return "Working copy is clean\n".to_owned();
    }
    let mut text = String::new();
    if !status.conflicts.is_empty() {
        text.push_str("Conflicts:\n");
        for conflict in &status.conflicts {
            text.push_str(&format!(
                "C {} ({} sides)\n",
                escape_path(&conflict.path),
                conflict.sides
            ));
        }
    }
    if !status.changes.is_empty() {
        text.push_str("Working copy changes:\n");
        for change in &status.changes {
            text.push_str(&format!(
                "{} {}\n",
                change.kind.letter(),
                escape_path(&change.path)
            ));
        }
    }
    if !status.untracked.is_empty() {
        text.push_str("Untracked files:\n");
        for path in &status.untracked {
            text.push_str(&format!("? {}\n", escape_path(path)));
        }
    }
    if !status.leftovers.is_empty() {
        text.push_str(
            "Left by an interrupted restore, may hold an old file or a purged secret; remove \
             them unless a restore is running:\n",
        );
        for path in &status.leftovers {
            text.push_str(&format!("! {}\n", escape_path(path)));
        }
    }
    text
}

/// A path as it is written in the output, so that two different paths are never written alike:
/// every character is escaped as `char::escape_debug` does it (a quote, a backslash, a control
/// character, and a combining mark in every position, where `str::escape_debug` leaves one after
/// the first character as it is), and a space at the start or the end of a name is `\u{20}`.
fn escape_path(path: &str) -> String {
    path.split('/')
        .map(|name| {
            let last = name.chars().count().saturating_sub(1);
            name.chars()
                .enumerate()
                .map(|(index, c)| match c {
                    ' ' if index == 0 || index == last => "\\u{20}".to_owned(),
                    other => other.escape_debug().to_string(),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The status as one JSON object and a newline (`schema`, ADR-018): `clean`, `conflicts` (a list of
/// `path` and `sides`), `changes` (a list of `kind` and `path`), `untracked`, and `leftovers`. A path is a plain JSON
/// string, not escaped by [`escape_path`].
fn status_json(status: &Status) -> String {
    let paths = |paths: &[String]| {
        paths
            .iter()
            .map(|path| op_log::quote(path))
            .collect::<Vec<_>>()
            .join(",")
    };
    let changes = status
        .changes
        .iter()
        .map(|change| {
            format!(
                "{{\"kind\":\"{}\",\"path\":{}}}",
                change.kind.letter(),
                op_log::quote(&change.path)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let conflicts = status
        .conflicts
        .iter()
        .map(|conflict| {
            format!(
                "{{\"path\":{},\"sides\":{}}}",
                op_log::quote(&conflict.path),
                conflict.sides
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let clean = status.conflicts.is_empty()
        && status.changes.is_empty()
        && status.untracked.is_empty()
        && status.leftovers.is_empty();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"clean\":{clean},\"conflicts\":[{conflicts}],\
         \"changes\":[{changes}],\"untracked\":[{}],\"leftovers\":[{}]}}\n",
        paths(&status.untracked),
        paths(&status.leftovers)
    )
}

/// The commit as one JSON object and a newline (`schema`, ADR-018): `commit`, `branch`, and
/// `resumed`.
fn commit_json(result: &Committed) -> String {
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"commit\":{},\"branch\":{},\"resumed\":{}}}\n",
        op_log::quote(&result.commit.to_string()),
        op_log::quote(&result.branch.to_string()),
        result.resumed
    )
}

/// The one line that reports the commit: `Committed` for a new commit, `Finished the commit` if
/// the call finished an earlier commit that had stopped between its two moves.
fn commit_text(result: &Committed) -> String {
    if result.resumed {
        format!(
            "Finished the commit {} on {} that had stopped{}; the message of this call was not \
             used\n",
            result.commit,
            result.branch,
            conflict_note(result.conflict_sides, ", with an open conflict")
        )
    } else {
        format!(
            "Committed {} on {}{}\n",
            result.commit,
            result.branch,
            conflict_note(result.conflict_sides, " with an open conflict")
        )
    }
}

/// The note for a commit that records an open conflict: `lead`, then the number of sides in
/// parentheses. Nothing for a commit without one.
fn conflict_note(sides: Option<usize>, lead: &str) -> String {
    sides.map_or_else(String::new, |sides| format!("{lead} ({sides} sides)"))
}

fn init(args: InitArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    // The key is read before anything is made, so that a wrong file leaves no repository.
    let owner = args
        .owner_key
        .as_deref()
        .map(|path| owner_register(&actor, path))
        .transpose()?;
    let options = InitOptions::new(args.initial_branch);
    let created = absolute(&args.repository.join(METADATA_DIR));
    // A repository that is complete but not durable is announced like a success, so that a
    // script can find it, and the command ends with the error afterwards.
    let late = match Repository::init(&args.repository, &options, &actor, &AllowAll) {
        Ok(_) => None,
        Err(error @ InitError::NotDurable { .. }) => Some(error),
        Err(error) => return Err(CliError::Init(error)),
    };
    if let Some(register) = owner {
        let written = Repository::open(&args.repository)
            .map_err(|error| error.to_string())
            .and_then(|repository| {
                register::enter_enforcing(&repository, &register).map_err(|e| e.to_string())
            });
        if let Err(reason) = written {
            return Err(CliError::RegisterNotWritten(format!(
                "the repository was created in {}, but its actor register could not be written \
                 ({reason}); do not run `init` again",
                created.display()
            )));
        }
    }
    let enforcing = args.owner_key.is_some();
    let note_path = created.clone();
    finish_init(created, late, out)?;
    if enforcing {
        writeln!(
            out,
            "Enforcing mode: {} names {actor} as the owner; add it with the first commit. There \
             is no way back to the open mode.",
            register::FILE
        )
        .map_err(|source| CliError::Output {
            created: note_path,
            source,
            not_durable: None,
        })?;
    }
    Ok(())
}

/// `enforce`: the step from the open to the enforcing mode for a repository that exists. It does
/// what `init --owner-key` does for a new one: the register file with the actor as the owner is
/// written to the working copy, the marker is set, and the file goes into the next commit. A
/// repository that is enforcing already, or whose working copy has a register file already, is
/// left as it is. There is no way back.
fn enforce(args: EnforceArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    // The key is read before anything is changed, so that a wrong file leaves the repository open.
    let register = owner_register(&actor, &args.owner_key)?;
    let repository = open(&args.repository)?;
    match Mode::of(&repository) {
        Ok(Mode::Open) => {}
        Ok(Mode::Enforcing(_)) => {
            return Err(CliError::Register(
                "the repository is enforcing already; `register` changes its actor register"
                    .to_owned(),
            ))
        }
        Err(error) => return Err(CliError::RegisterDamaged(error.to_string())),
    }
    let path = repository.path().join(register::FILE);
    // The directory of the register must not be a link: the write would reach a file outside the
    // repository.
    if let Some(parent) = path.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if !meta.is_dir() {
                return Err(CliError::Register(format!(
                    "{} exists in the working copy and is not a directory; move it away first",
                    parent.display()
                )));
            }
        }
    }
    if fs::symlink_metadata(&path).is_ok() {
        return Err(CliError::Register(format!(
            "{} exists in the working copy already; the repository is open, so move it away \
             first",
            register::FILE
        )));
    }
    register::enter_enforcing(&repository, &register).map_err(|error| {
        CliError::RegisterNotWritten(format!(
            "the actor register could not be written completely ({error}); the marker {} in the \
             metadata directory may be set without a complete {}, which makes the repository \
             damaged and not open. Check both before any further step; do not run `enforce` \
             again",
            register::MARKER,
            register::FILE
        ))
    })?;
    writeln!(
        out,
        "Enforcing mode: {} names {actor} as the owner; track and commit it, because \
         until then `register` and `op verify` end with code 5. There is no way back to the open \
         mode.",
        register::FILE
    )
    .and_then(|()| out.flush())
    .map_err(|source| {
        CliError::RegisterNotWritten(format!(
            "the repository is enforcing, but the result could not be written: {source}"
        ))
    })
}

/// The register that `init --owner-key` makes: the actor, a human, owns it with the key of the
/// file.
fn owner_register(actor: &Actor, path: &Path) -> Result<Register, CliError> {
    let key = read_public_key(path)?;
    Register::with_owner(Identity::of(actor), key)
        .map_err(|error| CliError::Register(format!("--owner-key: {error}")))
}

fn read_public_key(path: &Path) -> Result<PublicKey, CliError> {
    let text = fs::read_to_string(path).map_err(|error| {
        CliError::Register(format!(
            "cannot read the key file {}: {error}",
            path.display()
        ))
    })?;
    PublicKey::from_openssh(&text)
        .map_err(|error| CliError::Register(format!("the key file {}: {error}", path.display())))
}

/// `register add-key`, `retire`, and `revoke`: changes the register file of the working copy. The
/// file is level 3, so the change goes through a commit that a human owner approves. Whether the
/// actor may change the entry is decided from the actor claim: the owner changes any entry, anyone
/// else only their own. A log entry that the key signed counts if its number is below the number
/// that the next entry of the log will have, so a revocation never voids a record that is already
/// in the log by mistake, and never lets a later one pass.
fn register_command(command: RegisterCommand, out: &mut dyn Write) -> Result<(), CliError> {
    let (action, args) = match command {
        RegisterCommand::AddKey(args) => ("Added", args),
        RegisterCommand::Retire(args) => ("Retired", args),
        RegisterCommand::Revoke(args) => ("Revoked", args),
        RegisterCommand::AddAgent(args) => return register_add_agent(args, out),
        RegisterCommand::Cosign(args) => return register_cosign(args, out),
        RegisterCommand::AddHuman(args) => return register_add_human(args, out),
    };
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let key = read_public_key(&args.key_file)?;
    let identity = match &args.identity {
        Some(text) => text
            .parse::<Identity>()
            .map_err(|error| CliError::Register(format!("--identity {text:?}: {error}")))?,
        None => Identity::of(&actor),
    };
    let (repository, path, mut register) = load_register(repository)?;
    if identity != Identity::of(&actor) && !register.is_owner(&actor) {
        return Err(CliError::Register(format!(
            "{actor} is not an owner, so it changes only its own entry, not the entry of {identity}"
        )));
    }
    let from = repository
        .oplog()
        .entries()
        .map_err(CliError::OpLog)?
        .last()
        .map_or(1, |entry| entry.number() + 1);
    // The number counts in this log only, so the bound names its ID (ADR-026); in every
    // other clone the bound is the `fetch` entry that brings the register commit.
    let bound = match action {
        "Added" => Bound::from(from),
        _ => Bound::in_log(from, repository.log_id().map_err(CliError::LogId)?),
    };
    let mut cascaded = Vec::new();
    let changed = match action {
        "Added" => register.add_key(&identity, key),
        "Retired" => register.retire(&identity, &key, bound),
        _ => register.revoke(&identity, &key, bound).map(|agents| {
            cascaded = agents;
        }),
    };
    changed.map_err(|error| CliError::Register(error.to_string()))?;
    write_register(&path, &register)?;
    let mut text = match action {
        "Added" => format!(
            "Added a key of {identity} to {}; commit the file.\n",
            register::FILE
        ),
        _ => format!(
            "{action} a key of {identity} from log entry {from} in {}; commit the file.\n",
            register::FILE
        ),
    };
    for agent in &cascaded {
        text.push_str(&format!(
            "Revoked every key of {agent}, whose sponsor is {identity}, from log entry {from}.\n"
        ));
    }
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|source| {
            // The file is changed: like `tag` and `branch`, this is code 3.
            CliError::RegisterNotWritten(format!(
                "the register file was changed, but the result could not be written: {source}"
            ))
        })
}

/// Opens the register file of an enforcing repository for a change: the repository, the path of
/// the file, and the register that it holds.
fn load_register(repository: Repository) -> Result<(Repository, PathBuf, Register), CliError> {
    let path = repository.path().join(register::FILE);
    // The same rule as `op verify`: the marker or a register in the base commit makes the
    // repository enforcing.
    let mode =
        Mode::of(&repository).map_err(|error| CliError::RegisterDamaged(error.to_string()))?;
    if mode == Mode::Open {
        return Err(CliError::Register(
            "the repository is open and has no actor register; `init --owner-key` starts an \
             enforcing repository, and `enforce --owner-key` takes an existing one there"
                .to_owned(),
        ));
    }
    // The file and its directory must be what they are: a link would let the write reach a file
    // outside the repository.
    for part in [path.parent().unwrap_or(&path), path.as_path()] {
        let regular = fs::symlink_metadata(part)
            .map(|meta| !meta.file_type().is_symlink())
            .unwrap_or(false);
        if !regular {
            return Err(CliError::RegisterDamaged(format!(
                "{} is missing or is a link; the register is a regular file",
                part.display()
            )));
        }
    }
    // The repository is enforcing, so a register file that cannot be read is damage.
    let bytes = fs::read(&path).map_err(|error| {
        CliError::RegisterDamaged(format!("cannot read {}: {error}", path.display()))
    })?;
    let register =
        Register::parse(&bytes).map_err(|error| CliError::RegisterDamaged(error.to_string()))?;
    Ok((repository, path, register))
}

/// Replaces the register file with the register, through a temporary file of the same directory.
fn write_register(path: &Path, register: &Register) -> Result<(), CliError> {
    // A register that the reader would refuse is never written: the repository could not be used.
    if let Err(error) = Register::parse(register.encode().as_bytes()) {
        return Err(CliError::Register(format!(
            "the change would make a register that cannot be read: {error}"
        )));
    }
    let temporary = path.with_extension("tmp");
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(register.encode().as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(CliError::Register(format!(
            "cannot write {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

fn parse_agent(id: &str, flag: &str) -> Result<Identity, CliError> {
    parse_identifier("agent", id, flag)
}

fn parse_human(id: &str, flag: &str) -> Result<Identity, CliError> {
    parse_identifier("human", id, flag)
}

/// The identity of a flag that takes the bare identifier, without the kind in front of it.
fn parse_identifier(kind: &str, id: &str, flag: &str) -> Result<Identity, CliError> {
    format!("{kind} {id}").parse::<Identity>().map_err(|_| {
        CliError::Register(format!(
            "{flag} {id:?}: expected an identifier of visible ASCII without a space"
        ))
    })
}

fn parse_agent_role(text: &str) -> Result<Role, CliError> {
    match text {
        "member" => Ok(Role::Member),
        "owner" => Err(CliError::Register("an agent cannot be an owner".to_owned())),
        _ => Err(CliError::Register(format!(
            "--role {text:?}: expected `member`"
        ))),
    }
}

/// `register cosign`: the sponsor signs the entry of an agent. Nothing is written; the signature
/// goes to the standard output, and the owner who adds the agent reads it from a file.
fn register_cosign(args: RegisterCosignArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let sponsor = Identity::of(&actor);
    if sponsor.kind() != IdentityKind::Human {
        return Err(CliError::Register(
            "the sponsor of an agent is a human; an agent cannot co-sign".to_owned(),
        ));
    }
    let agent = parse_agent(&args.agent, "--agent")?;
    let role = parse_agent_role(&args.role)?;
    let signature = signature::sign(
        &SshKeygen::new(&args.key_file),
        PayloadKind::Sponsorship,
        &register::sponsorship_payload(&agent, role, &sponsor),
    )
    .map_err(|error| CliError::Register(format!("cannot sign: {error}")))?;
    out.write_all(signature.to_armored().as_bytes())
        .and_then(|()| out.flush())
        .map_err(|source| CliError::Register(format!("cannot write the signature: {source}")))
}

/// `register add-agent`: adds the entry of an agent to the register file of the working copy. Only
/// an owner does it, and the file is level 3 like every change of the register: the entry counts
/// once a human owner has approved the commit. The co-signature of the sponsor is checked here
/// and again whenever the register is read.
fn register_add_agent(args: RegisterAddAgentArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let key = read_public_key(&args.key_file)?;
    let agent = parse_agent(&args.agent, "--agent")?;
    let sponsor = parse_human(&args.sponsor, "--sponsor")?;
    let role = parse_agent_role(&args.role)?;
    let text = fs::read_to_string(&args.cosign).map_err(|error| {
        CliError::Register(format!(
            "cannot read the signature file {}: {error}",
            args.cosign.display()
        ))
    })?;
    let cosign = Signature::from_armored(&text).map_err(|error| {
        CliError::Register(format!(
            "the signature file {}: {error}",
            args.cosign.display()
        ))
    })?;
    let (_repository, path, mut register) = load_register(repository)?;
    if !register.is_owner(&actor) {
        return Err(CliError::Register(format!(
            "{actor} is not an owner, so it does not add an agent"
        )));
    }
    register
        .add_agent(agent.clone(), role, sponsor.clone(), key, cosign)
        .map_err(|error| CliError::Register(error.to_string()))?;
    write_register(&path, &register)?;
    let line = format!(
        "Added {agent} with sponsor {sponsor} to {}; commit the file.\n",
        register::FILE
    );
    out.write_all(line.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|source| {
            CliError::RegisterNotWritten(format!(
                "the register file was changed, but the result could not be written: {source}"
            ))
        })
}

/// `register add-human`: adds the entry of a further human to the register file of the working
/// copy. Only an owner does it. The proof is the one of every change of the register: the file is
/// level 3, so the entry counts once a human owner has approved the commit. The new human signs
/// nothing; the key file names the key that will speak for them.
fn register_add_human(args: RegisterAddHumanArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let actor = actor(args.actor)?;
    let repository = open(&args.repository)?;
    let key = read_public_key(&args.key_file)?;
    let human = parse_human(&args.human, "--human")?;
    let role = match args.role.as_str() {
        "member" => Role::Member,
        "owner" => Role::Owner,
        text => {
            return Err(CliError::Register(format!(
                "--role {text:?}: expected `member` or `owner`"
            )))
        }
    };
    let (_repository, path, mut register) = load_register(repository)?;
    if !register.is_owner(&actor) {
        return Err(CliError::Register(format!(
            "{actor} is not an owner, so it does not add a human"
        )));
    }
    register
        .add_human(human.clone(), role, key)
        .map_err(|error| CliError::Register(error.to_string()))?;
    write_register(&path, &register)?;
    let line = format!(
        "Added {human} as {} to {}; commit the file.\n",
        role.name(),
        register::FILE
    );
    out.write_all(line.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|source| {
            CliError::RegisterNotWritten(format!(
                "the register file was changed, but the result could not be written: {source}"
            ))
        })
}

/// Writes the announcement of `init`. If it cannot be written, the error of the output carries the
/// flush error too. A closed pipe is an error here, unlike for the other commands: `init` makes
/// the repository, so a script must learn that it exists (code 3) and must not run `init` again.
fn finish_init(
    created: PathBuf,
    late: Option<InitError>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match writeln!(
        out,
        "Initialized empty Stemma repository in {}",
        created.display()
    ) {
        Ok(()) => late.map_or(Ok(()), |error| Err(CliError::Init(error))),
        Err(source) => Err(CliError::Output {
            created,
            source,
            not_durable: late.map(Box::new),
        }),
    }
}

/// The path as an absolute one, so that a script can use it after it changes its working
/// directory. If the working directory cannot be read, the path as given is still a correct
/// answer.
fn absolute(path: &Path) -> PathBuf {
    path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn actor(text: Option<OsString>) -> Result<Actor, CliError> {
    // The flag takes the raw text, so that a value that is not UTF-8 is an error of the actor
    // (code 1) and not a usage error of the parser (code 2).
    match text.as_deref().map(OsStr::to_str) {
        None => Err(CliError::MissingActor),
        Some(None) => Err(CliError::ActorNotUtf8),
        Some(Some("")) => Err(CliError::EmptyActor),
        Some(Some(line)) => line.parse().map_err(CliError::Actor),
    }
}

pub fn main() -> ExitCode {
    // A command that writes holds the lock of the references at least as long as its snapshot takes
    // (ADR-014). An interrupt (Ctrl-C, or a termination signal) removes it before the process ends,
    // so that the next command does not find it; the process ends with 128 plus the signal number,
    // the status a shell reports (130 for Ctrl-C, 143 for SIGTERM, 129 for SIGHUP).
    // A restore that is writing a file removes its temporary file first, while it still holds the
    // lock, and names one that stays (ADR-013). See `handle_interrupt`: it takes stderr only for
    // such a file, because the main thread may hold it in a write that blocks, and the handler
    // would then never end the process.
    // Without the handler (it could not be installed) an interrupt leaves both behind, and the
    // command says so on stderr.
    install_interrupt_handler();
    // Help and version go to the output with code 0, a usage error to stderr with code 2.
    let cli = Cli::parse();
    match run(cli, &mut io::stdout().lock()) {
        Ok(code) => code,
        Err(error) => {
            // The one result that is dropped on purpose: if stderr is closed, there is no channel
            // left to report on, and a panic would replace the exit code with 101.
            // The message holds paths and names from the disk and from the arguments, so a control
            // character or a line break in them must not steer the terminal: one place masks all.
            let _ = writeln!(
                io::stderr(),
                "stemma: {}",
                mask_controls(&error.to_string())
            );
            error.exit_code()
        }
    }
}

/// The number of `SIGINT`, the one signal that this process waits out while the pager runs.
#[cfg(unix)]
const SIGINT: i32 = signal_hook::consts::SIGINT;
/// The number of `SIGINT`, for a platform without the signal constants of `signal-hook`.
#[cfg(not(unix))]
const SIGINT: i32 = 2;

/// The warning for a command that runs without its interrupt handler.
fn no_handler_warning(error: &io::Error) {
    let _ = writeln!(
        io::stderr(),
        "stemma: warning: no interrupt handler ({error}); an interrupt may leave a lock or a \
         temporary file behind"
    );
}

/// Runs `handle_interrupt` for `SIGINT`, `SIGTERM` and `SIGHUP` on a thread of its own: a real
/// signal handler may call only async-signal-safe functions, which rules out removing files and
/// taking locks.
#[cfg(unix)]
fn install_interrupt_handler() {
    use signal_hook::consts::{SIGHUP, SIGTERM};
    let mut signals = match signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP]) {
        Ok(signals) => signals,
        Err(error) => return no_handler_warning(&error),
    };
    let spawned = std::thread::Builder::new().spawn(move || {
        for signal in signals.forever() {
            handle_interrupt(signal);
        }
    });
    if let Err(error) = spawned {
        no_handler_warning(&error);
    }
}

/// Windows has no termination signals for this process: the handler of `ctrlc` covers every
/// console event (Ctrl-C, Ctrl-Break, closing the console) and reports each as `SIGINT`, so that
/// the command ends with 130.
#[cfg(not(unix))]
fn install_interrupt_handler() {
    if let Err(error) = ctrlc::set_handler(|| handle_interrupt(SIGINT)) {
        no_handler_warning(&io::Error::other(error));
    }
}

/// Ends the command after it received `signal`: removes the temporary files and the locks, then
/// exits with 128 plus the signal number.
///
/// While the pager runs (`PAGING`), `SIGINT` is ignored here: the terminal sends it to the pager
/// too, and the command ends, with its own exit code, when the pager does. Any other signal may
/// have reached this process alone (a `kill` on its process ID), so the pager is stopped first;
/// a pager that got the signal as well ends all the same. While the terminal interface runs
/// (`TUI_ACTIVE`), it is asked to end, and the process ends once it has given the terminal back.
fn handle_interrupt(signal: i32) {
    if signal == SIGINT && PAGING.load(Ordering::SeqCst) {
        return;
    }
    // Before the pager ends, so that the main thread does not end the process meanwhile.
    TERMINATING.store(true, Ordering::SeqCst);
    // Whatever happens below, the process ends with the exit code of the signal.
    let _exit = ExitOnDrop(128 + signal);
    if PAGING.load(Ordering::SeqCst) {
        stop_pager(signal);
    }
    if TUI_ACTIVE.load(Ordering::SeqCst) {
        wait_for_tui();
    }
    let left = stemma_core::repository::remove_temp_files_for_exit();
    stemma_core::refs::release_locks_for_exit();
    if !left.is_empty() {
        let mut stderr = io::stderr().lock();
        for (path, error) in left {
            let _ = writeln!(stderr, "stemma: {}", temp_left_message(&path, &error));
        }
    }
}

/// Asks the interface of `diff --tui` to end, and waits until it has given the terminal back. The
/// wait is bounded, so that an interface that is stuck cannot keep the command from ending; the
/// interface looks at the request ten times a second.
fn wait_for_tui() {
    TUI_STOP.store(true, Ordering::SeqCst);
    for _ in 0..200 {
        if !TUI_ACTIVE.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Ends the process with its code when it is dropped, also during a panic: the handler thread
/// is the only one that reacts to a signal, and a main thread that waits for it would hang if it
/// died without ending the process.
struct ExitOnDrop(i32);

impl Drop for ExitOnDrop {
    fn drop(&mut self) {
        std::process::exit(self.0);
    }
}

/// Sends `signal` to the shell that runs the pager, so that the pager does not outlive the
/// command and keep the terminal. A pager that is a single command is usually executed in place
/// of the shell and so gets the signal itself; the commands of a longer command line are not
/// reached and may run until the terminal closes. The send is best effort: a pager that has
/// already ended is the expected failure, and the command ends right after.
#[cfg(unix)]
fn stop_pager(signal: i32) {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    let pid = PAGER.load(Ordering::SeqCst);
    // Only `SIGTERM` and `SIGHUP` get here, so the conversions hold; a pid of 0 means that no
    // pager runs, and `kill` with 0 would signal the whole process group.
    let (Ok(pid), Ok(signal)) = (i32::try_from(pid), Signal::try_from(signal)) else {
        return;
    };
    if pid != 0 {
        let _ = kill(Pid::from_raw(pid), signal);
    }
}

#[cfg(not(unix))]
fn stop_pager(_signal: i32) {}

/// The report of a temporary file of a checkout that an interrupted command could not remove.
fn temp_left_message(path: &Path, error: &io::Error) -> String {
    format!(
        "interrupted; the temporary file `{}` could not be removed ({error}) and may hold an old \
         file or a purged secret, so remove it",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use stemma_core::object::Commit;
    use stemma_core::repository::{ConflictedFile, SnapshotError, UpdateError};

    #[test]
    fn the_warning_of_a_moved_away_reference_names_it_and_the_purge_by_blob() {
        let (_dir, old, _, new, _) = merge_commit("moved-away");
        let name: stemma_core::remote::RemoteRefName =
            "remotes/origin/heads/second".parse().unwrap();
        let deleted = moved_away_warning(&MovedAway {
            name: name.clone(),
            old,
            new: None,
        });
        assert!(
            deleted.starts_with(&format!(
                "stemma: warning: the fetch that recorded the purge deleted \
                 `remotes/origin/heads/second`, which named {old};"
            )),
            "{deleted}"
        );
        assert!(
            deleted.ends_with("`stemma purge BLOB --apply` and the blob ID from the owner"),
            "{deleted}"
        );
        let moved = moved_away_warning(&MovedAway {
            name,
            old,
            new: Some(new),
        });
        assert!(
            moved.contains(&format!(
                "moved `remotes/origin/heads/second` from {old} to {new};"
            )),
            "{moved}"
        );
    }

    /// A repository made by `init` below the temp directory, and its first entry.
    fn repository_with_entry(name: &str) -> (PathBuf, stemma_core::oplog::Entry) {
        let dir =
            std::env::temp_dir().join(format!("stemma-cli-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repository = Repository::init(
            &dir,
            &InitOptions::default(),
            &"human daniel".parse().unwrap(),
            &AllowAll,
        )
        .unwrap();
        let entry = repository.oplog().read(1).unwrap();
        (dir, entry)
    }

    #[test]
    fn op_verify_names_the_fetched_statements_that_do_not_hold_here() {
        let verified = StatementsVerified {
            statements: 3,
            unnamed: 0,
            unsigned: 0,
            unproven: 2,
        };
        let text = statements_text(verified, true);
        assert!(
            text.ends_with(
                "2 statements that a fetch brought do not hold against the actor register of \
                 this clone; an opening among them makes no pull request here, and an approval \
                 or a check result does not count. The register of the hub may be newer.\n"
            ),
            "{text}"
        );
        let verified = StatementsVerified {
            unproven: 0,
            ..verified
        };
        assert!(!statements_text(verified, true).contains("fetch"));
    }
    #[test]
    fn a_branch_change_that_moved_a_pointer_ends_with_code_3_and_any_other_failure_with_code_1() {
        let (dir, entry) = repository_with_entry("branch-codes");
        let lock = || RefError::Locked {
            path: dir.clone(),
            holder: stemma_core::refs::LockHolder::Unknown,
        };
        let partly = UpdateError::PartlyMoved {
            entry: Box::new(entry.clone()),
            source: lock(),
        };
        assert_eq!(
            CliError::Branch(partly).exit_code(),
            ExitCode::from(3),
            "a rename that stopped between its moves is not repeated"
        );
        let failed = UpdateError::MoveFailed {
            entry: Box::new(entry),
            source: lock(),
        };
        assert_ne!(
            CliError::Branch(failed).exit_code(),
            ExitCode::from(3),
            "no pointer moved"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_commit_that_moved_a_pointer_ends_with_code_3_and_any_other_failure_with_code_1() {
        let (dir, entry) = repository_with_entry("commit-codes");
        let partly = CommitError::Update(UpdateError::PartlyMoved {
            entry: Box::new(entry),
            source: RefError::Locked {
                path: dir.clone(),
                holder: stemma_core::refs::LockHolder::Unknown,
            },
        });
        assert_eq!(
            CliError::Commit(partly).exit_code(),
            ExitCode::from(3),
            "one pointer moved: the commit is not repeated"
        );
        assert_eq!(
            CliError::Commit(CommitError::NothingToCommit).exit_code(),
            ExitCode::FAILURE
        );
        assert_eq!(
            CliError::CommitNotDurable {
                committed: "b3:x on main".to_owned(),
                source: Box::new(RefError::Locked {
                    path: dir.clone(),
                    holder: stemma_core::refs::LockHolder::Unknown
                }),
                output: None,
            }
            .exit_code(),
            ExitCode::from(3)
        );
        assert_eq!(
            CliError::CommitOutput {
                committed: "b3:x on main".to_owned(),
                source: io::Error::other("x"),
            }
            .exit_code(),
            ExitCode::from(3)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_purge_that_leaves_its_journal_ends_with_code_3_and_one_that_did_not_start_by_its_kind() {
        use stemma_core::repository::{PurgeFailure, PurgeStep};
        let path = PathBuf::from(".stemma/purge-pending");
        let code = |error: ApplyPurgeError| CliError::ApplyPurge(error).exit_code();
        assert_eq!(
            code(ApplyPurgeError::Stopped {
                step: PurgeStep::Entry,
                entries: Vec::new(),
                source: Box::new(PurgeFailure::Refs(RefError::Locked {
                    path: path.clone(),
                    holder: stemma_core::refs::LockHolder::Unknown
                })),
            }),
            ExitCode::from(3)
        );
        assert_eq!(
            code(ApplyPurgeError::Pending { path: path.clone() }),
            ExitCode::from(3),
            "no other command may write until the purge is resumed or undone"
        );
        assert_eq!(
            code(ApplyPurgeError::PastNoReturn { entries: vec![7] }),
            ExitCode::from(3)
        );
        assert_eq!(
            code(ApplyPurgeError::NotDurable {
                entries: vec![7],
                source: Box::new(stemma_core::repository::JournalError::Malformed {
                    path: path.clone(),
                }),
            }),
            ExitCode::from(3),
            "the purge is made, although the journal that is gone may come back"
        );
        assert_eq!(
            CliError::PurgedOutput {
                made: "Purged blob".to_owned(),
                source: io::Error::other("disk full"),
            }
            .exit_code(),
            ExitCode::from(3)
        );
        assert_eq!(
            code(ApplyPurgeError::NotPending { path: path.clone() }),
            ExitCode::FAILURE
        );
        assert_eq!(
            code(ApplyPurgeError::Plan(PurgeError::Agent)),
            ExitCode::FAILURE
        );
        assert_eq!(
            code(ApplyPurgeError::Start(PurgeFailure::Refs(
                RefError::Locked {
                    path,
                    holder: stemma_core::refs::LockHolder::Unknown,
                }
            ))),
            ExitCode::from(6)
        );
    }

    #[test]
    fn a_restore_that_moved_a_pointer_ends_with_code_3_and_any_other_failure_with_code_1() {
        let (dir, entry) = repository_with_entry("restore-codes");
        let entry = Box::new(entry);
        let locked = || RefError::Locked {
            path: dir.clone(),
            holder: stemma_core::refs::LockHolder::Unknown,
        };
        let code = |error: RestoreError| CliError::Restore(error).exit_code();
        assert_eq!(
            code(RestoreError::PartlyMoved {
                entry: entry.clone(),
                source: locked()
            }),
            ExitCode::from(3),
            "some pointers moved: the same restore run again moves the rest"
        );
        assert_eq!(
            code(RestoreError::NotDurable {
                entry: entry.clone(),
                source: locked()
            }),
            ExitCode::from(3)
        );
        assert_eq!(
            code(RestoreError::AfterSnapshot {
                snapshot: entry.clone(),
                late: None,
                source: Box::new(RestoreError::PartlyMoved {
                    entry: entry.clone(),
                    source: locked()
                })
            }),
            ExitCode::from(3)
        );
        assert_eq!(
            code(RestoreError::NoSuchEntry { number: 9 }),
            ExitCode::FAILURE
        );
        for error in [
            RestoreError::MoveFailed {
                entry: entry.clone(),
                source: locked(),
            },
            RestoreError::Refs(locked()),
        ] {
            assert_eq!(code(error), ExitCode::from(6), "a held lock is retryable");
        }
        assert_eq!(
            code(RestoreError::SnapshotNotDurable {
                snapshot: entry.clone(),
                restored: None,
                source: locked()
            }),
            ExitCode::from(3)
        );
        assert_eq!(
            code(RestoreError::AfterSnapshot {
                snapshot: entry.clone(),
                late: None,
                source: Box::new(RestoreError::CheckoutFailed {
                    entry: entry.clone(),
                    source: stemma_core::repository::CheckoutError::InTheWay {
                        path: "a".to_owned()
                    }
                })
            }),
            ExitCode::FAILURE,
            "the files are written and no pointer moved: run the same restore again"
        );
        let output = |restored, snapshot| {
            CliError::RestoreOutput {
                restored,
                snapshot,
                source: io::Error::other("x"),
            }
            .exit_code()
        };
        assert_eq!(output(Some(3), None), ExitCode::from(3));
        assert_eq!(output(None, Some(2)), ExitCode::from(3));
        assert_eq!(output(None, None), ExitCode::FAILURE);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A restore that is made, with the entry of the first commit as the one to restore.
    fn restore_args(dir: &Path, dry_run: bool) -> (OpRestoreArgs, u64) {
        let repository = Repository::open(dir).unwrap();
        let commit = repository
            .oplog()
            .entries()
            .unwrap()
            .iter()
            .rev()
            .find(|entry| entry.change().unwrap().operation().as_str() == "commit")
            .unwrap()
            .number();
        let args = OpRestoreArgs {
            number: commit,
            repository: dir.to_path_buf(),
            force: false,
            dry_run,
            actor: Some("human daniel".into()),
            take_over: false,
        };
        (args, commit)
    }

    #[test]
    fn a_failed_write_after_a_restore_is_code_3_and_names_the_entry_to_undo_it() {
        let (dir, _, _) = committed("restore-write");
        let (args, _) = restore_args(&dir, false);
        let error = restore(args, &mut Failing(io::ErrorKind::Other)).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let text = error.to_string();
        assert!(
            text.starts_with("restored as entry ")
                && text.contains("to undo it run `stemma op restore "),
            "{text}"
        );
        let repository = Repository::open(&dir).unwrap();
        let last = repository.oplog().entries().unwrap().pop().unwrap();
        assert_eq!(last.change().unwrap().operation().as_str(), "restore");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_closed_pipe_after_a_restore_is_code_3_but_after_a_plan_it_is_nothing() {
        let (dir, _, _) = committed("restore-pipe");
        let (plan, _) = restore_args(&dir, true);
        assert!(restore(plan, &mut Failing(io::ErrorKind::BrokenPipe)).is_ok());
        let (args, _) = restore_args(&dir, false);
        let error = restore(args, &mut Failing(io::ErrorKind::BrokenPipe)).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_write_of_a_plan_is_code_1_and_says_nothing_was_restored() {
        let (dir, _, _) = committed("restore-plan-write");
        let (args, _) = restore_args(&dir, true);
        let before = Repository::open(&dir)
            .unwrap()
            .oplog()
            .entries()
            .unwrap()
            .len();
        let error = restore(args, &mut Failing(io::ErrorKind::Other)).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(
            error
                .to_string()
                .starts_with("nothing was restored or written"),
            "{error}"
        );
        let after = Repository::open(&dir)
            .unwrap()
            .oplog()
            .entries()
            .unwrap()
            .len();
        assert_eq!(after, before, "a plan writes no entry");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_text_of_a_restore_names_the_snapshot_and_the_way_back() {
        let (dir, _, entry) = committed("restore-text");
        assert_eq!(
            restored_text(7, None, None),
            "Nothing to restore: every pointer of entry 7 has its old value already\n"
        );
        assert_eq!(
            restored_text(7, Some(&entry), Some(&entry)),
            "Saved the working copy first as entry 1\n\
             Restored the state before entry 7 as entry 1\nTo undo it: stemma op restore 1\n"
        );
        assert_eq!(
            restored_text(7, Some(&entry), None),
            "Saved the working copy first as entry 1\n\
             Nothing to restore: every pointer of entry 7 has its old value already\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_half_made_restore_writes_the_way_to_finish_it_before_its_error() {
        let (dir, entry) = repository_with_entry("restore-half");
        let entry = Box::new(entry);
        let half = RestoreError::AfterSnapshot {
            snapshot: entry.clone(),
            late: None,
            source: Box::new(RestoreError::PartlyMoved {
                entry: entry.clone(),
                source: RefError::Locked {
                    path: dir.clone(),
                    holder: stemma_core::refs::LockHolder::Unknown,
                },
            }),
        };
        assert!(half.half_made());
        assert_eq!(
            made_text(5, &half),
            "Saved the working copy first as entry 1\n\
             Half made: entry 1 of the restore moved some of the pointers of entry 5\n\
             To finish it, before any other command: stemma op restore 5\n"
        );
        let not_durable = RestoreError::NotDurable {
            entry: entry.clone(),
            source: RefError::Locked {
                path: dir.clone(),
                holder: stemma_core::refs::LockHolder::Unknown,
            },
        };
        assert!(!not_durable.half_made());
        assert_eq!(
            made_text(5, &not_durable),
            "Restored the state before entry 5 as entry 1\nTo undo it: stemma op restore 1\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_restore_that_failed_after_an_unsaved_snapshot_names_only_the_snapshot() {
        let (dir, entry) = repository_with_entry("restore-late");
        let entry = Box::new(entry);
        let locked = || RefError::Locked {
            path: dir.clone(),
            holder: stemma_core::refs::LockHolder::Unknown,
        };
        let late = |source| RestoreError::AfterSnapshot {
            snapshot: entry.clone(),
            late: Some(locked()),
            source: Box::new(source),
        };
        for error in [
            late(RestoreError::MoveFailed {
                entry: entry.clone(),
                source: locked(),
            }),
            late(RestoreError::CheckoutFailed {
                entry: entry.clone(),
                source: stemma_core::repository::CheckoutError::InTheWay {
                    path: "a".to_owned(),
                },
            }),
            late(RestoreError::Refs(locked())),
        ] {
            assert!(error.pointer_moved(), "the snapshot moved the working copy");
            assert_eq!(
                made_text(5, &error),
                "Saved the working copy first as entry 1\n",
                "no pointer of the restore moved: {error}"
            );
            assert_eq!(CliError::Restore(error).exit_code(), ExitCode::from(3));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A writer that fails every write with an error of this kind.
    struct Failing(io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A commit made in a new repository, and the repository's first entry.
    fn committed(name: &str) -> (PathBuf, Committed, stemma_core::oplog::Entry) {
        let (dir, entry) = repository_with_entry(name);
        let repository = Repository::open(&dir).unwrap();
        let actor: Actor = "human daniel".parse().unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        repository
            .track(&["a.txt".to_owned()], &actor, &AllowAll)
            .unwrap();
        let result = repository.commit("Add a", &actor, &AllowAll).unwrap();
        (dir, result, entry)
    }

    fn not_durable() -> RefError {
        RefError::NotFlushed {
            path: PathBuf::from("/x"),
            source: io::Error::other("disk"),
        }
    }

    #[test]
    fn a_commit_is_announced_with_the_commit_and_the_branch() {
        let (dir, result, _) = committed("commit-text");
        let id = result.commit;
        let mut out = Vec::new();
        finish_commit(result, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("Committed {id} on main\n")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_resumed_commit_says_so_in_one_line() {
        let (dir, mut result, _) = committed("commit-resumed");
        result.resumed = true;
        let id = result.commit;
        let text = commit_text(&result);
        assert_eq!(
            text,
            format!(
                "Finished the commit {id} on main that had stopped; the message of this call was \
                 not used\n"
            )
        );
        assert_eq!(text.lines().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_commit_that_is_not_durable_writes_the_result_first_and_ends_with_code_3() {
        let (dir, mut result, _) = committed("commit-late");
        result.late = Some(not_durable());
        let id = result.commit;
        let mut out = Vec::new();
        let error = finish_commit(result, &mut out).unwrap_err();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("Committed {id} on main\n")
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let text = error.to_string();
        assert!(
            text.contains(&id.to_string()) && text.contains("must not be repeated"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With `--json`, the object comes first and the error of the flush follows (ADR-018): the
    /// standard output holds exactly one complete object, and the code is 3.
    #[test]
    fn a_commit_with_json_that_is_not_durable_writes_one_object_and_ends_with_code_3() {
        let (dir, mut result, _) = committed("commit-late-json");
        result.late = Some(not_durable());
        let expected = commit_json(&result);
        let mut out = Vec::new();

        let error = finish_commit_as(result, true, &mut out).unwrap_err();

        assert_eq!(String::from_utf8(out).unwrap(), expected);
        assert!(expected.ends_with("}\n"), "{expected}");
        assert_eq!(expected.lines().count(), 1, "{expected}");
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_status_with_json_that_is_not_durable_writes_one_object_and_ends_with_code_3() {
        let (dir, status) = a_status_not_durable("status-late-json");
        let expected = status_json(&status);
        let mut out = Vec::new();

        let error = finish_status_as(status, true, &mut out).unwrap_err();

        assert_eq!(String::from_utf8(out).unwrap(), expected);
        assert!(expected.ends_with("}\n"), "{expected}");
        assert_eq!(expected.lines().count(), 1, "{expected}");
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_closed_pipe_ends_a_commit_quietly_but_keeps_the_late_error() {
        let (dir, result, _) = committed("commit-pipe");
        let mut closed = Failing(io::ErrorKind::BrokenPipe);
        assert!(finish_commit(result, &mut closed).is_ok());
        let (_, mut late, _) = committed("commit-pipe-late");
        late.late = Some(not_durable());
        let error = finish_commit(late, &mut closed).unwrap_err();
        assert!(
            matches!(&error, CliError::CommitNotDurable { output: None, .. }),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_result_that_cannot_be_written_names_the_commit_and_ends_with_code_3() {
        let (dir, result, _) = committed("commit-output");
        let id = result.commit;
        let mut full = Failing(io::ErrorKind::StorageFull);
        let error = finish_commit(result, &mut full).unwrap_err();
        assert!(matches!(&error, CliError::CommitOutput { .. }), "{error}");
        assert_eq!(error.exit_code(), ExitCode::from(3));
        assert!(error.to_string().contains(&id.to_string()), "{error}");
        let (_, mut late, _) = committed("commit-output-late");
        late.late = Some(not_durable());
        let both = finish_commit(late, &mut full).unwrap_err();
        assert!(
            matches!(
                &both,
                CliError::CommitNotDurable {
                    output: Some(_),
                    ..
                }
            ),
            "{both}"
        );
        assert!(both.to_string().contains("either"), "{both}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The status of a repository that has a tracked file that changed, a deleted one, and an
    /// untracked one.
    fn a_status(name: &str) -> (PathBuf, Status) {
        let (dir, _) = repository_with_entry(name);
        let repository = Repository::open(&dir).unwrap();
        let actor: Actor = "human daniel".parse().unwrap();
        std::fs::write(dir.join("keep.txt"), "one").unwrap();
        std::fs::write(dir.join("gone.txt"), "gone").unwrap();
        repository
            .track(&[".".to_owned()], &actor, &AllowAll)
            .unwrap();
        let _ = repository.commit("base", &actor, &AllowAll).unwrap();
        std::fs::write(dir.join("keep.txt"), "two").unwrap();
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        std::fs::write(dir.join("new.txt"), "new").unwrap();
        repository
            .track(&["new.txt".to_owned()], &actor, &AllowAll)
            .unwrap();
        std::fs::write(dir.join("it's.txt"), "x").unwrap();
        let status = repository.status(&actor, &AllowAll).unwrap();
        (dir, status)
    }

    #[test]
    fn the_status_lists_the_changes_with_their_letters_and_the_untracked_files_escaped() {
        let (dir, status) = a_status("status-text");
        assert_eq!(
            status_text(&status),
            "Working copy changes:\nD gone.txt\nM keep.txt\nA new.txt\n\
             Untracked files:\n? it\\'s.txt\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_section_without_files_is_left_out_and_no_files_at_all_is_one_line() {
        let (dir, mut status) = a_status("status-sections");
        status.untracked.clear();
        assert_eq!(
            status_text(&status),
            "Working copy changes:\nD gone.txt\nM keep.txt\nA new.txt\n"
        );
        status.changes.clear();
        assert_eq!(status_text(&status), "Working copy is clean\n");
        status.untracked.push("only.txt".to_owned());
        assert_eq!(status_text(&status), "Untracked files:\n? only.txt\n");
        status.untracked.clear();
        status
            .leftovers
            .push("it's/.stemma-checkout-1-0-0123456789abcdef".to_owned());
        assert_eq!(
            status_text(&status),
            "Left by an interrupted restore, may hold an old file or a purged secret; remove them \
             unless a restore is running:\n! it\\'s/.stemma-checkout-1-0-0123456789abcdef\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_conflicts_come_before_the_changes_and_make_the_working_copy_unclean() {
        let (dir, mut status) = a_status("status-conflicts");
        status.conflicts.push(ConflictedFile::new("keep.txt", 3));
        assert_eq!(
            status_text(&status),
            "Conflicts:\nC keep.txt (3 sides)\n\
             Working copy changes:\nD gone.txt\nM keep.txt\nA new.txt\n\
             Untracked files:\n? it\\'s.txt\n"
        );
        let json = status_json(&status);
        assert!(
            json.contains("\"clean\":false,\"conflicts\":[{\"path\":\"keep.txt\",\"sides\":3}],"),
            "{json}"
        );
        status.changes.clear();
        status.untracked.clear();
        assert_eq!(status_text(&status), "Conflicts:\nC keep.txt (3 sides)\n");
        status.conflicts.clear();
        assert!(status_json(&status).contains("\"clean\":true,\"conflicts\":[],"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A status whose snapshot moved the pointer and could not be flushed: the metadata directory
    /// may be written and entered, but not read: the injected failure of reading it stands for
    /// that, on every platform and for a privileged user.
    fn a_status_not_durable(name: &str) -> (PathBuf, Status) {
        let (dir, _) = repository_with_entry(name);
        let repository = Repository::open(&dir).unwrap();
        let actor: Actor = "human daniel".parse().unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        repository
            .track(&["a.txt".to_owned()], &actor, &AllowAll)
            .unwrap();
        let _ = repository.commit("base", &actor, &AllowAll).unwrap();
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        let metadata = dir.join(".stemma");
        let denied = stemma_core::fault::deny_reads_of(&metadata);
        let result = repository.status(&actor, &AllowAll);
        drop(denied);
        (dir, result.unwrap())
    }

    /// A status of a repository with a tracked file that changed after the last `track`, so that
    /// the call saved it in a snapshot of its own.
    fn a_status_with_a_snapshot(name: &str) -> (PathBuf, Status) {
        let (dir, _) = repository_with_entry(name);
        let repository = Repository::open(&dir).unwrap();
        let actor: Actor = "human daniel".parse().unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        repository
            .track(&["a.txt".to_owned()], &actor, &AllowAll)
            .unwrap();
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        let status = repository.status(&actor, &AllowAll).unwrap();
        assert!(status.snapshot.is_some());
        (dir, status)
    }

    #[test]
    fn a_status_is_written_and_a_snapshot_that_is_not_durable_follows_with_code_3() {
        let (dir, status) = a_status_not_durable("status-late");
        assert!(status.late().is_some());
        let text = status_text(&status);
        let mut out = Vec::new();

        let error = finish_status(status, &mut out).unwrap_err();

        assert_eq!(String::from_utf8(out).unwrap(), text);
        assert!(text.contains("M a.txt"), "{text}");
        assert!(
            matches!(&error, CliError::StatusNotDurable { output: None, .. }),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let message = error.to_string();
        assert!(
            message.contains("saved as entry") && message.contains("flushing failed"),
            "{message}"
        );
        assert!(
            message.contains("does not make it durable"),
            "running again is no remedy: {message}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_closed_pipe_ends_a_status_quietly() {
        let (dir, status) = a_status("status-pipe");
        let mut closed = Failing(io::ErrorKind::BrokenPipe);
        assert!(finish_status(status, &mut closed).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_pipe_keeps_the_late_error_and_a_full_output_names_both() {
        let (dir, late) = a_status_not_durable("status-pipe-late");
        let error = finish_status(late, &mut Failing(io::ErrorKind::BrokenPipe)).unwrap_err();
        assert!(
            matches!(&error, CliError::StatusNotDurable { output: None, .. }),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let _ = std::fs::remove_dir_all(dir);
        let (dir, late) = a_status_not_durable("status-output-late");
        let both = finish_status(late, &mut Failing(io::ErrorKind::StorageFull)).unwrap_err();
        assert!(
            matches!(
                &both,
                CliError::StatusNotDurable {
                    output: Some(_),
                    ..
                }
            ),
            "{both}"
        );
        assert_eq!(both.exit_code(), ExitCode::from(3));
        assert!(
            both.to_string().contains("could not be written either"),
            "{both}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_status_that_cannot_be_written_is_code_1_and_names_the_entry_of_its_snapshot() {
        let (dir, status) = a_status("status-output");
        assert!(status.snapshot.is_none());
        let mut full = Failing(io::ErrorKind::StorageFull);
        let error = finish_status(status, &mut full).unwrap_err();
        assert!(
            matches!(&error, CliError::StatusOutput { entry: None, .. }),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert_eq!(
            error.to_string().split(':').next(),
            Some("could not write the status")
        );
        assert!(!error.to_string().contains("saved first"), "{error}");
        let _ = std::fs::remove_dir_all(dir);

        let (dir, saved) = a_status_with_a_snapshot("status-output-saved");
        let number = saved.snapshot.as_ref().unwrap().entry.number();
        let error = finish_status(saved, &mut full).unwrap_err();
        assert!(
            matches!(&error, CliError::StatusOutput { entry: Some(n), .. } if *n == number),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(
            error
                .to_string()
                .contains(&format!("saved first as entry {number}")),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failure_of_reading_after_a_snapshot_is_damage_and_names_its_entry() {
        let (dir, _) = repository_with_entry("status-read");
        let repository = Repository::open(&dir).unwrap();
        let actor: Actor = "human daniel".parse().unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        repository
            .track(&["a.txt".to_owned()], &actor, &AllowAll)
            .unwrap();
        let _ = repository.commit("base", &actor, &AllowAll).unwrap();
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        // The parent of the working-copy commit is gone: the snapshot is made, and reading fails.
        let parent = repository
            .refs()
            .resolve_head()
            .unwrap()
            .unwrap()
            .to_string();
        let hex = parent.strip_prefix("b3:").unwrap();
        let file = dir
            .join(".stemma/objects/b3")
            .join(&hex[..2])
            .join(&hex[2..]);
        std::fs::remove_file(file).unwrap();

        let error = CliError::Status(repository.status(&actor, &AllowAll).unwrap_err());

        assert_eq!(error.exit_code(), ExitCode::from(5));
        assert!(
            error.to_string().contains("saved before as entry"),
            "{error}"
        );
        assert!(!error.to_string().contains("flushing failed"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failure_of_reading_after_a_snapshot_that_was_not_flushed_is_code_3() {
        let (dir, _) = repository_with_entry("status-read-late");
        let repository = Repository::open(&dir).unwrap();
        let actor: Actor = "human daniel".parse().unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        repository
            .track(&["a.txt".to_owned()], &actor, &AllowAll)
            .unwrap();
        let _ = repository.commit("base", &actor, &AllowAll).unwrap();
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        let parent = repository
            .refs()
            .resolve_head()
            .unwrap()
            .unwrap()
            .to_string();
        let hex = parent.strip_prefix("b3:").unwrap();
        std::fs::remove_file(
            dir.join(".stemma/objects/b3")
                .join(&hex[..2])
                .join(&hex[2..]),
        )
        .unwrap();
        let metadata = dir.join(".stemma");
        let denied = stemma_core::fault::deny_reads_of(&metadata);
        let result = repository.status(&actor, &AllowAll);
        drop(denied);

        let error = CliError::Status(result.unwrap_err());

        assert_eq!(error.exit_code(), ExitCode::from(3));
        assert!(error.to_string().contains("flushing failed"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_other_failures_of_a_status_are_code_1() {
        let (dir, _) = repository_with_entry("status-codes");
        for error in [
            StatusError::Update(UpdateError::Denied {
                operation: "status".into(),
                target: "working-copy".into(),
            }),
            StatusError::Ignore(stemma_core::ignore::IgnoreError::Changed { path: dir.clone() }),
            StatusError::Walk(TrackError::InvalidName { path: "x".into() }),
        ] {
            let error = CliError::Status(error);
            assert_eq!(error.exit_code(), ExitCode::FAILURE, "{error}");
        }
        let locked = CliError::Status(StatusError::Refs {
            source: RefError::Locked {
                path: dir.clone(),
                holder: stemma_core::refs::LockHolder::Unknown,
            },
            saved: None,
        });
        assert_eq!(locked.exit_code(), ExitCode::from(6), "{locked}");
        let walk = CliError::Status(StatusError::Walk(TrackError::InvalidName {
            path: "x".into(),
        }));
        assert!(
            walk.to_string().ends_with("; nothing was written"),
            "{walk}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_numbers_of_the_stubs_are_written_as_ranges() {
        assert_eq!(ranges(&[]), "");
        assert_eq!(ranges(&[4]), "4");
        assert_eq!(ranges(&[3, 5, 6, 7, 9, 10]), "3, 5-7, 9-10");
    }

    #[test]
    fn a_diff_whose_snapshot_was_not_flushed_is_code_3_and_others_are_code_1() {
        let (_dir, entry) = repository_with_entry("diff-table");
        // The snapshot moved the working copy but could not flush it: nothing was written.
        let late = CliError::Diff(DiffError::Snapshot(SnapshotError::Update(
            UpdateError::NotDurable {
                entry: Box::new(entry),
                source: not_durable(),
            },
        )));
        assert_eq!(late.exit_code(), ExitCode::from(3));
        // An operand that names no commit fails before anything is written: code 1.
        let unknown = CliError::Diff(DiffError::UnknownCommit {
            operand: "b3:x".to_owned(),
        });
        assert_eq!(unknown.exit_code(), ExitCode::from(1));
    }

    /// Code 3 comes before the kinds: a snapshot that moved the working copy and could not flush it
    /// ends with 3 also when the cause alone would be a held lock (6).
    #[test]
    fn code_3_takes_precedence_over_a_lock_in_every_command_that_has_it() {
        let (dir, entry) = repository_with_entry("precedence");
        let locked = || RefError::Locked {
            path: dir.clone(),
            holder: stemma_core::refs::LockHolder::Unknown,
        };
        let not_durable = || UpdateError::NotDurable {
            entry: Box::new(entry.clone()),
            source: locked(),
        };
        let snapshot = || SnapshotError::Update(not_durable());
        for error in [
            CliError::Diff(DiffError::Snapshot(snapshot())),
            CliError::Track(TrackError::NotDurable {
                added: Vec::new(),
                error: Box::new(not_durable()),
            }),
            CliError::ApplyPurge(ApplyPurgeError::Snapshot(snapshot())),
        ] {
            assert_eq!(error.exit_code(), ExitCode::from(3), "{error}");
        }
        // The same causes without the flush are only a lock: code 6.
        let error = CliError::Diff(DiffError::Snapshot(SnapshotError::Update(
            UpdateError::Refs(locked()),
        )));
        assert_eq!(error.exit_code(), ExitCode::from(6), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_failures_of_open_and_init_have_the_code_of_their_kind() {
        let path = PathBuf::from("/x");
        let damaged = CliError::Open(OpenError::MalformedFormat { path: path.clone() });
        assert_eq!(damaged.exit_code(), ExitCode::from(5), "{damaged}");
        for error in [
            CliError::Open(OpenError::NotARepository { path: path.clone() }),
            CliError::Open(OpenError::MissingFormat { path: path.clone() }),
            CliError::Init(InitError::AlreadyExists { path }),
        ] {
            assert_eq!(error.exit_code(), ExitCode::FAILURE, "{error}");
        }
    }

    #[test]
    fn a_path_is_written_so_that_two_different_paths_never_look_alike() {
        // NFC and NFD of the same letter are two names, and both are written differently.
        assert_eq!(escape_path("\u{e9}.txt"), "é.txt");
        assert_eq!(escape_path("e\u{301}.txt"), "e\\u{301}.txt");
        assert_eq!(escape_path("dir/e\u{301}"), "dir/e\\u{301}");
        // A space at the edge of a name is visible, a space inside is not changed.
        assert_eq!(escape_path(" a"), "\\u{20}a");
        assert_eq!(escape_path("a "), "a\\u{20}");
        assert_eq!(escape_path("a b"), "a b");
        assert_eq!(escape_path("d / e"), "d\\u{20}/\\u{20}e");
        // A quote, a backslash, and a control character are escaped, and a letter is not.
        assert_eq!(escape_path("it's"), "it\\'s");
        assert_eq!(escape_path("a\\b"), "a\\\\b");
        assert_eq!(escape_path("a\nb\t"), "a\\nb\\t");
        assert_eq!(escape_path("日本 😀.txt"), "日本 😀.txt");
        assert_eq!(escape_path("d/a.txt"), "d/a.txt");
    }

    #[test]
    fn the_failures_of_a_commit_have_the_exit_code_that_says_what_was_done() {
        let (dir, entry) = repository_with_entry("commit-table");
        let snapshot_late = || {
            CommitError::Snapshot(SnapshotError::Update(UpdateError::NotDurable {
                entry: Box::new(entry.clone()),
                source: not_durable(),
            }))
        };
        // Nothing was made, or only a snapshot: code 1.
        for error in [
            CommitError::EmptyMessage,
            CommitError::NothingToCommit,
            CommitError::BranchMoved {
                branch: BranchName::try_new("main").unwrap(),
                parents: Vec::new(),
                tip: None,
            },
        ] {
            assert_eq!(CliError::Commit(error).exit_code(), ExitCode::FAILURE);
        }
        let locked = CommitError::Update(UpdateError::MoveFailed {
            entry: Box::new(entry.clone()),
            source: RefError::Locked {
                path: dir.clone(),
                holder: stemma_core::refs::LockHolder::Unknown,
            },
        });
        assert_eq!(
            CliError::Commit(locked).exit_code(),
            ExitCode::from(6),
            "a held lock is retryable"
        );
        // A pointer moved: code 3, and the text says what to do.
        let partly = CliError::Commit(CommitError::Update(UpdateError::PartlyMoved {
            entry: Box::new(entry.clone()),
            source: RefError::Locked {
                path: dir.clone(),
                holder: stemma_core::refs::LockHolder::Unknown,
            },
        }));
        assert_eq!(partly.exit_code(), ExitCode::from(3));
        assert!(
            partly.to_string().contains("finishes the commit"),
            "{partly}"
        );
        // After a snapshot that wrote an entry: the same code and advice, and the entry is named.
        let CliError::Commit(inner) = partly else {
            unreachable!()
        };
        let saved = CliError::Commit(CommitError::AfterSnapshot {
            snapshot: Box::new(entry.clone()),
            source: Box::new(inner),
        });
        assert_eq!(saved.exit_code(), ExitCode::from(3));
        let text = saved.to_string();
        assert!(
            text.contains(&format!("saved first as entry {}", entry.number()))
                && text.ends_with("the message of that call is not used"),
            "{text}"
        );
        let durable = CliError::Commit(CommitError::Update(UpdateError::NotDurable {
            entry: Box::new(entry.clone()),
            source: not_durable(),
        }));
        assert_eq!(durable.exit_code(), ExitCode::from(3));
        let snapshot = CliError::Commit(snapshot_late());
        assert_eq!(snapshot.exit_code(), ExitCode::from(3));
        let text = snapshot.to_string();
        assert!(
            text.contains("the commit was not made") && text.contains("can be run again"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_removal_that_stops_after_its_snapshot_keeps_the_code_of_the_stop() {
        let (dir, entry) = repository_with_entry("remove-after-snapshot");
        let dirty = || WorktreeError::Dirty {
            path: PathBuf::from("/w"),
            listed: vec!["a.txt".to_owned()],
            more: 0,
        };
        // The snapshot wrote an entry, and the removal stopped before its own: the worktree is
        // as it was and the same call with `--force` is safe, so the code is the one of the stop.
        let saved = CliError::Worktree(WorktreeError::AfterSnapshot {
            snapshot: Box::new(entry.clone()),
            late: None,
            source: Box::new(dirty()),
        });
        assert_eq!(saved.exit_code(), ExitCode::from(1));
        assert!(
            saved
                .to_string()
                .contains(&format!("saved first as entry {}", entry.number())),
            "{saved}"
        );
        // The flush of that snapshot failed: the entry may not survive a crash, so the code is 3.
        let unflushed = CliError::Worktree(WorktreeError::AfterSnapshot {
            snapshot: Box::new(entry.clone()),
            late: Some(not_durable()),
            source: Box::new(dirty()),
        });
        assert_eq!(unflushed.exit_code(), ExitCode::from(3));
        let text = unflushed.to_string();
        assert!(
            text.contains("may not survive a crash")
                && text.contains(&format!("saved first as entry {}", entry.number())),
            "{text}"
        );
        // The entry of the removal itself is code 3 as before.
        let failed = CliError::Worktree(WorktreeError::RemoveFailed {
            entry: Box::new(entry.clone()),
            path: PathBuf::from("/w"),
            source: io::Error::other("busy"),
        });
        assert_eq!(failed.exit_code(), ExitCode::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_output_of_track_lists_new_files_or_says_there_are_none() {
        assert_eq!(track_text(&[]), "No new files to track\n");
        let two = ["a.txt".to_owned(), "bad\nname".to_owned()];
        assert_eq!(track_text(&two), "tracked a.txt\ntracked bad\\nname\n");
    }

    #[test]
    fn a_track_that_is_not_durable_lists_the_files_first_and_ends_with_code_3() {
        let (dir, entry) = repository_with_entry("not-durable");
        let late = TrackError::NotDurable {
            added: vec!["a.txt".to_owned()],
            error: Box::new(UpdateError::NotDurable {
                entry: Box::new(entry),
                source: RefError::Io {
                    operation: "flush",
                    path: PathBuf::from("x"),
                    source: io::Error::other("x"),
                },
            }),
        };
        let mut out = Vec::new();
        let error = finish_track(Err(late), &mut out).unwrap_err();
        assert_eq!(String::from_utf8(out).unwrap(), "tracked a.txt\n");
        assert_eq!(error.exit_code(), ExitCode::from(3), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_move_is_code_1_and_a_refused_path_is_code_1() {
        let (dir, entry) = repository_with_entry("move-failed");
        let failed = TrackError::Snapshot(SnapshotError::Update(UpdateError::MoveFailed {
            entry: Box::new(entry),
            source: RefError::Io {
                operation: "write",
                path: PathBuf::from("x"),
                source: io::Error::other("x"),
            },
        }));
        let mut out = Vec::new();
        let error = finish_track(Err(failed), &mut out).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::FAILURE, "{error}");
        assert!(out.is_empty());
        let refused = TrackError::InvalidPath {
            path: String::new(),
        };
        let error = finish_track(Err(refused), &mut out).unwrap_err();
        assert_eq!(error.exit_code(), ExitCode::FAILURE, "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_track_whose_result_cannot_be_written_is_code_3_and_a_closed_pipe_is_quiet() {
        let dir =
            std::env::temp_dir().join(format!("stemma-cli-unit-track-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap();
        let _ = run(
            parse(&["init", "-C", path, "--actor", "human daniel"]),
            &mut Vec::new(),
        )
        .unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        let track_args = |file: &'static str| {
            let mut args = vec!["track", "-C", path, "--actor", "human daniel"];
            args.push(file);
            args
        };
        let full = run(parse(&track_args("a.txt")), &mut Full).unwrap_err();
        assert!(matches!(full, CliError::TrackOutput { .. }), "{full}");
        assert_eq!(full.exit_code(), ExitCode::from(3));
        // The file is tracked although the result was not written.
        let mut out = Vec::new();
        let _ = run(parse(&track_args("a.txt")), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No new files to track\n");
        // A reader that has had enough is not a failure; the file is tracked.
        let _ = run(parse(&track_args("b.txt")), &mut Closed).unwrap();
        let mut out = Vec::new();
        let _ = run(parse(&track_args("b.txt")), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "No new files to track\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_that_is_not_in_a_repository_says_what_to_do() {
        let error = CliError::Open(OpenError::NoRepositoryAbove {
            path: PathBuf::from("sub"),
        });
        let message = error.to_string();
        assert!(
            message.ends_with(
                "; run the command in a repository or below it, name a directory of one with \
                 `-C`, or make one with `stemma init`"
            ),
            "{message}"
        );
    }

    #[test]
    fn the_arguments_are_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn the_actor_is_missing_or_empty_or_parsed() {
        assert!(matches!(actor(None), Err(CliError::MissingActor)));
        assert!(matches!(
            actor(Some(OsString::new())),
            Err(CliError::EmptyActor)
        ));
        assert!(matches!(
            actor(Some("human".into())),
            Err(CliError::Actor(_))
        ));
        assert_eq!(
            actor(Some("human daniel".into())).unwrap().to_string(),
            "human daniel"
        );
    }

    /// An output that fails on every write, such as a closed pipe.
    struct Closed;

    /// An output that fails on every write with another error than a closed pipe.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("disk full"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// An output that takes the first write and fails on the second one.
    struct FullAfterOne(bool);

    impl Write for FullAfterOne {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                Err(io::Error::other("disk full"))
            } else {
                Ok(buf.len())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("stemma").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn a_failed_flush_is_kept_when_the_result_cannot_be_written_either() {
        let error = CliError::Output {
            created: PathBuf::from(".stemma"),
            source: io::Error::other("write failed"),
            not_durable: Some(Box::new(InitError::NotDurable {
                path: PathBuf::from("."),
                source: io::Error::other("flush failed"),
            })),
        };
        assert_eq!(error.exit_code(), ExitCode::from(3));
        let message = error.to_string();
        assert!(message.contains("write failed"), "{message}");
        assert!(message.contains("flush failed"), "{message}");
        let error = CliError::TrackOutput {
            added: vec!["a.txt".to_owned()],
            source: io::Error::other("disk full"),
            not_durable: None,
        };
        assert!(error.to_string().contains("a.txt"), "{error}");
        assert_eq!(error.exit_code(), ExitCode::from(3));
        assert!(!error.to_string().contains("flushing"), "{error}");
    }

    #[test]
    fn only_a_spelling_refusal_below_the_root_gets_the_second_hint() {
        let spelling = || {
            CliError::Track(TrackError::Spelling {
                path: "src/foo.txt".to_owned(),
                on_disk: Some("src/Foo.txt".to_owned()),
            })
        };
        assert!(matches!(
            below_the_root(spelling(), "src"),
            CliError::TrackSpelling { .. }
        ));
        // At the root there is nothing to translate, and another failure stays as it is.
        assert!(matches!(
            below_the_root(spelling(), ""),
            CliError::Track(TrackError::Spelling { .. })
        ));
        let other = CliError::Track(TrackError::NotFound {
            path: "src/x".to_owned(),
        });
        assert!(matches!(
            below_the_root(other, "src"),
            CliError::Track(TrackError::NotFound { .. })
        ));
        // A hint without a spelling (`on_disk` is `None`) adds nothing to the core message.
        let error = below_the_root(
            CliError::Track(TrackError::Spelling {
                path: "src/foo.txt".to_owned(),
                on_disk: None,
            }),
            "src",
        );
        assert!(!error.to_string().contains("write `"), "{error}");
        // Names are written escaped, as in the other output.
        let error = CliError::TrackSpelling {
            error: Box::new(TrackError::Spelling {
                path: "s\nrc/foo".to_owned(),
                on_disk: Some("s\nrc/Foo".to_owned()),
            }),
            subdirectory: "s\nrc".to_owned(),
        };
        assert!(!error.to_string().contains('\n'), "{error}");
    }

    #[test]
    fn a_spelling_hint_below_the_root_also_names_the_path_from_the_directory() {
        let error = CliError::TrackSpelling {
            error: Box::new(TrackError::Spelling {
                path: "src/foo.txt".to_owned(),
                on_disk: Some("src/Foo.txt".to_owned()),
            }),
            subdirectory: "src".to_owned(),
        };
        let message = error.to_string();
        assert!(message.contains("use `src/Foo.txt`"), "{message}");
        assert!(message.contains("from `src`, write `Foo.txt`"), "{message}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        // A hint outside the directory (reached with `..`) stays as the core says it.
        let error = CliError::TrackSpelling {
            error: Box::new(TrackError::Spelling {
                path: "docs/x".to_owned(),
                on_disk: Some("Docs/x".to_owned()),
            }),
            subdirectory: "src".to_owned(),
        };
        assert!(!error.to_string().contains("from `src`"), "{error}");
    }

    #[test]
    fn a_track_that_is_not_durable_keeps_the_flush_error_when_the_list_cannot_be_written() {
        let not_durable = || {
            Err(TrackError::NotDurable {
                added: vec!["a.txt".to_owned()],
                error: Box::new(UpdateError::Refs(RefError::Locked {
                    path: PathBuf::from("lock"),
                    holder: stemma_core::refs::LockHolder::Unknown,
                })),
            })
        };
        let error = finish_track(not_durable(), &mut Full).unwrap_err();
        assert!(
            matches!(
                &error,
                CliError::TrackOutput {
                    not_durable: Some(_),
                    ..
                }
            ),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
        assert!(error.to_string().contains("a.txt"), "{error}");
        // A closed pipe is quiet, but the flush error is not lost.
        let error = finish_track(not_durable(), &mut Closed).unwrap_err();
        assert!(
            matches!(
                &error,
                CliError::Track(TrackError::NotDurable { added, .. }) if added == &["a.txt"]
            ),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_actor_is_an_error_of_the_actor() {
        use std::os::unix::ffi::OsStringExt;
        let bytes = OsString::from_vec(b"human \xff".to_vec());
        assert!(matches!(actor(Some(bytes)), Err(CliError::ActorNotUtf8)));
        assert_eq!(CliError::ActorNotUtf8.exit_code(), ExitCode::FAILURE);
    }

    #[test]
    fn an_init_that_is_not_durable_keeps_the_flush_error_when_the_announcement_fails() {
        let not_durable = || {
            Some(InitError::NotDurable {
                path: PathBuf::from("."),
                source: io::Error::other("flush failed"),
            })
        };
        let created = || PathBuf::from("/r/.stemma");
        let error = finish_init(created(), not_durable(), &mut Full).unwrap_err();
        assert!(
            matches!(
                &error,
                CliError::Output {
                    not_durable: Some(_),
                    ..
                }
            ),
            "{error}"
        );
        assert_eq!(error.exit_code(), ExitCode::from(3));
        // A closed pipe is an error for `init`, and so is a flush that failed after a good write.
        let error = finish_init(created(), None, &mut Closed).unwrap_err();
        assert!(matches!(error, CliError::Output { .. }), "{error}");
        let mut out = Vec::new();
        let error = finish_init(created(), not_durable(), &mut out).unwrap_err();
        assert!(matches!(error, CliError::Init(_)), "{error}");
        assert_eq!(error.exit_code(), ExitCode::from(3));
        assert!(String::from_utf8(out).unwrap().contains("/r/.stemma"));
        finish_init(created(), None, &mut Vec::new()).unwrap();
    }

    #[test]
    fn a_result_that_cannot_be_written_names_the_repository_that_exists() {
        let dir = std::env::temp_dir().join(format!("stemma-cli-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap();
        let error = run(
            parse(&["init", "-C", path, "--actor", "human daniel"]),
            &mut Closed,
        )
        .unwrap_err();
        let exists = dir.join(".stemma").join("HEAD").is_file();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(exists, "the repository was not made");
        assert!(matches!(error, CliError::Output { .. }), "{error}");
        let message = error.to_string();
        assert!(message.starts_with("created `"), "{message}");
        assert!(message.contains(".stemma"), "{message}");
        assert!(message.contains("could not write the result"), "{message}");
    }

    #[test]
    fn the_exit_code_tells_a_script_whether_something_was_made() {
        let io_error = || io::Error::other("x");
        let failed = [
            CliError::MissingActor,
            CliError::EmptyActor,
            CliError::Actor("human".parse::<Actor>().unwrap_err()),
            CliError::Open(OpenError::NotARepository {
                path: PathBuf::from("."),
            }),
            CliError::Write {
                entry: 1,
                source: io_error(),
            },
            CliError::Init(InitError::AlreadyExists {
                path: PathBuf::from(".stemma"),
            }),
            CliError::Init(InitError::Io {
                operation: "write the file",
                path: PathBuf::from(".stemma"),
                source: io_error(),
            }),
        ];
        for error in failed {
            assert_eq!(error.exit_code(), ExitCode::FAILURE, "{error}");
        }
        for error in [
            CliError::OpLog(OpLogError::Gap { missing: 2 }),
            CliError::EmptyLog,
            CliError::AnchorUnchained { number: 2 },
        ] {
            assert_eq!(error.exit_code(), ExitCode::from(5), "damage: {error}");
        }
        let made = [
            CliError::Init(InitError::NotDurable {
                path: PathBuf::from("."),
                source: io_error(),
            }),
            CliError::Output {
                created: PathBuf::from(".stemma"),
                source: io_error(),
                not_durable: None,
            },
        ];
        for error in made {
            assert_eq!(error.exit_code(), ExitCode::from(3), "{error}");
        }
    }

    #[test]
    fn a_tag_whose_result_cannot_be_written_is_code_3_and_a_closed_pipe_is_quiet() {
        let dir = std::env::temp_dir().join(format!("stemma-cli-unit-tag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap();
        let actor = ["--actor", "human daniel"];
        let call = |args: &[&str]| {
            let mut all = args.to_vec();
            all.extend(["-C", path]);
            all.extend(actor);
            parse(&all)
        };
        let _ = run(call(&["init"]), &mut Vec::new()).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let _ = run(call(&["track", "a.txt"]), &mut Vec::new()).unwrap();
        let _ = run(call(&["commit", "-m", "first"]), &mut Vec::new()).unwrap();

        // A tag that is made although the result was not written: the command must not be repeated.
        let made = run(call(&["tag", "v1"]), &mut Full).unwrap_err();
        assert!(matches!(made, CliError::TagOutput { .. }), "{made}");
        assert_eq!(made.exit_code(), ExitCode::from(3));
        assert!(dir.join(".stemma/refs/tags/v1").is_file());
        // The same for a tag that is deleted.
        let deleted = run(call(&["tag", "--delete", "v1"]), &mut Full).unwrap_err();
        assert!(
            matches!(deleted, CliError::TagDeleteOutput { .. }),
            "{deleted}"
        );
        assert_eq!(deleted.exit_code(), ExitCode::from(3));
        assert!(deleted.to_string().contains("is deleted, but"), "{deleted}");
        assert!(!dir.join(".stemma/refs/tags/v1").exists());
        // A reader that has had enough is not a failure; the change is made.
        let _ = run(call(&["tag", "v2"]), &mut Closed).unwrap();
        let _ = run(call(&["tag", "--delete", "v2"]), &mut Closed).unwrap();
        assert!(!dir.join(".stemma/refs/tags/v2").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A repository in a new directory with one commit on `main`, and a way to run commands in it.
    fn branch_repository(tag: &str) -> (PathBuf, impl Fn(&[&str]) -> Cli) {
        let dir =
            std::env::temp_dir().join(format!("stemma-cli-unit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap().to_owned();
        let call = move |args: &[&str]| {
            let mut all = args.to_vec();
            all.extend(["-C", path.as_str(), "--actor", "human daniel"]);
            parse(&all)
        };
        let _ = run(call(&["init"]), &mut Vec::new()).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let _ = run(call(&["track", "a.txt"]), &mut Vec::new()).unwrap();
        let _ = run(
            call(&["commit", "-m", "first\nsecond line"]),
            &mut Vec::new(),
        )
        .unwrap();
        (dir, call)
    }

    fn output(call: &impl Fn(&[&str]) -> Cli, args: &[&str]) -> Result<String, CliError> {
        let mut out = Vec::new();
        let _ = run(call(args), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn branch_creates_lists_renames_and_deletes() {
        let (dir, call) = branch_repository("branch");
        let tip = tip_of_main(&dir);
        let short: String = tip.trim_start_matches("b3:").chars().take(12).collect();

        // Created at the tip of HEAD, without switching to it.
        let made = output(&call, &["branch", "topic"]).unwrap();
        assert_eq!(made, format!("Created branch topic at {tip}\n"));
        let list = output(&call, &["branch"]).unwrap();
        assert_eq!(
            list,
            format!("* main  {short} first\n  topic {short} first\n"),
            "sorted, `*` for the branch of HEAD, short ID, first line of the message"
        );
        let error = output(&call, &["branch", "topic"]).unwrap_err();
        assert!(matches!(error, CliError::Branch(_)), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(error.to_string().contains("exists already"), "{error}");

        // Renamed: HEAD follows its branch, and the output names the entry that undoes it.
        let renamed = output(&call, &["branch", "-m", "main", "trunk"]).unwrap();
        assert!(
            renamed.starts_with(&format!("Renamed branch main to trunk, at {tip}\n")),
            "{renamed}"
        );
        assert!(
            renamed.contains("To undo it: stemma op restore "),
            "{renamed}"
        );
        let list = output(&call, &["branch"]).unwrap();
        assert!(list.starts_with("  topic"), "{list}");
        assert!(list.contains(&format!("* trunk {short}")), "{list}");
        let error = output(&call, &["branch", "-m", "topic", "trunk"]).unwrap_err();
        assert!(error.to_string().contains("exists already"), "{error}");
        let error = output(&call, &["branch", "-m", "gone", "x"]).unwrap_err();
        assert!(matches!(error, CliError::NoSuchBranch(_)), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);

        // Deleted: never the branch of HEAD; the output names the tip and the entry that undoes it.
        let error = output(&call, &["branch", "-d", "trunk"]).unwrap_err();
        assert!(error.to_string().contains("branch of HEAD"), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        let deleted = output(&call, &["branch", "-d", "topic"]).unwrap();
        assert!(
            deleted.starts_with(&format!("Deleted branch topic, which was at {tip}\n")),
            "{deleted}"
        );
        let number: String = deleted
            .rsplit("op restore ")
            .next()
            .unwrap()
            .trim()
            .to_owned();
        let error = output(&call, &["branch", "-d", "topic"]).unwrap_err();
        assert!(matches!(error, CliError::NoSuchBranch(_)), "{error}");
        output(&call, &["op", "restore", &number]).unwrap();
        assert!(output(&call, &["branch"]).unwrap().contains("topic"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The ID that the file of the branch `main` holds.
    fn tip_of_main(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(".stemma/refs/heads/main"))
            .unwrap()
            .trim()
            .to_owned()
    }

    #[test]
    fn branch_lists_a_detached_head_first_and_creates_at_a_given_commit() {
        let (dir, call) = branch_repository("branch-detached");
        let tip = tip_of_main(&dir);
        let short: String = tip.trim_start_matches("b3:").chars().take(12).collect();
        // A branch at a commit that is given, which need not be the tip of HEAD.
        let made = output(&call, &["branch", "old", &tip]).unwrap();
        assert_eq!(made, format!("Created branch old at {tip}\n"));
        // An ID that is no commit is refused.
        let bogus = format!("b3:{}", "0".repeat(64));
        let error = output(&call, &["branch", "bogus", &bogus]).unwrap_err();
        assert!(matches!(error, CliError::BranchStart(_)), "{error}");
        assert!(error.to_string().contains("no commit"), "{error}");
        assert!(!dir.join(".stemma/refs/heads/bogus").exists());

        // Detach HEAD: the file names a commit, and the list starts with it.
        std::fs::write(dir.join(".stemma/HEAD"), format!("commit {tip}\n")).unwrap();
        let list = output(&call, &["branch"]).unwrap();
        assert!(
            list.starts_with(&format!("* (detached {short}) {short} first\n")),
            "{list}"
        );
        // A detached HEAD protects no branch, and a new branch starts at the commit of HEAD.
        output(&call, &["branch", "-d", "main"]).unwrap();
        output(&call, &["branch", "again"]).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branch_starts_at_a_remote_reference_a_tag_or_a_branch_as_switch_does() {
        let (dir, call) = branch_repository("branch-start");
        let first = tip_of_main(&dir);
        // The remote reference, as a fetch plants it, and a tag at the first commit; `main` moves
        // on, so that a start at HEAD would be told apart.
        let heads = dir.join(".stemma/refs/remotes/origin/heads");
        std::fs::create_dir_all(&heads).unwrap();
        let entry = format!("b3:{}", "e".repeat(64));
        std::fs::write(heads.join("feat"), format!("{first}\nentry {entry}\n")).unwrap();
        output(&call, &["tag", "v1"]).unwrap();
        std::fs::write(dir.join("a.txt"), "b").unwrap();
        let _ = run(call(&["commit", "-m", "later"]), &mut Vec::new()).unwrap();
        assert_ne!(tip_of_main(&dir), first);

        let made = output(&call, &["branch", "feat", "remotes/origin/heads/feat"]).unwrap();
        assert_eq!(made, format!("Created branch feat at {first}\n"));
        let file = std::fs::read_to_string(dir.join(".stemma/refs/heads/feat")).unwrap();
        assert_eq!(file.trim(), first);
        for (branch, start) in [("from-tag", "v1"), ("from-branch", "heads/feat")] {
            let made = output(&call, &["branch", branch, start]).unwrap();
            assert_eq!(
                made,
                format!("Created branch {branch} at {first}\n"),
                "{start}"
            );
        }

        // A remote reference that the clone does not hold is named, and nothing is made.
        let error = output(&call, &["branch", "gone", "remotes/origin/heads/gone"]).unwrap_err();
        assert!(matches!(error, CliError::BranchStart(_)), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(
            error
                .to_string()
                .contains("there is no remote reference `remotes/origin/heads/gone`"),
            "{error}"
        );
        // A missing branch or tag in the qualified form is named as well.
        for (start, says) in [
            ("heads/nowhere", "there is no branch `nowhere`"),
            ("tags/nowhere", "there is no tag `nowhere`"),
        ] {
            let error = output(&call, &["branch", "gone", start]).unwrap_err();
            assert!(matches!(error, CliError::BranchStart(_)), "{error}");
            assert!(error.to_string().contains(says), "{error}");
        }
        assert!(!dir.join(".stemma/refs/heads/gone").exists());
        // A taken name is reported before a start that leads nowhere.
        let error = output(&call, &["branch", "feat", "remotes/origin/heads/gone"]).unwrap_err();
        assert!(error.to_string().contains("exists already"), "{error}");
        // A name that is a branch and a tag is refused, as for `switch -c`, and nothing is made.
        output(&call, &["tag", "feat"]).unwrap();
        let error = output(&call, &["branch", "both", "feat"]).unwrap_err();
        assert!(matches!(error, CliError::BranchStart(_)), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(
            error.to_string().contains("is a branch and a tag"),
            "{error}"
        );
        assert!(!dir.join(".stemma/refs/heads/both").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branch_without_a_commit_to_start_from_says_so() {
        let dir =
            std::env::temp_dir().join(format!("stemma-cli-unit-branch-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap();
        let _ = run(
            parse(&["init", "-C", path, "--actor", "human daniel"]),
            &mut Vec::new(),
        )
        .unwrap();
        let error = run(
            parse(&["branch", "topic", "-C", path, "--actor", "human daniel"]),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(matches!(error, CliError::NoCommitToBranch), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        // Listing needs no actor, and an empty repository lists nothing.
        let mut listed = Vec::new();
        let list = run(parse(&["branch", "-C", path]), &mut listed);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = list.unwrap();
        assert!(listed.is_empty(), "{}", String::from_utf8_lossy(&listed));
    }

    #[test]
    fn branch_arguments_that_do_not_go_together_are_usage_errors() {
        let refused = |args: &[&str]| {
            Cli::try_parse_from(std::iter::once("stemma").chain(args.iter().copied()))
                .unwrap_err()
                .exit_code()
        };
        for args in [
            &["branch", "-d", "a", "-m", "b", "c"][..],
            &["branch", "x", "-d", "a"],
            &["branch", "x", "-m", "a", "b"],
            &["branch", "-m", "a", "b", "-m", "c", "d"],
            &["branch", "-m", "a"],
            &["branch", "-d"],
            &["branch", "bad name~"],
            &["branch", "x", "b3:not-an-id"],
            &["branch", "x", "remotes/origin/main"],
            &["branch", "x", "bad start~"],
        ] {
            assert_eq!(refused(args), 2, "{args:?}");
        }
    }

    #[test]
    fn a_branch_change_whose_result_cannot_be_written_is_code_3_and_a_closed_pipe_is_quiet() {
        let (dir, call) = branch_repository("branch-out");
        let made = run(call(&["branch", "a"]), &mut Full).unwrap_err();
        assert!(matches!(made, CliError::BranchOutput { .. }), "{made}");
        assert_eq!(made.exit_code(), ExitCode::from(3));
        assert!(dir.join(".stemma/refs/heads/a").is_file());
        let renamed = run(call(&["branch", "-m", "a", "b"]), &mut Full).unwrap_err();
        assert_eq!(renamed.exit_code(), ExitCode::from(3));
        assert!(dir.join(".stemma/refs/heads/b").is_file());
        assert!(!dir.join(".stemma/refs/heads/a").exists());
        let deleted = run(call(&["branch", "-d", "b"]), &mut Full).unwrap_err();
        assert_eq!(deleted.exit_code(), ExitCode::from(3));
        assert!(!dir.join(".stemma/refs/heads/b").exists());
        let _ = run(call(&["branch", "c"]), &mut Closed).unwrap();
        // Listing only reads: a failed write is code 1, and a closed pipe is quiet.
        let listed = run(call(&["branch"]), &mut Full).unwrap_err();
        assert!(matches!(listed, CliError::BranchWrite { .. }), "{listed}");
        assert_eq!(listed.exit_code(), ExitCode::FAILURE);
        let _ = run(call(&["branch"]), &mut Closed).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_closed_pipe_ends_the_list_quietly_and_another_write_error_fails() {
        let dir = std::env::temp_dir().join(format!("stemma-cli-unit-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap();
        let _ = run(
            parse(&["init", "-C", path, "--actor", "human daniel"]),
            &mut Vec::new(),
        )
        .unwrap();
        let closed = run(parse(&["op", "log", "-C", path]), &mut Closed);
        let full = run(parse(&["op", "log", "-C", path]), &mut Full);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(closed.is_ok(), "{closed:?}");
        let error = full.unwrap_err();
        assert!(matches!(error, CliError::Write { entry: 1, .. }), "{error}");
        assert_eq!(
            error.to_string(),
            "could not write entry 1 to standard output: disk full"
        );
    }

    #[test]
    fn a_write_error_names_the_entry_in_flight_and_not_the_first_or_the_oldest() {
        let dir = std::env::temp_dir().join(format!("stemma-cli-unit-num-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.to_str().unwrap();
        let _ = run(
            parse(&["init", "-C", path, "--actor", "human daniel"]),
            &mut Vec::new(),
        )
        .unwrap();
        for number in 2..=3 {
            let oplog = dir.join(".stemma/oplog");
            let before = std::fs::read(oplog.join(format!("{:012}", number - 1))).unwrap();
            let previous = oplog::Entry::parse(&before).unwrap().hash().unwrap();
            std::fs::write(
                oplog.join(format!("{number:012}")),
                format!(
                    "stemma-oplog 3\nnumber {number}\ntime 1700000000\nactor human daniel\n\
                     previous {previous}\noperation snapshot\nworking-copy - b3:{}\n",
                    "1".repeat(64)
                ),
            )
            .unwrap();
        }
        // The newest entry is written first, so a failing first write names entry 3, with or
        // without a limit; a failure of the second write names the entry that follows it.
        let first = run(parse(&["op", "log", "-C", path]), &mut Full).unwrap_err();
        let limited = run(parse(&["op", "log", "-n", "2", "-C", path]), &mut Full).unwrap_err();
        let second = run(parse(&["op", "log", "-C", path]), &mut FullAfterOne(false)).unwrap_err();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(first, CliError::Write { entry: 3, .. }), "{first}");
        assert!(
            matches!(limited, CliError::Write { entry: 3, .. }),
            "{limited}"
        );
        assert!(
            matches!(second, CliError::Write { entry: 2, .. }),
            "{second}"
        );
    }

    #[test]
    fn the_message_of_a_repository_that_is_not_durable_says_that_it_exists() {
        let error = CliError::Init(InitError::NotDurable {
            path: PathBuf::from("/x"),
            source: io::Error::other("disk"),
        });
        let message = error.to_string();
        assert!(
            message.contains("was created") && message.contains("disk"),
            "{message}"
        );
    }

    #[test]
    fn the_path_in_the_result_is_absolute() {
        assert!(absolute(Path::new("a/b")).is_absolute());
        // `/a/b` has no drive on Windows and would be completed, so the path comes from the system.
        let given = std::env::temp_dir().join("a").join("b");
        assert_eq!(absolute(&given), given);
    }

    #[test]
    fn an_anchor_reads_back_what_it_writes_and_nothing_else() {
        let hash = format!("b3:{}", "0a".repeat(32));
        let text = format!("12:{hash}");
        let anchor = Anchor::from_str(&text).unwrap();
        assert_eq!(anchor.to_string(), text);
        for other in [
            format!("012:{hash}"),
            format!("0:{hash}"),
            format!("+12:{hash}"),
            format!("12:{}", hash.to_uppercase()),
            format!("12 {hash}"),
            "12:".to_owned(),
        ] {
            assert!(Anchor::from_str(&other).is_err(), "{other}");
        }
    }

    #[test]
    fn a_temporary_file_that_an_interruption_leaves_is_named_with_the_advice() {
        let error = io::Error::from(io::ErrorKind::PermissionDenied);
        let path = Path::new("/w/d/.stemma-checkout-1-0-0123456789abcdef");
        let text = temp_left_message(path, &error);
        assert!(
            text.starts_with(
                "interrupted; the temporary file `/w/d/.stemma-checkout-1-0-0123456789abcdef` \
                 could not be removed ("
            ),
            "{text}"
        );
        assert!(
            text.ends_with("may hold an old file or a purged secret, so remove it"),
            "{text}"
        );
    }

    /// The working-copy commit of a new repository, and a commit with two parents that is built
    /// from it and not stored: enough to format.
    fn merge_commit(name: &str) -> (PathBuf, CommitId, Commit, CommitId, Commit) {
        use stemma_core::store::ObjectStore;
        let (dir, _) = repository_with_entry(name);
        let repository = Repository::open(&dir).unwrap();
        let first_id = repository.refs().working_copy().unwrap();
        let first = repository.objects().get_commit(&first_id).unwrap().unwrap();
        let second = first.rewrite(first.tree(), first.author().clone(), 7, "other");
        let merge = Commit::try_new(
            first.tree(),
            vec![first_id, second.id()],
            first.change(),
            Actor::human("daniel").unwrap(),
            1_700_000_000,
            "Merge \"x\"\r\nsecond\tline\n\n",
        )
        .unwrap();
        (dir, first_id, first, merge.id(), merge)
    }

    #[test]
    fn the_paths_of_a_secret_come_with_the_advice_to_exclude_them_or_not_at_all() {
        assert_eq!(secret_paths_text(STOPPED_AT, &[]), "");
        let text = secret_paths_text(
            STOPPED_AT,
            &["docs/a.md".to_owned(), "src/lib.rs".to_owned()],
        );
        assert!(text.contains("once the purge is finished"), "{text}");
        assert!(text.starts_with("The secret was at these paths;"), "{text}");
        assert!(text.contains("`.stemmaignore`"), "{text}");
        assert!(
            text.ends_with("    path docs/a.md\n    path src/lib.rs\n"),
            "{text}"
        );
    }

    #[test]
    fn a_purge_names_one_blob_or_all_of_its_blobs() {
        use stemma_core::object::Blob;
        let a = Blob::new("a").id();
        let b = Blob::new("b").id();
        assert_eq!(blobs_text(&[a]), format!("blob {a}"));
        assert_eq!(blobs_text(&[a, b]), format!("blobs {a}, {b}"));
    }

    #[test]
    fn a_follow_that_moved_a_pointer_ends_with_code_3_and_a_mismatch_with_code_1() {
        use stemma_core::repository::{ApplyPurgeError, FollowPurgeCheck, FollowPurgeError};
        let (dir, entry, old, rewritten) = {
            let (_, _, first, _, _) = merge_commit("follow-codes");
            let (dir, entry) = repository_with_entry("follow-codes");
            let old = Repository::open(&dir)
                .unwrap()
                .refs()
                .working_copy()
                .unwrap();
            let rewritten = first.rewrite(first.tree(), first.author().clone(), 9, "rewritten");
            (dir, entry, old, rewritten.id())
        };
        // The snapshot of the purge moved the working copy, then failed: nothing is purged and no
        // journal is written, but a pointer moved, as for `purge BLOB --apply`.
        let moved = FollowPurgeError::Apply {
            remote: stemma_core::remote::RemoteName::try_new("origin").unwrap(),
            error: Box::new(ApplyPurgeError::Snapshot(SnapshotError::Update(
                UpdateError::PartlyMoved {
                    entry: Box::new(entry),
                    source: RefError::Locked {
                        path: dir.clone(),
                        holder: stemma_core::refs::LockHolder::Unknown,
                    },
                },
            ))),
            paths: Vec::new(),
        };
        assert!(moved.made());
        assert_eq!(CliError::FollowPurge(moved).exit_code(), ExitCode::from(3));
        let mismatch = FollowPurgeError::Mismatch(Box::new(FollowPurgeCheck {
            old,
            rewritten,
            expected: None,
        }));
        assert!(
            mismatch.to_string().contains("make a new clone of the hub"),
            "{mismatch}"
        );
        assert_eq!(
            CliError::FollowPurge(mismatch).exit_code(),
            ExitCode::FAILURE,
            "nothing was written"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_follow_that_lacks_a_parent_below_a_tip_ends_with_code_5_and_names_a_new_clone() {
        use stemma_core::oplog::ReceivedPurge;
        use stemma_core::register::Identity;
        use stemma_core::repository::{FollowPurgeError, UnjudgedFollow};
        let (dir, first_id, first, merge_id, _) = merge_commit("follow-unjudged");
        let rewritten = first.rewrite(first.tree(), first.author().clone(), 9, "rewritten");
        let gap = FollowPurgeError::Unjudged(Box::new(UnjudgedFollow {
            remote: stemma_core::remote::RemoteName::try_new("origin").unwrap(),
            purge: ReceivedPurge {
                old: merge_id,
                new: rewritten.id(),
                actor: Identity::human("daniel").unwrap(),
            },
            missing: first_id,
            child: rewritten.id(),
        }));
        assert!(!gap.made());
        let message = gap.to_string();
        assert!(
            message.starts_with(&format!(
                "could not follow the purge of `main` on `origin` from {merge_id} to {} by human \
                 daniel, nothing was written: this clone lacks the commit {first_id}",
                rewritten.id()
            )),
            "{message}"
        );
        assert!(message.contains("make a new clone of the hub"), "{message}");
        // The store of the clone is damaged, as before this error had its own message.
        assert_eq!(CliError::FollowPurge(gap).exit_code(), ExitCode::from(5));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_commit_with_two_parents_lists_both_in_the_text_and_the_json() {
        let (dir, first_id, first, merge_id, merge) = merge_commit("log-two-parents");
        let second_id = merge.parents()[1];
        let text = log_text(merge_id, &AnyCommit::Commit(merge.clone()), false);
        assert!(
            text.contains(&format!("  parents  {first_id} {second_id}\n")),
            "{text}"
        );
        // The message: indented, the tab kept, the carriage return masked, no empty last line.
        assert!(
            text.ends_with("\n\n    Merge \"x\"\\u{d}\n    second\tline\n\n"),
            "{text:?}"
        );
        assert!(text.starts_with(&format!("o {merge_id}\n")), "{text}");

        let json = log_json(merge_id, &AnyCommit::Commit(merge.clone()), false);
        assert!(
            json.contains(&format!("\"parents\":[\"{first_id}\",\"{second_id}\"]")),
            "{json}"
        );
        assert!(json.contains("\"time\":1700000000,"), "{json}");
        assert!(
            json.contains(&format!("\"change\":\"{}\"", first.change())),
            "{json}"
        );
        assert!(
            json.ends_with(
                "\"message\":\"Merge \\\"x\\\"\\u000d\\u000a\
            second\\u0009line\\u000a\\u000a\",\"conflict\":null}\n"
            ),
            "{json}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_commit_with_an_open_conflict_is_marked_in_the_header_and_the_json() {
        use stemma_core::object::{Blob, Commit2, FileMode, Tree, TreeEntry};
        use stemma_core::store::ObjectStore;
        let (dir, first_id, first, _, _) = merge_commit("log-conflict");
        let repository = Repository::open(&dir).unwrap();
        let store = repository.objects();
        let trees = ["one", "base", "two"]
            .iter()
            .map(|text| {
                let blob = store.put_blob(&Blob::new(*text)).unwrap();
                let entry = TreeEntry::file("a.txt", FileMode::File, blob).unwrap();
                store
                    .put_tree(&Tree::try_new(vec![entry]).unwrap())
                    .unwrap()
            })
            .collect();
        let conflict = Commit2::try_new(
            trees,
            vec![first_id],
            first.change(),
            Actor::human("daniel").unwrap(),
            1_700_000_000,
            "",
        )
        .unwrap();
        let id = conflict.id();
        let commit = AnyCommit::Commit2(conflict);
        let text = log_text(id, &commit, false);
        assert!(
            text.starts_with(&format!("o {id} conflict (2 sides)\n")),
            "{text}"
        );
        let json = log_json(id, &commit, true);
        assert!(json.ends_with(",\"conflict\":{\"sides\":2}}\n"), "{json}");
        // A commit without a conflict has no mark and a null.
        let plain = AnyCommit::Commit(first);
        assert!(log_text(first_id, &plain, true).starts_with(&format!("@ {first_id}\n")));
        assert!(log_json(first_id, &plain, true).ends_with(",\"conflict\":null}\n"));
        assert_eq!(conflict_note(None, " conflict"), "");
        assert_eq!(
            conflict_note(Some(3), " with an open conflict"),
            " with an open conflict (3 sides)"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_message_leaves_the_header_and_one_blank_line() {
        let (dir, first_id, first, _, _) = merge_commit("log-empty-message");
        let text = log_text(first_id, &AnyCommit::Commit(first.clone()), true);
        assert!(text.starts_with(&format!("@ {first_id}\n")), "{text}");
        assert!(text.ends_with("Z\n\n"), "{text:?}");
        assert_eq!(text.matches("\n\n").count(), 1, "{text:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_mask_covers_controls_and_bidirectional_characters_and_keeps_the_rest() {
        let masked = mask_controls(
            "a\u{1b}[0m\u{7f}\u{85}\r\u{2028}\u{2029}\u{202e}\u{2066}\u{200f}\u{61c}b",
        );
        assert_eq!(
            masked,
            "a\\u{1b}[0m\\u{7f}\\u{85}\\u{d}\\u{2028}\\u{2029}\\u{202e}\\u{2066}\\u{200f}\\u{61c}b"
        );
        assert_eq!(
            mask_controls("Bär\ttab \u{200d} 日本"),
            "Bär\ttab \u{200d} 日本"
        );
    }

    #[test]
    fn a_closed_pipe_ends_log_without_an_error_and_another_write_error_is_code_1() {
        let (dir, _) = repository_with_entry("log-writers");
        let path = dir.to_str().unwrap();
        assert!(run(parse(&["log", "-C", path]), &mut Closed).is_ok());
        let error = run(parse(&["log", "-C", path]), &mut Full).unwrap_err();
        assert!(matches!(error, CliError::LogWrite { .. }), "{error}");
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(error.to_string().contains("disk full"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
