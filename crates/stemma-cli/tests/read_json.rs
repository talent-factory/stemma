//! `--json` and `--limit` of the reads that the MCP server offers as tools (ADR-035, decisions 3
//! and 8): `branch`, `tag`, `worktree list`, `remote list`, `lease show`, `pr list`,
//! `check list`, `op verify`, and `diff`.

mod common;

use common::{ok, repository, run, track_ok, write, Dir, ACTOR};

/// The ID of the commit that a line `Committed b3:… on …` names.
fn committed(output: &str) -> String {
    output
        .split_whitespace()
        .find(|word| word.starts_with("b3:"))
        .expect("the output names the commit")
        .to_owned()
}

/// A repository with `main` at the first commit, the branch `feature` at the second, checked
/// out, the branch `zeta` and the tag `v1` at the first, a pull request of `feature`, and the
/// check results fail for the first commit and pass for the second.
fn fixture() -> (Dir, String, String) {
    let dir = repository();
    let path = dir.path();
    write(path, "a.txt", "a\nb\nc\n");
    track_ok(path, "a.txt");
    let first = committed(&ok(path, &["commit", "--actor", ACTOR, "-m", "first"]).stdout);
    ok(path, &["switch", "-c", "feature", "--actor", ACTOR]);
    write(path, "a.txt", "a\nB\nc\n");
    let second = committed(&ok(path, &["commit", "--actor", ACTOR, "-m", "second"]).stdout);
    ok(path, &["branch", "zeta", &first, "--actor", ACTOR]);
    ok(path, &["tag", "v1", &first, "--actor", ACTOR]);
    ok(path, &["pr", "open", "feature", "--actor", ACTOR]);
    for (commit, result) in [(&first, "fail"), (&second, "pass")] {
        ok(
            path,
            &[
                "check", "record", commit, "--result", result, "--actor", ACTOR,
            ],
        );
    }
    (dir, first, second)
}

