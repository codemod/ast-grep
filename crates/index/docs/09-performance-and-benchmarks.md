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

## 4. Current measurement set

**Measured on 2026-08-14 from commit `d80aa1fe`:**

- machine: Apple M4 Max, 16 cores, 128 GiB memory;
- projection schema: 9;
- VS Code revision: `4999f77f384eb24c439fa67188b09af442c2c473`;
- public corpus: the same 14 pinned repositories used by the previous run;
- local catalog revision: `c1235fc6085032fe316920e2e343ce1393e72ffd`.

The complete reports are in [`../benches/results`](../benches/results). Timing
is observational. Every table below comes from this measurement set unless it
is explicitly marked historical.

## 5. Current architecture spike

The architecture harness still measures the older
`positional_text_preorder_graph_then_parse_candidates` design. It reparses
candidate files and exists to test architecture hypotheses. It is not the
current production projection path.

| Metric | Current result |
|---|---:|
| Files | 12,454 |
| Source bytes | 143,199,137 |
| Index bytes | 647,155,222 |
| Index/source ratio | 4.5193x |
| Cold build | 35.37 s |
| Selective first-result p95 | 21.93 ms |
| Selective exhaustive geometric mean | 1,078.09 ms |
| Regex exhaustive geometric mean | 3,654.91 ms |
| Relation exhaustive geometric mean | 1,901.26 ms |
| Import-usage throughput | 12,353.72 matches/s |
| Selective candidate ratio | 33.1757% |
| Broad throughput | 302,500 nodes/s |
| Parity | passed |
| Peak RSS | unavailable; harness reported 0 |

| Query | First result | Exhaustive | Matches | Candidates | Oracle nodes | Candidate ratio |
|---|---:|---:|---:|---:|---:|---:|
| Literal pattern | 10.06 ms | 1,299.41 ms | 1,141 | 32,818 | 33,595,613 | 0.0977% |
| Required-literal regex | 11.81 ms | 1,367.19 ms | 8,434 | 8,434 | 33,595,613 | 0.0251% |
| Regex without usable literal | 21.93 ms | 9,770.68 ms | 8,917 | 33,595,613 | 33,595,613 | 100% |
| TSX boolean JSX relation | 2.16 ms | 77.82 ms | 610 | 655 | 605,097 | 0.1082% |
| TypeScript import usage | 235.84 ms | 46,448.43 ms | 573,811 | 581,466 | 33,595,613 | 1.7308% |
| Broad identifier kind | 46.70 ms | 9,454.26 ms | 2,859,917 | 2,859,917 | 33,595,613 | 8.5127% |

This rerun confirms the earlier conclusion. Text and graph joins prune well for
selective rules, but reparsing candidates and storing a 4.52x auxiliary index
is not the serving design we want.

## 6. Current VS Code production index

This is the maintained schema-9 repository benchmark. It built a fresh index,
ran five samples for each of eight rules, checked every result against the
Tree-sitter matcher, and ran the one-file incremental update probe.

| Metric | Current result |
|---|---:|
| Files | 15,420 |
| Documents | 15,522 |
| Injections | 102 |
| Nodes | 43,763,985 |
| Source bytes | 183,939,918 |
| Discovery | 1,761.64 ms |
| Cold build and publish | 4,242.90 ms |
| Stored bytes | 364,760,486 |
| Index/source ratio | 1.9830x |
| Source payload | 62,325,092 bytes |
| Projection payload | 288,213,426 bytes |
| Manifest | 13,257,904 bytes |
| Pack overhead | 964,064 bytes |
| Canonical CST payload | 0 bytes |
| Worst warm first-result median | 1.61 ms |
| Worst warm first-result p95 | 1.94 ms |
| Worst process-open first result | 110.65 ms |
| Slowest indexed exhaustive median | 7,588.09 ms |
| Slowest indexed exhaustive p95 | 11,295.68 ms |
| Slowest baseline exhaustive | 76,058.30 ms |
| Parity | passed |

