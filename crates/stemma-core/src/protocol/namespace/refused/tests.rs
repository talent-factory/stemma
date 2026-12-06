use super::*;
use crate::protocol::ErrorMessage;

fn commit(byte: u8) -> CommitId {
    let text = format!("b3:{}", format!("{byte:02x}").repeat(32));
    CommitId::new(text.parse().unwrap())
}

fn repository(byte: u8) -> RepositoryId {
    RepositoryId::from_bytes([byte; 16])
}

fn name(text: &str) -> Name {
    Name::try_new(text).unwrap()
}

/// Every reason once, with the `refused` line that carries it.
fn every_reason() -> Vec<(Refused, String)> {
    let id = "0f".repeat(16);
    vec![
        (
            Refused::Hub {
                called: HubAddress::try_new("https://hub.example").unwrap(),
            },
            "hub https://hub.example".to_owned(),
        ),
        (
            Refused::Namespace {
                id: NamespaceId::from_bytes([0x0f; 16]),
            },
            format!("namespace {id}"),
        ),
        (
            Refused::Kind(NamespaceKind::Reservation),
            "kind namespace-reservation".to_owned(),
        ),
        (
            Refused::Stale {
                last: std::num::NonZeroU64::new(7).unwrap(),
            },
            "stale 7".to_owned(),
        ),
        (Refused::Redundant, "redundant -".to_owned()),
        (
            Refused::Deleted {
                repository: repository(0x0f),
            },
            format!("deleted {id}"),
        ),
        (
            Refused::NameTaken(name("exercise-1")),
            "name-taken exercise-1".to_owned(),
        ),
        (
            Refused::NotOwner {
                register: commit(0x11),
            },
            format!("not-owner {}", commit(0x11)),
        ),
        (Refused::NoMain, "no-main -".to_owned()),
        (
            Refused::UnknownRepository {
                id: repository(0x0f),
            },
            format!("unknown-repository {id}"),
        ),
        (Refused::NotCreator, "not-creator -".to_owned()),
        (Refused::PrivateOnly, "private-only -".to_owned()),
        (
            Refused::Count {
                counted: Counted::Repositories,
                limit: 100,
            },
            "count repositories 100".to_owned(),
        ),
        (
            Refused::Count {
                counted: Counted::Namespaces,
                limit: 0,
            },
            "count namespaces 0".to_owned(),
        ),
        (
            Refused::Account(name("daniel")),
            "account daniel".to_owned(),
        ),
        (
            Refused::Window {
                time: 1_764_000_000,
            },
            "window 1764000000".to_owned(),
        ),
        // The release of an old name (STEMMA-364).
        (Refused::Lapsed, "lapsed -".to_owned()),
        (
            Refused::NotOldName(name("exercises")),
            "not-old-name exercises".to_owned(),
        ),
    ]
}

fn message(line: &str) -> Vec<u8> {
    format!("stemma-protocol 1\nerror namespace-refused\nrefused {line}\n").into_bytes()
}

#[test]
fn every_reason_is_written_on_its_line_and_reads_back() {
    for (refused, line) in every_reason() {
        let error = ErrorMessage::NamespaceRefused(refused);
        assert_eq!(error.encode(), message(&line), "{line}");
        assert_eq!(ErrorMessage::parse(&message(&line)), Ok(error), "{line}");
    }
}

#[test]
fn every_reason_has_a_message() {
    for (refused, _) in every_reason() {
        crate::fuzz::check_rejection(&refused);
        crate::fuzz::check_rejection(&ErrorMessage::NamespaceRefused(refused));
    }
}

#[test]
fn the_reader_refuses_an_unknown_reason_and_facts_out_of_rule() {
    let at = |reason| ParseError::Malformed { line: 3, reason };
    let namespace = |reason| ParseError::Namespace { line: 3, reason };
    let refused = |line: &str| ErrorMessage::parse(&message(line)).unwrap_err();
    for line in [
        "unknown -",
        "- -",
        "not-readable -",
        "frozen x",
        "provider -",
    ] {
        assert_eq!(refused(line), at(Malformed::Refusal), "{line}");
    }
    // A reason without facts takes `-` and nothing else.
    for line in [
        "redundant x",
        "no-main --",
        "not-creator 1",
        "private-only on",
        "lapsed 1",
    ] {
        assert_eq!(refused(line), at(Malformed::Fields), "{line}");
    }
    // The count names what it counts and a limit.
    for line in [
        "count repositories",
        "count files 3",
        "count repositories 3 4",
    ] {
        assert_eq!(refused(line), at(Malformed::Fields), "{line}");
    }
    for line in [
        "count repositories 01",
        "count namespaces -1",
        "stale 0",
        "stale 07",
        "stale x",
    ] {
        assert_eq!(refused(line), at(Malformed::Number), "{line}");
    }
    assert_eq!(
        refused("kind namespace-statement"),
        namespace(NamespaceProblem::Kind)
    );
    assert_eq!(
        refused("hub ftp://hub.example"),
        namespace(NamespaceProblem::Address)
    );
    assert_eq!(
        refused("namespace 0F0F0F0F0F0F0F0F0F0F0F0F0F0F0F0F"),
        namespace(NamespaceProblem::NamespaceId)
    );
    assert_eq!(refused("window 01"), namespace(NamespaceProblem::Time));
    assert_eq!(
        refused("name-taken Exercise"),
        namespace(NamespaceProblem::Name(
            super::super::NameProblem::Character(0)
        ))
    );
    assert_eq!(
        refused("not-old-name Exercises"),
        namespace(NamespaceProblem::Name(
            super::super::NameProblem::Character(0)
        ))
    );
    assert_eq!(
        refused("account -daniel"),
        namespace(NamespaceProblem::Name(super::super::NameProblem::Hyphen))
    );
    assert!(matches!(
        refused("deleted 0f"),
        ParseError::InvalidRepositoryId { line: 3, .. }
    ));
    assert!(matches!(
        refused("unknown-repository x"),
        ParseError::InvalidRepositoryId { line: 3, .. }
    ));
    assert!(matches!(
        refused("not-owner b3:00"),
        ParseError::InvalidObjectId { line: 3, .. }
    ));
}

#[test]
fn a_negative_time_of_the_hub_reads_back() {
    // The time of a hub is seconds since the Unix epoch, as in the lines of a held statement.
    let error = ErrorMessage::NamespaceRefused(Refused::Window { time: -1 });
    assert_eq!(error.encode(), message("window -1"));
    assert_eq!(ErrorMessage::parse(&message("window -1")), Ok(error));
}
