# Graph relations

## 1. Graph model

The stored CST is a tree with extra navigation edges. The projection exposes
it as compact columns.

For each node, useful fields are:

- preorder rank;
- parent rank;
- exclusive subtree-end rank;
- previous and next sibling rank;
- runtime kind;
- field ID on the parent edge;
- start and end byte;
- named, missing, error, and extra flags.

Kind and token indexes map a feature to sorted node ranks.

## 2. Preorder intervals

For node `A`, its subtree is:

```text
[A.rank, A.subtree_end)
```

Node `A` is a strict ancestor of node `B` when:

```text
A.rank < B.rank < A.subtree_end
```

This stores one end rank per node. It does not store every ancestor-descendant
pair.

## 3. Fast `has`

Suppose:

- `A` is the sorted posting of possible outer nodes;
- `B` is the sorted posting of possible inner nodes.

For each outer node, binary-search `B` for the first rank after the outer rank.
The outer node has a matching descendant if that rank is less than
`subtree_end`.

Complexity:

```text
O(A log B)
```

If both postings are processed together in rank order, a two-pointer interval
join can use:

```text
O(A + B)
```

Example:

```yaml
rule:
  kind: type_declaration
  has:
    kind: struct_type
```

The engine intersects `type_declaration` intervals with `struct_type` ranks.
It does not visit every descendant of every type declaration.

## 4. Fast `inside`

`inside` is the reverse query. For each candidate inner rank, find active outer
intervals that contain it.

Useful implementations are:

- a sorted sweep with a stack of active outer intervals;
- an interval-stabbing index;
- a merge join grouped by document.

The current projection also stores parent links. It can walk ancestors exactly,
but a posting interval join is better for large non-neighbor candidate sets.

## 5. Direct parent and field relations

For a direct relation, the parent link is enough:

```text
inner.parent == outer.rank
```

For a field relation, also check:

```text
inner.field_id == requested_field_id
```

Both checks are constant time for one candidate node. The total query still
depends on the number of candidate nodes.

## 6. Sibling relations

Immediate `precedes` and `follows` use stored sibling links. One edge lookup is
constant time.

Unbounded sibling search can follow the chain, or it can join sorted children
within one parent group. The latter is better when both sides already have
postings.

The canonical arena also preserves Tree-sitter's observable and raw sibling
semantics. Anonymous punctuation and missing nodes can change which sibling an
ast-grep relation observes. Exact verification must use the correct edge type.

## 7. `stopBy`

`stopBy` changes traversal semantics:

- neighbor: inspect only the immediate relation;
- end: continue through the complete direction;
- rule: stop when a barrier rule matches.

For a kind-only barrier, the projection can use barrier kind postings.

For ancestor search:

1. find candidate ancestors;
2. find the nearest matching ancestor;
3. find the nearest barrier ancestor;
4. accept only when the match is reached before the barrier, with ast-grep's
   inclusive stop semantics.

For descendant search, each barrier node hides its descendant interval. The
join can subtract or skip those hidden ranges instead of walking every node.

A complex barrier rule may need exact verification. The candidate planner must
widen when it cannot prove the barrier from indexed fields.

## 8. Current relation execution

**Current:** the projection stores all core graph columns and can expand
ancestors, descendants, and siblings. It supports neighbor, unbounded, and
until-kind distances. It also has an `exact_proof` path for supported candidate
expressions.

Some exact proof paths still walk parent chains or subtree ranges for each
candidate. The next optimization is to replace repeated walks with batched
posting joins. The data model already supports this change.

## 9. Why not store transitive closure

A full ancestor-descendant posting stores every pair:

```text
(ancestor, descendant)
```

Its size can be `O(N * depth)`. Deep or repetitive trees make it too large.
It also makes file updates expensive.

Preorder interval storage is `O(N)`. It supports the same containment test with
binary search or a merge join. This is the preferred base representation.

## 10. Optional structural signatures

**Proposed:** add small selective signatures to the global or shard route:

```text
(outer kind, relation, inner kind, optional field) -> shard IDs
```

Example:

```text
(program, has, import_statement) -> shards
```

This can reject shards before local graph data is opened. It is useful for
common relational queries.

Do not create every possible kind pair. Store only signatures that are cheap to
build and useful in observed queries. Otherwise storage grows combinatorially.

## 11. Graph query metrics

Record these values for each relation stage:

- outer posting size;
- inner posting size;
- barrier posting size;
- interval comparisons;
- parent or sibling edges read;
- candidate nodes before and after the join;
- exact verifier calls;
- shards rejected without CST access.

These values show whether a rule benefits only from kind narrowing or from a
real graph-index join.
