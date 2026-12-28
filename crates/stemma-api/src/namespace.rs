//! `namespace`: the operations above a repository (ADR-027, ADR-030, STEMMA-322). An account
//! reserves a namespace and creates repositories in it; an owner of the namespace grants and
//! withdraws rights, renames, deletes, restores, and freezes repositories, renames the namespace,
//! releases an old name, and sets "private only"; a reader lists the repositories and the owner
//! overrides.
//!
//! Each operation wires the HTTP client of `stemma-remote` to the procedures of the core
//! (`transport::reserve_namespace`, `transport::act_on_namespace`, and the others). It needs no
//! repository, takes no actor, and writes nothing: no configuration, no file, and no entry of a
//! log. Every operation that is given a key signs in with it. A reservation and an act of an
//! owner are signed with the same key: the hub checks a reservation against the active keys of
//! its account, and an act against the owners in the register of the namespace repository. A
//! renamed namespace is reported with its new name, and no configuration is changed (ADR-027).
//!
//! Exit codes (chapter 12): 1 for a refusal of the hub, a namespace that the sender does not see
//! or that was renamed, a statement that the list of the namespace does not admit or that cannot
//! be signed, a repository name that the list of repositories does not name, a list of the
//! statements of a namespace by another name, a held statement that another key of the hub signed
//! than the list or that it holds under another number than the expected one, a request for a
//! challenge that the hub refused, a hub that cannot be reached or gives no answer of the
//! protocol, and a key that cannot be read; 6 for a statement that another owner overtook
//! (`stale`), a hub that is busy (503), limits the requests (429), or fails as a gateway (502), a
//! sign-in that the hub refused, and a token that it no longer accepts: a later call can succeed.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use stemma_core::failure::FailureKind;
use stemma_core::protocol::namespace::{
    Act, HeldNamespaceStatement, Name, NamespaceBody, NamespaceStatement, NewRepository, Refused,
    RepositoryList, Visibility,
};
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::statement::Body;
use stemma_core::protocol::{ErrorMessage, RepositoryId};
use stemma_core::remote::CaFile;
use stemma_core::signature::{PublicKey, SshKeygen};
use stemma_core::transport::{
    act_on_namespace, create_repository, namespace_overrides, namespace_repositories,
    namespace_state, reserve_namespace, sign_in, NamespaceError, NamespaceView, SignInError,
};
use stemma_remote::{HttpTransport, Status, Timeouts};

use crate::json::{quote, JSON_SCHEMA};
use crate::network::{read_public_key, NetworkError};
use crate::Error;

/// The hub of a namespace operation and its CA file.
#[derive(Debug, Clone)]
pub struct Hub {
    /// The address of the hub, as the remotes on it begin.
    pub address: HubAddress,
    /// A file of PEM certificates whose roots replace the compiled-in roots for the hub.
    pub ca_file: Option<CaFile>,
}

/// The hub and the namespace.
#[derive(Debug, Clone)]
pub struct At {
    /// The hub.
    pub hub: Hub,
    /// The name of the namespace on the hub.
    pub namespace: Name,
}

// Opening and signing in.

/// What a 404 means below the prefix of the hub.
const NO_HUB: &str = "the hub takes no reservations at this address";
/// What a 404 means below the prefix of a namespace.
const NO_NAMESPACE: &str = "the namespace does not exist or may not be read with this sign-in";

fn unsent(error: impl std::fmt::Display) -> NetworkError {
    NetworkError::refused(format!("{error}; nothing was sent"))
}

fn open_hub(hub: &Hub) -> Result<HttpTransport, NetworkError> {
    HttpTransport::hub(&hub.address, hub.ca_file.as_ref(), Timeouts::DEFAULT).map_err(unsent)
}

fn open_namespace(at: &At) -> Result<HttpTransport, NetworkError> {
    HttpTransport::namespace(
        &at.hub.address,
        &at.namespace,
        at.hub.ca_file.as_ref(),
        Timeouts::DEFAULT,
    )
    .map_err(unsent)
}

