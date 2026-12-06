use super::*;
use crate::object::CommitId;
use crate::protocol::held::HubLines;
use crate::protocol::record::tests::Seeded;
use crate::protocol::statement::{Body, OwnerOverride, Statement};
use crate::refs::BranchName;
use crate::register::Identity;

fn name(text: &str) -> Name {
    Name::try_new(text).unwrap()
}

fn repository(byte: u8) -> RepositoryId {
    RepositoryId::from_bytes([byte; 16])
}

/// The repository of the checked-in examples, the one of the other examples of the protocol.
fn example_repository() -> RepositoryId {
    "00112233445566778899aabbccddeeff".parse().unwrap()
}

fn freeze() -> Reason {
    Reason::try_new("audit of the release").unwrap()
}

/// The request of the checked-in example `new-repository`.
pub(crate) fn example_new() -> NewRepository {
    NewRepository::try_new(name("stemma"), Visibility::Private).unwrap()
}

/// The answer of the checked-in example `created-repository`.
pub(crate) fn example_created() -> CreatedRepository {
    CreatedRepository::new(example_repository())
}

/// The list of the checked-in example `repositories`: a public repository and a frozen private
/// one.
pub(crate) fn example_list() -> RepositoryList {
    RepositoryList::try_new(vec![
        ListedRepository::try_new(
            name("stemma"),
            example_repository(),
            Visibility::Private,
            Some(freeze()),
        )
        .unwrap(),
        ListedRepository::try_new(
            name("docs"),
            "0f1e2d3c4b5a69788796a5b4c3d2e1f0".parse().unwrap(),
            Visibility::Public,
            None,
        )
        .unwrap(),
    ])
    .unwrap()
}

fn message(lines: &str) -> Vec<u8> {
    format!("stemma-protocol 1\n{lines}").into_bytes()
}

fn at(line: usize, reason: Malformed) -> ParseError {
    ParseError::Malformed { line, reason }
}

fn namespace(line: usize, reason: NamespaceProblem) -> ParseError {
    ParseError::Namespace { line, reason }
}

#[test]
fn the_creation_of_a_repository_has_this_text_and_reads_back() {
    let request = example_new();
    assert_eq!(
        request.encode(),
        message("name stemma\nvisibility private\n")
    );
    assert_eq!(NewRepository::parse(&request.encode()), Ok(request));
    let public = NewRepository::try_new(name("docs"), Visibility::Public).unwrap();
    assert_eq!(public.encode(), message("name docs\nvisibility public\n"));
    assert_eq!(public.name(), &name("docs"));
    assert_eq!(public.visibility(), Visibility::Public);
    let created = example_created();
    assert_eq!(
        created.encode(),
        message("repository 00112233445566778899aabbccddeeff\n")
    );
    assert_eq!(CreatedRepository::parse(&created.encode()), Ok(created));
    assert_eq!(created.id(), example_repository());
}

#[test]
fn a_reserved_or_invalid_name_is_no_new_repository() {
    for reserved in ["api", "namespace", "refs", "statements"] {
        assert_eq!(
            NewRepository::try_new(name(reserved), Visibility::Public),
            Err(NamespaceProblem::Reserved),
            "{reserved}"
        );
        assert_eq!(
            NewRepository::parse(&message(&format!("name {reserved}\nvisibility public\n"))),
            Err(namespace(2, NamespaceProblem::Reserved)),
            "{reserved}"
        );
    }
    assert_eq!(
        NewRepository::parse(&message("name Stemma\nvisibility public\n")),
        Err(namespace(
            2,
            NamespaceProblem::Name(super::super::NameProblem::Character(0))
        ))
    );
    for visibility in ["Public", "internal", "-", "public "] {
        assert_eq!(
            NewRepository::parse(&message(&format!("name stemma\nvisibility {visibility}\n"))),
            Err(namespace(3, NamespaceProblem::Visibility)),
            "{visibility:?}"
        );
    }
    assert_eq!(
        NewRepository::parse(&message("visibility public\nname stemma\n")),
        Err(at(2, Malformed::Expected("name")))
    );
    assert_eq!(
        NewRepository::parse(&message("name stemma\n")),
        Err(at(3, Malformed::Expected("visibility")))
    );
    assert_eq!(
        NewRepository::parse(&message(
            "name stemma\nvisibility public\nvisibility public\n"
        )),
        Err(at(4, Malformed::Unexpected))
    );
    assert_eq!(
        CreatedRepository::parse(&message("repository 00112233445566778899AABBCCDDEEFF\n"))
            .map(|created| created.id()),
        Err(ParseError::InvalidRepositoryId {
            line: 2,
            source: "00112233445566778899AABBCCDDEEFF"
                .parse::<RepositoryId>()
                .unwrap_err()
        })
    );
    assert_eq!(
        CreatedRepository::parse(&message("")),
        Err(at(2, Malformed::Expected("repository")))
    );
}

