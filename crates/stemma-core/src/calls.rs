//! The call log (ADR-037): one entry for every call of the agent interface, reads and writes
//! alike, local, next to the operation log and apart from it.
//!
//! The log lies in the metadata directory, one for all worktrees of a repository:
//!
//! ```text
//! <root>/calls/<n>             one file per entry, n as twelve decimal digits from 1
//! <root>/calls-tip             `stemma-calls-tip 1`, the number and the hash of the last entry
//! <root>/calls-start           `stemma-calls-start 1`, the first kept entry after a prune
//! <root>/calls.lock            while a writer writes one entry
//! <root>/calls.lock.guard      stays; its holder holds a lock of the system on it (ADR-008)
//! <root>/calls-tmp/            the scratch of the writers, emptied by the holder of the lock
//! ```
//!
//! An entry is strict text: the lines of [`CallEntry::encode`] in their order and nothing else,
//! at most [`MAX_ENTRY_LEN`] bytes. Each entry names the hash of the one before it, BLAKE3 over
//! `stemma-call-hash 1` and the text of the entry, so a reader finds an entry that was changed or
//! removed. The chain finds damage and accidents, not an attack: whoever can write `.stemma` can
//! compute it again.
//!
//! A writer takes the lock of the call log (`calls.lock`), not the lock of the references, and
//! holds it for one entry: it reads the tip and the last entry, writes the entry to a temporary
//! file in `calls-tmp/`, flushes it, links it to the next number, flushes the directory, and
//! replaces the tip. A writer that stopped between its link and its tip leaves a tip one behind,
//! which is no damage; the next writer writes the tip. A tip further behind, after a tip that
//! could not be replaced more than once, is no damage either as long as it names the hash of its
//! entry, as for the operation log (ADR-011). A tip ahead of the log and a broken link
//! are damage, which no command repairs: a person who has understood the loss moves `calls/`,
//! `calls-tip`, and `calls-start` aside, and the next writer starts a new log.
//!
//! A human prunes the log from the front ([`FsCallLog::prune`], ADR-037, decision 9). Under the
//! lock, the prune writes `calls-start` with the number and the hash of the first kept entry, the
//! actor, and the time, and then removes the older entries. A reader starts at `calls-start`: it
//! ignores the entries before it, so a prune that stopped between the two steps leaves entries
//! that the start already excludes, and it checks the hash of the first kept entry against the
//! start, as the link of that entry names an entry that is gone. A log without `calls-start`
//! starts at entry 1.
//!
//! The writer is used by the API layer for the calls of the agent interface; the command line
//! writes no entry (ADR-037, decision 2).

use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use crate::failure::{Classify, FailureKind};
use crate::fault;
use crate::limit::Limited;
use crate::object::ObjectId;
use crate::oplog::{parse_ranges, ranges_text, OperationName};
use crate::refs::{lock_site, LockHolder, LockSite, RefError, SiteLock};
use crate::store::{
    create_temp, remove_scratch_file, sync_directory, unique_temp_name, StoreError,
};
use crate::{Actor, ActorRef, Authorizer, Decision};

/// The first line of an entry.
const HEADER: &str = "stemma-call 1";

/// The line that the text of an entry follows when it is hashed.
const HASH_HEADER: &str = "stemma-call-hash 1";

/// The first line of the tip file.
const TIP_HEADER: &str = "stemma-calls-tip 1";

/// The first line of the start file.
const START_HEADER: &str = "stemma-calls-start 1";

/// The directory of the entries.
pub const DIR: &str = "calls";

/// The tip file, next to the directory.
pub const TIP_FILE: &str = "calls-tip";

/// The start file, next to the directory: the first kept entry after a prune (ADR-037,
/// decision 9).
pub const START_FILE: &str = "calls-start";

/// The operation for which a prune asks the authorizer, with the target `entry <n>` for the first
/// kept entry.
pub const PRUNE_OPERATION: &str = "prune-calls";

/// The lock file of the writers.
pub const LOCK_FILE: &str = "calls.lock";

/// The guard of the lock, which stays.
pub const GUARD_FILE: &str = "calls.lock.guard";

/// The scratch of the writers.
pub const TEMP_DIR: &str = "calls-tmp";

/// The size of the largest entry. The writer refuses a larger one and the reader reports one as
/// damage.
pub const MAX_ENTRY_LEN: u64 = 64 * 1024;

/// The width of the number in the name of an entry file.
const NUMBER_WIDTH: usize = 12;

/// The largest number of an entry: twelve decimal digits.
pub const MAX_NUMBER: u64 = 999_999_999_999;

/// How long a writer tries again while another process holds the lock (ADR-037, decision 8). The
/// lock is held for a few milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(1);

/// The longest name of an argument.
const MAX_ARGUMENT_NAME_LEN: usize = 32;

/// The longest value of an argument that is recorded.
const MAX_ARGUMENT_VALUE_LEN: usize = 1024;

/// The longest fingerprint of a key in the line `binding`.
const MAX_FINGERPRINT_LEN: usize = 128;

/// The longest name of a worktree in the line `worktree`.
const MAX_WORKTREE_LEN: usize = 255;

/// The hash of an entry of the call log, which the next entry names. Its text is that of an
/// object ID, `b3:` and 64 lowercase hexadecimal digits, but it names an entry, not an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallHash(ObjectId);

impl CallHash {
    fn of(text: &str) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(HASH_HEADER.as_bytes());
        hasher.update(b"\n");
        hasher.update(text.as_bytes());
        Self(ObjectId::from_digest(hasher.finalize()))
    }
}

impl fmt::Display for CallHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for CallHash {
    type Err = crate::object::ObjectIdParseError;

    /// Reads the canonical form only, as [`ObjectId`] does.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        ObjectId::from_str(text).map(Self)
    }
}

/// The identifier of a process of the agent interface: 128 random bits, drawn when the process
/// starts and written into every entry it makes, so that the calls of one process stay together
/// when several processes name the same session (ADR-037, decision 3). Its text is 32 lowercase
/// hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessId([u8; 16]);

impl ProcessId {
    /// Draws a new identifier from the random source of the operating system.
    ///
    /// # Errors
    ///
    /// Returns the error of the operating system if it gives no random bytes.
    pub fn random() -> io::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        Ok(Self(bytes))
    }

    /// The identifier of the bytes, for a test.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for ProcessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for ProcessId {
    type Err = CallEntryError;

    /// Reads 32 lowercase hexadecimal digits and nothing else.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || CallEntryError::Invalid {
            what: "the process identifier is not 32 lowercase hexadecimal digits",
        };
        if text.len() != 32
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(invalid());
        }
        let mut bytes = [0; 16];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte =
                u8::from_str_radix(&text[2 * index..2 * index + 2], 16).map_err(|_| invalid())?;
        }
        Ok(Self(bytes))
    }
}

/// What the server checked about its actor when it started (ADR-036, decision 8; ADR-037,
/// decision 4): the line `binding` of every entry of the process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Binding {
    /// In an enforcing repository, the actor names a register entry whose sponsor matches, and
    /// the key of the server is an active key of that entry. Holds the SSH fingerprint of the key.
    Key(String),
    /// The entry and the sponsor were checked without a key, as a read-only server may start.
    Entry,
    /// Open mode: nothing was checked, the actor is a claim.
    Claim,
}

impl Binding {
    /// The binding of a key, with the fingerprint checked: visible ASCII without spaces.
    ///
    /// # Errors
    ///
    /// Returns [`CallEntryError::Invalid`] for an empty fingerprint, one with another character,
    /// or one longer than 128 bytes.
    pub fn key(fingerprint: impl Into<String>) -> Result<Self, CallEntryError> {
        let fingerprint = fingerprint.into();
        if !is_token(&fingerprint, MAX_FINGERPRINT_LEN) {
            return Err(CallEntryError::Invalid {
                what: "the fingerprint of the binding is not visible ASCII without spaces",
            });
        }
        Ok(Self::Key(fingerprint))
    }
}

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(fingerprint) => write!(f, "key {fingerprint}"),
            Self::Entry => f.write_str("entry"),
            Self::Claim => f.write_str("claim"),
        }
    }
}

/// One argument of a call, by its name: with its value if its class is recordable, and as given
/// without its value (`-`) otherwise (ADR-037, decision 6).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Argument {
    name: String,
    value: Option<String>,
}

impl Argument {
    /// An argument that is recorded with its value. A value that cannot stand on the line, one
    /// with a space, a character outside visible ASCII, longer than 1024 bytes, empty, or `-`,
    /// is recorded without it, so that a value never reaches the log in another form.
    ///
    /// # Errors
    ///
    /// Returns [`CallEntryError::Invalid`] for a name that is not a lowercase letter followed by
    /// lowercase letters, digits, and `-`, at most 32 bytes.
    pub fn value(
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self, CallEntryError> {
        let value = value.into();
        let value = (is_token(&value, MAX_ARGUMENT_VALUE_LEN) && value != "-").then_some(value);
        Self::named(name.into(), value)
    }

    /// An argument that is recorded as given, without its value.
    ///
    /// # Errors
    ///
    /// See [`value`](Self::value).
    pub fn withheld(name: impl Into<String>) -> Result<Self, CallEntryError> {
        Self::named(name.into(), None)
    }

    fn named(name: String, value: Option<String>) -> Result<Self, CallEntryError> {
        if !valid_argument_name(&name) {
            return Err(CallEntryError::Invalid {
                what: "the name of an argument is not a lowercase letter followed by lowercase \
                       letters, digits, and `-`, at most 32 bytes",
            });
        }
        Ok(Self { name, value })
    }

    /// The name of the argument.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value, or `None` if it is not recorded.
    pub fn recorded(&self) -> Option<&str> {
        self.value.as_deref()
    }
}

/// Whether the name of an argument is one token of the line: a lowercase letter followed by
/// lowercase letters, digits, and `-`, at most 32 bytes.
fn valid_argument_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ARGUMENT_NAME_LEN
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether the text is one token of a line: visible ASCII without spaces, not empty, and not longer
/// than `max` bytes.
fn is_token(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// What a call did, as the writer records it: everything of an entry except its number and the
/// hash of the entry before it, which the writer adds under the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    time: i64,
    actor: Actor,
    process: ProcessId,
    binding: Binding,
    worktree: Option<String>,
    operation: OperationName,
    arguments: Vec<Argument>,
    code: u8,
    limited: Option<Limited>,
    duration_ms: u64,
    oplog: Vec<(u64, u64)>,
}

/// The fields of a [`CallRecord`] that stay the same for every call of one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOrigin {
    /// The actor of the process, as it declares it.
    pub actor: Actor,
    /// The identifier of the process.
    pub process: ProcessId,
    /// What the process checked about its actor when it started.
    pub binding: Binding,
    /// The name of the linked worktree that the process is bound to, `None` for the main one.
    pub worktree: Option<String>,
}

impl CallRecord {
    /// A record of one call. The arguments are sorted by their names; the numbers of the entries
    /// of the operation log are sorted and written as ranges.
    ///
    /// # Errors
    ///
    /// Returns [`CallEntryError::Invalid`] for two arguments of the same name, a name of a
    /// worktree that is empty, longer than 255 bytes, or not visible ASCII without spaces, or a
    /// number of the operation log that is 0 or beyond [`crate::oplog::MAX_NUMBER`].
    pub fn new(
        origin: &CallOrigin,
        time: i64,
        operation: OperationName,
        mut arguments: Vec<Argument>,
        code: u8,
        duration_ms: u64,
        mut oplog: Vec<u64>,
    ) -> Result<Self, CallEntryError> {
        arguments.sort_by(|left, right| left.name.cmp(&right.name));
        if arguments
            .windows(2)
            .any(|pair| pair[0].name == pair[1].name)
        {
            return Err(CallEntryError::Invalid {
                what: "two arguments have the same name",
            });
        }
        if let Some(worktree) = &origin.worktree {
            if !is_token(worktree, MAX_WORKTREE_LEN) {
                return Err(CallEntryError::Invalid {
                    what: "the name of the worktree is not visible ASCII without spaces",
                });
            }
        }
        oplog.sort_unstable();
        oplog.dedup();
        if oplog
            .iter()
            .any(|number| *number == 0 || *number > crate::oplog::MAX_NUMBER)
        {
            return Err(CallEntryError::Invalid {
                what: "a number of the operation log is out of range",
            });
        }
        Ok(Self {
            time,
            actor: origin.actor.clone(),
            process: origin.process,
            binding: origin.binding.clone(),
            worktree: origin.worktree.clone(),
            operation,
            arguments,
            code,
            limited: None,
            duration_ms,
            oplog: to_ranges(&oplog),
        })
    }

