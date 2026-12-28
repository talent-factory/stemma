//! `namespace`: the commands above a repository (ADR-027, ADR-030, STEMMA-322). An account
//! reserves a namespace and creates repositories in it; an owner of the namespace grants and
//! withdraws rights, renames, deletes, restores, and freezes repositories, renames the namespace,
//! releases an old name, and sets "private only"; a reader lists the repositories and the owner
//! overrides.
//!
//! The operations are in `stemma_api::namespace`, which wires the HTTP client of `stemma-remote`
//! to the procedures of the core (`transport::reserve_namespace`, `transport::act_on_namespace`,
//! and the others); this module reads the arguments and writes the result. A command needs no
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
use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use stemma_api as api;
use stemma_core::policy;
use stemma_core::protocol::namespace::{is_reason, Act, Name, NamespaceProblem, Right, Visibility};
use stemma_core::protocol::record::HubAddress;
use stemma_core::protocol::RepositoryId;
use stemma_core::register;
use stemma_core::remote::CaFile;
use stemma_core::transport::NamespaceView;

use super::network::{count, parse_ca_file};
use super::statements::write_out;
use super::CliError;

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

impl HubArgs {
    /// The hub of the request.
    fn hub(&self) -> api::namespace::Hub {
        api::namespace::Hub {
            address: self.address.clone(),
            ca_file: self.ca_file.clone(),
        }
    }
}

impl At {
    /// The hub and the namespace of the request.
    fn at(&self) -> api::namespace::At {
        api::namespace::At {
            hub: self.hub.hub(),
            namespace: self.namespace.clone(),
        }
    }
}

/// Runs a command of a namespace.
pub(super) fn namespace(command: NamespaceCommand, out: &mut dyn Write) -> Result<(), CliError> {
    use api::namespace::{ActTarget, RepositoryAct};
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
            act_on(&args.at, &args.key, ActTarget::Namespace(act), out)
        }
        NamespaceCommand::Withdraw(args) => {
            let act = Act::Withdrawal {
                account: args.account,
                right: args.right.into(),
            };
            act_on(&args.at, &args.key, ActTarget::Namespace(act), out)
        }
        NamespaceCommand::Rename(args) => {
            let act = Act::NamespaceRename { name: args.name };
            act_on(&args.at, &args.key, ActTarget::Namespace(act), out)
        }
        NamespaceCommand::RenameRepository(args) => {
            let act = RepositoryAct::Rename { name: args.name };
            let target = ActTarget::Repository(args.repository, act);
            act_on(&args.at, &args.key, target, out)
        }
        NamespaceCommand::Delete(args) => {
            let target = ActTarget::Repository(args.repository, RepositoryAct::Delete);
            act_on(&args.at, &args.key, target, out)
        }
        NamespaceCommand::Restore(args) => {
            let act = Act::Restoration {
                repository: args.id,
            };
            act_on(&args.at, &args.key, ActTarget::Namespace(act), out)
        }
        NamespaceCommand::Freeze(args) => {
            let act = RepositoryAct::Freeze {
                reason: args.reason,
            };
            let target = ActTarget::Repository(args.repository, act);
            act_on(&args.at, &args.key, target, out)
        }
        NamespaceCommand::Unfreeze(args) => {
            let target = ActTarget::Repository(args.repository, RepositoryAct::Unfreeze);
            act_on(&args.at, &args.key, target, out)
        }
        NamespaceCommand::PrivateOnly(args) => {
            let act = Act::PrivateOnly {
                on: matches!(args.setting, Setting::On),
            };
            act_on(&args.at, &args.key, ActTarget::Namespace(act), out)
        }
        NamespaceCommand::Release(args) => {
            let name = args.name;
            let target = match args.repository {
                None => ActTarget::Namespace(Act::NameRelease {
                    repository: None,
                    name,
                }),
                Some(current) => ActTarget::Repository(current, RepositoryAct::Release { name }),
            };
            act_on(&args.at, &args.key, target, out)
        }
    }
}

// The commands.

/// `namespace reserve`: the operation is [`api::namespace::reserve`].
fn reserve(args: ReserveArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let reserved = api::namespace::reserve(&api::namespace::ReserveRequest {
        hub: args.hub.hub(),
        name: args.name,
        account: args.account,
        key: args.key.file,
    })?;
    let hub = &reserved.hub;
    let text = if args.hub.json {
        reserved.json()
    } else {
        format!(
            "Reserved the namespace {} ({}) on {hub} for the account {}\n\
             Push its namespace repository to {hub}/{}/namespace to found it.\n\
             The commit of the first push holds:\n\
             \x20 {:<24}  the register, with the key of the reservation as an owner\n\
             \x20 {:<24}  the policy of the namespace repository\n\
             \x20 {:<24}  the namespace policy, in the format `stemma-policy 2` if it holds \
             `demand-namespace-owners`\n\
             The hub refuses a first push without one of them.\n",
            reserved.name,
            reserved.held.namespace(),
            reserved.account,
            reserved.name,
            register::FILE,
            policy::FILE_NAME,
            policy::NAMESPACE_FILE_NAME,
        )
    };
    write_out(out, &text)
}

