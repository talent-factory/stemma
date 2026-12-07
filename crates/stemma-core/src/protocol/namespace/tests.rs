use super::*;
use crate::protocol::record::tests::Seeded;

fn commit(byte: u8) -> CommitId {
    let text = format!("b3:{}", format!("{byte:02x}").repeat(32));
    CommitId::new(text.parse().unwrap())
}

fn hub() -> Seeded {
    Seeded::new(0x48)
}

/// The key of the account that reserves the namespace.
fn account_key() -> Seeded {
    Seeded::new(0x51)
}

/// The key of the owner of the namespace.
fn owner_key() -> Seeded {
    Seeded::new(0x52)
}

fn address() -> HubAddress {
    HubAddress::try_new("https://hub.example").unwrap()
}

fn other_address() -> HubAddress {
    HubAddress::try_new("https://mirror.example").unwrap()
}

fn namespace() -> NamespaceId {
    "a1b2c3d4e5f60718293a4b5c6d7e8f90".parse().unwrap()
}

fn repository(byte: u8) -> RepositoryId {
    RepositoryId::from_bytes([byte; 16])
}

fn name(text: &str) -> Name {
    Name::try_new(text).unwrap()
}

fn teacher() -> Identity {
    Identity::human("daniel").unwrap()
}

/// The reservation of `course-2026` by the account `daniel`.
fn reservation() -> NamespaceStatement {
    let body = NamespaceBody::Reservation {
        name: name("course-2026"),
        account: name("daniel"),
        time: 1_764_000_000,
    };
    NamespaceStatement::sign(address(), body, &account_key()).unwrap()
}

/// A statement of the owner after the held statement `after`.
fn act(after: u64, act: Act) -> NamespaceStatement {
    let body = NamespaceBody::Act {
        namespace: namespace(),
        after,
        act,
    };
    NamespaceStatement::sign(address(), body, &owner_key()).unwrap()
}

/// The act of each kind of the checked-in examples.
fn example_act(kind: NamespaceKind) -> Act {
    match kind {
        NamespaceKind::Reservation => unreachable!("the reservation has no act"),
        NamespaceKind::Grant => Act::Grant {
            account: name("student-1"),
            right: Right::Read,
        },
        NamespaceKind::Withdrawal => Act::Withdrawal {
            account: name("student-1"),
            right: Right::Read,
        },
        NamespaceKind::RepositoryRename => Act::RepositoryRename {
            repository: repository(0x01),
            name: name("exercise-1"),
        },
        NamespaceKind::NamespaceRename => Act::NamespaceRename {
            name: name("course-2027"),
        },
        NamespaceKind::Deletion => Act::Deletion {
            repository: repository(0x01),
        },
        NamespaceKind::Restoration => Act::Restoration {
            repository: repository(0x01),
        },
        NamespaceKind::Freeze => Act::Freeze {
            repository: repository(0x01),
            reason: "the exam runs until 12:00".to_owned(),
        },
        NamespaceKind::Lifting => Act::Lifting {
            repository: repository(0x01),
        },
        NamespaceKind::PrivateOnly => Act::PrivateOnly { on: true },
        // The release of an old name (STEMMA-364).
        NamespaceKind::NameRelease => Act::NameRelease {
            repository: Some(repository(0x01)),
            name: name("exercise-0"),
        },
    }
}

/// The statement of the checked-in example `namespace-<kind>`.
pub(crate) fn example(kind: NamespaceKind) -> NamespaceStatement {
    match kind {
        NamespaceKind::Reservation => reservation(),
        other => act(1, example_act(other)),
    }
}

fn owner_lines(number: u64) -> NamespaceLines {
    NamespaceLines {
        namespace: namespace(),
        number,
        time: 1_764_000_000,
        signed_by: SignedBy::Owner {
            register: commit(0x11),
            actor: teacher(),
        },
    }
}

fn account_lines() -> NamespaceLines {
    NamespaceLines {
        namespace: namespace(),
        number: 1,
        time: 1_764_000_000,
        signed_by: SignedBy::Account,
    }
}

fn held(statement: NamespaceStatement, number: u64) -> HeldNamespaceStatement {
    let lines = if statement.kind() == NamespaceKind::Reservation {
        NamespaceLines {
            number,
            ..account_lines()
        }
    } else {
        owner_lines(number)
    };
    HeldNamespaceStatement::seal(statement, lines, &hub()).unwrap()
}

/// The held statement of the checked-in example `held-namespace-reservation`.
pub(crate) fn example_held_reservation() -> HeldNamespaceStatement {
    held(reservation(), 1)
}

/// The held statement of the checked-in example `held-namespace-statement`: the example grant,
/// held as the second statement of the namespace.
pub(crate) fn example_held() -> HeldNamespaceStatement {
    held(example(NamespaceKind::Grant), 2)
}

/// A list of held statements, numbered from 1, with the reservation first.
fn list(acts: Vec<Act>) -> Vec<HeldNamespaceStatement> {
    let mut held_list = vec![held(reservation(), 1)];
    for (index, one) in acts.into_iter().enumerate() {
        let number = index as u64 + 2;
        held_list.push(held(act(number - 1, one), number));
    }
    held_list
}

fn refused(error: ParseError) -> NamespaceProblem {
    match error {
        ParseError::Namespace { reason, .. } => reason,
        other => panic!("expected a refusal of a namespace statement, got {other:?}"),
    }
}

#[test]
fn the_name_rule_takes_lowercase_letters_digits_and_inner_hyphens() {
    for text in ["a", "0", "course-2026", "a-b-c", "a--b", &"x".repeat(64)] {
        assert_eq!(name(text).as_str(), text);
    }
    assert_eq!(Name::try_new(""), Err(NameProblem::Empty));
    assert_eq!(Name::try_new("x".repeat(65)), Err(NameProblem::TooLong(65)));
    assert_eq!(Name::try_new("Course"), Err(NameProblem::Character(0)));
    assert_eq!(Name::try_new("a_b"), Err(NameProblem::Character(1)));
    assert_eq!(Name::try_new("a.b"), Err(NameProblem::Character(1)));
    assert_eq!(Name::try_new("a/b"), Err(NameProblem::Character(1)));
    assert_eq!(Name::try_new("kurs-ä"), Err(NameProblem::Character(5)));
    assert_eq!(Name::try_new("-a"), Err(NameProblem::Hyphen));
    assert_eq!(Name::try_new("a-"), Err(NameProblem::Hyphen));
    assert_eq!(Name::try_new("-"), Err(NameProblem::Hyphen));
    assert_eq!("course".parse::<Name>(), Ok(name("course")));
}

