//! Signatures of proofs: SSHSIG with Ed25519, with a key in a file or on a hardware token
//! (ADR-003, ADR-020).
//!
//! A proof signs a log entry, an approval, a sponsorship, a ref update, a record entry, the
//! challenge of a sign-in, or the former keys of a hub ([`PayloadKind`]). The signed bytes are not the payload alone: a header
//! with the type and the format version of the payload comes first, so a
//! signature of one type or version never verifies as another (domain separation). The SSHSIG
//! namespace is [`NAMESPACE`] for all of them.
//!
//! Signing goes through the trait [`Signer`]. [`SshKeygen`] implements it with
//! `ssh-keygen -Y sign`, so Stemma never reads a private key. Verification runs in process with
//! the crate `ssh-key` ([`verify`]) and needs no file and no child process. Only Ed25519 keys,
//! token keys, and the hash algorithm SHA-512 are accepted.
//!
//! A token key is a key of the type `sk-ssh-ed25519@openssh.com`, the type for a key whose private
//! part lies on a hardware token ([`PublicKey::is_token_key`]). [`verify`] demands the flag "user
//! present" on every signature of such a key, whatever the proof signs. Neither `ssh-key` nor
//! `ssh-keygen -Y verify` asks for it. A key made with `no-touch-required` has a public key like
//! any other, so it is its signatures that are refused. The type and the flag are what the signing
//! side claims: a software authenticator can set the flag as well, and nothing here proves that
//! the key lies on hardware.
//!
//! Whether a key may sign for an actor is not decided here: that is the task of the actor
//! register, which hands a [`PublicKey`] to [`verify`].

use std::error::Error;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;

use ssh_key::{Algorithm, HashAlg, LineEnding, SshSig};

/// The SSHSIG namespace of every proof of Stemma. The type and the version of the payload are
/// part of the signed bytes, not of the namespace.
pub const NAMESPACE: &str = "stemma-proof";

/// The version of the format of the signed bytes, and of the payloads that [`sign`] signs.
pub const FORMAT_VERSION: u32 = 1;

/// The first line of the signed bytes. It has the value of the namespace on purpose, but it is a
/// constant of its own: the header is part of the format, the namespace is part of SSHSIG.
const MAGIC: &str = "stemma-proof";

/// What a proof signs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PayloadKind {
    /// An entry of the operation log whose rule depends on who acts, such as an owner override
    /// (ADR-004).
    LogEntry,
    /// An approval of a commit, bound to the head that was reviewed (ADR-004).
    Approval,
    /// The co-signature of the sponsor of an agent over the register entry of the agent
    /// (ADR-004).
    Sponsorship,
    /// A ref update: the request of an actor to move references on a hub (ADR-025). The payload
    /// is that of [`RefUpdatePayload`](crate::protocol::record::RefUpdatePayload).
    RefUpdate,
    /// An entry of the record of ref updates, signed by the key of the hub (ADR-025, ADR-026).
    /// The payload is the text of the hash of the entry.
    RecordEntry,
    /// The opening of a pull request, a signed statement (ADR-025). The payload of this kind and
    /// of the four that follow is that of
    /// [`Statement::payload`](crate::protocol::statement::Statement::payload).
    PullOpening,
    /// The approval of the head of a pull request, a signed statement (ADR-025). It is another
    /// type than [`Approval`](Self::Approval), which signs the number of a pull request in one
    /// log and is read for the proofs from before the statements only.
    PullApproval,
    /// The result of a check, a signed statement (ADR-025).
    CheckResult,
    /// The closing of a pull request, a signed statement (ADR-025).
    PullClosing,
    /// The override of the write ownership of a branch by an owner, a signed statement
    /// (ADR-025, rule 9 of ADR-004).
    OwnerOverride,
    // The purge of `main` on a hub (STEMMA-310).
    /// The purge of `main` on a hub by a human owner, a signed statement (ADR-014, ADR-025).
    Purge,
    // The visibility of a repository (ADR-030, STEMMA-364).
    /// A human owner sets the visibility of a repository on a hub, a signed statement (ADR-025,
    /// ADR-030).
    Visibility,
    /// The challenge of a hub, signed for a sign-in (ADR-024). The payload names the address of
    /// the hub, the nonce and the key
    /// ([`SignedChallenge::payload`](crate::protocol::sign_in::SignedChallenge::payload)). It
    /// yields a token and is no proof about a repository.
    Challenge,
    /// The list of the former keys of a hub with the ranges of record numbers that they signed,
    /// signed by the current key of the hub (ADR-026). The payload is that of
    /// [`FormerKeys::payload`](crate::protocol::FormerKeys::payload).
    FormerKeys,
    // The statements that a hub holds (ADR-025, STEMMA-299).
    /// The lines of a hub for a statement that it holds, signed by the key of the hub (ADR-025,
    /// ADR-026). The payload is the text of the hash of the held statement
    /// ([`HeldStatement`](crate::protocol::held::HeldStatement)).
    HeldStatement,
    // The anchors of a log (ADR-026, STEMMA-300).
    /// The anchor of an operation log, signed by the key of an actor (ADR-026). The payload is
    /// that of [`AnchorPayload::encode`](crate::protocol::anchor::AnchorPayload::encode).
    Anchor,
    /// The lines of a hub for an anchor that it holds, signed by the key of the hub (ADR-026);
    /// in the state `confirmed` it is the confirmation. The payload is the text of the hash of
    /// the held anchor ([`HeldAnchor`](crate::protocol::anchor::HeldAnchor)).
    HeldAnchor,
    // The statements of a namespace (ADR-027, STEMMA-298). The payload of the kinds from
    // `NamespaceReservation` to `NameRelease` is that of
    // [`NamespaceStatement::payload`](crate::protocol::namespace::NamespaceStatement::payload).
    /// An account reserves the name of a namespace.
    NamespaceReservation,
    /// An owner of a namespace grants a right to an account.
    NamespaceGrant,
    /// An owner of a namespace withdraws a right from an account.
    NamespaceWithdrawal,
    /// An owner of a namespace renames a repository of it.
    RepositoryRename,
    /// An owner of a namespace renames it.
    NamespaceRename,
    /// An owner of a namespace deletes a repository of it.
    RepositoryDeletion,
    /// An owner of a namespace restores a deleted repository of it.
    RepositoryRestoration,
    /// An owner of a namespace freezes a repository of it, with a reason.
    RepositoryFreeze,
    /// An owner of a namespace lifts the freeze of a repository of it.
    FreezeLifting,
    /// An owner of a namespace sets or clears "private only".
    PrivateOnly,
    // The release of an old name (ADR-030, STEMMA-364).
    /// An owner of a namespace releases an old name of it or of a repository of it.
    NameRelease,
    /// The lines of a hub for a statement of a namespace that it holds, signed by the key of the
    /// hub. The payload is the text of the hash of the held statement
    /// ([`HeldNamespaceStatement`](crate::protocol::namespace::HeldNamespaceStatement)).
    HeldNamespaceStatement,
    // The start of a server of the agent interface (ADR-036, decision 8; STEMMA-487).
    /// A random nonce that a server of the agent interface signs at its start, to prove that it
    /// holds the private part of its key ([`prove_possession`]). The signature is not stored and
    /// is no proof about a repository; the kind of its own keeps it from being replayed as any
    /// other proof.
    ServerStart,
}

impl PayloadKind {
    /// The name of the type, as it appears in the signed bytes. It is part of the format and
    /// never changes for a version.
    pub const fn name(self) -> &'static str {
        match self {
            Self::LogEntry => "log-entry",
            Self::Approval => "approval",
            Self::Sponsorship => "sponsorship",
            Self::RefUpdate => "ref-update",
            Self::RecordEntry => "record-entry",
            Self::PullOpening => "pr-opening",
            Self::PullApproval => "pr-approval",
            Self::CheckResult => "check-result",
            Self::PullClosing => "pr-closing",
            Self::OwnerOverride => "owner-override",
            // The purge of `main` on a hub (STEMMA-310).
            Self::Purge => "purge",
            // The visibility of a repository (STEMMA-364).
            Self::Visibility => "visibility",
            Self::Challenge => "challenge",
            Self::FormerKeys => "former-keys",
            Self::HeldStatement => "held-statement",
            // The anchors of a log (STEMMA-300).
            Self::Anchor => "anchor",
            Self::HeldAnchor => "held-anchor",
            // The statements of a namespace (STEMMA-298).
            Self::NamespaceReservation => "namespace-reservation",
            Self::NamespaceGrant => "namespace-grant",
            Self::NamespaceWithdrawal => "namespace-withdrawal",
            Self::RepositoryRename => "repository-rename",
            Self::NamespaceRename => "namespace-rename",
            Self::RepositoryDeletion => "repository-deletion",
            Self::RepositoryRestoration => "repository-restoration",
            Self::RepositoryFreeze => "repository-freeze",
            Self::FreezeLifting => "freeze-lifting",
            Self::PrivateOnly => "private-only",
            // The release of an old name (STEMMA-364).
            Self::NameRelease => "name-release",
            Self::HeldNamespaceStatement => "held-namespace-statement",
            // The start of a server of the agent interface (STEMMA-487).
            Self::ServerStart => "server-start",
        }
    }
}

