//! The actor register, run as a process: `init --owner-key`, `enforce`, `register`, and
//! `op verify`.

mod common;

use std::fs;
use std::path::Path;

use common::{ok, run, track_ok, Dir, ACTOR};

const OWNER_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMt6BisKCOOMdkWowXYqXUrS1zKF4aE6QenzZ1SSB/Md";
const OTHER_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAII7AEa9Zc0DvSxekMomLCSklfUdMJnm9WBbvZbqwYow/";
const REGISTER: &str = ".stemma-actors/register";

/// Writes a key file into a directory of its own, outside the repository, and returns its path.
fn key_file(keys: &Dir, name: &str, key: &str) -> String {
    let path = keys.path().join(name);
    fs::write(&path, format!("{key} comment\n")).unwrap();
    path.to_str().unwrap().to_owned()
}

/// An enforcing repository whose owner is the actor of the tests, with the register committed.
fn enforcing() -> (Dir, Dir) {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let dir = Dir::new();
    ok(
        dir.path(),
        &["init", "--actor", ACTOR, "--owner-key", &owner],
    );
    (dir, keys)
}

fn commit_register(dir: &Path) {
    track_ok(dir, REGISTER);
    ok(dir, &["commit", "-m", "register", "--actor", ACTOR]);
}

#[test]
fn init_with_an_owner_key_writes_the_register_and_the_marker() {
    let (dir, _keys) = enforcing();
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        format!("stemma-register 1\nentry human daniel owner\nkey {OWNER_KEY} active\n")
    );
    assert!(dir.path().join(".stemma/enforcing").is_file());
}

#[test]
fn init_with_an_owner_key_says_that_there_is_no_way_back() {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let dir = Dir::new();
    let result = ok(
        dir.path(),
        &["init", "--actor", ACTOR, "--owner-key", &owner],
    );
    assert!(
        result.stdout.contains("Enforcing mode"),
        "{}",
        result.stdout
    );
    assert!(result.stdout.contains("no way back"), "{}", result.stdout);
}

#[test]
fn an_agent_cannot_own_the_register_and_nothing_is_made() {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let dir = Dir::new();
    let agent = "agent bot model=m session=s sponsor=daniel";
    let result = run(
        dir.path(),
        &["init", "--actor", agent, "--owner-key", &owner],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("an agent cannot be an owner"),
        "{}",
        result.stderr
    );
    assert!(!dir.path().join(".stemma").exists());
}

#[test]
fn a_key_file_that_is_no_ed25519_key_leaves_no_repository() {
    let keys = Dir::new();
    let path = keys.path().join("bad.pub");
    fs::write(&path, "ssh-rsa AAAA nonsense\n").unwrap();
    let dir = Dir::new();
    let result = run(
        dir.path(),
        &[
            "init",
            "--actor",
            ACTOR,
            "--owner-key",
            path.to_str().unwrap(),
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(!dir.path().join(".stemma").exists());
    let missing = keys.path().join("missing.pub");
    let result = run(
        dir.path(),
        &[
            "init",
            "--actor",
            ACTOR,
            "--owner-key",
            missing.to_str().unwrap(),
        ],
    );
    assert_eq!(result.code, 1);
    assert!(!dir.path().join(".stemma").exists());
}

#[test]
fn op_verify_checks_the_register_of_an_enforcing_repository() {
    let (dir, _keys) = enforcing();
    commit_register(dir.path());
    let result = ok(dir.path(), &["op", "verify"]);
    assert!(
        result
            .stdout
            .contains("The actor register is valid, and 0 proofs of log entries hold against it."),
        "{}",
        result.stdout
    );
}

#[test]
fn op_verify_in_an_open_repository_says_nothing_about_a_register() {
    let dir = common::repository();
    let result = ok(dir.path(), &["op", "verify"]);
    assert!(!result.stdout.contains("register"), "{}", result.stdout);
}

#[test]
fn op_verify_refuses_a_proof_that_is_not_a_proof() {
    let (dir, _keys) = enforcing();
    commit_register(dir.path());
    let proofs = dir.path().join(".stemma/proofs");
    fs::create_dir_all(&proofs).unwrap();
    fs::write(proofs.join("000000000001"), "not a proof\n").unwrap();
    let result = run(dir.path(), &["op", "verify"]);
    assert_eq!(result.code, 5, "{}", result.stdout);
    assert!(
        result.stderr.contains("proof of entry 1"),
        "{}",
        result.stderr
    );
}

#[test]
fn an_enforcing_repository_without_its_register_is_damaged_and_not_open() {
    let (dir, _keys) = enforcing();
    fs::remove_file(dir.path().join(REGISTER)).unwrap();
    let result = run(dir.path(), &["op", "verify"]);
    assert_eq!(result.code, 5, "{}", result.stdout);
    assert!(result.stderr.contains("no way back"), "{}", result.stderr);
}

#[test]
fn an_owner_rotates_a_key_and_retires_the_old_one() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let old = key_file(&keys, "owner.pub", OWNER_KEY);
    let new = key_file(&keys, "new.pub", OTHER_KEY);
    // The only owner key cannot go before another one is there.
    let result = run(dir.path(), &["register", "retire", &old, "--actor", ACTOR]);
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("no owner with an active key"),
        "{}",
        result.stderr
    );
    ok(dir.path(), &["register", "add-key", &new, "--actor", ACTOR]);
    let result = ok(dir.path(), &["register", "retire", &old, "--actor", ACTOR]);
    assert!(
        result.stdout.contains("from log entry"),
        "{}",
        result.stdout
    );
    let text = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    assert!(
        text.contains(&format!("key {OWNER_KEY} retired ")),
        "{text}"
    );
    assert!(text.contains(&format!("key {OTHER_KEY} active")), "{text}");
    // The changed file is a normal change: the register of the base commit stays valid for verify.
    ok(dir.path(), &["op", "verify"]);
}

