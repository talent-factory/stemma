//! The statements of a namespace (ADR-027, STEMMA-298): the names of a hub, the statements by
//! which an account reserves a namespace and an owner of a namespace rules it, the statements as
//! a hub holds them, and their fold into the state of the namespace.
//!
//! # Names
//!
//! A name of a namespace, of a repository, or of an account is one component of `a-z`, `0-9`
//! and the hyphen inside it, 1 to 64 characters ([`Name`]). Nothing is normalised. The names of
//! the endpoints, the fixed name of the namespace repository ([`NAMESPACE_REPOSITORY`]), and the
//! name kept for later endpoints ([`LATER_ENDPOINTS`]) are reserved for namespaces and
//! repositories alike ([`RESERVED`]); an account name has a name space of its own and reserves
//! nothing. A statement never names a reserved name as a new name.
//!
//! # A statement of a namespace
//!
//! Every statement is signed, as a proof whose type tag is the one of its kind
//! ([`NamespaceKind::payload_kind`]). Its lines from `hub` to `key` are the payload:
//!
//! ```text
//! stemma-protocol 1
//! namespace-statement <kind>
//! hub <address>                          the address under which the hub is called
//! <the lines of the kind>
//! key ssh-ed25519 <base64>
//! signature <SSHSIG signature on one line>
//! ```
//!
//! The reservation is signed by a key of an account, before the namespace has an ID:
//!
//! ```text
//! namespace-reservation   name <name of the namespace>
//!                         account <name of the account>
//!                         time <seconds since the Unix epoch>
//! ```
//!
//! Every other kind is signed by an owner of the namespace and begins with the namespace and
//! the last held statement of the namespace that the owner saw, then its own lines:
//!
//! ```text
//!                         namespace <32 lowercase hexadecimal digits>
//!                         after <number>
//! namespace-grant         account <name>
//!                         right <create or read>
//! namespace-withdrawal    account <name>
//!                         right <create or read>
//! repository-rename       repository <id>
//!                         name <new name>
//! namespace-rename        name <new name>
//! repository-deletion     repository <id>
//! repository-restoration  repository <id>
//! repository-freeze       repository <id>
//!                         reason <one line>
//! freeze-lifting          repository <id>
//! private-only            setting <on or off>
//! name-release            repository <id>        only for an old name of a repository
//!                         name <old name>
//! ```
//!
//! The `hub` line binds a statement to one hub, so that another hub cannot replay it, and the
//! ID binds it to one namespace or repository, so that a rename does not change what it says.
//! The `after` line binds it to one state of the list of the namespace: the hub accepts it only
//! directly after that statement ([`NamespaceRefusal::Stale`]). An old grant replayed after its
//! withdrawal is therefore refused, and so is a statement that an owner signed without seeing
//! the statement of another owner before it.
//!
//! A reservation comes before the list of its namespace, so it has no `after` line. Its `time`
//! line, the time of the client when it signed, takes that place: a hub is to accept a
//! reservation only within a window around its own time and to refuse one whose hash it
//! already holds, so a reservation that lapsed cannot be replayed: the reason is `lapsed`
//! ([`Refused::Lapsed`], ADR-030, decision 21), checked right after `window`. While the
//! namespace of a held reservation exists, renamed or with its old name released as well, a
//! repetition is answered with the held one instead (ADR-030, decision 10). The window and the
//! hashes it keeps are data of the hub and are built with it.
//!
//! # A held statement of a namespace
//!
//! A hub keeps every statement of a namespace that it accepts with its own lines and its own
//! signature over the hash of both, as a proof of the type
//! [`PayloadKind::HeldNamespaceStatement`] ([`HeldNamespaceStatement`]):
//!
//! ```text
//! <the statement, from its first line to its `signature` line>
//! namespace <id>                         the namespace; for a reservation the ID it assigns
//! number <n>                             the running number in the list of the namespace
//! time <seconds since the Unix epoch>    the time of the hub
//! register <commit>      or  register -  the tip of `main` of the namespace repository
//! actor <human> <id>     or  actor -     the owner that the register names
//! hub-signature <SSHSIG signature on one line>
//! ```
//!
//! The reservation is number 1 and names `-` for the register and the actor: it is checked
//! against the accounts of the hub, not against a register. Every other statement names the tip
//! of `main` of the namespace repository whose register the hub checked it against
//! ([`owner`]) and the owner it found there, so a client can repeat the check with its store.
//!
//! # The fold
//!
//! The held statements of a namespace, in the order of the hub, fold into its state ([`fold`],
//! [`NamespaceState`]): its name, the grants of its accounts, the setting "private only", and
//! for each repository that a statement names its names, whether it is deleted, and whether it
//! is frozen with which reason. The fold is a pure function: a hub calls it, and a client that
//! reads the list recomputes it. A hub asks [`NamespaceState::admit`] before it accepts a new
//! statement and [`NamespaceState::apply`] after it has sealed it.
//!
//! Not part of this module, because it is data of the hub: what ADR-027 lists under "Not in
//! the list", among them the accounts and the repositories and their names at creation. The fold
//! refuses a name that a statement of the same list already gave in the same name space: a
//! namespace and its repositories have name spaces of their own (ADR-027). Such a name stays
//! taken until a release ([`Act::NameRelease`], ADR-030, decision 20) frees it: the fold then
//! removes it from the taken names and keeps it as released, for the namespace or for the
//! repository.
//!
//! A deletion does not lift a freeze: a frozen repository that is restored is still frozen
//! until an owner lifts the freeze.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::str::FromStr;

use super::record::{HubAddress, SealError};
use super::{
    first_line, malformed, parse_commit, parse_key, parse_positive, Lines, Malformed, ParseError,
    RepositoryId, RepositoryIdParseError, VERSION,
};
use crate::object::{parse_seconds, CommitId, ObjectId};
use crate::oplog::MAX_REASON_LEN;
use crate::register::{
    signature_from_line, signature_to_line, Identity, IdentityKind, KeyState, Register, Role,
};
use crate::signature::{
    self, PayloadKind, PublicKey, Signature, Signer, VerifyError, FORMAT_VERSION,
};

/// The text of a value that is not there.
const NONE: &str = "-";

/// The first line of the text that the hash of a held statement of a namespace is computed
/// over, so that the hash cannot pass for the hash of another kind of text.
const HASH_HEADER: &str = "stemma-namespace-held-hash 1";

/// The keyword of the last line of a held statement of a namespace.
const LAST_LINE: &[u8] = b"\nhub-signature ";

/// The keyword of the last line of a statement of a namespace.
const SIGNATURE_LINE: &[u8] = b"\nsignature ";

/// The longest name, in bytes.
pub const MAX_NAME_LEN: usize = 64;

/// The fixed name of the namespace repository of every namespace (ADR-027).
pub const NAMESPACE_REPOSITORY: &str = "namespace";

/// The name that is kept for endpoints of later versions (ADR-027): the prefix of the requests
/// above the repository, `<hub>/api/` and `<hub>/<namespace>/api/` (ADR-030).
pub const LATER_ENDPOINTS: &str = "api";

/// The reserved names, for namespaces and repositories alike (ADR-027): the endpoints of
/// ADR-023, the namespace repository, and the name kept for later endpoints.
pub const RESERVED: [&str; 10] = [
    "challenge",
    "token",
    "refs",
    "fetch",
    "objects",
    "anchors",
    "statements",
    "record",
    NAMESPACE_REPOSITORY,
    LATER_ENDPOINTS,
];

/// Why a text is not a name. The length is checked first, then the characters, then the ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NameProblem {
    /// The text is empty.
    Empty,
    /// The text is longer than [`MAX_NAME_LEN`] bytes. Carries the length found.
    TooLong(usize),
    /// A character is not `a-z`, `0-9` or the hyphen. Carries the byte offset of the first such
    /// character.
    Character(usize),
    /// The name begins or ends with a hyphen.
    Hyphen,
}

impl fmt::Display for NameProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("a name is not empty"),
            Self::TooLong(found) => {
                write!(f, "a name has at most {MAX_NAME_LEN} bytes, found {found}")
            }
            Self::Character(offset) => write!(
                f,
                "a name holds only `a-z`, `0-9` and the hyphen (offending byte at offset {offset})"
            ),
            Self::Hyphen => f.write_str("a name does not begin or end with a hyphen"),
        }
    }
}

