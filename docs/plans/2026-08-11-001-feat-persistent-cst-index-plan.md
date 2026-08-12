---
title: Persistent CST Index - Plan
type: feat
date: 2026-08-11
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
product_contract_source: ce-plan-bootstrap
execution: code
deepened: 2026-08-11
---

# Persistent CST Index - Plan

## Goal Capsule

Build a new `ast-grep-index` crate at `crates/index` that persists a compact, lossless representation of Tree-sitter CSTs and executes ast-grep rules through indexed candidate selection plus the existing exact matcher. The first release is an embedded, database-independent Rust kernel for one machine; PostgreSQL, MongoDB, distributed execution, and enterprise metadata are adapters designed around the kernel, not dependencies of it.

The plan is complete when the crate can build, publish, reopen, incrementally update, and query a VS Code-sized repository while proving result parity with the current Tree-sitter-backed matcher.

### Product authority

The decisions confirmed in the planning conversation are authoritative:

- Support pattern, kind, regex, relation, composite, and related ast-grep rule semantics.
- Prefer conservative indexed narrowing followed by exact verification; direct index-only evaluation is an optimization that must be proven predicate by predicate.
- Use one kernel for local and cloud products, with no PostgreSQL-specific types or lifecycle in the kernel.
- Index the same supported, non-ignored corpus discovered by ast-grep's current `ignore`-based defaults.
- Target warm first results below 100 ms and ordinary selective exhaustive results between 100 and 500 ms on the user's 16-core M4 Max with 128 GB RAM.
- Treat a query-ready cold build below 10 seconds as a stretch target, several seconds as acceptable incremental freshness, and approximately 2x indexed source bytes as a soft persistent-storage target.

### Open blockers and stop conditions

There are no open product blockers. Stop and return for a scope decision only if implementation demonstrates one of the following:

- Exact matching cannot run over a persistent implementation of `Doc`/`SgNode` without changing public ast-grep semantics.
- A required matcher property cannot be serialized without depending on unstable Tree-sitter process-local state.
- The first query-ready format cannot approach the 2x storage target without dropping exact source or CST fidelity.
- Full raw `RuleCore` parity requires moving CLI policy such as suppressions or reporting into the kernel.

### Execution profile

Implement in dependency order, preserving a working workspace after each unit. This plan does not authorize pushing, publishing a crate, or opening a pull request. Local commits are owned by the execution workflow and repository instructions.

## Product Contract

### Summary

The engine stores source once, serializes every CST property observable through `SgNode`, builds rebuildable search projections, plans each rule into a zero-false-negative candidate expression, and runs the existing exact matcher on candidate nodes in the persistent document. A query returns neutral, streamed match records plus an explicit completion summary. External systems may precompute file sets from CODEOWNERS, directory, repository, tenant, or arbitrary metadata and pass those sets as a snapshot-bound `FileScope`.

### Problem frame

Today ast-grep reparses and traverses source files for each repository-wide search. Tree-sitter trees are process-local objects, so they do not provide a durable search substrate. Storing a row or graph edge for every node would make storage, updates, and query fanout expensive. The proposed engine instead treats each parsed document as a compact immutable arena and maintains specialized projections for candidate selection.

The correctness rule is simple: an index may return extra candidates, but it must never omit a true match. The existing matcher remains the semantic authority.

### Actors

- **A1 — ast-grep integrator:** calls the embedded Rust API from a CLI, daemon, language binding, or server.
- **A2 — local repository user:** searches a working tree and expects fast, fresh, exhaustive results.
- **A3 — enterprise adapter:** maps database metadata such as CODEOWNERS or directory ownership into file scopes and joins neutral result rows with application data.
- **A4 — index operator:** builds, upgrades, diagnoses, compacts, and measures index snapshots.

### Requirements

#### Representation and correctness

- **R1 — Lossless persistent CST.** Encode every primary and injected document property observable through `Doc` and `SgNode`: exact source text, ordered named and unnamed nodes, parent/child/sibling navigation, preorder traversal, kind, range, row/byte-column positions, flags, and field-labelled child edges.
- **R2 — Compact identity.** Use snapshot-local dense file ordinals and document-local preorder node ordinals. Stable identity is required for repositories, snapshots, files, and immutable documents, not for every node across versions.
- **R3 — Versioned compatibility and byte coherence.** Persist a format version, language key, ast-grep compatibility version, all parse-affecting fingerprints, kind/field dictionaries, lengths, source hash, and checksums. The source block, CST, manifest entry, and projections must describe the same parsed bytes and compatible grammar. Corrupt, mixed-generation, or incompatible data produces a typed error or explicit adapter fallback, never silently partial results.
- **R4 — Exact semantic parity.** The persistent document must support the current exact matcher for raw `RuleCore` behavior, including captures, constraints, transforms, relation labels, `nthChild`, ranges, utilities, and injected documents. CLI-only file policy, suppressions, diagnostics, and edit reporting stay outside the kernel.
- **R5 — Immutable search documents.** Search documents are read-only. `Doc::do_edit` returns a typed unsupported error; rewrites use fresh live source and Tree-sitter parsing.

#### Querying

