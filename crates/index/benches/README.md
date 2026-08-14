# Index benchmarks

The crate maintains four benchmark surfaces. Run them on an otherwise idle
machine and keep corpus revisions fixed when comparing results.

## VS Code production index

Run the opt-in release harness against a pinned VS Code checkout:

```sh
AST_GREP_INDEX_CORPUS=/path/to/vscode cargo bench -p ast-grep-index --bench repository
```

Set `AST_GREP_INDEX_DIR` to retain the generated index. Without it, the harness
uses a temporary directory. The JSON report records the corpus Git revision,
file/source/document/node/injection counts, build and query timings, candidate
metrics, persistent storage components, and the storage/source ratio.

The harness checks every indexed repetition against the current Tree-sitter
matcher before emitting timings. Set `AST_GREP_BENCH_REPETITIONS=5` to record
exhaustive median, p95, and samples in one run. First-result measurements always
include a process-open sample plus four repeated warm samples. Timings are
observational and never fail shared CI. Do not combine runs from different
revisions or power states.

The default build uses 16 workers and 32 files per projection shard. Override
these with `AST_GREP_BENCH_WORKERS` and `AST_GREP_BENCH_SHARD_FILES` for
machine-specific experiments. The defaults are the measured balance for the
pinned corpus; smaller shards cost more space, while larger shards reduce text
route selectivity.

For follow-up query experiments without rebuilding, set
`AST_GREP_INDEX_REUSE=1`. Set `AST_GREP_INDEX_CANONICAL_ONLY=1` once to publish
a projection-free snapshot reusing the canonical CST blocks. Restrict the
default query matrix with a comma-separated `AST_GREP_QUERY_FILTER`, using the
names `kind_identifier`, `literal_pattern`, `broad_regex`, `complex_relation`,
`variadic_console_pattern`, `constrained_pattern`, `find_import_usage`, and
`tsx_boolean_jsx`. Set
`AST_GREP_INDEX_SKIP_PROJECTIONS=1` on a fresh run to measure canonical CST
construction separately from projection building.
The first pinned VS Code observation is checked into
`results/vscode-4999f77f384eb24c439fa67188b09af442c2c473.json`; it is a
single-run diagnostic, not a statistically stable performance claim.

The current schema-9 report is
`results/vscode-4999f77f-schema9-2026-08-14.json`. It uses five query
repetitions, includes the one-file incremental update probe, and records the
full storage breakdown.

## Architecture spike

Run the older positional-text/preorder-graph hypothesis harness with:

```sh
AST_GREP_INDEX_CORPUS=/path/to/vscode \
  cargo bench -p ast-grep-index --bench architecture_spikes
```

This harness reparses candidates and runs a Tree-sitter oracle for every rule.
It is useful for comparing architecture hypotheses. It is not the production
query path. The current report is
`results/architecture-spikes-4999f77f-2026-08-14.json`.

## Public corpus

The public-search harness uses the pinned 14-repository manifest in
`.context/compound-engineering/ce-optimize/public-ast-search-experience/corpus.yaml`:

```sh
AST_GREP_PUBLIC_CORPUS=/path/to/public-corpus \
AST_GREP_PUBLIC_INDEX=/path/to/public-index \
AST_GREP_PUBLIC_PROCESS_OPEN_SAMPLES=3 \
AST_GREP_PUBLIC_WARM_SAMPLES=5 \
  cargo run --release -p ast-grep-index --example public_search_spikes
```

It records 21 first-page queries and seven exhaustive parity queries. Its
process-open samples include oracle work for those seven rules, so use the warm
fields for serving latency. The current report is
`results/public-corpus-schema9-2026-08-14.json`.

## Local catalog

Run all supported rules from the ast-grep catalog over a local source tree:

```sh
AST_GREP_LOCAL_WARM_SAMPLES=3 \
  cargo run --release -p ast-grep-index --example local_catalog_search -- \
  /path/to/source-root /path/to/ast-grep.github.io/website/catalog \
  /path/to/index /path/to/report.json
```

The current report indexed `~/dev` recursively with ignore-crate rules and the
4 MiB file limit. The checked-in report removes absolute personal paths and
matched-source examples but preserves all aggregate and per-rule metrics:
`results/local-catalog-schema9-2026-08-14.json`.

## Current measurement environment

The 2026-08-14 reports were produced from commit `d80aa1fe` on a 16-core Apple
M4 Max MacBook Pro with 128 GiB of memory. Timing remains observational: power,
thermal state, filesystem cache state, and background load can change it.

Current target envelope for a VS Code-scale repository:

- cold build: under 10 seconds where the machine permits;
- ordinary warm first result: under 100 milliseconds preferred, 100–500 ms acceptable;
- ordinary exhaustive query: under 500 milliseconds preferred;
- persistent bytes: approximately 2× source bytes is a soft optimization target.

The report exposes where this first format misses those targets; it does not
hide canonical source/CST bytes, projections, pack overhead, or manifest bytes.
