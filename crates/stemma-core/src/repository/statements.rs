//! The statements of a clone (ADR-025, ADR-009, STEMMA-290): the set in `statements/`, the
//! entries of the log that place its statements, and what `op verify` checks about both.
//!
//! The evidence about a pull request is signed statements, and the log records the act: the
//! entries `pr-open`, `pr-close`, `pr-approve`, and `check` name the hash of the statement that
//! they made (ADR-011). A statement of the set counts in this clone only through such an entry,
//! which gives it a number, a time, and an actor ([`Placed`]). [`Repository::evidence`] reads
//! the entries, places the statements, and folds them with the one function that a hub calls
//! for its set as well ([`evidence::fold`]).
//!
//! A fetch from a hub brings statements of other clones (STEMMA-325): its entry `fetch` names
//! each with the identity that the hub gave it, and the merges of the record that end a pull
//! request of the clone. They take the number and the time of the entry, in the order of its
//! lines ([`Repository::placed`]). Several openings of one fetch share that number, so the
//! entries `pr-close`, `pr-approve`, and `pr-merge` name the opening as well, in the line
//! `opening` (STEMMA-331, [`opening_named`]).
//!
//! An entry `fetch` that recognized a purge of `main` on the hub names its tips (STEMMA-386).
//! A statement that an entry before it placed and that names a commit which reaches a removed
//! commit no longer counts in the clone, by the rule of the hub (ADR-025): the statements that
//! the clone made and those that it received alike ([`Repository::placed`]).
//!
//! The reading is tolerant, as every reading of evidence is: an entry whose statement is
//! missing, is damaged, or says something else than the entry places nothing, so what it would
//! have been does not count. `stemma op verify` is the reader that reports it
//! ([`Repository::verify_statements`]).

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;

use super::accept::{names_outside, reached_until_gap_below, reaches_past, Reach};
use super::Repository;
use crate::evidence::{self, Evidence, Merge, Placed};
use crate::history::HistoryError;
use crate::object::CommitId;
use crate::oplog::{
    CheckResult, Entry, Moved, OpLogError, PullEntry, PullKind, Received, ReceivedPurge, Record,
};
use crate::protocol::statement::{Body, Checked, Closing, Statement, StatementHash, StatementKind};
use crate::refs::{BranchName, RefError, RefKind};
use crate::register::{Identity, IdentityKind, ProofError, Register};
use crate::remote::RemoteRef;
use crate::statements::{SetError, StatementSet, STATEMENT_DIR};
use crate::Actor;

/// The statements that the entries place, the merges that they record, and the hashes of the
/// statements that a recorded purge of the hub voids ([`judge_void`]), or the failure of the walk
/// that judges them, in which case the placed statements are those of the fallback of
/// [`void_when_unjudged`].
type PlacedAndVoid = (
    Vec<Placed>,
    Vec<Merge>,
    Result<HashSet<StatementHash>, HistoryError>,
);

impl Repository {
    /// The set of the statements of this clone: the directory `statements/` of the metadata
    /// directory, with `tmp/` as its scratch. A caller that writes it holds the lock of the
    /// references (ADR-011).
    pub(crate) fn statement_set(&self) -> StatementSet {
        let metadata = self.metadata_dir();
        StatementSet::new(metadata.join(STATEMENT_DIR), metadata.join("tmp"))
    }

    /// What the statements of this clone add up to: the pull requests, the approvals, and the
    /// checks, folded from the statements that the entries of the log place.
    ///
    /// # Errors
    ///
    /// `register` is the register of an enforcing repository, by which an opening counts
    /// (see [`placed`](Self::placed)); `None` is the open mode, and it is also what a caller
    /// passes that must see every opening the log places, as the purge does.
    ///
    /// Returns [`EvidenceError::Log`] if the log cannot be read and [`EvidenceError::Set`] if a
    /// statement cannot be read for a failure of the file system. A statement that is missing
    /// or damaged is no error; it does not count.
    pub(crate) fn evidence(&self, register: Option<&Register>) -> Result<Evidence, EvidenceError> {
        let entries = self.oplog().entries().map_err(EvidenceError::Log)?;
        self.evidence_of(&entries, register)
            .map_err(EvidenceError::Set)
    }

    /// [`evidence`](Self::evidence) for entries that the caller read already.
    pub(crate) fn evidence_of(
        &self,
        entries: &[Entry],
        register: Option<&Register>,
    ) -> Result<Evidence, SetError> {
        let (placed, merges) = self.placed(entries, register)?;
        Ok(evidence::fold(&placed, &merges))
    }

    /// [`evidence_of`](Self::evidence_of), with the statements that a purge of the hub voids in
    /// this clone ([`judge_void`]). The plan of a purge asks for them: an opening that is void
    /// is not open, so it stops no purge, and it is no opening that cannot be read (ADR-014).
    ///
    /// A failure of the walk that judges them is returned in the place of the set, and not
    /// replaced by the fallback of the fold, which voids every statement before a recorded purge:
    /// for the plan, a void opening stops nothing, so the fallback would let a purge replace the
    /// opening of a pull request that is open.
    pub(super) fn evidence_and_void(
        &self,
        entries: &[Entry],
        register: Option<&Register>,
    ) -> Result<(Evidence, Result<HashSet<StatementHash>, HistoryError>), SetError> {
        let (placed, merges, void) = self.placed_and_void(entries, register)?;
        Ok((evidence::fold(&placed, &merges), void))
    }

