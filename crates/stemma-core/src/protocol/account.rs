//! The accounts of a hub (ADR-024, ADR-030, STEMMA-341): the messages of the device flow that
//! binds a key to an account and removes one from it, and the reasons of the error family
//! `account-refused`.
//!
//! An account binds keys on a hub (ADR-024). The hub proves the human behind an account through
//! the device authorization grant of its identity provider (RFC 8628) and never shows the client a
//! token of the provider. Its requests lie below `<hub>/api/account/` (ADR-030, decision 15):
//!
//! ```text
//! POST <hub>/api/account/bind          with a token; the key to bind is the key of the token
//! POST <hub>/api/account/remove-key    without a token, so that a lost key can be removed
//! POST <hub>/api/account/poll          without a token, with the handle alone
//! ```
//!
//! The messages are line-oriented text, as the other small messages are (ADR-023):
//!
//! ```text
//! stemma-protocol 1                     the start of a binding ([`BindStart`])
//! name <account>|-
//!
//! stemma-protocol 1                     the start of a removal ([`RemovalStart`])
//! key ssh-ed25519 <base64>
//!
//! stemma-protocol 1                     the answer to a start ([`Started`])
//! uri <verification URI>
//! code <user code>
//! interval <seconds>
//! expires <seconds>
//! handle <handle>
//!
//! stemma-protocol 1                     a poll ([`Poll`])
//! handle <handle>
//!
//! stemma-protocol 1                     the answer to a poll ([`PollAnswer`]), one line of
//! pending <seconds>                     pending, bound, or removed
//! bound <account>
//! removed <account>
//! ```
//!
//! The first binding of a subject of the provider names the account (`name <account>`); a later
//! one may write `-` and takes the account of the subject. The client shows the URI and the code
//! and polls with the handle, waiting the seconds of `interval` first and those of each `pending`
//! after it, until the hub answers `bound`, `removed`, or an error. The hub absorbs a `slow_down`
//! of the provider into the seconds of `pending`.
//!
//! The handle is the hub's and opaque to the client. It follows the character rule of the token
//! ([`Handle::try_new`]) and is no secret of the same weight: it names a binding that runs and
//! proves nothing, since the provider proves the human. Still it is kept out of every output, as
//! the token is: it has no `Display` form, and its `Debug` form does not show it.
//!
//! A refusal is an `error account-refused` with the line `refused <reason> <facts>` ([`Refused`]).
//! An invalid account name is `malformed` (400), and a blocked key is `key-blocked`, which comes
//! first on a binding; a blocked key may still be removed (ADR-030, decision 17).

use std::error::Error;
use std::fmt;
use std::num::NonZeroU64;

use super::namespace::{Name, NameProblem};
use super::VERSION;
use super::{first_line, malformed, parse_key, parse_positive, Lines, Malformed, ParseError};
use crate::signature::PublicKey;

/// The longest verification URI, in bytes (ADR-030, decision 16).
pub const MAX_URI_LEN: usize = 2048;

/// The longest user code, in bytes (ADR-030, decision 16).
pub const MAX_CODE_LEN: usize = 64;

/// The scheme of a verification URI.
const HTTPS: &str = "https://";

/// The scheme of a verification URI towards a loopback address, for tests.
const HTTP: &str = "http://";

/// The hosts that a verification URI with `http://` may name. An IPv6 address stands in
/// brackets in a URI, as `[::1]`.
const LOOPBACK: [&str; 3] = ["127.0.0.1", "[::1]", "localhost"];

/// What is wrong with a message of an account beyond the shape of its lines. The parts refuse a
/// value by it ([`VerificationUri::try_new`], [`UserCode::try_new`], [`Handle::try_new`]), and the
/// readers refuse a line by it ([`ParseError::Account`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AccountProblem {
    /// The name of an account is not a name ([`Name`]).
    Name(NameProblem),
    /// The verification URI is neither an absolute `https` address nor an `http` address towards
    /// a loopback host, or is not visible ASCII of at most [`MAX_URI_LEN`] bytes.
    Uri,
    /// The user code is not visible ASCII of 1 to [`MAX_CODE_LEN`] bytes.
    Code,
    /// The handle does not follow the character rule of the token.
    Handle,
}