The projection-native layout stores exact source plus graph and text
projections. It does not duplicate a canonical CST block in this benchmark.
The incremental probe published one changed file in 1,009.23 ms, returned its
one expected match, produced two packs, and grew persistent storage to
399,684,161 bytes while keeping canonical CST bytes at zero.

| Query | Baseline exhaustive | Indexed first p50 | First p95 | Process open | Indexed exhaustive p50 | Exhaustive p95 | Matches | Candidates | Bytes touched |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Identifier kind | 8,816.70 ms | 0.10 ms | 0.11 ms | 110.65 ms | 2,344.66 ms | 2,383.08 ms | 2,859,917 | 2,859,917 | 106,528,640 |
| `console.log($A)` | 9,047.21 ms | 0.17 ms | 0.81 ms | 3.13 ms | 2,188.57 ms | 2,420.89 ms | 1,141 | 1,252 | 147,816,338 |
| `console.log($A, $$$ARGS)` | 11,558.99 ms | 0.14 ms | 0.21 ms | 2.66 ms | 2,813.31 ms | 3,215.67 ms | 107 | 1,252 | 147,816,338 |
| `TODO|FIXME` regex | 9,636.73 ms | 0.12 ms | 0.17 ms | 10.93 ms | 3,585.31 ms | 3,874.39 ms | 8,576 | 8,576 | 157,820,212 |
| Identifier inside lexical declaration | 11,964.10 ms | 0.23 ms | 0.24 ms | 1.26 ms | 3,634.06 ms | 4,151.37 ms | 932,441 | 932,441 | 106,334,446 |
| Constrained `const` pattern | 9,205.14 ms | 0.45 ms | 1.34 ms | 4.82 ms | 6,237.22 ms | 6,315.43 ms | 235,033 | 265,149 | 340,593,111 |
| TypeScript import usage | 76,058.30 ms | 1.61 ms | 1.94 ms | 4.65 ms | 7,588.09 ms | 11,295.68 ms | 573,811 | 581,930 | 338,105,588 |
| TSX boolean JSX | 168.52 ms | 0.54 ms | 0.58 ms | 14.88 ms | 6.51 ms | 80.06 ms | 610 | 610 | 4,502,056 |

First-page latency is excellent. Exhaustive work is still proportional to
large postings and output for broad rules. Import usage is 10.0x faster than
the baseline at the median, but 7.59 seconds is not an interactive exhaustive
result.

## 7. Current public corpus

The public benchmark reused freshly built schema-9 indexes for 14 pinned
repositories and ran 21 first-page queries with five warm samples. Seven rules
also ran exhaustive parity checks. All 21 queries completed and all checked
parity results passed.

| Metric | Current result |
|---|---:|
| Source bytes | 1,178,582,796 |
| Index bytes | 2,052,038,296 |
| Index/source ratio | 1.7411x |
| Index preflight/open | 23,474.54 ms |
| Aggregate warm p50 | 9.55 ms |
| Aggregate warm p95 | 191.46 ms |
| Worst query warm p95 | 438.87 ms |
| Exhaustive geometric mean | 694.11 ms |
| Maximum bytes before first page | 11,334,865 |
| Maximum repositories considered/opened | 14 / 14 |
| Maximum repositories with query work | 3 |
| Maximum routed/consulted/candidate shards | 607 / 23 / 16 |
| Maximum candidates before first page | 77 |
| Largest repository source share | 27.45% |

The maxima come from different queries and must not be added together.
The aggregate warm fields are percentiles over each query's reported p50 and
p95 pair. They are summaries of query summaries, not percentiles over all raw
warm samples.