    /// The record with the line `limited` (ADR-038, decisions 7 and 8): a call that the local
    /// limit refused, whose operation did not run, or a call that a hub answered with 429.
    #[must_use]
    pub fn with_limited(self, limited: Option<Limited>) -> Self {
        Self { limited, ..self }
    }
}

/// Groups sorted numbers without duplicates into ranges.
fn to_ranges(numbers: &[u64]) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for &number in numbers {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == number => *end = number,
            _ => ranges.push((number, number)),
        }
    }
    ranges
}

/// One entry of the call log: its number, the hash of the entry before it (`None` for the first
/// one), and the record of the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEntry {
    number: u64,
    previous: Option<CallHash>,
    record: CallRecord,
}

impl CallEntry {
    /// The entry with the number after the entry with the hash.
    ///
    /// # Errors
    ///
    /// Returns [`CallEntryError::Invalid`] for a number of 0 or beyond [`MAX_NUMBER`], and for
    /// entry 1 with a hash before it or a later one without.
    pub fn linked(
        number: u64,
        previous: Option<CallHash>,
        record: CallRecord,
    ) -> Result<Self, CallEntryError> {
        if !(1..=MAX_NUMBER).contains(&number) {
            return Err(CallEntryError::Invalid {
                what: "the number of the entry is out of range",
            });
        }
        if (number == 1) != previous.is_none() {
            return Err(CallEntryError::Invalid {
                what: "only entry 1 names no entry before it",
            });
        }
        Ok(Self {
            number,
            previous,
            record,
        })
    }

    /// The number of the entry.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The hash of the entry before it, `None` for entry 1.
    pub fn previous(&self) -> Option<CallHash> {
        self.previous
    }

    /// The hash of this entry, which the next entry names.
    pub fn hash(&self) -> CallHash {
        CallHash::of(&self.text())
    }

    /// The time at which the entry was written, in seconds since the Unix epoch.
    pub fn time(&self) -> i64 {
        self.record.time
    }

    /// The actor of the process, as it declared it.
    pub fn actor(&self) -> &Actor {
        &self.record.actor
    }

    /// The identifier of the process.
    pub fn process(&self) -> ProcessId {
        self.record.process
    }

    /// What the process checked about its actor when it started.
    pub fn binding(&self) -> &Binding {
        &self.record.binding
    }

    /// The linked worktree of the call, `None` for the main one.
    pub fn worktree(&self) -> Option<&str> {
        self.record.worktree.as_deref()
    }

    /// The operation of the layer that ran.
    pub fn operation(&self) -> &OperationName {
        &self.record.operation
    }

    /// The arguments that were given, sorted by name.
    pub fn arguments(&self) -> &[Argument] {
        &self.record.arguments
    }

    /// The exit code of the answer (ADR-018).
    pub fn code(&self) -> u8 {
        self.record.code
    }

    /// The limit that the call met: the local one, which refused it before its operation, or the
    /// one of a hub; `None` for a call that met none (ADR-038).
    pub fn limited(&self) -> Option<Limited> {
        self.record.limited
    }

    /// The duration of the call in milliseconds.
    pub fn duration_ms(&self) -> u64 {
        self.record.duration_ms
    }

    /// The ranges of the numbers of the entries of the operation log that the call wrote.
    pub fn oplog(&self) -> &[(u64, u64)] {
        &self.record.oplog
    }

    fn text(&self) -> String {
        let record = &self.record;
        let mut text = format!(
            "{HEADER}\nnumber {}\ntime {}\nactor {}\nprevious {}\nprocess {}\nbinding {}\n",
            self.number,
            record.time,
            record.actor,
            self.previous
                .map_or_else(|| "-".to_owned(), |hash| hash.to_string()),
            record.process,
            record.binding,
        );
        if let Some(worktree) = &record.worktree {
            text.push_str(&format!("worktree {worktree}\n"));
        }
        text.push_str(&format!("operation {}\n", record.operation));
        for argument in &record.arguments {
            text.push_str(&format!(
                "argument {} {}\n",
                argument.name,
                argument.value.as_deref().unwrap_or("-")
            ));
        }
        text.push_str(&format!("code {}\n", record.code));
        if let Some(limited) = &record.limited {
            text.push_str(&format!("limited {limited}\n"));
        }
        text.push_str(&format!("duration-ms {}\n", record.duration_ms));
        if !record.oplog.is_empty() {
            text.push_str(&format!("oplog {}\n", ranges_text(&record.oplog)));
        }
        text
    }

    /// The entry as the file holds it: the lines `stemma-call 1`, `number`, `time`, `actor`,
    /// `previous`, `process`, `binding`, `worktree` (for a linked worktree only), `operation`,
    /// one `argument` for each argument given, sorted by name, `code`, `limited` (only for a call
    /// that met a limit, ADR-038), `duration-ms`, and `oplog` (only if the call wrote entries of
    /// the operation log), in this order, each ended by a newline.
    pub fn encode(&self) -> Vec<u8> {
        self.text().into_bytes()
    }

    /// Reads an entry in exactly the form of [`encode`](Self::encode). An unknown line, a line out
    /// of its order, a value that is not in canonical form, and anything after the last line are
    /// refused, so a later line comes with a new version of the encoding.
    ///
    /// # Errors
    ///
    /// Returns [`CallEntryError::Malformed`] with the number of the line, counted from 1, or 0 for
    /// a file that is not UTF-8 or does not end with a newline.
    pub fn parse(bytes: &[u8]) -> Result<Self, CallEntryError> {
        let text = std::str::from_utf8(bytes).map_err(|_| CallEntryError::Malformed {
            line: 0,
            what: "the entry is not UTF-8",
        })?;
        let body = text.strip_suffix('\n').ok_or(CallEntryError::Malformed {
            line: 0,
            what: "the entry does not end with a newline",
        })?;
        let lines: Vec<&str> = body.split('\n').collect();
        let mut reader = Lines {
            lines: &lines,
            index: 0,
        };
        if reader.next()? != HEADER {
            return Err(reader.malformed("the first line is not `stemma-call 1`"));
        }
        let number = reader.field("number", parse_number)?;
        let time = reader.field("time", parse_time)?;
        let actor = reader.field("actor", |text| {
            let actor = Actor::from_str(text).ok()?;
            (actor.to_string() == text).then_some(actor)
        })?;
        let previous = reader.field("previous", |text| match text {
            "-" => Some(None),
            hash => CallHash::from_str(hash).ok().map(Some),
        })?;
        let process = reader.field("process", |text| ProcessId::from_str(text).ok())?;
        let binding = reader.field("binding", |text| match text.split_once(' ') {
            None if text == "entry" => Some(Binding::Entry),
            None if text == "claim" => Some(Binding::Claim),
            Some(("key", fingerprint)) => Binding::key(fingerprint).ok(),
            _ => None,
        })?;
        let worktree = reader.optional("worktree", |text| {
            is_token(text, MAX_WORKTREE_LEN).then(|| text.to_owned())
        })?;
        let operation = reader.field("operation", |text| OperationName::try_new(text).ok())?;
        let mut arguments: Vec<Argument> = Vec::new();
        while let Some(argument) = reader.optional("argument", |text| {
            let (name, value) = text.split_once(' ')?;
            let argument = if value == "-" {
                Argument::withheld(name).ok()?
            } else {
                let argument = Argument::value(name, value).ok()?;
                argument.value.is_some().then_some(argument)?
            };
            Some(argument)
        })? {
            if arguments
                .last()
                .is_some_and(|last| last.name >= argument.name)
            {
                return Err(reader.malformed("the arguments are not sorted by name, or repeat one"));
            }
            arguments.push(argument);
        }
        let code = reader.field("code", |text| parse_number(text)?.try_into().ok())?;
        let limited = reader.optional("limited", Limited::parse)?;
        let duration_ms = reader.field("duration-ms", parse_number)?;
        let oplog = reader
            .optional("oplog", |text| {
                if text == "-" {
                    return None;
                }
                let ranges = parse_ranges(text)?;
                ranges
                    .iter()
                    .all(|(start, end)| *start >= 1 && *end <= crate::oplog::MAX_NUMBER)
                    .then_some(ranges)
            })?
            .unwrap_or_default();
        if reader.index != lines.len() {
            return Err(CallEntryError::Malformed {
                line: reader.index + 1,
                what: "an unknown line or a line out of its order",
            });
        }
        let record = CallRecord {
            time,
            actor,
            process,
            binding,
            worktree,
            operation,
            arguments,
            code,
            limited,
            duration_ms,
            oplog,
        };
        // The line that the refusal of `linked` names: `number` for a number out of range, and
        // `previous` for a link that does not fit the number.
        let line = if (1..=MAX_NUMBER).contains(&number) {
            5
        } else {
            2
        };
        Self::linked(number, previous, record).map_err(|error| match error {
            CallEntryError::Invalid { what } => CallEntryError::Malformed { line, what },
            other => other,
        })
    }
}

/// The lines of an entry as the parser reads them, one after the other.
struct Lines<'a> {
    lines: &'a [&'a str],
    index: usize,
}

impl<'a> Lines<'a> {
    fn malformed(&self, what: &'static str) -> CallEntryError {
        CallEntryError::Malformed {
            line: self.index.max(1),
            what,
        }
    }

    fn next(&mut self) -> Result<&'a str, CallEntryError> {
        let line = *self
            .lines
            .get(self.index)
            .ok_or(CallEntryError::Malformed {
                line: self.index + 1,
                what: "a line is missing",
            })?;
        self.index += 1;
        Ok(line)
    }

    /// Reads the line `<key> <value>` and parses the value.
    fn field<T>(
        &mut self,
        key: &'static str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<T, CallEntryError> {
        let line = self.next()?;
        let value = line
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix(' '))
            .ok_or_else(|| self.malformed("a line is missing or out of its order"))?;
        parse(value).ok_or_else(|| self.malformed("a value is not in canonical form"))
    }

    /// Reads the line `<key> <value>` if the next line has the key, and leaves it otherwise.
    fn optional<T>(
        &mut self,
        key: &'static str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<Option<T>, CallEntryError> {
        let has_key = self
            .lines
            .get(self.index)
            .and_then(|line| line.strip_prefix(key))
            .is_some_and(|rest| rest.starts_with(' '));
        if has_key {
            self.field(key, parse).map(Some)
        } else {
            Ok(None)
        }
    }
}

/// Reads a number in canonical form: decimal digits without a leading zero, or `0`.
fn parse_number(text: &str) -> Option<u64> {
    let canonical = !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    canonical.then(|| text.parse().ok()).flatten()
}

/// Reads a time in canonical form: a number, with `-` before it if it is negative.
fn parse_time(text: &str) -> Option<i64> {
    match text.strip_prefix('-') {
        Some(rest) if rest != "0" => {
            let magnitude = parse_number(rest)?;
            0i64.checked_sub_unsigned(magnitude)
        }
        Some(_) => None,
        None => parse_number(text)?.try_into().ok(),
    }
}

/// Why an entry cannot be made or read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallEntryError {
    /// The parts of an entry do not form one.
    Invalid {
        /// What is wrong.
        what: &'static str,
    },
    /// The file of an entry is not in the form of [`CallEntry::encode`].
    Malformed {
        /// The line, counted from 1; 0 for the whole file.
        line: usize,
        /// What is wrong.
        what: &'static str,
    },
}

impl fmt::Display for CallEntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { what } => f.write_str(what),
            Self::Malformed { line: 0, what } => f.write_str(what),
            Self::Malformed { line, what } => write!(f, "line {line}: {what}"),
        }
    }
}

impl Error for CallEntryError {}

/// The tip file as it was read: the number and the hash of the last entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tip {
    number: u64,
    hash: CallHash,
}

/// The state of the end of the log, as a check finds it: the number and the hash of the last
/// entry, or `None` for an empty log.
type End = Option<(u64, CallHash)>;

