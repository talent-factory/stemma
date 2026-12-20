# ADR-020: The `ssh-key` crate for SSHSIG signatures

**Status:** Implemented

Accepted by the human maintainer on 2026-11-14 (STEMMA-234), including the
`BSD-3-Clause` exceptions. The dependency is a level 3 change (ADR-004: the level 3 row names
signatures and keys, and rule 7 names cryptography crates). The scheme itself, SSHSIG with
Ed25519, is decided in STEMMA-224 and recorded in ADR-003; the research note
`docs/research/signing-schemes.md` (STEMMA-223) collects the facts for that decision and the
crates it surveyed.
A second key type, the Ed25519 key on a hardware token, was decided for phase 5 on 2026-11-24
(STEMMA-275) and is implemented (STEMMA-293, see "A key on a hardware token"); `ssh-keygen -Y sign`, called
as the `Signer` calls it, was run by hand with a real YubiKey on 2026-12-15 (STEMMA-377); the
automated tests do not use a real token, they use `sk-dummy`.
The crate was raised from 0.6 to 0.7 on 2026-12-08 (STEMMA-337, see "Migration to 0.7"); the
change is level 3 as well.

## Context

A proof signs a log entry or an approval (ADR-003, ADR-004). The signature must be verifiable
by anyone who holds the repository, without a server, and by a tool that is already on the
machine of a developer. SSHSIG is the format of `ssh-keygen -Y sign` and `ssh-keygen -Y verify`
(`PROTOCOL.sshsig` of OpenSSH). It wraps a signature in a namespace and a hash algorithm, so a
signature made for one purpose does not verify for another.

Signing and verifying differ in what they need:

- **Signing** uses a key that the actor holds, often in an agent or on a token. Stemma never
  reads the private key. The trait `Signer` hides the process: its production implementation
  calls `ssh-keygen -Y sign`, and a test uses a fake `Signer`.
- **Verifying** will happen in `stemma-core`, in the authorizer and in the check of the log, on
  every machine, in many places per command, and in tests without a key on disk. A child process for
  each verification is slow, needs `ssh-keygen` of a recent version, needs an `allowed_signers`
  file on disk, and is absent on a plain Windows installation.

Candidates, measured on 2026-11-13 in a scratch crate against `deny.toml` (toolchain 1.99.1):

- **`ssh-key` 0.6.7** (RustCrypto), `default-features = false`, features `alloc` and `ed25519`.
  It parses and encodes OpenSSH public keys and implements `SshSig` (`PublicKey::verify`,
  `PrivateKey::sign`) for Ed25519. License `Apache-2.0 OR MIT`, MSRV 1.65. The tree has 29 crates
  (33 entries in the lockfile with the build dependencies `syn`, `quote`, and `proc-macro2`);
  the most important are `ed25519-dalek` 2.2.0, `curve25519-dalek` 4.1.3, `sha2` 0.10.9,
  `signature` 2.2.0, `ssh-encoding` 0.2.0, `zeroize`, and `subtle`. `cargo audit` reports no
  advisory (1509 advisories, 33 crates). `cargo deny check` reports no advisory and no source
  problem. It **fails the license check** on three crates, `curve25519-dalek`, `ed25519-dalek`,
  and `subtle`, which carry `BSD-3-Clause` only. The version 0.7.0 was a release candidate
  at the time (`0.7.0-rc.12`) and was not used (see "Migration to 0.7"). With these two
  features, a signature made by `ssh-keygen -Y sign` (OpenSSH 10.5, SHA-512) parses and
  verifies in process, and a wrong namespace or message fails. The crate also signs and
  verifies on its own; a key from a fixed seed (`Ed25519Keypair::from_seed`) needs no random
  number generator.
- **`ed25519-dalek` and `sha2` directly**, with the SSHSIG framing and the OpenSSH key format
  written in `stemma-core`. The tree is smaller by `ssh-key`, `ssh-encoding`, `ssh-cipher`, and
  `pem-rfc7468`, but the licenses are the same, and the project would own a binary format whose
  mistakes are mistakes of a signature check. This is the code that should be written least of all
  by the project itself.
- **`ssh-keygen -Y verify` as a child process.** No dependency, but it has the three costs above,
  and the result depends on the version of OpenSSH on the machine.
- **Another scheme** (minisign, age, GPG). Not considered: the scheme is decided in STEMMA-224.

## Decision