/// The bytes that a proof signs: the header, then the payload.
///
/// ```text
/// stemma-proof\n<type>\n<version>\n<payload>
/// ```
///
/// The magic, the name of the type, and the decimal version contain no newline, so the payload
/// begins after the third newline and the split is unambiguous.
///
/// [`sign`] is the way to sign a payload; a [`Signer`] that is given bytes without this header
/// would break the domain separation.
pub(crate) fn signed_bytes(kind: PayloadKind, version: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{MAGIC}\n{}\n{version}\n", kind.name()).into_bytes();
    bytes.extend_from_slice(payload);
    bytes
}

/// An Ed25519 public key in the OpenSSH format, the form of a `.pub` file or of a line of
/// `authorized_keys` without options: a key of the type `ssh-ed25519`, or a token key of the type
/// `sk-ssh-ed25519@openssh.com`. The comment of the line is not kept.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PublicKey(ssh_key::PublicKey);

impl PublicKey {
    /// Reads a public key from its OpenSSH text, such as `ssh-ed25519 AAAA... comment` or
    /// `sk-ssh-ed25519@openssh.com AAAA... comment`. A key of another type is refused.
    ///
    /// # Errors
    ///
    /// [`KeyError::Malformed`] if the text is no OpenSSH public key, and
    /// [`KeyError::NotEd25519`] if it is one of another type.
    pub fn from_openssh(text: &str) -> Result<Self, KeyError> {
        let mut key =
            ssh_key::PublicKey::from_openssh(text.trim()).map_err(|e| KeyError::Malformed {
                reason: e.to_string(),
            })?;
        match key.algorithm() {
            Algorithm::Ed25519 | Algorithm::SkEd25519 => {
                // The comment is no part of the key: two lines with the same key are equal.
                key.set_comment("");
                Ok(Self(key))
            }
            other => Err(KeyError::NotEd25519 {
                algorithm: other.to_string(),
            }),
        }
    }

    /// The key as a line of OpenSSH text, without a comment. A comment of the text that the key
    /// was read from is dropped.
    pub fn to_openssh(&self) -> String {
        // The encoding of an Ed25519 key cannot fail.
        self.0
            .to_openssh()
            .expect("an Ed25519 public key can be encoded")
    }

    /// Whether the key is a token key, of the type `sk-ssh-ed25519@openssh.com` (ADR-020). The
    /// key does not say whether its token asks for a touch: only a signature does.
    pub fn is_token_key(&self) -> bool {
        self.0.algorithm() == Algorithm::SkEd25519
    }
}

impl PublicKey {
    /// The SHA-256 fingerprint of the key, as `ssh-keygen -l` shows it (ADR-026). A human
    /// compares it with a fingerprint from a second channel before a clone pins the key.
    pub fn fingerprint(&self) -> KeyFingerprint {
        let fingerprint = self.0.fingerprint(HashAlg::Sha256);
        KeyFingerprint(
            fingerprint
                .sha256()
                .expect("a SHA-256 fingerprint was asked for"),
        )
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_openssh())
    }
}

impl FromStr for PublicKey {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<Self, KeyError> {
        Self::from_openssh(text)
    }
}

/// The SHA-256 fingerprint of a public key in the form of OpenSSH: `SHA256:` and the Base64 text
/// of the digest without padding, such as `SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU`.
/// It is what a hub publishes on a second channel and what a human passes when a clone pins the
/// key of the hub (ADR-026). The reader accepts this form only, so one key has one text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyFingerprint([u8; 32]);

impl fmt::Display for KeyFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        ssh_key::Fingerprint::Sha256(self.0).fmt(f)
    }
}

impl FromStr for KeyFingerprint {
    type Err = FingerprintError;

    /// Reads `SHA256:<Base64 without padding>`. Another hash, padding, a space, or any other
    /// text is refused.
    fn from_str(text: &str) -> Result<Self, FingerprintError> {
        match ssh_key::Fingerprint::from_str(text) {
            Ok(found @ ssh_key::Fingerprint::Sha256(digest)) if found.to_string() == text => {
                Ok(Self(digest))
            }
            _ => Err(FingerprintError(text.to_owned())),
        }
    }
}

/// A text that is no SHA-256 fingerprint in the form of OpenSSH. Carries the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintError(pub String);

impl fmt::Display for FingerprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is no SHA-256 fingerprint of the form `SHA256:<Base64 without padding>`",
            self.0
        )
    }
}

impl Error for FingerprintError {}

/// A signature in the armored SSHSIG form (`-----BEGIN SSH SIGNATURE-----`), as
/// `ssh-keygen -Y sign` writes it. [`Signature::from_armored`], the only public constructor, accepts
/// Ed25519 keys and token keys, SHA-512, and the namespace [`NAMESPACE`] only. It does not ask
/// for the touch of a token: [`verify`] does.
#[derive(Debug, Clone, PartialEq, Eq)]
///
/// A signature is not unique: another byte string can verify for the same key and message, so a
/// signature must not serve as an identity, for example to find duplicates. Compare the signed
/// payload and the key instead.
pub struct Signature(SshSig);

impl Signature {
    /// Reads an armored SSHSIG signature.
    ///
    /// # Errors
    ///
    /// [`SignatureError::Malformed`] if the text is no SSHSIG signature,
    /// [`SignatureError::Namespace`] if it was made for another namespace than [`NAMESPACE`],
    /// [`SignatureError::NotEd25519`] if the key is neither an Ed25519 key nor a token key, and
    /// [`SignatureError::HashAlgorithm`] if the hash is not SHA-512.
    pub fn from_armored(text: &str) -> Result<Self, SignatureError> {
        let sig = SshSig::from_pem(text.trim()).map_err(|e| SignatureError::Malformed {
            reason: e.to_string(),
        })?;
        if sig.namespace() != NAMESPACE {
            return Err(SignatureError::Namespace {
                found: sig.namespace().to_owned(),
            });
        }
        let algorithm = sig.public_key().algorithm();
        if !matches!(algorithm, Algorithm::Ed25519 | Algorithm::SkEd25519) {
            return Err(SignatureError::NotEd25519 {
                found: algorithm.to_string(),
            });
        }
        if sig.hash_alg() != HashAlg::Sha512 {
            return Err(SignatureError::HashAlgorithm {
                found: sig.hash_alg().to_string(),
            });
        }
        Ok(Self(sig))
    }

    /// The signature in the armored form, with a line feed after each line.
    pub fn to_armored(&self) -> String {
        // The value was read from text or made by a signer, so it can be encoded again.
        self.0
            .to_pem(LineEnding::LF)
            .expect("an SSHSIG signature can be encoded")
    }

    /// The public key that made the signature, as the signature names it. It is a claim until the
    /// actor register binds it to an identity: [`verify`] takes the key from its caller, and a
    /// signature that names another key does not verify.
    pub fn signing_key(&self) -> PublicKey {
        PublicKey(ssh_key::PublicKey::from(self.0.public_key().clone()))
    }

    /// Whether this is a signature of a token key that does not say that a user touched the
    /// token. Always false for a key in a file, which has no such flag. The flag is part of the
    /// signed data, so it is a claim until the signature is verified.
    pub(crate) fn lacks_user_presence(&self) -> bool {
        if !self.signing_key().is_token_key() {
            return false;
        }
        // A signature of a token ends with one byte of flags and a counter of four bytes.
        let flags = self.0.signature().as_bytes().iter().rev().nth(4);
        flags.is_none_or(|flags| flags & USER_PRESENT == 0)
    }
}

/// The bit "user present" in the flags of a signature of a token key (`SSH_SK_USER_PRESENCE_REQD`
/// of OpenSSH, the bit UP of FIDO).
const USER_PRESENT: u8 = 0x01;

/// What is wrong with a signature that [`Signature::lacks_user_presence`], for the messages of
/// the signer and of the verifier.
const NO_USER_PRESENCE: &str = "the signature of the token key does not say that a user touched \
                                the token; a key made with `no-touch-required` is not accepted, \
                                so use another key";

/// Something that signs bytes with a private key that Stemma does not hold.
pub trait Signer {
    /// Signs `message` in the SSHSIG form, for the namespace [`NAMESPACE`] and with SHA-512.
    ///
    /// # Errors
    ///
    /// [`SignError`] if the key is not available, the process fails, or the answer is not a
    /// signature that [`Signature::from_armored`] accepts. A signer should also refuse a
    /// signature of a token key without a touch ([`SignError::NoUserPresence`]); [`verify`]
    /// refuses it in any case.
    fn sign(&self, message: &[u8]) -> Result<Signature, SignError>;

    /// The public key that [`sign`](Self::sign) signs with. A payload that names its key, such
    /// as a statement (ADR-025), asks for it before it is signed.
    ///
    /// The default signs [`KEY_PROBE`] and reads the key from the signature, so a signer needs
    /// no second way to its key. The probe does not begin with the header of a proof, so its
    /// signature proves nothing. A signer that knows its key without signing overrides this.
    ///
    /// # Errors
    ///
    /// The error of [`sign`](Self::sign).
    fn public_key(&self) -> Result<PublicKey, SignError> {
        self.sign(KEY_PROBE)
            .map(|signature| signature.signing_key())
    }
}

/// The bytes that the default of [`Signer::public_key`] signs to learn the key. They are no
/// signed bytes of a proof: those begin with the line `stemma-proof`.
pub const KEY_PROBE: &[u8] = b"stemma-key-probe\n";

