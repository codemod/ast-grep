# Performance and benchmarks

## 1. How to read these numbers

The measurements below come from different experiments. They do not describe
one frozen implementation.

Do not compare two numbers unless they use the same:

- commit;
- corpus revision;
- query rule;
- first-page or exhaustive mode;
- process-open or warm mode;
- cache and power state;
- storage accounting method.

All parity checks compare match counts and stable range fingerprints with the
normal Tree-sitter ast-grep path.

## 2. Performance targets

**Goal for indexed search:**

- common warm first page under 100 ms;
- harder warm first page under 500 ms;
- global selective route under 50 ms p95;
- about 2 times source bytes or less;
- 100% result parity;
- no full-repository or full-corpus scan for a selective query.

Cold build is offline. It should be fast and bounded, but it is not part of
interactive query latency.

## 3. Historical VS Code baseline

**Measured on 2026-08-12:** the first persisted-CST fallback was a negative
result for the design as implemented then.

- repository: VS Code at `4999f77f384eb24c439fa67188b09af442c2c473`;
- source: 192,328,622 bytes;
- nodes: 45,190,607;
- canonical storage: 3,879,889,921 bytes;
- storage ratio: 20.17 times source;
- query path: persisted CST fallback without useful projections;
- exhaustive indexed search: about 5.0 to 6.5 times slower than reparsing
  baseline for the five tested rules.

This path examined 35,022,235 TypeScript candidate nodes for each rule and read
about 3.0 GB. It proved that "store the CST, then scan it" was not enough.

It did not reject persistent indexing. It rejected the row-heavy format and
sequential candidate path.

## 4. Architecture spikes

The next spikes isolated the hypotheses.

| Spike | Source-inclusive storage | Cold build | Selective exhaustive geometric mean | First-result p95 | Result |
|---|---:|---:|---:|---:|---|
| No index scanner | 0.00x | none | 3,475 ms | 21.6 ms | Baseline |
| File text postings | 1.20x | 3.30 s | 1,399 ms | 21.2 ms | Kept |
| Positional text and graph joins | 2.73x | 35.42 s | 1,184 ms | 29.8 ms | Kept |
| Direct stored-CST verification proof | 3.62x projected | 132.05 s | 38.4 ms | 2.37 ms | Latency proof; build rejected |

Main lessons:

1. File-level trigrams cut selective exhaustive time by about 59.8%.
2. Position-to-tree joins improved relation-heavy import usage by 2.20 times
   over file text alone.
3. Direct node verification without reparse improved selective query latency
   by 30.8 times over the graph-text spike and 90.4 times over the scanner
   baseline.
4. The row-oriented CST builder was too slow and large. Its cold build failed
   the spike gate. A compact direct layout was still required.

These are hypothesis results, not production service claims.

## 5. Wide-tree bug result

The 132-second build led to a focused investigation. A sibling-link algorithm
was quadratic for wide parents.

**Measured after the fix:**

- 10,000 sibling nodes: about 25.46 s to about 0.01 s;
- 583,723-node TypeScript file: about 48 ms to build its document;
- same file: about 276 ms through the projection pipeline.

This fixed a real indexing bug. It does not remove all remaining ingestion
costs.

## 6. Public corpus

**Measured on 2026-08-13:**

- 14 pinned public repositories;
- 7 languages: JavaScript, TypeScript, TSX, Rust, Python, Go, and Java;
- source: 1,178,582,796 bytes;
- index: 1,845,309,160 bytes;
- storage ratio: 1.5657 times source;
- 21-query first-page matrix;
- 7 exhaustive parity rules;
- all checked parity results passed.

The aggregate warm first-page p50 was 6.86 ms. The aggregate reported warm p95
was 281.38 ms. This aggregate hides one severe outlier and must not be used
alone.

Process-open first-page p50 was 761.73 ms and p95 was 1,432.23 ms across the
reported samples. The selective-console outlier reached 18.69 seconds. A hosted
service should use long-lived workers and keep route catalogs warm.

### First-page details

Page size was 20.

The table below is the historical projection-schema-8 baseline. Its
`Shards opened` column was produced by a telemetry bug that counted query-plan
steps. Candidate, byte, match, and timing values remain useful; shard counts do
not. Schema 9 reports `routed`, `consulted`, and `with candidates` separately
from executor metrics.

