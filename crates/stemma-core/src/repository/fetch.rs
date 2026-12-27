//! The fetch and the clone of a clone (ADR-008, ADR-023, STEMMA-295): the client side of the
//! transfer, through a [`Transport`].
//!
//! A fetch is the list of references and one round with `want` and `have` (ADR-023):
//!
//! 1. The authorizer is asked for `fetch` with the target `remote <name>`.
//! 2. The list of references is read. Its repository ID must be the one that the configuration
//!    of the remote holds: another ID means that another repository lies under the same address,
//!    and nothing moves ([`FetchError::OtherRepository`]).
//! 3. The receiving side begins ([`Repository::begin_fetch`]): the journal `fetch-pending` is
//!    opened, and the commits that an interrupted fetch recorded in it count as `have` if they
//!    still hold.
//! 4. The request wants every listed commit that is no `have` commit, and has the `have`
//!    commits. A list whose commits are all known needs no request.
//! 5. The stream is stored and checked commit by commit, and then every listed commit is checked
//!    for connectivity. No remote reference moves before that check has passed.
//! 6. Under the lock of the references, one entry of the operation `fetch` is written with every
//!    remote reference of the remote that moves, is created, or is removed (old and new state,
//!    commit and record entry), and then they move. A remote reference that the list no longer
//!    names is removed, because the list is whole (ADR-008); `op restore` of the entry brings it
//!    back. A purge that wrote its entry since the fetch began may have removed an object that
//!    the check of step 5 saw, and so may the abort of a purge that had stopped before the fetch
//!    began, so the check is made once more under the lock in both cases. A purge that starts,
//!    stops, and is aborted while the fetch receives leaves no trace; its abort removes only
//!    objects that it wrote itself, which the stream would have to bring with the same content.
//! 7. The journal is removed.
//!
//! In step 6, before the remote references move, the namespace policy that the list names is kept
//! in `namespaces/<remote>`, or the kept one is removed if the list names none (ADR-027,
//! [`Repository::kept_namespace`]); the gate by policy evaluates it beside the policy of `main`
//! (a gate at a fixed level reads neither).
//!
//! Between steps 5 and 6 the fetch reads the statements of the hub (ADR-025, STEMMA-325): the
//! held statements and the record from number 1 on. Every held statement must name the
//! repository of the remote and carry the signature of the key of the hub at its time, and the
//! record must hold its chains and the signatures of the keys of the hub; a part of an entry at
//! the end of an answer is damage. Nothing moves otherwise. The selection
//! ([`selection_of_fetch`](super::accept::selection_of_fetch), the variant of
//! [`statements_of_open_pulls`](crate::repository::statements_of_open_pulls) that reports a
//! failure of the store) gives the statements of the open pull requests and every closing.
//! Under the lock of step 6 those that no entry names yet go into the set, and so do those whose
//! file is missing or damaged; the entry `fetch` names the new ones after its remote references,
//! with the merges of the record that end a pull request which the clone holds open (ADR-011,
//! "The statements of the entry `fetch`").
//!
//! The fetch recognizes a purge of `main` on the hub (STEMMA-386, ADR-025): an entry of the
//! record that moved `main` with a held purge statement as its evidence. Under the lock it names,
//! in the line `purge` of its entry (ADR-011), every such purge that lies after the record entry
//! of the remote reference `main` before the fetch and not after the one of the list, with the
//! old and the new tip and the owner, and reports it with the reason ([`Fetched::purges`]). So a
//! later fetch knows from the remote reference that the purge was recorded, and never names the
//! old tip again; a new clone, which had no remote reference, names none. The selection reads
//! the store of the clone with what the listed references reach as the references of the hub
//! ([`selection_of_fetch`](super::accept::selection_of_fetch)): a commit that the clone lacks
//! and that no listed reference reaches counts as removed, so a clone that purged itself, or
//! never held the old tip, does not get the void statements back. The selection judges the void
//! statements once and takes the merges of the record from the same judgement (STEMMA-400). A
//! failure of the store in that judgement fails the fetch before anything moves (STEMMA-405),
//! as a failure of the walk of what the listed references reach does.
//!
//! A fetch that stops before step 6 leaves the journal, and the next fetch resumes from it. A
//! fetch whose remote references have their values already, and that receives no statement, no
//! merge, and no purge, writes no entry.
//!
//! A clone is the same fetch without `have` into a new repository: it reads the list, makes the
//! repository with [`Repository::init`], writes the configuration of the remote with the address
//! and the repository ID of the list, and fetches with the list that it read, so it costs the
//! same two requests. It pins the key of the hub that the list names before it makes anything
//! (ADR-026), a fetch refuses a list whose key is not the pinned one, and a
//! sign-in, where the remote needs one, is made by the caller on the transport before
//! ([`transport::sign_in`](crate::transport::sign_in)). A clone creates no local branch: which
//! local branch follows which remote reference belongs to the command surface (ADR-008).
//!
//! The level of this code is 2 by ADR-004 (network, references, and the operation log); the
//! command asks the authorizer for `fetch` at run time, as `restore` asks for `restore`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::accept::{cuts, reached_from_all, selection_of_fetch, ReceivedError};
use super::submit::{signed_by_hub, MAX_HELD_LIST};
use super::{now, InitError, InitOptions, KeepNamespaceError, Repository, UpdateError};
use crate::object::CommitId;
use crate::oplog::{
    Change, Entry, Moved, OpLogError, OperationName, Received as ReceivedLine, ReceivedMerge,
    ReceivedPurge, Record,
};
use crate::protocol::held::{read_held, HeldParseError, HeldStatement, Range};
use crate::protocol::record::{read_record, Chain, HubKeys, RecordError, RecordParseError};
use crate::protocol::statement::{Body as StatementBody, StatementHash};
use crate::protocol::RecordHash;
use crate::protocol::{
    ErrorMessage, FetchRequest, ParseError, QualifiedName, RefList, RepositoryId,
};
use crate::receive::{Bounds, ConnectivityError, FetchJournalError, ReceiveError, Received};
use crate::refs::{BranchName, RefKind};
use crate::refs::{RefError, RefStore, PURGE_JOURNAL};
use crate::register::{Identity, ModeError, Register};
use crate::remote::{
    self, HubKeyError, RemoteConfig, RemoteError, RemoteName, RemoteRef, RemoteRefName,
};
use crate::statements::SetError;
// The setup of a remote on the first contact (STEMMA-305).
use super::remote_config::RemoteSetup;
use crate::transport::{Answer, Body, Transport, TransportError};
use crate::{Actor, Allowed, Authorizer};

