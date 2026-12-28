//! `op log`: the newest entries of the operation log, and the JSON of one entry as one line for a
//! program (ADR-011, ADR-018).

use std::collections::BTreeSet;
use std::fmt::{self, Display};
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;

use stemma_core::failure::{Classify, FailureKind};
use stemma_core::oplog;
use stemma_core::refs::{BranchName, RefError};

use stemma_core::oplog::{
    Change, CheckEntry, Entry, LeaseEntry, Moved, Outcome, PullEntry, Purge, Record,
    RemoteConfigEntry, RemotePinEntry, CHECK, REMOTE_PIN,
};
use stemma_core::refs::Head;
use stemma_core::remote::RemoteRef;

use crate::json::{json_value, quote, JSON_SCHEMA};
use crate::{open, Error};

/// The arguments of `op log`.
#[derive(Debug, Clone)]
pub struct OpLogRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// The number of entries; only their files are read.
    pub limit: NonZeroUsize,
}

/// The newest entries of the log, with their outcomes.
#[derive(Debug)]
pub struct OpLog {
    entries: Vec<Entry>,
    outcomes: Vec<Outcome>,
    pending: Vec<u64>,
}

/// One entry of [`OpLog`].
#[derive(Debug, Clone, Copy)]
pub struct OpLogItem<'a> {
    /// The entry.
    pub entry: &'a Entry,
    /// Whether its move took effect (see [`stemma_core::oplog::outcomes`]).
    pub outcome: Outcome,
    /// Whether a purge lists it and has not replaced it yet.
    pub pending: bool,
}

/// Reads the newest entries of the log and decides their outcomes from the references. The names
/// of all files are listed, which finds a gap or a foreign file; only the files of the entries
/// that are shown are read, so damage in an older entry goes unnoticed. Everything is read before
/// a caller writes anything, so an entry that is damaged gives an error and no partial list.
///
/// The values of HEAD and of the branches that the entries name are read after the entries. With
/// the chain of the entries they decide whether each move took effect (see `oplog::outcomes`). A
/// writer may be between its entry and its move while the references are read: the lock is
/// looked at before and after, and the log is listed again, and if anything shows a writer, a
/// pointer that still has its old value is not called a failed move. Damage in the entry before
/// the oldest shown one or in the references fails; another reason only gives a warning on the
/// standard error stream, and the outcomes of the newest entries stay unknown.
///
/// # Errors
///
/// [`Error::Open`], [`Error::OpLog`], [`Error::EmptyLog`], [`Error::OpLogUnchecked`], and
/// [`Error::OpLogRefs`].
pub fn op_log(request: &OpLogRequest) -> Result<OpLog, Error> {
    let repository = open(&request.repository)?;
    let log = repository.oplog();
    let numbers = log.numbers().map_err(Error::OpLog)?;
    if numbers.is_empty() {
        return Err(Error::EmptyLog);
    }
    // The shown entries are the newest ones, so every later entry of a pointer is among them, and
    // only the last entry of a pointer needs its value now. The purge entry of a shown stub comes
    // after it, so it is shown too, and `tail` checks the stubs.
    let window = log.window(request.limit.get()).map_err(Error::OpLog)?;
    if let Some((number, error)) = window.unchecked() {
        if error.kind() == FailureKind::Damaged {
            return Err(Error::OpLogUnchecked {
                number,
                reason: error.to_string(),
            });
        }
        // A warning that cannot be written is dropped on purpose, the result does not depend on it.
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
            let unchanged = log.numbers().map_err(Error::OpLog)? == numbers;
            let current = oplog::Current::new(head, branches, !locked && unchanged)
                .in_worktree(repository.worktree_name().unwrap_or("main"))
                .with_tags(tags)
                .with_remotes(remotes);
            Some(match working_copy {
                Some(commit) => current.with_working_copy(Some(commit)).with_owner(owner),
                None => {
                    // A warning that cannot be written is dropped on purpose, as above.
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
            return Err(Error::OpLogRefs(error));
        }
        Err(error) => {
            // A warning that cannot be written is dropped on purpose, as above.
            let _ = writeln!(
                io::stderr(),
                "stemma: warning: could not read the references, so the outcome of the newest \
                 entries is not known: {error}"
            );
            None
        }
    };
    let outcomes = oplog::outcomes(&entries, current.as_ref());
    Ok(OpLog {
        entries,
        outcomes,
        pending,
    })
}

impl OpLog {
    /// The entries one by one, the newest first, so that a caller writes each as it comes and
    /// can stop writing early (ADR-034, decision 2). They were all read and checked by [`op_log`]
    /// before this call: stopping early saves the writing, not the reading.
    pub fn items(&self) -> impl Iterator<Item = OpLogItem<'_>> {
        self.entries
            .iter()
            .zip(self.outcomes.iter().copied())
            .rev()
            .map(|(entry, outcome)| OpLogItem {
                entry,
                outcome,
                pending: self.pending.contains(&entry.number()),
            })
    }
}

impl OpLogItem<'_> {
    /// The entry as one line of JSON, without the newline ([`json`]).
    #[must_use]
    pub fn json(&self) -> String {
        json(self.entry, self.outcome, self.pending)
    }
}