#[test]
fn a_revoked_key_is_written_with_its_position_in_the_log() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let old = key_file(&keys, "owner.pub", OWNER_KEY);
    let new = key_file(&keys, "new.pub", OTHER_KEY);
    ok(dir.path(), &["register", "add-key", &new, "--actor", ACTOR]);
    let entries = fs::read_dir(dir.path().join(".stemma/oplog"))
        .unwrap()
        .count();
    ok(dir.path(), &["register", "revoke", &old, "--actor", ACTOR]);
    let text = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    // The bound names the log that wrote it, in version 2 of the file (ADR-026).
    let log = fs::read_to_string(dir.path().join(".stemma/log-id")).unwrap();
    let log = log.lines().nth(1).unwrap();
    assert!(text.starts_with("stemma-register 2\n"), "{text}");
    assert!(
        text.contains(&format!(
            "key {OWNER_KEY} revoked {} log {log}\n",
            entries + 1
        )),
        "{text}"
    );
    // A second revocation is refused.
    let result = run(dir.path(), &["register", "revoke", &old, "--actor", ACTOR]);
    assert_eq!(result.code, 1);
    assert!(
        result.stderr.contains("revoked already"),
        "{}",
        result.stderr
    );
}

#[test]
fn only_an_owner_changes_the_entry_of_another_identity() {
    let (dir, keys) = enforcing();
    let other = key_file(&keys, "other.pub", OTHER_KEY);
    let result = run(
        dir.path(),
        &[
            "register",
            "add-key",
            &other,
            "--actor",
            "human mia",
            "--identity",
            "human daniel",
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("is not an owner"),
        "{}",
        result.stderr
    );
    // The register is as it was.
    let text = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    assert!(!text.contains(OTHER_KEY), "{text}");
    // Mia has no entry of her own.
    let result = run(
        dir.path(),
        &["register", "add-key", &other, "--actor", "human mia"],
    );
    assert_eq!(result.code, 1);
    assert!(
        result.stderr.contains("no entry for human mia"),
        "{}",
        result.stderr
    );
}

#[test]
fn an_open_repository_has_no_register_to_change() {
    let dir = common::repository();
    let keys = Dir::new();
    let key = key_file(&keys, "k.pub", OWNER_KEY);
    let result = run(dir.path(), &["register", "retire", &key, "--actor", ACTOR]);
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("init --owner-key"),
        "{}",
        result.stderr
    );
}

#[test]
fn the_committed_register_decides_and_not_the_file_of_the_working_copy() {
    let (dir, _keys) = enforcing();
    commit_register(dir.path());
    // An edit that is not committed changes nothing for the check.
    fs::write(dir.path().join(REGISTER), "garbage").unwrap();
    let result = ok(dir.path(), &["op", "verify"]);
    assert!(
        result.stdout.contains("The actor register is valid"),
        "{}",
        result.stdout
    );
}

#[test]
fn a_commit_without_the_register_is_damage_and_not_the_open_mode() {
    let (dir, _keys) = enforcing();
    // The first commit leaves the register out.
    fs::write(dir.path().join("a.txt"), "one").unwrap();
    track_ok(dir.path(), "a.txt");
    ok(dir.path(), &["commit", "-m", "without", "--actor", ACTOR]);
    let result = run(dir.path(), &["op", "verify"]);
    assert_eq!(result.code, 5, "{}", result.stdout);
    assert!(result.stderr.contains("no way back"), "{}", result.stderr);
}

