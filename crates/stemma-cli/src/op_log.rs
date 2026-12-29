//! The text of `stemma op log`: one entry for a person (ADR-011). The line of JSON for a program
//! is made by the layer (`stemma_api::op_log`).

use std::fmt::{Display, Write};

use stemma_core::calls::CallEntry;
use stemma_core::oplog::{Entry, Outcome, Record, CHECK, REMOTE_PIN};

pub(crate) use stemma_api::op_log::HeadValue;
pub(crate) use stemma_api::utc;

/// The value of a pointer as the log writes it: `-` if it does not exist.
pub(crate) fn value<T: Display>(value: Option<&T>) -> String {
    value.map_or_else(|| "-".to_owned(), ToString::to_string)
}

/// The ranges of the stubs of a purge as the command line writes them: `4-5, 7`, or `-` for none.
pub(crate) fn stubs_text(stubs: &[(u64, u64)]) -> String {
    if stubs.is_empty() {
        return "-".to_owned();
    }
    stubs
        .iter()
        .map(|(start, end)| {
            if start == end {
                start.to_string()
            } else {
                format!("{start}-{end}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// An entry of the call log for a person (ADR-037): a line with the number, the time, the actor,
/// the operation, the exit code, and the duration; an indented line with the process, the
/// binding, the worktree of a linked one, and the limit that the call met (ADR-038); a line with
/// the arguments that were given, a value that is not recorded as `-`; and a line with the
/// entries of the operation log that the call wrote. The last two are left out when they are
/// empty.
pub(crate) fn call_text(entry: &CallEntry) -> String {
    let mut out = format!(
        "{}  {}  {}  {}  code {}  {} ms\n    process {}  binding {}",
        entry.number(),
        utc(entry.time()),
        entry.actor(),
        entry.operation(),
        entry.code(),
        entry.duration_ms(),
        entry.process(),
        entry.binding()
    );
    if let Some(worktree) = entry.worktree() {
        let _ = write!(out, "  worktree {worktree}");
    }
    if let Some(limited) = entry.limited() {
        let _ = write!(out, "  limited {limited}");
    }
    out.push('\n');
    if !entry.arguments().is_empty() {
        let arguments: Vec<String> = entry
            .arguments()
            .iter()
            .map(|argument| format!("{} {}", argument.name(), argument.recorded().unwrap_or("-")))
            .collect();
        let _ = writeln!(out, "    arguments {}", arguments.join(", "));
    }
    if !entry.oplog().is_empty() {
        let _ = writeln!(out, "    oplog {}", stubs_text(entry.oplog()));
    }
    out
}

/// An entry for a person: a line with the number, the time, the actor, and the operation, then
/// one indented line for each pointer that moved, and a last line if the move did not take effect
/// or if that is not known. A stub has only the first line, with `(purged)` for the operation; a
/// purge has a second line with the count of commits and the stubs (ADR-014). `pending` says that
/// a purge lists the entry and has not replaced it yet, which a last line says.
pub fn text(entry: &Entry, outcome: Outcome, pending: bool) -> String {
    let head = |operation: &dyn Display| {
        format!(
            "{}  {}  {}  {operation}\n",
            entry.number(),
            utc(entry.time()),
            entry.actor()
        )
    };
    let change = match entry.record() {
        Record::Change(change) => change,
        Record::Stub(_) => return head(&"(purged)"),
        Record::Lease(lease) => {
            let mut out = head(&lease.kind().operation());
            let _ = write!(out, "    branch {}", lease.branch());
            if let Some(from) = lease.from() {
                let _ = write!(out, "  from {from}");
            }
            if let Some(expires) = lease.expires() {
                let _ = write!(out, "  expires {}", utc(expires));
            }
            if let Some(reason) = lease.reason() {
                let _ = write!(out, "  reason {}", reason.escape_debug());
            }
            out.push('\n');
            return out;
        }
        Record::Pull(pull) => {
            let mut out = head(&pull.kind().operation());
            if let Some(branch) = pull.branch() {
                let _ = write!(out, "    branch {branch}");
            }
            if let Some(number) = pull.pull() {
                let _ = write!(out, "    pull {number}");
            }
            if let Some(opening) = pull.opening() {
                let _ = write!(out, "  opening {opening}");
            }
            if let Some(commit) = pull.commit() {
                let _ = write!(out, "  commit {commit}");
            }
            for reviewer in pull.reviewers() {
                let _ = write!(out, "  reviewer {reviewer}");
            }
            if let Some(repairs) = pull.repairs() {
                let _ = write!(out, "  repairs {repairs}");
            }
            out.push('\n');
            return out;
        }
        Record::RemotePin(pin) => {
            let mut out = head(&REMOTE_PIN);
            let _ = write!(out, "    remote {}", pin.remote());
            match pin.old() {
                Some(old) => {
                    let _ = write!(out, "  old {}", old.fingerprint());
                }
                None => out.push_str("  old -"),
            }
            let _ = write!(out, "  new {}", pin.new_key().fingerprint());
            out.push('\n');
            return out;
        }
        Record::RemoteConfig(remote) => {
            let mut out = head(&remote.kind().operation());
            let config = remote.config();
            let _ = write!(
                out,
                "    remote {}  address {}",
                remote.remote(),
                config.address
            );
            match &config.hub_key {
                Some(key) => {
                    let _ = write!(out, "  key {}", key.fingerprint());
                }
                None => out.push_str("  key -"),
            }
            out.push('\n');
            for (name, value) in remote.refs() {
                let _ = writeln!(out, "    {name} {} -", value.commit);
            }
            return out;
        }
        Record::Check(check) => {
            let mut out = head(&CHECK);
            let _ = write!(out, "    commit {}", check.commit());
            match check.base() {
                Some(base) => {
                    let _ = write!(out, "  base {base}");
                }
                None => out.push_str("  base -"),
            }
            let _ = write!(out, "  result {}", check.result().name());
            out.push('\n');
            return out;
        }
        Record::Purge(purge) => {
            // The tags are named only when the purge moved some, so that an entry from before
            // them reads as before.
            let tags = match purge.tags() {
                0 => String::new(),
                count => format!("  tags {count}"),
            };
            return format!(
                "{}    commits {}{tags}  stubs {}\n",
                head(&"purge"),
                purge.commits(),
                stubs_text(purge.stubs())
            );
        }
    };
    let mut out = head(change.operation());
    // The main worktree is left out, so that a repository without linked worktrees reads as
    // before.
    if let Some(worktree) = change.worktree() {
        let _ = match change.location() {
            Some(location) => writeln!(
                out,
                "    worktree {}  {}",
                worktree.escape_debug(),
                location.escape_debug()
            ),
            None => writeln!(out, "    worktree {}", worktree.escape_debug()),
        };
        if let Some(owner) = change.former_owner() {
            let _ = writeln!(
                out,
                "    former owner  {}",
                owner.to_string().escape_debug()
            );
        }
    }
    let mut line = |name: String, old: String, new: String| {
        // Writing to a string does not fail.
        let _ = writeln!(out, "    {name}  {old} -> {new}");
    };
    if let Some(head) = change.head() {
        line(
            "head".into(),
            value(head.before().map(HeadValue).as_ref()),
            value(head.after().map(HeadValue).as_ref()),
        );
    }
    if let Some(moved) = change.working_copy() {
        line(
            "working-copy".into(),
            value(moved.before()),
            value(moved.after()),
        );
    }
    for (name, moved) in change.branches() {
        line(
            format!("branch {}", name.to_string().escape_debug()),
            value(moved.before()),
            value(moved.after()),
        );
    }
    for (name, moved) in change.tags() {
        line(
            format!("tag {}", name.to_string().escape_debug()),
            value(moved.before()),
            value(moved.after()),
        );
    }
    // A remote reference shows its commit; the record entry is in the entry itself.
    for (name, moved) in change.remotes() {
        line(
            format!("remote {}", name.to_string().escape_debug()),
            value(moved.before().map(|reference| &reference.commit)),
            value(moved.after().map(|reference| &reference.commit)),
        );
    }
    // The receipt of the hub that the entry `push` names (STEMMA-309).
    if let Some(receipt) = change.receipt() {
        let _ = writeln!(out, "    receipt {}  {}", receipt.number, receipt.hash);
    }
    // A purge of `main` on the hub that the entry `fetch` recognized (STEMMA-386), or that the
    // entry `push` of `purge --remote` made (STEMMA-389).
    for purge in change.purges() {
        let _ = writeln!(
            out,
            "    purge of main  {} -> {}  by {}",
            purge.old, purge.new, purge.actor
        );
    }
    match outcome {
        Outcome::Took => {}
        Outcome::NotTaken => out.push_str("    ! the move did not take effect\n"),
        Outcome::Unknown => out.push_str("    ? it is not known whether the move took effect\n"),
    }
    if pending {
        out.push_str("    ! a purge lists this entry and has not finished\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use stemma_api::json::quote;
    use stemma_api::op_log::json;

    #[test]
    fn the_time_is_utc_and_handles_the_epoch_and_leap_days() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn a_string_is_quoted_for_json() {
        assert_eq!(quote("a\"b\\c\nd"), "\"a\\\"b\\\\c\\u000ad\"");
        assert_eq!(quote("ä"), "\"ä\"");
    }

    fn lease_entry() -> Entry {
        let text = "stemma-oplog 3\nnumber 5\ntime 1700000000\nactor human mia\nprevious -\n\
                    operation lease-takeover\nbranch feature/x\nfrom human daniel\n\
                    expires 1700003600\nreason expired\n";
        Entry::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn a_lease_entry_shows_its_branch_actors_and_reason() {
        assert_eq!(
            text(&lease_entry(), Outcome::Unknown, false),
            "5  2023-11-14T22:13:20Z  human mia  lease-takeover\n    branch feature/x  \
             from human daniel  expires 2023-11-14T23:13:20Z  reason expired\n"
        );
    }

    #[test]
    fn a_lease_entry_has_its_own_kind_in_json() {
        assert_eq!(
            json(&lease_entry(), Outcome::Unknown, false),
            "{\"schema\":1,\"number\":5,\"kind\":\"lease\",\"time\":1700000000,\
             \"actor\":\"human mia\",\"operation\":\"lease-takeover\",\"branch\":\"feature/x\",\
             \"from\":\"human daniel\",\"expires\":1700003600,\"reason\":\"expired\"}"
        );
        let text = "stemma-oplog 3\nnumber 6\ntime 1700000000\nactor human mia\nprevious -\n\
                    operation lease-release\nbranch main\n";
        let release = Entry::parse(text.as_bytes()).unwrap();
        let line = json(&release, Outcome::Unknown, false);
        assert!(
            line.ends_with("\"branch\":\"main\",\"from\":null,\"expires\":null,\"reason\":null}"),
            "{line}"
        );
    }

    #[test]
    fn a_fetch_entry_names_a_purge_of_the_hub_in_text_and_json() {
        let old = "b3:1d719c9e1d926eb0f33467406bf50911eca1d59f976105abd3eb5ccfaabdeed9";
        let new = "b3:4feb2d73a2c706e33c2a71f6f03cbfb48f0a20b48567936fca293159e7e3b32c";
        let hash = "b3:5d0e8a1f3c2b4d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c47a21";
        let text = format!(
            "stemma-oplog 3\nnumber 7\ntime 1700000000\nactor human ana\nprevious -\n\
             operation fetch\nremote remotes/origin/heads/main {old} {hash} {new} {hash}\n\
             purge {old} {new} human daniel\n"
        );
        let entry = Entry::parse(text.as_bytes()).unwrap();
        let shown = super::text(&entry, Outcome::Took, false);
        assert!(
            shown.ends_with(&format!(
                "    purge of main  {old} -> {new}  by human daniel\n"
            )),
            "{shown}"
        );
        let line = json(&entry, Outcome::Took, false);
        assert!(
            line.contains(&format!(
                "\"purges\":[{{\"old\":\"{old}\",\"new\":\"{new}\",\"owner\":\"human daniel\"}}]"
            )),
            "{line}"
        );
    }

    #[test]
    fn a_push_entry_names_its_receipt_in_text_and_json() {
        let commit = "b3:1d719c9e1d926eb0f33467406bf50911eca1d59f976105abd3eb5ccfaabdeed9";
        let hash = "b3:5d0e8a1f3c2b4d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c47a21";
        let text = format!(
            "stemma-oplog 3\nnumber 4\ntime 1700000000\nactor human daniel\nprevious -\n\
             operation push\nremote remotes/origin/heads/main - - {commit} {hash}\n\
             receipt 4 {hash}\n"
        );
        let entry = Entry::parse(text.as_bytes()).unwrap();
        assert!(
            super::text(&entry, Outcome::Took, false)
                .ends_with(&format!("    receipt 4  {hash}\n")),
            "{}",
            super::text(&entry, Outcome::Took, false)
        );
        let line = json(&entry, Outcome::Unknown, false);
        assert!(
            line.contains(&format!("\"receipt\":{{\"number\":4,\"hash\":\"{hash}\"}}")),
            "{line}"
        );
    }

    #[test]
    fn a_pull_entry_shows_its_branch_commit_and_reviewers() {
        let commit = "b3:1d719c9e1d926eb0f33467406bf50911eca1d59f976105abd3eb5ccfaabdeed9";
        let text = format!(
            "stemma-oplog 3\nnumber 7\ntime 1700000000\nactor human mia\nprevious -\n\
             operation pr-open\nbranch feature/x\ncommit {commit}\nreviewer human daniel\n"
        );
        let open = Entry::parse(text.as_bytes()).unwrap();
        assert_eq!(
            super::text(&open, Outcome::Unknown, false),
            format!(
                "7  2023-11-14T22:13:20Z  human mia  pr-open\n    branch feature/x  commit \
                 {commit}  reviewer human daniel\n"
            )
        );
        assert_eq!(
            json(&open, Outcome::Unknown, false),
            format!(
                "{{\"schema\":1,\"number\":7,\"kind\":\"pull\",\"time\":1700000000,\
                 \"actor\":\"human mia\",\"operation\":\"pr-open\",\"branch\":\"feature/x\",\
                 \"pull\":null,\"opening\":null,\"commit\":\"{commit}\",\
                 \"reviewers\":[\"human daniel\"],\"repairs\":null}}"
            )
        );
        let text = "stemma-oplog 3\nnumber 8\ntime 1700000000\nactor human mia\nprevious -\n\
                    operation pr-close\npull 7\n";
        let close = Entry::parse(text.as_bytes()).unwrap();
        assert_eq!(
            super::text(&close, Outcome::Unknown, false),
            "8  2023-11-14T22:13:20Z  human mia  pr-close\n    pull 7\n"
        );
        let line = json(&close, Outcome::Unknown, false);
        assert!(
            line.ends_with(
                "\"branch\":null,\"pull\":7,\"opening\":null,\"commit\":null,\"reviewers\":[],\
                 \"repairs\":null}"
            ),
            "{line}"
        );
        // Since the format 24 a closing names the opening of its pull request (STEMMA-331).
        let opening = format!("b3:{}", "5e".repeat(32));
        let text = format!(
            "stemma-oplog 3\nnumber 9\ntime 1700000000\nactor human mia\nprevious -\n\
             operation pr-close\npull 7\nopening {opening}\n"
        );
        let close = Entry::parse(text.as_bytes()).unwrap();
        assert_eq!(
            super::text(&close, Outcome::Unknown, false),
            format!(
                "9  2023-11-14T22:13:20Z  human mia  pr-close\n    pull 7  opening {opening}\n"
            )
        );
        let line = json(&close, Outcome::Unknown, false);
        assert!(
            line.contains(&format!("\"pull\":7,\"opening\":\"{opening}\",")),
            "{line}"
        );
    }

    #[test]
    fn a_check_entry_shows_its_commit_base_and_result() {
        let commit = "b3:1d719c9e1d926eb0f33467406bf50911eca1d59f976105abd3eb5ccfaabdeed9";
        let base = "b3:4feb2d73a2c706e33c2a71f6f03cbfb48f0a20b48567936fca293159e7e3b32c";
        let text = format!(
            "stemma-oplog 3\nnumber 9\ntime 1700000000\nactor human mia\nprevious -\n\
             operation check\nversion 1\ncommit {commit}\nbase {base}\nresult pass\n"
        );
        let run = Entry::parse(text.as_bytes()).unwrap();
        assert_eq!(
            super::text(&run, Outcome::Unknown, false),
            format!(
                "9  2023-11-14T22:13:20Z  human mia  check\n    commit {commit}  base {base}  \
                 result pass\n"
            )
        );
        assert_eq!(
            json(&run, Outcome::Unknown, false),
            format!(
                "{{\"schema\":1,\"number\":9,\"kind\":\"check\",\"time\":1700000000,\
                 \"actor\":\"human mia\",\"operation\":\"check\",\"commit\":\"{commit}\",\
                 \"base\":\"{base}\",\"result\":\"pass\"}}"
            )
        );
        let tip = text
            .replace(&format!("base {base}"), "base -")
            .replace("pass", "fail");
        let line = json(
            &Entry::parse(tip.as_bytes()).unwrap(),
            Outcome::Unknown,
            false,
        );
        assert!(
            line.ends_with("\"base\":null,\"result\":\"fail\"}"),
            "{line}"
        );
    }

    #[test]
    fn a_pinning_of_the_key_of_a_hub_shows_the_fingerprints_and_the_keys() {
        let old =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBukB1t3yeP7Ps3hXNr1Ih88EDc+Yj97Dh73Y2awr3E3";
        let new =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEgHWll+choVbi4Hmd5cwMUyTcbn6vHN1GJQho7FMhXd";
        let text = format!(
            "stemma-oplog 3\nnumber 4\ntime 1700000000\nactor human daniel\nprevious -\n\
             operation remote-pin\nremote origin\nold {old}\nnew {new}\n"
        );
        let entry = Entry::parse(text.as_bytes()).unwrap();
        let shown = super::text(&entry, Outcome::Unknown, false);
        assert_eq!(
            shown,
            "4  2023-11-14T22:13:20Z  human daniel  remote-pin\n    remote origin  old \
             SHA256:bypXheKaWn8wIPoKqXYeKJ+WUQ/jJEr8dX87zwFmXtc  new \
             SHA256:B8JSQsDUxln206lXjAC0EGoeZM26uKDIrXLuTIeUh1s\n"
        );
        assert_eq!(
            json(&entry, Outcome::Unknown, false),
            format!(
                "{{\"schema\":1,\"number\":4,\"kind\":\"remote-pin\",\"time\":1700000000,\
                 \"actor\":\"human daniel\",\"operation\":\"remote-pin\",\"remote\":\"origin\",\
                 \"old\":\"{old}\",\"new\":\"{new}\"}}"
            )
        );
        let unset = text.replace(&format!("old {old}"), "old -");
        let line = json(
            &Entry::parse(unset.as_bytes()).unwrap(),
            Outcome::Unknown,
            false,
        );
        assert!(line.contains("\"old\":null,"), "{line}");
        let shown = super::text(
            &Entry::parse(unset.as_bytes()).unwrap(),
            Outcome::Unknown,
            false,
        );
        assert!(shown.contains("  old -  new "), "{shown}");
    }
}