impl Error for NameProblem {}

/// The name of a namespace, of a repository, or of an account on a hub (ADR-027): `a-z`, `0-9`
/// and the hyphen inside it, 1 to [`MAX_NAME_LEN`] characters. A value is always valid; whether
/// it is reserved is asked apart ([`is_reserved`](Self::is_reserved)).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(String);

impl Name {
    /// Checks the name.
    ///
    /// # Errors
    ///
    /// The [`NameProblem`] of the first rule that the text breaks.
    pub fn try_new(text: impl Into<String>) -> Result<Self, NameProblem> {
        let text = text.into();
        if text.is_empty() {
            return Err(NameProblem::Empty);
        }
        if text.len() > MAX_NAME_LEN {
            return Err(NameProblem::TooLong(text.len()));
        }
        if let Some(offset) = text
            .bytes()
            .position(|byte| !matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        {
            return Err(NameProblem::Character(offset));
        }
        if text.starts_with('-') || text.ends_with('-') {
            return Err(NameProblem::Hyphen);
        }
        Ok(Self(text))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the name is reserved for namespaces and repositories ([`RESERVED`]).
    pub fn is_reserved(&self) -> bool {
        RESERVED.contains(&self.0.as_str())
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Name {
    type Err = NameProblem;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::try_new(text)
    }
}

// The rename of a repository (ADR-027, STEMMA-329).
/// The name of a repository on a hub, `<namespace>/<repository>` (ADR-027): the path of its
/// address below the hub. Both parts are a [`Name`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepositoryPath {
    namespace: Name,
    repository: Name,
}

impl RepositoryPath {
    /// Joins the name of the namespace and of the repository.
    pub fn new(namespace: Name, repository: Name) -> Self {
        Self {
            namespace,
            repository,
        }
    }

    /// The name of the namespace.
    pub fn namespace(&self) -> &Name {
        &self.namespace
    }

    /// The name of the repository in its namespace.
    pub fn repository(&self) -> &Name {
        &self.repository
    }

    /// Reads `<namespace>/<repository>` of the line `line`.
    pub(super) fn parse(line: usize, text: &str) -> Result<Self, ParseError> {
        let Some((namespace, repository)) = text.split_once('/') else {
            return Err(malformed(line, Malformed::Fields));
        };
        Ok(Self::new(
            parse_name(line, namespace)?,
            parse_name(line, repository)?,
        ))
    }
}

impl fmt::Display for RepositoryPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.namespace, self.repository)
    }
}

/// The ID that a hub assigned to a namespace: 128 random bits, written as 32 lowercase
/// hexadecimal digits, of the same form as a [`RepositoryId`] (ADR-027).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NamespaceId([u8; 16]);

impl NamespaceId {
    /// Wraps the 16 bytes of an ID.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the 16 bytes of the ID.
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for NamespaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        RepositoryId::from_bytes(self.0).fmt(f)
    }
}

impl fmt::Debug for NamespaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NamespaceId({self})")
    }
}

impl FromStr for NamespaceId {
    type Err = RepositoryIdParseError;

    /// Reads the canonical form only, as [`RepositoryId`] does.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<RepositoryId>().map(|id| Self(*id.as_bytes()))
    }
}

/// A right that a namespace grants to an account (ADR-027).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Right {
    /// The account may create repositories in the namespace, within the bounds of the hub.
    Create,
    /// The account reads every private repository of the namespace.
    Read,
}

impl Right {
    /// The word of the right in the line `right`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Read => "read",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Create, Self::Read]
            .into_iter()
            .find(|right| right.name() == name)
    }
}

impl fmt::Display for Right {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What a statement of a namespace says.
///
/// The enum is exhaustive on purpose: a new kind has to be handled by every reader and by the
/// fold, which the compiler then shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamespaceKind {
    /// An account reserves the name of a namespace.
    Reservation,
    /// An owner grants a right to an account.
    Grant,
    /// An owner withdraws a right from an account.
    Withdrawal,
    /// An owner renames a repository of the namespace.
    RepositoryRename,
    /// An owner renames the namespace.
    NamespaceRename,
    /// An owner deletes a repository of the namespace.
    Deletion,
    /// An owner restores a deleted repository.
    Restoration,
    /// An owner freezes a repository, with a reason.
    Freeze,
    /// An owner lifts the freeze of a repository.
    Lifting,
    /// An owner sets or clears "private only".
    PrivateOnly,
    // The release of an old name (ADR-030, STEMMA-364).
    /// An owner releases an old name of the namespace or of a repository.
    NameRelease,
}

impl NamespaceKind {
    /// Every kind.
    pub const ALL: [Self; 11] = [
        Self::Reservation,
        Self::Grant,
        Self::Withdrawal,
        Self::RepositoryRename,
        Self::NamespaceRename,
        Self::Deletion,
        Self::Restoration,
        Self::Freeze,
        Self::Lifting,
        Self::PrivateOnly,
        Self::NameRelease,
    ];

    /// The type tag of the proof that signs a statement of this kind.
    pub const fn payload_kind(self) -> PayloadKind {
        match self {
            Self::Reservation => PayloadKind::NamespaceReservation,
            Self::Grant => PayloadKind::NamespaceGrant,
            Self::Withdrawal => PayloadKind::NamespaceWithdrawal,
            Self::RepositoryRename => PayloadKind::RepositoryRename,
            Self::NamespaceRename => PayloadKind::NamespaceRename,
            Self::Deletion => PayloadKind::RepositoryDeletion,
            Self::Restoration => PayloadKind::RepositoryRestoration,
            Self::Freeze => PayloadKind::RepositoryFreeze,
            Self::Lifting => PayloadKind::FreezeLifting,
            Self::PrivateOnly => PayloadKind::PrivateOnly,
            Self::NameRelease => PayloadKind::NameRelease,
        }
    }

    /// The word of the kind in the line `namespace-statement`. It is the name of the type tag.
    pub const fn name(self) -> &'static str {
        self.payload_kind().name()
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

impl fmt::Display for NamespaceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What is wrong with a statement of a namespace or a held one beyond the shape of its lines.
/// The constructors refuse a value by it, and the readers refuse a line by it
/// ([`ParseError::Namespace`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NamespaceProblem {
    /// The line `namespace-statement` names no kind of this version.
    Kind,
    /// The address of the hub is refused.
    Address,
    /// A name breaks the rule of names.
    Name(NameProblem),
    /// A new name of a namespace or a repository is reserved ([`RESERVED`]).
    Reserved,
    /// The ID of a namespace is not in canonical form.
    NamespaceId,
    /// The `after` line names 0: the reservation is number 1, so an owner has seen it. Only
    /// the constructors refuse by it; a reader refuses 0 as a malformed number.
    After,
    /// The right is not `create` or `read`.
    Right,
    /// The setting is not `on` or `off`.
    Setting,
    /// The reason of a freeze is empty, longer than [`MAX_REASON_LEN`] bytes, has a control
    /// character or a line or paragraph separator, or begins or ends with a space.
    Reason,
    /// A signature is not an SSHSIG signature of an Ed25519 key or a token key for the
    /// namespace of the proofs, written on one line.
    SignatureForm,
    /// The signature names another key than the `key` line.
    Key,
    /// The signature names the key of the statement and does not verify for it and the payload,
    /// or it is one of a token key without the flag "user present".
    Signature,
    /// A time is not seconds since the Unix epoch in canonical form.
    Time,
    /// The lines of the hub do not fit the kind: a reservation names a register or an actor,
    /// another kind names none, the lines name only one of the register and the actor, or the
    /// actor is no human.
    Signer,
    /// The actor of the lines of the hub is not `human <id>` or `agent <id>` in canonical form.
    Actor,
    /// The namespace of the lines of the hub is not the one of the statement.
    OtherNamespace,
    /// The number of the lines of the hub is 0: the list counts from 1. Only
    /// [`HeldNamespaceStatement::seal`] refuses by it; a reader refuses 0 as a malformed number.
    Number,
    /// The signature of the hub does not verify for the key that it names.
    HubSignature,
    // The requests of a namespace (ADR-030, STEMMA-360).
    /// The visibility of a repository is not `public` or `private`.
    Visibility,
    /// A held statement of the list of owner overrides is no owner override, or names no
    /// repository.
    Override,
    /// A list names one repository, or one held statement, twice. The reader of the list of
    /// repositories refuses a repeated ID by it; a repeated name, and a repeated held statement
    /// of the list of overrides, a reader refuses as a line out of order.
    Repeated,
}

