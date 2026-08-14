use super::manifest::{
  BlockLocation, DocumentRecord, FileRecord, MANIFEST_VERSION, Manifest, ManifestPointer,
  ProjectionRecord, ProjectionRouteRecord,
};
use super::pack::{self, StagingPack};
use crate::format::checksum;
use crate::{
  ContentHash, DocumentCoordinate, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey,
  ProjectionAvailability, ProjectionError, ProjectionIndex, ProjectionRouteIndex, RepositoryId,
  Snapshot, SnapshotId,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;

const CURRENT_POINTER: &str = "CURRENT";
const PREVIOUS_POINTER: &str = "PREVIOUS";
const WRITER_LOCK: &str = "writer.lock";

/// A failure while building, publishing, or reading an immutable snapshot.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum StorageError {
  /// No snapshot pointer has been published in this store.
  #[error("no snapshot has been published")]
  NoPublishedSnapshot,
  /// Another writer currently owns the store's exclusive writer lease.
  #[error("another snapshot writer owns this index directory")]
  WriterBusy,
  /// A filesystem operation failed.
  #[error("failed to {operation}: {source}")]
  Io {
    /// Operation that failed.
    operation: &'static str,
    /// Underlying filesystem error.
    #[source]
    source: std::io::Error,
  },
  /// A published pointer is malformed or its checksum does not match.
  #[error("published snapshot pointer is corrupt")]
  CorruptPointer,
  /// A manifest is malformed, inconsistent, or incomplete.
  #[error("invalid snapshot manifest: {0}")]
  InvalidManifest(&'static str),
  /// A manifest belongs to another repository.
  #[error("snapshot manifest belongs to repository {actual}, expected {expected}")]
  RepositoryMismatch {
    /// Repository requested when the store was opened.
    expected: RepositoryId,
    /// Repository recorded in the manifest.
    actual: RepositoryId,
  },
  /// The current generation changed after this build started.
  #[error("stale snapshot writer: started at generation {expected}, current is {actual}")]
  StaleWriter {
    /// Generation observed when the build started.
    expected: u64,
    /// Generation observed before publication.
    actual: u64,
  },
  /// An immutable pack is missing or failed its whole-pack checksum.
  #[error("immutable pack `{0}` is missing or corrupt")]
  PackCorrupt(String),
  /// An independently addressed block failed its content checksum.
  #[error("content-addressed block is corrupt")]
  BlockCorrupt,
  /// Two unequal document blocks produced the same content address.
  #[error("content-address collision between unequal document blocks")]
  HashCollision,
  /// A requested file ordinal does not exist in this snapshot.
  #[error("file ordinal {0} does not exist in this snapshot")]
  FileNotFound(FileOrdinal),
  /// A requested document ordinal does not exist in its file.
  #[error("document ordinal {document} does not exist in file {file}")]
  DocumentNotFound {
    /// File that was searched.
    file: FileOrdinal,
    /// Document that was searched.
    document: DocumentOrdinal,
  },
  /// This snapshot stores the exact graph CST instead of a duplicate canonical arena.
  #[error("canonical document is unavailable for file {file}, document {document}")]
  CanonicalDocumentUnavailable {
    /// File whose graph projection is canonical.
    file: FileOrdinal,
    /// File-local document ordinal.
    document: DocumentOrdinal,
  },
  /// A canonical-only update path cannot preserve a projection-native snapshot.
  #[error("projection-native snapshot requires projection-aware rebuild")]
  ProjectionNativeRebuildRequired,
  /// A present rebuildable projection failed checked decoding or completeness validation.
  #[error("invalid search projection: {0}")]
  Projection(#[from] ProjectionError),
  /// A canonical document block is malformed or incoherent with file metadata.
  #[error("invalid persistent document: {0}")]
  Document(#[from] crate::DocumentFormatError),
}

impl StorageError {
  pub(crate) fn io(operation: &'static str, source: std::io::Error) -> Self {
    Self::Io { operation, source }
  }
}

/// A database-neutral directory containing immutable packs and snapshot manifests.
#[derive(Clone, Debug)]
pub struct SnapshotStore {
  root: PathBuf,
  repository: RepositoryId,
}

impl SnapshotStore {
  /// Opens or initializes a store for one stable repository identity.
  pub fn open(path: impl AsRef<Path>, repository: RepositoryId) -> Result<Self, StorageError> {
    let root = path.as_ref().to_path_buf();
    fs::create_dir_all(root.join("packs"))
      .map_err(|error| StorageError::io("create pack directory", error))?;
    fs::create_dir_all(root.join("manifests"))
      .map_err(|error| StorageError::io("create manifest directory", error))?;
    Ok(Self { root, repository })
  }

  /// Acquires the exclusive writer lease and starts an off-manifest build.
  pub fn begin_snapshot(&self, snapshot: SnapshotId) -> Result<SnapshotWriter, StorageError> {
    let lease = WriterLease::acquire(&self.root)?;
    let previous = match self.read_pointer(CURRENT_POINTER) {
      Ok(pointer) => Some(self.open_pointer(pointer)?),
      Err(StorageError::NoPublishedSnapshot) => None,
      Err(error) => return Err(error),
    };
    let base_generation = previous.as_ref().map_or(0, |manifest| manifest.generation);
    let generation = base_generation
      .checked_add(1)
      .ok_or(StorageError::InvalidManifest(
        "snapshot generation overflow",
      ))?;
    let pack_name = format!("pack-{generation}-{}.bin", snapshot.get());
    validate_name(&pack_name)?;
    let staging = StagingPack::create(
      self.root.join("packs").join(format!("{pack_name}.tmp")),
      self.root.join("packs").join(&pack_name),
      pack_name,
      generation,
    )?;
    let mut reusable = HashMap::new();
    if let Some(previous) = &previous {
      for file in &previous.files {
        for document in &file.documents {
          for block in &document.blocks {
            reusable.entry(block.hash).or_insert_with(|| block.clone());
          }
        }
      }
    }
    Ok(SnapshotWriter {
      store: self.clone(),
      snapshot,
      previous,
      reusable,
      staging,
      files: Vec::new(),
      projections: Vec::new(),
      projection_routes: Vec::new(),
      _lease: lease,
    })
  }

  /// Opens and validates the current snapshot without implicit fallback.
  pub fn open_latest(&self) -> Result<SnapshotReader, StorageError> {
    let pointer = self.read_pointer(CURRENT_POINTER)?;
    SnapshotReader::open(self, self.open_pointer(pointer)?)
  }

  /// Explicitly opens the retained predecessor after a caller observes a bad current snapshot.
  pub fn open_previous(&self) -> Result<SnapshotReader, StorageError> {
    let pointer = self.read_pointer(PREVIOUS_POINTER)?;
    SnapshotReader::open(self, self.open_pointer(pointer)?)
  }

  /// Removes temporary files and immutable packs that no retained manifest references.
  ///
  /// Manifest files themselves are retained. This makes pack reclamation safe
  /// for readers pinned to any manifest that still exists on disk.
  pub fn cleanup_orphans(&self) -> Result<usize, StorageError> {
    let mut referenced = HashSet::new();
    for entry in fs::read_dir(self.root.join("manifests"))
      .map_err(|error| StorageError::io("list manifests", error))?
    {
      let entry = entry.map_err(|error| StorageError::io("read manifest entry", error))?;
      let path = entry.path();
      if path.extension().and_then(|value| value.to_str()) == Some("tmp") {
        continue;
      }
      let bytes = fs::read(&path).map_err(|error| StorageError::io("read manifest", error))?;
      let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|_| StorageError::InvalidManifest("cannot safely inspect retained manifest"))?;
      for pack in manifest.packs {
        referenced.insert(pack.name);
      }
    }

    let mut removed = 0;
    for entry in fs::read_dir(self.root.join("packs"))
      .map_err(|error| StorageError::io("list packs", error))?
    {
      let entry = entry.map_err(|error| StorageError::io("read pack entry", error))?;
      let path = entry.path();
      let name = entry.file_name();
      let name = name.to_string_lossy();
      if name.ends_with(".tmp") || !referenced.contains(name.as_ref()) {
        fs::remove_file(path).map_err(|error| StorageError::io("remove orphan pack", error))?;
        removed += 1;
      }
    }
    for name in [".CURRENT.tmp", ".PREVIOUS.tmp"] {
      let path = self.root.join(name);
      match fs::remove_file(path) {
        Ok(()) => removed += 1,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(StorageError::io("remove temporary pointer", error)),
      }
    }
    Ok(removed)
  }

  fn open_pointer(&self, pointer: ManifestPointer) -> Result<Manifest, StorageError> {
    validate_name(&pointer.manifest)?;
    let path = self.root.join("manifests").join(&pointer.manifest);
    let bytes = fs::read(path).map_err(|error| StorageError::io("read manifest", error))?;
    if checksum::digest(&bytes) != pointer.checksum {
      return Err(StorageError::CorruptPointer);
    }
    serde_json::from_slice(&bytes).map_err(|_| StorageError::CorruptPointer)
  }

  fn read_pointer(&self, name: &'static str) -> Result<ManifestPointer, StorageError> {
    let path = self.root.join(name);
    let bytes = match fs::read(path) {
      Ok(bytes) => bytes,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
        return Err(StorageError::NoPublishedSnapshot);
      }
      Err(error) => return Err(StorageError::io("read snapshot pointer", error)),
    };
    serde_json::from_slice(&bytes).map_err(|_| StorageError::CorruptPointer)
  }

  fn current_generation(&self) -> Result<u64, StorageError> {
    match self.read_pointer(CURRENT_POINTER) {
      Ok(pointer) => Ok(self.open_pointer(pointer)?.generation),
      Err(StorageError::NoPublishedSnapshot) => Ok(0),
      Err(error) => Err(error),
    }
  }
}

/// An off-manifest snapshot build holding the store's exclusive writer lease.
pub struct SnapshotWriter {
  store: SnapshotStore,
  snapshot: SnapshotId,
  previous: Option<Manifest>,
  reusable: HashMap<[u8; 32], BlockLocation>,
  staging: StagingPack,
  files: Vec<PendingFile>,
  projections: Vec<PendingProjection>,
  projection_routes: Vec<PendingProjectionRoute>,
  _lease: WriterLease,
}

/// An encoded and compressed immutable projection ready for ordered publication.
pub struct PreparedProjection {
  binding: crate::ProjectionBinding,
  graph_block: pack::PreparedBlock,
  text_block: pack::PreparedBlock,
}

impl PreparedProjection {
  /// Encodes, checksums, and compresses a projection without touching a snapshot writer.
  ///
  /// Ingestion adapters can call this in bounded worker threads, then publish
  /// prepared blocks in deterministic shard order.
  pub fn new(projection: &ProjectionIndex) -> Result<Self, StorageError> {
    let graph_block = pack::PreparedBlock::new(projection.cached_graph_encoding()?)?;
    let text_block = pack::PreparedBlock::new(&projection.text_encoding(graph_block.hash())?)?;
    Ok(Self {
      binding: projection.binding().clone(),
      graph_block,
      text_block,
    })
  }
}

/// An encoded and compressed source block ready for ordered publication.
pub struct PreparedSource {
  content_hash: ContentHash,
  source_bytes: u32,
  block: pack::PreparedBlock,
}

impl PreparedSource {
  /// Checksums and compresses source without touching a snapshot writer.
  ///
  /// Ingestion adapters can call this in bounded worker threads, then publish
  /// prepared blocks in deterministic file order.
  pub fn new(source: &str) -> Result<Self, StorageError> {
    if source.is_empty() {
      return Err(StorageError::InvalidManifest(
        "projection-native source must not be empty",
      ));
    }
    let source_bytes = u32::try_from(source.len())
      .map_err(|_| StorageError::InvalidManifest("source is too large"))?;
    let block = pack::PreparedBlock::new(source.as_bytes())?;
    Ok(Self {
      content_hash: ContentHash::new(block.hash()),
      source_bytes,
      block,
    })
  }

  /// Returns the exact hash of the uncompressed source bytes.
  pub const fn content_hash(&self) -> ContentHash {
    self.content_hash
  }

  /// Returns the number of uncompressed source bytes.
  pub const fn source_bytes(&self) -> u32 {
    self.source_bytes
  }
}

impl SnapshotWriter {
  /// Returns the snapshot identity being built.
  pub const fn snapshot_id(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the generation that will be assigned if this build publishes.
  pub fn generation(&self) -> u64 {
    self.base_generation() + 1
  }

  /// Returns the immutable snapshot on which this writer is based.
  pub fn base_snapshot_id(&self) -> Option<SnapshotId> {
    self.previous.as_ref().map(|manifest| manifest.snapshot)
  }

  /// Reuses an unchanged file's canonical blocks without reading or rewriting them.
  ///
  /// The old ordinal is resolved in the writer's base snapshot; the new ordinal
  /// may differ after deletions because ordinals are snapshot-local.
  pub fn reuse_file(
    &mut self,
    old_ordinal: FileOrdinal,
    new_ordinal: FileOrdinal,
  ) -> Result<(), StorageError> {
    if new_ordinal.get() as usize != self.files.len() {
      return Err(StorageError::InvalidManifest(
        "file ordinals must be dense and ordered",
      ));
    }
    let previous = self.previous.as_ref().ok_or(StorageError::InvalidManifest(
      "cannot reuse a file without a base snapshot",
    ))?;
    let file = previous
      .files
      .get(old_ordinal.get() as usize)
      .filter(|file| file.ordinal == old_ordinal)
      .ok_or(StorageError::FileNotFound(old_ordinal))?;
    self.files.push(PendingFile {
      ordinal: new_ordinal,
      key: file.key,
      language: file.language.clone(),
      content_hash: file.content_hash,
      documents: file.documents.clone(),
    });
    Ok(())
  }

  /// Disables content-block reuse so a compaction copies all live data into a new pack.
  pub fn rewrite_all_blocks(&mut self) {
    self.reusable.clear();
  }

  /// Adds one file and its primary/injected persistent document blocks.
  ///
  /// File and document ordinals must be dense and supplied in ascending order.
  pub fn add_file<I>(
    &mut self,
    ordinal: FileOrdinal,
    key: FileKey,
    language: LanguageKey,
    content_hash: ContentHash,
    documents: I,
  ) -> Result<(), StorageError>
  where
    I: IntoIterator<Item = (DocumentOrdinal, Vec<u8>)>,
  {
    let document_language = language.clone();
    let documents = documents
      .into_iter()
      .map(move |(document, bytes)| (document, document_language.clone(), bytes));
    self.add_file_documents(ordinal, key, language, content_hash, documents)
  }

  /// Adds one file with an explicit language for each primary or injected document.
  ///
  /// Use this form when injected documents have a language different from the
  /// file's primary language. The primary `language` remains file metadata;
  /// projection completeness is derived from document languages.
  pub fn add_file_documents<I>(
    &mut self,
    ordinal: FileOrdinal,
    key: FileKey,
    language: LanguageKey,
    content_hash: ContentHash,
    documents: I,
  ) -> Result<(), StorageError>
  where
    I: IntoIterator<Item = (DocumentOrdinal, LanguageKey, Vec<u8>)>,
  {
    if ordinal.get() as usize != self.files.len() {
      return Err(StorageError::InvalidManifest(
        "file ordinals must be dense and ordered",
      ));
    }
    let mut records = Vec::new();
    for (expected, (document, document_language, bytes)) in documents.into_iter().enumerate() {
      if document.get() as usize != expected {
        return Err(StorageError::InvalidManifest(
          "document ordinals must be dense and ordered",
        ));
      }
      let hash = checksum::digest(&bytes);
      let byte_len = u64::try_from(bytes.len())
        .map_err(|_| StorageError::InvalidManifest("document is too large"))?;
      let source_bytes = crate::format::encoded_source_len(&bytes).unwrap_or(0);
      let mut blocks = Vec::new();
      for chunk in crate::format::storage_chunks(&bytes) {
        let chunk_hash = checksum::digest(chunk);
        let block = if let Some(existing) = self.reusable.get(&chunk_hash) {
          let existing_bytes = pack::read_block(
            &self.store.root.join("packs").join(&existing.pack),
            existing,
          )?;
          if existing_bytes != chunk {
            return Err(StorageError::HashCollision);
          }
          existing.clone()
        } else {
          self.staging.insert(chunk_hash, chunk)?
        };
        blocks.push(block);
      }
      records.push(DocumentRecord {
        ordinal: document,
        language: document_language,
        canonical: true,
        hash,
        byte_len,
        source_bytes,
        source_block: (source_bytes > 0).then_some(1),
        blocks,
      });
    }
    if records.is_empty() {
      return Err(StorageError::InvalidManifest(
        "an indexed file must contain a document",
      ));
    }
    self.files.push(PendingFile {
      ordinal,
      key,
      language,
      content_hash,
      documents: records,
    });
    Ok(())
  }

  /// Adds source plus document identities for a projection-complete file.
  ///
  /// The exact graph projection is the canonical CST in this mode. Source is
  /// stored once and a duplicate binary arena is omitted. Publication fails if
  /// any declared document is not covered by a projection.
  pub fn add_projection_native_file<I>(
    &mut self,
    ordinal: FileOrdinal,
    key: FileKey,
    language: LanguageKey,
    content_hash: ContentHash,
    source: &str,
    documents: I,
  ) -> Result<(), StorageError>
  where
    I: IntoIterator<Item = (DocumentOrdinal, LanguageKey)>,
  {
    let prepared = PreparedSource::new(source)?;
    self.add_prepared_projection_native_file(
      ordinal,
      key,
      language,
      content_hash,
      &prepared,
      documents,
    )
  }

  /// Adds a projection-complete file whose source was prepared by a worker.
  pub fn add_prepared_projection_native_file<I>(
    &mut self,
    ordinal: FileOrdinal,
    key: FileKey,
    language: LanguageKey,
    content_hash: ContentHash,
    prepared: &PreparedSource,
    documents: I,
  ) -> Result<(), StorageError>
  where
    I: IntoIterator<Item = (DocumentOrdinal, LanguageKey)>,
  {
    if ordinal.get() as usize != self.files.len() {
      return Err(StorageError::InvalidManifest(
        "file ordinals must be dense and ordered",
      ));
    }
    if prepared.content_hash != content_hash {
      return Err(StorageError::InvalidManifest(
        "projection-native source hash does not match file content hash",
      ));
    }
    if prepared.block.decoded_len() != u64::from(prepared.source_bytes) {
      return Err(StorageError::InvalidManifest(
        "prepared source length does not match source block",
      ));
    }
    let source_bytes = prepared.source_bytes;
    let source_hash = *prepared.content_hash.as_bytes();
    let source_block = if let Some(existing) = self.reusable.get(&source_hash) {
      let existing_bytes = pack::read_block(
        &self.store.root.join("packs").join(&existing.pack),
        existing,
      )?;
      if existing_bytes != prepared.block.decode()? {
        return Err(StorageError::HashCollision);
      }
      existing.clone()
    } else {
      self.staging.insert_prepared(&prepared.block)?
    };
    let mut records = Vec::new();
    for (expected, (document, document_language)) in documents.into_iter().enumerate() {
      if document.get() as usize != expected {
        return Err(StorageError::InvalidManifest(
          "document ordinals must be dense and ordered",
        ));
      }
      records.push(DocumentRecord {
        ordinal: document,
        language: document_language,
        canonical: false,
        hash: [0; 32],
        byte_len: 0,
        source_bytes,
        source_block: Some(0),
        blocks: vec![source_block.clone()],
      });
    }
    if records.is_empty() {
      return Err(StorageError::InvalidManifest(
        "an indexed file must contain a document",
      ));
    }
    self.files.push(PendingFile {
      ordinal,
      key,
      language,
      content_hash,
      documents: records,
    });
    Ok(())
  }

  /// Adds one independently checksummed, language-bound projection block to the staging pack.
  ///
  /// Projection coverage may be partial while staging, but a reader requesting
  /// it as complete will reject it rather than silently lose candidates.
  pub fn add_projection(&mut self, projection: &ProjectionIndex) -> Result<(), StorageError> {
    let prepared = PreparedProjection::new(projection)?;
    self.add_prepared_projection(&prepared)
  }

  /// Adds a projection already encoded and compressed by a bounded ingestion worker.
  pub fn add_prepared_projection(
    &mut self,
    prepared: &PreparedProjection,
  ) -> Result<(), StorageError> {
    let binding = &prepared.binding;
    binding.validate_identity(self.snapshot, self.generation(), binding.language())?;
    if self.projections.iter().any(|pending| {
      pending.binding.language() == binding.language()
        && sorted_intersects(
          pending.binding.document_coverage(),
          binding.document_coverage(),
        )
    }) {
      return Err(StorageError::InvalidManifest(
        "overlapping language projection shard documents",
      ));
    }
    let graph_block = self.staging.insert_prepared(&prepared.graph_block)?;
    let text_block = self.staging.insert_prepared(&prepared.text_block)?;
    self.projections.push(PendingProjection {
      binding: binding.clone(),
      graph_block,
      text_block,
    });
    Ok(())
  }

  pub(crate) fn reuse_projection(
    &mut self,
    record: &ProjectionRecord,
    binding: crate::ProjectionBinding,
  ) -> Result<(), StorageError> {
    binding.validate_identity(self.snapshot, self.generation(), binding.language())?;
    if !record
      .binding
      .rebound(self.snapshot, self.generation())
      .eq(&binding)
    {
      return Err(StorageError::InvalidManifest(
        "reused projection changes immutable binding content",
      ));
    }
    let previous = self.previous.as_ref().ok_or(StorageError::InvalidManifest(
      "cannot reuse a projection without a base snapshot",
    ))?;
    if !previous.projections.iter().any(|candidate| {
      candidate.binding == record.binding
        && candidate.graph_block.hash == record.graph_block.hash
        && candidate.text_block.hash == record.text_block.hash
    }) {
      return Err(StorageError::InvalidManifest(
        "reused projection is not part of the base snapshot",
      ));
    }
    if self.projections.iter().any(|pending| {
      pending.binding.language() == binding.language()
        && sorted_intersects(
          pending.binding.document_coverage(),
          binding.document_coverage(),
        )
    }) {
      return Err(StorageError::InvalidManifest(
        "overlapping language projection shard documents",
      ));
    }
    self.projections.push(PendingProjection {
      binding,
      graph_block: record.graph_block.clone(),
      text_block: record.text_block.clone(),
    });
    Ok(())
  }

  /// Adds one compact global term-to-shard routing block for a language.
  pub fn add_projection_route(&mut self, route: &ProjectionRouteIndex) -> Result<(), StorageError> {
    if route.snapshot() != self.snapshot || route.generation() != self.generation() {
      return Err(StorageError::InvalidManifest(
        "projection route identity mismatch",
      ));
    }
    if self
      .projection_routes
      .iter()
      .any(|pending| pending.language == *route.language())
    {
      return Err(StorageError::InvalidManifest("duplicate projection route"));
    }
    let stored_shard_hashes: Vec<_> = self
      .projections
      .iter()
      .filter(|pending| pending.binding.language() == route.language())
      .map(|pending| pending.graph_block.hash)
      .collect();
    if route.shard_hashes() != stored_shard_hashes {
      return Err(StorageError::InvalidManifest(
        "projection route shard order differs from stored projections",
      ));
    }
    let bytes = route.encode();
    let hash = checksum::digest(&bytes);
    let block = self.staging.insert(hash, &bytes)?;
    self.projection_routes.push(PendingProjectionRoute {
      language: route.language().clone(),
      coverage: route.coverage().to_vec(),
      shard_hashes: route.shard_hashes().to_vec(),
      block,
    });
    Ok(())
  }

  /// Flushes all new blocks and publishes the complete manifest atomically.
  pub fn publish(self) -> Result<SnapshotReader, StorageError> {
    let base_generation = self.base_generation();
    let generation = base_generation
      .checked_add(1)
      .ok_or(StorageError::InvalidManifest(
        "snapshot generation overflow",
      ))?;
    self.ensure_current_generation()?;

    let mut known_packs = HashMap::new();
    if let Some(previous) = &self.previous {
      for pack in &previous.packs {
        known_packs.insert(pack.name.clone(), pack.clone());
      }
    }
    let new_pack = self.staging.finish()?;
    if new_pack.is_some() {
      sync_directory(&self.store.root.join("packs"))?;
    }

    let mut referenced_packs = BTreeSet::new();
    let files: Vec<_> = self
      .files
      .into_iter()
      .map(|file| {
        for document in &file.documents {
          for block in &document.blocks {
            referenced_packs.insert(block.pack.clone());
          }
        }
        FileRecord {
          ordinal: file.ordinal,
          key: file.key,
          language: file.language,
          content_hash: file.content_hash,
          documents: file.documents,
        }
      })
      .collect();
    let projections: Vec<_> = self
      .projections
      .into_iter()
      .map(|projection| {
        referenced_packs.insert(projection.graph_block.pack.clone());
        referenced_packs.insert(projection.text_block.pack.clone());
        ProjectionRecord {
          binding: projection.binding,
          graph_block: projection.graph_block,
          text_block: projection.text_block,
        }
      })
      .collect();
    let projection_routes: Vec<_> = self
      .projection_routes
      .into_iter()
      .map(|route| {
        referenced_packs.insert(route.block.pack.clone());
        ProjectionRouteRecord {
          snapshot: self.snapshot,
          generation,
          language: route.language,
          coverage: route.coverage,
          shard_hashes: route.shard_hashes,
          block: route.block,
        }
      })
      .collect();
    if let Some(pack) = new_pack {
      known_packs.insert(pack.name.clone(), pack);
    }
    let packs = referenced_packs
      .into_iter()
      .map(|name| {
        known_packs
          .remove(&name)
          .ok_or(StorageError::InvalidManifest(
            "referenced pack metadata is missing",
          ))
      })
      .collect::<Result<Vec<_>, _>>()?;

    let manifest = Manifest {
      version: MANIFEST_VERSION,
      repository: self.store.repository,
      snapshot: self.snapshot,
      generation,
      files,
      packs,
      projections,
      projection_routes,
    };
    validate_manifest(&self.store, &manifest)?;
    let actual_generation = self.store.current_generation()?;
    if actual_generation != base_generation {
      return Err(StorageError::StaleWriter {
        expected: base_generation,
        actual: actual_generation,
      });
    }

    let manifest_name = format!("manifest-{generation}-{}.json", self.snapshot.get());
    let manifest_bytes = serialize(&manifest)?;
    let manifest_checksum = checksum::digest(&manifest_bytes);
    write_immutable(
      &self.store.root.join("manifests").join(&manifest_name),
      &manifest_bytes,
    )?;
    sync_directory(&self.store.root.join("manifests"))?;

    let pointer = ManifestPointer {
      manifest: manifest_name,
      checksum: manifest_checksum,
    };
    if let Ok(current) = self.store.read_pointer(CURRENT_POINTER) {
      atomic_write_json(&self.store.root, PREVIOUS_POINTER, &current)?;
    }
    atomic_write_json(&self.store.root, CURRENT_POINTER, &pointer)?;
    sync_directory(&self.store.root)?;
    SnapshotReader::open(&self.store, manifest)
  }

  fn ensure_current_generation(&self) -> Result<(), StorageError> {
    let actual = self.store.current_generation()?;
    let expected = self.base_generation();
    if actual != expected {
      return Err(StorageError::StaleWriter { expected, actual });
    }
    Ok(())
  }

  fn base_generation(&self) -> u64 {
    self
      .previous
      .as_ref()
      .map_or(0, |manifest| manifest.generation)
  }
}

/// A reader pinned to one validated immutable snapshot manifest.
#[derive(Clone, Debug)]
pub struct SnapshotReader {
  root: PathBuf,
  manifest: Arc<Manifest>,
  query_catalog: Arc<SnapshotQueryCatalog>,
  pack_files: Arc<Mutex<HashMap<String, Arc<Mutex<File>>>>>,
  projection_routes: Arc<Mutex<HashMap<LanguageKey, Arc<ProjectionRouteIndex>>>>,
}

/// Immutable catalog metadata for one document in a pinned snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotDocument {
  ordinal: DocumentOrdinal,
  language: LanguageKey,
  encoded_bytes: u64,
}

impl SnapshotDocument {
  /// Returns the file-local document ordinal.
  pub const fn ordinal(&self) -> DocumentOrdinal {
    self.ordinal
  }

  /// Returns the document language.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the persistent canonical payload length.
  pub const fn encoded_bytes(&self) -> u64 {
    self.encoded_bytes
  }
}

/// Immutable catalog metadata for one file in a pinned snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotFile {
  ordinal: FileOrdinal,
  key: FileKey,
  language: LanguageKey,
  content_hash: ContentHash,
  documents: Vec<SnapshotDocument>,
}