#[test]
fn the_reserved_names_are_the_endpoints_the_namespace_repository_and_api() {
    let expected = [
        "challenge",
        "token",
        "refs",
        "fetch",
        "objects",
        "anchors",
        "statements",
        "record",
        "namespace",
        "api",
    ];
    assert_eq!(RESERVED, expected);
    assert_eq!(NAMESPACE_REPOSITORY, "namespace");
    assert_eq!(LATER_ENDPOINTS, "api");
    for text in expected {
        assert!(name(text).is_reserved(), "{text} is not reserved");
    }
    for text in ["refs-1", "apis", "records", "course"] {
        assert!(!name(text).is_reserved(), "{text} is reserved");
    }
}

#[test]
fn a_reserved_name_is_no_new_name() {
    for text in RESERVED {
        let body = NamespaceBody::Reservation {
            name: name(text),
            account: name("daniel"),
            time: 1_764_000_000,
        };
        assert!(matches!(
            NamespaceStatement::sign(address(), body, &account_key()),
            Err(NamespaceSealError::Problem(NamespaceProblem::Reserved))
        ));
        for one in [
            Act::NamespaceRename { name: name(text) },
            Act::RepositoryRename {
                repository: repository(1),
                name: name(text),
            },
        ] {
            let body = NamespaceBody::Act {
                namespace: namespace(),
                after: 1,
                act: one,
            };
            assert!(matches!(
                NamespaceStatement::sign(address(), body, &owner_key()),
                Err(NamespaceSealError::Problem(NamespaceProblem::Reserved))
            ));
        }
    }
    // An account name has a name space of its own: `api` may be an account.
    let body = NamespaceBody::Reservation {
        name: name("course"),
        account: name("api"),
        time: 1_764_000_000,
    };
    assert!(NamespaceStatement::sign(address(), body, &account_key()).is_ok());
}

#[test]
fn each_statement_has_this_text_and_reads_back() {
    let key = owner_key().public();
    let expected = |kind: &str, lines: &str| {
        format!(
            "stemma-protocol 1\nnamespace-statement {kind}\nhub https://hub.example\n\
             namespace a1b2c3d4e5f60718293a4b5c6d7e8f90\nafter 1\n{lines}key {key}\n"
        )
    };
    let repo = "01010101010101010101010101010101";
    let cases = [
        (
            NamespaceKind::Grant,
            "account student-1\nright read\n".to_owned(),
        ),
        (
            NamespaceKind::Withdrawal,
            "account student-1\nright read\n".to_owned(),
        ),
        (
            NamespaceKind::RepositoryRename,
            format!("repository {repo}\nname exercise-1\n"),
        ),
        (
            NamespaceKind::NamespaceRename,
            "name course-2027\n".to_owned(),
        ),
        (NamespaceKind::Deletion, format!("repository {repo}\n")),
        (NamespaceKind::Restoration, format!("repository {repo}\n")),
        (
            NamespaceKind::Freeze,
            format!("repository {repo}\nreason the exam runs until 12:00\n"),
        ),
        (NamespaceKind::Lifting, format!("repository {repo}\n")),
        (NamespaceKind::PrivateOnly, "setting on\n".to_owned()),
        (
            NamespaceKind::NameRelease,
            format!("repository {repo}\nname exercise-0\n"),
        ),
    ];
    for (kind, lines) in cases {
        let statement = example(kind);
        let text = String::from_utf8(statement.encode()).unwrap();
        let signature = signature_to_line(statement.signature());
        assert_eq!(
            text,
            format!("{}signature {signature}\n", expected(kind.name(), &lines)),
            "{kind}"
        );
        assert_eq!(NamespaceStatement::parse(text.as_bytes()), Ok(statement));
    }
    let statement = reservation();
    let text = String::from_utf8(statement.encode()).unwrap();
    assert_eq!(
        text,
        format!(
            "stemma-protocol 1\nnamespace-statement namespace-reservation\n\
             hub https://hub.example\nname course-2026\naccount daniel\ntime 1764000000\n\
             key {}\n\
             signature {}\n",
            account_key().public(),
            signature_to_line(statement.signature())
        )
    );
    assert_eq!(NamespaceStatement::parse(text.as_bytes()), Ok(statement));
}

#[test]
fn every_kind_has_its_own_type_tag() {
    let names: BTreeSet<&str> = NamespaceKind::ALL.iter().map(|kind| kind.name()).collect();
    assert_eq!(names.len(), NamespaceKind::ALL.len());
    for kind in NamespaceKind::ALL {
        assert_eq!(NamespaceKind::from_name(kind.name()), Some(kind));
        assert_eq!(example(kind).kind(), kind);
    }
}

#[test]
fn a_changed_statement_does_not_verify() {
    let text = String::from_utf8(example(NamespaceKind::Grant).encode()).unwrap();
    // Another right, another account, another namespace, another hub, another `after`.
    for (from, to) in [
        ("right read", "right create"),
        ("account student-1", "account student-2"),
        ("namespace a1b2", "namespace b1b2"),
        ("hub https://hub.example", "hub https://mirror.example"),
        ("after 1", "after 2"),
    ] {
        let changed = text.replace(from, to);
        assert_eq!(
            refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
            NamespaceProblem::Signature,
            "{to}"
        );
    }
    // A grant changed into a withdrawal carries the signature of another type.
    let changed = text.replace("namespace-grant", "namespace-withdrawal");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Signature
    );
    // Another key in the `key` line.
    let changed = text.replace(
        &owner_key().public().to_string(),
        &account_key().public().to_string(),
    );
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Key
    );
}

