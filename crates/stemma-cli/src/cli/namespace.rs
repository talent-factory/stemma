//! `namespace`: the commands above a repository (ADR-027, ADR-030, STEMMA-322). An account
//! reserves a namespace and creates repositories in it; an owner of the namespace grants and
//! withdraws rights, renames, deletes, restores, and freezes repositories, renames the namespace,
//! releases an old name, and sets "private only"; a reader lists the repositories and the owner
//! overrides.
//!
//! Each command wires the HTTP client of `stemma-remote` to the procedures of the core
//! (`transport::reserve_namespace`, `transport::act_on_namespace`, and the others). It needs no
//! repository, takes no actor, and writes nothing: no configuration, no file, and no entry of a
//! log. Every command that is given `--key` signs in with it. A reservation and an act of an
//! owner are signed with the same key: the hub checks a reservation against the active keys of
//! its account, and an act against the owners in the register of the namespace repository. A
//! renamed namespace is reported with its new name, and no configuration is changed (ADR-027).
//!
//! Exit codes (chapter 12): 0 for a request that the hub answered as asked; 1 for a refusal of the
//! hub, a namespace that the sender does not see or that was renamed, a statement that the list of
//! the namespace does not admit or that cannot be signed, a repository name that the list of
//! repositories does not name, a list of the statements of a namespace by another name, a held
//! statement that another key of the hub signed than the list or that it holds under another number
//! than the expected one, a request for a challenge that the hub refused, a hub that cannot be
//! reached or gives no answer of the protocol, and a key that cannot be read; 2 for a usage error,
//! among them an invalid name, a reserved new name, and a reason of a freeze that breaks its rule;
//! 6 for a statement that another owner overtook (`stale`), a hub that is busy (503), limits the
//! requests (429), or fails as a gateway (502), a sign-in that the hub refused, and a token that it
//! no longer accepts: a later call can succeed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand, ValueEnum};

use stemma_core::failure::FailureKind;
use stemma_core::policy;
use stemma_core::protocol::namespace::{
    is_reason, Act, HeldNamespaceStatement, Name, NamespaceBody, NamespaceProblem,
    NamespaceStatement, NewRepository, Refused, RepositoryList, Right, Visibility,
};
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::{ErrorMessage, RepositoryId};
use stemma_core::register;
use stemma_core::remote::CaFile;
use stemma_core::signature::{PublicKey, SshKeygen};
use stemma_core::transport::{
    act_on_namespace, create_repository, namespace_overrides, namespace_repositories,
    namespace_state, reserve_namespace, sign_in, NamespaceError, NamespaceView, SignInError,
};
use stemma_remote::{HttpTransport, Status, Timeouts};

use super::network::{count, parse_ca_file, read_public_key, NetworkError};
use super::statements::write_out;
use super::CliError;
use crate::op_log::{quote, JSON_SCHEMA};

#[derive(Debug, Subcommand)]
pub(super) enum NamespaceCommand {
    /// Reserve the name of a namespace for an account; the namespace comes to be with the first
    /// push of its namespace repository
    Reserve(ReserveArgs),
    /// Create a repository in a namespace, as an owner or an account with the right `create`
    Create(CreateArgs),
    /// List the repositories of a namespace that the sender may read
    List(ReadArgs),
    /// List the owner overrides of the repositories of a namespace that the sender may read
    Overrides(ReadArgs),
    /// Show the state of a namespace by the fold of its statements: names, grants, "private
    /// only", and deleted and frozen repositories; owners only
    Show(OwnerArgs),
    /// Grant an account the right `create` or `read` in a namespace
    Grant(RightArgs),
    /// Withdraw the right `create` or `read` from an account in a namespace
    Withdraw(RightArgs),
    /// Rename a namespace; the old name stays taken and answers with the new one
    Rename(RenameArgs),
    /// Rename a repository of a namespace; the old name stays taken and answers with the new one
    RenameRepository(RenameRepositoryArgs),
    /// Delete a repository of a namespace; it can be restored within the grace period of the hub
    Delete(RepositoryArgs),
    /// Restore a deleted repository of a namespace by its ID
    Restore(RestoreArgs),
    /// Freeze a repository of a namespace: the hub refuses every ref update and statement to it
    Freeze(FreezeArgs),
    /// Lift the freeze of a repository of a namespace
    Unfreeze(RepositoryArgs),
    /// Set or clear "private only": the hub then treats every repository of the namespace as
    /// private and makes none public
    PrivateOnly(PrivateOnlyArgs),
    /// Release an old name of a namespace, or with `--repository` of one of its repositories:
    /// the old name no longer answers with the new one and is free at once
    Release(ReleaseArgs),
}