    /// The statements that the entries place, and the merges that they record, both in the
    /// order of the entries. An entry places its statement if the set holds it, the strict
    /// reader accepts it, and it says what the lines of the entry say ([`disagreement`]).
    ///
    /// In an enforcing repository (`register` is `Some`) an opening is placed only if the
    /// register accepts its signature for the actor and the number of the entry
    /// ([`Register::verify_statement`]): an opening lets a change through, so one without a
    /// signature, or with the signature of a key that is not the opener's, makes no pull
    /// request. It is the reader's twin of the rule of `open_pull`. An approval and a check
    /// are placed as they are; the rules that count them ask the register.
    ///
    /// An entry that places nothing counts for nothing, with one exception: what says something
    /// against a change stays ([`held_back`]). A closing and a failing run are placed from the
    /// lines of the entry where their statement cannot be, as a stand-in
    /// ([`Placed::stand_in`]), so losing a file of the set never opens a pull request again
    /// and never takes a red tip away, in either mode. For the same reason a closing is placed
    /// whatever its signature, and one whose signature the register does not accept is a
    /// stand-in as well; `op verify` reports it. A stand-in does only what makes things
    /// stricter: the gate keeps the reservation of a pull request that it ended, and a failing
    /// run that stands in only makes its commit red (ADR-019).
    ///
    /// An entry `fetch` places the statements that it received, in the order of its lines, each
    /// at the number and the time of the entry and with the actor that `register` names for its
    /// identity, else the identity alone ([`actor_of_identity`]); and it records the merges that
    /// it names, after them. A received opening is placed only if its signature is proven, a
    /// received closing whatever its signature, as above. A received statement that the set
    /// does not hold, or holds damaged, places nothing: its line names no pull request that a
    /// stand-in could end (ADR-011).
    ///
    /// A statement that an entry places before an entry `fetch` that recognized a purge of the
    /// hub, and that names a commit which reaches a removed commit, is left out
    /// ([`judge_void`]), and so is a stand-in of one.
    pub(super) fn placed(
        &self,
        entries: &[Entry],
        register: Option<&Register>,
    ) -> Result<(Vec<Placed>, Vec<Merge>), SetError> {
        self.placed_and_void(entries, register)
            .map(|(placed, merges, _)| (placed, merges))
    }

    /// [`placed`](Self::placed), with the hashes of the statements that it left out because a
    /// recorded purge of the hub voids them.
    fn placed_and_void(
        &self,
        entries: &[Entry],
        register: Option<&Register>,
    ) -> Result<PlacedAndVoid, SetError> {
        let set = self.statement_set();
        // Which of the received statements are openings: only those name a pull request.
        let mut received_openings = HashSet::new();
        for entry in entries {
            for received in entry.change().map_or(&[][..], |change| change.received()) {
                let is_opening = match set.get(&received.hash) {
                    Ok(statement) => statement
                        .is_some_and(|statement| matches!(statement.body(), Body::Opening(_))),
                    Err(error @ SetError::Io { .. }) => return Err(error),
                    Err(_) => false,
                };
                if is_opening {
                    received_openings.insert(received.hash);
                }
            }
        }
        let openings = openings_of(entries, &|hash| received_openings.contains(hash));
        let mut placed = Vec::new();
        let mut merges = Vec::new();
        // The merges of a pull request that a fetch brought: its number is that of the entry
        // `fetch`, which is known once the entry has placed its openings (STEMMA-325).
        let mut of_received: Vec<(u64, &Entry)> = Vec::new();
        for entry in entries {
            match merge_of(entry, &openings) {
                Some(MergeOf::Merge(merge)) => merges.push(merge),
                Some(MergeOf::Received(number)) => of_received.push((number, entry)),
                None => {}
            }
            if let Some(change) = entry.change() {
                for received in change.received() {
                    self.place_received(&set, entry, received, register, &mut placed)?;
                }
                for merge in change.merges() {
                    merges.push(Merge {
                        pull: merge.pull,
                        number: entry.number(),
                        time: entry.time(),
                        by: actor_of_identity(register, &merge.actor),
                        commit: merge.commit,
                    });
                }
                continue;
            }
            let Some(hash) = entry.statement() else {
                continue;
            };
            let read = match set.get(&hash) {
                Ok(statement) => statement,
                Err(error @ SetError::Io { .. }) => return Err(error),
                Err(_) => None,
            };
            let (number, time, actor) = (entry.number(), entry.time(), entry.actor().clone());
            let agreed = read
                .clone()
                .filter(|statement| disagreement(entry, statement, &openings).is_none());
            match agreed {
                Some(statement) => {
                    let proven = || proof_of(register, &actor, number, &statement).is_ok();
                    match statement.body() {
                        Body::Opening(_) if !proven() => {}
                        Body::Closing(_) if !proven() => {
                            placed.push(Placed::stand_in(number, time, actor, statement));
                        }
                        _ => placed.push(Placed::new(number, time, actor, statement)),
                    }
                }
                None => {
                    if let Some(statement) = held_back(entry, &openings, &placed, read.as_ref()) {
                        placed.push(Placed::stand_in(number, time, actor, statement));
                    }
                }
            }
        }
        for (number, entry) in of_received {
            if let Some(merge) = received_merge(entry, number, &placed) {
                merges.push(merge);
            }
        }
        merges.sort_by_key(|merge| merge.number);
        let judged = judge_void(self.objects(), entries, &placed);
        let void = match &judged {
            Ok(void) => void.clone(),
            Err(_) => void_when_unjudged(entries, &placed),
        };
        if !void.is_empty() {
            placed.retain(|one| !void.contains(&one.hash()));
        }
        Ok((placed, merges, judged))
    }

    /// Places one statement that an entry `fetch` received (see [`placed`](Self::placed)).
    fn place_received(
        &self,
        set: &StatementSet,
        entry: &Entry,
        received: &Received,
        register: Option<&Register>,
        placed: &mut Vec<Placed>,
    ) -> Result<(), SetError> {
        let statement = match set.get(&received.hash) {
            Ok(Some(statement)) => statement,
            Ok(None) => return Ok(()),
            Err(error @ SetError::Io { .. }) => return Err(error),
            Err(_) => return Ok(()),
        };
        let (number, time) = (entry.number(), entry.time());
        let actor = actor_of_identity(register, &received.actor);
        let proven = proof_of(register, &actor, number, &statement).is_ok();
        match statement.body() {
            Body::Opening(_) if !proven => {}
            Body::Closing(_) if !proven => {
                placed.push(Placed::stand_in(number, time, actor, statement));
            }
            _ => placed.push(Placed::new(number, time, actor, statement)),
        }
        Ok(())
    }

