//! The preview of the verdict about `main` on a hub (ADR-031, STEMMA-452): what the gate would
//! decide now for an open pull request, for a reader who holds no clone and for an agent before
//! it builds the merge commit `M`.
//!
//! [`Repository::preview_main`] reaches the verdict that the accepting operation reaches for a
//! move of `main` ([`verdict_on_hub`](Repository::verdict_on_hub)), from the same inputs, and
//! writes nothing: no record entry, no reference, and no object. The tree merge writes its blobs
//! and trees into a store that keeps them in memory ([`Repository::without_writes`]). The
//! preview is no approval and no promise: it takes no lock, and the gate decides again, from
//! the state of its own call, when the move of `main` arrives.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use super::main::HubState;
use super::statement::{held_of, ReadAccess, StatementError};
use super::{AcceptError, Record, RecordDestination, RecordStep, StatementDestination};
use crate::namespace::Namespace;
use crate::object::{CommitId, TreeId};
use crate::policy::Policy;
use crate::protocol::held::HeldStatement;
use crate::protocol::record::StatementHash;
use crate::protocol::refusal::GateRefusal;
use crate::protocol::{ErrorMessage, QualifiedName, RepositoryId};
use crate::refs::{BranchName, RefKind};
use crate::register::{ModeError, Register};
use crate::repository::verdict::Verdict;
use crate::repository::Repository;

/// What a hub passes to the preview of the verdict about `main`: the repository, its record,
/// its held statements, and its time, as the accepting operation gets them
/// ([`AcceptContext`](super::AcceptContext)). Nothing is appended to either destination.
/// A caller outside the crate builds it with [`new`](Self::new) and the methods `with_...`.
#[non_exhaustive]
pub struct PreviewContext<'a> {
    /// The ID that the hub assigned to the repository (ADR-027), which the chains of the record
    /// name.
    pub repository: RepositoryId,
    /// The record of the repository. Only read.
    pub record: &'a mut dyn RecordDestination,
    /// The held statements of the repository. Only read.
    pub statements: &'a mut dyn StatementDestination,
    /// The time of the hub, in seconds since the Unix epoch (UTC), by which a reservation ends.
    pub time: i64,
    /// The namespace of the repository, whose policy counts beside the policy of the tip of
    /// `main` (ADR-027). `None` outside a namespace.
    pub namespace: Option<&'a Namespace>,
}

impl<'a> PreviewContext<'a> {
    /// The context of one preview: the ID of the repository, its record, its held statements,
    /// and the time of the hub in seconds since the Unix epoch.
    pub fn new(
        repository: RepositoryId,
        record: &'a mut dyn RecordDestination,
        statements: &'a mut dyn StatementDestination,
        time: i64,
    ) -> Self {
        Self {
            repository,
            record,
            statements,
            time,
            namespace: None,
        }
    }

    /// The context with the namespace of the repository (ADR-027).
    #[must_use]
    pub fn with_namespace(mut self, namespace: &'a Namespace) -> Self {
        self.namespace = Some(namespace);
        self
    }
}

impl fmt::Debug for PreviewContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The destinations are ways to a storage, which have no text.
        f.debug_struct("PreviewContext")
            .field("repository", &self.repository)
            .field("time", &self.time)
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

/// What the gate would decide now for a pull request ([`Repository::preview_main`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MainPreview {
    /// The gate would accept a move of `main` from `tip` to a commit `M` with the single parent
    /// `tip` and this tree, if the register and the policy of `M` can be used. The tree is the
    /// clean merge of the head onto `tip`, which the preview did not store.
    Merge {
        /// The tip `T` of `main` that the preview judged against.
        tip: CommitId,
        /// The tree that `M` must have.
        tree: TreeId,
    },
    /// `main` at `tip` holds the change already: the merge of the head onto `tip` changes
    /// nothing, and the gate would refuse every `M`.
    Landed {
        /// The tip `T` of `main` that the preview judged against.
        tip: CommitId,
    },
    /// The gate would refuse the move of `main`, for this reason. The reasons are those of a
    /// refused move ([`GateRefusal`]) but the ones about `M` itself (its parents, its tree, and
    /// whether its register and its policy can be used), which the preview does not see.
    Refused {
        /// The tip `T` of `main` that the preview judged against, or `None` if `main` has no
        /// commit yet, so that the hub holds no pull request.
        tip: Option<CommitId>,
        /// Why the gate would refuse.
        reason: GateRefusal,
    },
}

/// Why the preview of the verdict about `main` has no answer.
/// [`NotReadable`](Self::NotReadable) is the answer to the requester ([`answer`](Self::answer));
/// [`Hub`](Self::Hub) is a failure of the hub.
#[derive(Debug)]
#[non_exhaustive]
pub enum PreviewError {
    /// The requester may not read the repository ([`ReadAccess::Denied`]). The answer is the
    /// same for a pull request that the hub holds and for one that it does not.
    NotReadable,
    /// The hub failed: the repository is not bare, its references, its record, its held
    /// statements, the register of the tip, or its store could not be read. It carries the error
    /// that the accepting operation reports for the same failure.
    Hub(Box<AcceptError>),
}

impl PreviewError {
    /// The error message that answers the requester: [`ErrorMessage::NotReadable`], and `None`
    /// for a failure of the hub.
    pub fn answer(&self) -> Option<ErrorMessage> {
        match self {
            Self::NotReadable => Some(ErrorMessage::NotReadable),
            Self::Hub(_) => None,
        }
    }
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotReadable => f.write_str("the requester may not read the repository"),
            Self::Hub(error) => write!(f, "cannot preview the verdict about `main`: {error}"),
        }
    }
}