#[test]
fn the_lists_write_one_object_per_item_and_a_limit_keeps_the_items_of_its_order() {
    let (dir, first, second) = fixture();
    let path = dir.path();
    let branches = ok(path, &["branch", "--json"]).stdout;
    let lines: Vec<&str> = branches.lines().collect();
    assert_eq!(lines.len(), 3, "{branches}");
    assert!(
        lines[0].starts_with(&format!(
            "{{\"schema\":1,\"branch\":\"feature\",\"current\":true,\"commit\":\"{second}\""
        )),
        "{branches}"
    );
    assert!(lines[0].ends_with(",\"message\":\"second\"}"), "{branches}");
    // The first ones by name.
    let limited = ok(path, &["branch", "--json", "-n", "2"]).stdout;
    assert_eq!(limited, format!("{}\n{}\n", lines[0], lines[1]));
    let text = ok(path, &["branch", "--limit", "1"]).stdout;
    assert!(text.starts_with("* feature "), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");

    let tags = ok(path, &["tag", "--json", "--limit", "1"]).stdout;
    assert_eq!(
        tags,
        format!("{{\"schema\":1,\"tag\":\"v1\",\"commit\":\"{first}\"}}\n")
    );

    let worktrees = ok(path, &["worktree", "list", "--json"]).stdout;
    assert!(
        worktrees.starts_with("{\"schema\":1,\"worktree\":\"main\",\"path\":")
            && worktrees
                .contains(",\"branch\":\"feature\",\"detached\":null,\"owner\":\"human daniel\"}"),
        "{worktrees}"
    );
    assert_eq!(ok(path, &["remote", "list", "--limit", "1"]).stdout, "");

    let pulls = ok(path, &["pr", "list", "--json", "--limit", "1"]).stdout;
    assert!(
        pulls.starts_with("{\"schema\":1,\"pull\":")
            && pulls.contains(&format!(
                "\"branch\":\"feature\",\"head\":\"{second}\",\"state\":\"open\",\
                 \"opener\":\"human daniel\",\"repository\":null,\"approvals\":{{\"count\":0,"
            )),
        "{pulls}"
    );

    // The newest result only, the pass of the second commit.
    let checks = ok(path, &["check", "list", "--json", "-n", "1"]).stdout;
    assert_eq!(checks.lines().count(), 1, "{checks}");
    assert!(
        checks.contains(&format!(
            "\"result\":\"pass\",\"commit\":\"{second}\",\"base\":null,\
             \"writer\":\"human daniel\",\"stand_in\":false}}"
        )),
        "{checks}"
    );
    let all = ok(path, &["check", "list", "--json"]).stdout;
    assert_eq!(all.lines().nth(1), checks.lines().next(), "{all}");
}

#[test]
fn json_and_limit_belong_to_the_list_of_branch_and_tag() {
    let dir = repository();
    for args in [
        &["branch", "-d", "x", "--json"][..],
        &["branch", "x", "--limit", "1"],
        &["branch", "-d", "x", "--limit", "1"],
        &["tag", "v1", "--limit", "1"],
        &["op", "verify", "--json", "--hub", "origin"],
        &["diff", "--json", "--tui"],
        &["pr", "list", "--limit", "0"],
    ] {
        let result = run(dir.path(), args);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
    }
}

#[test]
fn lease_show_and_op_verify_write_one_object() {
    let (dir, _, _) = fixture();
    let path = dir.path();
    let lease = ok(path, &["lease", "show", "feature", "--json"]).stdout;
    assert_eq!(
        lease,
        "{\"schema\":1,\"branch\":\"feature\",\"holder\":null,\"acquired\":null,\
         \"expires\":null,\"expired\":false}\n"
    );
    let verified = ok(path, &["op", "verify", "--json"]).stdout;
    assert!(
        verified.starts_with("{\"schema\":1,\"entries\":")
            && verified.contains(
                ",\"chain_start\":1,\"checked\":null,\"proofs\":null,\"statements\":{\"statements\":3,"
            ),
        "{verified}"
    );
    // The anchor of the newest entry, as the text names it.
    let text = ok(path, &["op", "verify"]).stdout;
    let anchor = text
        .lines()
        .find_map(|line| line.strip_prefix("anchor "))
        .unwrap();
    assert!(
        verified.ends_with(&format!(",\"anchor\":\"{anchor}\"}}\n")),
        "{verified}"
    );
    let checked = ok(path, &["op", "verify", "--json", "--anchor", anchor]).stdout;
    assert!(
        checked.contains(&format!("\"checked\":\"{anchor}\"")),
        "{checked}"
    );
}

#[test]
fn diff_writes_its_hunks_as_one_object() {
    let (dir, first, second) = fixture();
    let path = dir.path();
    let diff = ok(path, &["diff", "--json", "--actor", ACTOR, &first, &second]).stdout;
    let expected = format!(
        "{{\"schema\":1,\"old\":{{\"commit\":\"{first}\",\"working_copy\":false}},\
         \"new\":{{\"commit\":\"{second}\",\"working_copy\":false}},\"entry\":null,\
         \"differs\":true,\"files\":[{{\"path\":\"a.txt\",\"old_exists\":true,\
         \"new_exists\":true,\"conflict\":false,\"content\":\"text\",\"hunks\":[\
         {{\"old_start\":0,\"old_len\":3,\"new_start\":0,\"new_len\":3,\"lines\":[\
         {{\"kind\":\"context\",\"old\":1,\"new\":1,\"text\":\"a\\u000a\"}},\
         {{\"kind\":\"delete\",\"old\":2,\"new\":null,\"text\":\"b\\u000a\"}},\
         {{\"kind\":\"insert\",\"old\":null,\"new\":2,\"text\":\"B\\u000a\"}},\
         {{\"kind\":\"context\",\"old\":3,\"new\":3,\"text\":\"c\\u000a\"}}]}}]}}]}}\n"
    );
    assert_eq!(diff, expected);
    // `--exit-code` keeps its code with `--json`.
    let result = run(
        path,
        &[
            "diff",
            "--json",
            "--exit-code",
            "--actor",
            ACTOR,
            &first,
            &second,
        ],
    );
    assert_eq!(result.code, 4, "{}", result.stderr);
    assert_eq!(result.stdout, expected);
    // Against the working copy: the snapshot is the new side, and nothing differs.
    let clean = ok(path, &["diff", "--json", "--actor", ACTOR]).stdout;
    assert!(
        clean.contains(&format!(
            "\"old\":{{\"commit\":\"{second}\",\"working_copy\":false}},\
             \"new\":{{\"commit\":\""
        )) && clean
            .ends_with(",\"working_copy\":true},\"entry\":null,\"differs\":false,\"files\":[]}\n"),
        "{clean}"
    );
}

/// The number of the pull request that a line of `pr list --json` names.
fn pull_number(line: &str) -> String {
    let rest = line
        .split("\"pull\":")
        .nth(1)
        .expect("the line names the pull request");
    rest.split(',').next().unwrap().to_owned()
}

#[test]
fn pr_list_keeps_the_newest_and_an_ended_pull_request_has_no_approvals() {
    let (dir, _, second) = fixture();
    let path = dir.path();
    ok(path, &["branch", "gamma", &second, "--actor", ACTOR]);
    ok(path, &["pr", "open", "gamma", "--actor", ACTOR]);
    let before = ok(path, &["pr", "list", "--json"]).stdout;
    let feature = pull_number(before.lines().next().unwrap());
    ok(path, &["pr", "close", &feature, "--actor", ACTOR]);

    let all = ok(path, &["pr", "list", "--json"]).stdout;
    let lines: Vec<&str> = all.lines().collect();
    assert_eq!(lines.len(), 2, "{all}");
    assert!(
        lines[0].contains("\"branch\":\"feature\"")
            && lines[0].contains("\"state\":\"closed\"")
            && lines[0].ends_with(",\"approvals\":null}"),
        "{all}"
    );
    assert!(
        lines[1].contains("\"branch\":\"gamma\"")
            && lines[1].contains("\"state\":\"open\"")
            && lines[1].ends_with(
                ",\"approvals\":{\"count\":0,\"void\":0,\"other_head\":0,\"error\":null}}"
            ),
        "{all}"
    );
    // The newest one, not the first.
    let newest = ok(path, &["pr", "list", "--json", "-n", "1"]).stdout;
    assert_eq!(newest, format!("{}\n", lines[1]));
}

#[test]
fn diff_json_names_added_deleted_and_binary_files_and_keeps_to_its_paths() {
    let (dir, _, second) = fixture();
    let path = dir.path();
    std::fs::remove_file(path.join("a.txt")).unwrap();
    std::fs::write(path.join("b.bin"), b"a\0b").unwrap();
    write(path, "n.txt", "x\n");
    track_ok(path, "b.bin");
    track_ok(path, "n.txt");
    let third = committed(&ok(path, &["commit", "--actor", ACTOR, "-m", "third"]).stdout);

    let diff = ok(path, &["diff", "--json", "--actor", ACTOR, &second, &third]).stdout;
    let deleted = "{\"path\":\"a.txt\",\"old_exists\":true,\"new_exists\":false,\
         \"conflict\":false,\"content\":\"text\",\"hunks\":[{\"old_start\":0,\"old_len\":3,\
         \"new_start\":0,\"new_len\":0,\"lines\":[\
         {\"kind\":\"delete\",\"old\":1,\"new\":null,\"text\":\"a\\u000a\"},\
         {\"kind\":\"delete\",\"old\":2,\"new\":null,\"text\":\"B\\u000a\"},\
         {\"kind\":\"delete\",\"old\":3,\"new\":null,\"text\":\"c\\u000a\"}]}]}";
    let binary = "{\"path\":\"b.bin\",\"old_exists\":false,\"new_exists\":true,\
         \"conflict\":false,\"content\":\"binary\",\"hunks\":[]}";
    let added = "{\"path\":\"n.txt\",\"old_exists\":false,\"new_exists\":true,\
         \"conflict\":false,\"content\":\"text\",\"hunks\":[{\"old_start\":0,\"old_len\":0,\
         \"new_start\":0,\"new_len\":1,\"lines\":[\
         {\"kind\":\"insert\",\"old\":null,\"new\":1,\"text\":\"x\\u000a\"}]}]}";
    assert!(
        diff.ends_with(&format!(
            ",\"differs\":true,\"files\":[{deleted},{binary},{added}]}}\n"
        )),
        "{diff}"
    );
    let only = ok(
        path,
        &[
            "diff", "--json", "--actor", ACTOR, &second, &third, "--", "n.txt",
        ],
    )
    .stdout;
    assert!(
        only.ends_with(&format!(",\"differs\":true,\"files\":[{added}]}}\n")),
        "{only}"
    );
}