impl fmt::Display for AccountProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(problem) => write!(f, "the name of the account: {problem}"),
            Self::Uri => write!(
                f,
                "the verification URI is neither an absolute `https` address nor an `http` \
                 address towards a loopback host, or is not visible ASCII of at most \
                 {MAX_URI_LEN} bytes"
            ),
            Self::Code => write!(
                f,
                "the user code is not visible ASCII of 1 to {MAX_CODE_LEN} bytes"
            ),
            Self::Handle => f.write_str(
                "a handle is letters, digits, `-`, `.`, `_`, `~`, `+` and `/`, with `=` at its \
                 end only",
            ),
        }
    }
}

impl Error for AccountProblem {}

fn problem(line: usize, reason: AccountProblem) -> ParseError {
    ParseError::Account { line, reason }
}

/// Whether every byte is visible ASCII, from `!` to `~`.
fn visible(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The address at which the human confirms a binding or a removal at the identity provider (the
/// `verification_uri` of RFC 8628): an absolute `https` address, or an `http` address towards a
/// loopback host for tests, of visible ASCII and at most [`MAX_URI_LEN`] bytes.
///
/// The client shows it and opens nothing on its own. Visible ASCII holds no control character, so
/// the URI can be printed as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationUri(String);

impl VerificationUri {
    /// Checks the URI.
    ///
    /// # Errors
    ///
    /// [`AccountProblem::Uri`] for a text that is longer than [`MAX_URI_LEN`] bytes, holds a byte
    /// that is no visible ASCII, does not begin with `https://` or `http://`, has no host, has a
    /// user part, a backslash, or a port that is not decimal digits in its authority, or names
    /// another host than a loopback one after `http://`.
    pub fn try_new(text: impl Into<String>) -> Result<Self, AccountProblem> {
        let text = text.into();
        if text.len() > MAX_URI_LEN || !visible(&text) {
            return Err(AccountProblem::Uri);
        }
        let (rest, plain) = if let Some(rest) = text.strip_prefix(HTTPS) {
            (rest, false)
        } else if let Some(rest) = text.strip_prefix(HTTP) {
            (rest, true)
        } else {
            return Err(AccountProblem::Uri);
        };
        match host(rest) {
            Some(host) if !plain || LOOPBACK.contains(&host) => Ok(Self(text)),
            _ => Err(AccountProblem::Uri),
        }
    }

    /// The URI.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VerificationUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The host of the part of a URI after the scheme, without its port, or `None` for an authority
/// that a browser could read as another host than this function. The authority ends at the first
/// `/`, `?`, or `#`. It may hold no user part (`@`) and no backslash, which a browser reads as a
/// `/` (STEMMA-341, review): `http://evil.example\@127.0.0.1/` is no URI towards a loopback host.
/// A port is decimal digits after the host; an IPv6 address keeps its brackets.
fn host(rest: &str) -> Option<&str> {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains(['@', '\\']) {
        return None;
    }
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        (&authority[..=end], &authority[end + 1..])
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        (&authority[..end], &authority[end..])
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    (!host.is_empty() && port_ok).then_some(host)
}

/// The code that the human types at the verification URI (the `user_code` of RFC 8628): visible
/// ASCII of 1 to [`MAX_CODE_LEN`] bytes. It is shown to the human and is no secret of the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCode(String);

impl UserCode {
    /// Checks the code.
    ///
    /// # Errors
    ///
    /// [`AccountProblem::Code`] for an empty text, one longer than [`MAX_CODE_LEN`] bytes, and one
    /// with a byte that is no visible ASCII.
    pub fn try_new(text: impl Into<String>) -> Result<Self, AccountProblem> {
        let text = text.into();
        if text.is_empty() || text.len() > MAX_CODE_LEN || !visible(&text) {
            return Err(AccountProblem::Code);
        }
        Ok(Self(text))
    }

    /// The code.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UserCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The handle of a binding or a removal that runs (ADR-030, decision 15): an opaque text that the
/// hub issues with the answer to a start and maps in its memory to the device code of the
/// provider, the key, the name, and the expiry. The device code never leaves the hub.
///
/// The text follows the character rule of the token: at least one letter, digit, `-`, `.`, `_`,
/// `~`, `+`, or `/`, then any number of `=`. The handle is kept out of every output: it has no
/// `Display` form, its `Debug` form does not show it, and two handles of the same length are
/// compared without an early end.
#[derive(Clone)]
pub struct Handle(String);

impl Handle {
    /// Checks the text of a handle.
    ///
    /// # Errors
    ///
    /// [`AccountProblem::Handle`] if the text is empty or `=` alone, holds another character than
    /// the ones above, or has a `=` before its end.
    pub fn try_new(text: impl Into<String>) -> Result<Self, AccountProblem> {
        let text = text.into();
        let body = text.trim_end_matches('=');
        let allowed = |c: char| c.is_ascii_alphanumeric() || "-._~+/".contains(c);
        if !body.is_empty() && body.chars().all(allowed) {
            Ok(Self(text))
        } else {
            Err(AccountProblem::Handle)
        }
    }

    /// The text of the handle, for the messages that carry it and for the hub that looks it up.
    /// Do not print it, log it, or write it to a file.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Handle(..)")
    }
}

impl PartialEq for Handle {
    /// Compares every byte, so the time of a comparison does not tell where two handles of the
    /// same length differ.
    fn eq(&self, other: &Self) -> bool {
        let (one, other) = (self.0.as_bytes(), other.0.as_bytes());
        one.len() == other.len()
            && one
                .iter()
                .zip(other)
                .fold(0, |differences, (a, b)| differences | (a ^ b))
                == 0
    }
}

impl Eq for Handle {}

/// The start of a binding (ADR-030, decision 16), sent with a token to
/// `POST <hub>/api/account/bind`: the key to bind is the key of the token, and the message names
/// the account, or `-` to take the account of the subject of the provider.
///
/// The first binding of a subject must name the account (`name-missing` otherwise), and a later
/// one may name it only as it is (`name-differs` otherwise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindStart {
    name: Option<Name>,
}

impl BindStart {
    /// The start of a binding to the account `name`, or to the account of the subject without
    /// one.
    pub fn new(name: Option<Name>) -> Self {
        Self { name }
    }

    /// The name of the account, or `None` for `-`.
    pub fn name(&self) -> Option<&Name> {
        self.name.as_ref()
    }

    /// Writes the message.
    pub fn encode(&self) -> Vec<u8> {
        let name = self.name.as_ref().map_or("-", Name::as_str);
        format!("{}name {name}\n", first_line(VERSION)).into_bytes()
    }

    /// Reads the message, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a line that is missing, repeated, unknown, or out of order, a
    /// last line without a line feed, and a name that is neither `-` nor a [`Name`]
    /// ([`AccountProblem::Name`]). The first problem is reported, with its line.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (line, value) = lines.require("name")?;
        let name = match value {
            "-" => None,
            text => Some(parse_name(line, text)?),
        };
        lines.end()?;
        Ok(Self { name })
    }
}

/// The start of a removal (ADR-030, decision 16), sent without a token to
/// `POST <hub>/api/account/remove-key`, so that a lost key can be removed: it names the key, and
/// the provider proves the human whose account holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalStart {
    key: PublicKey,
}

