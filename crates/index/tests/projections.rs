use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::source::SgNode;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_core::{AstGrep, Doc};
use ast_grep_index::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, IndexedDoc, LanguageKey, NodeCoordinate,
  ParseIdentity, PostingRepresentation, ProjectionAvailability, ProjectionBuilder, ProjectionError,
  RepositoryId, SnapshotId, SnapshotStore, StorageError, StructuralDistance, compile_rule,
};
use ast_grep_language::{Json, TypeScript};

fn indexed(source: &str) -> IndexedDoc<TypeScript> {
  indexed_as(source, 0)
}

fn indexed_as(source: &str, document: u32) -> IndexedDoc<TypeScript> {
  let parsed = TypeScript.ast_grep(source);
  IndexedDoc::from_tree(
    parsed.root().get_doc(),
    DocumentOrdinal::new(document),
    ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]),
  )
  .unwrap()
}

#[test]
fn kind_and_required_text_projections_return_typed_coordinates() {
  let document = indexed("const café = 1;\nconst tea = 2;");
  let mut builder = ProjectionBuilder::new(SnapshotId::new(9), 3, LanguageKey::new("typescript"));
  let source = document.shared_source();
  builder.add_file_source(FileOrdinal::new(0), source.as_str());
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();

  let identifier_kind = TypeScript
    .get_ts_language()
    .id_for_node_kind("identifier", true);
  let identifiers = projection.kind_nodes(identifier_kind);
  assert!(matches!(
    identifiers.representation(),
    PostingRepresentation::Sparse | PostingRepresentation::Dense
  ));
  assert!(identifiers.iter().all(|coordinate| {
    coordinate.file() == FileOrdinal::new(0)
      && coordinate.document() == DocumentOrdinal::new(0)
      && coordinate.node() != ast_grep_index::NodeOrdinal::new(0)
  }));

  let files = projection.required_text_files("café");
  assert_eq!(files.iter().collect::<Vec<_>>(), [FileOrdinal::new(0)]);
  let short_unicode = projection.required_text_files("é");
  assert_eq!(
    short_unicode.iter().collect::<Vec<_>>(),
    [FileOrdinal::new(0)]
  );

  let coordinates: Vec<NodeCoordinate> = identifiers.iter().collect();
  assert!(!coordinates.is_empty());
  assert_eq!(
    projection.stats().kind_cardinality(identifier_kind),
    coordinates.len() as u32
  );
  let lifted_documents = projection.files_to_documents(&files).unwrap();
  let lifted_nodes = projection.documents_to_nodes(&lifted_documents).unwrap();
  assert_eq!(
    projection
      .nodes_to_files(&lifted_nodes)
      .unwrap()
      .iter()
      .collect::<Vec<_>>(),
    [FileOrdinal::new(0)]
  );
}

#[test]
fn projection_codec_round_trips_and_rejects_corruption() {
  let document = indexed("const café = '☃';");
  let mut builder = ProjectionBuilder::new(SnapshotId::new(9), 3, LanguageKey::new("typescript"));
  let source = document.shared_source();
  builder.add_file_source(FileOrdinal::new(0), source.as_str());
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let encoded = projection.encode();
  let decoded = ast_grep_index::ProjectionIndex::decode(&encoded).unwrap();

  assert_eq!(decoded.binding(), projection.binding());
  assert_eq!(decoded.stats(), projection.stats());
  assert_eq!(decoded.required_text_files("☃").len(), 1);

  let mut bad_magic = encoded.clone();
  bad_magic[0] ^= 1;
  assert_eq!(
    ast_grep_index::ProjectionIndex::decode(&bad_magic).unwrap_err(),
    ProjectionError::BadMagic
  );
  let mut bad_version = encoded.clone();
  bad_version[8..10].copy_from_slice(&2u16.to_le_bytes());
  assert_eq!(
    ast_grep_index::ProjectionIndex::decode(&bad_version).unwrap_err(),
    ProjectionError::UnsupportedVersion(2)
  );
  assert_eq!(
    ast_grep_index::ProjectionIndex::decode(&encoded[..encoded.len() - 1]).unwrap_err(),
    ProjectionError::Truncated
  );
  let mut corrupted = encoded;
  *corrupted.last_mut().unwrap() ^= 1;
  assert_eq!(
    ast_grep_index::ProjectionIndex::decode(&corrupted).unwrap_err(),
    ProjectionError::ChecksumMismatch
  );
}

