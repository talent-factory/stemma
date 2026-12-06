//! Tests of the messages of an account (ADR-030, STEMMA-341).

use std::num::NonZeroU64;

use super::*;
use crate::protocol::ErrorMessage;

const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBukB1t3yeP7Ps3hXNr1Ih88EDc+Yj97Dh73Y2awr3E3";

/// The name of the account of the examples.
pub(crate) fn example_name() -> Name {
    Name::try_new("daniel").unwrap()
}

/// The handle of the examples, which no hub issued.
pub(crate) fn example_handle() -> Handle {
    Handle::try_new("c3RlbW1hLWV4YW1wbGUtaGFuZGxl").unwrap()
}

/// The start of a binding of the examples.
pub(crate) fn example_bind() -> BindStart {
    BindStart::new(Some(example_name()))
}

/// The answer to a start of the examples.
pub(crate) fn example_started() -> Started {
    Started::new(
        VerificationUri::try_new("https://id.example.org/device").unwrap(),
        UserCode::try_new("WDJB-MJHT").unwrap(),
        seconds(5),
        seconds(900),
        example_handle(),
    )
}

fn seconds(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn at(line: usize, reason: Malformed) -> ParseError {
    ParseError::Malformed { line, reason }
}

fn account(line: usize, reason: AccountProblem) -> ParseError {
    ParseError::Account { line, reason }
}

#[test]
fn the_messages_have_this_text() {
    assert_eq!(example_bind().encode(), b"stemma-protocol 1\nname daniel\n");
    assert_eq!(
        BindStart::new(None).encode(),
        b"stemma-protocol 1\nname -\n"
    );
    let key = PublicKey::from_openssh(KEY).unwrap();
    assert_eq!(
        RemovalStart::new(key).encode(),
        format!("stemma-protocol 1\nkey {KEY}\n").into_bytes()
    );
    assert_eq!(
        example_started().encode(),
        b"stemma-protocol 1\nuri https://id.example.org/device\ncode WDJB-MJHT\ninterval 5\n\
          expires 900\nhandle c3RlbW1hLWV4YW1wbGUtaGFuZGxl\n"
    );
    assert_eq!(
        Poll::new(example_handle()).encode(),
        b"stemma-protocol 1\nhandle c3RlbW1hLWV4YW1wbGUtaGFuZGxl\n"
    );
    assert_eq!(
        PollAnswer::Pending(seconds(10)).encode(),
        b"stemma-protocol 1\npending 10\n"
    );
    assert_eq!(
        PollAnswer::Bound(example_name()).encode(),
        b"stemma-protocol 1\nbound daniel\n"
    );
    assert_eq!(
        PollAnswer::Removed(example_name()).encode(),
        b"stemma-protocol 1\nremoved daniel\n"
    );
}

#[test]
fn every_message_reads_back_what_its_writer_wrote() {
    for start in [example_bind(), BindStart::new(None)] {
        assert_eq!(BindStart::parse(&start.encode()).unwrap(), start);
    }
    let removal = RemovalStart::new(PublicKey::from_openssh(KEY).unwrap());
    assert_eq!(RemovalStart::parse(&removal.encode()).unwrap(), removal);
    assert_eq!(
        Started::parse(&example_started().encode()).unwrap(),
        example_started()
    );
    let poll = Poll::new(example_handle());
    assert_eq!(Poll::parse(&poll.encode()).unwrap(), poll);
    for answer in [
        PollAnswer::Pending(seconds(1)),
        PollAnswer::Pending(seconds(u64::MAX)),
        PollAnswer::Bound(example_name()),
        PollAnswer::Removed(example_name()),
    ] {
        assert_eq!(PollAnswer::parse(&answer.encode()).unwrap(), answer);
    }
}

#[test]
fn the_start_of_a_binding_takes_a_name_or_a_hyphen_alone() {
    let read =
        |name: &str| BindStart::parse(format!("stemma-protocol 1\nname {name}\n").as_bytes());
    assert_eq!(read("-").unwrap().name(), None);
    assert_eq!(read("daniel").unwrap().name(), Some(&example_name()));
    assert_eq!(
        read("Daniel").unwrap_err(),
        account(2, AccountProblem::Name(NameProblem::Character(0)))
    );
    assert_eq!(
        read("--").unwrap_err(),
        account(2, AccountProblem::Name(NameProblem::Hyphen))
    );
    assert_eq!(
        read(&"a".repeat(65)).unwrap_err(),
        account(2, AccountProblem::Name(NameProblem::TooLong(65)))
    );
    // An account name reserves nothing, so a name that a namespace may not take is one here.
    assert!(read("api").is_ok());
    assert_eq!(
        BindStart::parse(b"stemma-protocol 1\n").unwrap_err(),
        at(2, Malformed::Expected("name"))
    );
    assert_eq!(
        BindStart::parse(b"stemma-protocol 1\nname -\nname -\n").unwrap_err(),
        at(3, Malformed::Unexpected)
    );
    assert_eq!(
        BindStart::parse(b"stemma-protocol 1\nname -").unwrap_err(),
        at(2, Malformed::CutOff)
    );
}

#[test]
fn the_start_of_a_removal_takes_a_key_in_its_canonical_form() {
    assert!(RemovalStart::parse(format!("stemma-protocol 1\nkey {KEY}\n").as_bytes()).is_ok());
    assert_eq!(
        RemovalStart::parse(format!("stemma-protocol 1\nkey {KEY} laptop\n").as_bytes())
            .unwrap_err(),
        at(2, Malformed::KeyForm)
    );
    assert!(matches!(
        RemovalStart::parse(b"stemma-protocol 1\nkey ssh-rsa AAAA\n").unwrap_err(),
        ParseError::InvalidKey { line: 2, .. }
    ));
    assert_eq!(
        RemovalStart::parse(b"stemma-protocol 1\nname daniel\n").unwrap_err(),
        at(2, Malformed::Expected("key"))
    );
}

#[test]
fn a_verification_uri_is_absolute_https_or_http_towards_a_loopback_host() {
    for text in [
        "https://id.example.org/device",
        "https://id.example.org",
        "https://id.example.org:8443/device?x=1",
        "http://127.0.0.1:8080/device",
        "http://localhost/device",
        "http://[::1]:9000/device",
    ] {
        assert!(VerificationUri::try_new(text).is_ok(), "{text}");
    }
    let long = format!("https://id.example.org/{}", "a".repeat(MAX_URI_LEN));
    for text in [
        "",
        "https://",
        "https:///device",
        "ftp://id.example.org/",
        "id.example.org/device",
        "http://id.example.org/device",
        "http://127.0.0.2/device",
        "http://localhost.example.org/device",
        "https://id.example.org/a b",
        "https://id.example.org/\u{7f}",
        "https://id.example.org/ü",
        // A browser reads the backslash as a `/`, so the host would be `evil.example`.
        "http://evil.example\\@127.0.0.1/device",
        "https://evil.example\\id.example.org/device",
        "http://127.0.0.1@evil.example/device",
        "https://user@id.example.org/device",
        "http://[::1]junk/device",
        "http://[::1/device",
        "http://localhost:x/device",
        "http://localhost:/device",
        long.as_str(),
    ] {
        assert_eq!(
            VerificationUri::try_new(text),
            Err(AccountProblem::Uri),
            "{text:?}"
        );
    }
    let longest = format!("https://x/{}", "a".repeat(MAX_URI_LEN - 10));
    assert_eq!(longest.len(), MAX_URI_LEN);
    assert!(VerificationUri::try_new(longest).is_ok());
}

#[test]
fn a_user_code_is_visible_ascii_of_1_to_64_bytes() {
    for text in ["A", "WDJB-MJHT", "!~", &"x".repeat(MAX_CODE_LEN)] {
        assert!(UserCode::try_new(text).is_ok(), "{text}");
    }
    for text in [
        "",
        " ",
        "WDJB MJHT",
        "\t",
        "ü",
        &"x".repeat(MAX_CODE_LEN + 1),
    ] {
        assert_eq!(
            UserCode::try_new(text),
            Err(AccountProblem::Code),
            "{text:?}"
        );
    }
}

#[test]
fn a_handle_follows_the_rule_of_the_token_and_shows_nowhere() {
    for text in ["a", "a=", "A-._~+/9==", "c3RlbW1h"] {
        assert!(Handle::try_new(text).is_ok(), "{text}");
    }
    for text in ["", "=", "a=b", "a b", "a\n", "ä"] {
        assert_eq!(
            Handle::try_new(text),
            Err(AccountProblem::Handle),
            "{text:?}"
        );
    }
    let handle = example_handle();
    assert_eq!(format!("{handle:?}"), "Handle(..)");
    let started = format!("{:?}", example_started());
    assert!(!started.contains(handle.expose()), "{started}");
    let poll = format!("{:?}", Poll::new(handle.clone()));
    assert!(!poll.contains(handle.expose()), "{poll}");
    assert_eq!(handle, example_handle());
    assert_ne!(
        handle,
        Handle::try_new("c3RlbW1hLWV4YW1wbGUtaGFuZGxm").unwrap()
    );
    assert_ne!(handle, Handle::try_new("c3Rl").unwrap());
}

#[test]
fn the_answer_to_a_start_is_read_strictly() {
    let lines = [
        "stemma-protocol 1\n",
        "uri https://id.example.org/device\n",
        "code WDJB-MJHT\n",
        "interval 5\n",
        "expires 900\n",
        "handle c3RlbW1hLWV4YW1wbGUtaGFuZGxl\n",
    ];
    let with = |index: usize, line: &str| {
        let mut changed = lines;
        changed[index] = line;
        Started::parse(changed.concat().as_bytes())
    };
    assert_eq!(
        with(1, "uri http://id.example.org/device\n").unwrap_err(),
        account(2, AccountProblem::Uri)
    );
    assert_eq!(
        with(2, "code \n").unwrap_err(),
        account(3, AccountProblem::Code)
    );
    for interval in ["0", "05", "-5", "+5", "", "18446744073709551616"] {
        assert_eq!(
            with(3, &format!("interval {interval}\n")).unwrap_err(),
            at(4, Malformed::Number),
            "{interval:?}"
        );
    }
    assert_eq!(
        with(4, "expires 0\n").unwrap_err(),
        at(5, Malformed::Number)
    );
    let refused = with(5, "handle a=b\n").unwrap_err();
    assert_eq!(refused, account(6, AccountProblem::Handle));
    // The order is fixed, and nothing follows the handle.
    let mut swapped = lines;
    swapped.swap(3, 4);
    assert_eq!(
        Started::parse(swapped.concat().as_bytes()).unwrap_err(),
        at(4, Malformed::Expected("interval"))
    );
    let more = format!("{}verification_uri_complete x\n", lines.concat());
    assert_eq!(
        Started::parse(more.as_bytes()).unwrap_err(),
        at(7, Malformed::Unexpected)
    );
    // No error quotes the handle.
    let text = with(5, "handle secret-handle=x\n").unwrap_err().to_string();
    assert!(!text.contains("secret-handle"), "{text}");
}

#[test]
fn the_answer_to_a_poll_is_one_line_of_three() {
    let read = |text: &str| PollAnswer::parse(format!("stemma-protocol 1\n{text}").as_bytes());
    assert_eq!(
        read("pending 7\n").unwrap(),
        PollAnswer::Pending(seconds(7))
    );
    assert_eq!(read("pending 0\n").unwrap_err(), at(2, Malformed::Number));
    assert_eq!(
        read("bound -\n").unwrap_err(),
        account(2, AccountProblem::Name(NameProblem::Hyphen))
    );
    assert_eq!(read("").unwrap_err(), at(2, Malformed::Expected("pending")));
    assert_eq!(
        read("slow_down 5\n").unwrap_err(),
        at(2, Malformed::Expected("pending"))
    );
    assert_eq!(
        read("pending 5\nbound daniel\n").unwrap_err(),
        at(3, Malformed::Unexpected)
    );
    assert_eq!(read("bound daniel").unwrap_err(), at(2, Malformed::CutOff));
}

#[test]
fn a_poll_holds_the_handle_alone() {
    assert_eq!(
        Poll::parse(b"stemma-protocol 1\nhandle \n").unwrap_err(),
        account(2, AccountProblem::Handle)
    );
    assert_eq!(
        Poll::parse(b"stemma-protocol 1\nhandle a\nname -\n").unwrap_err(),
        at(3, Malformed::Unexpected)
    );
    assert_eq!(
        Poll::parse(b"stemma-protocol 2\nhandle a\n").unwrap_err(),
        ParseError::UnsupportedVersion { found: 2 }
    );
}

/// Every reason with its line.
fn reasons() -> Vec<(Refused, &'static str)> {
    vec![
        (Refused::NameMissing, "refused name-missing -"),
        (
            Refused::NameTaken(example_name()),
            "refused name-taken daniel",
        ),
        (
            Refused::NameDiffers(example_name()),
            "refused name-differs daniel",
        ),
        (Refused::KeyElsewhere, "refused key-elsewhere -"),
        (Refused::NotBound, "refused not-bound -"),
        (Refused::Expired, "refused expired -"),
        (Refused::Denied, "refused denied -"),
        (Refused::NoProvider, "refused no-provider -"),
        (Refused::Provider, "refused provider -"),
    ]
}

#[test]
fn every_reason_of_account_refused_is_written_and_read_back() {
    for (reason, line) in reasons() {
        let message = ErrorMessage::AccountRefused(reason.clone());
        let bytes = message.encode();
        assert_eq!(
            bytes,
            format!("stemma-protocol 1\nerror account-refused\n{line}\n").into_bytes()
        );
        assert_eq!(ErrorMessage::parse(&bytes).unwrap(), message);
        assert!(!message.to_string().is_empty());
    }
}

#[test]
fn a_reason_of_account_refused_takes_its_facts_alone() {
    let refused = |line: &str| {
        ErrorMessage::parse(
            format!("stemma-protocol 1\nerror account-refused\n{line}\n").as_bytes(),
        )
        .unwrap_err()
    };
    for line in [
        "refused name-missing daniel",
        "refused key-elsewhere x",
        "refused not-bound - -",
        "refused expired 5",
        "refused denied x",
        "refused no-provider x",
        "refused provider 502",
    ] {
        assert_eq!(refused(line), at(3, Malformed::Fields), "{line}");
    }
    assert_eq!(
        refused("refused name-taken -"),
        account(3, AccountProblem::Name(NameProblem::Hyphen))
    );
    assert_eq!(
        refused("refused name-differs Daniel"),
        account(3, AccountProblem::Name(NameProblem::Character(0)))
    );
    for line in ["refused slow-down -", "refused redundant -", "refused - -"] {
        assert_eq!(refused(line), at(3, Malformed::Refusal), "{line}");
    }
}

#[test]
fn a_problem_of_an_account_names_its_rule() {
    assert!(AccountProblem::Uri.to_string().contains("2048"));
    assert!(AccountProblem::Code.to_string().contains("64"));
    assert!(AccountProblem::Handle.to_string().contains("`=`"));
    assert!(AccountProblem::Name(NameProblem::Empty)
        .to_string()
        .contains("name"));
    let error = account(4, AccountProblem::Uri);
    assert!(error.to_string().starts_with("line 4: "));
}