#[test]
fn the_reader_refuses_values_out_of_rule() {
    let text = String::from_utf8(example(NamespaceKind::Grant).encode()).unwrap();
    let cases = [
        (
            "namespace-grant",
            "namespace-promotion",
            NamespaceProblem::Kind,
        ),
        (
            "hub https://hub.example",
            "hub ftp://hub",
            NamespaceProblem::Address,
        ),
        (
            "account student-1",
            "account Student",
            NamespaceProblem::Name(NameProblem::Character(0)),
        ),
        ("right read", "right write", NamespaceProblem::Right),
        (
            "namespace a1b2c3d4e5f60718293a4b5c6d7e8f90",
            "namespace A1B2C3D4E5F60718293A4B5C6D7E8F90",
            NamespaceProblem::NamespaceId,
        ),
        (
            "signature U1NI",
            "signature xyz",
            NamespaceProblem::SignatureForm,
        ),
    ];
    for (from, to, expected) in cases {
        let changed = text.replacen(from, to, 1);
        assert_eq!(
            refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
            expected,
            "{to}"
        );
    }
    let changed = text.replace("after 1", "after 0");
    assert!(matches!(
        NamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::Malformed {
            reason: Malformed::Number,
            ..
        })
    ));
    let rename = String::from_utf8(example(NamespaceKind::NamespaceRename).encode()).unwrap();
    let changed = rename.replace("name course-2027", "name refs");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Reserved
    );
    let private = String::from_utf8(example(NamespaceKind::PrivateOnly).encode()).unwrap();
    let changed = private.replace("setting on", "setting yes");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Setting
    );
    let freeze = String::from_utf8(example(NamespaceKind::Freeze).encode()).unwrap();
    let changed = freeze.replace("reason the exam runs until 12:00", "reason  padded");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Reason
    );
    // A line that belongs to another kind.
    let changed = text.replace("right read\n", "right read\nsetting on\n");
    assert!(matches!(
        NamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::Malformed {
            reason: Malformed::Expected("key"),
            ..
        })
    ));
}

#[test]
fn the_reason_of_a_freeze_follows_the_rule_of_an_override() {
    for reason in ["", " a", "a ", "a\nb", "a\u{2028}b", &"x".repeat(1025)] {
        let body = NamespaceBody::Act {
            namespace: namespace(),
            after: 1,
            act: Act::Freeze {
                repository: repository(1),
                reason: reason.to_owned(),
            },
        };
        assert!(matches!(
            NamespaceStatement::sign(address(), body, &owner_key()),
            Err(NamespaceSealError::Problem(NamespaceProblem::Reason))
        ));
    }
    let body = NamespaceBody::Act {
        namespace: namespace(),
        after: 0,
        act: Act::PrivateOnly { on: true },
    };
    assert!(matches!(
        NamespaceStatement::sign(address(), body, &owner_key()),
        Err(NamespaceSealError::Problem(NamespaceProblem::After))
    ));
}

