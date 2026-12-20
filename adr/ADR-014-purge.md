# ADR-014: Removing a secret from the history and the operation log

**Status:** Implemented

Accepted and implemented: the plan (STEMMA-46), the stub with the `purge` entry in
the log (STEMMA-47), the purge itself with the journal, resume, abort, and format 4
(STEMMA-48), and the lock that a writer takes before its first object (STEMMA-49, agreed with
the author on 2026-10-22). The hash that a stub keeps came with the hash chain of the log
(STEMMA-41, ADR-011, agreed on 2026-10-22). The purge of `main` on a hub came with STEMMA-310
(see "A synchronized repository stays open"). How a clone purges the hub, how other clones follow,
and what a local purge does with remote references and statements was decided on 2026-12-11
(STEMMA-378, see "A purge reaches the hub first"). The rules of the hub (STEMMA-384), the fetch
that recognizes the purge (STEMMA-386), and what the local purge does with remote references,
statements, pull requests, and the bound of a retired key (STEMMA-388) are built, and so are
the commands `purge --remote` (STEMMA-389) and `purge --follow` (STEMMA-390, with the open item
of a clone without the old tip settled with the author on 2026-12-13). `purge --follow` purges
all derived blobs in one local purge since STEMMA-407 (decided by the author on 2026-12-19,
see "`purge --follow` as built"). The decisions marked
*(confirmed)* were agreed with the author on 2026-10-21 (STEMMA-26), and the author confirmed the
whole ADR on the same day, including the steps, the journal, the lock, resume, and abort. The
slices are listed at the end. The open items at the end are questions for the slices and for
later; none of them changes a decision above.

## Context

The goal of Stemma is that no state of an agent is lost (ADR-010). That must not mean that
nothing can be removed. Two things keep a secret once it is in a tracked file, for example a key
that a `config` gained after it was tracked:

- The history. A snapshot saves every tracked file, so the blob is in the tree of the working-copy
  commit and of every commit made from it.
- The operation log. It keeps every commit that an operation made unreachable (ADR-011), so
  rewriting the history alone leaves the old commits reachable through the log.

The exclusion file (ADR-012) and the confirmation of new files (ADR-010) make this rare, but not
impossible. ADR-005 chose a local log so that a secret can be removed; ADR-010 and ADR-011 leave
the removal to an operation of its own and name a stub that replaces the entries (STEMMA-26).

Facts that bound the design:

- An entry holds IDs, the actor, and the time, never file content (ADR-011). The secret is in the
  blobs and trees that the IDs reach. An entry is harmful because its commit ID makes the old
  state reachable, for example through `stemma op restore`.
- An ID is the hash of the content (ADR-005, ADR-001). Changing a tree changes the ID of its
  commit and, through the parent links, the ID of every descendant.
- Nothing is deleted today (ADR-011), and no garbage collection exists (ADR-007).
- The log is local and no hub exists (ADR-003 and ADR-004 are proposals). Roles are not built.

## Decision

- **The purge rewrites the affected commits** *(confirmed)*. The input is the ID of a blob. Every
  commit whose tree holds that blob (in any depth; for a `commit2`, any tree of its list) gets a
  new tree without the entry, and the same
  author, time, message, and change ID. Its descendants get new IDs because their parent
  changed. Branches, HEAD (when it names a commit), and the working-copy commit move to the new
  commits. The change ID stays, so a person can still follow a change across the purge.
  - A file whose blob is removed leaves the tree, so it is no longer tracked. The directory is not
    touched. If the file is still needed, the secret has to leave it, the name has to go into
    `.stemmaignore` or the file has to be tracked again, and `track` does the rest.
  - Rewriting only the blob and keeping the commits is not possible: a tree that names a missing
    blob cannot be read, and a replacement blob has another ID, so the tree would have to change
    as well.
- **The purge covers every worktree** *(confirmed; STEMMA-176)*. A repository can have linked
  worktrees (ADR-009), each with its own `HEAD` and working-copy commit. The roots of the plan
  are the `HEAD` and the working-copy commit of every worktree, the one where the purge runs and
  all others, so no object that another worktree needs is deleted, and what the rewrite
  replaces is moved there too: the working-copy commit of each worktree, and its `HEAD` when it
  names a commit. The plan names a linked worktree on its moves, and the lines of the main
  worktree stay as they were. The journal names it as well: a journal whose moves of `HEAD` and the
  working-copy commit are all those of the main worktree has the form and the header
  `stemma-purge 1` that it had before worktrees, and any other has `stemma-purge 2` with the
  worktree on each of the two lines, `main` first and then by name, so one purge has one
  encoding and a purge that an older program began can be finished. `--resume` and `--abort`
  run in any worktree. The snapshot that comes first saves the directory of the worktree where
  the purge runs. The directories of the other worktrees are not read or written: an unsaved
  file with the secret in one of them stays until its worktree takes a snapshot, which adds it to
  the working-copy commit again. The person purges, then removes the secret from the files of
  every worktree, or has `.stemmaignore` exclude it. Before STEMMA-176 the purge refused a
  repository with more than one worktree (`PurgeError::LinkedWorktrees`). A worktree whose state
  directory someone removed by hand while a purge is pending (`HEAD` gone) has nothing to
  move: `--resume` and `--abort` skip its moves, so that the purge can still be finished or
  abandoned.
- **The entries of the log that name a rewritten commit become stubs** *(confirmed)*. Every entry
  that names a rewritten commit as an old or a new value is replaced by a stub with the **same
  number**, so the numbering has no gap (ADR-011). The stub keeps the number, the time, and the
  actor, and drops the operation and every ID. A stub is not an entry that can be restored:
  `stemma op restore` refuses it and says that it was purged. All entries that name a rewritten
  commit are replaced, also those of descendants that do not hold the blob themselves, because
  their commit has the secret among its ancestors.
  Since STEMMA-256 a stub also keeps what it replaced, an approval or another entry
  (`stub <hash> approval`, entry encoding `stemma-oplog 4`, ADR-011): `op verify` checks the
  proof of the stub of any entry but an approval, whose proof signs the pull request and the
  head that the purge removes.
