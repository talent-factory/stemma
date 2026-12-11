//! Helpers that the process tests of the command line share: a temp directory, a run of the
//! program, a repository to run it in, and readers and writers of the operation log that it
//! writes.
//!
//! Every test file compiles this module into its own test binary and uses only a part of it. The
//! warning for the helpers that one binary leaves unused is therefore allowed; it also hides a
//! helper that no test uses any more, so remove such a helper by hand.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use stemma_core::oplog::Entry;
use stemma_core::repository::Repository;

/// The actor that the tests run the commands as, unless a test names another.
pub const ACTOR: &str = "human daniel";

/// A directory below the system temp directory that is removed on drop. Its name holds three
/// parts, so that no two directories clash: the name of the test binary, which tells the
/// directories of the test files apart; the process, since several binaries and several runs of
/// one binary run concurrently; and a counter, since the tests of one binary run in parallel
/// threads.
pub struct Dir(PathBuf);

impl Dir {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stemma-cli-{}-{}-{}",
            env!("CARGO_CRATE_NAME"),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a process did.
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `stemma` in `dir` without `STEMMA_ACTOR` and `STEMMA_FAULT` in the environment (a rule of
/// the caller's own environment must not leak in); `extra` can adjust the command before it runs,
/// for example to set the actor through the environment.
pub fn stemma(dir: &Path, args: &[&str], extra: impl FnOnce(&mut Command)) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stemma"));
    command
        .current_dir(dir)
        .env_remove("STEMMA_ACTOR")
        .env_remove("STEMMA_FAULT")
        .args(args);
    extra(&mut command);
    let output = command.output().unwrap();
    Run {
        code: output.status.code().expect("the process ended by a signal"),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Runs `stemma` in `dir` without `STEMMA_ACTOR` and `STEMMA_FAULT`.
pub fn run(dir: &Path, args: &[&str]) -> Run {
    stemma(dir, args, |_| {})
}

/// Runs `stemma` like [`run`] with injected file system failures (STEMMA-187) instead of
/// directories whose Unix mode was changed, which has no effect on Windows and none for a
/// privileged user. Each rule is `("write", dir)`, `("modify", dir)`, or `("read", path)`; see
/// `stemma_core::fault`. A rule that names nothing that the command touches does nothing, so a
/// test asserts the effect of the failure.
pub fn run_failing(dir: &Path, args: &[&str], rules: &[(&str, &Path)]) -> Run {
    assert!(!rules.is_empty(), "a run without a rule injects nothing");
    let rules: Vec<_> = rules
        .iter()
        .map(|(kind, path)| format!("{kind}={}", path.display()))
        .collect();
    let value = std::env::join_paths(rules).unwrap();
    stemma(dir, args, |command| {
        command.env("STEMMA_FAULT", value);
    })
}

/// Runs `stemma` like [`run`] and asserts that it succeeds.
pub fn ok(dir: &Path, args: &[&str]) -> Run {
    let result = run(dir, args);
    assert_eq!(result.code, 0, "{args:?}: {}", result.stderr);
    result
}

/// A repository made by `init`, with the actor [`ACTOR`].
pub fn repository() -> Dir {
    let dir = Dir::new();
    let result = run(dir.path(), &["init", "--actor", ACTOR]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    dir
}

/// Writes `content` to `path` below `dir`, with the directories above it.
pub fn write(dir: &Path, path: &str, content: &str) {
    let full = dir.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, content).unwrap();
}

/// Tracks `path` with the actor [`ACTOR`] and asserts that it succeeds.
pub fn track_ok(dir: &Path, path: &str) {
    let result = run(dir, &["track", "--actor", ACTOR, path]);
    assert_eq!(result.code, 0, "{}", result.stderr);
}

/// The entries of `op log`, newest first, one JSON object each.
pub fn operations(dir: &Path) -> Vec<String> {
    let result = run(dir, &["op", "log", "--json"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    result.stdout.lines().map(str::to_owned).collect()
}

/// The file of entry `number` of the log.
pub fn entry_file(dir: &Path, number: u64) -> PathBuf {
    dir.join(".stemma/oplog").join(format!("{number:012}"))
}

/// The `previous` line that entry `number` of the log names: the hash of the entry before it, or
/// `-` at the start of the chain (ADR-011).
pub fn previous(dir: &Path, number: u64) -> String {
    if number == 1 {
        return "-".to_owned();
    }
    // An entry that is missing (a test of a gap) starts the chain again.
    fs::read(entry_file(dir, number - 1))
        .ok()
        .and_then(|bytes| Entry::parse(&bytes).ok())
        .and_then(|entry| entry.hash())
        .map_or_else(|| "-".to_owned(), |hash| hash.to_string())
}

/// The stub of entry `number`, as a purge writes it: the header lines of the entry, up to its line
/// `previous`, and the hash of its body.
pub fn stub_text(dir: &Path, number: u64) -> String {
    let text = fs::read_to_string(entry_file(dir, number)).unwrap();
    let entry = Entry::parse(text.as_bytes()).unwrap();
    let head: String = text.split_inclusive('\n').take(5).collect();
    format!("{head}stub {}\n", entry.body_hash().unwrap())
}

/// Writes a stub or a `purge` entry file as a purge would, in the hash chain (ADR-014). A body of
/// `stub` alone becomes the stub of the entry with the number.
pub fn write_stub_entry(dir: &Path, number: u64, body: &str) {
    let text = if body == "stub\n" {
        stub_text(dir, number)
    } else {
        format!(
            "stemma-oplog 3\nnumber {number}\ntime 1700000000\nactor {ACTOR}\n\
             previous {}\n{body}",
            previous(dir, number)
        )
    };
    fs::write(entry_file(dir, number), text).unwrap();
}

/// Takes the references lock as a command of another host does (ADR-008): the core does not take
/// over such a lock, so every writer ends with code 6 (ADR-018). The format of the lock file is
/// not part of the public interface of the core, so the tests write it here and nowhere else.
pub fn hold_the_lock(dir: &Path) {
    fs::write(
        dir.join(".stemma").join("refs.lock"),
        "stemma-lock 1\nhost other-host\npid 4711\ntoken 1-0-left\n",
    )
    .unwrap();
}

/// The number of entry files of the log, counted without `op log`, which reads the references and
/// lists nothing when one of them is damaged.
pub fn entry_count(dir: &Path) -> usize {
    fs::read_dir(dir.join(".stemma/oplog")).unwrap().count()
}

/// The numbers of the entries of the log.
pub fn numbers(dir: &Path) -> Vec<u64> {
    let repository = Repository::open(dir).unwrap();
    repository
        .oplog()
        .entries()
        .unwrap()
        .iter()
        .map(Entry::number)
        .collect()
}

/// The temporary files of a checkout below `dir`, outside `.stemma`.
pub fn temporary_files(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(directory) = pending.pop() {
        // A directory that is gone or busy in the meantime is looked at again by the caller.
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // An entry that the restore renamed in the meantime is gone.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if name != ".stemma" {
                    pending.push(entry.path());
                }
            } else if name.starts_with(".stemma-checkout-") {
                found.push(entry.path().display().to_string());
            }
        }
    }
    found
}

/// The number and the size of the files that [`prepare_restore`] writes. Each file spends a while
/// in its temporary file, and after an interrupt the restore may still finish the file it is on
/// before the handler ends the process; with several files, some are left to restore then, which
/// tells an interrupt in the middle from a restore that was done already.
const RESTORE_FILES: usize = 20;
const RESTORE_FILE_SIZE: usize = 2 * 1024 * 1024;

/// The names of the files that [`prepare_restore`] writes.
pub fn restore_files() -> Vec<String> {
    (0..RESTORE_FILES)
        .map(|number| format!("large{number}.bin"))
        .collect()
}

/// A repository in `dir` whose last snapshot removed the files of [`restore_files`] that an
/// earlier snapshot held. Returns the number of the snapshot that removed them, which `op restore`
/// brings back.
pub fn prepare_restore(dir: &Path) -> String {
    ok(dir, &["init", "--actor", ACTOR]);
    let files = restore_files();
    for (number, name) in files.iter().enumerate() {
        // Bytes that differ from file to file, so that no file is a run of one value.
        let content: Vec<u8> = (0..RESTORE_FILE_SIZE)
            .map(|index| ((index + number) % 251) as u8)
            .collect();
        fs::write(dir.join(name), content).unwrap();
    }
    ok(dir, &["track", "--actor", ACTOR, "."]);
    ok(dir, &["commit", "-m", "files", "--actor", ACTOR]);
    for name in &files {
        fs::remove_file(dir.join(name)).unwrap();
    }
    let before = numbers(dir).len();
    ok(dir, &["commit", "-m", "none", "--actor", ACTOR]);
    // The snapshot that saw the files removed.
    numbers(dir)[before].to_string()
}

/// A token key made with `no-touch-required`, and its signature over the sponsorship of
/// `agent bot` by `human daniel`, which says that nobody touched the token. Made by `ssh-keygen`
/// of OpenSSH 10.6p2 with the software authenticator `sk-dummy`, not by a hardware token.
pub const NO_TOUCH_KEY: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFm09YGZYtVgeW/T3vTXpKAbUH+xJ4DComHFmDyIvwd3AAAABHNzaDo=";
pub const NO_TOUCH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAEoAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgWbT1gZ\n\
li1WB5b9Pe9NekoBtQf7EngMKiYcWYPIi/B3cAAAAEc3NoOgAAAAxzdGVtbWEtcHJvb2YA\n\
AAAAAAAABnNoYTUxMgAAAGcAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAABAFb\n\
xB83riD5IKRIfLc89stDLGwmT7uTREAoPjaANGLY+/UvHVFjrY8VhHf3UckuTO3bmsZwA0\n\
HjYR2GkD+vrFCAASNFZ4\n\
-----END SSH SIGNATURE-----";

/// The search path with `dir` in front, so that a script there stands in for a program.
pub fn path_with(dir: &Path) -> std::ffi::OsString {
    let mut path = dir.as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    path
}