| Query | Warm p50 | Warm p95 | Matches | Candidates | Shards opened |
|---|---:|---:|---:|---:|---:|
| JavaScript `kind: identifier` | 0.10 ms | 8.44 ms | 20 | 20 | 1 |
| TypeScript `kind: identifier` | 0.98 ms | 41.50 ms | 20 | 20 | 1 |
| Rust `kind: identifier` | 3.21 ms | 5.62 ms | 20 | 20 | 1 |
| Python `kind: identifier` | 0.06 ms | 0.67 ms | 20 | 20 | 1 |
| Go `kind: identifier` | 0.05 ms | 0.25 ms | 20 | 20 | 1 |
| Java `kind: identifier` | 0.05 ms | 0.29 ms | 20 | 20 | 1 |
| JavaScript `console.log($$$ARGS)` | 5.01 ms | 13.35 ms | 20 | 34 | 2 |
| TypeScript `console.log("[hello]", $$$ARGS)` | 5,767.62 ms | 6,418.95 ms | 0 | 21,742 | 21 |
| TypeScript `console.log($$$ARGS)` | 5.78 ms | 59.27 ms | 20 | 30 | 2 |
| Rust `pub use $PATH;` | 72.85 ms | 96.68 ms | 20 | 20 | 5 |
| Python async function pattern | 6.86 ms | 16.88 ms | 20 | 22 | 9 |
| Go import path relation | 0.80 ms | 48.70 ms | 20 | 20 | 14 |
| Java static import | 10.26 ms | 27.80 ms | 20 | 615 | 15 |
| TypeScript `TODO.*FIXME` | 206.12 ms | 281.38 ms | 20 | 77 | 3 |
| Rust `unsafe.*transmute` | 19.91 ms | 28.85 ms | 20 | 20 | 2 |
| Python `TODO|FIXME` | 1.07 ms | 1.73 ms | 20 | 20 | 1 |
| TypeScript import usage | 2.86 ms | 43.90 ms | 20 | 65 | 3 |
| Rust public function relation | 6.64 ms | 9.50 ms | 20 | 20 | 2 |
| Python module function relation | 0.87 ms | 1.54 ms | 20 | 20 | 2 |
| Go struct type relation | 2.93 ms | 48.06 ms | 20 | 20 | 14 |
| Java public method relation | 3.75 ms | 20.74 ms | 20 | 20 | 15 |

The TypeScript selective-console negative query read 241,774,975 bytes, visited
all 14 repository readers, and verified 21,742 candidates. The old report's
claim that it opened 21 shards was incorrect.

### Structural-path redesign result

Projection schema 9 was rebuilt over the same pinned 14 repositories and the
selective-console query was rerun with exhaustive Tree-sitter parity enabled.

| Metric | Schema 8 | Schema 9 |
|---|---:|---:|
| Exact matches | 0 | 0 |
| Candidates verified | 21,742 | 0 |
| Bytes touched | 241,774,975 | 0 |
| Repositories with query work | 14 | 0 |
| Routed shards | not measured correctly | 0 |
| Consulted shards | not measured correctly | 0 |
| Warm p50 | 5,767.62 ms | 0.29 ms |
| Exhaustive indexed query | 5.94 s | 0.22 ms |
| Index/source ratio | 1.5657 | 1.7411 |

The schema 9 measurement used five warm samples. Its warm p95 was 177.83 ms
because the first in-process query lazily loaded route data; subsequent samples
were sub-millisecond. One process-open sample was 21.83 seconds because the
harness opens 14 independent JSON repository catalogs. That is startup/catalog
work, not shard search work, and remains a production blocker for a global
service. A compact global catalog and long-lived workers are still required.

The storage increase is the price of exact named-leaf token postings and
selective structural route summaries. An unrestricted path Bloom experiment
reached a 1.9529 ratio and was rejected; schema 9 only places exact named,
punctuated terminals of at least six bytes in the repository-local path
summary.

### Exhaustive details

| Query | Indexed exhaustive time |
|---|---:|
| TypeScript selective console pattern | 5.94 s |
| Rust public use pattern | 0.76 s |
| Python async function pattern | 0.47 s |
| Go import path relation | 5.93 s |
| Java static import pattern | 13.35 s |
| TypeScript required-literal regex | 0.31 s |
| TypeScript import usage relation | 14.11 s |

These exhaustive times do not multiply by repository count in a simple way.
A million-repository service must route globally before it opens repositories.
Without that router, however, current sequential fan-out would be unacceptable.

## 7. Why speedup varies

Speedup depends on four main quantities:

1. feature rarity;
2. false-positive candidate count;
3. bytes opened for each candidate shard;
4. final result count.

A rare kind or literal can select one small posting and return 20 matches. A
negative structural pattern can share all of its text and kinds with thousands
of non-matching nodes. The latter spends most of its time in exact verification.

This explains results that vary from a small speedup to tens of times faster.
It also explains why no general 200-times claim is valid. A broad query has an
output and posting-read lower bound. A selective exact fast path can exceed
200 times on one corpus, but that is a query result, not an engine constant.

## 8. Complexity legends

- `R`: repositories in the complete catalog;
- `Z`: shards selected by global routing;
- `F`: files in selected shards;
- `N`: nodes in selected files;
- `P`: entries read from selected postings;
- `C`: nodes sent to exact verification;
- `A`: outer relation candidates;
- `B`: inner relation candidates;
- `M`: results returned;
- `Qregex`: exact regex cost for one candidate range;
- `Qpattern`: exact pattern cost for one candidate node.

The production objective is to remove `R`, `F`, and `N` from the normal
selective-query path. Work should depend on small `Z`, `P`, `C`, and `M` values.

## 9. Required false-positive benchmark

Create many shards that contain all required kinds and text but no exact match.
For example, store many call expressions that contain `console`, `log`, and
`[hello]`, but never in the requested argument and syntax shape.

Measure:

- global candidate shards;
- locally rejected shards;
- CST shards opened;
- candidates verified;
- bytes read;
- time to prove zero results.

**Goal:** a supported selective negative pattern should open fewer than 10 CST
shards, independent of the total synthetic repository count.

## 10. Benchmark commands

The opt-in VS Code harness is documented in
[`../benches/README.md`](../benches/README.md). It supports retained indexes,
repeated warm samples, query filters, worker counts, and shard-size overrides.

Timing thresholds are observational. Shared CI should not fail because a host
machine is slower. Parity, corruption checks, and format invariants can remain
hard gates.