- **The purge writes an entry of its own** *(confirmed)*. Operation `purge`, with the actor who
  ran it, the time, the number of rewritten commits, and the **numbers of the replaced entries**
  (as ranges). The entry carries **no pointer line and no ID**: the audit must not keep what it
  removes, and the new values of the pointers are in the references anyway. The reader accepts
  an entry of this operation without a pointer (the one exception to ADR-011's "at least one";
  a later `prune` entry of a retention would be the second, ADR-011), and `stemma op restore`
  refuses it. A purge cannot be restored, which is its purpose. A stub is
  valid only if a `purge` entry lists its number. If the list does not fit into the limit of an
  entry (64 KiB, ADR-011), the purge writes as many `purge` entries as it needs. The stub and the
  pointer-less entry change the format, so they come with the entry encoding `stemma-oplog 2` and
  the format version of the repository (ADR-009, ADR-011): an older reader refuses the log
  instead of calling it corrupt.
- **Only a human may purge, and the call is authorized** *(confirmed)*. A purge removes history,
  which is level 3 of ADR-004 (a human owner). The core calls
  `authorize` for the operation `purge`, with the blob as target, like every operation that
  changes a repository (ADR-002), and **in addition refuses an actor that is an agent**,
  whatever the authorizer says: phase 1 allows everything, and an agent
  must not remove history on its own. This is a rule about the kind of actor and not a role, and
  it is an explicit exception to ADR-002, which leaves roles to the policy model. It is advisory
  until actors can be proved (ADR-002: the text of an actor proves nothing about who runs the
  command, ADR-003): an agent that names itself `human` is not stopped. A human sponsor can run
  the purge for the agent.
- **The purge deletes the objects that its rewrite replaced, and nothing else** *(confirmed)*;
  the one addition is the cache of derived data (step 8, ADR-017). The delete set is the old
  versions of the rewritten commits, their trees that changed, and the blob. An object is deleted
  only if no kept root reaches it any more (the branches, the tags, HEAD, the
  working-copy commit, and the entries that remain). A tag does not move (ADR-008), so a purge
  that would rewrite the commit of a tag is refused (`TaggedCommit`) and names every such tag,
  unless the person who runs it decided otherwise (next item). The tags are read again under the
  lock before the first object is written, so a tag that appeared after the plan, or before a
  resume, is refused as well. The message names both ways out: `--move-tags`, and the command
  that removes a tag, `stemma tag --delete <name>` (STEMMA-184). While a purge is pending the
  command is refused, so a refusal under the lock, or on a resume, needs `--abort` first.
  Everything else stays, also an object that only a replaced entry named and that holds no
  secret: it may become unreachable, but the purge does not decide that it is garbage. The purge is therefore not a general garbage collection and
  does not make ADR-007's collection necessary. The plan also scans the store for trees that name
  the blob, for the commits of such trees, and for the commits after them. One that no kept root
  reaches (the leftover of a crash before its entry) is deleted with them and not rewritten, so
  that no tree is left that names a missing blob and no commit that names a deleted parent. A
  leftover that holds no secret and follows no such commit stays. The plan follows a `commit2`
  (ADR-005) through every tree of its list, as it follows the one tree of a `commit`: each tree
  that holds the blob is replaced, and the commit is written again in the form that its sum has
  afterwards. A base and a side that the purge makes equal cancel, so a conflict can end up as
  a `commit` with the same change ID. Applying a purge (`apply_purge`) starts with a snapshot, so
  it does not run while the working-copy commit is a `commit2`: the snapshot reports the open
  conflict. The plan itself writes nothing and takes no snapshot. The plan checks at the end
  that nothing kept holds the blob or reaches the delete set, and fails if it does (STEMMA-46).
  The scratch files of `tmp/` are removed when the purge takes the lock (ADR-011); see the
  limits.
- **The person may let the purge move a tag** (STEMMA-185). A purge that would rewrite the commit
  of a tag has two ways out, and both are the decision of the human who runs it. The default is
  the refusal above: the person deletes the tag with `stemma tag --delete`, purges, and sets the
  tag again, which keeps the whole history of the name in the log (ADR-008). The option
  `--move-tags` (`TagPolicy::Move`) lets the purge do the last two steps itself: the tag stays
  under its name and points to the new version of its commit afterwards. Three reasons for an
  option and not a default: a tag is a promise that it never moves (ADR-008), so moving it must
  be asked for; a release tag is often exactly what a secret was committed under, so the person
  needs a way that does not leave a window without the tag; and the plan shows the move, as it
  shows the move of a branch, before anything is written. What follows from it:
  - A tag that points to a commit before the secret stays where it is, with or without the
    option. Only a tag on a rewritten commit moves, and it moves to the commit that
    `rewrite <old> <new>` names.
  - The plan lists the moves (`PurgePlan::tags`; the line `tag <name> <old> -> <new>`), sorted by
    name, and the other roots stay as before: the new commit is a kept root of the check at the
    end of the plan.
  - The tags move in the same step as the branches, under the lock, after the `purge` entry:
    each one is checked against its two values first (a tag at neither is `PurgeStale`, as for
    a branch), so a stop between two moves is finished by `--resume`. The journal names them
    (below), so `--resume` does not need the option again, and the check of the tags under the
    lock accepts exactly the tags that the journal moves: a tag that appeared later at a
    rewritten commit still stops the purge.
  - **What the entry records.** Only the **number** of the tags that moved: the line `tags <n>`
    of the `purge` entry, between `commits` and `stubs`, left out for 0 so that every entry
    from before keeps its encoding and its hash. It names no tag and no ID, for the reason of
    the rest of the entry: the audit must not keep what the purge removes, and an old commit ID
    would make the commit reachable for a person who reads the log. The names of the tags that
    moved are in the output of the command. No `tag` or `untag` entry is written for the move: a
    tag still never moves through an operation of its own (ADR-008), and the `purge` entry says
    that the purge moved some. `op log` shows the count and `op log --json` has the field
    `tags` (ADR-018, an added field).
  - **Format 7.** The line `tags` and the journal `stemma-purge 3` are new forms that an older
    program cannot read, so a repository moves to version 7 with its next entry or purge, as it
    did for the worktree line (ADR-009): a program that knows version 6 refuses the repository
    and does not report damage.
