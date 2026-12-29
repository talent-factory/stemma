//! Tests of the push and of the merge with a remote (STEMMA-309). A clone reaches the hub through
//! [`MemoryTransport`]; the other side is [`Hub`], a bare repository with its record, its
//! statements, and its anchors in memory, which answers every request of a push through the
//! operations of the core: the list of references from its record, the fetch, the upload, the
//! ref update, the statements, and the anchor. Knobs on the hub break a request on purpose.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};

use super::*;
use crate::change::ChangeId;
use crate::index::Index;
use crate::object::{Blob, Commit, FileMode};
use crate::oplog::{CheckResult, PullEntry, Record};
use crate::protocol::anchor::Anchor;
use crate::protocol::held::HeldStatement;
use crate::protocol::record::tests::Seeded;
use crate::protocol::record::{read_record, Chain, HubKeys, StaleReference};
use crate::protocol::refusal::{GateRefusal, RefusalReason, Refused};
use crate::protocol::statement::{Approval, Body, Checked, Opening, Statement};
use crate::protocol::{FetchRequest, FormerKeys, RefList, RepositoryId};
use crate::receive::Bounds;
use crate::register::{self, Identity, Mode, Register, Role};
use crate::remote::RemoteAddress;
use crate::repository::statements::by_hand;
use crate::repository::{
    AcceptContext, AnchorDestination, GateError, InitOptions, RecordDestination, RemoteSetup,
    StatementDestination,
};
use crate::serve::ListFacts;
use crate::signature::{self, PayloadKind};
use crate::store::ObjectStore;
use crate::testutil::TempDir;
use crate::transport::{MemoryTransport, OtherSide, Refusal};
use crate::{policy, AllowAll};
use std::io::Read;

const ADDRESS: &str = "https://hub.example";
const REPOSITORY: &str = "00112233445566778899aabbccddeeff";
const START: i64 = 1_000_000;

/// The policy of these tests: `docs/` is level 0, every other path level 2.
const POLICY: &str = "stemma-policy 1\nlevel 0 docs/\n";

fn daniel() -> Seeded {
    Seeded::new(1)
}

fn hub_key() -> Seeded {
    Seeded::new(2)
}

fn mia() -> Seeded {
    Seeded::new(3)
}

fn ana() -> Seeded {
    Seeded::new(4)
}

/// A key that no register of these tests holds.
fn stranger() -> Seeded {
    Seeded::new(5)
}

fn bot() -> Seeded {
    Seeded::new(6)
}

fn cat() -> Seeded {
    Seeded::new(7)
}

fn human(id: &str) -> Actor {
    Actor::human(id).unwrap()
}

fn bot_actor() -> Actor {
    Actor::agent("bot", "model", "session", "daniel").unwrap()
}

fn agent(id: &str) -> Identity {
    Identity::of(&Actor::agent(id, "-", "-", "daniel").unwrap())
}

fn origin() -> RemoteName {
    RemoteName::try_new("origin").unwrap()
}

fn address() -> HubAddress {
    HubAddress::try_new(ADDRESS).unwrap()
}

fn repository_id() -> RepositoryId {
    REPOSITORY.parse().unwrap()
}

fn name(text: &str) -> QualifiedName {
    text.parse().unwrap()
}

fn branch(text: &str) -> BranchName {
    BranchName::try_new(text).unwrap()
}

/// The register of these tests: Daniel owns it, Mia and Ana are members, and Daniel sponsors
/// the agents `bot` and `cat`.
fn register_of() -> Register {
    let mut register =
        Register::with_owner(Identity::human("daniel").unwrap(), daniel().public()).unwrap();
    for (id, key) in [("mia", mia()), ("ana", ana())] {
        register
            .add_human(Identity::human(id).unwrap(), Role::Member, key.public())
            .unwrap();
    }
    for (id, key) in [("bot", bot()), ("cat", cat())] {
        let sponsor = Identity::human("daniel").unwrap();
        let payload = register::sponsorship_payload(&agent(id), Role::Member, &sponsor);
        let cosign = signature::sign(&daniel(), PayloadKind::Sponsorship, &payload).unwrap();
        register
            .add_agent(agent(id), Role::Member, sponsor, key.public(), cosign)
            .unwrap();
    }
    register
}

/// A destination in memory for the record, the statements, and the anchors.
#[derive(Default)]
struct Memory(Vec<u8>);

impl RecordDestination for Memory {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, entry: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(entry);
        Ok(())
    }
}

impl StatementDestination for Memory {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, held: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(held);
        Ok(())
    }
}

impl AnchorDestination for Memory {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn append(&mut self, held: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(held);
        Ok(())
    }
}

type Hook = Box<dyn FnOnce(&Hub)>;

/// The other side: a bare repository with its record, its statements, its anchors, its clock,
/// and the knobs that break a request.
struct Hub {
    _dir: TempDir,
    repository: Repository,
    record: RefCell<Memory>,
    statements: RefCell<Memory>,
    anchors: RefCell<Memory>,
    time: Cell<i64>,
    /// Every upload request that reached the hub, in its order, also one that failed.
    uploads: RefCell<Vec<Vec<u8>>>,
    /// The numbers of the upload requests, from 0, that fail as a broken connection does: the
    /// hub reports them, and [`After`] turns them into a failure of the carrier.
    broken: RefCell<BTreeSet<usize>>,
    /// How many of the next uploads the hub confirms without storing their objects.
    lose: Cell<u32>,
    /// The ref updates that reached the hub.
    updates: Cell<u32>,
    /// Whether every ref update is answered as stale.
    always_stale: Cell<bool>,
    /// Whether the hub signs its receipts with another key than the pinned one.
    rogue: Cell<bool>,
    /// A step that runs before the next ref update is accepted: another writer.
    before_update: RefCell<Option<Hook>>,
    /// Whether the hub fails every anchor.
    no_anchors: Cell<bool>,
    /// The namespace of the repository on the hub, whose policy the list names (ADR-027).
    namespace: RefCell<Option<crate::namespace::Namespace>>,
    /// Whether the repository on the hub is a namespace repository (STEMMA-367).
    namespace_repository: Cell<bool>,
    /// The seed of the current key of the hub, and its former keys with their ranges
    /// (STEMMA-313): [`Hub::rotate`] changes the key.
    seed: Cell<u8>,
    former: RefCell<Vec<crate::protocol::FormerKey>>,
}

impl Hub {
    fn new() -> Self {
        let dir = TempDir::new();
        let repository =
            Repository::init_bare(dir.path().join("hub"), &human("operator"), &AllowAll).unwrap();
        Self {
            _dir: dir,
            repository,
            record: RefCell::default(),
            statements: RefCell::default(),
            anchors: RefCell::default(),
            time: Cell::new(START),
            uploads: RefCell::default(),
            broken: RefCell::default(),
            lose: Cell::new(0),
            updates: Cell::new(0),
            always_stale: Cell::new(false),
            rogue: Cell::new(false),
            before_update: RefCell::new(None),
            no_anchors: Cell::new(false),
            namespace: RefCell::new(None),
            namespace_repository: Cell::new(false),
            seed: Cell::new(2),
            former: RefCell::default(),
        }
    }

    /// The current key of the hub, [`hub_key`] until it changes.
    fn signer(&self) -> Seeded {
        Seeded::new(self.seed.get())
    }

    /// Changes the key of the hub to the one of `seed`, as an operator does (ADR-026): the old
    /// key becomes a former key for the record entries that it signed since the last change, at
    /// least one.
    fn rotate(&self, seed: u8) {
        let last = self.entries().last().map_or(0, RecordEntry::number);
        let mut former = self.former.borrow_mut();
        let first = former.last().map_or(1, |key| key.last() + 1);
        let key = crate::protocol::FormerKey::try_new(first, last, self.signer().public());
        former.push(key.unwrap());
        self.seed.set(seed);
    }

    /// The clock of the hub, one second further for every call.
    fn tick(&self) -> i64 {
        self.time.set(self.time.get() + 1);
        self.time.get()
    }

    fn entries(&self) -> Vec<RecordEntry> {
        read_record(&self.record.borrow().0).unwrap()
    }

    fn chain(&self) -> Chain {
        let mut chain = Chain::new(repository_id());
        for entry in self.entries() {
            chain.accept(&entry).unwrap();
        }
        chain
    }

    fn branch(&self, name: &str) -> Option<CommitId> {
        self.repository.refs().branch(&branch(name)).unwrap()
    }

    /// Accepts a ref update as the hub does, past the transport: another writer.
    fn accept(&self, update: &RefUpdate) -> Result<RecordEntry, AcceptError> {
        let hub = address();
        let signer = if self.rogue.get() {
            stranger()
        } else {
            self.signer()
        };
        let mut record = self.record.borrow_mut();
        let mut statements = self.statements.borrow_mut();
        let namespace = self.namespace.borrow();
        let mut context =
            AcceptContext::new(&hub, repository_id(), &mut *record, self.tick(), &signer)
                .with_statements(&mut *statements);
        if let Some(namespace) = namespace.as_ref() {
            context = context.with_namespace(namespace);
        }
        if self.namespace_repository.get() {
            context = context.with_namespace_repository();
        }
        self.repository.accept_ref_update(update, context)
    }

    /// Submits a statement as the hub accepts it.
    fn submit(&self, statement: &Statement) {
        let hub = address();
        let signer = self.signer();
        let mut record = self.record.borrow_mut();
        let mut statements = self.statements.borrow_mut();
        let context = AcceptContext::new(&hub, repository_id(), &mut *record, self.tick(), &signer);
        self.repository
            .accept_statement(statement, context, &mut *statements)
            .unwrap();
    }

    /// The move of `reference` to `new` from the state that the record leaves it in.
    fn move_of(&self, reference: &str, new: CommitId, evidence: Option<StatementHash>) -> Move {
        let chain = self.chain();
        let reference = name(reference);
        Move::try_new(
            reference.clone(),
            chain.entry_of(&reference),
            chain.commit_of(&reference),
            Some(new),
            evidence,
        )
        .unwrap()
    }
}

use crate::repository::AcceptError;

fn refused(error: impl std::fmt::Display) -> Refusal {
    Refusal::Failed(error.to_string())
}

fn answer_of<E: std::fmt::Display>(error: E, message: Option<ErrorMessage>) -> Refusal {
    match message {
        Some(message) => Refusal::Error(message),
        None => refused(error),
    }
}

impl OtherSide for Hub {
    fn refs(&self) -> Result<RefList, Refusal> {
        let chain = self.chain();
        let signer = self.signer();
        let former = self.former.borrow();
        let former = if former.is_empty() {
            FormerKeys::none()
        } else {
            FormerKeys::sign(repository_id(), &signer.public(), former.clone(), &signer).unwrap()
        };
        let keys = HubKeys::try_new(signer.public(), former).unwrap();
        let namespace = self.namespace.borrow();
        let mut facts = ListFacts::of_chain(&chain, &keys);
        if let Some(namespace) = namespace.as_ref() {
            facts = facts.with_namespace(namespace);
        }
        self.repository.answer_refs(&facts).map_err(refused)
    }

