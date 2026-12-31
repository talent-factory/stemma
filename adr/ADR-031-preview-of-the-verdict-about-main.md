# ADR-031: A preview of the verdict about `main`

**Status:** Implemented

**Amends:** ADR-025

Decided by the author in STEMMA-436 (decision B): a public preview of the verdict of the gate
that writes nothing, for readers without a clone (STEMMA-427). Built in STEMMA-452 (see "As
built").

## Context

The verdict about `main` is one function of `stemma-core` (`Repository::judge_main`, ADR-025,
"The gate on a hub as built"). The local gate calls it in a clone, and the accepting operation
calls it on a hub for a move of `main`. It is crate-internal, and it writes: the tree merge of the
head onto the tip `T` stores its blobs and trees in the object store, which on a hub is the bare
store of the repository. So nobody can ask the verdict without a write, and only the accepting
operation can ask it at all, at the moment a merge commit `M` arrives.

Two readers need it earlier. A reader without a clone, a person in a browser or a tool, wants to
know whether a pull request would land now and, if not, why. An agent without a clone builds `M`
itself and signs an ordinary ref update (ADR-015, the direction for phase 6): it needs the tree
that `M` must have before it builds `M`. ADR-025 holds that the hub merges nothing and creates no
commit; a preview must keep that.

## Decision

1. **A public preview.** `Repository::preview_main` answers for the pull request of an opening
   what the gate on a hub would decide now: the tree that `M` must have (`MainPreview::Merge`),
   that `main` holds the change already (`Landed`), or the refusal with its reason (`Refused`,
   with a `GateRefusal`). Each answer names the tip `T` it judged against.
2. **The verdict of the gate, not a second one.** The preview and the accepting operation call
   the same verdict on a hub (`verdict_on_hub`) with the same inputs: `T` with its register and
   its policy, the policy of the namespace (ADR-027), the held statements and the merges of the
   record in the order of the hub, the heads of the branches, and the time of the hub. The reasons
   of a refusal are those of a refused move, without the three about `M` itself (`parents`,
   `not-the-merge`, `unusable`), as there is no `M` yet.
3. **Nothing is written.** The preview appends no record entry and no held statement, moves no
   reference, and stores no object. The tree merge writes into a store that reads the files of the
   repository and keeps what it is given in memory (an overlay of the object store), which is
   dropped with the answer. The preview takes no lock.
4. **The preview is no approval.** It is an answer about the state that the preview read, not a
   promise. Between the preview and the move, another change can land, statements can arrive, a
   reservation can begin or end, and a purge can remove a commit. The gate decides at the merge,
   from the state of its own call, and the record holds only that decision. The hub signs no
   preview, and nothing that a preview answered counts as evidence.
5. **Readers only.** The caller passes whether the requester may read the repository, as for the
   reading requests of the statements and the record (ADR-025, `ReadAccess`). A requester who may
   not read gets `not-readable`, the same answer for every pull request.

This amends ADR-025: the verdict on a hub is no longer called only by the accepting operation.
The rule of ADR-025 that the hub merges nothing and creates no commit stays; the preview writes
less than the gate, which stores the blobs and trees of the merge.

## As built

Built in STEMMA-452 in `stemma-core`:

- `Repository::preview_main(pull, PreviewContext, ReadAccess) -> Result<MainPreview,
  PreviewError>`. The context carries the ID of the repository, the destinations of the record
  and of the held statements, which are only read, the time of the hub, and the namespace
  (`PreviewContext::new`, `with_namespace`). `PreviewError::NotReadable` answers the requester
  (`answer`); `PreviewError::Hub` carries the `AcceptError` of a failure of the hub: the
  repository has a working copy, or its references, record, statements, the register of `T`, the
  policy of `T`, or the store cannot be read.
- The verdict on a hub is split off the gate on a hub (`verdict_on_hub`); the gate judges `M`
  against its answer. The order of the refusals of a move of `main` is unchanged.
- The held statements are read before the record and checked against its last entry after it,
  because the record only grows: a statement that was held lies before that entry, as the
  accepting operation finds it under its lock.
- The references must agree with the record, as the accepting operation demands before it
  judges. `T` and the heads of the branches are where the record leaves them. A name of the last
  entry may still stand where that entry found it: an update in flight, or one that stopped and
  that the next accepting call completes, counts as made, as it will be when the gate judges. A
  reference that stands anywhere else, a `main` that is gone among them, is damage of the hub
  (`AcceptError::Diverged` in `PreviewError::Hub`) and no refusal. An update that is accepted
  between the read of the record and the read of the references leaves a reference ahead of the
  record that was read, so the preview reads both again, three times in all, before a
  disagreement counts as damage.
- After a purge, whether a statement names a removed commit is judged by what the references
  reach (ADR-025, "The purge on a hub as built"). That walk reads the references as they stand,
  also where the last entry has not moved them yet; the gate walks them after it completed the
  entry. The two can differ only in that moment, and only after a purge.
- `FsObjectStore::overlay` is the store of decision 3. The preview reaches the verdict through a
  copy of the repository with that store (`Repository::without_writes`). A batch of objects
  (ADR-007) on it would write files, and so would a removal; both are ruled out by an assertion.
  The verdict writes through the trait `ObjectStore` only.
- Without a commit on `main` the hub holds no pull request, and the preview answers `Refused` with
  the reason `no-pull` and no tip.

The tests compare the preview with the answer of the gate to the same state, for an accepted
merge and for refusals of several kinds, and show that the files of the repository, the record, and
the statements are unchanged after a preview whose merge stores new trees.

## Consequences

- A reader without a clone sees the verdict and its reasons as the gate would give them, and an
  agent learns the tree of `M` before it builds `M`.
- A preview costs a verdict: STEMMA-323 measured the verdict with the test for a fast-forward at
  20 ms on 17 commits and at 438 ms on 1503 commits (ADR-025). It holds no lock, so it never
  holds back a ref update, but a caller that answers previews for others has to bound how often
  it computes them.
- The blobs and trees of the merge stay in memory until the answer is given; a large merge needs
  that much memory once per preview.

## Open items

- [ ] The request that asks a hub for a preview and the form of its answer on the wire (ADR-023).
      The core decides the answer; the request is decided with the slice that serves it.
      ADR-040 (accepted on 2026-12-30) decides the request, `POST <repo>/api/preview`, whose
      answer `merge` brings the objects of the merge tree; its wire form comes with the slice
      that builds it.
- [ ] Whether the preview should also say if the register and the policy of the merge tree can be
      used, which the gate checks on `M` (`unusable`). They lie in the tree, so it could.