impl SnapshotFile {
  /// Returns the dense snapshot-local ordinal.
  pub const fn ordinal(&self) -> FileOrdinal {
    self.ordinal
  }

  /// Returns the catalog-assigned stable file key.
  pub const fn key(&self) -> FileKey {
    self.key
  }

  /// Returns the primary file language.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the hash of the exact indexed source.
  pub const fn content_hash(&self) -> ContentHash {
    self.content_hash
  }

  /// Returns primary and injected documents in ordinal order.
  pub fn documents(&self) -> &[SnapshotDocument] {
    &self.documents
  }
}

#[derive(Clone, Debug)]
pub(crate) struct QueryDocumentMetadata {
  pub(crate) file: FileOrdinal,
  pub(crate) file_key: FileKey,
  pub(crate) content_hash: ContentHash,
  pub(crate) document: DocumentOrdinal,
  pub(crate) encoded_bytes: u64,
  pub(crate) source_bytes: u64,
}

#[derive(Clone, Debug, Default)]
struct SnapshotQueryCatalog {
  documents: BTreeMap<LanguageKey, Arc<[QueryDocumentMetadata]>>,
  projection_shards: BTreeMap<LanguageKey, Arc<[ProjectionRecord]>>,
  projection_errors: BTreeMap<LanguageKey, ProjectionCatalogError>,
}

