use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, IndexedDoc, LanguageKey, ParseIdentity,
  PreparedSource, ProjectionBuilder, RepositoryId, SnapshotId, SnapshotStore, StorageError,
  content_hash,
};
use ast_grep_language::TypeScript;
use tempfile::tempdir;

fn add_file(writer: &mut ast_grep_index::SnapshotWriter, ordinal: u32, source_byte: u8) {
  writer
    .add_file(
      FileOrdinal::new(ordinal),
      FileKey::new(100 + u128::from(ordinal)),
      LanguageKey::new("typescript"),
      ContentHash::new([source_byte; 32]),
      [(DocumentOrdinal::new(0), vec![source_byte; 32])],
    )
    .unwrap();
}

#[test]
fn projection_native_snapshot_stores_source_without_duplicate_canonical_cst() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const answer = 42;";
  let parsed = TypeScript.ast_grep(source);
  let identity = ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]);
  let document =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity).unwrap();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_projection_native_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash(source),
      source,
      [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
    )
    .unwrap();
  let mut projection = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  projection.add_file_source(FileOrdinal::new(0), source);
  projection
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  writer
    .add_projection(&projection.finish().unwrap())
    .unwrap();
  let snapshot = writer.publish().unwrap();

  assert!(matches!(
    snapshot.read_document(FileOrdinal::new(0), DocumentOrdinal::new(0)),
    Err(StorageError::CanonicalDocumentUnavailable { .. })
  ));
  let bytes = snapshot.storage_bytes();
  assert!(bytes.source_payload_bytes() > 0);
  assert_eq!(bytes.canonical_cst_payload_bytes(), 0);
}

#[test]
fn projection_native_file_rejects_a_content_hash_for_different_source_bytes() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  assert!(matches!(
    writer.add_projection_native_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash("different source"),
      "const exact = true;",
      [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
    ),
    Err(StorageError::InvalidManifest(
      "projection-native source hash does not match file content hash"
    ))
  ));
}

#[test]
fn prepared_source_can_be_compressed_before_ordered_publication() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const prepared = true;";
  let prepared = PreparedSource::new(source).unwrap();
  assert_eq!(prepared.content_hash(), content_hash(source));

  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_prepared_projection_native_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash(source),
      &prepared,
      [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
    )
    .unwrap();
}

#[test]
fn publication_rejects_a_graph_built_from_different_source_bytes() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut first, 0, 1);
  first.publish().unwrap();

  let stored_source = "const stored = true;";
  let graph_source = "const graph = false;";
  let parsed = TypeScript.ast_grep(graph_source);
  let identity = ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]);
  let document =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity).unwrap();
  let mut writer = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  writer
    .add_projection_native_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash(stored_source),
      stored_source,
      [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
    )
    .unwrap();
  let mut projection = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  projection.add_file_source(FileOrdinal::new(0), graph_source);
  projection
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  writer
    .add_projection(&projection.finish().unwrap())
    .unwrap();

  assert!(matches!(
    writer.publish(),
    Err(StorageError::InvalidManifest(
      "projection source hash differs from indexed file"
    ))
  ));
  assert_eq!(
    store.open_latest().unwrap().snapshot().id(),
    SnapshotId::new(1)
  );
}

#[test]
fn projection_native_publication_rejects_omitted_same_language_document() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const first = 1; const second = 2;";
  let parsed = TypeScript.ast_grep(source);
  let identity = ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]);
  let first = IndexedDoc::from_tree(
    parsed.root().get_doc(),
    DocumentOrdinal::new(0),
    identity.clone(),
  )
  .unwrap();

  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_projection_native_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash(source),
      source,
      [
        (DocumentOrdinal::new(0), LanguageKey::new("typescript")),
        (DocumentOrdinal::new(1), LanguageKey::new("typescript")),
      ],
    )
    .unwrap();
  let mut projection = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  projection.add_file_source(FileOrdinal::new(0), source);
  projection
    .add_document(FileOrdinal::new(0), &first)
    .unwrap();
  writer
    .add_projection(&projection.finish().unwrap())
    .unwrap();

  assert!(matches!(
    writer.publish(),
    Err(StorageError::InvalidManifest(
      "projection-native document is not covered by a graph projection"
    ))
  ));
}

