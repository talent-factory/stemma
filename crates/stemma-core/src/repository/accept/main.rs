//! The gate on a hub (ADR-019, ADR-025, STEMMA-303): the accepting operation judges a move of
//! `main` from its tip `T` to a merge `M` with the verdict that the local gate reaches
//! ([`judge_main`](Repository::judge_main)), from the commits, the register and the policy of
//! `T`, the further policies of the context, and the statements that the hub holds.
//!
//! The hub recomputes everything and takes nothing from the sender but `M` and the evidence line
//! that names the pull request: `M` has the single parent `T`, its tree is the clean merge of the
//! head onto `T`, and the level, the checks, the approvals, and the bounds are counted over the
//! held statements in the order of the hub. The hub merges nothing and creates no commit
//! (ADR-015): the tree merge writes blobs and trees only, which the removal of unreachable
//! objects treats as every object that no reference reaches (requirement 4 of STEMMA-278).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::statement::{gone, placed_in_order, Actors, Live, StatementError};
use super::{AcceptError, Record};
use crate::conflict::AnyCommit;
use crate::evidence;
use crate::object::CommitId;
use crate::policy::{self, Policy};
use crate::protocol::held::HeldStatement;
use crate::protocol::record::{Move, StatementHash};
use crate::protocol::refusal::{GateRefusal, RefusalReason};
use crate::protocol::statement::{Statement, StatementKind};
use crate::protocol::Reason;
use crate::refs::BranchName;
use crate::register::{Identity, KeyState, ModeError, ProofError, Register};
use crate::repository::verdict::{Case, Proofs, Refusal, Rules, Verdict};
use crate::repository::{GateError, LevelError, NamespaceError, Pause, PolicyError, Repository};
use crate::signature::PublicKey;
use crate::store::ObjectStore;
use crate::Actor;

/// The proofs of a hub: the register of `T` judges every signature, and a key that is no longer
/// active counts by the order of the hub. A statement counts with a retired key if it lies
/// before the record entry that brought the retirement to `main`, and with a revoked key if it
/// is no approval and lies before the entry that brought the revocation; the approvals of a
/// revoked key are void (ADR-003, ADR-025).
struct HubProofs<'a> {
    register: &'a Register,
    store: &'a dyn ObjectStore,
    record: &'a Record,
    /// The `record` line of every placed statement, by its number in the fold.
    order: &'a BTreeMap<u64, u64>,
    /// The registers of the commits that the record moved `main` to, as far as they are read.
    /// `None` for a register that could not be read.
    registers: RefCell<HashMap<CommitId, Option<Option<Register>>>>,
    /// The first register of the record that could not be read. The verdict counts the key as
    /// ended there, and the hub then fails instead of answering with the verdict: the refusal
    /// would read as final, though a repeat may find the store whole.
    unreadable: RefCell<Option<ModeError>>,
    /// What the references reach after a purge ([`Repository::live`]): an entry whose commit a
    /// purge removed ends the key, as an unknown register does, and is no damage.
    live: Option<&'a Live<'a>>,
}

impl HubProofs<'_> {
    /// The number of the first record entry that moved `main` to a commit whose register no
    /// longer holds `key` of `identity` as active, after one that held it so, or `None`. A
    /// register before the key was added does not hold it and ends nothing. After that, every
    /// entry ends the key whose register does not hold it as active: one that retired or
    /// revoked it, one that removed the key or its identity, one without a register, one whose
    /// register cannot be read, and one whose commit a purge removed, which is no failure of the
    /// hub. A store that fails must not widen the window in which a key counts, so the reading
    /// fails closed.
    fn ended_at(&self, identity: &Identity, key: &PublicKey) -> Option<u64> {
        let main = super::main_reference();
        let mut registers = self.registers.borrow_mut();
        let mut seen = false;
        self.record.entries.iter().find_map(|entry| {
            let commit = entry
                .update()
                .payload()
                .moves()
                .iter()
                .find(|moved| moved.name() == &main)
                .and_then(Move::new_commit)?;
            // The register of a commit that a purge removed is gone. It ends the key, as a
            // register that is not known does, so the key never counts longer than the remaining
            // entries allow; it is no damage, so the hub does not fail for it.
            // Asked once per commit: a gone one is kept as a register that is not known, which
            // ends the key in the same way and reads nothing again.
            if !registers.contains_key(&commit) && gone(self.store, self.live, commit) {
                registers.insert(commit, None);
            }
            let register = registers.entry(commit).or_insert_with(|| {
                Register::at_commit(self.store, &commit)
                    .map_err(|error| {
                        self.unreadable.borrow_mut().get_or_insert(error);
                    })
                    .ok()
            });
            let state = register
                .as_ref()
                .and_then(Option::as_ref)
                .and_then(|register| register.entry(identity))
                .and_then(|held| held.keys().iter().find(|held| &held.key == key))
                .map(|held| held.state);
            let active = state == Some(KeyState::Active);
            // Unread or without a register, an entry ends the key even before it was seen, as
            // nothing tells when it was added.
            let unknown = !matches!(register, Some(Some(_)));
            let ended = (seen && !active) || unknown;
            seen |= active;
            ended.then_some(entry.number())
        })
    }
}

