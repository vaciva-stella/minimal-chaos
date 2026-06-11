# ChAOS Replication Protocol

## Overview

Replication is built on three components:

1. **The log** — an append-only record of every operation applied to this
   store, tagged with the operation's origin `(node_id, offset)`.  The log
   is a complete, ordered history of everything this store has seen.

2. **Chunks** — a pure function of a `[start, end)` interval of a node's log,
   packaging the referenced objects alongside the log records.

3. **The peer table** — a per-node record of which offset ranges have been
   received from each known peer, including gaps.

---

## Node Identity

A node's identity is the BLAKE3 hash of a **node object** stored in
`objects/`.  The content of the node object is reserved for a future version
of this protocol; for now it is an opaque blob whose hash serves as a stable,
globally unique identifier.

```sh
chaos init
# → creates node object, stores in .chaos/objects/
# → writes its hash (64 hex chars) to .chaos/node-id
```

Node IDs are ordinary object hashes.  They participate in normal object
replication: an unknown node ID can be fetched and inspected like any other
object.

---

## The Log

### Location and format

`.chaos/log` — append-only, one JSON array per line.

Every record has exactly five slots:

```
[hash_or_null, name_or_null, verb, origin_node_id, origin_offset]
```

| Slot | Type | Meaning |
|------|------|---------|
| 0 | string \| null | BLAKE3 hex hash, or null |
| 1 | string \| null | name relative to namespace root, or null |
| 2 | string | verb |
| 3 | string | node ID of the node that authored this operation |
| 4 | integer | offset of this record in the *origin node's* log |

A record's **identity** is `(origin_node_id, origin_offset)` — globally
unique and stable as the record propagates between nodes.

There is one log format.  Slots 3 and 4 are present on every record.

### The log records everything

