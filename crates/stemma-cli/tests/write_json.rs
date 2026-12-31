//! `--json` of the writes that the MCP server offers as tools (ADR-035, decision 3; ADR-034,
//! decision 2): `track`, `branch NAME`, `switch`, `merge`, and `rebase`. A conflict after a merge
//! or a rebase is a result with code 0, and its paths are listed as `status --json` lists them
//! (ADR-039, decision 7).

mod common;

use common::{hold_the_lock, ok, repository, run, track_ok, write, Dir, ACTOR};

/// The ID of the commit that a line `Committed b3:… on …` names.
fn committed(output: &str) -> String {
    output
        .split_whitespace()
        .find(|word| word.starts_with("b3:"))
        .expect("the output names the commit")
        .to_owned()
}

/// The one JSON object of `output`, as its line.
fn object(output: &str) -> String {
    assert_eq!(output.lines().count(), 1, "{output}");
    output.trim_end().to_owned()
}

/// The JSON text of the field `name` of the object `line`: a list up to its closing bracket, any
/// other value up to the next comma or the end of the object. The objects of these commands have
/// no comma inside a string but in a path, and the fixture has none.
fn field<'a>(line: &'a str, name: &str) -> &'a str {
    let key = format!("\"{name}\":");
    let start = line
        .find(&key)
        .unwrap_or_else(|| panic!("{line} has no {name}"))
        + key.len();
    let rest = &line[start..];
    let end = if rest.starts_with('[') {
        let mut depth = 0;
        rest.char_indices()
            .find_map(|(at, c)| {
                match c {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(at + 1)
            })
            .unwrap()
    } else {
        rest.find([',', '}']).unwrap()
    };
    &rest[..end]
}

/// A commit ID as a JSON string.
fn quoted(id: &str) -> String {
    format!("\"{id}\"")
}

/// The conflict of the fixture, as `status --json` lists it.
const CONFLICT: &str = r#"[{"path":"a.txt","sides":2}]"#;

/// A repository whose branches conflict: the first commit has `a.txt` with the lines `a`, `b`,
/// `c`; `main` changes `b` to `Y`, and `feature`, checked out, changes it to `B`. Returns the
/// IDs of the first commit and of the tips of `main` and `feature`.
fn fixture() -> (Dir, [String; 3]) {
    let dir = repository();
    let path = dir.path();
    write(path, "a.txt", "a\nb\nc\n");
    track_ok(path, "a.txt");
    let first = committed(&ok(path, &["commit", "--actor", ACTOR, "-m", "first"]).stdout);
    ok(path, &["branch", "feature", "--actor", ACTOR]);
    write(path, "a.txt", "a\nY\nc\n");
    let main = committed(&ok(path, &["commit", "--actor", ACTOR, "-m", "main"]).stdout);
    ok(path, &["switch", "feature", "--actor", ACTOR]);
    write(path, "a.txt", "a\nB\nc\n");
    let feature = committed(&ok(path, &["commit", "--actor", ACTOR, "-m", "feature"]).stdout);
    (dir, [first, main, feature])
}

#[test]
fn track_branch_and_switch_write_one_object() {
    let (dir, [first, main, _]) = fixture();
    let path = dir.path();
    write(path, "c.txt", "c\n");
    let tracked = ok(path, &["track", "c.txt", "--json", "--actor", ACTOR]).stdout;
    assert_eq!(tracked, "{\"schema\":1,\"added\":[\"c.txt\"]}\n");
    // A file that is tracked already is not added again.
    let again = ok(path, &["track", "c.txt", "--json", "--actor", ACTOR]).stdout;
    assert_eq!(again, "{\"schema\":1,\"added\":[]}\n");

    let created = ok(
        path,
        &["branch", "side", &first, "--json", "--actor", ACTOR],
    )
    .stdout;
    assert_eq!(
        created,
        format!("{{\"schema\":1,\"branch\":\"side\",\"commit\":\"{first}\"}}\n")
    );

    let switched = object(&ok(path, &["switch", "side", "--json", "--actor", ACTOR]).stdout);
    let head = object(&ok(path, &["log", "--json", "-n", "1"]).stdout);
    // `track` saved c.txt already, so the switch takes no snapshot of its own.
    assert_eq!(
        switched,
        format!(
            "{{\"schema\":1,\"already_on\":false,\"branch\":\"side\",\"commit\":{},\
             \"working_copy\":{},\"snapshot\":null,\"entry\":{},\"changes\":\"carried\",\
             \"conflicts\":[]}}",
            quoted(&first),
            field(&head, "commit"),
            field(&switched, "entry")
        )
    );
    let entry: u64 = field(&switched, "entry").parse().unwrap();

    let on = object(&ok(path, &["switch", "side", "--json", "--actor", ACTOR]).stdout);
    assert_eq!(
        on,
        "{\"schema\":1,\"already_on\":true,\"branch\":\"side\",\"commit\":null,\
         \"working_copy\":null,\"snapshot\":null,\"entry\":null,\"changes\":\"none\",\
         \"conflicts\":[]}"
    );

    let detached = ok(
        path,
        &["switch", "--detach", "main", "--json", "--actor", ACTOR],
    )
    .stdout;
    let detached = object(&detached);
    assert_eq!(field(&detached, "branch"), "null", "{detached}");
    assert_eq!(field(&detached, "commit"), quoted(&main));
    assert_eq!(field(&detached, "entry"), (entry + 1).to_string());

    // `--dry-run` writes a plan, which has no object.
    let refused = run(
        path,
        &["switch", "side", "--dry-run", "--json", "--actor", ACTOR],
    );
    assert_eq!(refused.code, 2, "{}", refused.stderr);
}

