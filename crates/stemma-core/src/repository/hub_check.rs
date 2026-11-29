//! The checks of a clone against the hub of a remote (ADR-026, STEMMA-313): the anchor of the
//! tip of the log without a push, `op verify` against the anchors that the hub holds for the
//! log, and the full check of the record of ref updates.
//!
//! The three operations read the configuration of the remote, which must hold a pinned key, and
//! speak to the hub through a [`Transport`] that the caller made and signed in where the remote
//! asks for it. Sending an anchor needs a token, that is a key in the register; the two checks
//! read what everyone who may read the repository reads.
//!
//! - [`Repository::send_anchor_to`] is step 6 of a push on its own: it builds the anchor of the
//!   tip, sends it, and keeps the confirmation.
//! - [`Repository::verify_anchors_at`] asks for the anchors of the ID of this log and checks the
//!   log against them ([`Repository::verify_anchors`]). Contradicting anchors are returned, not
//!   refused: they block nothing, they are shown.
//! - [`Repository::verify_record`] reads the record from the first receipt that the log of the
//!   clone names for the remote (from entry 1 without one), checks the chain, the signature of
//!   the hub by record number, and the standing of each actor, finds every receipt of the log
//!   again with its hash, and compares the last entry of each name with the list of references.
//!   A push and a fetch check one receipt each and keep their number of requests; this command
//!   checks the whole record.
//!
//! Nothing here writes, except [`send_anchor_to`](Repository::send_anchor_to), which keeps the
//! confirmation as a push does (ADR-009). None of them writes an entry of the log.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

use super::anchor::{AnchorCheck, LogAnchorError};
use super::fetch::{self, read_ref_list, FetchError};
use super::push::AnchorFailure;
use super::Repository;
use crate::oplog::{OpLogError, Receipt, Record};
use crate::protocol::anchor::HeldAnchor;
use crate::protocol::anchor::{read_held_anchors, AnchorsRequest, HeldAnchorParseError};
use crate::protocol::held::Range;
use crate::protocol::record::{
    read_record, Chain, HubAddress, RecordEntry, RecordError, RecordParseError,
};
use crate::protocol::{ErrorMessage, QualifiedName, RecordHash};
use crate::refs::RefError;
use crate::remote::{HubKeyError, RemoteConfig, RemoteError, RemoteName};
use crate::signature::Signer;
use crate::transport::{Answer, Transport, TransportError};

use super::MAX_HELD_LIST;

/// The longest answer that the reading of the anchors of a log or of the record reads: the bound
/// of the list of held statements, 256 MiB.
pub const MAX_HUB_LIST: u64 = MAX_HELD_LIST;

/// What [`Repository::verify_record`] found: the record holds, from its first number on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordCheck {
    /// The number of the first entry that was read: the first receipt of the log for the
    /// remote, or 1 without one.
    pub first: u64,
    /// The number of the last entry that the hub holds, or 0 for an empty record.
    pub last: u64,
    /// How many entries were read and checked.
    pub entries: usize,
    /// How many receipts of the log were found again with their hashes.
    pub receipts: usize,
    /// The entries whose actor could not be checked because the register commit is not in the
    /// store of the clone ([`Standing::NoLongerCheckable`](crate::protocol::record::Standing)):
    /// their chains and signatures hold.
    pub unchecked: Vec<u64>,
}

/// Why a check against the hub of a remote failed, or what it found wrong.
#[derive(Debug)]
#[non_exhaustive]
pub enum HubCheckError {
    /// The repository is bare.
    Refs(RefError),
    /// The configuration of the remote cannot be read.
    Remote(RemoteError),
    /// There is no remote of that name.
    NoSuchRemote(RemoteName),
    /// The configuration holds no pinned key, or the list of references names another key or
    /// another repository.
    HubKey(HubKeyError),
    /// The list of references could not be read.
    List(Box<FetchError>),
    /// The request got no answer.
    Transport(TransportError),
    /// The answer could not be read to its end, is too long, or is an error that cannot be read.
    Answer(Box<FetchError>),
    /// The hub answered an error, such as [`ErrorMessage::NotReadable`].
    Refused(ErrorMessage),
    /// The answer is no list of held anchors.
    Anchors(HeldAnchorParseError),
    /// The answer is no list of record entries.
    Record(Box<RecordParseError>),
    /// The log, its ID, or the kept confirmation cannot be read, or the log does not agree with
    /// the anchors of the hub ([`LogAnchorError::Confirmation`] with its finding).
    Log(Box<LogAnchorError>),
    /// The log cannot be read.
    OpLog(Box<OpLogError>),
    /// The record does not hold: an entry does not continue the chain, is not signed by the key
    /// of the hub for its number, or names an actor that does not stand in its register.
    Chain(RecordError),
    /// The record ends before a receipt that the log names: the hub cut its record, or serves
    /// it cut. Carries the receipt and the number of the last entry read (0 for none).
    ReceiptMissing {
        /// The receipt of the log.
        receipt: Receipt,
        /// The number of the last entry of the record that was read.
        last: u64,
    },
    /// The record holds another entry at the number of a receipt that the log names, signed by
    /// the key of the hub: the hub rewrote its record. Carries the receipt and the hash found.
    ReceiptRewritten {
        /// The receipt of the log.
        receipt: Receipt,
        /// The hash of the entry with that number in the record.
        found: RecordHash,
    },
    /// The list of references names an entry for a reference that is none of the entries of
    /// that name in the record that was read (nor the one before the first of them), or names
    /// a reference that a record read from entry 1 never lists: one of the two leaves entries
    /// out.
    ListDisagrees {
        /// The reference.
        name: QualifiedName,
    },
}

