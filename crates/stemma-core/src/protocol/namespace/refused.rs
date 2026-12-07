//! The reasons of the error family `namespace-refused` (ADR-030, decisions 6, 8 and 13).
//!
//! A hub refuses a request to a namespace with one line `refused <reason> <facts>`, with the
//! status 403. The reasons of a statement of an owner, of the creation of a repository, and of a
//! reservation share the one type [`Refused`], because some of them answer more than one request
//! (`name-taken`, `kind`, `hub`, `not-creator`):
//!
//! ```text
//! hub <address>                 the address under which the hub was called
//! namespace <namespace ID>      the namespace that the request was sent to
//! kind <kind>                   the kind of statement that this request does not take
//! stale <number>                the last held statement of the namespace
//! redundant -                   the statement changes nothing
//! deleted <repository ID>       the repository is deleted and is only restored
//! name-taken <name>             the name is taken in its name space
//! not-owner <commit>            the register at that tip of `main` names no such owner
//! no-main -                     the namespace repository has no `main`
//! unknown-repository <ID>       the namespace has no such repository
//! not-creator -                 the account may not create here
//! private-only -                the namespace takes private repositories only
//! count repositories <limit>    a count of the hub is reached
//! count namespaces <limit>
//! account <name>                no account of that name holds the key as an active key
//! window <seconds>              the time of the hub, outside whose window the reservation lies
//! lapsed -                      the namespace of a held reservation lapsed
//! not-old-name <name>           the name is no old name of the namespace or the repository
//! ```

use std::error::Error;
use std::fmt;
use std::num::NonZeroU64;

use super::{
    parse_name, parse_namespace, parse_repository, problem, HubAddress, Name, NamespaceId,
    NamespaceKind, NamespaceProblem, NamespaceRefusal, NamespaceState, NamespaceStatement, NONE,
};
use crate::object::{parse_seconds, CommitId};
use crate::protocol::RepositoryId;
use crate::protocol::{malformed, parse_commit, parse_positive, Malformed, ParseError};

/// What a hub counts against a limit of its own (ADR-030, decision 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Counted {
    /// The repositories of one namespace.
    Repositories,
    /// The namespaces that one account reserved.
    Namespaces,
}

impl Counted {
    /// Both, in the order of this type.
    pub const ALL: [Self; 2] = [Self::Repositories, Self::Namespaces];

    /// The word of the count in the facts of `count`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Repositories => "repositories",
            Self::Namespaces => "namespaces",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|counted| counted.name() == name)
    }
}

impl fmt::Display for Counted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Why a hub refuses a request to a namespace: the reason of an `error namespace-refused`
/// (ADR-030), which carries it on the line `refused <reason> <facts>`, with the status 403.
///
/// A hub answers these reasons only to a sender who sees the namespace (decision 9): an owner,
/// an account with a grant, or one that may read a repository of it. Every other sender gets
/// 401 without a token and [`ErrorMessage::NotReadable`](crate::protocol::ErrorMessage) with
/// one, as for a namespace that does not exist. Among the reasons of a statement, `not-owner`
/// comes before every reason that would name a repository or a name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refused {
    // The statements of an owner (decision 6).
    /// The statement names another hub than the one that was called. Carries the address under
    /// which it was called.
    Hub {
        /// The address under which the hub was called.
        called: HubAddress,
    },
    /// The statement names another namespace than the one it was sent to. Carries the ID of the
    /// namespace of the path.
    Namespace {
        /// The ID of the namespace that the request was sent to.
        id: NamespaceId,
    },
    /// The request does not take a statement of this kind: a reservation sent to a namespace,
    /// or another kind sent as a reservation. Carries the kind of the statement.
    Kind(NamespaceKind),
    /// The statement does not follow the last held statement of the namespace. Carries the
    /// number of the last one, which the `after` line of the next statement names.
    Stale {
        /// The number of the last held statement. The reservation is number 1, so it is never 0.
        last: NonZeroU64,
    },
    /// The statement changes nothing.
    Redundant,
    /// The repository that the statement names is deleted: it is only restored.
    Deleted {
        /// The ID of the repository.
        repository: RepositoryId,
    },
    /// The name is taken in its name space: by a namespace, or by a repository of the
    /// namespace. Answers a statement, the creation of a repository, and a reservation.
    NameTaken(Name),
    /// No owner of the register at the tip of `main` of the namespace repository holds the key
    /// of the statement as an active key. Carries that tip.
    NotOwner {
        /// The tip of `main` whose register was read.
        register: CommitId,
    },
    /// The namespace repository has no `main`, so there is no register to judge a statement by.
    NoMain,
    /// The statement names a repository that the namespace does not have.
    UnknownRepository {
        /// The ID that the statement names.
        id: RepositoryId,
    },
    // The creation of a repository (decision 8) and the reservation (decision 13).
    /// The account is neither an owner of the namespace nor holds the right `create`, or, at a
    /// reservation, is not one that the hub lets reserve a namespace.
    NotCreator,
    /// The namespace takes private repositories only, and the request asks for a public one.
    PrivateOnly,
    /// A count of the hub is reached: the repositories of the namespace, or the namespaces of
    /// the account. Carries the limit.
    Count {
        /// What is counted.
        counted: Counted,
        /// The limit of the hub.
        limit: u64,
    },
    /// No account of this name holds the key of the reservation as an active key: the account
    /// is missing, or the key is not active in it. One reason for both, so that the answer does
    /// not say which.
    Account(Name),
    /// The time of the reservation lies outside the window of the hub around its own time.
    /// Carries the time of the hub, in seconds since the Unix epoch, so that the client can sign
    /// again with a time that fits. A repetition of a reservation that the hub holds is no
    /// refusal: it is answered with the held one (decision 10).
    Window {
        /// The time of the hub.
        time: i64,
    },
    // The release of an old name (ADR-030, decisions 20 and 21, STEMMA-364).
    /// The hub holds the hash of the reservation, and its namespace lapsed: a replay of it is
    /// refused. The hub checks it right after [`Window`](Self::Window). While the namespace
    /// exists, renamed or with its old name released as well, a repetition is answered with the
    /// held reservation instead (decision 10).
    Lapsed,
    /// A release names the current name of the namespace or of the repository, or a name that was
    /// never one of them. Carries the name.
    NotOldName(Name),
}