/// The operation that the log records for a fetch, and that the authorizer is asked for.
pub use crate::oplog::FETCH;

/// The longest list of references that a fetch reads: 64 MiB. A reference takes a line of about
/// 160 bytes, so the bound holds more references than a repository at the target scale has
/// (ADR-015); a longer answer is refused before it is parsed.
pub const MAX_REF_LIST: u64 = 64 << 20;

/// The longest error message that a fetch reads in place of an answer: 64 KiB.
const MAX_ERROR_MESSAGE: u64 = 64 << 10;

/// What a fetch did.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Fetched {
    /// The entry `fetch`, or `None` if every remote reference of the remote had its value
    /// already, so that nothing moved and no entry was written.
    pub entry: Option<Entry>,
    /// What the stream carried, or zeros if no request was needed.
    pub received: Received,
    /// The commits that an interrupted fetch had recorded in the journal and that this fetch
    /// found complete and sent as `have` (see [`Fetch::resumed`](crate::receive::Fetch::resumed)).
    pub resumed: Vec<CommitId>,
    /// The statements that the fetch put into the set and its entry names, in the order of the
    /// hub (STEMMA-325).
    pub statements: Vec<StatementHash>,
    /// The pull requests, by the hash of their opening, that the entry records as merged on the
    /// hub (STEMMA-325).
    pub merges: Vec<StatementHash>,
    /// The purges of `main` on the hub that the entry records, in the order of the record: those
    /// after the record entry of the remote reference `main` before the fetch (STEMMA-386).
    pub purges: Vec<HubPurge>,
    /// The purges of `main` on the hub, in the order of the record, that the fetch could not
    /// judge because the store of the clone lacks a parent below their old or new tip
    /// (STEMMA-413, STEMMA-466). A purge before which the hub holds no statement that names a
    /// commit and that an earlier purge has not voided already is not walked, as it voids
    /// nothing, so a gap below it is not named here; `purge --follow` still refuses on it. Unlike
    /// [`purges`](Self::purges), every fetch names them again while the gap stays: the clone
    /// voids every statement before such a purge that names a commit outside the kept history,
    /// which can be more than the hub voids, and only a new clone restores the full verdict.
    pub unjudged: Vec<UnjudgedPurge>,
}

/// A purge of `main` on the hub that a fetch could not judge (STEMMA-466): the store of the clone
/// lacks a parent below its old or its new tip, as a crash while a batch of objects is put in
/// place can leave it, and no listed reference reaches that parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnjudgedPurge {
    /// The number of the record entry of the purge.
    pub entry: u64,
    /// The tip of `main` before the purge.
    pub old: CommitId,
    /// The tip of `main` after the purge.
    pub new: CommitId,
}

/// A purge of `main` on the hub that a fetch recognized in the record (STEMMA-386, ADR-025):
/// an entry that moved `main` with a held purge statement as its evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubPurge {
    /// The number of the record entry of the purge.
    pub entry: u64,
    /// The tip of `main` before the purge.
    pub old: CommitId,
    /// The tip of `main` after the purge.
    pub new: CommitId,
    /// The owner who signed the purge statement, as the hub names the identity.
    pub owner: Identity,
    /// The reason of the purge statement.
    pub reason: String,
}