/// HEAD as the log writes it: `branch:<name>`, `commit:<id>`, or `-`.
pub struct HeadValue<'a>(pub &'a Head);

impl Display for HeadValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Head::Branch(name) => write!(f, "branch:{name}"),
            Head::Detached(commit) => write!(f, "commit:{commit}"),
        }
    }
}

fn moved_json<T: Display>(moved: &Moved<T>) -> String {
    format!(
        "\"old\":{},\"new\":{}",
        json_value(moved.before()),
        json_value(moved.after())
    )
}

/// An entry for a program: one line of JSON. `took_effect` is `true`, `false`, or `null` if it is
/// not known (see [`stemma_core::oplog::outcomes`]). `head` and `working_copy` are `null` if the
/// operation did not change them, and `branches` is a list, empty if no branch changed. A pointer
/// that did not exist or does not exist any more has `null` as its old or new value. `remotes`
/// lists the remote references of a `fetch` and of the restore of one, each with `name`, and
/// `old` and `new` as an object with `commit` and `entry`, or `null`. `receipt` is the receipt
/// of the hub of an entry `push`, an object with `number` and `hash`, and `null` otherwise.
/// `purges` lists the purges of `main` on the hub that an entry `fetch` recognized, each with
/// `old`, `new`, and `owner`, and is empty for every other change (STEMMA-386).
///
/// Every line starts with `schema` (ADR-018), `number`, and `kind`: `change`, `stub`, `purge`,
/// `lease`, `pull`, or `check`. A check has `time`, `actor`, `operation` (`check`), `commit`,
/// `base` (`null` for a run on the tip of `main` itself), and `result` (`pass` or `fail`).
/// A pull request entry has `time`, `actor`, `operation` (`pr-open`,
/// `pr-close`, `pr-merge`, or `pr-approve`), `branch`, `pull`, `opening` (the hash of the
/// opening that a closing, a merge, or an approval of the format 24 names, STEMMA-331),
/// `commit`, `reviewers`, a list that is empty where the operation has none, and `repairs`; the
/// other fields that the operation has not are `null`. A lease has `time`, `actor`, `operation`
/// (`lease-acquire`, `lease-release`, `lease-takeover`, or `lease-override`), `branch`, `from`, `expires`, and `reason`; the last
/// three are `null` where the operation has none.
/// The pinning of the key of a hub has `time`, `actor`, `operation` (`remote-pin`), `remote`,
/// `old`, the key that was pinned before or `null`, and `new`, each key in its OpenSSH form.
/// The addition and the removal of a remote have `time`, `actor`, `operation` (`remote-add` or
/// `remote-remove`), `remote`, `address`, `repository`, `key`, the pinned key in its OpenSSH form
/// or `null`, `ca_file` or `null`, `sign_in`, and `references`, the remote references that a
/// removal deleted, each with `name`, `commit`, and `entry` (STEMMA-305).
/// A stub has only `time` and `actor` besides; a purge has `time`, `actor`, `operation`,
/// `commits`, `tags`, and `stubs`, a list of ranges `[start, end]` (ADR-014). The fields above
/// are those of a change, which has `purge_pending` before `took_effect` as well: `true` if a
/// purge lists it and has not replaced it yet.
#[must_use]
pub fn json(entry: &Entry, outcome: Outcome, pending: bool) -> String {
    match entry.record() {
        Record::Change(change) => change_json(entry, change, outcome, pending),
        Record::Stub(_) => format!(
            "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"stub\",\"time\":{},\"actor\":{}}}",
            entry.number(),
            entry.time(),
            quote(&entry.actor().to_string())
        ),
        Record::Purge(purge) => purge_json(entry, purge),
        Record::Lease(lease) => lease_json(entry, lease),
        Record::Pull(pull) => pull_json(entry, pull),
        Record::Check(check) => check_json(entry, check),
        Record::RemotePin(pin) => remote_pin_json(entry, pin),
        Record::RemoteConfig(remote) => remote_config_json(entry, remote),
    }
}

