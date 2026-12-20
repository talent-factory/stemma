# ADR-007: Object Storage

**Status:** Implemented

Accepted. Decisions marked *(confirmed)* earlier keep their date; the rest were
confirmed by the author on 2026-10-24 (STEMMA-9). All are implemented in Phase 1.
Pack files, streaming, and the cheaper flush move to a later phase; garbage collection comes with
the retention of snapshot entries in a later phase (ADR-011). For a bare repository on a hub,
phase 5 decides the removal of unreachable objects and a directory of its own for an upload
(STEMMA-270, STEMMA-272; see "Open"). The directory is implemented (STEMMA-289), and so is the
removal (STEMMA-292). The flush of directories on Windows
was decided on 2026-10-24 (STEMMA-84), and the replacement of a damaged object on 2026-10-30
(STEMMA-85); the other guarantees on Windows stay open.

## Context

Objects (ADR-005) need a place to live. The first store must be simple enough to reason about,
must not lose or half-write an object, and must not tie the core to the file system, because a
server will later keep objects elsewhere (API-first). The implementation is
`crates/stemma-core/src/store.rs`.

## Decision

- **Loose objects** *(confirmed)*. One file per object, at
  `<metadata directory>/objects/<algorithm>/<first 2 hex digits>/<remaining 62 hex digits>`,
  for example `.stemma/objects/b3/ab/cdef…`. The algorithm directory follows the ID prefix of
  ADR-001, so a second hash algorithm can coexist without moving files *(confirmed)*. The hex
  digits are lowercase, so the paths do not collide on a case-insensitive file system.
- **No compression** *(confirmed)*. The file holds exactly the hashed input of ADR-001/ADR-005:
  `<kind> <length>`, a NUL byte, and the body. Compression and pack files are different storage
  formats. Introducing one needs an ADR, and it changes no object ID, because the ID covers the
  uncompressed encoding.
- **Verified reads** *(confirmed)*. A read accepts only a regular file at the path of the object: a
  directory, a symbolic link, or a special file is damage and is never followed. It then checks that
  the header is exactly the canonical header of the kind and the length of the body, so a length
  such as `05` or `+5` is rejected, hashes the content again, and compares the result with the ID.
  Any other content is a `Corrupt` error that names the object, the file, and the reason, and is
  never returned as an object. A missing object is `None`, which is different from a failed read
  (`Io`, with the operation and the path). A missing store directory is an `Io` error and not an
  empty store.
- **Safe writes** *(confirmed)*. The metadata directory has to exist; the store creates `tmp` and
  `objects` below it but never the directory itself, so a wrong path is an error. An object is
  written to a newly created file in `<metadata directory>/tmp/`. Its name has the process ID, a
  counter, and a random number, and a name that is taken is skipped, so one writer never touches the
  file of another. The file is flushed to disk, made read-only, and renamed to its final path. A
  reader sees no object or a complete one, provided that `tmp` and `objects` are on one file system.
  The store also flushes the directories it created and the directory that received the object,
  with the directories above it up to `objects/` (STEMMA-131), on Unix and on Windows
  (STEMMA-84). Windows opens a directory only with `FILE_FLAG_BACKUP_SEMANTICS`, and `FlushFileBuffers` (`sync_all`) needs the right to add a
  subdirectory or the right to add a file, which the store asks for in that order. It does not ask
  for write access as a whole, which a user who may only create folders, as below a drive root,
  does not have. A file system that cannot flush a directory fails the call as it does on Unix.
  The file is then in place, but not known to be durable, and the writer reports an error: a store
  of an object or an entry of the log fails, a reference reports that it moved (ADR-008, ADR-011).
  On other platforms only the atomicity holds, not the durability of the directory entries.