impl Repository {
    /// Fetches from the remote `remote` through `transport` and moves its remote references to
    /// the state of the list of references (ADR-008, ADR-023). The steps: the authorizer is
    /// asked for `fetch` with the target `remote <name>`; the list is read, and its repository
    /// ID must be the one of the configuration; the journal `fetch-pending` is opened, and its
    /// commits that still hold count as `have`; every listed commit that is no `have` is wanted,
    /// and no request is sent if there is none; the stream is stored, and every listed commit is
    /// checked for connectivity; under the lock of the references, one entry `fetch` names every
    /// remote reference of the remote that moves, is created, or is removed, and then they move;
    /// the journal is removed. A remote reference that the list no longer names is removed, and
    /// `op restore` of the entry brings it back. A purge that wrote an entry since the fetch
    /// began, or a journal of a purge at its start, makes the check run once more under the
    /// lock. A remote whose configuration says `sign-in yes` is signed in on `transport` by the
    /// caller first.
    ///
    /// # Errors
    ///
    /// Before anything is written: [`FetchError::Refs`] with [`RefError::Bare`] in a bare
    /// repository, [`FetchError::Update`] with [`UpdateError::Denied`] for a refusal of the
    /// authorizer, [`FetchError::Remote`] if the configuration cannot be read and
    /// [`FetchError::NoSuchRemote`] if there is none, [`FetchError::Transport`],
    /// [`FetchError::Body`], [`FetchError::TooLarge`], [`FetchError::List`],
    /// [`FetchError::Refused`], and [`FetchError::Unreadable`] for the two requests and their
    /// answers, [`FetchError::OtherRepository`] for a list of another repository, and
    /// [`FetchError::HubKey`] if the configuration pinned no key of the hub or the list names
    /// another one. Under the lock, [`FetchError::RemoteChanged`] if the configuration was removed
    /// or changed during the transfer; what arrived stays for the next fetch.
    ///
    /// The receiving side: [`FetchError::Receive`] if the journal cannot be opened or the stream
    /// is refused, cut off, or not complete, and [`FetchError::Connectivity`] if a listed commit
    /// is not complete. What arrived whole stays in the store and in the journal, and the next
    /// fetch resumes.
    ///
    /// The moves: [`FetchError::Update`] as for any change of a pointer (a remote reference in
    /// the way, the lock, the entry, and a move that failed after it). [`FetchError::JournalLeft`]
    /// if the references moved and the journal could not be removed: the fetch has happened.
    pub fn fetch(
        &self,
        remote: &RemoteName,
        transport: &mut dyn Transport,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<Fetched, FetchError> {
        self.require_oplog("fetch").map_err(FetchError::Refs)?;
        let allowed = authorize_fetch(remote, actor, authorizer)?;
        let config = self
            .remote(remote)
            .map_err(FetchError::Remote)?
            .ok_or_else(|| FetchError::NoSuchRemote(remote.clone()))?;
        let list = read_list(transport)?;
        if list.repository() != config.repository {
            return Err(FetchError::OtherRepository {
                remote: remote.clone(),
                expected: config.repository,
                found: list.repository(),
            });
        }
        // The pinned key of the hub must be the key that the list names (ADR-026, STEMMA-305):
        // a changed key moves nothing, and a configuration that pinned none is not trusted.
        config.hub_keys(&list).map_err(FetchError::HubKey)?;
        self.fetch_listed(remote, &config, &list, transport, actor, &allowed)
    }

    /// Makes a new repository at `path` as a clone of the repository at the address of `setup`,
    /// reached through `transport`, under the remote name `remote` (ADR-023): the list is read
    /// first, and the key of the hub that it names is pinned against the expected fingerprint of
    /// `setup` if there is one (ADR-026), so that a failure there makes nothing; then
    /// [`init`](Self::init) runs with `options`, the configuration of the remote is written with
    /// the repository ID of the list, the pinned key, and the CA file and the sign-in of
    /// `setup`, and the fetch runs with that list, so the clone costs the two requests of a
    /// fetch. It makes no local branch.
    ///
    /// The authorizer is asked for `fetch` first, before anything is made, and for `init` by
    /// `init`.
    ///
    /// # Errors
    ///
    /// [`CloneError::Before`] for a failure of the list or of the key of the hub
    /// ([`FetchError::HubKey`]), before anything was made;
    /// [`CloneError::Init`] if the repository cannot be made, or, with
    /// [`InitError::NotDurable`], if it is complete but its directory could not be flushed: then
    /// it stays without the configuration of the remote; and [`CloneError::After`] for a
    /// failure after the repository was made, which stays where it is with what it holds. Its
    /// `configured` says whether the configuration of the remote was written: then a
    /// [`fetch`](Self::fetch) of `remote` there goes on, and otherwise the directory holds an
    /// empty repository without the remote.
    pub fn clone_remote(
        path: impl AsRef<Path>,
        options: &InitOptions,
        remote: &RemoteName,
        setup: &RemoteSetup,
        transport: &mut dyn Transport,
        actor: &Actor,
        authorizer: &dyn Authorizer,
    ) -> Result<(Self, Fetched), CloneError> {
        let path = path.as_ref();
        // The authorizer is asked before anything is made, so a refusal leaves no directory.
        let allowed = authorize_fetch(remote, actor, authorizer).map_err(CloneError::Before)?;
        let list = read_list(transport).map_err(CloneError::Before)?;
        // The first contact pins the key of the hub (ADR-026, STEMMA-305).
        let config = setup
            .first_contact(&list)
            .map_err(|error| CloneError::Before(FetchError::HubKey(error)))?;
        let repository = Self::init(path, options, actor, authorizer).map_err(CloneError::Init)?;
        let after = |configured, source| CloneError::After {
            path: path.to_path_buf(),
            configured,
            source: Box::new(source),
        };
        {
            // The configuration is written under the lock, as every file of the shared metadata
            // directory that a writer changes.
            let _lock = repository
                .refs_store()
                .lock_writer(&allowed)
                .map_err(|error| after(false, FetchError::Update(UpdateError::Refs(error))))?;
            remote::write_config(
                &repository.metadata_dir(),
                &repository.metadata_dir().join("tmp"),
                remote,
                &config,
            )
            .map_err(|error| after(false, FetchError::Remote(error)))?;
        }
        let fetched = repository
            .fetch_listed(remote, &config, &list, transport, actor, &allowed)
            .map_err(|error| after(true, error))?;
        Ok((repository, fetched))
    }

    /// Steps 3 to 7 of a fetch, with the list that was read.
    fn fetch_listed(
        &self,
        remote: &RemoteName,
        config: &RemoteConfig,
        list: &RefList,
        transport: &mut dyn Transport,
        actor: &Actor,
        allowed: &Allowed,
    ) -> Result<Fetched, FetchError> {
        // The last entry before the transfer: a purge after it is seen under the lock. A purge
        // that stopped before its entry may be aborted meanwhile, which removes the objects
        // that it wrote and writes no entry, so its journal counts as well.
        let before = self.last_entry().map_err(log_error)?;
        let journal = self.metadata_dir().join(PURGE_JOURNAL);
        let purge_pending = match std::fs::symlink_metadata(&journal) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(source) => {
                return Err(FetchError::Refs(RefError::Io {
                    operation: "inspect the journal of a purge",
                    path: journal,
                    source,
                }))
            }
        };
        let listed: BTreeSet<CommitId> = list
            .references()
            .iter()
            .map(|reference| reference.commit())
            .collect();
        let mut fetch = self.begin_fetch().map_err(FetchError::Receive)?;
        let resumed = fetch.resumed().to_vec();
        let want: BTreeSet<CommitId> = listed.difference(fetch.have()).copied().collect();
        let mut received = Received::default();
        if !want.is_empty() {
            let request = FetchRequest::try_new(want.iter().copied(), fetch.have().iter().copied())
                .expect("a request with a wanted commit can be built");
            let encoded = request.encode();
            let answer = transport
                .fetch(&mut encoded.as_slice())
                .map_err(FetchError::Transport)?;
            match answer {
                Answer::Message(body) => {
                    received = fetch
                        .receive(body, Bounds::default())
                        .map_err(FetchError::Receive)?;
                }
                Answer::Error(body) => return Err(refused(body)),
            }
        }
        fetch.check(&listed).map_err(FetchError::Connectivity)?;
        // The statements of the hub, read and checked before the lock (STEMMA-325).
        let keys = config.hub_keys(list).map_err(FetchError::HubKey)?;
        let hub = self.read_statements(config, list, &keys, transport)?;

        // The state that the list gives the remote references of this remote: every listed
        // reference, and no other.
        let mut targets: Vec<(RemoteRefName, Option<RemoteRef>)> = list
            .references()
            .iter()
            .map(|reference| {
                let name = RemoteRefName {
                    remote: remote.clone(),
                    kind: reference.name().kind(),
                    name: reference.name().name().clone(),
                };
                let value = RemoteRef {
                    commit: reference.commit(),
                    entry: reference.entry(),
                };
                (name, Some(value))
            })
            .collect();
        let lock = self
            .refs_store()
            .lock_writer(allowed)
            .map_err(|error| FetchError::Update(UpdateError::Refs(error)))?;
        // The configuration is read once more under the lock (STEMMA-305): a `remote remove` or
        // a pinning during the transfer must not be undone by remote references of the remote
        // as it was before.
        if self.remote(remote).map_err(FetchError::Remote)?.as_ref() != Some(config) {
            return Err(FetchError::RemoteChanged(remote.clone()));
        }
        // The namespace policy of the list is kept before the remote references move, so the
        // local gate never evaluates a newer `main` of the remote with an older namespace policy
        // (ADR-027, STEMMA-311).
        self.keep_namespace(remote, list.namespace())
            .map_err(FetchError::Namespace)?;
        // The references to remove are read under the lock, so that none that a writer made in
        // between stays beside the list.
        let kept: BTreeSet<RemoteRefName> = targets.iter().map(|(name, _)| name.clone()).collect();
        for (name, _) in self.refs_store().remote_refs().map_err(FetchError::Refs)? {
            if name.remote == *remote && !kept.contains(&name) {
                targets.push((name, None));
            }
        }
        if purge_pending || self.purged_since(before).map_err(log_error)? {
            let tips: Vec<CommitId> = listed.iter().copied().collect();
            self.check_connectivity(&tips)
                .map_err(FetchError::Connectivity)?;
        }
        // The statements and the merges to name, decided under the lock, and the statements
        // put into the set before the entry names them (ADR-011).
        let ToName {
            put,
            statements,
            merges,
        } = self.to_name(&hub)?;
        // The purges that lie after the record entry of the remote reference `main` before the
        // fetch, read under the lock (STEMMA-386).
        let purges = self.new_purges(remote, &hub)?;
        let purge_lines: Vec<ReceivedPurge> = purges
            .iter()
            .map(|purge| ReceivedPurge {
                old: purge.old,
                new: purge.new,
                actor: purge.owner.clone(),
            })
            .collect();
        self.keep_received_statements(&lock, &put, &keys)
            .map_err(|error| FetchError::Statements(Box::new(error.into())))?;
        let lines: Vec<ReceivedLine> = statements
            .iter()
            .map(|held| ReceivedLine {
                hash: held.hash(),
                actor: held.actor().clone(),
            })
            .collect();
        let entry_of = |remotes| {
            Change::try_new_fetch_with_purges(
                now(),
                actor.clone(),
                remotes,
                lines.clone(),
                merges.clone(),
                purge_lines.clone(),
            )
            .map_err(OpLogError::Entry)
        };
        let logged = self
            .refs_store()
            .move_remotes_after(&lock, &targets, self.objects(), |moves| {
                let remotes = moves
                    .iter()
                    .map(|(name, old, new)| (name.clone(), Moved::from_to(*old, *new)))
                    .collect();
                self.append(&lock, &entry_of(remotes)?)
            })
            .map_err(|error| FetchError::Update(UpdateError::Refs(error)))?;
        let mut entry = logged.into_result().map_err(FetchError::Update)?;
        // No remote reference moved, and the fetch received statements, merges, or purges: the
        // entry names them alone, as a closing on the hub moves no reference.
        if entry.is_none() && !(lines.is_empty() && merges.is_empty() && purge_lines.is_empty()) {
            let change = entry_of(Vec::new()).map_err(log_error)?;
            entry = Some(self.append(&lock, &change).map_err(log_error)?);
        }
        drop(lock);
        let fetched = Fetched {
            entry,
            received,
            resumed,
            statements: lines.iter().map(|line| line.hash).collect(),
            merges: merges.iter().map(|merge| merge.pull).collect(),
            purges,
            unjudged: hub.unjudged,
        };
        match fetch.finish() {
            Ok(()) => Ok(fetched),
            Err(source) => Err(FetchError::JournalLeft {
                fetched: Box::new(fetched),
                source,
            }),
        }
    }

