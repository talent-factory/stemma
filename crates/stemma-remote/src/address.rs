//! The address of a remote as the client uses it: the rule for `http://` (ADR-028), the
//! endpoints below the address of the repository (ADR-023), and the prefixes `<hub>/api` and
//! `<hub>/<namespace>/api` of the requests above the repository, with the requests of an account
//! below `<hub>/api/account` (ADR-030).

use stemma_core::protocol::namespace::{Name, LATER_ENDPOINTS};
use stemma_core::protocol::record::HubAddress;
use stemma_core::remote::RemoteAddress;

/// The scheme of an address with TLS.
const HTTPS: &str = "https://";

/// The scheme of an address without TLS, which is accepted towards a loopback address alone.
const HTTP: &str = "http://";

/// The hosts that an address with `http://` may name (ADR-028). An IPv6 address stands in
/// brackets in an address, as `[::1]`.
const LOOPBACK: [&str; 3] = ["127.0.0.1", "[::1]", "localhost"];

/// The prefix of the requests above the repository (ADR-030), a name that ADR-027 reserves.
const API: &str = LATER_ENDPOINTS;

/// The requests of this version, by the endpoint below the address that the transport was opened
/// for ([`Role`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Endpoint {
    /// `GET <repo>/refs`, and `POST <repo>/refs` for the ref update.
    Refs,
    /// `POST <repo>/fetch`.
    Fetch,
    /// `POST <base>/challenge`, below the address of every role.
    Challenge,
    /// `POST <base>/token`, below the address of every role.
    Token,
    // The statements on a hub (ADR-025, STEMMA-326).
    /// `POST <repo>/statements`: submitting a statement.
    Statements,
    /// `POST <repo>/statements/range`: reading the statements of a range by their numbers.
    StatementRange,
    /// `POST <repo>/record/range`: reading the record of ref updates by a range of numbers.
    RecordRange,
    // The push (STEMMA-317).
    /// `POST <repo>/objects`, the upload of a push.
    Objects,
    /// `POST <repo>/anchors`, the anchor of a log after a push.
    Anchors,
    // The anchors of a log (STEMMA-313).
    /// `POST <repo>/anchors/log`: reading the anchors that the hub holds for one log.
    AnchorsOfLog,
    // The accounts of a hub (ADR-030, STEMMA-341).
    /// `POST <hub>/api/account/bind`: the start of a binding, with the token.
    AccountBind,
    /// `POST <hub>/api/account/remove-key`: the start of a removal, without a token.
    AccountRemoveKey,
    /// `POST <hub>/api/account/poll`: the poll of a binding or a removal, without a token.
    AccountPoll,
    // The requests of a namespace (ADR-030, STEMMA-360).
    /// `POST <hub>/api/namespaces`: the reservation of a namespace.
    Namespaces,
    /// `POST <hub>/<ns>/api/statements` to submit a statement of the namespace, and
    /// `GET <hub>/<ns>/api/statements` for the whole list of them.
    NamespaceStatements,
    /// `POST <hub>/<ns>/api/repositories` to create a repository, and
    /// `GET <hub>/<ns>/api/repositories` for the list of the readable ones.
    Repositories,
    /// `GET <hub>/<ns>/api/overrides`: the owner overrides of the readable repositories.
    Overrides,
}

impl Endpoint {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Refs => "refs",
            Self::Fetch => "fetch",
            Self::Challenge => "challenge",
            Self::Token => "token",
            Self::Statements => "statements",
            Self::StatementRange => "statements/range",
            Self::RecordRange => "record/range",
            Self::Objects => "objects",
            Self::Anchors => "anchors",
            Self::AnchorsOfLog => "anchors/log",
            // The accounts of a hub (STEMMA-341).
            Self::AccountBind => "account/bind",
            Self::AccountRemoveKey => "account/remove-key",
            Self::AccountPoll => "account/poll",
            // The requests of a namespace (STEMMA-360).
            Self::Namespaces => "namespaces",
            Self::NamespaceStatements => "statements",
            Self::Repositories => "repositories",
            Self::Overrides => "overrides",
        }
    }

    /// Whether the endpoint lies below the address of `role`. The two of the sign-in lie below
    /// every one (ADR-030); every other endpoint belongs to one role: those of an account and the
    /// reservation of a namespace to the hub, the other requests of a namespace to a namespace,
    /// and the rest to a repository.
    pub(crate) fn belongs_to(self, role: Role) -> bool {
        // No arm for the rest: an endpoint that a slice adds states its role here.
        match self {
            Self::Challenge | Self::Token => true,
            Self::Refs
            | Self::Fetch
            | Self::Statements
            | Self::StatementRange
            | Self::RecordRange
            | Self::Objects
            | Self::Anchors
            | Self::AnchorsOfLog => role == Role::Repository,
            // The accounts of a hub (STEMMA-341).
            Self::AccountBind | Self::AccountRemoveKey | Self::AccountPoll => role == Role::Hub,
            Self::Namespaces => role == Role::Hub,
            Self::NamespaceStatements | Self::Repositories | Self::Overrides => {
                role == Role::Namespace
            }
        }
    }

    /// Whether the request carries the token of a sign-in, if the transport holds one. The two
    /// requests of the sign-in carry none, and neither do the removal of a key and the poll of
    /// an account, which ADR-030 (decision 15) sends without a token.
    pub(crate) fn carries_token(self) -> bool {
        !matches!(
            self,
            Self::Challenge | Self::Token | Self::AccountRemoveKey | Self::AccountPoll
        )
    }
}