/// The hub, its CA file, and the form of the output.
#[derive(Debug, Args)]
pub(super) struct HubArgs {
    /// The address of the hub, as the remotes on it begin (`https://hub.example`)
    #[arg(value_name = "HUB", value_parser = parse_hub)]
    address: HubAddress,

    /// A file of PEM certificates whose roots replace the compiled-in roots for the hub; an
    /// absolute path
    #[arg(long, value_name = "FILE", value_parser = parse_ca_file)]
    ca_file: Option<CaFile>,

    /// Print the result as one JSON object (ADR-018)
    #[arg(long)]
    json: bool,
}

/// The hub and the namespace.
#[derive(Debug, Args)]
pub(super) struct At {
    #[command(flatten)]
    hub: HubArgs,

    /// The name of the namespace on the hub
    #[arg(value_name = "NAMESPACE", value_parser = parse_name)]
    namespace: Name,
}

/// The key that signs in and, for a reservation or an act of an owner, signs the statement.
#[derive(Debug, Args)]
pub(super) struct SigningKey {
    /// The key file that signs in and, for a reservation or an act of an owner, signs the
    /// statement, with `ssh-keygen -Y sign`: the private key, whose public key is KEY_FILE.pub,
    /// or the public key if `ssh-agent` holds the private one
    #[arg(long = "key", value_name = "KEY_FILE")]
    file: PathBuf,
}

#[derive(Debug, Args)]
pub(super) struct ReserveArgs {
    #[command(flatten)]
    hub: HubArgs,

    /// The name of the namespace to reserve
    #[arg(value_name = "NAME", value_parser = parse_new_name)]
    name: Name,