#[derive(Clone, Copy, Debug)]
enum ProjectionCatalogError {
  PartialCoverage { expected: u32, actual: u32 },
  FileCoverage,
}

impl SnapshotQueryCatalog {
  fn from_manifest(manifest: &Manifest) -> Self {
    let mut documents: BTreeMap<LanguageKey, Vec<QueryDocumentMetadata>> = BTreeMap::new();
    for file in &manifest.files {
      for document in &file.documents {
        documents
          .entry(document.language.clone())
          .or_default()
          .push(QueryDocumentMetadata {
            file: file.ordinal,
            file_key: file.key,
            content_hash: file.content_hash,
            document: document.ordinal,
            encoded_bytes: document.byte_len,
            source_bytes: u64::from(document.source_bytes),
          });
      }
    }
    let documents: BTreeMap<LanguageKey, Arc<[QueryDocumentMetadata]>> = documents
      .into_iter()
      .map(|(language, documents)| (language, Arc::from(documents)))
      .collect();

    let mut projection_shards: BTreeMap<LanguageKey, Vec<ProjectionRecord>> = BTreeMap::new();
    for projection in &manifest.projections {
      projection_shards
        .entry(projection.binding.language().clone())
        .or_default()
        .push(projection.clone());
    }
    let projection_shards: BTreeMap<_, Arc<[ProjectionRecord]>> = projection_shards
      .into_iter()
      .map(|(language, projections)| (language, Arc::from(projections)))
      .collect();

    let mut projection_errors = BTreeMap::new();
    for (language, projections) in &projection_shards {
      let expected_documents: Vec<_> = documents
        .get(language)
        .into_iter()
        .flat_map(|documents| documents.iter())
        .map(|metadata| DocumentCoordinate::new(metadata.file, metadata.document))
        .collect();
      let expected_files: BTreeSet<_> = expected_documents
        .iter()
        .map(|coordinate| coordinate.file())
        .collect();
      let mut actual_documents: Vec<_> = projections
        .iter()
        .flat_map(|projection| projection.binding.document_coverage().iter().copied())
        .collect();
      actual_documents.sort_unstable();
      if actual_documents != expected_documents {
        projection_errors.insert(
          language.clone(),
          ProjectionCatalogError::PartialCoverage {
            expected: expected_documents.len() as u32,
            actual: actual_documents.len() as u32,
          },
        );
        continue;
      }
      let actual_files: BTreeSet<_> = projections
        .iter()
        .flat_map(|projection| projection.binding.coverage().iter().copied())
        .collect();
      if actual_files != expected_files {
        projection_errors.insert(language.clone(), ProjectionCatalogError::FileCoverage);
      }
    }
    Self {
      documents,
      projection_shards,
      projection_errors,
    }
  }
}

