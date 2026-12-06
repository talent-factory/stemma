//! Tests of the checks of a clone against its hub (STEMMA-313): the anchor without a push, `op
//! verify` against the anchors that the hub holds, and the full check of the record, against the
//! hub in memory of the tests of the push.

use std::fs;

use super::*;
use crate::failure::{Classify, FailureKind};
use crate::protocol::anchor::AnchorRefusal;
use crate::protocol::record::{Acceptance, RecordError};
use crate::repository::{AnchorFinding, HubCheckError, LogAnchorError};

/// Cuts the log of `repository` after the entry `keep`, as a restored backup does: the files of
/// the later entries go, and the tip file names `keep`.
fn cut(repository: &Repository, keep: u64) {
    let entries = repository.oplog().entries().unwrap();
    let dir = repository.metadata_dir().join("oplog");
    for entry in entries.iter().filter(|entry| entry.number() > keep) {
        fs::remove_file(dir.join(format!("{:012}", entry.number()))).unwrap();
    }
    let last = entries.iter().find(|entry| entry.number() == keep).unwrap();
    fs::write(
        repository.metadata_dir().join("oplog-tip"),
        format!(
            "stemma-oplog-tip 2\nnumber {keep}\nhash {}\n",
            last.hash().unwrap()
        ),
    )
    .unwrap();
}

/// The number of the last entry of the log of the clone.
fn last_entry(f: &Fixture) -> u64 {
    f.clone.oplog().entries().unwrap().last().unwrap().number()
}

impl Fixture {
    fn send_anchor(&mut self) -> Result<HeldAnchor, AnchorFailure> {
        self.clone
            .send_anchor_to(&origin(), &address(), &mut self.wire, &daniel())
    }

    fn verify_anchors(&mut self) -> Result<crate::repository::AnchorCheck, HubCheckError> {
        self.clone.verify_anchors_at(&origin(), &mut self.wire)
    }

    fn verify_record(&mut self) -> Result<crate::repository::RecordCheck, HubCheckError> {
        self.clone.verify_record(&origin(), &mut self.wire)
    }

    /// `main` on the hub with the root, and the branch `feature` with a commit on it: two record
    /// entries and two receipts in the log.
    fn two_pushes(&mut self) {
        let root = self.root();
        self.push("heads/main", root).unwrap().unwrap();
        let register = register_of().encode();
        let files = self.files_with(&register, &[("src/two.rs", "two\n")]);
        let feature = self.commit("daniel", &files, vec![root]);
        self.push("heads/feature", feature).unwrap().unwrap();
    }
}

// The anchor without a push.

#[test]
fn an_anchor_without_a_push_is_confirmed_and_kept() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    // A local entry after the push, which no anchor covers yet.
    f.set("topic", root);
    let held = f.send_anchor().unwrap();
    assert!(held.is_confirmed());
    assert_eq!(held.tip().number, last_entry(&f));
    assert_eq!(held.number(), 2, "the second anchor of the log");
    assert_eq!(f.clone.last_confirmation(&origin()).unwrap(), Some(held));
    // The same tip again is answered with the same confirmation, and nothing is appended.
    let again = f.send_anchor().unwrap();
    assert_eq!(again.number(), 2);

    let check = f.verify_anchors().unwrap();
    assert_eq!(check.confirmed, 2);
    assert_eq!(check.last.map(|point| point.number), Some(last_entry(&f)));
    assert!(check.contradictions.is_empty());
}

#[test]
fn an_anchor_on_a_bare_repository_and_to_an_unknown_remote_is_refused() {
    let mut f = Fixture::new();
    let other = RemoteName::try_new("other").unwrap();
    let error = f
        .clone
        .send_anchor_to(&other, &address(), &mut f.wire, &daniel())
        .unwrap_err();
    assert!(
        matches!(&error, AnchorFailure::Log(inner) if matches!(**inner, LogAnchorError::NoRemote(_))),
        "{error}"
    );
    let error = f.clone.verify_record(&other, &mut f.wire).unwrap_err();
    assert!(matches!(error, HubCheckError::NoSuchRemote(_)), "{error}");
    let hub = Repository::open_bare(f.hub().repository.path()).unwrap();
    let error = hub.verify_anchors_at(&origin(), &mut f.wire).unwrap_err();
    assert!(
        matches!(error, HubCheckError::Refs(RefError::Bare { .. })),
        "{error}"
    );
}