impl Proofs for HubProofs<'_> {
    fn holds(&self, actor: &Actor, number: u64, statement: &Statement) -> Result<(), String> {
        let record = self
            .order
            .get(&number)
            .ok_or("the hub holds it in no line of its order")?;
        let key = statement.key().ok_or("the statement is not signed")?;
        let identity = Identity::of(actor);
        let before = |ended: Option<u64>| match ended {
            Some(ended) if *record < ended => Ok(()),
            Some(ended) => Err(format!(
                "its key no longer counted from record entry {ended} on"
            )),
            None => Err("its key is no longer active".to_owned()),
        };
        match self.register.verify_statement(actor, statement, None) {
            Ok(_) if self.register.is_active_key(&identity, key) => Ok(()),
            Ok(_) => before(self.ended_at(&identity, key)),
            Err(ProofError::KeyNoLongerCounts {
                state: KeyState::Revoked { .. },
                ..
            }) if statement.kind() != StatementKind::Approval => {
                before(self.ended_at(&identity, key))
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

/// What the gate on a hub reads beside the move.
pub(super) struct HubState<'a> {
    pub(super) tip: CommitId,
    pub(super) record: &'a Record,
    pub(super) held: &'a [HeldStatement],
    pub(super) register: &'a Register,
    pub(super) policies: &'a [Policy],
    pub(super) now: i64,
    /// Whether the repository is a namespace repository (STEMMA-367).
    pub(super) namespace_repository: bool,
    /// The heads of the branches as the record leaves them, which the preview passes
    /// ([`preview_main`](Repository::preview_main)). `None` reads the references, which the
    /// accepting operation has brought into agreement with the record under its lock.
    pub(super) heads: Option<&'a BTreeMap<BranchName, CommitId>>,
}

impl Repository {
    /// The gate on a hub for a move of `main` (see the module). The inner error refuses the
    /// reference; the outer one is a failure of the hub.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Policy`] if the policy of `T` cannot be read from the store, and
    /// [`AcceptError::Verdict`] if the store fails while the verdict is computed.
    pub(super) fn gate_on_hub(
        &self,
        moved: &Move,
        state: &HubState<'_>,
    ) -> Result<Result<(), RefusalReason>, AcceptError> {
        let refuse = |verdict: GateRefusal| Ok(Err(RefusalReason::Verdict(verdict)));
        let failed = |error: GateError| AcceptError::Verdict(Box::new(error));
        let tip = state.tip;
        // A deletion of `main` is no move from `T` to a merge.
        let Some(merged) = moved.new_commit() else {
            return Ok(Err(RefusalReason::Gate));
        };
        let merge_tree = match self.objects().get_any_commit(&merged) {
            Ok(Some(AnyCommit::Commit(commit))) if commit.parents() == [tip] => commit.tree(),
            Ok(Some(AnyCommit::Commit(_))) => return refuse(GateRefusal::Parents),
            // A commit that records an open conflict is no clean merge; `main` never holds one.
            Ok(Some(AnyCommit::Commit2(_))) => return refuse(GateRefusal::NotTheMerge),
            // The connectivity check found it; a purge may have taken it since (ADR-014).
            Ok(None) => {
                let reason = Reason::from_message(&"the merge commit is not in the store");
                return Ok(Err(RefusalReason::Incomplete(reason)));
            }
            Err(error) => return Err(failed(GateError::Read(error))),
        };
        let Some(opening) = moved.evidence() else {
            return refuse(GateRefusal::NoPull);
        };
        let merge = match self.verdict_on_hub(opening, state)? {
            Ok(Verdict::Merge(merge)) => merge,
            // The head is on `main` already: an `M` that changes nothing is no change, and one that
            // changes files is not the merge.
            Ok(Verdict::Landed) => {
                let tip_tree = self
                    .objects()
                    .get_commit(&tip)
                    .map_err(|error| failed(GateError::Read(error)))?
                    .map(|commit| commit.tree());
                if tip_tree == Some(merge_tree) {
                    return refuse(GateRefusal::Level(Reason::from_message(
                        &LevelError::NoChange,
                    )));
                }
                return refuse(GateRefusal::NotTheMerge);
            }
            Err(refusal) => return refuse(refusal),
        };
        if merge.tree != merge_tree {
            return refuse(GateRefusal::NotTheMerge);
        }
        Ok(self
            .usable(&merged, "the merge", state.namespace_repository)?
            .map(|_| ())
            .map_err(|reason| RefusalReason::Verdict(GateRefusal::Unusable(reason))))
    }

    /// The verdict of the gate on a hub about the pull request of `opening` (see the module),
    /// without the commit `M`: the tree that `M` must have, that `main` holds the change already,
    /// or the refusal. [`gate_on_hub`](Self::gate_on_hub) judges a move of `main` with it, and
    /// [`preview_main`](Self::preview_main) answers with it. The inner error refuses; the outer
    /// one is a failure of the hub.
    pub(super) fn verdict_on_hub(
        &self,
        opening: StatementHash,
        state: &HubState<'_>,
    ) -> Result<Result<Verdict, GateRefusal>, AcceptError> {
        let refuse = |verdict: GateRefusal| Ok(Err(verdict));
        let failed = |error: GateError| AcceptError::Verdict(Box::new(error));
        let tip = state.tip;
        // A statement about a commit that a purge removed no longer counts (STEMMA-310).
        let live = self
            .live(state.held, &state.record.entries)
            .map_err(StatementError::into_accept)?;
        // The references are walked only where a commit is absent; a walk that failed is the
        // error of the hub, asked after each step that may have needed it.
        let walked = || {
            live.as_ref()
                .map_or(Ok(()), Live::check)
                .map_err(StatementError::into_accept)
        };
        let actors = Actors::new(state.register, self.objects()).with_live(live.as_ref());
        let void = self
            .voided(state.held, &state.record.entries, live.as_ref())
            .map_err(StatementError::into_accept)?;
        let (placed, merges, order) =
            placed_in_order(state.held, &state.record.entries, &actors, &void);
        let evidence = evidence::fold(&placed, &merges);
        // The fold asked the actors, which may have walked the references: a failure of the hub
        // comes back before a refusal that would read as final.
        walked()?;
        let Some(pull) = evidence.pulls.iter().find(|pull| pull.id() == opening) else {
            return refuse(GateRefusal::NoPull);
        };
        if !pull.is_open() {
            return refuse(GateRefusal::NotOpen);
        }
        let heads: BTreeMap<_, _> = match state.heads {
            Some(heads) => heads.clone(),
            None => self.refs().branches()?.into_iter().collect(),
        };
        // The verdict refuses a branch that moved or is gone as well; it is refused here before
        // the history of the head is read, because the branch no longer names that head, no
        // reference may still reach it, and the removal of unreachable objects may have taken it (ADR-007).
        let found = heads.get(pull.branch()).copied();
        if found != Some(*pull.head()) {
            return refuse(GateRefusal::BranchMoved { head: found });
        }
        let writers: Vec<Actor> = match self.writers(*pull.head(), tip, state.record) {
            Ok(writers) => writers
                .iter()
                .map(|identity| actors.of(identity, tip))
                .collect(),
            Err(super::StatementError::History(error)) => {
                return Err(AcceptError::History(error));
            }
            Err(super::StatementError::Hub(error)) => return Err(*error),
            Err(other) => return Err(AcceptError::Statements(Box::new(other))),
        };
        walked()?;
        // An actor whose register of its time cannot be read has no sponsor to judge the
        // independence of a check by; the hub fails instead of judging with it.
        if let Some(error) = actors.unreadable.take() {
            return Err(AcceptError::Register(Box::new(error)));
        }
        let proofs = HubProofs {
            register: state.register,
            store: self.objects(),
            record: state.record,
            order: &order,
            registers: RefCell::default(),
            unreadable: RefCell::default(),
            live: live.as_ref(),
        };
        let case = Case {
            tip,
            pull,
            evidence: &evidence,
            writers: &writers,
            heads: &heads,
            fetched: &BTreeSet::new(),
            register: Some(state.register),
            proofs: &proofs,
            rules: Rules::Policies(state.policies),
            now: state.now,
        };
        let judged = self.judge_main(&case).map_err(failed)?;
        walked()?;
        if let Some(error) = proofs.unreadable.take() {
            return Err(AcceptError::Register(Box::new(error)));
        }
        let refusal = match judged {
            Ok(verdict) => return Ok(Ok(verdict)),
            Err(refusal) => refusal,
        };
        let verdict = match refusal {
            Refusal::BranchMoved { head } => GateRefusal::BranchMoved { head },
            Refusal::Conflict => GateRefusal::Conflict,
            Refusal::Policy(
                error @ (PolicyError::Missing
                | PolicyError::NotAFile
                | PolicyError::Conflicted
                | PolicyError::Invalid(_)),
            ) => GateRefusal::Policy(Reason::from_message(&error)),
            Refusal::Policy(error) => {
                return Err(AcceptError::Policy {
                    damaged: self.policy_is_damaged(&tip),
                    source: Box::new(error),
                })
            }
            Refusal::Level(error @ (LevelError::Path(_) | LevelError::NoChange)) => {
                GateRefusal::Level(Reason::from_message(&error))
            }
            Refusal::Level(error) => return Err(failed(GateError::Level(error))),
            Refusal::NotChecked { level, source } => GateRefusal::NotChecked { level, source },
            Refusal::NotApproved {
                level,
                source,
                agents,
                agents_needed,
                humans,
                humans_needed,
                dropped: _,
            } => GateRefusal::NotApproved {
                level,
                source,
                agents,
                agents_needed,
                humans,
                humans_needed,
            },
            Refusal::Paused(Pause::RedTip { red }) => GateRefusal::RedTip { red },
            Refusal::Paused(Pause::Unverified { count, max }) => GateRefusal::Unverified {
                count: count as u64,
                max,
            },
            Refusal::Paused(Pause::Reserved { opening, until, .. }) => GateRefusal::Reserved {
                pull: opening,
                until,
            },
        };
        refuse(verdict)
    }

    /// Whether the register and the policy of a new tip of `main` can be used: of the merge `M`,
    /// or of the new tip of a purge, which `what` names in the reason. Every later update reads
    /// the register of the tip of `main`, and every later move of `main` its policy, so a new
    /// tip that removes or breaks one of them would end the use of the repository on the hub:
    /// nothing could move `main` to repair it. In a namespace repository (`namespace`) the tip
    /// must also set a namespace that can be read ([`namespace_usable`](Self::namespace_usable)),
    /// which every repository of the namespace reads. Returns the register of the tip.
    pub(super) fn usable(
        &self,
        tip: &CommitId,
        what: &str,
        namespace: bool,
    ) -> Result<Result<Register, Reason>, AcceptError> {
        let refuse = |error: &dyn std::fmt::Display| Ok(Err(Reason::from_message(error)));
        let register = match Register::at_commit(self.objects(), tip) {
            Ok(Some(register)) => register,
            Ok(None) => return refuse(&format!("{what} holds no register")),
            Err(
                error @ (ModeError::Parse(_) | ModeError::NotRegisterFile | ModeError::Conflicted),
            ) => {
                return refuse(&error);
            }
            Err(error) => return Err(AcceptError::Register(Box::new(error))),
        };
        if let Err(reason) = self.policy_usable(tip)? {
            return Ok(Err(reason));
        }
        if namespace {
            if let Err(reason) = self.namespace_usable(tip, what)? {
                return Ok(Err(reason));
            }
        }
        Ok(Ok(register))
    }

    /// Whether the policy of a new tip of `main` can be used, as the gate reads it on a hub: the
    /// file is there and valid.
    pub(super) fn policy_usable(&self, tip: &CommitId) -> Result<Result<(), Reason>, AcceptError> {
        match self.policy_at(tip, true) {
            Ok(_) => Ok(Ok(())),
            Err(
                error @ (PolicyError::Missing
                | PolicyError::NotAFile
                | PolicyError::Conflicted
                | PolicyError::Invalid(_)),
            ) => Ok(Err(Reason::from_message(&error))),
            Err(error) => Err(AcceptError::Policy {
                damaged: self.policy_is_damaged(tip),
                source: Box::new(error),
            }),
        }
    }

    // The founding commit of a namespace (STEMMA-367).

    /// Whether a new tip of `main` of a namespace repository sets a namespace that can be read
    /// as [`Repository::namespace`] reads it: a valid namespace policy, a register, and, if the
    /// policy demands the owners of the namespace, a human owner with an active key in that
    /// register. A tip without them would leave every repository of the namespace without rules
    /// that can be told. `what` names the tip in the reason.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Namespace`] if the store fails ([`NamespaceError::is_failure`]), with
    /// `damaged` where an object on the way to the namespace policy is missing or not canonical.
    pub(super) fn namespace_usable(
        &self,
        tip: &CommitId,
        what: &str,
    ) -> Result<Result<(), Reason>, AcceptError> {
        match self.namespace_at(*tip) {
            Ok(_) => Ok(Ok(())),
            Err(error) if error.is_failure() => {
                let damaged = match &error {
                    NamespaceError::Policy(_) => {
                        self.file_is_damaged(tip, policy::NAMESPACE_FILE_NAME)
                    }
                    _ => false,
                };
                Err(AcceptError::Namespace {
                    source: Box::new(error),
                    damaged,
                })
            }
            Err(NamespaceError::NoPolicy) => Ok(Err(Reason::from_message(&format!(
                "{what} holds no {}",
                policy::NAMESPACE_FILE_NAME
            )))),
            Err(error) => Ok(Err(Reason::from_message(&format!("{what}: {error}")))),
        }
    }
}

#[cfg(test)]
mod tests;