fn remote_config_json(entry: &Entry, remote: &RemoteConfigEntry) -> String {
    let config = remote.config();
    let or_null = |value: Option<String>| value.map_or_else(|| "null".to_owned(), |v| quote(&v));
    let references: Vec<String> = remote
        .refs()
        .iter()
        .map(|(name, value)| {
            format!(
                "{{\"name\":{},\"commit\":{},\"entry\":{}}}",
                quote(&name.to_string()),
                quote(&value.commit.to_string()),
                quote(&value.entry.to_string())
            )
        })
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"remote\",\"time\":{},\
         \"actor\":{},\"operation\":{},\"remote\":{},\"address\":{},\"repository\":{},\
         \"key\":{},\"ca_file\":{},\"sign_in\":{},\"references\":[{}]}}",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        quote(remote.kind().operation()),
        quote(remote.remote().as_str()),
        quote(config.address.as_str()),
        quote(&config.repository.to_string()),
        or_null(config.hub_key.as_ref().map(ToString::to_string)),
        or_null(config.ca_file.as_ref().map(ToString::to_string)),
        config.sign_in,
        references.join(",")
    )
}

fn remote_pin_json(entry: &Entry, pin: &RemotePinEntry) -> String {
    let old = pin
        .old()
        .map_or_else(|| "null".to_owned(), |old| quote(&old.to_string()));
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"remote-pin\",\"time\":{},\
         \"actor\":{},\"operation\":{},\"remote\":{},\"old\":{old},\"new\":{}}}",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        quote(REMOTE_PIN),
        quote(pin.remote().as_str()),
        quote(&pin.new_key().to_string())
    )
}

fn check_json(entry: &Entry, check: &CheckEntry) -> String {
    let base = check
        .base()
        .map_or_else(|| "null".to_owned(), |base| quote(&base.to_string()));
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"check\",\"time\":{},\"actor\":{},\
         \"operation\":{},\"commit\":{},\"base\":{base},\"result\":{}}}",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        quote(CHECK),
        quote(&check.commit().to_string()),
        quote(check.result().name())
    )
}

fn pull_json(entry: &Entry, pull: &PullEntry) -> String {
    let text = |value: Option<String>| value.map_or_else(|| "null".to_owned(), |v| quote(&v));
    let reviewers: Vec<String> = pull
        .reviewers()
        .iter()
        .map(|reviewer| quote(&reviewer.to_string()))
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"pull\",\"time\":{},\"actor\":{},\"operation\":{},\
         \"branch\":{},\"pull\":{},\"opening\":{},\"commit\":{},\"reviewers\":[{}],\
         \"repairs\":{}}}",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        quote(pull.kind().operation()),
        text(pull.branch().map(ToString::to_string)),
        pull.pull()
            .map_or_else(|| "null".to_owned(), |number| number.to_string()),
        text(pull.opening().map(|opening| opening.to_string())),
        text(pull.commit().map(ToString::to_string)),
        reviewers.join(","),
        text(pull.repairs().map(ToString::to_string))
    )
}

fn lease_json(entry: &Entry, lease: &LeaseEntry) -> String {
    let text = |value: Option<String>| value.map_or_else(|| "null".to_owned(), |v| quote(&v));
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"lease\",\"time\":{},\"actor\":{},\"operation\":{},\
         \"branch\":{},\"from\":{},\"expires\":{},\"reason\":{}}}",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        quote(lease.kind().operation()),
        quote(&lease.branch().to_string()),
        text(lease.from().map(ToString::to_string)),
        lease
            .expires()
            .map_or_else(|| "null".to_owned(), |expires| expires.to_string()),
        text(lease.reason().map(str::to_owned))
    )
}