impl fmt::Display for NamespaceProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kind => f.write_str("unknown kind of namespace statement"),
            Self::Address => f.write_str("the address of the hub is not valid"),
            Self::Name(problem) => problem.fmt(f),
            Self::Reserved => f.write_str("the name is reserved"),
            Self::NamespaceId => f.write_str("the namespace ID is not in canonical form"),
            Self::After => f.write_str("the `after` line names a number from 1"),
            Self::Right => f.write_str("the right is not `create` or `read`"),
            Self::Setting => f.write_str("the setting is not `on` or `off`"),
            Self::Reason => write!(
                f,
                "the reason is one line of 1 to {MAX_REASON_LEN} bytes, without a control \
                 character or a line separator and without a space at its ends"
            ),
            Self::SignatureForm => {
                f.write_str("the signature is not an SSHSIG signature on one line")
            }
            Self::Key => f.write_str("the signature names another key than the `key` line"),
            Self::Signature => f.write_str(
                "the signature does not verify for the key and the statement, or nobody \
                     touched the hardware token of the key",
            ),
            Self::Time => {
                f.write_str("the time is not seconds since the Unix epoch in canonical form")
            }
            Self::Signer => f.write_str(
                "a reservation names `-` as the register and the actor, and every other \
                 statement a register and a human",
            ),
            Self::OtherNamespace => {
                f.write_str("the namespace of the hub lines is not the one of the statement")
            }
            Self::HubSignature => f.write_str("the signature of the hub does not verify"),
            Self::Number => f.write_str("the number of a held statement counts from 1"),
            Self::Actor => {
                f.write_str("the actor is not `human <id>` or `agent <id>` in canonical form")
            }
            // The requests of a namespace (STEMMA-360).
            Self::Visibility => f.write_str("the visibility is not `public` or `private`"),
            Self::Override => f.write_str(
                "a held statement of the list of owner overrides is no owner override of a \
                 repository",
            ),
            Self::Repeated => f.write_str("the list names an entry twice"),
        }
    }
}

impl Error for NamespaceProblem {}

fn problem(line: usize, reason: NamespaceProblem) -> ParseError {
    ParseError::Namespace { line, reason }
}

/// Whether `text` is the reason of a freeze: the rule of the reason of an owner override
/// ([`NamespaceProblem::Reason`] says it). A command checks it before it signs in.
pub fn is_reason(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_REASON_LEN
        && !text.starts_with(' ')
        && !text.ends_with(' ')
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

/// What an owner of a namespace does with a statement, after the namespace and the `after`
/// line. The values are checked when a statement is made ([`NamespaceStatement::sign`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Grants `right` to the account.
    Grant {
        /// The account.
        account: Name,
        /// The right.
        right: Right,
    },
    /// Withdraws `right` from the account.
    Withdrawal {
        /// The account.
        account: Name,
        /// The right.
        right: Right,
    },
    /// Renames a repository of the namespace. The new name is not reserved.
    RepositoryRename {
        /// The repository.
        repository: RepositoryId,
        /// The new name.
        name: Name,
    },
    /// Renames the namespace. The new name is not reserved.
    NamespaceRename {
        /// The new name.
        name: Name,
    },
    /// Deletes a repository of the namespace.
    Deletion {
        /// The repository.
        repository: RepositoryId,
    },
    /// Restores a deleted repository.
    Restoration {
        /// The repository.
        repository: RepositoryId,
    },
    /// Freezes a repository for a reason that every reader of it sees.
    Freeze {
        /// The repository.
        repository: RepositoryId,
        /// The reason, one line by the rule of the reason of an owner override.
        reason: String,
    },
    /// Lifts the freeze of a repository.
    Lifting {
        /// The repository.
        repository: RepositoryId,
    },
    /// Sets "private only" (`true`) or clears it (`false`).
    PrivateOnly {
        /// Whether the setting holds.
        on: bool,
    },
    // The release of an old name (ADR-030, STEMMA-364).
    /// Releases an earlier name of the namespace (`repository` is `None`) or of a repository, so
    /// that the old name no longer answers `renamed` and is free at once (ADR-030, decision 20).
    /// The name is not checked against the reserved names: a reserved name was never a name. The
    /// fold refuses one of the namespace as no old name; one of a repository it does not know, so
    /// the hub refuses it.
    NameRelease {
        /// The repository whose old name is released, or `None` for an old name of the
        /// namespace.
        repository: Option<RepositoryId>,
        /// The old name.
        name: Name,
    },
}

impl Act {
    /// The kind.
    pub fn kind(&self) -> NamespaceKind {
        match self {
            Self::Grant { .. } => NamespaceKind::Grant,
            Self::Withdrawal { .. } => NamespaceKind::Withdrawal,
            Self::RepositoryRename { .. } => NamespaceKind::RepositoryRename,
            Self::NamespaceRename { .. } => NamespaceKind::NamespaceRename,
            Self::Deletion { .. } => NamespaceKind::Deletion,
            Self::Restoration { .. } => NamespaceKind::Restoration,
            Self::Freeze { .. } => NamespaceKind::Freeze,
            Self::Lifting { .. } => NamespaceKind::Lifting,
            Self::PrivateOnly { .. } => NamespaceKind::PrivateOnly,
            Self::NameRelease { .. } => NamespaceKind::NameRelease,
        }
    }

    /// The repository that the act is about, if it is about one.
    pub fn repository(&self) -> Option<RepositoryId> {
        match self {
            Self::RepositoryRename { repository, .. }
            | Self::Deletion { repository }
            | Self::Restoration { repository }
            | Self::Freeze { repository, .. }
            | Self::Lifting { repository } => Some(*repository),
            Self::NameRelease { repository, .. } => *repository,
            Self::Grant { .. }
            | Self::Withdrawal { .. }
            | Self::NamespaceRename { .. }
            | Self::PrivateOnly { .. } => None,
        }
    }

    fn check(&self) -> Result<(), NamespaceProblem> {
        match self {
            Self::RepositoryRename { name, .. } | Self::NamespaceRename { name }
                if name.is_reserved() =>
            {
                Err(NamespaceProblem::Reserved)
            }
            Self::Freeze { reason, .. } if !is_reason(reason) => Err(NamespaceProblem::Reason),
            _ => Ok(()),
        }
    }

    fn lines(&self) -> String {
        match self {
            Self::Grant { account, right } | Self::Withdrawal { account, right } => {
                format!("account {account}\nright {right}\n")
            }
            Self::RepositoryRename { repository, name } => {
                format!("repository {repository}\nname {name}\n")
            }
            Self::NamespaceRename { name } => format!("name {name}\n"),
            Self::Deletion { repository }
            | Self::Restoration { repository }
            | Self::Lifting { repository } => format!("repository {repository}\n"),
            Self::Freeze { repository, reason } => {
                format!("repository {repository}\nreason {reason}\n")
            }
            Self::PrivateOnly { on } => format!("setting {}\n", if *on { "on" } else { "off" }),
            Self::NameRelease {
                repository: Some(repository),
                name,
            } => format!("repository {repository}\nname {name}\n"),
            Self::NameRelease {
                repository: None,
                name,
            } => format!("name {name}\n"),
        }
    }
}

/// What a statement of a namespace says, without the hub, its key and its signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamespaceBody {
    /// An account reserves the name of a namespace. The name is not reserved.
    Reservation {
        /// The name of the namespace.
        name: Name,
        /// The account that reserves it, whose key signs.
        account: Name,
        /// The time of the client when it signed, in seconds since the Unix epoch (UTC). It
        /// makes two reservations of the same name by the same account two texts, so that a hub
        /// can refuse a replayed one (see the module).
        time: i64,
    },
    /// An owner of the namespace acts.
    Act {
        /// The namespace.
        namespace: NamespaceId,
        /// The number of the last held statement of the namespace that the owner saw, from 1.
        after: u64,
        /// What the owner does.
        act: Act,
    },
}

impl NamespaceBody {
    /// The kind.
    pub fn kind(&self) -> NamespaceKind {
        match self {
            Self::Reservation { .. } => NamespaceKind::Reservation,
            Self::Act { act, .. } => act.kind(),
        }
    }

