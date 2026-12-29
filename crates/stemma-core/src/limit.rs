//! The limit of the calls per actor (ADR-038): a brake on the agent interface, not a boundary.
//!
//! A limit is a number of calls of one class in one window, per actor or per sponsor
//! ([`Limit`]). The defaults are fixed here ([`DEFAULTS`]); a line `limit` of the policy of the
//! repository replaces one of them, within the bounds that the code fixes ([`MAX_PER_MINUTE`],
//! [`MAX_PER_HOUR`]), and the policy cannot switch a limit of an actor off ([`Limits`]).
//!
//! The count keeps no state of its own: [`exceeded`] counts the entries of the call log
//! ([`crate::calls`]) that the caller read from the tip backwards to the start of the longest
//! window ([`Limits::longest`]). A window of *w* seconds holds the entries whose time *t* lies in
//! (*now* − *w*, *now*]; an entry whose time lies after *now*, as after a clock that was set back,
//! is not counted. An entry that the local limit refused ([`Limited::Local`]) is not counted
//! either, so an agent that tries again too soon does not push its own window forward; a call
//! that a hub refused with 429 ([`Limited::Hub`]) ran, and counts.
//!
//! Which operation is a write belongs to the layer that offers the operations (ADR-038,
//! decision 3), so [`exceeded`] takes it as a function.

use std::collections::BTreeMap;
use std::fmt;

use crate::calls::CallEntry;
use crate::oplog::OperationName;
use crate::{Actor, ActorRef};

/// The largest count that a policy may set for the window of a minute.
pub const MAX_PER_MINUTE: u32 = 10_000;

/// The largest count that a policy may set for the window of an hour.
pub const MAX_PER_HOUR: u32 = 100_000;

/// The limits that hold without a line of the policy (ADR-038, decision 5). A sponsor has none.
pub const DEFAULTS: [Limit; 4] = [
    Limit {
        scope: Scope::Actor,
        class: Class::Calls,
        count: 120,
        window: Window::Minute,
    },
    Limit {
        scope: Scope::Actor,
        class: Class::Calls,
        count: 2_400,
        window: Window::Hour,
    },
    Limit {
        scope: Scope::Actor,
        class: Class::Writes,
        count: 30,
        window: Window::Minute,
    },
    Limit {
        scope: Scope::Actor,
        class: Class::Writes,
        count: 300,
        window: Window::Hour,
    },
];

/// Whose calls a limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// The calls of the actor, by the kind and the identifier of its actor line; model, session,
    /// and sponsor do not split it.
    Actor,
    /// The calls of all agents whose actor line names the sponsor, but not the calls of the
    /// sponsor as an actor.
    Sponsor,
}

/// Which calls a limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// Every call, a read or a write.
    Calls,
    /// The calls whose operation is a write.
    Writes,
}

/// The window of a limit; it ends at the time of the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Window {
    /// The last 60 seconds.
    Minute,
    /// The last 3,600 seconds.
    Hour,
}

impl Scope {
    /// The word of the line: `actor` or `sponsor`.
    pub fn word(self) -> &'static str {
        match self {
            Self::Actor => "actor",
            Self::Sponsor => "sponsor",
        }
    }

    /// The scope of the word, `None` for another one.
    pub fn of_word(word: &str) -> Option<Self> {
        [Self::Actor, Self::Sponsor]
            .into_iter()
            .find(|scope| scope.word() == word)
    }
}

impl Class {
    /// The word of the line: `calls` or `writes`.
    pub fn word(self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::Writes => "writes",
        }
    }

    /// The class of the word, `None` for another one.
    pub fn of_word(word: &str) -> Option<Self> {
        [Self::Calls, Self::Writes]
            .into_iter()
            .find(|class| class.word() == word)
    }
}

impl Window {
    /// The word of the line: `minute` or `hour`.
    pub fn word(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
        }
    }

    /// The window of the word, `None` for another one.
    pub fn of_word(word: &str) -> Option<Self> {
        [Self::Minute, Self::Hour]
            .into_iter()
            .find(|window| window.word() == word)
    }

    /// The length of the window in seconds.
    pub fn seconds(self) -> u32 {
        match self {
            Self::Minute => 60,
            Self::Hour => 3_600,
        }
    }

    /// The largest count that a policy may set for the window.
    pub fn max_count(self) -> u32 {
        match self {
            Self::Minute => MAX_PER_MINUTE,
            Self::Hour => MAX_PER_HOUR,
        }
    }
}

