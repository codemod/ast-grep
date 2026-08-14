# Glossary

## Terms

**AST:**
Abstract syntax tree. It can omit punctuation and other concrete source detail.

**CST:**
Concrete syntax tree. It preserves the syntax detail that ast-grep and
Tree-sitter expose, including anonymous nodes.

**Candidate:**
A file, document, shard, or node that can contain a match. It is not necessarily
a final match.

**Canonical CST:**
The lossless stored syntax data used for exact navigation and matcher fallback.

**Cold build:**
Create an index when no usable index exists. This includes parsing and writing
all required data.

**Cold or process-open query:**
Run a query in a new process that must open manifests, routes, and caches. This
is different from cold index build.

**Control plane:**
The database and services that manage repositories, snapshots, permissions,
ownership, jobs, and active generations.

**Data plane:**
The route, posting, graph, source, CST, and verifier path that runs searches.

**Document:**
One syntax tree over a file source. A file can have a primary document and
injected documents.

**Exact verifier:**
The current ast-grep matcher that decides final semantics and captures.

**False positive:**
A candidate that does not become a final match.

**False negative:**
A real match that an earlier stage removed. The index design does not allow
this.

**Generation:**
An immutable published version of snapshot or global route metadata.

**Global router:**
The index of indexes that maps query features to shard IDs across repositories.

**Graph column:**
A compact array for one node property, such as parent, subtree end, sibling, or
field.

**Injected document:**
A syntax tree for a language embedded in another file, such as JavaScript in
HTML.

**Inverted index:**
A mapping from a feature to the places that contain it. Examples are kind to
node IDs and trigram to shard IDs.

**Keyset pagination:**
Pagination that resumes after the last stable sort key. It does not skip a
numeric offset from the beginning.

**Posting:**
A sorted list or bitmap of coordinates that contain one indexed feature.

**Preorder rank:**
A node ordinal assigned when the tree is visited before its children. Every
subtree becomes one contiguous rank interval.

**Projection:**
A rebuildable secondary index over source and CST data. It contains postings,
graph columns, and statistics.

**Route segment:**
An immutable global index file that maps sorted feature keys to shard postings.

**Scope:**
The repositories, files, tenants, owners, or paths that a query is allowed to
search.

**Shard:**
A bounded group of same-repository, same-grammar files and index data that a
search worker can open as one unit.

**Snapshot:**
One immutable repository index state, normally tied to a commit.

**Structural signature:**
A small route feature such as `(program, has, import_statement)`.

**Tree-sitter:**
The parser used during ingestion. Its live tree is copied into the persistent
CST format.

**Trigram:**
Three consecutive bytes. Required literal trigrams narrow text candidates.

**Warm query:**
A query that reuses an open reader, route data, and process caches.

## Complexity symbols

**`R`:**
Repositories in the complete catalog.

**`Z`:**
Shards selected by the global router.

**`F`:**
Files in the selected scope or shards.

**`N`:**
Syntax nodes in the selected files.

**`P`:**
Posting entries read while selecting candidates.

**`C`:**
Candidate nodes sent to exact verification.

**`A`:**
Outer candidates in a relation join.

**`B`:**
Inner candidates in a relation join.

**`M`:**
Final results returned or consumed.

**`K`:**
Distinct keys in a lookup dictionary, such as syntax kinds.

**`Qregex`:**
Cost of running the exact regex over one candidate range.

**`Qpattern`:**
Cost of running the exact ast-grep pattern matcher on one candidate node.

## Complexity notation

`O(1)` means bounded lookup work. It does not include returning an unbounded
number of results.

`O(log N)` usually means binary search in a sorted posting.

`O(A + B)` usually means a merge or interval sweep over two sorted postings.

`O(C * Qpattern)` means that `C` candidates each run the exact pattern matcher.
The planner's job is to make `C` small or prove some matches without that call.
