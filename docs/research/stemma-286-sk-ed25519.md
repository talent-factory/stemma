# The key type `sk-ssh-ed25519@openssh.com` with `ssh-key` 0.7.0 and `ssh-keygen -Y sign`

Research note for STEMMA-286, extended for STEMMA-377.
ADR-020 ("A key on a hardware token") decided that the register
accepts keys of the type `sk-ssh-ed25519@openssh.com` and that the verifier of the core demands
the flag "user present" on every signature of such a key. That decision rested on a reading of the
source of `ssh-key` 0.6.7; nothing was run. This note records what was run on 2026-12-10
(and, with a real token, on 2026-12-15) against `ssh-key` 0.7.0, and what is still not
verified. It decides nothing.

## Result in short

- `ssh-key` 0.7.0 verifies an SSHSIG signature of an `sk-ssh-ed25519@openssh.com` key in process,
  with the features that `stemma-core` already enables (`alloc`, `ed25519`). No new feature, no
  new crate, and no change to `deny.toml`.
- The flags and the counter are readable: they are the last five bytes of the inner signature
  (one byte of flags, a 32-bit counter in big-endian order), and they are part of the signed data.
  A signature whose flag "user present" or counter is changed does not verify.
- **`ssh-key` does not check the flag "user present".** A signature with the flags `0x00`
  verifies. The check that ADR-020 demands must be written in `stemma-core`.
- **`ssh-keygen -Y verify` does not check the flag either**, and `no-touch-required` is not an
  option of an `allowed_signers` file. It is no reference for this check.
- A key made with `no-touch-required` cannot be told apart by its public key: the `.pub` line
  and the fingerprint have the same form. The flag sits in the private key file, which Stemma
  never reads. With `sk-dummy`, its signatures carry the flags `0x00`.
- `ssh-keygen -Y sign`, called with the arguments of `SshKeygen::sign` and with standard input
  and output piped as there, signs with keys of this type, with and without `no-touch-required`.
  Standard error was passed through in the run, not captured. By `ssh-keygen.c`, the request to
  touch the token goes to standard error, which `SshKeygen::sign` captures; the human would not
  see it while the token waits. The `Signer` itself would still refuse the result today, because
  `Signature::from_armored` accepts Ed25519 only.
- The `ssh-keygen` of macOS (`/usr/bin`, OpenSSH 10.5p1 with LibreSSL) has no built-in FIDO
  support; it needs `SSH_SK_PROVIDER` or the OpenSSH of Homebrew. The provider that macOS ships
  (`/usr/lib/ssh-keychain.dylib`) does not make keys of this type.
- **Not verified on 2026-12-10: a real hardware token.** The YubiKey was not at hand, and all
  signatures of that run were made by `sk-dummy`, the software authenticator of the OpenSSH test
  suite. The run with a real token followed on 2026-12-15; see "Run with a real YubiKey".

## Setup

- macOS on `aarch64-apple-darwin`, `rustc` and `cargo` 1.100.0.
- `ssh-key` 0.7.0 (`=0.7.0`), `default-features = false`, features `alloc` and `ed25519`, the
  version and the features of `stemma-core` (ADR-020).
- OpenSSH 10.6p2 of Homebrew (`/opt/homebrew/bin/ssh-keygen`, OpenSSL 4.1.1, `libfido2`
  1.17.0). The `ssh-keygen` of macOS, OpenSSH 10.5p1, was tried first.
- `sk-dummy.so` built from `regress/misc/sk-dummy/` of the source tarball of OpenSSH 10.6p2, the
  tarball that Homebrew fetches for the formula (checksum checked by Homebrew). It is passed with
  `SSH_SK_PROVIDER`.
- A scratch crate `sk-probe` outside the repository, with three modes:
  - `selftest` builds an sk signature from a fixed seed in the way a token does (the hash of the
    application, the flags, the counter, the hash of the SSHSIG data) with flags `0x01` and
    `0x00`, and checks it.
  - `sign` starts `ssh-keygen` with the arguments of `SshKeygen::sign`
    (`-Y sign -n stemma-proof -f <key>`), writes the message to a piped standard input and reads
    the armored signature from standard output. Unlike `SshKeygen::sign`, it passes standard
    error through, so that the prompt of `ssh-keygen` stays visible.
  - `inspect` reads a public key and a signature, prints the algorithm, the application, the
    namespace, the hash, the flags and the counter, and checks five cases: the valid signature,
    another namespace, another message, the flag "user present" flipped, and the counter changed.

No key was written to the repository. The keys lived in a `mktemp` directory that the script
removed at its end; they are non-resident, so nothing stays on an authenticator. The scripts and
`sk-probe` lived in a scratch directory of the session and were not kept; the commands below and
the description of the three modes are enough to rebuild them.