    /// Reads the held statements and the record of the hub from number 1 on and checks them
    /// (STEMMA-325): every held statement names the repository of the remote and carries the
    /// signature of the key of the hub at its time, and the record holds its chains and the
    /// signatures of the keys of the hub. A part of an entry at the end of an answer is damage.
    /// Returns what the selection gives and the merges of the record, for the lock.
    fn read_statements(
        &self,
        config: &RemoteConfig,
        list: &RefList,
        keys: &HubKeys,
        transport: &mut dyn Transport,
    ) -> Result<FromHub, FetchError> {
        let failed = |error: FetchStatementsError| FetchError::Statements(Box::new(error));
        let range = Range::all().encode();
        let held = match transport
            .statements(&mut range.as_slice())
            .map_err(FetchError::Transport)?
        {
            Answer::Message(body) => read_bounded(body, MAX_HELD_LIST)?,
            Answer::Error(body) => return Err(refused(body)),
        };
        let held = read_held(&held).map_err(|error| failed(FetchStatementsError::Held(error)))?;
        let record = match transport
            .record(&mut range.as_slice())
            .map_err(FetchError::Transport)?
        {
            Answer::Message(body) => read_bounded(body, MAX_HELD_LIST)?,
            Answer::Error(body) => return Err(refused(body)),
        };
        let record =
            read_record(&record).map_err(|error| failed(FetchStatementsError::Record(error)))?;
        for one in &held {
            if one.statement().body().repository() != Some(config.repository) {
                return Err(failed(FetchStatementsError::NotOfRemote {
                    number: one.number(),
                }));
            }
            if !signed_by_hub(one, keys) {
                return Err(failed(FetchStatementsError::OtherKey {
                    number: one.number(),
                }));
            }
        }
        Chain::new(config.repository)
            .verify(&record, keys, self.objects())
            .map_err(|error| failed(FetchStatementsError::Chain(error)))?;
        let numbers: HashMap<RecordHash, u64> = record
            .iter()
            .map(|entry| (entry.hash(), entry.number()))
            .collect();
        let purges = purges_of_record(&held, &record, list, &numbers);
        if held.is_empty() {
            return Ok(FromHub {
                numbers,
                ..FromHub::default()
            });
        }
        // The register at the tip of `main` of the list names the actors of the selection. A
        // hub accepts a statement only where `main` has a register (ADR-025).
        let main = QualifiedName::new(
            RefKind::Branch,
            BranchName::try_new("main").expect("`main` is a branch name"),
        );
        let tip = list
            .references()
            .iter()
            .find(|reference| *reference.name() == main)
            .map(|reference| reference.commit())
            .ok_or_else(|| failed(FetchStatementsError::NoRegister))?;
        let register = Register::at_commit(self.objects(), &tip)
            .map_err(|error| failed(FetchStatementsError::Register(error)))?
            .ok_or_else(|| failed(FetchStatementsError::NoRegister))?;
        // What the references of the hub reach, which the store of the clone holds whole once
        // every listed commit passed the check (STEMMA-386). A walk that fails now is a failure
        // of the store, and nothing moves.
        let live = if purges.is_empty() {
            None
        } else {
            let tips = list.references().iter().map(|reference| reference.commit());
            Some(
                reached_from_all(self.objects(), tips)
                    .map_err(|error| failed(FetchStatementsError::History(error)))?,
            )
        };
        // One selection judges the void statements once, for the statements and the merges
        // (STEMMA-400). A store that fails there fails the fetch, as the walk above does, and
        // nothing moves (STEMMA-405).
        let selection =
            selection_of_fetch(&held, &record, &register, self.objects(), live.as_ref())
                .map_err(|error| failed(FetchStatementsError::History(error)))?;
        let unjudged = selection
            .unjudged
            .iter()
            .map(|cut| UnjudgedPurge {
                entry: cut.entry,
                old: cut.old,
                new: cut.new,
            })
            .collect();
        Ok(FromHub {
            selected: selection.statements,
            merges: selection.merges,
            purges,
            unjudged,
            numbers,
        })
    }