/// Signs a payload with a [`Signer`]: the header of the signed bytes (type and [`FORMAT_VERSION`])
/// comes first.
///
/// # Errors
///
/// The error of the signer.
pub fn sign(
    signer: &dyn Signer,
    kind: PayloadKind,
    payload: &[u8],
) -> Result<Signature, SignError> {
    signer.sign(&signed_bytes(kind, FORMAT_VERSION, payload))
}

/// Checks that `signature` is a signature of `key` over the payload of the given type and
/// version.
///
/// The type and the version are what the caller expects, usually read from the record that holds
/// the payload. A signature made for another type or version, another payload, another key, or
/// another namespace does not verify. The key that the signature names is no source of trust: it
/// must be `key`, and a signature that names another key is refused.
///
/// A signature of a token key must carry the flag "user present", for every type of payload
/// (ADR-020). The flag "user verified" (a PIN) and the counter are not asked for.
///
/// # Errors
///
/// [`VerifyError::UnsupportedVersion`] if `version` is not [`FORMAT_VERSION`],
/// [`VerifyError::WrongKey`] if the signature names another key than `key`,
/// [`VerifyError::Invalid`] if the signature does not match the type, the version, and the
/// payload, and [`VerifyError::NoUserPresence`] if it does, but is one of a token key that nobody
/// touched the token for.
pub fn verify(
    key: &PublicKey,
    kind: PayloadKind,
    version: u32,
    payload: &[u8],
    signature: &Signature,
) -> Result<(), VerifyError> {
    if version != FORMAT_VERSION {
        return Err(VerifyError::UnsupportedVersion { version });
    }
    if signature.0.public_key() != key.0.key_data() {
        return Err(VerifyError::WrongKey);
    }
    key.0
        .verify(
            NAMESPACE,
            &signed_bytes(kind, version, payload),
            &signature.0,
        )
        .map_err(|_| VerifyError::Invalid)?;
    // After the check of the signature, which covers the flags.
    if signature.lacks_user_presence() {
        return Err(VerifyError::NoUserPresence);
    }
    Ok(())
}

/// The length in bytes of the nonce that [`prove_possession`] signs.
pub const POSSESSION_NONCE_LEN: usize = 32;

/// Proves that `signer` holds the private part of `key`: it signs a fresh random nonce as a
/// payload of the kind [`PayloadKind::ServerStart`], and the signature is checked against `key`
/// (ADR-036, decision 8).
///
/// A public key alone, such as a `.pub` file copied from the register, cannot pass: the signer
/// fails, or it signs with another key. The signature is dropped after the check. It is not
/// stored and proves nothing about a repository, and the nonce makes every probe a new one.
///
/// # Errors
///
/// [`PossessionError`] if the random source gives no nonce, the signer fails, or the signature
/// does not verify for `key`.
pub fn prove_possession(signer: &dyn Signer, key: &PublicKey) -> Result<(), PossessionError> {
    let mut nonce = [0u8; POSSESSION_NONCE_LEN];
    getrandom::fill(&mut nonce)
        .map_err(|error| PossessionError::Random(io::Error::other(error)))?;
    prove_possession_of_nonce(signer, key, &nonce)
}

/// [`prove_possession`] with a given nonce.
fn prove_possession_of_nonce(
    signer: &dyn Signer,
    key: &PublicKey,
    nonce: &[u8],
) -> Result<(), PossessionError> {
    let payload = possession_payload(nonce);
    let signature =
        sign(signer, PayloadKind::ServerStart, &payload).map_err(PossessionError::Sign)?;
    verify(
        key,
        PayloadKind::ServerStart,
        FORMAT_VERSION,
        &payload,
        &signature,
    )
    .map_err(PossessionError::Verify)
}

/// The payload of a [`PayloadKind::ServerStart`]: the nonce in lowercase hexadecimal and a
/// newline.
fn possession_payload(nonce: &[u8]) -> Vec<u8> {
    let mut text = String::with_capacity(nonce.len() * 2 + 1);
    for byte in nonce {
        text.push_str(&format!("{byte:02x}"));
    }
    text.push('\n');
    text.into_bytes()
}

/// The error of [`prove_possession`].
#[derive(Debug)]
#[non_exhaustive]
pub enum PossessionError {
    /// The random source of the operating system gives no nonce.
    Random(io::Error),
    /// The signer cannot sign, for example because only the public key is there.
    Sign(SignError),
    /// The signature does not verify for the key, for example because the signer holds another
    /// key.
    Verify(VerifyError),
}

impl fmt::Display for PossessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Random(error) => write!(f, "the operating system gives no random nonce: {error}"),
            Self::Sign(error) => write!(f, "the key cannot sign: {error}"),
            Self::Verify(error) => write!(f, "the signature does not prove the key: {error}"),
        }
    }
}

impl Error for PossessionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Random(error) => Some(error),
            Self::Sign(error) => Some(error),
            Self::Verify(error) => Some(error),
        }
    }
}

/// The implementation of [`Signer`] that calls `ssh-keygen -Y sign`.
///
/// The key file can be the private key or, when `ssh-agent` holds the key (found through
/// `SSH_AUTH_SOCK`), the public key. A private key with a passphrase needs a terminal, where
/// `ssh-keygen` asks for it, and blocks the caller until it is answered. Without a terminal
/// the signing fails with [`SignError::Failed`]; a key in `ssh-agent` avoids the question.
///
/// A token key waits for a touch. The request of `ssh-keygen` goes to its standard error, which
/// is captured for the error, and for a key in `ssh-agent` it makes none, so the signer asks for
/// the touch itself on the standard error of the process. It knows a token key by the public key
/// file. Without such a file it asks for nothing, and the token waits without a message; a file
/// that is there and holds no key that [`PublicKey`] accepts is named on the standard error. For
/// an anchor the request says that a push before it has happened already, because giving up at
/// that touch does not take the push back. A signature without a touch is refused with
/// [`SignError::NoUserPresence`], so the caller never gets one.
#[derive(Debug, Clone)]
pub struct SshKeygen {
    program: PathBuf,
    key_file: PathBuf,
    /// Whether `ssh-keygen` may ask for a passphrase ([`SshKeygen::without_prompt`]).
    prompt: bool,
}

impl SshKeygen {
    /// A signer that runs `ssh-keygen` from the search path with the key in `key_file`.
    pub fn new(key_file: impl Into<PathBuf>) -> Self {
        Self {
            program: PathBuf::from("ssh-keygen"),
            key_file: key_file.into(),
            prompt: true,
        }
    }

    /// The same, with another program, such as an `ssh-keygen` at a known path.
    pub fn with_program(program: impl Into<PathBuf>, key_file: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            key_file: key_file.into(),
            prompt: true,
        }
    }

    /// The same signer, but `ssh-keygen` never asks for a passphrase, not even on a terminal
    /// that the process still holds: it is told to ask the program `false` instead
    /// (`SSH_ASKPASS_REQUIRE=force`), so a key with a passphrase that the `ssh-agent` does not
    /// hold fails at once with [`SignError::Failed`]. A key without a passphrase and a key in the
    /// `ssh-agent` sign as before. For a process that no person watches, such as a server of the
    /// agent interface, which would otherwise block on a question that nobody sees.
    #[must_use]
    pub fn without_prompt(mut self) -> Self {
        self.prompt = false;
        self
    }

    /// The file of the key.
    pub fn key_file(&self) -> &Path {
        &self.key_file
    }
}

/// What [`SshKeygen`] finds where the public key file should be.
enum PublicKeyFile {
    Key(PublicKey),
    /// There is no such file.
    Missing,
    /// The file cannot be read, or holds no key that [`PublicKey`] accepts.
    Unusable {
        path: PathBuf,
        reason: String,
    },
}

impl SshKeygen {
    /// The public key of the file `<key file>.pub` next to a private key, or of the key file
    /// itself if its name ends in `.pub`.
    fn public_key_file(&self) -> PublicKeyFile {
        let mut beside = self.key_file.clone().into_os_string();
        beside.push(".pub");
        let is_public = self.key_file.extension().is_some_and(|ext| ext == "pub");
        let candidates = [
            Some(PathBuf::from(beside)),
            is_public.then(|| self.key_file.clone()),
        ];
        let mut unusable = None;
        for path in candidates.into_iter().flatten() {
            let reason = match std::fs::read_to_string(&path) {
                Ok(text) => match PublicKey::from_openssh(text.trim_end()) {
                    Ok(key) => return PublicKeyFile::Key(key),
                    Err(error) => error.to_string(),
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => error.to_string(),
            };
            unusable.get_or_insert(PublicKeyFile::Unusable { path, reason });
        }
        unusable.unwrap_or(PublicKeyFile::Missing)
    }

    /// The line that asks for the touch before `message` is signed. `None` for a key in a file,
    /// and where no file says which key it is.
    fn touch_request(file: &PublicKeyFile, message: &[u8]) -> Option<String> {
        let anchor = signed_bytes(PayloadKind::Anchor, FORMAT_VERSION, b"");
        let (what, happened) = if message.starts_with(&anchor) {
            (
                "sign the anchor of the log",
                " A push or merge before the anchor has happened already.",
            )
        } else {
            ("sign", "")
        };
        match file {
            PublicKeyFile::Key(key) if key.is_token_key() => Some(format!(
                "Touch the hardware token to {what} with the key {}.{happened}",
                key.fingerprint()
            )),
            PublicKeyFile::Unusable { path, reason } => Some(format!(
                "stemma: warning: cannot use the public key file {}: {reason}. If the key lies \
                 on a hardware token, touch it now to {what}.{happened}",
                path.display()
            )),
            PublicKeyFile::Key(_) | PublicKeyFile::Missing => None,
        }
    }
}

impl Signer for SshKeygen {
    /// The key of the file `<key file>.pub` next to a private key, or of the key file itself if
    /// its name ends in `.pub`, read without a call of `ssh-keygen`, so that a key with a
    /// passphrase asks once and not twice. A private key file is never read here. Where no such
    /// file holds a public key, the key is read from a signature of the probe. A `.pub` file
    /// that belongs to another key is found when the signature is checked against the key.
    fn public_key(&self) -> Result<PublicKey, SignError> {
        if let PublicKeyFile::Key(key) = self.public_key_file() {
            return Ok(key);
        }
        self.sign(KEY_PROBE)
            .map(|signature| signature.signing_key())
    }

