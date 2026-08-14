use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  CompletionStatus, ContentHash, DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc,
  LanguageKey, ParseIdentity, PreparedDocument, PreparedFile, ProjectionBuilder,
  ProjectionRouteBuilder, RepositoryId, SearchExecutor, SearchRequest, SnapshotId, SnapshotStore,
  UpdateBatch, apply_updates, compact_snapshot, content_hash,
};
use ast_grep_language::{Json, TypeScript};

fn identity() -> ParseIdentity {
  ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32])
}

fn json_identity() -> ParseIdentity {
  ParseIdentity::new("json", [4; 32], [5; 32], [6; 32])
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

fn prepared_projection_native(key: u128, source: &str) -> PreparedFile {
  let document = IndexedDoc::from_tree(
    TypeScript.ast_grep(source).root().get_doc(),
    DocumentOrdinal::new(0),
    identity(),
  )
  .unwrap();
  let source_file = FileOrdinal::new(77);
  let mut projection =
    ProjectionBuilder::new(SnapshotId::new(999), 42, LanguageKey::new("typescript"));
  projection.add_file_source(source_file, source);
  projection.add_document(source_file, &document).unwrap();
  PreparedFile::projection_native(
    FileKey::new(key),
    LanguageKey::new("typescript"),
    content_hash(source),
    source,
    vec![projection.finish().unwrap()],
  )
}

fn initial_projection_native(
  store: &SnapshotStore,
  sources: &[&str],
) -> ast_grep_index::SnapshotReader {
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  let mut projection = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  for (index, source) in sources.iter().enumerate() {
    let file = FileOrdinal::new(index as u32);
    let document = IndexedDoc::from_tree(
      TypeScript.ast_grep(source).root().get_doc(),
      DocumentOrdinal::new(0),
      identity(),
    )
    .unwrap();
    writer
      .add_projection_native_file(
        file,
        FileKey::new(index as u128 + 1),
        LanguageKey::new("typescript"),
        content_hash(source),
        source,
        [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
      )
      .unwrap();
    projection.add_file_source(file, source);
    projection.add_document(file, &document).unwrap();
  }
  let projection = projection.finish().unwrap();
  let mut route = ProjectionRouteBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  route.add_shard(&projection).unwrap();
  writer.add_projection(&projection).unwrap();
  writer.add_projection_route(&route.finish()).unwrap();
  writer.publish().unwrap()
}

fn identifier_coordinates(
  reader: ast_grep_index::SnapshotReader,
) -> (Vec<(u32, u32, u32)>, ast_grep_index::CompletionSummary) {
  let serializable: SerializableRuleCore = from_str("rule: { kind: identifier }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap();
  let plan = ast_grep_index::compile_rule(LanguageKey::new("typescript"), &verifier);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut coordinates = Vec::new();
  let report = executor.execute(&plan, &request, |item| {
    let item = item.unwrap();
    let coordinate = item.coordinates();
    coordinates.push((
      coordinate.file_ordinal().get(),
      coordinate.byte_range().start(),
      coordinate.byte_range().end(),
    ));
  });
  coordinates.sort_unstable();
  (coordinates, report.completion().clone())
}

fn identifier_oracle(sources: &[&str]) -> Vec<(u32, u32, u32)> {
  let mut coordinates = Vec::new();
  for (file, source) in sources.iter().enumerate() {
    coordinates.extend(
      TypeScript
        .ast_grep(source)
        .root()
        .dfs()
        .filter(|node| node.kind() == "identifier")
        .map(|node| {
          (
            file as u32,
            node.range().start as u32,
            node.range().end as u32,
          )
        }),
    );
  }
  coordinates.sort_unstable();
  coordinates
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
fn projection_native_updates_retarget_survivors_and_append_exact_fragments() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(17)).unwrap();
  let old_sources = [
    "const before = alpha;",
    "const deleted = beta;",
    "function survivor() { return gamma; }",
    "const renamed = delta;",
  ];
  let old = initial_projection_native(&store, &old_sources);
  let batch = UpdateBatch::new()
    .upsert(prepared_projection_native(1, "const after = omega;"))
    .delete(FileKey::new(2))
    .delete(FileKey::new(4))
    .upsert(prepared_projection_native(5, "const renamed = epsilon;"))
    .upsert(prepared_projection_native(6, "const created = zeta;"));
  let current = apply_updates(&store, &old, SnapshotId::new(2), batch).unwrap();
  let expected_sources = [
    "const after = omega;",
    "function survivor() { return gamma; }",
    "const renamed = epsilon;",
    "const created = zeta;",
  ];

  assert_eq!(
    current
      .files()
      .iter()
      .map(|file| (file.ordinal().get(), file.key().get()))
      .collect::<Vec<_>>(),
    [(0, 1), (1, 3), (2, 5), (3, 6)]
  );
  assert!(current.files().iter().all(|file| {
    file.documents().len() == 1 && file.documents()[0].ordinal() == DocumentOrdinal::new(0)
  }));
  assert_eq!(current.storage_bytes().canonical_cst_payload_bytes(), 0);

  let (actual, completion) = identifier_coordinates(current.clone());
  assert!(completion.is_exhaustive());
  assert_eq!(completion.metrics().canonical_cst_bytes_touched, 0);
  assert_eq!(actual, identifier_oracle(&expected_sources));

  let (old_actual, old_completion) = identifier_coordinates(old);
  assert!(old_completion.is_exhaustive());
  assert_eq!(old_actual, identifier_oracle(&old_sources));
}

#[test]
fn projection_native_empty_batch_rebinds_and_compaction_preserves_exact_results() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(18)).unwrap();
  let sources = ["const alpha = one;", "const beta = two;"];
  let first = initial_projection_native(&store, &sources);
  let second = apply_updates(&store, &first, SnapshotId::new(2), UpdateBatch::new()).unwrap();

  assert_eq!(second.snapshot().id(), SnapshotId::new(2));
  assert_eq!(second.generation(), 2);
  assert_eq!(second.storage_bytes().canonical_cst_payload_bytes(), 0);
  assert_eq!(
    second.pack_count(),
    2,
    "only the rebound route needs a new pack"
  );
  let first_manifest: serde_json::Value = serde_json::from_slice(
    &std::fs::read(directory.path().join("manifests/manifest-1-1.json")).unwrap(),
  )
  .unwrap();
  let second_manifest: serde_json::Value = serde_json::from_slice(
    &std::fs::read(directory.path().join("manifests/manifest-2-2.json")).unwrap(),
  )
  .unwrap();
  assert_eq!(
    first_manifest["projections"][0]["block"], second_manifest["projections"][0]["block"],
    "an unchanged graph projection must be reused byte-for-byte"
  );
  assert_ne!(
    first_manifest["projection_routes"][0]["block"]["pack"],
    second_manifest["projection_routes"][0]["block"]["pack"],
    "the snapshot-bound route is the only graph metadata rewritten"
  );
  let (second_matches, second_completion) = identifier_coordinates(second.clone());
  assert!(second_completion.is_exhaustive());
  assert_eq!(second_matches, identifier_oracle(&sources));

  let compacted = compact_snapshot(&store, &second, SnapshotId::new(3)).unwrap();
  assert_eq!(compacted.pack_count(), 1);
  assert_eq!(compacted.storage_bytes().canonical_cst_payload_bytes(), 0);
  let (compacted_matches, compacted_completion) = identifier_coordinates(compacted);
  assert!(compacted_completion.is_exhaustive());
  assert_eq!(
    compacted_completion.metrics().canonical_cst_bytes_touched,
    0
  );
  assert_eq!(compacted_matches, identifier_oracle(&sources));
}