#[test]
fn a_held_statement_reads_back_and_its_lines_are_signed() {
    for one in [example_held(), example_held_reservation()] {
        let bytes = one.encode();
        assert_eq!(HeldNamespaceStatement::parse(&bytes), Ok(one.clone()));
        assert_eq!(one.hub_key(), hub().public());
    }
    let text = String::from_utf8(example_held().encode()).unwrap();
    for (from, to) in [
        ("number 2", "number 3"),
        ("time 1764000000", "time 1764000001"),
        ("actor human daniel", "actor human mallory"),
    ] {
        let changed = text.replace(from, to);
        assert_eq!(
            refused(HeldNamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
            NamespaceProblem::HubSignature,
            "{to}"
        );
    }
    // The signature of the statement is checked before the one of the hub.
    let changed = text.replace("right read", "right create");
    assert_eq!(
        refused(HeldNamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Signature
    );
}

#[test]
fn the_lines_of_the_hub_fit_the_kind() {
    // A reservation is signed by an account, every other statement by an owner.
    assert!(matches!(
        HeldNamespaceStatement::seal(reservation(), owner_lines(1), &hub()),
        Err(NamespaceSealError::Problem(NamespaceProblem::Signer))
    ));
    assert!(matches!(
        HeldNamespaceStatement::seal(example(NamespaceKind::Grant), account_lines(), &hub()),
        Err(NamespaceSealError::Problem(NamespaceProblem::Signer))
    ));
    let lines = NamespaceLines {
        namespace: NamespaceId::from_bytes([7; 16]),
        ..owner_lines(2)
    };
    assert!(matches!(
        HeldNamespaceStatement::seal(example(NamespaceKind::Grant), lines, &hub()),
        Err(NamespaceSealError::Problem(
            NamespaceProblem::OtherNamespace
        ))
    ));
    let text = String::from_utf8(example_held().encode()).unwrap();
    for (from, to, expected) in [
        ("actor human daniel", "actor -", NamespaceProblem::Signer),
        (
            "actor human daniel",
            "actor agent bot",
            NamespaceProblem::Signer,
        ),
        (
            "\nnamespace a1b2c3d4e5f60718293a4b5c6d7e8f90\nnumber",
            "\nnamespace 07070707070707070707070707070707\nnumber",
            NamespaceProblem::OtherNamespace,
        ),
        (
            "time 1764000000",
            "time 01764000000",
            NamespaceProblem::Time,
        ),
    ] {
        let changed = text.replace(from, to);
        assert_eq!(
            refused(HeldNamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
            expected,
            "{to}"
        );
    }
}

#[test]
fn a_list_of_held_statements_reads_back() {
    let held_list = list(vec![example_act(NamespaceKind::Grant)]);
    let bytes: Vec<u8> = held_list
        .iter()
        .flat_map(HeldNamespaceStatement::encode)
        .collect();
    assert_eq!(read_held_namespace(&bytes), Ok(held_list));
    assert_eq!(read_held_namespace(b""), Ok(Vec::new()));
    let cut = &bytes[..bytes.len() - 10];
    assert_eq!(read_held_namespace(cut).unwrap_err().position, 2);
}

#[test]
fn the_fold_follows_the_order_of_the_hub() {
    let held_list = list(vec![
        Act::Grant {
            account: name("student-1"),
            right: Right::Read,
        },
        Act::Grant {
            account: name("student-1"),
            right: Right::Create,
        },
        Act::Grant {
            account: name("tutor"),
            right: Right::Read,
        },
        Act::Withdrawal {
            account: name("student-1"),
            right: Right::Read,
        },
        Act::Withdrawal {
            account: name("tutor"),
            right: Right::Read,
        },
        Act::RepositoryRename {
            repository: repository(1),
            name: name("exercise-1"),
        },
        Act::RepositoryRename {
            repository: repository(1),
            name: name("exercise-one"),
        },
        Act::NamespaceRename {
            name: name("course-2027"),
        },
        Act::Freeze {
            repository: repository(1),
            reason: "exam".to_owned(),
        },
        Act::Deletion {
            repository: repository(2),
        },
        Act::Deletion {
            repository: repository(3),
        },
        Act::Restoration {
            repository: repository(3),
        },
        Act::PrivateOnly { on: true },
    ]);
    let state = fold(&address(), &held_list).unwrap();
    assert_eq!(state.id(), namespace());
    assert_eq!(state.hub(), &address());
    assert_eq!(state.name(), &name("course-2027"));
    assert_eq!(state.names(), [name("course-2026"), name("course-2027")]);
    assert_eq!(state.account(), &name("daniel"));
    assert_eq!(state.last(), 14);
    assert!(state.is_granted(&name("student-1"), Right::Create));
    assert!(!state.is_granted(&name("student-1"), Right::Read));
    assert!(!state.grants().contains_key(&name("tutor")));
    assert_eq!(state.grants().len(), 1);
    assert!(state.is_private_only());
    let one = &state.repositories()[&repository(1)];
    assert_eq!(one.names(), [name("exercise-1"), name("exercise-one")]);
    assert_eq!(one.name(), Some(&name("exercise-one")));
    assert_eq!(one.frozen(), Some("exam"));
    assert!(!one.is_deleted());
    assert!(state.repositories()[&repository(2)].is_deleted());
    assert!(!state.repositories()[&repository(3)].is_deleted());

    // The fold of a prefix is the state at that point, and applying the rest gives the same.
    let mut stepwise = fold(&address(), &held_list[..4]).unwrap();
    assert!(stepwise.is_granted(&name("student-1"), Right::Read));
    for next in &held_list[4..] {
        stepwise.apply(next).unwrap();
    }
    assert_eq!(stepwise, state);

    // A lifted freeze and private only cleared.
    let mut later = state.clone();
    later
        .apply(&held(
            act(
                14,
                Act::Lifting {
                    repository: repository(1),
                },
            ),
            15,
        ))
        .unwrap();
    later
        .apply(&held(act(15, Act::PrivateOnly { on: false }), 16))
        .unwrap();
    assert_eq!(later.repositories()[&repository(1)].frozen(), None);
    assert!(!later.is_private_only());
}

#[test]
fn the_fold_begins_with_the_reservation_and_counts_without_a_gap() {
    assert_eq!(fold(&address(), &[]), Err(FoldError::Empty));
    let grant = held(example(NamespaceKind::Grant), 2);
    assert_eq!(
        fold(&address(), std::slice::from_ref(&grant)),
        Err(FoldError::Refused {
            number: 2,
            reason: NamespaceRefusal::Reservation
        })
    );
    assert_eq!(
        fold(&address(), &[held(reservation(), 2)]),
        Err(FoldError::Number {
            expected: 1,
            found: 2
        })
    );
    assert_eq!(
        fold(&other_address(), &[held(reservation(), 1)]),
        Err(FoldError::Refused {
            number: 1,
            reason: NamespaceRefusal::OtherHub
        })
    );
    let gap = vec![
        held(reservation(), 1),
        held(act(1, example_act(NamespaceKind::Grant)), 3),
    ];
    assert_eq!(
        fold(&address(), &gap),
        Err(FoldError::Number {
            expected: 2,
            found: 3
        })
    );
    // A second reservation in the list.
    let twice = vec![held(reservation(), 1), held(reservation(), 2)];
    assert_eq!(
        fold(&address(), &twice),
        Err(FoldError::Refused {
            number: 2,
            reason: NamespaceRefusal::Reservation
        })
    );
}

#[test]
fn a_replayed_or_stale_statement_is_refused() {
    let grant = Act::Grant {
        account: name("student-1"),
        right: Right::Read,
    };
    let withdrawal = Act::Withdrawal {
        account: name("student-1"),
        right: Right::Read,
    };
    let held_list = list(vec![grant.clone(), withdrawal]);
    let state = fold(&address(), &held_list).unwrap();
    // The old grant, replayed after its withdrawal, names `after 1`.
    let replay = held_list[1].statement();
    assert_eq!(
        state.admit(replay),
        Err(NamespaceRefusal::Stale { after: 1, last: 3 })
    );
    // A new grant names the last statement.
    assert_eq!(state.admit(&act(3, grant.clone())), Ok(()));
    assert_eq!(
        state.admit(&act(4, grant)),
        Err(NamespaceRefusal::Stale { after: 4, last: 3 })
    );
}

#[test]
fn a_statement_for_another_hub_or_namespace_is_refused() {
    let state = fold(&address(), &list(Vec::new())).unwrap();
    let body = NamespaceBody::Act {
        namespace: namespace(),
        after: 1,
        act: Act::PrivateOnly { on: true },
    };
    let other_hub = NamespaceStatement::sign(other_address(), body, &owner_key()).unwrap();
    assert_eq!(state.admit(&other_hub), Err(NamespaceRefusal::OtherHub));
    let body = NamespaceBody::Act {
        namespace: NamespaceId::from_bytes([7; 16]),
        after: 1,
        act: Act::PrivateOnly { on: true },
    };
    let other = NamespaceStatement::sign(address(), body, &owner_key()).unwrap();
    assert_eq!(state.admit(&other), Err(NamespaceRefusal::OtherNamespace));
    assert_eq!(
        state.admit(&reservation()),
        Err(NamespaceRefusal::Reservation)
    );
}

#[test]
fn a_statement_that_changes_nothing_is_refused() {
    let state = fold(
        &address(),
        &list(vec![
            Act::Grant {
                account: name("student-1"),
                right: Right::Read,
            },
            Act::Freeze {
                repository: repository(1),
                reason: "exam".to_owned(),
            },
            Act::Deletion {
                repository: repository(2),
            },
        ]),
    )
    .unwrap();
    let after = state.last();
    let redundant = [
        Act::Grant {
            account: name("student-1"),
            right: Right::Read,
        },
        Act::Withdrawal {
            account: name("student-1"),
            right: Right::Create,
        },
        Act::Withdrawal {
            account: name("nobody"),
            right: Right::Read,
        },
        Act::Freeze {
            repository: repository(1),
            reason: "again".to_owned(),
        },
        Act::Lifting {
            repository: repository(3),
        },
        Act::Deletion {
            repository: repository(2),
        },
        Act::Restoration {
            repository: repository(1),
        },
        Act::PrivateOnly { on: false },
    ];
    for one in redundant {
        assert_eq!(
            state.admit(&act(after, one.clone())),
            Err(NamespaceRefusal::Redundant),
            "{one:?}"
        );
    }
    // A deleted repository is only restored.
    for one in [
        Act::Freeze {
            repository: repository(2),
            reason: "exam".to_owned(),
        },
        Act::Lifting {
            repository: repository(2),
        },
        Act::RepositoryRename {
            repository: repository(2),
            name: name("other"),
        },
    ] {
        assert_eq!(
            state.admit(&act(after, one.clone())),
            Err(NamespaceRefusal::Deleted(repository(2))),
            "{one:?}"
        );
    }
    assert_eq!(
        state.admit(&act(
            after,
            Act::Restoration {
                repository: repository(2)
            }
        )),
        Ok(())
    );
}

#[test]
fn an_old_name_stays_taken_in_its_own_name_space() {
    let state = fold(
        &address(),
        &list(vec![
            Act::RepositoryRename {
                repository: repository(1),
                name: name("exercise-1"),
            },
            Act::RepositoryRename {
                repository: repository(1),
                name: name("exercise-one"),
            },
            Act::NamespaceRename {
                name: name("course-2027"),
            },
        ]),
    )
    .unwrap();
    let after = state.last();
    let rename = |text: &str| Act::RepositoryRename {
        repository: repository(5),
        name: name(text),
    };
    for taken in ["exercise-1", "exercise-one"] {
        assert_eq!(
            state.admit(&act(after, rename(taken))),
            Err(NamespaceRefusal::NameTaken(name(taken)))
        );
        // A namespace and its repositories have name spaces of their own (ADR-027).
        assert_eq!(
            state.admit(&act(after, Act::NamespaceRename { name: name(taken) })),
            Ok(())
        );
    }
    for taken in ["course-2026", "course-2027"] {
        assert_eq!(
            state.admit(&act(after, Act::NamespaceRename { name: name(taken) })),
            Err(NamespaceRefusal::NameTaken(name(taken)))
        );
        assert_eq!(state.admit(&act(after, rename(taken))), Ok(()));
    }
}

#[test]
fn a_reservation_carries_the_time_of_the_client() {
    let text = String::from_utf8(reservation().encode()).unwrap();
    // Another time is another text, signed apart.
    let changed = text.replace("time 1764000000", "time 1764000001");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Signature
    );
    let changed = text.replace("time 1764000000", "time 01764000000");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Time
    );
    let later = NamespaceBody::Reservation {
        name: name("course-2026"),
        account: name("daniel"),
        time: 1_764_000_060,
    };
    let later = NamespaceStatement::sign(address(), later, &account_key()).unwrap();
    assert_ne!(later.encode(), reservation().encode());
}

#[test]
fn seal_refuses_what_the_reader_refuses() {
    assert!(matches!(
        HeldNamespaceStatement::seal(example(NamespaceKind::Grant), owner_lines(0), &hub()),
        Err(NamespaceSealError::Problem(NamespaceProblem::Number))
    ));
    let agent = NamespaceLines {
        signed_by: SignedBy::Owner {
            register: commit(0x11),
            actor: "agent bot".parse().unwrap(),
        },
        ..owner_lines(2)
    };
    assert!(matches!(
        HeldNamespaceStatement::seal(example(NamespaceKind::Grant), agent, &hub()),
        Err(NamespaceSealError::Problem(NamespaceProblem::Signer))
    ));
}

#[test]
fn a_signature_of_another_statement_or_key_is_refused() {
    let grant = example(NamespaceKind::Grant);
    let other = example(NamespaceKind::Withdrawal);
    assert!(matches!(
        NamespaceStatement::try_new(
            address(),
            grant.body().clone(),
            grant.key().clone(),
            other.signature().clone()
        ),
        Err(NamespaceSealError::Seal(SealError::Verify(_)))
    ));
    assert!(matches!(
        NamespaceStatement::try_new(
            address(),
            reservation().body().clone(),
            owner_key().public(),
            reservation().signature().clone()
        ),
        Err(NamespaceSealError::Seal(SealError::Verify(
            VerifyError::WrongKey
        )))
    ));
}

#[test]
fn the_held_reader_refuses_mixed_signer_lines_and_reports_the_line() {
    let register = "register b3:1111111111111111111111111111111111111111111111111111111111111111";
    let reservation_text = String::from_utf8(example_held_reservation().encode()).unwrap();
    let changed = reservation_text.replace(
        "register -\nactor -",
        &format!("{register}\nactor human daniel"),
    );
    assert_eq!(
        refused(HeldNamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Signer
    );
    let text = String::from_utf8(example_held().encode()).unwrap();
    let changed = text.replace(register, "register -");
    assert_eq!(
        refused(HeldNamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Signer
    );
    // An actor in another spelling than its canonical one.
    let changed = text.replace("actor human daniel", "actor human  daniel");
    assert_eq!(
        HeldNamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::Namespace {
            line: 14,
            reason: NamespaceProblem::Actor
        })
    );
    // The namespace of the hub lines is refused at its own line.
    let changed = text.replace(
        "\nnamespace a1b2c3d4e5f60718293a4b5c6d7e8f90\nnumber",
        "\nnamespace 07070707070707070707070707070707\nnumber",
    );
    assert_eq!(
        HeldNamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::Namespace {
            line: 10,
            reason: NamespaceProblem::OtherNamespace
        })
    );
    // The lines count from the first line of the held statement.
    let changed = text.replace("number 2", "number 3");
    assert_eq!(
        HeldNamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::Namespace {
            line: 15,
            reason: NamespaceProblem::HubSignature
        })
    );
    let changed = text.replace("time 1764000000", "time x");
    assert_eq!(
        HeldNamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::Namespace {
            line: 12,
            reason: NamespaceProblem::Time
        })
    );
    // Anything after the last line.
    let statement = String::from_utf8(example(NamespaceKind::Grant).encode()).unwrap();
    for tail in ["x\n", "\n"] {
        let longer = format!("{text}{tail}");
        assert!(HeldNamespaceStatement::parse(longer.as_bytes()).is_err());
        let longer = format!("{statement}{tail}");
        assert!(NamespaceStatement::parse(longer.as_bytes()).is_err());
    }
}

