//! The tools of the server (ADR-035, decisions 1 to 3): their definitions, the parsing of their
//! arguments into a request of `stemma-api`, and their answers as an envelope (decision 6).
//!
//! Every call of a known tool goes through the writer of the call log (ADR-037, decision 2): a
//! call whose arguments do not match its tool writes its entry with code 2 and no argument, and
//! every other call writes its entry after the operation, before the answer.

use std::cell::Cell;
use std::ffi::OsString;
use std::fmt::Display;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Map, Value};
use stemma_api::anchor::Anchor;
use stemma_api::calls::{act_arguments, Arguments, Failed, Recorded};
use stemma_api::check::CheckRecordRequest;
use stemma_api::commit::{self, CommitRequest};
use stemma_api::error::LimitMet;
use stemma_api::lease::{self, LeaseShowRequest};
use stemma_api::list::{bound as bound_list, Bounded, Keep};
use stemma_api::log::{self, Log, LogRequest};
use stemma_api::network::FetchRequest;
use stemma_api::op_log::{self, OpLog, OpLogRequest};
use stemma_api::pr::{PrActRequest, PrMergeRequest, PrOpenRequest, Submitting};
use stemma_api::push::{self, PushRequest};
use stemma_api::statements::{self, PrShowRequest, PrShown, PrSubmitRequest};
use stemma_api::status::{self, StatusRequest};
use stemma_api::switch::{self as switching, MergeRequest, RebaseRequest, SwitchRequest};
use stemma_api::track::{self, DiffRequest, TrackRequest};
use stemma_api::verify::{self, VerifyRequest};
use stemma_api::{branch, check, network, pr, tag, worktree, Answer, Error, TakenOver};
use stemma_core::object::ObjectId;
use stemma_core::oplog::CheckResult;
use stemma_core::refs::BranchName;
use stemma_core::remote::RemoteName;
use stemma_core::repository::{
    Changes, Comparison, Diff, Merged, Rebased, Revision, SwitchTarget, Switched, TrackError,
    Tracking,
};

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
     damage, do not retry; 6 a lock is held or a limit is reached, retry later, but report at \
     once on `locked` with `retry` false), `result` the \
     object of `--json`, `message` what the command line writes to its error stream, and \
     `limit`, with code 6 only, the limit that was reached and `retry_after` in seconds. A \
     failure that has a cause carries `cause` as well, never inside `result`: its `kind` and the \
     fields of that kind; for a kind you do not know, act on `code`.";

/// The next step for each kind of cause that a tool can meet (ADR-039, decision 8):
/// recommendations, not rules of the core. [`Tool::cause_steps`] names those of a tool.
const LOCKED_STEP: &str = "`locked`: with `retry` true, another call holds the lock: call \
     again after a short wait, a few times; then report. With `retry` false, stemma cannot tell \
     that waiting releases it (a lock of another host, a lock file of another form, a guard that \
     could not be taken): report to your human at once, do not call again; the holder may still \
     run, so the human checks it before removing the file.";
const STALE_STEP: &str = "`stale`: a reference moved between the read and the swap; for the \
     reference `working-copy`, another call saved the working copy first: call again; for a \
     branch, read it with `log`, and either rebase your work onto it with `rebase` or start a \
     branch of your own with `branch_create` and `switch`; report to your human if no tool of \
     yours can.";
/// `stale` for a read: the same step without the names of the write tools, which a server with
/// `--read-only` does not offer.
const STALE_READ_STEP: &str = "`stale`: a reference moved between the read and the swap; for \
     the reference `working-copy`, another call saved the working copy first: call again; for a \
     branch, read it with `log` and rebase your work onto it or start a branch of your own, and \
     report to your human if no tool of yours can.";
/// `stale` for `branch_create`: the branch was created by another call between the read and
/// the swap, so the name is taken.
const STALE_CREATE_STEP: &str = "`stale`: another call created a branch of this name first; \
     read it with `branch_list` and choose another name, or report to your human.";
/// `stale` for `switch` with `create`: as for `branch_create`, the new branch may be taken.
const STALE_SWITCH_CREATE_STEP: &str = "With `create`, `stale` on the new branch means that \
     another call created a branch of this name first: choose another name.";
const NOT_OWNER_STEP: &str = "`not-owner`: stop and report to your human; never take over.";
const CHECKED_OUT_STEP: &str = "`checked-out`: another worktree has the branch checked out; \
     create a branch of your own with `branch_create` and switch to it, or report to your human.";

/// `no-lease`, for `pr_open`.
const STEP_NO_LEASE: &str = "`no-lease`: you hold no valid lease of the branch: report to your \
     human, who takes the lease or opens the pull request; a branch of your own does not help, as \
     it has no lease either.";
/// `gate-conflict`, for `pr_merge`.
const STEP_GATE_CONFLICT: &str = "`gate-conflict`: another change merged first, and the merge \
     onto `main` is not clean: rebase your branch onto `main` and resolve the conflict; then, \
     while you hold a valid lease (`lease_show`), close this pull request (`pr_close`) and open a \
     new one for the new head (`pr_open`); without a lease, report to your human, as a closed \
     pull request cannot be opened again.";
/// `not-checked`, for `pr_merge`.
const STEP_NOT_CHECKED: &str = "`not-checked`: another change merged first, and the checks no \
     longer count for the new tip: ask an actor that is independent of the change, or your \
     human, for the checks on it, and call `pr_merge` again once they are recorded; a check that \
     you record yourself does not count at the levels 2 and 3.";
/// `pull-moved`, for `pr_merge`.
const STEP_PULL_MOVED: &str = "`pull-moved`: the branch moved after the opening: as for \
     `gate-conflict`, close and open again while you hold a valid lease, and report otherwise.";
/// `gate-contended`, for `pr_merge`.
const STEP_GATE_CONTENDED: &str =
    "`gate-contended`: too many changes merged at once: call `pr_merge` again later.";
/// `stale` with `remote`, for `push`.
const STEP_STALE_REMOTE: &str = "`stale` with `remote`: the hub has a newer state of the \
     reference: call `fetch`, rebase onto the fetched branch, and push again.";
/// `stale` with `remote`, for `pr_merge`, which fetches and tries again itself.
const STEP_STALE_MERGE: &str = "`stale` with `remote`: `main` on the hub kept moving while the \
     merge tried again: call `pr_merge` again later; do not push your branch, which would give \
     the pull request a new head.";
/// `lease-held` with `remote`, for `push`.
const STEP_LEASE_HELD_REMOTE: &str = "`lease-held` with `remote`: another actor writes the \
     branch on the hub: do not wait and do not take over; create a branch of your own from the \
     tip and move your work there, or report to your human.";

/// What the description of a tool that makes a statement says about a failure after its entry
/// (ADR-035, decision 2; ADR-038, decision 8).
const STATEMENT_STEPS: &str = "The statement is written into the clone, and counts there, \
     before it is sent to the hub: after code 3, or code 6 with `retry_tool` in `limit`, do not \
     call this tool again, which would make a second statement; call `pr_submit` for the pull \
     request once the hub can be reached (after `retry_after`), which sends what the hub did not \
     take.";

/// [`STATEMENT_STEPS`] for `check_record`: a check belongs to no pull request, and only
/// `pr_submit` of a pull request whose head is the commit sends it (ADR-038, decision 8).
const CHECK_STEPS: &str = "The check is written into the clone, and counts there, before it \
     is sent to the hub: after code 3, or code 6 with `retry_tool` in `limit`, do not call this \
     tool again, which would make a second check; call `pr_submit` for a pull request whose \
     head is this commit, if one exists, once the hub can be reached (after `retry_after`); only \
     such a call sends the check.";

/// A tool of the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// `log`: the history of the working copy.
    Log,
    /// `op_log`: the newest entries of the operation log.
    OpLog,
    /// `op_verify`: the local checks of the operation log.
    OpVerify,
    /// `branch_list`: the branches.
    BranchList,
    /// `tag_list`: the tags.
    TagList,
    /// `worktree_list`: the worktrees.
    WorktreeList,
    /// `remote_list`: the remotes.
    RemoteList,
    /// `lease_show`: the lease of a branch.
    LeaseShow,
    /// `pr_list`: the pull requests.
    PrList,
    /// `pr_show`: a pull request and its statements.
    PrShow,
    /// `check_list`: the results of the checks.
    CheckList,
    /// `diff_commits`: the changes between two commits.
    DiffCommits,
    /// `status`: saves the tracked files and reports the changes.
    Status,
    /// `diff_working_copy`: saves the tracked files and shows their changes.
    DiffWorkingCopy,
    /// `track`: tracks files.
    Track,
    /// `commit`: records the working copy as a commit.
    Commit,
    /// `switch`: changes the branch, makes a branch and changes to it, or detaches HEAD.
    Switch,
    /// `branch_create`: creates a branch without switching to it.
    BranchCreate,
    /// `merge`: merges a branch into the branch of HEAD.
    Merge,
    /// `rebase`: replays the commits of the current branch on a target.
    Rebase,
    /// `pr_open`: opens a pull request.
    PrOpen,
    /// `pr_approve`: approves the head of a pull request.
    PrApprove,
    /// `pr_close`: ends a pull request without a merge.
    PrClose,
    /// `pr_merge`: merges a pull request through the gate.
    PrMerge,
    /// `pr_submit`: sends the statements of a pull request to its hub.
    PrSubmit,
    /// `check_record`: records the result of a check run.
    CheckRecord,
    /// `fetch`: brings the state of a hub.
    Fetch,
    /// `push`: moves references on a hub.
    Push,
}

