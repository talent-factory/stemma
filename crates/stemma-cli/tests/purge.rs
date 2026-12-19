//! The command `stemma purge`, run as a process, as a person or an agent would run it (ADR-014):
//! the plan, which writes nothing, the purge with `--apply`, and `--resume` and `--abort` of a
//! purge that stopped.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use stemma_core::object::Blob;

use common::{ok, run, run_failing, Dir, Run, ACTOR};

const AGENT: &str = "agent bot model=m session=s sponsor=daniel";
const SECRET: &str = "key=hunter2";

fn secret() -> String {
    Blob::new(SECRET).id().to_string()
}

/// Every file below `.stemma` with its content, to show that nothing was written.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.join(".stemma")];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                found.push((entry.path(), fs::read(entry.path()).unwrap()));
            }
        }
    }
    found.sort();
    found
}

/// A repository with `a.txt` committed, then the secret in `key` committed.
fn with_secret() -> Dir {
    let dir = Dir::new();
    ok(dir.path(), &["init", "--actor", ACTOR]);
    fs::write(dir.path().join("a.txt"), "one").unwrap();
    ok(dir.path(), &["track", "a.txt", "--actor", ACTOR]);
    ok(dir.path(), &["commit", "-m", "first", "--actor", ACTOR]);
    fs::write(dir.path().join("key"), SECRET).unwrap();
    ok(dir.path(), &["track", "key", "--actor", ACTOR]);
    ok(dir.path(), &["commit", "-m", "second", "--actor", ACTOR]);
    dir
}

#[test]
fn the_plan_names_the_rewrites_the_moves_the_stubs_and_the_deletions_and_writes_nothing() {
    let dir = with_secret();
    let before = files(dir.path());

    let result = ok(dir.path(), &["purge", &secret(), "--actor", ACTOR]);

    let lines: Vec<&str> = result.stdout.lines().collect();
    assert_eq!(
        lines[0],
        format!("Would purge blob {}; nothing is written", secret())
    );
    let count = |prefix: &str| lines.iter().filter(|line| line.starts_with(prefix)).count();
    // The working copy that `track` saved with the secret, the commit that `commit` made of it,
    // and the new working copy after it. The counts follow how many commits `track` and `commit`
    // make; the deleted commits are the old sides of the rewrites.
    assert_eq!(count("    rewrite "), 3, "{}", result.stdout);
    assert_eq!(count("    working-copy  "), 1);
    assert_eq!(count("    branch main  "), 1);
    assert_eq!(count("    stub entries "), 1);
    assert_eq!(count("    delete commit "), 3);
    assert_eq!(count("    delete tree "), 1);
    assert_eq!(count("    delete blob "), 1);
    assert_eq!(
        lines.last(),
        Some(&"Run it with --apply; a purge cannot be undone")
    );
    assert_eq!(files(dir.path()), before, "nothing was written");
}

#[test]
fn an_agent_is_refused() {
    let dir = with_secret();
    let before = files(dir.path());
    let result = run(dir.path(), &["purge", &secret(), "--actor", AGENT]);
    assert_eq!(result.code, 1);
    assert!(
        result.stderr.contains("an agent may not purge"),
        "{}",
        result.stderr
    );
    assert_eq!(result.stdout, "");
    assert_eq!(files(dir.path()), before);
}

#[test]
fn an_unknown_blob_is_refused() {
    let dir = with_secret();
    let unknown = Blob::new("nothing").id().to_string();
    let result = run(dir.path(), &["purge", &unknown, "--actor", ACTOR]);
    assert_eq!(result.code, 1);
    assert_eq!(
        result.stderr,
        format!(
            "stemma: could not plan the purge, nothing was written: the object store has no \
             blob {unknown}\n"
        )
    );
}

#[test]
fn an_id_that_is_not_an_id_is_an_argument_error() {
    let dir = with_secret();
    let result = run(dir.path(), &["purge", "b3:short", "--actor", ACTOR]);
    assert_eq!(result.code, 2, "{}", result.stderr);
}

#[test]
fn the_actor_is_required() {
    let dir = with_secret();
    let result = run(dir.path(), &["purge", &secret()]);
    assert_eq!(result.code, 1);
    assert!(result.stderr.contains("no actor"), "{}", result.stderr);
}

/// The path of an object of the store.
fn object_path(dir: &Path, id: &str) -> PathBuf {
    let hex = id.strip_prefix("b3:").unwrap();
    dir.join(".stemma/objects/b3")
        .join(&hex[..2])
        .join(&hex[2..])
}