/// The start of the call log after a prune (ADR-037, decision 9): the number and the hash of the
/// first kept entry, the actor of the prune, and its time in seconds since the Unix epoch.
///
/// ```text
/// stemma-calls-start 1
/// number 42
/// hash b3:7f0c…91aa
/// actor human daniel
/// time 1767000000
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallsStart {
    number: u64,
    hash: CallHash,
    actor: Actor,
    time: i64,
}

impl CallsStart {
    /// The number of the first kept entry.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The hash of the first kept entry.
    pub fn hash(&self) -> CallHash {
        self.hash
    }

    /// The actor of the prune that wrote the start.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The time of the prune, in seconds since the Unix epoch.
    pub fn time(&self) -> i64 {
        self.time
    }

    fn encode(&self) -> String {
        format!(
            "{START_HEADER}\nnumber {}\nhash {}\nactor {}\ntime {}\n",
            self.number, self.hash, self.actor, self.time
        )
    }

    /// Reads the start file in its canonical form only: the lines of [`encode`](Self::encode)
    /// and nothing else, with a number from 2 and an actor that is no agent, as a prune writes it.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let rest = text.strip_prefix(START_HEADER)?.strip_prefix('\n')?;
        let (number, rest) = rest.strip_prefix("number ")?.split_once('\n')?;
        let (hash, rest) = rest.strip_prefix("hash ")?.split_once('\n')?;
        let (actor, rest) = rest.strip_prefix("actor ")?.split_once('\n')?;
        let time = rest.strip_prefix("time ")?.strip_suffix('\n')?;
        // As the writer: only a human prunes, and a prune that keeps entry 1 writes no start. A
        // start can be written by hand, so the reader does not trust that a prune wrote it.
        let start = Self {
            number: parse_number(number).filter(|number| (2..=MAX_NUMBER).contains(number))?,
            hash: CallHash::from_str(hash).ok()?,
            actor: Actor::from_str(actor)
                .ok()
                .filter(|actor| !matches!(actor.view(), ActorRef::Agent { .. }))?,
            time: parse_time(time)?,
        };
        (start.encode() == text).then_some(start)
    }
}

/// What a prune did: the first kept entry, and how many entries before it it removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pruned {
    first: u64,
    removed: u64,
}

impl Pruned {
    /// The number of the first kept entry.
    pub fn first(&self) -> u64 {
        self.first
    }

    /// How many entries the prune removed, also those that a prune that stopped had left.
    pub fn removed(&self) -> u64 {
        self.removed
    }
}

/// The entries of the log as a listing finds them: the start, if a prune wrote one, and the
/// numbers from the first entry on, in ascending order and without a gap. The entries before the
/// start are not among them.
struct Layout {
    start: Option<CallsStart>,
    numbers: Vec<u64>,
}

impl Layout {
    /// The number of the first entry: the one of the start, or 1.
    fn first(&self) -> u64 {
        first_of(self.start.as_ref())
    }
}

/// The number of the first entry for the start: the one it names, or 1 without a start.
fn first_of(start: Option<&CallsStart>) -> u64 {
    start.map_or(1, CallsStart::number)
}

/// The call log of a repository, below its metadata directory.
#[derive(Debug, Clone)]
pub struct FsCallLog {
    root: PathBuf,
}