/// Signs in with the key file `key` below the prefix of `transport` and returns its public key.
fn signed_in(
    transport: &mut HttpTransport,
    hub: &HubAddress,
    key: &Path,
    not_found: &str,
) -> Result<PublicKey, NetworkError> {
    let public = read_public_key(key)?;
    sign_in(transport, hub, &public, &SshKeygen::new(key))
        .map_err(|error| sign_in_failure(&error, transport, not_found))?;
    Ok(public)
}

// `namespace reserve`.

/// The arguments of `namespace reserve`.
#[derive(Debug, Clone)]
pub struct ReserveRequest {
    /// The hub.
    pub hub: Hub,
    /// The name of the namespace to reserve.
    pub name: Name,
    /// The account that reserves it; the key is one of its keys.
    pub account: Name,
    /// The key file that signs in and signs the reservation.
    pub key: PathBuf,
}

/// The reservation that the hub holds.
#[derive(Debug, Clone)]
pub struct Reserved {
    /// The address of the hub.
    pub hub: HubAddress,
    /// The name of the namespace.
    pub name: Name,
    /// The account that reserved it.
    pub account: Name,
    /// The reservation as the hub holds it, with the ID of the namespace and its number.
    pub held: HeldNamespaceStatement,
}

/// `namespace reserve`: signs a reservation with the time of now and sends it. Every call signs
/// a new reservation, so a call after one that the hub holds is refused with `name-taken`.
///
/// # Errors
///
/// [`Error::Network`] for a clock before 1970, a key that cannot sign or be read, a failed
/// sign-in, and a refused or failed reservation.
pub fn reserve(request: &ReserveRequest) -> Result<Reserved, Error> {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .ok_or_else(|| unsent("the clock of this machine lies before 1970"))?;
    let body = NamespaceBody::Reservation {
        name: request.name.clone(),
        account: request.account.clone(),
        time,
    };
    // Signed before anything is sent, so that a key that cannot sign sends nothing.
    let reservation = NamespaceStatement::sign(
        request.hub.address.clone(),
        body,
        &SshKeygen::new(&request.key),
    )
    .map_err(|error| unsent(format!("cannot sign the reservation: {error}")))?;
    let mut transport = open_hub(&request.hub)?;
    signed_in(&mut transport, &request.hub.address, &request.key, NO_HUB)?;
    let held = reserve_namespace(&mut transport, &reservation)
        .map_err(|error| failure(&error, &transport, Sent::Reservation))?;
    Ok(Reserved {
        hub: request.hub.address.clone(),
        name: request.name.clone(),
        account: request.account.clone(),
        held,
    })
}

impl Reserved {
    /// One JSON object and a newline (ADR-018): `hub`, `namespace`, `id`, `account`, and
    /// `number`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"id\":{},\"account\":{},\
             \"number\":{}}}\n",
            quote(self.hub.as_str()),
            quote(self.name.as_str()),
            quote(&self.held.namespace().to_string()),
            quote(self.account.as_str()),
            self.held.number()
        )
    }
}

// `namespace create`.

/// The arguments of `namespace create`.
#[derive(Debug, Clone)]
pub struct CreateRequest {
    /// The hub and the namespace.
    pub at: At,
    /// The name of the new repository.
    pub repository: Name,
    /// Whether the repository is public; private otherwise.
    pub public: bool,
    /// The key file that signs in.
    pub key: PathBuf,
}

/// The repository that the hub created.
#[derive(Debug, Clone)]
pub struct Created {
    /// The hub and the namespace.
    pub at: At,
    /// The name of the repository.
    pub repository: Name,
    /// Its ID.
    pub id: RepositoryId,
    /// Its visibility.
    pub visibility: Visibility,
}

/// `namespace create`: signs in and creates the repository.
///
/// # Errors
///
/// [`Error::Network`] for a name that cannot be a repository, a key that cannot be read, a
/// failed sign-in, and a refused or failed creation.
pub fn create(request: &CreateRequest) -> Result<Created, Error> {
    let visibility = if request.public {
        Visibility::Public
    } else {
        Visibility::Private
    };
    let new = NewRepository::try_new(request.repository.clone(), visibility).map_err(|error| {
        unsent(format!(
            "the name `{}` cannot be a repository: {error}",
            request.repository
        ))
    })?;
    let mut transport = open_namespace(&request.at)?;
    signed_in(
        &mut transport,
        &request.at.hub.address,
        &request.key,
        NO_NAMESPACE,
    )?;
    let id = create_repository(&mut transport, &new)
        .map_err(|error| failure(&error, &transport, Sent::Request))?;
    Ok(Created {
        at: request.at.clone(),
        repository: request.repository.clone(),
        id,
        visibility,
    })
}