#[test]
fn a_conflict_after_a_merge_is_code_0_with_the_paths_of_status() {
    let (dir, [_, main, _]) = fixture();
    let path = dir.path();
    ok(path, &["switch", "main", "--actor", ACTOR]);
    let merged = object(&ok(path, &["merge", "feature", "--json", "--actor", ACTOR]).stdout);
    assert_eq!(field(&merged, "up_to_date"), "false");
    assert_eq!(field(&merged, "branch"), "\"main\"");
    assert_eq!(field(&merged, "kind"), "\"merge-commit\"");
    assert_ne!(field(&merged, "commit"), quoted(&main));
    assert_eq!(field(&merged, "conflicts"), CONFLICT);
    let status = object(&ok(path, &["status", "--json", "--actor", ACTOR]).stdout);
    assert_eq!(field(&status, "conflicts"), CONFLICT);

    let again = object(&ok(path, &["merge", "feature", "--json", "--actor", ACTOR]).stdout);
    assert_eq!(
        again,
        "{\"schema\":1,\"up_to_date\":true,\"branch\":null,\"kind\":null,\"commit\":null,\
         \"working_copy\":null,\"snapshot\":null,\"entry\":null,\"conflicts\":[]}"
    );
}

#[test]
fn a_conflict_after_a_rebase_is_code_0_with_the_paths_of_status() {
    let (dir, [_, main, feature]) = fixture();
    let path = dir.path();
    let rebased = object(&ok(path, &["rebase", "main", "--json", "--actor", ACTOR]).stdout);
    assert_eq!(field(&rebased, "up_to_date"), "false");
    assert_eq!(field(&rebased, "branch"), "\"feature\"");
    assert_eq!(field(&rebased, "old_tip"), quoted(&feature));
    // One commit replayed, on `main`, with the conflict, which the working copy carries on.
    assert_eq!(
        field(&rebased, "replayed"),
        format!(
            "[{{\"commit\":{},\"conflicts\":{CONFLICT}}}]",
            field(&rebased, "new_tip")
        )
    );
    assert_eq!(field(&rebased, "conflicts"), CONFLICT);
    let status = object(&ok(path, &["status", "--json", "--actor", ACTOR]).stdout);
    assert_eq!(field(&status, "conflicts"), CONFLICT);

    let again = object(&ok(path, &["rebase", &main, "--json", "--actor", ACTOR]).stdout);
    assert_eq!(field(&again, "up_to_date"), "true");
    assert_eq!(field(&again, "replayed"), "[]");
}

#[test]
fn a_held_lock_writes_the_cause_as_the_last_line() {
    let (dir, _) = fixture();
    let path = dir.path();
    hold_the_lock(path);
    for args in [
        &["switch", "main", "--json", "--actor", ACTOR][..],
        &["merge", "main", "--json", "--actor", ACTOR],
        &["rebase", "main", "--json", "--actor", ACTOR],
        &["branch", "side", "--json", "--actor", ACTOR],
    ] {
        let failed = run(path, args);
        assert_eq!(failed.code, 6, "{args:?}: {}", failed.stderr);
        // The cause is the only line: nothing was made before the failure.
        assert!(
            object(&failed.stdout).starts_with("{\"schema\":1,\"cause\":{\"kind\":\"locked\""),
            "{args:?}: {}",
            failed.stdout
        );
    }
}