- **Existing objects** *(confirmed, amended by STEMMA-101)*. Storing an object that exists and
  reads back correctly writes nothing again, but flushes its directory: the writer that created it
  may have renamed it into place and failed before the flush, or crashed, and the caller is about to
  name the object in a log entry or a pointer (ADR-011). The call returns when the object is stored,
  readable, and durable. If the directory has vanished meanwhile, the object is not there after
  all and is written again. A damaged file, for example the rest of a failed write, is replaced
  when the same object is stored again: on Unix by the rename, on Windows after the store removes
  the damaged file and renames again (STEMMA-85). An entry that is not a regular file blocks the
  path and is reported as `Corrupt`. When two writers race on Unix, the second rename replaces
  the file with one of identical content, which no reader can tell apart. After an error an object may or may not be stored; storing it again is safe.
  The flush covers the directories above the fan-out directory up to `objects/` as well
  (STEMMA-131): a call that created `objects/<alg>/` and failed to flush it leaves a retry that
  finds the directory and creates nothing, so the retry flushes the chain itself. `init` has
  flushed the entry of `objects/` in the root. A batch adds the same directories to its set, which
  flushes each one once, children before parents. A purge writes its new trees and commits as a
  batch, so that it does not flush the chain once per object.
- **Failed rename and concurrent purge** *(confirmed, STEMMA-131)*. When a rename fails and the
  object reads back correctly, another writer has stored it and the call succeeds. If the read
  fails too, the error of the rename is reported and the error of the read is dropped: an object
  that cannot be read back is not a stored object. A caller that does not hold the lock of the
  references may find an object present and see a purge remove it before it names it. Every writer
  that names objects holds that lock (ADR-014), so the store does not guard against it.
- **Objects of a snapshot are flushed together** *(confirmed, STEMMA-40)*. A snapshot (ADR-010)
  writes its new blobs, trees, and commit as a batch: each object goes to its own file in `tmp/`
  without a flush, and before the log entry and the move of the pointer name any of them, every
  file is flushed and renamed, and then each directory that received one, with the directories
  above it up to `objects/`, is flushed once. The
  directory of an object that the store had already is flushed in the same pass (STEMMA-101),
  except in a snapshot whose tree did not change: its objects are named by the working-copy
  commit, whose entry was written after they were durable, and flushing up to 256 directories
  would slow every such snapshot. The objects of that snapshot that are new, for example a
  damaged one that is saved again, are flushed as usual. If the directory of a present object has
  vanished before the batch is finished, the batch fails with the error of the flush instead of
  writing the object again; the lock of the references rules that out in practice. A read inside
  the snapshot sees the objects of the batch, so a tree is still checked against its blobs. What a
  batch may lose is decided by ADR-011: an object that nothing names is harmless, but no entry and
  no pointer may name an object that is not on disk. A crash before the batch is finished
  therefore loses its objects and nothing else; their files stay in `tmp/` until the next writer
  removes them. A batch that fails removes its files, and the objects that it had moved stay,
  unnamed. The flush of each directory once for many objects is what the batch saves; each file
  is still flushed on its own, which on macOS is a full flush of the device cache. Measured with
  `scripts/measure-track.sh` (release build, macOS with APFS on an SSD, one run each, files of
  1 KiB, 100 to a directory, other processes running): the first `track` of 10,000 files took
  97 s before and 49 s after, of 1,000 files 11.3 s and 6.7 s.
- **Read-only files** *(confirmed)*. Objects are made read-only to protect them from accidental
  edits. It is not a security measure: whoever can write to the directory can replace the file, and
  the next read detects it.
- **Interface** *(confirmed)*. `ObjectStore` is a sealed trait: only this crate implements it. It
  has `put_blob`, `put_tree`, and `put_commit`, each of which returns the same ID as the object's
  own `id()`; `get`, `get_expecting`, and `contains`; `resolve_blob`, `resolve_tree`, and
  `resolve_commit`; and `get_tree` and `get_commit`. The store computes the ID from the kind and the
  body, so a caller cannot store an object under another ID. Writing a raw body of any kind is
  internal to the crate, because the body of a tree or a commit has to come from a value that was
  checked. `get` returns the kind and the encoded body of an object whose content hashes to the ID;
  `get_expecting` fails with a `KindMismatch` if the kind differs. The `resolve_*` methods return a
  typed ID for an object that exists and has the kind, `None` for a missing object, and a
  `KindMismatch` for another kind; `resolve_commit` accepts a `commit` and a `commit2`
  (ADR-005). They check the content like `get` does, which means a full read,
  because the kind is known only from the stored object, and a damaged object is reported as
  `Corrupt` whichever kind was asked for. A resolved ID says that the object existed with that kind
  when it was resolved, not that it stays in the store. `get_tree` and `get_commit` take a typed ID,
  confirm the kind, and return the value that `Tree::parse` or `Commit::parse` reads from the body.
  A body that is not canonical is a `ReadError::Tree` or `ReadError::Commit` with the ID, apart from
  `ReadError::Store`, which wraps the errors of the store. The store never decodes a body for any
  other method. `FsObjectStore` is the file system implementation.