impl Created {
    /// One JSON object and a newline (ADR-018): `hub`, `namespace`, `repository`, `id`, and
    /// `visibility`.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"repository\":{},\"id\":{},\
             \"visibility\":{}}}\n",
            quote(self.at.hub.address.as_str()),
            quote(self.at.namespace.as_str()),
            quote(self.repository.as_str()),
            quote(&self.id.to_string()),
            quote(self.visibility.name())
        )
    }
}

// The reading of a namespace.

/// The arguments of `namespace list` and `namespace overrides`.
#[derive(Debug, Clone)]
pub struct ReadRequest {
    /// The hub and the namespace.
    pub at: At,
    /// A key file to sign in with; without it, the hub answers what it shows to everyone.
    pub key: Option<PathBuf>,
}

/// Opens a transport to the namespace, signed in if a key is given.
fn reader(request: &ReadRequest) -> Result<HttpTransport, NetworkError> {
    let mut transport = open_namespace(&request.at)?;
    if let Some(key) = &request.key {
        signed_in(&mut transport, &request.at.hub.address, key, NO_NAMESPACE)?;
    }
    Ok(transport)
}

/// What `namespace list` learnt of "private only" (the field `private_only_read` of its JSON
/// form).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateOnly {
    /// The statements were not read: no key, or no public repository.
    Skipped,
    /// The hub refused the sender the statements, with `not-owner` or `no-main`.
    Refused,
    /// The fold of the statements gave the setting.
    Read(bool),
}

impl PrivateOnly {
    /// The name in the JSON form.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Refused => "refused",
            Self::Read(_) => "read",
        }
    }

    /// The setting, if it was read.
    #[must_use]
    pub const fn setting(self) -> Option<bool> {
        match self {
            Self::Read(on) => Some(on),
            Self::Skipped | Self::Refused => None,
        }
    }
}

/// The readable repositories of a namespace.
#[derive(Debug, Clone)]
pub struct Listed {
    /// The hub and the namespace.
    pub at: At,
    /// The repositories that the sender may read.
    pub listed: RepositoryList,
    /// What the operation learnt of "private only".
    pub reading: PrivateOnly,
}

/// `namespace list`: the readable repositories. The list names the own visibility of each
/// (ADR-030, decision 22); where it names a public one and the sender signed in, the operation
/// reads the statements of the namespace as well, to say whether "private only" makes it act as
/// private. Only owners read them, so for every other sender that stays unknown.
///
/// # Errors
///
/// [`Error::Network`] for a key that cannot be read, a failed sign-in, and a refused or failed
/// reading.
pub fn list(request: &ReadRequest) -> Result<Listed, Error> {
    let mut transport = reader(request)?;
    let listed = namespace_repositories(&mut transport)
        .map_err(|error| failure(&error, &transport, Sent::Read))?;
    let any_public = listed
        .repositories()
        .iter()
        .any(|repository| repository.visibility() == Visibility::Public);
    let reading = if request.key.is_some() && any_public {
        private_only_of(&mut transport, &request.at)?
    } else {
        PrivateOnly::Skipped
    };
    Ok(Listed {
        at: request.at.clone(),
        listed,
        reading,
    })
}

