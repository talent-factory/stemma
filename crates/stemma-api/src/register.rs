//! `init`, `enforce`, and `register`: makes a repository, takes one into the enforcing mode, and
//! changes the actor register in the working copy (ADR-002, ADR-019). A change of the register is
//! a change of a file of level 3: it counts once a human owner has approved the commit that holds
//! it. A key file is the public key of OpenSSH (a `.pub` file).

use std::fs;
use std::io::Write;
use std::path::{self, Path, PathBuf};

use stemma_core::object::METADATA_DIR;
use stemma_core::refs::BranchName;
use stemma_core::register::{self, Bound, Identity, IdentityKind, Mode, Register, Role};
use stemma_core::repository::{InitError, InitOptions, Repository};
use stemma_core::signature::{self, PayloadKind, PublicKey, Signature, SshKeygen};
use stemma_core::{Actor, AllowAll};

use crate::{open, Error};

/// The arguments of `init`.
#[derive(Debug, Clone)]
pub struct InitRequest {
    /// The directory of the new repository.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// The name of the first branch.
    pub initial_branch: BranchName,
    /// The key file that makes the actor, a human, the owner of the register of an enforcing
    /// repository; without it the repository is open.
    pub owner_key: Option<PathBuf>,
}

/// A repository that `init` made.
#[derive(Debug)]
pub struct Initialized {
    /// The metadata directory, as an absolute path, so that a script can use it after it changes
    /// its working directory.
    pub created: PathBuf,
    /// The repository is complete, but a directory could not be flushed
    /// ([`InitError::NotDurable`]): the caller announces it as made and ends with its code, 3.
    pub late: Option<InitError>,
    /// Whether the repository is enforcing, with the actor as its owner.
    pub enforcing: bool,
}

/// The arguments of `enforce`.
#[derive(Debug, Clone)]
pub struct EnforceRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it, a human who becomes the owner.
    pub actor: Actor,
    /// The key file of the owner.
    pub owner_key: PathBuf,
}

/// What `register add-key`, `retire`, and `revoke` do with the key of an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// Adds the key.
    Add,
    /// Retires the key: it signs nothing new from the bound on, and what it signed counts.
    Retire,
    /// Revokes the key, and every key of the agents that the identity sponsors.
    Revoke,
}

/// The arguments of `register add-key`, `retire`, and `revoke`.
#[derive(Debug, Clone)]
pub struct KeyRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it.
    pub actor: Actor,
    /// What is done with the key.
    pub action: KeyAction,
    /// The key file.
    pub key_file: PathBuf,
    /// The identity whose entry changes, as text; by default that of the actor.
    pub identity: Option<String>,
}

/// A key that was added, retired, or revoked.
#[derive(Debug, Clone)]
pub struct KeyChanged {
    /// The identity whose entry changed.
    pub identity: Identity,
    /// The number of the next entry of the log, from which on a retired or revoked key counts no
    /// longer.
    pub from: u64,
    /// The agents whose keys a revocation of their sponsor revoked as well.
    pub cascaded: Vec<Identity>,
}

/// The arguments of `register add-agent`.
#[derive(Debug, Clone)]
pub struct AddAgentRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it, an owner.
    pub actor: Actor,
    /// The key file of the agent.
    pub key_file: PathBuf,
    /// The identifier of the agent, without the kind.
    pub agent: String,
    /// The identifier of its sponsor, a human, without the kind.
    pub sponsor: String,
    /// The role, `member`.
    pub role: String,
    /// The file of the co-signature of the sponsor.
    pub cosign: PathBuf,
}

/// The arguments of `register add-human`.
#[derive(Debug, Clone)]
pub struct AddHumanRequest {
    /// A directory of the repository: the one that contains `.stemma`, or one below it.
    pub repository: PathBuf,
    /// Who runs it, an owner.
    pub actor: Actor,
    /// The key file of the human.
    pub key_file: PathBuf,
    /// The identifier of the human, without the kind.
    pub human: String,
    /// The role, `member` or `owner`.
    pub role: String,
}

/// The arguments of `register cosign`.
#[derive(Debug, Clone)]
pub struct CosignRequest {
    /// Who runs it, the sponsor, a human.
    pub actor: Actor,
    /// The private key file of the sponsor, which `ssh-keygen` signs with.
    pub key_file: PathBuf,
    /// The identifier of the agent, without the kind.
    pub agent: String,
    /// The role of the agent, `member`.
    pub role: String,
}