#[test]
fn adaptive_boundary_and_typed_set_algebra_are_monotone() {
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  for file in 0..16 {
    let source = match file {
      0 => "xy",
      1 => "y",
      _ => "z",
    };
    builder.add_file_source(FileOrdinal::new(file), source);
  }
  let projection = builder.finish().unwrap();
  let x = projection.required_text_files("x");
  let y = projection.required_text_files("y");

  assert_eq!(x.representation(), PostingRepresentation::Sparse);
  assert_eq!(y.representation(), PostingRepresentation::Dense);
  assert_eq!(x.union(&y).unwrap().iter().collect::<Vec<_>>().len(), 2);
  assert_eq!(
    x.intersection(&y).unwrap().iter().collect::<Vec<_>>(),
    [FileOrdinal::new(0)]
  );

  let mut other = ProjectionBuilder::new(SnapshotId::new(2), 1, LanguageKey::new("typescript"));
  other.add_file_source(FileOrdinal::new(99), "x");
  let other = other.finish().unwrap();
  assert_eq!(
    x.union(&other.required_text_files("x")).unwrap_err(),
    ProjectionError::DomainMismatch
  );
}

#[test]
fn utf8_trigrams_and_short_literal_fallbacks_never_drop_exact_files() {
  let sources = ["café ☃", "plain tea", "éclair", "snow ☃"];
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  for (file, source) in sources.iter().enumerate() {
    builder.add_file_source(FileOrdinal::new(file as u32), source);
  }
  let projection = builder.finish().unwrap();

  for literal in ["", "a", "é", "☃", "café", "not present"] {
    let candidates: std::collections::BTreeSet<_> =
      projection.required_text_files(literal).iter().collect();
    for (file, source) in sources.iter().enumerate() {
      if source.contains(literal) {
        assert!(
          candidates.contains(&FileOrdinal::new(file as u32)),
          "literal {literal:?} dropped exact file {file}"
        );
      }
    }
  }
}

#[test]
fn pattern_kind_and_required_text_atoms_are_a_sound_superset() {
  let source = "const value = 1; const other = 2;";
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let serializable: SerializableRuleCore = from_str("rule: { pattern: 'const $A = 1' }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap();
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);
  let candidates: std::collections::BTreeSet<_> = projection
    .candidate_nodes(plan.candidates())
    .unwrap()
    .iter()
    .collect();
  let indexed_root = document.root_node();
  let ordinal_by_node_id: std::collections::HashMap<_, _> = indexed_root
    .dfs()
    .map(|node| (node.node_id(), node.ordinal()))
    .collect();
  let ast = AstGrep::doc(document);
  let exact: Vec<_> = ast
    .root()
    .find_all(&verifier)
    .map(|matched| {
      NodeCoordinate::new(
        FileOrdinal::new(0),
        DocumentOrdinal::new(0),
        ordinal_by_node_id[&matched.get_node().node_id()],
      )
    })
    .collect();

  assert!(!exact.is_empty());
  assert!(
    exact
      .iter()
      .all(|coordinate| candidates.contains(coordinate))
  );
}