#[test]
fn the_list_of_repositories_has_this_text_and_reads_back() {
    let list = example_list();
    let text = message(
        "repository docs 0f1e2d3c4b5a69788796a5b4c3d2e1f0 public\n\
         repository stemma 00112233445566778899aabbccddeeff private\n\
         frozen audit of the release\n",
    );
    assert_eq!(list.encode(), text);
    assert_eq!(RepositoryList::parse(&text), Ok(list.clone()));
    let names: Vec<&str> = list
        .repositories()
        .iter()
        .map(|repository| repository.name().as_str())
        .collect();
    assert_eq!(names, ["docs", "stemma"]);
    assert_eq!(list.repositories()[1].frozen(), Some(&freeze()));
    assert_eq!(list.repositories()[1].visibility(), Visibility::Private);
    assert_eq!(list.repositories()[0].frozen(), None);
    // An empty list is the first line alone.
    let empty = RepositoryList::default();
    assert_eq!(empty.encode(), message(""));
    assert_eq!(RepositoryList::parse(&message("")), Ok(empty));
}

#[test]
fn the_list_of_repositories_names_each_once_and_no_reserved_name() {
    let one = |text: &str, byte| {
        ListedRepository::try_new(name(text), repository(byte), Visibility::Public, None)
    };
    assert_eq!(
        RepositoryList::try_new(vec![one("a", 1).unwrap(), one("a", 2).unwrap()]),
        Err(NamespaceProblem::Repeated)
    );
    assert_eq!(one("namespace", 1), Err(NamespaceProblem::Reserved));
    // A repository stands once, under its current name.
    assert_eq!(
        RepositoryList::try_new(vec![one("a", 1).unwrap(), one("b", 1).unwrap()]),
        Err(NamespaceProblem::Repeated)
    );
    let text = format!(
        "repository a {0} public\nrepository b {0} private\n",
        repository(1)
    );
    assert_eq!(
        RepositoryList::parse(&message(&text)),
        Err(namespace(3, NamespaceProblem::Repeated))
    );
}

#[test]
fn the_reader_of_the_list_refuses_order_repetition_and_a_misplaced_freeze() {
    let a = format!("repository a {} public\n", repository(1));
    let b = format!("repository b {} private\n", repository(2));
    let parse = |lines: &str| RepositoryList::parse(&message(lines));
    assert_eq!(parse(&format!("{b}{a}")), Err(at(3, Malformed::Order)));
    assert_eq!(parse(&format!("{a}{a}")), Err(at(3, Malformed::Order)));
    // A `frozen` line stands directly after its repository, once.
    assert_eq!(
        parse(&format!("frozen x\n{a}")),
        Err(at(2, Malformed::Unexpected))
    );
    assert_eq!(
        parse(&format!("{a}frozen x\nfrozen y\n")),
        Err(at(4, Malformed::Unexpected))
    );
    assert_eq!(
        parse(&format!("{a}frozen \n")),
        Err(at(3, Malformed::Reason))
    );
    assert_eq!(
        parse(&format!("{a}frozen x\u{2028}y\n")),
        Err(at(3, Malformed::Reason))
    );
    // Three fields, a valid name that is not reserved, and a known visibility.
    assert_eq!(
        parse(&format!("repository a {}\n", repository(1))),
        Err(at(2, Malformed::Fields))
    );
    assert_eq!(
        parse(&format!("repository a {} public x\n", repository(1))),
        Err(at(2, Malformed::Fields))
    );
    assert_eq!(
        parse(&format!("repository namespace {} public\n", repository(1))),
        Err(namespace(2, NamespaceProblem::Reserved))
    );
    assert_eq!(
        parse(&format!("repository a {} open\n", repository(1))),
        Err(namespace(2, NamespaceProblem::Visibility))
    );
    assert!(matches!(
        parse("repository a 01 public\n"),
        Err(ParseError::InvalidRepositoryId { line: 2, .. })
    ));
    assert_eq!(
        parse(&format!("{a}repository")),
        Err(at(3, Malformed::CutOff))
    );
}

