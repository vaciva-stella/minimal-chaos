# table-crdt: a lattice-based CRDT for ordered, primary-keyed record files

## 1. Purpose and scope

This document specifies a CRDT for a family of file formats based on
newline-delimited JSON records:

```
[field0, field1, ...]
[field0, field1, ...]
...
```

Each record is a JSON array. One field is the **primary key** and uniquely
identifies the record. The **order of lines is semantically meaningful** — it is
the intended presentation order of the records.

The motivating instance is a **photo gallery** stored in content-addressable
storage:

```
[photo1_hash, ...]
[photo2_hash, ...]
...
```

where the photo's content hash is the primary key and the line order is the
gallery's display order.

Users can **add**, **delete**, **edit**, and **reorder** records. The underlying
store is git-like: each version of a file is content-addressed, and versions form
a Merkle DAG. Whenever a file has more than one successor that must be combined,
the CRDT supplies a deterministic **merge**.

### Design goals

- **The file is the order.** On disk, a gallery is exactly an ordered list of
  records — nothing else. No position metadata, no sidecar, no provenance fields.
- **Determinism.** Two parties merging the same two parents produce a
  byte-identical result (after canonical serialization), so the Merkle DAG does
  not diverge spuriously.
- **Identity is content.** Primary keys are content hashes; identity is content.
  (See §3 for what changes if this precondition is relaxed.)
- **Order is subordinate to existence.** Ordering facts only apply to records
  that are alive on both sides of a merge.
- **No silent loss without notice.** Any merge that drops part of a user's
  input warns that user; they may inspect history and reinstate their intent.

---

## 2. Two-level structure

There are two distinct Merkle structures.

### 2.1 The Merkle-list (history)

The commit history is materialized as its own record list, the **Merkle-list**:

```
[file0_hash, null,      timestamp0]
[file1_hash, pred_hash, timestamp1]
...
[fileN_hash, pred_hash, timestampN]
```

- `(file_hash, pred_hash)` is the primary key of a Merkle-list record.
- `pred_hash` references the **history predecessor** (the commit this one was
  built on / merged from).
- The list is the causal chain of commits.
- `timestamp` is **honest**: it records the time at which the modifications in
  that commit were made. Timestamps are **not** forced to be monotonic along the
  list — a commit forked from an old ancestor and merged forward may carry a
  timestamp later than commits already in the history. The Merkle-list is ordered
  **topologically** (by the DAG), and the timestamp is an *attribute used for
  arbitration*, never an ordering output.

### 2.2 The gallery files (data)

Each gallery version is a plain newline-delimited record list. Ordering is
represented **only** by line order. The "follows" edges used during merge (§5)
are a merge-time artifact, reconstructed by diffing against the common ancestor
and discarded after use. Nothing about ordering is persisted beyond the line
sequence itself.

---

## 3. Identity, and the content-hash precondition

Because primary keys are **content hashes**, "same key ⇒ same record" is a
theorem enforced by the storage layer, not a rule imposed on users. Two
consequences:

- **ABA is impossible.** A photo cannot be deleted and replaced by a *different*
  record reusing its key, because the key *is* the content. Re-adding an
  identical photo is idempotent and intended. No birth-id or lifeline tracking is
  required.
- **Delete-then-re-add of the same photo is indistinguishable from
  never-deleting it, and that is correct** — a gallery cares only that a photo is
  present and where, not about its deletion history.

> **Precondition.** This design assumes primary keys are content-derived (or
> otherwise collision-proof). If a downstream format keys records by a
> **user-assigned** value (slug, filename, caption), accidental key reuse
> reintroduces the ABA problem: a user deletes record `sunset`, later adds a
> *different* record also named `sunset`, and a concurrent reorder of the
> original would be misapplied to the new one. Supporting user-assigned keys
> requires a per-record **birth-id** (minted fresh on each add) so that identity
> is the lifeline, not the key. That machinery is intentionally **out of scope**
> here; with content-hash keys it is unnecessary.

---

## 4. Commit protocol and merge reduction

To propose a new gallery, the user specifies the **predecessor** hash their work
was based on.

- If the predecessor is the current **tip** of the Merkle-list, the new commit is
  appended directly.
- Otherwise, the proposal forked from an older commit. Generate a candidate by
  **merging up the chain**: starting at the fork point, repeatedly merge the
  user's branch against each subsequent commit toward the tip. Each step is a
  binary merge.