fn purge_json(entry: &Entry, purge: &Purge) -> String {
    let stubs: Vec<String> = purge
        .stubs()
        .iter()
        .map(|(start, end)| format!("[{start},{end}]"))
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"purge\",\"time\":{},\"actor\":{},\"operation\":\"purge\",\
         \"commits\":{},\"tags\":{},\"stubs\":[{}]}}",
        entry.number(),
        entry.time(),
        quote(&entry.actor().to_string()),
        purge.commits(),
        purge.tags(),
        stubs.join(",")
    )
}

fn change_json(entry: &Entry, change: &Change, outcome: Outcome, pending: bool) -> String {
    let took_effect = match outcome {
        Outcome::Took => "true",
        Outcome::NotTaken => "false",
        Outcome::Unknown => "null",
    };
    let head = change.head().map_or_else(
        || "null".to_owned(),
        |moved| {
            format!(
                "{{\"old\":{},\"new\":{}}}",
                json_value(moved.before().map(HeadValue).as_ref()),
                json_value(moved.after().map(HeadValue).as_ref())
            )
        },
    );
    let working_copy = change.working_copy().map_or_else(
        || "null".to_owned(),
        |moved| format!("{{{}}}", moved_json(moved)),
    );
    let branches: Vec<String> = change
        .branches()
        .iter()
        .map(|(name, moved)| {
            format!(
                "{{\"name\":{},{}}}",
                quote(&name.to_string()),
                moved_json(moved)
            )
        })
        .collect();
    let tags: Vec<String> = change
        .tags()
        .iter()
        .map(|(name, moved)| {
            format!(
                "{{\"name\":{},{}}}",
                quote(&name.to_string()),
                moved_json(moved)
            )
        })
        .collect();
    // A remote reference has the commit and the record entry as its value (ADR-008).
    let remote = |value: Option<&RemoteRef>| {
        value.map_or_else(
            || "null".to_owned(),
            |reference| {
                format!(
                    "{{\"commit\":{},\"entry\":{}}}",
                    quote(&reference.commit.to_string()),
                    quote(&reference.entry.to_string())
                )
            },
        )
    };
    let remotes: Vec<String> = change
        .remotes()
        .iter()
        .map(|(name, moved)| {
            format!(
                "{{\"name\":{},\"old\":{},\"new\":{}}}",
                quote(&name.to_string()),
                remote(moved.before()),
                remote(moved.after())
            )
        })
        .collect();
    // The receipt of the hub that an entry `push` names (STEMMA-309), `null` for any other.
    let receipt = change.receipt().map_or_else(
        || "null".to_owned(),
        |receipt| {
            format!(
                "{{\"number\":{},\"hash\":{}}}",
                receipt.number,
                quote(&receipt.hash.to_string())
            )
        },
    );
    // The purges of `main` on the hub that an entry `fetch` recognized (STEMMA-386).
    let purges: Vec<String> = change
        .purges()
        .iter()
        .map(|purge| {
            format!(
                "{{\"old\":{},\"new\":{},\"owner\":{}}}",
                quote(&purge.old.to_string()),
                quote(&purge.new.to_string()),
                quote(&purge.actor.to_string())
            )
        })
        .collect();
    format!(
        "{{\"schema\":{JSON_SCHEMA},\"number\":{},\"kind\":\"change\",\"time\":{},\"actor\":{},\"operation\":{},\
         \"worktree\":{},\"location\":{},\"former_owner\":{},\
         \"head\":{head},\
         \"working_copy\":{working_copy},\"branches\":[{}],\"tags\":[{}],\"remotes\":[{}],\
         \"receipt\":{receipt},\"purges\":[{}],\"purge_pending\":{pending},\
         \"took_effect\":{took_effect}}}",
        entry.number(),
        change.time(),
        quote(&change.actor().to_string()),
        quote(change.operation().as_str()),
        quote(change.worktree_name()),
        change.location().map_or_else(|| "null".to_owned(), quote),
        change
            .former_owner()
            .map_or_else(|| "null".to_owned(), |owner| quote(&owner.to_string())),
        branches.join(","),
        tags.join(","),
        remotes.join(","),
        purges.join(",")
    )
}