/// An owner override of the repository `repository`, held as its statement `number`.
fn held_override(repository: RepositoryId, number: u64) -> HeldStatement {
    let body = Body::Override(
        OwnerOverride::try_new(
            Some(repository),
            BranchName::try_new("feat/login").unwrap(),
            Identity::human("mia").unwrap(),
            None,
            "the holder is away",
        )
        .unwrap(),
    );
    let statement = Statement::sign(body, &Seeded::new(0x52)).unwrap();
    let text = format!("b3:{}", "11".repeat(32));
    let lines = HubLines {
        number,
        time: 1_764_000_000,
        register: CommitId::new(text.parse().unwrap()),
        record: 4,
        actor: Identity::human("daniel").unwrap(),
    };
    HeldStatement::seal(statement, lines, &Seeded::new(0x48)).unwrap()
}

#[test]
fn the_list_of_overrides_is_held_statements_in_the_order_of_repository_and_number() {
    let first = held_override(repository(1), 5);
    let second = held_override(repository(1), 9);
    let third = held_override(repository(2), 3);
    let list = OverrideList::try_new(vec![third.clone(), first.clone(), second.clone()]).unwrap();
    assert_eq!(
        list.overrides(),
        [first.clone(), second.clone(), third.clone()]
    );
    // No new format: the held statements one after another.
    let bytes: Vec<u8> = [&first, &second, &third]
        .iter()
        .flat_map(|held| held.encode())
        .collect();
    assert_eq!(list.encode(), bytes);
    assert_eq!(OverrideList::parse(&bytes), Ok(list));
    // An empty list is an empty body.
    assert_eq!(OverrideList::default().encode(), b"");
    assert_eq!(OverrideList::parse(b""), Ok(OverrideList::default()));
    assert_eq!(
        OverrideList::try_new(vec![first.clone(), first.clone()]),
        Err(NamespaceProblem::Repeated)
    );
    // The reader holds the other side to the order.
    let out_of_order: Vec<u8> = [&first, &third, &second]
        .iter()
        .flat_map(|held| held.encode())
        .collect();
    assert_eq!(
        OverrideList::parse(&out_of_order),
        Err(HeldParseError {
            position: 3,
            error: at(1, Malformed::Order)
        })
    );
    let repeated: Vec<u8> = [&first, &first]
        .iter()
        .flat_map(|held| held.encode())
        .collect();
    assert_eq!(
        OverrideList::parse(&repeated),
        Err(HeldParseError {
            position: 2,
            error: at(1, Malformed::Order)
        })
    );
}

#[test]
fn the_list_of_overrides_takes_owner_overrides_of_a_repository_only() {
    let approval = crate::protocol::held::tests::example_held();
    assert_eq!(
        OverrideList::try_new(vec![approval.clone()]),
        Err(NamespaceProblem::Override)
    );
    let bytes: Vec<u8> = held_override(repository(1), 1)
        .encode()
        .into_iter()
        .chain(approval.encode())
        .collect();
    assert_eq!(
        OverrideList::parse(&bytes),
        Err(HeldParseError {
            position: 2,
            error: namespace(1, NamespaceProblem::Override)
        })
    );
    // An override that counts locally only names no repository.
    let local = Statement::sign(
        Body::Override(
            OwnerOverride::try_new(
                None,
                BranchName::try_new("feat/login").unwrap(),
                Identity::human("mia").unwrap(),
                None,
                "the holder is away",
            )
            .unwrap(),
        ),
        &Seeded::new(0x52),
    )
    .unwrap();
    let held = HeldStatement::seal(
        local,
        HubLines {
            number: 1,
            time: 0,
            register: CommitId::new(format!("b3:{}", "11".repeat(32)).parse().unwrap()),
            record: 0,
            actor: Identity::human("daniel").unwrap(),
        },
        &Seeded::new(0x48),
    );
    // A held statement without a repository is no entry of the list.
    assert_eq!(
        OverrideList::try_new(vec![held.unwrap()]),
        Err(NamespaceProblem::Override)
    );
    for problem in [
        NamespaceProblem::Visibility,
        NamespaceProblem::Override,
        NamespaceProblem::Repeated,
    ] {
        crate::fuzz::check_rejection(&problem);
    }
}