- **R6 — Conservative candidate planning.** Compile rules into candidate set algebra where every exact match is included. Unsupported, negative, or unselective predicates widen to the applicable universe rather than producing an unsafe empty set.
- **R7 — All rule families.** Plan kind, pattern, regex, `all`, `any`, `not`, `inside`, `has`, `precedes`, `follows`, `nthChild`, range, constraints, and utility references. Candidate acceleration may differ by predicate; the verifier preserves uniform semantics.
- **R8 — Useful initial projections.** Provide kind postings, file-level text trigrams, conservative pattern literal/structural atoms, preorder subtree intervals, sibling navigation, field identifiers, and cardinality statistics. Source and CST are canonical; projections are rebuildable.
- **R9 — Regex safety.** Extract only proven-required literals or trigrams from a parsed regex. A regex without a sound required atom scans the scoped files or nodes and is exactly verified.
- **R10 — Relation safety.** Use descendant, ancestor, and sibling candidate expansions as conservative supersets. `stopBy`, field, capture, and nested rule semantics are always exactly verified until a narrower implementation has a differential proof.
- **R11 — Scope isolation.** Accept `FileScope::{All, Include(FileSet), Exclude(FileSet)}` bound to a snapshot. `FileSet` uses an adaptive compact representation over dense file ordinals. Snapshot mismatch or invalid ordinals are typed errors.
- **R12 — Explainable streaming.** Expose the compiled plan, estimated and actual cardinalities, projections used, candidates/files examined, and bytes touched. Stream result/error items with backpressure and cancellation, then require a completion summary that distinguishes exhaustive completion, cancellation, limits, and failures.
- **R13 — Result coordinates.** Each match includes snapshot ID, file ordinal and stable file key, document ordinal, node ordinal, language, byte range, captures, labels, and indexed content hash. Streaming order is preorder within each document; global ordering is an optional adapter concern.

#### Build, snapshots, and freshness

- **R14 — Discovery parity.** A local adapter indexes supported UTF-8 files produced by current default ignore behavior and preserves current empty/oversized-file and injected-document treatment. Rule-specific globs remain query scopes.
- **R15 — Atomic snapshots.** Build content-addressed file/document blocks and posting shards off-manifest, checksum and flush them, validate the manifest closure, then atomically publish a complete manifest pointer. Readers stay pinned to one immutable snapshot; a failed or canceled build leaves the previous validated snapshot intact.
- **R16 — Incremental reuse.** Hash the exact bytes parsed, reuse unchanged blocks, rebuild changed/created/renamed documents and injections, tombstone deleted or newly ignored files, and publish a replacement manifest. Ignore configuration or language registration changes trigger rediscovery.
- **R17 — Bounded storage lifecycle.** Separate file arenas from global posting shards, batch updates into immutable microsegments, and compact without invalidating pinned readers. Avoid one mapped OS file per source file and avoid node-per-row/edge encodings.
- **R18 — Freshness visibility.** Default searches use the latest published snapshot; callers may request a blocking refresh. Every result identifies its snapshot and content hash.

#### Deployment and integration

- **R19 — Embedded kernel.** Expose database-neutral Rust request/result, snapshot, scope, storage-reader, cancellation, and metrics APIs. Do not depend on `ast-grep-cli`, PostgreSQL, MongoDB, CODEOWNERS, or a network protocol.
- **R20 — Extensible storage boundary.** Implement local packed-file/mmap storage first. Keep immutable segment and manifest interfaces suitable for a future daemon, object store, or remote reader without implementing those deployments now.
- **R21 — Database adapter shape.** Enable an external adapter to resolve metadata queries into a compact snapshot-bound file set, invoke the kernel, and expose the result stream as tabular rows. The kernel does not receive SQL predicates or database handles.
- **R22 — Rewrite safety.** Before any edit, the caller rereads the file, checks the indexed content hash, reparses it, reruns the exact rule, and applies current ast-grep rewrite behavior. Staleness is a conflict, not permission to use old offsets.

#### Performance and storage

- **R23 — Warm latency target.** On the pinned VS Code corpus and target M4 Max, representative selective queries should produce the first result in under 100 ms and finish exhaustively in under 500 ms, reported as median and p95.
- **R24 — Build target.** A clean release build from source bytes through atomic publication of every projection needed by the measured query suite should target under 10 seconds on the target machine. This is a stretch target, not a correctness gate.
- **R25 — Incremental target.** A one-file change should become visible in the latest published snapshot within several seconds under the reference update coordinator.
- **R26 — Storage target.** Post-compaction persistent bytes, including stored source, CST, manifests, dictionaries, and postings, should target at most 2x the indexed source bytes. Report temporary publication/compaction peak separately. Storage is a soft target and may be exceeded only with a measured, documented query benefit.

### Primary flows

- **F1 — Cold build and publish.** Discover files; read exact bytes; classify language; parse primary and injected documents using thread-local parser reuse; encode arenas; build projections; validate checksums; atomically publish. On failure, preserve the previous manifest.
- **F2 — Open and search.** Open and validate a manifest; bind a scope; compile a rule into a conservative candidate plan; evaluate postings; instantiate persistent nodes; exact-verify; stream matches; emit an exhaustive completion summary.
- **F3 — Incremental update.** Batch file events for a few seconds; rediscover when required; reuse identical content blocks; create delta postings; publish a replacement manifest while existing readers remain pinned.
- **F4 — Database-scoped search.** Resolve metadata externally; map stable file keys to snapshot ordinals; build or reuse a compact `FileSet`; query the kernel; join streamed records with database rows outside the engine.
- **F5 — Safe rewrite handoff.** Search the index; reread and hash a target file; reject staleness or reparse; exact-match again; delegate edit generation and application to current ast-grep behavior.
- **F6 — Upgrade and recovery.** Detect format, checksum, or grammar incompatibility; return a typed rebuild-required error; build replacement data without making incomplete results appear exhaustive.

