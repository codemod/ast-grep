---
title: Public Structural Search - Plan
type: feat
date: 2026-08-14
topic: public-structural-search
artifact_contract: ce-unified-plan/v1
artifact_readiness: requirements-only
product_contract_source: ce-brainstorm
execution: code
---

# Public Structural Search - Plan

## Goal Capsule

- **Objective:** Build a public web product that searches ast-grep patterns, regular expressions, and full YAML rules across a continuously growing index of high-impact public GitHub repositories.
- **Product authority:** The confirmed Product Contract below defines the first release. It extends the existing repository-local index kernel into a hosted public-search system.
- **Initial milestone:** Start with 100 high-impact repositories while discovery, prioritization, refresh, and indexing continue in the background.
- **Open blockers:** Planning must preserve the 14 kB compressed initial-load budget and must not treat the current repository-local router as sufficient for cross-repository serving.

---

## Product Contract

### Summary

Build a fast public structural-code-search service over continuously indexed GitHub repositories. Structural accuracy is the differentiator, while global coverage and fast first-page results are required product qualities.

### Problem Frame

Existing public code search is primarily text-oriented, while ast-grep users need syntax-aware patterns, relations, captures, and full rule semantics across repositories. Cloning repositories and running local scans does not provide an interactive global corpus.

The repository-local index kernel already preserves exact matching semantics and serves many selective queries efficiently. It does not yet have a production global router, and one measured selective negative query opened every repository in the 14-repository benchmark, read about 242 MB, and took seconds. A hosted product must avoid turning remote object-store reads into the normal query path.

### Key Decisions

- **One shared public search experience for developers, codemod authors, and security researchers.** (session-settled: user-directed — chosen over separate persona-specific products: all three actors benefit from the same structural query surface.) Governs R1-R4.
- **Pattern, regex, and full YAML modes ship before natural-language translation.** (session-settled: user-directed — chosen over including natural-language queries in the first release: explicit structural query modes establish the core product first.) Governs R1.
- **Continuously expand an impact-prioritized public corpus after an initial 100 repositories.** (session-settled: user-directed — chosen over a fixed corpus milestone: the system must prove ongoing discovery and indexing from the start.) Governs R6-R9.
- **Use Azure Blob Storage Hot LRS for canonical index packs.** (session-settled: user-directed — chosen over ZRS: index packs are reconstructible and lower long-term storage cost is worth accepting single-datacenter recovery risk.) Governs R14-R17.
- **Use Diesel with tool-generated SQL migrations.** (session-settled: user-directed — chosen over a Rust-native migration ORM: retain Diesel while avoiding hand-authored migration SQL.) Governs R21.
- **Keep the initial search product anonymous and read-only.** (session-settled: user-approved — chosen over accounts and saved-search features: the confirmed scope centers on public search.) Governs R3 and R19.

The hosted data flow keeps durable state separate from disposable acceleration:

```mermaid
flowchart TB
  GitHub["Public GitHub repositories"] --> Discover["Discovery and impact prioritization"]
  Discover --> Indexers["AKS index workers"]
  Indexers --> Blob["Azure Blob Hot LRS: immutable index packs"]
  Indexers --> Postgres["Azure PostgreSQL: catalog and generations"]
  Blob --> Cache["Disposable node-local SSD cache"]
  Postgres --> Router["Hot global route catalog"]
  Router --> Search["AKS search workers"]
  Cache --> Search
  Search --> API["Public search API"]
  API --> Web["Tiny Preact web shell"]
```

### Actors

- A1. **Developer:** Finds structural examples and implementation patterns across public code.
- A2. **Codemod author:** Measures candidate transformations and rule coverage across ecosystems.
- A3. **Security researcher:** Searches for vulnerable or risky syntax patterns across repositories.
- A4. **Index operator:** Observes crawl growth, refresh health, storage, cache behavior, and query cost.
- A5. **Indexer system:** Discovers, prioritizes, fetches, parses, publishes, and refreshes repository snapshots.
- A6. **Search system:** Routes global queries, reads local projections, verifies exact matches, ranks results, and reports completion state.

### Requirements

**Search behavior**

- R1. The search surface must support interactive ast-grep patterns, regular expressions, and full ast-grep YAML rules.
- R2. Indexed search must preserve exact ast-grep semantics and 100% result parity with the authoritative matcher on the same bytes.
- R3. One query must search all active public repositories in the indexed corpus without requiring an account.
- R4. Results must identify repository, revision, path, language, source range, matched source, captures, and whether the requested work completed exhaustively.
- R5. Selective interactive queries must use a global route that avoids scanning every repository or opening unrelated CST packs.

**Corpus and freshness**

- R6. The initial deployable corpus must contain 100 high-impact public GitHub repositories.
- R7. Discovery must continue adding repositories in the background after the initial corpus is available.
- R8. Crawl and refresh priority must be impact-based, using signals such as stars while allowing the formula to evolve without changing search semantics.
- R9. Default-branch refresh frequency must vary by impact tier, with higher-impact repositories refreshed more often.
- R10. Only currently public repositories may remain active in public search; repositories that become unavailable or private must leave the active corpus.