impl FsCallLog {
    /// The call log that keeps its files below `root`, the metadata directory of the repository.
    /// Nothing is checked or made here.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn dir(&self) -> PathBuf {
        self.root.join(DIR)
    }

    fn tip_path(&self) -> PathBuf {
        self.root.join(TIP_FILE)
    }

    fn start_path(&self) -> PathBuf {
        self.root.join(START_FILE)
    }

    fn temp_dir(&self) -> PathBuf {
        self.root.join(TEMP_DIR)
    }

    fn path_of(&self, number: u64) -> PathBuf {
        self.dir().join(format!("{number:0NUMBER_WIDTH$}"))
    }

    /// Reads the start and lists the numbers of the entries from the first one on, in ascending
    /// order and without a gap; the entries before the start are left out. A log without its
    /// directory is empty. A name that starts with a dot is skipped, as editors leave such
    /// names; any other name that is not the number of an entry is reported. A listing is not a
    /// snapshot while a writer links a file or a prune removes the entries before its start, so a
    /// gap is reported only if a second reading of the start and listing shows it too. A start
    /// without its entry is damage.
    fn layout(&self) -> Result<Layout, CallLogError> {
        let mut layout = self.layout_once()?;
        if first_gap(&layout.numbers, layout.first()).is_some() {
            layout = self.layout_once()?;
            if let Some(missing) = first_gap(&layout.numbers, layout.first()) {
                return Err(CallLogError::Gap {
                    path: self.dir(),
                    missing,
                });
            }
        }
        Ok(layout)
    }

    fn layout_once(&self) -> Result<Layout, CallLogError> {
        let start = self.read_start()?;
        let all = self.scan()?;
        let first = first_of(start.as_ref());
        if let Some(start) = &start {
            let last = all.last().copied().unwrap_or(0);
            if last < first {
                return Err(CallLogError::StartAhead {
                    path: self.start_path(),
                    start: start.number,
                    last,
                });
            }
        }
        let numbers = all.into_iter().filter(|number| *number >= first).collect();
        Ok(Layout { start, numbers })
    }

    fn scan(&self) -> Result<Vec<u64>, CallLogError> {
        let dir = self.dir();
        let entries = match fault::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(CallLogError::io("read the directory", &dir)(error)),
        };
        let mut numbers = Vec::new();
        for item in entries {
            let item = item.map_err(CallLogError::io("read the directory", &dir))?;
            let name = item.file_name();
            if name.as_encoded_bytes().first() == Some(&b'.') {
                continue;
            }
            // A directory or a link with the name of an entry is no entry either.
            let is_file = item.file_type().is_ok_and(|kind| kind.is_file());
            let number = name
                .to_str()
                .and_then(parse_file_name)
                .filter(|_| is_file)
                .ok_or_else(|| CallLogError::UnexpectedFile { path: item.path() })?;
            numbers.push(number);
        }
        numbers.sort_unstable();
        Ok(numbers)
    }

    /// Reads the tip file: `None` if there is none.
    fn read_tip(&self) -> Result<Option<Tip>, CallLogError> {
        let path = self.tip_path();
        let bytes = match fault::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(CallLogError::io("read the tip file", &path)(error)),
        };
        let parse = |text: &str| -> Option<Tip> {
            let rest = text.strip_prefix(TIP_HEADER)?.strip_prefix('\n')?;
            let (number, rest) = rest.strip_prefix("number ")?.split_once('\n')?;
            let number = parse_number(number).filter(|number| (1..=MAX_NUMBER).contains(number))?;
            let hash = rest.strip_prefix("hash ")?.strip_suffix('\n')?;
            let hash = CallHash::from_str(hash).ok()?;
            Some(Tip { number, hash })
        };
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(parse)
            .map(Some)
            .ok_or(CallLogError::BadTip { path })
    }

    /// Reads the start file: `None` if there is none, so the log starts at entry 1.
    fn read_start(&self) -> Result<Option<CallsStart>, CallLogError> {
        let path = self.start_path();
        match fault::read(&path) {
            Ok(bytes) => CallsStart::parse(&bytes)
                .map(Some)
                .ok_or(CallLogError::BadStart { path }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(CallLogError::io("read the start file", &path)(error)),
        }
    }

    /// The start of the log after a prune, `None` for a log that starts at entry 1 (ADR-037,
    /// decision 9).
    ///
    /// # Errors
    ///
    /// [`CallLogError::BadStart`] if the start file is not in canonical form, and
    /// [`CallLogError::Io`] if it cannot be read.
    pub fn start(&self) -> Result<Option<CallsStart>, CallLogError> {
        self.read_start()
    }

    /// Reads the entry with the number.
    ///
    /// # Errors
    ///
    /// Returns [`CallLogError::Missing`] if there is none, [`CallLogError::Corrupt`] if it is not
    /// in the form of [`CallEntry::encode`], larger than [`MAX_ENTRY_LEN`], or holds another
    /// number than its name, and [`CallLogError::Io`] if it cannot be read.
    pub fn read(&self, number: u64) -> Result<CallEntry, CallLogError> {
        let path = self.path_of(number);
        let file = match fault::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(CallLogError::Missing { path, number });
            }
            Err(error) => return Err(CallLogError::io("open the entry", &path)(error)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_ENTRY_LEN + 1)
            .read_to_end(&mut bytes)
            .map_err(CallLogError::io("read the entry", &path))?;
        let corrupt = |reason: CallEntryError| CallLogError::Corrupt {
            path: path.clone(),
            reason,
        };
        if bytes.len() as u64 > MAX_ENTRY_LEN {
            return Err(corrupt(CallEntryError::Malformed {
                line: 0,
                what: "the entry is larger than 64 KiB",
            }));
        }
        let entry = CallEntry::parse(&bytes).map_err(corrupt)?;
        if entry.number != number {
            return Err(corrupt(CallEntryError::Malformed {
                line: 2,
                what: "the number is not the one of the file name",
            }));
        }
        Ok(entry)
    }

    /// Checks that the log can take an entry, before an operation of the agent interface runs
    /// (ADR-037, decision 5). It takes the lock of the call log for a moment and releases it, so
    /// that a lock that stays held (left on another host, or in a form without a guard) refuses
    /// the call before a write runs, and not only after it; it then reads without the lock, as
    /// the writer may take it in between. The tip is read before the directory is listed,
    /// so a writer at work cannot make the tip look ahead. A tip that is missing or behind the
    /// last entry is no damage: a writer that stopped between its link and its tip leaves it so.
    /// The last entry has to link to the one before it, and the tip has to name the hash of its
    /// entry.
    ///
    /// # Errors
    ///
    /// [`CallLogError::Locked`] and [`CallLogError::Lock`] as for [`append`](Self::append), the
    /// damage of [`CallLogError::is_damage`], and [`CallLogError::Io`] if a file cannot be read.
    pub fn check(&self) -> Result<(), CallLogError> {
        drop(self.lock()?);
        self.end().map(drop)
    }

    /// The number and the hash of the last entry, after the checks of [`check`](Self::check).
    /// The last entry links to the one before it, or, as the first entry after a prune, has the
    /// hash that the start names.
    fn end(&self) -> Result<End, CallLogError> {
        self.read_twice(Self::end_once)
    }

    /// Runs a read of a reader that takes no lock, and runs it once more if it finds damage. A
    /// prune removes entries while such a reader runs: the reader may then miss an entry that it
    /// listed, or read a tip from before the prune and a start from after it. The second read
    /// sees the log after the prune; damage that is real is found again.
    fn read_twice<T>(
        &self,
        read: impl Fn(&Self) -> Result<T, CallLogError>,
    ) -> Result<T, CallLogError> {
        match read(self) {
            Err(error) if error.is_damage() => read(self),
            other => other,
        }
    }

    fn end_once(&self) -> Result<End, CallLogError> {
        let tip = self.read_tip()?;
        let layout = self.layout()?;
        let first = layout.first();
        let Some(&last) = layout.numbers.last() else {
            return match tip {
                Some(tip) => Err(self.tip_ahead(tip.number, 0)),
                None => Ok(None),
            };
        };
        let tip = self.tip_within(tip, first, last)?;
        let entry = self.read(last)?;
        let hash = entry.hash();
        if last > first {
            let before = self.read(last - 1)?;
            if entry.previous != Some(before.hash()) {
                return Err(CallLogError::BrokenLink {
                    path: self.path_of(last),
                    number: last,
                });
            }
        } else if let Some(start) = &layout.start {
            if hash != start.hash {
                return Err(self.start_mismatch(start.number));
            }
        }
        if let Some(tip) = tip {
            let named = if tip.number == last {
                hash
            } else {
                self.read(tip.number)?.hash()
            };
            if named != tip.hash {
                return Err(CallLogError::TipMismatch {
                    path: self.tip_path(),
                    number: tip.number,
                });
            }
        }
        Ok(Some((last, hash)))
    }

    fn tip_ahead(&self, tip: u64, last: u64) -> CallLogError {
        CallLogError::TipAhead {
            path: self.tip_path(),
            tip,
            last,
        }
    }

    fn start_mismatch(&self, number: u64) -> CallLogError {
        CallLogError::StartMismatch {
            path: self.start_path(),
            number,
        }
    }

    /// Checks that the tip names an entry between the first and the last one.
    fn tip_within(
        &self,
        tip: Option<Tip>,
        first: u64,
        last: u64,
    ) -> Result<Option<Tip>, CallLogError> {
        let Some(tip) = tip else {
            return Ok(None);
        };
        if tip.number > last {
            return Err(self.tip_ahead(tip.number, last));
        }
        if tip.number < first {
            return Err(CallLogError::TipBeforeStart {
                path: self.tip_path(),
                tip: tip.number,
                first,
            });
        }
        Ok(Some(tip))
    }

    /// Reads every entry, in the order of the numbers, and checks the chain from the first entry
    /// and the tip, for a reader such as `stemma op calls` (ADR-037, decision 10). The first entry
    /// is entry 1, or, after a prune, the entry that the start names, whose hash has to be the one
    /// of the start. It takes no lock, and it reads the log once more if it finds damage, as a prune
    /// may remove entries while it reads.
    ///
    /// # Errors
    ///
    /// The damage of [`CallLogError::is_damage`], and [`CallLogError::Io`] if a file cannot be
    /// read.
    pub fn entries(&self) -> Result<Vec<CallEntry>, CallLogError> {
        self.read_twice(Self::entries_once)
    }

    fn entries_once(&self) -> Result<Vec<CallEntry>, CallLogError> {
        let tip = self.read_tip()?;
        let Layout { start, numbers } = self.layout()?;
        let first = first_of(start.as_ref());
        let last = numbers.last().copied().unwrap_or(0);
        let tip = if numbers.is_empty() {
            if let Some(tip) = tip {
                return Err(self.tip_ahead(tip.number, 0));
            }
            None
        } else {
            self.tip_within(tip, first, last)?
        };
        let mut entries: Vec<CallEntry> = Vec::with_capacity(numbers.len());
        for number in numbers {
            let entry = self.read(number)?;
            match (entries.last(), &start) {
                (None, Some(start)) => {
                    if entry.hash() != start.hash {
                        return Err(self.start_mismatch(number));
                    }
                }
                (before, _) => {
                    if entry.previous != before.map(CallEntry::hash) {
                        return Err(CallLogError::BrokenLink {
                            path: self.path_of(number),
                            number,
                        });
                    }
                }
            }
            entries.push(entry);
        }
        if let Some(tip) = tip {
            let index = usize::try_from(tip.number - first).unwrap_or(usize::MAX);
            if entries.get(index).map(CallEntry::hash) != Some(tip.hash) {
                return Err(CallLogError::TipMismatch {
                    path: self.tip_path(),
                    number: tip.number,
                });
            }
        }
        Ok(entries)
    }

    /// The entries from the last one backwards, newest first, down to the first entry whose time
    /// is `after` or earlier, which is read but not returned: the entries that a limit counts
    /// (ADR-038, decision 2), with `after` the start of its longest window. An entry whose time
    /// lies after `after` does not end the reading, also one that lies after the time of the
    /// check, as after a clock that was set back; the first entry at `after` or earlier does, even
    /// if an older entry has a later time. Each
    /// entry read has to link to the one before it, as for [`entries`](Self::entries); the
    /// reading ends at the first entry of the log. It takes no lock, and it reads the log once
    /// more if it finds damage, as a prune may remove entries while it reads.
    ///
    /// # Errors
    ///
    /// The damage of [`CallLogError::is_damage`], and [`CallLogError::Io`] if a file cannot be
    /// read.
    pub fn recent(&self, after: i64) -> Result<Vec<CallEntry>, CallLogError> {
        self.read_twice(|log| log.recent_once(after))
    }

    fn recent_once(&self, after: i64) -> Result<Vec<CallEntry>, CallLogError> {
        let Layout { start, numbers } = self.layout()?;
        let mut entries: Vec<CallEntry> = Vec::new();
        let mut later: Option<CallEntry> = None;
        for &number in numbers.iter().rev() {
            let entry = self.read(number)?;
            if let Some(later) = &later {
                if later.previous != Some(entry.hash()) {
                    return Err(CallLogError::BrokenLink {
                        path: self.path_of(later.number),
                        number: later.number,
                    });
                }
            }
            if entry.time() <= after {
                return Ok(entries);
            }
            later = Some(entry.clone());
            entries.push(entry);
        }
        // The reading reached the first entry of the log: the one that the start names, or entry 1,
        // which names no entry before it.
        match (&start, entries.last()) {
            (Some(start), Some(first)) if first.hash() != start.hash => {
                return Err(self.start_mismatch(first.number));
            }
            (None, Some(first)) if first.previous.is_some() => {
                return Err(CallLogError::BrokenLink {
                    path: self.path_of(first.number),
                    number: first.number,
                });
            }
            _ => {}
        }
        Ok(entries)
    }

    /// Writes the entry of a call after the last one (ADR-037, decision 8). It takes the lock of
    /// the call log, tries again for up to one second while another process holds it, makes
    /// `calls/` and `calls-tmp/` if they are missing, and empties `calls-tmp/` of what a writer
    /// that stopped left. Under the lock it checks the end of the log as
    /// [`check`](Self::check) does, writes the entry to a temporary file, flushes it, links it to
    /// the next number, flushes the directory, and replaces the tip. A tip that cannot be
    /// replaced is no failure: the entry is in place, and the next writer writes the tip.
    ///
    /// # Errors
    ///
    /// [`CallLogError::Locked`] if the lock stays held, [`CallLogError::Lock`] if the lock file
    /// cannot be made, the damage of [`CallLogError::is_damage`], [`CallLogError::TooLarge`] and
    /// [`CallLogError::Full`] for an entry that cannot be written, [`CallLogError::NotFlushed`]
    /// for an entry that is in place but not known to be flushed, and [`CallLogError::Io`] if the
    /// storage fails.
    pub fn append(&self, record: CallRecord) -> Result<CallEntry, CallLogError> {
        self.append_with(|| Ok(record))
    }

    /// Writes an entry as [`append`](Self::append) does, with the record that `make` returns once
    /// the lock is held, so that the time of the entry is the time at which it is written and
    /// grows with its number (ADR-037, decision 4), also after a wait for the lock.
    ///
    /// # Errors
    ///
    /// See [`append`](Self::append), and [`CallLogError::Entry`] if `make` fails.
    pub fn append_with(
        &self,
        make: impl FnOnce() -> Result<CallRecord, CallEntryError>,
    ) -> Result<CallEntry, CallLogError> {
        let _lock = self.lock()?;
        let record = make().map_err(CallLogError::Entry)?;
        let temp_dir = self.temp_dir();
        for dir in [self.dir(), temp_dir.clone()] {
            match fault::create_dir(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(CallLogError::io("create the directory", &dir)(error)),
            }
        }
        // A new directory is an entry of the metadata directory, which is flushed before the
        // first entry can count as written.
        if let Err(error) = sync_directory(&self.root) {
            return Err(CallLogError::io("flush the directory", &self.root)(
                store_io(error),
            ));
        }
        // What a writer that stopped left; no other writer works while the lock is held.
        if let Ok(items) = fault::read_dir(&temp_dir) {
            for item in items.flatten() {
                if item.file_type().is_ok_and(|kind| !kind.is_dir()) {
                    remove_scratch_file(&item.path());
                }
            }
        }
        let end = self.end()?;
        let (number, previous) = match end {
            Some((last, hash)) => (last + 1, Some(hash)),
            None => (1, None),
        };
        if number > MAX_NUMBER {
            return Err(CallLogError::Full);
        }
        let entry = CallEntry::linked(number, previous, record).map_err(CallLogError::Entry)?;
        let encoded = entry.encode();
        if encoded.len() as u64 > MAX_ENTRY_LEN {
            return Err(CallLogError::TooLarge {
                size: encoded.len(),
            });
        }
        let (mut file, temp) =
            create_temp(&temp_dir, &mut unique_temp_name).map_err(CallLogError::from_store)?;
        file.write_all(&encoded)
            .map_err(CallLogError::io("write the temporary file", &temp.path))?;
        file.sync_all()
            .map_err(CallLogError::io("flush the temporary file", &temp.path))?;
        drop(file);
        let path = self.path_of(number);
        fault::hard_link(&temp.path, &path).map_err(CallLogError::io(
            "publish the entry with a hard link",
            &path,
        ))?;
        drop(temp);
        let dir = self.dir();
        if let Err(error) = sync_directory(&dir) {
            return Err(CallLogError::NotFlushed {
                number,
                path: dir,
                source: store_io(error),
            });
        }
        // Best effort: a tip one behind is accepted by the next writer, which writes its own.
        let _ = self.write_tip(&entry);
        Ok(entry)
    }

    /// Prunes the log from the front (ADR-037, decision 9): entry `first` becomes the first entry,
    /// and the entries before it are removed. Only a human may prune, as the call log is the trace
    /// of the calls of agents; the authorizer is asked for [`PRUNE_OPERATION`] with the target
    /// `entry <first>`. Under the lock of the call log, the prune checks the whole chain, writes
    /// the tip for the last entry, writes the start file with the number and the hash of entry
    /// `first`, `actor`, and `time`, and then removes the older entries. A stop between the start
    /// and the removal leaves entries that the start already excludes; a prune with the same
    /// `first` removes them. At least the last entry stays, so the chain has a tip to check.
    ///
    /// # Errors
    ///
    /// [`CallLogError::Agent`] for an agent, [`CallLogError::Denied`] if the authorizer refuses,
    /// [`CallLogError::PruneRange`] if `first` is before the first entry or after the last one,
    /// [`CallLogError::Locked`] and [`CallLogError::Lock`] as for [`append`](Self::append), the
    /// damage of [`CallLogError::is_damage`], and [`CallLogError::Io`] if the storage fails before
    /// the start is written. [`CallLogError::Unfinished`] if the start is in place but a later
    /// step failed: the prune has taken effect, and a prune with the same `first` finishes it.
    pub fn prune(
        &self,
        first: u64,
        actor: &Actor,
        authorizer: &dyn Authorizer,
        time: i64,
    ) -> Result<Pruned, CallLogError> {
        if let ActorRef::Agent { .. } = actor.view() {
            return Err(CallLogError::Agent);
        }
        let operation =
            OperationName::try_new(PRUNE_OPERATION).expect("`prune-calls` is an operation name");
        let target = format!("entry {first}");
        if authorizer.authorize(actor, &operation, &target) != Decision::Allow {
            return Err(CallLogError::Denied { target });
        }
        let _lock = self.lock()?;
        let entries = self.entries()?;
        let (Some(oldest), Some(newest)) = (entries.first(), entries.last()) else {
            return Err(CallLogError::PruneRange {
                first,
                oldest: 0,
                newest: 0,
            });
        };
        if first < oldest.number || first > newest.number {
            return Err(CallLogError::PruneRange {
                first,
                oldest: oldest.number,
                newest: newest.number,
            });
        }
        // Without a start the log begins at entry 1, so `first` is 1 and nothing is to be done.
        if first == 1 {
            return Ok(Pruned { first, removed: 0 });
        }
        if first > oldest.number {
            let kept = usize::try_from(first - oldest.number)
                .ok()
                .and_then(|index| entries.get(index))
                .expect("the entries run without a gap from the oldest to the newest");
            let start = CallsStart {
                number: first,
                hash: kept.hash(),
                actor: actor.clone(),
                time,
            };
            self.write_start(newest, &start)?;
        } else {
            // The start that names `first` is in place from an earlier prune, which may have
            // stopped before it was flushed; it is flushed before the entries go.
            sync_directory(&self.root).map_err(|error| CallLogError::Unfinished {
                first,
                operation: "flush the directory",
                path: self.root.clone(),
                source: store_io(error),
            })?;
        }
        let removed = self.remove_before(first)?;
        Ok(Pruned { first, removed })
    }

    /// Writes the tip for the last entry and then the start file, so that the tip never names an
    /// entry before the start. A failure before the start is replaced changes nothing that a
    /// reader sees; a failure after it is [`CallLogError::Unfinished`].
    fn write_start(&self, newest: &CallEntry, start: &CallsStart) -> Result<(), CallLogError> {
        let temp_dir = self.temp_dir();
        match fault::create_dir(&temp_dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(CallLogError::io("create the directory", &temp_dir)(error)),
        }
        self.write_tip(newest)?;
        // The tip and the entries that the start keeps are flushed before the start can be: a
        // start that survives a crash without them would name an entry that is lost, or leave a
        // tip before it, which no command repairs.
        for dir in [&self.root, &self.dir()] {
            sync_directory(dir)
                .map_err(|error| CallLogError::io("flush the directory", dir)(store_io(error)))?;
        }
        let (mut file, mut temp) =
            create_temp(&temp_dir, &mut unique_temp_name).map_err(CallLogError::from_store)?;
        file.write_all(start.encode().as_bytes())
            .map_err(CallLogError::io("write the temporary file", &temp.path))?;
        file.sync_all()
            .map_err(CallLogError::io("flush the temporary file", &temp.path))?;
        drop(file);
        let path = self.start_path();
        fault::rename(&temp.path, &path)
            .map_err(CallLogError::io("replace the start file", &path))?;
        temp.disarm();
        sync_directory(&self.root).map_err(|error| CallLogError::Unfinished {
            first: start.number,
            operation: "flush the directory",
            path: self.root.clone(),
            source: store_io(error),
        })
    }

    /// Removes the entries before `first`, the oldest first, and flushes the directory, also when
    /// nothing is left to remove, so that a prune run again finishes one whose last flush failed.
    /// The start already names `first` and is flushed, so a failure of the storage here is
    /// [`CallLogError::Unfinished`]; damage that the listing finds stays damage, which no second
    /// run repairs. Returns how many it removed.
    fn remove_before(&self, first: u64) -> Result<u64, CallLogError> {
        let unfinished = |operation, path: PathBuf| {
            move |source| CallLogError::Unfinished {
                first,
                operation,
                path,
                source,
            }
        };
        let older: Vec<u64> = self
            .scan()
            .map_err(|error| match error {
                CallLogError::Io {
                    operation,
                    path,
                    source,
                } => CallLogError::Unfinished {
                    first,
                    operation,
                    path,
                    source,
                },
                other => other,
            })?
            .into_iter()
            .take_while(|number| *number < first)
            .collect();
        for number in &older {
            let path = self.path_of(*number);
            fault::remove_file(&path).map_err(unfinished("remove the entry", path.clone()))?;
        }
        let dir = self.dir();
        sync_directory(&dir)
            .map_err(store_io)
            .map_err(unfinished("flush the directory", dir.clone()))?;
        Ok(older.len() as u64)
    }

    /// Takes the lock of the call log, and tries again for up to [`LOCK_WAIT`] while it is held.
    fn lock(&self) -> Result<SiteLock, CallLogError> {
        let site = LockSite {
            lock: self.root.join(LOCK_FILE),
            guard: self.root.join(GUARD_FILE),
        };
        let start = Instant::now();
        loop {
            match lock_site(&site) {
                Ok(lock) => return Ok(lock),
                Err(error @ RefError::Locked { .. }) => {
                    if start.elapsed() >= LOCK_WAIT {
                        return Err(CallLogError::Locked(Box::new(error)));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(other) => return Err(CallLogError::Lock(Box::new(other))),
            }
        }
    }

    fn write_tip(&self, entry: &CallEntry) -> Result<(), CallLogError> {
        let (mut file, mut temp) = create_temp(&self.temp_dir(), &mut unique_temp_name)
            .map_err(CallLogError::from_store)?;
        let content = format!(
            "{TIP_HEADER}\nnumber {}\nhash {}\n",
            entry.number,
            entry.hash()
        );
        file.write_all(content.as_bytes())
            .map_err(CallLogError::io("write the temporary file", &temp.path))?;
        file.sync_all()
            .map_err(CallLogError::io("flush the temporary file", &temp.path))?;
        drop(file);
        let path = self.tip_path();
        fault::rename(&temp.path, &path)
            .map_err(CallLogError::io("replace the tip file", &path))?;
        temp.disarm();
        let _ = sync_directory(&self.root);
        Ok(())
    }
}

/// The first number that is missing from `first`, `first + 1`, … in the sorted numbers, if any.
fn first_gap(sorted: &[u64], first: u64) -> Option<u64> {
    sorted
        .iter()
        .zip(first..)
        .find(|(number, expected)| **number != *expected)
        .map(|(_, expected)| expected)
}

/// The number of an entry file: exactly twelve decimal digits, from 1.
fn parse_file_name(name: &str) -> Option<u64> {
    (name.len() == NUMBER_WIDTH && name.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| name.parse().ok())
        .flatten()
        .filter(|number| *number >= 1)
}

/// The error of the file system that a store error holds, or the error as text.
fn store_io(error: StoreError) -> io::Error {
    match error {
        StoreError::Io { source, .. } => source,
        other => io::Error::other(other.to_string()),
    }
}

/// What a person does about damage of the call log (ADR-037, decision 9).
const REPAIR: &str =
    "no command repairs the call log; once the loss is understood, move `calls/`, \
                      `calls-tip`, and `calls-start` aside, and the next call starts a new log";

/// Why the call log cannot be read or written.
#[derive(Debug)]
#[non_exhaustive]
pub enum CallLogError {
    /// The storage failed.
    Io {
        /// What was done.
        operation: &'static str,
        /// The file or directory.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
    /// Another process held the lock of the call log for longer than one second.
    Locked(Box<RefError>),
    /// The lock of the call log could not be made.
    Lock(Box<RefError>),
    /// A name in `calls/` is not the number of an entry.
    UnexpectedFile {
        /// The name.
        path: PathBuf,
    },
    /// A number is missing between the first entry (1, or the one of the start) and the last.
    Gap {
        /// The directory.
        path: PathBuf,
        /// The first number that is missing.
        missing: u64,
    },
    /// The entry with the number is gone, though a later one or the tip names it.
    Missing {
        /// The file of the entry.
        path: PathBuf,
        /// The number.
        number: u64,
    },
    /// An entry is not in canonical form, too large, or holds another number than its name.
    Corrupt {
        /// The file of the entry.
        path: PathBuf,
        /// What is wrong.
        reason: CallEntryError,
    },
    /// An entry does not name the hash of the entry before it.
    BrokenLink {
        /// The file of the entry.
        path: PathBuf,
        /// The number of the entry.
        number: u64,
    },
    /// The tip names an entry beyond the last one: the last entries are lost.
    TipAhead {
        /// The tip file.
        path: PathBuf,
        /// The number that the tip names.
        tip: u64,
        /// The number of the last entry, 0 for none.
        last: u64,
    },
    /// The tip file is not in canonical form.
    BadTip {
        /// The tip file.
        path: PathBuf,
    },
    /// The tip names another hash than its entry has.
    TipMismatch {
        /// The tip file.
        path: PathBuf,
        /// The number that the tip names.
        number: u64,
    },
    /// The tip names an entry before the start, which a prune removed.
    TipBeforeStart {
        /// The tip file.
        path: PathBuf,
        /// The number that the tip names.
        tip: u64,
        /// The number of the first entry.
        first: u64,
    },
    /// The start file is not in canonical form, names entry 1, or names an agent as its actor.
    BadStart {
        /// The start file.
        path: PathBuf,
    },
    /// The start names an entry beyond the last one.
    StartAhead {
        /// The start file.
        path: PathBuf,
        /// The number that the start names.
        start: u64,
        /// The number of the last entry, 0 for none.
        last: u64,
    },
    /// The first entry after a prune has another hash than the start names.
    StartMismatch {
        /// The start file.
        path: PathBuf,
        /// The number that the start names.
        number: u64,
    },
    /// An agent tried to prune: only a human may (ADR-037, decision 9).
    Agent,
    /// The authorizer refused the prune.
    Denied {
        /// The target that was asked for, `entry <n>`.
        target: String,
    },
    /// The entry to keep first is not in the log: it is before the first entry or after the last
    /// one, which a prune keeps.
    PruneRange {
        /// The number that was asked for.
        first: u64,
        /// The number of the first entry, 0 for an empty log.
        oldest: u64,
        /// The number of the last entry, 0 for an empty log.
        newest: u64,
    },
    /// The start of a prune is in place, so the prune has taken effect, but a later step failed:
    /// entries before the start may be left, or the start may not survive a crash.
    Unfinished {
        /// The number of the first kept entry.
        first: u64,
        /// What was done.
        operation: &'static str,
        /// The file or directory.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
    /// The parts of the entry do not form one.
    Entry(CallEntryError),
    /// The entry would be larger than [`MAX_ENTRY_LEN`].
    TooLarge {
        /// Its size in bytes.
        size: usize,
    },
    /// The log has reached [`MAX_NUMBER`].
    Full,
    /// The entry is in place, but the directory could not be flushed, so it may not survive a
    /// crash.
    NotFlushed {
        /// The number of the entry.
        number: u64,
        /// The directory.
        path: PathBuf,
        /// The error of the file system.
        source: io::Error,
    },
}

impl CallLogError {
    fn io<'a>(operation: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> Self + 'a {
        move |source| Self::Io {
            operation,
            path: path.to_path_buf(),
            source,
        }
    }

    fn from_store(error: StoreError) -> Self {
        match error {
            StoreError::Io {
                operation,
                path,
                source,
            } => Self::Io {
                operation,
                path,
                source,
            },
            other => Self::Io {
                operation: "create the temporary file",
                path: PathBuf::new(),
                source: io::Error::other(other.to_string()),
            },
        }
    }

    /// Whether the error is damage of the log, which refuses a call of the agent interface with
    /// code 5 until a person repairs it (ADR-037, decision 5).
    pub fn is_damage(&self) -> bool {
        self.kind() == FailureKind::Damaged
    }

    /// The error of the file system, if the error is one.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io { source, .. }
            | Self::NotFlushed { source, .. }
            | Self::Unfinished { source, .. } => Some(source),
            _ => None,
        }
    }

    /// Whether a prune took effect although it failed: its start is in place (code 3, ADR-018).
    pub fn pruned(&self) -> bool {
        matches!(self, Self::Unfinished { .. })
    }
}

impl Classify for CallLogError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Locked(_) => FailureKind::Locked,
            Self::UnexpectedFile { .. }
            | Self::Gap { .. }
            | Self::Missing { .. }
            | Self::Corrupt { .. }
            | Self::BrokenLink { .. }
            | Self::TipAhead { .. }
            | Self::BadTip { .. }
            | Self::TipMismatch { .. }
            | Self::TipBeforeStart { .. }
            | Self::BadStart { .. }
            | Self::StartAhead { .. }
            | Self::StartMismatch { .. } => FailureKind::Damaged,
            Self::Io { .. }
            | Self::Lock(_)
            | Self::Entry(_)
            | Self::TooLarge { .. }
            | Self::Full
            | Self::NotFlushed { .. }
            | Self::Agent
            | Self::Denied { .. }
            | Self::PruneRange { .. }
            | Self::Unfinished { .. } => FailureKind::Other,
        }
    }
}

