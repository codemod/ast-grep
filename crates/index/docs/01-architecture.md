# Architecture

## 1. Product goal

**Goal:** provide ast-grep pattern search across public GitHub repositories.
The service can index up to one million repositories. Search runs against an
existing index. Cold indexing is an offline operation and can take longer.

Interactive targets are:

- less than 100 ms for a common warm first page;
- 100 to 500 ms is acceptable for a harder warm first page;
- 20 results on the first page;
- several seconds can be acceptable for an explicit exhaustive search;
- no full repository scan for a selective query.

The same engine must also work as a local embedded library and in a cloud
service.

## 2. Control plane and data plane

The design separates metadata work from search work.

### Control plane

**Proposed:** Postgres stores repositories, snapshots, file metadata,
CODEOWNERS, access rules, and index generation state. It resolves user filters
to a compact scope.

MongoDB can store similar metadata. Postgres is the preferred default because
transactions, joins, and grouping are central to this product.

### Data plane

**Current at repository scope:** the Rust engine stores immutable binary packs
and query projections. It finds candidate shards, finds candidate nodes, and
runs exact ast-grep verification.

**Proposed at global scope:** an index of indexes maps a query feature to shard
IDs across all repositories. Search workers read binary data from local SSD or
object storage. Hot route data stays in memory or memory-mapped files.

The database is not the leaf search engine. It must not contain one row for
each CST node or trigram occurrence.

## 3. Search path

```text
ast-grep YAML rule
        |
        v
conservative candidate plan
        |
        v
global route index
language + kind + text atoms + scope
        |
        v
candidate shard IDs
        |
        v
shard-local postings and graph joins
        |
        v
candidate node IDs
        |
        v
exact ast-grep verifier over stored source/CST
        |
        v
match IDs, ranges, captures, labels
        |
        v
database joins for path, owner, repository, and grouping
```

The global route must run before a repository is opened. The local projection
must run before a full CST document is opened when possible.

## 4. Three data layers

### Global route layer

The global layer stores small postings such as:

- language -> shard IDs;
- syntax kind -> shard IDs;
- byte, byte pair, or trigram -> shard IDs;
- optional structural signature -> shard IDs;
- repository or tenant scope -> shard IDs.

It answers: "Which shards can contain a match?"

### Shard-local projection layer

Each shard stores:

- file and document coordinates;
- kind -> node postings;
- token -> node postings;
- byte, pair, and trigram -> file postings;
- parent, subtree-end, sibling, field, range, and flag columns;
- cardinality statistics.

It answers: "Which nodes inside this shard can contain a match?"

### Exact data layer

The exact layer stores the source and enough CST data to implement the
`ast_grep_core::source::Doc` and `SgNode` contracts. The normal ast-grep matcher
can verify a candidate without reparsing the file.

It answers: "Is this candidate a real ast-grep match, and what did it capture?"

## 5. Correctness contract

Candidate indexes are conservative.

```text
exact matches are a subset of candidate matches
```

This means:

- a candidate stage can return extra files or nodes;
- a candidate stage must not remove a real match;
- unsupported or uncertain rules widen to all applicable files or nodes;
- only the exact verifier decides the final result.

Negation, metavariable equality, utility rules, root constraints, and complex
`stopBy` behavior need special care. An unsafe optimization is worse than a
scan because it can hide a valid match.

## 6. Local and cloud deployment

### Local

The caller chooses a directory for `SnapshotStore`. A future CLI can use a
configurable directory such as `.ast-grep/index`. The crate does not require a
database. It can discover files, build packs, open a snapshot, and search it in
one process.

### Cloud

The cloud service uses the same binary formats and query kernel. It adds:

- a metadata database;
- an object store for durable pack data;
- local SSD caches for hot packs;
- a global route service;
- access control and scope resolution;
- ranking, pagination, and result grouping.

The engine API remains database-neutral. This makes local and cloud behavior
easier to compare and test.

## 7. Important non-goals

- Do not invent a general-purpose database for the first production version.
- Do not store the full ancestor-descendant closure.
- Do not make every AST node a database row.
- Do not promise that every arbitrary rule has an index-only answer.
- Do not treat exhaustive search and first-page search as the same workload.
- Do not count cold indexing time as interactive query time.
