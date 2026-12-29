//! The start of a process of the agent interface: the checks that the MCP adapter runs before it
//! answers any request (ADR-035, decision 2; ADR-036, decision 8; ADR-037, decision 7; ADR-039,
//! decision 2), and the writer of the call log that the process opens with its binding.
//!
//! Every failure of a start ends the process with code 1 before a tool is offered, so no call
//! has happened, there is no envelope, and the call log has no entry. The message names the case.

use std::fmt;
use std::path::PathBuf;

use stemma_core::calls::{Binding, ProcessId};
use stemma_core::register::{Identity, Mode, ModeError};
use stemma_core::repository::{SnapshotError, TakeOverAdvice};
use stemma_core::{Actor, ActorRef};

use crate::calls::CallWriter;
use crate::network::{read_public_key, NetworkError};
use crate::{discover, Error};

/// The arguments of the start of a process of the agent interface.
#[derive(Debug, Clone)]
pub struct StartRequest {
    /// The working copy that the process is bound to: the directory that contains `.stemma`, or
    /// one below it.
    pub repository: PathBuf,
    /// The actor of every call of the process (ADR-034, decision 5).
    pub actor: Actor,
    /// The key that signs and signs in for every call of the process (ADR-035, decision 2).
    pub key: Option<PathBuf>,
    /// Whether the process offers only the tools that read (ADR-035, decision 9).
    pub read_only: bool,
}

/// A process that passed its start checks.
#[derive(Debug)]
pub struct Started {
    /// The writer of the call log, opened with the actor, the binding, and the process
    /// identifier.
    pub writer: CallWriter,
}

impl Started {
    /// What the server checked about its actor (the line `binding` of every entry).
    pub fn binding(&self) -> &Binding {
        &self.writer.origin().binding
    }

    /// The identifier of the process (the line `process` of every entry).
    pub fn process(&self) -> ProcessId {
        self.writer.origin().process
    }
}

/// Why a process of the agent interface does not start. Every case ends it with code 1.
#[derive(Debug)]
pub enum StartError {
    /// The session of the actor contains `:` or `/`, so it may be a link to a transcript
    /// (ADR-037, decision 7).
    SessionLooksLikeLink {
        /// The session as given.
        session: String,
    },
    /// The repository cannot be opened.
    Open(Box<Error>),
    /// The key file cannot be read, or holds no public key.
    Key(Box<NetworkError>),
    /// The key is a key on a hardware token, whose touch the server cannot announce (ADR-035,
    /// decision 2).
    TokenKey {
        /// The key file as given.
        key: PathBuf,
    },
    /// The actor register cannot be read.
    Register(Box<ModeError>),
    /// In an enforcing repository, the actor names no register entry with an active key
    /// (ADR-036, decision 8).
    NotRegistered {
        /// The actor.
        actor: Box<Actor>,
    },
    /// In an enforcing repository, the sponsor of the agent's actor line is not the sponsor of
    /// its entry.
    WrongSponsor {
        /// The actor.
        actor: Box<Actor>,
        /// The sponsor of the entry.
        registered: String,
    },
    /// In an enforcing repository, a server that is not read-only was started without a key.
    KeyMissing {
        /// The actor.
        actor: Box<Actor>,
    },
    /// In an enforcing repository, the key is no active key of the actor's entry.
    KeyNotActive {
        /// The actor.
        actor: Box<Actor>,
        /// The SSH fingerprint of the key.
        fingerprint: String,
    },
    /// The owner of the working copy cannot be read.
    Owner(String),
    /// Another actor owns the working copy, and the server is not read-only (ADR-039, decision 2).
    NotOwner(Box<SnapshotError>),
    /// The random source of the operating system gives no process identifier.
    Random(std::io::Error),
}