#[test]
fn projection_native_update_preserves_dense_injected_document_languages() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(19)).unwrap();
  let first = initial_projection_native(&store, &["const old = 1;"]);
  let source = "42";
  let source_file = FileOrdinal::new(88);
  let typescript = IndexedDoc::from_tree(
    TypeScript.ast_grep(source).root().get_doc(),
    DocumentOrdinal::new(0),
    identity(),
  )
  .unwrap();
  let json = IndexedDoc::from_tree(
    Json.ast_grep(source).root().get_doc(),
    DocumentOrdinal::new(1),
    json_identity(),
  )
  .unwrap();
  let mut typescript_projection =
    ProjectionBuilder::new(SnapshotId::new(50), 50, LanguageKey::new("typescript"));
  typescript_projection.add_file_source(source_file, source);
  typescript_projection
    .add_document(source_file, &typescript)
    .unwrap();
  let mut json_projection =
    ProjectionBuilder::new(SnapshotId::new(51), 51, LanguageKey::new("json"));
  json_projection.add_file_source(source_file, source);
  json_projection.add_document(source_file, &json).unwrap();
  let replacement = PreparedFile::projection_native(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    content_hash(source),
    source,
    vec![
      typescript_projection.finish().unwrap(),
      json_projection.finish().unwrap(),
    ],
  );
  let current = apply_updates(
    &store,
    &first,
    SnapshotId::new(2),
    UpdateBatch::new().upsert(replacement),
  )
  .unwrap();

  assert_eq!(
    current.files()[0]
      .documents()
      .iter()
      .map(|document| (document.ordinal().get(), document.language().as_str()))
      .collect::<Vec<_>>(),
    [(0, "typescript"), (1, "json")]
  );
  let serializable: SerializableRuleCore = from_str("rule: { kind: number }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap();
  let language = LanguageKey::new("typescript");
  let plan = ast_grep_index::compile_rule(language.clone(), &verifier);
  let snapshot = current.snapshot();
  let request = SearchRequest::new(&snapshot, language, FileScope::all(&snapshot)).unwrap();
  let executor = SearchExecutor::new(current.clone(), TypeScript, identity());
  let mut documents = Vec::new();
  let report = executor.execute(&plan, &request, |item| {
    documents.push(item.unwrap().coordinates().document_ordinal())
  });
  assert!(report.completion().is_exhaustive());
  assert_eq!(documents, [DocumentOrdinal::new(0)]);
  let serializable: SerializableRuleCore = from_str("rule: { kind: number }").unwrap();
  let verifier = serializable.get_matcher(DeserializeEnv::new(Json)).unwrap();
  let plan = ast_grep_index::compile_rule(LanguageKey::new("json"), &verifier);
  let snapshot = current.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("json"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(current, Json, json_identity());
  let mut documents = Vec::new();
  let report = executor.execute(&plan, &request, |item| {
    documents.push(item.unwrap().coordinates().document_ordinal())
  });
  assert!(report.completion().is_exhaustive());
  assert_eq!(documents, [DocumentOrdinal::new(1)]);
}

#[test]
fn invalid_projection_native_prepared_files_never_replace_current() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(20)).unwrap();
  let first = initial_projection_native(&store, &["const stable = value;"]);
  let source = "const replacement = value;";
  let source_file = FileOrdinal::new(77);
  let fragment = |document: u32, parse_identity: ParseIdentity| {
    let indexed = IndexedDoc::from_tree(
      TypeScript.ast_grep(source).root().get_doc(),
      DocumentOrdinal::new(document),
      parse_identity,
    )
    .unwrap();
    let mut builder = ProjectionBuilder::new(
      SnapshotId::new(900 + u128::from(document)),
      9,
      LanguageKey::new("typescript"),
    );
    builder.add_file_source(source_file, source);
    builder.add_document(source_file, &indexed).unwrap();
    builder.finish().unwrap()
  };
  let apply_invalid = |prepared| {
    assert!(
      apply_updates(
        &store,
        &first,
        SnapshotId::new(2),
        UpdateBatch::new().upsert(prepared),
      )
      .is_err()
    );
    assert_eq!(
      store.open_latest().unwrap().snapshot().id(),
      SnapshotId::new(1)
    );
  };

  apply_invalid(PreparedFile::projection_native(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    ContentHash::new([0; 32]),
    source,
    vec![fragment(0, identity())],
  ));

  let indexed = IndexedDoc::from_tree(
    TypeScript.ast_grep(source).root().get_doc(),
    DocumentOrdinal::new(0),
    identity(),
  )
  .unwrap();
  let mut multiple_files =
    ProjectionBuilder::new(SnapshotId::new(901), 9, LanguageKey::new("typescript"));
  multiple_files.add_file_source(source_file, source);
  multiple_files.add_file_source(FileOrdinal::new(78), source);
  multiple_files.add_document(source_file, &indexed).unwrap();
  apply_invalid(PreparedFile::projection_native(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    content_hash(source),
    source,
    vec![multiple_files.finish().unwrap()],
  ));

  apply_invalid(PreparedFile::projection_native(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    content_hash(source),
    source,
    vec![fragment(1, identity())],
  ));

  let duplicate = fragment(0, identity());
  apply_invalid(PreparedFile::projection_native(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    content_hash(source),
    source,
    vec![duplicate.clone(), duplicate],
  ));

  let other_identity = ParseIdentity::new("typescript", [9; 32], [8; 32], [7; 32]);
  apply_invalid(PreparedFile::projection_native(
    FileKey::new(1),
    LanguageKey::new("typescript"),
    content_hash(source),
    source,
    vec![fragment(0, identity()), fragment(1, other_identity)],
  ));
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
fn randomized_projection_native_lifecycle_preserves_query_parity_and_reopen() {
  let directory = tempfile::tempdir().unwrap();
  let repository = RepositoryId::new(23);
  let store = SnapshotStore::open(directory.path(), repository).unwrap();
  let mut state = vec![
    (1u128, "const alpha = one;".to_owned()),
    (2u128, "const beta = two;".to_owned()),
    (3u128, "const gamma = three;".to_owned()),
  ];
  let initial_sources = state
    .iter()
    .map(|(_, source)| source.as_str())
    .collect::<Vec<_>>();
  let mut current = initial_projection_native(&store, &initial_sources);
  let mut random = 0x9e37_79b9_7f4a_7c15u64;
  let mut next_key = 4u128;
  let mut next_snapshot = 2u128;

  for step in 0..24u32 {
    random = random
      .wrapping_mul(6_364_136_223_846_793_005)
      .wrapping_add(1_442_695_040_888_963_407);
    let choice = (random >> 32) as usize;
    let old = current.clone();
    let old_sources = state
      .iter()
      .map(|(_, source)| source.as_str())
      .collect::<Vec<_>>();
    let (old_matches, old_completion) = identifier_coordinates(old.clone());
    assert!(old_completion.is_exhaustive());
    assert_eq!(old_matches, identifier_oracle(&old_sources));

    let batch = if state.len() > 1 && choice % 5 == 0 {
      let index = choice % state.len();
      let (key, _) = state.remove(index);
      UpdateBatch::new().delete(FileKey::new(key))
    } else if state.len() < 7 && choice % 4 == 0 {
      let key = next_key;
      next_key += 1;
      let source = format!("const created_{step} = value_{step};");
      state.push((key, source.clone()));
      UpdateBatch::new().upsert(prepared_projection_native(key, &source))
    } else {
      let index = choice % state.len();
      let key = state[index].0;
      let source = format!("const modified_{step} = value_{step};");
      state[index].1 = source.clone();
      UpdateBatch::new().upsert(prepared_projection_native(key, &source))
    };

    current = apply_updates(&store, &current, SnapshotId::new(next_snapshot), batch).unwrap();
    next_snapshot += 1;
    if step % 8 == 7 {
      current = compact_snapshot(&store, &current, SnapshotId::new(next_snapshot)).unwrap();
      next_snapshot += 1;
      assert_eq!(current.pack_count(), 1);
    }

    let reopened = SnapshotStore::open(directory.path(), repository)
      .unwrap()
      .open_latest()
      .unwrap();
    assert_eq!(reopened.snapshot().id(), current.snapshot().id());
    reopened.verify_packs().unwrap();
    let expected = state
      .iter()
      .map(|(_, source)| source.as_str())
      .collect::<Vec<_>>();
    let (matches, completion) = identifier_coordinates(reopened);
    assert!(completion.is_exhaustive());
    assert_eq!(completion.metrics().canonical_cst_bytes_touched, 0);
    assert_eq!(matches, identifier_oracle(&expected));
  }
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