#[test]
fn a_repository_id_or_a_reserved_name_is_refused_by_the_reader() {
    let text = String::from_utf8(example(NamespaceKind::Deletion).encode()).unwrap();
    let changed = text.replace(
        "repository 01010101010101010101010101010101",
        "repository 0101010101010101010101010101010A",
    );
    assert!(matches!(
        NamespaceStatement::parse(changed.as_bytes()),
        Err(ParseError::InvalidRepositoryId { line: 6, .. })
    ));
    let rename = String::from_utf8(example(NamespaceKind::RepositoryRename).encode()).unwrap();
    let changed = rename.replace("name exercise-1", "name api");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Reserved
    );
    let reserve = String::from_utf8(reservation().encode()).unwrap();
    let changed = reserve.replace("name course-2026", "name namespace");
    assert_eq!(
        refused(NamespaceStatement::parse(changed.as_bytes()).unwrap_err()),
        NamespaceProblem::Reserved
    );
}

#[test]
fn a_refused_statement_leaves_the_state_as_it_was() {
    let held_list = list(vec![Act::PrivateOnly { on: true }]);
    let mut state = fold(&address(), &held_list).unwrap();
    let before = state.clone();
    let redundant = held(act(2, Act::PrivateOnly { on: true }), 3);
    assert_eq!(
        state.apply(&redundant),
        Err(FoldError::Refused {
            number: 3,
            reason: NamespaceRefusal::Redundant
        })
    );
    assert_eq!(state, before);
    // Lines of the hub that name another namespace than the state.
    let other_namespace = NamespaceId::from_bytes([7; 16]);
    let body = NamespaceBody::Act {
        namespace: other_namespace,
        after: 2,
        act: Act::PrivateOnly { on: false },
    };
    let statement = NamespaceStatement::sign(address(), body, &owner_key()).unwrap();
    let lines = NamespaceLines {
        namespace: other_namespace,
        ..owner_lines(3)
    };
    let other = HeldNamespaceStatement::seal(statement, lines, &hub()).unwrap();
    assert_eq!(
        state.apply(&other),
        Err(FoldError::Refused {
            number: 3,
            reason: NamespaceRefusal::OtherNamespace
        })
    );
    assert_eq!(state, before);
}