- **Authorization** *(confirmed)* is not a store concern. The authorization hook of ADR-002 has to
  be called by the layer above the store, which knows the actor and the operation.

## Consequences

- Reading an object costs one hash of its content. That is the price of detecting corruption
  on read. Storing an object that exists also reads and hashes it once, so that a damaged file
  is repaired and not mistaken for a stored object.
- A valid ID does not mean a valid object. The store checks that the content hashes to the ID, not
  that a tree or a commit is in canonical form. The readers `Tree::parse` and `Commit::parse` apply
  the strict reading of ADR-005; `get_tree` and `get_commit` call them, and the other methods do
  not. The IDs inside a decoded tree or commit are claims about other objects: `Tree::verify` and
  `Commit::verify` check them against a store, one level deep.
- Many small files are slow on some file systems and large repositories. Pack files are the
  planned answer.
- Stale files can remain in `tmp/` after a crash. Their names are never reused, so they are
  harmless until the next writer that takes the lock of the references removes them (ADR-011,
  STEMMA-31). An object is written under that lock by every command, so no file of a write in
  progress is removed; a caller of the library that stores objects through
  `Repository::objects()` without the lock is not protected (ADR-011). The receiving side of an
  object stream writes without the lock and is protected by a directory of its own in `tmp/`
  (see "Open"). On Windows the read-only
  flag of an object file is cleared before the removal.
- Writing holds the body and a copy with the header in memory, and reading holds the file once.
  A very large file has to fit in memory.
- A hostile store directory cannot make the store follow a symbolic link, but a very large
  regular file is still read whole. That is an availability limit, not a correctness one.
- The trait stays sealed until a second store exists. Opening it later breaks nothing. It needs
  a public constructor for the returned object that checks the content against the ID, so that
  the check does not depend on each implementation.

## Open

- [ ] Pack files and compression: format, and when objects are packed. Phase 5 decides for the
      transfer and leaves the store as it is (STEMMA-270): a request carries whole objects in the
      encoding above, and the stream is compressed as a property of the transport (ADR-023,
      ADR-029). The item stays open for the store. ADR-023 names what would make a pack format
      necessary; one trigger is that the store itself needs packs.