impl fmt::Display for CallLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |path: &Path| path.display().to_string().escape_debug().to_string();
        match self {
            Self::Io {
                operation,
                path,
                source,
            } => write!(
                f,
                "the call log failed to {operation} `{}`: {source}",
                shown(path)
            ),
            Self::Locked(error) => locked_text(f, error),
            Self::Lock(error) => write!(f, "the lock of the call log cannot be made: {error}"),
            Self::UnexpectedFile { path } => write!(
                f,
                "the call log is damaged: `{}` is not the file of an entry; {REPAIR}",
                shown(path)
            ),
            Self::Gap { path, missing } => write!(
                f,
                "the call log is damaged: entry {missing} is missing in `{}`; {REPAIR}",
                shown(path)
            ),
            Self::Missing { path, number } => write!(
                f,
                "the call log is damaged: entry {number} (`{}`) is missing; {REPAIR}",
                shown(path)
            ),
            Self::Corrupt { path, reason } => write!(
                f,
                "the call log is damaged: `{}` is not an entry: {reason}; {REPAIR}",
                shown(path)
            ),
            Self::BrokenLink { path, number } => write!(
                f,
                "the call log is damaged: entry {number} (`{}`) does not name the hash of the \
                 entry before it; {REPAIR}",
                shown(path)
            ),
            Self::TipAhead { path, tip, last } => write!(
                f,
                "the call log is damaged: the tip `{}` names entry {tip}, but the last entry is \
                 {last}; {REPAIR}",
                shown(path)
            ),
            Self::BadTip { path } => write!(
                f,
                "the call log is damaged: the tip `{}` is not in canonical form; {REPAIR}",
                shown(path)
            ),
            Self::TipMismatch { path, number } => write!(
                f,
                "the call log is damaged: the tip `{}` names another hash than entry {number} \
                 has; {REPAIR}",
                shown(path)
            ),
            Self::TipBeforeStart { path, tip, first } => write!(
                f,
                "the call log is damaged: the tip `{}` names entry {tip}, but the log starts at \
                 entry {first}; {REPAIR}",
                shown(path)
            ),
            Self::BadStart { path } => write!(
                f,
                "the call log is damaged: the start `{}` is not in canonical form; {REPAIR}",
                shown(path)
            ),
            Self::StartAhead { path, start, last } => write!(
                f,
                "the call log is damaged: the start `{}` names entry {start}, but the last entry \
                 is {last}; {REPAIR}",
                shown(path)
            ),
            Self::StartMismatch { path, number } => write!(
                f,
                "the call log is damaged: the start `{}` names another hash than entry {number} \
                 has; {REPAIR}",
                shown(path)
            ),
            Self::Agent => f.write_str(
                "an agent may not prune the call log, as it is the trace of the calls of agents; \
                 a human has to prune it, for example the sponsor of the agent",
            ),
            Self::Denied { target } => write!(
                f,
                "the authorizer refused `{PRUNE_OPERATION}` on `{target}`; the call log is \
                 unchanged"
            ),
            Self::PruneRange {
                first, oldest: 0, ..
            } => write!(
                f,
                "the call log has no entries, so entry {first} cannot become the first one"
            ),
            Self::PruneRange {
                first,
                oldest,
                newest,
            } => write!(
                f,
                "entry {first} cannot become the first entry of the call log: it holds the \
                 entries {oldest} to {newest}, and a prune keeps at least the last one"
            ),
            Self::Unfinished {
                first,
                operation,
                path,
                source,
            } => write!(
                f,
                "the call log starts at entry {first} now, but the prune failed to {operation} \
                 `{}`: {source}; pruning with the same first entry again finishes it",
                shown(path)
            ),
            Self::Entry(error) => write!(f, "the entry of the call cannot be made: {error}"),
            Self::TooLarge { size } => write!(
                f,
                "the entry of the call would be {size} bytes, but an entry holds at most \
                 {MAX_ENTRY_LEN}"
            ),
            Self::Full => write!(f, "the call log is full: it holds {MAX_NUMBER} entries"),
            Self::NotFlushed {
                number,
                path,
                source,
            } => write!(
                f,
                "entry {number} of the call log is in place, but `{}` could not be flushed: \
                 {source}",
                shown(path)
            ),
        }
    }
}