#[test]
fn a_restored_repository_stays_frozen() {
    let state = fold(
        &address(),
        &list(vec![
            Act::Freeze {
                repository: repository(1),
                reason: "exam".to_owned(),
            },
            Act::Deletion {
                repository: repository(1),
            },
            Act::Restoration {
                repository: repository(1),
            },
        ]),
    )
    .unwrap();
    let one = &state.repositories()[&repository(1)];
    assert!(!one.is_deleted());
    assert_eq!(one.frozen(), Some("exam"));
}

#[test]
fn a_list_reports_the_position_of_the_first_broken_statement() {
    let held_list = list(vec![
        Act::PrivateOnly { on: true },
        Act::PrivateOnly { on: false },
    ]);
    let mut bytes: Vec<u8> = held_list[..2]
        .iter()
        .flat_map(HeldNamespaceStatement::encode)
        .collect();
    let third = String::from_utf8(held_list[2].encode())
        .unwrap()
        .replace("number 3", "number 4");
    bytes.extend_from_slice(third.as_bytes());
    let error = read_held_namespace(&bytes).unwrap_err();
    assert_eq!(error.position, 3);
    assert!(matches!(
        error.error,
        ParseError::Namespace {
            line: 14,
            reason: NamespaceProblem::HubSignature
        }
    ));
    crate::fuzz::check_rejection(&error);
    let first = held_list[0].encode();
    assert_eq!(
        read_held_namespace(&first[..first.len() - 5])
            .unwrap_err()
            .position,
        1
    );
    let mut garbage = first.clone();
    garbage.extend_from_slice(b"garbage\n");
    assert_eq!(read_held_namespace(&garbage).unwrap_err().position, 2);
    crate::fuzz::check_rejection(&NamespaceSealError::Problem(NamespaceProblem::Reserved));
}

#[test]
fn the_signer_is_an_owner_of_the_register_with_an_active_key() {
    let statement = example(NamespaceKind::Grant);
    let mut register = Register::with_owner(teacher(), owner_key().public()).unwrap();
    assert_eq!(owner(&statement, &register), Ok(teacher()));
    assert_eq!(
        owner(&reservation(), &register),
        Err(NamespaceRefusal::Account)
    );
    // A member holds the key: no owner.
    let member = Register::with_owner(teacher(), hub().public())
        .and_then(|mut register| {
            register.add_human(
                Identity::human("tutor").unwrap(),
                Role::Member,
                owner_key().public(),
            )?;
            Ok(register)
        })
        .unwrap();
    assert_eq!(owner(&statement, &member), Err(NamespaceRefusal::NotOwner));
    // A retired key signs nothing new.
    register.add_key(&teacher(), hub().public()).unwrap();
    register
        .retire(&teacher(), &owner_key().public(), 5)
        .unwrap();
    assert_eq!(
        owner(&statement, &register),
        Err(NamespaceRefusal::NotOwner)
    );
}