#[test]
fn a_committed_register_that_is_not_valid_is_damage() {
    let (dir, _keys) = enforcing();
    fs::write(dir.path().join(REGISTER), "garbage").unwrap();
    commit_register(dir.path());
    let result = run(dir.path(), &["op", "verify"]);
    assert_eq!(result.code, 5, "{}", result.stdout);
    assert!(result.stderr.contains("register"), "{}", result.stderr);
}

#[cfg(unix)]
#[test]
fn a_register_file_that_is_a_link_is_refused_and_nothing_outside_is_written() {
    let (dir, keys) = enforcing();
    let key = key_file(&keys, "new.pub", OTHER_KEY);
    let outside = keys.path().join("outside");
    fs::write(&outside, "untouched").unwrap();
    let path = dir.path().join(REGISTER);
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    let result = run(dir.path(), &["register", "add-key", &key, "--actor", ACTOR]);
    assert_eq!(result.code, 5, "{}", result.stdout);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
}

/// Makes an Ed25519 key pair in `dir` with `ssh-keygen` and returns the path of the private key.
/// `None` if `ssh-keygen` is not on the path (the test is skipped, unless
/// STEMMA_REQUIRE_SSH_KEYGEN is set).
fn generate_key(dir: &Path, name: &str) -> Option<String> {
    let file = dir.join(name);
    let made = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&file)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !made {
        assert!(
            std::env::var_os("STEMMA_REQUIRE_SSH_KEYGEN").is_none(),
            "STEMMA_REQUIRE_SSH_KEYGEN is set, but `ssh-keygen` does not work"
        );
        eprintln!("SKIPPED: `ssh-keygen` is not on the path");
        return None;
    }
    Some(file.to_str().unwrap().to_owned())
}

const AGENT: &str = "agent bot model=m session=s sponsor=daniel";