    fn fetch(&self, request: &FetchRequest, stream: &mut dyn Write) -> Result<(), Refusal> {
        self.repository
            .answer_fetch(request, stream)
            .map(|_| ())
            .map_err(|error| {
                let message = error.answer();
                answer_of(error, message)
            })
    }

    fn upload(&self, stream: &mut dyn BufRead) -> Result<(), Refusal> {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        let number = self.uploads.borrow().len();
        self.uploads.borrow_mut().push(bytes.clone());
        if self.broken.borrow().contains(&number) {
            return Err(Refusal::Failed(BROKEN.to_owned()));
        }
        if self.lose.get() > 0 {
            self.lose.set(self.lose.get() - 1);
            return Ok(());
        }
        self.repository
            .receive_objects(bytes.as_slice(), Bounds::default())
            .map(|_| ())
            .map_err(refused)
    }

    fn ref_update(&self, update: &RefUpdate) -> Result<RecordEntry, Refusal> {
        self.updates.set(self.updates.get() + 1);
        let hook = self.before_update.borrow_mut().take();
        if let Some(hook) = hook {
            hook(self);
        }
        if self.always_stale.get() {
            let chain = self.chain();
            let references = update
                .payload()
                .moves()
                .iter()
                .map(|moved| StaleReference {
                    name: moved.name().clone(),
                    entry: chain.entry_of(moved.name()),
                    commit: chain.commit_of(moved.name()),
                })
                .collect();
            let stale = Stale::try_new(references).unwrap();
            return Err(Refusal::Error(ErrorMessage::Stale(stale)));
        }
        self.accept(update).map_err(|error| {
            let message = error.answer();
            answer_of(error, message)
        })
    }

    fn submit_statement(&self, statement: &Statement) -> Result<HeldStatement, Refusal> {
        let hub = address();
        let signer = self.signer();
        let mut record = self.record.borrow_mut();
        let mut statements = self.statements.borrow_mut();
        let context = AcceptContext::new(&hub, repository_id(), &mut *record, self.tick(), &signer);
        self.repository
            .accept_statement(statement, context, &mut *statements)
            .map_err(|error| {
                let message = error.answer();
                answer_of(error, message)
            })
    }

    // The report on what a key did reads the statements and the record (STEMMA-314), the check
    // of the anchors the record (STEMMA-313).
    fn statements(
        &self,
        range: &crate::protocol::held::Range,
    ) -> Result<Vec<HeldStatement>, Refusal> {
        let mut statements = self.statements.borrow_mut();
        crate::repository::held_in(
            &mut *statements,
            range,
            crate::repository::ReadAccess::Granted,
        )
        .map_err(refused)
    }

    fn record(&self, range: &crate::protocol::held::Range) -> Result<Vec<RecordEntry>, Refusal> {
        let mut record = self.record.borrow_mut();
        crate::repository::record_in(&mut *record, range, crate::repository::ReadAccess::Granted)
            .map_err(refused)
    }

    fn anchor(&self, anchor: &Anchor) -> Result<HeldAnchor, Refusal> {
        if self.no_anchors.get() {
            return Err(Refusal::Failed("the anchors are down".to_owned()));
        }
        let hub = address();
        let signer = self.signer();
        let mut record = self.record.borrow_mut();
        let mut anchors = self.anchors.borrow_mut();
        let context = AcceptContext::new(&hub, repository_id(), &mut *record, self.tick(), &signer);
        self.repository
            .accept_anchor(anchor, context, &mut *anchors)
            .map_err(|error| {
                let message = error.answer();
                answer_of(error, message)
            })
    }

    // The reading of the anchors of a log (STEMMA-313); the record above serves it as well.
    fn anchors(
        &self,
        request: &crate::protocol::anchor::AnchorsRequest,
    ) -> Result<Vec<HeldAnchor>, Refusal> {
        let mut anchors = self.anchors.borrow_mut();
        crate::repository::anchors_in(
            &mut *anchors,
            request.log(),
            repository_id(),
            crate::repository::ReadAccess::Granted,
        )
        .map(Option::unwrap_or_default)
        .map_err(refused)
    }
}

type Wire = MemoryTransport<Hub>;

/// What the hub reports for an upload request that [`Hub::broken`] names.
const BROKEN: &str = "the connection broke";

/// What [`After`] runs after the hub answered a ref update.
type Step<'a> = Box<dyn FnOnce(&mut Wire) + 'a>;

/// A transport to the hub that runs a step after the hub answered the ref update and before the
/// clone reads the answer, and that may refuse to carry an upload: what another process of the
/// clone, or a transport that knows no upload, does.
struct After<'a> {
    wire: &'a mut Wire,
    step: Option<Step<'a>>,
    carries_upload: bool,
    receipt: Damage,
}

/// What [`After`] does to the receipt of the hub: nothing, cut it in half (the reader refuses
/// it), or break its body in the middle (it cannot be read).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Damage {
    None,
    Cut,
    Broken,
}

/// A body whose read fails, as a connection that breaks in the middle of an answer.
struct BrokenRead;

impl io::Read for BrokenRead {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::ConnectionReset))
    }
}

impl<'a> After<'a> {
    fn new(wire: &'a mut Wire, step: impl FnOnce(&mut Wire) + 'a) -> Self {
        Self {
            wire,
            step: Some(Box::new(step)),
            carries_upload: true,
            receipt: Damage::None,
        }
    }
}

impl crate::transport::SignIn for After<'_> {
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        self.wire.challenge()
    }

    fn answer_challenge(
        &mut self,
        request: &mut dyn io::Read,
    ) -> Result<crate::transport::SignedIn<'_>, TransportError> {
        self.wire.answer_challenge(request)
    }
}

impl Transport for After<'_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.wire.refs()
    }

    fn fetch(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.fetch(request)
    }

    fn ref_update(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        let read = |mut body: crate::transport::Body<'_>| {
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).unwrap();
            bytes
        };
        let (message, bytes) = match self.wire.ref_update(request)? {
            Answer::Message(body) => (true, read(body)),
            Answer::Error(body) => (false, read(body)),
        };
        if let Some(step) = self.step.take() {
            step(self.wire);
        }
        let half = bytes.len() / 2;
        let body: crate::transport::Body<'_> = match self.receipt {
            Damage::None => Box::new(io::Cursor::new(bytes)),
            Damage::Cut if message => Box::new(io::Cursor::new(bytes[..half].to_vec())),
            Damage::Broken if message => Box::new(io::BufReader::new(
                io::Cursor::new(bytes[..half].to_vec()).chain(BrokenRead),
            )),
            Damage::Cut | Damage::Broken => Box::new(io::Cursor::new(bytes)),
        };
        Ok(if message {
            Answer::Message(body)
        } else {
            Answer::Error(body)
        })
    }

    fn upload(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        if self.carries_upload {
            // A connection that broke is a failure of the carrier, which the transport in
            // memory has no other way to show.
            match self.wire.upload(request) {
                Err(TransportError::NoAnswer { detail }) if detail == BROKEN => Err(
                    TransportError::Carrier(io::Error::new(io::ErrorKind::ConnectionReset, BROKEN)),
                ),
                other => other,
            }
        } else {
            Err(TransportError::Carrier(io::Error::new(
                io::ErrorKind::Unsupported,
                "this transport does not carry an upload",
            )))
        }
    }

    fn anchor(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.anchor(request)
    }

    // The submission of the purge statement of `purge --remote` (STEMMA-389).

    fn submit_statement(
        &mut self,
        request: &mut dyn io::Read,
    ) -> Result<Answer<'_>, TransportError> {
        self.wire.submit_statement(request)
    }

    // The reading requests of a fetch (STEMMA-325).

    fn statements(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.statements(request)
    }

    fn record(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.record(request)
    }
}

/// A hub without a reference, and a clone of it with the remote `origin`.
struct Fixture {
    _dir: TempDir,
    wire: Wire,
    clone: Repository,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new();
        let mut wire = MemoryTransport::new(Hub::new());
        let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
        let (clone, _) = Repository::clone_remote(
            dir.path().join("clone"),
            &InitOptions::default(),
            &origin(),
            &RemoteSetup::new(address),
            &mut wire,
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
        Self {
            _dir: dir,
            wire,
            clone,
        }
    }

    fn hub(&self) -> &Hub {
        self.wire.side()
    }

    /// Stores a commit of `author` with these files and parents in the clone.
    fn commit(&self, author: &str, files: &[(&str, &str)], parents: Vec<CommitId>) -> CommitId {
        let store = self.clone.objects();
        let mut index = Index::new();
        for (path, text) in files {
            let blob = store.put_blob(&Blob::new(*text)).unwrap();
            index.insert(*path, FileMode::File, blob).unwrap();
        }
        let commit = Commit::try_new(
            index.write_tree(store).unwrap(),
            parents,
            ChangeId::generate().unwrap(),
            human(author),
            1,
            "a commit",
        )
        .unwrap();
        store.put_commit(&commit).unwrap()
    }

    /// Sets a local branch of the clone.
    fn set(&self, name: &str, commit: CommitId) {
        let current = self.clone.refs().branch(&branch(name)).unwrap();
        let operation = OperationName::try_new("branch").unwrap();
        self.clone
            .update_branch(
                &operation,
                &branch(name),
                current,
                commit,
                &human("daniel"),
                &AllowAll,
            )
            .unwrap();
    }

    /// The root of `main`: the register, the policy, and one file.
    fn root(&self) -> CommitId {
        let register = register_of().encode();
        self.commit(
            "daniel",
            &[
                (register::FILE, register.as_str()),
                (policy::FILE_NAME, POLICY),
                ("src/lib.rs", "pub fn one() {}\n"),
            ],
            vec![],
        )
    }

    /// The files of the root with `more` beside them.
    fn files_with<'a>(
        &self,
        register: &'a str,
        more: &[(&'a str, &'a str)],
    ) -> Vec<(&'a str, &'a str)> {
        let mut files = vec![
            (register::FILE, register),
            (policy::FILE_NAME, POLICY),
            ("src/lib.rs", "pub fn one() {}\n"),
        ];
        files.extend_from_slice(more);
        files
    }

    fn push_by(
        &mut self,
        signer: &Seeded,
        targets: &[PushTarget],
        piece: u64,
    ) -> Result<Option<Pushed>, PushError> {
        let mut wire = After::new(&mut self.wire, |_: &mut Wire| {});
        self.clone.push_with(
            &origin(),
            &address(),
            targets,
            &mut wire,
            signer,
            &human("daniel"),
            &AllowAll,
            piece,
        )
    }

    fn push(&mut self, reference: &str, commit: CommitId) -> Result<Option<Pushed>, PushError> {
        let target = PushTarget::new(name(reference), Some(commit));
        self.push_by(&daniel(), &[target], PIECE_BYTES)
    }

    fn remote(&self, reference: &str) -> Option<RemoteRef> {
        self.clone
            .refs()
            .remote_ref(&remote_ref_name(&origin(), &name(reference)))
            .unwrap()
    }

    fn local(&self, name: &str) -> Option<CommitId> {
        self.clone.refs().branch(&branch(name)).unwrap()
    }

    /// The entries `push` of the log of the clone.
    fn push_entries(&self) -> Vec<Entry> {
        self.clone
            .oplog()
            .entries()
            .unwrap()
            .into_iter()
            .filter(|entry| {
                entry
                    .change()
                    .is_some_and(|c| c.operation().as_str() == PUSH)
            })
            .collect()
    }
}