- **The delete set holds the views of the rewritten conflicts** (STEMMA-195). The working-copy
  view of a commit with an open conflict (ADR-010) stores the text with markers of every
  conflicted path as a blob, and that text holds the content of every side. No tree or commit
  names it, so the rewrite does not find it. The plan therefore computes the view of each
  commit it rewrites (also a leftover that the scan deletes), with a store that reads from the
  repository and records what the view would put (`conflicted::view_objects`), so the plan
  still writes nothing. The blobs of the texts join the delete set (`delete blob` in the
  journal; `PurgePlan::deleted_blobs`), and so do the trees
  that lead to them, but only those that the store holds: the view of most commits was never
  shown. An object that a tree which stays also names is kept (a stored tree, or a new tree
  that the purge writes), such as the stored view of a kept conflict commit with the same
  sides: deleting it would leave that tree dangling and make the scan of the next purge
  fail. The plan reads the blobs of every side of such a conflict, which it did not do before
  (it read headers only), so a missing side blob stops the plan (`PurgeError::View`, which
  names the commit). A view is derived data: the next `status`, `diff`, or `switch` stores it
  again from the rewritten commit. Two ways were weighed. Collecting every blob that nothing
  names, with the garbage collection of ADR-007, would delete more than the purge replaced and
  would make the collection a precondition of a purge, which this ADR avoids. Building the view
  in memory for the read-only commands would need an overlay store in every caller of the view
  (`status`, `diff`, `switch`, `restore`, `rebase`, and the rewrite), and the checkout layer
  reads the files of the view from the store. An object that the commits and the pointers that
  are kept reach stays, also if it is a text of a view: a tracked file with the same bytes is
  no longer only a view (see the limits). The journal gets the line `delete blob`; a journal
  without it reads as before.
- **A synchronized repository stays open** *(confirmed)*. A secret that was pushed (phase 5) is
  also on the hub, and a purge here does not reach it. The rule for users is that a pushed secret
  counts as compromised and has to be replaced, whatever a purge does. The hub needs a removal of
  its own, which belongs to phase 5. Its acceptance rule was decided in STEMMA-273 (ADR-025) and
  is built in STEMMA-310: `main` on a hub rewinds only for a purge, when a human owner by the
  register of the old tip presents a signed purge statement (the old tip, the new tip, a reason)
  with the ref update, and the new history carries a register that holds this owner. The owner
  submits the statement first, so the hub holds it for every reader, and the ref update names
  its hash as its evidence. The hub applies no gate, the record entry is visible to all readers,
  and a statement that lies before the entry and names a commit that the purge removed no longer
  counts. A tag that holds the old history is deleted by the rule of `untag` first or in the same
  update; a branch that holds it is not asked for and keeps the old objects on the hub, which
  ADR-025 decides to change ("The purge from a clone"). The old
  objects leave the hub with the removal of unreachable objects, whose roots are the references
  alone (ADR-007). The purge of a clone stays a local operation without a network unless the
  person names a remote (next item), and an anchor that a hub confirmed stays valid (ADR-026).