    /// The purges of `hub` that the entry `fetch` names, read under the lock (STEMMA-386): those
    /// after the record entry of the remote reference `main` of `remote` as it is before the
    /// fetch. A record entry that the record does not hold, which a hub that answers whole never
    /// gives, names every purge. Without that remote reference, a clone whose log places no
    /// statement held nothing that a purge could void, as a new clone, and names none; one that
    /// places statements, such as a clone whose remote was removed and added again, names every
    /// purge, as its statements may name the removed history.
    fn new_purges(&self, remote: &RemoteName, hub: &FromHub) -> Result<Vec<HubPurge>, FetchError> {
        if hub.purges.is_empty() {
            return Ok(Vec::new());
        }
        let main = RemoteRefName {
            remote: remote.clone(),
            kind: RefKind::Branch,
            name: BranchName::try_new("main").expect("`main` is a branch name"),
        };
        let after = match self.refs().remote_ref(&main).map_err(FetchError::Refs)? {
            Some(before) => hub.numbers.get(&before.entry).copied().unwrap_or(0),
            None => {
                let entries = self.oplog().entries().map_err(log_error)?;
                let placed = entries.iter().any(|entry| {
                    entry.statement().is_some()
                        || entry
                            .change()
                            .is_some_and(|change| !change.received().is_empty())
                });
                if !placed {
                    return Ok(Vec::new());
                }
                0
            }
        };
        Ok(hub
            .purges
            .iter()
            .filter(|purge| purge.entry > after)
            .cloned()
            .collect())
    }

    /// What of `hub` the entry `fetch` names, read under the lock (ADR-011): the selected
    /// statements that no entry of the log names, and the merges of
    /// the pull requests that the clone holds open, read without a register so that every
    /// opening the log places counts. A selected statement whose file the set lacks, or holds
    /// damaged, goes into the set again without a new line: the entry that names it places it
    /// once the file is back.
    fn to_name(&self, hub: &FromHub) -> Result<ToName, FetchError> {
        if hub.selected.is_empty() && hub.merges.is_empty() {
            return Ok(ToName::default());
        }
        let entries = self.oplog().entries().map_err(log_error)?;
        let mut named: HashSet<StatementHash> = HashSet::new();
        for entry in &entries {
            named.extend(entry.statement());
            if let Some(change) = entry.change() {
                named.extend(change.received().iter().map(|line| line.hash));
            }
        }
        let set = self.statement_set();
        let failed = |error| FetchError::Statements(Box::new(FetchStatementsError::Set(error)));
        let mut put = Vec::new();
        let mut statements = Vec::new();
        for held in &hub.selected {
            // A file that is missing or damaged is put back from the answer of the hub, which
            // was checked; a statement that an entry names already is not named again.
            let whole = match set.get(&held.hash()) {
                Ok(found) => found.is_some(),
                Err(error @ SetError::Io { .. }) => return Err(failed(error)),
                Err(_) => false,
            };
            if !whole {
                put.push(held.clone());
            }
            if !named.contains(&held.hash()) {
                if whole {
                    put.push(held.clone());
                }
                statements.push(held.clone());
            }
        }
        // The merge gate of this clone takes an entry `fetch` that named the merge as its record
        // (ADR-011), so every open pull request learns its merge from the record.
        let open: HashSet<StatementHash> = self
            .evidence_of(&entries, None)
            .map_err(failed)?
            .pulls
            .iter()
            .filter(|pull| pull.is_open())
            .map(|pull| pull.id())
            .collect();
        let merges = hub
            .merges
            .iter()
            .filter(|merge| open.contains(&merge.pull))
            .map(|merge| ReceivedMerge {
                pull: merge.pull,
                commit: merge.commit,
                actor: Identity::of(&merge.by),
            })
            .collect();
        Ok(ToName {
            put,
            statements,
            merges,
        })
    }

