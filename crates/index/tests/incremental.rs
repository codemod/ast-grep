use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  CompletionStatus, DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc, LanguageKey,
  ParseIdentity, PreparedDocument, PreparedFile, RepositoryId, SearchExecutor, SearchRequest,
  SnapshotId, SnapshotStore, UpdateBatch, apply_updates, compact_snapshot, content_hash,
};
use ast_grep_language::TypeScript;

fn identity() -> ParseIdentity {
  ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32])
}

fn prepared(key: u128, source: &str) -> PreparedFile {
  let parsed = TypeScript.ast_grep(source);
  let indexed =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap();
  PreparedFile::new(
    FileKey::new(key),
    LanguageKey::new("typescript"),
    content_hash(source),
    vec![PreparedDocument::new(
      DocumentOrdinal::new(0),
      LanguageKey::new("typescript"),
      indexed.encode(),
    )],
  )
}

fn initial(store: &SnapshotStore) -> (ast_grep_index::SnapshotReader, Vec<u8>, Vec<u8>) {
  let sources = ["const before = 1;", "const deleted = 2;"];
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  let mut bytes = Vec::new();
  for (ordinal, source) in sources.iter().enumerate() {
    let parsed = TypeScript.ast_grep(source);
    let indexed =
      IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap();
    let encoded = indexed.encode();
    writer
      .add_file(
        FileOrdinal::new(ordinal as u32),
        FileKey::new(ordinal as u128 + 1),
        LanguageKey::new("typescript"),
        content_hash(source),
        [(DocumentOrdinal::new(0), encoded.clone())],
      )
      .unwrap();
    bytes.push(encoded);
  }
  (writer.publish().unwrap(), bytes.remove(0), bytes.remove(0))
}

#[test]
fn create_modify_delete_reuses_unchanged_blocks_and_preserves_old_readers() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let (old, old_first, old_second) = initial(&store);
  let batch = UpdateBatch::new()
    .upsert(prepared(1, "const after = 3;"))
    .delete(FileKey::new(2))
    .upsert(prepared(3, "const created = 4;"));
  let current = apply_updates(&store, &old, SnapshotId::new(2), batch).unwrap();

  assert_eq!(current.files().len(), 2);
  assert_eq!(current.files()[0].key(), FileKey::new(1));
  assert_eq!(current.files()[1].key(), FileKey::new(3));
  assert_ne!(
    current
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    old_first
  );
  assert_eq!(
    old
      .read_document(FileOrdinal::new(1), DocumentOrdinal::new(0))
      .unwrap(),
    old_second,
    "a reader pinned before publication remains queryable"
  );

  let serializable: SerializableRuleCore = from_str("rule: { kind: identifier }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap();
  let plan = ast_grep_index::compile_rule(LanguageKey::new("typescript"), &verifier);
  let snapshot = current.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(current, TypeScript, identity());
  let mut matches = 0;
  let report = executor.execute(&plan, &request, |item| {
    item.unwrap();
    matches += 1;
  });
  assert_eq!(report.completion().status(), &CompletionStatus::Exhaustive);
  assert_eq!(matches, 2);
}

#[test]
fn empty_batch_reuses_blocks_and_compaction_rewrites_one_live_pack() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let (first, first_bytes, _) = initial(&store);
  let second = apply_updates(&store, &first, SnapshotId::new(2), UpdateBatch::new()).unwrap();
  assert_eq!(
    second.pack_count(),
    1,
    "unchanged files reuse the base pack"
  );
  assert_eq!(
    second
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    first_bytes
  );

  let compacted = compact_snapshot(&store, &second, SnapshotId::new(3)).unwrap();
  assert_eq!(compacted.pack_count(), 1);
  assert_eq!(
    compacted
      .read_document(FileOrdinal::new(0), DocumentOrdinal::new(0))
      .unwrap(),
    first_bytes
  );
  assert_eq!(first.files().len(), compacted.files().len());
}

#[test]
fn incoherent_prepared_source_hash_fails_without_replacing_current() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let (first, _, _) = initial(&store);
  let parsed = TypeScript.ast_grep("const coherent = 1;");
  let indexed =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap();
  let wrong = PreparedFile::new(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    content_hash("different bytes"),
    vec![PreparedDocument::new(
      DocumentOrdinal::new(0),
      LanguageKey::new("typescript"),
      indexed.encode(),
    )],
  );
  assert!(
    apply_updates(
      &store,
      &first,
      SnapshotId::new(2),
      UpdateBatch::new().upsert(wrong),
    )
    .is_err()
  );
  assert_eq!(
    store.open_latest().unwrap().snapshot().id(),
    SnapshotId::new(1)
  );
}