| Query | Warm p50 | Warm p95 | Matches | Repositories with work | Shards routed | Shards consulted | Shards with candidates | Candidates | Bytes |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| JavaScript identifier | 0.10 ms | 9.59 ms | 20 | 1 | 66 | 2 | 2 | 20 | 7,291 |
| TypeScript identifier | 1.13 ms | 110.42 ms | 20 | 1 | 455 | 1 | 1 | 20 | 52,967 |
| Rust identifier | 3.42 ms | 6.07 ms | 20 | 1 | 7 | 1 | 1 | 20 | 163,983 |
| Python identifier | 0.05 ms | 0.72 ms | 20 | 1 | 16 | 1 | 1 | 20 | 3,435 |
| Go identifier | 0.05 ms | 0.24 ms | 20 | 1 | 4 | 1 | 1 | 20 | 4,124 |
| Java identifier | 0.04 ms | 0.31 ms | 20 | 1 | 5 | 1 | 1 | 20 | 3,319 |
| JavaScript console pattern | 4.20 ms | 16.43 ms | 20 | 1 | 30 | 8 | 7 | 20 | 258,672 |
| TypeScript selective console | 0.32 ms | 191.46 ms | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| TypeScript common console | 2.35 ms | 108.08 ms | 20 | 1 | 300 | 1 | 1 | 20 | 194,130 |
| Rust public use | 79.52 ms | 87.94 ms | 20 | 2 | 11 | 7 | 5 | 20 | 2,983,322 |
| Python async function | 10.12 ms | 31.64 ms | 20 | 2 | 37 | 3 | 2 | 22 | 390,002 |
| Go import path | 1.06 ms | 169.99 ms | 20 | 3 | 607 | 4 | 4 | 20 | 47,204 |
| Java static import | 11.01 ms | 43.65 ms | 20 | 2 | 297 | 7 | 3 | 20 | 417,370 |
| TypeScript required-literal regex | 267.56 ms | 438.87 ms | 20 | 3 | 54 | 23 | 16 | 77 | 11,334,865 |
| Rust required-literal regex | 26.27 ms | 40.34 ms | 20 | 1 | 6 | 2 | 2 | 20 | 1,100,774 |
| Python broad regex | 1.27 ms | 2.00 ms | 20 | 1 | 1 | 1 | 1 | 20 | 80,277 |
| TypeScript import usage | 2.98 ms | 109.64 ms | 20 | 1 | 444 | 1 | 1 | 25 | 184,218 |
| Rust public function | 9.55 ms | 12.75 ms | 20 | 1 | 5 | 1 | 1 | 20 | 414,464 |
| Python module function | 0.84 ms | 1.69 ms | 20 | 1 | 12 | 7 | 7 | 20 | 74,628 |
| Go struct type | 2.91 ms | 130.10 ms | 20 | 3 | 593 | 5 | 5 | 20 | 139,873 |
| Java public method | 4.03 ms | 35.95 ms | 20 | 2 | 303 | 6 | 6 | 20 | 191,325 |

The process-open aggregate p50 was 873.51 ms. The reported p95 was 61.35
seconds, but this field includes the repeated full Tree-sitter oracle for the
seven exhaustive rules. It is not a clean service-startup measure. The separate
23.47-second preflight is also broader than service startup: it rediscovers the
repository files, then opens and validates all 14 snapshot catalogs. A future
benchmark must isolate hot global-catalog startup from corpus discovery.

| Exhaustive parity query | Indexed time |
|---|---:|
| TypeScript selective console | 0.22 ms |
| Rust public use | 1,071.43 ms |
| Python async function | 680.54 ms |
| Go import path | 8,459.74 ms |
| Java static import | 12,440.28 ms |
| TypeScript required-literal regex | 398.14 ms |
| TypeScript import usage | 11,715.25 ms |

The selective negative pattern remains the strongest structural-path result:
21,742 old candidates became zero candidates, and 241,774,975 old query bytes
became zero. Its warm median is now 0.32 ms. The first warm sample still loads
route data, which raises the five-sample p95 to 191.46 ms.

## 8. Current local catalog corpus

The local-catalog benchmark built a fresh index over `~/dev` recursively. It
used ignore-crate rules, skipped files at least 4 MiB, loaded 50 catalog rules,
and ran three warm samples per rule with a page size of 20.