- **A purge reaches the hub first, and every clone purges itself** *(decided 2026-12-11,
  STEMMA-378; the local purge built in STEMMA-388, `purge --remote` in STEMMA-389, and
  `purge --follow` in STEMMA-390)*. The rules of
  the hub and the order of the requests are in ADR-025
  ("The purge from a clone"). What holds for the purge of a clone:
  - **The command** is `stemma purge BLOB --remote <name>` with a reason and a key. Without
    `--apply` it shows the plan. With `--apply` it purges the hub first, and only after the receipt
    does the local purge of this ADR run. A refusal of the hub moves no local branch. If the local
    part fails after the receipt, `stemma purge BLOB --apply` does it later, and no journal of its
    own is needed: the rewrite of a history without one blob has one result, so the local purge
    makes the same commits as the ones that the hub holds.
  - **Built in STEMMA-389** (`Repository::plan_remote_purge` and `Repository::purge_remote` in
    `repository/purge/remote.rs`, the options `--remote`, `--reason`, and `--key`). The plan of
    the local purge runs with the remote references of the named remote as roots that it may
    rewrite (`plan_blob_for`): the refusal of a remote reference holds for the other remotes
    only, and the rewritten commits of the named remote are the moves of the hub. They are
    written into the store before the upload and named by nothing until the receipt. An open
    pull request whose head it rewrites is named and does not refuse the plan of the remote, as
    decided above; the local purge after the receipt refuses it unless the purge voided it. ADR-025
    lists an open conflict among the refusals; the local plan has none, as it rewrites a commit
    with a conflict like any other (STEMMA-195), so no conflict ends the command. The local
    purge after the receipt is `apply_purge_with` with the same decision about tags; it plans
    again under its lock, and its failure is part of the result and not an error of the command
    (exit code 3 on the command line), as the hub holds the purge.
  - **Another clone follows by a purge of its own**, which a person starts. `fetch` recognizes the
    purge and the clone is guarded until then (ADR-025). The person runs `stemma purge BLOB
    --apply` with the blob ID from the owner, or `stemma purge --follow <name>`, which derives the
    blobs from the old and the new history. It purges only if the rewrite of the old tip without
    these blobs gives the new tip that the record entry of the purge names, or, for an earlier
    purge that a later one rewrote, the rewrite of that new tip; `main` of the hub may have moved
    on since. Otherwise the command refuses, and a new clone is the way out.
    A clone whose last fetch lies before the old tip does not hold it; for it the rewrite of the
    tip that it held must be a commit of the new history (next item). The rule that only a human
    purges holds for both. The purge statement does not name the
    blob: every reader would see the ID for good, and for a short secret it allows a guess offline.
  - **`purge --follow` as built** *(STEMMA-390; the clone without the old tip and the order of
    several purges settled with the author on 2026-12-13)*. `Repository::plan_follow` takes the
    purges that the entries `fetch` of the named remote recorded and that are not stubs yet. The
    old history is what their old tips and the old commits of the remote reference `main` reach,
    the new history what the new tip and the new commit of that reference of the last fetch that
    recorded a purge reach (an earlier new tip may be the old tip of a later purge). The derived
    blobs are those that a tree of a commit of the old history which the new history lacks names
    and that no tree of the new history names; as a purge takes only its blob out of a tree,
    these are exactly the purged blobs that the clone holds. Every tip of the old history that
    the clone holds is rewritten without them in memory (the planner of the purge, with a set of
    blobs), and the rewrite must be a commit of the new history. Where the clone holds the old
    tip and the new tip of a purge, the rewrite of the old tip must also be the rewrite of the new
    tip: for the last purge that is the new tip exactly, and for an earlier purge whose new tip a
    fetch brought before a later purge rewrote it, both lose the later blobs alike (found in the
    review of STEMMA-390). Where it does not hold the old tip, as `main` moved between its last
    fetch and the purge, the rule on the new history is all. The
    commits between that tip and the old tip did not come to the clone by a fetch of `main`, so
    its purge touches nothing that it cannot check; a commit of its own that reached `main` on
    the hub by another branch is the exception, which the command detects and warns of where it
    finds nothing to purge (open items, STEMMA-406). A mismatch is
    `FollowPurgeError::Mismatch`, which names a new clone. All recorded purges of the remote are
    followed together, also two that one fetch recorded, as the clone then holds only the old tip
    of the first. The entry `push` of `purge --remote` counts like an entry `fetch` until its
    local purge makes a stub of it.
    `Repository::apply_follow` then runs one local purge of all derived blobs
    *(decided by the author on 2026-12-19, built in STEMMA-407)*: one snapshot, one lock, one
    plan, one journal with a line `blob` for each blob (header `stemma-purge 4` for two or more,
    see step 4), and one `purge` entry. The rewrite of the blobs all at once is the same as that of
    the blobs one after another, so the new commits are those of the hub. The purge takes every blob
    or, until its entry is written, none: a purge that stops is finished for all of them by
    `stemma purge --resume` or, before its entry, undone by `stemma purge --abort`, as every purge
    is. Until its stubs are written, the entries `fetch` that recorded the purges stand, so the
    guard of STEMMA-387 keeps protecting the clone; once they are stubs, every pointer already
    names the new history, as the pointers move before the stubs, and the journal keeps every
    local writer out until `--resume` has deleted the old history. While the journal stays, a
    second call is refused by it, with and without `--apply` (`FollowPurgeError::Pending`, exit
    code 3): the dry run checks for the journal first, as a plan made past it would show neither
    the blobs that it takes nor the stubs that it wrote. If the entry of that purge is written,
    the error is `PastNoReturn` and names only `--resume`. A purge of this call that leaves its
    journal, before or after its entry, or that is finished but not flushed, names the paths at
    which the history held the blobs, with the advice to exclude them, before its error
    (`FollowPurgeError::secret_paths`). They come from the plan that the purge made under its
    lock, after its snapshot: the journal keeps no paths, so `--resume` cannot name them. Where
    the purge failed and no journal stays, no entry is a stub, and the message says that
    `--follow` may run again; a purge that is finished but not flushed counts as made (found in
    the third review of STEMMA-390). The `purge` entry names no blob, so the log keeps its form.
    Before STEMMA-407 the command ran one local purge per blob, in the order of the blob IDs. Its
    first purge that rewrote a tip of the old history made the entries `fetch` stubs and ended
    the guard for good, and a second `--follow` found nothing (`NoPurge`), so a stop halfway left
    the clone with some blobs purged and others not, unguarded, and with `stemma purge BLOB
    --apply` per remaining blob as the only way out. Rejected: keeping one purge per blob and
    documenting the stop halfway, as it leaves that gap open.
    The new tips of the last purge that the fetches recorded must be in
    the store, as its fetch stored them; a missing one is damage, not a mismatch (found in the
    second review of STEMMA-390). Like any local purge, it makes a stub
    of every entry that names a commit it rewrites, also an entry `fetch` of another remote that
    recorded a purge of its own hub; that purge is then no longer recorded, and the guard of it
    ends (ADR-025, open items). Rejected: refusing a clone without
    the old tip, as every clone that fetched seldom would have to clone again; and following one
    purge per call, as the old tip of a later one is rarely held.
  - **Remote references keep the refusal.** A purge neither moves nor removes a remote reference
    and is refused (`PurgeError::RemoteReference`) while one names a commit that it would rewrite.
    The message names the way: `purge --remote`, or a `fetch` after the purge on the hub. Both
    bring the remote references of that remote to the new history, as no tag and no branch of the
    hub keeps a removed commit (ADR-025). A branch or a tag of the hub that holds the blob only in
    commits of its own is not covered by that rule: it stops the local purge until it is moved or
    deleted there (ADR-025 says when the command takes it along). For a remote that is
    not purged, `remote remove` takes its remote references away (ADR-008). Rejected: a purge that
    removes them, as the next fetch brings the secret back while the hub holds it, and a purge
    that moves them, as they would name a state that the hub never had. Built in STEMMA-388: the
    message names `purge --remote`, `fetch` after the purge on the hub, a branch or a tag of the
    hub that has to be moved or deleted there, and `remote remove`.
  - **The statements about removed commits** no longer count in the clone, by the rule of the hub
    (ADR-025). A pull request whose opening is void is not open, so it does not stop a purge. That
    holds for a pull request whose branch forked from a removed commit, as ADR-025 voids a
    statement about a commit that reaches a removed one; the person opens it again on the moved
    branch. An entry `fetch` that received the opening of a pull request whose head the purge does
    not rewrite becomes a stub without a refusal, and the next fetch names the opening again, with
    the number of its own entry. One case of the refusal stays (next decision): an open pull
    request whose head the purge rewrites and that is not void, because its branch holds the blob
    only in commits of its own. Rejected: closing every such pull request first, as the secret
    stays on the hub for that time. The plan also reads the commits that received statements name:
    an entry `fetch` that received a statement about a rewritten commit becomes a stub. The
    statements of that entry that still count come back with the next fetch. The files of the set
    stay and count for nothing, as no entry names them. Rejected: deleting the files, as the set
    only grows and the journal would have to name them, and counting them on, as the local gate
    would judge wrongly and an open pull request could stop the purge. Built in STEMMA-388: the
    plan asks the fold which openings a purge that an entry `fetch` recorded voids (STEMMA-386),
    so a void opening is neither open nor one that cannot be read, and a failure of that walk
    stops the plan; it refuses for an entry `fetch` only where the head of an open pull request
    is rewritten; it reads the statements that an entry `fetch` received from the set; and it
    replaces the entries `pr-approve`, `pr-close`, and `pr-merge` that name the pull request by
    the number of a replaced entry `fetch`, as the next fetch gives it another number. An
    approval, a closing, or a merge that the clone did not submit is lost with it; for a closing,
    the pull request is open again after the next fetch (ADR-025, open items). A received statement
    that the set does not hold names no commit there, as it places nothing (ADR-011).
  - **What follows for a key that was retired.** The entries `fetch` that named the old history
    become stubs. The bound of a key that was retired or revoked in another log is the first entry
    `fetch` that shows it (ADR-026). If no entry that is left shows it, no entry of the log stands
    before the bound, so what the key signed in good time does not count. A later `fetch` that
    shows it puts the bound after the place where it was, and an entry that the key signed in
    between counts again. Decided by the author on 2026-12-12 and built in STEMMA-388: a stub
    that replaced no approval and lies before the first entry `fetch` with the bound, and after
    the last one that moved the same remote reference (remote and name) to a commit whose
    register lacks it, stands in the place of the bound, the earliest such stub (ADR-026). Such
    a move tells that the bound was not there yet, so a stub before it cannot have brought the
    bound through that reference, and an older purge moves no bound; a fetch of another remote,
    or of another branch with an older register, tells nothing. The price is on the strict side:
    what the key signed between that stub and the entry `fetch` that really brought the bound no
    longer counts, as a stub does not say which entry it replaced. One gap stays: a stub that
    brought the bound through another reference of the same remote is not found, and the bound
    then moves later. Rejected: every stub before the first entry `fetch` with the bound, as an
    older purge would then make the entries of a key that was retired later fail in
    `op verify`; any entry `fetch` without the bound as the limit, as a fetch of another remote
    would hide the stub (found in the review); and leaving the bound where the next `fetch` puts
    it, as an entry signed after the bound would count again.
  - Every clone keeps the old objects until it purges itself, and a pushed secret has to be
    replaced in any case.
