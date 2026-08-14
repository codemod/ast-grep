# Search API and pagination

## 1. Current kernel API

**Current:** a search uses:

- a pinned `SnapshotReader`;
- one active language and `ParseIdentity`;
- a compiled `CandidatePlan` with its exact `RuleCore` verifier;
- a `SearchRequest` with snapshot, language, scope, limits, and cancellation;
- a synchronous result callback;
- a `SearchReport` with plan and completion data.

The callback provides backpressure. The executor cannot produce unbounded
results faster than the caller consumes them.

## 2. Work limits

The current request can bound:

- matches returned;
- files examined;
- candidates examined;
- indexed bytes touched.

It also supports cooperative cancellation.

When a limit stops the search, completion data must say why. A partial result
must not look like a complete negative result.

## 3. First-page search

The normal public-search request asks for 20 results.

The engine should:

1. pin the global index generation;
2. resolve the user's scope;
3. find and rank candidate shards;
4. open a small bounded set of shards;
5. use local postings and graph joins;
6. verify candidates exactly;
7. stop after 20 results;
8. return a cursor and completion status.

The engine must not perform an exhaustive search before it can return page one.

## 4. Cursor design

Use a keyset cursor, not a numeric offset.

An opaque cursor should contain or reference:

- query-plan digest;
- scope digest;
- global index generation;
- pinned repository snapshot set or generation;
- ranking version;
- last score bucket;
- last repository and shard ID;
- last file, document, and node ordinal;
- work already charged when budgets continue across pages.

Sign or authenticate a public cursor so a client cannot change its scope or
generation.

The next page resumes after the last sort key. It does not skip the first 20
results again.

## 5. Stable sort

A total order is required for stable pagination. One example is:

```text
(score desc, repository rank desc, repo_id, path, start_byte, document, node)
```

Tie-break fields prevent duplicates and omissions across page boundaries.

The cursor pins the index generation. A later repository update becomes visible
to a new search, not halfway through an existing result stream.

## 6. Shard scheduling

Rank shards with cheap information such as:

- rarity of matched route features;
- repository popularity or recency;
- path quality;
- expected exact matches;
- estimated candidate count;
- cache locality;
- shard byte size.

Open a small number in parallel. Preserve deterministic merge order. Stop
scheduling more work when the page is full or a budget is reached.

Sequentially opening shards can reduce wasted work but adds latency. Opening too
many in parallel reads unnecessary data. The concurrency limit must be measured.

## 7. Process-open and warm search

Process-open latency includes:

- opening manifests;
- validating pack metadata;
- decoding route blocks;
- building in-memory catalogs;
- filling caches.

Warm latency reuses this state.

The cloud service should use long-lived search workers. It should memory-map or
cache route segments and hot graph blocks. Local CLI mode can also keep a daemon
or use a compact manifest to reduce process-open cost.

## 8. Result enrichment

The search kernel should return stable IDs and compact match data. The control
plane then joins:

- repository owner and name;
- file path and directory;
- CODEOWNERS;
- branch and commit;
- visibility and access policy;
- language;
- repository popularity;
- user-defined grouping keys.

Examples:

```sql
group by repository
group by file owner
group by split_part(path, '/', 1)
```

This keeps the matcher independent from product metadata.

## 9. Exhaustive search

Exhaustive search is a different product operation. A broad rule can return
millions of matches. Its lower bound is the output size.

Offer one of these modes:

- paginated interactive search;
- asynchronous complete export;
- count or aggregate from supported exact indexes;
- sampled or capped analysis with an explicit incomplete status.

Do not promise sub-second exhaustive results for a rule that matches most nodes
in one million repositories.

## 10. Search observability

Each request should report:

- global candidate shards;
- shards rejected by local projections;
- graph/text shards opened;
- CST shards opened;
- CST shards with a final match;
- files and candidates examined;
- exact verifier calls;
- bytes read by route, graph, text, source, and CST sections;
- cache hits and misses;
- time to first result and first page;
- completion or limit reason.

The key precision metric is:

```text
CST shard precision = CST shards with a match / CST shards opened
```

This metric shows whether false positives are forcing expensive leaf reads.