// The message includes the message of its cause.
impl Error for PreviewError {}

impl From<AcceptError> for PreviewError {
    fn from(error: AcceptError) -> Self {
        Self::Hub(Box::new(error))
    }
}

/// How often the preview reads the state before a disagreement of the references with the
/// record counts as damage ([`Repository::read_hub_state`]).
const READS: u32 = 3;

/// What the preview reads of a hub: the held statements, the record, and the references as the
/// record leaves them.
type HubRead = (
    Vec<HeldStatement>,
    Record,
    BTreeMap<QualifiedName, CommitId>,
);

impl Repository {
    /// What the gate on a hub would decide now about a move of `main` for the pull request whose
    /// opening is `pull` (ADR-031): the tree that the merge commit `M` must have, that `main`
    /// holds the change already, or the reason of the refusal. It answers a reader without a
    /// clone and an agent that builds `M` itself (ADR-015).
    ///
    /// The verdict is the one of the accepting operation for a move of `main`, from the same
    /// inputs: the tip `T` of `main` with its register and its policy, the policy of the
    /// namespace, the held statements and the merges of the record in the order of the hub, the
    /// heads of the branches, and the time of the hub. The refusals about `M` itself are not
    /// part of it, as there is no `M` yet.
    ///
    /// Nothing is written: no record entry, no held statement, no reference, and no object; the
    /// tree merge keeps its blobs and trees in memory. No lock is taken, so an update that runs
    /// at the same time may change the answer. The references must agree with the record, as
    /// the accepting operation demands: `T` and the heads are where the record leaves them, and
    /// an update whose entry is written and whose moves are not made yet counts as made, as the
    /// next accepting call completes it. The preview is no approval: the gate decides again when
    /// the move of `main` arrives.
    ///
    /// # Errors
    ///
    /// [`PreviewError::NotReadable`] for [`ReadAccess::Denied`], before anything is read.
    /// [`PreviewError::Hub`] if the repository is not bare, a reference stands elsewhere than
    /// the record leaves it ([`AcceptError::Diverged`]), or its references, its record, its held
    /// statements, the register of `T`, the policy of `T`, or the store cannot be read, as the
    /// accepting operation reports them.
    pub fn preview_main(
        &self,
        pull: StatementHash,
        mut context: PreviewContext<'_>,
        access: ReadAccess,
    ) -> Result<MainPreview, PreviewError> {
        if access == ReadAccess::Denied {
            return Err(PreviewError::NotReadable);
        }
        if !self.is_bare() {
            return Err(AcceptError::NotBare {
                path: self.path().to_path_buf(),
            }
            .into());
        }
        let (held, record, references) = self.read_hub_state(&mut context)?;
        let heads: BTreeMap<BranchName, CommitId> = references
            .iter()
            .filter(|(name, _)| name.kind() == RefKind::Branch)
            .map(|(name, commit)| (name.name().clone(), *commit))
            .collect();
        let Some(tip) = references.get(&super::main_reference()).copied() else {
            // Without `main` there is no register, and the hub accepts no opening.
            return Ok(MainPreview::Refused {
                tip: None,
                reason: GateRefusal::NoPull,
            });
        };
        let unreadable = |error: ModeError| AcceptError::Register(Box::new(error));
        let register = Register::at_commit(self.objects(), &tip)
            .map_err(unreadable)?
            .ok_or_else(|| unreadable(ModeError::RegisterMissing))?;
        let further: Vec<Policy> = context
            .namespace
            .map(|namespace| vec![namespace.policy().clone()])
            .unwrap_or_default();
        let state = HubState {
            tip,
            record: &record,
            held: &held,
            register: &register,
            policies: &further,
            now: context.time,
            // Only the check of `M` reads it, which is not part of the preview.
            namespace_repository: false,
            heads: Some(&heads),
        };
        let verdict = self.without_writes().verdict_on_hub(pull, &state)?;
        Ok(match verdict {
            Ok(Verdict::Merge(merge)) => MainPreview::Merge {
                tip,
                tree: merge.tree,
            },
            Ok(Verdict::Landed) => MainPreview::Landed { tip },
            Err(reason) => MainPreview::Refused {
                tip: Some(tip),
                reason,
            },
        })
    }

    /// The held statements, the record, and the references as the record leaves them, read
    /// without the lock and checked as the accepting operation checks them under it.
    ///
    /// The held statements are read before the record and checked after it: the record only
    /// grows, so every statement that was held lies before its last entry. The references are
    /// read after the record and must agree with it ([`agreement`](Self::agreement)); a
    /// reference that stands elsewhere is damage of the hub and no answer about a pull request.
    /// An update that is accepted between the reads can leave a reference ahead of the record
    /// that was read, so a disagreement is read again, [`READS`] times in all, before it counts
    /// as damage.
    fn read_hub_state(&self, context: &mut PreviewContext<'_>) -> Result<HubRead, AcceptError> {
        let mut reads = 1;
        loop {
            let bytes = context
                .statements
                .read()
                .map_err(|source| StatementError::StatementsIo {
                    step: RecordStep::Read,
                    source,
                })
                .map_err(StatementError::into_accept)?;
            let record = Record::read(context.record, context.repository)?;
            let held =
                held_of(&bytes, record.chain.last_number()).map_err(StatementError::into_accept)?;
            match self.agreement(&record, true) {
                Ok(references) => return Ok((held, record, references)),
                Err(AcceptError::Diverged { .. }) if reads < READS => reads += 1,
                Err(error) => return Err(error),
            }
        }
    }
}