    /// The namespace, or `None` for a reservation, which comes before its ID.
    pub fn namespace(&self) -> Option<NamespaceId> {
        match self {
            Self::Reservation { .. } => None,
            Self::Act { namespace, .. } => Some(*namespace),
        }
    }

    fn check(&self) -> Result<(), NamespaceProblem> {
        match self {
            Self::Reservation { name, .. } if name.is_reserved() => Err(NamespaceProblem::Reserved),
            Self::Reservation { .. } => Ok(()),
            Self::Act { after: 0, .. } => Err(NamespaceProblem::After),
            Self::Act { act, .. } => act.check(),
        }
    }

    fn lines(&self) -> String {
        match self {
            Self::Reservation {
                name,
                account,
                time,
            } => format!("name {name}\naccount {account}\ntime {time}\n"),
            Self::Act {
                namespace,
                after,
                act,
            } => format!("namespace {namespace}\nafter {after}\n{}", act.lines()),
        }
    }
}

/// A statement of a namespace (ADR-027): the hub it is meant for, what it says, and the key
/// with its signature. Every value carries a signature that verifies for its key and its
/// payload, whether it was built here or read from a message. Whether the key is one of the
/// account or of an owner is asked apart ([`owner`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceStatement {
    hub: HubAddress,
    body: NamespaceBody,
    key: PublicKey,
    signature: Signature,
}

/// The payload of a statement: the lines from `hub` to `key`.
fn payload(hub: &HubAddress, body: &NamespaceBody, key: &PublicKey) -> Vec<u8> {
    format!("hub {hub}\n{}key {key}\n", body.lines()).into_bytes()
}

impl NamespaceStatement {
    /// Signs `body` for the hub at `hub` with the key of `signer`.
    ///
    /// # Errors
    ///
    /// [`NamespaceSealError::Problem`] if a value of the body breaks a rule
    /// ([`NamespaceProblem::Reserved`], [`NamespaceProblem::Reason`], [`NamespaceProblem::After`]),
    /// and [`NamespaceSealError::Seal`] if the signer fails or signs for another key.
    pub fn sign(
        hub: HubAddress,
        body: NamespaceBody,
        signer: &dyn Signer,
    ) -> Result<Self, NamespaceSealError> {
        body.check().map_err(NamespaceSealError::Problem)?;
        let key = signer
            .public_key()
            .map_err(|error| NamespaceSealError::Seal(SealError::Sign(error)))?;
        let signature = signature::sign(
            signer,
            body.kind().payload_kind(),
            &payload(&hub, &body, &key),
        )
        .map_err(|error| NamespaceSealError::Seal(SealError::Sign(error)))?;
        Self::try_new(hub, body, key, signature)
    }

    /// Joins what a statement says with a key and its signature.
    ///
    /// # Errors
    ///
    /// [`NamespaceSealError::Problem`] if a value of the body breaks a rule, and
    /// [`NamespaceSealError::Seal`] with [`SealError::Verify`] if the signature is not one of
    /// `key` over the payload, as a proof of the type of the kind.
    pub fn try_new(
        hub: HubAddress,
        body: NamespaceBody,
        key: PublicKey,
        signature: Signature,
    ) -> Result<Self, NamespaceSealError> {
        body.check().map_err(NamespaceSealError::Problem)?;
        signature::verify(
            &key,
            body.kind().payload_kind(),
            FORMAT_VERSION,
            &payload(&hub, &body, &key),
            &signature,
        )
        .map_err(|error| NamespaceSealError::Seal(SealError::Verify(error)))?;
        Ok(Self {
            hub,
            body,
            key,
            signature,
        })
    }

    /// The address of the hub that the statement is meant for.
    pub fn hub(&self) -> &HubAddress {
        &self.hub
    }

    /// What the statement says.
    pub fn body(&self) -> &NamespaceBody {
        &self.body
    }

    /// The kind.
    pub fn kind(&self) -> NamespaceKind {
        self.body.kind()
    }

    /// The key that signed.
    pub fn key(&self) -> &PublicKey {
        &self.key
    }

    /// The signature of the key.
    pub fn signature(&self) -> &Signature {
        &self.signature
    }

    /// The bytes that the key signs, as a proof of the type of the kind: the lines of the
    /// message from `hub` to `key`.
    pub fn payload(&self) -> Vec<u8> {
        payload(&self.hub, &self.body, &self.key)
    }

    /// Writes the message.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = first_line(VERSION).into_bytes();
        bytes.extend_from_slice(format!("namespace-statement {}\n", self.kind()).as_bytes());
        bytes.extend_from_slice(&self.payload());
        bytes.extend_from_slice(
            format!("signature {}\n", signature_to_line(&self.signature)).as_bytes(),
        );
        bytes
    }

    /// Reads the message, as [`encode`](Self::encode) writes it, and nothing else, and checks
    /// its signature.
    ///
    /// # Errors
    ///
    /// Returns an error for input that is not UTF-8, a first line that is missing or malformed,
    /// another protocol version, a kind that this version does not know, a line that is
    /// missing, repeated, unknown, or out of order, a last line without a line feed, an
    /// address, a name, an ID, a number, a right, a setting, a reason, or a key that is not in
    /// canonical form, a reserved new name, and a signature that is not in its one-line form.
    /// The first problem is reported, with its line. A message whose form is right is refused
    /// last for its signature, at the `signature` line: as [`NamespaceProblem::Key`] if the
    /// signature names another key than the `key` line, and as [`NamespaceProblem::Signature`]
    /// if it names that key and does not verify, or is one of a token key without the flag "user
    /// present".
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (statement, line) = read_statement(&mut lines)?;
        lines.end()?;
        verified(statement, line)
    }

    /// Reads the form without checking the signature, for the fuzz target.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn parse_unverified(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut lines = Lines::open(bytes)?;
        let (statement, _) = read_statement(&mut lines)?;
        lines.end()?;
        Ok(statement)
    }
}

/// Why a statement of a namespace cannot be made.
#[derive(Debug)]
#[non_exhaustive]
pub enum NamespaceSealError {
    /// A value of the statement breaks a rule.
    Problem(NamespaceProblem),
    /// The signer failed, or its signature does not verify.
    Seal(SealError),
}

impl fmt::Display for NamespaceSealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Problem(problem) => problem.fmt(f),
            Self::Seal(error) => error.fmt(f),
        }
    }
}

impl Error for NamespaceSealError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // The message includes the message of the cause, so the source is the cause of the cause
        // (see the crate documentation).
        match self {
            Self::Problem(problem) => problem.source(),
            Self::Seal(error) => error.source(),
        }
    }
}

/// The statement, if its signature verifies: refused at `line` otherwise.
fn verified(statement: NamespaceStatement, line: usize) -> Result<NamespaceStatement, ParseError> {
    signature::verify(
        &statement.key,
        statement.kind().payload_kind(),
        FORMAT_VERSION,
        &statement.payload(),
        &statement.signature,
    )
    .map_err(|error| {
        problem(
            line,
            match error {
                VerifyError::WrongKey => NamespaceProblem::Key,
                _ => NamespaceProblem::Signature,
            },
        )
    })?;
    Ok(statement)
}

pub(super) fn parse_name(line: usize, text: &str) -> Result<Name, ParseError> {
    Name::try_new(text).map_err(|reason| problem(line, NamespaceProblem::Name(reason)))
}

/// Reads a new name of a namespace or a repository, which is not reserved.
fn parse_new_name(line: usize, text: &str) -> Result<Name, ParseError> {
    let name = parse_name(line, text)?;
    if name.is_reserved() {
        return Err(problem(line, NamespaceProblem::Reserved));
    }
    Ok(name)
}

fn parse_namespace(line: usize, text: &str) -> Result<NamespaceId, ParseError> {
    text.parse()
        .map_err(|_| problem(line, NamespaceProblem::NamespaceId))
}

fn parse_repository(line: usize, text: &str) -> Result<RepositoryId, ParseError> {
    text.parse()
        .map_err(|source| ParseError::InvalidRepositoryId { line, source })
}

