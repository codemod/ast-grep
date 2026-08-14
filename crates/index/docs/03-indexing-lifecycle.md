# Indexing lifecycle

## 1. Discovery

**Current:** local discovery uses the `ignore` crate. It follows the same main
ignore sources as the ast-grep CLI:

- hidden-file rules;
- parent ignore files;
- `.ignore` files;
- `.gitignore` files;
- global Git ignore rules;
- `.git/info/exclude`;
- caller override globs.

Discovery also skips:

- unsupported languages;
- empty files;
- files at least 4 MiB;
- unreadable or non-UTF-8 files;
- walker errors.

It returns files in deterministic path order and reports every skip reason.

The core index crate accepts language detection from an adapter. It does not
depend on the built-in language registry.

## 2. Cold indexing

Cold indexing means that no usable index exists for the repository snapshot.
The system must:

1. discover source files;
2. detect each language;
3. parse each primary and injected document with Tree-sitter;
4. copy the CST into a persistent graph representation;
5. build text, kind, token, and graph projections;
6. build shard route blocks;
7. write immutable packs;
8. publish a checked manifest generation.

Cold index time is not query time. For the public-search product, ingestion can
run offline before the repository becomes searchable.

## 3. Wide-tree build fix

An early CST builder looked up sibling ordinals by repeated scans. A parent
with `k` children could take `O(k^2)` work. Wide generated files made indexing
appear stuck.

**Current:** the builder uses a Tree-sitter cursor and monotone sibling links.
It builds a parent in `O(k)` time.

**Measured:** a synthetic 10,000-child node changed from about 25.46 seconds to
about 0.01 seconds. A TypeScript file with 583,723 nodes took about 48 ms for
the document build and about 276 ms for the complete projection path on the
measured machine. The fix is in commit `ec5e70ad`.

This result shows that the original indexing delay was an algorithmic bug. It
does not prove that global indexing is fully optimized.

## 4. Snapshot publication

**Current:** a writer holds an exclusive lease for one repository store. It
builds new blocks in staging. Publication checks that the base generation is
still current. It then:

1. flushes and syncs new pack data;
2. writes and syncs an immutable manifest;
3. moves the old current pointer to `PREVIOUS`;
4. atomically writes `CURRENT`;
5. opens a reader pinned to the new generation.

A stale writer cannot replace a newer generation.

## 5. Incremental updates

**Current:** an `UpdateBatch` coalesces file changes. The last mutation for one
file key wins.

An update can:

- add a file;
- replace a changed file and all its injected documents;
- delete a file;
- represent a rename as delete plus add.

Unchanged files reuse old blocks without reading or rewriting them. Their file
ordinals can be retargeted into the new dense catalog. Projection-native
snapshots also retarget surviving graph shards and rebuild route data for the
new generation.

The system rejects a mixed update that combines incompatible canonical and
projection-native storage modes.

## 6. Parse identity changes

A content hash tells the system whether source changed. It does not tell the
system whether parsing rules changed.

The file or document must be rebuilt when any of these change:

- grammar fingerprint;
- injection configuration fingerprint;
- parser-options fingerprint;
- language assignment;
- projection schema version.

This rule is required even when source bytes are unchanged.

## 7. Compaction and cleanup

**Current:** compaction can rewrite all live blocks into one new snapshot pack.
Old readers remain valid because their manifests and packs are immutable.

Orphan cleanup removes temporary files and packs that no retained manifest
references.

**Proposed:** production storage needs explicit reader leases or epochs. It
should retain `CURRENT`, `PREVIOUS`, and pinned generations. It should reclaim
expired, unpinned manifests and then their unused packs. Keeping every manifest
forever makes disk use grow without a bound.

## 8. Local and hosted ingestion

The kernel input is conceptually:

```text
(repository, path, language, exact source, content hash, parse identity)
```

Local mode gets this stream from the ignore walker. Hosted mode gets it from a
Git checkout, archive, or repository ingestion service. Both modes then use the
same parser, format, projection, and snapshot code.

## 9. Build metrics

Every build should record:

- discovered, indexed, skipped, and failed file counts;
- source bytes;
- primary and injected document counts;
- node counts by language;
- parse time;
- CST-copy time;
- graph and text projection time;
- route-build time;
- pack-write and publish time;
- peak memory;
- bytes by storage section;
- unchanged-block reuse rate.

Without these metrics, one slow stage can be mistaken for a general failure of
the architecture.