/// The message of a lock of the call log that stays held, in the words of the call log rather
/// than of the references, whose lock code it shares.
fn locked_text(f: &mut fmt::Formatter<'_>, error: &RefError) -> fmt::Result {
    let RefError::Locked { path, holder } = error else {
        return write!(f, "the call log is locked: {error}");
    };
    let path = path.display().to_string().escape_debug().to_string();
    write!(f, "the call log is locked by `{path}`: ")?;
    match holder {
        LockHolder::Running {
            process: Some(process),
        } => write!(
            f,
            "another process ({process}) writes an entry and held the lock for longer than one \
             second; try again"
        ),
        LockHolder::Running { process: None } => f.write_str(
            "another process writes an entry and held the lock for longer than one second; try \
             again",
        ),
        LockHolder::ThisProcess => f.write_str(
            "another call of this process writes an entry and held the lock for longer than one \
             second; try again",
        ),
        LockHolder::Elsewhere { host, process } => write!(
            f,
            "a process ({process}) on the host `{}` holds the lock, or left it from a crash; if \
             none runs there, the file can be removed",
            host.escape_debug()
        ),
        LockHolder::Unverified { reason } => write!(
            f,
            "the guard of the lock cannot be taken ({reason}), so it is not known whether its \
             holder runs; if none does, the file can be removed"
        ),
        _ => f.write_str(
            "no running process is known to hold it; if no call of the agent interface runs, \
             the file is left from a crash and can be removed",
        ),
    }
}