/// Reads the lines of a statement after the first line, from `namespace-statement` to
/// `signature`, without the check of the signature. Returns the line of the signature.
fn read_statement(lines: &mut Lines<'_>) -> Result<(NamespaceStatement, usize), ParseError> {
    let (line, value) = lines.require("namespace-statement")?;
    let kind = NamespaceKind::from_name(value).ok_or(problem(line, NamespaceProblem::Kind))?;
    let (line, value) = lines.require("hub")?;
    let hub = HubAddress::try_new(value).map_err(|_| problem(line, NamespaceProblem::Address))?;
    let body = if kind == NamespaceKind::Reservation {
        let (line, value) = lines.require("name")?;
        let name = parse_new_name(line, value)?;
        let (line, value) = lines.require("account")?;
        let account = parse_name(line, value)?;
        let (line, value) = lines.require("time")?;
        let time = parse_seconds(value).map_err(|_| problem(line, NamespaceProblem::Time))?;
        NamespaceBody::Reservation {
            name,
            account,
            time,
        }
    } else {
        let (line, value) = lines.require("namespace")?;
        let namespace = parse_namespace(line, value)?;
        let (line, value) = lines.require("after")?;
        let after: u64 = parse_positive(value).ok_or(malformed(line, Malformed::Number))?;
        let act = read_act(lines, kind)?;
        NamespaceBody::Act {
            namespace,
            after,
            act,
        }
    };
    let (line, value) = lines.require("key")?;
    let key = parse_key(line, value)?;
    let (line, value) = lines.require("signature")?;
    let signature =
        signature_from_line(value).ok_or(problem(line, NamespaceProblem::SignatureForm))?;
    Ok((
        NamespaceStatement {
            hub,
            body,
            key,
            signature,
        },
        line,
    ))
}

/// Reads the lines of an act of the kind, which is not the reservation.
fn read_act(lines: &mut Lines<'_>, kind: NamespaceKind) -> Result<Act, ParseError> {
    let repository = |lines: &mut Lines<'_>| -> Result<RepositoryId, ParseError> {
        let (line, value) = lines.require("repository")?;
        parse_repository(line, value)
    };
    let grant = |lines: &mut Lines<'_>| -> Result<(Name, Right), ParseError> {
        let (line, value) = lines.require("account")?;
        let account = parse_name(line, value)?;
        let (line, value) = lines.require("right")?;
        let right = Right::from_name(value).ok_or(problem(line, NamespaceProblem::Right))?;
        Ok((account, right))
    };
    Ok(match kind {
        NamespaceKind::Reservation => unreachable!("the reservation has no act"),
        NamespaceKind::Grant => {
            let (account, right) = grant(lines)?;
            Act::Grant { account, right }
        }
        NamespaceKind::Withdrawal => {
            let (account, right) = grant(lines)?;
            Act::Withdrawal { account, right }
        }
        NamespaceKind::RepositoryRename => {
            let repository = repository(lines)?;
            let (line, value) = lines.require("name")?;
            Act::RepositoryRename {
                repository,
                name: parse_new_name(line, value)?,
            }
        }
        NamespaceKind::NamespaceRename => {
            let (line, value) = lines.require("name")?;
            Act::NamespaceRename {
                name: parse_new_name(line, value)?,
            }
        }
        NamespaceKind::Deletion => Act::Deletion {
            repository: repository(lines)?,
        },
        NamespaceKind::Restoration => Act::Restoration {
            repository: repository(lines)?,
        },
        NamespaceKind::Freeze => {
            let repository = repository(lines)?;
            let (line, value) = lines.require("reason")?;
            if !is_reason(value) {
                return Err(problem(line, NamespaceProblem::Reason));
            }
            Act::Freeze {
                repository,
                reason: value.to_owned(),
            }
        }
        NamespaceKind::Lifting => Act::Lifting {
            repository: repository(lines)?,
        },
        NamespaceKind::PrivateOnly => {
            let (line, value) = lines.require("setting")?;
            let on = match value {
                "on" => true,
                "off" => false,
                _ => return Err(problem(line, NamespaceProblem::Setting)),
            };
            Act::PrivateOnly { on }
        }
        NamespaceKind::NameRelease => {
            let repository = match lines.take("repository")? {
                Some((line, value)) => Some(parse_repository(line, value)?),
                None => None,
            };
            let (line, value) = lines.require("name")?;
            Act::NameRelease {
                repository,
                name: parse_name(line, value)?,
            }
        }
    })
}

/// Who signed a statement of a namespace, as a hub states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignedBy {
    /// A key of the account that the reservation names, which the hub checked against its
    /// accounts.
    Account,
    /// An owner of the namespace: the tip of `main` of the namespace repository whose register
    /// the hub used, and the human that this register names for the key.
    Owner {
        /// The tip of `main` of the namespace repository.
        register: CommitId,
        /// The human owner.
        actor: Identity,
    },
}

/// What a hub states about a statement of a namespace that it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceLines {
    /// The namespace: for a reservation the ID that the hub assigns, for every other statement
    /// the one it names.
    pub namespace: NamespaceId,
    /// The running number of the statement in the list of the namespace, from 1.
    pub number: u64,
    /// The time of the hub, in seconds since the Unix epoch (UTC).
    pub time: i64,
    /// Who signed. A statement of the hub and no proof.
    pub signed_by: SignedBy,
}

impl NamespaceLines {
    /// Whether the lines fit the statement: an account signs the reservation, a human owner of
    /// the same namespace every other statement. The number is checked apart, by the writer
    /// and by the reader.
    fn check(&self, statement: &NamespaceStatement) -> Result<(), NamespaceProblem> {
        match (&statement.body, &self.signed_by) {
            (NamespaceBody::Reservation { .. }, SignedBy::Account) => Ok(()),
            (_, SignedBy::Owner { actor, .. }) if actor.kind() != IdentityKind::Human => {
                Err(NamespaceProblem::Signer)
            }
            (NamespaceBody::Act { namespace, .. }, SignedBy::Owner { .. }) => {
                if *namespace == self.namespace {
                    Ok(())
                } else {
                    Err(NamespaceProblem::OtherNamespace)
                }
            }
            _ => Err(NamespaceProblem::Signer),
        }
    }
}

/// A statement of a namespace as a hub holds it (ADR-027): the statement as it was submitted,
/// the lines of the hub, and the signature of the hub over the hash of both.
///
/// Every value carries two signatures that verify: that of the statement for its key, and that
/// of the hub for the key that its signature names ([`hub_key`](Self::hub_key)). Whether that is
/// the key of the hub is for the caller to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldNamespaceStatement {
    statement: NamespaceStatement,
    lines: NamespaceLines,
    signature: Signature,
}

impl HeldNamespaceStatement {
    /// Signs the lines of the hub for `statement` with the key of the hub.
    ///
    /// # Errors
    ///
    /// [`NamespaceSealError::Problem`] if the number is 0 ([`NamespaceProblem::Number`]) or the
    /// lines do not fit the statement ([`NamespaceProblem::Signer`],
    /// [`NamespaceProblem::OtherNamespace`]), and
    /// [`NamespaceSealError::Seal`] if the signer fails or signs for another key.
    pub fn seal(
        statement: NamespaceStatement,
        lines: NamespaceLines,
        signer: &dyn Signer,
    ) -> Result<Self, NamespaceSealError> {
        if lines.number == 0 {
            return Err(NamespaceSealError::Problem(NamespaceProblem::Number));
        }
        lines
            .check(&statement)
            .map_err(NamespaceSealError::Problem)?;
        let text = hash_text(&hashed(&statement, &lines));
        let seal = |error| NamespaceSealError::Seal(SealError::Sign(error));
        let signature =
            signature::sign(signer, PayloadKind::HeldNamespaceStatement, text.as_bytes())
                .map_err(seal)?;
        let key = signer.public_key().map_err(seal)?;
        if signature.signing_key() != key {
            return Err(NamespaceSealError::Seal(SealError::Verify(
                VerifyError::WrongKey,
            )));
        }
        verify_hub(&text, &signature)
            .map_err(|error| NamespaceSealError::Seal(SealError::Verify(error)))?;
        Ok(Self {
            statement,
            lines,
            signature,
        })
    }

    /// The statement, as it was submitted.
    pub fn statement(&self) -> &NamespaceStatement {
        &self.statement
    }

    /// The lines of the hub.
    pub fn lines(&self) -> &NamespaceLines {
        &self.lines
    }

    /// The namespace.
    pub fn namespace(&self) -> NamespaceId {
        self.lines.namespace
    }

    /// The running number of the statement in the list of the namespace, from 1.
    pub fn number(&self) -> u64 {
        self.lines.number
    }