/// A line of `count` commits on `base`, the last one first.
fn line(f: &Fixture, base: CommitId, count: usize) -> Vec<CommitId> {
    let register = register_of().encode();
    let mut commits = vec![base];
    for n in 0..count {
        let text = format!("commit {n}\n{}", "x".repeat(4000));
        let path = format!("src/{n}.rs");
        let files = f.files_with(&register, &[(path.as_str(), text.as_str())]);
        let parent = *commits.last().unwrap();
        commits.push(f.commit("daniel", &files, vec![parent]));
    }
    commits.remove(0);
    commits.reverse();
    commits
}

// The push.

#[test]
fn a_first_push_moves_the_remote_reference_after_the_receipt_and_writes_one_entry() {
    let mut f = Fixture::new();
    let root = f.root();

    let pushed = f.push("heads/main", root).unwrap().unwrap();

    // The hub moved, and the clone followed the receipt.
    assert_eq!(f.hub().branch("main"), Some(root));
    let receipt = &pushed.receipt;
    assert_eq!(receipt.number(), 1);
    assert_eq!(
        f.remote("heads/main"),
        Some(RemoteRef {
            commit: root,
            entry: receipt.hash()
        })
    );
    // One entry `push` with the remote reference and the receipt.
    let entry = pushed.entry.unwrap();
    let change = entry.change().unwrap();
    assert_eq!(change.operation().as_str(), PUSH);
    assert!(change.branches().is_empty());
    let [(moved_name, moved)] = change.remotes() else {
        panic!("{:?}", change.remotes());
    };
    assert_eq!(moved_name, &remote_ref_name(&origin(), &name("heads/main")));
    assert_eq!(moved.before(), None);
    assert_eq!(
        change.receipt(),
        Some(&Receipt {
            number: 1,
            hash: receipt.hash()
        })
    );
    // The entry reads back from the log as it was written, and the format knows it.
    assert_eq!(f.clone.oplog().read(entry.number()).unwrap(), entry);
    assert_eq!(
        std::fs::read_to_string(f.clone.metadata_dir().join("format")).unwrap(),
        "stemma-repository 28\n"
    );
    // The upload was one piece, and the anchor of the entry is confirmed and kept.
    assert_eq!(pushed.uploaded.passes, 1);
    assert_eq!(pushed.uploaded.pieces, 1);
    assert_eq!(pushed.uploaded.sent.commits, 1);
    let held = pushed.anchor.unwrap();
    assert!(held.is_confirmed());
    assert_eq!(held.tip().number, entry.number());
    assert_eq!(f.clone.last_confirmation(&origin()).unwrap(), Some(held));
}

#[test]
fn a_push_without_new_objects_sends_no_upload() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let uploads = f.hub().uploads.borrow().len();

    let pushed = f.push("heads/feature", root).unwrap().unwrap();

    assert_eq!(f.hub().uploads.borrow().len(), uploads);
    assert_eq!(pushed.uploaded, Uploaded::default());
    assert_eq!(f.hub().branch("feature"), Some(root));
    assert_eq!(f.remote("heads/feature").unwrap().commit, root);
}

#[test]
fn a_push_of_what_the_remote_references_hold_sends_nothing() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let (updates, entries) = (
        f.hub().updates.get(),
        f.clone.oplog().entries().unwrap().len(),
    );

    assert!(f.push("heads/main", root).unwrap().is_none());

    assert_eq!(f.hub().updates.get(), updates);
    assert_eq!(f.clone.oplog().entries().unwrap().len(), entries);
}

#[test]
fn a_push_uploads_only_what_the_remote_references_do_not_reach_in_pieces_at_commits() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let commits = line(&f, root, 3);
    let before = f.hub().uploads.borrow().len();

    // A bound of one byte makes every commit a piece of its own.
    let target = PushTarget::new(name("heads/work"), Some(commits[0]));
    let pushed = f.push_by(&daniel(), &[target], 1).unwrap().unwrap();

    assert_eq!(pushed.uploaded.pieces, 3);
    assert_eq!(pushed.uploaded.sent.commits, 3);
    assert_eq!(f.hub().uploads.borrow().len(), before + 3);
    // The root is on the hub already: no piece carries it.
    assert_eq!(f.hub().branch("work"), Some(commits[0]));
}

#[test]
fn an_interrupted_upload_goes_on_at_the_first_piece_that_was_not_confirmed() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let commits = line(&f, root, 3);
    let before = f.hub().uploads.borrow().len();
    // The second piece breaks once.
    f.hub().broken.borrow_mut().insert(before + 1);

    let target = PushTarget::new(name("heads/work"), Some(commits[0]));
    let pushed = f.push_by(&daniel(), &[target], 1).unwrap().unwrap();

    let uploads = f.hub().uploads.borrow();
    let sent = &uploads[before..];
    assert_eq!(sent.len(), 4);
    // The first piece went once; the second went again after it broke.
    assert_eq!(sent[1], sent[2]);
    assert_ne!(sent[0], sent[1]);
    assert_eq!(sent.iter().filter(|piece| **piece == sent[0]).count(), 1);
    assert_eq!(pushed.uploaded.pieces, 3);
    assert_eq!(pushed.uploaded.repeated, 1);
    assert_eq!(f.hub().branch("work"), Some(commits[0]));
}

#[test]
fn an_upload_that_keeps_failing_moves_nothing_and_the_next_push_completes() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let commits = line(&f, root, 3);
    let before = f.hub().uploads.borrow().len();
    let entries = f.clone.oplog().entries().unwrap().len();
    f.hub()
        .broken
        .borrow_mut()
        .extend([before + 1, before + 2, before + 3]);
    let target = PushTarget::new(name("heads/work"), Some(commits[0]));

    let error = f
        .push_by(&daniel(), std::slice::from_ref(&target), 1)
        .unwrap_err();

    assert!(
        matches!(error, PushError::Upload { confirmed: 1, .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("1 confirmed pieces"), "{error}");
    assert_eq!(f.hub().updates.get(), 1);
    assert_eq!(f.hub().branch("work"), None);
    assert_eq!(f.remote("heads/work"), None);
    assert_eq!(f.clone.oplog().entries().unwrap().len(), entries);

    // The next push sends the upload again, and it passes.
    f.hub().broken.borrow_mut().clear();
    f.push_by(&daniel(), &[target], 1).unwrap().unwrap();
    assert_eq!(f.hub().branch("work"), Some(commits[0]));
    assert_eq!(f.remote("heads/work").unwrap().commit, commits[0]);
}

#[test]
fn a_refusal_for_want_of_objects_uploads_once_more_and_then_gives_up() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let commits = line(&f, root, 1);
    // The hub confirms the first upload and loses its objects.
    f.hub().lose.set(1);

    let pushed = f.push("heads/work", commits[0]).unwrap().unwrap();

    assert_eq!(pushed.uploaded.passes, 2);
    assert_eq!(f.hub().branch("work"), Some(commits[0]));

    // A hub that loses every upload is refused after the second, and nothing moves.
    let more = line(&f, commits[0], 1);
    f.hub().lose.set(2);
    let error = f.push("heads/work", more[0]).unwrap_err();
    let PushError::Refused(ErrorMessage::Refused(refused)) = &error else {
        panic!("{error:?}");
    };
    assert!(refused.wants_upload());
    assert_eq!(f.hub().branch("work"), Some(commits[0]));
    assert_eq!(f.remote("heads/work").unwrap().commit, commits[0]);
}

#[test]
fn a_refused_push_moves_nothing() {
    let mut f = Fixture::new();
    let root = f.root();

    let target = PushTarget::new(name("heads/main"), Some(root));
    let error = f.push_by(&stranger(), &[target], PIECE_BYTES).unwrap_err();

    assert!(
        matches!(error, PushError::Refused(ErrorMessage::Refused(_))),
        "{error:?}"
    );
    assert!(error.receipt().is_none());
    assert_eq!(f.hub().branch("main"), None);
    assert_eq!(f.remote("heads/main"), None);
    assert!(f.push_entries().is_empty());
}

#[test]
fn a_stale_push_moves_nothing_names_the_state_on_the_hub_and_is_not_repeated() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    // Another writer sets `feature` on the hub, which the clone has not fetched.
    let other = line(&f, root, 1)[0];
    let stream = {
        let tips = [other].into_iter().collect();
        let had = [root].into_iter().collect();
        let mut upload = f.clone.upload_of(&tips, &had).unwrap();
        upload.next_piece(PIECE_BYTES).unwrap().unwrap().bytes
    };
    f.hub()
        .repository
        .receive_objects(stream.as_slice(), Bounds::default())
        .unwrap();
    let moved = f.hub().move_of("heads/feature", other, None);
    let update = RefUpdatePayload::try_new(address(), repository_id(), vec![moved], mia().public())
        .unwrap()
        .sign(&mia())
        .unwrap();
    let theirs = f.hub().accept(&update).unwrap();
    let updates = f.hub().updates.get();

    let error = f.push("heads/feature", root).unwrap_err();

    let PushError::Stale { stale, sent } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        stale.references(),
        [StaleReference {
            name: name("heads/feature"),
            entry: Some(theirs.hash()),
            commit: Some(other),
        }]
    );
    // The update expected `feature` to be absent on the hub.
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].name(), &name("heads/feature"));
    assert_eq!(sent[0].old_commit(), None);
    assert_eq!(sent[0].previous(), None);
    // One update, and nothing moved on either side.
    assert_eq!(f.hub().updates.get(), updates + 1);
    assert_eq!(f.hub().branch("feature"), Some(other));
    assert_eq!(f.remote("heads/feature"), None);
}

#[test]
fn a_stale_push_names_what_it_sent_when_a_fetch_moved_the_remote_reference_meanwhile() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let pushed = f.push("heads/feature", root).unwrap().unwrap();
    let sent_entry = pushed.receipt.hash();
    // Another process of the same writer moves `feature` on the hub (the lease of the first push
    // keeps others out), and the clone has not fetched it.
    let other = line(&f, root, 1)[0];
    let stream = {
        let tips = [other].into_iter().collect();
        let had = [root].into_iter().collect();
        let mut upload = f.clone.upload_of(&tips, &had).unwrap();
        upload.next_piece(PIECE_BYTES).unwrap().unwrap().bytes
    };
    f.hub()
        .repository
        .receive_objects(stream.as_slice(), Bounds::default())
        .unwrap();
    let moved = f.hub().move_of("heads/feature", other, None);
    let update =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap()
            .sign(&daniel())
            .unwrap();
    let theirs = f.hub().accept(&update).unwrap();
    let mine = line(&f, root, 2)[0];
    // A fetch of another process of the clone moves the remote reference after the update was
    // built and before the clone reads the stale answer.
    let clone = &f.clone;
    let mut after = After::new(&mut f.wire, |wire: &mut Wire| {
        clone
            .fetch(&origin(), wire, &human("daniel"), &AllowAll)
            .unwrap();
    });

    let target = PushTarget::new(name("heads/feature"), Some(mine));
    let error = clone
        .push_with(
            &origin(),
            &address(),
            &[target],
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            PIECE_BYTES,
        )
        .unwrap_err();
    drop(after);

    let PushError::Stale { stale, sent } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(stale.references()[0].entry, Some(theirs.hash()));
    // The moves are those that the update sent, not the remote reference that the fetch moved.
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].old_commit(), Some(root));
    assert_eq!(sent[0].previous(), Some(sent_entry));
    assert_eq!(
        f.remote("heads/feature"),
        Some(RemoteRef {
            commit: other,
            entry: theirs.hash()
        })
    );
}