    /// The number of the last entry of the log, or 0 for a log without one.
    fn last_entry(&self) -> Result<u64, OpLogError> {
        Ok(self
            .oplog()
            .window(1)?
            .entries()
            .last()
            .map_or(0, Entry::number))
    }

    /// Whether an entry after `before` is a purge or a stub: a purge ran since, and may have
    /// removed an object that a check without the lock saw (ADR-014).
    fn purged_since(&self, before: u64) -> Result<bool, OpLogError> {
        let last = self.last_entry()?;
        for number in before.saturating_add(1)..=last {
            if matches!(
                self.oplog().read(number)?.record(),
                Record::Purge(_) | Record::Stub(_)
            ) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// What the entry `fetch` names, and what goes into the set before it (STEMMA-325).
#[derive(Default)]
struct ToName {
    /// The statements to put into the set: those to name, and those whose file is missing or
    /// damaged, in the order of the hub.
    put: Vec<HeldStatement>,
    /// The statements that no entry names yet, in the order of the hub.
    statements: Vec<HeldStatement>,
    /// The merges of pull requests that the clone holds open.
    merges: Vec<ReceivedMerge>,
}

/// What a fetch read from the hub for the entry `fetch` (STEMMA-325).
#[derive(Default)]
struct FromHub {
    /// What [`selection_of_fetch`] selected, in the order of the hub.
    selected: Vec<HeldStatement>,
    /// The merges of the record, in its order.
    merges: Vec<crate::evidence::Merge>,
    /// The purges of the record up to the record entry of `main` in the list, in its order
    /// (STEMMA-386).
    purges: Vec<HubPurge>,
    /// The purges of the record that the selection could not judge (STEMMA-466).
    unjudged: Vec<UnjudgedPurge>,
    /// The number of every record entry by its hash.
    numbers: HashMap<RecordHash, u64>,
}

/// The purges of `main` in `record` (STEMMA-386): every entry that moved `main` with a held
/// purge statement as its evidence, with the owner and the reason of that statement, up to the
/// record entry that the list names for `main`. A later purge moved `main` past the list, which
/// the next fetch brings. A list whose entry of `main` the record does not hold, which a hub that
/// answers whole never gives, bounds nothing, so that no purge is left out.
fn purges_of_record(
    held: &[HeldStatement],
    record: &[crate::protocol::record::RecordEntry],
    list: &RefList,
    numbers: &HashMap<RecordHash, u64>,
) -> Vec<HubPurge> {
    let main = QualifiedName::new(
        RefKind::Branch,
        BranchName::try_new("main").expect("`main` is a branch name"),
    );
    let Some(listed) = list
        .references()
        .iter()
        .find(|reference| *reference.name() == main)
        .map(|reference| numbers.get(&reference.entry()).copied().unwrap_or(u64::MAX))
    else {
        return Vec::new();
    };
    cuts(held, record)
        .into_iter()
        .filter(|cut| cut.entry <= listed)
        .filter_map(|cut| {
            let statement = held.iter().find(|one| one.hash() == cut.statement)?;
            let StatementBody::Purge(purge) = statement.statement().body() else {
                return None;
            };
            Some(HubPurge {
                entry: cut.entry,
                old: cut.old,
                new: cut.new,
                owner: statement.actor().clone(),
                reason: purge.reason().to_owned(),
            })
        })
        .collect()
}

/// Asks the authorizer for `fetch` from the remote `remote`, with the target `remote <name>`.
fn authorize_fetch(
    remote: &RemoteName,
    actor: &Actor,
    authorizer: &dyn Authorizer,
) -> Result<Allowed, FetchError> {
    let operation = OperationName::try_new(FETCH).expect("`fetch` is a valid operation name");
    let target = format!("remote {remote}");
    Allowed::ask(authorizer, actor, &operation, &target).ok_or_else(|| {
        FetchError::Update(UpdateError::Denied {
            operation: operation.to_string(),
            target,
        })
    })
}

/// An error of the log before any entry of the fetch was written.
fn log_error(error: OpLogError) -> FetchError {
    FetchError::Update(UpdateError::Log(error))
}

// The list of references for a command (STEMMA-305).

/// Asks the other side for its list of references and reads it, as the first step of a fetch
/// does. `remote pin` reads it so, to pin the key that the hub names now.
///
/// # Errors
///
/// [`FetchError::Transport`], [`FetchError::Body`], [`FetchError::TooLarge`],
/// [`FetchError::List`], [`FetchError::Refused`], and [`FetchError::Unreadable`], as for the
/// first request of a fetch.
pub fn read_ref_list(transport: &mut dyn Transport) -> Result<RefList, FetchError> {
    read_list(transport)
}

/// Asks for the list of references and reads it.
fn read_list(transport: &mut dyn Transport) -> Result<RefList, FetchError> {
    match transport.refs().map_err(FetchError::Transport)? {
        Answer::Message(body) => {
            let bytes = read_bounded(body, MAX_REF_LIST)?;
            RefList::parse(&bytes).map_err(FetchError::List)
        }
        Answer::Error(body) => Err(refused(body)),
    }
}

/// Reads a small answer to its end, up to `bound` bytes.
pub(super) fn read_bounded(body: Body<'_>, bound: u64) -> Result<Vec<u8>, FetchError> {
    let mut bytes = Vec::new();
    body.take(bound + 1)
        .read_to_end(&mut bytes)
        .map_err(FetchError::Body)?;
    if bytes.len() as u64 > bound {
        return Err(FetchError::TooLarge);
    }
    Ok(bytes)
}

/// The error that the other side answered, or why it cannot be read.
pub(super) fn refused(body: Body<'_>) -> FetchError {
    match read_bounded(body, MAX_ERROR_MESSAGE) {
        Ok(bytes) => match ErrorMessage::parse(&bytes) {
            Ok(message) => FetchError::Refused(message),
            Err(error) => FetchError::Unreadable(error),
        },
        Err(error) => error,
    }
}

/// Why [`Repository::fetch`] failed. Every variant but `Update` (after the entry) and
/// `JournalLeft` moved no remote reference.
#[derive(Debug)]
#[non_exhaustive]
pub enum FetchError {
    /// The references could not be read, or the repository is bare ([`RefError::Bare`]).
    Refs(RefError),
    /// The authorizer refused `fetch`, or the change of the remote references failed (see
    /// [`UpdateError`]: before the entry, nothing moved; with an entry, the error says what did).
    Update(UpdateError),
    /// The configuration of the remote could not be read or written.
    Remote(RemoteError),
    /// The repository has no remote of this name.
    NoSuchRemote(RemoteName),
    /// A request got no answer.
    Transport(TransportError),
    /// The body of an answer could not be read to its end.
    Body(io::Error),
    /// The list of references, or an error in its place, is longer than its bound
    /// ([`MAX_REF_LIST`], 64 KiB for an error).
    TooLarge,
    /// The reader refused the list of references.
    List(ParseError),
    /// The other side answered an error.
    Refused(ErrorMessage),
    /// The other side answered an error that the reader refused.
    Unreadable(ParseError),
    /// The list of references names another repository ID than the configuration of the remote:
    /// another repository lies under the address now (ADR-027). Nothing was received.
    OtherRepository {
        /// The remote.
        remote: RemoteName,
        /// The ID that the configuration holds.
        expected: RepositoryId,
        /// The ID that the list names.
        found: RepositoryId,
    },
    /// The receiving side failed: the journal, the stream, its bounds, the store, or the check
    /// of a commit of the stream. What arrived whole is kept for the next fetch.
    Receive(ReceiveError),
    /// A listed commit is not complete in the store, or the check could not be made.
    Connectivity(ConnectivityError),
    /// The fetch has happened (the entry is written and the remote references moved, or they had
    /// their values already), but the journal `fetch-pending` could not be removed. The next
    /// fetch reads the journal that stayed.
    JournalLeft {
        /// What the fetch did.
        fetched: Box<Fetched>,
        /// Why the journal stayed.
        source: FetchJournalError,
    },
    // The key of the hub (ADR-026, STEMMA-305).
    /// The hub names another key than the pinned one, the list is that of another repository,
    /// or a first contact found another key than the expected one. Nothing moved.
    HubKey(HubKeyError),
    /// The configuration of the remote was removed or changed while the fetch received, which a
    /// `remote remove` or a pinning does. What arrived stays in the store and in the journal;
    /// nothing moved.
    RemoteChanged(RemoteName),
    // The namespace policy (ADR-027, STEMMA-311).
    /// The namespace policy that the list names could not be kept. Nothing moved; what arrived
    /// stays in the store and in the journal.
    Namespace(KeepNamespaceError),
    // The statements of the hub (STEMMA-325).
    /// The statements or the record of the hub were refused, or the received statements could
    /// not be put into the set. No remote reference moved; what arrived stays in the store and
    /// in the journal. Boxed, as the unboxed error is too large for clippy's `result_large_err`
    /// lint.
    Statements(Box<FetchStatementsError>),
}

/// Why the statements of a hub did not come into the clone ([`FetchError::Statements`]).
#[derive(Debug)]
#[non_exhaustive]
pub enum FetchStatementsError {
    /// The held statements of the answer are damaged, which includes a part of one at its end.
    Held(HeldParseError),
    /// The record of the answer is damaged, which includes a part of an entry at its end.
    Record(RecordParseError),
    /// The record does not hold its chains or the signatures of the keys of the hub, or the actor
    /// of an entry did not stand in its register.
    Chain(RecordError),
    /// The held statement with this number names another repository than the remote, or none.
    NotOfRemote {
        /// Its number on the hub.
        number: u64,
    },
    /// The held statement with this number is signed by another key than the key of the hub at
    /// its time: the pinned key, or a former key of the list for its range.
    OtherKey {
        /// Its number on the hub.
        number: u64,
    },
    /// The hub holds statements, and its list names no `main`, or no register at its tip.
    NoRegister,
    /// The register at the tip of `main` of the list cannot be read from the store.
    Register(ModeError),
    /// The set of statements cannot be read or written.
    Set(SetError),
    /// The history that the purges of the hub are judged by cannot be read from the store of this
    /// clone, after every listed commit passed the check: the history that the listed references
    /// reach (STEMMA-386), or the one that judges the void statements of the selection
    /// (STEMMA-405).
    History(crate::history::HistoryError),
}

impl From<ReceivedError> for FetchStatementsError {
    fn from(error: ReceivedError) -> Self {
        match error {
            ReceivedError::OtherKey { number } => Self::OtherKey { number },
            ReceivedError::Set(error) => Self::Set(error),
        }
    }
}

impl fmt::Display for FetchStatementsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held(error) => write!(f, "the statements of the hub are damaged: {error}"),
            Self::Record(error) => write!(f, "the record of the hub is damaged: {error}"),
            Self::Chain(error) => write!(f, "the record of the hub is refused: {error}"),
            Self::NotOfRemote { number } => write!(
                f,
                "the held statement {number} of the hub names another repository than the remote"
            ),
            Self::OtherKey { number } => write!(
                f,
                "the held statement {number} is not signed by the key of the hub for its time"
            ),
            Self::NoRegister => f.write_str(
                "the hub holds statements, but its list names no `main` with a register that \
                 names their actors",
            ),
            Self::Register(error) => write!(
                f,
                "the register at `main` of the hub cannot be read for its statements: {error}"
            ),
            Self::Set(error) => write!(f, "the received statements cannot be kept: {error}"),
            Self::History(error) => write!(
                f,
                "the history cannot be read to judge the purges of the hub: {error}"
            ),
        }
    }
}

