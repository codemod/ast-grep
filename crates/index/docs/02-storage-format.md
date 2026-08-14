# Storage format

## 1. What the index stores

**Current:** the index stores both exact source text and processed syntax data.
It does not store only one of them.

The source is required for:

- regex verification;
- exact node text;
- ast-grep patterns with text terminals;
- captures and result snippets;
- byte-accurate fixes and ranges.

The CST is required for:

- node kinds;
- parent and child navigation;
- sibling navigation;
- fields;
- named, missing, error, and extra flags;
- fast subtree traversal;
- exact ast-grep structural semantics without parsing again.

Secondary projections store postings and graph columns. They are rebuildable
from source and CST data.

## 2. It is not JSON or CBOR

**Current:** CST documents and projections use custom deterministic binary
formats. They are not JSON and they are not CBOR.

The canonical CST document starts with:

- magic bytes `SGCSTIDX`;
- format version;
- a format fingerprint;
- language length;
- source length;
- node, kind, and field counts;
- primary or injected document ordinal;
- grammar, injection, and parser-option fingerprints;
- source hash;
- payload checksum.

Projection and route blocks have separate magic bytes, versions, checksums, and
size limits. Pack blocks can be raw or LZ4-compressed.

**Current exception:** the small snapshot manifest and pointer files use JSON.
The large source, CST, graph, text, and route payloads use binary files.

## 3. Canonical CST arena

Nodes have a document-local preorder ordinal. The current packed arena records:

- `parent_delta`;
- exclusive `subtree_end`;
- first child;
- next and previous raw sibling;
- next and previous observable sibling;
- starts used by Tree-sitter-compatible `next_all` and `prev_all` behavior;
- child count;
- kind dictionary ordinal;
- field dictionary ordinal;
- start and end byte;
- node flags.

Preorder has two useful properties:

1. A node ID is a compact integer.
2. A complete subtree is one contiguous ordinal range.

The arena also stores kind and field dictionaries plus newline offsets.

## 4. Kinds and fields

Tree-sitter kind and field IDs are grammar-local. They are not stable database
identifiers across grammar builds.

**Current:** the persisted data stores stable names and the runtime ID that was
active at build time. On open, the crate maps the names to IDs in the active
grammar. It rejects data when the mapping is not valid.

A complete parse identity contains:

- a stable language key;
- a grammar fingerprint;
- an injection configuration fingerprint;
- a parser-options fingerprint.

This prevents a CST built with one grammar from being read as if it came from
another grammar.

## 5. Tree-sitter's role

Tree-sitter unlocks grammar-aware ingestion. It parses source and exposes the
complete live CST.

Tree-sitter nodes contain pointers into a live tree. Those nodes cannot be used
as a stable persistent format. During ingestion, `DocumentBuilder` walks the
Tree-sitter tree and copies all observable data into the packed arena. The
stored arena does not retain a Tree-sitter tree or parser pointer.

After reopen, `IndexedDoc` implements the same `Doc` and `SgNode` interfaces
that ast-grep uses. Therefore the existing matcher can run on the stored CST.
Search does not need to parse the source again.

Tree-sitter still matters when:

- a new or changed file enters the index;
- a grammar or parser option changes;
- an injection configuration changes;
- exact parity tests compare stored navigation with a live parse.

## 6. Source sharing and injections

A file can have a primary document and injected documents. For example, one
HTML file can contain JavaScript or CSS syntax trees.

Each document has a dense document ordinal and its own language identity. All
documents can share one exact source allocation. A match coordinate therefore
needs:

```text
(repository, snapshot, file, document, node)
```

File and node alone are not enough because node ordinal zero exists in each
injected document.

## 7. Packs, manifests, and snapshots

**Current:** `SnapshotStore` is a database-neutral directory with:

- immutable pack files;
- immutable JSON manifests;
- a `CURRENT` pointer;
- a `PREVIOUS` pointer;
- temporary staging files during publication.

Each pack has a generation, length, and checksum. Each block has a content
hash, pack name, offset, stored length, decoded length, and codec.

Publication writes new data off-manifest. It syncs the data and then changes
the small pointer atomically. A reader pins one validated manifest generation.
Existing readers can continue while a new generation is published.

## 8. Where files live

The caller supplies the root directory to `SnapshotStore::open`. The crate has
no fixed global path.

Examples:

- the 2026-08-14 public-search benchmark used
  `/private/tmp/ast-grep-public-corpus/.ast-grep-public-index-v9-compact`;
- a local CLI can choose `.ast-grep/index` or a user cache directory;
- a cloud worker can cache packs on SSD while object storage remains durable.

The database stores object keys and offsets. It does not need to store the
large binary payload itself.

## 9. Offset width and file limit

**Current:** discovery rejects a file whose UTF-8 source is at least `2^22`
bytes. This is a 4 MiB exclusive upper bound. The name `u22` describes this
domain limit. Rust storage fields still use `u32`; the current codec does not
use a native 22-bit integer type.

The 4 MiB limit is useful because it:

- bounds offsets and allocations;
- excludes unusual generated or minified files;
- supports later bit packing;
- reduces a single-file denial-of-service risk.

## 10. Storage optimization rules

The soft storage target is about 2 times source bytes or less. The engine must
not reach this target by making every query slow.

Useful techniques are:

- store source once for primary and injected documents;
- use delta-encoded sorted postings;
- use sparse or dense postings based on cardinality;
- use preorder deltas instead of wide pointers where possible;
- keep graph and text sections separate so a query reads only what it needs;
- compress immutable blocks;
- reuse unchanged blocks between snapshots;
- intern repeated language, kind, field, and pack names;
- derive row and column from newline offsets;
- use compact columnar sections for hot fields.

The benchmark must report every component. It must not hide source, manifest,
pack, graph, or text bytes.