#[test]
fn a_tag_stops_the_purge_and_the_advice_of_the_refusal_works() {
    let dir = with_secret();
    ok(dir.path(), &["tag", "v1", "--actor", ACTOR]);

    // The plan names the tag and the command that deletes it, and writes nothing.
    let refused = run(dir.path(), &["purge", &secret(), "--actor", ACTOR]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("the tag `v1`") && refused.stderr.contains("stemma tag --delete"),
        "{}",
        refused.stderr
    );
    assert!(dir.path().join(".stemma/refs/tags/v1").is_file());

    // Follow the advice: delete the tag, purge, and set the tag again at the tip that is left.
    ok(dir.path(), &["tag", "--delete", "v1", "--actor", ACTOR]);
    ok(
        dir.path(),
        &["purge", &secret(), "--apply", "--actor", ACTOR],
    );
    ok(dir.path(), &["tag", "v1", "--actor", ACTOR]);
    assert!(dir.path().join(".stemma/refs/tags/v1").is_file());
    ok(dir.path(), &["op", "verify"]);
}

#[test]
fn move_tags_sets_the_tag_again_at_the_commit_that_the_purge_leaves() {
    let dir = with_secret();
    ok(dir.path(), &["tag", "v1", "--actor", ACTOR]);
    let before = std::fs::read_to_string(dir.path().join(".stemma/refs/tags/v1")).unwrap();

    // The plan shows the move, and writes nothing.
    let plan = ok(
        dir.path(),
        &["purge", &secret(), "--move-tags", "--actor", ACTOR],
    );
    assert!(plan.stdout.contains("    tag v1  "), "{}", plan.stdout);
    // The advice must work as it stands, so it names `--move-tags` too.
    assert_eq!(
        plan.stdout.lines().last(),
        Some("Run it with --apply --move-tags; a purge cannot be undone")
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".stemma/refs/tags/v1")).unwrap(),
        before
    );

    // Run exactly the options that the advice names; they must be enough.
    let hint = plan.stdout.lines().last().unwrap();
    let options = hint
        .strip_prefix("Run it with ")
        .and_then(|rest| rest.split(';').next())
        .unwrap_or_else(|| panic!("unexpected advice: {hint}"));
    let secret = secret();
    let mut args = vec!["purge", secret.as_str()];
    args.extend(options.split_whitespace());
    args.extend(["--actor", ACTOR]);
    let done = ok(dir.path(), &args);
    assert!(done.stdout.contains("    tag v1  "), "{}", done.stdout);
    let after = std::fs::read_to_string(dir.path().join(".stemma/refs/tags/v1")).unwrap();
    assert_ne!(after, before, "the tag points to the new commit");
    assert!(
        done.stdout.contains(&format!("-> {}", after.trim())),
        "{}",
        done.stdout
    );
    assert!(!object_path(dir.path(), before.trim()).exists());
    assert!(object_path(dir.path(), after.trim()).exists());

    // The entry counts the tag, in the text and in the JSON of the log, and the log is sound.
    let log = ok(dir.path(), &["op", "log"]);
    assert!(log.stdout.contains("  tags 1  "), "{}", log.stdout);
    let json = ok(dir.path(), &["op", "log", "--json"]);
    assert!(json.stdout.contains("\"tags\":1"), "{}", json.stdout);
    ok(dir.path(), &["op", "verify"]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".stemma/format")).unwrap(),
        "stemma-repository 27\n"
    );
}

#[test]
fn move_tags_does_not_go_with_resume_or_abort() {
    let dir = with_secret();
    for other in ["--resume", "--abort"] {
        let result = run(
            dir.path(),
            &["purge", other, "--move-tags", "--actor", ACTOR],
        );
        assert_eq!(result.code, 2, "{}", result.stderr);
    }
}