impl Error for FetchStatementsError {}

impl FetchError {
    /// The entry `fetch`, if it was written.
    pub fn entry(&self) -> Option<&Entry> {
        match self {
            Self::Update(error) => error.entry(),
            Self::JournalLeft { fetched, .. } => fetched.entry.as_ref(),
            _ => None,
        }
    }

    /// The error of the file system, if that is what failed (see the crate documentation).
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Refs(error) => error.io_error(),
            Self::Update(error) => error.io_error(),
            Self::Remote(error) => error.io_error(),
            Self::Transport(error) => error.io_error(),
            Self::Body(error) => Some(error),
            Self::Receive(error) => error.io_error(),
            Self::Connectivity(error) => error.io_error(),
            Self::JournalLeft { source, .. } => source.io_error(),
            Self::Namespace(KeepNamespaceError::Io { source, .. }) => Some(source),
            Self::Namespace(KeepNamespaceError::Format(error)) => error.io_error(),
            Self::Statements(error) => match &**error {
                FetchStatementsError::Set(error) => error.io_error(),
                FetchStatementsError::Register(ModeError::Io(error)) => Some(error),
                FetchStatementsError::History(crate::history::HistoryError::Read(
                    crate::store::ReadError::Store(error),
                )) => error.io_error(),
                _ => None,
            },
            Self::NoSuchRemote(_)
            | Self::TooLarge
            | Self::List(_)
            | Self::Refused(_)
            | Self::Unreadable(_)
            | Self::OtherRepository { .. }
            | Self::HubKey(_)
            | Self::RemoteChanged(_) => None,
        }
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refs(error) => error.fmt(f),
            Self::Update(error) => error.fmt(f),
            Self::Remote(error) => error.fmt(f),
            Self::NoSuchRemote(name) => write!(f, "there is no remote `{name}`"),
            Self::Transport(error) => error.fmt(f),
            Self::Body(error) => write!(f, "the answer could not be read: {error}"),
            Self::TooLarge => f.write_str("the answer is longer than this side reads"),
            Self::List(error) => write!(f, "the list of references is refused: {error}"),
            Self::Refused(message) => write!(f, "the other side refused: {message}"),
            Self::Unreadable(error) => {
                write!(
                    f,
                    "the other side answered an error that cannot be read: {error}"
                )
            }
            Self::OtherRepository {
                remote,
                expected,
                found,
            } => write!(
                f,
                "the remote `{remote}` names the repository {expected}, but its address now \
                 serves the repository {found}; nothing was fetched"
            ),
            Self::Receive(error) => error.fmt(f),
            Self::Connectivity(error) => error.fmt(f),
            Self::JournalLeft { source, .. } => write!(
                f,
                "the fetch has happened, but its journal stayed: {source}"
            ),
            Self::HubKey(error) => write!(f, "{error}; nothing was fetched"),
            Self::RemoteChanged(name) => write!(
                f,
                "the remote `{name}` was removed or changed while the fetch received; no remote \
                 reference moved, and a fetch of the remote as it is now goes on"
            ),
            Self::Namespace(error) => write!(
                f,
                "the namespace policy of the hub could not be kept: {error}; no remote reference \
                 moved"
            ),
            Self::Statements(error) => write!(f, "{error}; no remote reference moved"),
        }
    }
}