impl SnapshotReader {
  fn open(store: &SnapshotStore, manifest: Manifest) -> Result<Self, StorageError> {
    validate_manifest(store, &manifest)?;
    let query_catalog = Arc::new(SnapshotQueryCatalog::from_manifest(&manifest));
    Ok(Self {
      root: store.root.clone(),
      manifest: Arc::new(manifest),
      query_catalog,
      pack_files: Arc::new(Mutex::new(HashMap::new())),
      projection_routes: Arc::new(Mutex::new(HashMap::new())),
    })
  }

  /// Returns the repository, identity, and dense file count of this pinned snapshot.
  pub fn snapshot(&self) -> Snapshot {
    Snapshot::new(
      self.manifest.repository,
      self.manifest.snapshot,
      self.manifest.files.len() as u32,
    )
  }

  /// Returns the immutable manifest generation pinned by this reader.
  pub fn generation(&self) -> u64 {
    self.manifest.generation
  }

  pub(crate) fn uses_projection_native_documents(&self) -> bool {
    self
      .manifest
      .files
      .iter()
      .flat_map(|file| &file.documents)
      .any(|document| !document.canonical)
  }

  /// Returns immutable file and document catalog metadata in ordinal order.
  pub fn files(&self) -> Vec<SnapshotFile> {
    self
      .manifest
      .files
      .iter()
      .map(|file| SnapshotFile {
        ordinal: file.ordinal,
        key: file.key,
        language: file.language.clone(),
        content_hash: file.content_hash,
        documents: file
          .documents
          .iter()
          .map(|document| SnapshotDocument {
            ordinal: document.ordinal,
            language: document.language.clone(),
            encoded_bytes: document.byte_len,
          })
          .collect(),
      })
      .collect()
  }

