# Shards and routing

## 1. What a shard is

A shard is a bounded search execution unit. It is not an AST subtree. It is not
necessarily a whole repository.

A shard contains a group of files and documents plus:

- source references;
- graph and text projection blocks;
- kind and token postings;
- structural columns;
- local statistics;
- links to exact CST data when needed.

The query engine opens shards, not individual database rows.

## 2. Current benchmark split

**Current benchmark behavior:** discovered files are sorted by path. The
benchmark groups 32 consecutive files into one preparation unit by default.
Within that unit, projections are separated by language.

The environment variable `AST_GREP_BENCH_SHARD_FILES` changes the file count.
The current value is an experiment setting, not the final public-service
policy.

## 3. Proposed production split

A production shard should:

- never cross a repository boundary;
- use one language and grammar fingerprint;
- cap file count;
- cap source bytes;
- cap node count;
- put a very large allowed file in its own shard;
- have a stable identity when its content does not change.

Byte and node caps matter more than one fixed file count. Thirty-two tiny files
and thirty-two large generated files are not equivalent.

The final sizes must come from benchmarks. Smaller shards improve selectivity
but add route and pack overhead. Larger shards save space but make false
positives more expensive.

## 4. Repository-local route index

**Current:** `ProjectionRouteIndex` maps these features to local shard IDs:

- runtime kind;
- one byte;
- a two-byte pair;
- a three-byte trigram.
- six-byte token grams in a per-shard Bloom filter;
- selective exact-terminal plus root-to-leaf kind paths in a per-shard Bloom
  filter.

Text lookup uses:

- one-byte postings for a one-byte term;
- pair postings for a two-byte term;
- intersection of all trigram postings for a longer term.

Lookup time depends on query length and posting sizes. It does not scan the
repository token vocabulary.

Structural candidates currently route by a safe inner or outer feature. For
example, `has(kind: call_expression)` routes to shards that contain that inner
kind. The shard-local graph then checks the relation.

Pattern routes intersect every required named terminal with the root kind.
For exact named terminals of at least six bytes that contain punctuation, the
route also checks a root-to-leaf kind-path fingerprint. This deliberately
targets selective literals such as `[hello]`; indexing every identifier path
made route catalogs too large. The shard-local projection performs the full
terminal-path join for every supported pattern before exact verification.

## 5. Missing global route

**Current limitation:** the public-search benchmark considers repositories in
manifest order. It does not have a global index that can skip unrelated
repositories before opening their local metadata.

This is acceptable for 14 repositories. It is not acceptable for one million.

**Proposed:** build a global index of indexes:

```text
(generation, language, feature type, feature value) -> sorted shard IDs
```

Feature types include:

- language;
- kind;
- byte, pair, and trigram;
- repository or tenant scope;
- optional structural signature;
- optional ranking buckets.

Route segments are immutable and delta-compressed. An LSM-style set of
segments can support updates, tombstones, and later compaction.

## 6. Broad queries

A query for `a` can appear in almost every shard. No index can avoid the cost
of returning every exact occurrence when the user asks for all of them.

The first-page path is different:

1. represent a very common feature as `AllShards` or a high-frequency marker;
2. find a rarer feature in the same query;
3. rank the remaining shards;
4. open shards until 20 exact matches are found;
5. return a cursor for more results.

For `a AND "[hello]"`, the planner should route by `[hello]`. Intersecting an
explicit million-entry posting for `a` adds no value.

If `a` is the only feature, the route can be all shards. The service then uses
ranking and pagination. An exhaustive export is proportional to total output
and can run as an asynchronous job.

## 7. Candidate shard versus opened shard

A global candidate shard is cheap metadata. An opened CST shard can require
disk I/O, decompression, and exact verification.

The desired flow is:

```text
global candidates
  -> local graph/text rejection
  -> CST opens
```

The local projection should prove that a shard has at least one strong node
candidate before the engine opens canonical CST data.

For arbitrary ast-grep rules, the router cannot guarantee that every candidate
shard has a final match without duplicating the full matcher in the index. The
practical contract is:

- 100% recall;
- very high CST-shard precision for supported fast paths;
- an explicit fallback for rules that cannot be indexed safely.

## 8. Routing order

The planner should use the most selective safe posting first. Cardinality
statistics guide this choice.

Example:

```text
language = TypeScript: 8,000,000 shards
kind = call_expression: 6,000,000 shards
trigram "[he": 12,000 shards
trigram "hel": 8,000 shards
scope = public and non-archived: 9,000,000 shards
```

The engine starts with `"hel"`, intersects the other `[hello]` trigrams, then
applies language and scope. It does not first materialize eight million
TypeScript shard IDs.

## 9. Million-repository scale test

We do not need one million cloned repositories to test router complexity.

Use real shard summaries and duplicate them under distinct repository and
shard IDs. Then test one million synthetic repository entries.

**Proposed acceptance criteria:**

- selective global route under 50 ms p95;
- a selective negative query opens zero repository CST indexes;
- first-page shard count stays bounded as repository count grows;
- one repository update does not rebuild the complete global index;
- result parity remains 100%;
- route work depends on posting sizes, not total repository count.

## 10. Lessons from existing code search

grep.app, GitHub code search, Sourcegraph, and Zoekt feel fast because their
normal selective path uses an inverted index. They do not start by reading
every source file for each query.

The useful design lessons are:

- index small text atoms such as trigrams;
- store sorted postings for those atoms;
- intersect rare postings before opening file content;
- split the corpus into bounded shards;
- keep route data hot;
- rank and paginate results;
- run the final regex only on narrowed candidates;
- distribute independent shards across workers.

Their exact private implementations can change. This project depends on the
design principles, not on an assumption about one service's internal code.

ast-grep adds syntax features that a text-only index does not have:

- kind postings;
- token-to-node positions;
- parent and interval graph data;
- sibling and field edges;
- exact syntax pattern verification.

The text index and graph index work together. Text finds a small region. Graph
data maps that region to relevant syntax nodes. The exact matcher checks the
remaining semantics.