    fn sign(&self, message: &[u8]) -> Result<Signature, SignError> {
        let file = self.public_key_file();
        if let Some(request) = Self::touch_request(&file, message) {
            // Not `eprintln!`, which panics if the standard error is closed.
            let _ = writeln!(io::stderr(), "{request}");
        }
        let mut command = Command::new(&self.program);
        if !self.prompt {
            command
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("SSH_ASKPASS", "false");
        }
        let mut child = command
            .args(["-Y", "sign", "-n", NAMESPACE, "-f"])
            .arg(&self.key_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| SignError::Spawn {
                program: self.program.clone(),
                source,
            })?;
        let mut stdin = child
            .stdin
            .take()
            .expect("the standard input was set to piped above");
        // This relies on `ssh-keygen -Y sign` reading all of its standard input before it writes,
        // so that a write here cannot block on a full output pipe. If it ends early, for example
        // because the key file is missing, the write fails with a broken pipe; the exit status
        // and the standard error below say why, and they are reported first.
        let written = stdin.write_all(message);
        drop(stdin);
        let output = child.wait_with_output().map_err(|source| SignError::Io {
            program: self.program.clone(),
            operation: "wait for",
            source,
        })?;
        if !output.status.success() {
            return Err(SignError::Failed {
                status: output.status.to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                token: matches!(&file, PublicKeyFile::Key(key) if key.is_token_key()),
            });
        }
        written.map_err(|source| SignError::Io {
            program: self.program.clone(),
            operation: "write the message to",
            source,
        })?;
        let text = String::from_utf8(output.stdout).map_err(|e| SignError::Unreadable {
            reason: format!(
                "the output of {} is no text: {}",
                self.program.display(),
                e.utf8_error()
            ),
        })?;
        let signature = Signature::from_armored(&text).map_err(|e| SignError::Unreadable {
            reason: e.to_string(),
        })?;
        if signature.lacks_user_presence() {
            return Err(SignError::NoUserPresence);
        }
        Ok(signature)
    }
}

/// The key types that a [`PublicKey`] and a [`Signature`] can have, for the messages.
const ACCEPTED_TYPES: &str = "ssh-ed25519 and sk-ssh-ed25519@openssh.com";

/// The error of reading a [`PublicKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyError {
    /// The text is no OpenSSH public key.
    Malformed {
        /// What is wrong with it.
        reason: String,
    },
    /// The key is neither an Ed25519 key nor a token key.
    NotEd25519 {
        /// The name of the type, such as `ssh-rsa`.
        algorithm: String,
    },
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { reason } => write!(
                f,
                "not an OpenSSH public key of the types {ACCEPTED_TYPES}: {reason}"
            ),
            Self::NotEd25519 { algorithm } => {
                write!(
                    f,
                    "only keys of the types {ACCEPTED_TYPES} are accepted, this one is {algorithm}"
                )
            }
        }
    }
}

impl Error for KeyError {}

/// The error of reading a [`Signature`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignatureError {
    /// The text is no SSHSIG signature.
    Malformed {
        /// What is wrong with it.
        reason: String,
    },
    /// The signature was made for another namespace.
    Namespace {
        /// The namespace that it names.
        found: String,
    },
    /// The key of the signature is neither an Ed25519 key nor a token key.
    NotEd25519 {
        /// The name of the type.
        found: String,
    },
    /// The hash algorithm of the signature is not SHA-512.
    HashAlgorithm {
        /// The name of the algorithm.
        found: String,
    },
}

impl fmt::Display for SignatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { reason } => write!(
                f,
                "not an SSHSIG signature of a key of the types {ACCEPTED_TYPES}: {reason}"
            ),
            Self::Namespace { found } => {
                write!(
                    f,
                    "signature of the namespace {found:?}, expected {NAMESPACE:?}"
                )
            }
            Self::NotEd25519 { found } => {
                write!(
                    f,
                    "only signatures of keys of the types {ACCEPTED_TYPES} are accepted, \
                     this one is {found}"
                )
            }
            Self::HashAlgorithm { found } => {
                write!(
                    f,
                    "only SHA-512 signatures are accepted, this one is {found}"
                )
            }
        }
    }
}

impl Error for SignatureError {}

/// The error of signing.
#[derive(Debug)]
#[non_exhaustive]
pub enum SignError {
    /// The program could not be started.
    Spawn {
        /// The program.
        program: PathBuf,
        /// The error of the operating system.
        source: io::Error,
    },
    /// The program ran, but writing its standard input or waiting for it failed.
    Io {
        /// The program.
        program: PathBuf,
        /// What was done, as it completes "cannot ... the program": "write the message to" or
        /// "wait for".
        operation: &'static str,
        /// The error of the operating system.
        source: io::Error,
    },
    /// The program ended with a failure, for example because the key file is missing.
    Failed {
        /// The exit status.
        status: String,
        /// What the program wrote to its standard error.
        stderr: String,
        /// Whether the public key file names a token key. The program does not say clearly that the
        /// token is not plugged in or was not touched in time, so the message names these causes.
        token: bool,
    },
    /// The program answered with something that [`Signature::from_armored`] does not accept.
    Unreadable {
        /// Why.
        reason: String,
    },
    /// The program signed with a token key, but the signature does not say that a user touched
    /// the token, so [`verify`] would refuse it.
    NoUserPresence,
}

impl SignError {
    /// The error of the operating system, if there is one.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            Self::Failed { .. } | Self::Unreadable { .. } | Self::NoUserPresence => None,
        }
    }
}

impl fmt::Display for SignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { program, source } => {
                write!(f, "cannot run {}: {source}", program.display())
            }
            Self::Io {
                program,
                operation,
                source,
            } => write!(f, "cannot {operation} {}: {source}", program.display()),
            Self::Failed {
                status,
                stderr,
                token,
            } => {
                write!(f, "signing failed: {status}")?;
                if !stderr.is_empty() {
                    write!(f, ": {stderr}")?;
                }
                if *token {
                    f.write_str(
                        " (a hardware token that is not plugged in or not touched in time can \
                         be the cause)",
                    )?;
                }
                Ok(())
            }
            Self::Unreadable { reason } => {
                write!(f, "the signer did not return a usable signature: {reason}")
            }
            Self::NoUserPresence => f.write_str(NO_USER_PRESENCE),
        }
    }
}

// The messages of `Spawn` and `Io` print their cause, so the source is the cause of the cause, which an
// `io::Error` of the operating system does not have.
impl Error for SignError {}

/// The error of [`verify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VerifyError {
    /// The version of the payload is not one that this program knows.
    UnsupportedVersion {
        /// The version.
        version: u32,
    },
    /// The signature names another key than the one that was asked for.
    WrongKey,
    /// The signature does not match the key, the type, the version, and the payload.
    Invalid,
    /// The signature matches, but it is one of a token key without the flag "user present".
    NoUserPresence,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion { version } => write!(
                f,
                "payload format version {version} is not supported (expected {FORMAT_VERSION})"
            ),
            Self::WrongKey => f.write_str("the signature was made by another key"),
            Self::Invalid => {
                f.write_str("the signature does not match the key, the type, and the payload")
            }
            Self::NoUserPresence => f.write_str(NO_USER_PRESENCE),
        }
    }
}

impl Error for VerifyError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::record::tests::Seeded;
    use crate::testutil::TokenSigner;
    use ssh_key::private::Ed25519Keypair;
    use ssh_key::PrivateKey;

    /// A signature of an RSA key for the namespace `stemma-proof`, made with SHA-512 by
    /// `ssh-keygen`, for a key that was generated for this test only.
    const RSA_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAJcAAAAHc3NoLXJzYQAAAAMBAAEAAACBAJcF3Tk/HnATjScgg+VrGn\n\