    /// Checks the statements of this clone and the entries that name them, for
    /// `stemma op verify` (ADR-011, ADR-025):
    ///
    /// - every file of the set is a statement that the strict reader accepts, under the name of
    ///   its hash, with a signature that verifies for the key that it names;
    /// - every entry that names a statement names one that the set holds, of the kind of the
    ///   entry, that says what the lines of the entry say;
    /// - in an enforcing repository (`register` is `Some`), the signature of every such
    ///   statement is one of a key that the register holds for the actor of the entry and that
    ///   counts for the number of the entry
    ///   ([`Register::verify_statement`]).
    ///
    /// Three things are no damage. A statement that no entry names counts for nothing; a writer
    /// that stopped between the statement and its entry leaves one, and so does a purge that
    /// replaced the entry by a stub (ADR-014). An unsigned statement in an enforcing repository
    /// proves nothing wrong, as a repository that left the open mode holds some: an opening, an
    /// approval, and a passing run without a signature do not count there, and a closing ends
    /// its pull request all the same, because it can only hold a change back; the report
    /// counts all of them. And an approval of a key that was retired or
    /// revoked since is void, which the recount shows. In the open mode (`register` is `None`)
    /// the actor is a claim and no key is asked.
    ///
    /// `entries` are the entries of the log, which the caller verified.
    ///
    /// # Errors
    ///
    /// Returns [`StatementCheckError`] with the first problem: of the set in the order of the
    /// hashes, then of the entries in the order of their numbers.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn verify_statements(
        &self,
        entries: &[Entry],
        register: Option<&Register>,
    ) -> Result<StatementsVerified, StatementCheckError> {
        self.require_oplog("verify the statements")
            .map_err(StatementCheckError::Refs)?;
        let set = self.statement_set();
        let mut held: HashMap<StatementHash, Statement> = HashMap::new();
        for hash in set.hashes().map_err(StatementCheckError::Set)? {
            let statement = set
                .get(&hash)
                .map_err(StatementCheckError::Set)?
                .ok_or(StatementCheckError::Vanished { hash })?;
            held.insert(hash, statement);
        }
        let openings = openings_of(entries, &|hash| {
            held.get(hash)
                .is_some_and(|statement| matches!(statement.body(), Body::Opening(_)))
        });
        let mut named: Vec<StatementHash> = Vec::new();
        let (mut unsigned, mut unproven) = (0, 0);
        for entry in entries {
            // A statement that a fetch received is checked by the hub that held it and by the
            // pinned key when it arrived; here the set must hold it (STEMMA-325). Its signature
            // is asked of the register of the clone, which can be older than that of the hub:
            // one that does not hold there is counted, not refused.
            for received in entry.change().map_or(&[][..], |change| change.received()) {
                let (number, hash) = (entry.number(), received.hash);
                let statement = held
                    .get(&hash)
                    .ok_or(StatementCheckError::Missing { number, hash })?;
                named.push(hash);
                let Some(register) = register else {
                    continue;
                };
                let actor = actor_of_identity(Some(register), &received.actor);
                match register.verify_statement(&actor, statement, Some(number)) {
                    Ok(_) => {}
                    Err(ProofError::Unsigned) => unsigned += 1,
                    Err(ProofError::KeyNoLongerCounts { .. })
                        if statement.kind() == StatementKind::Approval => {}
                    Err(_) => unproven += 1,
                }
            }
            // The line `opening` of a closing, an approval, or a merge must name an opening of
            // its number (STEMMA-331): a merge names no statement, and the fold records nothing
            // for one whose line disagrees.
            if let Some(pull) = entry.pull() {
                if let (false, Some(opening)) = (opening_agrees(pull, &openings), pull.opening()) {
                    return Err(StatementCheckError::OpeningDisagrees {
                        number: entry.number(),
                        opening,
                    });
                }
            }
            let Some(hash) = entry.statement() else {
                continue;
            };
            let number = entry.number();
            let statement = held
                .get(&hash)
                .ok_or(StatementCheckError::Missing { number, hash })?;
            if let Some(reason) = disagreement(entry, statement, &openings) {
                return Err(StatementCheckError::Disagrees { number, reason });
            }
            named.push(hash);
            let Some(register) = register else {
                continue;
            };
            match register.verify_statement(entry.actor(), statement, Some(number)) {
                Ok(_) => {}
                Err(ProofError::Unsigned) => unsigned += 1,
                Err(ProofError::KeyNoLongerCounts { .. })
                    if statement.kind() == StatementKind::Approval => {}
                Err(error) => return Err(StatementCheckError::Proof { number, error }),
            }
        }
        named.sort_unstable();
        named.dedup();
        Ok(StatementsVerified {
            statements: held.len(),
            unnamed: held.len() - named.len(),
            unsigned,
            unproven,
        })
    }
}

/// What the log says about the opening with the number of an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The entry is a `pr-open` that names this statement: the local name of a pull request and
    /// its name everywhere.
    Named(StatementHash),
    /// The entry is a stub. A purge replaced it (ADR-014), and what it named cannot be told
    /// any more.
    Purged,
    /// The entry is a `fetch` that received these openings (STEMMA-325), among its other
    /// statements: a pull request whose opening is among them has the number of the entry.
    Received(Vec<StatementHash>),
}

/// The opening behind each number that an entry `pr-close`, `pr-approve`, or `pr-merge` can
/// name: every entry `pr-open` that names a statement, every entry `fetch` that received one,
/// and every stub. `is_opening` tells which received statements are openings, as the set
/// holds them; only those name a pull request (STEMMA-331).
fn openings_of(
    entries: &[Entry],
    is_opening: &dyn Fn(&StatementHash) -> bool,
) -> HashMap<u64, Opened> {
    entries
        .iter()
        .filter_map(|entry| {
            let opened = match entry.record() {
                Record::Stub(_) => Opened::Purged,
                Record::Pull(pull) if pull.kind() == PullKind::Open => {
                    Opened::Named(pull.statement()?)
                }
                Record::Change(change) if !change.received().is_empty() => Opened::Received(
                    change
                        .received()
                        .iter()
                        .map(|one| one.hash)
                        .filter(|hash| is_opening(hash))
                        .collect(),
                ),
                _ => return None,
            };
            Some((entry.number(), opened))
        })
        .collect()
}

/// What an entry `pr-merge` records.
enum MergeOf {
    /// The merge of a pull request whose opening the entry names: by the number of an entry
    /// `pr-open`, or by its line `opening` among the openings of an entry `fetch`.
    Merge(Merge),
    /// The merge of a pull request that the entry `fetch` with this number brought, for an
    /// entry without the line `opening`, whose opening is known once that entry has placed its
    /// statements.
    Received(u64),
}

/// Whether the line `opening` of `pull`, if it has one, names the opening of its number
/// (STEMMA-331): the one of the entry `pr-open`, or one of those that the entry `fetch`
/// received. After a stub it cannot be compared any more and is taken as it is.
fn opening_agrees(pull: &PullEntry, openings: &HashMap<u64, Opened>) -> bool {
    let Some(line) = pull.opening() else {
        return true;
    };
    match pull.pull().and_then(|number| openings.get(&number)) {
        Some(Opened::Named(opening)) => *opening == line,
        Some(Opened::Received(received)) => received.contains(&line),
        Some(Opened::Purged) => true,
        None => false,
    }
}