/// `namespace create`: the operation is [`api::namespace::create`].
fn create(args: CreateArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let created = api::namespace::create(&api::namespace::CreateRequest {
        at: args.at.at(),
        repository: args.repository,
        public: args.public,
        key: args.key.file,
    })?;
    let text = if args.at.hub.json {
        created.json()
    } else {
        let (hub, namespace) = (&created.at.hub.address, &created.at.namespace);
        format!(
            "Created the {} repository {namespace}/{} ({})\n\
             Its address is {hub}/{namespace}/{}; add it with `stemma remote add`.\n",
            created.visibility, created.repository, created.id, created.repository
        )
    };
    write_out(out, &text)
}

/// The request of a command that reads a namespace.
fn read_request(args: &ReadArgs) -> api::namespace::ReadRequest {
    api::namespace::ReadRequest {
        at: args.at.at(),
        key: args.key.clone(),
    }
}

/// `namespace list`: the operation is [`api::namespace::list`].
fn list(args: ReadArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let listed = api::namespace::list(&read_request(&args))?;
    let at = &args.at;
    let text = if at.hub.json {
        listed.json()
    } else if listed.listed.repositories().is_empty() {
        format!(
            "The namespace {} on {} has no repository that this sender may read\n",
            at.namespace, at.hub.address
        )
    } else {
        let private_only = listed.reading.setting();
        let mut text = String::new();
        for repository in listed.listed.repositories() {
            text.push_str(&format!(
                "{} {} {}",
                repository.name(),
                repository.id(),
                repository.visibility()
            ));
            if repository.visibility() == Visibility::Public && private_only == Some(true) {
                text.push_str(" (acts as private: private only)");
            }
            if let Some(reason) = repository.frozen() {
                text.push_str(&format!(" frozen: {}", api::mask_controls(reason.as_str())));
            }
            text.push('\n');
        }
        if listed.reading == api::namespace::PrivateOnly::Refused {
            text.push_str(
                "private only: unknown; only owners read the statements of the namespace\n",
            );
        }
        text
    };
    write_out(out, &text)
}

/// `namespace overrides`: the operation is [`api::namespace::overrides`].
fn overrides(args: ReadArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let held = api::namespace::overrides(&read_request(&args))?;
    let at = &args.at;
    let text = if at.hub.json {
        held.json()
    } else if held.overrides.is_empty() {
        format!(
            "The namespace {} on {} has no owner override in a repository that this sender may \
             read\n",
            at.namespace, at.hub.address
        )
    } else {
        held.overrides.iter().map(override_line).collect()
    };
    write_out(out, &text)
}

/// One line of `namespace overrides`. Every text in it comes from the hub, so each is passed
/// through [`api::mask_controls`]: a control character or a bidi override in a reason must not
/// steer the terminal of the reader.
fn override_line(one: &api::namespace::HeldOverride) -> String {
    let mask = api::mask_controls;
    format!(
        "{} #{}: {} takes {} from {}: {}\n",
        mask(one.name.as_deref().unwrap_or(&one.repository)),
        one.number,
        mask(&one.actor),
        mask(&one.branch),
        mask(&one.holder),
        mask(&one.reason)
    )
}

/// `namespace show`: the operation is [`api::namespace::show`].
fn show(args: OwnerArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let shown = api::namespace::show(&api::namespace::ShowRequest {
        at: args.at.at(),
        key: args.key.file,
    })?;
    let text = if args.at.hub.json {
        shown.json()
    } else {
        state_text(&args.at, &shown.view)
    };
    write_out(out, &text)
}

fn state_text(at: &At, view: &NamespaceView) -> String {
    let state = view.state();
    let hub_key = view.hub_key().fingerprint().to_string();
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
            text.push_str(&format!(" frozen: {}", api::mask_controls(reason)));
        }
        text.push('\n');
        for name in repository.released() {
            text.push_str(&format!("released {name} of repository {id}\n"));
        }
    }
    text
}

/// An act of an owner: the operation is [`api::namespace::act`].
fn act_on(
    at: &At,
    key: &SigningKey,
    target: api::namespace::ActTarget,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let acted = api::namespace::act(&api::namespace::ActRequest {
        at: at.at(),
        key: key.file.clone(),
        target,
    })?;
    let text = if at.hub.json {
        acted.json()
    } else {
        act_text(at, &acted)
    };
    write_out(out, &text)
}

fn act_text(at: &At, acted: &api::namespace::Acted) -> String {
    let act = acted.act();
    let (hub, namespace) = (&at.hub.address, &at.namespace);
    let repository = match &acted.repository {
        Some((name, id)) => format!("{namespace}/{name} ({id})"),
        None => act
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
        Act::Freeze { reason, .. } => format!(
            "Froze {repository}: {}",
            api::mask_controls(&reason.to_string())
        ),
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
    format!(
        "{what}\nHeld by {hub} as statement {}\n",
        acted.held().number()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reason that the hub holds may carry a bidi override; the line shows it as an escape, so
    /// that the rest of the line reads as it is stored.
    #[test]
    fn an_override_line_masks_the_text_of_the_hub() {
        let one = api::namespace::HeldOverride {
            repository: "r1".to_owned(),
            name: Some("app\u{202e}".to_owned()),
            number: 7,
            branch: "main".to_owned(),
            holder: "agent a\u{2066}".to_owned(),
            actor: "human daniel".to_owned(),
            reason: "fix\u{202e}txt.exe\u{1b}[2J".to_owned(),
        };
        assert_eq!(
            override_line(&one),
            "app\\u{202e} #7: human daniel takes main from agent a\\u{2066}: \
             fix\\u{202e}txt.exe\\u{1b}[2J\n"
        );
    }
}