#[test]
fn structural_expansions_stay_inside_the_seed_document() {
  let source = "function f() { const x = 1; return x; }\nconst y = 2;";
  let primary = indexed_as(source, 0);
  let injected = indexed_as(source, 1);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder.add_document(FileOrdinal::new(0), &primary).unwrap();
  builder
    .add_document(FileOrdinal::new(0), &injected)
    .unwrap();
  let projection = builder.finish().unwrap();
  let language = TypeScript.get_ts_language();
  let function_kind = language.id_for_node_kind("function_declaration", true);
  let return_kind = language.id_for_node_kind("return_statement", true);
  let lexical_kind = language.id_for_node_kind("lexical_declaration", true);
  let function = projection
    .kind_nodes(function_kind)
    .iter()
    .find(|coordinate| coordinate.document() == DocumentOrdinal::new(0))
    .unwrap();
  let return_node = projection
    .kind_nodes(return_kind)
    .iter()
    .find(|coordinate| coordinate.document() == DocumentOrdinal::new(0))
    .unwrap();
  let lexical = projection
    .kind_nodes(lexical_kind)
    .iter()
    .find(|coordinate| coordinate.document() == DocumentOrdinal::new(0))
    .unwrap();

  let function_set = projection.node_posting([function]).unwrap();
  let descendants = projection
    .descendants(&function_set, StructuralDistance::Unbounded)
    .unwrap();
  assert!(
    descendants
      .iter()
      .any(|coordinate| coordinate == return_node)
  );
  assert!(
    descendants
      .iter()
      .all(|coordinate| coordinate.document() == DocumentOrdinal::new(0))
  );
  let ancestors = projection
    .ancestors(
      &projection.node_posting([return_node]).unwrap(),
      StructuralDistance::Unbounded,
    )
    .unwrap();
  assert!(ancestors.iter().any(|coordinate| coordinate == function));
  let following = projection
    .following_siblings(
      &projection.node_posting([lexical]).unwrap(),
      StructuralDistance::Neighbor,
    )
    .unwrap();
  assert!(following.iter().any(|coordinate| coordinate == return_node));
  let preceding = projection
    .preceding_siblings(
      &projection.node_posting([return_node]).unwrap(),
      StructuralDistance::Neighbor,
    )
    .unwrap();
  assert!(preceding.iter().any(|coordinate| coordinate == lexical));
}

#[test]
fn sibling_expansion_preserves_anonymous_punctuation_neighbors() {
  let source = "import { foo, bar } from 'module';";
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let bar = document
    .root_node()
    .dfs()
    .find(|node| &source[node.range()] == "bar" && node.prev().is_some())
    .unwrap();
  let exact_previous = bar.prev().unwrap();
  assert!(!exact_previous.is_named());
  assert_eq!(&source[exact_previous.range()], ",");
  let bar_coordinate =
    NodeCoordinate::new(FileOrdinal::new(0), DocumentOrdinal::new(0), bar.ordinal());
  let previous_coordinate = NodeCoordinate::new(
    FileOrdinal::new(0),
    DocumentOrdinal::new(0),
    exact_previous.ordinal(),
  );

  let neighbor = projection
    .preceding_siblings(
      &projection.node_posting([bar_coordinate]).unwrap(),
      StructuralDistance::Neighbor,
    )
    .unwrap();
  assert_eq!(neighbor.iter().collect::<Vec<_>>(), [previous_coordinate]);
  let all_previous = projection
    .preceding_siblings(
      &projection.node_posting([bar_coordinate]).unwrap(),
      StructuralDistance::Unbounded,
    )
    .unwrap();
  assert!(
    all_previous
      .iter()
      .any(|coordinate| coordinate == previous_coordinate)
  );
  assert!(all_previous.iter().any(|coordinate| {
    coordinate.node()
      == document
        .root_node()
        .dfs()
        .find(|node| &source[node.range()] == "foo" && node.next().is_some())
        .unwrap()
        .ordinal()
  }));
}

fn add_stored_file(
  writer: &mut ast_grep_index::SnapshotWriter,
  file: u32,
  document: &IndexedDoc<TypeScript>,
) {
  writer
    .add_file(
      FileOrdinal::new(file),
      FileKey::new(100 + u128::from(file)),
      LanguageKey::new("typescript"),
      ContentHash::new([file as u8 + 1; 32]),
      [(document.document_ordinal(), document.encode())],
    )
    .unwrap();
}