### Acceptance examples

- **AE1 — Kind plus whole-file text.** For `kind: program` with `regex: foo`, the text index narrows files containing required text, the kind index selects program roots, and the exact regex runs on those roots. Results equal a full current scan.
- **AE2 — Unextractable regex.** A regex with no sound required trigram compiles to the scoped universe and exact verification. It can be slower, but cannot lose matches.
- **AE3 — Pattern.** A literal pattern uses root-kind and required terminal atoms where safe; metavariables, strictness, captures, and constraints are decided by exact matching.
- **AE4 — Relations.** `inside` and `has` use preorder intervals; `precedes` and `follows` use sibling ranges. Fields and every `stopBy` variant are exact-verified, with parity for labels and captures.
- **AE5 — Composite and negative rules.** `all` intersects conservative supersets, `any` unions them, and `not` never narrows on its own. Differential tests prove every exact result remains a candidate.
- **AE6 — File scope.** A scope derived from CODEOWNERS returns only included file ordinals without copying file paths per query. Applying the same scope to another snapshot fails explicitly.
- **AE7 — Snapshot isolation.** A query started before publication finishes against the old snapshot; a later query sees the new complete snapshot. Neither observes a mixed generation.
- **AE8 — Corruption and mismatch.** Truncated data, checksum failure, unknown format version, or grammar mismatch returns a typed error and never a successful exhaustive summary.
- **AE9 — Injection identity.** Two parse trees over one source file have distinct document ordinals, share one source copy, and return unambiguous match coordinates.
- **AE10 — Benchmark contract.** Before accepting performance numbers, every measured query is differentially equal to the current scanner by file, document, range, captures, and labels.

### Success metrics

| Metric | Required interpretation | Target |
|---|---|---|
| Candidate correctness | `exact_matches` is a subset of planned candidates for every tested rule | 100% |
| Final correctness | Indexed and current scanner result records are equal on the same bytes | 100% |
| Warm first result | Warm mapped index, representative selective suite, target machine | <100 ms median; report p95 |
| Ordinary exhaustive | Representative selective suite, target machine | <500 ms median; report p95 |
| Clean query-ready build | Empty index to complete atomic publication | <10 s stretch |
| One-file freshness | Explicit update request to published snapshot | Several seconds or less |
| Persistent size | Source + CST + all persistent projections after compaction | Approximately <=2x source, soft |

### Boundaries

In scope:

- `ast-grep-index` crate, packed local storage, persistent CST, query planner/executor, scopes, snapshots, incremental updates, correctness oracle, and benchmark harness.
- Small read-only inspection additions to `ast-grep-core` and `ast-grep-config` when required to compile safe candidate predicates.
- A local discovery adapter whose input behavior is tested against current CLI defaults.

Out of scope for this plan:

- PostgreSQL/MongoDB extensions or UDFs, CODEOWNERS parsing, cloud distribution, object-store transport, tenancy, authentication, replication, and service APIs.
- A general graph database or generic fact/query language.
- Arbitrary repository history; snapshots exist for atomicity and reader isolation, not historical analytics.
- Full `sg scan` presentation policy, comment suppressions, unused-suppression diagnostics, and automatic edits.
- Index-only final evaluation unless separately proven equivalent for a predicate.
- N-API UTF-16 and WASM `Vec<char>` persistence in the first format.

### Dependencies and assumptions

- Tree-sitter remains the ingestion parser and may also parse query patterns once at compilation time; indexed corpus files are not reparsed during search.
- The persistent document depends on `ast-grep-core`; rule-plan inspection depends on `ast-grep-config`. The new crate must not depend on `ast-grep-cli`.
- Source bytes remain available in the index because exact text, Unicode positions, captures, and regex checks require them.
- The initial local format may be replaced incompatibly before stabilization; every format is explicitly versioned.

## Planning Contract

### Key technical decisions