impl RemovalStart {
    /// The start of the removal of `key`.
    pub fn new(key: PublicKey) -> Self {
        Self { key }
    }

    /// The key to remove.
    pub fn key(&self) -> &PublicKey {
        &self.key
    }

    /// Writes the message.
    pub fn encode(&self) -> Vec<u8> {
        format!("{}key {}\n", first_line(VERSION), self.key.to_openssh()).into_bytes()
    }

    /// Reads the message, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a line that is missing, repeated, unknown, or out of order, a
    /// last line without a line feed, and a key that [`PublicKey`] does not accept or that is not
    /// in its canonical form. The first problem is reported, with its line.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (line, value) = lines.require("key")?;
        let key = parse_key(line, value)?;
        lines.end()?;
        Ok(Self { key })
    }
}

/// The answer of a hub to the start of a binding or a removal (ADR-030, decision 16): where the
/// human confirms it, with which code, how long the client waits before its first poll, how long
/// the code counts, and the handle that the client polls with. There is no
/// `verification_uri_complete`: the human types the code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    uri: VerificationUri,
    code: UserCode,
    interval: NonZeroU64,
    expires: NonZeroU64,
    handle: Handle,
}

impl Started {
    /// The answer with these values. `interval` and `expires` are seconds.
    pub fn new(
        uri: VerificationUri,
        code: UserCode,
        interval: NonZeroU64,
        expires: NonZeroU64,
        handle: Handle,
    ) -> Self {
        Self {
            uri,
            code,
            interval,
            expires,
            handle,
        }
    }

    /// The verification URI.
    pub fn uri(&self) -> &VerificationUri {
        &self.uri
    }