#[test]
fn packed_projection_round_trip_missing_fallback_and_byte_accounting() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let document = indexed("const café = 1;");

  let mut without = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_stored_file(&mut without, 0, &document);
  let without = without.publish().unwrap();
  assert!(matches!(
    without
      .read_projection(&LanguageKey::new("typescript"))
      .unwrap(),
    ProjectionAvailability::Missing
  ));

  let mut writer = store.begin_snapshot(SnapshotId::new(2)).unwrap();
  add_stored_file(&mut writer, 0, &document);
  let mut builder = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  builder.add_file_source(FileOrdinal::new(0), document.shared_source().as_str());
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  writer.add_projection(&projection).unwrap();
  let snapshot = writer.publish().unwrap();

  assert_eq!(
    snapshot.pack_count(),
    2,
    "the incremental snapshot reuses its prior canonical pack and adds one combined generation pack"
  );
  let ProjectionAvailability::Available(reopened) = snapshot
    .read_projection(&LanguageKey::new("typescript"))
    .unwrap()
  else {
    panic!("projection should be available")
  };
  assert_eq!(reopened.required_text_files("café").len(), 1);
  let bytes = snapshot.storage_bytes();
  assert!(bytes.canonical_payload_bytes() > 0);
  assert!(bytes.projection_payload_bytes() > 0);
  assert!(bytes.pack_overhead_bytes() > 0);
  assert!(bytes.manifest_bytes() > 0);
  assert!(bytes.total_bytes() >= bytes.projection_payload_bytes());
}

#[test]
fn complete_projection_reads_reject_mixed_generation_and_partial_coverage() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let first = indexed("const first = 1;");
  let second = indexed("const second = 2;");
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  add_stored_file(&mut writer, 0, &first);
  add_stored_file(&mut writer, 1, &second);

  let mut stale = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation() + 1,
    LanguageKey::new("typescript"),
  );
  stale.add_file_source(FileOrdinal::new(0), first.shared_source().as_str());
  stale.add_document(FileOrdinal::new(0), &first).unwrap();
  assert!(matches!(
    writer.add_projection(&stale.finish().unwrap()),
    Err(StorageError::Projection(
      ProjectionError::GenerationMismatch { .. }
    ))
  ));

  let mut partial = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  partial.add_file_source(FileOrdinal::new(0), first.shared_source().as_str());
  partial.add_document(FileOrdinal::new(0), &first).unwrap();
  writer.add_projection(&partial.finish().unwrap()).unwrap();
  let snapshot = writer.publish().unwrap();
  assert!(matches!(
    snapshot.read_projection(&LanguageKey::new("typescript")),
    Err(StorageError::Projection(ProjectionError::PartialCoverage {
      expected: 2,
      actual: 1
    }))
  ));
}

#[test]
fn injected_document_languages_define_projection_coverage() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const embedded = { value: 1 };";
  let primary = indexed(source);
  let parsed_json = Json.ast_grep(source);
  let injected = IndexedDoc::from_tree(
    parsed_json.root().get_doc(),
    DocumentOrdinal::new(1),
    ParseIdentity::new("json", [4; 32], [5; 32], [6; 32]),
  )
  .unwrap();

  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_file_documents(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      ContentHash::new([1; 32]),
      [
        (
          DocumentOrdinal::new(0),
          LanguageKey::new("typescript"),
          primary.encode(),
        ),
        (
          DocumentOrdinal::new(1),
          LanguageKey::new("json"),
          injected.encode(),
        ),
      ],
    )
    .unwrap();
  let mut builder = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("json"),
  );
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &injected)
    .unwrap();
  writer.add_projection(&builder.finish().unwrap()).unwrap();
  let snapshot = writer.publish().unwrap();

  assert!(matches!(
    snapshot.read_projection(&LanguageKey::new("json")).unwrap(),
    ProjectionAvailability::Available(_)
  ));
}