// `op verify` against the anchors of the hub.

#[test]
fn a_cut_log_is_found_against_the_anchors_of_the_hub_and_its_anchor_contradicts() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let before = last_entry(&f);
    f.set("topic", root);
    let confirmed = f.send_anchor().unwrap();
    cut(&f.clone, before);

    let error = f.verify_anchors().unwrap_err();
    assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
    assert!(
        matches!(
            &error,
            HubCheckError::Log(inner) if matches!(
                &**inner,
                LogAnchorError::Confirmation(AnchorFinding::Cut { anchor, last })
                    if *anchor == confirmed.tip() && *last == Some(before)
            )
        ),
        "{error}"
    );
    // The clone finds it before it signs.
    let error = f.send_anchor().unwrap_err();
    assert!(
        matches!(&error, AnchorFailure::Log(inner) if matches!(**inner, LogAnchorError::Diverged(_))),
        "{error}"
    );

    // Without the kept confirmation the clone signs, the log grows again with another entry,
    // and the hub holds the anchor as contradicting and names the anchor that it confirmed.
    fs::remove_file(f.clone.metadata_dir().join("anchors").join("origin")).unwrap();
    f.set("other", root);
    let error = f.send_anchor().unwrap_err();
    let AnchorFailure::Refused(ErrorMessage::AnchorRefused(refusal)) = &error else {
        panic!("{error}");
    };
    assert_eq!(
        refusal,
        &AnchorRefusal::Contradicts {
            held: confirmed.tip()
        }
    );
    // The check reads the contradicting anchor and still names the rewritten entry.
    let error = f.verify_anchors().unwrap_err();
    assert!(
        matches!(
            &error,
            HubCheckError::Log(inner) if matches!(
                &**inner,
                LogAnchorError::Confirmation(AnchorFinding::Rewritten { .. })
            )
        ),
        "{error}"
    );
}

// The full check of the record.

#[test]
fn the_record_is_checked_from_the_first_receipt_and_every_receipt_is_found() {
    let mut f = Fixture::new();
    f.two_pushes();
    let check = f.verify_record().unwrap();
    assert_eq!(check.first, 1);
    assert_eq!(check.last, 2);
    assert_eq!(check.entries, 2);
    assert_eq!(check.receipts, 2);
    assert!(check.unchecked.is_empty(), "{:?}", check.unchecked);
}

#[test]
fn a_record_without_a_receipt_is_read_from_its_first_entry() {
    let mut f = Fixture::new();
    let check = f.verify_record().unwrap();
    assert_eq!((check.first, check.last, check.entries), (1, 0, 0));
    assert_eq!(check.receipts, 0);
}

/// A transport to the hub that serves the record without its entries after `keep`, behind a list
/// of references that still names them: a hub that cuts its record when it is read.
struct CutRecord<'a> {
    wire: &'a mut Wire,
    keep: usize,
}

impl crate::transport::SignIn for CutRecord<'_> {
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

impl Transport for CutRecord<'_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.wire.refs()
    }

    fn fetch(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.fetch(request)
    }

    fn ref_update(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.ref_update(request)
    }

    fn record(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        let Answer::Message(mut body) = self.wire.record(request)? else {
            panic!("the hub refused the record");
        };
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes).unwrap();
        let kept: Vec<u8> = read_record(&bytes)
            .unwrap()
            .iter()
            .take(self.keep)
            .flat_map(RecordEntry::encode)
            .collect();
        Ok(Answer::Message(Box::new(io::Cursor::new(kept))))
    }
}

#[test]
fn a_record_that_the_hub_cut_is_found_at_the_receipt() {
    let mut f = Fixture::new();
    f.two_pushes();
    let mut wire = CutRecord {
        wire: &mut f.wire,
        keep: 1,
    };
    let error = f.clone.verify_record(&origin(), &mut wire).unwrap_err();
    assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
    assert!(
        matches!(
            &error,
            HubCheckError::ReceiptMissing { receipt, last: 1 } if receipt.number == 2
        ),
        "{error}"
    );
    assert!(error.to_string().contains("the record was cut"), "{error}");
}