- **An open pull request stops a purge** *(confirmed; STEMMA-238)*. The entries `pr-open` and
  `pr-merge` name commits, so the plan lists them like any entry that names a rewritten commit,
  and `pr-close` names none. A pull request is the sequence of its entries (ADR-004, ADR-011; from
  phase 5 on its evidence is signed statements, ADR-025), so
  a stub in the place of the opening of a pull request that is still open would remove it from
  the log. The plan refuses (`PurgeError::OpenPullRequest`, which names the number) and writes
  nothing; the person closes the pull request or merges it, and runs the purge again. A closed or
  merged pull request loses its opening to a stub, as any change does, and its entry of closing
  then tells of nothing. The merge can name another commit than the opening, so a plan may replace
  `pr-merge` and keep `pr-open`; the pull request would then be open again, and nobody could end
  it a second time. The plan therefore replaces the opening of a merged pull request whenever it
  replaces its `pr-merge`. An entry `check` names commits too (ADR-011) and is replaced by a stub
  like any other entry that names a rewritten commit; it stops no purge.

### The steps

A purge holds the repository lock from the plan to the end and keeps a journal. The lock is the
file `refs.lock`, which is not re-entrant, so the purge needs an internal path that writes the
`purge` entry and moves the pointers while it holds the lock (`Lock` is private to the references
today). Every other command that writes takes the same lock before its first object and keeps it
to its last move (STEMMA-49, see "Writers refuse"), so a purge and a writer cannot overlap.
(The one exception is `switch`: its checks and `--dry-run` may store objects that no commit names
before the lock, see ADR-010. They are never referenced, and a purge removes them.) The
journal keeps writers out while a purge that stopped has not been resumed or aborted, when no
lock may be held.

1. **Refuse an agent** before anything is written. `stemma purge BLOB` without `--apply` prints
   the plan and writes nothing, not even a snapshot, as `op restore --dry-run` does (ADR-013).
2. **Snapshot** (with `--apply`). Like every command (ADR-010), the purge takes a snapshot of the
   directory first, so that a change that holds the blob is in a commit and in the plan. The
   plan that `--apply` executes is made again after the snapshot and can differ from the printed
   one.
3. **Plan** under the lock: the commits to rewrite, the entries to replace, the delete set. The
   flag is `--apply` and not `--force`: the plan is the default, unlike `op restore`, because a
   purge cannot be taken back, and `--force` of the restore overrides a refusal.