impl Error for FetchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // The message includes the message of the cause, so the source is the cause of the cause
        // (see the crate documentation).
        match self {
            Self::Refs(error) => error.source(),
            Self::Update(error) => error.source(),
            Self::Remote(error) => error.source(),
            Self::Transport(error) => error.source(),
            Self::Body(error) => error.source(),
            Self::List(error) | Self::Unreadable(error) => error.source(),
            Self::Receive(error) => error.source(),
            Self::Connectivity(error) => error.source(),
            Self::JournalLeft { source, .. } => source.source(),
            Self::Namespace(error) => error.source(),
            Self::Statements(_) => None,
            Self::NoSuchRemote(_)
            | Self::TooLarge
            | Self::Refused(_)
            | Self::OtherRepository { .. }
            | Self::HubKey(_)
            | Self::RemoteChanged(_) => None,
        }
    }
}

/// Why [`Repository::clone_remote`] failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum CloneError {
    /// The authorizer refused `fetch`, or the list of references could not be read. Nothing was
    /// made.
    Before(FetchError),
    /// The repository could not be made. With [`InitError::NotDurable`] it is complete, but its
    /// directory could not be flushed; it stays without the configuration of the remote.
    Init(InitError),
    /// The repository was made at `path`, and a later step failed. It stays with what it holds.
    After {
        /// The directory of the new repository.
        path: PathBuf,
        /// Whether the configuration of the remote was written, so that the failure is one of the
        /// fetch and a fetch there goes on.
        configured: bool,
        /// What failed, boxed, as the unboxed error is too large for clippy's
        /// `result_large_err` lint.
        source: Box<FetchError>,
    },
}

impl CloneError {
    /// The entry `fetch` of the clone, if it was written.
    pub fn entry(&self) -> Option<&Entry> {
        match self {
            Self::After { source, .. } => source.entry(),
            Self::Before(_) | Self::Init(_) => None,
        }
    }

    /// The error of the file system, if that is what failed (see the crate documentation).
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Before(error) => error.io_error(),
            Self::After { source, .. } => source.io_error(),
            Self::Init(error) => error.io_error(),
        }
    }
}

impl fmt::Display for CloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Before(error) => error.fmt(f),
            Self::Init(error) => error.fmt(f),
            Self::After {
                path,
                configured: false,
                source,
            } => write!(
                f,
                "the repository in `{}` was made, but its remote could not be configured: \
                 {source}; remove the directory and clone again",
                path.display()
            ),
            Self::After { path, source, .. }
                if matches!(**source, FetchError::JournalLeft { .. }) =>
            {
                write!(f, "the clone in `{}` is made, but {source}", path.display())
            }
            Self::After { path, source, .. } => write!(
                f,
                "the clone in `{}` was made, but its fetch did not finish: {source}; a fetch \
                 there goes on",
                path.display()
            ),
        }
    }
}

impl Error for CloneError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Before(error) => error.source(),
            Self::After { source, .. } => source.source(),
            Self::Init(error) => error.source(),
        }
    }
}

#[cfg(test)]
mod tests;