impl Listed {
    /// One JSON object and a newline (ADR-018): `hub`, `namespace`, `private_only` (`null` if
    /// not read), `private_only_read`, and `repositories`, each with `name`, `id`, `visibility`,
    /// `acts_as_private` (`null` for a public one if "private only" was not read), and `frozen`
    /// (the reason, or `null`).
    #[must_use]
    pub fn json(&self) -> String {
        let private_only = self.reading.setting();
        let items: Vec<String> = self
            .listed
            .repositories()
            .iter()
            .map(|repository| {
                format!(
                    "{{\"name\":{},\"id\":{},\"visibility\":{},\"acts_as_private\":{},\
                     \"frozen\":{}}}",
                    quote(repository.name().as_str()),
                    quote(&repository.id().to_string()),
                    quote(repository.visibility().name()),
                    match (repository.visibility(), private_only) {
                        (Visibility::Private, _) => "false".to_owned(),
                        (Visibility::Public, None) => "null".to_owned(),
                        (Visibility::Public, Some(on)) => on.to_string(),
                    },
                    repository
                        .frozen()
                        .map_or_else(|| "null".to_owned(), |reason| quote(reason.as_str()))
                )
            })
            .collect();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"private_only\":{},\
             \"private_only_read\":{},\"repositories\":[{}]}}\n",
            quote(self.at.hub.address.as_str()),
            quote(self.at.namespace.as_str()),
            private_only.map_or_else(|| "null".to_owned(), |on| on.to_string()),
            quote(self.reading.name()),
            items.join(",")
        )
    }
}

/// Whether the namespace has "private only", by the fold of its statements, or
/// [`PrivateOnly::Refused`] for a sender that is no owner, whom the hub refuses the list with
/// `not-owner`, or with `no-main` while the namespace repository has no register (ADR-030,
/// decision 10). Every other failure fails the operation: a list that does not fold or mixes keys
/// of the hub is no answer to pass over.
fn private_only_of(transport: &mut HttpTransport, at: &At) -> Result<PrivateOnly, NetworkError> {
    match namespace_state(transport, &at.hub.address, &at.namespace) {
        Ok(view) => Ok(PrivateOnly::Read(view.state().is_private_only())),
        // Both answer a sender that is no owner: without a register, no owner is known.
        Err(NamespaceError::Refused(ErrorMessage::NamespaceRefused(
            Refused::NotOwner { .. } | Refused::NoMain,
        ))) => Ok(PrivateOnly::Refused),
        Err(error) => Err(failure(&error, transport, Sent::Read).in_context(
            "the statements of the namespace, read for \"private only\"; without `--key` the \
             list is read without them",
        )),
    }
}

/// One owner override of `namespace overrides`.
#[derive(Debug, Clone)]
pub struct HeldOverride {
    /// The ID of the repository, or an empty text if the statement names none.
    pub repository: String,
    /// The name of the repository, where the list of repositories names it.
    pub name: Option<String>,
    /// The number of the statement on the hub.
    pub number: u64,
    /// The branch that the override takes.
    pub branch: String,
    /// The holder of the lease that it takes.
    pub holder: String,
    /// The actor that signed it.
    pub actor: String,
    /// Its reason.
    pub reason: String,
}

/// The owner overrides of the readable repositories of a namespace.
#[derive(Debug, Clone)]
pub struct Overrides {
    /// The hub and the namespace.
    pub at: At,
    /// The overrides, in the order of the hub.
    pub overrides: Vec<HeldOverride>,
}

/// `namespace overrides`: the owner overrides of the readable repositories, each with the name
/// of its repository where the list of repositories names it.
///
/// # Errors
///
/// [`Error::Network`] for a key that cannot be read, a failed sign-in, and a refused or failed
/// reading.
pub fn overrides(request: &ReadRequest) -> Result<Overrides, Error> {
    let mut transport = reader(request)?;
    let held = namespace_overrides(&mut transport)
        .map_err(|error| failure(&error, &transport, Sent::Read))?;
    let names = if held.overrides().is_empty() {
        RepositoryList::default()
    } else {
        namespace_repositories(&mut transport)
            .map_err(|error| failure(&error, &transport, Sent::Read))?
    };
    let name_of = |id: Option<RepositoryId>| {
        names
            .repositories()
            .iter()
            .find(|listed| Some(listed.id()) == id)
            .map(|listed| listed.name().to_string())
    };
    let mut overrides = Vec::new();
    for one in held.overrides() {
        let statement = one.statement();
        let id = statement.body().repository();
        let Body::Override(body) = statement.body() else {
            unreachable!("the reader of the list takes owner overrides only");
        };
        overrides.push(HeldOverride {
            repository: id.map(|id| id.to_string()).unwrap_or_default(),
            name: name_of(id),
            number: one.number(),
            branch: body.branch().to_string(),
            holder: body.holder().to_string(),
            actor: one.actor().to_string(),
            reason: body.reason().to_owned(),
        });
    }
    Ok(Overrides {
        at: request.at.clone(),
        overrides,
    })
}