    /// The user code.
    pub fn code(&self) -> &UserCode {
        &self.code
    }

    /// The seconds that the client waits before its first poll.
    pub fn interval(&self) -> NonZeroU64 {
        self.interval
    }

    /// The seconds for which the code counts, from the answer of the hub.
    pub fn expires(&self) -> NonZeroU64 {
        self.expires
    }

    /// The handle that the client polls with.
    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    /// Writes the message. The bytes hold the handle: they are for the carrier and for nothing
    /// that keeps or shows them.
    pub fn encode(&self) -> Vec<u8> {
        format!(
            "{}uri {}\ncode {}\ninterval {}\nexpires {}\nhandle {}\n",
            first_line(VERSION),
            self.uri,
            self.code,
            self.interval,
            self.expires,
            self.handle.0
        )
        .into_bytes()
    }

    /// Reads the message, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a line that is missing, repeated, unknown, or out of order, a
    /// last line without a line feed, a URI, a code, or a handle that its type refuses
    /// ([`AccountProblem`]), and an interval or an expiry that is not a decimal integer from 1
    /// without a sign or a leading zero that fits 64 bits. The first problem is reported, with its
    /// line; no error holds a part of the handle.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (line, value) = lines.require("uri")?;
        let uri = VerificationUri::try_new(value).map_err(|reason| problem(line, reason))?;
        let (line, value) = lines.require("code")?;
        let code = UserCode::try_new(value).map_err(|reason| problem(line, reason))?;
        let (line, value) = lines.require("interval")?;
        let interval = parse_seconds(line, value)?;
        let (line, value) = lines.require("expires")?;
        let expires = parse_seconds(line, value)?;
        let (line, value) = lines.require("handle")?;
        let handle = Handle::try_new(value).map_err(|reason| problem(line, reason))?;
        lines.end()?;
        Ok(Self {
            uri,
            code,
            interval,
            expires,
            handle,
        })
    }
}

/// A poll (ADR-030, decision 16), sent without a token to `POST <hub>/api/account/poll`: the
/// handle of the answer to a start, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poll {
    handle: Handle,
}

impl Poll {
    /// The poll of the binding or the removal that `handle` names.
    pub fn new(handle: Handle) -> Self {
        Self { handle }
    }

    /// The handle.
    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    /// Writes the message. The bytes hold the handle.
    pub fn encode(&self) -> Vec<u8> {
        format!("{}handle {}\n", first_line(VERSION), self.handle.0).into_bytes()
    }

    /// Reads the message, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a line that is missing, repeated, unknown, or out of order, a
    /// last line without a line feed, and a handle that [`Handle::try_new`] refuses. No error
    /// holds a part of the handle.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (line, value) = lines.require("handle")?;
        let handle = Handle::try_new(value).map_err(|reason| problem(line, reason))?;
        lines.end()?;
        Ok(Self { handle })
    }
}

/// The answer of a hub to a poll (ADR-030, decision 16): one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollAnswer {
    /// The human has not confirmed yet: poll again after these seconds. A `slow_down` of the
    /// provider is in them already.
    Pending(NonZeroU64),
    /// The key is bound to this account, also if it was bound to it before.
    Bound(Name),
    /// The key is removed from this account.
    Removed(Name),
}

impl PollAnswer {
    /// Writes the message.
    pub fn encode(&self) -> Vec<u8> {
        let line = match self {
            Self::Pending(seconds) => format!("pending {seconds}"),
            Self::Bound(name) => format!("bound {name}"),
            Self::Removed(name) => format!("removed {name}"),
        };
        format!("{}{line}\n", first_line(VERSION)).into_bytes()
    }

    /// Reads the message, as [`encode`](Self::encode) writes it, and nothing else.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a message without one of the lines `pending`, `bound`, and
    /// `removed` ([`Malformed::Expected`] names `pending`), a line after it, a last line without a
    /// line feed, seconds that are not a decimal integer from 1 without a sign or a leading zero
    /// that fits 64 bits, and a name that [`Name::try_new`] refuses.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let answer = if let Some((line, value)) = lines.take("pending")? {
            Self::Pending(parse_seconds(line, value)?)
        } else if let Some((line, value)) = lines.take("bound")? {
            Self::Bound(parse_name(line, value)?)
        } else if let Some((line, value)) = lines.take("removed")? {
            Self::Removed(parse_name(line, value)?)
        } else {
            return Err(malformed(lines.line, Malformed::Expected("pending")));
        };
        lines.end()?;
        Ok(answer)
    }
}