w4UW1BRTELw5I71dzRAzgeYI6fQtaGEG7a8yD8YkqyircrjE2ufufnQiaxWH7Gx3bhHGUL\n\
sZKqU3mEo0/Xkm/0z7EEI6qNUXtnYuH0tITYEBblOZflbn/ebntZqWNlceoVRxE6QEhg1c\n\
YmgN3nnflLAAAADHN0ZW1tYS1wcm9vZgAAAAAAAAAGc2hhNTEyAAAAlAAAAAxyc2Etc2hh\n\
Mi01MTIAAACALpUDjEPyba1iSP6Ik1lliwqvUfWrvzic3MZPddMWyPFpkB9MreKoKdrX3L\n\
hNl5Y6D/vYCCljXYO2T97eDo07UyYzv4MdMiECaV7t1NN7T2/2q1fFDB8V5YgdXOYSQx2s\n\
AVIRoZlxo88ExLG0/iVqNKMORmBJ7dsKhnfS9dIz37M=\n\
-----END SSH SIGNATURE-----";

    // Two token keys and their signatures over the payload `SK_PAYLOAD` of a sponsorship, made by
    // `ssh-keygen` of OpenSSH 10.6p2 with the software authenticator `sk-dummy` of its test suite
    // (docs/research/stemma-286-sk-ed25519.md), not by a hardware token. The second key was made
    // with `no-touch-required`.
    const SK_PAYLOAD: &[u8] = b"agent bot\nrole member\nsponsor human daniel\n";
    const SK_TOUCH_KEY: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFzQ4F3nDGEzWE81scjx+VjB5eWMyuGaVqPpNsKrpSMnAAAABHNzaDo=";
    const SK_TOUCH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAEoAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgXNDgXe\n\
cMYTNYTzWxyPH5WMHl5YzK4ZpWo+k2wqulIycAAAAEc3NoOgAAAAxzdGVtbWEtcHJvb2YA\n\
AAAAAAAABnNoYTUxMgAAAGcAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAABAko\n\
DpU+PPw87N745KUFZOdnIilB+DgApRcGgIcIDYbpHbDpK+4WZRc9Ci3QI/Lknd2riGlDlI\n\
Gfwa3typ+rE0BQESNFZ4\n\
-----END SSH SIGNATURE-----";
    const SK_NO_TOUCH_KEY: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFm09YGZYtVgeW/T3vTXpKAbUH+xJ4DComHFmDyIvwd3AAAABHNzaDo=";
    const SK_NO_TOUCH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAEoAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgWbT1gZ\n\
li1WB5b9Pe9NekoBtQf7EngMKiYcWYPIi/B3cAAAAEc3NoOgAAAAxzdGVtbWEtcHJvb2YA\n\
AAAAAAAABnNoYTUxMgAAAGcAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAABAFb\n\
xB83riD5IKRIfLc89stDLGwmT7uTREAoPjaANGLY+/UvHVFjrY8VhHf3UckuTO3bmsZwA0\n\
HjYR2GkD+vrFCAASNFZ4\n\
-----END SSH SIGNATURE-----";
    /// A key of the type `ecdsa-sk` and a signature of it, made in the same way.
    const SK_ECDSA_KEY: &str = "sk-ecdsa-sha2-nistp256@openssh.com AAAAInNrLWVjZHNhLXNoYTItbmlzdHAyNTZAb3BlbnNzaC5jb20AAAAIbmlzdHAyNTYAAABBBDKbElpbut2y95FmnHq3pQtZyVV+6apMt3QjTfiQu8Pei0ZYa2y5kQrVPmkIpHpqN7dEWVfoLbA5VrwY7kVkfq8AAAAEc3NoOg==";
    const SK_ECDSA_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAH8AAAAic2stZWNkc2Etc2hhMi1uaXN0cDI1NkBvcGVuc3NoLmNvbQ\n\