impl Tool {
    /// Every tool, in the order of the list: the groups of ADR-035, decision 3.
    pub const ALL: [Self; 28] = [
        Self::Log,
        Self::OpLog,
        Self::OpVerify,
        Self::BranchList,
        Self::TagList,
        Self::WorktreeList,
        Self::RemoteList,
        Self::LeaseShow,
        Self::PrList,
        Self::PrShow,
        Self::CheckList,
        Self::DiffCommits,
        Self::Status,
        Self::DiffWorkingCopy,
        Self::Track,
        Self::Commit,
        Self::Switch,
        Self::BranchCreate,
        Self::Merge,
        Self::Rebase,
        Self::PrOpen,
        Self::PrApprove,
        Self::PrClose,
        Self::PrMerge,
        Self::PrSubmit,
        Self::CheckRecord,
        Self::Fetch,
        Self::Push,
    ];

    /// The name of the tool: the command in snake case (ADR-035, decision 1).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::OpLog => "op_log",
            Self::OpVerify => "op_verify",
            Self::BranchList => "branch_list",
            Self::TagList => "tag_list",
            Self::WorktreeList => "worktree_list",
            Self::RemoteList => "remote_list",
            Self::LeaseShow => "lease_show",
            Self::PrList => "pr_list",
            Self::PrShow => "pr_show",
            Self::CheckList => "check_list",
            Self::DiffCommits => "diff_commits",
            Self::Status => "status",
            Self::DiffWorkingCopy => "diff_working_copy",
            Self::Track => "track",
            Self::Commit => "commit",
            Self::Switch => "switch",
            Self::BranchCreate => "branch_create",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::PrOpen => "pr_open",
            Self::PrApprove => "pr_approve",
            Self::PrClose => "pr_close",
            Self::PrMerge => "pr_merge",
            Self::PrSubmit => "pr_submit",
            Self::CheckRecord => "check_record",
            Self::Fetch => "fetch",
            Self::Push => "push",
        }
    }

    /// The operation of the layer, as the line `operation` of the call log names it.
    fn operation(self) -> &'static str {
        match self {
            Self::Log => LogCall::OPERATION,
            Self::OpLog => OpLogCall::OPERATION,
            Self::OpVerify => VerifyRequest::OPERATION,
            Self::BranchList => BranchListCall::OPERATION,
            Self::TagList => TagListCall::OPERATION,
            Self::WorktreeList => WorktreeListCall::OPERATION,
            Self::RemoteList => RemoteListCall::OPERATION,
            Self::LeaseShow => LeaseShowRequest::OPERATION,
            Self::PrList => PrListCall::OPERATION,
            Self::PrShow => PrShowRequest::OPERATION,
            Self::CheckList => CheckListCall::OPERATION,
            Self::DiffCommits => DiffCommitsCall::OPERATION,
            Self::Status => StatusRequest::OPERATION,
            Self::DiffWorkingCopy => DiffWorkingCopyCall::OPERATION,
            Self::Track => TrackRequest::OPERATION,
            Self::Commit => CommitRequest::OPERATION,
            Self::Switch => SwitchRequest::OPERATION,
            Self::BranchCreate => branch::BranchRequest::OPERATION,
            Self::Merge => MergeRequest::OPERATION,
            Self::Rebase => RebaseRequest::OPERATION,
            Self::PrOpen => PrOpenRequest::OPERATION,
            Self::PrApprove => PrApproveCall::OPERATION,
            Self::PrClose => PrCloseCall::OPERATION,
            Self::PrMerge => PrMergeRequest::OPERATION,
            Self::PrSubmit => PrSubmitRequest::OPERATION,
            Self::CheckRecord => CheckRecordRequest::OPERATION,
            Self::Fetch => FetchRequest::OPERATION,
            Self::Push => PushRequest::OPERATION,
        }
    }

    /// `readOnlyHint`: whether the tool changes nothing. `status` and `diff_working_copy` take a
    /// snapshot, so they are not read-only (ADR-035, decision 3); `diff_commits` compares two
    /// commits and takes none. The match names every tool, so that a new one is not offered by
    /// `--read-only` by default.
    #[must_use]
    pub fn read_only(self) -> bool {
        match self {
            Self::Log
            | Self::OpLog
            | Self::OpVerify
            | Self::BranchList
            | Self::TagList
            | Self::WorktreeList
            | Self::RemoteList
            | Self::LeaseShow
            | Self::PrList
            | Self::PrShow
            | Self::CheckList
            | Self::DiffCommits => true,
            Self::Status
            | Self::DiffWorkingCopy
            | Self::Track
            | Self::Commit
            | Self::Switch
            | Self::BranchCreate
            | Self::Merge
            | Self::Rebase
            | Self::PrOpen
            | Self::PrApprove
            | Self::PrClose
            | Self::PrMerge
            | Self::PrSubmit
            | Self::CheckRecord
            | Self::Fetch
            | Self::Push => false,
        }
    }

    /// Whether the result is a list, bounded by `limit`, with `truncated` (decision 8).
    fn is_list(self) -> bool {
        matches!(
            self,
            Self::Log
                | Self::OpLog
                | Self::BranchList
                | Self::TagList
                | Self::WorktreeList
                | Self::RemoteList
                | Self::PrList
                | Self::CheckList
        )
    }

    /// `openWorldHint`: whether the tool may speak to a hub (ADR-035, decision 3).
    fn open_world(self) -> bool {
        matches!(
            self,
            Self::PrShow
                | Self::PrOpen
                | Self::PrApprove
                | Self::PrClose
                | Self::PrMerge
                | Self::PrSubmit
                | Self::CheckRecord
                | Self::Fetch
                | Self::Push
        )
    }

    /// Whether every call of the tool signs with the key of the server, so that a server started
    /// without `--key` does not offer it: `push` (ADR-035, decision 2). `pr_merge` and `fetch`
    /// use the key for a hub or a sign-in only, and stay offered.
    #[must_use]
    pub fn needs_key(self) -> bool {
        matches!(self, Self::Push)
    }

    /// `destructiveHint` of a tool that is not read-only: `push` may move a branch on the hub to
    /// a commit that does not descend from the old one, and `pr_close` ends a pull request for
    /// good (ADR-035, decision 3). Every other tool removes nothing.
    fn destructive(self) -> bool {
        matches!(self, Self::Push | Self::PrClose)
    }

    /// Whether the tool makes a statement that goes to a hub after its entry, so that `pr_submit`
    /// sends it when the hub did not take it (ADR-038, decision 8).
    fn makes_statement(self) -> bool {
        matches!(
            self,
            Self::PrOpen | Self::PrApprove | Self::PrClose | Self::CheckRecord
        )
    }

    fn title(self) -> &'static str {
        match self {
            Self::Log => "History",
            Self::OpLog => "Operation log",
            Self::OpVerify => "Verify the operation log",
            Self::BranchList => "Branches",
            Self::TagList => "Tags",
            Self::WorktreeList => "Worktrees",
            Self::RemoteList => "Remotes",
            Self::LeaseShow => "Lease of a branch",
            Self::PrList => "Pull requests",
            Self::PrShow => "Show a pull request",
            Self::CheckList => "Check results",
            Self::DiffCommits => "Diff of two commits",
            Self::Status => "Status of the working copy",
            Self::DiffWorkingCopy => "Diff of the working copy",
            Self::Track => "Track files",
            Self::Commit => "Commit",
            Self::Switch => "Switch",
            Self::BranchCreate => "Create a branch",
            Self::Merge => "Merge a branch",
            Self::Rebase => "Rebase",
            Self::PrOpen => "Open a pull request",
            Self::PrApprove => "Approve a pull request",
            Self::PrClose => "Close a pull request",
            Self::PrMerge => "Merge a pull request",
            Self::PrSubmit => "Submit the statements of a pull request",
            Self::CheckRecord => "Record a check result",
            Self::Fetch => "Fetch from a remote",
            Self::Push => "Push to a remote",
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
            Self::OpVerify => {
                "Checks the hash chain of the operation log, the proofs of its entries against \
                 the actor register, and the signed statements, as `stemma op verify --json`. \
                 With `anchor`, `<number>:<hash>` as an earlier call printed it, the entry with \
                 that number must still have that hash. `anchor` in the result is the anchor of \
                 the newest entry, to keep outside the repository. A check that fails is a \
                 failure with its code."
            }
            Self::BranchList => {
                "The branches by name, a detached HEAD first, as `stemma branch --json`. `limit` \
                 bounds the list (default 50, at most 500) to the first ones by name, and \
                 `truncated` says whether more exist."
            }
            Self::TagList => {
                "The tags and their commits by name, as `stemma tag --json`. `limit` bounds the \
                 list (default 50, at most 500) to the first ones by name, and `truncated` says \
                 whether more exist."
            }
            Self::WorktreeList => {
                "The worktrees, the main one first, with their directories, branches, and \
                 owners, as `stemma worktree list --json`. `limit` bounds the list (default 50, \
                 at most 500), and `truncated` says whether more exist."
            }
            Self::RemoteList => {
                "The remotes by name, with their addresses and the pinned keys of their hubs, as \
                 `stemma remote list --json`. `limit` bounds the list (default 50, at most 500) \
                 to the first ones by name, and `truncated` says whether more exist."
            }
            Self::LeaseShow => {
                "Who holds the lease of `branch`, and until when, as `stemma lease show --json`."
            }
            Self::PrList => {
                "The pull requests of this clone in the order of their openings, with the \
                 approvals that count for the head of each open one, as `stemma pr list --json`; \
                 a recount that fails leaves the numbers `null`, names the failure in \
                 `approvals.error`, and adds a line to `message`. `limit` bounds the list \
                 (default 50, at most 500) to the newest ones, still in their order, and \
                 `truncated` says whether older ones exist."
            }
            Self::CheckList => {
                "The results of the checks in the order of their entries, as `stemma check list \
                 --json`. `limit` bounds the list (default 50, at most 500) to the newest ones, \
                 still in their order, and `truncated` says whether older ones exist."
            }
            Self::DiffCommits => {
                "The changes between two commits, with their hunks and lines, as `stemma diff \
                 --json` with two commits. `commits` are the IDs of the old and the new commit, \
                 `paths` the files and directories that the diff is limited to, relative to the \
                 root of the repository, as the paths of the answer are. It takes no snapshot and writes nothing. The answer holds every \
                 line of every hunk without a bound, so narrow a large diff with `paths`."
            }
            Self::Status => {
                "Saves the tracked files of the working copy as a snapshot and reports the \
                 conflicts, the changes, the untracked files, and the leftovers, as `stemma \
                 status --json`."
            }
            Self::DiffWorkingCopy => {
                "Saves the tracked files of the working copy as a snapshot and shows their \
                 changes, with their hunks and lines, as `stemma diff --json`. Without \
                 `commits`, the working copy is compared with its parent; with one commit ID in \
                 `commits`, that commit is compared with the working copy. `paths` are the files \
                 and directories that the diff is limited to, relative to the root of the \
                 repository, as the paths of the answer are. `entry` in the result is the entry of \
                 the snapshot, or `null` if the working copy had no unsaved change. The answer \
                 holds every line of every hunk without a bound, so narrow a large diff with \
                 `paths`."
            }
            Self::Track => {
                "Tracks the files and directories of `paths`, relative to the root of the \
                 repository, and saves them with the tracked files as a snapshot, as `stemma \
                 track --json`; a directory stands for the files below it. `added` in the result \
                 lists the files that were not tracked before."
            }
            Self::Commit => {
                "Records the working copy as a commit on the current branch with `message`, as \
                 `stemma commit --json`. A change since the last call is part of the commit."
            }
            Self::Switch => {
                "Saves the working copy, then changes to the branch `name`, as `stemma switch \
                 --json`; the changes of the working copy are carried to the target. With \
                 `create`, it makes the branch `name` at `start` (by default the commit that HEAD \
                 leads to) and changes to it; with `detach`, `name` is a branch, a tag \
                 (`tags/NAME`), a remote reference, or a commit ID, and HEAD is detached at it. A \
                 carried change that conflicts is no failure: the code is 0, and `conflicts` \
                 lists the paths with their sides, as `status` does; resolve them by writing the \
                 files and calling `commit` or `status`. `entry` is the entry of the switch."
            }
            Self::BranchCreate => {
                "Creates the branch `name` at `start` without switching to it, as `stemma branch \
                 NAME --json`. `start` is a branch, a tag (`tags/NAME`), a remote reference, or a \
                 commit ID; by default the commit that HEAD leads to."
            }
            Self::Merge => {
                "Saves the working copy, then merges the branch `branch` into the branch that \
                 HEAD names, as `stemma merge --json`: a fast-forward, no merge if it is merged \
                 already, or a merge commit with `message` (by default the core writes one). A \
                 conflict is no failure: the code is 0, the merge commit records it, and \
                 `conflicts` lists the paths with their sides, as `status` does; resolve them by \
                 writing the files and calling `commit`. `entry` is the entry of the merge. A \
                 merge that was made and could not be flushed is code 3 with its object; do not \
                 repeat it."
            }
            Self::Rebase => {
                "Saves the working copy, then replays the commits of the current branch on \
                 `target`, a branch, a tag (`tags/NAME`), a remote reference, or a commit ID, as \
                 `stemma rebase --json`. A conflict is no failure: the code is 0, `replayed` \
                 names the conflicts of each new commit, and `conflicts` those of the working \
                 copy with their sides, as `status` does; resolve them by writing the files and \
                 calling `commit` or `status`. The change IDs stay. `entry` is the entry of the \
                 rebase."
            }
            Self::PrShow => {
                "A pull request of this clone and its statements, as `stemma pr show --json`. \
                 `pull` is its number in this clone or a prefix of the hash of its opening. With \
                 `remote`, the hub of that remote is read as well, with the key of the server; \
                 nothing is written."
            }
            Self::PrOpen => {
                "Opens a pull request that would merge `branch` into `main`, as `stemma pr open \
                 --json`, signed with the key of the server. Its tip at this moment is the head; \
                 a later commit needs a new pull request. With `remote`, the opening is made for \
                 the hub of that remote and sent to it at once."
            }
            Self::PrApprove => {
                "Approves the head of the open pull request `pull`, as `stemma pr approve \
                 --json`, signed with the key of the server. A pull request of a hub is approved \
                 for that hub, and its statements are sent to it."
            }
            Self::PrClose => {
                "Ends the open pull request `pull` without a merge, as `stemma pr close --json`, \
                 signed with the key of the server. A closed pull request cannot be opened \
                 again: the next one needs a new head. A pull request of a hub is closed there \
                 as well."
            }
            Self::PrMerge => {
                "Merges the open pull request `pull` into `main` through the merge gate, at the \
                 strictest level 3 for a pull request of this clone, and brings the worktree \
                 that has `main` checked out along, as `stemma pr merge --json`. A pull request \
                 of a hub lands on `main` of that hub first, signed with the key of the server."
            }
            Self::PrSubmit => {
                "Sends every statement of the pull request `pull` to its hub, as `stemma pr \
                 submit --json`: the call after a tool that made a statement and could not send \
                 it. It writes nothing into the clone; a hub that refuses a statement is a \
                 failure, with its answer in `statements`."
            }
            Self::CheckRecord => {
                "Records the result of a check run, `pass` or `fail`, for `commit`, as `stemma \
                 check record --json`, signed with the key of the server. `base` is the tip of \
                 `main` that the commit was merged onto for the run. A check that you record for \
                 your own change does not count at the levels 2 and 3 of the gate."
            }
            Self::Fetch => {
                "Brings the state of the hub of `remote`: moves its remote references \
                 (`remotes/<remote>/...`) with one entry, as `stemma fetch --json`. No local \
                 branch moves."
            }
            Self::Push => {
                "Moves the `references` on the hub of `remote` to their values in this clone, as \
                 `stemma push --json`, with a ref update signed with the key of the server. It \
                 may move a branch on the hub to a commit that does not descend from the old \
                 one. A reference is `heads/NAME`, `tags/NAME`, or a NAME that only a branch or \
                 only a tag has."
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
        let pull = json!({
            "type": "string",
            "description": "The number of the pull request in this clone, or a prefix of the hash \
                            of its opening.",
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
            Self::OpLog
            | Self::BranchList
            | Self::TagList
            | Self::WorktreeList
            | Self::RemoteList
            | Self::PrList
            | Self::CheckList => json!({ "limit": limit }),
            Self::OpVerify => json!({
                "anchor": {
                    "type": "string",
                    "description": "An anchor that an earlier call printed, `<number>:<hash>`.",
                },
            }),
            Self::LeaseShow => json!({
                "branch": { "type": "string", "description": "The branch." },
            }),
            Self::DiffCommits => json!({
                "commits": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 2,
                    "maxItems": 2,
                    "description": "The IDs of the old and the new commit, `b3:` and 64 \
                                    hexadecimal digits each.",
                },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The files and directories to show; every file that \
                                    differs without it.",
                },
            }),
            Self::Status => json!({}),
            Self::DiffWorkingCopy => json!({
                "commits": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": 1,
                    "description": "Empty or absent to compare the working copy with its \
                                    parent; the ID of one commit, `b3:` and 64 hexadecimal \
                                    digits, to compare that commit with the working copy.",
                },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The files and directories to show; every file that \
                                    differs without it.",
                },
            }),
            Self::Track => json!({
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "description": "The files and directories to track, relative to the root \
                                    of the repository.",
                },
            }),
            Self::Commit => json!({
                "message": { "type": "string", "description": "The message of the commit." },
            }),
            Self::Switch => json!({
                "name": {
                    "type": "string",
                    "description": "The branch to change to; with `create` the name of the new \
                                    branch; with `detach` the revision to detach HEAD at.",
                },
                "create": {
                    "type": "boolean",
                    "default": false,
                    "description": "Make the branch `name` and change to it.",
                },
                "start": {
                    "type": "string",
                    "description": "With `create`: where the new branch starts.",
                },
                "detach": {
                    "type": "boolean",
                    "default": false,
                    "description": "Detach HEAD at `name` instead of changing to a branch.",
                },
            }),
            Self::BranchCreate => json!({
                "name": { "type": "string", "description": "The name of the new branch." },
                "start": {
                    "type": "string",
                    "description": "Where the branch starts; by default the commit that HEAD \
                                    leads to.",
                },
            }),
            Self::Merge => json!({
                "branch": {
                    "type": "string",
                    "description": "The branch to merge into the branch that HEAD names.",
                },
                "message": {
                    "type": "string",
                    "description": "The message of a merge commit; a fast-forward makes none.",
                },
            }),
            Self::Rebase => json!({
                "target": {
                    "type": "string",
                    "description": "The branch, the tag, the remote reference, or the commit to \
                                    replay the current branch on.",
                },
            }),
            Self::PrShow => json!({
                "pull": pull.clone(),
                "remote": {
                    "type": "string",
                    "description": "The remote whose hub is read as well.",
                },
            }),
            Self::PrOpen => json!({
                "branch": {
                    "type": "string",
                    "description": "The branch to merge; its tip at this moment is the head.",
                },
                "reviewers": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The reviewers, as actor lines of the register.",
                },
                "repairs": {
                    "type": "string",
                    "description": "A commit that the pull request repairs: a commit ID, a \
                                    branch, a tag, or a remote reference.",
                },
                "remote": {
                    "type": "string",
                    "description": "The remote whose hub the pull request is opened for.",
                },
            }),
            Self::PrApprove | Self::PrClose | Self::PrSubmit => json!({
                "pull": pull.clone(),
                "remote": {
                    "type": "string",
                    "description": "The remote of the hub, to pick among the remotes that have \
                                    the repository that the opening names.",
                },
            }),
            Self::PrMerge => json!({
                "pull": pull.clone(),
                "remote": {
                    "type": "string",
                    "description": "The remote whose hub a pull request of a hub lands on, to \
                                    pick among the remotes that have its repository.",
                },
            }),
            Self::CheckRecord => json!({
                "commit": {
                    "type": "string",
                    "description": "The commit that was tested: a commit ID, a branch, a tag, or \
                                    a remote reference.",
                },
                "result": {
                    "type": "string",
                    "enum": ["pass", "fail"],
                    "description": "The result of the run.",
                },
                "base": {
                    "type": "string",
                    "description": "The tip of `main` that the commit was merged onto for the \
                                    run; without it, the commit was tested as it is.",
                },
                "remote": {
                    "type": "string",
                    "description": "The remote whose hub the result is recorded for.",
                },
            }),
            Self::Fetch => json!({
                "remote": { "type": "string", "description": "The remote." },
            }),
            Self::Push => json!({
                "remote": { "type": "string", "description": "The remote." },
                "references": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "description": "The references to push at their values in this clone: \
                                    `heads/NAME`, `tags/NAME`, or a NAME that only a branch or \
                                    only a tag has.",
                },
            }),
        };
        let required: &[&str] = match self {
            Self::Commit => &["message"],
            Self::Track => &["paths"],
            Self::Switch | Self::BranchCreate => &["name"],
            Self::Merge => &["branch"],
            Self::Rebase => &["target"],
            Self::PrShow | Self::PrApprove | Self::PrClose | Self::PrMerge | Self::PrSubmit => {
                &["pull"]
            }
            Self::PrOpen => &["branch"],
            Self::CheckRecord => &["commit", "result"],
            Self::Fetch => &["remote"],
            Self::Push => &["remote", "references"],
            Self::LeaseShow => &["branch"],
            Self::DiffCommits => &["commits"],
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
        let list = |fields: &[&str]| json!({ "type": "array", "items": object(fields) });
        match self {
            Self::Log => list(&[
                "schema",
                "commit",
                "working_copy",
                "parents",
                "change",
                "author",
                "time",
                "message",
                "conflict",
            ]),
            Self::OpLog => list(&["schema", "number", "kind", "time", "actor"]),
            Self::OpVerify => object(&[
                "schema",
                "entries",
                "chain_start",
                "checked",
                "proofs",
                "statements",
                "anchor",
            ]),
            Self::BranchList => list(&["schema", "branch", "current", "commit", "message"]),
            Self::TagList => list(&["schema", "tag", "commit"]),
            Self::WorktreeList => {
                list(&["schema", "worktree", "path", "branch", "detached", "owner"])
            }
            Self::RemoteList => list(&[
                "schema",
                "remote",
                "address",
                "repository",
                "fingerprint",
                "ca_file",
                "sign_in",
            ]),
            Self::LeaseShow => object(&[
                "schema", "branch", "holder", "acquired", "expires", "expired",
            ]),
            Self::PrList => list(&[
                "schema",
                "pull",
                "id",
                "branch",
                "head",
                "state",
                "opener",
                "repository",
                "approvals",
            ]),
            Self::CheckList => list(&[
                "schema", "number", "time", "result", "commit", "base", "writer", "stand_in",
            ]),
            Self::DiffCommits => object(&["schema", "old", "new", "entry", "differs", "files"]),
            Self::Status => object(&[
                "schema",
                "clean",
                "conflicts",
                "changes",
                "untracked",
                "leftovers",
            ]),
            Self::DiffWorkingCopy => object(&["schema", "old", "new", "entry", "differs", "files"]),
            Self::Track => object(&["schema", "added"]),
            Self::Commit => object(&["schema", "commit", "branch", "resumed"]),
            Self::Switch => object(&[
                "schema",
                "already_on",
                "branch",
                "commit",
                "working_copy",
                "snapshot",
                "entry",
                "changes",
                "conflicts",
            ]),
            Self::BranchCreate => object(&["schema", "branch", "commit"]),
            Self::Merge => object(&[
                "schema",
                "up_to_date",
                "branch",
                "kind",
                "commit",
                "working_copy",
                "snapshot",
                "entry",
                "conflicts",
            ]),
            Self::Rebase => object(&[
                "schema",
                "up_to_date",
                "branch",
                "old_tip",
                "new_tip",
                "working_copy",
                "snapshot",
                "entry",
                "replayed",
                "conflicts",
            ]),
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
            Self::PrOpen => object(&[
                "schema",
                "pull",
                "branch",
                "entry",
                "statement",
                "submission",
            ]),
            Self::PrApprove | Self::PrClose => object(&[
                "schema",
                "pull",
                "id",
                "branch",
                "head",
                "entry",
                "statement",
                "submission",
            ]),
            Self::PrMerge => object(&[
                "schema",
                "pull",
                "entry",
                "commit",
                "tip",
                "repaired",
                "attempts",
                "remote",
                "record_entry",
                "main_followed",
                "anchor",
                "followed",
            ]),
            Self::PrSubmit => object(&["schema", "pull", "id", "remote", "complete", "statements"]),
            Self::CheckRecord => object(&[
                "schema",
                "commit",
                "result",
                "base",
                "entry",
                "statement",
                "submission",
            ]),
            Self::Fetch => object(&["schema", "remote", "entry", "references"]),
            Self::Push => object(&[
                "schema",
                "remote",
                "pushed",
                "record_entry",
                "entry",
                "commits",
                "objects",
                "references",
                "anchor",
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
                                retry later, but report at once on `locked` with `retry` false.",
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
                     one and ends with the code of its kind. {}",
                    self.cause_steps()
                ),
            },
        });
        properties["limit"] = json!({
            "type": "object",
            "description": "The limit that was reached, with code 6 only: `scope` is `actor`, \
                            `sponsor`, or `hub`; `class` (`calls` or `writes`), `allowed`, and \
                            `window` in seconds name a limit of this server; `retry_after` is \
                            the wait in seconds before a call can pass, absent if a hub named \
                            none; `retry_tool`, after a 429 of a hub to a tool that wrote its \
                            statement first, the tool to call instead of this one.",
            "properties": {
                "scope": { "type": "string", "enum": ["actor", "sponsor", "hub"] },
                "class": { "type": "string", "enum": ["calls", "writes"] },
                "allowed": { "type": "integer", "minimum": 1 },
                "window": { "type": "integer", "enum": [60, 3600] },
                "retry_after": { "type": "integer", "minimum": 0 },
                "retry_tool": { "type": "string", "enum": ["pr_submit"] },
            },
            "required": ["scope"],
        });
        if self.is_list() {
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

    /// The next step for each kind of cause that the tool can return (ADR-039, decision 8). A
    /// read without a snapshot names the steps of the tools that take one, as the reads of the
    /// list did before, but no write tool by name: a server with `--read-only` offers none.
    fn cause_steps(self) -> String {
        let steps: &[&str] = match self {
            Self::Switch => &[
                LOCKED_STEP,
                STALE_STEP,
                STALE_SWITCH_CREATE_STEP,
                NOT_OWNER_STEP,
                CHECKED_OUT_STEP,
            ],
            Self::BranchCreate => &[LOCKED_STEP, STALE_CREATE_STEP],
            Self::PrOpen => &[LOCKED_STEP, STEP_NO_LEASE],
            Self::PrMerge => &[
                LOCKED_STEP,
                STEP_GATE_CONFLICT,
                STEP_NOT_CHECKED,
                STEP_PULL_MOVED,
                STEP_GATE_CONTENDED,
                STEP_STALE_MERGE,
            ],
            Self::Push => &[LOCKED_STEP, STEP_STALE_REMOTE, STEP_LEASE_HELD_REMOTE],
            Self::PrApprove | Self::PrClose | Self::PrSubmit | Self::CheckRecord | Self::Fetch => {
                &[LOCKED_STEP]
            }
            _ if self.read_only() => &[LOCKED_STEP, STALE_READ_STEP, NOT_OWNER_STEP],
            _ => &[LOCKED_STEP, STALE_STEP, NOT_OWNER_STEP],
        };
        steps.join(" ")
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
            // Only `push` and `pr_close` take something back that cannot be had again; the local
            // tools keep every earlier state in the store and the operation log (ADR-035,
            // decision 3).
            annotations["destructiveHint"] = json!(self.destructive());
        }
        // A tool that writes can fail with a cause; its description names the steps.
        let mut description = format!("{} {CODES}", self.summary());
        if !self.read_only() {
            description = format!("{description} {}", self.cause_steps());
        }
        if self == Self::CheckRecord {
            description = format!("{description} {CHECK_STEPS}");
        } else if self.makes_statement() {
            description = format!("{description} {STATEMENT_STEPS}");
        }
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
            Self::OpVerify => Request::OpVerify(VerifyRequest {
                repository: server.repository.clone(),
                anchor: given
                    .text("anchor")?
                    .map(|anchor| {
                        anchor
                            .parse::<Anchor>()
                            .map_err(|error| format!("`anchor` is not an anchor: {error}"))
                    })
                    .transpose()?,
                hub: None,
                key: None,
            }),
            Self::BranchList => Request::BranchList(BranchListCall {
                limit: given.limit()?,
            }),
            Self::TagList => Request::TagList(TagListCall {
                limit: given.limit()?,
            }),
            Self::WorktreeList => Request::WorktreeList(WorktreeListCall {
                limit: given.limit()?,
            }),
            Self::RemoteList => Request::RemoteList(RemoteListCall {
                limit: given.limit()?,
            }),
            Self::LeaseShow => Request::LeaseShow(LeaseShowRequest {
                repository: server.repository.clone(),
                branch: given.required_text("branch")?,
            }),
            Self::PrList => Request::PrList(PrListCall {
                limit: given.limit()?,
            }),
            Self::CheckList => Request::CheckList(CheckListCall {
                limit: given.limit()?,
            }),
            Self::DiffCommits => {
                let commits = given.commits()?;
                Request::DiffCommits(DiffCommitsCall {
                    recordable: track::holds_commits(&server.repository, &commits),
                    commits,
                    paths: given.texts("paths")?,
                })
            }
            Self::Status => Request::Status(StatusRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                take_over: false,
            }),
            Self::DiffWorkingCopy => {
                let commit = given.commit()?;
                Request::DiffWorkingCopy(DiffWorkingCopyCall {
                    recordable: commit
                        .is_some_and(|id| track::holds_commits(&server.repository, &[id])),
                    commit,
                    paths: given.texts("paths")?,
                })
            }
            Self::Track => {
                let paths = given.texts("paths")?;
                if paths.is_empty() {
                    return Err("`paths` holds at least one path".to_owned());
                }
                Request::Track(TrackRequest {
                    repository: server.repository.clone(),
                    actor: server.actor.clone(),
                    paths,
                    take_over: false,
                })
            }
            Self::Commit => Request::Commit(CommitRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                message: given.required_text("message")?,
                take_over: false,
            }),
            Self::Switch => {
                let text = given.required_text("name")?;
                let name = parse_revision("name", &text)?;
                let create = given.flag("create")?;
                let detach = given.flag("detach")?;
                let start = given.optional_revision("start")?;
                Request::Switch(SwitchRequest {
                    repository: server.repository.clone(),
                    actor: server.actor.clone(),
                    target: switch_target(&text, name, create, detach, start)?,
                    // `switch --discard` widens what a call may do and is left out (ADR-035,
                    // decision 2).
                    changes: Changes::Carry,
                    take_over: false,
                })
            }
            Self::BranchCreate => Request::BranchCreate(branch::BranchRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                name: given.branch_name("name")?,
                start: given.optional_revision("start")?,
            }),
            Self::Merge => Request::Merge(MergeRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                branch: given.branch_name("branch")?,
                message: given.text("message")?,
                take_over: false,
            }),
            Self::Rebase => Request::Rebase(RebaseRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                target: given.revision("target")?,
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
            Self::PrOpen => Request::PrOpen(PrOpenRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                key: server.key.clone(),
                branch: given.required_text("branch")?,
                reviewers: given.texts("reviewers")?,
                repairs: given.optional_revision("repairs")?,
                submitting: given.submitting()?,
            }),
            Self::PrApprove => Request::PrApprove(PrApproveCall(given.act(server)?)),
            Self::PrClose => Request::PrClose(PrCloseCall(given.act(server)?)),
            Self::PrMerge => Request::PrMerge(KeyedCall::new(
                PrMergeRequest {
                    repository: server.repository.clone(),
                    actor: server.actor.clone(),
                    pull: given.required_text("pull")?,
                    // The default level 3 holds for a pull request of a clone (decision 2).
                    level: None,
                    remote: given.remote()?,
                    key: None,
                },
                server,
            )),
            Self::PrSubmit => Request::PrSubmit(PrSubmitRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                key: server.key.clone(),
                pull: given.required_text("pull")?,
                remote: given.remote()?,
            }),
            Self::CheckRecord => Request::CheckRecord(CheckRecordRequest {
                repository: server.repository.clone(),
                actor: server.actor.clone(),
                key: server.key.clone(),
                commit: given.revision("commit")?,
                result: match given.required_text("result")?.as_str() {
                    "pass" => CheckResult::Pass,
                    "fail" => CheckResult::Fail,
                    other => return Err(format!("`result` is `pass` or `fail`, not `{other}`")),
                },
                base: given.optional_revision("base")?,
                submitting: given.submitting()?,
            }),
            Self::Fetch => Request::Fetch(KeyedCall::new(
                FetchRequest {
                    repository: server.repository.clone(),
                    actor: server.actor.clone(),
                    remote: given
                        .remote()?
                        .ok_or_else(|| "`remote` is required".to_owned())?,
                    key: None,
                },
                server,
            )),
            Self::Push => {
                let remote = given
                    .remote()?
                    .ok_or_else(|| "`remote` is required".to_owned())?;
                if !given.0.contains_key("references") {
                    return Err("`references` is required".to_owned());
                }
                let references = given.texts("references")?;
                if references.is_empty() {
                    return Err("`references` names at least one reference".to_owned());
                }
                // `push` is offered only by a server with a key (`Tool::needs_key`); a call that
                // reaches this point without one is a fault of the program.
                let key = server
                    .key
                    .clone()
                    .ok_or_else(|| "the server was started without `--key`".to_owned())?;
                Request::Push(PushRequest {
                    repository: server.repository.clone(),
                    actor: server.actor.clone(),
                    key,
                    remote,
                    references,
                    // `push --delete` is left out (ADR-035, decision 2).
                    delete: Vec::new(),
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

    /// A list of strings, empty without it.
    fn texts(&mut self, name: &str) -> Result<Vec<String>, String> {
        let not_texts = || format!("`{name}` is not a list of strings");
        match self.0.remove(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .into_iter()
                .map(|item| match item {
                    Value::String(text) => Ok(text),
                    _ => Err(not_texts()),
                })
                .collect(),
            Some(_) => Err(not_texts()),
        }
    }

    /// `commits`: the IDs of two commits.
    fn commits(&mut self) -> Result<[ObjectId; 2], String> {
        if !self.0.contains_key("commits") {
            return Err("`commits` is required".to_owned());
        }
        let texts = self.texts("commits")?;
        let [old, new] = <[String; 2]>::try_from(texts)
            .map_err(|_| "`commits` holds two commits, the old and the new one".to_owned())?;
        let id = |text: String| {
            text.parse::<ObjectId>().map_err(|error| {
                format!("`commits` holds `{text}`, which is no commit ID: {error}")
            })
        };
        Ok([id(old)?, id(new)?])
    }

    /// `remote` as a remote name, or `None` without it.
    fn remote(&mut self) -> Result<Option<RemoteName>, String> {
        self.text("remote")?
            .map(|name| {
                RemoteName::try_new(&name)
                    .map_err(|error| format!("`remote` is not a remote name: {error}"))
            })
            .transpose()
    }

    /// Where the statement of a tool goes: `remote`, and never `--offline` (ADR-035, decision 2).
    fn submitting(&mut self) -> Result<Submitting, String> {
        Ok(Submitting {
            remote: self.remote()?,
            offline: false,
        })
    }

    /// The request of `pr_approve` and `pr_close`, with the key of the server.
    fn act(&mut self, server: &Server) -> Result<PrActRequest, String> {
        Ok(PrActRequest {
            repository: server.repository.clone(),
            actor: server.actor.clone(),
            key: server.key.clone(),
            pull: self.required_text("pull")?,
            submitting: self.submitting()?,
        })
    }

    fn required_text(&mut self, name: &str) -> Result<String, String> {
        self.text(name)?
            .ok_or_else(|| format!("`{name}` is required"))
    }

    /// `commits` of `diff_working_copy`: none, or the ID of one commit.
    fn commit(&mut self) -> Result<Option<ObjectId>, String> {
        let texts = self.texts("commits")?;
        match <[String; 1]>::try_from(texts) {
            Ok([text]) => text.parse::<ObjectId>().map(Some).map_err(|error| {
                format!("`commits` holds `{text}`, which is no commit ID: {error}")
            }),
            Err(texts) if texts.is_empty() => Ok(None),
            Err(_) => {
                Err("`commits` holds one commit at most; `diff_commits` compares two".to_owned())
            }
        }
    }

    /// A revision, read as the command line reads it: a commit ID, `heads/NAME`, `tags/NAME`, a
    /// remote reference, or a name.
    fn revision(&mut self, name: &str) -> Result<Revision, String> {
        let text = self.required_text(name)?;
        parse_revision(name, &text)
    }

    fn optional_revision(&mut self, name: &str) -> Result<Option<Revision>, String> {
        self.text(name)?
            .map(|text| parse_revision(name, &text))
            .transpose()
    }

    fn branch_name(&mut self, name: &str) -> Result<BranchName, String> {
        let text = self.required_text(name)?;
        BranchName::try_new(&text)
            .map_err(|error| format!("`{name}` is not a branch name: {error}"))
    }

    fn finish(self) -> Result<(), String> {
        match self.0.keys().next() {
            None => Ok(()),
            Some(name) => Err(format!("the tool has no argument `{name}`")),
        }
    }
}

fn parse_revision(name: &str, text: &str) -> Result<Revision, String> {
    text.parse::<Revision>()
        .map_err(|error| format!("`{name}` is not a revision: {error}"))
}

/// The target of `switch` from its arguments, by the rules of `stemma switch`: `create` makes a
/// branch with a plain name, `detach` takes any revision, and without either `name` is a branch.
/// A new branch named with a reserved prefix (`heads/`, `tags/`, `remotes/`) goes to the core as
/// written, which refuses it with code 1 as the command line does; `text` is `name` as given.
fn switch_target(
    text: &str,
    name: Revision,
    create: bool,
    detach: bool,
    start: Option<Revision>,
) -> Result<SwitchTarget, String> {
    if create && detach {
        return Err("`create` and `detach` do not go together".to_owned());
    }
    if start.is_some() && !create {
        return Err("`start` needs `create`".to_owned());
    }
    match name {
        target if detach => Ok(SwitchTarget::Detach(target)),
        Revision::Name(name) if create => Ok(SwitchTarget::Create { name, start }),
        other if create => BranchName::try_new(text)
            .map(|name| SwitchTarget::Create { name, start })
            .map_err(|_| format!("`name` is the name of the new branch, not `{other}`")),
        Revision::Name(name) | Revision::Branch(name) => Ok(SwitchTarget::Existing(name)),
        Revision::Tag(name) => Err(format!(
            "tags/{name} is a tag and not a branch name; `detach` detaches HEAD at it"
        )),
        Revision::Remote(name) => Err(format!(
            "{name} is a remote reference and not a branch name; `detach` detaches HEAD at it"
        )),
        Revision::Commit(id) => Err(format!(
            "{id} is a commit and not a branch name; `detach` detaches HEAD at it"
        )),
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

/// The call of a list tool, bounded at the end that the option `--limit` of its command keeps
/// (ADR-035, decision 8), with the default bound of the tool; the call log records the `limit`
/// of the call. The adapter bounds the whole list of the layer with [`lines`], except for
/// `pr_list`, whose layer takes the bound so that it recounts the approvals of the kept pull
/// requests only.
macro_rules! list_call {
    ($(#[$doc:meta])* $name:ident, $operation:literal) => {
        $(#[$doc])*
        #[derive(Debug)]
        struct $name {
            /// The `limit` of the call, if it gave one; [`bound`] is the bound that applies.
            limit: Option<usize>,
        }

        impl Recorded for $name {
            const OPERATION: &'static str = $operation;
            const WRITES: bool = false;

            fn arguments(&self, arguments: &mut Arguments) {
                arguments.value_if_given("limit", self.limit);
            }
        }
    };
}

list_call!(
    /// `branch_list`: the first branches by name.
    BranchListCall,
    "branch-list"
);
list_call!(
    /// `tag_list`: the first tags by name.
    TagListCall,
    "tag-list"
);
list_call!(
    /// `worktree_list`: the main worktree, then the first others by name.
    WorktreeListCall,
    "worktree-list"
);
list_call!(
    /// `remote_list`: the first remotes by name.
    RemoteListCall,
    "remote-list"
);
list_call!(
    /// `pr_list`: the newest pull requests, in the order of their openings.
    PrListCall,
    "pr-list"
);
list_call!(
    /// `check_list`: the newest results of checks, in the order of their entries.
    CheckListCall,
    "check-list"
);

/// The objects of `--json` for the items of a list that a bound keeps, as the command writes
/// them with `--limit`.
// The error is the one of the layer, which its own operations return unboxed as well.
#[allow(clippy::result_large_err)]
fn lines<T>(
    items: Vec<T>,
    limit: Option<usize>,
    keep: Keep,
    json: impl FnMut(&T) -> Result<String, Error>,
) -> Result<Bounded<String>, Error> {
    let bounded = bound_list(items, NonZeroUsize::new(bound(limit)), keep);
    Ok(Bounded {
        items: bounded.items.iter().map(json).collect::<Result<_, _>>()?,
        truncated: bounded.truncated,
    })
}

// The errors are the ones of the layer, which its own operations return unboxed as well.
#[allow(clippy::result_large_err)]
impl BranchListCall {
    fn run(&self, repository: &Path) -> Result<Bounded<String>, Error> {
        let mut branches = branch::list(repository)?;
        let rows = std::mem::take(&mut branches.rows);
        lines(rows, self.limit, Keep::First, |row| branches.json(row))
    }
}

#[allow(clippy::result_large_err)]
impl TagListCall {
    fn run(&self, repository: &Path) -> Result<Bounded<String>, Error> {
        lines(tag::tags(repository)?, self.limit, Keep::First, |tag| {
            Ok(tag.json())
        })
    }
}

#[allow(clippy::result_large_err)]
impl WorktreeListCall {
    fn run(&self, repository: &Path) -> Result<Bounded<String>, Error> {
        lines(
            worktree::list(repository)?,
            self.limit,
            Keep::First,
            |info| Ok(worktree::json(info)),
        )
    }
}

#[allow(clippy::result_large_err)]
impl RemoteListCall {
    fn run(&self, repository: &Path) -> Result<Bounded<String>, Error> {
        lines(
            network::remote_list(repository)?,
            self.limit,
            Keep::First,
            |remote| Ok(remote.json()),
        )
    }
}

#[allow(clippy::result_large_err)]
impl PrListCall {
    fn run(&self, repository: &Path) -> Result<Bounded<String>, Error> {
        // The bound goes into the layer, so that only the kept pull requests are recounted.
        Ok(
            pr::pr_list(repository, NonZeroUsize::new(bound(self.limit)))?
                .map(|listed| listed.json()),
        )
    }
}

#[allow(clippy::result_large_err)]
impl CheckListCall {
    fn run(&self, repository: &Path) -> Result<Bounded<String>, Error> {
        lines(
            check::checks(repository)?,
            self.limit,
            Keep::Last,
            |found| Ok(check::json(found)),
        )
    }
}

/// The arguments of `diff_commits`: the form of `diff` with two commits, which takes no snapshot
/// (ADR-035, decisions 1 and 2).
#[derive(Debug)]
struct DiffCommitsCall {
    /// The old and the new commit.
    commits: [ObjectId; 2],
    /// Whether the store holds both as commits, so that the call log may record them: the ID of
    /// a blob or a tree given by mistake is withheld (ADR-037, decision 6).
    recordable: bool,
    /// The files and directories that the diff is limited to, relative to the root of the
    /// repository, as in the answer, even when the server runs in a directory below the root.
    paths: Vec<String>,
}

impl Recorded for DiffCommitsCall {
    const OPERATION: &'static str = "diff-commits";
    const WRITES: bool = false;

    fn arguments(&self, arguments: &mut Arguments) {
        let Self {
            commits: [old, new],
            recordable,
            paths,
        } = self;
        if *recordable {
            arguments.value("commits", format!("{old},{new}"));
        } else {
            arguments.withheld("commits");
        }
        arguments.withheld_list("paths", paths);
    }
}

impl DiffCommitsCall {
    /// The diff of the two commits: the layer compares them without a snapshot, so the actor
    /// of the server is named, but nothing is written in its name.
    fn run(&self, server: &Server) -> Answer<Diff> {
        let [old, new] = self.commits.map(|id| id.to_string());
        track::diff_from_root(&DiffRequest {
            repository: server.repository.clone(),
            actor: server.actor.clone(),
            comparison: Comparison::Commits(&old, &new),
            paths: self.paths.clone(),
            take_over: false,
        })
    }
}

/// The arguments of `diff_working_copy`: the form of `diff` with no commit or one, which takes a
/// snapshot of the working copy first (ADR-035, decisions 1 and 2).
#[derive(Debug)]
struct DiffWorkingCopyCall {
    /// The commit that is compared with the working copy, or `None` for its parent.
    commit: Option<ObjectId>,
    /// Whether the store holds `commit` as a commit, so that the call log may record it, as for
    /// [`DiffCommitsCall`].
    recordable: bool,
    /// The files and directories that the diff is limited to, relative to the root.
    paths: Vec<String>,
}

impl Recorded for DiffWorkingCopyCall {
    const OPERATION: &'static str = "diff-working-copy";
    const WRITES: bool = false;

    fn arguments(&self, arguments: &mut Arguments) {
        let Self {
            commit,
            recordable,
            paths,
        } = self;
        if let Some(commit) = commit {
            if *recordable {
                arguments.value("commits", commit);
            } else {
                arguments.withheld("commits");
            }
        }
        arguments.withheld_list("paths", paths);
    }
}

impl DiffWorkingCopyCall {
    /// The diff of the working copy, after a snapshot in the name of the actor of the server.
    fn run(&self, server: &Server) -> Answer<Diff> {
        let commit = self.commit.map(|id| id.to_string());
        track::diff_from_root(&DiffRequest {
            repository: server.repository.clone(),
            actor: server.actor.clone(),
            comparison: commit
                .as_deref()
                .map_or(Comparison::WithParent, Comparison::WithWorkingCopy),
            paths: self.paths.clone(),
            take_over: false,
        })
    }
}

/// `pr_approve` and `pr_close`: one request of the layer for two operations, which the call log
/// names apart.
macro_rules! act_call {
    ($(#[$doc:meta])* $name:ident, $operation:literal) => {
        $(#[$doc])*
        #[derive(Debug)]
        struct $name(PrActRequest);

        impl Recorded for $name {
            const OPERATION: &'static str = $operation;

            fn arguments(&self, arguments: &mut Arguments) {
                act_arguments(&self.0, arguments);
            }
        }
    };
}

act_call!(
    /// `pr_approve`: approves the head of a pull request.
    PrApproveCall,
    "pr-approve"
);
act_call!(
    /// `pr_close`: ends a pull request without a merge.
    PrCloseCall,
    "pr-close"
);

/// A request of the layer that takes the key of the server only where the operation uses it.
trait TakesKey: Recorded + Clone {
    fn with_key(&self, key: Option<PathBuf>) -> Self;
}

impl TakesKey for PrMergeRequest {
    fn with_key(&self, key: Option<PathBuf>) -> Self {
        Self {
            key,
            ..self.clone()
        }
    }
}

impl TakesKey for FetchRequest {
    fn with_key(&self, key: Option<PathBuf>) -> Self {
        Self {
            key,
            ..self.clone()
        }
    }
}

/// A call of `pr_merge` or `fetch`, whose key goes along only where the operation uses it: for a
/// pull request of a hub, and for a remote that asks for a sign-in. That takes a read of the
/// repository, which runs with the operation, after the check of the call log and the limit,
/// not while the arguments are parsed: a call that is refused reads nothing. The call log names
/// the key only if the call passed it (ADR-037, decision 6).
#[derive(Debug)]
struct KeyedCall<R> {
    /// The request, without a key.
    request: R,
    /// The key of the server.
    key: Option<PathBuf>,
    /// Whether the call passed the key to the operation.
    passed: Cell<bool>,
}

impl<R: TakesKey> KeyedCall<R> {
    fn new(request: R, server: &Server) -> Self {
        Self {
            request,
            key: server.key.clone(),
            passed: Cell::new(false),
        }
    }

    /// The request with the key of the server if `uses` says that the operation uses it.
    fn keyed(&self, uses: bool) -> R {
        let key = self.key.clone().filter(|_| uses);
        self.passed.set(key.is_some());
        self.request.with_key(key)
    }
}

impl<R: TakesKey> Recorded for KeyedCall<R> {
    const OPERATION: &'static str = R::OPERATION;
    const WRITES: bool = R::WRITES;

    // The call log reads the arguments after the operation: they name the key as the operation
    // got it, and the read changes nothing.
    fn arguments(&self, arguments: &mut Arguments) {
        let key = self.key.clone().filter(|_| self.passed.get());
        self.request.with_key(key).arguments(arguments);
    }
}

/// The failure of an operation whose result may stand although it failed after its entry: the
/// statement is written and its submission did not finish, the worktree of `main` did not follow a
/// merge, or a step after a fetch failed. The envelope then carries both, `result` and the failure
/// with its code (ADR-035, decision 6), and the call log records the failure, also a 429 of a hub
/// (ADR-038, decision 8), which it reads from the failure only.
#[derive(Debug)]
struct Partial<T> {
    /// What the operation did, or `None` if it failed before it did anything.
    done: Option<T>,
    /// The failure that it ends with.
    failure: Error,
}

impl<T> Failed for Partial<T> {
    fn hub_limited(&self) -> bool {
        self.failure.hub_limited()
    }
}

/// The result of an operation whose success may carry a failure, split by `failure`, which gives
/// that failure (and may take it out of the result).
// The error is the one of the layer, which its own operations return unboxed as well.
#[allow(clippy::result_large_err)]
fn split<T>(
    result: Result<T, Error>,
    failure: impl FnOnce(&mut T) -> Option<Error>,
) -> Result<T, Partial<T>> {
    match result {
        Ok(mut done) => match failure(&mut done) {
            Some(failure) => Err(Partial {
                done: Some(done),
                failure,
            }),
            None => Ok(done),
        },
        Err(failure) => Err(Partial {
            done: None,
            failure,
        }),
    }
}

/// The code of an operation whose result may carry a failure.
fn partial_code<T>(result: &Result<T, Partial<T>>) -> u8 {
    result
        .as_ref()
        .map_or_else(|partial| partial.failure.code(), |_| 0)
}

/// A call whose arguments were parsed.
enum Request {
    Log(LogCall),
    OpLog(OpLogCall),
    OpVerify(VerifyRequest),
    BranchList(BranchListCall),
    TagList(TagListCall),
    WorktreeList(WorktreeListCall),
    RemoteList(RemoteListCall),
    LeaseShow(LeaseShowRequest),
    PrList(PrListCall),
    PrShow(PrShowRequest),
    CheckList(CheckListCall),
    DiffCommits(DiffCommitsCall),
    Status(StatusRequest),
    DiffWorkingCopy(DiffWorkingCopyCall),
    Track(TrackRequest),
    Commit(CommitRequest),
    Switch(SwitchRequest),
    BranchCreate(branch::BranchRequest),
    Merge(MergeRequest),
    Rebase(RebaseRequest),
    PrOpen(PrOpenRequest),
    PrApprove(PrApproveCall),
    PrClose(PrCloseCall),
    PrMerge(KeyedCall<PrMergeRequest>),
    PrSubmit(PrSubmitRequest),
    CheckRecord(CheckRecordRequest),
    Fetch(KeyedCall<FetchRequest>),
    Push(PushRequest),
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
            Self::OpVerify(request) => {
                let code = |result: &Result<verify::Verified, Error>| plain_code(result);
                answer(
                    writer.call(request, code, verify::verify),
                    code,
                    |verified, envelope| envelope.object(&verified.json()),
                )
            }
            Self::BranchList(call) => {
                listed(writer.call(call, plain_code, |call| call.run(&server.repository)))
            }
            Self::TagList(call) => {
                listed(writer.call(call, plain_code, |call| call.run(&server.repository)))
            }
            Self::WorktreeList(call) => {
                listed(writer.call(call, plain_code, |call| call.run(&server.repository)))
            }
            Self::RemoteList(call) => {
                listed(writer.call(call, plain_code, |call| call.run(&server.repository)))
            }
            Self::PrList(call) => {
                let mut envelope =
                    listed(writer.call(call, plain_code, |call| call.run(&server.repository)));
                envelope.unknown_approvals();
                envelope
            }
            Self::CheckList(call) => {
                listed(writer.call(call, plain_code, |call| call.run(&server.repository)))
            }
            Self::LeaseShow(request) => {
                let code = |result: &Result<_, Error>| plain_code(result);
                answer(
                    writer.call(request, code, lease::lease_show),
                    code,
                    |shown, envelope| envelope.object(&shown.json()),
                )
            }
            Self::DiffCommits(call) => {
                // A tool has no `--exit-code`: a diff that succeeds is code 0, and `differs`
                // says whether a file differs (ADR-035, decision 2).
                let code = taken_over_code(|_: &Diff| 0);
                answer(
                    writer.call(call, code, |call| call.run(server)),
                    code,
                    |diff, envelope| envelope.object(&track::diff_json(&diff.result)),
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
            Self::DiffWorkingCopy(call) => {
                // As for `diff_commits`: a tool has no `--exit-code`.
                let code = taken_over_code(|_: &Diff| 0);
                answer(
                    writer.call(call, code, |call| call.run(server)),
                    code,
                    |diff, envelope| envelope.object(&track::diff_json(&diff.result)),
                )
            }
            Self::Track(request) => {
                let code = taken_over_code(|_: &Tracking| 0);
                let called = writer.call(request, code, track::track_from_root);
                // Files that are tracked but not flushed are a result with code 3 (ADR-034,
                // decision 2): the object comes with the failure, as `track --json` writes it.
                let late = called
                    .as_ref()
                    .ok()
                    .and_then(|called| match &called.result {
                        Err(failure) => match &failure.result {
                            Error::Track(TrackError::NotDurable { added, .. }) => {
                                Some(added.clone())
                            }
                            _ => None,
                        },
                        Ok(_) => None,
                    });
                let mut envelope = answer(called, code, |tracked, envelope| {
                    envelope.object(&track::tracked_json(&tracked.result.added));
                });
                if let Some(added) = late {
                    envelope.object(&track::tracked_json(&added));
                }
                envelope
            }
            Self::Switch(request) => {
                let code = taken_over_code(|_: &Switched| 0);
                answer(
                    writer.call(request, code, switching::switch),
                    code,
                    |switched, envelope| {
                        envelope.object(&switching::switched_json(&switched.result));
                    },
                )
            }
            Self::BranchCreate(request) => {
                let code = |result: &Result<ObjectId, Error>| plain_code(result);
                answer(
                    writer.call(request, code, branch::create),
                    code,
                    |start, envelope| {
                        envelope.object(&branch::created_json(&request.name, *start));
                    },
                )
            }
            Self::Merge(request) => {
                let code = taken_over_code(|_: &Merged| 0);
                let called = writer.call(request, code, switching::merge);
                // A merge that was made and whose flush failed is a result with code 3, as for
                // `track`: the object names the conflicts, and the merge must not be repeated.
                let late = called
                    .as_ref()
                    .ok()
                    .and_then(|called| match &called.result {
                        Err(failure) => match &failure.result {
                            Error::Merge(error) => switching::merge_failure_json(error),
                            _ => None,
                        },
                        Ok(_) => None,
                    });
                let mut envelope = answer(called, code, |merged, envelope| {
                    envelope.object(&switching::merged_json(&merged.result));
                });
                if let Some(json) = late {
                    envelope.object(&json);
                }
                envelope
            }
            Self::Rebase(request) => {
                let code = taken_over_code(|_: &Rebased| 0);
                answer(
                    writer.call(request, code, switching::rebase),
                    code,
                    |rebased, envelope| envelope.object(&switching::rebased_json(&rebased.result)),
                )
            }
            Self::PrShow(request) => {
                let code = |result: &Result<PrShown, Error>| plain_code(result);
                answer(
                    writer.call(request, code, statements::pr_show),
                    code,
                    |shown, envelope| envelope.object(&shown.json()),
                )
            }
            Self::PrOpen(request) => answer(
                writer.call(request, partial_code, |request| {
                    split(pr::pr_open(request), |stated| stated.failure.take())
                }),
                partial_code,
                |stated, envelope| envelope.object(&stated.opened_json(&request.branch)),
            )
            .retried(Tool::PrOpen),
            Self::PrApprove(call) => acted(writer.call(call, partial_code, |call| {
                split(pr::pr_approve(&call.0), |acted| acted.stated.failure.take())
            }))
            .retried(Tool::PrApprove),
            Self::PrClose(call) => acted(writer.call(call, partial_code, |call| {
                split(pr::pr_close(&call.0), |acted| acted.stated.failure.take())
            }))
            .retried(Tool::PrClose),
            Self::PrMerge(call) => answer(
                writer.call(call, partial_code, |call| {
                    // `pr merge` refuses a key for a pull request of this clone, which the local
                    // gate merges unsigned: the key goes with a pull request of a hub only. A
                    // pull request that cannot be resolved here fails the call with its code,
                    // before anything is written.
                    let request = &call.request;
                    let hub = pr::lands_on_hub(
                        &request.repository,
                        &request.pull,
                        request.remote.as_ref(),
                    )
                    .map_err(|failure| Partial {
                        done: None,
                        failure,
                    })?;
                    split(pr::pr_merge(&call.keyed(hub)), |merged| {
                        merged.failure.take()
                    })
                }),
                partial_code,
                |merged, envelope| envelope.object(&merged.json()),
            ),
            Self::PrSubmit(request) => answer(
                writer.call(request, partial_code, |request| {
                    split(statements::pr_submit(request), |submitted| {
                        submitted.verdict().map(Error::from)
                    })
                }),
                partial_code,
                |submitted, envelope| envelope.object(&submitted.json()),
            ),
            Self::CheckRecord(request) => answer(
                writer.call(request, partial_code, |request| {
                    split(check::check_record(request), |recorded| {
                        recorded.stated.failure.take()
                    })
                }),
                partial_code,
                |recorded, envelope| envelope.object(&recorded.json()),
            )
            .retried(Tool::CheckRecord),
            Self::Fetch(call) => answer(
                writer.call(call, partial_code, |call| {
                    // The key signs in to a remote that asks for a sign-in only. If the remotes
                    // cannot be read, which another damaged remote can cause, the key goes
                    // along, so that the fetch reads the named remote itself and fails, if at
                    // all, with the cause of that remote, not with a missing key.
                    let remote = &call.request.remote;
                    let sign_in =
                        network::remote_list(&call.request.repository).map_or(true, |remotes| {
                            remotes
                                .iter()
                                .any(|listed| &listed.name == remote && listed.config.sign_in)
                        });
                    split(network::fetch(&call.keyed(sign_in)), |fetched| {
                        fetched.late.take().map(Error::from)
                    })
                }),
                partial_code,
                |fetched, envelope| envelope.object(&fetched.json()),
            ),
            Self::Push(request) => {
                let code = |result: &Result<push::PushedTo, Error>| plain_code(result);
                answer(
                    writer.call(request, code, push::push),
                    code,
                    |pushed, envelope| envelope.object(&pushed.json()),
                )
            }
        };
        envelope.keyless(server).value()
    }
}

/// The envelope of `pr_approve` and `pr_close`.
fn acted(
    called: Result<stemma_api::calls::Called<pr::PrActed, Partial<pr::PrActed>>, Error>,
) -> Envelope {
    answer(called, partial_code, |acted, envelope| {
        envelope.object(&acted.json());
    })
}

/// The envelope of a list tool whose call went through the writer of the call log.
fn listed(called: Result<stemma_api::calls::Called<Bounded<String>, Error>, Error>) -> Envelope {
    answer(called, plain_code, |bounded, envelope| {
        envelope.lines(bounded)
    })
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

/// A failure that [`answer`] can name in the message, and what the operation did before it.
trait Failure<T> {
    fn error(&self) -> &Error;

    /// The result of an operation that failed after it did its work, which the envelope carries
    /// as well.
    fn done(&self) -> Option<&T> {
        None
    }
}

impl<T> Failure<T> for Error {
    fn error(&self) -> &Error {
        self
    }
}

impl<T> Failure<T> for Box<TakenOver<Error>> {
    fn error(&self) -> &Error {
        &self.result
    }
}

impl<T> Failure<T> for Partial<T> {
    fn error(&self) -> &Error {
        &self.failure
    }

    fn done(&self) -> Option<&T> {
        self.done.as_ref()
    }
}

/// The envelope of a call that went through the writer of the call log.
fn answer<T, E: Failure<T>>(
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
            if let Some(done) = failure.done() {
                success(done, &mut envelope);
            }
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
    /// The code of the failure itself, which differs from `code` when the entry of the call
    /// could not be written (code 3).
    failed: Option<u8>,
    /// Whether the failure was a 429 of a hub, also when `limit` is left out.
    hub_limited: bool,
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
            failed: None,
            hub_limited: false,
        }
    }

    /// The field `limit` for a failure that met a limit: the local one or that of a hub. It
    /// stands with code 6 only (ADR-038, decision 7): a call that changed something and whose
    /// entry failed is code 3, and its envelope carries no `limit`.
    fn limit(&mut self, error: &Error) {
        self.failed = Some(error.code());
        self.hub_limited = matches!(error.limit(), Some(LimitMet::Hub(_)));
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

    /// After a tool that wrote its statement and could not send it all: names `pr_submit` in
    /// the message as the call to make instead of this one, as the message of the command names
    /// `stemma pr submit`, and, after a 429 of a hub, in `limit` as `retry_tool` (ADR-038,
    /// decision 8). Calling the same tool again would make a second statement. The decision
    /// rests on the submission in the result, not on the code, which may be 3 when the entry of
    /// the call could not be written; a submission that finished, whose statement the hub
    /// refused, gets no such line, as sending it again does not help.
    fn retry_with_submit(&mut self, tool: Tool) {
        let Some(result) = &self.result else {
            return;
        };
        if self.code == 0 || result["submission"]["complete"] != json!(false) {
            return;
        }
        // The hash of the opening names the pull request in every clone, also where one fetch
        // brought two of the same number: `id` of `pr_approve` and `pr_close`, `statement` of
        // `pr_open`, whose statement is the opening.
        let opening = result
            .get("id")
            .or_else(|| result.get("pull").and(result.get("statement")))
            .and_then(Value::as_str);
        let which = match opening {
            Some(opening) => format!("with `pull` \"{opening}\""),
            // A check belongs to no pull request: only `pr_submit` of a pull request whose head
            // is this commit sends it.
            None => "for a pull request whose head is this commit, if one exists; only such a \
                     call sends the check,"
                .to_owned(),
        };
        // The code of the failure itself decides, not that of the envelope, which is 3 also
        // when the entry of the call could not be written. Code 3 is a hub out of reach; another
        // code keeps the cause of the failure, such as a blocked key, which the message names.
        // Without a remote, the statements could not be collected or no remote was found: the
        // message names the cause.
        let failed = self.failed.unwrap_or(self.code);
        let mut when = if failed == 3 && result["submission"]["remote"].is_string() {
            "once the hub can be reached"
        } else {
            "once the cause in this message is fixed"
        };
        if self.hub_limited {
            when = "once the hub takes calls again";
            if let Some(limit) = self.limit.as_mut() {
                limit["retry_tool"] = json!("pr_submit");
                when = "once `retry_after` has passed";
            }
        }
        self.say(format!(
            "the statement is written and counts in this clone: do not call `{}` again, which \
             would make a second one; call the tool `pr_submit` {which} {when}",
            tool.name()
        ));
    }

    /// After a call that the operation refused for want of a key, on a server that has none:
    /// the refusal names `--key KEY_FILE`, an option of the command line that a caller of the
    /// tool cannot give, so the message names the start of the server as well. Every refusal of
    /// the layer for a missing key, of a signature or of a sign-in, names the option in these
    /// words; a failure for another reason gets no such line.
    fn keyless(mut self, server: &Server) -> Self {
        let asks_for_key = self
            .messages
            .iter()
            .any(|line| line.contains("`--key KEY_FILE`"));
        if self.code != 0 && server.key.is_none() && asks_for_key {
            self.say(
                "this server was started without `--key`: it can neither sign this call nor \
                 sign in for it; a server started with `--key KEY_FILE` can, or the human runs \
                 the command",
            );
        }
        self
    }

    /// [`Envelope::retry_with_submit`] as a step of a chain.
    fn retried(mut self, tool: Tool) -> Self {
        self.retry_with_submit(tool);
        self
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

    /// The objects of `--json` that a bound kept, as the result, and whether it left any out.
    fn lines(&mut self, bounded: &Bounded<String>) {
        let mut items = Vec::with_capacity(bounded.items.len());
        for line in &bounded.items {
            match serde_json::from_str(line) {
                Ok(value) => items.push(value),
                Err(error) => return self.unreadable(&error),
            }
        }
        self.result = Some(Value::Array(items));
        self.truncated = Some(bounded.truncated);
    }

    /// A line of the message for each pull request of the result whose approvals could not be
    /// counted: the list still answers with code 0, as `stemma pr list` does, but the failure
    /// is not left to a field of one item.
    fn unknown_approvals(&mut self) {
        let failures: Vec<String> = self
            .result
            .iter()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|pull| {
                let error = pull["approvals"]["error"].as_str()?;
                Some(format!("pull {}: approvals unknown: {error}", pull["pull"]))
            })
            .collect();
        for failure in failures {
            self.say(failure);
        }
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
            json!({ "kind": "locked", "file": ".stemma/refs.lock", "retry": true })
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
        // A held lock of the call log that only kept the entry from being written does not
        // replace the cause of the operation.
        let value = answered(Error::CallLog(CallLogError::Locked(Box::new(
            RefError::Locked {
                path: PathBuf::from(".stemma/calls.lock"),
                holder: LockHolder::ThisProcess,
            },
        ))));
        assert_eq!(value["code"], json!(6), "{value}");
        assert_eq!(
            value["cause"]["file"],
            json!(".stemma/refs.lock"),
            "{value}"
        );
    }

    #[test]
    fn every_tool_is_counted_in_the_class_of_adr_038() {
        for tool in Tool::ALL {
            // `status` and `diff_working_copy` are reads of ADR-038, though they take a snapshot
            // and so have no `readOnlyHint`; every other tool without it is a write, `fetch`
            // among them.
            assert_eq!(
                is_write(tool.operation()),
                !tool.read_only() && !matches!(tool, Tool::Status | Tool::DiffWorkingCopy),
                "{}",
                tool.name()
            );
            if tool.read_only() {
                assert!(!is_write(tool.operation()), "{}", tool.name());
            }
        }
    }
}