impl Overrides {
    /// One JSON object and a newline (ADR-018): `hub`, `namespace`, and `overrides`, each with
    /// `repository`, `name` (or `null`), `number`, `branch`, `holder`, `actor`, and `reason`.
    #[must_use]
    pub fn json(&self) -> String {
        let items: Vec<String> = self
            .overrides
            .iter()
            .map(|one| {
                format!(
                    "{{\"repository\":{},\"name\":{},\"number\":{},\"branch\":{},\"holder\":{},\
                     \"actor\":{},\"reason\":{}}}",
                    quote(&one.repository),
                    one.name.as_deref().map_or_else(|| "null".to_owned(), quote),
                    one.number,
                    quote(&one.branch),
                    quote(&one.holder),
                    quote(&one.actor),
                    quote(&one.reason)
                )
            })
            .collect();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"overrides\":[{}]}}\n",
            quote(self.at.hub.address.as_str()),
            quote(self.at.namespace.as_str()),
            items.join(",")
        )
    }
}

// `namespace show`.

/// The arguments of `namespace show`.
#[derive(Debug, Clone)]
pub struct ShowRequest {
    /// The hub and the namespace.
    pub at: At,
    /// The key file of an owner, which signs in.
    pub key: PathBuf,
}

/// The state of a namespace by the fold of its statements.
#[derive(Debug, Clone)]
pub struct Shown {
    /// The hub and the namespace.
    pub at: At,
    /// The state and the key of the hub that signed the list.
    pub view: NamespaceView,
}

/// `namespace show`: the state of the namespace by the fold of its statements; owners only.
///
/// # Errors
///
/// [`Error::Network`] for a key that cannot be read, a failed sign-in, and a refused or failed
/// reading.
pub fn show(request: &ShowRequest) -> Result<Shown, Error> {
    let mut transport = open_namespace(&request.at)?;
    signed_in(
        &mut transport,
        &request.at.hub.address,
        &request.key,
        NO_NAMESPACE,
    )?;
    let view = namespace_state(
        &mut transport,
        &request.at.hub.address,
        &request.at.namespace,
    )
    .map_err(|error| failure(&error, &transport, Sent::Read))?;
    Ok(Shown {
        at: request.at.clone(),
        view,
    })
}

impl Shown {
    /// One JSON object and a newline (ADR-018): `hub`, `hub_key`, `namespace`, `id`, `names`,
    /// `released`, `account`, `statements`, `private_only`, `grants` (each with `account` and
    /// `rights`), and `repositories` (each with `id`, `names`, `released`, `deleted`, and
    /// `frozen`).
    #[must_use]
    pub fn json(&self) -> String {
        let state = self.view.state();
        let hub_key = self.view.hub_key().fingerprint().to_string();
        let grants: Vec<String> = state
            .grants()
            .iter()
            .map(|(account, rights)| {
                let rights: Vec<String> = rights.iter().map(|right| quote(right.name())).collect();
                format!(
                    "{{\"account\":{},\"rights\":[{}]}}",
                    quote(account.as_str()),
                    rights.join(",")
                )
            })
            .collect();
        let repositories: Vec<String> = state
            .repositories()
            .iter()
            .map(|(id, repository)| {
                let names: Vec<String> = repository
                    .names()
                    .iter()
                    .map(|name| quote(name.as_str()))
                    .collect();
                let released: Vec<String> = repository
                    .released()
                    .iter()
                    .map(|name| quote(name.as_str()))
                    .collect();
                format!(
                    "{{\"id\":{},\"names\":[{}],\"released\":[{}],\"deleted\":{},\
                     \"frozen\":{}}}",
                    quote(&id.to_string()),
                    names.join(","),
                    released.join(","),
                    repository.is_deleted(),
                    repository.frozen().map_or_else(|| "null".to_owned(), quote)
                )
            })
            .collect();
        let names: Vec<String> = state
            .names()
            .iter()
            .map(|name| quote(name.as_str()))
            .collect();
        let released: Vec<String> = state
            .released()
            .iter()
            .map(|name| quote(name.as_str()))
            .collect();
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"hub_key\":{},\"namespace\":{},\"id\":{},\
             \"names\":[{}],\"released\":[{}],\"account\":{},\"statements\":{},\
             \"private_only\":{},\"grants\":[{}],\"repositories\":[{}]}}\n",
            quote(self.at.hub.address.as_str()),
            quote(&hub_key),
            quote(state.name().as_str()),
            quote(&state.id().to_string()),
            names.join(","),
            released.join(","),
            quote(state.account().as_str()),
            state.last(),
            state.is_private_only(),
            grants.join(","),
            repositories.join(",")
        )
    }
}