impl fmt::Display for HubCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refs(error) => error.fmt(f),
            Self::Remote(error) => error.fmt(f),
            Self::NoSuchRemote(name) => write!(f, "there is no remote `{name}`"),
            Self::HubKey(error) => error.fmt(f),
            Self::List(error) => write!(f, "the list of references: {error}"),
            Self::Transport(error) => error.fmt(f),
            Self::Answer(error) => write!(f, "the answer of the hub: {error}"),
            Self::Refused(message) => write!(f, "the hub refused the request: {message}"),
            Self::Anchors(error) => write!(f, "the anchors of the hub cannot be read: {error}"),
            Self::Record(error) => write!(f, "the record of the hub cannot be read: {error}"),
            Self::Log(error) => error.fmt(f),
            Self::OpLog(error) => error.fmt(f),
            Self::Chain(error) => write!(f, "the record of the hub does not hold: {error}"),
            Self::ReceiptMissing { receipt, last } => write!(
                f,
                "the log names the receipt of record entry {} with the hash {}, and the record \
                 of the hub, which ends at entry {last}, does not hold it: the record was cut",
                receipt.number, receipt.hash
            ),
            Self::ReceiptRewritten { receipt, found } => write!(
                f,
                "the log names the receipt of record entry {} with the hash {}, and the hub \
                 holds that entry with the hash {found}: the hub rewrote its record",
                receipt.number, receipt.hash
            ),
            Self::ListDisagrees { name } => write!(
                f,
                "the list of references names another last record entry for `{name}` than the \
                 record: one of them leaves entries out"
            ),
        }
    }
}

// Each message is or includes the message of its cause.
impl Error for HubCheckError {}

impl Repository {
    /// Sends the anchor of the tip of the log to the hub of `remote` without a push (ADR-026):
    /// builds it with `signer`, the key of the actor, for the hub `hub`, sends it through
    /// `transport`, which the caller signed in, and keeps the confirmation. It is step 6 of a
    /// push ([`push`](Self::push)) on its own, and writes no entry of the log.
    ///
    /// # Errors
    ///
    /// [`AnchorFailure::Log`] if the anchor cannot be built, among them
    /// [`LogAnchorError::Diverged`] for a log that does not hold the kept confirmation,
    /// [`AnchorFailure::Transport`] and [`AnchorFailure::Answer`] if no answer came,
    /// [`AnchorFailure::Refused`] for an error of the hub, such as
    /// [`AnchorRefusal::Contradicts`](crate::protocol::anchor::AnchorRefusal::Contradicts) with
    /// the anchor that the hub holds, [`AnchorFailure::Unreadable`], and
    /// [`AnchorFailure::NotKept`] if the confirmation does not hold or cannot be kept.
    ///
    /// On a bare repository the call is refused before anything else, with
    /// [`AnchorFailure::Log`] and the error [`Bare`](crate::refs::RefError::Bare) of the
    /// references; see [`is_bare`](crate::repository::Repository::is_bare).
    pub fn send_anchor_to(
        &self,
        remote: &RemoteName,
        hub: &HubAddress,
        transport: &mut dyn Transport,
        signer: &dyn Signer,
    ) -> Result<HeldAnchor, AnchorFailure> {
        self.require_oplog("send the anchor of the log")
            .map_err(|error| AnchorFailure::Log(Box::new(LogAnchorError::from(error))))?;
        self.send_anchor(remote, hub, transport, signer)
    }