  pub(crate) fn query_documents(&self, language: &LanguageKey) -> Arc<[QueryDocumentMetadata]> {
    self
      .query_catalog
      .documents
      .get(language)
      .cloned()
      .unwrap_or_else(|| Arc::from(Vec::new()))
  }

  pub(crate) fn query_document(
    &self,
    language: &LanguageKey,
    coordinate: DocumentCoordinate,
  ) -> Option<QueryDocumentMetadata> {
    let documents = self.query_catalog.documents.get(language)?;
    let index = documents
      .binary_search_by_key(&(coordinate.file(), coordinate.document()), |metadata| {
        (metadata.file, metadata.document)
      })
      .ok()?;
    Some(documents[index].clone())
  }

  /// Returns the number of immutable pack files referenced by this snapshot.
  pub fn pack_count(&self) -> usize {
    self.manifest.packs.len()
  }

  /// Streams every referenced pack and verifies its whole-pack checksum.
  ///
  /// Normal open validates only manifest closure and pack metadata so warm
  /// startup does not scale with repository bytes. Individual block reads are
  /// always checksummed; operators can call this method for a full scrub.
  pub fn verify_packs(&self) -> Result<(), StorageError> {
    for pack in &self.manifest.packs {
      pack::verify_pack(&self.root.join("packs").join(&pack.name), pack)?;
    }
    Ok(())
  }

  /// Reads and validates one independently addressable persistent document block.
  pub fn read_document(
    &self,
    file: FileOrdinal,
    document: DocumentOrdinal,
  ) -> Result<Vec<u8>, StorageError> {
    let file_record = self
      .manifest
      .files
      .get(file.get() as usize)
      .filter(|record| record.ordinal == file)
      .ok_or(StorageError::FileNotFound(file))?;
    let document_record = file_record
      .documents
      .get(document.get() as usize)
      .filter(|record| record.ordinal == document)
      .ok_or(StorageError::DocumentNotFound { file, document })?;
    if !document_record.canonical {
      return Err(StorageError::CanonicalDocumentUnavailable { file, document });
    }
    let capacity = usize::try_from(document_record.byte_len)
      .map_err(|_| StorageError::InvalidManifest("document length exceeds address space"))?;
    let mut bytes = Vec::with_capacity(capacity);
    let mut start = 0;
    while start < document_record.blocks.len() {
      let pack_name = &document_record.blocks[start].pack;
      let end = document_record.blocks[start..]
        .iter()
        .position(|block| &block.pack != pack_name)
        .map_or(document_record.blocks.len(), |offset| start + offset);
      let run: Vec<_> = document_record.blocks[start..end].iter().collect();
      for block in self.read_pack_blocks(pack_name, &run)? {
        bytes.extend_from_slice(&block);
      }
      start = end;
    }
    if bytes.len() != capacity || checksum::digest(&bytes) != document_record.hash {
      return Err(StorageError::BlockCorrupt);
    }
    Ok(bytes)
  }

  pub(crate) fn read_document_source(
    &self,
    file: FileOrdinal,
    document: DocumentOrdinal,
  ) -> Result<Vec<u8>, StorageError> {
    let file_record = self
      .manifest
      .files
      .get(file.get() as usize)
      .filter(|record| record.ordinal == file)
      .ok_or(StorageError::FileNotFound(file))?;
    let document_record = file_record
      .documents
      .get(document.get() as usize)
      .filter(|record| record.ordinal == document)
      .ok_or(StorageError::DocumentNotFound { file, document })?;
    if document_record.source_bytes == 0 {
      return Ok(Vec::new());
    }
    let source_index = document_record
      .source_block
      .ok_or(StorageError::InvalidManifest(
        "document source block is missing",
      ))?;
    let source =
      document_record
        .blocks
        .get(source_index as usize)
        .ok_or(StorageError::InvalidManifest(
          "document source block is missing",
        ))?;
    if source.decoded_len != u64::from(document_record.source_bytes) {
      return Err(StorageError::InvalidManifest(
        "document source block length does not match",
      ));
    }
    self.read_pack_block(source)
  }