#[test]
fn apply_purges_the_blob_and_keeps_the_repository_at_format_4() {
    let dir = with_secret();
    // An anchor kept before the purge: the stubs keep the hashes, so it still holds after it.
    let before = ok(dir.path(), &["op", "verify"]);
    let kept = before
        .stdout
        .lines()
        .last()
        .and_then(|line| line.strip_prefix("anchor "))
        .unwrap()
        .to_owned();
    let result = ok(
        dir.path(),
        &["purge", &secret(), "--apply", "--actor", ACTOR],
    );
    let lines: Vec<&str> = result.stdout.lines().collect();
    assert!(
        lines[0].starts_with(&format!("Purged blob {} as entry ", secret())),
        "{}",
        result.stdout
    );
    // The file stays in the directory, so the purge names its path and says how to keep it out.
    let [.., delete, advice, path] = lines.as_slice() else {
        panic!("{}", result.stdout);
    };
    assert_eq!(*delete, format!("    delete blob {}", secret()));
    assert_eq!(
        *advice,
        "The secret was at these paths; a file that is still there is untracked now, but \
         `track .` saves it again, so name it in `.stemmaignore` or remove it:"
    );
    assert_eq!(*path, "    path key");
    assert!(lines.iter().any(|line| line.starts_with("    rewrite ")));
    assert!(
        !object_path(dir.path(), &secret()).exists(),
        "the blob is gone"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(".stemma/format")).unwrap(),
        "stemma-repository 27\n"
    );
    assert!(!dir.path().join(".stemma/purge-pending").exists());

    // The stubs keep the hashes of their entries, so the chain of the log holds.
    let verified = ok(dir.path(), &["op", "verify"]);
    assert!(
        verified.stdout.contains("the hash chain holds."),
        "{}",
        verified.stdout
    );
    ok(dir.path(), &["op", "verify", "--anchor", &kept]);

    // The log shows the stubs and the purge, and a restore of them is refused.
    let log = ok(dir.path(), &["op", "log"]);
    assert!(log.stdout.contains("purge"), "{}", log.stdout);
    assert!(log.stdout.contains("stub"), "{}", log.stdout);
    // Entry 4 saved the secret with `track`; it names a rewritten commit, so it is a stub now.
    let restore = run(
        dir.path(),
        &["op", "restore", "4", "--force", "--actor", ACTOR],
    );
    assert_eq!(restore.code, 1, "{}", restore.stderr);
    assert!(restore.stderr.contains("stub"), "{}", restore.stderr);

    // A second plan finds no blob, and the next commands work.
    let again = run(dir.path(), &["purge", &secret(), "--actor", ACTOR]);
    assert_eq!(again.code, 1);
    ok(dir.path(), &["status", "--actor", ACTOR]);
}

#[test]
fn an_agent_may_not_apply_resume_or_abort() {
    let dir = with_secret();
    let before = files(dir.path());
    for args in [
        vec!["purge", &secret(), "--apply"],
        vec!["purge", "--resume"],
        vec!["purge", "--abort"],
    ] {
        let mut args = args.clone();
        args.extend(["--actor", AGENT]);
        let result = run(dir.path(), &args);
        assert_eq!(result.code, 1, "{args:?}");
        assert!(
            result.stderr.contains("an agent may not purge"),
            "{}",
            result.stderr
        );
    }
    assert_eq!(files(dir.path()), before);
}