| Metric | Current result |
|---|---:|
| Supported source files | 564,888 |
| Source bytes | 3,247,826,125 |
| Discovery | 73.02 s |
| Cold index build | 96.27 s |
| Index bytes | 4,833,347,200 |
| Index/source ratio | 1.4882x |
| Rules compiled/searched/completed | 50 / 50 / 50 |
| Page matches | 590 |
| Query p95 | 4,677.99 ms |
| Maximum query | 10,164.93 ms |
| Four known-slow rules geometric mean | 1,825.07 ms |
| Two focus rules p95 | 3,531.49 ms |
| Candidates examined | 133,394 |
| Shards consulted | 10,556 |
| Bytes touched | 2,002,624,099 |
| Graph bytes | 892,173,843 |
| Text bytes | 1,056,170,667 |
| Canonical CST bytes | 0 |
| `missing-component-decorator` node pruning | 99.9542% |
| `missing-component-decorator` shard pruning | 90.0760% |
| Negative relation input/output/unknown | 12,498 / 12,475 / 12,343 |
| Negative relation pruning efficiency | 0% |
| Negative proof coverage | 0% |

The local run did not enable the exhaustive baseline oracle, so its
`candidate_soundness` field is zero. Its per-rule `match_parity` fields only say
the limited indexed run completed consistently; they are not an independent
Tree-sitter parity proof.

The slowest catalog rules were:

| Rule | Time | Result | Candidates | Shards consulted | Bytes touched |
|---|---:|---|---:|---:|---:|
| `should_to_expect_genericShouldBe` | 10,164.93 ms | exhaustive, 0 matches | 0 | 4,270 | 622,544,926 |
| `no-await-in-promise-all` | 6,904.16 ms | exhaustive, 0 matches | 698 | 1,676 | 285,903,131 |
| `should_to_expect_instanceof` | 4,677.99 ms | exhaustive, 0 matches | 0 | 1,109 | 300,348,935 |
| `missing-component-decorator` | 3,531.49 ms | exhaustive, 0 matches | 6,359 | 749 | 141,020,638 |
| `no-nested-links` | 2,974.42 ms | exhaustive, 0 matches | 0 | 1,460 | 196,854,267 |

Three of the five slowest rules verify zero nodes but still read hundreds of
megabytes of graph and text projections. The next optimization target is
therefore shard-level proof and compact route loading, not faster exact CST
verification.

## 9. Historical architecture and wide-tree results

Earlier spikes measured the progression below. These numbers are historical
and use older formats.

| Spike | Source-inclusive storage | Cold build | Selective exhaustive geometric mean | First-result p95 |
|---|---:|---:|---:|---:|
| No index scanner | 0.00x | none | 3,475 ms | 21.6 ms |
| File text postings | 1.20x | 3.30 s | 1,399 ms | 21.2 ms |
| Positional text and graph joins | 2.73x | 35.42 s | 1,184 ms | 29.8 ms |
| Direct stored-CST proof | 3.62x projected | 132.05 s | 38.4 ms | 2.37 ms |

The 132-second build led to a focused investigation. A sibling-link algorithm
was quadratic for wide parents.

**Measured after the fix:**

- 10,000 sibling nodes: about 25.46 s to about 0.01 s;
- 583,723-node TypeScript file: about 48 ms to build its document;
- same file: about 276 ms through the projection pipeline.

This fixed a real indexing bug. It does not remove all remaining ingestion
costs.

## 10. Why speedup varies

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

## 11. Complexity legends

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

## 12. Required false-positive benchmark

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

## 13. Benchmark commands

All four commands and their environment variables are documented in
[`../benches/README.md`](../benches/README.md). The complete current reports are:

- [`vscode-4999f77f-schema9-2026-08-14.json`](../benches/results/vscode-4999f77f-schema9-2026-08-14.json);
- [`architecture-spikes-4999f77f-2026-08-14.json`](../benches/results/architecture-spikes-4999f77f-2026-08-14.json);
- [`public-corpus-schema9-2026-08-14.json`](../benches/results/public-corpus-schema9-2026-08-14.json);
- [`local-catalog-schema9-2026-08-14.json`](../benches/results/local-catalog-schema9-2026-08-14.json).

Timing thresholds are observational. Shared CI should not fail because a host
machine is slower. Parity, corruption checks, and format invariants can remain
hard gates.