// The acts of an owner.

/// An act about a repository that the request names by its name; its ID comes from the list of
/// the repositories that the sender may read.
#[derive(Debug, Clone)]
pub enum RepositoryAct {
    /// Rename the repository to `name`.
    Rename {
        /// The new name.
        name: Name,
    },
    /// Delete the repository.
    Delete,
    /// Freeze the repository.
    Freeze {
        /// The reason, which every reader of the repository sees.
        reason: String,
    },
    /// Lift the freeze of the repository.
    Unfreeze,
    /// Release the old name `name` of the repository.
    Release {
        /// The old name.
        name: Name,
    },
}

impl RepositoryAct {
    /// The act about the repository with the ID `repository`.
    fn act(self, repository: RepositoryId) -> Act {
        match self {
            Self::Rename { name } => Act::RepositoryRename { repository, name },
            Self::Delete => Act::Deletion { repository },
            Self::Freeze { reason } => Act::Freeze { repository, reason },
            Self::Unfreeze => Act::Lifting { repository },
            Self::Release { name } => Act::NameRelease {
                repository: Some(repository),
                name,
            },
        }
    }
}

/// What an act of an owner is about besides the namespace.
#[derive(Debug, Clone)]
pub enum ActTarget {
    /// An act that names no repository by its name: about the namespace, or about a repository
    /// by its ID alone.
    Namespace(Act),
    /// An act about the repository with this name.
    Repository(Name, RepositoryAct),
}

/// The arguments of an act of an owner: `grant`, `withdraw`, `rename`, `rename-repository`,
/// `delete`, `restore`, `freeze`, `unfreeze`, `private-only`, and `release`.
#[derive(Debug, Clone)]
pub struct ActRequest {
    /// The hub and the namespace.
    pub at: At,
    /// The key file of an owner, which signs in and signs the statement.
    pub key: PathBuf,
    /// The act.
    pub target: ActTarget,
}

/// The statement of an owner that the hub holds.
#[derive(Debug, Clone)]
pub struct Acted {
    /// The hub and the namespace.
    pub at: At,
    /// The repository that the request named, by its name and its ID, if it named one.
    pub repository: Option<(Name, RepositoryId)>,
    /// The statement as the hub holds it; always an act, so it is read through [`Acted::held`].
    held: HeldNamespaceStatement,
}

/// Signs the act after the last statement of the namespace and submits it, signed in with the
/// key. An act about a repository by its name looks the ID up in the list of the repositories
/// that the sender may read first.
///
/// # Errors
///
/// [`Error::Network`] for a key that cannot be read, a failed sign-in, a repository that the list
/// does not name, and a refused or failed submission.
pub fn act(request: &ActRequest) -> Result<Acted, Error> {
    let at = &request.at;
    let mut transport = open_namespace(at)?;
    signed_in(&mut transport, &at.hub.address, &request.key, NO_NAMESPACE)?;
    let (act, repository) = match &request.target {
        ActTarget::Namespace(act) => (act.clone(), None),
        ActTarget::Repository(repository, act) => {
            let listed = namespace_repositories(&mut transport)
                .map_err(|error| failure(&error, &transport, Sent::Read))?;
            let id = listed
                .repositories()
                .iter()
                .find(|listed| listed.name() == repository)
                .map(|listed| listed.id())
                .ok_or_else(|| {
                    NetworkError::refused(format!(
                        "the namespace {} on {} lists no repository {repository} for this \
                         sender; no statement was sent",
                        at.namespace, at.hub.address
                    ))
                })?;
            (act.clone().act(id), Some((repository.clone(), id)))
        }
    };
    let signer = SshKeygen::new(&request.key);
    let (held, _) = act_on_namespace(&mut transport, &at.hub.address, &at.namespace, act, &signer)
        .map_err(|error| failure(&error, &transport, Sent::Statement))?;
    Ok(Acted {
        at: at.clone(),
        repository,
        held,
    })
}