#[test]
fn a_receipt_of_another_key_moves_nothing_in_the_clone() {
    let mut f = Fixture::new();
    let root = f.root();
    f.hub().rogue.set(true);

    let error = f.push("heads/main", root).unwrap_err();

    assert!(
        matches!(error, PushError::Receipt(ReceiptError::OtherKey)),
        "{error:?}"
    );
    assert_eq!(f.remote("heads/main"), None);
    assert!(f.push_entries().is_empty());
}

#[test]
fn a_push_is_refused_without_a_remote_or_by_the_authorizer() {
    let mut f = Fixture::new();
    let root = f.root();
    let target = PushTarget::new(name("heads/main"), Some(root));
    let other = RemoteName::try_new("other").unwrap();
    let error = f
        .clone
        .push(
            &other,
            &address(),
            std::slice::from_ref(&target),
            &mut f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap_err();
    assert!(matches!(error, PushError::NoSuchRemote(_)), "{error:?}");

    struct DenyPush;
    impl Authorizer for DenyPush {
        fn authorize(&self, _: &Actor, operation: &OperationName, _: &str) -> crate::Decision {
            if operation.as_str() == PUSH {
                crate::Decision::Deny
            } else {
                crate::Decision::Allow
            }
        }
    }
    let error = f
        .clone
        .push(
            &origin(),
            &address(),
            &[target.clone(), target],
            &mut f.wire,
            &daniel(),
            &human("daniel"),
            &DenyPush,
        )
        .unwrap_err();
    assert!(
        matches!(error, PushError::Update(UpdateError::Denied { .. })),
        "{error:?}"
    );
    assert_eq!(f.hub().updates.get(), 0);
}

// The entry `push`.

#[test]
fn the_entry_push_names_a_receipt_and_no_other_entry_names_one() {
    let receipt = Receipt {
        number: 3,
        hash: "b3:0000000000000000000000000000000000000000000000000000000000000000"
            .parse()
            .unwrap(),
    };
    let commit = CommitId::new(
        "b3:1111111111111111111111111111111111111111111111111111111111111111"
            .parse()
            .unwrap(),
    );
    let remote = vec![(
        remote_ref_name(&origin(), &name("heads/main")),
        Moved::from_to(
            None,
            Some(RemoteRef {
                commit,
                entry: receipt.hash,
            }),
        ),
    )];
    // A push names a pointer that it moved.
    assert_eq!(
        Change::try_new_push(1, human("daniel"), vec![], vec![], receipt),
        Err(crate::oplog::EntryError::NoChange)
    );
    let zero = Receipt {
        number: 0,
        ..receipt
    };
    assert_eq!(
        Change::try_new_push(1, human("daniel"), vec![], remote.clone(), zero),
        Err(crate::oplog::EntryError::PushReceipt)
    );
    // A change of the operation `push` without a receipt is refused.
    let operation = OperationName::try_new(PUSH).unwrap();
    assert_eq!(
        Change::try_new_with_remotes(1, human("daniel"), operation, remote.clone()),
        Err(crate::oplog::EntryError::PushReceipt)
    );
    let change = Change::try_new_push(1, human("daniel"), vec![], remote, receipt).unwrap();
    assert_eq!(change.receipt(), Some(&receipt));
}

#[test]
fn the_reader_refuses_a_receipt_out_of_place() {
    let mut f = Fixture::new();
    let root = f.root();
    let entry = f.push("heads/main", root).unwrap().unwrap().entry.unwrap();
    let path = f
        .clone
        .metadata_dir()
        .join("oplog")
        .join(format!("{:012}", entry.number()));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.ends_with(&format!(
        "receipt 1 {}\n",
        entry.change().unwrap().receipt().unwrap().hash
    )));
    crate::oplog::Entry::parse(text.as_bytes()).unwrap();
    let receipt_line = text.lines().last().unwrap().to_owned();
    for broken in [
        // A line after the receipt.
        format!(
            "{text}receipt 1 {}\n",
            receipt_line.split(' ').nth(2).unwrap()
        ),
        // No receipt.
        text.replace(&format!("{receipt_line}\n"), ""),
        // A receipt with 0 and one that is no number.
        text.replace("receipt 1 ", "receipt 0 "),
        text.replace("receipt 1 ", "receipt 01 "),
        text.replace("receipt 1 ", "receipt one "),
        // A receipt of another operation.
        text.replace("operation push", "operation fetch"),
    ] {
        assert!(
            crate::oplog::Entry::parse(broken.as_bytes()).is_err(),
            "{broken}"
        );
    }
    assert!(matches!(
        f.clone.oplog().read(entry.number()).unwrap().record(),
        Record::Change(_)
    ));
}

// The merge with a remote.

/// A clone whose `main` and `feature` are on the hub, with a pull request of Mia open on
/// `feature`, checked by Ana, in the clone and on the hub alike.
struct Merging {
    f: Fixture,
    root: CommitId,
    head: CommitId,
    number: u64,
    opening: StatementHash,
}

impl Merging {
    fn new() -> Self {
        Self::with_branch(true)
    }

    /// As [`new`](Self::new), and with `local` false the clone has no local branch `feature`:
    /// the head is only the remote reference that the push left (STEMMA-464).
    fn with_branch(local: bool) -> Self {
        let mut f = Fixture::new();
        let register = register_of().encode();
        let root = f.root();
        let files = f.files_with(&register, &[("docs/a.md", "a\n")]);
        let head = f.commit("mia", &files, vec![root]);
        f.set("main", root);
        if local {
            f.set("feature", head);
        }
        f.push("heads/main", root).unwrap().unwrap();
        let target = PushTarget::new(name("heads/feature"), Some(head));
        f.push_by(&mia(), &[target], PIECE_BYTES).unwrap().unwrap();

        let opening =
            Opening::try_new(Some(repository_id()), branch("feature"), head, vec![], None).unwrap();
        let statement = Statement::sign(Body::Opening(opening), &mia()).unwrap();
        let entry =
            PullEntry::open(now(), human("mia"), branch("feature"), head, vec![], None).unwrap();
        let number = by_hand::pull_naming(&f.clone, &human("mia"), entry, &statement).number();
        f.hub().submit(&statement);
        let checked =
            Checked::try_new(Some(repository_id()), head, Some(root), CheckResult::Pass).unwrap();
        let check = Statement::sign(Body::Check(checked), &ana()).unwrap();
        by_hand::check_naming(
            &f.clone,
            &human("ana"),
            now(),
            (head, Some(root), CheckResult::Pass),
            &check,
        );
        f.hub().submit(&check);
        Self {
            f,
            root,
            head,
            number,
            opening: statement.hash(),
        }
    }

    /// The approval of `bot` in the clone, and on the hub if `on_hub`.
    fn approve(&self, on_hub: bool) {
        let approval = Approval::new(Some(repository_id()), self.opening, self.head);
        let statement = Statement::sign(Body::Approval(approval), &bot()).unwrap();
        let entry = PullEntry::approve(now(), bot_actor(), self.number, self.head).unwrap();
        by_hand::pull_naming(&self.f.clone, &bot_actor(), entry, &statement);
        if on_hub {
            self.f.hub().submit(&statement);
        }
    }