fn parse_name(line: usize, text: &str) -> Result<Name, ParseError> {
    Name::try_new(text).map_err(|reason| problem(line, AccountProblem::Name(reason)))
}

fn parse_seconds(line: usize, text: &str) -> Result<NonZeroU64, ParseError> {
    parse_positive::<NonZeroU64>(text).ok_or(malformed(line, Malformed::Number))
}

/// Why a hub refuses a request of an account: the reason of an `error account-refused`
/// (ADR-030, decision 17), which carries it on the line `refused <reason> <facts>`.
///
/// Every reason travels with 403, except [`Provider`](Self::Provider), which travels with 502. A
/// reason that depends on the subject of the provider comes at the poll; `no-provider` and
/// `provider` may come at the start too.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refused {
    /// `name-missing -`: the first binding of a subject names no account.
    NameMissing,
    /// `name-taken <name>`: the first binding of a subject names an account that another subject
    /// holds.
    NameTaken(Name),
    /// `name-differs <own account>`: the binding names another account than the one that the
    /// subject holds. Carries the account of the subject.
    NameDiffers(Name),
    /// `key-elsewhere -`: the key is bound to the account of another subject (binding only).
    KeyElsewhere,
    /// `not-bound -`: the key is in no account of the subject, whether it is in the account of
    /// another subject or in none (removal only).
    NotBound,
    /// `expired -`: the code expired before the human confirmed, or the hub knows no binding of
    /// the handle, for example after a restart.
    Expired,
    /// `denied -`: the human refused at the provider.
    Denied,
    /// `no-provider -`: the hub has no identity provider, so it binds no key.
    NoProvider,
    /// `provider -`: the hub could not reach its identity provider, or the provider failed.
    /// Travels with 502; a later call can succeed.
    Provider,
}

impl Refused {
    /// The word of the reason and its facts, as the line `refused` carries them.
    pub(super) fn encode(&self) -> (&'static str, String) {
        let none = || "-".to_owned();
        match self {
            Self::NameMissing => ("name-missing", none()),
            Self::NameTaken(name) => ("name-taken", name.to_string()),
            Self::NameDiffers(name) => ("name-differs", name.to_string()),
            Self::KeyElsewhere => ("key-elsewhere", none()),
            Self::NotBound => ("not-bound", none()),
            Self::Expired => ("expired", none()),
            Self::Denied => ("denied", none()),
            Self::NoProvider => ("no-provider", none()),
            Self::Provider => ("provider", none()),
        }
    }

    /// Reads the word of a reason and its facts of the line `line`.
    pub(super) fn parse(line: usize, reason: &str, facts: &str) -> Result<Self, ParseError> {
        let none = |refusal: Self| match facts {
            "-" => Ok(refusal),
            _ => Err(malformed(line, Malformed::Fields)),
        };
        match reason {
            "name-missing" => none(Self::NameMissing),
            "name-taken" => parse_name(line, facts).map(Self::NameTaken),
            "name-differs" => parse_name(line, facts).map(Self::NameDiffers),
            "key-elsewhere" => none(Self::KeyElsewhere),
            "not-bound" => none(Self::NotBound),
            "expired" => none(Self::Expired),
            "denied" => none(Self::Denied),
            "no-provider" => none(Self::NoProvider),
            "provider" => none(Self::Provider),
            _ => Err(malformed(line, Malformed::Refusal)),
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NameMissing => {
                f.write_str("the first binding of an account names the account: pass a name")
            }
            Self::NameTaken(name) => write!(f, "the account name {name} is taken"),
            Self::NameDiffers(name) => write!(
                f,
                "the account of this human on the hub is {name}, not the name given"
            ),
            Self::KeyElsewhere => f.write_str("the key is bound to another account"),
            Self::NotBound => f.write_str("the key is bound to no account of this human"),
            Self::Expired => f.write_str(
                "the code expired before it was confirmed, or the hub no longer knows the request",
            ),
            Self::Denied => f.write_str("the request was denied at the identity provider"),
            Self::NoProvider => f.write_str("the hub has no identity provider for accounts"),
            Self::Provider => f.write_str("the hub could not reach its identity provider"),
        }
    }
}

impl Error for Refused {}

#[cfg(test)]
pub(crate) mod tests;
