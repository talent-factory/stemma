# Architecture Decision Records

| ADR | Title | Status |
|---|---|---|
| [ADR-001](ADR-001-hash-function.md) | Hash function and hash agility | Accepted (BLAKE3), certification question open |
| [ADR-002](ADR-002-actors.md) | Actor model and authorization hook | Accepted, implemented |
| [ADR-003](ADR-003-permissions.md) | Location of permissions | Accepted for phase 4, hand-over decided for phase 5 |
| [ADR-004](ADR-004-branch-ownership-review.md) | Branch ownership, review, and risk levels | Accepted for phase 4 |
| [ADR-005](ADR-005-object-encoding-names.md) | Object encoding, names, and identity characters | Accepted, implemented |
| [ADR-006](ADR-006-trunk-based-development.md) | Trunk-based development | Accepted |
| [ADR-007](ADR-007-object-storage.md) | Object storage | Accepted, implemented |
| [ADR-008](ADR-008-references.md) | References: branches, tags, and HEAD | Accepted, implemented |
| [ADR-009](ADR-009-repository-layout.md) | Repository layout and `init` | Accepted, implemented |
| [ADR-010](ADR-010-working-copy.md) | The working copy is a commit | Accepted, implemented |
| [ADR-011](ADR-011-operation-log.md) | The operation log | Accepted, implemented |
| [ADR-012](ADR-012-exclusion-file.md) | The exclusion file `.stemmaignore` | Accepted, implemented |
| [ADR-013](ADR-013-restore.md) | Restoring the state before an entry | Accepted, implemented |
| [ADR-014](ADR-014-purge.md) | Removing a secret from the history and the operation log | Accepted, implemented |
| [ADR-015](ADR-015-relation-to-scion.md) | Relation to Scion | Accepted |
| [ADR-016](ADR-016-tui-library.md) | The library of the terminal interface of `diff --tui` | Accepted |
| [ADR-017](ADR-017-derived-data.md) | Derived data | Accepted |
| [ADR-018](ADR-018-machine-readable-output.md) | The machine-readable contract of the command output | Accepted, implemented |
| [ADR-019](ADR-019-merge-gate-without-global-lock.md) | The merge gate without a global lock | Accepted |
| [ADR-020](ADR-020-ssh-key-crate.md) | The `ssh-key` crate for SSHSIG signatures | Accepted |
| [ADR-021](ADR-021-tui-syntax-highlighting.md) | Syntax highlighting and themes of `diff --tui` | Accepted |
| [ADR-022](ADR-022-remotes-and-the-split-with-stemma-hub.md) | Remotes and the split between stemma and stemma-hub | Accepted for phase 5 |
| [ADR-023](ADR-023-transfer-protocol.md) | The transfer protocol | Accepted for phase 5 |
| [ADR-024](ADR-024-authentication-towards-a-hub.md) | Authentication towards a hub | Accepted for phase 5 |
| [ADR-025](ADR-025-ref-updates-statements-and-acceptance.md) | Ref updates, signed statements, and the acceptance on a hub | Accepted for phase 5 |
| [ADR-026](ADR-026-hub-key-and-anchors.md) | The key of a hub and the anchors | Accepted for phase 5 |
| [ADR-027](ADR-027-namespaces.md) | Namespaces | Accepted for phase 5 |
| [ADR-028](ADR-028-http-client-ureq-rustls.md) | `ureq` with rustls for the HTTP client | Accepted for phase 5 |
| [ADR-029](ADR-029-zstd-stream-compression.md) | `zstd` for the compression of the object stream | Accepted for phase 5 |
| [ADR-030](ADR-030-requests-above-the-repository.md) | Requests above the repository | Accepted for phase 5 |

The decisions about the internals of the hub are the HUB-ADRs in `adr/` of the separate project
stemma-hub; that repository is private.