/// What a transport is opened for, which decides the address that its endpoints lie below
/// (ADR-030).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// One repository, `<hub>/<namespace>/<repository>` (ADR-023).
    Repository,
    /// The hub as a whole, `<hub>/api`.
    Hub,
    /// One namespace, `<hub>/<namespace>/api`.
    Namespace,
}

impl Role {
    /// The role in the words of a message.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::Repository => "a repository",
            Self::Hub => "a hub",
            Self::Namespace => "a namespace",
        }
    }
}

/// How the client reaches the repository: with TLS, or without it towards a loopback address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scheme {
    /// `https://`.
    Tls,
    /// `http://` towards `127.0.0.1`, `::1`, or `localhost`.
    PlainLoopback,
}

/// The address that the endpoints of a transport lie below, which the client accepts: the address
/// of a repository, `<hub>/api`, or `<hub>/<namespace>/api`.
#[derive(Debug, Clone)]
pub(crate) struct Base {
    address: String,
    scheme: Scheme,
    role: Role,
}

impl Base {
    /// The address of a repository, checked against the rule of the client: `https://` towards
    /// every host, and `http://` only towards a loopback address. Returns `None` for an address
    /// with `http://` towards any other host.
    pub(crate) fn new(address: &RemoteAddress) -> Option<Self> {
        Self::checked(address.as_str().to_owned(), Role::Repository)
    }

    /// The address `<hub>/api` of the requests to the hub as a whole (ADR-030), with the rule of
    /// [`new`](Self::new) for the address of the hub.
    pub(crate) fn hub(hub: &HubAddress) -> Option<Self> {
        Self::checked(format!("{}/{API}", hub.as_str()), Role::Hub)
    }

    /// The address `<hub>/<namespace>/api` of the requests to one namespace (ADR-030), with the
    /// rule of [`new`](Self::new) for the address of the hub. The name is valid by its type, so
    /// the join is plain; a reserved name is not refused here, and the hub answers for it.
    pub(crate) fn namespace(hub: &HubAddress, namespace: &Name) -> Option<Self> {
        Self::checked(
            format!("{}/{namespace}/{API}", hub.as_str()),
            Role::Namespace,
        )
    }

    fn checked(text: String, role: Role) -> Option<Self> {
        let scheme = if text.starts_with(HTTPS) {
            Scheme::Tls
        } else if text
            .strip_prefix(HTTP)
            .is_some_and(|rest| is_loopback(host(rest)))
        {
            Scheme::PlainLoopback
        } else {
            return None;
        };
        Some(Self {
            address: text,
            scheme,
            role,
        })
    }

    /// How the client reaches the repository.
    pub(crate) fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// What the transport was opened for.
    pub(crate) fn role(&self) -> Role {
        self.role
    }

    /// The URL of an endpoint: the base address, `/`, and the name of the endpoint. A
    /// [`RemoteAddress`] and a [`HubAddress`] have no `/` at their end, no query, and no fragment,
    /// so the join is plain.
    pub(crate) fn url(&self, endpoint: Endpoint) -> String {
        format!("{}/{}", self.address, endpoint.name())
    }
}

/// The host of the part of an address after the scheme, with its brackets for IPv6 and without
/// its port. A [`RemoteAddress`] has no `@`, so there is no user part to skip. A port that is not
/// decimal digits, or anything else after the host, leaves the whole authority, which is no
/// loopback host.
fn host(rest: &str) -> &str {
    let authority = rest.split('/').next().unwrap_or(rest);
    let split = if authority.starts_with('[') {
        // `[::1]:8080`: the host ends with the bracket, and a port may follow.
        authority.find(']').map(|end| authority.split_at(end + 1))
    } else {
        authority.find(':').map(|colon| authority.split_at(colon))
    };
    match split {
        None => authority,
        Some((host, "")) => host,
        Some((host, port)) => match port.strip_prefix(':') {
            Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                host
            }
            _ => authority,
        },
    }
}