impl Refused {
    /// The reason of `namespace-refused` for a refusal of the fold or of [`owner`](super::owner)
    /// (decision 6): `refusal` for `statement` against `state`, the namespace on the hub, with
    /// `register`, the tip of `main` of the namespace repository, or `None` if it has none.
    ///
    /// The hub asks [`owner`](super::owner) before [`NamespaceState::admit`], so that
    /// `not-owner` comes before every reason that names a repository or a name.
    ///
    /// It returns `hub`, `namespace`, `kind`, `stale`, `redundant`, `deleted`, `name-taken`,
    /// `not-owner`, `no-main`, and `not-old-name`. The other reasons come from data of the hub,
    /// which builds them itself: `unknown-repository`, `not-creator`, `private-only`, `count`,
    /// `account`, `window`, and `lapsed`, and `not-old-name` for a name of a repository that the
    /// fold does not know: the current name of a repository that no rename changed, and a name
    /// that was never one of the repository. So do the refusals of a reservation, before the
    /// namespace has a state: a reservation for another hub is `hub`, and another kind sent as a
    /// reservation is `kind`.
    pub fn of_statement(
        refusal: &NamespaceRefusal,
        state: &NamespaceState,
        statement: &NamespaceStatement,
        register: Option<CommitId>,
    ) -> Self {
        match refusal {
            NamespaceRefusal::OtherHub => Self::Hub {
                called: state.hub().clone(),
            },
            NamespaceRefusal::OtherNamespace => Self::Namespace { id: state.id() },
            NamespaceRefusal::Reservation | NamespaceRefusal::Account => {
                Self::Kind(statement.kind())
            }
            // The state names the last held statement; the fold counts from the reservation,
            // number 1, so it is never 0.
            NamespaceRefusal::Stale { .. } => Self::Stale {
                last: NonZeroU64::new(state.last())
                    .expect("the fold counts from the reservation, number 1"),
            },
            NamespaceRefusal::Redundant => Self::Redundant,
            NamespaceRefusal::Deleted(repository) => Self::Deleted {
                repository: *repository,
            },
            NamespaceRefusal::NameTaken(name) => Self::NameTaken(name.clone()),
            NamespaceRefusal::NotOwner => {
                register.map_or(Self::NoMain, |register| Self::NotOwner { register })
            }
            NamespaceRefusal::NotOldName(name) => Self::NotOldName(name.clone()),
        }
    }

    /// The word of the reason and its facts, as the line `refused` carries them.
    pub(in crate::protocol) fn encode(&self) -> (&'static str, String) {
        let none = || NONE.to_owned();
        match self {
            Self::Hub { called } => ("hub", called.to_string()),
            Self::Namespace { id } => ("namespace", id.to_string()),
            Self::Kind(kind) => ("kind", kind.name().to_owned()),
            Self::Stale { last } => ("stale", last.to_string()),
            Self::Redundant => ("redundant", none()),
            Self::Deleted { repository } => ("deleted", repository.to_string()),
            Self::NameTaken(name) => ("name-taken", name.to_string()),
            Self::NotOwner { register } => ("not-owner", register.to_string()),
            Self::NoMain => ("no-main", none()),
            Self::UnknownRepository { id } => ("unknown-repository", id.to_string()),
            Self::NotCreator => ("not-creator", none()),
            Self::PrivateOnly => ("private-only", none()),
            Self::Count { counted, limit } => ("count", format!("{counted} {limit}")),
            Self::Account(name) => ("account", name.to_string()),
            Self::Window { time } => ("window", time.to_string()),
            Self::Lapsed => ("lapsed", none()),
            Self::NotOldName(name) => ("not-old-name", name.to_string()),
        }
    }