/// The opening that an entry `pr-close`, `pr-approve`, or `pr-merge` names (STEMMA-331, ADR-011):
/// the one of its line `opening` if that agrees with its number ([`opening_agrees`]), else,
/// for an entry without the line, the opening of the entry `pr-open` of the number, or the one
/// opening that the entry `fetch` of the number placed. `None` for a line that disagrees, a
/// stub, and a number that several openings without a line share.
fn opening_named(
    pull: &PullEntry,
    openings: &HashMap<u64, Opened>,
    placed: &[Placed],
) -> Option<StatementHash> {
    let number = pull.pull()?;
    match (openings.get(&number)?, pull.opening()) {
        (Opened::Purged, _) => None,
        (_, Some(line)) => opening_agrees(pull, openings).then_some(line),
        (Opened::Named(opening), None) => Some(*opening),
        (Opened::Received(_), None) => placed_opening(number, placed),
    }
}

/// The merge that an entry `pr-merge` records, if its pull request has an opening that names a
/// statement.
fn merge_of(entry: &Entry, openings: &HashMap<u64, Opened>) -> Option<MergeOf> {
    let pull = entry.pull().filter(|pull| pull.kind() == PullKind::Merge)?;
    let number = pull.pull()?;
    if matches!(openings.get(&number)?, Opened::Received(_)) && pull.opening().is_none() {
        return Some(MergeOf::Received(number));
    }
    // Only the number of an entry `fetch` without the line needs what was placed.
    let opening = opening_named(pull, openings, &[])?;
    Some(MergeOf::Merge(Merge {
        pull: opening,
        number: entry.number(),
        time: entry.time(),
        by: entry.actor().clone(),
        commit: *pull.commit()?,
    }))
}

/// The merge that the entry `pr-merge` `entry`, which has no line `opening`, records for the
/// pull request that the entry `fetch` with the number `number` brought: the one opening that
/// this entry placed. Several openings share the number, and a merge of such a number without
/// the line is not told apart, so it records nothing; since format 24 the writers name the
/// opening (STEMMA-331).
fn received_merge(entry: &Entry, number: u64, placed: &[Placed]) -> Option<Merge> {
    let pull = entry.pull()?;
    Some(Merge {
        pull: placed_opening(number, placed)?,
        number: entry.number(),
        time: entry.time(),
        by: entry.actor().clone(),
        commit: *pull.commit()?,
    })
}

/// The one opening placed at the number `number` of an entry `fetch`, or `None` if it placed
/// none or several (STEMMA-325): several openings share the number and are not told apart.
fn placed_opening(number: u64, placed: &[Placed]) -> Option<StatementHash> {
    let mut openings = placed.iter().filter(|placed| {
        placed.number() == number && matches!(placed.statement().body(), Body::Opening(_))
    });
    let opening = openings.next()?;
    openings.next().is_none().then(|| opening.hash())
}

/// A purge of `main` on a hub that an entry `fetch` recorded (STEMMA-386).
pub(super) struct RecordedCut {
    /// The number of the entry `fetch`: a statement that an entry before it placed lies before
    /// the purge.
    pub(super) number: u64,
    /// The line `purge` of the entry: the old and the new tip, and the owner who signed the
    /// purge statement.
    pub(super) purge: ReceivedPurge,
    /// The old commit of every remote reference `main` that the entry moved: what the clone held
    /// of the old history, where it never held the old tip.
    followed: Vec<CommitId>,
    /// The new commit of every remote reference `main` that the entry moved: the tip of `main`
    /// on the hub after the fetch, whose history no purge before it removed. It stands in for the
    /// new tip of a purge that a later one removed.
    present: Vec<CommitId>,
}

impl RecordedCut {
    /// The tips of the old history: the old tip of the purge and the old commits of the remote
    /// references `main`.
    pub(super) fn old_tips(&self) -> impl Iterator<Item = CommitId> + '_ {
        std::iter::once(self.purge.old).chain(self.followed.iter().copied())
    }

    /// The tips of the new history: the new tip of the purge and the new commits of the remote
    /// references `main`.
    pub(super) fn new_tips(&self) -> impl Iterator<Item = CommitId> + '_ {
        std::iter::once(self.purge.new).chain(self.present.iter().copied())
    }

    /// What the old tips reach, where a missing parent below the old tip of the purge ends the
    /// walk (STEMMA-413); one below the remote references `main` alone is damage.
    ///
    /// # Errors
    ///
    /// The errors of [`reached_until_gap_below`].
    pub(super) fn old_reach(
        &self,
        store: &dyn crate::store::ObjectStore,
    ) -> Result<Reach, HistoryError> {
        reached_until_gap_below(store, [self.purge.old], self.followed.iter().copied())
    }

    /// What the new tips reach, where a missing parent below the new tip of the purge ends the
    /// walk (STEMMA-413); one below the remote references `main` alone is damage.
    ///
    /// # Errors
    ///
    /// The errors of [`reached_until_gap_below`].
    pub(super) fn new_reach(
        &self,
        store: &dyn crate::store::ObjectStore,
    ) -> Result<Reach, HistoryError> {
        reached_until_gap_below(store, [self.purge.new], self.present.iter().copied())
    }
}

/// The purges that the entries `fetch` of the log recorded, and the entries `push` of `purge
/// --remote` (STEMMA-389), in their order. A stub names none.
pub(super) fn recorded_cuts(entries: &[Entry]) -> Vec<RecordedCut> {
    let main = BranchName::try_new("main").expect("`main` is a branch name");
    let mut cuts = Vec::new();
    for entry in entries {
        let Some(change) = entry.change() else {
            continue;
        };
        let mains: Vec<&Moved<RemoteRef>> = change
            .remotes()
            .iter()
            .filter(|(name, _)| name.kind == RefKind::Branch && name.name == main)
            .map(|(_, moved)| moved)
            .collect();
        let side = |pick: fn(&Moved<RemoteRef>) -> Option<&RemoteRef>| -> Vec<CommitId> {
            mains
                .iter()
                .filter_map(|moved| pick(moved).map(|reference| reference.commit))
                .collect()
        };
        let (followed, present) = (side(Moved::before), side(Moved::after));
        for purge in change.purges() {
            cuts.push(RecordedCut {
                number: entry.number(),
                purge: purge.clone(),
                followed: followed.clone(),
                present: present.clone(),
            });
        }
    }
    cuts
}