/// One limit: at most `count` calls of `class` in `window`, per `scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Limit {
    scope: Scope,
    class: Class,
    count: u32,
    window: Window,
}

impl Limit {
    /// The limit, if the count lies within the bounds of the window: from 1 to
    /// [`MAX_PER_MINUTE`] or [`MAX_PER_HOUR`].
    pub fn new(scope: Scope, class: Class, count: u32, window: Window) -> Option<Self> {
        (1..=window.max_count()).contains(&count).then_some(Self {
            scope,
            class,
            count,
            window,
        })
    }

    /// Whose calls it counts.
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// Which calls it counts.
    pub fn class(&self) -> Class {
        self.class
    }

    /// The number of calls that it allows in the window.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// The window.
    pub fn window(&self) -> Window {
        self.window
    }

    /// Reads the fields of the line `limit` and of the line `limited` after their keyword:
    /// `<scope> <class> <count> <window>`, in canonical form and within the bounds.
    pub fn parse(text: &str) -> Option<Self> {
        let [scope, class, count, window] = text.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        let canonical = !count.is_empty()
            && count.len() <= 9
            && count.bytes().all(|byte| byte.is_ascii_digit())
            && !count.starts_with('0');
        if !canonical {
            return None;
        }
        Self::new(
            Scope::of_word(scope)?,
            Class::of_word(class)?,
            count.parse().ok()?,
            Window::of_word(window)?,
        )
    }

    /// The key of the limit in a set: the count left out.
    fn key(&self) -> (Scope, Class, Window) {
        (self.scope, self.class, self.window)
    }
}

/// The fields as the lines `limit` and `limited` write them: `actor writes 30 minute`.
impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {}",
            self.scope.word(),
            self.class.word(),
            self.count,
            self.window.word()
        )
    }
}

/// The limits that hold in a repository: the [`DEFAULTS`], each replaced by the line of the policy
/// with its scope, class, and window, and the limits of a sponsor that the policy sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    limits: BTreeMap<(Scope, Class, Window), Limit>,
}

impl Default for Limits {
    fn default() -> Self {
        Self::with(std::iter::empty())
    }
}

impl Limits {
    /// The defaults with the given limits in place of the ones of the same scope, class, and
    /// window. A later limit of the same key replaces an earlier one; the policy refuses a second
    /// line of a key before it comes here.
    pub fn with(lines: impl IntoIterator<Item = Limit>) -> Self {
        let mut limits: BTreeMap<_, _> =
            DEFAULTS.iter().map(|limit| (limit.key(), *limit)).collect();
        for limit in lines {
            limits.insert(limit.key(), limit);
        }
        Self { limits }
    }

    /// Every limit, in the order of scope, class, and window.
    pub fn iter(&self) -> impl Iterator<Item = &Limit> {
        self.limits.values()
    }

    /// The longest window of a limit: the count reads the call log back to its start. A set
    /// always holds the limits of an actor, so it always has a window.
    pub fn longest(&self) -> Window {
        self.iter()
            .map(Limit::window)
            .max()
            .unwrap_or(Window::Minute)
    }
}

/// Why the entry of a call names a limit: the line `limited` (ADR-038, decisions 7 and 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Limited {
    /// The local limit refused the call; the operation did not run, and the entry does not count.
    Local(Limit),
    /// A hub answered the call with 429; the call ran, and its entry counts.
    Hub,
}

impl Limited {
    /// Reads the value of the line `limited`: `hub`, or the fields of a [`Limit`].
    pub fn parse(text: &str) -> Option<Self> {
        if text == "hub" {
            return Some(Self::Hub);
        }
        Limit::parse(text).map(Self::Local)
    }
}

impl fmt::Display for Limited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(limit) => limit.fmt(f),
            Self::Hub => f.write_str("hub"),
        }
    }
}

/// A limit that a call would exceed, and when a later call can pass it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exceeded {
    limit: Limit,
    retry_after: u32,
    subject: String,
}

impl Exceeded {
    /// The limit.
    pub fn limit(&self) -> Limit {
        self.limit
    }

    /// The whole seconds, at least 1, until the count of the window falls below the limit.
    pub fn retry_after(&self) -> u32 {
        self.retry_after
    }
}

/// `limit reached: 30 writes per minute for agent claude-1; retry in 12 s`.
impl fmt::Display for Exceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "limit reached: {} {} per {} for {}; retry in {} s",
            self.limit.count,
            self.limit.class.word(),
            self.limit.window.word(),
            self.subject,
            self.retry_after
        )
    }
}