impl StartError {
    /// The exit code of the process: 1 for every case.
    #[must_use]
    pub fn code(&self) -> u8 {
        1
    }
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionLooksLikeLink { session } => write!(
                f,
                "the session `{session}` of the actor contains `:` or `/`, so it may be a link \
                 to a transcript, which every commit would publish; use an identifier such as a \
                 UUID"
            ),
            Self::Open(error) => error.fmt(f),
            Self::Key(error) => write!(f, "the key of the server: {error}"),
            Self::TokenKey { key } => write!(
                f,
                "the key {} lies on a hardware token, whose touch the server cannot announce to \
                 a person; give the server a key in a file",
                key.display()
            ),
            Self::Register(error) => write!(f, "the actor register cannot be read: {error}"),
            Self::NotRegistered { actor } => write!(
                f,
                "the repository enforces its register, and `{actor}` names no entry of it with \
                 an active key; ask a human to register the agent"
            ),
            Self::WrongSponsor { actor, registered } => write!(
                f,
                "the repository enforces its register, and the sponsor of `{actor}` is not \
                 `{registered}`, the sponsor of its entry"
            ),
            Self::KeyMissing { actor } => write!(
                f,
                "the repository enforces its register, and a server that is not read-only needs \
                 the key of `{actor}`: give it with `--key`, or start with `--read-only`"
            ),
            Self::KeyNotActive { actor, fingerprint } => write!(
                f,
                "the repository enforces its register, and the key {fingerprint} is no active \
                 key of `{actor}`"
            ),
            Self::Owner(error) => {
                write!(f, "the owner of the working copy cannot be read: {error}")
            }
            Self::NotOwner(error) => write!(
                f,
                "{error}; an agent works in a working copy of its own, which the human who sets \
                 up agents makes with `stemma worktree add`"
            ),
            Self::Random(error) => write!(
                f,
                "the operating system gives no random bytes for the process identifier: {error}"
            ),
        }
    }
}

impl std::error::Error for StartError {}

/// Runs the start checks and opens the writer of the call log (ADR-036, decision 8; ADR-037).
///
/// The checks come in this order: the session of the actor, the repository, the key (a key on a
/// hardware token is refused in any mode), the binding in an enforcing repository, and the owner
/// of the working copy unless the process is read-only. In open mode the binding is a claim; in
/// an enforcing repository it is the key, or the entry alone for a read-only server without a
/// key.
///
/// # Errors
///
/// A [`StartError`] that names the case.
pub fn start(request: &StartRequest) -> Result<Started, StartError> {
    if let ActorRef::Agent { session, .. } = request.actor.view() {
        if session.contains([':', '/']) {
            return Err(StartError::SessionLooksLikeLink {
                session: session.to_owned(),
            });
        }
    }
    let repository = discover(&request.repository)
        .map_err(|error| StartError::Open(Box::new(error)))?
        .repository;
    let key = match &request.key {
        None => None,
        Some(path) => {
            let public = read_public_key(path).map_err(|error| StartError::Key(Box::new(error)))?;
            if public.is_token_key() {
                return Err(StartError::TokenKey { key: path.clone() });
            }
            Some(public)
        }
    };
    let binding =
        match Mode::of(&repository).map_err(|error| StartError::Register(Box::new(error)))? {
            Mode::Open => Binding::Claim,
            Mode::Enforcing(register) => {
                let actor = &request.actor;
                let identity = Identity::of(actor);
                let not_registered = || StartError::NotRegistered {
                    actor: Box::new(actor.clone()),
                };
                let entry = register.entry(&identity).ok_or_else(not_registered)?;
                if !entry
                    .keys()
                    .iter()
                    .any(|held| held.state == stemma_core::register::KeyState::Active)
                {
                    return Err(not_registered());
                }
                if let ActorRef::Agent { sponsor, .. } = actor.view() {
                    let registered = entry.sponsor().map(Identity::id);
                    if registered != Some(sponsor) {
                        return Err(StartError::WrongSponsor {
                            actor: Box::new(actor.clone()),
                            registered: registered.unwrap_or("-").to_owned(),
                        });
                    }
                }
                match key {
                    None if request.read_only => Binding::Entry,
                    None => {
                        return Err(StartError::KeyMissing {
                            actor: Box::new(actor.clone()),
                        })
                    }
                    Some(key) => {
                        let fingerprint = key.fingerprint().to_string();
                        if !register.is_active_key(&identity, &key) {
                            return Err(StartError::KeyNotActive {
                                actor: Box::new(actor.clone()),
                                fingerprint,
                            });
                        }
                        Binding::key(fingerprint).map_err(|error| {
                            StartError::Key(Box::new(NetworkError::refused(format!(
                                "the fingerprint of the key: {error}"
                            ))))
                        })?
                    }
                }
            }
        };
    if !request.read_only {
        check_owner(&repository, &request.actor)?;
    }
    let process = ProcessId::random().map_err(StartError::Random)?;
    let writer = CallWriter::open(&request.repository, request.actor.clone(), binding, process)
        .map_err(|error| StartError::Open(Box::new(error)))?;
    Ok(Started { writer })
}