/// The placed statements that a purge of the hub, recorded by an entry `fetch`, voids in this
/// clone (STEMMA-386, ADR-025): a statement placed before the entry that names a commit which
/// reaches a commit that the old history reaches and the new tip does not. The old history is
/// what the old tip reaches, and where the clone never held it, what the remote reference `main`
/// reached before the fetch, which was a former tip of `main` on the hub.
///
/// A commit that the store of the clone lacks counts as removed, as in the selection of a fetch,
/// where no listed reference reaches it: every commit that a placed statement names came into the
/// store with the fetch or the command that placed it, and only a purge or a damage takes it
/// away. Where the store lacks a parent below a tip of a purge, the walk cannot judge that purge,
/// and every statement before it that names a commit outside the kept history is void, as in the
/// selection of a fetch (STEMMA-413). Where the store fails, the walk returns the failure, and the
/// fold voids every statement before a recorded purge that names a commit
/// ([`void_when_unjudged`]), as a failure must not let a statement count.
///
/// A failing run is never void: it only makes its commit red, and the line `purge` names no
/// statement that a reader could check, so a line that no fetch wrote must not take a red tip
/// away (ADR-011).
fn judge_void(
    store: &dyn crate::store::ObjectStore,
    entries: &[Entry],
    placed: &[Placed],
) -> Result<HashSet<StatementHash>, HistoryError> {
    let cuts = recorded_cuts(entries);
    if cuts.is_empty() {
        return Ok(HashSet::new());
    }
    let mut void = HashSet::new();
    for cut in &cuts {
        let before: Vec<&Placed> = placed
            .iter()
            .filter(|one| one.number() < cut.number && !void.contains(&one.hash()))
            .filter(|one| voidable(one))
            .collect();
        if before.is_empty() {
            continue;
        }
        let new = cut.new_reach(store)?;
        let old = cut.old_reach(store)?;
        let mut kept = new.reached;
        if !new.gaps.is_empty() || !old.gaps.is_empty() {
            // The store lacks a parent below a tip, so the walk cannot judge the cut: every
            // statement before it that names a commit outside the kept history is void, as in
            // the selection of a fetch (`Gap::Unjudged`, STEMMA-413).
            kept.extend(cut.new_tips());
            void.extend(
                before
                    .iter()
                    .filter(|one| names_outside(one.statement(), &kept))
                    .map(|one| one.hash()),
            );
            continue;
        }
        let old = old.reached;
        let mut removed: HashMap<CommitId, bool> = HashMap::new();
        for one in before {
            for commit in one.statement().body().commits() {
                if kept.contains(&commit) {
                    continue;
                }
                let gone = match removed.get(&commit) {
                    Some(known) => *known,
                    None => {
                        let verdict = reaches_past(store, commit, &kept, &old, |_, _| Ok(true))?;
                        removed.insert(commit, verdict);
                        verdict
                    }
                };
                if gone {
                    void.insert(one.hash());
                    break;
                }
            }
        }
    }
    Ok(void)
}

/// What [`judge_void`] voids when the store failed: every statement before a recorded purge that
/// names a commit, as a failure must not let a statement count.
fn void_when_unjudged(entries: &[Entry], placed: &[Placed]) -> HashSet<StatementHash> {
    let cuts = recorded_cuts(entries);
    placed
        .iter()
        .filter(|one| voidable(one))
        .filter(|one| cuts.iter().any(|cut| one.number() < cut.number))
        .map(Placed::hash)
        .collect()
}

/// Whether a recorded purge can void `placed`: a statement that names a commit, other than a
/// failing run.
fn voidable(placed: &Placed) -> bool {
    let body = placed.statement().body();
    let failing = matches!(body, Body::Check(checked) if checked.result() == CheckResult::Fail);
    !failing && !body.commits().is_empty()
}

/// The actor of an identity that a hub named (ADR-025): the one that `register` names for it,
/// else the identity alone, an agent with its own ID in the place of the sponsor. It is how a
/// hub and a clone name the actor of a step of another clone.
pub(crate) fn actor_of_identity(register: Option<&Register>, identity: &Identity) -> Actor {
    register
        .and_then(|register| register.actor_of(identity))
        .unwrap_or_else(|| {
            let id = identity.id();
            match identity.kind() {
                IdentityKind::Human => Actor::human(id),
                IdentityKind::Agent => Actor::agent(id, "-", "-", id),
            }
            .expect("an identity is a valid actor")
        })
}

/// Why `statement` is not what `entry` says it made, or `None` if the two agree: the kind is
/// the one of the entry, and every line of the entry says what the statement says. The entry
/// repeats the lines so that the log reads without the set (`op log`) and a purge finds the
/// commits that an entry names (ADR-014); the statement is the evidence, so a difference makes
/// the entry place nothing.
///
/// An entry names a pull request by the number of its `pr-open` entry, and since format 24 by
/// the line `opening` as well, and a statement by the hash of its opening; `openings` joins the
/// number and the hash. Where a purge replaced the opening by a stub,
/// the number cannot be compared any more and is taken as it is: the fold then knows no such
/// pull request, so nothing counts for it. The reviewers of an entry are actors and those of an
/// opening are identities, and they agree as sets of identities.
pub(crate) fn disagreement(
    entry: &Entry,
    statement: &Statement,
    openings: &HashMap<u64, Opened>,
) -> Option<Disagreement> {
    // The line `opening`, where the entry has one, names the same opening as the statement.
    let names = |entry: &PullEntry, pull: StatementHash| {
        let by_number = match entry.pull().and_then(|number| openings.get(&number)) {
            Some(Opened::Named(opening)) => *opening == pull,
            Some(Opened::Received(received)) => received.contains(&pull),
            Some(Opened::Purged) => true,
            None => false,
        };
        by_number && entry.opening().is_none_or(|line| line == pull)
    };
    let agrees = match (entry.record(), statement.body()) {
        (Record::Pull(pull), Body::Opening(opening)) if pull.kind() == PullKind::Open => {
            let mut reviewers: Vec<Identity> = pull.reviewers().iter().map(Identity::of).collect();
            reviewers.sort_by_cached_key(ToString::to_string);
            pull.branch() == Some(opening.branch())
                && pull.commit() == Some(&opening.head())
                && pull.repairs().copied() == opening.repairs()
                && reviewers == opening.reviewers()
        }
        (Record::Pull(pull), Body::Closing(closing)) if pull.kind() == PullKind::Close => {
            names(pull, closing.pull())
        }
        (Record::Pull(pull), Body::Approval(approval)) if pull.kind() == PullKind::Approve => {
            names(pull, approval.pull()) && pull.commit() == Some(&approval.head())
        }
        (Record::Check(check), Body::Check(checked)) => {
            *check.commit() == checked.commit()
                && check.base().copied() == checked.base()
                && check.result() == checked.result()
        }
        _ => return Some(Disagreement::Kind),
    };
    (!agrees).then_some(Disagreement::Lines)
}