#[test]
fn every_refusal_and_problem_has_a_message() {
    let refusals = [
        NamespaceRefusal::OtherHub,
        NamespaceRefusal::OtherNamespace,
        NamespaceRefusal::Reservation,
        NamespaceRefusal::Stale { after: 1, last: 2 },
        NamespaceRefusal::Redundant,
        NamespaceRefusal::Deleted(repository(2)),
        NamespaceRefusal::NameTaken(name("a")),
        NamespaceRefusal::NotOwner,
        NamespaceRefusal::Account,
        NamespaceRefusal::NotOldName(name("a")),
    ];
    for refusal in refusals {
        crate::fuzz::check_rejection(&refusal);
        crate::fuzz::check_rejection(&FoldError::Refused {
            number: 2,
            reason: refusal,
        });
    }
    crate::fuzz::check_rejection(&FoldError::Empty);
    crate::fuzz::check_rejection(&FoldError::Number {
        expected: 2,
        found: 3,
    });
}

// The error family of a namespace (ADR-030, STEMMA-360).

#[test]
fn a_refusal_of_the_fold_maps_to_its_reason_of_namespace_refused() {
    let state = fold(
        &address(),
        &list(vec![Act::Deletion {
            repository: repository(2),
        }]),
    )
    .unwrap();
    let grant = act(2, example_act(NamespaceKind::Grant));
    let map = |refusal: NamespaceRefusal, statement: &NamespaceStatement| {
        Refused::of_statement(&refusal, &state, statement, Some(commit(0x11)))
    };
    assert_eq!(
        map(NamespaceRefusal::OtherHub, &grant),
        Refused::Hub { called: address() }
    );
    assert_eq!(
        map(NamespaceRefusal::OtherNamespace, &grant),
        Refused::Namespace { id: namespace() }
    );
    // A reservation sent to a namespace and one that `owner` refuses: the kind of the statement.
    assert_eq!(
        map(NamespaceRefusal::Reservation, &reservation()),
        Refused::Kind(NamespaceKind::Reservation)
    );
    assert_eq!(
        map(NamespaceRefusal::Account, &reservation()),
        Refused::Kind(NamespaceKind::Reservation)
    );
    assert_eq!(
        map(NamespaceRefusal::Stale { after: 1, last: 2 }, &grant),
        Refused::Stale {
            last: std::num::NonZeroU64::new(2).unwrap(),
        }
    );
    assert_eq!(map(NamespaceRefusal::Redundant, &grant), Refused::Redundant);
    assert_eq!(
        map(NamespaceRefusal::NameTaken(name("a")), &grant),
        Refused::NameTaken(name("a"))
    );
    assert_eq!(
        map(NamespaceRefusal::NotOwner, &grant),
        Refused::NotOwner {
            register: commit(0x11)
        }
    );
    assert_eq!(
        map(NamespaceRefusal::NotOldName(name("a")), &grant),
        Refused::NotOldName(name("a"))
    );
    // Without `main` of the namespace repository there is no register to name.
    assert_eq!(
        Refused::of_statement(&NamespaceRefusal::NotOwner, &state, &grant, None),
        Refused::NoMain
    );
    // The fold names the deleted repository, and the reason carries it.
    let rename = act(
        2,
        Act::RepositoryRename {
            repository: repository(2),
            name: name("other"),
        },
    );
    let refusal = state.admit(&rename).unwrap_err();
    assert_eq!(
        map(refusal, &rename),
        Refused::Deleted {
            repository: repository(2)
        }
    );
    let stale = act(1, example_act(NamespaceKind::Grant));
    assert_eq!(
        map(state.admit(&stale).unwrap_err(), &stale),
        Refused::Stale {
            last: std::num::NonZeroU64::new(2).unwrap(),
        }
    );
}

// The release of an old name (ADR-030, decision 20, STEMMA-364).

fn release(repository: Option<RepositoryId>, text: &str) -> Act {
    Act::NameRelease {
        repository,
        name: name(text),
    }
}

#[test]
fn a_release_of_the_namespace_names_the_old_name_alone_and_reads_back() {
    let statement = act(1, release(None, "course-2026"));
    let text = String::from_utf8(statement.encode()).unwrap();
    assert!(text.contains("\nafter 1\nname course-2026\nkey "), "{text}");
    assert!(!text.contains("\nrepository "), "{text}");
    assert_eq!(NamespaceStatement::parse(text.as_bytes()), Ok(statement));
    assert_eq!(release(None, "a").repository(), None);
    assert_eq!(
        release(Some(repository(1)), "a").repository(),
        Some(repository(1))
    );
    // A reserved name is no new name, and so it was never an old one: the reader takes it, and
    // the fold refuses it as no old name.
    let reserved = act(1, release(None, "api"));
    assert_eq!(
        NamespaceStatement::parse(&reserved.encode()),
        Ok(reserved.clone())
    );
    let state = fold(&address(), &list(Vec::new())).unwrap();
    assert_eq!(
        state.admit(&reserved),
        Err(NamespaceRefusal::NotOldName(name("api")))
    );
}