/// Refuses another owner of the working copy (ADR-039, decision 2). A working copy without an
/// owner starts the server, and its first snapshot records the owner.
fn check_owner(
    repository: &stemma_core::repository::Repository,
    actor: &Actor,
) -> Result<(), StartError> {
    match repository.refs().working_copy_owner() {
        Ok(Some(owner)) if &owner != actor => {
            Err(StartError::NotOwner(Box::new(SnapshotError::NotOwner {
                owner: Box::new(owner),
                actor: Box::new(actor.clone()),
                advice: TakeOverAdvice::Option,
            })))
        }
        Ok(_) => Ok(()),
        Err(error) => Err(StartError::Owner(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use stemma_core::register::{enter_enforcing, Register};
    use stemma_core::repository::{InitOptions, Repository};
    use stemma_core::signature::PublicKey;
    use stemma_core::AllowAll;

    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBukB1t3yeP7Ps3hXNr1Ih88EDc+Yj97Dh73Y2awr3E3";
    const OTHER_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEgHWll+choVbi4Hmd5cwMUyTcbn6vHN1GJQho7FMhXd";
    /// A key on a token, made by `ssh-keygen` with the software authenticator `sk-dummy`.
    const TOKEN_KEY: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29t\
                             AAAAIFm09YGZYtVgeW/T3vTXpKAbUH+xJ4DComHFmDyIvwd3AAAABHNzaDo=";

    /// A directory that is removed when the value is dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "stemma-api-agent-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// A key file with `text` beside the repository.
        fn key(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(format!("{name}.pub"));
            fs::write(&path, format!("{text}\n")).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn daniel() -> Actor {
        Actor::human("daniel").unwrap()
    }

    fn agent(session: &str) -> Actor {
        Actor::agent("claude-1", "claude-opus-5-5", session, "daniel").unwrap()
    }

    /// A repository in its own directory, `repo` below the scratch, so that the key files lie
    /// outside the working copy.
    fn repository() -> (Scratch, PathBuf) {
        let scratch = Scratch::new();
        let dir = scratch.0.join("repo");
        fs::create_dir_all(&dir).unwrap();
        Repository::init(&dir, &InitOptions::default(), &daniel(), &AllowAll).unwrap();
        (scratch, dir)
    }

    /// An enforcing repository whose register has `daniel` as its owner with [`KEY`].
    fn enforcing() -> (Scratch, PathBuf) {
        let (scratch, dir) = repository();
        let repository = Repository::open(&dir).unwrap();
        let register = Register::with_owner(
            Identity::human("daniel").unwrap(),
            PublicKey::from_openssh(KEY).unwrap(),
        )
        .unwrap();
        enter_enforcing(&repository, &register).unwrap();
        (scratch, dir)
    }

    fn request(dir: &Path, actor: Actor, key: Option<PathBuf>, read_only: bool) -> StartRequest {
        StartRequest {
            repository: dir.to_owned(),
            actor,
            key,
            read_only,
        }
    }

    #[test]
    fn a_session_with_a_colon_or_a_slash_is_refused() {
        let (_scratch, dir) = repository();
        for session in ["https:x", "a/b"] {
            let error = start(&request(&dir, agent(session), None, true)).unwrap_err();
            assert!(
                matches!(error, StartError::SessionLooksLikeLink { .. }),
                "{error}"
            );
            assert_eq!(error.code(), 1);
            assert!(
                error.to_string().contains("link to a transcript"),
                "{error}"
            );
        }
        assert!(start(&request(&dir, agent("0d6f3c8e"), None, true)).is_ok());
    }

    #[test]
    fn a_key_on_a_hardware_token_is_refused_in_every_mode() {
        let (scratch, dir) = repository();
        let token = scratch.key("token", TOKEN_KEY);
        let error = start(&request(&dir, daniel(), Some(token), true)).unwrap_err();
        assert!(matches!(error, StartError::TokenKey { .. }), "{error}");
        assert!(error.to_string().contains("hardware token"), "{error}");
    }

    #[test]
    fn open_mode_binds_a_claim() {
        let (_scratch, dir) = repository();
        let started = start(&request(&dir, daniel(), None, false)).unwrap();
        assert_eq!(started.binding(), &Binding::Claim);
    }

    #[test]
    fn an_enforcing_repository_binds_the_key_of_the_entry() {
        let (scratch, dir) = enforcing();
        let key = scratch.key("daniel", KEY);
        let started = start(&request(&dir, daniel(), Some(key), false)).unwrap();
        let fingerprint = PublicKey::from_openssh(KEY)
            .unwrap()
            .fingerprint()
            .to_string();
        assert_eq!(started.binding(), &Binding::Key(fingerprint));
    }

    #[test]
    fn an_enforcing_repository_refuses_an_actor_without_an_entry() {
        let (scratch, dir) = enforcing();
        let key = scratch.key("eve", OTHER_KEY);
        let eve = Actor::human("eve").unwrap();
        let error = start(&request(&dir, eve, Some(key), false)).unwrap_err();
        assert!(matches!(error, StartError::NotRegistered { .. }), "{error}");
        assert!(error.to_string().contains("names no entry"), "{error}");
    }

    #[test]
    fn an_enforcing_repository_refuses_a_key_that_is_not_active_for_the_entry() {
        let (scratch, dir) = enforcing();
        let key = scratch.key("other", OTHER_KEY);
        let error = start(&request(&dir, daniel(), Some(key), false)).unwrap_err();
        assert!(matches!(error, StartError::KeyNotActive { .. }), "{error}");
    }

    #[test]
    fn an_enforcing_repository_needs_a_key_unless_read_only() {
        let (_scratch, dir) = enforcing();
        let error = start(&request(&dir, daniel(), None, false)).unwrap_err();
        assert!(matches!(error, StartError::KeyMissing { .. }), "{error}");
        assert!(error.to_string().contains("--read-only"), "{error}");
        let started = start(&request(&dir, daniel(), None, true)).unwrap();
        assert_eq!(started.binding(), &Binding::Entry);
    }

    #[test]
    fn another_owner_of_the_working_copy_is_refused_unless_read_only() {
        let (_scratch, dir) = repository();
        fs::write(dir.join("a.txt"), "a\n").unwrap();
        Repository::open(&dir)
            .unwrap()
            .track(&["a.txt".to_owned()], &daniel(), &AllowAll)
            .unwrap();
        let error = start(&request(&dir, agent("s1"), None, false)).unwrap_err();
        assert!(matches!(error, StartError::NotOwner(_)), "{error}");
        let message = error.to_string();
        assert!(
            message.contains("belongs to `human daniel`")
                && message.contains("stemma worktree add"),
            "{message}"
        );
        assert!(start(&request(&dir, agent("s1"), None, true)).is_ok());
        // The owner itself starts.
        assert!(start(&request(&dir, daniel(), None, false)).is_ok());
    }

    #[test]
    fn every_start_draws_a_new_process_identifier() {
        let (_scratch, dir) = repository();
        let first = start(&request(&dir, daniel(), None, true)).unwrap();
        let second = start(&request(&dir, daniel(), None, true)).unwrap();
        assert_ne!(first.process(), second.process());
    }
}