## Commands

A script ran these commands with `SSH_SK_PROVIDER` set to `sk-dummy.so` and
`KG=/opt/homebrew/bin/ssh-keygen`:

```sh
"$KG" -q -t ed25519-sk -N "" -C sk-probe-touch -f "$W/touch"
"$KG" -q -t ed25519-sk -O no-touch-required -N "" -C sk-probe-notouch -f "$W/notouch"
sk-probe sign "$KG" "$W/$k" "$W/msg" "$W/$k.sig"          # for k in touch notouch
sk-probe inspect "$W/$k.pub" "$W/msg" "$W/$k.sig" stemma-proof
printf 'probe %s\n' "$(cat "$W/$k.pub")" > "$W/allowed"
"$KG" -Y verify -f "$W/allowed" -I probe -n stemma-proof -s "$W/$k.sig" < "$W/msg"
printf 'probe no-touch-required %s\n' "$(cat "$W/$k.pub")" > "$W/allowed"
"$KG" -Y verify -f "$W/allowed" -I probe -n stemma-proof -s "$W/$k.sig" < "$W/msg"
"$KG" -lf "$W/$k.pub"
```

For a real token the same commands run without `SSH_SK_PROVIDER`; the OpenSSH of Homebrew then
uses its built-in support through `libfido2`.

## Results

| Key | `ssh-keygen -Y sign` | Flags | Counter | `ssh-key` 0.7.0 | `-Y verify` | with option |
|---|---|---|---|---|---|---|
| default (touch) | exit 0, prompt | `0x01` | `0x12345678` | 5 of 5 cases | good | refused |
| `no-touch-required` | exit 0, no prompt | `0x00` | `0x12345678` | 5 of 5 cases | good | refused |

"5 of 5 cases" means: the valid signature verifies, and another namespace, another message, a
flipped flag "user present", and a changed counter are refused. "Prompt" means that
`ssh-keygen` printed `Confirm user presence for key ...`, because the flags of the private key
ask for presence; `sk-dummy` signs without waiting. The column "with option" is the
`allowed_signers` line with `no-touch-required`; `ssh-keygen` refuses the line itself
(`bad options: unknown key option`), not the signature. The counter is a constant of `sk-dummy`;
a token counts up.

Besides the script:

- `sk-probe selftest`: both synthetic signatures, flags `0x01` and `0x00`, pass the five cases
  after a round trip through the armored form.
- The test vector `regress/unittests/sshsig/testdata/ed25519_sk.sig` of OpenSSH 10.6p2 (namespace
  `unittest`, made by `sk-dummy` according to `mktestdata.sh`) passes the five cases, flags
  `0x01`, counter `0x12345678`.
- The `ssh-keygen` of macOS: `ssh-keygen -t ed25519-sk` ends with
  `No FIDO SecurityKeyProvider specified` and `Key enrollment failed: invalid format`.
- With the OpenSSH of Homebrew and no authenticator attached: `Key enrollment failed: device not
  found`.
- The provider that macOS ships, `/usr/lib/ssh-keychain.dylib` (it exports `sk_enroll` and
  `sk_sign`): `/usr/bin/ssh-keygen -t ed25519-sk -w /usr/lib/ssh-keychain.dylib` ends with
  `Key enrollment failed: requested feature not supported`. The built-in way of macOS gives no
  key of this type. Not tried, and not expected to work: a passkey of a password manager, which
  speaks WebAuthn in the browser and not to `libfido2`, and TOTP (Google Authenticator), which
  signs nothing.

## Source references

Read in the local registry of `cargo` and in the tarball of OpenSSH 10.6p2.

- `ssh-key` 0.7.0, `src/signature.rs`: `impl Verifier<Signature> for public::SkEd25519` is
  compiled with `alloc` and `ed25519`. It splits off the trailer (`SK_SIGNATURE_TRAILER_SIZE`,
  five bytes) and verifies the Ed25519 signature over `SHA-256(application) || flags || counter ||
  SHA-256(message)` (`make_sk_signed_data`). Nothing there reads the flags.
- `ssh-key` 0.7.0, `src/sshsig.rs`: `SshSig::sign_prehash` refuses a signing key of this type
  (`Algorithm::SkEd25519.unsupported_error()`). Stemma signs through `ssh-keygen`, so this does
  not matter, but a test cannot sign with such a key through the crate; it builds the signature as
  `sk-probe selftest` does.
- `ssh-key` 0.7.0 has no accessor for the flags or the counter of a signature. They are read from
  `SshSig::signature().as_bytes()`, whose last five bytes are the trailer when
  `Signature::algorithm()` is `SkEd25519`.