### Binary merge of A and B

Every binary merge is a **3-way merge** against the **common ancestor**. In the
chain-merge, when folding the user's branch against a history commit B, the
ancestor is the shared predecessor `pred(B)` (equivalently `pred(A)`), fetched
cheaply from the Merkle-list.

The merge has two phases, in order:

1. **Existence merge (adds/deletes).** Determine which records are alive in the
   result. This is computed by 3-way diff:
   - `present(A) \ present(ancestor)` = A's adds; `present(ancestor) \ present(A)`
     = A's deletes; likewise for B.
   - Reconcile under the chosen existence policy (§6). The result is the set of
     records alive in the merge.
2. **Order merge (reorderings).** For records alive **on both sides**, reconcile
   line order (§5). Ordering facts referencing a record that lost the existence
   phase are void.

Existence is primary; order is subordinate.

### Determinism and the comparator

When the order or existence phase must choose between two competing assertions,
it uses this comparator over the **commits** that assert them (never wall-clock
alone, never the internal representation):

1. **Causal order where it exists.** If one commit is an ancestor of the other,
   the descendant is "later" and wins (it saw the other assertion and still made
   its own).
2. **For concurrent commits** (the usual case at a merge — neither reaches the
   other), the one with the **later honest timestamp** wins.
3. **Tie-break** on equal timestamps by **higher `file_hash`** (deterministic,
   already unique, already the key).

This guarantees two independent merges of the same two parents are
byte-identical.

---

## 5. Order merge: the seven conflict cases

Ordering is reconciled via the **follows relation**. A move is modeled not as a
new edge but as a **diff of adjacencies**: removing the edges at a record's old
position and adding edges at its new position. Two concurrent edits commute when
no node ends up with two *different* asserted predecessors/successors; the merge
is constructed as a sequence (so it cannot cycle) and any underdetermined gap is
healed deterministically and tie-broken by hash.

The following seven cases are exhaustive for two sides A, B against an ancestor,
restricted to records alive on both. They double as the **test suite**: each is a
`(ancestor, A, B) -> expected` fixture.

Notation: galleries are written as comma-separated photo keys, e.g. `p1,p2,p3,p4`.

### Case 1 — Disjoint moves (non-overlapping neighborhoods)
The two sides edit separate regions; their adjacency diffs do not share a node.
**Resolution:** apply both. **Astonishment:** none — this case *must* just work.

```
ancestor: p1,p2,p3,p4
A:        p2,p1,p3,p4     (swap front pair)
B:        p1,p2,p4,p3     (swap back pair)
expected: p2,p1,p4,p3
```

### Case 2 — Identical move (both sides agree)
Both sides move the same record to the same place.
**Resolution:** apply once (idempotent). **Astonishment:** none.

```
ancestor: p1,p2,p3,p4
A:        p1,p3,p2,p4
B:        p1,p3,p2,p4
expected: p1,p3,p2,p4
```

### Case 3 — Divergent move of the same record
The same record is moved to two different places.
**Resolution:** comparator (§4) picks the winning side; the loser's move is
dropped. **The losing user is warned.** **Astonishment:** moderate — a reorder is
silently undone, but it is low-stakes and fully recoverable from history.

```
ancestor: p1,p2,p3,p7
A:        p1,p3,p2,p7     (move p3 after p1)        -- timestamp tA
B:        p1,p2,p7,p3     (move p3 after p7)        -- timestamp tB
expected (tB later):  p1,p2,p7,p3   ; warn author of A
expected (tA later):  p1,p3,p2,p7   ; warn author of B
```

### Case 4 — Move whose anchor neighbor is concurrently deleted
One side moves a record next to an anchor that the other side deletes.
**Resolution:** heal — re-anchor the moved record to the deleted anchor's
surviving predecessor (the move is honored as "to that *slot*"). **Astonishment:**
moderate; depends on whether "after p1" means "after that photo" or "at that
position." This design treats it as the **slot**.

```
ancestor: p1,p2,p3,p4
A:        p1,p3,p2,p4     (move p3 to follow p1)
B:        p2,p3,p4        (delete p1)
expected: p3,p2,p4        (p3 takes p1's vacated slot at the head)
```