4. **Journal.** Write `.stemma/purge-pending` (a temporary file, a flush, and a rename). It holds
   the blob ID, the number of the last entry of the log at this moment, the old and the new ID of
   every rewritten commit, and the delete set. These are IDs of removed objects, so the file
   exists only until the last step. The blob ID is a hash of the whole file: for a short secret
   it allows a guess offline, and the ID is also on the command line and in the history of the
   shell.
   - **What the journal holds** (STEMMA-48). It is strict text that starts with `stemma-purge 1`,
     then `blob`, `last`, one `rewrite <old> <new>` per commit (parents first), the moves of
     `head`, `working-copy`, and each `branch <name>` with the old and the new value, `stubs`
     with ranges as in the log, one `new <id>` per object that the purge writes and the store
     did not have, and one `delete commit` or `delete tree` per object of the delete set (the
     blob is implied). The moves let `--resume` compare a pointer with its two values without a
     new plan; the lines `new` let `--abort` remove only what the purge wrote, as a new tree can
     be one that an unaffected commit already has. The reader checks the ranges of `stubs`
     before it expands them: a stub after `last` or more than 2^24 stubs in all are damage, and
     a few bytes cannot make it hold a trillion numbers (found by the property test of
     STEMMA-20). The plan refuses a purge that would replace more entries
     (`PurgeError::TooManyEntries`), so no purge writes a journal that its reader refuses.
   - **The journal of a purge that moves tags** (STEMMA-185) has the header `stemma-purge 3` and
     the lines `tag <name> <old> <new>` after the lines `branch`, sorted by name. It names the
     worktree on every `head` and `working-copy` line, as the header 2 does, so the header 3 is
     the form with the tags and the worktrees named; a journal of one blob has exactly one of
     the three forms, and the header 3 is only for a journal with at least one `tag`.
   - **The journal of a purge of several blobs** (`purge --follow`, STEMMA-407) has the header
     `stemma-purge 4` and one line `blob <id>` per blob, sorted by ID, before the line `last`.
     It has the form of the header 3, the worktrees named and the lines `tag` if a tag moves. The
     header 4 is only for a journal with at least two blobs, and the headers 1 to 3 have exactly
     one, so a journal still has one encoding. A purge of one blob writes what it wrote before,
     also for `--follow` with one derived blob, so the encoding of such a journal stays as it was;
     a program that knows only format 26 refuses the repository anyway (below). Where step 4
     speaks of the blob ID, a journal of the header 4 holds each of them. `--resume` and `--abort`
     ask the authorizer for `purge` with each blob of the journal. The format of the repository
     rises to 27 for it (ADR-009), before the journal is written as with every purge: a program
     that does not know the header 4 would read such a journal as damage and ask for a repair by
     hand, and whoever then removed the journal would leave the old history behind, unguarded.
     A program that knows only version 26 refuses the repository instead.
   - **The format rises first.** The repository moves to format 4 just before the journal is
     written, as a temporary file and a rename of `format`. A program that knows only version 2
     does not know the journal either and would write past it; with the higher format it refuses
     the repository. An abort leaves the format, as a format is never lowered. The purge came
     with format 3; since the hash chain `init` writes version 4 and every new entry raises a
     repository to it (ADR-011, STEMMA-41), so the purge raises to 4 as well.
   - **Writers refuse.** Every command that writes (`track`, `commit`, `status`, `op restore`)
     takes the lock of the references before it writes its first object and keeps it to its
     last move (STEMMA-49). The journal is checked under the lock, in the lock itself, so a
     writer refuses while a purge has not finished and says that `stemma purge --resume` or
     `--abort` has to come first; a lock that a purge holds or left behind is reported as the
     purge (`RefError::PurgePending`), not as "locked". The snapshot takes the lock after the
     authorizer agreed and before the first file is read; `commit` and `op restore` take it
     before their snapshot and keep it over the snapshot and their own moves, through an internal
     path, as the lock is not re-entrant. `op restore` also checks for the journal before it
     judges the entry, so a pending purge is named first.
   - **Why the writer locks before its first object** (STEMMA-49). A writer that checked for the
     journal before the purge wrote it, and moved its pointer after the purge removed it, could
     name an object that the purge deleted: a blob that its snapshot saved again (a no-op, as the
     blob still existed), or a tree that the purge had written as new and an abort removed. With
     the lock held from the first object, a purge cannot start while a writer saves, and a writer
     cannot start while a purge runs, so the window is closed. Two other ways were weighed. A
     counter of purges in `.stemma/` that a writer reads before its first object and compares
     under the lock would close it as well, with a new file in the layout (ADR-009) and an order
     of reads and writes that every writer and the purge must keep. A check under the lock that
     every object the new commit reaches exists would cost a walk of the whole tree at every
     `status`, under the lock, and a walk of its own for every kind of pointer. The lock is the
     simplest rule and also covers a later deleter (a garbage collection, ADR-007).
   - **The price of the longer lock.** A writer holds the lock as long as its snapshot takes:
     about 0.04 s for 100 files, 0.7 s for 10,000, and 3.3 s for 50,000 (STEMMA-37, ADR-010), and
     longer for the first `track`, which flushes every new object (about 5 ms per file on macOS,
     ADR-007). A second command that writes in the same repository meanwhile fails at once with
     `Locked` (two processes in one repository are not supported, ADR-010), and `op log` reads
     the newest entry as possibly unfinished while the lock is held (ADR-011). Ctrl-C and a
     termination signal remove the lock before the process ends (exit code 130 for Ctrl-C, 143
     for `SIGTERM`, 129 for `SIGHUP`), so an interrupted command does not leave it behind; an
     interrupted writer is left as a crash leaves it, with objects that no commit names and at
     most an entry without its move.
     `kill -9` and a crash of the system still leave the lock file, and the next writer of this
     host takes it over, since its guard is free (ADR-008, STEMMA-51); while the journal of a
     purge exists, it stays for `--resume` and `--abort`.
5. Write the new trees and commits. They are new objects, so nothing is lost yet.
6. Check all pointers against the values of the plan, then write the `purge` entry and move the
   pointers. If a pointer differs before the first move, nothing has moved: the call fails and
   `--abort` removes the journal. If a move fails after the first (`PartlyMoved`, ADR-011), every
   pointer is at its old or at its new value, and `--resume` finishes it.
7. Replace the entries that name a rewritten commit by stubs (a temporary file in `tmp/` and a
   rename, never a name inside `oplog/`).
8. Delete the delete set and the derived data (`.stemma/derived/`, ADR-017), then remove the
   journal. Deleting an object flushes its directory, and deleting one that is gone flushes it
   too: an earlier run may have unlinked the file and failed to flush, and the journal must not go
   before the removal is durable (STEMMA-101). `--resume` repeats the deletion of `derived/`;
   `--abort` leaves it alone, because before the `purge` entry nothing has been removed.

**Resume.** `stemma purge --resume` reads the journal and repeats the steps from step 5. A crash
leaves `refs.lock` behind (ADR-011), and the lock would stop the resume. While the journal exists,
`--resume` and `--abort` treat the lock as the purge's own and replace it, unless a running
process holds its guard (a purge that still runs, STEMMA-51) or the file names another host, whose
command may still run. A purge without a guard (an older version, a file system without locks of
files) is not seen, so they must not run beside it. Where `--resume` cannot take the guard itself,
it replaces only a file of the older form, which such a purge leaves, and not one that a holder
of the guard wrote; it then fails with `Locked`, and the file must be removed by hand. Any other
command that writes fails with `PurgePending`, whose message names the journal. Each step can be
repeated: a new object that exists is a no-op (ADR-007), a pointer that already has its new value
is skipped, a stub is replaced by itself, and a deleted object is gone. The `purge` entry is
found, not written again: it is the entry with an operation `purge` and a number above the one
that the journal recorded.
`--resume` and `--abort` refuse an agent first, then ask the authorizer for `purge` with the blob
of the journal, and only then take the lock over. They read the journal again under the lock,
because the journal that is carried out is the one under the lock; if it names another blob,
the authorizer is asked again with that blob, and a refusal releases the lock and leaves the
journal. The second question runs while the lock is held, so an authorizer must not block.
A pointer that is at neither its old nor its new value (a foreign change after the lock was
removed by hand) makes `--resume` refuse and name the pointer. Because the journal holds the delete
set, a crash after step 7 does not leave the blob behind as an object that "was already
unreachable".

**Abort.** `stemma purge --abort` removes the journal and the objects that step 5 wrote, as long
as the `purge` entry is not written; the format stays where the purge raised it. It removes the
objects as step 8 does, so the journal goes only after their removal is durable (STEMMA-101).
Once the entry is written, the purge can only go forward: that is the point of no return, and a
purge that cannot finish (a missing object, an unreadable log) is left for a person to repair.

## Consequences

- A purge is the one operation that makes a repository forget. The tests have to show that no
  entry and no reachable object names the blob afterwards, that a stub and the `purge` entry
  refuse `op restore`, that the numbering has no gap, that a crash after each step is finished by
  `--resume`, and that an unaffected commit is not deleted.