/// What an entry says against a change, as an unsigned statement made from the lines of the
/// entry: the closing of a pull request, and a failing run of a check. It stands in where the
/// statement that the entry names is missing, is damaged, or says something else, which
/// `op verify` reports. An opening, an approval, and a passing run let a change through, so
/// they count only with their statement.
///
/// The stand-in carries no signature, and it gives no more than the entry gave before the
/// statements, for each kind:
///
/// - A closing ends its pull request in both modes. The fold never counted a closing against
///   the register, and the entry `pr-close` had no proof.
/// - A failing run makes its commit red in both modes, and with that it pauses a change of
///   level 2 or 3. That is all it does where a register is asked: it does not move the
///   verified tip, it ends no row of invalidated runs of another change, and it opens no red
///   window for a declared repair, because each of those can help a change, and a stand-in
///   can be made by anyone who writes the log, under any actor. In the open mode, where every
///   run is a claim, it counts as any failure does. Whether a lost statement was signed
///   cannot be told any more, and keeping the red tip is the safe side.
///
/// `read` is the statement that the entry names, if the set holds it, also one that disagrees
/// with the lines. A closing of a pull request that a fetch brought stands in for the opening
/// that its signed statement closes, where that is an opening of the entry `fetch`, so that a
/// line that disagrees does not end another pull request instead.
fn held_back(
    entry: &Entry,
    openings: &HashMap<u64, Opened>,
    placed: &[Placed],
    read: Option<&Statement>,
) -> Option<Statement> {
    let body = match entry.record() {
        Record::Pull(pull) if pull.kind() == PullKind::Close => {
            match openings.get(&pull.pull()?)? {
                // The number of an entry `pr-open` names one opening, whatever the line
                // `opening` says: the stricter side.
                Opened::Named(opening) => Body::Closing(Closing::new(None, *opening)),
                // A closing of a pull request that a fetch brought stands in for the opening
                // that its statement closes, else for the one of its line `opening`, else for
                // the one opening that the entry placed (STEMMA-325, STEMMA-331); without any
                // there is no pull request.
                Opened::Received(received) => {
                    let signed = read.and_then(|statement| match statement.body() {
                        Body::Closing(closing) if received.contains(&closing.pull()) => {
                            Some(closing.pull())
                        }
                        _ => None,
                    });
                    // A line that names no opening of the fetch does not take the stand-in
                    // away: the one opening that the entry placed is ended, the stricter side.
                    let opening = match signed {
                        Some(opening) => opening,
                        None => opening_named(pull, openings, placed)
                            .or_else(|| placed_opening(pull.pull()?, placed))?,
                    };
                    Body::Closing(Closing::new(None, opening))
                }
                Opened::Purged => return None,
            }
        }
        Record::Check(check) if check.result() == CheckResult::Fail => Body::Check(
            Checked::try_new(None, *check.commit(), check.base().copied(), check.result()).ok()?,
        ),
        _ => return None,
    };
    Some(Statement::unsigned(body))
}

/// Whether the signature of a statement counts for `actor` at `number`: always in the open mode
/// (`register` is `None`), where the actor is a claim, and in an enforcing repository if the
/// register accepts it ([`Register::verify_statement`]). The error is the reason of the
/// register; an unsigned statement is refused there as [`ProofError::Unsigned`].
pub(crate) fn proof_of(
    register: Option<&Register>,
    actor: &Actor,
    number: u64,
    statement: &Statement,
) -> Result<(), ProofError> {
    match register {
        None => Ok(()),
        Some(register) => register
            .verify_statement(actor, statement, Some(number))
            .map(|_| ()),
    }
}

/// How an entry and the statement that it names disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disagreement {
    /// The statement is of another kind than the entry: an opening under an entry `check`,
    /// for example.
    Kind,
    /// The statement is of the kind of the entry and says something else than its lines:
    /// another branch, commit, pull request, reviewer, base, or result.
    Lines,
}

impl fmt::Display for Disagreement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Kind => "the statement is of another kind than the entry",
            Self::Lines => "the statement says something else than the lines of the entry",
        })
    }
}

/// What [`Repository::verify_statements`] checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementsVerified {
    /// How many statements the set holds.
    pub statements: usize,
    /// How many of them no entry of the log names. They count for nothing.
    pub unnamed: usize,
    /// How many entries of an enforcing repository name a statement without a signature, and
    /// how many statements without one an entry `fetch` received (STEMMA-325). An opening, an
    /// approval, and the result of a check among them do not count there; a closing still ends
    /// its pull request. Always 0 in the open mode.
    pub unsigned: usize,
    /// How many statements that an entry `fetch` received do not hold against the register of
    /// the clone for the identity that the hub named (STEMMA-325). The hub accepted them under
    /// its own register, which can be newer; here an opening among them makes no pull request,
    /// and an approval or a check result does not count. Always 0 in the open mode.
    pub unproven: usize,
}

/// Why the evidence of a clone cannot be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum EvidenceError {
    /// The log could not be read. See [`OpLogError`].
    Log(OpLogError),
    /// A statement could not be read for a failure of the file system.
    Set(SetError),
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Log(error) => error.fmt(f),
            Self::Set(error) => error.fmt(f),
        }
    }
}

impl Error for EvidenceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Log(error) => Some(error),
            Self::Set(error) => Some(error),
        }
    }
}

/// A statement, or an entry that names one, that does not hold.
#[derive(Debug)]
#[non_exhaustive]
pub enum StatementCheckError {
    /// The repository is bare.
    Refs(RefError),
    /// The set cannot be read, or one of its files is no statement under the name of its hash.
    Set(SetError),
    /// A statement was listed and is gone: the set changed while it was read.
    Vanished {
        /// The hash of the statement.
        hash: StatementHash,
    },
    /// An entry names a statement that the set does not hold.
    Missing {
        /// The number of the entry.
        number: u64,
        /// The hash that it names.
        hash: StatementHash,
    },
    /// An entry and the statement that it names do not say the same.
    Disagrees {
        /// The number of the entry.
        number: u64,
        /// The reason.
        reason: Disagreement,
    },
    /// The line `opening` of an entry `pr-close`, `pr-approve`, or `pr-merge` names no opening
    /// of the pull request of its number (STEMMA-331). The fold takes no merge from it, and no
    /// closing or approval for the opening of the line.
    OpeningDisagrees {
        /// The number of the entry.
        number: u64,
        /// The hash that the line names.
        opening: StatementHash,
    },
    /// The register does not accept the signature of a statement for the actor of its entry.
    Proof {
        /// The number of the entry.
        number: u64,
        /// The reason.
        error: ProofError,
    },
}