- **KTD1 — New crate boundary.** Create `crates/index` with package name `ast-grep-index`. It depends inward on core/config, stays generic over `Language`, and is automatically enrolled by the workspace's `crates/*` membership. Governs R19-R21.
- **KTD2 — Reuse exact matching.** Implement `IndexedDoc` and `IndexedNode` for the existing `Doc` and `SgNode` traits. Candidate planning is new; semantic matching is not reimplemented. Governs R1, R4-R7.
- **KTD3 — Packed preorder arenas, not process trees or graph rows.** Store per-document columnar/preorder arrays with implicit ordinals, parent deltas, subtree end, child count, edge field ID, kind dictionary ID, byte range, and flags; store newline offsets for position reconstruction. Preorder makes subtree relations interval operations, preserves bounded navigation, and avoids per-node keys and edge records. Tree-sitter's in-memory layout is not a stable format, node/edge rows would spend the storage budget on record/index overhead, and pointer-rich green trees optimize editor sharing rather than mmap density. Governs R1-R3, R17.
- **KTD4 — One source copy per file.** Primary and injected documents reference exact shared file bytes; node text is a range, never duplicated subtree text. Governs R1, R26 and AE9.
- **KTD5 — Complete parse identity.** Segment-local kind/field dictionaries decouple persisted data from unstable Tree-sitter numeric IDs. Reuse identity combines source hash with language, grammar, injection configuration, parser options, and format fingerprints so identical bytes parsed under different semantics cannot share a document block. Governs R3 and F6.
- **KTD6 — Canonical arenas, rebuildable projections.** Source and CST blocks are authoritative. Kind, text, pattern, structural, and statistics indexes may be regenerated. Governs R8, R15-R17.
- **KTD7 — Domain-typed conservative query IR.** Keep file, document, and node candidate universes distinct. Each `All`, `None`, posting lookup, union, intersection, or structural expansion names its domain; only explicit monotone conversions lift files to documents/nodes or nodes to files. An uninspectable predicate yields `All` in its applicable domain, and negative rules do not subtract unless formally proven safe. This prevents ordinal-domain confusion from becoming a false negative. Governs R6-R10.
- **KTD8 — Config-owned read-only rule inspection.** `ast-grep-config` exposes a normalized semantic inspection view after utility resolution; `ast-grep-index` translates that view into its own query IR, and neither core nor config imports index concepts. Opaque or programmatic matchers inspect as `Unknown`, which widens to `All`. Compiling only from serialized input is rejected because it can diverge from the resolved verifier. `RuleCore` remains the exact authority, and metavariable constraints are not candidate filters initially. Governs R4, R7.
- **KTD9 — File-level text index first.** Start with non-positional file trigram postings and sound regex literal analysis. Do not index text for every overlapping node. Add positional data only after benchmarks justify its storage. Governs R8-R9, R23, R26.
- **KTD10 — Adaptive postings.** Select sorted/delta lists, dense bitsets, or Roaring-style bitmaps from universe size and density. Keep the representation private and benchmark-driven. Governs R8, R11, R26.
- **KTD11 — Immutable packs, generation-bound projections, and manifests.** Group independently addressable file blocks in pack files, bind every posting shard to a schema, snapshot generation, and declared coverage, and atomically publish validated manifests. A missing projection widens to canonical traversal; a stale or partially covering projection is rejected. Use one writer lease per index directory, immutable readers pinned for a query lifetime, and copy-on-write compaction. Reclaim packs only when no retained manifest or reader lease can reference them; if safe cross-process reclamation cannot be proven, defer deletion. Avoid one OS file/mmap per source file. Governs R15-R18.
- **KTD12 — Snapshot-bound scopes.** `FileScope` is a logical API value backed by a compact adaptive set of dense ordinals. Database adapters may cache or name scopes, but resolve any external handle before invoking the kernel. Governs R11, R19-R21.
- **KTD13 — Explicit completion state.** A closed stream is not proof of completeness. Search must terminate with a summary describing errors, skipped inputs, limits, cancellation, and exhaustiveness. Governs R12, R15 and AE8.
- **KTD14 — Revalidate rewrites.** Persistent nodes are immutable search records; edits always rehash, reparse, and exact-match live source. Governs R5 and R22.

### High-level technical design

```mermaid
flowchart LR
  Caller[CLI / daemon / DB adapter] --> Discovery[File input stream]
  Discovery --> Ingest[Tree-sitter ingestion]
  Ingest --> Arenas[Source + packed CST arenas]
  Arenas --> Projections[Kind / trigram / structure postings]
  Projections --> Publish[Atomic snapshot manifest]
  Publish --> Open[Snapshot reader]
  Caller --> Scope[Snapshot-bound FileScope]
  Caller --> Rule[RuleCore + candidate plan]
  Scope --> Planner[Cost-aware planner]
  Rule --> Planner
  Open --> Planner
  Planner --> Candidates[Candidate ordinals]
  Candidates --> Verify[Existing exact matcher over IndexedDoc]
  Verify --> Stream[Match records + completion summary]
  Stream --> Caller
```

```mermaid
flowchart TD
  Input[Normalized rule predicate] --> Inspect{Safe indexed predicate?}
  Inspect -- no --> Universe[All nodes/files in scope]
  Inspect -- yes --> Posting[Read postings]
  Posting --> Algebra[Intersect / union / structural expansion]
  Universe --> Algebra
  Algebra --> Nodes[Materialize IndexedNode candidates]
  Nodes --> Exact[RuleCore exact verification]
  Exact --> Match{Matches?}
  Match -- yes --> Emit[Emit neutral match record]
  Match -- no --> Continue[Continue]
  Emit --> Complete[Completion summary]
  Continue --> Complete
```

```mermaid
sequenceDiagram
  participant W as Index writer
  participant S as Segment store
  participant M as Manifest pointer
  participant Q as Query reader
  Q->>M: Pin snapshot N
  W->>S: Write and checksum new blocks
  W->>S: Write posting microsegments
  W->>M: Atomically publish snapshot N+1
  Q->>S: Continue reading snapshot N
  Note over W,M: Failed/canceled build never replaces N
  Q->>M: Next query pins N+1
```

### Proposed output structure