    /// Reads the word of a reason and its facts of the line `line`.
    pub(in crate::protocol) fn parse(
        line: usize,
        reason: &str,
        facts: &str,
    ) -> Result<Self, ParseError> {
        let fields = || malformed(line, Malformed::Fields);
        let none = |value: Self| {
            if facts == NONE {
                Ok(value)
            } else {
                Err(fields())
            }
        };
        match reason {
            "hub" => HubAddress::try_new(facts)
                .map(|called| Self::Hub { called })
                .map_err(|_| problem(line, NamespaceProblem::Address)),
            "namespace" => parse_namespace(line, facts).map(|id| Self::Namespace { id }),
            "kind" => NamespaceKind::from_name(facts)
                .map(Self::Kind)
                .ok_or(problem(line, NamespaceProblem::Kind)),
            "stale" => parse_positive(facts)
                .map(|last| Self::Stale { last })
                .ok_or(malformed(line, Malformed::Number)),
            "redundant" => none(Self::Redundant),
            "deleted" => {
                parse_repository(line, facts).map(|repository| Self::Deleted { repository })
            }
            "name-taken" => parse_name(line, facts).map(Self::NameTaken),
            "not-owner" => parse_commit(line, facts).map(|register| Self::NotOwner { register }),
            "no-main" => none(Self::NoMain),
            "unknown-repository" => {
                parse_repository(line, facts).map(|id| Self::UnknownRepository { id })
            }
            "not-creator" => none(Self::NotCreator),
            "private-only" => none(Self::PrivateOnly),
            "count" => {
                let (counted, limit) = facts
                    .split_once(' ')
                    .filter(|(_, limit)| !limit.contains(' '))
                    .ok_or_else(fields)?;
                let counted = Counted::from_name(counted).ok_or_else(fields)?;
                // A limit of 0 is one more spelling, as for the limit of a bound.
                let limit = match limit {
                    "0" => 0,
                    _ => parse_positive(limit).ok_or(malformed(line, Malformed::Number))?,
                };
                Ok(Self::Count { counted, limit })
            }
            "account" => parse_name(line, facts).map(Self::Account),
            "window" => parse_seconds(facts)
                .map(|time| Self::Window { time })
                .map_err(|_| problem(line, NamespaceProblem::Time)),
            "lapsed" => none(Self::Lapsed),
            "not-old-name" => parse_name(line, facts).map(Self::NotOldName),
            _ => Err(malformed(line, Malformed::Refusal)),
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hub { called } => write!(
                f,
                "the statement names another hub than {called}, under which this one was called"
            ),
            Self::Namespace { id } => write!(
                f,
                "the statement names another namespace than {id}, which it was sent to"
            ),
            Self::Kind(kind) => write!(f, "this request does not take a statement `{kind}`"),
            Self::Stale { last } => write!(
                f,
                "the statement does not follow the last statement of the namespace, {last}; read \
                 the list and sign again"
            ),
            Self::Redundant => f.write_str("the statement changes nothing"),
            Self::Deleted { repository } => write!(
                f,
                "the repository {repository} is deleted; it can only be restored"
            ),
            Self::NameTaken(name) => write!(f, "the name `{name}` is taken"),
            Self::NotOwner { register } => write!(
                f,
                "no owner in the register of the namespace repository at {register} holds the \
                 key as an active key"
            ),
            Self::NoMain => f.write_str(
                "the namespace repository has no `main`, so no register judges the statement",
            ),
            Self::UnknownRepository { id } => {
                write!(f, "the namespace has no repository {id}")
            }
            Self::NotCreator => f.write_str("the account may not create this"),
            Self::PrivateOnly => f.write_str("the namespace takes private repositories only"),
            Self::Count { counted, limit } => match counted {
                Counted::Repositories => write!(
                    f,
                    "the namespace has reached the limit of the hub of {limit} repositories"
                ),
                Counted::Namespaces => write!(
                    f,
                    "the account has reached the limit of the hub of {limit} namespaces"
                ),
            },
            Self::Account(name) => write!(
                f,
                "no account `{name}` on the hub holds the key of the reservation as an active key"
            ),
            Self::Window { time } => write!(
                f,
                "the time of the reservation lies outside the window of the hub around its time \
                 {time}; sign it again with the current time"
            ),
            Self::Lapsed => f.write_str(
                "the hub holds this reservation, and its namespace lapsed; sign a new one",
            ),
            Self::NotOldName(name) => write!(
                f,
                "`{name}` is no old name: it is the current name, or it never was a name of the \
                 namespace or of this repository"
            ),
        }
    }
}

impl Error for Refused {}

#[cfg(test)]
mod tests;