- OpenSSH, `sshsig.c`: the options of an `allowed_signers` line are `cert-authority`,
  `namespaces`, `valid-after` and `valid-before`. `ssh-keygen.c` prints the flags and the counter
  of a verified signature with `debug2` only.
- OpenSSH, `ssh-keygen.c`: `-O no-touch-required` at key generation clears
  `SSH_SK_USER_PRESENCE_REQD` in the flags, which `sshkey.c` writes into the private key file
  (`sshkey_serialize_private_sk`); the public key holds the application only
  (`sshkey_serialize_sk`). `ssh-key` 0.7.0 reads them as `private::SkEd25519::flags()`.
  The prompt `Confirm user presence for key` is written to standard error by `ssh-keygen.c`
  when these flags ask for presence. `regress/misc/sk-dummy/sk-dummy.c` returns
  the flags that it is asked for, so the flags `0x00` above come from the key, not from a token.

## What this means for the slice (STEMMA-293)

Observations, not decisions:

- `stemma-core` needs no change of the dependency. `PublicKey::from_openssh` and
  `Signature::from_armored` refuse every type but Ed25519 today and must admit the new type.
- The check of the flag "user present" is code of Stemma: read the trailer of the inner
  signature and refuse when bit `0x01` is not set. A test can build such signatures without a token
  in the way of `sk-probe selftest`, with flags `0x01` and `0x00`.
- `SshKeygen::sign` captures standard error. For a token key the request to touch it should reach
  the human, for example by passing standard error through or by a message of Stemma before the
  call.
- On macOS the default `ssh-keygen` cannot use a token without `SSH_SK_PROVIDER`. The error comes
  from `ssh-keygen` and would reach the caller as `SignError::Failed` (read from the code, not
  run).

## Run with a real YubiKey

Added for STEMMA-377. Run on 2026-12-15, with the key generation, `-Y sign` and `-Y verify`
commands of the section "Commands", without `SSH_SK_PROVIDER` and with standard error captured
to a file instead of passed through. The `allowed_signers` line with
`no-touch-required` was not repeated.

- Token: Yubico YubiKey (OTP+FIDO+CCID, USB), firmware 5.8.0 (`fwversion` `0x50800`), FIDO 2.1,
  no client PIN set (`fido2-token -I`).
- Software: OpenSSH 10.6p2 of Homebrew (`/opt/homebrew/bin/ssh-keygen`) with its built-in
  support through `libfido2`. The checks of the signatures ran with a scratch crate on `ssh-key`
  0.7.0 that prints the algorithm, the flags and the counter and checks the valid signature,
  another namespace and another message. The flipped flag and the changed counter were not
  repeated, because they test `ssh-key` and not the token.
- The message was piped to standard input and the signature read from standard output, as in
  `SshKeygen::sign`; standard error went to a file, as there. The `stemma` binary was not called.
- The keys were non-resident and lived in a `mktemp` directory outside the repository, so no
  credential stays on the token.

| Key | Enrolment | `ssh-keygen -Y sign` | Standard error | Flags | Counter | `ssh-key` 0.7.0 | `-Y verify` |
|---|---|---|---|---|---|---|---|
| default (touch) | touch asked | exit 0 after the touch | `Confirm user presence for key ...` | `0x01` | 11 | valid; other namespace and other message refused | good |
| `no-touch-required` | touch asked | exit 0, no touch | none besides `Signing data on standard input` | `0x00` | 10 | valid; other namespace and other message refused | good |

What this shows:

- A YubiKey signs through `ssh-keygen -Y sign` with the arguments and the pipes of the `Signer`,
  and `ssh-key` 0.7.0 verifies the result, as it did for `sk-dummy`.
- For a key that asks for presence the request to touch the token goes to standard error, which
  `SshKeygen::sign` captures. This confirms the reading of the source above; it is why Stemma
  writes its own request before it calls `ssh-keygen`.
- A key made with `no-touch-required` signs without a touch and its signature carries the flags
  `0x00`: the token honours the request. The check of the core refuses such a signature, and the
  register cannot tell the key apart by its public key.
- The counter is not a constant, as it is with `sk-dummy`: the key without a touch signed first
  (10), the key with a touch second (11). Both keys were made on the same token.
- `ssh-keygen -Y verify` accepts both signatures, so it is still no reference for the flag.

## Not verified

- A key in `ssh-agent` (the `Signer` with a `.pub` file) and the flag "user verified" (a PIN);
  the token of the run has no PIN.
- A run through the `stemma` binary (`register add-key`, a signed push) with the token. The
  automated tests still use `sk-dummy`.
- Other tokens and firmware versions.
- The Windows tree; it is not affected, because no feature changes.
