//! Explicit incremental snapshot updates and live-data compaction.

use crate::format::checksum;
use crate::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey, ProjectionIndex,
  ProjectionRouteBuilder, SnapshotId, SnapshotReader, SnapshotStore, StorageError,
};
use std::collections::{BTreeMap, BTreeSet};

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
  payload: PreparedPayload,
}

#[derive(Clone, Debug)]
enum PreparedPayload {
  Canonical(Vec<PreparedDocument>),
  ProjectionNative {
    source: String,
    fragments: Vec<ProjectionIndex>,
  },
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
      payload: PreparedPayload::Canonical(documents),
    }
  }

  /// Creates a projection-native replacement from exact source and one-file graph fragments.
  ///
  /// Fragments may partition the file's dense primary and injected document
  /// ordinals across languages. Snapshot, generation, and file bindings are
  /// rebound atomically when the update is published.
  pub fn projection_native(
    key: FileKey,
    language: LanguageKey,
    content_hash: ContentHash,
    source: impl Into<String>,
    fragments: Vec<ProjectionIndex>,
  ) -> Self {
    Self {
      key,
      language,
      content_hash,
      payload: PreparedPayload::ProjectionNative {
        source: source.into(),
        fragments,
      },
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
/// Unchanged files reuse prior blocks without reading them. Canonical and
/// projection-native snapshots retain their storage mode; mixing prepared
/// payload modes in one incremental generation is rejected.
pub fn apply_updates(
  store: &SnapshotStore,
  base: &SnapshotReader,
  snapshot: SnapshotId,
  batch: UpdateBatch,
) -> Result<SnapshotReader, StorageError> {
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

  let projection_native = base.uses_projection_native_documents();
  for replacement in changes.values().flatten() {
    match (&replacement.payload, projection_native) {
      (PreparedPayload::Canonical(_), true) => {
        return Err(StorageError::InvalidManifest(
          "canonical prepared file cannot update a projection-native snapshot",
        ));
      }
      (PreparedPayload::ProjectionNative { .. }, false) => {
        return Err(StorageError::InvalidManifest(
          "projection-native prepared file cannot update a canonical snapshot",
        ));
      }
      _ => {}
    }
  }

  let mut writer = checked_writer(store, base, snapshot)?;
  if projection_native {
    apply_projection_native_updates(&mut writer, base, changes)?;
  } else {
    apply_canonical_updates(&mut writer, base, changes)?;
  }
  writer.publish()
}

fn apply_canonical_updates(
  writer: &mut crate::SnapshotWriter,
  base: &SnapshotReader,
  mut changes: BTreeMap<FileKey, Option<PreparedFile>>,
) -> Result<(), StorageError> {
  let mut next_ordinal = 0u32;
  for file in base.files() {
    match changes.remove(&file.key()) {
      Some(Some(replacement)) => {
        add_prepared_canonical(writer, FileOrdinal::new(next_ordinal), replacement)?;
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
    add_prepared_canonical(writer, FileOrdinal::new(next_ordinal), replacement)?;
    next_ordinal += 1;
  }
  Ok(())
}

fn apply_projection_native_updates(
  writer: &mut crate::SnapshotWriter,
  base: &SnapshotReader,
  mut changes: BTreeMap<FileKey, Option<PreparedFile>>,
) -> Result<(), StorageError> {
  let mut survivors = BTreeMap::new();
  let mut prepared_fragments = Vec::new();
  let mut next_ordinal = 0u32;
  for file in base.files() {
    match changes.remove(&file.key()) {
      Some(Some(replacement)) => {
        add_prepared_projection_native(
          writer,
          FileOrdinal::new(next_ordinal),
          replacement,
          &mut prepared_fragments,
        )?;
        next_ordinal += 1;
      }
      Some(None) => {}
      None => {
        let target = FileOrdinal::new(next_ordinal);
        writer.reuse_file(file.ordinal(), target)?;
        survivors.insert(file.ordinal(), target);
        next_ordinal += 1;
      }
    }
  }
  for replacement in changes.into_values().flatten() {
    add_prepared_projection_native(
      writer,
      FileOrdinal::new(next_ordinal),
      replacement,
      &mut prepared_fragments,
    )?;
    next_ordinal += 1;
  }

  let mut prepared_by_language: BTreeMap<LanguageKey, Vec<ProjectionIndex>> = BTreeMap::new();
  for fragment in prepared_fragments {
    prepared_by_language
      .entry(fragment.binding().language().clone())
      .or_default()
      .push(fragment);
  }
  reuse_or_retarget_projection_groups(writer, base, &survivors, prepared_by_language)
}

/// Rewrites all live blocks into one new snapshot pack.
///
/// Existing readers remain valid because their manifests and immutable packs
/// are not modified. Projection-native snapshots preserve their exact graph
/// shards without materializing duplicate canonical CST arenas.
pub fn compact_snapshot(
  store: &SnapshotStore,
  base: &SnapshotReader,
  snapshot: SnapshotId,
) -> Result<SnapshotReader, StorageError> {
  let mut writer = checked_writer(store, base, snapshot)?;
  writer.rewrite_all_blocks();
  if base.uses_projection_native_documents() {
    compact_projection_native(&mut writer, base)?;
    return writer.publish();
  }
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

fn checked_writer(
  store: &SnapshotStore,
  base: &SnapshotReader,
  snapshot: SnapshotId,
) -> Result<crate::SnapshotWriter, StorageError> {
  let writer = store.begin_snapshot(snapshot)?;
  if writer.base_snapshot_id() != Some(base.snapshot().id()) {
    return Err(StorageError::StaleWriter {
      expected: base.generation(),
      actual: writer.generation().saturating_sub(1),
    });
  }
  Ok(writer)
}

fn compact_projection_native(
  writer: &mut crate::SnapshotWriter,
  base: &SnapshotReader,
) -> Result<(), StorageError> {
  let files = base.files();
  let mapping: BTreeMap<_, _> = files
    .iter()
    .map(|file| (file.ordinal(), file.ordinal()))
    .collect();
  for file in &files {
    let source = base.read_document_source(file.ordinal(), DocumentOrdinal::new(0))?;
    let source = std::str::from_utf8(&source)
      .map_err(|_| StorageError::InvalidManifest("projection-native source is not UTF-8"))?;
    writer.add_projection_native_file(
      file.ordinal(),
      file.key(),
      file.language().clone(),
      file.content_hash(),
      source,
      file
        .documents()
        .iter()
        .map(|document| (document.ordinal(), document.language().clone())),
    )?;
  }
  let shards =
    retarget_base_projections(base, writer.snapshot_id(), writer.generation(), &mapping)?;
  add_projection_groups(writer, shards)
}

fn add_prepared_canonical(
  writer: &mut crate::SnapshotWriter,
  ordinal: FileOrdinal,
  file: PreparedFile,
) -> Result<(), StorageError> {
  let PreparedPayload::Canonical(documents) = file.payload else {
    return Err(StorageError::InvalidManifest(
      "projection-native prepared file cannot update a canonical snapshot",
    ));
  };
  for document in &documents {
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
    documents
      .into_iter()
      .map(|document| (document.ordinal, document.language, document.bytes)),
  )
}

fn add_prepared_projection_native(
  writer: &mut crate::SnapshotWriter,
  ordinal: FileOrdinal,
  file: PreparedFile,
  output_fragments: &mut Vec<ProjectionIndex>,
) -> Result<(), StorageError> {
  let PreparedPayload::ProjectionNative { source, fragments } = file.payload else {
    return Err(StorageError::InvalidManifest(
      "canonical prepared file cannot update a projection-native snapshot",
    ));
  };
  if content_hash(&source) != file.content_hash {
    return Err(StorageError::InvalidManifest(
      "projection-native source hash does not match prepared file",
    ));
  }
  if fragments.is_empty() {
    return Err(StorageError::InvalidManifest(
      "projection-native prepared file has no graph fragments",
    ));
  }

  let mut documents = BTreeMap::new();
  let mut retargeted = Vec::with_capacity(fragments.len());
  for fragment in fragments {
    let binding = fragment.binding();
    let [source_file] = binding.coverage() else {
      return Err(StorageError::InvalidManifest(
        "projection-native fragment must cover exactly one source file",
      ));
    };
    if binding.document_coverage().is_empty() {
      return Err(StorageError::InvalidManifest(
        "projection-native fragment must cover at least one document",
      ));
    }
    for coordinate in binding.document_coverage() {
      if coordinate.file() != *source_file {
        return Err(StorageError::InvalidManifest(
          "projection-native fragment document is outside its source file",
        ));
      }
      if documents
        .insert(coordinate.document(), binding.language().clone())
        .is_some()
      {
        return Err(StorageError::InvalidManifest(
          "projection-native fragments overlap at a document ordinal",
        ));
      }
    }
    let mapping = BTreeMap::from([(*source_file, ordinal)]);
    let rebound = fragment
      .retarget_files(writer.snapshot_id(), writer.generation(), &mapping)?
      .ok_or(StorageError::InvalidManifest(
        "projection-native fragment lost its source file while rebinding",
      ))?;
    retargeted.push(rebound);
  }
  for (expected, document) in documents.keys().enumerate() {
    if document.get() as usize != expected {
      return Err(StorageError::InvalidManifest(
        "projection-native document ordinals must be dense and ordered",
      ));
    }
  }
  if documents
    .get(&DocumentOrdinal::new(0))
    .is_some_and(|language| language != &file.language)
  {
    return Err(StorageError::InvalidManifest(
      "projection-native primary document language differs from file language",
    ));
  }
  writer.add_projection_native_file(
    ordinal,
    file.key,
    file.language,
    file.content_hash,
    &source,
    documents.into_iter(),
  )?;
  output_fragments.extend(retargeted);
  Ok(())
}

fn retarget_base_projections(
  base: &SnapshotReader,
  snapshot: SnapshotId,
  generation: u64,
  files: &BTreeMap<FileOrdinal, FileOrdinal>,
) -> Result<BTreeMap<LanguageKey, Vec<ProjectionIndex>>, StorageError> {
  let languages: BTreeSet<_> = base
    .files()
    .into_iter()
    .flat_map(|file| {
      file
        .documents()
        .iter()
        .map(|document| document.language().clone())
        .collect::<Vec<_>>()
    })
    .collect();
  let mut output = BTreeMap::new();
  for language in languages {
    for record in base.projection_shards(&language)?.iter() {
      let projection = base.read_projection_shard(record, true)?;
      if let Some(projection) = projection.retarget_files(snapshot, generation, files)? {
        output
          .entry(language.clone())
          .or_insert_with(Vec::new)
          .push(projection);
      }
    }
  }
  Ok(output)
}

fn reuse_or_retarget_projection_groups(
  writer: &mut crate::SnapshotWriter,
  base: &SnapshotReader,
  files: &BTreeMap<FileOrdinal, FileOrdinal>,
  mut prepared: BTreeMap<LanguageKey, Vec<ProjectionIndex>>,
) -> Result<(), StorageError> {
  let mut languages: BTreeSet<_> = base
    .files()
    .into_iter()
    .flat_map(|file| {
      file
        .documents()
        .iter()
        .map(|document| document.language().clone())
        .collect::<Vec<_>>()
    })
    .collect();
  languages.extend(prepared.keys().cloned());

  for language in languages {
    let records = base.projection_shards(&language)?;
    let mut reused = Vec::new();
    let mut rebuilt = Vec::new();
    for (old_shard, record) in records.iter().enumerate() {
      let ordinal_stable = record
        .binding
        .coverage()
        .iter()
        .all(|old| files.get(old) == Some(old));
      if ordinal_stable {
        let binding = record
          .binding
          .rebound(writer.snapshot_id(), writer.generation());
        writer.reuse_projection(record, binding.clone())?;
        reused.push((old_shard as u32, binding));
      } else {
        let projection = base.read_projection_shard(record, true)?;
        if let Some(projection) =
          projection.retarget_files(writer.snapshot_id(), writer.generation(), files)?
        {
          rebuilt.push(projection);
        }
      }
    }

    let mut route =
      ProjectionRouteBuilder::new(writer.snapshot_id(), writer.generation(), language.clone());
    if !reused.is_empty() {
      let (old_route, _) =
        base
          .read_projection_route(&language)?
          .ok_or(StorageError::InvalidManifest(
            "projection shards have no routing index",
          ))?;
      route.add_reused_shards(&old_route, &reused)?;
    }
    let prepared_shards = prepared.remove(&language).unwrap_or_default();
    let mut identities = reused
      .iter()
      .map(|(_, binding)| binding.parse_identity())
      .chain(rebuilt.iter().map(|shard| shard.binding().parse_identity()))
      .chain(
        prepared_shards
          .iter()
          .map(|shard| shard.binding().parse_identity()),
      );
    if let Some(first) = identities.next()
      && identities.any(|identity| identity != first)
    {
      return Err(StorageError::InvalidManifest(
        "projection shards use mixed parse identities",
      ));
    }
    rebuilt.extend(prepared_shards);
    for projection in &rebuilt {
      writer.add_projection(projection)?;
      route.add_shard(projection)?;
    }
    if !reused.is_empty() || !rebuilt.is_empty() {
      writer.add_projection_route(&route.finish())?;
    }
  }
  Ok(())
}

fn add_projection_groups(
  writer: &mut crate::SnapshotWriter,
  groups: BTreeMap<LanguageKey, Vec<ProjectionIndex>>,
) -> Result<(), StorageError> {
  for (language, shards) in groups {
    if let Some(first) = shards.first() {
      let identity = first.binding().parse_identity();
      if shards
        .iter()
        .any(|shard| shard.binding().parse_identity() != identity)
      {
        return Err(StorageError::InvalidManifest(
          "projection shards use mixed parse identities",
        ));
      }
    }
    let mut route =
      ProjectionRouteBuilder::new(writer.snapshot_id(), writer.generation(), language);
    for shard in &shards {
      writer.add_projection(shard)?;
      route.add_shard(shard)?;
    }
    writer.add_projection_route(&route.finish())?;
  }
  Ok(())
}
