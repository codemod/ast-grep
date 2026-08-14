# Database integration

## 1. Recommendation

Use a normal database for metadata and a specialized binary search engine for
postings, graph data, source, and CST data.

The recommended first production stack is:

- Postgres for metadata, transactions, scopes, ownership, and grouping;
- object storage for durable immutable index segments;
- local SSD or memory-mapped files for hot search data;
- the `ast-grep-index` Rust kernel for routing, graph joins, and verification.

Building a new general-purpose database is not required. The specialized part
is the leaf index format and query engine.

## 2. Why Postgres

Postgres is a good control plane because the product needs:

- atomic active-snapshot changes;
- repository and branch metadata;
- user and organization permissions;
- CODEOWNERS joins;
- directory and repository grouping;
- job state and retries;
- ordinary filters and reporting.

MongoDB can model the same main records. It is less natural for the many joins
in result enrichment. Neither system should store millions of node rows for
each repository.

## 3. Core schema

The exact SQL types can change. The important part is the entity boundary.

```sql
create table repositories (
  repo_id          bigint primary key,
  provider         text not null,
  owner            text not null,
  name             text not null,
  default_branch   text,
  visibility       text not null,
  archived         boolean not null default false,
  stars            integer,
  updated_at       timestamptz not null,
  unique (provider, owner, name)
);

create table repository_snapshots (
  snapshot_id      uuid primary key,
  repo_id          bigint not null references repositories,
  commit_sha       text not null,
  generation       bigint not null,
  status           text not null,
  created_at       timestamptz not null,
  unique (repo_id, commit_sha)
);

create table active_repository_snapshots (
  repo_id          bigint primary key references repositories,
  snapshot_id      uuid not null references repository_snapshots
);

create table grammars (
  grammar_id       bigint primary key,
  language_key     text not null,
  grammar_fingerprint bytea not null,
  injection_fingerprint bytea not null,
  parser_options_fingerprint bytea not null,
  unique (
    language_key,
    grammar_fingerprint,
    injection_fingerprint,
    parser_options_fingerprint
  )
);

create table files (
  file_id          bigint primary key,
  snapshot_id      uuid not null references repository_snapshots,
  file_ordinal     integer not null,
  path             text not null,
  grammar_id       bigint not null references grammars,
  content_hash     bytea not null,
  source_bytes     integer not null,
  source_object    text not null,
  source_offset    bigint not null,
  source_length    integer not null,
  unique (snapshot_id, file_ordinal),
  unique (snapshot_id, path)
);

create table search_shards (
  shard_id         bigint primary key,
  snapshot_id      uuid not null references repository_snapshots,
  repo_id          bigint not null references repositories,
  grammar_id       bigint not null references grammars,
  shard_ordinal    integer not null,
  file_count       integer not null,
  source_bytes     bigint not null,
  node_count       bigint not null,
  graph_object     text not null,
  text_object      text not null,
  cst_object       text,
  checksum         bytea not null,
  unique (snapshot_id, shard_ordinal)
);

create table index_generations (
  generation_id    bigint primary key,
  state            text not null,
  created_at       timestamptz not null,
  activated_at     timestamptz
);

create table route_segments (
  segment_id       bigint primary key,
  generation_id    bigint not null references index_generations,
  grammar_id       bigint references grammars,
  feature_type     text not null,
  key_prefix       bytea,
  level            integer not null,
  object_key       text not null,
  checksum         bytea not null,
  byte_length      bigint not null,
  min_shard_id     bigint,
  max_shard_id     bigint
);
```

Large postings remain inside the object named by `object_key`. A route segment
maps sorted feature keys to delta-compressed shard ID postings.

## 4. CODEOWNERS schema

CODEOWNERS rules are ordered path rules. Store both the source rules and a
resolved form for active snapshots.

```sql
create table owners (
  owner_id         bigint primary key,
  provider         text not null,
  owner_name       text not null,
  unique (provider, owner_name)
);

create table codeowner_rules (
  rule_id          bigint primary key,
  snapshot_id      uuid not null references repository_snapshots,
  rule_order       integer not null,
  pattern          text not null
);

create table codeowner_rule_owners (
  rule_id          bigint not null references codeowner_rules,
  owner_id         bigint not null references owners,
  primary key (rule_id, owner_id)
);

create table file_owners (
  snapshot_id      uuid not null references repository_snapshots,
  file_ordinal     integer not null,
  owner_id         bigint not null references owners,
  primary key (snapshot_id, file_ordinal, owner_id)
);
```

`file_owners` is a materialized result. It makes search filtering and grouping
cheap. Rebuild it when the active CODEOWNERS file or file catalog changes.

## 5. Scope handles

A SQL filter should not be baked into every ast-grep rule argument.

Instead:

1. the database resolves metadata filters;
2. it writes or returns a compact repository or shard bitmap;
3. the search engine receives an opaque scope handle;
4. the global router intersects its postings with that scope.

Example filters:

```sql
where repositories.visibility = 'public'
  and repositories.archived = false
  and file_owners.owner_id = $owner
```

The handle can point to:

- an in-memory bitmap in one service process;
- a short-lived distributed cache object;
- a persisted immutable bitmap;
- an embedded local `FileSet`.

Passing a million file IDs in every function call is unnecessary overhead.

## 6. Table-valued search interface

Conceptually, the database integration can expose:

```sql
select m.repo_id, f.path, m.start_byte, m.end_byte, o.owner_name
from ast_grep_matches(
  query_plan  => $1,
  scope_handle => $2,
  page_size   => 20,
  cursor      => $3
) as m
join files f
  on f.snapshot_id = m.snapshot_id
 and f.file_ordinal = m.file_ordinal
left join file_owners fo
  on fo.snapshot_id = m.snapshot_id
 and fo.file_ordinal = m.file_ordinal
left join owners o on o.owner_id = fo.owner_id;
```

`ast_grep_matches` returns rows such as:

- repository ID;
- snapshot ID and generation;
- file ordinal;
- document ordinal;
- node ordinal;
- byte range;
- captures and labels;
- score and continuation key.

The `where` clause is not hidden inside the UDF. Search scope is one explicit
input. Normal SQL can join and group the returned result table.

## 7. Decoupling from the database

The Rust kernel already uses domain IDs, snapshot readers, file scopes, search
requests, and owned result records. It does not need a Postgres connection.

Adapters can provide:

- an embedded Rust API;
- a local CLI;
- an HTTP or gRPC search service;
- a Postgres table function;
- a MongoDB-backed control service.

This boundary prevents metadata concerns from changing exact matcher semantics.

## 8. Update transaction

A hosted repository update can use this order:

1. create a pending repository snapshot row;
2. build immutable shard and route objects;
3. verify hashes, coverage, and grammar identity;
4. write route-segment metadata;
5. mark the snapshot ready;
6. atomically change `active_repository_snapshots` and global generation state;
7. later remove unreferenced objects after the reader grace period.

Queries pin both a global index generation and repository snapshot generations.
This gives stable pagination while updates continue.