impl fmt::Display for StatementCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refs(error) => error.fmt(f),
            Self::Set(error) => error.fmt(f),
            Self::Vanished { hash } => write!(
                f,
                "the statement {hash} was removed while the statements were read"
            ),
            Self::Missing { number, hash } => write!(
                f,
                "entry {number} names the statement {hash}, which the repository does not hold"
            ),
            Self::Disagrees { number, reason } => {
                write!(f, "statement of entry {number}: {reason}")
            }
            Self::Proof { number, error } => write!(f, "statement of entry {number}: {error}"),
            Self::OpeningDisagrees { number, opening } => write!(
                f,
                "entry {number}: the line `opening {opening}` names no opening of the pull \
                 request with its number"
            ),
        }
    }
}

impl Error for StatementCheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Refs(error) => Some(error),
            _ => None,
        }
    }
}

/// Entries and statements that are written past every rule of the writers, for the tests of the
/// readers: a log can be edited by hand, so the recount, the rule table, and `op verify` trust
/// no writer (CODING_STANDARDS, "A rule of the writer has its twin in the reader").
#[cfg(test)]
pub(crate) mod by_hand {
    use super::*;
    use crate::object::CommitId;
    use crate::oplog::{CheckEntry, OperationName, PullEntry};
    use crate::protocol::statement::{Approval, Opening};
    use crate::refs::BranchName;
    use crate::signature::Signer;
    use crate::AllowAll;

    /// The statement of `body`, signed by `signer`, or unsigned without one. Nothing asks whose
    /// key it is.
    pub(crate) fn statement(body: Body, signer: Option<&dyn Signer>) -> Statement {
        match signer {
            Some(signer) => Statement::sign(body, signer).unwrap(),
            None => Statement::unsigned(body),
        }
    }

    fn lock(repository: &Repository, actor: &Actor) -> crate::refs::WriteLock {
        let name = OperationName::try_new("by-hand").unwrap();
        let allowed = repository
            .authorize(actor, &AllowAll, &name, "by hand")
            .unwrap();
        repository.refs_store().lock_writer(&allowed).unwrap()
    }

    /// Writes an entry `check` of `actor` with the time `time` that names `statement`, which is
    /// put into the set.
    pub(crate) fn check_naming(
        repository: &Repository,
        actor: &Actor,
        time: i64,
        run: (CommitId, Option<CommitId>, CheckResult),
        statement: &Statement,
    ) -> Entry {
        let (commit, base, result) = run;
        let hash = repository.statement_set().put(statement).unwrap();
        let entry = CheckEntry::new(time, actor.clone(), commit, base, result).with_statement(hash);
        repository
            .append_check(&lock(repository, actor), &entry)
            .unwrap()
    }

    /// Writes the result of a check as an entry of `actor` with the time `time`, which the
    /// clock does not give, and a statement that `signer` signed (or nobody).
    pub(crate) fn check_at(
        repository: &Repository,
        actor: &Actor,
        time: i64,
        run: (CommitId, Option<CommitId>, CheckResult),
        signer: Option<&dyn Signer>,
    ) -> Entry {
        let (commit, base, result) = run;
        let checked = Checked::try_new(None, commit, base, result).unwrap();
        let statement = statement(Body::Check(checked), signer);
        check_naming(repository, actor, time, run, &statement)
    }

    /// Writes an entry `check` of `actor` that names a statement which was never put into the
    /// set: what a writer of the log makes who wants a stand-in (`held_back`).
    pub(crate) fn check_without_statement(
        repository: &Repository,
        actor: &Actor,
        run: (CommitId, Option<CommitId>, CheckResult),
    ) -> Entry {
        let (commit, base, result) = run;
        let checked = Checked::try_new(None, commit, base, result).unwrap();
        let hash = Statement::unsigned(Body::Check(checked)).hash();
        let time = super::super::now();
        let entry = CheckEntry::new(time, actor.clone(), commit, base, result).with_statement(hash);
        repository
            .append_check(&lock(repository, actor), &entry)
            .unwrap()
    }

    /// Writes the result of a check as an entry of `actor` and a statement that `signer` signed
    /// (or nobody).
    pub(crate) fn check(
        repository: &Repository,
        actor: &Actor,
        commit: CommitId,
        base: Option<CommitId>,
        result: CheckResult,
        signer: Option<&dyn Signer>,
    ) -> Entry {
        let time = super::super::now();
        check_at(repository, actor, time, (commit, base, result), signer)
    }

    /// Writes an entry of a pull request of `actor` that names `statement`.
    pub(crate) fn pull_naming(
        repository: &Repository,
        actor: &Actor,
        entry: PullEntry,
        statement: &Statement,
    ) -> Entry {
        let hash = repository.statement_set().put(statement).unwrap();
        let entry = entry.with_statement(hash).unwrap();
        repository
            .append_pull(&lock(repository, actor), &entry)
            .unwrap()
    }

    /// Writes a closing of the pull request `number` as an entry of `actor` and a statement
    /// that `signer` signed (or nobody).
    pub(crate) fn close(
        repository: &Repository,
        actor: &Actor,
        number: u64,
        signer: Option<&dyn Signer>,
    ) -> Entry {
        let closing = Closing::new(None, id_of(repository, number));
        let statement = statement(Body::Closing(closing), signer);
        let entry = PullEntry::close(super::super::now(), actor.clone(), number).unwrap();
        pull_naming(repository, actor, entry, &statement)
    }

    /// Writes the opening of a pull request for `branch` at `head` as an entry of `actor` and a
    /// statement that `signer` signed (or nobody), past the lease and every other rule.
    pub(crate) fn open(
        repository: &Repository,
        actor: &Actor,
        branch: &BranchName,
        head: CommitId,
        repairs: Option<CommitId>,
        signer: Option<&dyn Signer>,
    ) -> Entry {
        let opening = Opening::try_new(None, branch.clone(), head, Vec::new(), repairs).unwrap();
        let statement = statement(Body::Opening(opening), signer);
        let time = super::super::now();
        let entry = PullEntry::open(
            time,
            actor.clone(),
            branch.clone(),
            head,
            Vec::new(),
            repairs,
        )
        .unwrap();
        pull_naming(repository, actor, entry, &statement)
    }