  /// Reads a complete projection for `language`, or explicitly signals that no block exists.
  ///
  /// Missing projections are a conservative fallback signal. Present but
  /// stale, corrupt, mixed-generation, or partially covering projections are
  /// rejected and must never be treated as complete.
  pub fn read_projection(
    &self,
    language: &LanguageKey,
  ) -> Result<ProjectionAvailability, StorageError> {
    let mut records = self
      .manifest
      .projections
      .iter()
      .filter(|record| record.binding.language() == language);
    let Some(record) = records.next() else {
      return Ok(ProjectionAvailability::Missing);
    };
    if records.next().is_some() {
      return Err(StorageError::InvalidManifest(
        "language projection uses multiple shards",
      ));
    }
    let projection = self.read_projection_shard(record, true)?;
    let expected_coverage: Vec<_> = self
      .manifest
      .files
      .iter()
      .filter(|file| {
        file
          .documents
          .iter()
          .any(|document| &document.language == language)
      })
      .map(|file| file.ordinal)
      .collect();
    let expected_documents = expected_projection_documents(&self.manifest, language);
    projection.binding().validate_complete(
      self.manifest.snapshot,
      self.manifest.generation,
      language,
      &expected_coverage,
      &expected_documents,
    )?;
    Ok(ProjectionAvailability::Available(Box::new(projection)))
  }

  pub(crate) fn projection_shards(
    &self,
    language: &LanguageKey,
  ) -> Result<Arc<[ProjectionRecord]>, StorageError> {
    let records = self
      .query_catalog
      .projection_shards
      .get(language)
      .cloned()
      .unwrap_or_else(|| Arc::from(Vec::new()));
    if records.is_empty() {
      return Ok(records);
    }
    if let Some(error) = self.query_catalog.projection_errors.get(language) {
      return Err(match *error {
        ProjectionCatalogError::PartialCoverage { expected, actual } => {
          ProjectionError::PartialCoverage { expected, actual }.into()
        }
        ProjectionCatalogError::FileCoverage => {
          ProjectionError::InvalidData("file coverage differs from covered document files").into()
        }
      });
    }
    Ok(records)
  }

  pub(crate) fn read_projection_shard(
    &self,
    record: &ProjectionRecord,
    include_text: bool,
  ) -> Result<ProjectionIndex, StorageError> {
    let (graph_bytes, text_bytes) =
      if include_text && record.graph_block.pack == record.text_block.pack {
        let mut blocks = self.read_pack_blocks(
          &record.graph_block.pack,
          &[&record.graph_block, &record.text_block],
        )?;
        let text = blocks.pop().expect("two projection blocks were read");
        let graph = blocks.pop().expect("two projection blocks were read");
        (graph, Some(text))
      } else {
        (
          self.read_pack_block(&record.graph_block)?,
          include_text
            .then(|| self.read_pack_block(&record.text_block))
            .transpose()?,
        )
      };
    let mut projection = ProjectionIndex::decode(&graph_bytes)?;
    if let Some(text_bytes) = text_bytes {
      projection = projection.attach_text_encoding(&text_bytes, record.graph_block.hash)?;
    }
    projection
      .rebind_to(&record.binding)
      .map_err(StorageError::from)
  }

  pub(crate) fn read_projection_route(
    &self,
    language: &LanguageKey,
  ) -> Result<Option<(Arc<ProjectionRouteIndex>, u64)>, StorageError> {
    if let Some(route) = self
      .projection_routes
      .lock()
      .map_err(|_| StorageError::InvalidManifest("projection route cache lock is poisoned"))?
      .get(language)
      .cloned()
    {
      return Ok(Some((route, 0)));
    }
    let mut records = self
      .manifest
      .projection_routes
      .iter()
      .filter(|record| &record.language == language);
    let Some(record) = records.next() else {
      return Ok(None);
    };
    if records.next().is_some() {
      return Err(StorageError::InvalidManifest("duplicate projection route"));
    }
    let bytes = self.read_pack_block(&record.block)?;
    let route = ProjectionRouteIndex::decode(&bytes)?;
    if route.snapshot() != record.snapshot
      || route.generation() != record.generation
      || route.language() != &record.language
      || route.coverage() != record.coverage
      || route.shard_hashes() != record.shard_hashes
    {
      return Err(StorageError::InvalidManifest(
        "projection route metadata mismatch",
      ));
    }
    let route = Arc::new(route);
    self
      .projection_routes
      .lock()
      .map_err(|_| StorageError::InvalidManifest("projection route cache lock is poisoned"))?
      .insert(language.clone(), Arc::clone(&route));
    Ok(Some((route, record.block.byte_len)))
  }

  /// Reports source, optional canonical CST, projection, and metadata bytes.
  pub fn storage_bytes(&self) -> StorageByteAccounting {
    let mut seen_blocks = HashSet::new();
    let source_payload_bytes: u64 = self
      .manifest
      .files
      .iter()
      .flat_map(|file| &file.documents)
      .filter_map(|document| {
        document
          .source_block
          .and_then(|index| document.blocks.get(index as usize))
      })
      .filter(|block| seen_blocks.insert(block.hash))
      .map(|block| block.byte_len)
      .sum();
    let canonical_cst_payload_bytes: u64 = self
      .manifest
      .files
      .iter()
      .flat_map(|file| &file.documents)
      .filter(|document| document.canonical)
      .flat_map(|document| {
        document
          .blocks
          .iter()
          .enumerate()
          .filter(move |(index, _)| document.source_block != Some(*index as u32))
          .map(|(_, block)| block)
      })
      .filter(|block| seen_blocks.insert(block.hash))
      .map(|block| block.byte_len)
      .sum();
    let projection_payload_bytes: u64 = self
      .manifest
      .projections
      .iter()
      .flat_map(|projection| [&projection.graph_block, &projection.text_block])
      .filter(|block| seen_blocks.insert(block.hash))
      .map(|block| block.byte_len)
      .sum();
    let route_payload_bytes: u64 = self
      .manifest
      .projection_routes
      .iter()
      .filter(|route| seen_blocks.insert(route.block.hash))
      .map(|route| route.block.byte_len)
      .sum();
    let pack_bytes: u64 = self.manifest.packs.iter().map(|pack| pack.byte_len).sum();
    let projection_payload_bytes = projection_payload_bytes + route_payload_bytes;
    let payload_bytes =
      source_payload_bytes + canonical_cst_payload_bytes + projection_payload_bytes;
    let manifest_bytes =
      serde_json::to_vec(self.manifest.as_ref()).map_or(0, |bytes| bytes.len() as u64);
    StorageByteAccounting {
      source_payload_bytes,
      canonical_cst_payload_bytes,
      projection_payload_bytes,
      pack_overhead_bytes: pack_bytes.saturating_sub(payload_bytes),
      manifest_bytes,
      total_bytes: pack_bytes.saturating_add(manifest_bytes),
    }
  }

  fn read_pack_block(&self, block: &BlockLocation) -> Result<Vec<u8>, StorageError> {
    let file = self.cached_pack_file(&block.pack)?;
    let mut file = file
      .lock()
      .map_err(|_| StorageError::InvalidManifest("pack file lock is poisoned"))?;
    pack::read_block_from(&mut file, block)
  }

  fn read_pack_blocks(
    &self,
    pack_name: &str,
    blocks: &[&BlockLocation],
  ) -> Result<Vec<Vec<u8>>, StorageError> {
    let file = self.cached_pack_file(pack_name)?;
    let mut file = file
      .lock()
      .map_err(|_| StorageError::InvalidManifest("pack file lock is poisoned"))?;
    pack::read_blocks_from(&mut file, blocks)
  }

  fn cached_pack_file(&self, pack_name: &str) -> Result<Arc<Mutex<File>>, StorageError> {
    let mut files = self
      .pack_files
      .lock()
      .map_err(|_| StorageError::InvalidManifest("pack cache lock is poisoned"))?;
    if let Some(file) = files.get(pack_name) {
      return Ok(Arc::clone(file));
    }
    let file = File::open(self.root.join("packs").join(pack_name))
      .map_err(|error| StorageError::io("open pack", error))?;
    let file = Arc::new(Mutex::new(file));
    files.insert(pack_name.to_owned(), Arc::clone(&file));
    Ok(file)
  }
}