- [ ] Garbage collection of unreachable objects. Its roots, the lock it runs under, and the
      pending purge that stops it are decided in ADR-011 ("Retention", STEMMA-39); it comes in
      one slice with the retention of snapshot entries, in a later phase (decided in
      STEMMA-9). Phase 1
      removes nothing but what a purge removes, so the store only grows.
      For a bare repository the removal is decided for phase 5 (STEMMA-272), as an operation of
      the core, because the stores are sealed, and implemented in STEMMA-292
      (`Repository::remove_unreachable_objects`). Its rules: the roots are the current references
      alone (branches and tags), and what they do not reach is removed; the record of ref updates
      is not a root, so a rewritten history can leave a hub (ADR-025); it runs under `refs.lock`,
      reads commits and trees and no blobs, and is started rarely; and it keeps objects that are
      younger than a grace period, by the age of the file, because objects lie unnamed between an
      upload and its ref update and the receiver keeps no state in between. A grace period that
      is too short costs a repeated upload and never data: the ref update reports missing objects
      and the client uploads again. An age is used here although ADR-011 rejected it for `tmp/`:
      there the lock decides, and an age would be a guess that cuts a slow writer short; here no
      lock spans an upload and its ref update, and a wrong guess costs a second upload. The clock
      serves the age of files only and occurs in no repository. The operation
      treats objects that a computation stored like every unnamed object (ADR-025).
      The implementation adds these points (STEMMA-292). The last entry of the record is the one
      exception to the roots: an update whose entry was written and whose references did not
      move yet is completed by the next accepting call (ADR-025), so the new commits of that
      entry and its register are kept while one of its references is not at its new commit; the
      caller passes the record for that reason. Once the moves are made they are not kept, as the
      register of the entry of a purge is the old tip of `main` (STEMMA-310). The age is
      the time of modification of the file, and a time after the clock counts as young. An
      upload that stores an object that the store has already does not touch its file, so a
      young commit may stand on an old unnamed parent. What a young commit or tree reaches is
      therefore kept with it, so that no commit in the store loses its history: the record may
      name the commit, and the gate walks the history of the commits that the record names.
      Below a young object each object is taken by the kind in its header, not by the kind that
      named it, because an upload is not checked before its ref update: a tree of it may name a
      commit as a file. The walk ends at an object that is missing, because an upload may stop
      half way. An old object that an upload names again, but that nothing young reaches yet, as
      in the first request of a split upload, can still go before its ref update; that costs a
      repeated upload as well. The operation refuses a repository with a working copy: there the
      operation log, the working copies, and the remote references are roots too, and that
      garbage collection stays with the retention of snapshot entries. It reads every reachable
      commit and tree with the strict readers, and a reachable commit or tree that is missing or
      unreadable stops it before the first removal, because what it names cannot be told from
      what is unreachable. The walk costs one read of each reachable commit and tree, the
      listing one entry per object, each unreachable object one inspection of its file, and each
      young commit or tree a walk below it that stops at what is kept already. The head of an
      open pull request is no root either: once its branch moved or was deleted, the head can
      go, so the gate on a hub refuses such a branch (`BranchMoved`) before it reads the history
      of the head.
- [x] Removal of stale files in `tmp/`: the writer that takes the lock of the references removes
      them (ADR-011, STEMMA-31). A receiving operation, which is the upload on a hub and the
      receiving side of a fetch, runs without the lock, so it writes its temporary files into a
      subdirectory of its own, `tmp/receive-<pid>-<n>-<random>/`: the writer that takes the lock
      empties `tmp/` of files and leaves directories. The operation holds a lock of the system
      on the file `guard` in the subdirectory while it runs and removes the subdirectory at its
      end. A subdirectory whose guard is free, or that is empty and has none, was left by a
      process that ended; the next
      receiving operation removes it, and a hub can ask for the same at its start
      (`Repository::remove_receive_leftovers`). This amends the rule for the receiving
      operation, as ADR-019 did for the gate (decided in STEMMA-272, implemented in STEMMA-289;
      the form is in ADR-023, "The receiving side").
- [ ] A cheaper flush of each file of a batch: an ordinary `fsync` per file and one full flush
      of the device at the end, as Git does in its batch mode. On macOS this would remove most
      of the remaining cost of the first `track`; it needs `fcntl` through `libc` and `unsafe`
      code, which the crate does not have so far.
- [ ] Streaming for large blobs, so that neither writing nor reading needs the whole body in
      memory.
- [x] A repository format file (`.stemma/format`) is checked before a repository opens
      (`Repository::open`, ADR-009); the store itself does not check it.
- [ ] Windows and other platforms: the code builds and its tests pass on Windows (a CI run,
      ADR-006),
      but several tests run on Unix only, and the behavior there is not known: a rename over an
      existing file that reads back correctly. Decide what the store promises on each platform and test it.
      Flushing directory entries is decided (STEMMA-84): Windows flushes them as Unix does, and a
      test that runs on every platform flushes a directory and fails on one that cannot be
      opened. Replacing a damaged object is decided (STEMMA-85): on Windows the rename onto the
      read-only file fails, so the store clears the flag, removes the damaged file, and renames
      again; a test that runs on every platform covers it.
- [x] Type object IDs per kind, so that a caller does not have to compare the kind of the result of
      `get` itself (ADR-005). Done: the typed IDs are in ADR-005, and `resolve_blob`,
      `resolve_tree`, and `resolve_commit` are the checked way from an untyped ID to a typed one.