    /// The account that reserves it; KEY_FILE is one of its keys
    #[arg(long, value_name = "ACCOUNT", value_parser = parse_name)]
    account: Name,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct CreateArgs {
    #[command(flatten)]
    at: At,

    /// The name of the new repository
    #[arg(value_name = "REPOSITORY", value_parser = parse_new_name)]
    repository: Name,

    /// Make the repository public; without it, it is private
    #[arg(long)]
    public: bool,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct ReadArgs {
    #[command(flatten)]
    at: At,

    /// A key file to sign in with, as for `--key` of the other commands; without it, the hub
    /// answers what it shows to everyone
    #[arg(long, value_name = "KEY_FILE")]
    key: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct OwnerArgs {
    #[command(flatten)]
    at: At,

    #[command(flatten)]
    key: SigningKey,
}

/// A right of a namespace on the command line.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum RightArg {
    /// Create repositories in the namespace
    Create,
    /// Read every private repository of the namespace
    Read,
}

impl From<RightArg> for Right {
    fn from(right: RightArg) -> Self {
        match right {
            RightArg::Create => Self::Create,
            RightArg::Read => Self::Read,
        }
    }
}

#[derive(Debug, Args)]
pub(super) struct RightArgs {
    #[command(flatten)]
    at: At,

    /// The account
    #[arg(value_name = "ACCOUNT", value_parser = parse_name)]
    account: Name,

    /// The right
    #[arg(value_name = "RIGHT")]
    right: RightArg,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct RenameArgs {
    #[command(flatten)]
    at: At,

    /// The new name of the namespace
    #[arg(value_name = "NEW_NAME", value_parser = parse_new_name)]
    name: Name,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct RenameRepositoryArgs {
    #[command(flatten)]
    at: At,

    /// The current name of the repository
    #[arg(value_name = "REPOSITORY", value_parser = parse_name)]
    repository: Name,

    /// The new name of the repository
    #[arg(value_name = "NEW_NAME", value_parser = parse_new_name)]
    name: Name,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct RepositoryArgs {
    #[command(flatten)]
    at: At,

    /// The name of the repository
    #[arg(value_name = "REPOSITORY", value_parser = parse_name)]
    repository: Name,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct RestoreArgs {
    #[command(flatten)]
    at: At,

    /// The ID of the deleted repository, as `namespace show` lists it
    #[arg(value_name = "REPOSITORY_ID", value_parser = parse_id)]
    id: RepositoryId,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct FreezeArgs {
    #[command(flatten)]
    at: At,

    /// The name of the repository
    #[arg(value_name = "REPOSITORY", value_parser = parse_name)]
    repository: Name,

    /// The reason, which every reader of the repository sees: one line of 1 to 1024 bytes,
    /// without a control character or a line separator and without a space at its ends
    #[arg(long, value_name = "TEXT", value_parser = parse_reason)]
    reason: String,

    #[command(flatten)]
    key: SigningKey,
}

/// The setting "private only" on the command line.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum Setting {
    /// The setting holds
    On,
    /// The setting is cleared
    Off,
}

#[derive(Debug, Args)]
pub(super) struct PrivateOnlyArgs {
    #[command(flatten)]
    at: At,

    /// Whether the setting holds
    #[arg(value_name = "SETTING")]
    setting: Setting,

    #[command(flatten)]
    key: SigningKey,
}

#[derive(Debug, Args)]
pub(super) struct ReleaseArgs {
    #[command(flatten)]
    at: At,

    /// The old name to release: an earlier name of the namespace, or with `--repository` an
    /// earlier name of that repository; never the current one
    #[arg(value_name = "OLD_NAME", value_parser = parse_name)]
    name: Name,

    /// The current name of the repository whose old name is released; without it, the old name
    /// is one of the namespace
    #[arg(long, value_name = "REPOSITORY", value_parser = parse_name)]
    repository: Option<Name>,

    #[command(flatten)]
    key: SigningKey,
}

fn parse_hub(text: &str) -> Result<HubAddress, String> {
    HubAddress::try_new(text).map_err(|error| error.to_string())
}

fn parse_name(text: &str) -> Result<Name, String> {
    Name::try_new(text).map_err(|error| error.to_string())
}

/// A new name of a namespace or a repository, which is no reserved name (ADR-027).
fn parse_new_name(text: &str) -> Result<Name, String> {
    let name = parse_name(text)?;
    if name.is_reserved() {
        return Err(format!("`{name}` is a reserved name"));
    }
    Ok(name)
}

/// The reason of a freeze, checked before the command signs in.
fn parse_reason(text: &str) -> Result<String, String> {
    if is_reason(text) {
        Ok(text.to_owned())
    } else {
        Err(NamespaceProblem::Reason.to_string())
    }
}

fn parse_id(text: &str) -> Result<RepositoryId, String> {
    text.parse::<RepositoryId>()
        .map_err(|error| error.to_string())
}

/// Runs a command of a namespace.
pub(super) fn namespace(command: NamespaceCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        NamespaceCommand::Reserve(args) => reserve(args, out),
        NamespaceCommand::Create(args) => create(args, out),
        NamespaceCommand::List(args) => list(args, out),
        NamespaceCommand::Overrides(args) => overrides(args, out),
        NamespaceCommand::Show(args) => show(args, out),
        NamespaceCommand::Grant(args) => {
            let act = Act::Grant {
                account: args.account,
                right: args.right.into(),
            };
            owner_act(&args.at, &args.key, act, out)
        }
        NamespaceCommand::Withdraw(args) => {
            let act = Act::Withdrawal {
                account: args.account,
                right: args.right.into(),
            };
            owner_act(&args.at, &args.key, act, out)
        }
        NamespaceCommand::Rename(args) => {
            let act = Act::NamespaceRename { name: args.name };
            owner_act(&args.at, &args.key, act, out)
        }
        NamespaceCommand::RenameRepository(args) => {
            let name = args.name;
            let act = move |repository| Act::RepositoryRename { repository, name };
            repository_act(&args.at, &args.key, &args.repository, act, out)
        }
        NamespaceCommand::Delete(args) => {
            let act = |repository| Act::Deletion { repository };
            repository_act(&args.at, &args.key, &args.repository, act, out)
        }
        NamespaceCommand::Restore(args) => {
            let act = Act::Restoration {
                repository: args.id,
            };
            owner_act(&args.at, &args.key, act, out)
        }
        NamespaceCommand::Freeze(args) => {
            let reason = args.reason;
            let act = move |repository| Act::Freeze { repository, reason };
            repository_act(&args.at, &args.key, &args.repository, act, out)
        }
        NamespaceCommand::Unfreeze(args) => {
            let act = |repository| Act::Lifting { repository };
            repository_act(&args.at, &args.key, &args.repository, act, out)
        }
        NamespaceCommand::PrivateOnly(args) => {
            let act = Act::PrivateOnly {
                on: matches!(args.setting, Setting::On),
            };
            owner_act(&args.at, &args.key, act, out)
        }
        NamespaceCommand::Release(args) => {
            let name = args.name;
            match &args.repository {
                None => {
                    let act = Act::NameRelease {
                        repository: None,
                        name,
                    };
                    owner_act(&args.at, &args.key, act, out)
                }
                Some(current) => {
                    let act = move |id| Act::NameRelease {
                        repository: Some(id),
                        name,
                    };
                    repository_act(&args.at, &args.key, current, act, out)
                }
            }
        }
    }
}

// Opening and signing in.

/// What a 404 means below the prefix of the hub.
const NO_HUB: &str = "the hub takes no reservations at this address";
/// What a 404 means below the prefix of a namespace.
const NO_NAMESPACE: &str = "the namespace does not exist or may not be read with this sign-in";

fn unsent(error: impl std::fmt::Display) -> NetworkError {
    NetworkError::refused(format!("{error}; nothing was sent"))
}

fn open_hub(hub: &HubArgs) -> Result<HttpTransport, NetworkError> {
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

// The commands.

/// `namespace reserve`: signs a reservation with the time of now and sends it. Every call signs
/// a new reservation, so a call after one that the hub holds is refused with `name-taken`.
fn reserve(args: ReserveArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .ok_or_else(|| unsent("the clock of this machine lies before 1970"))?;
    let body = NamespaceBody::Reservation {
        name: args.name.clone(),
        account: args.account.clone(),
        time,
    };
    // Signed before anything is sent, so that a key that cannot sign sends nothing.
    let reservation = NamespaceStatement::sign(
        args.hub.address.clone(),
        body,
        &SshKeygen::new(&args.key.file),
    )
    .map_err(|error| unsent(format!("cannot sign the reservation: {error}")))?;
    let mut transport = open_hub(&args.hub)?;
    signed_in(&mut transport, &args.hub.address, &args.key.file, NO_HUB)?;
    let held = reserve_namespace(&mut transport, &reservation)
        .map_err(|error| failure(&error, &transport, Sent::Reservation))?;
    let hub = &args.hub.address;
    let text = if args.hub.json {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"id\":{},\"account\":{},\
             \"number\":{}}}\n",
            quote(hub.as_str()),
            quote(args.name.as_str()),
            quote(&held.namespace().to_string()),
            quote(args.account.as_str()),
            held.number()
        )
    } else {
        format!(
            "Reserved the namespace {} ({}) on {hub} for the account {}\n\
             Push its namespace repository to {hub}/{}/namespace to found it. The commit of the \
             first push holds:\n\
             \x20 {:<24}  the register, with the key of the reservation as an owner\n\
             \x20 {:<24}  the policy of the namespace repository\n\
             \x20 {:<24}  the namespace policy, in the format `stemma-policy 2`, optionally with \
             `demand-namespace-owners`\n\
             The hub refuses a first push without one of them.\n",
            args.name,
            held.namespace(),
            args.account,
            args.name,
            register::FILE,
            policy::FILE_NAME,
            policy::NAMESPACE_FILE_NAME,
        )
    };
    write_out(out, &text)
}

/// `namespace create`: signs in and creates the repository.
fn create(args: CreateArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let visibility = if args.public {
        Visibility::Public
    } else {
        Visibility::Private
    };
    let request = NewRepository::try_new(args.repository.clone(), visibility).map_err(|error| {
        unsent(format!(
            "the name `{}` cannot be a repository: {error}",
            args.repository
        ))
    })?;
    let mut transport = open_namespace(&args.at)?;
    signed_in(
        &mut transport,
        &args.at.hub.address,
        &args.key.file,
        NO_NAMESPACE,
    )?;
    let id = create_repository(&mut transport, &request)
        .map_err(|error| failure(&error, &transport, Sent::Request))?;
    let (hub, namespace) = (&args.at.hub.address, &args.at.namespace);
    let text = if args.at.hub.json {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"repository\":{},\"id\":{},\
             \"visibility\":{}}}\n",
            quote(hub.as_str()),
            quote(namespace.as_str()),
            quote(args.repository.as_str()),
            quote(&id.to_string()),
            quote(visibility.name())
        )
    } else {
        format!(
            "Created the {visibility} repository {namespace}/{} ({id})\n\
             Its address is {hub}/{namespace}/{}; add it with `stemma remote add`.\n",
            args.repository, args.repository
        )
    };
    write_out(out, &text)
}

/// Opens a transport to the namespace, signed in if a key is given.
fn reader(args: &ReadArgs) -> Result<HttpTransport, NetworkError> {
    let mut transport = open_namespace(&args.at)?;
    if let Some(key) = &args.key {
        signed_in(&mut transport, &args.at.hub.address, key, NO_NAMESPACE)?;
    }
    Ok(transport)
}

/// `namespace list`: the readable repositories. The list names the own visibility of each
/// (ADR-030, decision 22); where it names a public one and the sender signed in, the command reads
/// the statements of the namespace as well, to say whether "private only" makes it act as
/// private. Only owners read them, so for every other sender that stays unknown.
fn list(args: ReadArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let mut transport = reader(&args)?;
    let listed = namespace_repositories(&mut transport)
        .map_err(|error| failure(&error, &transport, Sent::Read))?;
    let at = &args.at;
    let any_public = listed
        .repositories()
        .iter()
        .any(|repository| repository.visibility() == Visibility::Public);
    let reading = if args.key.is_some() && any_public {
        private_only_of(&mut transport, at)?
    } else {
        PrivateOnly::Skipped
    };
    let private_only = match reading {
        PrivateOnly::Read(on) => Some(on),
        PrivateOnly::Skipped | PrivateOnly::Refused => None,
    };
    let acts_as_private =
        |visibility: Visibility| visibility == Visibility::Public && private_only == Some(true);
    let text = if at.hub.json {
        let items: Vec<String> = listed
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
            quote(at.hub.address.as_str()),
            quote(at.namespace.as_str()),
            private_only.map_or_else(|| "null".to_owned(), |on| on.to_string()),
            quote(reading.name()),
            items.join(",")
        )
    } else if listed.repositories().is_empty() {
        format!(
            "The namespace {} on {} has no repository that this sender may read\n",
            at.namespace, at.hub.address
        )
    } else {
        let mut text = String::new();
        for repository in listed.repositories() {
            text.push_str(&format!(
                "{} {} {}",
                repository.name(),
                repository.id(),
                repository.visibility()
            ));
            if acts_as_private(repository.visibility()) {
                text.push_str(" (acts as private: private only)");
            }
            if let Some(reason) = repository.frozen() {
                text.push_str(&format!(" frozen: {}", reason.as_str()));
            }
            text.push('\n');
        }
        if reading == PrivateOnly::Refused {
            text.push_str(
                "private only: unknown; only owners read the statements of the namespace\n",
            );
        }
        text
    };
    write_out(out, &text)
}

/// What `namespace list` learnt of "private only" (the field `private_only_read` of its JSON
/// form).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrivateOnly {
    /// The command did not read the statements: no `--key`, or no public repository.
    Skipped,
    /// The hub refused the sender the statements, with `not-owner` or `no-main`.
    Refused,
    /// The fold of the statements gave the setting.
    Read(bool),
}

impl PrivateOnly {
    /// The name in the JSON form.
    const fn name(self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Refused => "refused",
            Self::Read(_) => "read",
        }
    }
}

/// Whether the namespace has "private only", by the fold of its statements, or
/// [`PrivateOnly::Refused`] for a sender that is no owner, whom the hub refuses the list with
/// `not-owner`, or with `no-main` while the namespace repository has no register (ADR-030,
/// decision 10). Every other failure fails the command: a list that does not fold or mixes keys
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

/// `namespace overrides`: the owner overrides of the readable repositories, each with the name
/// of its repository where the list of repositories names it.
fn overrides(args: ReadArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let mut transport = reader(&args)?;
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
    let at = &args.at;
    let mut items = Vec::new();
    let mut lines = String::new();
    for one in held.overrides() {
        let statement = one.statement();
        let id = statement.body().repository();
        let id_text = id.map(|id| id.to_string()).unwrap_or_default();
        let stemma_core::protocol::statement::Body::Override(body) = statement.body() else {
            unreachable!("the reader of the list takes owner overrides only");
        };
        let name = name_of(id);
        items.push(format!(
            "{{\"repository\":{},\"name\":{},\"number\":{},\"branch\":{},\"holder\":{},\
             \"actor\":{},\"reason\":{}}}",
            quote(&id_text),
            name.as_deref().map_or_else(|| "null".to_owned(), quote),
            one.number(),
            quote(body.branch().as_str()),
            quote(&body.holder().to_string()),
            quote(&one.actor().to_string()),
            quote(body.reason())
        ));
        lines.push_str(&format!(
            "{} #{}: {} takes {} from {}: {}\n",
            name.unwrap_or(id_text),
            one.number(),
            one.actor(),
            body.branch(),
            body.holder(),
            body.reason()
        ));
    }
    let text = if at.hub.json {
        format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"overrides\":[{}]}}\n",
            quote(at.hub.address.as_str()),
            quote(at.namespace.as_str()),
            items.join(",")
        )
    } else if lines.is_empty() {
        format!(
            "The namespace {} on {} has no owner override in a repository that this sender may \
             read\n",
            at.namespace, at.hub.address
        )
    } else {
        lines
    };
    write_out(out, &text)
}