    /// `op verify` against the anchors that the hub of `remote` holds for the ID of this log
    /// (ADR-026): asks for them through `transport` and checks the log against them
    /// ([`verify_anchors`](Self::verify_anchors)). The contradicting anchors are returned; they
    /// block nothing.
    ///
    /// # Errors
    ///
    /// [`HubCheckError::Remote`], [`HubCheckError::NoSuchRemote`], [`HubCheckError::HubKey`]
    /// for a remote without a pinned key, [`HubCheckError::Log`] for the ID of the log, the
    /// errors of the request ([`HubCheckError::Transport`], [`HubCheckError::Answer`],
    /// [`HubCheckError::Refused`], [`HubCheckError::Anchors`]), and [`HubCheckError::Log`]
    /// with [`LogAnchorError::Confirmation`] and the first finding of the check.
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn verify_anchors_at(
        &self,
        remote: &RemoteName,
        transport: &mut dyn Transport,
    ) -> Result<AnchorCheck, HubCheckError> {
        self.require_oplog("verify the log against the anchors of a hub")
            .map_err(HubCheckError::Refs)?;
        let config = self.pinned_config(remote)?;
        config.pinned_key().map_err(HubCheckError::HubKey)?;
        let log = self
            .log_id()
            .map_err(|error| HubCheckError::Log(Box::new(error)))?;
        let request = AnchorsRequest::new(log).encode();
        let answer = transport
            .anchors(&mut request.as_slice())
            .map_err(HubCheckError::Transport)?;
        let bytes = read_list(answer)?;
        let held = read_held_anchors(&bytes).map_err(HubCheckError::Anchors)?;
        // An anchor that the hub held before it changed its key is checked against the former
        // keys of its list (ADR-026); only then is the list asked for.
        let pinned = config.pinned_key().map_err(HubCheckError::HubKey)?;
        let list = if held.iter().any(|anchor| anchor.hub_key() != *pinned) {
            Some(read_ref_list(transport).map_err(|error| HubCheckError::List(Box::new(error)))?)
        } else {
            None
        };
        self.verify_anchors(remote, &held, list.as_ref())
            .map_err(|error| HubCheckError::Log(Box::new(error)))
    }