#[test]
fn resume_and_abort_without_a_purge_are_refused() {
    let dir = with_secret();
    for flag in ["--resume", "--abort"] {
        let result = run(dir.path(), &["purge", flag, "--actor", ACTOR]);
        assert_eq!(result.code, 1, "{flag}: {}", result.stderr);
        assert!(
            result.stderr.contains("no purge is pending"),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn the_modes_exclude_each_other_and_the_blob_is_required_otherwise() {
    let dir = with_secret();
    for args in [
        vec!["purge", "--apply"],
        vec!["purge", "--resume", "--abort"],
        vec!["purge", &secret(), "--resume"],
        vec!["purge", &secret(), "--apply", "--abort"],
    ] {
        let result = run(dir.path(), &args);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
    }
}

#[test]
fn a_writer_refuses_while_a_journal_exists_and_names_resume() {
    let dir = with_secret();
    fs::write(dir.path().join(".stemma/purge-pending"), "damaged").unwrap();
    fs::write(dir.path().join("a.txt"), "two").unwrap();
    // A writer is refused with code 1; a second purge finds the journal of another, code 3.
    for (args, code) in [
        (vec!["track", "a.txt"], 1),
        (vec!["commit", "-m", "more"], 1),
        (vec!["status"], 1),
        (vec!["op", "restore", "2"], 1),
        (vec!["purge", &secret(), "--apply"], 3),
    ] {
        let mut args = args.clone();
        args.extend(["--actor", ACTOR]);
        let result = run(dir.path(), &args);
        assert_eq!(result.code, code, "{args:?}: {}", result.stderr);
        assert!(
            result.stderr.contains("stemma purge --resume"),
            "{args:?}: {}",
            result.stderr
        );
    }
    // A journal that cannot be read stops the resume, and the journal stays.
    let result = run(dir.path(), &["purge", "--resume", "--actor", ACTOR]);
    assert_eq!(result.code, 3, "{}", result.stderr);
    assert!(
        result.stderr.contains("not the journal of a purge"),
        "{}",
        result.stderr
    );
}

/// Lets the directory of the log refuse a new entry, so that the purge stops at its entry after
/// the new objects are written, and returns the stopped run.
fn stop_at_the_entry(dir: &Path) -> Run {
    let oplog = dir.join(".stemma/oplog");
    run_failing(
        dir,
        &["purge", &secret(), "--apply", "--actor", ACTOR],
        &[("write", &oplog)],
    )
}

#[test]
fn a_purge_that_stopped_is_finished_by_resume() {
    let dir = with_secret();
    let stopped = stop_at_the_entry(dir.path());
    assert_eq!(stopped.code, 3, "{}", stopped.stderr);
    assert!(
        stopped.stderr.contains("the purge stopped at"),
        "{}",
        stopped.stderr
    );
    assert!(
        stopped.stderr.contains("stemma purge --abort"),
        "no entry is written, so it can be undone: {}",
        stopped.stderr
    );
    assert!(dir.path().join(".stemma/purge-pending").exists());
    assert!(
        object_path(dir.path(), &secret()).exists(),
        "nothing is lost yet"
    );

    let result = ok(dir.path(), &["purge", "--resume", "--actor", ACTOR]);
    assert!(
        result
            .stdout
            .starts_with(&format!("Finished the purge of blob {}", secret())),
        "{}",
        result.stdout
    );
    assert!(!object_path(dir.path(), &secret()).exists());
    assert!(!dir.path().join(".stemma/purge-pending").exists());
}

#[test]
fn a_purge_that_stopped_before_its_entry_is_undone_by_abort() {
    let dir = with_secret();
    let before: Vec<(PathBuf, Vec<u8>)> = files(dir.path())
        .into_iter()
        .filter(|(path, _)| !path.ends_with("format"))
        .collect();
    let stopped = stop_at_the_entry(dir.path());
    assert_eq!(stopped.code, 3, "{}", stopped.stderr);
    let result = ok(dir.path(), &["purge", "--abort", "--actor", ACTOR]);
    assert!(
        result
            .stdout
            .starts_with(&format!("Undid the purge of blob {}", secret())),
        "{}",
        result.stdout
    );
    let after: Vec<(PathBuf, Vec<u8>)> = files(dir.path())
        .into_iter()
        .filter(|(path, _)| !path.ends_with("format"))
        .collect();
    assert_eq!(
        after, before,
        "the repository is as it was, but for its format"
    );
}

#[test]
fn follow_without_a_recorded_purge_is_refused_and_writes_nothing() {
    let dir = with_secret();
    let before = files(dir.path());

    for apply in [false, true] {
        let mut args = vec!["purge", "--follow", "origin", "--actor", ACTOR];
        if apply {
            args.push("--apply");
        }
        let result = run(dir.path(), &args);
        assert_eq!(result.code, 1, "{}", result.stderr);
        assert!(
            result
                .stderr
                .contains("no fetch from `origin` recorded a purge of `main`"),
            "{}",
            result.stderr
        );
        assert_eq!(result.stdout, "");
    }
    assert_eq!(files(dir.path()), before);
}

#[test]
fn an_agent_may_not_follow_a_purge() {
    let dir = with_secret();
    let before = files(dir.path());

    let result = run(
        dir.path(),
        &["purge", "--follow", "origin", "--apply", "--actor", AGENT],
    );

    assert_eq!(result.code, 1);
    assert!(
        result.stderr.contains("an agent may not purge"),
        "{}",
        result.stderr
    );
    assert_eq!(files(dir.path()), before);
}

#[test]
fn follow_takes_no_blob_no_resume_and_no_remote() {
    let dir = with_secret();
    for args in [
        vec!["purge", &secret(), "--follow", "origin"],
        vec!["purge", "--follow", "origin", "--resume"],
        vec!["purge", "--follow", "origin", "--abort"],
        vec!["purge", "--follow", "origin", "--remote", "origin"],
    ] {
        let mut args = args.clone();
        args.extend(["--actor", ACTOR]);
        let result = run(dir.path(), &args);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
    }
}