AAAAhuaXN0cDI1NgAAAEEEMpsSWlu63bL3kWacerelC1nJVX7pqky3dCNN+JC7w96LRlhr\n\
bLmRCtU+aQikemo3t0RZV+gtsDlWvBjuRWR+rwAAAARzc2g6AAAADHN0ZW1tYS1wcm9vZg\n\
AAAAAAAAAGc2hhNTEyAAAAeAAAACJzay1lY2RzYS1zaGEyLW5pc3RwMjU2QG9wZW5zc2gu\n\
Y29tAAAASQAAACB7uU1W3aik5MVtDhidgnDIyEawH7mypOMHOhWurpWbbAAAACEArUGXUQ\n\
iATyaxXO+H4BmNFQfjjehbaguMDRjaLnjqi+oBEjRWeA==\n\
-----END SSH SIGNATURE-----";

    /// A `Signer` that signs in process with a key from a fixed seed, so tests need no key file
    /// and no `ssh-keygen`. It also records the messages it was asked to sign.
    struct FakeSigner {
        key: PrivateKey,
        seen: std::cell::RefCell<Vec<Vec<u8>>>,
    }

    impl FakeSigner {
        fn new(seed: u8) -> Self {
            let pair = Ed25519Keypair::from_seed(&[seed; 32]);
            Self {
                key: PrivateKey::from(pair),
                seen: Default::default(),
            }
        }

        fn public_key(&self) -> PublicKey {
            PublicKey::from_openssh(&self.key.public_key().to_openssh().unwrap()).unwrap()
        }
    }

    impl Signer for FakeSigner {
        fn sign(&self, message: &[u8]) -> Result<Signature, SignError> {
            self.seen.borrow_mut().push(message.to_vec());
            let sig = self
                .key
                .sign(NAMESPACE, HashAlg::Sha512, message)
                .expect("the fake key signs");
            Ok(Signature(sig))
        }
    }

    /// A signer that fails, for the error path of [`sign`].
    struct Broken;

    impl Signer for Broken {
        fn sign(&self, _message: &[u8]) -> Result<Signature, SignError> {
            Err(SignError::Unreadable {
                reason: "broken".into(),
            })
        }
    }

    #[test]
    fn possession_is_proven_by_the_holder_of_the_key_only() {
        let signer = FakeSigner::new(1);
        prove_possession(&signer, &signer.public_key()).unwrap();
        // The probe is a payload of its own kind, with a fresh nonce each time.
        prove_possession(&signer, &signer.public_key()).unwrap();
        let seen = signer.seen.borrow();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].starts_with(&signed_bytes(PayloadKind::ServerStart, FORMAT_VERSION, b"")));
        assert_ne!(seen[0], seen[1]);
        drop(seen);
        // Another key does not prove this one.
        let error = prove_possession(&FakeSigner::new(2), &signer.public_key()).unwrap_err();
        assert!(
            matches!(error, PossessionError::Verify(VerifyError::WrongKey)),
            "{error}"
        );
        // A signer that cannot sign proves nothing.
        let error = prove_possession(&Broken, &signer.public_key()).unwrap_err();
        assert!(matches!(error, PossessionError::Sign(_)), "{error}");
        assert!(error.to_string().contains("cannot sign"), "{error}");
    }

    #[test]
    fn a_probe_of_the_start_verifies_as_no_other_kind() {
        let signer = FakeSigner::new(1);
        let payload = possession_payload(&[7; POSSESSION_NONCE_LEN]);
        assert_eq!(payload.len(), POSSESSION_NONCE_LEN * 2 + 1);
        let sig = sign(&signer, PayloadKind::ServerStart, &payload).unwrap();
        for kind in KINDS {
            let verified = verify(&signer.public_key(), kind, FORMAT_VERSION, &payload, &sig);
            assert_eq!(
                verified.is_ok(),
                kind == PayloadKind::ServerStart,
                "{}",
                kind.name()
            );
        }
        prove_possession_of_nonce(&signer, &signer.public_key(), &[7; POSSESSION_NONCE_LEN])
            .unwrap();
    }

    #[test]
    fn a_signature_verifies_for_its_key_type_version_and_payload() {
        let signer = FakeSigner::new(1);
        let sig = sign(&signer, PayloadKind::Approval, b"commit abc").unwrap();
        assert_eq!(
            verify(
                &signer.public_key(),
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"commit abc",
                &sig
            ),
            Ok(())
        );
    }

    #[test]
    fn the_signer_gets_the_header_and_the_payload() {
        let signer = FakeSigner::new(1);
        sign(&signer, PayloadKind::LogEntry, b"entry").unwrap();
        assert_eq!(
            signer.seen.borrow()[0],
            b"stemma-proof\nlog-entry\n1\nentry".to_vec()
        );
    }

    #[test]
    fn a_wrong_type_fails() {
        let signer = FakeSigner::new(1);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        assert_eq!(
            verify(
                &signer.public_key(),
                PayloadKind::LogEntry,
                FORMAT_VERSION,
                b"p",
                &sig
            ),
            Err(VerifyError::Invalid)
        );
    }

    #[test]
    fn a_wrong_version_fails() {
        let signer = FakeSigner::new(1);
        // A signature over the bytes of a version 2, as a later program would make it.
        let sig = signer
            .sign(&signed_bytes(PayloadKind::Approval, 2, b"p"))
            .unwrap();
        // This program refuses the version before it looks at the signature ...
        assert_eq!(
            verify(&signer.public_key(), PayloadKind::Approval, 2, b"p", &sig),
            Err(VerifyError::UnsupportedVersion { version: 2 })
        );
        // ... and a signature of version 2 does not pass as version 1.
        assert_eq!(
            verify(
                &signer.public_key(),
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"p",
                &sig
            ),
            Err(VerifyError::Invalid)
        );
    }

    #[test]
    fn a_wrong_payload_fails() {
        let signer = FakeSigner::new(1);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        assert_eq!(
            verify(
                &signer.public_key(),
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"q",
                &sig
            ),
            Err(VerifyError::Invalid)
        );
    }

    #[test]
    fn a_payload_cannot_pose_as_a_header() {
        // A payload that continues the header of a log entry so that the bytes read like an
        // approval with the payload `x`: the bytes of the header differ already.
        let signer = FakeSigner::new(1);
        let forged = b"approval\n1\nx";
        let sig = sign(&signer, PayloadKind::LogEntry, forged).unwrap();
        assert_eq!(
            verify(
                &signer.public_key(),
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"x",
                &sig
            ),
            Err(VerifyError::Invalid)
        );
        // The digits of a version cannot move into the payload either.
        assert_ne!(
            signed_bytes(PayloadKind::Approval, 1, b"0\nx"),
            signed_bytes(PayloadKind::Approval, 10, b"x")
        );
    }

    #[test]
    fn empty_binary_and_multiline_payloads_round_trip() {
        let signer = FakeSigner::new(1);
        for payload in [&b""[..], b"line 1\nline 2\n", &[0, 255, 10, 13, 0]] {
            let sig = sign(&signer, PayloadKind::LogEntry, payload).unwrap();
            let armored = Signature::from_armored(&sig.to_armored()).unwrap();
            assert_eq!(
                verify(
                    &signer.public_key(),
                    PayloadKind::LogEntry,
                    FORMAT_VERSION,
                    payload,
                    &armored
                ),
                Ok(())
            );
        }
    }

    #[test]
    fn a_signature_that_names_another_key_is_refused_as_wrong_key() {
        let signer = FakeSigner::new(1);
        let other = FakeSigner::new(2);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        assert_eq!(
            verify(
                &other.public_key(),
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"p",
                &sig
            ),
            Err(VerifyError::WrongKey)
        );
    }

    #[test]
    fn a_tampered_signature_never_verifies() {
        let signer = FakeSigner::new(1);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        let armored = sig.to_armored();
        let lines: Vec<&str> = armored.lines().collect();
        // Flip one character in each line of the body, one at a time.
        for index in 1..lines.len() - 1 {
            let mut changed: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
            let flipped = if changed[index].starts_with('A') {
                'B'
            } else {
                'A'
            };
            changed[index].replace_range(0..1, &flipped.to_string());
            let text = changed.join("\n");
            if let Ok(parsed) = Signature::from_armored(&text) {
                assert_ne!(
                    verify(
                        &signer.public_key(),
                        PayloadKind::Approval,
                        FORMAT_VERSION,
                        b"p",
                        &parsed
                    ),
                    Ok(()),
                    "line {index} changed"
                );
            }
        }
    }

    #[test]
    fn a_truncated_or_broken_armor_is_malformed() {
        let signer = FakeSigner::new(1);
        let armored = sign(&signer, PayloadKind::Approval, b"p")
            .unwrap()
            .to_armored();
        let lines: Vec<&str> = armored.lines().collect();
        let cut_body = format!("{}\n{}\n{}", lines[0], lines[1], lines[lines.len() - 1]);
        let no_end = lines[..lines.len() - 1].join("\n");
        let no_begin = lines[1..].join("\n");
        for text in [cut_body.as_str(), no_end.as_str(), no_begin.as_str(), ""] {
            assert!(
                matches!(
                    Signature::from_armored(text),
                    Err(SignatureError::Malformed { .. })
                ),
                "{text:?}"
            );
        }
    }

    #[test]
    fn crlf_line_endings_and_surrounding_whitespace_are_accepted() {
        let signer = FakeSigner::new(1);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        let text = format!("\n  {}  \n", sig.to_armored().replace('\n', "\r\n"));
        assert_eq!(Signature::from_armored(&text).unwrap(), sig);
    }

    #[test]
    fn the_armored_form_round_trips() {
        let signer = FakeSigner::new(3);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        let armored = sig.to_armored();
        assert!(armored.starts_with("-----BEGIN SSH SIGNATURE-----\n"));
        let back = Signature::from_armored(&armored).unwrap();
        assert_eq!(back, sig);
        assert_eq!(back.signing_key(), signer.public_key());
        assert_eq!(
            verify(
                &signer.public_key(),
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"p",
                &back
            ),
            Ok(())
        );
    }

    #[test]
    fn a_signature_of_another_namespace_is_refused_when_read() {
        let signer = FakeSigner::new(1);
        let sig = signer.key.sign("file", HashAlg::Sha512, b"p").unwrap();
        let armored = sig.to_pem(LineEnding::LF).unwrap();
        assert_eq!(
            Signature::from_armored(&armored),
            Err(SignatureError::Namespace {
                found: "file".into()
            })
        );
    }

    #[test]
    fn a_signature_with_sha256_is_refused_when_read() {
        let signer = FakeSigner::new(1);
        let sig = signer.key.sign(NAMESPACE, HashAlg::Sha256, b"p").unwrap();
        let armored = sig.to_pem(LineEnding::LF).unwrap();
        assert!(matches!(
            Signature::from_armored(&armored),
            Err(SignatureError::HashAlgorithm { .. })
        ));
    }

    #[test]
    fn garbage_is_no_signature() {
        assert!(matches!(
            Signature::from_armored("not a signature"),
            Err(SignatureError::Malformed { .. })
        ));
    }

    #[test]
    fn a_public_key_round_trips_and_garbage_is_refused() {
        let signer = FakeSigner::new(4);
        let key = signer.public_key();
        assert_eq!(PublicKey::from_openssh(&key.to_openssh()).unwrap(), key);
        assert_eq!(
            PublicKey::from_openssh(&format!("{}\n", key.to_openssh())).unwrap(),
            key
        );
        // The comment of a line is no part of the key.
        assert_eq!(
            PublicKey::from_openssh(&format!("{} agent@example", key.to_openssh())).unwrap(),
            key
        );
        assert!(matches!(
            PublicKey::from_openssh("nonsense"),
            Err(KeyError::Malformed { .. })
        ));
    }

    #[test]
    fn a_key_of_another_type_is_refused() {
        // Public keys of other types, generated for this test only.
        let rsa = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQCXBd05Px5wE40nIIPlaxp8OFFtQUUxC8OSO9Xc0QM4HmCOn0LWhhBu2vMg/GJKsoq3K4xNrn7n50ImsVh+xsd24RxlC7GSqlN5hKNP15Jv9M+xBCOqjVF7Z2Lh9LSE2BAW5TmX5W5/3m57WaljZXHqFUcROkBIYNXGJoDd5535Sw==";
        let ecdsa = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBOAXOcAhbzonDxZR8B4VHRhL3Nv4E20e4drPrBu7hru1IO/lXzYPQVL19ePLMu1Wnmqqy8ohyDl+q8dxuTQBLGk=";
        let error = PublicKey::from_openssh(rsa).unwrap_err();
        assert_eq!(
            error,
            KeyError::NotEd25519 {
                algorithm: "ssh-rsa".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "only keys of the types ssh-ed25519 and sk-ssh-ed25519@openssh.com are accepted, \
             this one is ssh-rsa"
        );
        // A type that the crate is not built to read is refused as well, as a malformed key.
        assert!(PublicKey::from_openssh(ecdsa).is_err());
    }

    #[test]
    fn a_signature_of_a_key_of_another_type_is_refused_when_read() {
        // A signature of an RSA key for the namespace `stemma-proof`, made with SHA-512.
        let armored = RSA_SIGNATURE;
        let error = Signature::from_armored(armored).unwrap_err();
        assert!(
            matches!(error, SignatureError::NotEd25519 { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn the_error_of_the_signer_comes_back() {
        assert!(matches!(
            sign(&Broken, PayloadKind::Approval, b"p"),
            Err(SignError::Unreadable { .. })
        ));
    }

    #[test]
    fn the_messages_are_complete() {
        assert_eq!(
            VerifyError::UnsupportedVersion { version: 9 }.to_string(),
            "payload format version 9 is not supported (expected 1)"
        );
        let missing = SshKeygen::with_program("/nonexistent/ssh-keygen", "key")
            .sign(b"m")
            .unwrap_err();
        assert!(missing.to_string().contains("/nonexistent/ssh-keygen"));
        assert!(missing.io_error().is_some());
    }

    /// `ssh-keygen` is on the path of every machine that uses Stemma with signatures, but a test
    /// must not fail on a machine without it.
    fn ssh_keygen_available() -> bool {
        let available = Command::new("ssh-keygen")
            .arg("-?")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok();
        if !available {
            // A skipped test must not look like a passed one.
            assert!(
                std::env::var_os("STEMMA_REQUIRE_SSH_KEYGEN").is_none(),
                "STEMMA_REQUIRE_SSH_KEYGEN is set, but `ssh-keygen` is not on the path"
            );
            eprintln!("SKIPPED: `ssh-keygen` is not on the path");
        }
        available
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stemma-sshsig-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ssh_keygen_signs_and_the_signature_verifies_in_process() {
        if !ssh_keygen_available() {
            return;
        }
        let dir = scratch_dir("roundtrip");
        let key_file = dir.join("key");
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", ""])
            .arg("-f")
            .arg(&key_file)
            .status()
            .unwrap();
        assert!(status.success());
        let public =
            PublicKey::from_openssh(&std::fs::read_to_string(dir.join("key.pub")).unwrap())
                .unwrap();

        let signer = SshKeygen::new(&key_file);
        let sig = sign(&signer, PayloadKind::Approval, b"commit abc\n").unwrap();
        assert_eq!(sig.signing_key(), public);
        assert_eq!(
            verify(
                &public,
                PayloadKind::Approval,
                FORMAT_VERSION,
                b"commit abc\n",
                &sig
            ),
            Ok(())
        );
        assert_eq!(
            verify(
                &public,
                PayloadKind::LogEntry,
                FORMAT_VERSION,
                b"commit abc\n",
                &sig
            ),
            Err(VerifyError::Invalid)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_keygen_names_its_public_key_from_the_pub_file_or_from_a_signature_of_the_probe() {
        if !ssh_keygen_available() {
            return;
        }
        let dir = scratch_dir("public-key");
        let key_file = dir.join("key");
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", ""])
            .arg("-f")
            .arg(&key_file)
            .status()
            .unwrap();
        assert!(status.success());
        let pub_file = dir.join("key.pub");
        let public = PublicKey::from_openssh(&std::fs::read_to_string(&pub_file).unwrap()).unwrap();
        // The file beside the private key, and the public key file itself.
        assert_eq!(SshKeygen::new(&key_file).public_key().unwrap(), public);
        assert_eq!(SshKeygen::new(&pub_file).public_key().unwrap(), public);
        // Without the file the key is read from a signature of the probe, which is no proof.
        let hidden = dir.join("hidden");
        std::fs::rename(&pub_file, &hidden).unwrap();
        assert_eq!(SshKeygen::new(&key_file).public_key().unwrap(), public);
        assert!(!KEY_PROBE.starts_with(MAGIC.as_bytes()));
        // A file that holds no key is passed over, and a signer without a key fails.
        std::fs::write(&pub_file, "not a key\n").unwrap();
        assert_eq!(SshKeygen::new(&key_file).public_key().unwrap(), public);
        assert!(SshKeygen::new(dir.join("absent")).public_key().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_keygen_without_prompt_fails_for_a_key_with_a_passphrase_and_signs_with_another() {
        if !ssh_keygen_available() {
            return;
        }
        let dir = scratch_dir("without-prompt");
        for (name, passphrase) in [("locked", "secret"), ("open", "")] {
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
                .arg(dir.join(name))
                .status()
                .unwrap();
            assert!(status.success());
        }
        // A fresh key, which no ssh-agent of the user holds: without a prompt it fails at once,
        // also when the test runs on a terminal, where `SshKeygen::new` would ask and wait.
        let err = SshKeygen::new(dir.join("locked"))
            .without_prompt()
            .sign(b"m")
            .unwrap_err();
        match &err {
            SignError::Failed { stderr, .. } => assert!(stderr.contains("passphrase"), "{err}"),
            other => panic!("{other:?}"),
        }
        let signer = SshKeygen::new(dir.join("open")).without_prompt();
        prove_possession(&signer, &signer.public_key().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_keygen_with_a_missing_key_fails_with_its_message() {
        if !ssh_keygen_available() {
            return;
        }
        let dir = scratch_dir("missing");
        let err = SshKeygen::new(dir.join("absent")).sign(b"m").unwrap_err();
        match &err {
            SignError::Failed { stderr, .. } => assert!(!stderr.is_empty(), "{err}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A program that stands in for `ssh-keygen`: a shell script with the given body.
    #[cfg(unix)]
    fn fake_program(name: &str, body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir(name);
        let path = dir.join("fake-ssh-keygen");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path)
    }

    #[cfg(unix)]
    fn sign_with_fake(name: &str, body: &str, message: &[u8]) -> SignError {
        let (dir, path) = fake_program(name, body);
        let error = SshKeygen::with_program(&path, "key")
            .sign(message)
            .unwrap_err();
        let _ = std::fs::remove_dir_all(&dir);
        error
    }

    #[cfg(unix)]
    #[test]
    fn a_program_without_output_gives_no_signature() {
        let error = sign_with_fake("empty", "cat > /dev/null", b"m");
        assert!(matches!(error, SignError::Unreadable { .. }), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_with_output_that_is_no_text_gives_no_signature() {
        let error = sign_with_fake("binary", "cat > /dev/null; printf '\\377\\376'", b"m");
        assert!(error.to_string().contains("is no text"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_answers_with_a_signature_of_the_wrong_key_type_gives_none() {
        let body = format!("cat > /dev/null; cat <<'EOF'\n{RSA_SIGNATURE}\nEOF");
        let error = sign_with_fake("rsa", &body, b"m");
        assert!(matches!(error, SignError::Unreadable { .. }), "{error:?}");
        assert!(error.to_string().contains("ssh-ed25519"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_fails_without_a_message_is_reported_with_its_status() {
        let error = sign_with_fake("silent-failure", "cat > /dev/null; exit 3", b"m");
        assert_eq!(error.to_string(), "signing failed: exit status: 3");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_does_not_read_its_input_is_an_io_error() {
        // More than a pipe holds, so that the write has to fail when the program is gone.
        let message = vec![b'x'; 4 * 1024 * 1024];
        let error = sign_with_fake("no-read", "exit 0", &message);
        assert!(matches!(error, SignError::Io { .. }), "{error:?}");
        assert!(
            error.to_string().starts_with("cannot write the message to"),
            "{error}"
        );
        assert!(error.io_error().is_some());
    }

    #[test]
    fn a_fingerprint_is_the_sha256_form_of_openssh_and_nothing_else() {
        // `ssh-keygen -lf` shows this fingerprint for this key.
        let key = PublicKey::from_openssh(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBukB1t3yeP7Ps3hXNr1Ih88EDc+Yj97Dh73Y2awr3E3",
        )
        .unwrap();
        assert_eq!(
            key.fingerprint().to_string(),
            "SHA256:bypXheKaWn8wIPoKqXYeKJ+WUQ/jJEr8dX87zwFmXtc"
        );
        let fingerprint = key.fingerprint();
        let text = fingerprint.to_string();
        assert!(
            text.starts_with("SHA256:") && !text.ends_with('='),
            "{text}"
        );
        assert_eq!(text.len(), "SHA256:".len() + 43);
        assert_eq!(text.parse::<KeyFingerprint>(), Ok(fingerprint));
        let other = Seeded::new(9).public();
        assert_ne!(other.fingerprint(), fingerprint);
        for bad in [
            String::new(),
            text.to_lowercase(),
            format!("{text}="),
            format!(" {text}"),
            text.replacen("SHA256:", "SHA512:", 1),
            text.replacen("SHA256:", "", 1),
            "MD5:00:11".to_owned(),
        ] {
            let error = bad.parse::<KeyFingerprint>().unwrap_err();
            assert_eq!(error, FingerprintError(bad.clone()));
            assert!(!error.to_string().is_empty());
        }
    }

    // Token keys (ADR-020, STEMMA-293).

    /// Every payload kind: the touch knows no exception (ADR-020).
    const KINDS: [PayloadKind; 30] = [
        PayloadKind::LogEntry,
        PayloadKind::Approval,
        PayloadKind::Sponsorship,
        PayloadKind::RefUpdate,
        PayloadKind::RecordEntry,
        PayloadKind::PullOpening,
        PayloadKind::PullApproval,
        PayloadKind::CheckResult,
        PayloadKind::PullClosing,
        PayloadKind::OwnerOverride,
        PayloadKind::Purge,
        PayloadKind::Visibility,
        PayloadKind::Challenge,
        PayloadKind::FormerKeys,
        PayloadKind::HeldStatement,
        PayloadKind::Anchor,
        PayloadKind::HeldAnchor,
        PayloadKind::NamespaceReservation,
        PayloadKind::NamespaceGrant,
        PayloadKind::NamespaceWithdrawal,
        PayloadKind::RepositoryRename,
        PayloadKind::NamespaceRename,
        PayloadKind::RepositoryDeletion,
        PayloadKind::RepositoryRestoration,
        PayloadKind::RepositoryFreeze,
        PayloadKind::FreezeLifting,
        PayloadKind::PrivateOnly,
        PayloadKind::NameRelease,
        PayloadKind::HeldNamespaceStatement,
        PayloadKind::ServerStart,
    ];

    /// A new kind does not compile until it stands here, and then it belongs into `KINDS` too.
    fn stands_in_kinds(kind: PayloadKind) -> bool {
        match kind {
            PayloadKind::LogEntry
            | PayloadKind::Approval
            | PayloadKind::Sponsorship
            | PayloadKind::RefUpdate
            | PayloadKind::RecordEntry
            | PayloadKind::PullOpening
            | PayloadKind::PullApproval
            | PayloadKind::CheckResult
            | PayloadKind::PullClosing
            | PayloadKind::OwnerOverride
            | PayloadKind::Purge
            | PayloadKind::Visibility
            | PayloadKind::Challenge
            | PayloadKind::FormerKeys
            | PayloadKind::HeldStatement
            | PayloadKind::Anchor
            | PayloadKind::HeldAnchor
            | PayloadKind::NamespaceReservation
            | PayloadKind::NamespaceGrant
            | PayloadKind::NamespaceWithdrawal
            | PayloadKind::RepositoryRename
            | PayloadKind::NamespaceRename
            | PayloadKind::RepositoryDeletion
            | PayloadKind::RepositoryRestoration
            | PayloadKind::RepositoryFreeze
            | PayloadKind::FreezeLifting
            | PayloadKind::PrivateOnly
            | PayloadKind::NameRelease
            | PayloadKind::HeldNamespaceStatement
            | PayloadKind::ServerStart => KINDS.contains(&kind),
        }
    }

    #[test]
    fn a_token_key_round_trips_and_is_told_from_a_key_in_a_file() {
        for text in [SK_TOUCH_KEY, SK_NO_TOUCH_KEY] {
            let key = PublicKey::from_openssh(&format!("{text} comment")).unwrap();
            assert_eq!(key.to_openssh(), text);
            assert!(key.is_token_key());
        }
        // `ssh-keygen -lf` shows this fingerprint for this key.
        assert_eq!(
            PublicKey::from_openssh(SK_TOUCH_KEY)
                .unwrap()
                .fingerprint()
                .to_string(),
            "SHA256:WAqo2GE32B7qRsMUGBeaFE3XT+VOgqjJHghek2742M0"
        );
        assert!(!FakeSigner::new(1).public_key().is_token_key());
        // The same Ed25519 key in a file and on a token are two keys.
        assert_ne!(
            TokenSigner::new(1, USER_PRESENT).public(),
            FakeSigner::new(1).public_key()
        );
    }

    #[test]
    fn a_signature_of_a_token_key_needs_the_flag_user_present_for_every_kind() {
        for kind in KINDS {
            assert!(stands_in_kinds(kind));
            // The flag alone, and together with "user verified" (a PIN).
            for flags in [0x01, 0x05] {
                let signer = TokenSigner::new(1, flags);
                let sig = sign(&signer, kind, b"p").unwrap();
                assert_eq!(
                    verify(&signer.public(), kind, FORMAT_VERSION, b"p", &sig),
                    Ok(()),
                    "{kind:?} {flags:#x}"
                );
            }
            // No flag, and every other flag without it.
            for flags in [0x00, 0x04, 0xfe] {
                let signer = TokenSigner::new(1, flags);
                let sig = sign(&signer, kind, b"p").unwrap();
                assert_eq!(
                    verify(&signer.public(), kind, FORMAT_VERSION, b"p", &sig),
                    Err(VerifyError::NoUserPresence),
                    "{kind:?} {flags:#x}"
                );
                // The signature is checked first: without it the flag is a claim.
                assert_eq!(
                    verify(&signer.public(), kind, FORMAT_VERSION, b"q", &sig),
                    Err(VerifyError::Invalid)
                );
            }
        }
    }

    #[test]
    fn a_signature_of_a_token_key_is_bound_to_the_key_the_kind_and_the_payload() {
        let signer = TokenSigner::new(1, USER_PRESENT);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        let check = |key: &PublicKey, kind, payload| verify(key, kind, 1, payload, &sig);
        assert_eq!(
            check(&signer.public(), PayloadKind::LogEntry, b"p"),
            Err(VerifyError::Invalid)
        );
        assert_eq!(
            check(&signer.public(), PayloadKind::Approval, b"q"),
            Err(VerifyError::Invalid)
        );
        let other = TokenSigner::new(2, USER_PRESENT).public();
        // The key of the same seed in a file is another key as well.
        for key in [other, FakeSigner::new(1).public_key()] {
            assert_eq!(
                check(&key, PayloadKind::Approval, b"p"),
                Err(VerifyError::WrongKey)
            );
        }
    }

    /// The signature with its inner signature replaced, as someone without the key can do it.
    fn with_inner(sig: &Signature, algorithm: Algorithm, bytes: Vec<u8>) -> Signature {
        let inner = ssh_key::Signature::new(algorithm, bytes).unwrap();
        let key = sig.0.public_key().clone();
        Signature(SshSig::new(key, NAMESPACE, HashAlg::Sha512, inner).unwrap())
    }

    #[test]
    fn a_flag_that_was_set_afterwards_does_not_verify() {
        let signer = TokenSigner::new(1, 0x00);
        let sig = sign(&signer, PayloadKind::Approval, b"p").unwrap();
        let mut bytes = sig.0.signature().as_bytes().to_vec();
        let flags = bytes.len() - 5;
        bytes[flags] = USER_PRESENT;
        let forged = with_inner(&sig, Algorithm::SkEd25519, bytes);
        assert!(!forged.lacks_user_presence());
        assert_eq!(
            verify(&signer.public(), PayloadKind::Approval, 1, b"p", &forged),
            Err(VerifyError::Invalid)
        );
    }

    #[test]
    fn a_signature_without_flags_does_not_pass_for_a_token_key() {
        // The private half of the same Ed25519 key signs as a key in a file does: there are no
        // flags, and the last bytes of the signature must not be taken for them.
        let file = FakeSigner::new(1);
        let token = TokenSigner::new(1, USER_PRESENT);
        let plain = sign(&file, PayloadKind::Approval, b"p").unwrap();
        let sig = sign(&token, PayloadKind::Approval, b"p").unwrap();
        let bytes = plain.0.signature().as_bytes().to_vec();
        let forged = with_inner(&sig, Algorithm::Ed25519, bytes);
        assert_eq!(
            verify(&token.public(), PayloadKind::Approval, 1, b"p", &forged),
            Err(VerifyError::Invalid)
        );
    }

    #[test]
    fn the_signatures_of_openssh_with_a_token_key_are_judged_by_the_flag() {
        let check = |key: &str, signature: &str| {
            verify(
                &PublicKey::from_openssh(key).unwrap(),
                PayloadKind::Sponsorship,
                FORMAT_VERSION,
                SK_PAYLOAD,
                &Signature::from_armored(signature).unwrap(),
            )
        };
        assert_eq!(check(SK_TOUCH_KEY, SK_TOUCH_SIGNATURE), Ok(()));
        // The key was made with `no-touch-required`: the key reads, its signature is refused.
        let error = check(SK_NO_TOUCH_KEY, SK_NO_TOUCH_SIGNATURE).unwrap_err();
        assert_eq!(error, VerifyError::NoUserPresence);
        assert!(error.to_string().contains("no-touch-required"), "{error}");
    }

    #[test]
    fn a_token_key_of_another_type_is_refused() {
        // `ssh-key` is built without this type, so the key is malformed for it; the message names
        // the types that are accepted all the same.
        let key = PublicKey::from_openssh(SK_ECDSA_KEY).unwrap_err();
        assert!(matches!(key, KeyError::Malformed { .. }), "{key:?}");
        assert!(key.to_string().contains(ACCEPTED_TYPES), "{key}");
        let signature = Signature::from_armored(SK_ECDSA_SIGNATURE).unwrap_err();
        assert!(
            matches!(signature, SignatureError::Malformed { .. }),
            "{signature:?}"
        );
        assert!(
            signature.to_string().contains(ACCEPTED_TYPES),
            "{signature}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_signer_takes_a_signature_with_a_touch_and_refuses_one_without() {
        let body = |signature| format!("cat > /dev/null; cat <<'EOF'\n{signature}\nEOF");
        let (dir, path) = fake_program("token-touch", &body(SK_TOUCH_SIGNATURE));
        let signature = SshKeygen::with_program(&path, dir.join("key"))
            .sign(b"m")
            .unwrap();
        assert!(signature.signing_key().is_token_key());
        let _ = std::fs::remove_dir_all(&dir);
        let error = sign_with_fake("token-no-touch", &body(SK_NO_TOUCH_SIGNATURE), b"m");
        assert!(matches!(error, SignError::NoUserPresence), "{error:?}");
        assert!(error.to_string().contains("no-touch-required"), "{error}");
        assert!(error.io_error().is_none());
    }

    /// `ssh-keygen` does not say that nobody touched the token in time, so the message does, for
    /// a token key only.
    #[cfg(unix)]
    #[test]
    fn a_failure_with_a_token_key_names_the_token_as_a_possible_cause() {
        let (dir, path) = fake_program(
            "token-failure",
            "cat > /dev/null; echo 'invalid format' >&2; exit 255",
        );
        let failure = |key: &PublicKey| {
            std::fs::write(dir.join("key.pub"), format!("{key}\n")).unwrap();
            SshKeygen::with_program(&path, dir.join("key"))
                .sign(b"m")
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            failure(&TokenSigner::new(7, 1).public()),
            "signing failed: exit status: 255: invalid format (a hardware token that is not \
             plugged in or not touched in time can be the cause)"
        );
        assert_eq!(
            failure(&Seeded::new(1).public()),
            "signing failed: exit status: 255: invalid format"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_request_for_the_touch_follows_the_public_key_file_and_the_payload() {
        let dir = scratch_dir("touch-request");
        let signer = SshKeygen::new(dir.join("key"));
        let request = |message: &[u8]| SshKeygen::touch_request(&signer.public_key_file(), message);
        // Without the file nobody knows the type of the key.
        assert_eq!(request(b"m"), None);
        let file = dir.join("key.pub");
        std::fs::write(&file, Seeded::new(1).public().to_string()).unwrap();
        assert_eq!(request(b"m"), None);
        // A file that is there and is of no use is said, and does not pass for a missing one.
        std::fs::write(&file, "not a key\n").unwrap();
        let warned = request(b"m").unwrap();
        assert!(
            warned.contains("cannot use the public key file") && warned.contains("touch it now"),
            "{warned}"
        );
        let anchor = signed_bytes(PayloadKind::Anchor, FORMAT_VERSION, b"m");
        let warned = request(&anchor).unwrap();
        assert!(warned.contains("has happened already"), "{warned}");
        let token = TokenSigner::new(7, 1).public();
        std::fs::write(&file, token.to_string()).unwrap();
        let key = token.fingerprint();
        assert_eq!(
            request(&signed_bytes(PayloadKind::RefUpdate, FORMAT_VERSION, b"m")).unwrap(),
            format!("Touch the hardware token to sign with the key {key}.")
        );
        // The anchor is signed after the hub accepted a push: giving up here undoes nothing.
        assert_eq!(
            request(&anchor).unwrap(),
            format!(
                "Touch the hardware token to sign the anchor of the log with the key {key}. A \
                 push or merge before the anchor has happened already."
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