#[test]
fn projection_native_publication_accepts_exact_same_language_document_coverage() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const first = 1; const second = 2;";
  let parsed = TypeScript.ast_grep(source);
  let identity = ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]);
  let primary = IndexedDoc::from_tree(
    parsed.root().get_doc(),
    DocumentOrdinal::new(0),
    identity.clone(),
  )
  .unwrap();
  let injected =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(1), identity).unwrap();

  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_projection_native_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash(source),
      source,
      [
        (DocumentOrdinal::new(0), LanguageKey::new("typescript")),
        (DocumentOrdinal::new(1), LanguageKey::new("typescript")),
      ],
    )
    .unwrap();
  let mut projection = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  projection.add_file_source(FileOrdinal::new(0), source);
  projection
    .add_document(FileOrdinal::new(0), &primary)
    .unwrap();
  projection
    .add_document(FileOrdinal::new(0), &injected)
    .unwrap();
  writer
    .add_projection(&projection.finish().unwrap())
    .unwrap();

  assert!(writer.publish().is_ok());
}

#[test]
fn publishes_reopens_and_pins_immutable_snapshots() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();

  let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut first, 0, 1);
  let pinned = first.publish().unwrap();
  assert_eq!(pinned.snapshot().id(), SnapshotId::new(1));
  assert_eq!(
    pinned
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    vec![1; 32]
  );

  let mut second = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  add_file(&mut second, 0, 2);
  let latest = second.publish().unwrap();

  assert_eq!(latest.snapshot().id(), SnapshotId::new(2));
  assert_eq!(
    store.open_latest().unwrap().snapshot().id(),
    SnapshotId::new(2)
  );
  assert_eq!(pinned.snapshot().id(), SnapshotId::new(1));
  assert_eq!(
    pinned
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    vec![1; 32]
  );
}

#[test]
fn dropped_build_preserves_the_last_published_manifest() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut first, 0, 1);
  first.publish().unwrap();

  let mut canceled = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  add_file(&mut canceled, 0, 2);
  drop(canceled);

  assert_eq!(
    store.open_latest().unwrap().snapshot().id(),
    SnapshotId::new(1)
  );
}

#[test]
fn one_pack_contains_multiple_independently_addressable_documents() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("html"),
      ContentHash::new([9; 32]),
      [
        (DocumentOrdinal::new(0), vec![1; 17]),
        (DocumentOrdinal::new(1), vec![2; 19]),
      ],
    )
    .unwrap();
  let snapshot = writer.publish().unwrap();

  assert_eq!(snapshot.pack_count(), 1);
  assert_eq!(
    snapshot
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    vec![1; 17]
  );
  assert_eq!(
    snapshot
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(1))
      .unwrap(),
    vec![2; 19]
  );
}

#[test]
fn pack_blocks_compress_repetitive_payloads_without_changing_reads() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let payload = vec![42; 1 << 20];
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      ContentHash::new([9; 32]),
      [(DocumentOrdinal::new(0), payload.clone())],
    )
    .unwrap();
  let snapshot = writer.publish().unwrap();

  assert_eq!(
    snapshot
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    payload
  );
  assert!(snapshot.storage_bytes().total_bytes() < (1 << 18));
}

#[test]
fn writer_lease_is_exclusive() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let _writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();

  assert!(matches!(
    store.begin_snapshot(SnapshotId::new(2)),
    Err(StorageError::WriterBusy)
  ));
}

#[test]
fn unchanged_document_content_reuses_an_existing_pack() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut first, 0, 1);
  first.publish().unwrap();

  let mut second = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  add_file(&mut second, 0, 1);
  let latest = second.publish().unwrap();
  let pack_files = std::fs::read_dir(directory.path().join("packs"))
    .unwrap()
    .count();

  assert_eq!(latest.pack_count(), 1);
  assert_eq!(pack_files, 1);
}

