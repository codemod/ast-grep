# ast-grep index design

This directory describes the persistent search engine in `ast-grep-index`.
It also describes the production design that is not implemented yet.

The long-term product goal is a free public code search service. It should
search up to one million public repositories with ast-grep rules. It should
feel like grep.app or Sourcegraph search, but it should understand syntax.

## Status labels

Each document uses these labels:

- **Current**: the crate implements this now.
- **Measured**: a dated benchmark measured this behavior.
- **Proposed**: this is the next production design. It is not complete.
- **Goal**: this is a target, not a measured result.

This distinction is important. The crate has a working repository-local
router. It does not yet have the global router for one million repositories.

## Reading order

1. [Architecture](01-architecture.md) explains the complete system.
2. [Storage format](02-storage-format.md) explains source, CST, packs, and
   Tree-sitter.
3. [Indexing lifecycle](03-indexing-lifecycle.md) explains discovery, build,
   updates, and compaction.
4. [Shards and routing](04-shards-and-routing.md) explains how a query finds
   the correct repositories and shards.
5. [Query planning](05-query-planning.md) explains kind, regex, pattern, and
   relation rules.
6. [Graph relations](06-graph-relations.md) explains `inside`, `has`, sibling
   rules, fields, and `stopBy`.
7. [Database integration](07-database-integration.md) explains Postgres,
   MongoDB, scopes, and CODEOWNERS.
8. [Search API and pagination](08-search-api-and-pagination.md) explains first
   pages, cursors, limits, and result joins.
9. [Performance](09-performance-and-benchmarks.md) records targets, results,
   complexity, and required measurements.
10. [Production roadmap](10-production-roadmap.md) orders the work needed for
    public search.
11. [Glossary](11-glossary.md) defines the terms and symbols used here.

## Main design rule

The engine has three stages:

```text
global route -> shard-local candidate search -> exact ast-grep verification
```

The first two stages must never remove a real match. They may return extra
candidates. The last stage removes those false positives and preserves current
ast-grep semantics.

The main performance objective is to reduce false positives before the engine
opens source or CST data. A selective query should not visit every repository,
file, or node.