/// Whose calls an entry is, as a limit of the scope reads it.
fn subject(scope: Scope, actor: &Actor) -> Option<Subject<'_>> {
    match (scope, actor.view()) {
        (Scope::Actor, ActorRef::Human { id }) => Some(Subject::Human(id)),
        (Scope::Actor, ActorRef::Agent { id, .. }) => Some(Subject::Agent(id)),
        (Scope::Sponsor, ActorRef::Agent { sponsor, .. }) => Some(Subject::AgentsOf(sponsor)),
        (Scope::Sponsor, ActorRef::Human { .. }) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subject<'a> {
    Human(&'a str),
    Agent(&'a str),
    AgentsOf(&'a str),
}

impl fmt::Display for Subject<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Human(id) => write!(f, "human {id}"),
            Self::Agent(id) => write!(f, "agent {id}"),
            Self::AgentsOf(sponsor) => write!(f, "the agents of {sponsor}"),
        }
    }
}

/// The limit that a call of `actor` with an operation of `class` would exceed at the time `now`,
/// counted from `entries`, the entries of the call log back to the start of the longest window
/// at least, in any order. `is_write` tells which operation is a write. If several limits are
/// reached, the one with the longest wait is named, and of those the first in the order of
/// [`Limits::iter`]; `None` lets the call through.
///
/// A limit of writes is asked only for a write. The wait of a limit that allows *a* calls and has
/// counted *c* ≥ *a* of them in a window of *w* seconds is *t* + *w* − *now*, where *t* is the time
/// of the entry at the place *c* − *a* + 1 from the oldest: once it has left the window, the count
/// is *a* − 1, and a call passes.
pub fn exceeded<'e>(
    limits: &Limits,
    actor: &Actor,
    class: Class,
    now: i64,
    entries: impl IntoIterator<Item = &'e CallEntry>,
    is_write: impl Fn(&OperationName) -> bool,
) -> Option<Exceeded> {
    // The entries that count at all: in the longest window, not after now, and not refused by
    // the local limit.
    let oldest = now.saturating_sub(i64::from(limits.longest().seconds()));
    let counted: Vec<&CallEntry> = entries
        .into_iter()
        .filter(|entry| entry.time() > oldest && entry.time() <= now)
        .filter(|entry| !matches!(entry.limited(), Some(Limited::Local(_))))
        .collect();
    let mut worst: Option<Exceeded> = None;
    for limit in limits.iter() {
        if limit.class == Class::Writes && class != Class::Writes {
            continue;
        }
        let Some(who) = subject(limit.scope, actor) else {
            continue;
        };
        let start = now.saturating_sub(i64::from(limit.window.seconds()));
        let mut times: Vec<i64> = counted
            .iter()
            .filter(|entry| entry.time() > start)
            .filter(|entry| subject(limit.scope, entry.actor()) == Some(who))
            .filter(|entry| limit.class == Class::Calls || is_write(entry.operation()))
            .map(|entry| entry.time())
            .collect();
        let allowed = usize::try_from(limit.count).unwrap_or(usize::MAX);
        if times.len() < allowed {
            continue;
        }
        times.sort_unstable();
        let leaving = times[times.len() - allowed];
        let wait = leaving
            .saturating_add(i64::from(limit.window.seconds()))
            .saturating_sub(now)
            .max(1);
        let retry_after = u32::try_from(wait).unwrap_or(u32::MAX);
        if worst
            .as_ref()
            .is_none_or(|worst| retry_after > worst.retry_after)
        {
            worst = Some(Exceeded {
                limit: *limit,
                retry_after,
                subject: who.to_string(),
            });
        }
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::{Binding, CallOrigin, CallRecord, ProcessId};

    fn agent(id: &str, sponsor: &str) -> Actor {
        Actor::agent(id, "claude-opus-5-5", "0d6f3c8e", sponsor).unwrap()
    }

    /// An entry of `actor` at `time` with `operation` (`commit` is a write here, all else reads).
    fn entry(actor: &Actor, time: i64, operation: &str, limited: Option<Limited>) -> CallEntry {
        let origin = CallOrigin {
            actor: actor.clone(),
            process: ProcessId::from_bytes([1; 16]),
            binding: Binding::Claim,
            worktree: None,
        };
        let record = CallRecord::new(
            &origin,
            time,
            OperationName::try_new(operation).unwrap(),
            Vec::new(),
            if limited.is_some() { 6 } else { 0 },
            1,
            Vec::new(),
        )
        .unwrap()
        .with_limited(limited);
        crate::calls::CallEntry::linked(1, None, record).unwrap()
    }

    fn is_write(operation: &OperationName) -> bool {
        operation.as_str() == "commit"
    }

    fn limits(lines: &[&str]) -> Limits {
        Limits::with(lines.iter().map(|line| Limit::parse(line).unwrap()))
    }

    #[test]
    fn the_defaults_are_those_of_adr_038() {
        let lines: Vec<String> = Limits::default().iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "actor calls 120 minute",
                "actor calls 2400 hour",
                "actor writes 30 minute",
                "actor writes 300 hour",
            ]
        );
        assert_eq!(Limits::default().longest(), Window::Hour);
    }

    #[test]
    fn a_limit_is_read_within_its_bounds_and_in_canonical_form() {
        for text in [
            "actor writes 1 minute",
            "actor calls 10000 minute",
            "sponsor calls 100000 hour",
        ] {
            assert_eq!(Limit::parse(text).unwrap().to_string(), text);
        }
        for text in [
            "actor writes 0 minute",
            "actor calls 10001 minute",
            "sponsor calls 100001 hour",
            "actor writes 030 minute",
            "actor writes +30 minute",
            "actor reads 30 minute",
            "team writes 30 minute",
            "actor writes 30 day",
            "actor writes 30",
            "actor writes 30 minute extra",
            "actor  writes 30 minute",
            "actor writes 9999999999 hour",
        ] {
            assert_eq!(Limit::parse(text), None, "{text}");
        }
        assert_eq!(Limited::parse("hub"), Some(Limited::Hub));
        assert_eq!(
            Limited::parse("actor writes 30 minute")
                .unwrap()
                .to_string(),
            "actor writes 30 minute"
        );
    }

    #[test]
    fn a_line_replaces_its_default_and_adds_a_limit_of_a_sponsor() {
        let set = limits(&["actor writes 60 minute", "sponsor calls 5000 hour"]);
        let lines: Vec<String> = set.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "actor calls 120 minute",
                "actor calls 2400 hour",
                "actor writes 60 minute",
                "actor writes 300 hour",
                "sponsor calls 5000 hour",
            ]
        );
    }

    #[test]
    fn the_window_ends_at_now_and_an_entry_exactly_its_length_old_has_left_it() {
        let claude = agent("claude-1", "daniel");
        let set = limits(&["actor calls 2 minute"]);
        let now = 1_000;
        // Two calls: one exactly 60 s old (outside), one 59 s old (inside).
        let entries = [
            entry(&claude, now - 60, "log", None),
            entry(&claude, now - 59, "log", None),
        ];
        assert_eq!(
            exceeded(&set, &claude, Class::Calls, now, &entries, is_write),
            None
        );
        let entries = [
            entry(&claude, now - 59, "log", None),
            entry(&claude, now, "log", None),
        ];
        let over = exceeded(&set, &claude, Class::Calls, now, &entries, is_write).unwrap();
        assert_eq!(over.limit().to_string(), "actor calls 2 minute");
        // The oldest leaves the window at now + 1.
        assert_eq!(over.retry_after(), 1);
        assert_eq!(
            over.to_string(),
            "limit reached: 2 calls per minute for agent claude-1; retry in 1 s"
        );
    }

    #[test]
    fn an_entry_after_now_is_not_counted() {
        // A clock that was set back: the entries of the old time lie in the future.
        let claude = agent("claude-1", "daniel");
        let set = limits(&["actor calls 2 minute"]);
        let now = 1_000;
        let entries = [
            entry(&claude, now + 30, "log", None),
            entry(&claude, now + 1, "log", None),
            entry(&claude, now - 10, "log", None),
        ];
        assert_eq!(
            exceeded(&set, &claude, Class::Calls, now, &entries, is_write),
            None
        );
    }

    #[test]
    fn retry_after_names_the_entry_that_has_to_leave_after_an_overshoot() {
        // Five calls in flight passed a limit of three: the count is 5, and the third from the
        // oldest has to leave before the count is 2 again.
        let claude = agent("claude-1", "daniel");
        let set = limits(&["actor calls 3 minute"]);
        let now = 1_000;
        let entries: Vec<CallEntry> = [950, 955, 960, 970, 990]
            .iter()
            .map(|time| entry(&claude, *time, "log", None))
            .collect();
        let over = exceeded(&set, &claude, Class::Calls, now, &entries, is_write).unwrap();
        assert_eq!(over.retry_after(), 960 + 60 - now as u32);
        // After that wait, the call passes.
        let later = now + i64::from(over.retry_after());
        assert_eq!(
            exceeded(&set, &claude, Class::Calls, later, &entries, is_write),
            None
        );
        // One second earlier, it does not.
        assert!(exceeded(&set, &claude, Class::Calls, later - 1, &entries, is_write).is_some());
    }

    #[test]
    fn writes_count_only_for_a_write_and_only_write_operations() {
        let claude = agent("claude-1", "daniel");
        let set = limits(&["actor writes 2 minute"]);
        let now = 1_000;
        let entries = [
            entry(&claude, now - 5, "commit", None),
            entry(&claude, now - 4, "commit", None),
            entry(&claude, now - 3, "log", None),
        ];
        // A read passes: the writes limit does not ask it.
        assert_eq!(
            exceeded(&set, &claude, Class::Calls, now, &entries, is_write),
            None
        );
        let over = exceeded(&set, &claude, Class::Writes, now, &entries, is_write).unwrap();
        assert_eq!(over.limit().class(), Class::Writes);
        // The reads do not count as writes.
        let reads = [
            entry(&claude, now - 5, "commit", None),
            entry(&claude, now - 4, "log", None),
        ];
        assert_eq!(
            exceeded(&set, &claude, Class::Writes, now, &reads, is_write),
            None
        );
    }

    #[test]
    fn a_refusal_by_the_local_limit_does_not_count_and_a_429_does() {
        let claude = agent("claude-1", "daniel");
        let set = limits(&["actor calls 2 minute"]);
        let limit = Limit::parse("actor calls 2 minute").unwrap();
        let now = 1_000;
        let refused = [
            entry(&claude, now - 5, "log", None),
            entry(&claude, now - 4, "log", Some(Limited::Local(limit))),
            entry(&claude, now - 3, "log", Some(Limited::Local(limit))),
        ];
        assert_eq!(
            exceeded(&set, &claude, Class::Calls, now, &refused, is_write),
            None
        );
        let hub = [
            entry(&claude, now - 5, "log", None),
            entry(&claude, now - 4, "pr-show", Some(Limited::Hub)),
        ];
        assert!(exceeded(&set, &claude, Class::Calls, now, &hub, is_write).is_some());
    }

    #[test]
    fn an_actor_is_its_kind_and_identifier_and_a_sponsor_counts_its_agents() {
        let claude = agent("claude-1", "daniel");
        let other_session = Actor::agent("claude-1", "claude-fable-5-2", "77aa", "daniel").unwrap();
        let codex = agent("codex-1", "daniel");
        let daniel = Actor::human("daniel").unwrap();
        let now = 1_000;
        let entries = [
            entry(&other_session, now - 5, "log", None),
            entry(&codex, now - 4, "log", None),
            entry(&daniel, now - 3, "log", None),
            entry(&daniel, now - 2, "log", None),
        ];
        // Per actor: a new model and session is the same agent; the others count apart.
        let set = limits(&["actor calls 2 minute"]);
        assert_eq!(
            exceeded(&set, &claude, Class::Calls, now, &entries, is_write),
            None
        );
        assert!(exceeded(&set, &daniel, Class::Calls, now, &entries, is_write).is_some());
        // Per sponsor: the agents of daniel count together, daniel himself does not.
        let set = limits(&["sponsor calls 2 minute"]);
        let over = exceeded(&set, &claude, Class::Calls, now, &entries, is_write).unwrap();
        assert_eq!(
            over.to_string(),
            "limit reached: 2 calls per minute for the agents of daniel; retry in 55 s"
        );
        // A human has no sponsor; only the limits of an actor hold for it.
        assert_eq!(
            exceeded(
                &limits(&["sponsor calls 1 minute"]),
                &daniel,
                Class::Calls,
                now,
                &entries,
                is_write
            ),
            None
        );
    }

    #[test]
    fn of_several_limits_reached_the_longest_wait_is_named() {
        let claude = agent("claude-1", "daniel");
        let set = limits(&["actor calls 2 minute", "actor calls 3 hour"]);
        let now = 10_000;
        let entries = [
            entry(&claude, now - 3_000, "log", None),
            entry(&claude, now - 30, "log", None),
            entry(&claude, now - 20, "log", None),
        ];
        let over = exceeded(&set, &claude, Class::Calls, now, &entries, is_write).unwrap();
        assert_eq!(over.limit().to_string(), "actor calls 3 hour");
        assert_eq!(over.retry_after(), 600);
    }
}