    /// The name of the pull request `number` of this clone.
    pub(crate) fn id_of(repository: &Repository, number: u64) -> StatementHash {
        let entries = repository.oplog().entries().unwrap();
        match openings_of(&entries, &|_| true).get(&number) {
            Some(Opened::Named(opening)) => *opening,
            other => panic!("the pull request {number} has no opening: {other:?}"),
        }
    }

    /// Writes an approval of `head` for the pull request `number` as an entry of `actor` and a
    /// statement that `signer` signed (or nobody).
    pub(crate) fn approve(
        repository: &Repository,
        actor: &Actor,
        number: u64,
        head: CommitId,
        signer: Option<&dyn Signer>,
    ) -> Entry {
        let approval = Approval::new(None, id_of(repository, number), head);
        let statement = statement(Body::Approval(approval), signer);
        let entry = PullEntry::approve(super::super::now(), actor.clone(), number, head).unwrap();
        pull_naming(repository, actor, entry, &statement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::CommitId;
    use crate::oplog::{CheckEntry, PullEntry};
    use crate::protocol::statement::Opening;
    use crate::refs::BranchName;
    use crate::repository::InitOptions;
    use crate::testutil::TempDir;
    use crate::AllowAll;

    fn daniel() -> Actor {
        Actor::human("daniel").unwrap()
    }

    fn repository(dir: &TempDir) -> (Repository, CommitId) {
        let repository =
            Repository::init(dir.path(), &InitOptions::default(), &daniel(), &AllowAll).unwrap();
        let commit = repository.refs().working_copy().unwrap();
        (repository, commit)
    }

    #[test]
    fn the_entries_of_an_older_format_are_read_and_are_no_evidence() {
        let dir = TempDir::new();
        let (repository, commit) = repository(&dir);
        let branch = BranchName::try_new("feature").unwrap();
        // The entries as a repository of the formats 9 to 15 holds them: without a statement.
        let open = PullEntry::open(1, daniel(), branch, commit, vec![], None).unwrap();
        let number = repository.oplog().append_pull(&open).unwrap().number();
        let approve = PullEntry::approve(2, Actor::human("mia").unwrap(), number, commit).unwrap();
        repository.oplog().append_pull(&approve).unwrap();
        let check = CheckEntry::new(3, daniel(), commit, None, CheckResult::Pass);
        repository.oplog().append_check(&check).unwrap();
        // They are entries of the chain, and `op verify` finds nothing wrong with them.
        let entries = repository.oplog().verify().expect("the chain holds");
        assert_eq!(entries.len(), 4);
        let verified = repository.verify_statements(&entries, None).unwrap();
        assert_eq!(
            verified,
            StatementsVerified {
                statements: 0,
                unnamed: 0,
                unsigned: 0,
                unproven: 0
            }
        );
        // The fold reads statements only: the pull request is opened again, the check is
        // recorded again.
        let evidence = repository.evidence(None).unwrap();
        assert_eq!(evidence, Evidence::default());
        assert!(repository.pull_requests(None).unwrap().is_empty());
        assert!(repository.checks().unwrap().is_empty());
        assert!(repository.last_green_tip(&commit, None).unwrap().is_none());
    }

    #[test]
    fn an_entry_places_its_statement_only_if_the_two_say_the_same() {
        let dir = TempDir::new();
        let (repository, commit) = repository(&dir);
        let branch = BranchName::try_new("feature").unwrap();
        let opening = |name: &str| {
            let branch = BranchName::try_new(name).unwrap();
            Statement::unsigned(Body::Opening(
                Opening::try_new(None, branch, commit, Vec::new(), None).unwrap(),
            ))
        };
        let entry = || PullEntry::open(1, daniel(), branch.clone(), commit, vec![], None).unwrap();
        // The entry says `feature`, and its statement says `other`.
        let wrong = by_hand::pull_naming(&repository, &daniel(), entry(), &opening("other"));
        // The entry is an opening, and its statement is the result of a check.
        let checked = Checked::try_new(None, commit, None, CheckResult::Pass).unwrap();
        let kind = by_hand::pull_naming(
            &repository,
            &daniel(),
            entry(),
            &Statement::unsigned(Body::Check(checked)),
        );
        assert_eq!(repository.evidence(None).unwrap(), Evidence::default());
        let entries = repository.oplog().verify().unwrap();
        let error = repository.verify_statements(&entries, None).unwrap_err();
        assert!(
            matches!(error, StatementCheckError::Disagrees { number, .. } if number == wrong.number()),
            "{error:?}"
        );
        assert!(error.to_string().contains("says something else"), "{error}");
        assert!(kind.number() > wrong.number());
        // An entry and a statement that agree make the pull request.
        let right = by_hand::pull_naming(&repository, &daniel(), entry(), &opening("feature"));
        let pulls = repository.pull_requests(None).unwrap();
        assert_eq!(pulls.len(), 1);
        assert_eq!(pulls[0].number(), right.number());
        assert_eq!(pulls[0].id(), opening("feature").hash());
    }

    #[test]
    fn a_statement_that_no_entry_names_and_a_name_that_is_no_hash_are_told_apart() {
        let dir = TempDir::new();
        let (repository, commit) = repository(&dir);
        let checked = Checked::try_new(None, commit, None, CheckResult::Pass).unwrap();
        let hash = repository
            .statement_set()
            .put(&Statement::unsigned(Body::Check(checked)))
            .unwrap();
        let entries = repository.oplog().verify().unwrap();
        // A writer that stopped before its entry leaves this: no damage, and no evidence.
        let verified = repository.verify_statements(&entries, None).unwrap();
        assert_eq!((verified.statements, verified.unnamed), (1, 1));
        assert!(repository.checks().unwrap().is_empty());
        // A file that is no statement is damage, whether an entry names it or not.
        let set = repository.statement_set();
        std::fs::write(set.dir().join("notes"), "x").unwrap();
        let error = repository.verify_statements(&entries, None).unwrap_err();
        assert!(
            matches!(error, StatementCheckError::Set(SetError::UnexpectedFile(_))),
            "{error:?}"
        );
        std::fs::remove_file(set.dir().join("notes")).unwrap();
        std::fs::write(set.path_of(&hash), "not a statement").unwrap();
        let error = repository.verify_statements(&entries, None).unwrap_err();
        assert!(
            matches!(error, StatementCheckError::Set(SetError::Malformed { .. })),
            "{error:?}"
        );
    }
}