impl Error for CallLogError {}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::testutil::TempDir;
    use crate::AllowAll;

    fn origin() -> CallOrigin {
        CallOrigin {
            actor: Actor::agent("claude-1", "claude-opus-5-5", "0d6f3c8e", "daniel").unwrap(),
            process: ProcessId::from_bytes([0x9b; 16]),
            binding: Binding::key("SHA256:Xq3abc").unwrap(),
            worktree: None,
        }
    }

    fn record(operation: &str, arguments: Vec<Argument>, oplog: Vec<u64>) -> CallRecord {
        CallRecord::new(
            &origin(),
            1_767_000_000,
            OperationName::try_new(operation).unwrap(),
            arguments,
            0,
            42,
            oplog,
        )
        .unwrap()
    }

    fn commit_record() -> CallRecord {
        record(
            "commit",
            vec![
                Argument::withheld("message").unwrap(),
                Argument::value("branch", "main").unwrap(),
            ],
            vec![419, 418],
        )
    }

    #[test]
    fn an_entry_has_its_lines_in_their_order() {
        let entry = CallEntry::linked(17, Some(CallHash::of("x")), commit_record()).unwrap();
        let text = String::from_utf8(entry.encode()).unwrap();
        let expected = format!(
            "stemma-call 1\nnumber 17\ntime 1767000000\n\
             actor agent claude-1 model=claude-opus-5-5 session=0d6f3c8e sponsor=daniel\n\
             previous {}\nprocess {}\nbinding key SHA256:Xq3abc\noperation commit\n\
             argument branch main\nargument message -\ncode 0\nduration-ms 42\noplog 418-419\n",
            CallHash::of("x"),
            "9b".repeat(16)
        );
        assert_eq!(text, expected);
        assert_eq!(CallEntry::parse(text.as_bytes()).unwrap(), entry);
    }

    #[test]
    fn a_worktree_follows_the_binding_and_oplog_is_left_out_without_entries() {
        let mut origin = origin();
        origin.worktree = Some("feature".to_owned());
        origin.binding = Binding::Claim;
        let record = CallRecord::new(
            &origin,
            5,
            OperationName::try_new("log").unwrap(),
            Vec::new(),
            2,
            0,
            Vec::new(),
        )
        .unwrap();
        let entry = CallEntry::linked(1, None, record).unwrap();
        let text = String::from_utf8(entry.encode()).unwrap();
        assert!(
            text.contains("previous -\n")
                && text.contains("binding claim\nworktree feature\noperation log\ncode 2\n"),
            "{text}"
        );
        assert!(!text.contains("oplog"), "{text}");
        assert_eq!(CallEntry::parse(text.as_bytes()).unwrap(), entry);
    }

    #[test]
    fn the_reader_refuses_an_unknown_line_and_a_line_out_of_its_order() {
        let entry = CallEntry::linked(1, None, commit_record()).unwrap();
        let text = String::from_utf8(entry.encode()).unwrap();
        let unknown = text.replace("code 0\n", "model gpt\ncode 0\n");
        assert!(matches!(
            CallEntry::parse(unknown.as_bytes()),
            Err(CallEntryError::Malformed { .. })
        ));
        let appended = format!("{text}result ok\n");
        assert!(CallEntry::parse(appended.as_bytes()).is_err());
        let swapped = text.replace(
            "argument branch main\nargument message -\n",
            "argument message -\nargument branch main\n",
        );
        assert!(CallEntry::parse(swapped.as_bytes()).is_err());
        let leading_zero = text.replace("duration-ms 42", "duration-ms 042");
        assert!(CallEntry::parse(leading_zero.as_bytes()).is_err());
        let without_newline = text.trim_end_matches('\n');
        assert!(CallEntry::parse(without_newline.as_bytes()).is_err());
        let second_without_previous = text.replace("number 1\n", "number 2\n");
        assert!(CallEntry::parse(second_without_previous.as_bytes()).is_err());
    }

    #[test]
    fn a_value_that_cannot_stand_on_the_line_is_withheld() {
        let spaced = Argument::value("branch", "a b").unwrap();
        assert_eq!(spaced.recorded(), None);
        let dash = Argument::value("branch", "-").unwrap();
        assert_eq!(dash.recorded(), None);
        let umlaut = Argument::value("branch", "\u{e4}").unwrap();
        assert_eq!(umlaut.recorded(), None);
        assert!(Argument::value("Branch", "main").is_err());
        assert!(Argument::withheld("").is_err());
    }

    #[test]
    fn two_arguments_of_one_name_are_refused() {
        let result = CallRecord::new(
            &origin(),
            1,
            OperationName::try_new("log").unwrap(),
            vec![
                Argument::withheld("path").unwrap(),
                Argument::withheld("path").unwrap(),
            ],
            0,
            0,
            Vec::new(),
        );
        assert!(result.is_err());
    }

    #[test]
    fn the_line_limited_follows_the_code() {
        use crate::limit::{Limit, Limited};
        let limit = Limit::parse("actor writes 30 minute").unwrap();
        for (limited, line) in [
            (Limited::Local(limit), "limited actor writes 30 minute\n"),
            (Limited::Hub, "limited hub\n"),
        ] {
            let entry = CallEntry::linked(
                1,
                None,
                record("commit", Vec::new(), Vec::new()).with_limited(Some(limited)),
            )
            .unwrap();
            let text = String::from_utf8(entry.encode()).unwrap();
            assert!(
                text.contains(&format!("code 0\n{line}duration-ms 42\n")),
                "{text}"
            );
            let parsed = CallEntry::parse(text.as_bytes()).unwrap();
            assert_eq!(parsed.limited(), Some(limited));
            assert_eq!(parsed, entry);
        }
        let plain = CallEntry::linked(1, None, commit_record()).unwrap();
        let text = String::from_utf8(plain.encode()).unwrap();
        for bad in [
            "limited actor writes 0 minute\n",
            "limited actor writes 30\n",
            "limited local\n",
            "limited \n",
        ] {
            let changed = text.replace("code 0\n", &format!("code 0\n{bad}"));
            assert!(CallEntry::parse(changed.as_bytes()).is_err(), "{bad}");
        }
        // The line stands after `code`, not before it.
        let before = text.replace("code 0\n", "limited hub\ncode 0\n");
        assert!(CallEntry::parse(before.as_bytes()).is_err());
    }

    /// A record of `log` at the time.
    fn at(time: i64) -> CallRecord {
        CallRecord::new(
            &origin(),
            time,
            OperationName::try_new("log").unwrap(),
            Vec::new(),
            0,
            1,
            Vec::new(),
        )
        .unwrap()
    }

    #[test]
    fn recent_reads_backwards_to_the_start_of_the_window() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        assert!(log.recent(0).unwrap().is_empty());
        for time in [100, 200, 300, 250, 400] {
            log.append(at(time)).unwrap();
        }
        let times = |after| -> Vec<i64> {
            log.recent(after)
                .unwrap()
                .iter()
                .map(CallEntry::time)
                .collect()
        };
        // Newest first; the entry at 200 ends the reading and is not returned.
        assert_eq!(times(200), [400, 250, 300]);
        // The reading ends at the first entry, newest first, whose time is `after` or earlier,
        // even if an entry before it is later (300 before 250): the times of the entries grow
        // with their numbers as far as the clock does, and a brake that misses an entry errs
        // towards letting a call through.
        assert_eq!(times(260), [400]);
        assert_eq!(times(0), [400, 250, 300, 200, 100]);
        // After a prune, the reading ends at the first kept entry.
        log.prune(3, &Actor::human("daniel").unwrap(), &AllowAll, 500)
            .unwrap();
        assert_eq!(times(0), [400, 250, 300]);
    }

    #[test]
    fn recent_finds_a_broken_link() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        for time in [100, 200, 300] {
            log.append(at(time)).unwrap();
        }
        let path = dir.path().join(DIR).join(format!("{:012}", 2));
        let changed = fs::read_to_string(&path)
            .unwrap()
            .replace("time 200", "time 201");
        fs::write(&path, changed).unwrap();
        assert!(matches!(
            log.recent(0),
            Err(CallLogError::BrokenLink { number: 3, .. })
        ));
        // A reading that ends before it reaches the changed entry does not see it.
        assert!(log.recent(300).unwrap().is_empty());
    }

    #[test]
    fn entries_form_a_chain_and_the_tip_follows() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        assert!(log.entries().unwrap().is_empty());
        log.check().unwrap();
        let first = log.append(commit_record()).unwrap();
        let second = log.append(record("log", Vec::new(), Vec::new())).unwrap();
        assert_eq!((first.number(), second.number()), (1, 2));
        assert_eq!(first.previous(), None);
        assert_eq!(second.previous(), Some(first.hash()));
        assert_eq!(log.entries().unwrap(), vec![first, second.clone()]);
        assert_eq!(
            fs::read_to_string(dir.path().join(TIP_FILE)).unwrap(),
            format!("stemma-calls-tip 1\nnumber 2\nhash {}\n", second.hash())
        );
        log.check().unwrap();
        assert!(dir.path().join(GUARD_FILE).is_file());
        assert!(!dir.path().join(LOCK_FILE).exists());
    }

    #[test]
    fn a_changed_entry_breaks_the_chain() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        log.append(commit_record()).unwrap();
        let path = dir.path().join(DIR).join("000000000001");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("code 0", "code 1")).unwrap();
        let error = log.entries().unwrap_err();
        assert!(
            matches!(error, CallLogError::BrokenLink { number: 2, .. }),
            "{error}"
        );
        assert!(error.is_damage());
        assert!(matches!(
            log.check().unwrap_err(),
            CallLogError::BrokenLink { number: 2, .. }
        ));
        assert!(log.append(commit_record()).unwrap_err().is_damage());
    }

    #[test]
    fn a_changed_last_entry_is_found_by_the_tip() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        log.append(commit_record()).unwrap();
        let path = dir.path().join(DIR).join("000000000002");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("code 0", "code 1")).unwrap();
        let is_mismatch = |error: CallLogError| {
            matches!(error, CallLogError::TipMismatch { number: 2, .. }) && error.is_damage()
        };
        assert!(is_mismatch(log.check().unwrap_err()));
        assert!(is_mismatch(log.entries().unwrap_err()));
        assert!(is_mismatch(log.append(commit_record()).unwrap_err()));
    }

    #[test]
    fn a_tip_behind_is_checked_against_its_own_entry() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        let tip = fs::read(dir.path().join(TIP_FILE)).unwrap();
        log.append(commit_record()).unwrap();
        log.append(commit_record()).unwrap();
        fs::write(dir.path().join(TIP_FILE), &tip).unwrap();
        log.check().unwrap();
        // Entry 1, which the tip names, changes along with the link of entry 2 to it.
        let path = dir.path().join(DIR).join("000000000001");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("code 0", "code 1")).unwrap();
        assert!(matches!(
            log.check().unwrap_err(),
            CallLogError::TipMismatch { number: 1, .. }
        ));
    }

    #[test]
    fn a_lost_entry_in_the_middle_is_a_gap() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        for _ in 0..3 {
            log.append(commit_record()).unwrap();
        }
        fs::remove_file(dir.path().join(DIR).join("000000000001")).unwrap();
        assert!(matches!(
            log.check().unwrap_err(),
            CallLogError::Gap { missing: 1, .. }
        ));
    }

    #[test]
    fn a_tip_that_is_not_canonical_is_damage() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        let entry = log.append(commit_record()).unwrap();
        for tip in [
            format!("stemma-calls-tip 1\nnumber 01\nhash {}\n", entry.hash()),
            format!("stemma-calls-tip 1\nnumber 1\nhash {}", entry.hash()),
            "stemma-calls-tip 1\nnumber 1\nhash b3:00\n".to_owned(),
        ] {
            fs::write(dir.path().join(TIP_FILE), tip).unwrap();
            assert!(matches!(
                log.check().unwrap_err(),
                CallLogError::BadTip { .. }
            ));
        }
    }

    #[test]
    fn an_entry_file_larger_than_the_limit_is_damage() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        let path = dir.path().join(DIR).join("000000000001");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str(&"x".repeat(MAX_ENTRY_LEN as usize));
        fs::write(&path, text).unwrap();
        let error = log.read(1).unwrap_err();
        assert!(matches!(error, CallLogError::Corrupt { .. }), "{error}");
        assert!(error.is_damage());
    }

    #[test]
    fn a_directory_with_the_name_of_an_entry_is_damage() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        fs::create_dir(dir.path().join(DIR).join("000000000002")).unwrap();
        assert!(matches!(
            log.check().unwrap_err(),
            CallLogError::UnexpectedFile { .. }
        ));
    }

    #[test]
    fn a_stop_between_the_link_and_the_tip_is_no_damage() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        let tip = fs::read(dir.path().join(TIP_FILE)).unwrap();
        log.append(commit_record()).unwrap();
        // The tip as a writer leaves it that stopped after its link: one behind.
        fs::write(dir.path().join(TIP_FILE), &tip).unwrap();
        log.check().unwrap();
        assert_eq!(log.entries().unwrap().len(), 2);
        let third = log.append(commit_record()).unwrap();
        assert_eq!(third.number(), 3);
        assert!(fs::read_to_string(dir.path().join(TIP_FILE))
            .unwrap()
            .contains("number 3\n"));
        // A tip that is gone is no damage either.
        fs::remove_file(dir.path().join(TIP_FILE)).unwrap();
        log.check().unwrap();
    }

    #[test]
    fn a_tip_ahead_of_the_log_is_damage() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        log.append(commit_record()).unwrap();
        fs::remove_file(dir.path().join(DIR).join("000000000002")).unwrap();
        let error = log.check().unwrap_err();
        assert!(
            matches!(
                error,
                CallLogError::TipAhead {
                    tip: 2,
                    last: 1,
                    ..
                }
            ),
            "{error}"
        );
        assert!(error.to_string().contains("calls-tip"), "{error}");
        assert!(matches!(
            log.entries().unwrap_err(),
            CallLogError::TipAhead { .. }
        ));
    }

    #[test]
    fn an_unknown_name_in_the_directory_is_damage() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        fs::write(dir.path().join(DIR).join("notes"), "x").unwrap();
        assert!(matches!(
            log.check().unwrap_err(),
            CallLogError::UnexpectedFile { .. }
        ));
        fs::remove_file(dir.path().join(DIR).join("notes")).unwrap();
        fs::write(dir.path().join(DIR).join(".swap"), "x").unwrap();
        log.check().unwrap();
    }

    #[test]
    fn an_entry_larger_than_the_limit_is_not_written() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        let arguments = (0..200)
            .map(|index| Argument::value(format!("a{index}"), "x".repeat(1000)).unwrap())
            .collect();
        let error = log
            .append(record("log", arguments, Vec::new()))
            .unwrap_err();
        assert!(matches!(error, CallLogError::TooLarge { .. }), "{error}");
        assert!(log.entries().unwrap().is_empty());
    }

    #[test]
    fn a_lock_that_a_stopped_process_left_is_taken_over() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        let Some(host) = crate::refs::tests_host_name() else {
            // Without a host name the lock has no guard, and nothing is taken over.
            return;
        };
        fs::write(
            dir.path().join(LOCK_FILE),
            format!("stemma-lock 1\nhost {host}\npid 0\ntoken left\n"),
        )
        .unwrap();
        log.append(commit_record()).unwrap();
        assert!(!dir.path().join(LOCK_FILE).exists());
    }

    #[test]
    fn a_stuck_lock_is_found_by_the_check_before_the_operation() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        // A lock in a form without a guard, as a crash of an older writer leaves it.
        fs::write(dir.path().join(LOCK_FILE), "left").unwrap();
        let error = log.check().unwrap_err();
        assert!(matches!(error, CallLogError::Locked(_)), "{error}");
        let message = error.to_string();
        assert!(
            message.starts_with("the call log is locked by `") && !message.contains("references"),
            "{message}"
        );
        fs::remove_file(dir.path().join(LOCK_FILE)).unwrap();
        log.check().unwrap();
    }

    #[test]
    fn a_link_that_does_not_fit_the_number_names_the_line_previous() {
        let entry = CallEntry::linked(1, None, commit_record()).unwrap();
        let text = String::from_utf8(entry.encode()).unwrap();
        let error = CallEntry::parse(text.replace("number 1\n", "number 7\n").as_bytes());
        assert!(
            matches!(error, Err(CallEntryError::Malformed { line: 5, .. })),
            "{error:?}"
        );
        let error = CallEntry::parse(text.replace("number 1\n", "number 0\n").as_bytes());
        assert!(
            matches!(error, Err(CallEntryError::Malformed { line: 2, .. })),
            "{error:?}"
        );
    }

    #[test]
    fn the_lock_of_the_references_does_not_hold_the_call_log() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        let references = lock_site(&LockSite {
            lock: dir.path().join("refs.lock"),
            guard: dir.path().join("refs.lock.guard"),
        })
        .unwrap();
        let start = Instant::now();
        log.append(commit_record()).unwrap();
        assert!(start.elapsed() < LOCK_WAIT);
        drop(references);
    }

    #[test]
    fn a_held_lock_is_waited_for_and_then_reported() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        let held = log.lock().unwrap();
        let start = Instant::now();
        let error = log.append(commit_record()).unwrap_err();
        assert!(matches!(error, CallLogError::Locked(_)), "{error}");
        assert_eq!(error.kind(), FailureKind::Locked);
        assert!(start.elapsed() >= LOCK_WAIT);
        drop(held);
        log.append(commit_record()).unwrap();
    }

    #[test]
    fn writers_in_parallel_keep_the_chain() {
        let dir = TempDir::new();
        let threads = 4;
        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let log = FsCallLog::new(dir.path());
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let mut written = 0;
                    while written < 5 {
                        // A writer may wait longer than one second on a slow file system while
                        // the others flush; it tries again then, as a caller would.
                        match log.append(commit_record()) {
                            Ok(_) => written += 1,
                            Err(CallLogError::Locked(_)) => {}
                            Err(other) => panic!("{other}"),
                        }
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let entries = FsCallLog::new(dir.path()).entries().unwrap();
        assert_eq!(entries.len(), threads * 5);
    }

    #[test]
    fn the_scratch_of_a_stopped_writer_is_removed() {
        let dir = TempDir::new();
        let log = FsCallLog::new(dir.path());
        log.append(commit_record()).unwrap();
        let left = dir.path().join(TEMP_DIR).join("left");
        fs::write(&left, "x").unwrap();
        log.append(commit_record()).unwrap();
        assert!(!left.exists());
    }

    #[test]
    fn the_core_reports_the_entries_of_the_operation_log_that_it_writes() {
        let dir = TempDir::new();
        let actor = Actor::human("daniel").unwrap();
        let ((repository, inner), outer) = crate::oplog::capture_written(|| {
            crate::oplog::capture_written(|| {
                crate::repository::Repository::init(
                    dir.path(),
                    &crate::repository::InitOptions::default(),
                    &actor,
                    &crate::AllowAll,
                )
                .unwrap()
            })
        });
        assert_eq!(inner, vec![1]);
        assert_eq!(outer, vec![1]);
        // Outside a capture nothing is noted, and a new capture starts empty.
        let (_, none) = crate::oplog::capture_written(|| repository.oplog().numbers().unwrap());
        assert!(none.is_empty());
    }

    #[test]
    fn a_process_id_reads_back() {
        let id = ProcessId::random().unwrap();
        assert_eq!(ProcessId::from_str(&id.to_string()).unwrap(), id);
        assert!(ProcessId::from_str(&"A".repeat(32)).is_err());
        assert!(ProcessId::from_str("00").is_err());
    }

    fn human() -> Actor {
        Actor::human("daniel").unwrap()
    }

    struct DenyAll;

    impl Authorizer for DenyAll {
        fn authorize(&self, _: &Actor, _: &OperationName, _: &str) -> Decision {
            Decision::Deny
        }
    }

    /// A log with the entries 1 to `count`.
    fn log_of(dir: &TempDir, count: u64) -> (FsCallLog, Vec<CallEntry>) {
        let log = FsCallLog::new(dir.path());
        let entries = (0..count)
            .map(|_| log.append(commit_record()).unwrap())
            .collect();
        (log, entries)
    }

    fn numbers(log: &FsCallLog) -> Vec<u64> {
        log.entries()
            .unwrap()
            .iter()
            .map(CallEntry::number)
            .collect()
    }

    #[test]
    fn a_human_prunes_from_the_front_and_the_chain_checks_from_the_start() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 5);
        let pruned = log.prune(3, &human(), &AllowAll, 1_767_000_100).unwrap();
        assert_eq!((pruned.first(), pruned.removed()), (3, 2));
        assert!(!dir.path().join(DIR).join("000000000001").exists());
        assert!(!dir.path().join(DIR).join("000000000002").exists());
        assert_eq!(
            fs::read_to_string(dir.path().join(START_FILE)).unwrap(),
            format!(
                "stemma-calls-start 1\nnumber 3\nhash {}\nactor human daniel\ntime 1767000100\n",
                entries[2].hash()
            )
        );
        let start = log.start().unwrap().unwrap();
        assert_eq!((start.number(), start.time()), (3, 1_767_000_100));
        assert_eq!(start.actor(), &human());
        assert_eq!(log.entries().unwrap(), entries[2..].to_vec());
        log.check().unwrap();
        let next = log.append(commit_record()).unwrap();
        assert_eq!(next.number(), 6);
        assert_eq!(next.previous(), Some(entries[4].hash()));
        assert_eq!(numbers(&log), vec![3, 4, 5, 6]);
        // A second prune moves the start on.
        assert_eq!(log.prune(5, &human(), &AllowAll, 0).unwrap().removed(), 2);
        assert_eq!(numbers(&log), vec![5, 6]);
    }

    #[test]
    fn an_agent_may_not_prune() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 3);
        let error = log.prune(2, &origin().actor, &AllowAll, 0).unwrap_err();
        assert!(matches!(error, CallLogError::Agent), "{error}");
        assert!(!error.is_damage() && !error.pruned());
        assert!(!dir.path().join(START_FILE).exists());
        assert_eq!(log.entries().unwrap(), entries);
    }

    #[test]
    fn a_prune_asks_the_authorizer() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 3);
        let error = log.prune(2, &human(), &DenyAll, 0).unwrap_err();
        assert!(
            matches!(&error, CallLogError::Denied { target } if target == "entry 2"),
            "{error}"
        );
        assert!(!dir.path().join(START_FILE).exists());
        assert_eq!(log.entries().unwrap(), entries);
    }

    #[test]
    fn a_prune_keeps_at_least_the_last_entry() {
        let dir = TempDir::new();
        let empty = FsCallLog::new(dir.path());
        assert!(matches!(
            empty.prune(1, &human(), &AllowAll, 0).unwrap_err(),
            CallLogError::PruneRange { oldest: 0, .. }
        ));
        let (log, entries) = log_of(&dir, 3);
        for first in [0, 4] {
            let error = log.prune(first, &human(), &AllowAll, 0).unwrap_err();
            assert!(
                matches!(
                    error,
                    CallLogError::PruneRange {
                        oldest: 1,
                        newest: 3,
                        ..
                    }
                ),
                "{error}"
            );
        }
        // Keeping entry 1 removes nothing and writes no start.
        assert_eq!(log.prune(1, &human(), &AllowAll, 0).unwrap().removed(), 0);
        assert!(!dir.path().join(START_FILE).exists());
        assert_eq!(log.prune(3, &human(), &AllowAll, 0).unwrap().removed(), 2);
        assert_eq!(log.entries().unwrap(), entries[2..].to_vec());
        log.check().unwrap();
        assert!(matches!(
            log.prune(2, &human(), &AllowAll, 0).unwrap_err(),
            CallLogError::PruneRange {
                oldest: 3,
                newest: 3,
                ..
            }
        ));
    }

    #[test]
    fn a_stop_between_the_start_and_the_removal_leaves_entries_that_the_start_excludes() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 4);
        {
            let _denied = fault::deny_writes_in(&dir.path().join(DIR));
            let error = log.prune(3, &human(), &AllowAll, 0).unwrap_err();
            assert!(error.pruned(), "{error}");
            assert!(!error.is_damage());
        }
        assert!(dir.path().join(DIR).join("000000000001").is_file());
        assert!(dir.path().join(START_FILE).is_file());
        // The readers and the writer start at the start.
        assert_eq!(log.entries().unwrap(), entries[2..].to_vec());
        log.check().unwrap();
        assert_eq!(log.append(commit_record()).unwrap().number(), 5);
        // A changed entry before the start is not read.
        let path = dir.path().join(DIR).join("000000000001");
        fs::write(&path, "not an entry").unwrap();
        log.check().unwrap();
        // The same prune again removes what was left.
        assert_eq!(log.prune(3, &human(), &AllowAll, 0).unwrap().removed(), 2);
        assert!(!path.exists());
        assert_eq!(numbers(&log), vec![3, 4, 5]);
    }

    #[test]
    fn a_changed_first_entry_after_a_prune_is_found_by_the_start() {
        let dir = TempDir::new();
        let (log, _) = log_of(&dir, 4);
        log.prune(2, &human(), &AllowAll, 0).unwrap();
        let path = dir.path().join(DIR).join("000000000002");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("code 0", "code 1")).unwrap();
        let error = log.entries().unwrap_err();
        assert!(
            matches!(error, CallLogError::StartMismatch { number: 2, .. }),
            "{error}"
        );
        assert!(error.is_damage());
        // The last entry as the first: the check before the operation compares it with the start.
        let dir = TempDir::new();
        let (log, _) = log_of(&dir, 2);
        log.prune(2, &human(), &AllowAll, 0).unwrap();
        let path = dir.path().join(DIR).join("000000000002");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("code 0", "code 1")).unwrap();
        fs::remove_file(dir.path().join(TIP_FILE)).unwrap();
        assert!(matches!(
            log.check().unwrap_err(),
            CallLogError::StartMismatch { number: 2, .. }
        ));
    }

    #[test]
    fn a_damaged_start_is_damage() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 3);
        let start = dir.path().join(START_FILE);
        for text in [
            format!(
                "stemma-calls-start 1\nnumber 02\nhash {}\nactor human daniel\ntime 0\n",
                entries[1].hash()
            ),
            format!(
                "stemma-calls-start 1\nnumber 2\nhash {}\nactor human daniel\ntime 0",
                entries[1].hash()
            ),
            format!(
                "stemma-calls-start 1\nnumber 2\nhash {}\nactor human  daniel\ntime 0\n",
                entries[1].hash()
            ),
            format!(
                "stemma-calls-start 1\nnumber 2\nhash {}\nactor agent bot model=m session=s \
                 sponsor=daniel\ntime 0\n",
                entries[1].hash()
            ),
            format!(
                "stemma-calls-start 1\nnumber 1\nhash {}\nactor human daniel\ntime 0\n",
                entries[0].hash()
            ),
        ] {
            fs::write(&start, text).unwrap();
            assert!(matches!(
                log.check().unwrap_err(),
                CallLogError::BadStart { .. }
            ));
        }
        fs::write(
            &start,
            format!(
                "stemma-calls-start 1\nnumber 4\nhash {}\nactor human daniel\ntime 0\n",
                entries[1].hash()
            ),
        )
        .unwrap();
        for error in [log.check().unwrap_err(), log.entries().unwrap_err()] {
            assert!(
                matches!(
                    error,
                    CallLogError::StartAhead {
                        start: 4,
                        last: 3,
                        ..
                    }
                ),
                "{error}"
            );
        }
    }

    #[test]
    fn a_tip_before_the_start_is_damage() {
        let dir = TempDir::new();
        let (log, _) = log_of(&dir, 1);
        let tip = fs::read(dir.path().join(TIP_FILE)).unwrap();
        log.append(commit_record()).unwrap();
        log.append(commit_record()).unwrap();
        log.prune(2, &human(), &AllowAll, 0).unwrap();
        fs::write(dir.path().join(TIP_FILE), &tip).unwrap();
        for error in [log.check().unwrap_err(), log.entries().unwrap_err()] {
            assert!(
                matches!(
                    error,
                    CallLogError::TipBeforeStart {
                        tip: 1,
                        first: 2,
                        ..
                    }
                ),
                "{error}"
            );
        }
    }

    #[test]
    fn a_prune_writes_the_tip_before_the_start() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 1);
        let tip = fs::read(dir.path().join(TIP_FILE)).unwrap();
        log.append(commit_record()).unwrap();
        // A writer stopped between its link and its tip: the tip names entry 1.
        fs::write(dir.path().join(TIP_FILE), &tip).unwrap();
        log.prune(2, &human(), &AllowAll, 0).unwrap();
        assert_eq!(log.read_tip().unwrap().unwrap().number, 2);
        assert_eq!(numbers(&log), vec![2]);
        assert_eq!(
            log.entries().unwrap()[0].previous(),
            Some(entries[0].hash())
        );
    }

    #[test]
    fn a_reader_reads_again_when_a_prune_moves_the_log_under_it() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 4);
        let attempts = std::cell::Cell::new(0);
        // The first attempt lists the log, then a prune removes what it listed, so its read of
        // entry 1 finds the file gone; the second attempt reads the log after the prune.
        let read = log.read_twice(|log| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                let listed = log.layout()?.numbers;
                log.prune(3, &human(), &AllowAll, 0).unwrap();
                log.read(listed[0])?;
                unreachable!("the prune removed entry {}", listed[0]);
            }
            log.entries_once()
        });
        assert_eq!(attempts.get(), 2);
        assert_eq!(read.unwrap(), entries[2..].to_vec());
        // A tip from before the prune and a start from after it: read again as well.
        let stale_tip = log.read_tip().unwrap();
        let attempts = std::cell::Cell::new(0);
        let end = log.read_twice(|log| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                let tip = Some(Tip {
                    number: 2,
                    hash: entries[1].hash(),
                });
                let layout = log.layout()?;
                log.tip_within(tip, layout.first(), 4)?;
                unreachable!("the tip names an entry before the start");
            }
            log.end_once()
        });
        assert_eq!(end.unwrap(), Some((4, entries[3].hash())));
        assert_eq!(log.read_tip().unwrap(), stale_tip);
    }

    #[test]
    fn a_damaged_log_is_not_pruned() {
        let dir = TempDir::new();
        let (log, _) = log_of(&dir, 4);
        let path = dir.path().join(DIR).join("000000000001");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("code 0", "code 1")).unwrap();
        let error = log.prune(3, &human(), &AllowAll, 0).unwrap_err();
        assert!(error.is_damage() && !error.pruned(), "{error}");
        assert!(!dir.path().join(START_FILE).exists());
        assert!(path.is_file());
    }

    #[test]
    fn a_failure_before_the_start_changes_nothing() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 3);
        {
            let _denied = fault::deny_writes_in(&dir.path().join(TEMP_DIR));
            let error = log.prune(3, &human(), &AllowAll, 0).unwrap_err();
            assert!(!error.pruned() && !error.is_damage(), "{error}");
            assert!(!error.to_string().contains("starts at entry"), "{error}");
        }
        assert!(!dir.path().join(START_FILE).exists());
        assert_eq!(log.entries().unwrap(), entries);
        log.check().unwrap();
        assert_eq!(log.prune(3, &human(), &AllowAll, 0).unwrap().removed(), 2);
    }

    #[test]
    fn a_start_that_was_not_flushed_is_flushed_before_the_entries_go() {
        let dir = TempDir::new();
        let (log, entries) = log_of(&dir, 3);
        {
            // The tip is flushed before the start is written: a failure there changes nothing.
            let _denied = fault::deny_reads_of(dir.path());
            let error = log.prune(3, &human(), &AllowAll, 0).unwrap_err();
            assert!(!error.pruned() && !error.is_damage(), "{error}");
            assert!(!dir.path().join(START_FILE).exists());
        }
        // A start in place from a prune that stopped before its flush.
        let start = CallsStart {
            number: 3,
            hash: entries[2].hash(),
            actor: human(),
            time: 0,
        };
        fs::write(dir.path().join(START_FILE), start.encode()).unwrap();
        {
            // Run again while the flush still fails: the entries stay.
            let _denied = fault::deny_reads_of(dir.path());
            let error = log.prune(3, &human(), &AllowAll, 0).unwrap_err();
            assert!(error.pruned(), "{error}");
            assert!(dir.path().join(DIR).join("000000000001").is_file());
        }
        assert_eq!(log.prune(3, &human(), &AllowAll, 0).unwrap().removed(), 2);
        assert_eq!(numbers(&log), vec![3]);
    }
}