#[test]
fn a_list_that_names_a_later_entry_than_the_record_is_found() {
    let mut f = Fixture::new();
    f.two_pushes();
    // A third entry from another clone of the same actor, which this clone holds no receipt
    // of; the hub serves the record without it, and its list names it as the last entry of
    // `feature`.
    let root = f.hub().branch("main").unwrap();
    let moved = f.hub().move_of("heads/feature", root, None);
    let payload =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap();
    f.hub().accept(&payload.sign(&daniel()).unwrap()).unwrap();
    let mut wire = CutRecord {
        wire: &mut f.wire,
        keep: 2,
    };
    let error = f.clone.verify_record(&origin(), &mut wire).unwrap_err();
    assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
    assert!(
        matches!(&error, HubCheckError::ListDisagrees { name: listed } if listed == &name("heads/feature")),
        "{error}"
    );
}

#[test]
fn a_record_entry_that_the_hub_rewrote_is_found_at_the_receipt() {
    let mut f = Fixture::new();
    f.two_pushes();
    let entries = f.hub().entries();
    // The hub writes entry 2 again, with another time, and signs it with its own key.
    let mut chain = Chain::new(repository_id());
    chain.accept(&entries[0]).unwrap();
    let second = &entries[1];
    let mut bytes = entries[0].encode();
    let acceptance = Acceptance {
        time: second.time() + 60,
        register: second.register(),
        policies: second.policies().to_vec(),
        fast_forward: BTreeSet::new(),
        actor: second.actor().clone(),
    };
    let rewritten = chain
        .append(second.update(), acceptance, &hub_key(), &mut bytes)
        .unwrap();
    f.hub().record.borrow_mut().0 = bytes;
    let error = f.verify_record().unwrap_err();
    assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
    assert!(
        matches!(
            &error,
            HubCheckError::ReceiptRewritten { receipt, found }
                if receipt.number == 2 && *found == rewritten.hash()
        ),
        "{error}"
    );
    assert!(error.to_string().contains("rewrote its record"), "{error}");
}

#[test]
fn a_record_signed_by_another_key_does_not_hold() {
    let mut f = Fixture::new();
    f.two_pushes();
    // A third entry that another key signs: the clone holds no receipt of it.
    f.hub().rogue.set(true);
    let root = f.hub().branch("main").unwrap();
    let moved = f.hub().move_of("heads/other", root, None);
    let payload =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap();
    f.hub().accept(&payload.sign(&daniel()).unwrap()).unwrap();
    let error = f.verify_record().unwrap_err();
    assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
    assert!(
        matches!(
            error,
            HubCheckError::Chain(RecordError::HubKey { number: 3 })
        ),
        "{error}"
    );
}

#[test]
fn a_list_that_names_a_reference_that_the_record_from_entry_1_never_lists_is_found() {
    let mut f = Fixture::new();
    f.two_pushes();
    // `topic` exists only in entry 3, which the hub leaves out of the record it serves.
    let root = f.hub().branch("main").unwrap();
    let moved = f.hub().move_of("heads/topic", root, None);
    let payload =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap();
    f.hub().accept(&payload.sign(&daniel()).unwrap()).unwrap();
    let mut wire = CutRecord {
        wire: &mut f.wire,
        keep: 2,
    };
    let error = f.clone.verify_record(&origin(), &mut wire).unwrap_err();
    assert!(
        matches!(&error, HubCheckError::ListDisagrees { name: listed } if listed == &name("heads/topic")),
        "{error}"
    );
}

/// A transport to the hub on which another writer moves `feature` after the list of
/// references is read and before the record is.
struct PushInBetween<'a> {
    wire: &'a mut Wire,
}

impl crate::transport::SignIn for PushInBetween<'_> {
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

impl Transport for PushInBetween<'_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.wire.refs()
    }

    fn fetch(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.fetch(request)
    }

    fn ref_update(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.ref_update(request)
    }

    fn record(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        let hub = self.wire.side();
        let root = hub.branch("main").unwrap();
        let moved = hub.move_of("heads/feature", root, None);
        let payload =
            RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
                .unwrap();
        hub.accept(&payload.sign(&daniel()).unwrap()).unwrap();
        self.wire.record(request)
    }
}

