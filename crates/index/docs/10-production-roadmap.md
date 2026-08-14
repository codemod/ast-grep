# Production roadmap

## 1. Priority rule

The product goal is fast first-page syntax search across one million indexed
repositories. Optimize the path that avoids opening repositories and CST data.

Impact and cost use a 1-to-5 score:

- impact 5: required for the product goal;
- impact 1: small improvement;
- cost 5: large new subsystem or high correctness risk;
- cost 1: small contained change.

## 2. Improvement table

| Order | Improvement | Example | Why it matters | Impact | Cost |
|---:|---|---|---|---:|---:|
| 1 | Global shard router | `"[hello]" -> 43 shards` across one million repos | Removes sequential repository fan-out | 5 | 4 |
| 2 | Rarest-feature planning | Use `"hel"` before common kind `call_expression` | Avoids huge postings and unnecessary intersections | 5 | 2 |
| 3 | Shard-local structural proof | Prove string token is inside the exact console call shape | Prevents the 21,742-candidate negative outlier | 5 | 4 |
| 4 | Batched interval joins | Join `program` intervals with import and use postings | Replaces repeated ancestor and subtree walks | 5 | 3 |
| 5 | Regex literal planner | Extract `TODO` and `FIXME` from `TODO.*FIXME` | Makes regex approach trigram-search speed | 4 | 2 |
| 6 | Imported-name text join | Join import and identifier postings by token ID | Speeds the import-usage rule with exact equality candidates | 4 | 3 |
| 7 | Global structural signatures | `(program, has, import_statement) -> shards` | Rejects relation-free shards before local graph reads | 4 | 3 |
| 8 | Compact route catalog | Memory-map binary route segments and generation header | Reduces process-open latency | 4 | 3 |
| 9 | Byte and node bounded shards | Split a large generated file into its own shard | Bounds false-positive read cost | 4 | 2 |
| 10 | Column and posting compression | Delta-code ranks, offsets, and shard IDs | Keeps the index near the storage target | 3 | 3 |
| 11 | Reader leases and reclamation | Retain current, previous, and pinned generations | Stops unbounded cloud disk growth | 3 | 4 |
| 12 | Exact index-only fast paths | Emit a proven kind/direct-edge match without `RuleCore` | Removes verifier cost for supported rules | 3 | 4 |

## 3. Next best action

Build the global router before adding many more leaf optimizations.

Reason:

- the current benchmark opens repositories in manifest order;
- one million repositories make that fan-out the dominant failure;
- the crate already has local kind and text shard routes;
- those route summaries are the right input to a global index;
- a synthetic million-repository test can validate the design quickly.

The first global route version needs only:

- generation pinning;
- language postings;
- kind postings;
- byte, pair, and trigram postings;
- scope bitmap intersection;
- delta-compressed shard IDs;
- cardinality statistics;
- ranked page-size search.

## 4. Phase A: global route spike

Build an immutable route segment format over synthetic one-million-repository
shard summaries.

Test:

- selective positive literal;
- selective negative literal;
- broad one-byte term;
- kind-only query;
- kind plus rare literal;
- relation routed by inner kind;
- repository and CODEOWNER scopes;
- one repository update plus tombstone;
- segment compaction.

Pass conditions:

- route p95 under 50 ms;
- no total-repository scan for selective features;
- no CST open for a selective negative literal;
- stable results across segment levels;
- update does not rebuild all route data.

## 5. Phase B: false-positive reduction

Use the TypeScript selective-console query as the main adversarial case:

```yaml
rule:
  pattern: 'console.log("[hello]", $$$ARGS)'
```

Projection schema 9 now implements these proof steps:

1. rare text maps to token ranks;
2. token ranks map to enclosing expression ranks;
3. root kind and terminal sequence narrow the shape;
4. argument position narrows the string location;
5. only remaining candidates reach `RuleCore`.

The pinned-corpus result is `21,742 -> 0` verified candidates and about
`242 MB -> 0` query bytes, with exhaustive parity green. The next work in this phase is
to generalize compact path summaries beyond selective punctuated literals
without recreating the rejected 1.9529-times storage design.

## 6. Phase C: relation joins

Replace per-candidate walks with grouped joins:

- `has`: outer intervals joined to inner postings;
- `inside`: interval stabbing or active-interval sweep;
- direct relation: parent posting join;
- field relation: parent and field join;
- siblings: parent-group ordered join;
- until-kind: barrier interval join.

Start with TypeScript import usage because it combines:

- root `inside`;
- nested `has`;
- `stopBy: end`;
- shared metavariable text equality.

## 7. Phase D: hosted control plane

Add the database schema and services for:

- repositories and active snapshots;
- route generations;
- shard object metadata;
- access scope bitmaps;
- CODEOWNERS materialization;
- indexing jobs;
- result enrichment.

Keep search workers database-light. Resolve scope once, then execute on binary
route and leaf data.

## 8. Phase E: serving and pagination

Add:

- long-lived workers;
- memory-mapped route segments;
- bounded shard concurrency;
- keyset cursors;
- ranking;
- per-query byte and candidate budgets;
- cache metrics;
- asynchronous exhaustive exports.

Measure time to first result, time to page 20, and CST-shard precision. Average
latency alone is not enough.

## 9. Supported fast-path matrix

Publish a clear capability table. Example:

| Rule feature | Global route | Local exact proof | Fallback |
|---|---|---|---|
| `kind` | Yes | Yes | CST posting traversal |
| required literal regex | Yes | No, regex verifies | source range regex |
| regex with no required literal | Broad | No | scoped source scan |
| simple pattern | Kind and text | Some shapes | `RuleCore` |
| direct `inside` or `has` | Related kind/signature | Parent join | `RuleCore` |
| unbounded `inside` or `has` | Related kind/signature | Interval join | `RuleCore` |
| kind-only `stopBy` | Barrier signature | Barrier join | `RuleCore` |
| arbitrary stop rule | Conservative | Usually no | `RuleCore` |
| metavariable equality | Token join when proven | Some rules | `RuleCore` |
| complex negation | Positive features only | Only exact inner proof | `RuleCore` |

This makes performance predictable without weakening semantics.

## 10. Stop conditions

Do not keep an optimization when it:

- breaks parity;
- makes a selective query scale with all repositories;
- hides storage bytes;
- requires a full transitive relation closure;
- makes incremental updates rebuild the global index;
- makes the common first page slower for a small storage saving;
- produces an incomplete result without an explicit status.
