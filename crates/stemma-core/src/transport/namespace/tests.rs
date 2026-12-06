//! The tests of the requests of a client to a namespace (STEMMA-322) over the transport in
//! memory, against a hub that holds the list of a namespace, folds it before it accepts a
//! statement, and seals what it accepts, as stemma-hub does.

use std::cell::RefCell;

use super::*;
use crate::object::CommitId;
use crate::protocol::namespace::requests::tests::{example_created, example_list, example_new};
use crate::protocol::namespace::{
    HeldNamespaceStatement, Name, NamespaceId, NamespaceKind, NamespaceLines, NamespaceRefusal,
    Refused, Right, SignedBy,
};
use crate::protocol::record::tests::Seeded;
use crate::register::Identity;
use crate::transport::{HubSide, MemoryTransport, NamespaceSide, Refusal};

fn hub() -> HubAddress {
    HubAddress::try_new("https://hub.example").unwrap()
}

fn hub_key() -> Seeded {
    Seeded::new(0x48)
}

fn owner() -> Seeded {
    Seeded::new(0x52)
}

fn id() -> NamespaceId {
    "a1b2c3d4e5f60718293a4b5c6d7e8f90".parse().unwrap()
}

fn register() -> CommitId {
    CommitId::new(format!("b3:{}", "11".repeat(32)).parse().unwrap())
}

fn name(text: &str) -> Name {
    Name::try_new(text).unwrap()
}

fn reservation() -> NamespaceStatement {
    let body = NamespaceBody::Reservation {
        name: name("course-2026"),
        account: name("daniel"),
        time: 1_764_000_000,
    };
    NamespaceStatement::sign(hub(), body, &owner()).unwrap()
}

fn grant(after: u64) -> NamespaceStatement {
    let body = NamespaceBody::Act {
        namespace: id(),
        after,
        act: Act::Grant {
            account: name("student-1"),
            right: Right::Create,
        },
    };
    NamespaceStatement::sign(hub(), body, &owner()).unwrap()
}

/// Seals `statement` as number `number` with the key `key`.
fn seal(statement: NamespaceStatement, number: u64, key: &Seeded) -> HeldNamespaceStatement {
    let signed_by = if statement.kind() == NamespaceKind::Reservation {
        SignedBy::Account
    } else {
        SignedBy::Owner {
            register: register(),
            actor: Identity::human("daniel").unwrap(),
        }
    };
    let lines = NamespaceLines {
        namespace: id(),
        number,
        time: 1_764_000_000,
        signed_by,
    };
    HeldNamespaceStatement::seal(statement, lines, key).unwrap()
}

/// A hub with one namespace: it reserves it, holds its list, and accepts an act of an owner
/// only where the fold admits it.
#[derive(Default)]
struct Hub {
    held: RefCell<Vec<HeldNamespaceStatement>>,
    /// The number of statements that reached the hub.
    submitted: RefCell<usize>,
    /// A statement of another owner that the hub accepts after the list was read.
    between: RefCell<Option<NamespaceStatement>>,
    /// The hub answers every submission with this held statement instead.
    other: Option<HeldNamespaceStatement>,
    /// The hub answers every request with this error instead.
    refusing: Option<ErrorMessage>,
}

impl Hub {
    fn reserved() -> Self {
        let hub = Self::default();
        hub.held
            .borrow_mut()
            .push(seal(reservation(), 1, &hub_key()));
        hub
    }

    fn refuse(&self) -> Result<(), Refusal> {
        match &self.refusing {
            Some(error) => Err(error.clone().into()),
            None => Ok(()),
        }
    }

    fn accept(&self, statement: &NamespaceStatement) -> Result<HeldNamespaceStatement, Refusal> {
        let held = self.held.borrow().clone();
        let mut state = fold(&hub(), &held).unwrap();
        state.admit(statement).map_err(|refusal| {
            Refusal::from(ErrorMessage::NamespaceRefused(Refused::of_statement(
                &refusal,
                &state,
                statement,
                Some(register()),
            )))
        })?;
        let sealed = seal(statement.clone(), state.last() + 1, &hub_key());
        state.apply(&sealed).unwrap();
        self.held.borrow_mut().push(sealed.clone());
        Ok(sealed)
    }
}

impl HubSide for Hub {
    fn reserve_namespace(
        &self,
        reservation: &NamespaceStatement,
        _signed_in: Option<&PublicKey>,
    ) -> Result<HeldNamespaceStatement, Refusal> {
        self.refuse()?;
        let sealed = seal(reservation.clone(), 1, &hub_key());
        self.held.borrow_mut().push(sealed.clone());
        Ok(sealed)
    }
}