/// Whether the host is one of the loopback hosts of ADR-028. `localhost` is compared without
/// regard to the case of its letters, as a host name is.
fn is_loopback(host: &str) -> bool {
    LOOPBACK
        .iter()
        .any(|loopback| host.eq_ignore_ascii_case(loopback))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(address: &str) -> Option<Scheme> {
        Base::new(&RemoteAddress::try_new(address).unwrap()).map(|base| base.scheme())
    }

    #[test]
    fn https_is_accepted_towards_every_host() {
        for address in [
            "https://hub.example/ns/repo",
            "https://127.0.0.1/ns/repo",
            "https://[2001:db8::1]:8443/ns/repo",
        ] {
            assert_eq!(base(address), Some(Scheme::Tls), "{address}");
        }
    }

    #[test]
    fn http_is_accepted_towards_the_loopback_hosts_alone() {
        for address in [
            "http://127.0.0.1/ns/repo",
            "http://127.0.0.1:8080/ns/repo",
            "http://[::1]/ns/repo",
            "http://[::1]:8080/ns/repo",
            "http://localhost/ns/repo",
            "http://LocalHost:8080/ns/repo",
        ] {
            assert_eq!(base(address), Some(Scheme::PlainLoopback), "{address}");
        }
        for address in [
            "http://hub.example/ns/repo",
            "http://127.0.0.2/ns/repo",
            "http://127.0.0.1.hub.example/ns/repo",
            "http://localhost.hub.example/ns/repo",
            "http://[::2]/ns/repo",
            "http://[::1].hub.example/ns/repo",
            "http://0.0.0.0/ns/repo",
            "http://10.0.0.1:8080/ns/repo",
            "http://localhost:evil.example/ns/repo",
            "http://127.0.0.1:/ns/repo",
            "http://[::1]:x/ns/repo",
        ] {
            assert_eq!(base(address), None, "{address}");
        }
    }

    #[test]
    fn the_endpoints_above_the_repository_lie_below_api() {
        let hub = HubAddress::try_new("https://hub.example").unwrap();
        let namespace = Name::try_new("talent-factory").unwrap();
        let on_hub = Base::hub(&hub).unwrap();
        assert_eq!(on_hub.role(), Role::Hub);
        assert_eq!(
            on_hub.url(Endpoint::Challenge),
            "https://hub.example/api/challenge"
        );
        assert_eq!(on_hub.url(Endpoint::Token), "https://hub.example/api/token");
        let in_namespace = Base::namespace(&hub, &namespace).unwrap();
        assert_eq!(in_namespace.role(), Role::Namespace);
        assert_eq!(
            in_namespace.url(Endpoint::Challenge),
            "https://hub.example/talent-factory/api/challenge"
        );
        assert_eq!(
            in_namespace.url(Endpoint::Token),
            "https://hub.example/talent-factory/api/token"
        );
        // A hub behind a path prefix keeps it.
        let prefixed = HubAddress::try_new("http://localhost:8080/stemma").unwrap();
        assert_eq!(
            Base::hub(&prefixed).unwrap().url(Endpoint::Token),
            "http://localhost:8080/stemma/api/token"
        );
        let plain = HubAddress::try_new("http://hub.example").unwrap();
        assert!(Base::hub(&plain).is_none());
        assert!(Base::namespace(&plain, &namespace).is_none());
    }

    #[test]
    fn the_requests_of_an_account_lie_below_the_address_of_the_hub_alone() {
        let hub = HubAddress::try_new("https://hub.example").unwrap();
        let on_hub = Base::hub(&hub).unwrap();
        for (endpoint, url, token) in [
            (
                Endpoint::AccountBind,
                "https://hub.example/api/account/bind",
                true,
            ),
            (
                Endpoint::AccountRemoveKey,
                "https://hub.example/api/account/remove-key",
                false,
            ),
            (
                Endpoint::AccountPoll,
                "https://hub.example/api/account/poll",
                false,
            ),
        ] {
            assert_eq!(on_hub.url(endpoint), url);
            assert!(endpoint.belongs_to(Role::Hub), "{endpoint:?}");
            assert!(!endpoint.belongs_to(Role::Repository), "{endpoint:?}");
            assert!(!endpoint.belongs_to(Role::Namespace), "{endpoint:?}");
            assert_eq!(endpoint.carries_token(), token, "{endpoint:?}");
        }
        assert!(!Endpoint::Challenge.carries_token());
        assert!(!Endpoint::Token.carries_token());
        assert!(Endpoint::Refs.carries_token());
        // The requests of a namespace carry the token if one is held (STEMMA-360).
        for endpoint in [
            Endpoint::Namespaces,
            Endpoint::NamespaceStatements,
            Endpoint::Repositories,
            Endpoint::Overrides,
        ] {
            assert!(endpoint.carries_token(), "{endpoint:?}");
        }
    }

    #[test]
    fn only_the_sign_in_lies_below_the_address_of_every_role() {
        let all = [
            Endpoint::Refs,
            Endpoint::Fetch,
            Endpoint::Challenge,
            Endpoint::Token,
            Endpoint::Statements,
            Endpoint::StatementRange,
            Endpoint::RecordRange,
            Endpoint::Objects,
            Endpoint::Anchors,
            Endpoint::AnchorsOfLog,
            Endpoint::Namespaces,
            Endpoint::NamespaceStatements,
            Endpoint::Repositories,
            Endpoint::Overrides,
            Endpoint::AccountBind,
            Endpoint::AccountRemoveKey,
            Endpoint::AccountPoll,
        ];
        for endpoint in all {
            let sign_in = matches!(endpoint, Endpoint::Challenge | Endpoint::Token);
            let of_hub = matches!(
                endpoint,
                Endpoint::Namespaces
                    | Endpoint::AccountBind
                    | Endpoint::AccountRemoveKey
                    | Endpoint::AccountPoll
            );
            let of_namespace = matches!(
                endpoint,
                Endpoint::NamespaceStatements | Endpoint::Repositories | Endpoint::Overrides
            );
            assert_eq!(
                endpoint.belongs_to(Role::Repository),
                sign_in || !(of_hub || of_namespace),
                "{endpoint:?}"
            );
            assert_eq!(
                endpoint.belongs_to(Role::Hub),
                sign_in || of_hub,
                "{endpoint:?}"
            );
            assert_eq!(
                endpoint.belongs_to(Role::Namespace),
                sign_in || of_namespace,
                "{endpoint:?}"
            );
        }
    }

    #[test]
    fn the_requests_of_a_namespace_lie_below_their_prefix() {
        let hub = HubAddress::try_new("https://hub.example").unwrap();
        let namespace = Name::try_new("talent-factory").unwrap();
        assert_eq!(
            Base::hub(&hub).unwrap().url(Endpoint::Namespaces),
            "https://hub.example/api/namespaces"
        );
        let in_namespace = Base::namespace(&hub, &namespace).unwrap();
        for (endpoint, path) in [
            (Endpoint::NamespaceStatements, "statements"),
            (Endpoint::Repositories, "repositories"),
            (Endpoint::Overrides, "overrides"),
        ] {
            assert_eq!(
                in_namespace.url(endpoint),
                format!("https://hub.example/talent-factory/api/{path}")
            );
        }
    }

    #[test]
    fn an_endpoint_lies_below_the_address_of_the_repository() {
        let base =
            Base::new(&RemoteAddress::try_new("https://hub.example/ns/repo").unwrap()).unwrap();
        assert_eq!(base.url(Endpoint::Refs), "https://hub.example/ns/repo/refs");
        assert_eq!(
            base.url(Endpoint::Fetch),
            "https://hub.example/ns/repo/fetch"
        );
        assert_eq!(
            base.url(Endpoint::Challenge),
            "https://hub.example/ns/repo/challenge"
        );
        assert_eq!(
            base.url(Endpoint::Token),
            "https://hub.example/ns/repo/token"
        );
        assert_eq!(
            base.url(Endpoint::Statements),
            "https://hub.example/ns/repo/statements"
        );
        assert_eq!(
            base.url(Endpoint::StatementRange),
            "https://hub.example/ns/repo/statements/range"
        );
        assert_eq!(
            base.url(Endpoint::RecordRange),
            "https://hub.example/ns/repo/record/range"
        );
        assert_eq!(
            base.url(Endpoint::Objects),
            "https://hub.example/ns/repo/objects"
        );
        assert_eq!(
            base.url(Endpoint::Anchors),
            "https://hub.example/ns/repo/anchors"
        );
        assert_eq!(
            base.url(Endpoint::AnchorsOfLog),
            "https://hub.example/ns/repo/anchors/log"
        );
    }
}
