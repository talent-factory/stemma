# Architecture Decision Records

## Status

The line `**Status:**` of an ADR holds exactly one value of this set:

- **Proposed**: the decision is written down and waits for the author.
- **Accepted**: the author has decided, and the decision has nothing to build or is not fully
  built yet.
- **Implemented**: everything the ADR decides is built in this repository. Open items that the
  ADR lists as questions for later do not change this, and neither does what the ADR hands over
  to the private project stemma-hub.
- **Superseded by ADR-nnn**: a later ADR replaces the decision.
- **Rejected**: the author has decided against the proposal.

The history of the decision (who decided it when, the issues `STEMMA-n` that built it) follows in
a paragraph below the status line and is kept.

An accepted ADR is not changed in content. Its history, the parts marked "as built", and its open
items may grow, and an open item may be settled by a decision that the ADR left open. A changed
decision is a new ADR with the line `**Supersedes:** ADR-nnn`, and the old ADR gets the status
`Superseded by ADR-nnn`. A new ADR that changes only a part of an older one names it with the
line `**Amends:** ADR-nnn`; the older ADR keeps its status and notes the amendment in its
history. The rule holds from STEMMA-458 on: earlier phases added decisions to accepted ADRs in
place, and those additions stay where they are. The table below shows the same status as the
ADR itself.

## Decisions

| ADR | Title | Status |
|---|---|---|
| [ADR-001](ADR-001-hash-function.md) | Hash function and hash agility | Implemented |
| [ADR-002](ADR-002-actors.md) | Actor model and authorization hook | Implemented |
| [ADR-003](ADR-003-permissions.md) | Location of permissions | Implemented |
| [ADR-004](ADR-004-branch-ownership-review.md) | Branch ownership, review, and risk levels | Accepted |
| [ADR-005](ADR-005-object-encoding-names.md) | Object encoding, names, and identity characters | Implemented |
| [ADR-006](ADR-006-trunk-based-development.md) | Trunk-based development | Accepted |
| [ADR-007](ADR-007-object-storage.md) | Object storage | Implemented |
| [ADR-008](ADR-008-references.md) | References: branches, tags, and HEAD | Implemented |
| [ADR-009](ADR-009-repository-layout.md) | Repository layout and `init` | Accepted |
| [ADR-010](ADR-010-working-copy.md) | The working copy is a commit | Implemented |
| [ADR-011](ADR-011-operation-log.md) | The operation log | Accepted |
| [ADR-012](ADR-012-exclusion-file.md) | The exclusion file `.stemmaignore` | Implemented |
| [ADR-013](ADR-013-restore.md) | Restoring the state before an entry | Implemented |
| [ADR-014](ADR-014-purge.md) | Removing a secret from the history and the operation log | Implemented |
| [ADR-015](ADR-015-relation-to-scion.md) | Relation to Scion | Accepted |
| [ADR-016](ADR-016-tui-library.md) | The library of the terminal interface of `diff --tui` | Implemented |
| [ADR-017](ADR-017-derived-data.md) | Derived data | Implemented |
| [ADR-018](ADR-018-machine-readable-output.md) | The machine-readable contract of the command output | Implemented |
| [ADR-019](ADR-019-merge-gate-without-global-lock.md) | The merge gate without a global lock | Accepted |
| [ADR-020](ADR-020-ssh-key-crate.md) | The `ssh-key` crate for SSHSIG signatures | Implemented |
| [ADR-021](ADR-021-tui-syntax-highlighting.md) | Syntax highlighting and themes of `diff --tui` | Implemented |
| [ADR-022](ADR-022-remotes-and-the-split-with-stemma-hub.md) | Remotes and the split between stemma and stemma-hub | Implemented |
| [ADR-023](ADR-023-transfer-protocol.md) | The transfer protocol | Accepted |
| [ADR-024](ADR-024-authentication-towards-a-hub.md) | Authentication towards a hub | Implemented |
| [ADR-025](ADR-025-ref-updates-statements-and-acceptance.md) | Ref updates, signed statements, and the acceptance on a hub | Accepted |
| [ADR-026](ADR-026-hub-key-and-anchors.md) | The key of a hub and the anchors | Implemented |
| [ADR-027](ADR-027-namespaces.md) | Namespaces | Accepted |
| [ADR-028](ADR-028-http-client-ureq-rustls.md) | `ureq` with rustls for the HTTP client | Implemented |
| [ADR-029](ADR-029-zstd-stream-compression.md) | `zstd` for the compression of the object stream | Implemented |
| [ADR-030](ADR-030-requests-above-the-repository.md) | Requests above the repository | Implemented |
| [ADR-031](ADR-031-preview-of-the-verdict-about-main.md) | A preview of the verdict about `main` | Implemented |
| [ADR-032](ADR-032-sub-keys-of-derived-data.md) | Sub-keys of derived data | Implemented |
| [ADR-033](ADR-033-generation-numbers-for-the-merge-base.md) | Generation numbers for the merge base | Implemented |
| [ADR-034](ADR-034-the-api-layer-and-where-it-runs.md) | The API layer and where it runs | Accepted |
| [ADR-035](ADR-035-mcp-tools-and-how-the-server-is-shipped.md) | The tools of the MCP server and how it is shipped | Accepted |
| [ADR-036](ADR-036-authentication-of-agents-at-the-api.md) | Authentication of agents at the API | Accepted |
| [ADR-037](ADR-037-the-call-log.md) | The call log | Accepted |
| [ADR-038](ADR-038-the-limit-per-actor.md) | The limit per actor | Accepted |
| [ADR-039](ADR-039-parallel-agents-and-their-conflicts.md) | Parallel agents and their conflicts | Accepted |
| [ADR-040](ADR-040-agents-without-a-clone.md) | Agents without a clone | Accepted |

The decisions about the internals of the hub are the HUB-ADRs in `adr/` of the separate project
stemma-hub; that repository is private.