impl Acted {
    /// The statement as the hub holds it.
    #[must_use]
    pub fn held(&self) -> &HeldNamespaceStatement {
        &self.held
    }

    /// The act of the held statement.
    #[must_use]
    pub fn act(&self) -> &Act {
        let NamespaceBody::Act { act, .. } = self.held.statement().body() else {
            unreachable!("the procedure submits acts only");
        };
        act
    }

    /// One JSON object and a newline (ADR-018): `hub`, `namespace`, `statement` (its kind),
    /// `number`, `repository` (the ID, or `null`), `name` (the new or released name, or `null`),
    /// and `reason` (of a freeze, or `null`).
    #[must_use]
    pub fn json(&self) -> String {
        let act = self.act();
        let repository = act
            .repository()
            .map_or_else(|| "null".to_owned(), |id| quote(&id.to_string()));
        // The new name of a rename and the reason of a freeze, as the text form says them.
        let name = match act {
            Act::NamespaceRename { name }
            | Act::RepositoryRename { name, .. }
            | Act::NameRelease { name, .. } => quote(name.as_str()),
            _ => "null".to_owned(),
        };
        let reason = match act {
            Act::Freeze { reason, .. } => quote(reason),
            _ => "null".to_owned(),
        };
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"statement\":{},\
             \"number\":{},\"repository\":{repository},\"name\":{name},\"reason\":{reason}}}\n",
            quote(self.at.hub.address.as_str()),
            quote(self.at.namespace.as_str()),
            quote(&self.held.statement().kind().to_string()),
            self.held.number()
        )
    }
}

// The failures.

/// What a failed request may have done on the hub.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// A read, which changes nothing.
    Read,
    /// A reservation, which the hub may hold although its answer was lost.
    Reservation,
    /// A statement of an owner after the list that it follows, which the hub may hold although
    /// its answer was lost.
    Statement,
    /// The creation of a repository, which the hub may have done although its answer was lost.
    Request,
}

/// A failure that a later call can mend: code 6.
fn later(message: String) -> NetworkError {
    NetworkError::of_kind(
        format!("{message}; a later call can succeed"),
        FailureKind::Locked,
    )
}

/// The failure of a sign-in, which changed nothing: a 401 to the signed challenge is a refused
/// sign-in, code 6; the error `namespace-renamed` is code 1 with the new name; a 401 to the
/// request for a challenge, before a key was sent, is code 1; every other failure is said as in
/// [`by_status`].
fn sign_in_failure(
    error: &SignInError,
    transport: &HttpTransport,
    not_found: &str,
) -> NetworkError {
    let message = format!("the sign-in failed: {error}; nothing was changed");
    match (error, transport.last_status()) {
        // A 401 to the signed challenge is a refused sign-in (ADR-024), and a new one can succeed.
        (SignInError::Token(_), Some(Status::SignInNeeded)) => later(message),
        // The hub answers a sign-in without looking at the namespace (ADR-030, decision 3); a
        // hub that answers it with the new name is said as at a request.
        (SignInError::Refused(ErrorMessage::NamespaceRenamed(name)), _) => {
            NetworkError::refused(renamed(&message, name))
        }
        (_, Some(Status::SignInNeeded)) => NetworkError::refused(format!(
            "{message}; the hub refused the request for a challenge, before a key was sent"
        )),
        _ => by_status(message, transport, not_found),
    }
}