    fn merge(&mut self) -> Result<RemoteMerge, RemoteMergeError> {
        let mode = Mode::Enforcing(register_of());
        self.f.clone.merge_gate_remote(
            self.number,
            &mode,
            &origin(),
            &address(),
            &mut self.f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
    }

    /// The entries that record the merge of the pull request: `pr-merge`, or an entry `fetch`
    /// that named the merge of the record first (STEMMA-325).
    fn merge_records(&self) -> usize {
        let fetched = self
            .f
            .clone
            .oplog()
            .entries()
            .unwrap()
            .iter()
            .filter_map(|entry| entry.change().map(|change| change.merges().to_vec()))
            .flatten()
            .filter(|merge| merge.pull == self.opening)
            .count();
        self.pr_merges() + fetched
    }

    fn pr_merges(&self) -> usize {
        self.f
            .clone
            .oplog()
            .entries()
            .unwrap()
            .iter()
            .filter(|entry| matches!(entry.record(), Record::Pull(pull) if pull.kind() == crate::oplog::PullKind::Merge))
            .count()
    }
}

#[test]
fn a_merge_that_the_hub_accepts_moves_main_only_after_the_receipt() {
    let mut m = Merging::new();
    m.approve(true);

    let merged = m.merge().unwrap();

    assert_eq!(merged.attempts, 1);
    assert!(!merged.repaired);
    assert_eq!(merged.tip, m.root);
    // The hub accepted `M` with the opening as evidence, and the clone followed the receipt.
    let receipt = merged.receipt.unwrap();
    let [moved] = receipt.update().payload().moves() else {
        panic!("one move");
    };
    assert_eq!(moved.evidence(), Some(m.opening));
    assert_eq!(m.f.hub().branch("main"), Some(merged.commit));
    assert_eq!(m.f.local("main"), Some(merged.commit));
    assert_eq!(
        m.f.remote("heads/main"),
        Some(RemoteRef {
            commit: merged.commit,
            entry: receipt.hash()
        })
    );
    // One entry `push` moved both, then `pr-merge`.
    let pushed = merged.pushed.unwrap();
    let change = pushed.change().unwrap();
    assert_eq!(change.operation().as_str(), PUSH);
    assert_eq!(
        change.branches(),
        [(
            branch("main"),
            Moved::from_to(Some(m.root), Some(merged.commit))
        )]
    );
    assert_eq!(change.remotes().len(), 1);
    assert_eq!(change.receipt().unwrap().number, receipt.number());
    assert!(merged.merged.number() > pushed.number());
    assert_eq!(m.pr_merges(), 1);
    assert!(merged.anchor.unwrap().unwrap().is_confirmed());
    // `M` has the single parent `T`.
    let commit =
        m.f.clone
            .objects()
            .get_commit(&merged.commit)
            .unwrap()
            .unwrap();
    assert_eq!(commit.parents(), [m.root]);
}

#[test]
fn a_merge_without_a_local_branch_takes_the_head_from_the_remote_reference() {
    let mut m = Merging::with_branch(false);
    m.approve(true);
    assert_eq!(m.f.local("feature"), None);
    assert_eq!(m.f.remote("heads/feature").unwrap().commit, m.head);

    let merged = m.merge().unwrap();

    assert!(!merged.repaired);
    assert_eq!(m.f.hub().branch("main"), Some(merged.commit));
    assert_eq!(m.f.local("main"), Some(merged.commit));
    assert_eq!(m.pr_merges(), 1);
    // The merge made no local branch of the pull request.
    assert_eq!(m.f.local("feature"), None);
    let tree = |commit: &CommitId| {
        m.f.clone
            .objects()
            .get_commit(commit)
            .unwrap()
            .unwrap()
            .tree()
    };
    assert_eq!(tree(&merged.commit), tree(&m.head));
}

/// Pushes a second change of Mia, of level 2, to `other` on the hub, and gives it a
/// reservation in the clone ([`reserve`]). The clone has no local branch `other`, only the
/// remote reference that the push left. Returns the head of `other` and the hash of its opening.
fn reserve_other(m: &mut Merging) -> (CommitId, StatementHash) {
    let other = other_change(m);
    let target = PushTarget::new(name("heads/other"), Some(other));
    m.f.push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    (other, reserve(m, other, true))
}

/// A change of Mia on the root that touches `src/`, so of level 2.
fn other_change(m: &Merging) -> CommitId {
    let register = register_of().encode();
    let files = [
        (register::FILE, register.as_str()),
        (policy::FILE_NAME, POLICY),
        ("src/lib.rs", "pub fn two() {}\n"),
    ];
    m.f.commit("mia", &files, vec![m.root])
}

/// Opens a pull request of Mia on `other` with the head `other`, in the clone and, with
/// `on_hub`, on the hub of `origin`, and gives it a reservation in the clone: three passing runs
/// of Ana on other bases than the tip, the last one 1700 seconds after the one before it, so
/// that its window lasts about 52 minutes past now. Returns the hash of the opening.
fn reserve(m: &Merging, other: CommitId, on_hub: bool) -> StatementHash {
    let register = register_of().encode();
    let opened = now() - 2_000;
    let opening =
        Opening::try_new(Some(repository_id()), branch("other"), other, vec![], None).unwrap();
    let statement = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry =
        PullEntry::open(opened, human("mia"), branch("other"), other, vec![], None).unwrap();
    by_hand::pull_naming(&m.f.clone, &human("mia"), entry, &statement);
    if on_hub {
        m.f.hub().submit(&statement);
    }
    let bases = [
        m.head,
        m.f.commit(
            "daniel",
            &m.f.files_with(&register, &[("docs/x.md", "x\n")]),
            vec![m.root],
        ),
        m.f.commit(
            "daniel",
            &m.f.files_with(&register, &[("docs/y.md", "y\n")]),
            vec![m.root],
        ),
    ];
    for (base, time) in bases
        .into_iter()
        .zip([opened + 10, opened + 20, opened + 1_720])
    {
        let checked =
            Checked::try_new(Some(repository_id()), other, Some(base), CheckResult::Pass).unwrap();
        let check = Statement::sign(Body::Check(checked), &ana()).unwrap();
        by_hand::check_naming(
            &m.f.clone,
            &human("ana"),
            time,
            (other, Some(base), CheckResult::Pass),
            &check,
        );
    }
    statement.hash()
}

#[test]
fn a_reservation_of_a_pull_request_that_the_clone_only_fetched_holds_the_merge_back() {
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let (other, holder) = reserve_other(&mut m);
    assert_eq!(m.f.local("other"), None);
    assert_eq!(m.f.remote("heads/other").unwrap().commit, other);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    // The reservation counts by the remote reference of `other` (STEMMA-486), as the hub counts
    // it by its branch, and the clone refuses before it sends anything.
    assert!(
        matches!(&error, RemoteMergeError::Gate(gate)
            if matches!(**gate, GateError::Paused {
                number,
                pause: crate::repository::Pause::Reserved { opening, .. },
            } if number == m.number && opening == holder)),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.hub().branch("main"), Some(m.root));
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn a_moved_local_branch_of_another_pull_request_does_not_hide_its_reservation() {
    // The local branch `other` has moved away from the opening, while the hub still has `other`
    // at it: the hub counts the reservation by its branch, and so does the clone (STEMMA-486).
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let (other, holder) = reserve_other(&mut m);
    m.f.set("other", m.root);
    assert_eq!(m.f.remote("heads/other").unwrap().commit, other);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(&error, RemoteMergeError::Gate(gate)
            if matches!(**gate, GateError::Paused {
                pause: crate::repository::Pause::Reserved { opening, .. },
                ..
            } if opening == holder)),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.hub().branch("main"), Some(m.root));
}

#[test]
fn a_stale_local_branch_of_another_pull_request_holds_no_reservation() {
    // The local branch `other` still names the opening, but Mia pushed past it, so the hub's
    // `other` moved away from the opening: the change cannot land as it is, and the hub would
    // accept the merge. The stale local branch must not hold it back in the clone (STEMMA-486).
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let (other, _) = reserve_other(&mut m);
    m.f.set("other", other);
    let register = register_of().encode();
    let files = [
        (register::FILE, register.as_str()),
        (policy::FILE_NAME, POLICY),
        ("src/lib.rs", "pub fn three() {}\n"),
    ];
    let later = m.f.commit("mia", &files, vec![other]);
    let target = PushTarget::new(name("heads/other"), Some(later));
    m.f.push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    assert_eq!(m.f.local("other"), Some(other));
    assert_eq!(m.f.remote("heads/other").unwrap().commit, later);

    let merged = m.merge().unwrap();

    assert_eq!(m.f.hub().branch("main"), Some(merged.commit));
    assert_eq!(m.f.local("main"), Some(merged.commit));
    assert_eq!(m.pr_merges(), 1);
}

/// Adds the remote `mirror` of the clone on a hub of its own with the same repository, and
/// pushes `main` at the root and `other` at `other` there. Returns the name of the remote.
fn mirror_with_other(m: &mut Merging, other: CommitId) -> RemoteName {
    let mirror = RemoteName::try_new("mirror").unwrap();
    let mut wire = MemoryTransport::new(Hub::new());
    let setup = RemoteSetup::new(
        RemoteAddress::try_new("https://hub.example/talent-factory/mirror").unwrap(),
    );
    m.f.clone
        .add_remote(&mirror, &setup, &mut wire, &human("daniel"), &AllowAll)
        .unwrap();
    for (signer, reference, commit) in [
        (daniel(), "heads/main", m.root),
        (mia(), "heads/other", other),
    ] {
        let target = PushTarget::new(name(reference), Some(commit));
        m.f.clone
            .push_with(
                &mirror,
                &address(),
                &[target],
                &mut wire,
                &signer,
                &human("daniel"),
                &AllowAll,
                PIECE_BYTES,
            )
            .unwrap()
            .unwrap();
    }
    let on_mirror = remote_ref_name(&mirror, &name("heads/other"));
    let found = m.f.clone.refs().remote_ref(&on_mirror).unwrap().unwrap();
    assert_eq!(found.commit, other);
    mirror
}

#[test]
fn a_branch_of_another_remote_holds_no_reservation_for_the_merge() {
    // Only the hub `mirror` has `other` at the opening; the hub of `origin`, where the merge
    // goes, has no such branch, so it counts no reservation, and neither does the clone.
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let other = other_change(&m);
    mirror_with_other(&mut m, other);
    reserve(&m, other, false);
    assert_eq!(m.f.remote("heads/other"), None);

    let merged = m.merge().unwrap();

    assert_eq!(m.f.hub().branch("main"), Some(merged.commit));
    assert_eq!(m.pr_merges(), 1);
}

/// Opens, checks and approves a pull request without a hub on the local branch `topic`, a
/// change of level 0, so that only a bound holds back its merge with the local gate. Returns
/// its number.
fn local_pull(m: &Merging) -> u64 {
    let register = register_of().encode();
    let files = m.f.files_with(&register, &[("docs/t.md", "t\n")]);
    let topic = m.f.commit("mia", &files, vec![m.root]);
    m.f.set("topic", topic);
    let opening = Opening::try_new(None, branch("topic"), topic, vec![], None).unwrap();
    let statement = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry = PullEntry::open(now(), human("mia"), branch("topic"), topic, vec![], None).unwrap();
    let number = by_hand::pull_naming(&m.f.clone, &human("mia"), entry, &statement).number();
    let checked = Checked::try_new(None, topic, Some(m.root), CheckResult::Pass).unwrap();
    let check = Statement::sign(Body::Check(checked), &ana()).unwrap();
    by_hand::check_naming(
        &m.f.clone,
        &human("ana"),
        now(),
        (topic, Some(m.root), CheckResult::Pass),
        &check,
    );
    let approval = Approval::new(None, statement.hash(), topic);
    let approved = Statement::sign(Body::Approval(approval), &bot()).unwrap();
    let entry = PullEntry::approve(now(), bot_actor(), number, topic).unwrap();
    by_hand::pull_naming(&m.f.clone, &bot_actor(), entry, &approved);
    number
}

/// The merge of the pull request `number` with the local gate.
fn merge_locally(m: &Merging, number: u64) -> Result<crate::repository::GateMerge, GateError> {
    let mode = Mode::Enforcing(register_of());
    m.f.clone
        .merge_gate_by_policy(number, &mode, &human("daniel"), &AllowAll)
}

fn reserved_by(error: &GateError, holder: StatementHash) -> bool {
    matches!(error, GateError::Paused {
        pause: crate::repository::Pause::Reserved { opening, .. },
        ..
    } if *opening == holder)
}

#[test]
fn the_local_gate_counts_the_reservation_of_a_pull_request_that_the_clone_only_fetched() {
    // A pull request without a hub merges with the local gate. The pull request of the hub on
    // `other`, which the clone only fetched, holds its reservation there as well (STEMMA-486).
    let mut m = Merging::with_branch(false);
    let number = local_pull(&m);
    let (_, holder) = reserve_other(&mut m);
    assert_eq!(m.f.local("other"), None);

    let error = merge_locally(&m, number).unwrap_err();

    assert!(reserved_by(&error, holder), "{error:?}");
    assert_eq!(m.f.local("main"), Some(m.root));
}

#[test]
fn the_local_gate_reads_a_local_branch_of_another_pull_request_first() {
    // The local gate has no hub to agree with: a local branch `other` that moved away from the
    // opening comes before the remote reference, and the change holds no reservation here.
    let mut m = Merging::with_branch(false);
    let number = local_pull(&m);
    let (other, _) = reserve_other(&mut m);
    m.f.set("other", m.root);
    assert_eq!(m.f.remote("heads/other").unwrap().commit, other);

    let merged = merge_locally(&m, number).unwrap();

    assert_eq!(m.f.local("main"), Some(merged.commit));
}

#[test]
fn the_local_gate_counts_two_fetched_pull_requests_of_one_branch_name() {
    // `origin` has `other` at the head of a pull request with a reservation, `mirror` has a
    // branch of the same name at the head of a later pull request without one. Both count, so
    // the later one does not hide the reservation of the first.
    let mut m = Merging::with_branch(false);
    let number = local_pull(&m);
    let (first, holder) = reserve_other(&mut m);
    let second = other_change(&m);
    assert_ne!(first, second);
    mirror_with_other(&mut m, second);
    let opening =
        Opening::try_new(Some(repository_id()), branch("other"), second, vec![], None).unwrap();
    let statement = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let entry =
        PullEntry::open(now(), human("mia"), branch("other"), second, vec![], None).unwrap();
    by_hand::pull_naming(&m.f.clone, &human("mia"), entry, &statement);

    let error = merge_locally(&m, number).unwrap_err();

    assert!(reserved_by(&error, holder), "{error:?}");
}

/// A commit of Mia on `feature` after `head`, pushed to the hub, so that the remote reference
/// of `feature` moves past the head of the record.
fn push_later(m: &mut Merging) -> CommitId {
    let register = register_of().encode();
    let files =
        m.f.files_with(&register, &[("docs/a.md", "a\n"), ("docs/b.md", "b\n")]);
    let later = m.f.commit("mia", &files, vec![m.head]);
    let target = PushTarget::new(name("heads/feature"), Some(later));
    m.f.push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    later
}

#[test]
fn a_remote_reference_beside_the_head_of_the_record_refuses_the_merge() {
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let later = push_later(&mut m);
    assert_eq!(m.f.remote("heads/feature").unwrap().commit, later);
    let updates = m.f.hub().updates.get();
    let entries = m.f.clone.oplog().entries().unwrap().len();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(&error, RemoteMergeError::Gate(gate)
            if matches!(**gate, GateError::BranchMoved { number } if number == m.number)),
        "{error:?}"
    );
    // Nothing was sent, and nothing but the entry of the fetch was written.
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.hub().branch("main"), Some(m.root));
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.pr_merges(), 0);
    assert!(m
        .f
        .clone
        .oplog()
        .entries()
        .unwrap()
        .iter()
        .skip(entries)
        .all(|entry| entry
            .change()
            .is_some_and(|change| change.operation().as_str() == crate::oplog::FETCH)));
}