    /// The signature of the hub.
    pub fn signature(&self) -> &Signature {
        &self.signature
    }

    /// The key that signed the lines of the hub, as the signature names it.
    pub fn hub_key(&self) -> PublicKey {
        self.signature.signing_key()
    }

    /// Writes the held statement.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = hashed(&self.statement, &self.lines);
        bytes.extend_from_slice(
            format!("hub-signature {}\n", signature_to_line(&self.signature)).as_bytes(),
        );
        bytes
    }

    /// Reads one held statement, as [`encode`](Self::encode) writes it, and nothing else, and
    /// checks both signatures.
    ///
    /// # Errors
    ///
    /// Everything that [`NamespaceStatement::parse`] refuses about the form of the statement,
    /// then a line of the hub that is missing, repeated, unknown, or out of order, a namespace
    /// ID, a number, a time, a commit, or an actor that is not in canonical form, lines of the
    /// hub that do not fit the statement, a signature of the hub that is not in its one-line
    /// form, and anything after the `hub-signature` line. A held statement whose form is right
    /// is refused last for the signature of the statement, then for that of the hub
    /// ([`NamespaceProblem::HubSignature`]).
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let (held, statement_line, hub_line) = read_held_form(bytes)?;
        let statement = verified(held.statement, statement_line)?;
        verify_hub(
            &hash_text(&hashed(&statement, &held.lines)),
            &held.signature,
        )
        .map_err(|_| problem(hub_line, NamespaceProblem::HubSignature))?;
        Ok(Self {
            statement,
            lines: held.lines,
            signature: held.signature,
        })
    }

    /// Reads the form without checking the signatures, for the fuzz target.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn parse_unverified(bytes: &[u8]) -> Result<Self, ParseError> {
        read_held_form(bytes).map(|(held, _, _)| held)
    }
}

/// The bytes that the hash of a held statement covers: the statement and the lines of the hub.
fn hashed(statement: &NamespaceStatement, lines: &NamespaceLines) -> Vec<u8> {
    let mut bytes = statement.encode();
    let (register, actor) = match &lines.signed_by {
        SignedBy::Account => (NONE.to_owned(), NONE.to_owned()),
        SignedBy::Owner { register, actor } => (register.to_string(), actor.to_string()),
    };
    bytes.extend_from_slice(
        format!(
            "namespace {}\nnumber {}\ntime {}\nregister {register}\nactor {actor}\n",
            lines.namespace, lines.number, lines.time
        )
        .as_bytes(),
    );
    bytes
}

/// The text of the hash of the bytes before the `hub-signature` line, which the hub signs.
fn hash_text(hashed: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(HASH_HEADER.as_bytes());
    hasher.update(b"\n");
    hasher.update(hashed);
    ObjectId::from_digest(hasher.finalize()).to_string()
}

fn verify_hub(text: &str, signature: &Signature) -> Result<(), VerifyError> {
    signature::verify(
        &signature.signing_key(),
        PayloadKind::HeldNamespaceStatement,
        FORMAT_VERSION,
        text.as_bytes(),
        signature,
    )
}

/// The end of the first line that begins with `keyword` (a line feed and a word with its
/// space), after its line feed, or `None` if no such line is there whole.
fn line_end(bytes: &[u8], keyword: &[u8]) -> Option<usize> {
    let start = bytes
        .windows(keyword.len())
        .position(|window| window == keyword)?;
    let value = start + keyword.len();
    bytes[value..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map(|end| value + end + 1)
}

/// Reads the form of one held statement, which is all of `bytes`, without checking a
/// signature. Returns the lines of the signature of the statement and of the hub.
fn read_held_form(bytes: &[u8]) -> Result<(HeldNamespaceStatement, usize, usize), ParseError> {
    // Only the last line of a statement begins with `signature`, and no value holds a line
    // feed, so the statement ends after that line.
    let (first, rest) = bytes.split_at(line_end(bytes, SIGNATURE_LINE).unwrap_or(bytes.len()));
    let mut lines = Lines::open(first)?;
    let (statement, statement_line) = read_statement(&mut lines)?;
    lines.end()?;
    let text = std::str::from_utf8(rest).map_err(|error| ParseError::NotUtf8 {
        valid_up_to: first.len() + error.valid_up_to(),
    })?;
    let mut lines = Lines {
        rest: text,
        line: statement_line + 1,
    };
    let (namespace_line, value) = lines.require("namespace")?;
    let namespace = parse_namespace(namespace_line, value)?;
    let (line, value) = lines.require("number")?;
    let number: u64 = parse_positive(value).ok_or(malformed(line, Malformed::Number))?;
    let (line, value) = lines.require("time")?;
    let time = parse_seconds(value).map_err(|_| problem(line, NamespaceProblem::Time))?;
    let (register_line, value) = lines.require("register")?;
    let register = if value == NONE {
        None
    } else {
        Some(parse_commit(register_line, value)?)
    };
    let (line, value) = lines.require("actor")?;
    let actor = if value == NONE {
        None
    } else {
        Some(
            value
                .parse::<Identity>()
                .ok()
                .filter(|actor| actor.to_string() == value)
                .ok_or(problem(line, NamespaceProblem::Actor))?,
        )
    };
    let signed_by = match (register, actor) {
        (None, None) => SignedBy::Account,
        (Some(register), Some(actor)) => SignedBy::Owner { register, actor },
        _ => return Err(problem(line, NamespaceProblem::Signer)),
    };
    let lines_of_hub = NamespaceLines {
        namespace,
        number,
        time,
        signed_by,
    };
    lines_of_hub.check(&statement).map_err(|reason| {
        let at = match reason {
            NamespaceProblem::OtherNamespace => namespace_line,
            _ => register_line,
        };
        problem(at, reason)
    })?;
    let (hub_line, value) = lines.require("hub-signature")?;
    let signature =
        signature_from_line(value).ok_or(problem(hub_line, NamespaceProblem::SignatureForm))?;
    lines.end()?;
    let held = HeldNamespaceStatement {
        statement,
        lines: lines_of_hub,
        signature,
    };
    Ok((held, statement_line, hub_line))
}

/// Why a held statement of a list is refused by [`read_held_namespace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldNamespaceParseError {
    /// The position of the held statement in the input, from 1.
    pub position: usize,
    /// Why it is refused. Its lines count from the first line of that held statement.
    pub error: ParseError,
}

impl fmt::Display for HeldNamespaceParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "held namespace statement {}: {}",
            self.position, self.error
        )
    }
}

impl Error for HeldNamespaceParseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // The message includes the message of the cause, so the source is the cause of the cause
        // (see the crate documentation).
        self.error.source()
    }
}

/// Reads held statements of a namespace that were written one after the other: zero or more,
/// each as [`HeldNamespaceStatement::parse`] reads it. An empty input is an empty list. Whether
/// they fold is asked by [`fold`].
///
/// # Errors
///
/// [`HeldNamespaceParseError`] with the position of the first held statement that
/// [`HeldNamespaceStatement::parse`] refuses, which includes one that is cut off.
pub fn read_held_namespace(
    bytes: &[u8],
) -> Result<Vec<HeldNamespaceStatement>, HeldNamespaceParseError> {
    let mut held = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let len = line_end(rest, LAST_LINE).unwrap_or(rest.len());
        let (first, after) = rest.split_at(len);
        let one =
            HeldNamespaceStatement::parse(first).map_err(|error| HeldNamespaceParseError {
                position: held.len() + 1,
                error,
            })?;
        held.push(one);
        rest = after;
    }
    Ok(held)
}

/// The owner of the namespace that signed `statement`, by the register at the tip of `main` of
/// the namespace repository: the human with the role owner that holds the key of the statement
/// as an active key. The hub names it and that tip in the lines it adds ([`SignedBy::Owner`]).
///
/// # Errors
///
/// [`NamespaceRefusal::Account`] for a reservation, which an account signs, and
/// [`NamespaceRefusal::NotOwner`] if no owner of the register holds the key as an active key.
pub fn owner(
    statement: &NamespaceStatement,
    register: &Register,
) -> Result<Identity, NamespaceRefusal> {
    if statement.kind() == NamespaceKind::Reservation {
        return Err(NamespaceRefusal::Account);
    }
    // The signature was checked when the value was made; the register says whose key it is.
    register
        .entries()
        .iter()
        .find(|entry| {
            entry.role() == Role::Owner
                && entry
                    .keys()
                    .iter()
                    .any(|held| &held.key == statement.key() && held.state == KeyState::Active)
        })
        .map(|entry| entry.identity().clone())
        .ok_or(NamespaceRefusal::NotOwner)
}