```text
crates/index/
├── Cargo.toml
├── src/
│   ├── lib.rs
│   ├── error.rs
│   ├── ids.rs
│   ├── request.rs
│   ├── result.rs
│   ├── document/
│   │   ├── mod.rs
│   │   ├── arena.rs
│   │   ├── builder.rs
│   │   └── indexed_doc.rs
│   ├── format/
│   │   ├── mod.rs
│   │   ├── header.rs
│   │   └── checksum.rs
│   ├── storage/
│   │   ├── mod.rs
│   │   ├── manifest.rs
│   │   ├── pack.rs
│   │   └── snapshot.rs
│   ├── index/
│   │   ├── mod.rs
│   │   ├── kind.rs
│   │   ├── text.rs
│   │   ├── structure.rs
│   │   ├── postings.rs
│   │   └── stats.rs
│   ├── query/
│   │   ├── mod.rs
│   │   ├── ir.rs
│   │   ├── compile.rs
│   │   ├── planner.rs
│   │   ├── executor.rs
│   │   ├── scope.rs
│   │   └── explain.rs
│   ├── discovery.rs
│   ├── update.rs
│   └── compaction.rs
├── tests/
│   ├── semantic_parity.rs
│   ├── query_parity.rs
│   ├── candidate_superset.rs
│   ├── snapshot_publication.rs
│   ├── incremental.rs
│   └── corruption.rs
└── benches/
    └── repository.rs
```

Names may be consolidated during implementation when a module would otherwise contain only trivial forwarding code. Public exports remain deliberate and small.

### Assumptions and implementation-time choices

- Use `u32` ordinals/ranges only after the builder validates file/document limits; return a typed oversized-input error rather than truncate.
- Choose the exact binary codec, checksum, mmap helper, bitmap crate, and benchmark framework during U2/U5 based on maintained Rust support and measured overhead. These are implementation choices, not public contracts.
- Raw mmap-friendly source is the baseline. Optional block compression is introduced only after parity and baseline measurements, with random-access and latency results recorded.
- A cold build retries a concurrently changing file once, then fails publication for the initial correctness milestone. Explicitly incomplete snapshots may be designed later but cannot claim exhaustive results.
- The kernel guarantees deterministic preorder inside a document, not globally sorted streaming across files.

### Research grounding

Repository seams:

- `crates/core/src/source.rs` defines the persistent document compatibility surface.
- `crates/core/src/tree_sitter/mod.rs` is the reference implementation for navigation, flags, fields, injections, and parser reuse.
- `crates/core/src/matcher.rs` and `crates/core/src/node.rs` provide exact matching and current potential-kind filtering.
- `crates/config/src/rule/mod.rs`, `crates/config/src/rule_core.rs`, and `crates/config/src/rule/relational_rule.rs` define rule semantics that the planner must conservatively inspect.
- `crates/config/src/combined.rs` and `crates/cli/src/utils/mod.rs` provide current kind/fixed-string acceleration baselines.
- `crates/cli/src/utils/args.rs` and `crates/cli/src/utils/worker.rs` define current discovery/concurrency behavior but remain outside the kernel dependency graph.

External design evidence:

