# Repository benchmark

Run the opt-in release harness against a pinned VS Code checkout:

```sh
AST_GREP_INDEX_CORPUS=/path/to/vscode cargo bench -p ast-grep-index --bench repository
```

Set `AST_GREP_INDEX_DIR` to retain the generated index. Without it, the harness
uses a temporary directory. The JSON report records the corpus Git revision,
file/source/document/node/injection counts, build and query timings, candidate
metrics, persistent storage components, and the storage/source ratio.

The harness checks the indexed result count against the current Tree-sitter
matcher before emitting timings. Timings are observational and never fail
shared CI. Run at least five times on a fixed machine and report median and p95
outside the repository; do not combine runs from different revisions or power
states.

For follow-up query experiments without rebuilding, set
`AST_GREP_INDEX_REUSE=1`. Set `AST_GREP_INDEX_CANONICAL_ONLY=1` once to publish
a projection-free snapshot reusing the canonical CST blocks. Restrict the
default query matrix with a comma-separated `AST_GREP_QUERY_FILTER`, using the
names `kind_identifier`, `literal_pattern`, `broad_regex`, `complex_relation`,
and `constrained_pattern`. Set `AST_GREP_INDEX_SKIP_PROJECTIONS=1` on a fresh
run to measure canonical CST construction separately from projection building.
The first pinned VS Code observation is checked into
`results/vscode-4999f77f384eb24c439fa67188b09af442c2c473.json`; it is a
single-run diagnostic, not a statistically stable performance claim.

Current target envelope for a VS Code-scale repository:

- cold build: under 10 seconds where the machine permits;
- ordinary warm first result: under 100 milliseconds preferred, 100–500 ms acceptable;
- ordinary exhaustive query: under 500 milliseconds preferred;
- persistent bytes: approximately 2× source bytes is a soft optimization target.

The report exposes where this first format misses those targets; it does not
hide canonical source/CST bytes, projections, pack overhead, or manifest bytes.