**Web performance**

- R11. The compressed initial transfer of HTML, JavaScript, and CSS must total less than 14 kB, excluding API responses and browser-provided fonts.
- R12. The web application must use Preact ISO, Panda CSS, Vite, and the browser's default sans-serif font stack without downloading fonts.

**Persistence and Azure deployment**

- R13. PostgreSQL must store repositories, impact signals, crawl jobs, snapshots, active generations, and object metadata, while large source, CST, graph, and posting packs remain outside PostgreSQL.
- R14. Immutable index packs must be durably stored in Azure Blob Storage Hot LRS in Central US and addressed by immutable identity with size and checksum metadata.
- R15. Search workers must use a bounded, disposable local SSD cache and must never rely on that cache as the only copy of authoritative data.
- R16. Global route data must stay hot, while projection and CST packs may be admitted to the local cache according to measured query value and size.
- R17. A cache miss must use atomic download, checksum validation, bounded concurrency, and a per-query remote-byte budget before the pack becomes readable.
- R18. Container images and the Helm chart must be publishable to Azure Container Registry, and the chart must deploy the application workloads to AKS while referencing managed persistent Azure services.

**Product boundaries**

- R19. The first release is anonymous and read-only, without accounts, saved searches, private repositories, or write operations.
- R20. Broad searches must return a bounded ranked page interactively; work that cannot fit interactive query budgets must expose an asynchronous exhaustive path or an explicit non-exhaustive completion state.
- R21. Database access must use Diesel, and schema changes must be committed as tool-generated SQL migration files that are reviewed but not hand-authored.

### Key Flows

- F1. **Discover and prioritize repositories**
  - **Trigger:** The scheduler has crawl capacity or a refresh tier is due.
  - **Actors:** A4, A5
  - **Steps:** Discover public repositories, update impact signals, rank eligible work, and enqueue the highest-impact repository that fits current capacity.
  - **Outcome:** The corpus grows continuously and higher-impact repositories receive fresher snapshots.
  - **Covers:** R6-R10.

- F2. **Build and publish an index snapshot**
  - **Trigger:** A repository is new or due for refresh.
  - **Actors:** A5
  - **Steps:** Fetch the default-branch revision, build immutable packs with the existing index kernel, upload verified packs, record metadata, and atomically activate a complete generation.
  - **Outcome:** Readers see either the previous complete snapshot or the new complete snapshot, never a mixed generation.
  - **Covers:** R9, R13-R15.

- F3. **Run a selective public search**
  - **Trigger:** A1, A2, or A3 submits a pattern, regex, or YAML rule.
  - **Actors:** A1/A2/A3, A6
  - **Steps:** Compile the query, select shards through the hot global route, consult cached projections, exact-verify candidates, rank matches, and stream a bounded page with completion state.
  - **Outcome:** The user receives correct cross-repository matches without corpus-wide fanout.
  - **Covers:** R1-R5, R16-R17, R20.

- F4. **Hydrate a missing pack**
  - **Trigger:** A selected shard is absent from the local cache.
  - **Actors:** A6
  - **Steps:** Check the query budget, fetch the immutable pack from Blob Storage, validate it, publish it atomically into the cache, and continue the pinned query generation.
  - **Outcome:** Cache misses remain bounded and cannot expose partial or corrupt data.
  - **Covers:** R14-R17.

- F5. **Handle a broad query**
  - **Trigger:** The global route predicts that an interactive search would exceed result, shard, or remote-byte budgets.
  - **Actors:** A1/A2/A3, A6
  - **Steps:** Rank candidate shards, return the bounded interactive page, and expose asynchronous exhaustive execution or an explicit limited state.
  - **Outcome:** Broad queries do not evict the useful cache working set or create unbounded Blob reads.
  - **Covers:** R5, R17, R20.

- F6. **Recover from worker or node loss**
  - **Trigger:** An AKS pod or node with cached packs disappears.
  - **Actors:** A4, A6
  - **Steps:** Replace the workload, reload global routes, and lazily or proactively rehydrate verified packs from Blob Storage.
  - **Outcome:** Search capacity recovers without data loss because the local cache is disposable.
  - **Covers:** R14-R18.

### Acceptance Examples

