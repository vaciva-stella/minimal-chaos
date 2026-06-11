# ChAOS Wire Protocol

## Overview

ChAOS communicates over stdin/stdout using **newline-delimited JSON arrays**
(NDJSON).  Each line is a self-contained JSON array encoding one record.

This is the lingua-franca of the system: every command reads and writes it,
pipelines compose naturally, and `find --printf` can produce it via a thin
escaping wrapper.

---

## Record Format

```
[hash_or_null, name_or_null, verb]
```

| Slot | Type | Constraint |
|------|------|------------|
| 0 | string \| null | BLAKE3 hex hash (64 chars), or `null` |
| 1 | string \| null | filesystem path relative to namespace root, or `null` |
| 2 | string | verb — the subcommand that produced or is requesting this record |

**Invariant:** at least one of slot 0 and slot 1 must be non-null.

The array may be extended in future protocol versions by appending additional
slots.  Consumers must ignore slots beyond those they recognise.

---

## Semantics

A record means: **something happened or should happen involving this hash or
name, and `verb` is the source of that observation or request.**

The protocol is asynchronous.  An output record does not describe the final
state of a file — it flags that attention may be warranted.  A consumer
wanting the current condition of a hash or name should query chaos directly.
The approximate meaning of any output record is:

> "You might want to check on this hash or name.  It changed, or was noticed."

---

## Verb vocabulary

| Verb | Meaning |
|------|---------|
| `put` | this hash was stored |
| `ln` | this name was linked to this hash |
| `rm` | this hash or name was removed |
| `stat` | stat was called on this hash or name |
| `nsync` | nsync found something anomalous about this name (permissions, unexpected state) |
| `fsck` | fsck found something anomalous about this hash |

`ln` is the success verb for any linking operation, regardless of source.
When nsync ingests a loose file and links it into `objects/`, the record it
emits is `ln` — indistinguishable from a direct `chaos ln` call.  This is
intentional: the consumer does not need to know whether a link was created
manually or by bulk resync.

`nsync` as a verb signals only anomalies: a file with unexpected permissions,
a name that could not be linked, or any other condition nsync noticed but
could not silently resolve.  `fsck` is analogous for the object store.

The verb vocabulary grows with the subcommand set.  Any subcommand that
touches a hash or name emits a record.

---

## Symmetry

The same verb appears on both stdin (as a request) and stdout (as an
observation).  A `put` record on stdin requests that the named file be stored.
A `put` record on stdout observes that a hash was stored.  The direction of
the pipe distinguishes requests from observations — the protocol itself does
not.

This means chaos pipelines compose without translation:

```sh
# Feed one store's output into another for mirroring
chaos nsync | chaos --store /mirror
```

---

## Hash format

Slot 0 is always a BLAKE3 hex digest — 64 lowercase hexadecimal characters.
BLAKE3 is the only supported hash function.  Mixing hash functions would
break the identity property: the same file would have different identities
under different functions.  Git made the same choice.  If the hash function
ever needs to change, the protocol version changes with it.

---

## `find` integration

`find --printf` can emit records, but its `%p` is not JSON-escaped.  A thin
wrapper handles escaping:

```sh
find . -xdev -path ./.chaos -prune -o -type f -printf '%p\0' \
  | chaos-escape ln
```

`chaos-escape <verb>` reads null-delimited paths from stdin and writes valid
proto records to stdout, JSON-escaping each path and emitting paths relative
to the namespace root.

**Non-UTF-8 paths.** Linux filenames are arbitrary byte sequences.  The
protocol treats slot 1 as a UTF-8 string.  `chaos-escape` percent-encodes
non-UTF-8 bytes, making them representable as a valid JSON string.  Consumers
that need to round-trip to the filesystem must percent-decode slot 1 before
use.  Pure UTF-8 paths are passed through unchanged.

---

## Examples

```json
["a3f1...64hex...", "docs/readme.md", "put"]
["a3f1...64hex...", "docs/readme.md", "ln"]
["b9c2...64hex...", null, "fsck"]
[null, "src/lib.rs", "nsync"]
["a3f1...64hex...", null, "rm"]
["c7d4...64hex...", "images/photo.jpg", "stat"]
```

---

## Why arrays, not objects

The object format (`{"hash":..., "name":..., "verb":...}`) is not equally
compact.  With payload constant, key strings dominate: `"hash": ` costs 8
characters, `"name": ` costs 8, `"verb": ` costs 7 — 23 characters of
structural overhead before any values, plus braces.  The array format pays
only separating commas and spaces.  The difference grows with key count, not
value size.

Three fixed slots are easy to learn and read naturally in a terminal:
hash, name, source.  `jq '.[0]'` and `jq '.[1]'` give the two most-queried
fields without knowing vocabulary.