/// Makes the repository. The key is read before anything is made, so that a wrong file leaves no
/// repository; with a key, the register with the actor as the owner is written to the working
/// copy and the marker is set.
///
/// # Errors
///
/// [`Error::Register`] for the key file, [`Error::Init`] if the core refused or could not make the
/// repository, and [`Error::RegisterNotWritten`] (code 3) if the repository was made and its
/// register could not be written.
pub fn init(request: &InitRequest) -> Result<Initialized, Error> {
    let owner = request
        .owner_key
        .as_deref()
        .map(|path| owner_register(&request.actor, path))
        .transpose()?;
    let options = InitOptions::new(request.initial_branch.clone());
    let created = absolute(&request.repository.join(METADATA_DIR));
    // A repository that is complete but not durable is a result, so that a script can find it.
    let late = match Repository::init(&request.repository, &options, &request.actor, &AllowAll) {
        Ok(_) => None,
        Err(error @ InitError::NotDurable { .. }) => Some(error),
        Err(error) => return Err(Error::Init(error)),
    };
    if let Some(register) = owner {
        let written = Repository::open(&request.repository)
            .map_err(|error| error.to_string())
            .and_then(|repository| {
                register::enter_enforcing(&repository, &register).map_err(|e| e.to_string())
            });
        if let Err(reason) = written {
            return Err(Error::RegisterNotWritten(format!(
                "the repository was created in {}, but its actor register could not be written \
                 ({reason}); do not run `init` again",
                created.display()
            )));
        }
    }
    Ok(Initialized {
        created,
        late,
        enforcing: request.owner_key.is_some(),
    })
}

/// The path as an absolute one. If the working directory cannot be read, the path as given is
/// still a correct answer.
fn absolute(path: &Path) -> PathBuf {
    path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The step from the open to the enforcing mode for a repository that exists. It does what
/// `init` with a key does for a new one: the register file with the actor as the owner is written
/// to the working copy, the marker is set, and the file goes into the next commit. A repository
/// that is enforcing already, or whose working copy has a register file already, is left as it
/// is. There is no way back.
///
/// # Errors
///
/// [`Error::Register`] for the key file and a refusal, [`Error::Open`], [`Error::RegisterDamaged`]
/// for a mode that cannot be read, and [`Error::RegisterNotWritten`] (code 3) if the register
/// could not be written completely.
pub fn enforce(request: &EnforceRequest) -> Result<(), Error> {
    // The key is read before anything is changed, so that a wrong file leaves the repository open.
    let register = owner_register(&request.actor, &request.owner_key)?;
    let repository = open(&request.repository)?;
    match Mode::of(&repository) {
        Ok(Mode::Open) => {}
        Ok(Mode::Enforcing(_)) => {
            return Err(Error::Register(
                "the repository is enforcing already; `register` changes its actor register"
                    .to_owned(),
            ))
        }
        Err(error) => return Err(Error::RegisterDamaged(error.to_string())),
    }
    let path = repository.path().join(register::FILE);
    // The directory of the register must not be a link: the write would reach a file outside the
    // repository.
    if let Some(parent) = path.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if !meta.is_dir() {
                return Err(Error::Register(format!(
                    "{} exists in the working copy and is not a directory; move it away first",
                    parent.display()
                )));
            }
        }
    }
    if fs::symlink_metadata(&path).is_ok() {
        return Err(Error::Register(format!(
            "{} exists in the working copy already; the repository is open, so move it away \
             first",
            register::FILE
        )));
    }
    register::enter_enforcing(&repository, &register).map_err(|error| {
        Error::RegisterNotWritten(format!(
            "the actor register could not be written completely ({error}); the marker {} in the \
             metadata directory may be set without a complete {}, which makes the repository \
             damaged and not open. Check both before any further step; do not run `enforce` \
             again",
            register::MARKER,
            register::FILE
        ))
    })
}

/// The register that `init` and `enforce` make: the actor, a human, owns it with the key of the
/// file.
fn owner_register(actor: &Actor, path: &Path) -> Result<Register, Error> {
    let key = read_public_key(path)?;
    Register::with_owner(Identity::of(actor), key)
        .map_err(|error| Error::Register(format!("--owner-key: {error}")))
}

/// The public key of a key file of OpenSSH.
///
/// # Errors
///
/// [`Error::Register`] if the file cannot be read or holds no public key.
pub fn read_public_key(path: &Path) -> Result<PublicKey, Error> {
    let text = fs::read_to_string(path).map_err(|error| {
        Error::Register(format!(
            "cannot read the key file {}: {error}",
            path.display()
        ))
    })?;
    PublicKey::from_openssh(&text)
        .map_err(|error| Error::Register(format!("the key file {}: {error}", path.display())))
}