#[test]
fn a_push_between_the_list_and_the_record_is_no_disagreement() {
    let mut f = Fixture::new();
    f.two_pushes();
    let mut wire = PushInBetween { wire: &mut f.wire };
    let check = f.clone.verify_record(&origin(), &mut wire).unwrap();
    assert_eq!((check.entries, check.last, check.receipts), (3, 3, 2));
}

#[test]
fn the_receipts_count_from_the_last_addition_of_the_remote_and_the_check_starts_there() {
    let mut f = Fixture::new();
    f.two_pushes();
    f.clone
        .remove_remote(&origin(), &human("daniel"), &AllowAll)
        .unwrap();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    f.clone
        .add_remote(
            &origin(),
            &RemoteSetup::new(address),
            &mut f.wire,
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    // The receipts of before name no entry of the remote as it is configured now.
    let check = f.verify_record().unwrap();
    assert_eq!((check.first, check.receipts, check.entries), (1, 0, 2));
    // A receipt after it: the check reads from its entry and checks that entry in full.
    let root = f.hub().branch("main").unwrap();
    f.push("heads/late", root).unwrap().unwrap();
    let check = f.verify_record().unwrap();
    assert_eq!((check.first, check.last, check.entries), (3, 3, 1));
    assert_eq!(check.receipts, 1);
}

#[test]
fn the_receipts_of_another_remote_are_not_checked_against_this_hub() {
    let mut f = Fixture::new();
    f.two_pushes();
    // A second remote on a hub of its own, with a push and its receipt in the same log.
    let backup = RemoteName::try_new("backup").unwrap();
    let mut other: Wire = MemoryTransport::new(Hub::new());
    let address_of = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    f.clone
        .add_remote(
            &backup,
            &RemoteSetup::new(address_of),
            &mut other,
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    let root = f.hub().branch("main").unwrap();
    let target = PushTarget::new(name("heads/main"), Some(root));
    f.clone
        .push_with(
            &backup,
            &address(),
            &[target],
            &mut other,
            &daniel(),
            &human("daniel"),
            &AllowAll,
            PIECE_BYTES,
        )
        .unwrap()
        .unwrap();
    let check = f.verify_record().unwrap();
    assert_eq!((check.receipts, check.entries), (2, 2));
    let check = f.clone.verify_record(&backup, &mut other).unwrap();
    assert_eq!((check.receipts, check.entries), (1, 1));
}

#[test]
fn a_contradicting_anchor_is_shown_and_the_check_holds() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    f.set("topic", root);
    let confirmed = f.send_anchor().unwrap();
    // A second writer of the same log sends an anchor of an earlier entry, which arrives late:
    // the hub holds it as contradicting, and the log still holds every confirmed entry.
    let entries = f.clone.oplog().entries().unwrap();
    // The entry before the push, which no confirmed anchor names.
    let earlier = &entries[entries.len() - 3];
    let tip = crate::protocol::anchor::Point {
        number: earlier.number(),
        hash: earlier.hash().unwrap(),
    };
    let payload = crate::protocol::anchor::AnchorPayload::try_new(
        address(),
        repository_id(),
        f.clone.log_id().unwrap(),
        tip,
        None,
        daniel().public(),
    )
    .unwrap();
    let late = payload.sign(&daniel()).unwrap();
    assert!(f.hub().anchor(&late).is_err());

    let check = f.verify_anchors().unwrap();
    assert_eq!(check.last, Some(confirmed.tip()));
    let [held] = check.contradictions.as_slice() else {
        panic!("{:?}", check.contradictions);
    };
    assert_eq!(held.tip(), tip);
}

// A change of the key of the hub.

/// The new key of the hub after [`Hub::rotate`].
fn new_hub_key() -> Seeded {
    Seeded::new(8)
}

/// The hub changes its key, and the clone pins the new one again, as a human does after a
/// comparison on a second channel (ADR-026).
fn rotate_and_pin(f: &mut Fixture) {
    f.hub().rotate(8);
    let list = crate::repository::fetch::read_ref_list(&mut f.wire).unwrap();
    f.clone
        .pin_hub_key_again(
            &origin(),
            &list,
            &new_hub_key().public().fingerprint(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
}

#[test]
fn the_anchors_held_before_a_change_of_the_key_of_the_hub_still_hold() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    let old = f.clone.last_confirmation(&origin()).unwrap().unwrap();
    assert_eq!(old.hub_key(), hub_key().public());
    rotate_and_pin(&mut f);

    // The anchor of before is checked against the former key that the list names.
    let check = f.verify_anchors().unwrap();
    assert_eq!(check.confirmed, 1);
    // The kept confirmation of the old key does not stop the next anchor, which the new key
    // confirms.
    f.set("topic", root);
    let held = f.send_anchor().unwrap();
    assert_eq!(held.hub_key(), new_hub_key().public());
    assert_eq!(held.number(), 2);
    let check = f.verify_anchors().unwrap();
    assert_eq!(check.confirmed, 2);
    assert_eq!(check.last.map(|point| point.number), Some(last_entry(&f)));
    // The record across the change holds as well.
    let check = f.verify_record().unwrap();
    assert_eq!(check.entries, 1);
}

#[test]
fn a_former_key_of_the_hub_holds_no_anchor_outside_its_range() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    // Held at record entry 1 by the key of the hub of then.
    let old = f.clone.last_confirmation(&origin()).unwrap().unwrap();
    assert_eq!(old.record(), 1);
    let keys = |first: u64, last: u64| {
        let former = crate::protocol::FormerKey::try_new(first, last, hub_key().public());
        let former = FormerKeys::sign(
            repository_id(),
            &new_hub_key().public(),
            vec![former.unwrap()],
            &new_hub_key(),
        )
        .unwrap();
        HubKeys::try_new(new_hub_key().public(), former).unwrap()
    };
    // From just before its first entry to its last one.
    assert!(keys(1, 1).held(&old));
    assert!(keys(2, 5).held(&old));
    assert!(!keys(3, 5).held(&old), "held before the range of the key");
    // A stolen key is worth nothing after its range.
    let late = HubKeys::try_new(new_hub_key().public(), FormerKeys::none()).unwrap();
    assert!(
        !late.held(&old),
        "the old key is no former key of this list"
    );
}

#[test]
fn an_anchor_of_a_key_that_the_list_does_not_name_is_refused() {
    let mut f = Fixture::new();
    let root = f.root();
    f.push("heads/main", root).unwrap().unwrap();
    // The clone pins another key, but the list names no former key: the anchor of the old key
    // is not one of the hub.
    f.hub().rotate(8);
    f.hub().former.borrow_mut().clear();
    let list = crate::repository::fetch::read_ref_list(&mut f.wire).unwrap();
    f.clone
        .pin_hub_key_again(
            &origin(),
            &list,
            &new_hub_key().public().fingerprint(),
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    let error = f.verify_anchors().unwrap_err();
    assert!(
        matches!(
            &error,
            HubCheckError::Log(inner) if matches!(
                **inner,
                LogAnchorError::Confirmation(AnchorFinding::HubKey { position: 1 })
            )
        ),
        "{error}"
    );
    assert_eq!(error.kind(), FailureKind::Other);
}

#[test]
fn a_list_that_disagrees_is_found_when_the_record_is_read_from_a_later_receipt() {
    let mut f = Fixture::new();
    f.two_pushes();
    // The remote is added again, so its first receipt is the one of the next push, entry 3.
    f.clone
        .remove_remote(&origin(), &human("daniel"), &AllowAll)
        .unwrap();
    let remote_address =
        RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    f.clone
        .add_remote(
            &origin(),
            &RemoteSetup::new(remote_address),
            &mut f.wire,
            &human("daniel"),
            &AllowAll,
        )
        .unwrap();
    let root = f.hub().branch("main").unwrap();
    f.push("heads/late", root).unwrap().unwrap();
    // Entry 4 moves `late` again from another clone; the hub serves the record from entry 3
    // without it, and its list names it.
    let later = f.hub().branch("feature").unwrap();
    let moved = f.hub().move_of("heads/late", later, None);
    let payload =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap();
    f.hub().accept(&payload.sign(&daniel()).unwrap()).unwrap();
    let mut wire = CutRecord {
        wire: &mut f.wire,
        keep: 1,
    };
    let error = f.clone.verify_record(&origin(), &mut wire).unwrap_err();
    assert_eq!(error.kind(), FailureKind::Damaged, "{error}");
    assert!(
        matches!(&error, HubCheckError::ListDisagrees { name: listed } if listed == &name("heads/late")),
        "{error}"
    );
}