/// `namespace show`: the state of the namespace by the fold of its statements.
fn show(args: OwnerArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let mut transport = open_namespace(&args.at)?;
    signed_in(
        &mut transport,
        &args.at.hub.address,
        &args.key.file,
        NO_NAMESPACE,
    )?;
    let view = namespace_state(&mut transport, &args.at.hub.address, &args.at.namespace)
        .map_err(|error| failure(&error, &transport, Sent::Read))?;
    write_out(out, &state_text(&args.at, &view))
}

fn state_text(at: &At, view: &NamespaceView) -> String {
    let state = view.state();
    let hub_key = view.hub_key().fingerprint().to_string();
    if at.hub.json {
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
        return format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"hub_key\":{},\"namespace\":{},\"id\":{},\
             \"names\":[{}],\"released\":[{}],\"account\":{},\"statements\":{},\
             \"private_only\":{},\"grants\":[{}],\"repositories\":[{}]}}\n",
            quote(at.hub.address.as_str()),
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
        );
    }
    let mut text = format!(
        "namespace {} ({}) on {}\n\
         signed by the hub key {hub_key}\n\
         reserved by the account {}; {}; private only: {}\n",
        state.name(),
        state.id(),
        at.hub.address,
        state.account(),
        count(
            usize::try_from(state.last()).unwrap_or(usize::MAX),
            "statement"
        ),
        if state.is_private_only() { "on" } else { "off" }
    );
    for name in state.released() {
        text.push_str(&format!("released {name}\n"));
    }
    for (account, rights) in state.grants() {
        let rights: Vec<&str> = rights.iter().map(|right| right.name()).collect();
        text.push_str(&format!("grant {account} {}\n", rights.join(" ")));
    }
    for (id, repository) in state.repositories() {
        text.push_str(&format!("repository {id}"));
        if let Some(name) = repository.name() {
            text.push_str(&format!(" {name}"));
        }
        if repository.is_deleted() {
            text.push_str(" deleted");
        }
        if let Some(reason) = repository.frozen() {
            text.push_str(&format!(" frozen: {reason}"));
        }
        text.push('\n');
        for name in repository.released() {
            text.push_str(&format!("released {name} of repository {id}\n"));
        }
    }
    text
}