#[test]
fn a_released_old_name_of_the_namespace_is_free_at_once() {
    let mut state = fold(
        &address(),
        &list(vec![Act::NamespaceRename {
            name: name("course-2027"),
        }]),
    )
    .unwrap();
    // The current name and a name that the namespace never had are no old names.
    for text in ["course-2027", "course-2028"] {
        assert_eq!(
            state.admit(&act(2, release(None, text))),
            Err(NamespaceRefusal::NotOldName(name(text))),
            "{text}"
        );
    }
    let back = act(
        2,
        Act::NamespaceRename {
            name: name("course-2026"),
        },
    );
    assert_eq!(
        state.admit(&back),
        Err(NamespaceRefusal::NameTaken(name("course-2026")))
    );
    let freed = act(2, release(None, "course-2026"));
    assert_eq!(state.admit(&freed), Ok(()));
    state.apply(&held(freed, 3)).unwrap();
    assert_eq!(state.released(), [name("course-2026")]);
    assert_eq!(state.names(), [name("course-2026"), name("course-2027")]);
    assert_eq!(state.name(), &name("course-2027"));
    // A second release changes nothing, and the name can be taken again at once.
    assert_eq!(
        state.admit(&act(3, release(None, "course-2026"))),
        Err(NamespaceRefusal::Redundant)
    );
    let back = act(
        3,
        Act::NamespaceRename {
            name: name("course-2026"),
        },
    );
    assert_eq!(state.admit(&back), Ok(()));
    state.apply(&held(back, 4)).unwrap();
    // A rename that gives the name again takes it off the released names.
    assert!(state.released().is_empty());
    assert_eq!(
        state.admit(&act(4, release(None, "course-2026"))),
        Err(NamespaceRefusal::NotOldName(name("course-2026")))
    );
    assert_eq!(state.admit(&act(4, release(None, "course-2027"))), Ok(()));
}

#[test]
fn a_name_that_another_repository_released_may_be_released_by_the_repository_created_with_it() {
    // Repository 1 releases `exercise-1`; the hub creates repository 2 with that name, which is
    // data of the hub, and repository 2 is renamed. Its creation name is an old name of its own.
    let two = Some(repository(2));
    let mut state = fold(
        &address(),
        &list(vec![
            Act::RepositoryRename {
                repository: repository(1),
                name: name("exercise-1"),
            },
            Act::RepositoryRename {
                repository: repository(1),
                name: name("exercise-one"),
            },
            release(Some(repository(1)), "exercise-1"),
            Act::RepositoryRename {
                repository: repository(2),
                name: name("solution"),
            },
        ]),
    )
    .unwrap();
    let after = state.last();
    let freed = act(after, release(two, "exercise-1"));
    assert_eq!(state.admit(&freed), Ok(()));
    state.apply(&held(freed, after + 1)).unwrap();
    assert_eq!(
        state.repositories()[&repository(2)].released(),
        [name("exercise-1")]
    );
    // A repository that took the released name back by a rename holds it again.
    let back = act(
        after + 1,
        Act::RepositoryRename {
            repository: repository(1),
            name: name("exercise-1"),
        },
    );
    state.apply(&held(back, after + 2)).unwrap();
    assert_eq!(
        state.admit(&act(after + 2, release(Some(repository(3)), "exercise-1"))),
        Err(NamespaceRefusal::NotOldName(name("exercise-1")))
    );
}

#[test]
fn a_released_old_name_of_a_repository_is_free_in_the_namespace() {
    let one = Some(repository(1));
    let mut state = fold(
        &address(),
        &list(vec![
            Act::RepositoryRename {
                repository: repository(1),
                name: name("exercise-1"),
            },
            Act::RepositoryRename {
                repository: repository(1),
                name: name("exercise-one"),
            },
            Act::RepositoryRename {
                repository: repository(2),
                name: name("solution"),
            },
        ]),
    )
    .unwrap();
    let after = state.last();
    // The current name is no old name, and neither is a name that a rename gave another
    // repository.
    assert_eq!(
        state.admit(&act(after, release(one, "exercise-one"))),
        Err(NamespaceRefusal::NotOldName(name("exercise-one")))
    );
    assert_eq!(
        state.admit(&act(after, release(one, "solution"))),
        Err(NamespaceRefusal::NotOldName(name("solution")))
    );
    // The name at creation is data of the hub: a name that the list does not know passes.
    assert_eq!(state.admit(&act(after, release(one, "exercise-0"))), Ok(()));
    // So does a repository that no statement named: whether it exists is data of the hub too.
    assert_eq!(
        state.admit(&act(after, release(Some(repository(7)), "draft"))),
        Ok(())
    );
    let taken = act(
        after,
        Act::RepositoryRename {
            repository: repository(3),
            name: name("exercise-1"),
        },
    );
    assert_eq!(
        state.admit(&taken),
        Err(NamespaceRefusal::NameTaken(name("exercise-1")))
    );
    let freed = act(after, release(one, "exercise-1"));
    assert_eq!(state.admit(&freed), Ok(()));
    state.apply(&held(freed, after + 1)).unwrap();
    assert_eq!(
        state.repositories()[&repository(1)].released(),
        [name("exercise-1")]
    );
    assert_eq!(
        state.repositories()[&repository(1)].names(),
        [name("exercise-1"), name("exercise-one")]
    );
    assert_eq!(
        state.admit(&act(after + 1, release(one, "exercise-1"))),
        Err(NamespaceRefusal::Redundant)
    );
    // Another repository may take the name at once.
    let taken = act(
        after + 1,
        Act::RepositoryRename {
            repository: repository(3),
            name: name("exercise-1"),
        },
    );
    assert_eq!(state.admit(&taken), Ok(()));
    // The repository itself may take its old name back: it is then no longer released, and a
    // later release of it is no repetition.
    let back = act(
        after + 1,
        Act::RepositoryRename {
            repository: repository(1),
            name: name("exercise-1"),
        },
    );
    state.apply(&held(back, after + 2)).unwrap();
    assert!(state.repositories()[&repository(1)].released().is_empty());
    let away = act(
        after + 2,
        Act::RepositoryRename {
            repository: repository(1),
            name: name("exercise-2"),
        },
    );
    state.apply(&held(away, after + 3)).unwrap();
    assert_eq!(
        state.admit(&act(after + 3, release(one, "exercise-1"))),
        Ok(())
    );
}

#[test]
fn a_release_for_a_deleted_repository_is_refused() {
    let state = fold(
        &address(),
        &list(vec![Act::Deletion {
            repository: repository(1),
        }]),
    )
    .unwrap();
    assert_eq!(
        state.admit(&act(2, release(Some(repository(1)), "exercise-0"))),
        Err(NamespaceRefusal::Deleted(repository(1)))
    );
}