/// Adds, retires, or revokes a key in the register file of the working copy. Whether the actor
/// may change the entry is decided from the actor claim: the owner changes any entry, anyone else
/// only their own. A log entry that the key signed counts if its number is below the number that
/// the next entry of the log will have, so a revocation never voids a record that is already in
/// the log by mistake, and never lets a later one pass.
///
/// # Errors
///
/// [`Error::Open`], [`Error::Register`] for the key file, the identity, and a refusal,
/// [`Error::RegisterDamaged`] for a register that cannot be read, [`Error::OpLog`], and
/// [`Error::LogId`].
pub fn change_key(request: &KeyRequest) -> Result<KeyChanged, Error> {
    let actor = &request.actor;
    let repository = open(&request.repository)?;
    let key = read_public_key(&request.key_file)?;
    let identity = match &request.identity {
        Some(text) => text
            .parse::<Identity>()
            .map_err(|error| Error::Register(format!("--identity {text:?}: {error}")))?,
        None => Identity::of(actor),
    };
    let (path, mut register) = load_register(&repository)?;
    if identity != Identity::of(actor) && !register.is_owner(actor) {
        return Err(Error::Register(format!(
            "{actor} is not an owner, so it changes only its own entry, not the entry of {identity}"
        )));
    }
    let from = repository
        .oplog()
        .entries()
        .map_err(Error::OpLog)?
        .last()
        .map_or(1, |entry| entry.number() + 1);
    // The number counts in this log only, so the bound names its ID (ADR-026); in every
    // other clone the bound is the `fetch` entry that brings the register commit.
    let bound = match request.action {
        KeyAction::Add => Bound::from(from),
        _ => Bound::in_log(from, repository.log_id().map_err(Error::LogId)?),
    };
    let mut cascaded = Vec::new();
    let changed = match request.action {
        KeyAction::Add => register.add_key(&identity, key),
        KeyAction::Retire => register.retire(&identity, &key, bound),
        KeyAction::Revoke => register.revoke(&identity, &key, bound).map(|agents| {
            cascaded = agents;
        }),
    };
    changed.map_err(|error| Error::Register(error.to_string()))?;
    write_register(&path, &register)?;
    Ok(KeyChanged {
        identity,
        from,
        cascaded,
    })
}

/// Adds the entry of an agent to the register file of the working copy. Only an owner does it.
/// The co-signature of the sponsor is checked here and again whenever the register is read.
/// The answer is the agent and its sponsor.
///
/// # Errors
///
/// [`Error::Open`], [`Error::Register`] for the files, the identifiers, the role, and a refusal,
/// and [`Error::RegisterDamaged`] for a register that cannot be read.
pub fn add_agent(request: &AddAgentRequest) -> Result<(Identity, Identity), Error> {
    let repository = open(&request.repository)?;
    let key = read_public_key(&request.key_file)?;
    let agent = parse_identifier("agent", &request.agent, "--agent")?;
    let sponsor = parse_identifier("human", &request.sponsor, "--sponsor")?;
    let role = agent_role(&request.role)?;
    let text = fs::read_to_string(&request.cosign).map_err(|error| {
        Error::Register(format!(
            "cannot read the signature file {}: {error}",
            request.cosign.display()
        ))
    })?;
    let cosign = Signature::from_armored(&text).map_err(|error| {
        Error::Register(format!(
            "the signature file {}: {error}",
            request.cosign.display()
        ))
    })?;
    let (path, mut register) = load_register(&repository)?;
    if !register.is_owner(&request.actor) {
        return Err(Error::Register(format!(
            "{} is not an owner, so it does not add an agent",
            request.actor
        )));
    }
    register
        .add_agent(agent.clone(), role, sponsor.clone(), key, cosign)
        .map_err(|error| Error::Register(error.to_string()))?;
    write_register(&path, &register)?;
    Ok((agent, sponsor))
}