    /// The full check of the record of the hub of `remote` (ADR-025, ADR-026): reads the list of
    /// references for the keys of the hub, then the record through `transport` from the first
    /// receipt that the log names for the remote (from entry 1 without one), and checks it
    /// ([`Chain::verify`]): the chain of the repository and of every name, the signature of the
    /// key of the hub for each number, and that each actor stood in the register that its entry
    /// names, as far as the store holds that commit. Every receipt of the log for the remote
    /// must be in the record with its hash, and the last entry of every reference that the list
    /// names and the record lists must be the one of the list.
    ///
    /// The receipts count from the last entry that added or removed the remote: a remote that
    /// was added again may name another repository.
    ///
    /// # Errors
    ///
    /// [`HubCheckError::Remote`], [`HubCheckError::NoSuchRemote`], [`HubCheckError::HubKey`]
    /// for a remote without a pinned key or a list of another key or repository,
    /// [`HubCheckError::OpLog`] for the log, [`HubCheckError::List`] for the list of
    /// references, the errors of the request ([`HubCheckError::Transport`],
    /// [`HubCheckError::Answer`], [`HubCheckError::Refused`], [`HubCheckError::Record`]), and
    /// the findings: [`HubCheckError::Chain`], [`HubCheckError::ReceiptMissing`],
    /// [`HubCheckError::ReceiptRewritten`], and [`HubCheckError::ListDisagrees`].
    ///
    /// On a bare repository the call is refused before anything else, with the error
    /// [`Bare`](crate::refs::RefError::Bare) of the references; see
    /// [`is_bare`](crate::repository::Repository::is_bare).
    pub fn verify_record(
        &self,
        remote: &RemoteName,
        transport: &mut dyn Transport,
    ) -> Result<RecordCheck, HubCheckError> {
        self.require_oplog("verify the record of a hub")
            .map_err(HubCheckError::Refs)?;
        let config = self.pinned_config(remote)?;
        config.pinned_key().map_err(HubCheckError::HubKey)?;
        let receipts = self.receipts_of(remote)?;
        let list =
            read_ref_list(transport).map_err(|error| HubCheckError::List(Box::new(error)))?;
        let keys = config.hub_keys(&list).map_err(HubCheckError::HubKey)?;
        let first = receipts.iter().map(|receipt| receipt.number).min();
        let range = Range::try_new(first.unwrap_or(1), None)
            .expect("a receipt has a number from 1 on")
            .encode();
        let answer = transport
            .record(&mut range.as_slice())
            .map_err(HubCheckError::Transport)?;
        let bytes = read_list(answer)?;
        let entries =
            read_record(&bytes).map_err(|error| HubCheckError::Record(Box::new(error)))?;
        let last = entries.last().map_or(0, |entry| entry.number());
        // The receipts first: a cut or a rewrite at a receipt is named as such, and not as the
        // break of the chain that it also is.
        for receipt in &receipts {
            match entries
                .iter()
                .find(|entry| entry.number() == receipt.number)
            {
                None => {
                    return Err(HubCheckError::ReceiptMissing {
                        receipt: *receipt,
                        last,
                    })
                }
                Some(entry) if entry.hash() != receipt.hash && keys.signed(entry) => {
                    return Err(HubCheckError::ReceiptRewritten {
                        receipt: *receipt,
                        found: entry.hash(),
                    })
                }
                Some(_) => {}
            }
        }
        // The chain begins before the entry of the first receipt, so that entry is checked as
        // every later one: its link, its key, its actor, and the names it moves. Its hash was
        // compared with the receipt above.
        let mut chain = match (first, entries.first().and_then(RecordEntry::previous)) {
            (Some(number), Some(previous)) if number > 1 => {
                Chain::after(config.repository, number - 1, previous)
            }
            _ => Chain::new(config.repository),
        };
        let unchecked = chain
            .verify(&entries, &keys, self.objects())
            .map_err(HubCheckError::Chain)?;
        // The entries of every name in what was read, and the entry before the first of them
        // that the update names as `previous`. The list was read before the record, so a push
        // in between leaves it at an earlier entry of the name, which is no disagreement.
        let mut known: BTreeMap<&QualifiedName, BTreeSet<RecordHash>> = BTreeMap::new();
        for entry in &entries {
            for moved in entry.update().payload().moves() {
                let hashes = known.entry(moved.name()).or_insert_with(|| {
                    moved
                        .previous()
                        .into_iter()
                        .collect::<BTreeSet<RecordHash>>()
                });
                hashes.insert(entry.hash());
            }
        }
        // Read from entry 1, the record names every reference that the list names; read from a
        // receipt, a reference that it does not name may have its last entry before it.
        let whole = first.is_none_or(|number| number == 1);
        for reference in list.references() {
            let agrees = match known.get(reference.name()) {
                Some(hashes) => hashes.contains(&reference.entry()),
                None => !whole,
            };
            if !agrees {
                return Err(HubCheckError::ListDisagrees {
                    name: reference.name().clone(),
                });
            }
        }
        Ok(RecordCheck {
            first: first.unwrap_or(1),
            last,
            entries: entries.len(),
            receipts: receipts.len(),
            unchecked,
        })
    }

    /// The configuration of `remote`.
    fn pinned_config(&self, remote: &RemoteName) -> Result<RemoteConfig, HubCheckError> {
        self.remote(remote)
            .map_err(HubCheckError::Remote)?
            .ok_or_else(|| HubCheckError::NoSuchRemote(remote.clone()))
    }

    /// The receipts that the entries `push` of the log name for `remote`, since the last entry
    /// that added or removed it.
    fn receipts_of(&self, remote: &RemoteName) -> Result<Vec<Receipt>, HubCheckError> {
        let entries = self
            .oplog()
            .verify()
            .map_err(|error| HubCheckError::OpLog(Box::new(error)))?;
        let mut receipts = Vec::new();
        for entry in &entries {
            match entry.record() {
                Record::RemoteConfig(config) if config.remote() == remote => receipts.clear(),
                Record::Change(change) => {
                    let Some(receipt) = change.receipt() else {
                        continue;
                    };
                    if change
                        .remotes()
                        .iter()
                        .any(|(name, _)| &name.remote == remote)
                    {
                        receipts.push(*receipt);
                    }
                }
                _ => {}
            }
        }
        Ok(receipts)
    }
}

/// Reads an answer that is a list, up to [`MAX_HUB_LIST`] bytes, or the error that the hub
/// answered.
fn read_list(answer: Answer<'_>) -> Result<Vec<u8>, HubCheckError> {
    match answer {
        Answer::Message(body) => fetch::read_bounded(body, MAX_HUB_LIST)
            .map_err(|error| HubCheckError::Answer(Box::new(error))),
        Answer::Error(body) => Err(match fetch::refused(body) {
            FetchError::Refused(message) => HubCheckError::Refused(message),
            other => HubCheckError::Answer(Box::new(other)),
        }),
    }
}