- AE1. **Covers R1-R5.** Given a pattern that exists in several indexed repositories, when an anonymous user searches it, then the result page contains exact matches from multiple repositories with revision, path, range, and completion state.
- AE2. **Covers R2 and R5.** Given a selective negative rule whose kinds and text occur widely but whose full structure does not match, when it runs over a synthetically enlarged corpus, then it returns no false matches and does not open repository CST packs in proportion to total repository count.
- AE3. **Covers R6-R9.** Given the first 100 repositories are indexed, when crawl capacity remains available, then the scheduler continues discovering and indexing additional public repositories while refreshing higher-impact repositories more frequently.
- AE4. **Covers R10.** Given an indexed repository becomes private or unavailable, when discovery refreshes its catalog state, then it is removed from the active public search scope.
- AE5. **Covers R11-R12.** Given a clean browser cache, when the search page first loads with production compression, then the combined HTML, JavaScript, and CSS transfer is below 14 kB and no font resource is requested.
- AE6. **Covers R14-R17.** Given a selected immutable pack is missing locally, when a query can hydrate it within budget, then the worker validates the downloaded bytes before using them and future queries can reuse the local copy.
- AE7. **Covers R15 and R18.** Given an AKS node is replaced, when its search workload restarts, then repository catalog state and canonical packs remain available and the node rebuilds only disposable cache state.
- AE8. **Covers R17 and R20.** Given a query would require excessive remote reads, when it reaches the interactive budget, then the service stops interactive hydration and reports a bounded or asynchronous path without claiming exhaustive completion.
- AE9. **Covers R21.** Given a schema change, when its migration is prepared, then the committed SQL was generated by tooling, is reviewable, and runs through the application's embedded Diesel migration workflow.

### Success Criteria

- Indexed results maintain 100% parity with the current matcher for the supported query corpus.
- Common warm first pages complete in under 100 ms, harder warm first pages in under 500 ms, and selective global routing completes under 50 ms p95 on the reference hosted benchmark.
- Selective query work depends on routed postings, candidate shards, candidates, and returned matches rather than total repository count.
- A supported selective negative query opens fewer than 10 CST shards as the synthetic repository count grows.
- The production web-shell budget passes under the conditions defined by R11-R12.
- The initial and continuously growing corpus behavior defined by R6-R9 runs without manual batch launches.
- Hosted benchmarks report cache hit rate, remote bytes, Blob operations, packs admitted and evicted, shards opened, candidates verified, first-result latency, and completion state.

### Scope Boundaries

**Deferred for later**

- Natural-language queries translated into ast-grep rules.
- Accounts, saved searches, alerts, private repositories, and organization-specific scopes.
- Equal freshness for the full corpus, full repository history, every branch, and every commit.
- Multi-region serving and ZRS, GRS, or GZRS replication for index packs.
- Synchronous exhaustive execution for queries that exceed interactive budgets.

**Outside this product's identity**

- A text-only search product that weakens or bypasses ast-grep semantics for speed.
- Storing CST nodes or large posting payloads as PostgreSQL rows or `bytea` blobs.
- Treating a node-local cache as persistent storage.

### Dependencies and Assumptions

- The existing `ast-grep-index` crate remains the semantic and storage kernel for repository snapshots.
- A new global route must be proven before the product scales beyond the initial corpus.
- GitHub API access, rate limits, repository licensing, deletion handling, and acceptable-use rules constrain discovery and refresh throughput.
- Central US supports the selected AKS node families and storage services; local SSD capacity is a performance resource, not a durability mechanism.
- LRS accepts the possibility of temporary unavailability or unrecoverable pack loss from a datacenter-level event; the service can rebuild eligible public repository packs from source.
- PostgreSQL control-plane data needs its own backup and high-availability policy because it is not equivalent to rebuildable index packs.

### Outstanding Questions

**Deferred to planning**

- Select the Rust HTTP framework and asynchronous Diesel integration.
- Define the first impact-scoring formula, crawl quotas, and refresh-tier intervals.
- Select the AKS node family, local cache capacity, cache admission policy, and prewarming strategy for Central US.
- Select the migration-generation toolchain that produces reviewable Diesel-compatible SQL.
- Define ranking, pagination, interactive query budgets, and the asynchronous exhaustive job contract.
- Define the initial supported-language set and expansion policy.

### Sources and Research

- `docs/plans/2026-08-11-001-feat-persistent-cst-index-plan.md` defines the repository-local persistent index contract and performance targets.
- `crates/index/docs/04-shards-and-routing.md` documents the current local router, missing global router, and proposed global route acceptance criteria.
- `crates/index/docs/09-performance-and-benchmarks.md` records the 14-repository benchmark and the 242 MB selective-negative outlier.
- `crates/index/docs/10-production-roadmap.md` prioritizes the global router and structural false-positive reduction before hosted scale.
- [Azure Blob Storage pricing](https://azure.microsoft.com/en-us/pricing/details/storage/blobs/) provides region- and redundancy-specific storage and operation prices.
- [Azure Storage redundancy](https://learn.microsoft.com/en-us/azure/storage/common/storage-redundancy) defines LRS and ZRS failure domains and durability characteristics.
- [Azure Blob Storage performance checklist](https://learn.microsoft.com/en-us/azure/storage/blobs/storage-performance-checklist) recommends same-region placement and Premium Block Blob for workloads requiring consistently low latency.