/// What an act of an owner is about besides the namespace.
enum Target<'a> {
    /// The namespace, or a repository by its ID alone.
    Namespace,
    /// A repository by the name that the command was given and its ID.
    Repository(&'a Name, RepositoryId),
}

/// An act about a repository that the command names: its ID comes from the list of the
/// repositories that the sender may read.
fn repository_act(
    at: &At,
    key: &SigningKey,
    repository: &Name,
    act: impl FnOnce(RepositoryId) -> Act,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut transport = open_namespace(at)?;
    signed_in(&mut transport, &at.hub.address, &key.file, NO_NAMESPACE)?;
    let listed = namespace_repositories(&mut transport)
        .map_err(|error| failure(&error, &transport, Sent::Read))?;
    let id = listed
        .repositories()
        .iter()
        .find(|listed| listed.name() == repository)
        .map(|listed| listed.id())
        .ok_or_else(|| {
            NetworkError::refused(format!(
                "the namespace {} on {} lists no repository {repository} for this sender; no \
                 statement was sent",
                at.namespace, at.hub.address
            ))
        })?;
    act_with(
        at,
        key,
        transport,
        Target::Repository(repository, id),
        act(id),
        out,
    )
}

/// An act of an owner that names no repository by its name.
fn owner_act(at: &At, key: &SigningKey, act: Act, out: &mut dyn Write) -> Result<(), CliError> {
    let mut transport = open_namespace(at)?;
    signed_in(&mut transport, &at.hub.address, &key.file, NO_NAMESPACE)?;
    act_with(at, key, transport, Target::Namespace, act, out)
}