/// Why a hub does not accept a statement of a namespace, or why a list does not fold.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum NamespaceRefusal {
    /// The statement is meant for another hub.
    OtherHub,
    /// The statement names another namespace.
    OtherNamespace,
    /// A reservation stands only first in the list of its namespace.
    Reservation,
    /// A reservation is signed by a key of an account, which the hub checks against its
    /// accounts, not against a register.
    Account,
    /// The statement does not follow the last held statement of the namespace: its `after`
    /// line names another number.
    Stale {
        /// The number that the statement names.
        after: u64,
        /// The number of the last held statement.
        last: u64,
    },
    /// The statement changes nothing: the account holds the right already or does not hold it,
    /// the repository is deleted or frozen already or is not, or the setting has that value
    /// already.
    Redundant,
    /// The repository is deleted: it is only restored. Carries its ID.
    Deleted(RepositoryId),
    /// The new name of the namespace was a name of the namespace, or the new name of a
    /// repository was a name that a rename of the list gave a repository of the namespace: such
    /// a name stays taken in the list. The names at creation are data of the hub.
    NameTaken(Name),
    /// No owner of the register of the namespace repository holds the key as an active key.
    NotOwner,
    // The release of an old name (ADR-030, STEMMA-364).
    /// The release names the current name of the namespace or of the repository, a name that
    /// the list never gave the namespace, or a name that a rename gave another repository, which
    /// holds it still. Carries the name.
    NotOldName(Name),
}

impl fmt::Display for NamespaceRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherHub => f.write_str("the statement is meant for another hub"),
            Self::OtherNamespace => f.write_str("the statement names another namespace"),
            Self::Reservation => {
                f.write_str("a reservation is the first statement of its namespace, and only that")
            }
            Self::Account => f.write_str(
                "a reservation is signed by an account and is checked against the accounts of \
                 the hub, not against a register",
            ),
            Self::Stale { after, last } => write!(
                f,
                "the statement follows statement {after}, and the last statement of the \
                 namespace is {last}"
            ),
            Self::Redundant => f.write_str("the statement changes nothing"),
            Self::Deleted(id) => write!(f, "the repository {id} is deleted"),
            Self::NameTaken(name) => write!(f, "the name `{name}` is taken"),
            Self::NotOwner => f.write_str(
                "the key is no active key of an owner in the register of the namespace repository",
            ),
            Self::NotOldName(name) => write!(f, "`{name}` is no old name that can be released"),
        }
    }
}

impl Error for NamespaceRefusal {}

/// The state of a repository by the statements of its namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryState {
    names: Vec<Name>,
    deleted: bool,
    frozen: Option<String>,
    released: Vec<Name>,
}

impl RepositoryState {
    /// The names that the renames gave the repository, the current one last. Empty if it was
    /// never renamed: its name at creation is data of the hub.
    pub fn names(&self) -> &[Name] {
        &self.names
    }

    /// The current name, if a rename gave one.
    pub fn name(&self) -> Option<&Name> {
        self.names.last()
    }

    /// Whether the repository is deleted.
    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    /// The reason of the freeze, if the repository is frozen.
    pub fn frozen(&self) -> Option<&str> {
        self.frozen.as_deref()
    }

    /// The old names of the repository that a release freed, in the order of the releases. A
    /// later rename of this repository that gives such a name again takes it off this list; a
    /// rename of another repository to it leaves it here, as the record of the release.
    pub fn released(&self) -> &[Name] {
        &self.released
    }
}

/// The state of a namespace: the fold of its held statements in the order of the hub (see the
/// module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceState {
    hub: HubAddress,
    id: NamespaceId,
    names: Vec<Name>,
    account: Name,
    last: u64,
    grants: BTreeMap<Name, BTreeSet<Right>>,
    private_only: bool,
    repositories: BTreeMap<RepositoryId, RepositoryState>,
    /// Every name that the list gave the namespace, for the check of a new one.
    namespace_names: BTreeSet<Name>,
    /// Every name that a rename gave a repository, for the check of a new one, without the
    /// released ones.
    repository_names: BTreeSet<Name>,
    /// The old names of the namespace that a release freed, in the order of the releases.
    released: Vec<Name>,
}

impl NamespaceState {
    /// The state after the reservation, the first held statement of a namespace.
    ///
    /// # Errors
    ///
    /// [`FoldError`] unless `held` is a reservation for the hub at `hub` with the number 1.
    pub fn reserve(hub: &HubAddress, held: &HeldNamespaceStatement) -> Result<Self, FoldError> {
        let refused = |reason| FoldError::Refused {
            number: held.number(),
            reason,
        };
        let NamespaceBody::Reservation { name, account, .. } = held.statement.body() else {
            return Err(refused(NamespaceRefusal::Reservation));
        };
        if held.number() != 1 {
            return Err(FoldError::Number {
                expected: 1,
                found: held.number(),
            });
        }
        if held.statement.hub() != hub {
            return Err(refused(NamespaceRefusal::OtherHub));
        }
        Ok(Self {
            hub: hub.clone(),
            id: held.namespace(),
            names: vec![name.clone()],
            account: account.clone(),
            last: 1,
            grants: BTreeMap::new(),
            private_only: false,
            repositories: BTreeMap::new(),
            namespace_names: BTreeSet::from([name.clone()]),
            repository_names: BTreeSet::new(),
            released: Vec::new(),
        })
    }

    /// Whether the statement may follow the state: it is meant for this hub and this namespace,
    /// follows the last held statement, and changes something that may change. The signer is
    /// asked apart ([`owner`]), and so is whether a repository that the statement names belongs
    /// to the namespace and exists: the repositories are data of the hub, so `Ok` is necessary
    /// for a hub to accept the statement, not sufficient.
    ///
    /// A release of an old name (ADR-030, decision 20) is refused as
    /// [`NamespaceRefusal::NotOldName`] for the current name and for a name that the list never
    /// gave the namespace or that a rename gave another repository which has not released it, as
    /// [`NamespaceRefusal::Redundant`] for a name released already, and as
    /// [`NamespaceRefusal::Deleted`] for a deleted repository. The name of a repository at its
    /// creation, and so its current name if no rename changed it, is data of the hub: a name of
    /// a repository that the list does not know passes, and the hub refuses it if it was never
    /// one of the repository.
    ///
    /// # Errors
    ///
    /// The [`NamespaceRefusal`] of the first rule that the statement breaks.
    pub fn admit(&self, statement: &NamespaceStatement) -> Result<(), NamespaceRefusal> {
        if statement.hub() != &self.hub {
            return Err(NamespaceRefusal::OtherHub);
        }
        let NamespaceBody::Act {
            namespace,
            after,
            act,
        } = statement.body()
        else {
            return Err(NamespaceRefusal::Reservation);
        };
        if *namespace != self.id {
            return Err(NamespaceRefusal::OtherNamespace);
        }
        if *after != self.last {
            return Err(NamespaceRefusal::Stale {
                after: *after,
                last: self.last,
            });
        }
        let repository = act.repository().and_then(|id| self.repositories.get(&id));
        // The repository of the act, if the list deleted it.
        let deleted = act
            .repository()
            .filter(|_| repository.is_some_and(RepositoryState::is_deleted));
        // A deleted repository is only restored.
        if let (
            Some(id),
            Act::RepositoryRename { .. }
            | Act::Freeze { .. }
            | Act::Lifting { .. }
            | Act::NameRelease { .. },
        ) = (deleted, act)
        {
            return Err(NamespaceRefusal::Deleted(id));
        }
        let unchanged = match act {
            Act::Grant { account, right } => self.has(account, *right),
            Act::Withdrawal { account, right } => !self.has(account, *right),
            Act::NamespaceRename { name } => return free(&self.namespace_names, name),
            Act::RepositoryRename { name, .. } => return free(&self.repository_names, name),
            Act::Deletion { .. } => deleted.is_some(),
            Act::Restoration { .. } => deleted.is_none(),
            Act::Freeze { .. } => repository.is_some_and(|state| state.frozen.is_some()),
            Act::Lifting { .. } => repository.is_none_or(|state| state.frozen.is_none()),
            Act::PrivateOnly { on } => *on == self.private_only,
            Act::NameRelease {
                repository: None,
                name,
            } => {
                if name == self.name() || !self.names.contains(name) {
                    return Err(NamespaceRefusal::NotOldName(name.clone()));
                }
                self.released.contains(name)
            }
            // The name of a repository at its creation is data of the hub, so a name that the
            // list does not know passes here and the hub judges it (see the method). A name that
            // a rename gave another repository, which has not released it, was never one of
            // this one: the name space of the repositories gives a name once until it is
            // released, and the hub may then give it at a creation.
            Act::NameRelease {
                repository: Some(id),
                name,
            } => {
                if repository.and_then(RepositoryState::name) == Some(name) {
                    return Err(NamespaceRefusal::NotOldName(name.clone()));
                }
                if repository.is_some_and(|state| state.released.contains(name)) {
                    return Err(NamespaceRefusal::Redundant);
                }
                let own = repository.is_some_and(|state| state.names.contains(name));
                let other = self.repositories.iter().any(|(other, state)| {
                    other != id && state.names.contains(name) && !state.released.contains(name)
                });
                if other && !own {
                    return Err(NamespaceRefusal::NotOldName(name.clone()));
                }
                false
            }
        };
        if unchanged {
            return Err(NamespaceRefusal::Redundant);
        }
        Ok(())
    }