#[test]
fn an_owner_adds_an_agent_that_its_sponsor_co_signed() {
    let keys = Dir::new();
    let (Some(sponsor_key), Some(agent_key)) = (
        generate_key(keys.path(), "daniel"),
        generate_key(keys.path(), "bot"),
    ) else {
        return;
    };
    let dir = Dir::new();
    ok(
        dir.path(),
        &[
            "init",
            "--actor",
            ACTOR,
            "--owner-key",
            &format!("{sponsor_key}.pub"),
        ],
    );
    commit_register(dir.path());
    let agent_pub = format!("{agent_key}.pub");
    let signature_file = keys.path().join("bot.sig");
    let signed = ok(
        dir.path(),
        &[
            "register",
            "cosign",
            &sponsor_key,
            "--agent",
            "bot",
            "--actor",
            ACTOR,
        ],
    );
    fs::write(&signature_file, &signed.stdout).unwrap();
    let signature = signature_file.to_str().unwrap();

    // Neither an agent nor a non-owner adds an agent.
    for actor in [AGENT, "human mia"] {
        let result = run(
            dir.path(),
            &[
                "register",
                "add-agent",
                &agent_pub,
                "--agent",
                "bot",
                "--sponsor",
                "daniel",
                "--cosign",
                signature,
                "--actor",
                actor,
            ],
        );
        assert_eq!(result.code, 1, "{}", result.stdout);
        assert!(
            result.stderr.contains("is not an owner"),
            "{}",
            result.stderr
        );
    }
    // The co-signature is bound to the agent: another identifier does not pass.
    let result = run(
        dir.path(),
        &[
            "register",
            "add-agent",
            &agent_pub,
            "--agent",
            "other",
            "--sponsor",
            "daniel",
            "--cosign",
            signature,
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(result.stderr.contains("co-signature"), "{}", result.stderr);
    // An agent is never an owner.
    let result = run(
        dir.path(),
        &[
            "register",
            "add-agent",
            &agent_pub,
            "--agent",
            "bot",
            "--sponsor",
            "daniel",
            "--role",
            "owner",
            "--cosign",
            signature,
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1);
    assert!(
        result.stderr.contains("cannot be an owner"),
        "{}",
        result.stderr
    );
    assert!(!fs::read_to_string(dir.path().join(REGISTER))
        .unwrap()
        .contains("agent"));

    let added = ok(
        dir.path(),
        &[
            "register",
            "add-agent",
            &agent_pub,
            "--agent",
            "bot",
            "--sponsor",
            "daniel",
            "--cosign",
            signature,
            "--actor",
            ACTOR,
        ],
    );
    assert!(
        added.stdout.contains("with sponsor human daniel"),
        "{}",
        added.stdout
    );
    let text = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    assert!(
        text.contains("entry agent bot member sponsor daniel\ncosign "),
        "{text}"
    );
    // The commit that carries the entry is valid, and the second add is refused.
    commit_register(dir.path());
    ok(dir.path(), &["op", "verify"]);
    let result = run(
        dir.path(),
        &[
            "register",
            "add-agent",
            &agent_pub,
            "--agent",
            "bot",
            "--sponsor",
            "daniel",
            "--cosign",
            signature,
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1);
    assert!(result.stderr.contains("already"), "{}", result.stderr);
}

#[test]
fn an_agent_cannot_co_sign() {
    let keys = Dir::new();
    let Some(key) = generate_key(keys.path(), "bot") else {
        return;
    };
    let (dir, _keys) = enforcing();
    let result = run(
        dir.path(),
        &[
            "register", "cosign", &key, "--agent", "other", "--actor", AGENT,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("agent cannot co-sign"),
        "{}",
        result.stderr
    );
}

#[test]
fn revoking_a_sponsor_key_revokes_the_agents_and_names_them() {
    let keys = Dir::new();
    let (Some(sponsor_key), Some(second_key), Some(agent_key)) = (
        generate_key(keys.path(), "daniel"),
        generate_key(keys.path(), "daniel2"),
        generate_key(keys.path(), "bot"),
    ) else {
        return;
    };
    let dir = Dir::new();
    ok(
        dir.path(),
        &[
            "init",
            "--actor",
            ACTOR,
            "--owner-key",
            &format!("{sponsor_key}.pub"),
        ],
    );
    commit_register(dir.path());
    let signed = ok(
        dir.path(),
        &[
            "register",
            "cosign",
            &sponsor_key,
            "--agent",
            "bot",
            "--actor",
            ACTOR,
        ],
    );
    let signature_file = keys.path().join("bot.sig");
    fs::write(&signature_file, &signed.stdout).unwrap();
    ok(
        dir.path(),
        &[
            "register",
            "add-agent",
            &format!("{agent_key}.pub"),
            "--agent",
            "bot",
            "--sponsor",
            "daniel",
            "--cosign",
            signature_file.to_str().unwrap(),
            "--actor",
            ACTOR,
        ],
    );
    ok(
        dir.path(),
        &[
            "register",
            "add-key",
            &format!("{second_key}.pub"),
            "--actor",
            ACTOR,
        ],
    );
    let revoked = ok(
        dir.path(),
        &[
            "register",
            "revoke",
            &format!("{sponsor_key}.pub"),
            "--actor",
            ACTOR,
        ],
    );
    assert!(
        revoked
            .stdout
            .contains("Revoked every key of agent bot, whose sponsor is human daniel"),
        "{}",
        revoked.stdout
    );
    let text = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    let agent_pub = fs::read_to_string(format!("{agent_key}.pub")).unwrap();
    let agent_key_text = agent_pub
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains(&format!("key {agent_key_text} revoked ")),
        "{text}"
    );
    // The agent gets no new key under the revoked sponsorship, even from the owner.
    let fresh = generate_key(keys.path(), "fresh").unwrap();
    let result = run(
        dir.path(),
        &[
            "register",
            "add-key",
            &format!("{fresh}.pub"),
            "--identity",
            "agent bot",
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result
            .stderr
            .contains("sponsorship of the agent does not hold"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_co_signature_of_a_key_that_is_not_the_sponsors_is_refused() {
    let keys = Dir::new();
    let (Some(owner_key), Some(other_key), Some(agent_key)) = (
        generate_key(keys.path(), "daniel"),
        generate_key(keys.path(), "forger"),
        generate_key(keys.path(), "bot"),
    ) else {
        return;
    };
    let dir = Dir::new();
    ok(
        dir.path(),
        &[
            "init",
            "--actor",
            ACTOR,
            "--owner-key",
            &format!("{owner_key}.pub"),
        ],
    );
    commit_register(dir.path());
    // The forger signs as the sponsor with a key that the register does not hold for daniel.
    let signed = ok(
        dir.path(),
        &[
            "register", "cosign", &other_key, "--agent", "bot", "--actor", ACTOR,
        ],
    );
    let signature_file = keys.path().join("bot.sig");
    fs::write(&signature_file, &signed.stdout).unwrap();
    let before = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    let result = run(
        dir.path(),
        &[
            "register",
            "add-agent",
            &format!("{agent_key}.pub"),
            "--agent",
            "bot",
            "--sponsor",
            "daniel",
            "--cosign",
            signature_file.to_str().unwrap(),
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(result.stderr.contains("co-signature"), "{}", result.stderr);
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        before
    );
}

#[test]
fn an_owner_adds_a_further_human_with_their_key() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let ana = key_file(&keys, "ana.pub", OTHER_KEY);
    let before = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    // Neither an agent nor a human without the role owner adds a human, not even themselves.
    for actor in [AGENT, "human ana"] {
        let result = run(
            dir.path(),
            &[
                "register",
                "add-human",
                &ana,
                "--human",
                "ana",
                "--actor",
                actor,
            ],
        );
        assert_eq!(result.code, 1, "{}", result.stdout);
        assert!(
            result.stderr.contains("is not an owner"),
            "{}",
            result.stderr
        );
    }
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        before
    );
    let added = ok(
        dir.path(),
        &[
            "register",
            "add-human",
            &ana,
            "--human",
            "ana",
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(
        added.stdout,
        format!("Added human ana as member to {REGISTER}; commit the file.\n")
    );
    // The entry stands where the order of the file puts it, before the one of Daniel.
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        format!(
            "stemma-register 1\nentry human ana member\nkey {OTHER_KEY} active\n\
             entry human daniel owner\nkey {OWNER_KEY} active\n"
        )
    );
    // The commit that carries the entry is valid, and the second add is refused.
    commit_register(dir.path());
    ok(dir.path(), &["op", "verify"]);
    let result = run(
        dir.path(),
        &[
            "register",
            "add-human",
            &ana,
            "--human",
            "ana",
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("has an entry for human ana already"),
        "{}",
        result.stderr
    );
    // A member is no owner: Ana changes her own entry and adds nobody.
    let result = run(
        dir.path(),
        &[
            "register",
            "add-human",
            &ana,
            "--human",
            "zoe",
            "--actor",
            "human ana",
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("is not an owner"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_further_human_that_cannot_be_added_leaves_the_register_as_it_was() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let other = key_file(&keys, "other.pub", OTHER_KEY);
    let bad = keys.path().join("bad.pub");
    fs::write(&bad, "ssh-rsa AAAA nonsense\n").unwrap();
    let bad = bad.to_str().unwrap();
    let missing = keys.path().join("missing.pub");
    let missing = missing.to_str().unwrap();
    let before = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    for (key, human, role, message) in [
        // The identity has an entry.
        (
            other.as_str(),
            "daniel",
            "member",
            "has an entry for human daniel already",
        ),
        // The key speaks for Daniel, and a key names one identity.
        (owner.as_str(), "ana", "member", "holds that key already"),
        // The key file is the proof of the key: it must be there and hold an Ed25519 key.
        (bad, "ana", "member", "the key file"),
        (missing, "ana", "member", "cannot read the key file"),
        (
            other.as_str(),
            "ana",
            "admin",
            "expected `member` or `owner`",
        ),
        (
            other.as_str(),
            "an a",
            "member",
            "--human \"an a\": expected an identifier",
        ),
    ] {
        let result = run(
            dir.path(),
            &[
                "register",
                "add-human",
                key,
                "--human",
                human,
                "--role",
                role,
                "--actor",
                ACTOR,
            ],
        );
        assert_eq!(result.code, 1, "{human} {role}: {}", result.stdout);
        assert!(result.stderr.contains(message), "{}", result.stderr);
        assert_eq!(
            fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
            before
        );
    }
    // Without the identifier or the key file it is a usage error.
    let result = run(
        dir.path(),
        &["register", "add-human", &other, "--actor", ACTOR],
    );
    assert_eq!(result.code, 2, "{}", result.stdout);
    let result = run(
        dir.path(),
        &["register", "add-human", "--human", "ana", "--actor", ACTOR],
    );
    assert_eq!(result.code, 2, "{}", result.stdout);
}

#[test]
fn an_owner_adds_a_second_owner_who_then_changes_the_register() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let zoe = key_file(&keys, "zoe.pub", OTHER_KEY);
    let added = ok(
        dir.path(),
        &[
            "register",
            "add-human",
            &zoe,
            "--human",
            "zoe",
            "--role",
            "owner",
            "--actor",
            ACTOR,
        ],
    );
    assert!(
        added.stdout.contains("Added human zoe as owner"),
        "{}",
        added.stdout
    );
    let text = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    assert!(
        text.ends_with(&format!("entry human zoe owner\nkey {OTHER_KEY} active\n")),
        "{text}"
    );
    // With a second owner key the first one can go. The commit in between is the way of working
    // and no check: the register commands read the role from the file of the working copy.
    commit_register(dir.path());
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    ok(
        dir.path(),
        &[
            "register",
            "retire",
            &owner,
            "--identity",
            "human daniel",
            "--actor",
            "human zoe",
        ],
    );
}

#[test]
fn add_human_refuses_a_register_in_the_wrong_order_as_damage() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let zoe = key_file(&keys, "zoe.pub", OTHER_KEY);
    // Written by hand: Ana stands after Daniel, which the reader does not accept.
    let unsorted = format!(
        "stemma-register 1\nentry human daniel owner\nkey {OWNER_KEY} active\n\
         entry human ana member\nkey {OTHER_KEY} active\n"
    );
    fs::write(dir.path().join(REGISTER), &unsorted).unwrap();
    let result = run(
        dir.path(),
        &[
            "register",
            "add-human",
            &zoe,
            "--human",
            "zoe",
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 5, "{}", result.stdout);
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        unsorted
    );
}

#[test]
fn add_human_needs_an_enforcing_repository() {
    let dir = common::repository();
    let keys = Dir::new();
    let key = key_file(&keys, "ana.pub", OTHER_KEY);
    let result = run(
        dir.path(),
        &[
            "register",
            "add-human",
            &key,
            "--human",
            "ana",
            "--actor",
            ACTOR,
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("init --owner-key"),
        "{}",
        result.stderr
    );
}

/// An open repository with one commit, as `enforce` meets it.
fn open_with_a_commit() -> Dir {
    let dir = common::repository();
    fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    track_ok(dir.path(), "a.txt");
    ok(dir.path(), &["commit", "-m", "one", "--actor", ACTOR]);
    dir
}

#[test]
fn enforce_takes_an_open_repository_with_history_to_the_enforcing_mode() {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let dir = open_with_a_commit();
    let result = ok(
        dir.path(),
        &["enforce", "--actor", ACTOR, "--owner-key", &owner],
    );
    assert!(
        result.stdout.contains("Enforcing mode"),
        "{}",
        result.stdout
    );
    assert!(result.stdout.contains("no way back"), "{}", result.stdout);
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        format!("stemma-register 1\nentry human daniel owner\nkey {OWNER_KEY} active\n")
    );
    assert!(dir.path().join(".stemma/enforcing").is_file());
    // Until the register is committed, the base has none: damage, not the open mode.
    assert_eq!(run(dir.path(), &["op", "verify"]).code, 5);
    let again = run(
        dir.path(),
        &["enforce", "--actor", ACTOR, "--owner-key", &owner],
    );
    assert_eq!(again.code, 5, "{}", again.stderr);
    let key = key_file(&keys, "new.pub", OTHER_KEY);
    let changed = run(dir.path(), &["register", "add-key", "--actor", ACTOR, &key]);
    assert_eq!(changed.code, 5, "{}", changed.stderr);
    commit_register(dir.path());
    let result = ok(dir.path(), &["op", "verify"]);
    assert!(
        result
            .stdout
            .contains("The actor register is valid, and 0 proofs of log entries hold against it."),
        "{}",
        result.stdout
    );
}

#[test]
fn enforce_refuses_an_enforcing_repository_and_changes_nothing() {
    let (dir, keys) = enforcing();
    commit_register(dir.path());
    let other = key_file(&keys, "other.pub", OTHER_KEY);
    let before = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    let result = run(
        dir.path(),
        &["enforce", "--actor", ACTOR, "--owner-key", &other],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("enforcing already"),
        "{}",
        result.stderr
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        before
    );
}

#[test]
fn enforce_refuses_an_agent_a_bad_key_and_an_existing_file_and_stays_open() {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let bad = keys.path().join("bad.pub");
    fs::write(&bad, "ssh-rsa AAAA nonsense\n").unwrap();
    let dir = open_with_a_commit();
    let agent = "agent bot model=m session=s sponsor=daniel";
    let result = run(
        dir.path(),
        &["enforce", "--actor", agent, "--owner-key", &owner],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("an agent cannot be an owner"),
        "{}",
        result.stderr
    );
    let result = run(
        dir.path(),
        &[
            "enforce",
            "--actor",
            ACTOR,
            "--owner-key",
            bad.to_str().unwrap(),
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    fs::create_dir_all(dir.path().join(".stemma-actors")).unwrap();
    fs::write(dir.path().join(REGISTER), "mine\n").unwrap();
    let result = run(
        dir.path(),
        &["enforce", "--actor", ACTOR, "--owner-key", &owner],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result.stderr.contains("exists in the working copy"),
        "{}",
        result.stderr
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        "mine\n"
    );
    assert!(!dir.path().join(".stemma/enforcing").exists());
}

#[test]
fn enforce_without_an_owner_key_is_a_usage_error() {
    let dir = open_with_a_commit();
    let result = run(dir.path(), &["enforce", "--actor", ACTOR]);
    assert_eq!(result.code, 2, "{}", result.stderr);
    assert!(!dir.path().join(".stemma/enforcing").exists());
}

#[cfg(unix)]
#[test]
fn enforce_refuses_a_link_in_place_of_the_register_directory() {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let dir = open_with_a_commit();
    std::os::unix::fs::symlink(keys.path(), dir.path().join(".stemma-actors")).unwrap();
    let result = run(
        dir.path(),
        &["enforce", "--actor", ACTOR, "--owner-key", &owner],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(!keys.path().join("register").exists());
    assert!(!dir.path().join(".stemma/enforcing").exists());
}

#[test]
fn enforce_works_from_a_subdirectory_with_c() {
    let keys = Dir::new();
    let owner = key_file(&keys, "owner.pub", OWNER_KEY);
    let dir = open_with_a_commit();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let sub = dir.path().join("sub");
    ok(&sub, &["enforce", "--actor", ACTOR, "--owner-key", &owner]);
    assert!(dir.path().join(REGISTER).is_file());
    assert!(!sub.join(".stemma-actors").exists());
}

// Token keys (ADR-020, STEMMA-293).

/// Two token keys and the signature of each over the sponsorship of `agent bot` by
/// `human daniel`, made by `ssh-keygen` of OpenSSH 10.6p2 with the software authenticator
/// `sk-dummy`, not by a hardware token. The second key was made with `no-touch-required`.
const TOUCH_KEY: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFzQ4F3nDGEzWE81scjx+VjB5eWMyuGaVqPpNsKrpSMnAAAABHNzaDo=";
const TOUCH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAEoAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgXNDgXe\n\
cMYTNYTzWxyPH5WMHl5YzK4ZpWo+k2wqulIycAAAAEc3NoOgAAAAxzdGVtbWEtcHJvb2YA\n\
AAAAAAAABnNoYTUxMgAAAGcAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAABAko\n\
DpU+PPw87N745KUFZOdnIilB+DgApRcGgIcIDYbpHbDpK+4WZRc9Ci3QI/Lknd2riGlDlI\n\
Gfwa3typ+rE0BQESNFZ4\n\
-----END SSH SIGNATURE-----";
const NO_TOUCH_KEY: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFm09YGZYtVgeW/T3vTXpKAbUH+xJ4DComHFmDyIvwd3AAAABHNzaDo=";
const NO_TOUCH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAEoAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgWbT1gZ\n\
li1WB5b9Pe9NekoBtQf7EngMKiYcWYPIi/B3cAAAAEc3NoOgAAAAxzdGVtbWEtcHJvb2YA\n\
AAAAAAAABnNoYTUxMgAAAGcAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAABAFb\n\
xB83riD5IKRIfLc89stDLGwmT7uTREAoPjaANGLY+/UvHVFjrY8VhHf3UckuTO3bmsZwA0\n\
HjYR2GkD+vrFCAASNFZ4\n\
-----END SSH SIGNATURE-----";

#[test]
fn init_enforce_and_add_key_take_a_token_key_and_the_register_names_its_type() {
    let expected = format!("stemma-register 3\nentry human daniel owner\nkey {TOUCH_KEY} active\n");
    let keys = Dir::new();
    let token = key_file(&keys, "token.pub", TOUCH_KEY);
    let made = Dir::new();
    ok(
        made.path(),
        &["init", "--actor", ACTOR, "--owner-key", &token],
    );
    let read = |dir: &Dir| fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    assert_eq!(read(&made), expected);

    let open = Dir::new();
    ok(open.path(), &["init", "--actor", ACTOR]);
    ok(
        open.path(),
        &["enforce", "--actor", ACTOR, "--owner-key", &token],
    );
    assert_eq!(read(&open), expected);
    commit_register(open.path());
    ok(open.path(), &["op", "verify"]);

    // A register of version 1 becomes one of version 3 with its first token key.
    let (dir, _keys) = enforcing();
    ok(
        dir.path(),
        &["register", "add-key", &token, "--actor", ACTOR],
    );
    assert_eq!(
        read(&dir),
        format!(
            "stemma-register 3\nentry human daniel owner\nkey {TOUCH_KEY} active\n\
             key {OWNER_KEY} active\n"
        )
    );
    commit_register(dir.path());
    ok(dir.path(), &["op", "verify"]);
}

#[test]
fn a_key_of_another_type_is_refused_with_the_types_that_are_accepted() {
    let keys = Dir::new();
    let rsa = key_file(
        &keys,
        "rsa.pub",
        "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQCXBd05Px5wE40nIIPlaxp8OFFtQUUxC8OSO9Xc0QM4HmCOn0LWhhBu2vMg/GJKsoq3K4xNrn7n50ImsVh+xsd24RxlC7GSqlN5hKNP15Jv9M+xBCOqjVF7Z2Lh9LSE2BAW5TmX5W5/3m57WaljZXHqFUcROkBIYNXGJoDd5535Sw==",
    );
    let (dir, _keys) = enforcing();
    let before = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    let result = run(dir.path(), &["register", "add-key", &rsa, "--actor", ACTOR]);
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(
        result
            .stderr
            .contains("ssh-ed25519 and sk-ssh-ed25519@openssh.com are accepted"),
        "{}",
        result.stderr
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        before
    );
}

/// Runs `register cosign` with a script in place of `ssh-keygen` that answers with `signature`.
#[cfg(unix)]
fn cosign_with(dir: &Path, keys: &Dir, key: &str, signature: &str) -> common::Run {
    use std::os::unix::fs::PermissionsExt;
    let program = keys.path().join("ssh-keygen");
    let script = format!("#!/bin/sh\ncat > /dev/null\ncat <<'EOF'\n{signature}\nEOF\n");
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = keys.path().as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    let args = [
        "register", "cosign", key, "--agent", "bot", "--actor", ACTOR,
    ];
    common::stemma(dir, &args, |command| {
        command.env("PATH", path);
    })
}

#[cfg(unix)]
#[test]
fn a_token_key_co_signs_with_a_touch_and_not_without() {
    let keys = Dir::new();
    let token = key_file(&keys, "token.pub", TOUCH_KEY);
    let dir = Dir::new();
    ok(
        dir.path(),
        &["init", "--actor", ACTOR, "--owner-key", &token],
    );
    // The request to touch the token reaches the human, and the output holds the signature only.
    let private = keys.path().join("token");
    let signed = cosign_with(
        dir.path(),
        &keys,
        private.to_str().unwrap(),
        TOUCH_SIGNATURE,
    );
    assert_eq!(signed.code, 0, "{}", signed.stderr);
    assert!(
        signed.stderr.contains("Touch the hardware token")
            && signed
                .stderr
                .contains("SHA256:WAqo2GE32B7qRsMUGBeaFE3XT+VOgqjJHghek2742M0"),
        "{}",
        signed.stderr
    );
    assert_eq!(signed.stdout.trim_end(), TOUCH_SIGNATURE);

    let agent = key_file(&keys, "bot.pub", OTHER_KEY);
    let add = |dir: &Dir, signature: &str| {
        let file = keys.path().join("bot.sig");
        fs::write(&file, signature).unwrap();
        run(
            dir.path(),
            &[
                "register",
                "add-agent",
                &agent,
                "--agent",
                "bot",
                "--sponsor",
                "daniel",
                "--cosign",
                file.to_str().unwrap(),
                "--actor",
                ACTOR,
            ],
        )
    };
    let added = add(&dir, &signed.stdout);
    assert_eq!(added.code, 0, "{}", added.stderr);

    // A key with `no-touch-required` reads like any other; its signature is refused by the
    // signer, and by the register if it comes from elsewhere.
    let token = key_file(&keys, "other.pub", NO_TOUCH_KEY);
    let dir = Dir::new();
    ok(
        dir.path(),
        &["init", "--actor", ACTOR, "--owner-key", &token],
    );
    let refused = cosign_with(dir.path(), &keys, &token, NO_TOUCH_SIGNATURE);
    assert_eq!(refused.code, 1, "{}", refused.stdout);
    assert!(refused.stdout.is_empty(), "{}", refused.stdout);
    // The key file is the `.pub` file here, as for a key in `ssh-agent`.
    assert!(
        refused.stderr.contains("Touch the hardware token")
            && refused.stderr.contains("no-touch-required"),
        "{}",
        refused.stderr
    );
    let before = fs::read_to_string(dir.path().join(REGISTER)).unwrap();
    let refused = add(&dir, NO_TOUCH_SIGNATURE);
    assert_eq!(refused.code, 1, "{}", refused.stdout);
    assert!(
        refused
            .stderr
            .contains("does not say that a user touched the token"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(REGISTER)).unwrap(),
        before
    );
}

#[cfg(unix)]
#[test]
fn the_request_for_the_touch_comes_before_ssh_keygen_waits_for_it() {
    use std::os::unix::fs::PermissionsExt;
    let keys = Dir::new();
    let token = key_file(&keys, "token.pub", TOUCH_KEY);
    // The script in place of `ssh-keygen` keeps what stands on the standard error when it runs.
    let (shown, seen) = (keys.path().join("stderr"), keys.path().join("seen"));
    let program = keys.path().join("ssh-keygen");
    let script = format!(
        "#!/bin/sh\ncp '{}' '{}'\ncat > /dev/null\ncat <<'EOF'\n{TOUCH_SIGNATURE}\nEOF\n",
        shown.display(),
        seen.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = keys.path().as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    let args = [
        "register", "cosign", &token, "--agent", "bot", "--actor", ACTOR,
    ];
    let signed = common::stemma(keys.path(), &args, |command| {
        command
            .env("PATH", path)
            .stderr(fs::File::create(&shown).unwrap());
    });
    assert_eq!(signed.code, 0, "{}", fs::read_to_string(&shown).unwrap());
    let seen = fs::read_to_string(&seen).unwrap();
    assert!(seen.contains("Touch the hardware token"), "{seen:?}");
}