- **What a purge does not guarantee.** The file system may keep the bytes of a deleted file (wear
  levelling of an SSD, a snapshot of APFS, a backup). A scratch file in `tmp/` can hold the
  secret after a failed write (ADR-007). The purge takes the lock, so no writer owns such a
  file, and it removes them with the rest of the scratch (ADR-011, STEMMA-31). A file that cannot
  be removed stays: `purge --apply` and `--resume` name each one in a warning and still succeed,
  as the purge itself is done. On Windows the read-only flag of an object file is cleared before
  the removal. A temporary file `.stemma-checkout-…` of a failed checkout lies in the working
  directory (ADR-013), not in `tmp/`, and is not looked at; `track` never takes it, so a new one
  cannot bring the secret back, and `status` lists it for a person to remove (STEMMA-75),
  outside a directory that `.stemmaignore` excludes. One that a version before that rule tracked
  stays tracked, and every snapshot saves its content again until it is removed. Other objects that
  were unreachable before and name no blob stay. A text with markers is a copy of the content
  of the sides, not the blob, so a tracked file that has the same bytes by chance or by a copy
  is kept, with the secret in it. The file of a conflicted path in the working directory holds
  such a text; after the purge the next snapshot sees other bytes than the new view shows,
  resolves the path with them (ADR-010), and saves the secret again, so the path named by
  `purge --apply` has to be dealt with as well. The commit messages and path names are kept as
  they are and can hold the secret too; the unit of the purge is the blob. A file below `objects/`
  whose path is not that of an ID is not looked at, as no read reaches it, and the scan reads
  only the header of a blob, so a tree whose header was damaged into that of a blob is not
  found. Nothing stops a later `track` from taking the secret in again unless `.stemmaignore`
  names it. A file that held the secret stays in the working directory, untracked, so
  `track .` would save it again. `purge --apply` therefore names the paths at which a rewritten
  commit held the blob and advises to name them in `.stemmaignore` or to remove the files
  (STEMMA-77). `--resume` names none, as the journal does not keep the paths and the old trees
  may already be deleted.
- Commit IDs change for the rewritten commits and their descendants. Anything that holds an old ID
  outside the repository (a note, a message) points at nothing afterwards. Change IDs stay. Two
  commits that differed only in the blob can become one, and so can the parents of a merge:
  the merge then keeps that parent once. The rewrite takes new parents with
  `Commit::reparent`, as `Commit::rewrite` keeps them.
- The log needs a reader that tells a stub from an entry. `outcomes` (ADR-011) takes entries, so
  it either takes the stubs as well or skips them. If it skips them, the entry before a stub
  finds a later old value that is neither its old nor its new one and is unknown, and a restore of
  it needs `--force`. That is acceptable. `op log` needs a line for a stub and for a `purge`
  entry, which has no pointer.
- The hash chain of the log (STEMMA-41, ADR-011) would collide with a stub, as replacing an
  entry changes the hash that the next entry links to. The hash of an entry is therefore taken
  over an envelope (number, time, actor, the hash of the entry before, and the hash of the body),
  and a stub of an entry in the chain keeps the hash of the body (`stub <hash>`, entry encoding
  `stemma-oplog 3`): its hash is the hash of the entry it replaced, and the chain holds across a
  purge. The reader accepts the stub only if a `purge` entry lists its number (`check_stubs`),
  which detects a replacement without a `purge` entry. It does not stop someone who can write the
  log from adding both, because actors are not proved (ADR-002). A stub of an entry from before
  the chain stays `stub` alone, in version 2.
- The tip file (ADR-011) is not affected: a stub keeps the number, and the hash that the tip
  names, as the stub has the hash of its entry.
- The layout (ADR-009) gets the file `.stemma/purge-pending`, and `Repository::open` has to
  accept it and the writers have to check for it.
- A writer that started before a purge cannot overtake it (STEMMA-49): it holds the lock from
  its first object to its last move, so the purge fails with `Locked` before its format and its
  journal, and can be run again once the writer is done. The window that the journal alone left
  open (a writer that checked before the journal and moved after the purge) is closed. A test
  runs a purge at a stop point of a snapshot, a `commit`, and an `op restore` and shows that the
  purge is refused and that no pointer reaches a missing object. The public moves of
  `Repository` (`update_branch`, `set_head`, `update_working_copy`) take the lock only for the
  move: their caller writes its objects itself, before the call, and is responsible for them.
- `--resume` and `--abort` take any lock for the one that the purge left behind. A purge that is
  still running in another terminal loses its lock that way; this is advisory, as the lock is,
  and the documentation says not to resume a purge that runs.
- Retention of snapshot entries (STEMMA-39) is a separate question, but the two share the stub:
  ADR-011 decides that a later retention replaces a snapshot entry by the same stub, listed by
  an entry of its own, and that phase 1 drops none.

## Open items

- [x] The view of a commit with an open conflict writes the text with markers as a blob
      (ADR-010), and that blob holds the content of every side, so a copy of a purged secret
      could stay in it (found in the review of STEMMA-169). Decided in the delete set above
      (STEMMA-195): the plan computes the view of every commit it rewrites or deletes, without
      writing, and deletes the blobs of the texts and the trees on the way to them.
- [x] The format of the stub and of the `purge` entry, in the strict text form of ADR-011: entry
      encoding `stemma-oplog 2`, written only for these two (STEMMA-47; see ADR-011). A
      `purge` entry has `commits <n>` and `stubs <ranges>`, and a list that does not fit is
      split, the count in the first part.
- [x] The hash that a stub keeps when the chain exists: the hash of the body of the entry, so
      that the stub has the hash of the entry (STEMMA-41, entry encoding `stemma-oplog 3`).
- [x] The outcome of an entry before a stub: a stub replaced a change whose moves are no longer
      known, so it is a barrier, and every entry before the newest stub is unknown; `op restore`
      needs `--force` for it (STEMMA-47). This is stricter than the consequences above foresaw,
      as a stub can have moved a pointer back to an old value and so turn a verdict around.
- [x] A purge that stopped between its entry and its stubs: an entry that a `purge` entry lists
      and that is not a stub yet is no error of the log, `op log` marks it, and `op restore`
      refuses it (STEMMA-47). `--resume` finishes such a purge (STEMMA-48).