- [Zoekt design](https://github.com/sourcegraph/zoekt/blob/main/doc/design.md) supports trigram candidate planning, exact verification, immutable shards, and mmap-oriented search, while warning that positional text indexes are too costly for this storage target.
- [SCIP rationale](https://sourcegraph.com/blog/announcing-scip) argues for document-local records over globally identified graph vertices and edges.
- [rust-analyzer syntax design](https://rust-analyzer.github.io/book/contributing/syntax.html) validates lossless immutable syntax trees while motivating a more compact persistent lowering than pointer-rich editor trees.
- [Google Code Search](https://swtch.com/~rsc/regexp/regexp4.html) and [Rust regex internals](https://burntsushi.net/regex-internals/) support sound literal/trigram prefilters followed by exact regex verification.
- [Glean incrementality](https://glean.software/docs/implementation/incrementality/) supports immutable, content-addressed file/module units without requiring a general fact database in this milestone.
- [Quickwit architecture](https://quickwit.io/docs/main-branch/overview/architecture) informs immutable segment publication and a future remote storage boundary.

### Sequencing

```text
U1 crate/API foundation
  └─> U2 persistent CST + semantic conformance
       └─> U3 immutable storage and snapshots
            ├─> U4 normalized rule-plan inspection
            │    └─> U6 planner/executor/scopes
            └─> U5 projections/postings/stats
                 └─> U6 planner/executor/scopes
                      ├─> U7 updates and compaction
                      └─> U8 repository benchmark and integration proof
```

Do not optimize binary layout before U2's conformance oracle passes. Do not accept query latency before U6's candidate-superset and final-parity checks pass. Establish the reproducible VS Code harness before storage compression or index-only execution experiments.

### System-wide impact

- **Dependency direction:** future CLI, daemon, database, and cloud adapters depend on `ast-grep-index`, which depends on config/core. Core and config never depend on the index, and the index never depends on CLI policy. Any future adapter review must preserve this direction and the exact-verifier boundary (KTD1, KTD8).
- **Existing APIs:** core changes are compatibility affordances for persistent `Doc`/`SgNode` implementations; matcher semantics remain in the current verifier. Config owns normalized read-only rule inspection but no posting or storage types.
- **Data ownership:** exact file bytes and CST arenas are canonical. Projections are generation-bound caches that can be rebuilt or safely bypassed. A `FileScope`, node ordinal, and result are meaningful only with their snapshot identity; a content hash bridges indexed search to live-source rewrite validation (KTD6, KTD12, KTD14).
- **State lifecycle:** one writer publishes immutable generations; readers pin one generation; compaction is copy-on-write; format upgrades rebuild rather than mutate in place. Orphans and previous validated manifests are recovery material until reachability and reader-liveness checks permit reclamation (KTD11).
- **Resource behavior:** queues, decompression buffers, candidate batches, and exact-verification workers are bounded. `All files` or `All nodes` is represented as a lazy range/iterator, never eagerly materialized. Cancellation and limits are checked between batches and produce a non-exhaustive completion status (KTD7, KTD13).
- **Adapter parity:** a database may memoize a CODEOWNERS or directory scope under its own handle, but it must resolve that handle to stable file keys and then a snapshot-bound `FileSet`. SQL/storage details cannot alter rule meaning, snapshot isolation, or completion truthfulness.

### Risks, dependencies, and operational notes

| Risk or invariant | Failure path | Protection and proof |
|---|---|---|
| A published manifest references incomplete data | Crash, cancellation, short write, or reorder before all packs are durable | The manifest pointer is the sole visibility boundary; write, checksum, flush, and validate every referenced block first. Fault-inject before block flush, manifest write, and pointer replacement; the previous snapshot must remain queryable. |
| Source and CST describe different bytes | File changes between read/hash/parse, or blocks from different generations are mixed | Read and parse one owned byte buffer, derive its hash from that buffer, bind all artifacts to complete parse identity, and validate closure on open. Retry a racing file once; otherwise fail publication. |
| Concurrent writers lose an update | Two writers build from generation N and publish out of order | Enforce one writer lease per index directory and compare the expected base generation at publication. Reject the stale writer; test writer contention and stale-generation publish. |
| Disk exhaustion damages the active index | ENOSPC during build or compaction followed by cleanup of reachable packs | Never mutate active packs; estimate/report headroom, return a typed capacity error, and remove only identifiable temporary/orphan output. Fault tests must preserve the active manifest and results. |
| Compaction deletes live data | An old or cross-process reader still holds the previous generation | Publish replacement packs first, retain at least one validated prior manifest, and reclaim only after manifest reachability plus reader-liveness checks. Interrupted compaction is restartable or discardable. |
| Startup selects a partial generation | Corrupt pointer, missing shard, or orphaned temporary files | Validate the complete current manifest closure, then fall back only to a retained prior manifest whose closure validates; otherwise return rebuild-required. Orphans are quarantined/reclaimed, never inferred as live. |
| Broad queries exceed memory or miss latency goals | `All` is materialized, postings are expanded eagerly, or verification outruns consumers | Iterate in bounded batches, apply file scope first, use cardinality estimates, honor backpressure/cancellation, and report peak RSS, bytes touched, candidates, and p95 alongside latency. Broad/pathological rules have correctness but no sub-500 ms SLA. |
| Storage optimization breaks random access or correctness | Compression/delta encoding saves bytes but adds decompression amplification or overflow | Baseline raw source and explicit-width arenas first; benchmark bytes/node, navigation, decompressed bytes, and latency before adopting a codec. Validate every narrowing and decoded value against the oracle. |
| External library churn changes the format or behavior | Bitmap, mmap, checksum, or regex-analysis dependency changes | Keep codecs and posting representations behind crate-private versioned boundaries, pin compatible versions through the workspace lockfile, and make unsafe/unknown regex analysis widen rather than narrow. |

The initial release supports one active writer per index directory. Cross-process readers are permitted. Packs are reclaimed only when the chosen reader-liveness mechanism proves they are unreachable; otherwise compaction leaves obsolete packs in place for a later exclusive cleanup. This trades temporary disk growth for correctness.

## Implementation Units

### U1 — Crate and domain API foundation

Create the new crate with workspace metadata, module-level documentation, typed errors, identity types, database-neutral requests/results, cancellation/limits, `FileScope`, and completion status. Keep implementation modules private and re-export a deliberate public surface from `lib.rs`.

- **Files:** `crates/index/Cargo.toml`, `crates/index/src/lib.rs`, `error.rs`, `ids.rs`, `request.rs`, `result.rs`, `query/scope.rs`.
- **Covers:** R2, R11-R13, R19-R21; F4; AE6; KTD1, KTD12-KTD13.
- **Tests:** compile-time/public API contract; snapshot mismatch; empty include; invalid ordinal; exhaustive versus canceled completion state; result coordinate round trip.
- **Exit:** the workspace builds with an empty but coherent embedded-kernel API and no CLI/database dependency.

### U2 — Persistent CST format and exact-document compatibility

Implement the versioned segment header, dictionaries, packed preorder arena builder/reader, shared source ranges, injection/document identity, and `IndexedDoc`/`IndexedNode` implementations. Build a semantic conformance oracle against `StrDoc` before adding secondary indexes.

- **Files:** `crates/index/src/document/*`, `crates/index/src/format/*`, `crates/index/tests/semantic_parity.rs`, `corruption.rs`; minimal visibility/API adjustments in `crates/core/src/source.rs` or matcher modules only when necessary.
- **Covers:** R1-R5; F6; AE8-AE9; KTD2-KTD5.
- **Tests:** identical DFS sequences, kind/text/ranges/positions, flags, fields, ancestors, ordered children, siblings, node equality, Unicode columns, errors/missing nodes, primary/injected documents, malformed lengths, checksum failure, version and grammar mismatch, unchanged bytes under changed injection/grammar identity, oversized-input rejection, immutable edit error. Record bytes/node and navigation cost for the baseline arena.
- **Exit:** existing exact matchers can traverse a reopened indexed document without Tree-sitter reparsing and obtain the same observable node behavior.

### U3 — Packed storage and atomic snapshots

Implement content-addressed blocks, pack files with independently addressable document entries, checksummed manifests, atomic publication, reader pinning, and safe reclamation boundaries. Source/CST blocks are canonical; no projections are required yet.

- **Files:** `crates/index/src/storage/*`, `crates/index/tests/snapshot_publication.rs`.
- **Covers:** R15, R17-R18, R20; F1, F6; AE7-AE8; KTD6, KTD11.
- **Tests:** clean publish/reopen; unchanged content reuse; failed/canceled or ENOSPC build preserves prior manifest; fault points before block flush, manifest write, and pointer replacement; stale-writer rejection; concurrent reader remains pinned; corrupt current pointer falls back only to a validated prior manifest; missing/mixed-generation shard; orphan cleanup; pack checksum/corruption; no one-file-per-source assumption.
- **Exit:** a complete immutable source+CST snapshot can be safely built, published, reopened, and queried by document traversal.

### U4 — Normalized candidate-plan inspection

Expose a read-only normalized rule planning boundary without leaking mutable matcher internals. Expand utility references, preserve `RuleCore` as verifier, and compile all rule families into a conservative query IR. Any unsafe inspection emits the scoped universe.

- **Files:** a focused inspection API in `crates/config/src/rule/` and/or `crates/config/src/rule_core.rs`; narrow accessors in `crates/core/src/matcher/` when needed; `crates/index/src/query/ir.rs`, `compile.rs`.
- **Covers:** R4, R6-R7, R9-R10; F2; AE1-AE5; KTD7-KTD8.
- **Tests:** pattern/kind/regex/range/`nthChild`; all four relations and every `stopBy`; `all`/`any`/`not`; utilities; constraints; root metavariables; regex without literals; every normalized variant produces either a documented safe hint or `Unknown`; unsupported shapes compile to domain-typed `All`, never unsafe `None`.
- **Exit:** every supported rule produces an inspectable candidate plan plus the unchanged exact verifier.

### U5 — Search projections, postings, and statistics

Build kind postings, file-level trigram postings, conservative pattern atom postings, structural interval helpers, adaptive posting representations, and per-segment cardinality statistics. Persist projections independently from canonical arenas.

- **Files:** `crates/index/src/index/*`, posting serialization additions under `storage/`, focused module and integration tests.
- **Covers:** R6, R8-R10, R17, R26; AE1-AE5; KTD6, KTD9-KTD10.
- **Tests:** posting codec round trip; sparse/dense boundaries; domain-safe union/intersection and file/document/node conversions; required trigram extraction; Unicode/short literals; pattern atom soundness; descendant/ancestor/sibling expansion; mixed-generation and partial-coverage rejection; projection rebuild/fallback to arenas; storage byte accounting.
- **Exit:** every projection can return candidate file/node sets and statistics without becoming a correctness authority.

### U6 — Cost-aware planner, executor, scopes, and explain output

Combine rule IR, projections, and scopes into cardinality-aware plans. Stream persistent-node exact verification with cancellation, backpressure, limits, metrics, and mandatory completion status. Add differential parity across the full rule matrix.

- **Files:** `crates/index/src/query/planner.rs`, `executor.rs`, `explain.rs`, `request.rs`, `result.rs`, `crates/index/tests/query_parity.rs`, `candidate_superset.rs`.
- **Covers:** R4, R6-R13, R23; F2, F4; AE1-AE6, AE10; KTD2, KTD7, KTD12-KTD13.
- **Tests:** `exact_matches ⊆ candidates`; final equality with current matcher by file/document/range/captures/labels; each monotone domain conversion preserves the candidate superset; planner chooses selective postings and avoids harmful ones; broad universes stream without eager materialization; snapshot-scoped include/exclude; canceled/limited/failed queries are non-exhaustive; preorder document streaming; explain metrics agree with execution.
- **Exit:** the embedded kernel returns exhaustive, parity-proven results for all raw `RuleCore` families over a complete snapshot.

### U7 — Discovery, incremental updates, and compaction

Add a local discovery adapter matching current ignore defaults, explicit update/rescan APIs, content hashing, event batching hooks, changed-document rebuild, tombstones, posting microsegments, manifest replacement, and compaction while readers remain pinned.

- **Files:** `crates/index/src/discovery.rs`, `update.rs`, `compaction.rs`, `crates/index/tests/incremental.rs`; share or extract CLI discovery helpers only if this avoids behavior duplication without introducing an index-to-CLI dependency.
- **Covers:** R14-R18, R25; F1, F3; AE7; KTD11.
- **Tests:** corpus parity with current discovery; create/modify/rename/delete; newly ignored file; ignore-file change; language/grammar invalidation; one-file and 100-file batches; source changes during read; snapshot isolation; writer contention; reader process death/lease expiry; ENOSPC and crashes during compaction; microsegment compaction preserves result parity and never reclaims retained or pinned data.
- **Exit:** callers can keep a complete local index fresh through explicit events or rediscovery, with no mixed snapshots or stale ordinal reuse.

### U8 — VS Code-scale benchmark and end-to-end proof

Create an opt-in release benchmark harness, pin an exact upstream VS Code commit when the fixture is introduced, and record machine/corpus/index/query details. Compare every timed result against the current scanner first. Measure storage components and temporary peak separately.

- **Files:** `crates/index/benches/repository.rs`, `crates/index/tests/end_to_end.rs`, benchmark documentation or checked-in result schema under `crates/index/benches/`.
- **Covers:** R23-R26; F1-F3; AE10; KTD9-KTD11.
- **Scenarios:** kind-only; several pattern shapes/strictnesses; `kind + regex`; regex without required literals; every relation and `stopBy`; composites; `nthChild`; range; constraints; utilities; captures; injections; one-file edit; 100-file batch; rename/delete; ignore change; format/grammar invalidation.
- **Measurements:** discovered files/source bytes/languages/documents/nodes/injections/skips; build median; warm first-result and exhaustive median/p95; process-open query; candidates; bytes touched; RSS; persistent bytes/source byte; temporary peak; update and compaction latency.
- **Exit:** a reproducible report states which performance/storage targets pass, where time and bytes go, and which optimization should be attempted next. Timing is reported rather than asserted in shared CI.

## Verification Contract

### Correctness gates

1. Persistent CST conformance passes before projections are trusted.
2. Candidate-superset tests pass for every rule family and planner rewrite.
3. Final indexed results exactly match the current Tree-sitter-backed oracle for file, document, range, captures, and labels.
4. Corruption, incompatibility, cancellation, limits, and skipped inputs cannot produce an exhaustive-success summary.
5. Rewrite handoff tests reject stale hashes and rerun the exact live matcher before edit generation.
6. Randomized build/update/query/compact/restart sequences preserve manifest closure, source/CST hash coherence, snapshot isolation, exact-result parity, and live-pack reachability.

### Repository gates

Run from the workspace root:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --workspace --release --locked -- -D clippy::all
cargo test -p ast-grep-index
cargo test -p ast-grep-core -p ast-grep-config
cargo test --workspace
```

### Performance protocol

- Build with release optimizations and a fixed thread count; record OS, CPU, memory, ast-grep commit, VS Code commit, corpus discovery counts, and power state.
- Define cold build as an empty index directory through atomic publication of every projection required by the query suite.
- Measure warm first result after opening/mapping with warm OS page cache; separately report first query after process open and repeated in-process queries.
- Report median and p95 across repeated runs. Apply the sub-500 ms exhaustive target only to a named representative selective suite; report broad/pathological queries separately.
- Reject a latency result if its output has not first passed the differential oracle.
- Include source, CST, manifests, and all persistent projections in the storage ratio; report temporary build/compaction peak separately.

### Failure and lifecycle tests

- Inject cancellation/failure before block completion, before manifest replacement, and immediately after publication.
- Truncate/corrupt blocks and manifests; change format and grammar fingerprints; confirm typed failures.
- Pin readers across publication and compaction; confirm old data is reclaimed only after the last reader releases it.
- Exercise bounded queues, cancellation, and result limits; confirm terminal summaries remain truthful.
- Exercise stale writers, ENOSPC, orphaned temporary blocks, a corrupt current manifest with a valid predecessor, and a corrupt closure with no valid predecessor. Recovery must select exactly one complete generation or require rebuild.

## Definition of Done

- `crates/index` exists as `ast-grep-index`, follows workspace conventions, and has no CLI or database dependency.
- A versioned packed snapshot preserves the complete `Doc`/`SgNode` behavior of primary and injected Tree-sitter documents and reopens without reparsing corpus source.
- The planner supports every raw `RuleCore` family through conservative candidate sets, and the existing matcher exactly verifies persistent nodes.
- Candidate-superset and full-result differential suites pass, including captures, labels, utilities, constraints, relations, `stopBy`, `nthChild`, Unicode, errors, and injections.
- Snapshot publication, reopening, explicit updates, deletion/ignore handling, reader isolation, corruption handling, and compaction pass their lifecycle tests.
- The persistence fault matrix and randomized lifecycle model pass before benchmark results are accepted; no tested failure loses the last validated snapshot or reclaims reader-visible data.
- The public API exposes snapshot-bound file scopes, neutral streamed match records, explain metrics, cancellation/limits, and an unambiguous completion summary.
- Rewrite integration points require content-hash validation and fresh exact matching; persistent documents never mutate source.
- All repository verification commands pass.
- The pinned VS Code benchmark report includes correctness proof, corpus definition, warm/cold/update latency, candidates, bytes touched, RSS, persistent size, and temporary peak, and explicitly records whether each target was met.
- PostgreSQL/MongoDB/cloud integration remains possible through adapters without being required to build or use the kernel.