#[derive(Debug)]
struct PendingFile {
  ordinal: FileOrdinal,
  key: FileKey,
  language: LanguageKey,
  content_hash: ContentHash,
  documents: Vec<DocumentRecord>,
}

#[derive(Debug)]
struct PendingProjection {
  binding: crate::ProjectionBinding,
  graph_block: BlockLocation,
  text_block: BlockLocation,
}

#[derive(Debug)]
struct PendingProjectionRoute {
  language: LanguageKey,
  coverage: Vec<FileOrdinal>,
  shard_hashes: Vec<[u8; 32]>,
  block: BlockLocation,
}

/// Byte accounting for all immutable data referenced by one snapshot manifest.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StorageByteAccounting {
  source_payload_bytes: u64,
  canonical_cst_payload_bytes: u64,
  projection_payload_bytes: u64,
  pack_overhead_bytes: u64,
  manifest_bytes: u64,
  total_bytes: u64,
}

impl StorageByteAccounting {
  /// Returns compressed exact source payload bytes.
  pub const fn source_payload_bytes(self) -> u64 {
    self.source_payload_bytes
  }

  /// Returns optional duplicate canonical CST payload bytes, excluding source.
  pub const fn canonical_cst_payload_bytes(self) -> u64 {
    self.canonical_cst_payload_bytes
  }

  /// Returns source plus optional canonical CST bytes for compatibility.
  pub const fn canonical_payload_bytes(self) -> u64 {
    self.source_payload_bytes + self.canonical_cst_payload_bytes
  }

  /// Returns independently addressed rebuildable projection payload bytes.
  pub const fn projection_payload_bytes(self) -> u64 {
    self.projection_payload_bytes
  }

  /// Returns pack headers and per-block addressing overhead.
  pub const fn pack_overhead_bytes(self) -> u64 {
    self.pack_overhead_bytes
  }

  /// Returns serialized manifest bytes.
  pub const fn manifest_bytes(self) -> u64 {
    self.manifest_bytes
  }

  /// Returns referenced pack plus manifest bytes.
  pub const fn total_bytes(self) -> u64 {
    self.total_bytes
  }
}

struct WriterLease {
  _file: File,
}

impl WriterLease {
  fn acquire(root: &Path) -> Result<Self, StorageError> {
    let path = root.join(WRITER_LOCK);
    let mut file = OpenOptions::new()
      .read(true)
      .write(true)
      .create(true)
      .truncate(false)
      .open(path)
      .map_err(|error| StorageError::io("open writer lease", error))?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
      if error.kind() == std::io::ErrorKind::WouldBlock {
        StorageError::WriterBusy
      } else {
        StorageError::io("acquire writer lease", error)
      }
    })?;
    file
      .set_len(0)
      .map_err(|error| StorageError::io("truncate writer lease", error))?;
    writeln!(file, "{}", std::process::id())
      .map_err(|error| StorageError::io("record writer lease", error))?;
    file
      .sync_all()
      .map_err(|error| StorageError::io("flush writer lease", error))?;
    Ok(Self { _file: file })
  }
}

fn validate_manifest(store: &SnapshotStore, manifest: &Manifest) -> Result<(), StorageError> {
  if manifest.version != MANIFEST_VERSION {
    return Err(StorageError::InvalidManifest(
      "unsupported manifest version",
    ));
  }
  if manifest.repository != store.repository {
    return Err(StorageError::RepositoryMismatch {
      expected: store.repository,
      actual: manifest.repository,
    });
  }
  let mut packs = HashMap::with_capacity(manifest.packs.len());
  for pack_record in &manifest.packs {
    validate_name(&pack_record.name)?;
    if packs
      .insert(pack_record.name.as_str(), pack_record)
      .is_some()
    {
      return Err(StorageError::InvalidManifest("duplicate pack name"));
    }
    pack::validate_pack_metadata(
      &store.root.join("packs").join(&pack_record.name),
      pack_record,
    )?;
  }
  let mut projection_native_documents = Vec::new();
  for (file_ordinal, file) in manifest.files.iter().enumerate() {
    if file.ordinal.get() as usize != file_ordinal {
      return Err(StorageError::InvalidManifest("non-dense file ordinals"));
    }
    if file.documents.is_empty() {
      return Err(StorageError::InvalidManifest("file has no documents"));
    }
    for (document_ordinal, document) in file.documents.iter().enumerate() {
      if document.ordinal.get() as usize != document_ordinal {
        return Err(StorageError::InvalidManifest("non-dense document ordinals"));
      }
      if document.blocks.is_empty() {
        return Err(StorageError::InvalidManifest(
          "document has no storage blocks",
        ));
      }
      let mut total_len = 0u64;
      for block in &document.blocks {
        if !pack::is_supported_codec(block.codec) {
          return Err(StorageError::InvalidManifest("unknown block codec"));
        }
        let pack = packs
          .get(block.pack.as_str())
          .ok_or(StorageError::InvalidManifest(
            "document references missing pack",
          ))?;
        let end = block
          .offset
          .checked_add(block.byte_len)
          .ok_or(StorageError::InvalidManifest("block range overflow"))?;
        if end > pack.byte_len {
          return Err(StorageError::InvalidManifest("block range exceeds pack"));
        }
        total_len = total_len
          .checked_add(block.decoded_len)
          .ok_or(StorageError::InvalidManifest("document length overflow"))?;
      }
      if document.canonical && total_len != document.byte_len {
        return Err(StorageError::InvalidManifest(
          "document blocks do not cover its declared length",
        ));
      }
      if !document.canonical {
        if document.byte_len != 0 || document.hash != [0; 32] {
          return Err(StorageError::InvalidManifest(
            "projection-native document declares canonical data",
          ));
        }
        projection_native_documents.push((
          document.language.clone(),
          DocumentCoordinate::new(file.ordinal, document.ordinal),
        ));
      }
      match (document.source_bytes, document.source_block) {
        (0, None) => {}
        (0, Some(_)) => {
          return Err(StorageError::InvalidManifest(
            "empty document declares a source block",
          ));
        }
        (_, None) => {
          return Err(StorageError::InvalidManifest(
            "document source block is missing",
          ));
        }
        (source_bytes, Some(index)) => {
          if document
            .blocks
            .get(index as usize)
            .is_none_or(|block| block.decoded_len != u64::from(source_bytes))
          {
            return Err(StorageError::InvalidManifest(
              "document source block is missing or has the wrong length",
            ));
          }
        }
      }
    }
  }
  let mut projection_coverage: HashMap<&LanguageKey, BTreeSet<FileOrdinal>> = HashMap::new();
  let mut projection_document_coverage: HashMap<&LanguageKey, BTreeSet<DocumentCoordinate>> =
    HashMap::new();
  for projection in &manifest.projections {
    if !pack::is_supported_codec(projection.graph_block.codec)
      || !pack::is_supported_codec(projection.text_block.codec)
    {
      return Err(StorageError::InvalidManifest("unknown block codec"));
    }
    projection.binding.validate_identity(
      manifest.snapshot,
      manifest.generation,
      projection.binding.language(),
    )?;
    let coverage = projection_coverage
      .entry(projection.binding.language())
      .or_default();
    for &file in projection.binding.coverage() {
      let indexed_file = manifest
        .files
        .get(file.get() as usize)
        .filter(|indexed_file| indexed_file.ordinal == file)
        .ok_or(StorageError::InvalidManifest(
          "projection source hash references a missing file",
        ))?;
      if projection.binding.source_hash(file) != Some(indexed_file.content_hash) {
        return Err(StorageError::InvalidManifest(
          "projection source hash differs from indexed file",
        ));
      }
      coverage.insert(file);
    }
    let document_coverage = projection_document_coverage
      .entry(projection.binding.language())
      .or_default();
    for &coordinate in projection.binding.document_coverage() {
      let file = manifest
        .files
        .get(coordinate.file().get() as usize)
        .filter(|file| file.ordinal == coordinate.file())
        .ok_or(StorageError::InvalidManifest(
          "projection document references a missing file",
        ))?;
      let document = file
        .documents
        .get(coordinate.document().get() as usize)
        .filter(|document| document.ordinal == coordinate.document())
        .ok_or(StorageError::InvalidManifest(
          "projection document is out of range",
        ))?;
      if &document.language != projection.binding.language() {
        return Err(StorageError::InvalidManifest(
          "projection document language differs from its shard",
        ));
      }
      if !document_coverage.insert(coordinate) {
        return Err(StorageError::InvalidManifest(
          "overlapping language projection shard documents",
        ));
      }
    }
    for block in [&projection.graph_block, &projection.text_block] {
      let pack = packs
        .get(block.pack.as_str())
        .ok_or(StorageError::InvalidManifest(
          "projection references missing pack",
        ))?;
      let end = block
        .offset
        .checked_add(block.byte_len)
        .ok_or(StorageError::InvalidManifest("projection range overflow"))?;
      if end > pack.byte_len {
        return Err(StorageError::InvalidManifest(
          "projection range exceeds pack",
        ));
      }
    }
  }
  for (language, coordinate) in projection_native_documents {
    if !projection_document_coverage
      .get(&language)
      .is_some_and(|coverage| coverage.contains(&coordinate))
    {
      return Err(StorageError::InvalidManifest(
        "projection-native document is not covered by a graph projection",
      ));
    }
  }
  let mut route_languages = HashSet::new();
  for route in &manifest.projection_routes {
    if !pack::is_supported_codec(route.block.codec) {
      return Err(StorageError::InvalidManifest("unknown block codec"));
    }
    if route.snapshot != manifest.snapshot || route.generation != manifest.generation {
      return Err(StorageError::InvalidManifest(
        "projection route identity mismatch",
      ));
    }
    if !route_languages.insert(&route.language) {
      return Err(StorageError::InvalidManifest("duplicate projection route"));
    }
    let projected_coverage =
      projection_coverage
        .get(&route.language)
        .ok_or(StorageError::InvalidManifest(
          "route has no projection shards",
        ))?;
    if route.coverage.iter().copied().collect::<BTreeSet<_>>() != *projected_coverage {
      return Err(StorageError::InvalidManifest(
        "route coverage differs from shards",
      ));
    }
    let projected_shard_hashes: Vec<_> = manifest
      .projections
      .iter()
      .filter(|projection| projection.binding.language() == &route.language)
      .map(|projection| projection.graph_block.hash)
      .collect();
    if route.shard_hashes != projected_shard_hashes {
      return Err(StorageError::InvalidManifest(
        "projection route shard order differs from stored projections",
      ));
    }
    let pack = packs
      .get(route.block.pack.as_str())
      .ok_or(StorageError::InvalidManifest(
        "route references missing pack",
      ))?;
    let end = route
      .block
      .offset
      .checked_add(route.block.byte_len)
      .ok_or(StorageError::InvalidManifest("route range overflow"))?;
    if end > pack.byte_len {
      return Err(StorageError::InvalidManifest("route range exceeds pack"));
    }
  }
  Ok(())
}