/// Adds the entry of a further human to the register file of the working copy. Only an owner does
/// it. The new human signs nothing; the key file names the key that will speak for them. The
/// answer is the human and the role.
///
/// # Errors
///
/// [`Error::Open`], [`Error::Register`] for the key file, the identifier, the role, and a refusal,
/// and [`Error::RegisterDamaged`] for a register that cannot be read.
pub fn add_human(request: &AddHumanRequest) -> Result<(Identity, Role), Error> {
    let repository = open(&request.repository)?;
    let key = read_public_key(&request.key_file)?;
    let human = parse_identifier("human", &request.human, "--human")?;
    let role = match request.role.as_str() {
        "member" => Role::Member,
        "owner" => Role::Owner,
        text => {
            return Err(Error::Register(format!(
                "--role {text:?}: expected `member` or `owner`"
            )))
        }
    };
    let (path, mut register) = load_register(&repository)?;
    if !register.is_owner(&request.actor) {
        return Err(Error::Register(format!(
            "{} is not an owner, so it does not add a human",
            request.actor
        )));
    }
    register
        .add_human(human.clone(), role, key)
        .map_err(|error| Error::Register(error.to_string()))?;
    write_register(&path, &register)?;
    Ok((human, role))
}

/// The sponsor signs the entry of an agent. Nothing is written; the caller hands the signature on
/// to the owner who adds the agent.
///
/// # Errors
///
/// [`Error::Register`] for an actor that is no human, the identifier, the role, and a signature
/// that cannot be made.
pub fn cosign(request: &CosignRequest) -> Result<Signature, Error> {
    let sponsor = Identity::of(&request.actor);
    if sponsor.kind() != IdentityKind::Human {
        return Err(Error::Register(
            "the sponsor of an agent is a human; an agent cannot co-sign".to_owned(),
        ));
    }
    let agent = parse_identifier("agent", &request.agent, "--agent")?;
    let role = agent_role(&request.role)?;
    signature::sign(
        &SshKeygen::new(&request.key_file),
        PayloadKind::Sponsorship,
        &register::sponsorship_payload(&agent, role, &sponsor),
    )
    .map_err(|error| Error::Register(format!("cannot sign: {error}")))
}

/// The identity of a flag that takes the bare identifier, without the kind in front of it.
fn parse_identifier(kind: &str, id: &str, flag: &str) -> Result<Identity, Error> {
    format!("{kind} {id}").parse::<Identity>().map_err(|_| {
        Error::Register(format!(
            "{flag} {id:?}: expected an identifier of visible ASCII without a space"
        ))
    })
}

fn agent_role(text: &str) -> Result<Role, Error> {
    match text {
        "member" => Ok(Role::Member),
        "owner" => Err(Error::Register("an agent cannot be an owner".to_owned())),
        _ => Err(Error::Register(format!(
            "--role {text:?}: expected `member`"
        ))),
    }
}

/// Opens the register file of an enforcing repository for a change: the path of the file, and the
/// register that it holds.
fn load_register(repository: &Repository) -> Result<(PathBuf, Register), Error> {
    let path = repository.path().join(register::FILE);
    // The same rule as `op verify`: the marker or a register in the base commit makes the
    // repository enforcing.
    let mode = Mode::of(repository).map_err(|error| Error::RegisterDamaged(error.to_string()))?;
    if mode == Mode::Open {
        return Err(Error::Register(
            "the repository is open and has no actor register; `init --owner-key` starts an \
             enforcing repository, and `enforce --owner-key` takes an existing one there"
                .to_owned(),
        ));
    }
    // The file and its directory must be what they are: a link would let the write reach a file
    // outside the repository.
    for part in [path.parent().unwrap_or(&path), path.as_path()] {
        let regular = fs::symlink_metadata(part)
            .map(|meta| !meta.file_type().is_symlink())
            .unwrap_or(false);
        if !regular {
            return Err(Error::RegisterDamaged(format!(
                "{} is missing or is a link; the register is a regular file",
                part.display()
            )));
        }
    }
    // The repository is enforcing, so a register file that cannot be read is damage.
    let bytes = fs::read(&path).map_err(|error| {
        Error::RegisterDamaged(format!("cannot read {}: {error}", path.display()))
    })?;
    let register =
        Register::parse(&bytes).map_err(|error| Error::RegisterDamaged(error.to_string()))?;
    Ok((path, register))
}

/// Replaces the register file with the register, through a temporary file of the same directory.
fn write_register(path: &Path, register: &Register) -> Result<(), Error> {
    // A register that the reader would refuse is never written: the repository could not be used.
    if let Err(error) = Register::parse(register.encode().as_bytes()) {
        return Err(Error::Register(format!(
            "the change would make a register that cannot be read: {error}"
        )));
    }
    let temporary = path.with_extension("tmp");
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(register.encode().as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(Error::Register(format!(
            "cannot write {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_in_the_result_is_absolute() {
        assert!(absolute(Path::new("a/b")).is_absolute());
        // `/a/b` has no drive on Windows and would be completed, so the path comes from the system.
        let given = std::env::temp_dir().join("a").join("b");
        assert_eq!(absolute(&given), given);
    }
}