A node's log contains **all** records applied to its store, regardless of
whether they were authored locally or received from a peer.  When node B
receives and applies a record authored by node A, B appends that record
to B's log verbatim — same `origin_node_id` (A), same `origin_offset`
(A's offset).  B's log offset for that entry is B's own sequencing; it
does not change the record's identity.

This means:

- A log is a complete, auditable history of everything this store has seen.
- A node that acts as a relay (A → B → C) has B's log as evidence of relay.
- "Locally authored" vs "received via replication" is captured by whether
  `origin_node_id == this_node_id`, not by whether it appears in the log.
- There is no false distinction between a "replica write" and a "local write";
  both are writes to the store and both are logged.

### Verbs

Only side-effecting verbs are logged.

| Verb       | hash     | name     | Meaning |
|------------|----------|----------|---------|
| `put`      | required | null     | object now exists here; receivers should acquire it |
| `ln`       | required | required | name linked to hash; object must already be present |
| `rm`       | or null  | or null  | name or object removed |
| `nsync`    | null     | required | nsync found an anomaly with this name |
| `fsck`     | required | null     | object quarantined; this node no longer holds it |
| `conflict` | required | required | conflict detected; losing version preserved in lost+found |

**`put` and `ln` are always separate records.**  Any operation that ingests
content and links a name produces a `put` followed by a `ln`.  `ln` alone
means the object was already present.  This distinction is load-bearing for
receivers: a `put` is a signal to acquire the object; a `ln` assumes the
object is already available.

---

## Chunks

### Definition

A chunk is a pure function of a log interval:

```
chunk(node_id, start, end)
```

covering offsets `[start, end)` in `node_id`'s log.  The content is fully
determined by these inputs; no serialized artifact needs to be stored unless
transport requires it.

### Materialized format

```
chunk-<node_id>-<start>-<end>.tgz
  chunk.log           ← log lines [start, end) verbatim
  objects/<ab>/<62>   ← every object referenced by a `put` in chunk.log
```

Only `put` records require object inclusion.  Other records reference hashes
but assume the object arrived via an earlier `put`.

### Chunk hash

`BLAKE3(chunk.log text)` — computable without materializing the `.tgz`.

### Concatenation

Adjacent intervals concatenate:

```
chunk(N, 0, 500) + chunk(N, 500, 1000)  =  chunk(N, 0, 1000)
```

Append the `chunk.log` files; merge the `objects/` directories.

---

## The Peer Table

`.chaos/peers` — one line per known peer:

```
a1b2...node_id...   0-1847,2000-2341
c3d4...node_id...   0-923
```

Fields: `node_id`, `received_ranges`.

`received_ranges` is a **set of half-open intervals** of origin offsets that
have been received and applied from that node, in the form
`start-end[,start-end...]`, sorted and non-overlapping.  A contiguous entry
`0-1847` means all records with origin offsets 0 through 1846 have been
received.  Gaps (e.g. `0-100,200-300`) indicate missing ranges.

The peer table records what has been received and applied regardless of
transport.  Transport is orthogonal: the same peer may be reached via HTTP,
airdrop, or email on different occasions.  Transport addresses are a runtime
concern supplied by the operator, not stored in the peer table.

### Gap representation

When records arrive out of order — because different chunks travelled via
different transports with different latencies — gaps appear in the received
ranges.  For example, receiving chunks `[0,100)` and `[200,300)` from node A
produces the peer table entry:

```
a1b2...A...   0-100,200-300
```

The gap `[100,200)` is missing.  The node requests it explicitly (see
gap-filling below) and applies it when it arrives.  The peer table entry
becomes `0-300` once the gap fills.

---

## Record delivery and amplification

### Deduplication via identity

A record's identity is `(origin_node_id, origin_offset)`.  Before applying
a received record, a node checks its peer table: if the origin offset falls
within an already-received range for that origin node, the record is a
duplicate and is skipped.  This is O(1) per record.

### Amplification in a fully-connected group

With N mutual replicas, a record authored by A is sent to all N-1 peers by
whoever first has it.  Naively, each of those peers retransmits to all their
peers, producing O(N²) transmissions.  Deduplication prevents duplicate
*application*, but not duplicate *transmission* unless peers coordinate
before sending.

**For small groups (≤ ~10 nodes):** flood-with-deduplication is acceptable.
Each node sends everything it has that the peer hasn't acknowledged.  The
peer skips duplicates cheaply.  Wire cost is O(N²) per record; application
cost is O(N).

**For larger groups:** use **gossip with range exchange**.  Before
transferring records, two nodes exchange their peer tables.  The sender
computes the difference: records it has that the receiver is missing (based
on the receiver's declared ranges).  Only the missing records are transmitted.
This reduces wire cost to O(missing records) per sync session.

The gossip approach requires one round-trip of peer table exchange before
record transfer, which is acceptable for all transports except
write-only ones (email, airdrop to absent recipient).  For write-only
transports, include the sender's peer table in the chunk header so the
receiver can at minimum identify what the sender knew at send time.

---

## Gap handling

### Provisional application

Records are applied as they arrive, even if gaps exist in earlier ranges.
A record can be applied safely if:

- Its referenced objects are present (or enqueued in `.chaos/want`).
- Its LWW outcome is not sensitive to the missing range.

The second condition is the hard one.  A `ln` at origin offset 250 might
lose to a `ln` at origin offset 150 that is currently missing.  Rather than
block, apply the record **provisionally** and flag it for reconciliation.

Provisional records are noted in `.chaos/provisional`:

```
a1b2...A...  250   # provisionally applied; gap 100-200 outstanding
```

### Gap filling

When a gap is detected, the node adds the missing range to an explicit
**gap request list** (`.chaos/gaps`):

```
a1b2...A...  100-200
```

On the next sync with any peer that might have those records, the node
requests the missing range specifically.  Peers check their logs for records
with `origin_node_id == A` and `origin_offset` in `[100, 200)` and transmit
them.

### Reconciliation

When a gap fills, the node runs a reconciliation pass over its provisional
records:

1. Re-evaluate LWW outcomes for any name that has a provisional record
   and a newly-arrived record in the filled range.
2. If the outcome changes (a previously-provisional winner is now a loser),
   move the losing object to `lost+found/conflicts/` and apply the new winner.
3. Remove resolved entries from `.chaos/provisional`.

Reconciliation is idempotent: running it multiple times produces the same
result.

---

## Conflicts

### Detection

A conflict occurs when two `ln` records for the same name have different
hashes and neither's origin offset dominates the other at the time either
was written.  Detected during merge or reconciliation.

### Last-write-wins

Compare `(origin_offset, origin_node_id)` lexicographically:

```
(offset_a, node_a) > (offset_b, node_b)
  iff  offset_a > offset_b
  or  (offset_a == offset_b  and  node_a > node_b)
```

Total, deterministic, identical on all nodes without coordination.

### Preserving the loser

The losing object is hard-linked into:

```
.chaos/lost+found/conflicts/<local_offset>/<name>[~<origin_node_id>]
```

where `<local_offset>` is this node's log offset at detection time, and
`<name>` preserves the full relative path.  Multiple losing versions of the
same name are disambiguated with `~<origin_node_id>` suffixes.  Each entry
is a hard link to the losing object — inspecting it gives the losing bytes.

A `conflict` record is logged:

```json
["losing_hash", "photos/beach.jpg", "conflict", "this_node_id", 1847]
```

This makes the conflict part of the replicable record.  Peers who receive
it will also preserve the losing object.

### Repair

```sh
chaos conflicts                          # list unresolved
chaos conflicts show <name>              # diff winning and losing versions
chaos conflicts resolve <name> <hash>    # choose a version; emits ln
chaos conflicts resolve <name> --merge   # open in $MERGE_TOOL; emits put + ln
```

`chaos conflicts` is `find .chaos/lost+found/conflicts -type f`.

---

## Missing objects — the want mechanism

When a `ln` record arrives whose object is not present, or when `fsck`
quarantines an object, the hash is added to `.chaos/want` (one hash per
line).  Entries are removed when the object is received.

The want file is ephemeral, not logged, not replicated — it is a pull
channel for object recovery.  On sync, a node may share its want list:

```sh
chaos want | ssh peer chaos serve-wants | chaos apply --node $(cat .chaos/node-id)
```

`chaos serve-wants` reads hashes from stdin and emits `put` records for
matching objects, authored by the serving node.

---

## Bootstrap

```sh
# Record log length before syncing
OFFSET=$(wc -l < .chaos/log)
SOURCE_NODE=$(cat .chaos/node-id)

# Sync filesystem, preserving hard links (-H)
rsync -aH .chaos/ replica:.chaos/

# Apply records written during the rsync window
chaos log --from $OFFSET | ssh replica chaos apply --node $SOURCE_NODE

# Update replica's peer table for the source
ssh replica chaos peer-update $SOURCE_NODE 0-$(wc -l < .chaos/log)
```

`rsync -H` preserves hard links; namespace files arrive already linked to
their objects.  The log feed from `$OFFSET` covers the window during rsync.

---

## Commands

### `chaos log [--from N] [--tail N] [--count]`
Print log records.  `--count`: print total count and exit.

### `chaos apply --node <node_id>`
Read proto records from stdin; apply each; update peer table; queue gaps and
missing objects.  Skips records already present per peer table.

### `chaos sync --node <node_id> --source <url-or-path>`
Exchange peer tables with source; fetch and apply missing records.

### `chaos chunk [--from N] [--to M]`
Materialize a chunk `.tgz` to stdout for the given log interval.

### `chaos want`
Print the want list.

### `chaos serve-wants`
Read hashes from stdin; emit `put` records for matching objects.

### `chaos gaps`
Print outstanding gap requests.

### `chaos reconcile`
Re-evaluate provisional records; resolve any whose gaps have filled.

### `chaos conflicts [show <name>] [resolve <name> <hash|--merge>]`
List, inspect, and resolve conflicts.

### `chaos peer-update <node_id> <ranges>`
Update the peer table entry for `node_id` to `ranges` (e.g. `0-1847`).

### `chaos peers`
Print the peer table.