    /// Takes the next held statement into the state.
    ///
    /// # Errors
    ///
    /// [`FoldError::Number`] unless the held statement has the next number, and
    /// [`FoldError::Refused`] with the refusal of [`admit`](Self::admit).
    pub fn apply(&mut self, held: &HeldNamespaceStatement) -> Result<(), FoldError> {
        if held.number() != self.last + 1 {
            return Err(FoldError::Number {
                expected: self.last + 1,
                found: held.number(),
            });
        }
        let refused = |reason| FoldError::Refused {
            number: held.number(),
            reason,
        };
        if held.namespace() != self.id {
            return Err(refused(NamespaceRefusal::OtherNamespace));
        }
        self.admit(held.statement()).map_err(refused)?;
        let NamespaceBody::Act { act, .. } = held.statement.body() else {
            unreachable!("admit refuses a reservation");
        };
        match act {
            Act::Grant { account, right } => {
                self.grants
                    .entry(account.clone())
                    .or_default()
                    .insert(*right);
            }
            Act::Withdrawal { account, right } => {
                if let Some(rights) = self.grants.get_mut(account) {
                    rights.remove(right);
                    if rights.is_empty() {
                        self.grants.remove(account);
                    }
                }
            }
            Act::NamespaceRename { name } => {
                self.names.push(name.clone());
                self.namespace_names.insert(name.clone());
                self.released.retain(|released| released != name);
            }
            Act::RepositoryRename { repository, name } => {
                let state = self.repository(*repository);
                state.names.push(name.clone());
                state.released.retain(|released| released != name);
                self.repository_names.insert(name.clone());
            }
            Act::Deletion { repository } => self.repository(*repository).deleted = true,
            Act::Restoration { repository } => self.repository(*repository).deleted = false,
            Act::Freeze { repository, reason } => {
                self.repository(*repository).frozen = Some(reason.clone());
            }
            Act::Lifting { repository } => self.repository(*repository).frozen = None,
            Act::PrivateOnly { on } => self.private_only = *on,
            Act::NameRelease {
                repository: None,
                name,
            } => {
                self.namespace_names.remove(name);
                self.released.push(name.clone());
            }
            Act::NameRelease {
                repository: Some(repository),
                name,
            } => {
                self.repository_names.remove(name);
                self.repository(*repository).released.push(name.clone());
            }
        }
        self.last = held.number();
        Ok(())
    }

    fn repository(&mut self, id: RepositoryId) -> &mut RepositoryState {
        self.repositories.entry(id).or_default()
    }

    fn has(&self, account: &Name, right: Right) -> bool {
        self.grants
            .get(account)
            .is_some_and(|rights| rights.contains(&right))
    }

    /// The hub.
    pub fn hub(&self) -> &HubAddress {
        &self.hub
    }

    /// The ID of the namespace.
    pub fn id(&self) -> NamespaceId {
        self.id
    }

    /// The current name of the namespace.
    pub fn name(&self) -> &Name {
        self.names
            .last()
            .expect("the reservation names the namespace")
    }

    /// The names of the namespace, from the reservation on, the current one last. A released
    /// old name stays in this history; [`released`](Self::released) names it.
    pub fn names(&self) -> &[Name] {
        &self.names
    }

    /// The old names of the namespace that a release freed, in the order of the releases. A
    /// later rename that gives such a name again takes it off this list.
    pub fn released(&self) -> &[Name] {
        &self.released
    }

    /// The account that reserved the namespace.
    pub fn account(&self) -> &Name {
        &self.account
    }

    /// The number of the last held statement, which the `after` line of the next one names.
    pub fn last(&self) -> u64 {
        self.last
    }

    /// The grants: each account with its rights. Owners of the namespace have both rights by
    /// themselves and need no grant.
    pub fn grants(&self) -> &BTreeMap<Name, BTreeSet<Right>> {
        &self.grants
    }

    /// Whether the account holds the right by a grant.
    pub fn is_granted(&self, account: &Name, right: Right) -> bool {
        self.has(account, right)
    }

    /// Whether "private only" holds.
    pub fn is_private_only(&self) -> bool {
        self.private_only
    }

    /// The repositories that a statement named, with their state.
    pub fn repositories(&self) -> &BTreeMap<RepositoryId, RepositoryState> {
        &self.repositories
    }
}

/// Whether `name` is free among `taken`, the names that the list gave in one name space: the
/// namespace, or the repositories of the namespace (ADR-027). The rule of names and the reserved
/// names were checked when the statement was made.
fn free(taken: &BTreeSet<Name>, name: &Name) -> Result<(), NamespaceRefusal> {
    if taken.contains(name) {
        Err(NamespaceRefusal::NameTaken(name.clone()))
    } else {
        Ok(())
    }
}

/// Why the held statements of a namespace do not fold.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FoldError {
    /// The list is empty: a namespace begins with its reservation.
    Empty,
    /// A held statement does not have the next number.
    Number {
        /// The number that the place in the list asks for.
        expected: u64,
        /// The number of the held statement.
        found: u64,
    },
    /// A held statement does not fit the state before it.
    Refused {
        /// The number of the held statement.
        number: u64,
        /// The rule that it breaks.
        reason: NamespaceRefusal,
    },
}

impl fmt::Display for FoldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => {
                f.write_str("a namespace begins with its reservation, and the list is empty")
            }
            Self::Number { expected, found } => write!(
                f,
                "expected the held statement {expected} of the namespace, found {found}"
            ),
            Self::Refused { number, reason } => {
                write!(f, "held statement {number} of the namespace: {reason}")
            }
        }
    }
}

impl Error for FoldError {}

/// Folds the held statements of a namespace on the hub at `hub`, in the order of the hub, into
/// the state of the namespace. A pure function: a hub and a client reach the same state from the
/// same list. The signatures were checked when the values were read; whether the key of the hub
/// and the owners are the right ones is asked apart ([`HeldNamespaceStatement::hub_key`],
/// [`owner`] with the register of [`SignedBy::Owner`]).
///
/// # Errors
///
/// [`FoldError::Empty`] for an empty list, and the error of [`NamespaceState::reserve`] or
/// [`NamespaceState::apply`] for the first held statement that does not fit.
pub fn fold(
    hub: &HubAddress,
    held: &[HeldNamespaceStatement],
) -> Result<NamespaceState, FoldError> {
    let (first, rest) = held.split_first().ok_or(FoldError::Empty)?;
    let mut state = NamespaceState::reserve(hub, first)?;
    for next in rest {
        state.apply(next)?;
    }
    Ok(state)
}

// The error family of a namespace (ADR-030, STEMMA-363, STEMMA-360).
mod refused;
pub use refused::{Counted, Refused};

// The requests of a namespace (ADR-030, STEMMA-360).
pub(crate) mod requests;
pub use requests::{
    CreatedRepository, ListedRepository, NewRepository, OverrideList, RepositoryList, Visibility,
};

#[cfg(test)]
pub(crate) mod tests;