#[test]
fn failed_manifest_write_leaves_previous_snapshot_visible_and_orphan_reclaimable() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut first, 0, 1);
  first.publish().unwrap();

  std::fs::write(
    directory.path().join("manifests/manifest-2-2.json"),
    b"occupied",
  )
  .unwrap();
  let mut failed = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  add_file(&mut failed, 0, 2);
  assert!(matches!(failed.publish(), Err(StorageError::Io { .. })));
  assert_eq!(
    store.open_latest().unwrap().snapshot().id(),
    SnapshotId::new(1)
  );

  std::fs::remove_file(directory.path().join("manifests/manifest-2-2.json")).unwrap();
  assert_eq!(store.cleanup_orphans().unwrap(), 1);
}

#[test]
fn corrupt_current_requires_explicit_validated_predecessor_recovery() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  for snapshot in 1..=2 {
    let mut writer = store.begin_snapshot(SnapshotId::new(snapshot)).unwrap();
    add_file(&mut writer, 0, snapshot as u8);
    writer.publish().unwrap();
  }

  std::fs::write(directory.path().join("CURRENT"), b"corrupt").unwrap();
  assert!(matches!(
    store.open_latest(),
    Err(StorageError::CorruptPointer)
  ));
  assert_eq!(
    store.open_previous().unwrap().snapshot().id(),
    SnapshotId::new(1)
  );
}

#[test]
fn whole_pack_corruption_is_rejected_before_reader_publication() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut writer, 0, 1);
  writer.publish().unwrap();

  let pack = std::fs::read_dir(directory.path().join("packs"))
    .unwrap()
    .next()
    .unwrap()
    .unwrap()
    .path();
  let mut bytes = std::fs::read(&pack).unwrap();
  *bytes.last_mut().unwrap() ^= 1;
  std::fs::write(pack, bytes).unwrap();

  let reopened = store.open_latest().unwrap();
  assert!(matches!(
    reopened.verify_packs(),
    Err(StorageError::PackCorrupt(_))
  ));
  assert!(matches!(
    reopened.read_document(FileOrdinal::new(0), DocumentOrdinal::new(0)),
    Err(StorageError::BlockCorrupt)
  ));
}

#[test]
fn primary_and_injected_encodings_store_their_shared_source_once() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = format!(
    "// shared source\n{}",
    "const value = call(42);\n".repeat(200)
  );
  let parsed = TypeScript.ast_grep(&source);
  let identity = ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]);
  let primary = IndexedDoc::from_tree(
    parsed.root().get_doc(),
    DocumentOrdinal::new(0),
    identity.clone(),
  )
  .unwrap()
  .encode();
  let injected = IndexedDoc::from_tree(
    parsed.root().get_doc(),
    DocumentOrdinal::new(1),
    identity.clone(),
  )
  .unwrap()
  .encode();

  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_file(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      ContentHash::new([1; 32]),
      [
        (DocumentOrdinal::new(0), primary.clone()),
        (DocumentOrdinal::new(1), injected.clone()),
      ],
    )
    .unwrap();
  let snapshot = writer.publish().unwrap();
  let stored_bytes: u64 = std::fs::read_dir(directory.path().join("packs"))
    .unwrap()
    .map(|entry| entry.unwrap().metadata().unwrap().len())
    .sum();

  assert!(stored_bytes < (primary.len() + injected.len()) as u64);
  for (ordinal, expected) in [(0, primary), (1, injected)] {
    let encoded = snapshot
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(ordinal))
      .unwrap();
    assert_eq!(encoded, expected);
    assert!(IndexedDoc::open(&encoded, TypeScript, &identity).is_ok());
  }
}

#[test]
fn io_failures_at_pack_and_pointer_boundaries_preserve_current() {
  let directory = tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut first = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_file(&mut first, 0, 1);
  first.publish().unwrap();

  std::fs::create_dir(directory.path().join("packs/pack-2-2.bin.tmp")).unwrap();
  assert!(matches!(
    store.begin_snapshot(SnapshotId::new(2)),
    Err(StorageError::Io { .. })
  ));
  std::fs::remove_dir(directory.path().join("packs/pack-2-2.bin.tmp")).unwrap();

  let mut failed = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  add_file(&mut failed, 0, 2);
  std::fs::create_dir(directory.path().join(".CURRENT.tmp")).unwrap();
  assert!(matches!(failed.publish(), Err(StorageError::Io { .. })));
  assert_eq!(
    store.open_latest().unwrap().snapshot().id(),
    SnapshotId::new(1)
  );
}