/// Signs `act` after the last statement of the namespace and submits it, on a transport that
/// signed in with `key`.
fn act_with(
    at: &At,
    key: &SigningKey,
    mut transport: HttpTransport,
    target: Target<'_>,
    act: Act,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let signer = SshKeygen::new(&key.file);
    let (held, _) = act_on_namespace(&mut transport, &at.hub.address, &at.namespace, act, &signer)
        .map_err(|error| failure(&error, &transport, Sent::Statement))?;
    write_out(out, &act_text(at, &target, &held))
}

fn act_text(at: &At, target: &Target<'_>, held: &HeldNamespaceStatement) -> String {
    let NamespaceBody::Act { act, .. } = held.statement().body() else {
        unreachable!("the procedure submits acts only");
    };
    let (hub, namespace) = (&at.hub.address, &at.namespace);
    if at.hub.json {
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
        return format!(
            "{{\"schema\":{JSON_SCHEMA},\"hub\":{},\"namespace\":{},\"statement\":{},\
             \"number\":{},\"repository\":{repository},\"name\":{name},\"reason\":{reason}}}\n",
            quote(hub.as_str()),
            quote(namespace.as_str()),
            quote(&held.statement().kind().to_string()),
            held.number()
        );
    }
    let repository = match target {
        Target::Repository(name, id) => format!("{namespace}/{name} ({id})"),
        Target::Namespace => act
            .repository()
            .map(|id| format!("the repository {id} of {namespace}"))
            .unwrap_or_default(),
    };
    let what = match act {
        Act::Grant { account, right } => {
            format!("Granted the right {right} in {namespace} to the account {account}")
        }
        Act::Withdrawal { account, right } => {
            format!("Withdrew the right {right} in {namespace} from the account {account}")
        }
        Act::NamespaceRename { name } => format!(
            "Renamed the namespace {namespace} to {name}; its address is now {hub}/{name}, and \
             the old name answers with the new one"
        ),
        Act::RepositoryRename { name, .. } => format!(
            "Renamed {repository} to {name}; its address is now {hub}/{namespace}/{name}, and \
             the old name answers with the new one"
        ),
        Act::Deletion { .. } => format!("Deleted {repository}"),
        Act::Restoration { .. } => format!("Restored {repository}"),
        Act::Freeze { reason, .. } => format!("Froze {repository}: {reason}"),
        Act::Lifting { .. } => format!("Lifted the freeze of {repository}"),
        Act::PrivateOnly { on } => format!(
            "Set private only in {namespace} to {}",
            if *on { "on" } else { "off" }
        ),
        Act::NameRelease {
            repository: None,
            name,
        } => format!(
            "Released the old name {name} of the namespace {namespace}; it no longer answers \
             with the new name and is free at once"
        ),
        Act::NameRelease { name, .. } => format!(
            "Released the old name {name} of {repository}; it no longer answers with the new \
             name and is free at once"
        ),
    };
    format!("{what}\nHeld by {hub} as statement {}\n", held.number())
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