### Case 5 — Move of a record that is concurrently deleted
One side reorders a record; the other deletes it.
**Resolution:** the existence phase decides the record's fate first. Under
**remove-wins** (§6) the record is gone and the move vanishes with it; under
add-wins the record survives and the move applies. Either way, **if the move is
lost the reordering user is warned.** This is the classic modify/delete conflict.
**Astonishment:** high — this is the case humans most want to know about, which is
why the warn-on-loss policy (§6) matters most here.

```
ancestor: p1,p2,p3,p4
A:        p1,p3,p2,p4     (move p3)
B:        p1,p2,p4        (delete p3)
expected (remove-wins): p1,p2,p4   ; warn author of A (move lost)
expected (add-wins):    p1,p3,p2,p4
```

### Case 6 — Two inserts at the same slot
Both sides insert a (different) new record after the same anchor.
**Resolution:** both survive; order the two newcomers by the comparator. No photo
is lost, only the relative order of the two new ones is arbitrated.
**Astonishment:** low — both photos appear, which is what matters.

```
ancestor: p1,p2
A:        p1,pX,p2        (insert pX after p1)   -- timestamp tA
B:        p1,pY,p2        (insert pY after p1)   -- timestamp tB
expected (tB later): p1,pY,pX,p2
expected (tA later): p1,pX,pY,p2
```

### Case 7 — Contradictory adjacent swap (cycle attempt)
Each side asserts the opposite direction of the same adjacency.
**Resolution:** the merge is built as a sequence, so the two edges cannot both be
applied (that would cycle); the comparator picks one direction and the other is
dropped. **The losing user is warned.** **Astonishment:** low-moderate; one swap
wins, the only coherent answer.

```
ancestor: p1,p2,p3
A:        p2,p1,p3        (p1 follows p2)
B:        p1,p2,p3        ... vs an A that wants the reverse:
-- concretely, A: p2,p1,p3  and  B leaves p1,p2 but asserts p2 after p1
expected: comparator picks the winning direction; warn the loser
```

> Cases **3, 5, and 7** are the ones where input is dropped, and therefore the
> ones that trigger a user warning (§6). Cases **1, 2, 4, 6** lose nothing the
> user authored (case 4 only relocates within an intended slot; case 6 keeps both
> inserts).

---

## 6. Policies

### 6.1 Existence: add-wins vs remove-wins
The existence phase needs one toggle for **delete vs concurrent
edit/reorder/re-add of the same record**:

- **add-wins (observed-remove):** concurrent activity keeps the record; a delete
  only removes the versions it observed.
- **remove-wins:** deletion dominates.

For a gallery, either is defensible. Whichever is chosen, it must be applied
deterministically and identically on both sides of a merge.

### 6.2 Loss notification (blanket policy)
**Any time part of a user's input does not survive a merge, that user is warned.**
The merge still completes and produces a single deterministic result (the CRDT
never blocks), but the affected user is notified that some of their intent — a
move, a swap, or an edit lost to a concurrent delete — was not reflected. They
are free to inspect the history (the Merkle-list makes this navigable) and
reinstate their intentions with a new commit.

This converts the "surface vs auto-resolve" question into a uniform rule:
**always auto-resolve to a deterministic result, and always warn on loss.** It
applies most importantly to cases 3, 5, and 7.

---

## 7. Determinism checklist

For two parties to compute byte-identical merges:

- **Canonical serialization** of records and files (stable JSON: sorted object
  keys, normalized numbers, fixed whitespace, fixed line terminator).
- **Canonical comparator** (§4): causal order, then honest timestamp, then
  `file_hash`. No reliance on wall-clock alone, map iteration order, or the
  internal pred/succ representation.
- **Canonical gap-healing and newcomer ordering**: ties broken by record key
  (content hash), so direction of internal modeling is invisible in output.
- **3-way against the true common ancestor**, fetched from the Merkle-list, every
  merge — never a 2-way merge of bare files.

---

## 8. Out of scope / future

- **User-assigned primary keys** (birth-id machinery, §3).
- **Field-level edit conflicts** within a record (LWW vs multi-value registers).
  The gallery's records are effectively immutable given content-hash keys; a
  format with mutable non-key fields would add per-field register merges as a
  third phase after existence and before/independent of order.
- **Tombstone garbage collection** using common-ancestor reachability (an edge or
  deletion that is stable across the relevant history can drop its provenance).
