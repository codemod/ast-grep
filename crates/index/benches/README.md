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

Current target envelope for a VS Code-scale repository:

- cold build: under 10 seconds where the machine permits;
- ordinary warm first result: under 100 milliseconds preferred, 100–500 ms acceptable;
- ordinary exhaustive query: under 500 milliseconds preferred;
- persistent bytes: approximately 2× source bytes is a soft optimization target.

The report exposes where this first format misses those targets; it does not
hide canonical source/CST bytes, projections, pack overhead, or manifest bytes.