#[test]
fn a_merge_without_a_local_branch_whose_branch_the_hub_lacks_sends_nothing() {
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let target = PushTarget::new(name("heads/feature"), None);
    m.f.push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    assert_eq!(m.f.remote("heads/feature"), None);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    // The fetch of the attempt found no branch on the hub: its head is not the one of the
    // record, and the hub would refuse the merge.
    assert!(
        matches!(&error, RemoteMergeError::Gate(gate)
            if matches!(**gate, GateError::BranchMoved { number } if number == m.number)),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.hub().branch("main"), Some(m.root));
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn a_local_branch_comes_before_the_remote_reference_in_a_merge() {
    let mut m = Merging::new();
    m.approve(true);
    // The remote reference names the head of the record, and the local branch a later commit
    // that was never pushed: the local branch counts, so the merge is refused before anything
    // is sent.
    let register = register_of().encode();
    let files =
        m.f.files_with(&register, &[("docs/a.md", "a\n"), ("docs/b.md", "b\n")]);
    let later = m.f.commit("mia", &files, vec![m.head]);
    m.f.set("feature", later);
    assert_eq!(m.f.remote("heads/feature").unwrap().commit, m.head);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(&error, RemoteMergeError::Gate(gate)
            if matches!(**gate, GateError::BranchMoved { number } if number == m.number)),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn another_clone_learns_the_merge_from_the_record_with_its_next_fetch() {
    // A second clone fetches while the pull request is open, and once more after the merge
    // (STEMMA-325): its entry `fetch` names the merge of the record, which ends the pull request
    // there as well.
    let mut m = Merging::new();
    m.approve(true);
    let dir = TempDir::new();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    let (other, fetched) = Repository::clone_remote(
        dir.path().join("other"),
        &InitOptions::default(),
        &origin(),
        &RemoteSetup::new(address),
        &mut m.f.wire,
        &human("ana"),
        &AllowAll,
    )
    .unwrap();
    // The opening, the check of its head, and the approval, in the order of the hub.
    assert_eq!(fetched.statements.len(), 3);
    assert_eq!(fetched.statements[0], m.opening);
    let register = register_of();
    let pulls = other.pull_requests(Some(&register)).unwrap();
    assert_eq!(pulls.len(), 1);
    assert!(pulls[0].is_open());

    m.merge().unwrap();
    let fetched = other
        .fetch(&origin(), &mut m.f.wire, &human("ana"), &AllowAll)
        .unwrap();
    assert_eq!(fetched.merges, [m.opening]);
    let change = fetched.entry.as_ref().unwrap().change().unwrap();
    let [merge] = change.merges() else {
        panic!("one merge");
    };
    assert_eq!((merge.pull, merge.commit), (m.opening, m.head));
    assert_eq!(merge.actor, Identity::human("daniel").unwrap());
    let pulls = other.pull_requests(Some(&register)).unwrap();
    assert!(
        matches!(pulls[0].state(), crate::pull::PullState::Merged { commit, .. } if *commit == m.head),
        "{:?}",
        pulls[0].state()
    );
    // The merging clone recorded the merge itself and names none.
    let own =
        m.f.clone
            .fetch(&origin(), &mut m.f.wire, &human("daniel"), &AllowAll)
            .unwrap();
    assert!(own.merges.is_empty());
    // A merge is named once.
    let again = other
        .fetch(&origin(), &mut m.f.wire, &human("ana"), &AllowAll)
        .unwrap();
    assert!(again.entry.is_none());
    let entries = other.oplog().verify().unwrap();
    other.verify_statements(&entries, Some(&register)).unwrap();
}

#[test]
fn a_merge_that_the_hub_refuses_leaves_main_and_the_pull_request_as_they_were() {
    let mut m = Merging::new();
    // The clone counts the approval of `bot`; the hub does not hold it.
    m.approve(false);
    let pushes = m.f.push_entries().len();

    let error = m.merge().unwrap_err();

    let RemoteMergeError::Push(push) = &error else {
        panic!("{error:?}");
    };
    let PushError::Refused(ErrorMessage::Refused(Refused::References(refused))) = &**push else {
        panic!("{push:?}");
    };
    assert!(matches!(
        refused.references()[0].reason(),
        RefusalReason::Verdict(GateRefusal::NotApproved { .. })
    ));
    assert_eq!(m.f.hub().branch("main"), Some(m.root));
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.f.remote("heads/main").unwrap().commit, m.root);
    assert_eq!(m.f.push_entries().len(), pushes);
    assert_eq!(m.pr_merges(), 0);
    // The pull request is still open: once the hub holds the approval, the merge lands.
    let approval = Approval::new(Some(repository_id()), m.opening, m.head);
    m.f.hub()
        .submit(&Statement::sign(Body::Approval(approval), &bot()).unwrap());
    let merged = m.merge().unwrap();
    assert_eq!(m.f.local("main"), Some(merged.commit));
}

#[test]
fn a_local_refusal_sends_nothing() {
    let mut m = Merging::new();
    // Without an approval in the clone the local verdict refuses.
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(&error, RemoteMergeError::Gate(gate) if matches!(**gate, GateError::NotApproved { .. })),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.local("main"), Some(m.root));
}

