//! Explicit incremental snapshot updates and live-data compaction.

use crate::format::checksum;
use crate::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey, SnapshotId, SnapshotReader,
  SnapshotStore, StorageError,
};
use std::collections::BTreeMap;

/// One encoded primary or injected document supplied by an ingestion adapter.
#[derive(Clone, Debug)]
pub struct PreparedDocument {
  ordinal: DocumentOrdinal,
  language: LanguageKey,
  bytes: Vec<u8>,
}

impl PreparedDocument {
  /// Creates an encoded document ready for atomic publication.
  pub fn new(ordinal: DocumentOrdinal, language: LanguageKey, bytes: Vec<u8>) -> Self {
    Self {
      ordinal,
      language,
      bytes,
    }
  }
}

/// One completely parsed file replacement.
#[derive(Clone, Debug)]
pub struct PreparedFile {
  key: FileKey,
  language: LanguageKey,
  content_hash: ContentHash,
  documents: Vec<PreparedDocument>,
}

impl PreparedFile {
  /// Creates a prepared file. Document density and ordering are checked at publication.
  pub fn new(
    key: FileKey,
    language: LanguageKey,
    content_hash: ContentHash,
    documents: Vec<PreparedDocument>,
  ) -> Self {
    Self {
      key,
      language,
      content_hash,
      documents,
    }
  }
}

/// One coalescible filesystem/catalog change.
#[derive(Clone, Debug)]
pub enum FileMutation {
  /// Creates or replaces a file and all of its injected documents.
  Upsert(PreparedFile),
  /// Removes a stable catalog file key from the next snapshot.
  Delete(FileKey),
}

/// A debouncer-ready collection of changes; the last mutation for a key wins.
#[derive(Clone, Debug, Default)]
pub struct UpdateBatch {
  mutations: Vec<FileMutation>,
}

impl UpdateBatch {
  /// Creates an empty update batch.
  pub const fn new() -> Self {
    Self {
      mutations: Vec::new(),
    }
  }

  /// Appends one create/modify/rename-target replacement.
  pub fn upsert(mut self, file: PreparedFile) -> Self {
    self.mutations.push(FileMutation::Upsert(file));
    self
  }

  /// Appends one delete/rename-source tombstone.
  pub fn delete(mut self, key: FileKey) -> Self {
    self.mutations.push(FileMutation::Delete(key));
    self
  }

  /// Appends a mutation in event-source order.
  pub fn push(&mut self, mutation: FileMutation) {
    self.mutations.push(mutation);
  }
}

/// Computes the kernel's deterministic exact-source content hash.
pub fn content_hash(source: &str) -> ContentHash {
  ContentHash::new(checksum::digest(source.as_bytes()))
}

/// Applies a coalesced batch over a pinned base and atomically publishes a replacement snapshot.
///
/// Unchanged files reuse prior blocks without reading them. Rebuildable
/// projections are deliberately omitted and therefore fall back to canonical
/// exact traversal until an adapter supplies fresh complete projections.
pub fn apply_updates(
  store: &SnapshotStore,
  base: &SnapshotReader,
  snapshot: SnapshotId,
  batch: UpdateBatch,
) -> Result<SnapshotReader, StorageError> {
  let mut writer = store.begin_snapshot(snapshot)?;
  if writer.base_snapshot_id() != Some(base.snapshot().id()) {
    return Err(StorageError::StaleWriter {
      expected: base.generation(),
      actual: writer.generation().saturating_sub(1),
    });
  }
  let mut changes = BTreeMap::new();
  for mutation in batch.mutations {
    match mutation {
      FileMutation::Upsert(file) => {
        changes.insert(file.key, Some(file));
      }
      FileMutation::Delete(key) => {
        changes.insert(key, None);
      }
    }
  }

  let mut next_ordinal = 0u32;
  for file in base.files() {
    match changes.remove(&file.key()) {
      Some(Some(replacement)) => {
        add_prepared(&mut writer, FileOrdinal::new(next_ordinal), replacement)?;
        next_ordinal += 1;
      }
      Some(None) => {}
      None => {
        writer.reuse_file(file.ordinal(), FileOrdinal::new(next_ordinal))?;
        next_ordinal += 1;
      }
    }
  }
  for replacement in changes.into_values().flatten() {
    add_prepared(&mut writer, FileOrdinal::new(next_ordinal), replacement)?;
    next_ordinal += 1;
  }
  writer.publish()
}

/// Rewrites all live canonical blocks into one new snapshot pack.
///
/// Existing readers remain valid because their manifests and immutable packs
/// are not modified. Projection blocks are safely dropped and rebuilt lazily.
pub fn compact_snapshot(
  store: &SnapshotStore,
  base: &SnapshotReader,
  snapshot: SnapshotId,
) -> Result<SnapshotReader, StorageError> {
  let mut writer = store.begin_snapshot(snapshot)?;
  if writer.base_snapshot_id() != Some(base.snapshot().id()) {
    return Err(StorageError::StaleWriter {
      expected: base.generation(),
      actual: writer.generation().saturating_sub(1),
    });
  }
  writer.rewrite_all_blocks();
  for file in base.files() {
    let mut documents = Vec::with_capacity(file.documents().len());
    for document in file.documents() {
      documents.push((
        document.ordinal(),
        document.language().clone(),
        base.read_document(file.ordinal(), document.ordinal())?,
      ));
    }
    writer.add_file_documents(
      file.ordinal(),
      file.key(),
      file.language().clone(),
      file.content_hash(),
      documents,
    )?;
  }
  writer.publish()
}

fn add_prepared(
  writer: &mut crate::SnapshotWriter,
  ordinal: FileOrdinal,
  file: PreparedFile,
) -> Result<(), StorageError> {
  for document in &file.documents {
    let metadata = crate::format::inspect_metadata(&document.bytes)?;
    if metadata.document != document.ordinal
      || metadata.language != document.language
      || metadata.source_hash != file.content_hash
    {
      return Err(StorageError::InvalidManifest(
        "document metadata does not match prepared file",
      ));
    }
  }
  writer.add_file_documents(
    ordinal,
    file.key,
    file.language,
    file.content_hash,
    file
      .documents
      .into_iter()
      .map(|document| (document.ordinal, document.language, document.bytes)),
  )
}