- [x] The form of the journal, when the format moves to 3, and how a writer is kept out: see
      step 4 (STEMMA-48). A purge that is resumed before its entry makes the new objects again
      from the old ones, which are still there, and checks them against the journal.
- [x] A writer that checked before the journal and moves after the purge: it takes the lock
      before its first object and keeps it to its last move (STEMMA-49, see step 4).
- [ ] How the user names the secret. The blob ID is the unit; a path or a pattern that finds the
      blobs in the history is a convenience, and a text that is replaced inside a file (instead
      of removing the file from the tree) would keep the file tracked. The first version takes
      the full blob ID (STEMMA-46).
- [ ] Whether the purge may keep a file tracked with the secret replaced by a given content,
      for a `config` that should stay in the history.
- [x] A tree that becomes empty when its only file leaves: it is dropped from its parent, as a
      snapshot never makes an empty directory; the tree of a commit can become empty. A test
      compares the new tree with the one that a snapshot makes of the same files (STEMMA-46).
- [ ] A lasting record of purged blob IDs that `track` and `status` check, so that the secret
      does not come back by accident. Until then `purge --apply` names the paths and advises
      `.stemmaignore` (STEMMA-77), see Consequences.
- [x] The rewrite of commits with several parents, where two parents can become one: the new
      parent list drops the repeat and keeps the first place of each parent, so a merge whose
      parents differed only in the blob ends with one parent, and the same holds for a `commit2`
      (STEMMA-177). The purge no longer fails with `DuplicateParent`; a merge with one parent is
      a valid commit.
- [ ] The rewrite of commits that are signed (ADR-003): a signature does not survive a rewrite.
- [x] The reachability check of the last step has to know every kind of reference that holds
      objects. Tags are known (STEMMA-54). Remote references are roots of the reachability and
      part of the sealed `RefStore` (ADR-008), and the plan walks from them (STEMMA-285). A purge
      that would rewrite the commit of one is refused; the refusal names every such reference and
      is repeated under the lock, as for a tag. The repeat also covers a commit that the plan only
      deletes, a leftover that nothing reached when the plan was made: a remote reference that is
      younger than the plan may name it. Decided in STEMMA-378: the refusal stays, and the purge of
      the hub or a fetch after it clears the way (see "A purge reaches the hub first"); the
      message names the ways out since STEMMA-388.
- [x] A purge that deals with a tag on a commit that it would rewrite, instead of refusing:
      the human who runs the purge may let it move the tag to the new commit (`--move-tags`),
      and the `purge` entry counts the tags that moved (STEMMA-185).
- [x] The removal on a hub and the rule for a repository that was synchronized (phase 5). The
      acceptance rule is built on the hub (STEMMA-310). How clones follow, what becomes of their
      statements about removed commits, and that a branch that reaches a removed commit must be
      moved or deleted with the purge is decided in STEMMA-378 (see the decision above and
      ADR-025, "The purge from a clone"); every clone keeps the old objects until it purges itself.
      The implementation follows in slices of its own; the command that purges the hub from a
      clone is built in STEMMA-389.
- [x] Which open pull requests stop the local purge that follows a purge of the hub (found in the
      review of STEMMA-378). Decided by the author on 2026-12-11: one whose branch forked from a
      removed commit is void, and an opening that came with the same entry `fetch` as the old
      history stops nothing if the purge does not rewrite its head (see "A purge reaches the hub
      first"). Built in STEMMA-388.
- [x] What `purge --follow` compares in a clone that does not hold the old tip of the purge, because
      `main` moved between its last fetch and the purge. It cannot fetch that tip, as the hub
      serves only what a reference reaches (ADR-023). Decided by the author on 2026-12-13 and
      built in STEMMA-390: the rewrite of the tip that the clone held must be a commit of the new
      history (see "`purge --follow` as built").
- [x] A commit of a clone that reached `main` on the hub by a push of another branch, while the
      clone never fetched the `main` that held it: `purge --follow` derives the blobs from the
      history that the fetches of `main` brought, so it does not see the commit (found in the
      third review of STEMMA-390). Decided by the author on 2026-12-19 and built in STEMMA-406:
      the rule stays, but the case is detected. Where the follow finds nothing to purge and the
      recording entry moved another remote branch of the remote away from a commit that the
      clone holds, and neither the new history nor a remote branch of the remote, after the entry
      or today, reaches that commit, the command warns, names that branch, and names
      `stemma purge BLOB --apply` instead of saying that there is nothing to purge
      (`FollowPurgePlan::moved_away`). The guard of STEMMA-387 and every format stay as they
      are. Taking the old values into the old and the new history and the guard would make a
      branch that the hub rebased or deleted for another reason count as removed and refuse
      `--follow`, `push` and `merge` falsely; the warning has the same false hits, but only as a
      hint. The detection covers only the case where the follow derives no blob: where it
      derives one, a second blob that came by another branch goes unnamed. The wider rule can
      follow if the case turns out to be common.
- [ ] A secret blob whose file is damaged cannot be purged: the plan does not know that it is a
      blob. Deleting it needs no knowledge of its content, so a later version may allow it.

Slices, all built: the plan (`Repository::plan_purge` and `stemma purge BLOB`, which writes
nothing, STEMMA-46), the stubs and the `purge` entry in the log with its reader and `op restore`
refusing a stub (STEMMA-47), and `--apply` with the snapshot, the new objects, the journal, the
removal of the objects, resume, and abort, and the move of the repository to format 3 with its
first purge, which is format 4 since the hash chain (STEMMA-48:
`Repository::apply_purge`, `resume_purge`, and `abort_purge`). The apply
waited for the other two, as a pointer moves only with an entry and a purge without stubs and
removal would leave the secret in place. The lock of a writer from its first object, with the
removal of the lock on Ctrl-C, closed the window of an early writer (STEMMA-49). The purge of
`main` on a hub, with the purge statement and its acceptance rule, came in phase 5 (STEMMA-310).
The local purge after a purge of the hub came with STEMMA-388: a void opening stops nothing, an
entry `fetch` that received a statement about a rewritten commit or the opening of a pull request
whose head stays becomes a stub, the refusal of a remote reference names the ways out, and a stub
can stand in the place of the bound of a key of another log (`Repository::register_for_log`).
`purge --follow` came with STEMMA-390 (`Repository::plan_follow` and `apply_follow`), and its one
local purge of all derived blobs, with the journal `stemma-purge 4`, with STEMMA-407.