#[test]
fn a_merge_that_loses_to_another_writer_repeats_on_the_new_tip() {
    let mut m = Merging::new();
    m.approve(true);
    // Another pull request, of Ana on `other`, lands on the hub between the fetch and the update
    // of the first attempt.
    let register = register_of().encode();
    let files = m.f.files_with(&register, &[("docs/b.md", "b\n")]);
    let theirs = m.f.commit("ana", &files, vec![m.root]);
    let target = PushTarget::new(name("heads/other"), Some(theirs));
    m.f.push_by(&ana(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    let opening =
        Opening::try_new(Some(repository_id()), branch("other"), theirs, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &ana()).unwrap();
    m.f.hub().submit(&opening);
    let checked = Checked::try_new(
        Some(repository_id()),
        theirs,
        Some(m.root),
        CheckResult::Pass,
    )
    .unwrap();
    m.f.hub()
        .submit(&Statement::sign(Body::Check(checked), &mia()).unwrap());
    let approval = Approval::new(Some(repository_id()), opening.hash(), theirs);
    m.f.hub()
        .submit(&Statement::sign(Body::Approval(approval), &cat()).unwrap());
    let root = m.root;
    let hash = opening.hash();
    *m.f.hub().before_update.borrow_mut() = Some(Box::new(move |hub: &Hub| {
        let store = hub.repository.objects();
        let tree = store.get_commit(&theirs).unwrap().unwrap().tree();
        let commit = Commit::try_new(
            tree,
            vec![root],
            ChangeId::generate().unwrap(),
            human("daniel"),
            2,
            "Merge pull request",
        )
        .unwrap();
        let landed = store.put_commit(&commit).unwrap();
        let moved = hub.move_of("heads/main", landed, Some(hash));
        let update =
            RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
                .unwrap()
                .sign(&daniel())
                .unwrap();
        hub.accept(&update).unwrap();
    }));
    let updates = m.f.hub().updates.get();

    let merged = m.merge().unwrap();

    assert_eq!(merged.attempts, 2);
    assert_eq!(m.f.hub().updates.get(), updates + 2);
    // The second attempt merged onto the tip of the other writer, and signed again.
    let tip = m.f.hub().entries()[m.f.hub().entries().len() - 2]
        .update()
        .payload()
        .moves()[0]
        .new_commit()
        .unwrap();
    assert_eq!(merged.tip, tip);
    assert_eq!(m.f.hub().branch("main"), Some(merged.commit));
    assert_eq!(m.f.local("main"), Some(merged.commit));
    let commit =
        m.f.clone
            .objects()
            .get_commit(&merged.commit)
            .unwrap()
            .unwrap();
    assert_eq!(commit.parents(), [tip]);
    assert_eq!(m.pr_merges(), 1);
}

#[test]
fn a_merge_judges_each_attempt_by_the_register_of_the_new_tip() {
    // The caller gives the register of the first commit, where the key of the bot is active, and
    // the bot approved. Between the fetch and the update of the first attempt, another pull
    // request lands on the hub a register that revokes that key. The second attempt reads the
    // register of the new tip (STEMMA-415): the approval is void, and the clone refuses before
    // it sends a second update, as the hub would refuse it.
    let mut m = Merging::new();
    m.approve(true);
    let mut revoked = register_of();
    revoked.revoke(&agent("bot"), &bot().public(), 1).unwrap();
    let register = revoked.encode();
    let files = m.f.files_with(&register, &[]);
    let theirs = m.f.commit("ana", &files, vec![m.root]);
    let target = PushTarget::new(name("heads/other"), Some(theirs));
    m.f.push_by(&ana(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    // The register has level 3: a check, and the approval of an owner who did not open it.
    let opening =
        Opening::try_new(Some(repository_id()), branch("other"), theirs, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &ana()).unwrap();
    m.f.hub().submit(&opening);
    let checked = Checked::try_new(
        Some(repository_id()),
        theirs,
        Some(m.root),
        CheckResult::Pass,
    )
    .unwrap();
    m.f.hub()
        .submit(&Statement::sign(Body::Check(checked), &mia()).unwrap());
    let approval = Approval::new(Some(repository_id()), opening.hash(), theirs);
    m.f.hub()
        .submit(&Statement::sign(Body::Approval(approval), &daniel()).unwrap());
    let root = m.root;
    let hash = opening.hash();
    *m.f.hub().before_update.borrow_mut() = Some(Box::new(move |hub: &Hub| {
        let store = hub.repository.objects();
        let tree = store.get_commit(&theirs).unwrap().unwrap().tree();
        let commit = Commit::try_new(
            tree,
            vec![root],
            ChangeId::generate().unwrap(),
            human("daniel"),
            2,
            "Merge pull request",
        )
        .unwrap();
        let landed = store.put_commit(&commit).unwrap();
        let moved = hub.move_of("heads/main", landed, Some(hash));
        let update =
            RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
                .unwrap()
                .sign(&daniel())
                .unwrap();
        hub.accept(&update).unwrap();
    }));
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(
            &error,
            RemoteMergeError::Gate(gate) if matches!(**gate, GateError::NotApproved { .. })
        ),
        "{error:?}"
    );
    // Only the update of the first attempt was sent; `main` of the clone follows nothing.
    assert_eq!(m.f.hub().updates.get(), updates + 1);
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn the_loop_ends_after_its_bound_when_main_never_stands_still() {
    let mut m = Merging::new();
    m.approve(true);
    m.f.hub().always_stale.set(true);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(error, RemoteMergeError::Contended { attempts, .. } if attempts == MAX),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates + MAX);
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.f.remote("heads/main").unwrap().commit, m.root);
    assert_eq!(m.pr_merges(), 0);
}

const MAX: u32 = crate::repository::MAX_ATTEMPTS;

/// The hub accepts the merge of `m`, and the clone stopped before its entries: the update is
/// sent past the clone, as a call that stopped after the receipt leaves it. Returns `M`.
fn landed_past_the_clone(m: &Merging) -> CommitId {
    landed_with(m, Some(m.opening))
}

/// `main` on the hub moves to a commit with the tree of the change of `m`, with `evidence` as
/// the evidence of the move. Returns that commit.
fn landed_with(m: &Merging, evidence: Option<StatementHash>) -> CommitId {
    let tree =
        m.f.clone
            .objects()
            .get_commit(&m.head)
            .unwrap()
            .unwrap()
            .tree();
    let commit = Commit::try_new(
        tree,
        vec![m.root],
        ChangeId::generate().unwrap(),
        human("daniel"),
        2,
        "Merge pull request",
    )
    .unwrap();
    let landed = m.f.hub().repository.objects().put_commit(&commit).unwrap();
    let moved = m.f.hub().move_of("heads/main", landed, evidence);
    let update =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap()
            .sign(&daniel())
            .unwrap();
    m.f.hub().accept(&update).unwrap();
    landed
}

#[test]
fn a_merge_whose_receipt_was_not_recorded_is_recorded_by_the_next_call() {
    let mut m = Merging::new();
    m.approve(true);
    let landed = landed_past_the_clone(&m);
    let updates = m.f.hub().updates.get();

    let merged = m.merge().unwrap();

    assert!(merged.repaired);
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.remote("heads/main").unwrap().commit, landed);
    // The local `main` followed the hub with an entry of the gate, and no anchor was sent.
    assert_eq!(m.f.local("main"), Some(landed));
    let moved = merged.pushed.unwrap();
    assert_eq!(
        moved.change().unwrap().branches(),
        [(branch("main"), Moved::from_to(Some(m.root), Some(landed)))]
    );
    assert!(merged.anchor.is_none());
    assert_eq!(m.merge_records(), 1);
}

#[test]
fn a_merge_that_the_fetch_records_needs_no_local_branch() {
    let mut m = Merging::with_branch(false);
    m.approve(true);
    let landed = landed_past_the_clone(&m);

    let merged = m.merge().unwrap();

    assert!(merged.repaired);
    assert_eq!(merged.commit, landed);
    assert_eq!(m.f.local("main"), Some(landed));
    assert_eq!(m.f.local("feature"), None);
    assert_eq!(m.merge_records(), 1);
}

#[test]
fn a_landed_change_of_an_open_pull_request_without_a_local_branch_is_recorded() {
    let mut m = Merging::with_branch(false);
    m.approve(true);
    // A second pull request of Mia with the same head, on the branch `copy`, lands on the hub
    // first. The first pull request stays open, its verdict finds the change landed, and the
    // repair reads its head from the remote reference under the lock.
    let target = PushTarget::new(name("heads/copy"), Some(m.head));
    m.f.push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    let opening =
        Opening::try_new(Some(repository_id()), branch("copy"), m.head, vec![], None).unwrap();
    let copy = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    m.f.hub().submit(&copy);
    let approval = Approval::new(Some(repository_id()), copy.hash(), m.head);
    m.f.hub()
        .submit(&Statement::sign(Body::Approval(approval), &bot()).unwrap());
    let landed = landed_with(&m, Some(copy.hash()));

    let merged = m.merge().unwrap();

    assert!(merged.repaired);
    assert_eq!(merged.commit, landed);
    assert_eq!(m.f.local("main"), Some(landed));
    assert_eq!(m.f.local("feature"), None);
    assert_eq!(m.pr_merges(), 1);
}

#[test]
fn a_local_main_beside_the_hub_is_refused_before_anything_is_sent() {
    let mut m = Merging::new();
    m.approve(true);
    let register = register_of().encode();
    let files = m.f.files_with(&register, &[("src/local.rs", "local\n")]);
    let local = m.f.commit("daniel", &files, vec![m.root]);
    m.f.set("main", local);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    assert!(
        matches!(error, RemoteMergeError::Diverged { local: l, tip } if l == local && tip == m.root),
        "{error:?}"
    );
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.local("main"), Some(local));
}

#[test]
fn a_remote_reference_that_a_fetch_moved_after_the_receipt_keeps_its_state() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let commits = line(&f, root, 1);
    let clone = &f.clone;
    let mut after = After::new(&mut f.wire, |wire: &mut Wire| {
        clone
            .fetch(&origin(), wire, &human("daniel"), &AllowAll)
            .unwrap();
    });

    let target = PushTarget::new(name("heads/work"), Some(commits[0]));
    let pushed = clone
        .push_with(
            &origin(),
            &address(),
            &[target],
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            PIECE_BYTES,
        )
        .unwrap()
        .unwrap();
    drop(after);

    // The fetch brought the state of the receipt already: no entry `push` moves it again.
    assert!(pushed.entry.is_none());
    assert_eq!(
        f.remote("heads/work"),
        Some(RemoteRef {
            commit: commits[0],
            entry: pushed.receipt.hash()
        })
    );
}