/// The failure of a request of a namespace. The note says whether anything changed on the hub,
/// in this order: a read changes nothing; a statement that the hub holds under another key than
/// the list is held, and the note asks to compare the key of the hub; one that it holds under
/// another number than the expected one is held, and the note says so; a statement that was not
/// sent ([`NamespaceError::nothing_sent`]) reached nothing; a request that the hub answered with
/// an error ([`NamespaceError::hub_refused`]) did nothing; every other failure after a
/// reservation, a statement, or a creation was sent may come after the hub did it, and the note
/// says how to learn the state. The exit code follows the cause, unwrapped from
/// [`NamespaceError::List`]: a statement that another owner overtook (`stale`) is code 6, because
/// a new call reads the list again; a renamed namespace is code 1 with its new name; everything
/// else is said as in [`by_status`], with the meaning of a 404 for the prefix of `sent`.
fn failure(error: &NamespaceError, transport: &HttpTransport, sent: Sent) -> NetworkError {
    // The refusal of the hub at the reading of the list before an act is reported as such.
    let cause = match error {
        NamespaceError::List(inner) => inner.as_ref(),
        other => other,
    };
    let note = match (error, sent) {
        (_, Sent::Read) => "nothing was changed",
        (NamespaceError::HeldByOtherKey(_), _) => {
            "compare the key of the hub on a second channel before you trust the list"
        }
        (NamespaceError::Number { .. }, Sent::Reservation) => "the hub holds the reservation",
        (NamespaceError::Number { .. }, _) => {
            "the hub holds the statement; `stemma namespace show` says the state"
        }
        _ if error.nothing_sent() => "nothing was sent",
        _ if error.hub_refused() => "nothing was changed",
        (_, Sent::Reservation) => {
            "the hub may hold the reservation; a new call is then refused with `name-taken`, \
             as it is for a name that another account holds; only the first push of the \
             namespace repository with this key as an owner shows that the reservation is yours \
             and completes it"
        }
        (_, Sent::Statement) => {
            "the hub may hold the statement; `stemma namespace show` says the state"
        }
        (_, Sent::Request) => {
            "the hub may have created the repository; `stemma namespace list` says the state, \
             and the same request answers its ID"
        }
    };
    let message = format!("{error}; {note}");
    let not_found = if sent == Sent::Reservation {
        NO_HUB
    } else {
        NO_NAMESPACE
    };
    match cause {
        NamespaceError::Refused(ErrorMessage::NamespaceRefused(Refused::Stale { .. })) => later(
            format!("{message}; another owner submitted a statement first"),
        ),
        NamespaceError::Refused(ErrorMessage::NamespaceRenamed(name)) => {
            NetworkError::refused(renamed(&message, name))
        }
        _ => by_status(message, transport, not_found),
    }
}

/// The message of a namespace that was renamed to `name`.
fn renamed(message: &str, name: &Name) -> String {
    format!("{message}; the namespace is now called {name}; call it by the new name")
}

/// The failure with what the status of the last answer adds (ADR-023): a hub that is busy (503),
/// limits the requests (429), fails as a gateway (502), or no longer accepts the token (a 401
/// while a token is held) is code 6; a redirect, a 401 without a token, and a 404 (with
/// `not_found`, what it means at this prefix) are code 1 with a hint of their own; everything
/// else is code 1.
fn by_status(message: String, transport: &HttpTransport, not_found: &str) -> NetworkError {
    match transport.last_status() {
        Some(Status::Busy(_) | Status::RateLimited(_) | Status::BadGateway) => later(message),
        Some(Status::SignInNeeded) if transport.holds_token() => later(format!(
            "{message}; the hub no longer accepts the token of the sign-in"
        )),
        Some(Status::SignInNeeded) => NetworkError::refused(format!(
            "{message}; the hub asks for a sign-in: pass `--key KEY_FILE`"
        )),
        Some(Status::Redirect(..)) => {
            NetworkError::refused(format!("{message}; check the address of the hub"))
        }
        Some(Status::NotFound) => NetworkError::refused(format!("{message}; {not_found}")),
        _ => NetworkError::refused(message),
    }
}