impl NamespaceSide for Hub {
    fn submit_statement(
        &self,
        statement: &NamespaceStatement,
        _signed_in: Option<&PublicKey>,
    ) -> Result<HeldNamespaceStatement, Refusal> {
        self.refuse()?;
        *self.submitted.borrow_mut() += 1;
        if let Some(first) = self.between.borrow_mut().take() {
            self.accept(&first)?;
        }
        if let Some(other) = &self.other {
            return Ok(other.clone());
        }
        self.accept(statement)
    }

    fn statements(
        &self,
        _signed_in: Option<&PublicKey>,
    ) -> Result<Vec<HeldNamespaceStatement>, Refusal> {
        self.refuse()?;
        Ok(self.held.borrow().clone())
    }

    fn create_repository(
        &self,
        request: &NewRepository,
        _signed_in: Option<&PublicKey>,
    ) -> Result<CreatedRepository, Refusal> {
        self.refuse()?;
        assert_eq!(request, &example_new());
        Ok(example_created())
    }

    fn repositories(&self, _signed_in: Option<&PublicKey>) -> Result<RepositoryList, Refusal> {
        self.refuse()?;
        Ok(example_list())
    }

    fn overrides(&self, _signed_in: Option<&PublicKey>) -> Result<OverrideList, Refusal> {
        self.refuse()?;
        Ok(OverrideList::default())
    }
}

/// The name under which the tests ask for the namespace.
fn course() -> Name {
    name("course-2026")
}

fn grant_act() -> Act {
    Act::Grant {
        account: name("student-1"),
        right: Right::Create,
    }
}

#[test]
fn a_reservation_is_held_as_number_1() {
    let mut transport = MemoryTransport::hub(Hub::default());
    let held = reserve_namespace(&mut transport, &reservation()).unwrap();
    assert_eq!(held.statement(), &reservation());
    assert_eq!(held.number(), 1);
}

#[test]
fn an_act_sent_as_a_reservation_and_a_reservation_sent_as_an_act_are_not_sent() {
    let mut hub = MemoryTransport::hub(Hub::default());
    let error = reserve_namespace(&mut hub, &grant(1)).unwrap_err();
    assert!(matches!(error, NamespaceError::Kind), "{error:?}");
    assert!(error.nothing_sent());

    let mut namespace = MemoryTransport::namespace(Hub::reserved());
    let error = submit_namespace_statement(&mut namespace, &reservation()).unwrap_err();
    assert!(matches!(error, NamespaceError::Kind), "{error:?}");
}

#[test]
fn an_act_follows_the_last_held_statement_and_is_held_after_it() {
    let mut transport = MemoryTransport::namespace(Hub::reserved());
    let (held, before) =
        act_on_namespace(&mut transport, &hub(), &course(), grant_act(), &owner()).unwrap();
    assert_eq!(held.number(), 2);
    assert_eq!(held.statement(), &grant(1));
    assert_eq!(before.state().last(), 1);
    assert_eq!(before.hub_key(), &hub_key().public());

    let view = namespace_state(&mut transport, &hub(), &course()).unwrap();
    assert_eq!(view.held().len(), 2);
    assert!(view.state().is_granted(&name("student-1"), Right::Create));

    // The next act follows the grant.
    let withdrawal = Act::Withdrawal {
        account: name("student-1"),
        right: Right::Create,
    };
    let (held, _) =
        act_on_namespace(&mut transport, &hub(), &course(), withdrawal, &owner()).unwrap();
    assert_eq!(held.number(), 3);
    let NamespaceBody::Act { after, .. } = held.statement().body() else {
        panic!("an act");
    };
    assert_eq!(*after, 2);
}

#[test]
fn an_act_that_the_fold_does_not_admit_is_not_sent() {
    let hub_side = Hub::reserved();
    hub_side.accept(&grant(1)).unwrap();
    let mut transport = MemoryTransport::namespace(hub_side);
    let error =
        act_on_namespace(&mut transport, &hub(), &course(), grant_act(), &owner()).unwrap_err();
    assert!(
        matches!(error, NamespaceError::Admit(NamespaceRefusal::Redundant)),
        "{error:?}"
    );
    assert!(error.nothing_sent());
    assert_eq!(*transport.side().submitted.borrow(), 0);
}