#[test]
fn a_merge_moves_the_local_main_even_when_a_fetch_moved_its_remote_reference() {
    let mut m = Merging::new();
    m.approve(true);
    let mode = Mode::Enforcing(register_of());
    let clone = &m.f.clone;
    let mut after = After::new(&mut m.f.wire, |wire: &mut Wire| {
        clone
            .fetch(&origin(), wire, &human("daniel"), &AllowAll)
            .unwrap();
    });

    let merged = clone
        .merge_gate_remote(
            m.number,
            &mode,
            &origin(),
            &address(),
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    drop(after);

    assert_eq!(m.f.local("main"), Some(merged.commit));
    assert_eq!(m.f.remote("heads/main").unwrap().commit, merged.commit);
    let pushed = merged.pushed.unwrap();
    let change = pushed.change().unwrap();
    assert!(change.remotes().is_empty());
    assert_eq!(
        change.branches(),
        [(
            branch("main"),
            Moved::from_to(Some(m.root), Some(merged.commit))
        )]
    );
    assert_eq!(m.merge_records(), 1);
}

#[test]
fn a_fetch_that_named_a_merge_of_another_commit_is_no_record_of_this_merge() {
    use crate::oplog::{Change, ReceivedMerge};
    let mut m = Merging::new();
    m.approve(true);
    let mode = Mode::Enforcing(register_of());
    let (clone, opening, other) = (&m.f.clone, m.opening, m.root);
    // Between the receipt and `pr-merge`, an entry `fetch` names a merge of the record of the
    // pull request with another commit than the pushed head (STEMMA-325).
    let mut after = After::new(&mut m.f.wire, move |_: &mut Wire| {
        let merge = ReceivedMerge {
            pull: opening,
            commit: other,
            actor: Identity::human("daniel").unwrap(),
        };
        let change =
            Change::try_new_fetch(now(), human("daniel"), vec![], vec![], vec![merge]).unwrap();
        clone.oplog().append(&change).unwrap();
    });

    let error = clone
        .merge_gate_remote(
            m.number,
            &mode,
            &origin(),
            &address(),
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap_err();
    drop(after);

    let RemoteMergeError::PullNotRecorded { source, .. } = &error else {
        panic!("expected the merge not recorded, got {error:?}");
    };
    assert!(
        matches!(
            **source,
            crate::repository::PullError::MergedOtherHead { number, merged, head }
                if number == m.number && merged == m.root && head == m.head
        ),
        "{source:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("the receipt and the record of the hub disagree"),
        "{message}"
    );
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn a_push_that_the_clone_cannot_record_carries_the_receipt() {
    let mut f = Fixture::new();
    let root = f.root();
    let config = f.clone.metadata_dir().join("remotes").join("origin");
    // The remote is changed while the hub accepts: as a `remote pin` beside the push does.
    let mut after = After::new(&mut f.wire, |_: &mut Wire| {
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, text.replace("sign-in no", "sign-in yes")).unwrap();
    });

    let target = PushTarget::new(name("heads/main"), Some(root));
    let error = f
        .clone
        .push_with(
            &origin(),
            &address(),
            &[target],
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            PIECE_BYTES,
        )
        .unwrap_err();
    drop(after);

    let PushError::Unrecorded { receipt, source } = &error else {
        panic!("{error:?}");
    };
    assert!(
        matches!(**source, PushError::RemoteChanged(_)),
        "{source:?}"
    );
    assert_eq!(
        error.receipt().map(RecordEntry::number),
        Some(receipt.number())
    );
    assert_eq!(f.hub().branch("main"), Some(root));
    assert_eq!(f.remote("heads/main"), None);
    assert!(f.push_entries().is_empty());
    // A fetch brings the remote reference along.
    f.clone
        .fetch(&origin(), &mut f.wire, &human("daniel"), &AllowAll)
        .unwrap();
    assert_eq!(f.remote("heads/main").unwrap().commit, root);
}

#[test]
fn a_transport_without_an_upload_fails_at_once_and_an_anchor_failure_leaves_the_push() {
    let mut f = Fixture::new();
    let root = f.root();
    let mut after = After::new(&mut f.wire, |_: &mut Wire| {});
    after.carries_upload = false;
    let target = PushTarget::new(name("heads/main"), Some(root));
    let error = f
        .clone
        .push_with(
            &origin(),
            &address(),
            std::slice::from_ref(&target),
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            PIECE_BYTES,
        )
        .unwrap_err();
    drop(after);
    // One attempt, and no advice to push again.
    assert!(
        matches!(error, PushError::Upload { confirmed: 0, .. }),
        "{error:?}"
    );
    assert!(!error.to_string().contains("push again"), "{error}");
    assert_eq!(f.hub().updates.get(), 0);

    f.hub().no_anchors.set(true);
    let pushed = f.push("heads/main", root).unwrap().unwrap();
    assert!(pushed.entry.is_some());
    assert!(
        matches!(pushed.anchor, Err(AnchorFailure::Transport(_))),
        "{:?}",
        pushed.anchor
    );
    assert_eq!(f.remote("heads/main").unwrap().commit, root);
}

#[test]
fn a_push_deletes_a_reference_on_the_hub_and_its_remote_reference() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    f.push("heads/feature", root).unwrap().unwrap();

    let target = PushTarget::new(name("heads/feature"), None);
    let pushed = f
        .push_by(&daniel(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();

    assert_eq!(f.hub().branch("feature"), None);
    assert_eq!(f.remote("heads/feature"), None);
    let change = pushed.entry.unwrap();
    let [(_, moved)] = change.change().unwrap().remotes() else {
        panic!("one remote reference");
    };
    assert_eq!(moved.after(), None);
}

#[test]
fn a_push_that_names_a_reference_twice_sends_nothing() {
    let mut f = Fixture::new();
    let root = f.root();
    let target = PushTarget::new(name("heads/main"), Some(root));

    let error = f
        .push_by(&daniel(), &[target.clone(), target], PIECE_BYTES)
        .unwrap_err();

    assert!(matches!(error, PushError::Duplicate(_)), "{error:?}");
    assert_eq!(f.hub().updates.get(), 0);
    assert_eq!(f.remote("heads/main"), None);
    assert!(f.push_entries().is_empty());
}

#[test]
fn a_merge_that_the_authorizer_refuses_sends_nothing() {
    struct Deny(&'static str);
    impl Authorizer for Deny {
        fn authorize(&self, _: &Actor, operation: &OperationName, _: &str) -> crate::Decision {
            if operation.as_str() == self.0 {
                crate::Decision::Deny
            } else {
                crate::Decision::Allow
            }
        }
    }
    let mut m = Merging::new();
    m.approve(true);
    let updates = m.f.hub().updates.get();
    let mode = Mode::Enforcing(register_of());

    for operation in [crate::oplog::PR_MERGE, PUSH] {
        let error =
            m.f.clone
                .merge_gate_remote(
                    m.number,
                    &mode,
                    &origin(),
                    &address(),
                    &mut m.f.wire,
                    &daniel(),
                    &human("daniel"),
                    &Deny(operation),
                )
                .unwrap_err();
        assert!(
            matches!(&error, RemoteMergeError::Gate(gate) if matches!(&**gate, GateError::Denied { operation: denied, .. } if denied == operation)),
            "{error:?}"
        );
    }
    assert_eq!(m.f.hub().updates.get(), updates);
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn a_local_main_that_another_writer_moved_keeps_its_value_after_the_receipt() {
    let mut m = Merging::new();
    m.approve(true);
    let register = register_of().encode();
    let files = m.f.files_with(&register, &[("docs/b.md", "b\n")]);
    let other = m.f.commit("daniel", &files, vec![m.root]);
    let mode = Mode::Enforcing(register_of());
    let clone = &m.f.clone;
    let root = m.root;
    let mut after = After::new(&mut m.f.wire, move |_: &mut Wire| {
        let operation = OperationName::try_new("branch").unwrap();
        clone
            .update_branch(
                &operation,
                &branch("main"),
                Some(root),
                other,
                &human("daniel"),
                &AllowAll,
            )
            .unwrap();
    });

    let merged = clone
        .merge_gate_remote(
            m.number,
            &mode,
            &origin(),
            &address(),
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    drop(after);

    assert!(!merged.main_followed);
    assert_eq!(m.f.local("main"), Some(other));
    assert_eq!(m.f.remote("heads/main").unwrap().commit, merged.commit);
    let pushed = merged.pushed.unwrap();
    let change = pushed.change().unwrap();
    assert!(change.branches().is_empty());
    assert_eq!(change.remotes().len(), 1);
    assert_eq!(m.pr_merges(), 1);
}

#[test]
fn a_merge_from_a_linked_worktree_moves_the_main_that_the_root_has_checked_out() {
    let mut m = Merging::new();
    m.approve(true);
    let linked = m.f._dir.path().join("linked");
    let _ =
        m.f.clone
            .add_worktree(
                &linked,
                &crate::repository::WorktreeBranch::Create(branch("side")),
                None,
                &human("daniel"),
                &AllowAll,
            )
            .unwrap();
    let worktree = Repository::open(&linked).unwrap();
    // The root has `main` checked out, so the linked worktree may not take it.
    assert_eq!(
        m.f.clone.refs().head().unwrap(),
        crate::refs::Head::Branch(branch("main"))
    );

    let merged = worktree
        .merge_gate_remote(
            m.number,
            &Mode::Enforcing(register_of()),
            &origin(),
            &address(),
            &mut m.f.wire,
            &daniel(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();

    assert!(merged.main_followed);
    assert!(!merged.repaired);
    assert_eq!(m.f.local("main"), Some(merged.commit));
    assert_eq!(m.f.remote("heads/main").unwrap().commit, merged.commit);
    assert_eq!(
        merged
            .pushed
            .unwrap()
            .change()
            .unwrap()
            .operation()
            .as_str(),
        PUSH
    );
    assert_eq!(m.pr_merges(), 1);
}

#[test]
fn a_merge_whose_receipt_cannot_be_checked_is_not_known_and_moves_nothing() {
    let mut m = Merging::new();
    m.approve(true);
    let pushes = m.f.push_entries().len();
    m.f.hub().rogue.set(true);

    let error = m.merge().unwrap_err();

    let RemoteMergeError::Unknown(source) = &error else {
        panic!("{error:?}");
    };
    assert!(source.outcome_unknown());
    assert!(matches!(
        **source,
        PushError::Receipt(ReceiptError::OtherKey)
    ));
    assert!(error.to_string().contains("is not known"), "{error}");
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.f.remote("heads/main").unwrap().commit, m.root);
    assert_eq!(m.f.push_entries().len(), pushes);
    assert_eq!(m.pr_merges(), 0);
}

#[test]
fn a_receipt_that_breaks_off_leaves_the_outcome_unknown_and_a_fetch_brings_the_move() {
    let mut f = Fixture::new();
    let root = f.root();
    let target = PushTarget::new(name("heads/main"), Some(root));
    let mut after = After::new(&mut f.wire, |_: &mut Wire| {});
    after.receipt = Damage::Broken;

    let error = f
        .clone
        .push_with(
            &origin(),
            &address(),
            &[target],
            &mut after,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            PIECE_BYTES,
        )
        .unwrap_err();
    drop(after);

    assert!(matches!(error, PushError::ReceiptLost(_)), "{error:?}");
    assert!(error.outcome_unknown());
    assert!(error.to_string().contains("is not known"), "{error}");
    // Nothing moved in the clone; the hub did, and a fetch says it.
    assert_eq!(f.remote("heads/main"), None);
    assert!(f.push_entries().is_empty());
    assert_eq!(f.hub().branch("main"), Some(root));
    f.clone
        .fetch(&origin(), &mut f.wire, &human("daniel"), &AllowAll)
        .unwrap();
    assert_eq!(f.remote("heads/main").unwrap().commit, root);
}

#[test]
fn a_merge_whose_receipt_is_cut_is_not_known_and_the_next_call_records_it() {
    let mut m = Merging::new();
    m.approve(true);
    let mode = Mode::Enforcing(register_of());
    let mut after = After::new(&mut m.f.wire, |_: &mut Wire| {});
    after.receipt = Damage::Cut;

    let error =
        m.f.clone
            .merge_gate_remote(
                m.number,
                &mode,
                &origin(),
                &address(),
                &mut after,
                &daniel(),
                &human("daniel"),
                &AllowAll,
            )
            .unwrap_err();
    drop(after);

    let RemoteMergeError::Unknown(source) = &error else {
        panic!("{error:?}");
    };
    assert!(matches!(**source, PushError::Unreadable(_)), "{source:?}");
    assert_eq!(m.f.local("main"), Some(m.root));
    assert_eq!(m.pr_merges(), 0);
    let landed = m.f.hub().branch("main").unwrap();
    assert_ne!(landed, m.root, "the hub accepted the merge");

    let repaired = m.merge().unwrap();

    assert!(repaired.repaired);
    assert!(repaired.main_followed);
    assert_eq!(repaired.commit, landed);
    assert_eq!(m.f.local("main"), Some(landed));
    assert_eq!(m.merge_records(), 1);
}

#[test]
fn the_namespace_policy_of_the_hub_counts_in_the_local_verdict_of_a_merge() {
    let mut m = Merging::new();
    m.approve(true);
    // The namespace policy of the hub raises `docs/` to level 3: the change needs an approval
    // of an owner, which the clone does not hold.
    let policy = policy::Policy::parse(b"stemma-policy 2\nlevel 3 docs/\n").unwrap();
    let namespace = crate::namespace::Namespace::new(m.root, policy, &register_of()).unwrap();
    *m.f.hub().namespace.borrow_mut() = Some(namespace);
    let updates = m.f.hub().updates.get();

    let error = m.merge().unwrap_err();

    // The fetch of the attempt kept the namespace policy, and the local verdict refused before
    // anything was sent; without it the hub would have refused the update.
    assert!(matches!(error, RemoteMergeError::Gate(_)), "{error:?}");
    assert_eq!(m.f.hub().updates.get(), updates);
    assert!(m.f.clone.kept_namespace(&origin()).unwrap().is_some());
    assert_eq!(m.f.local("main"), Some(m.root));

    // Without the namespace policy the same change lands.
    *m.f.hub().namespace.borrow_mut() = None;
    let merged = m.merge().unwrap();
    assert_eq!(m.f.local("main"), Some(merged.commit));
}

#[test]
fn a_push_whose_entry_the_log_cannot_hold_sends_nothing() {
    let mut f = Fixture::new();
    let root = f.root();
    let targets: Vec<PushTarget> = (0..600)
        .map(|n| PushTarget::new(name(&format!("tags/release-{n:04}")), Some(root)))
        .collect();

    let error = f.push_by(&daniel(), &targets, PIECE_BYTES).unwrap_err();

    assert!(
        matches!(error, PushError::TooLarge { moves: 600, .. }),
        "{error:?}"
    );
    assert_eq!(f.hub().updates.get(), 0);
    assert!(f.hub().uploads.borrow().is_empty());
    assert!(f.push_entries().is_empty());
    // A push of fewer references at a time fits; the hub takes the tags after `main`.
    f.push("heads/main", root).unwrap().unwrap();
    f.push_by(&daniel(), &targets[..100], PIECE_BYTES)
        .unwrap()
        .unwrap();
    assert_eq!(f.push_entries().len(), 2);
}

// The purge of `main` on a hub (STEMMA-310).
// The report on what a key did on a hub (STEMMA-314).
mod activity;
mod purge;

// The checks of a clone against its hub (STEMMA-313).
mod hub_check;