fn expected_projection_documents(
  manifest: &Manifest,
  language: &LanguageKey,
) -> Vec<DocumentCoordinate> {
  manifest
    .files
    .iter()
    .flat_map(|file| {
      file
        .documents
        .iter()
        .filter(|document| &document.language == language)
        .map(|document| DocumentCoordinate::new(file.ordinal, document.ordinal))
    })
    .collect()
}

fn sorted_intersects<T: Ord>(left: &[T], right: &[T]) -> bool {
  let (mut left_index, mut right_index) = (0, 0);
  while left_index < left.len() && right_index < right.len() {
    match left[left_index].cmp(&right[right_index]) {
      std::cmp::Ordering::Less => left_index += 1,
      std::cmp::Ordering::Greater => right_index += 1,
      std::cmp::Ordering::Equal => return true,
    }
  }
  false
}

fn serialize(value: &impl Serialize) -> Result<Vec<u8>, StorageError> {
  serde_json::to_vec(value).map_err(|_| StorageError::InvalidManifest("serialization failed"))
}

fn write_immutable(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
  let mut file = OpenOptions::new()
    .write(true)
    .create_new(true)
    .open(path)
    .map_err(|error| StorageError::io("create immutable metadata", error))?;
  file
    .write_all(bytes)
    .map_err(|error| StorageError::io("write immutable metadata", error))?;
  file
    .sync_all()
    .map_err(|error| StorageError::io("flush immutable metadata", error))
}

fn atomic_write_json(
  root: &Path,
  name: &'static str,
  value: &impl Serialize,
) -> Result<(), StorageError> {
  let bytes = serialize(value)?;
  let temporary = root.join(format!(".{name}.tmp"));
  let target = root.join(name);
  {
    let mut file = File::create(&temporary)
      .map_err(|error| StorageError::io("create snapshot pointer", error))?;
    file
      .write_all(&bytes)
      .map_err(|error| StorageError::io("write snapshot pointer", error))?;
    file
      .sync_all()
      .map_err(|error| StorageError::io("flush snapshot pointer", error))?;
  }
  fs::rename(temporary, target).map_err(|error| StorageError::io("replace snapshot pointer", error))
}

fn validate_name(name: &str) -> Result<(), StorageError> {
  if name.is_empty() || Path::new(name).file_name().and_then(|value| value.to_str()) != Some(name) {
    return Err(StorageError::InvalidManifest("unsafe storage filename"));
  }
  Ok(())
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<(), StorageError> {
  File::open(path)
    .and_then(|directory| directory.sync_all())
    .map_err(|error| StorageError::io("flush storage directory", error))
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> Result<(), StorageError> {
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use tempfile::tempdir;

  #[test]
  fn stale_writer_cannot_replace_a_newer_generation() {
    let directory = tempdir().unwrap();
    let store = SnapshotStore::open(directory.path(), RepositoryId::new(5)).unwrap();
    let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
    first
      .add_file(
        FileOrdinal::new(0),
        FileKey::new(1),
        LanguageKey::new("typescript"),
        ContentHash::new([1; 32]),
        [(DocumentOrdinal::new(0), vec![1])],
      )
      .unwrap();
    first.publish().unwrap();

    let mut stale = store.begin_snapshot(SnapshotId::new(2)).unwrap();
    stale
      .add_file(
        FileOrdinal::new(0),
        FileKey::new(1),
        LanguageKey::new("typescript"),
        ContentHash::new([2; 32]),
        [(DocumentOrdinal::new(0), vec![2])],
      )
      .unwrap();

    let current = store.read_pointer(CURRENT_POINTER).unwrap();
    let mut newer = store.open_pointer(current).unwrap();
    newer.generation = 2;
    newer.snapshot = SnapshotId::new(99);
    let name = "manifest-2-99.json";
    let bytes = serialize(&newer).unwrap();
    write_immutable(&directory.path().join("manifests").join(name), &bytes).unwrap();
    atomic_write_json(
      directory.path(),
      CURRENT_POINTER,
      &ManifestPointer {
        manifest: name.to_owned(),
        checksum: checksum::digest(&bytes),
      },
    )
    .unwrap();

    assert!(matches!(
      stale.publish(),
      Err(StorageError::StaleWriter {
        expected: 1,
        actual: 2
      })
    ));
    assert_eq!(
      store.open_latest().unwrap().snapshot().id(),
      SnapshotId::new(99)
    );
  }
}
