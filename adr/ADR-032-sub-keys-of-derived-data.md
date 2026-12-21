# ADR-032: Sub-keys of derived data

**Status:** Implemented

**Amends:** ADR-017

Decided by the author in the review of STEMMA-454, when the first kind of derived data, blame,
was built. Built in the same issue (see "As built").

## Context

ADR-017 confirms that the key of an entry of derived data is the kind, its version, and the
commit, and that an entry is a file at `derived/<kind>-v<n>/<algorithm>/<2 hex>/<62 hex>`, the
path form of ADR-007 for the ID of the commit.

The value of blame for a commit is the blame of every file of the commit. Computing it for every
file at once costs a diff of every changed file of every commit in the history, although a query
asks for one path. So a query computes and stores the blame of the files that it asks for, and
the value of a commit grows path by path. One file per commit would have to be read, extended,
and written again whole for each new path, under the lock of the references (ADR-017), and two
queries for different paths would race to replace it. ADR-017 does not provide for a value that
grows in parts.

## Decision

1. **A kind may have a sub-key.** The value of such a kind for a commit is a set of parts, one
   per sub-key, and only the parts that a query asked for are stored. The entry of the commit,
   at the path of ADR-017, is then a directory, and each part is a file in it whose name is the
   64 hexadecimal digits of the BLAKE3 hash of the sub-key. A kind without a sub-key keeps the
   file of ADR-017. Whether a kind has a sub-key belongs to its version: a change of it raises
   the version.
2. **The key otherwise stays as ADR-017 confirms it.** An entry depends on its kind, its version,
   its commit, and its sub-key only. Commits do not change, so a part needs no invalidation
   either; a new part adds to the entry and changes none of the others. Every rule of ADR-017
   for an entry holds for each part: it is written best effort under the lock to `tmp/` and
   renamed into place, a link found at its path is not read, it is read up to the limit that the
   query gives, and one that its decoder rejects is computed again.
3. **Removal takes the whole entry.** Whatever removes the entry of a commit (the purge of
   ADR-014, the removal of unreachable objects of ADR-007) removes the directory with all of its
   parts.
4. **The hash names a part, the part names its sub-key.** The name of a part holds no `/`, no
   colon of an ID (ADR-005), and no character of the sub-key. A hash does not prove that the part
   belongs to the sub-key, so the encoding of a part repeats the sub-key, and the decoder rejects
   a part whose sub-key is not the one asked for.

## As built

Built in STEMMA-454 in `stemma-core` (`repository/derived.rs`): `NewEntry` carries an optional
sub-key, and `entry_path` adds the hashed name of the part below the path of the commit. Blame
(version 1) has the path of the file as its sub-key; its encoding holds the line `path <path>`,
which the decoder compares (ADR-017, "As built"). `remove_objects` removes the path of the
commit, file or directory; the purge removes `derived/` as a whole (ADR-017). `DerivedKind`
records whether a kind has a sub-key (`DerivedKind::keyed` or `DerivedKind::plain`), and
`entry_path` asserts in a debug build that a sub-key is given exactly for such a kind. The
second kind, the index of commit messages (version 1), has no sub-key and keeps the file of
ADR-017: its value for a commit is one part, which every search needs whole.

## Consequences

- A query for one path stores the blame of that path only, and two queries for different paths
  of the same commit write different files.
- The number of files under `derived/` grows with the paths that queries asked for, not only
  with the commits. A size bound of the cache stays an open item of ADR-017.
- A reader cannot list the sub-keys of an entry from the names of its parts; nothing needs that
  yet.

## Alternatives

- **One file per commit with all asked paths.** Each new path rewrites the whole file, and the
  last of two concurrent writers loses the part of the other. Rejected.
- **The sub-key as part of the kind** (for example one kind per path). The kind names an
  algorithm and its encoding, and its version would no longer belong to the algorithm alone.
  Rejected.
- **The sub-key in clear text as the name of the file.** A path holds `/` and characters that a
  file system refuses or folds. Rejected.