- **`ssh-key` 0.7 (0.6 until 2026-12-08, see "Migration to 0.7") with
  `default-features = false` and the features `alloc` and `ed25519`.** Only `stemma-core`
  depends on it in production code; `stemma-remote` uses it as a dev-dependency for its tests,
  with the same version and features. The `Signer` stays a trait of `stemma-core` and is not part
  of `ssh-key`; the implementation through `ssh-keygen -Y sign` is the only code that starts a
  process.
- **Verification in process, signing through `ssh-keygen`.** `stemma-core` never holds a private
  key. The crate is used for the public key, the signature, and the check.
- **Ed25519 and `sk-ssh-ed25519@openssh.com` only** (the second type since STEMMA-293, see "A key
  on a hardware token"). A key of another type, and a hash algorithm other than SHA-512 in the
  signature, is refused. The code does not enable `ecdsa`, `rsa`, `dsa`, `p256`, `p384`, or
  `p521`.
- **`BSD-3-Clause` is allowed for `curve25519-dalek`, `ed25519-dalek`, and `subtle` only**,
  through `[[licenses.exceptions]]` entries in `deny.toml`, as ADR-016 did for `Zlib`. The
  license is permissive and compatible with `MIT OR Apache-2.0`. It requires the copyright
  notice in a binary distribution; this is a task of the release (see the open points).
- **The version is a caret range, the lockfile is the pin.** A change of the minor version
  (such as 0.7 to 0.8) needs a new decision here, because it may change the verification code.

### Migration to 0.7

Decided on 2026-12-08 (STEMMA-337), after `ssh-key` 0.7.0 was released on crates.io on
2026-12-05. `stemma-core` and the dev-dependency of `stemma-remote` require `ssh-key` 0.7.0 with
the same features, `alloc` and `ed25519`, and apart from the version nothing of the decision
above changes.

- **The tree.** `ed25519-dalek` 3.0.0, `curve25519-dalek` 5.1.0, `sha2` 0.11.3, `signature`
  3.0.0, `ssh-encoding` 0.4.1, and `ssh-cipher` 0.4.0. New in the tree of `stemma-core` are
  `ctutils`, `cmov`, and `hybrid-array`, and the proc macro `ssh-derive` (compiled for the
  host), which brings `syn` 3 into the tree of `stemma-core`. The workspace already had `syn` 3
  through `clap_derive`, so the duplicate warning of `cargo deny` is not new.
  The lockfile grows from 199 to 220 entries; it also lists optional dependencies of features
  that are not enabled, such as `ml-dsa` and `aes`, which are not built. The highest
  `rust-version` among the new and raised crates is 1.88 (`sha2`), below the 1.89 of the
  workspace.
- **Licenses.** The new crates carry `Apache-2.0 OR MIT`. The `BSD-3-Clause` exceptions stay the
  same three crates; `cargo deny check` passes without a new entry.
- **The verification code is unchanged.** The parts of the API that Stemma uses
  (`PublicKey::from_openssh`, `SshSig`, `PublicKey::verify`, `Fingerprint`, and for the tests
  `Ed25519Keypair::from_seed`, `PrivateKey::sign`, and `SshSig::to_pem`) compile without a
  change. The tests of the refusals pass, and so does the check of a signature made by
  `ssh-keygen -Y sign` (`STEMMA_REQUIRE_SSH_KEYGEN=1`).
- **The advisory.** With `curve25519-dalek` 5.1.0 in the root `Cargo.lock`, RUSTSEC-2026-0620
  no longer applies. Its entries in `deny.toml` and `.cargo/audit.toml` are removed, and
  `.cargo/audit.toml`, which held nothing else, is deleted.

`stemma-hub` depends on `stemma-core` by a pin and carries ignore entries of its own (STEMMA-338);
a follow-up there (STEMMA-372) raises the pin and removes them.

### A key on a hardware token

Decided for phase 5 (STEMMA-275) and implemented (STEMMA-293). The change is level 3, as is the
change of the register format that names the key type.

- Beside Ed25519 the register accepts the key type `sk-ssh-ed25519@openssh.com`.
- The verifier in the core demands the flag "user present" on every signature of such a key. It
  knows no exception by type of proof: the signed challenge of a hub and the anchor need the flag
  as well (ADR-024, ADR-026). A key that needs no touch (`no-touch-required`) is refused. A PIN
  (user verification) is not demanded.
- Signing stays `ssh-keygen -Y sign` behind the trait `Signer`. A hub checks with the same
  function of the core and builds nothing of its own.
- The key type is voluntary. No rule asks for it, and the policy format gets no new field; the
  register shows every reader the type of each key of an entry (ADR-003).
- The type and the flag are what the signing side claims. Nothing in a key or a signature proves
  that a hardware token made them: a software authenticator such as `sk-dummy` sets the same flag.
  The key type protects an owner who made the key on a token; it does not prove to others that it
  was made there. An attestation is not asked for.
- A token is touched once per signature. A push of a human with a token key costs three touches
  (the challenge, the ref update, the anchor), and a fetch of a private repository costs one. Who
  pushes often does it as an agent with a file key; the human with the token approves and makes
  the acts of level 3.

Run on 2026-12-10 with `ssh-key` 0.7.0 and the software authenticator `sk-dummy` of OpenSSH
10.6p2, not with a hardware token (STEMMA-286, `docs/research/stemma-286-sk-ed25519.md`): the
features `alloc` and `ed25519` verify signatures of this key type, and `deny.toml` needs no change.
The flags and the counter are part of the signed data and are read from the last five bytes of
the signature. Neither `ssh-key` nor `ssh-keygen -Y verify` checks the flag "user present", so the
check above is code of the core. A key with `no-touch-required` looks like any other in its public
key, so the refusal above applies to its signatures, which carry the flags `0x00` (with
`sk-dummy`); the register cannot tell such a key apart. `ssh-keygen -Y sign`, with the arguments
and the piped standard input and output of the `Signer`, signs with keys of this type, with and
without `no-touch-required`; standard error was not captured in the run.

Run again on 2026-12-15 with a real YubiKey (firmware 5.8.0, no PIN) and the OpenSSH of Homebrew
(STEMMA-377, same note): `ssh-keygen -Y sign` with the arguments and pipes of the `Signer` signs
with such a key and `ssh-key` 0.7.0 verifies the result. A key that asks for presence makes the
token wait for a touch and prints the request on standard error, which `SshKeygen::sign`
captures (in the run it went to a file); this is why Stemma writes its own request first. A key made with `no-touch-required`
signs without a touch, and its signature carries the flags `0x00`, so the refusal above applies
to a real token as well. The counter is not a constant. Not verified: a PIN (user verified), a key in
`ssh-agent`, a run through the `stemma` binary, and other tokens and firmware versions.

How it is built (STEMMA-293):

- **One type for both keys.** `PublicKey` and `Signature` read both key types, so a token key stands
  wherever the key of an actor stands: in the register, a ref update, a statement, a signed
  challenge, an anchor, an account. `PublicKey::is_token_key` tells the two apart.
- **The check.** `signature::verify`, the one function through which every proof goes, reads the
  flags after the signature has verified, because the flags are part of the signed data, and
  refuses a signature without the bit `0x01` (`VerifyError::NoUserPresence`). `op verify` lets a
  signature that does not verify pass for some stubs of a purge, because the purge removed what it
  signed; a signature of a token key without the flag does not pass there either. The other flags
  and the counter are not read. The counter proves nothing without a memory of the last one, and the
  repository keeps none.
- **The signer.** `SshKeygen` refuses a signature without the flag right after `ssh-keygen`
  returned it, so no command ever gets one, and names `no-touch-required` as the likely cause.
  `ssh-keygen` writes its request for the touch to the standard error, which the signer captures,
  and for a key in `ssh-agent` it makes none (read in `ssh-keygen.c`, not run). The signer
  therefore asks on the standard error of the process itself, when the public key file beside the
  key, or the key file itself, names a token key. Where that file is there and holds no usable key,
  the signer says so and asks for the touch in case there is a token. Without such a file the token
  waits without a message, and a command that needs the key before it signs costs one touch more,
  for the signature of the probe.
- **The register** names the type as the word after `key`, and a file with a token key has version 3
  (ADR-009). `register add-key`, `register add-human`, `register add-agent`, `init --owner-key`, and
  `enforce --owner-key` take the key as they take every other, without an option. None of them can
  tell a key with `no-touch-required`; a signature without the flag is refused.
- **A signature of a token key is not deterministic**, because the counter is part of it: where the
  token counts up (the counter of `sk-dummy` is a constant), signing the same payload twice gives
  two signatures, and two statements with two hashes (ADR-025).
- **The key of a hub** (ADR-026) stays an Ed25519 key in the hands of its operator. The reader
  does not refuse a token key there, and the flag is demanded as everywhere; a hub that signs
  under a lock without a human cannot use one.
- `lease override` signs twice, a probe before the lease changes hands and the proof of the entry,
  so it costs two touches. Before the second one it says that the lease is taken over, because who
  gives up there with Ctrl-C reads no message after it. The request for the touch of an anchor says
  in the same way that a push before it has happened, and a command that submits its statement to a
  hub says before the touch of the sign-in that its entry is written. If the second touch of
  `lease override` is missing, the lease has changed hands without a proof; the command ends with
  code 3 and says how to go on.
- **Tests.** The check is tested with signatures built in process (refused: the flags `0x00`,
  `0x04`, and `0xfe`; accepted: `0x01` and `0x05`) and with keys and signatures that `ssh-keygen`
  made with `sk-dummy`, with and without `no-touch-required`. A real hardware token is not part of
  the tests; it was tried by hand (see above).

Rejected: a second key for transport only (a new attribute in the register format and a
distinction in the authorizer, and a stolen transport key reads private repositories and sends
anchors), and an anchor that travels inside the signed ref update, to save a touch (it would
reopen the decisions on the anchor and on the ref update).

## Open Points

- [x] Acceptance of this ADR by the human maintainer, on 2026-11-14.
- [ ] Notice of the third-party licenses in the distribution of a release (the clause of
      `BSD-3-Clause`). `just release-check` does not check it yet.
- [ ] Owners of `ssh-key`, `ed25519-dalek`, and `curve25519-dalek` on crates.io were not looked
      up, and the Windows tree was not built. Both belong to the level 3 review of the change
      that adds the dependency; for the migration to 0.7 this includes the new crates
      `ctutils`, `cmov`, `hybrid-array`, and `ssh-derive`.
- [x] Migration to `ssh-key` 0.7 when it is released (STEMMA-337), done on 2026-12-08 (see
      "Migration to 0.7"). Until then `deny.toml` and `.cargo/audit.toml` ignored
      RUSTSEC-2026-0620 (STEMMA-333), a bug in the AVX-512 backend of `curve25519-dalek` 4.1.3,
      fixed in 5.1.0. On 2026-11-30 only the stable release `ed25519-dalek` 3.0.0 accepted 5.x,
      and only `ssh-key` 0.7.0-rc.12 took `ed25519-dalek` 3; the only newer 4.x, 4.2.0, was
      yanked and affected as well. Version 4.1.3 compiles that backend only with a nightly
      compiler. The CI builds on stable (no `rust-toolchain.toml` pins it, so a local build takes
      the default toolchain), where x86_64 takes the simd backend (AVX2 at runtime, otherwise
      serial) and other targets the serial one. Only the fuzz job uses nightly; its targets
      verify signatures, but a fuzz harness is not shipped. A user who built Stemma with nightly
      on a CPU with AVX-512 IFMA was the remaining risk. A release candidate was not taken: the
      migration was expected to change the verification code (it did not), and a stable build
      did not compile the affected backend. The advisory says `ed25519-dalek` may be affected;
      at worst a valid signature under an attacker-chosen key is rejected, which fails closed.
- [x] The key type `sk-ssh-ed25519@openssh.com`: run the verification with `ssh-key` and try
      `ssh-keygen -Y sign` in the way the `Signer` calls it, before the slice builds the check.
      Done on 2026-12-10 with the software authenticator `sk-dummy` (STEMMA-286, see "A key on a
      hardware token"). `register add-key` and `enforce --owner-key` take such a key since
      STEMMA-293.
- [x] The same run with a real hardware token: that `ssh-keygen -Y sign`, with the arguments and
      pipes of the `Signer`, signs, asks for a touch, and gives the flags `0x00` for a key with
      `no-touch-required`. The YubiKey was not at hand on 2026-12-10; done on 2026-12-15
      (STEMMA-377), recorded in `docs/research/stemma-286-sk-ed25519.md`.
- [ ] A real token through the `stemma` binary (`register add-key`, a signed push), with a PIN
      (user verified), with a key in `ssh-agent`, and with other tokens and firmware versions.

## Consequences

- Verification works without a process, without a file on disk, and on every platform that
  builds `stemma-core`. The tests of the logic need no key on disk: they derive an Ed25519 key
  from a fixed seed in memory. Only the tests of `SshKeygen` create a key in a temporary
  directory. They are skipped with a notice when `ssh-keygen` is missing, and
  `STEMMA_REQUIRE_SSH_KEYGEN=1` turns the skip into a failure.
- The lockfile grows by about 30 crates, all of them from crates.io and all of them from the
  RustCrypto project and the dalek project (with 0.6; the migration to 0.7 adds 21 entries,
  see "Migration to 0.7"). `cargo audit` and `cargo deny` run with the change
  (`just deps`).
- A flaw in `ssh-key` or in `ed25519-dalek` is a flaw in the verification of every approval and
  of every owner override. The two defences in the code of Stemma are the domain separation
  (the namespace and the type and version of the payload are part of the signed bytes) and the
  tests of the refusals: a wrong namespace, type, version, key, and hash algorithm fail.