#[test]
fn a_statement_of_another_owner_in_between_makes_the_act_stale() {
    let hub_side = Hub::reserved();
    *hub_side.between.borrow_mut() = Some(grant(1));
    let mut transport = MemoryTransport::namespace(hub_side);
    let act = Act::PrivateOnly { on: true };
    let error = act_on_namespace(&mut transport, &hub(), &course(), act, &owner()).unwrap_err();
    // A refusal of the hub: the act did nothing.
    assert!(error.hub_refused() && !error.nothing_sent());
    match error {
        NamespaceError::Refused(ErrorMessage::NamespaceRefused(Refused::Stale { last })) => {
            assert_eq!(last.get(), 2);
        }
        other => panic!("expected stale, got {other:?}"),
    }
}

#[test]
fn a_restoration_of_a_repository_that_the_list_does_not_know_is_not_sent() {
    let mut transport = MemoryTransport::namespace(Hub::reserved());
    let act = Act::Restoration {
        repository: "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f".parse().unwrap(),
    };
    let error = act_on_namespace(&mut transport, &hub(), &course(), act, &owner()).unwrap_err();
    assert!(
        matches!(error, NamespaceError::Admit(NamespaceRefusal::Redundant)),
        "{error:?}"
    );
    assert_eq!(*transport.side().submitted.borrow(), 0);
}

#[test]
fn an_error_answer_is_a_refusal_and_a_failed_answer_leaves_it_open() {
    let unreadable = ErrorMessage::parse(b"no error message").unwrap_err();
    for refusal in [
        NamespaceError::Refused(ErrorMessage::NotReadable),
        NamespaceError::ErrorParse(unreadable),
        NamespaceError::ErrorBody(io::Error::other("cut")),
        NamespaceError::ErrorTooLarge,
    ] {
        assert!(
            refusal.hub_refused() && !refusal.nothing_sent(),
            "{refusal:?}"
        );
    }
    for open in [
        NamespaceError::TooLarge,
        NamespaceError::Body(io::Error::other("cut")),
        NamespaceError::Changed,
        NamespaceError::HeldByOtherKey(2),
    ] {
        assert!(!open.hub_refused() && !open.nothing_sent(), "{open:?}");
    }
    let unsent = NamespaceError::List(Box::new(NamespaceError::ErrorTooLarge));
    assert!(unsent.nothing_sent() && !unsent.hub_refused());
}

#[test]
fn another_held_statement_in_the_answer_is_refused() {
    let hub_side = Hub {
        other: Some(seal(grant(1), 2, &hub_key())),
        ..Hub::reserved()
    };
    let mut transport = MemoryTransport::namespace(hub_side);
    let act = Act::PrivateOnly { on: true };
    let error = act_on_namespace(&mut transport, &hub(), &course(), act, &owner()).unwrap_err();
    assert!(matches!(error, NamespaceError::Changed), "{error:?}");
}

#[test]
fn a_held_statement_of_another_key_of_the_hub_is_refused() {
    // The list mixes two keys.
    let hub_side = Hub::reserved();
    hub_side
        .held
        .borrow_mut()
        .push(seal(grant(1), 2, &Seeded::new(0x49)));
    let mut transport = MemoryTransport::namespace(hub_side);
    let error = namespace_state(&mut transport, &hub(), &course()).unwrap_err();
    assert!(matches!(error, NamespaceError::HubKeys), "{error:?}");

    // The answer to the submission is sealed with another key than the list.
    let hub_side = Hub {
        other: Some(seal(grant(1), 2, &Seeded::new(0x49))),
        ..Hub::reserved()
    };
    let mut transport = MemoryTransport::namespace(hub_side);
    let error =
        act_on_namespace(&mut transport, &hub(), &course(), grant_act(), &owner()).unwrap_err();
    assert!(
        matches!(error, NamespaceError::HeldByOtherKey(2)),
        "{error:?}"
    );
    assert!(!error.nothing_sent());
}

#[test]
fn a_list_that_cannot_be_read_before_an_act_sends_nothing() {
    let hub_side = Hub::reserved();
    hub_side
        .held
        .borrow_mut()
        .push(seal(grant(1), 2, &Seeded::new(0x49)));
    let mut transport = MemoryTransport::namespace(hub_side);
    let error =
        act_on_namespace(&mut transport, &hub(), &course(), grant_act(), &owner()).unwrap_err();
    assert!(
        matches!(&error, NamespaceError::List(inner) if matches!(**inner, NamespaceError::HubKeys)),
        "{error:?}"
    );
    assert!(error.nothing_sent());
    assert!(!error.hub_refused());
    assert_eq!(*transport.side().submitted.borrow(), 0);
}

#[test]
fn a_reservation_held_under_another_number_is_refused() {
    struct Late;
    impl HubSide for Late {
        fn reserve_namespace(
            &self,
            reservation: &NamespaceStatement,
            _signed_in: Option<&PublicKey>,
        ) -> Result<HeldNamespaceStatement, Refusal> {
            Ok(seal(reservation.clone(), 2, &hub_key()))
        }
    }
    let mut transport = MemoryTransport::hub(Late);
    let error = reserve_namespace(&mut transport, &reservation()).unwrap_err();
    assert!(
        matches!(
            error,
            NamespaceError::Number {
                expected: 1,
                held: 2
            }
        ),
        "{error:?}"
    );
}

#[test]
fn an_empty_list_does_not_fold() {
    let mut transport = MemoryTransport::namespace(Hub::default());
    let error = namespace_state(&mut transport, &hub(), &course()).unwrap_err();
    assert!(matches!(error, NamespaceError::Fold(_)), "{error:?}");
}

#[test]
fn the_list_of_another_hub_does_not_fold() {
    let mut transport = MemoryTransport::namespace(Hub::reserved());
    let other = HubAddress::try_new("https://mirror.example").unwrap();
    let error = namespace_state(&mut transport, &other, &course()).unwrap_err();
    assert!(matches!(error, NamespaceError::Fold(_)), "{error:?}");
}

#[test]
fn the_requests_of_a_reader_return_what_the_hub_answers() {
    let mut transport = MemoryTransport::namespace(Hub::reserved());
    assert_eq!(
        create_repository(&mut transport, &example_new()).unwrap(),
        example_created().id()
    );
    assert_eq!(
        namespace_repositories(&mut transport).unwrap(),
        example_list()
    );
    assert_eq!(
        namespace_overrides(&mut transport).unwrap(),
        OverrideList::default()
    );
}

#[test]
fn a_refusal_of_the_hub_is_reported_with_its_message() {
    for refusing in [
        ErrorMessage::NotReadable,
        ErrorMessage::NamespaceRenamed(name("course-2027")),
        ErrorMessage::NamespaceRefused(Refused::NotCreator),
    ] {
        let hub_side = Hub {
            refusing: Some(refusing.clone()),
            ..Hub::reserved()
        };
        let mut transport = MemoryTransport::namespace(hub_side);
        let error = create_repository(&mut transport, &example_new()).unwrap_err();
        assert!(
            matches!(&error, NamespaceError::Refused(message) if *message == refusing),
            "{error:?}"
        );
        let error = namespace_repositories(&mut transport).unwrap_err();
        assert!(matches!(error, NamespaceError::Refused(_)), "{error:?}");
        // The refusal comes at the reading of the list, so nothing was sent.
        let error =
            act_on_namespace(&mut transport, &hub(), &course(), grant_act(), &owner()).unwrap_err();
        assert!(
            matches!(&error, NamespaceError::List(inner) if inner.hub_refused()),
            "{error:?}"
        );
        assert!(error.nothing_sent());
    }
}

#[test]
fn the_list_of_another_namespace_is_refused_and_no_act_is_sent() {
    let mut transport = MemoryTransport::namespace(Hub::reserved());
    let error = namespace_state(&mut transport, &hub(), &name("course-2027")).unwrap_err();
    assert!(
        matches!(&error, NamespaceError::OtherNamespace(held) if *held == course()),
        "{error:?}"
    );
    let error = act_on_namespace(
        &mut transport,
        &hub(),
        &name("course-2027"),
        grant_act(),
        &owner(),
    )
    .unwrap_err();
    assert!(error.nothing_sent(), "{error:?}");
    assert_eq!(*transport.side().submitted.borrow(), 0);
}

#[test]
fn an_act_held_under_another_number_than_the_next_is_refused() {
    // The very statement that the client signs, held as number 5 in place of 2.
    let hub_side = Hub {
        other: Some(seal(grant(1), 5, &hub_key())),
        ..Hub::reserved()
    };
    let mut transport = MemoryTransport::namespace(hub_side);
    let error =
        act_on_namespace(&mut transport, &hub(), &course(), grant_act(), &owner()).unwrap_err();
    assert!(
        matches!(
            error,
            NamespaceError::Number {
                expected: 2,
                held: 5
            }
        ),
        "{error:?}"
    );
    assert!(!error.nothing_sent() && !error.hub_refused());
}
