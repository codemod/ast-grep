use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::source::SgNode;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_core::{AstGrep, Doc, Language};
use ast_grep_index::{
  DocumentCoordinate, DocumentOrdinal, FileKey, FileOrdinal, IndexedDoc, LanguageKey,
  NodeCandidates, NodeCoordinate, ParseIdentity, PostingRepresentation, ProjectionAvailability,
  ProjectionBuilder, ProjectionError, ProjectionRouteBuilder, ProjectionRouteIndex, RepositoryId,
  SnapshotId, SnapshotStore, StorageError, StructuralDistance, compile_rule, content_hash,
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
  bad_version[8..10].copy_from_slice(&9u16.to_le_bytes());
  assert_eq!(
    ast_grep_index::ProjectionIndex::decode(&bad_version).unwrap_err(),
    ProjectionError::UnsupportedVersion(9)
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
fn projection_binding_keeps_same_file_document_identities_distinct() {
  let source = "const embedded = 1;";
  let primary = indexed_as(source, 0);
  let injected = indexed_as(source, 1);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(9), 3, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder.add_document(FileOrdinal::new(0), &primary).unwrap();
  builder
    .add_document(FileOrdinal::new(0), &injected)
    .unwrap();

  let projection = builder.finish().unwrap();
  assert_eq!(
    projection.binding().document_coverage(),
    [
      DocumentCoordinate::new(FileOrdinal::new(0), DocumentOrdinal::new(0)),
      DocumentCoordinate::new(FileOrdinal::new(0), DocumentOrdinal::new(1)),
    ]
  );
  assert_eq!(
    ast_grep_index::ProjectionIndex::decode(&projection.encode())
      .unwrap()
      .binding(),
    projection.binding()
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
  assert_eq!(
    y.difference(&x).unwrap().iter().collect::<Vec<_>>(),
    [FileOrdinal::new(1)]
  );
  assert!(x.difference(&y).unwrap().is_empty());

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
fn pattern_syntax_atom_posting_points_to_operator_ancestors() {
  let source = "const yes = a && b; const no = a || b;";
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let binary_kind = TypeScript.kind_to_id("binary_expression");

  let candidates = projection
    .candidate_nodes(&ast_grep_index::NodeCandidates::RequiredSyntaxText(
      "&&".to_owned(),
    ))
    .unwrap();
  let texts: Vec<_> = candidates
    .iter()
    .filter(|coordinate| {
      document
        .node_by_ordinal(coordinate.node())
        .is_some_and(|node| node.kind_id() == binary_kind)
    })
    .map(|coordinate| {
      let node = document.node_by_ordinal(coordinate.node()).unwrap();
      source[node.range()].to_owned()
    })
    .collect();

  assert_eq!(texts, ["a && b"]);
}

#[test]
fn pattern_structure_rejects_terms_in_the_wrong_subtree_shape() {
  let source = r#"
    wrapper(console.log("other"), "[hello]");
    console.log(other("[hello]"));
  "#;
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let serializable: SerializableRuleCore =
    from_str("rule: { pattern: 'console.log(\"[hello]\", $$$ARGS)' }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap();
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  let candidates = projection.candidate_nodes(plan.candidates()).unwrap();
  let exact = AstGrep::doc(document).root().find_all(&verifier).count();

  assert_eq!(exact, 0);
  assert_eq!(candidates.len(), 0);
}

#[test]
fn pattern_structure_candidates_cover_supported_strictness_modes() {
  let cases = [
    (
      "rule: { pattern: 'console.log(\"[hello]\", $$$ARGS)' }",
      r#"console.log("[hello]", value); console.log("other");"#,
    ),
    (
      "rule:\n  pattern:\n    context: 'a + b'\n    selector: binary_expression\n    strictness: cst",
      "a + b; a - b;",
    ),
    (
      "rule:\n  pattern:\n    context: 'a === b'\n    selector: binary_expression\n    strictness: ast",
      "a == b; a === b;",
    ),
  ];

  for (rule, source) in cases {
    let document = indexed(source);
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    builder.add_file_source(FileOrdinal::new(0), source);
    builder
      .add_document(FileOrdinal::new(0), &document)
      .unwrap();
    let projection = builder.finish().unwrap();
    let serializable: SerializableRuleCore = from_str(rule).unwrap();
    let verifier = serializable
      .get_matcher(DeserializeEnv::new(TypeScript))
      .unwrap();
    let plan = compile_rule(LanguageKey::new("typescript"), &verifier);
    let candidate_ranges: std::collections::BTreeSet<_> = projection
      .candidate_nodes(plan.candidates())
      .unwrap()
      .iter()
      .map(|coordinate| {
        let range = document.node_by_ordinal(coordinate.node()).unwrap().range();
        (range.start, range.end)
      })
      .collect();
    let exact_ranges = AstGrep::doc(document)
      .root()
      .find_all(&verifier)
      .map(|matched| {
        let range = matched.get_node().range();
        (range.start, range.end)
      })
      .collect::<Vec<_>>();

    assert!(!exact_ranges.is_empty(), "case must exercise a real match");
    assert!(
      exact_ranges
        .iter()
        .all(|range| candidate_ranges.contains(range)),
      "candidate plan dropped an exact match for {rule}"
    );
  }
}

#[test]
fn token_gram_bloom_rejects_shards_without_the_required_token() {
  let snapshot = SnapshotId::new(1);
  let language = LanguageKey::new("typescript");
  let sources = [
    "import openai from 'openai';",
    "import other from 'pkg'; const unrelated = 1;",
  ];
  let mut shards = Vec::new();
  for (file, source) in sources.iter().enumerate() {
    let document = indexed(source);
    let mut builder = ProjectionBuilder::new(snapshot, 1, language.clone());
    let file = FileOrdinal::new(file as u32);
    builder.add_file_source(file, source);
    builder.add_document(file, &document).unwrap();
    shards.push(builder.finish().unwrap());
  }
  let mut builder = ProjectionRouteBuilder::new(snapshot, 1, language);
  for shard in &shards {
    builder.add_shard(shard).unwrap();
  }
  let route = builder.finish();
  let route = ProjectionRouteIndex::decode(&route.encode()).unwrap();
  let import_kind = TypeScript
    .get_ts_language()
    .id_for_node_kind("import_statement", true);
  let candidates = NodeCandidates::Intersect(vec![
    NodeCandidates::Kind(import_kind),
    NodeCandidates::RequiredSyntaxText("openai".to_owned()),
  ]);

  assert_eq!(route.candidate_shards(&candidates), [0]);
}

#[test]
fn pattern_path_bloom_rejects_shards_with_terms_in_the_wrong_structure() {
  let snapshot = SnapshotId::new(1);
  let language = LanguageKey::new("typescript");
  let sources = [
    r#"console.log("other"); const message = "[hello]";"#,
    r#"console.log("[hello]", value);"#,
  ];
  let mut shards = Vec::new();
  for (file, source) in sources.iter().enumerate() {
    let document = indexed(source);
    let mut builder = ProjectionBuilder::new(snapshot, 1, language.clone());
    let file = FileOrdinal::new(file as u32);
    builder.add_file_source(file, source);
    builder.add_document(file, &document).unwrap();
    shards.push(builder.finish().unwrap());
  }
  let mut route_builder = ProjectionRouteBuilder::new(snapshot, 1, language.clone());
  for shard in &shards {
    route_builder.add_shard(shard).unwrap();
  }
  let route = ProjectionRouteIndex::decode(&route_builder.finish().encode()).unwrap();
  let serializable: SerializableRuleCore =
    from_str("rule: { pattern: 'console.log(\"[hello]\", $$$ARGS)' }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap();
  let plan = compile_rule(language, &verifier);

  assert_eq!(
    AstGrep::doc(indexed(sources[1]))
      .root()
      .find_all(&verifier)
      .count(),
    1
  );
  assert_eq!(route.candidate_shards(plan.candidates()), [1]);
}

#[test]
fn captured_regex_literals_narrow_method_candidates_without_dropping_matches() {
  let source = "class Hi { ngOnInit() {} ngOnDestroy() {} other() {} }";
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let serializable: SerializableRuleCore = from_str(
    "rule:\n  pattern:\n    context: 'class Hi { $METHOD() { $$$_ } }'\n    selector: method_definition\nconstraints:\n  METHOD:\n    regex: ngOnInit|ngOnDestroy",
  )
  .unwrap();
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
  let exact = ast
    .root()
    .find_all(&verifier)
    .map(|matched| {
      NodeCoordinate::new(
        FileOrdinal::new(0),
        DocumentOrdinal::new(0),
        ordinal_by_node_id[&matched.get_node().node_id()],
      )
    })
    .collect::<Vec<_>>();

  assert_eq!(exact.len(), 2);
  assert_eq!(candidates.len(), 2);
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
fn structural_expansions_stop_at_exact_kind_barriers() {
  let source = "function outer() { direct(); if (gate) { hidden(); } after(); }";
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let language = TypeScript.get_ts_language();
  let function_kind = language.id_for_node_kind("function_declaration", true);
  let if_kind = language.id_for_node_kind("if_statement", true);
  let expression_kind = language.id_for_node_kind("expression_statement", true);
  let coordinate = |text: &str, kind: u16| {
    let node = document
      .root_node()
      .dfs()
      .find(|node| node.kind_id() == kind && &source[node.range()] == text)
      .unwrap();
    NodeCoordinate::new(FileOrdinal::new(0), DocumentOrdinal::new(0), node.ordinal())
  };
  let function = projection.kind_nodes(function_kind).iter().next().unwrap();
  let barrier = projection.kind_nodes(if_kind).iter().next().unwrap();
  let direct = coordinate("direct();", expression_kind);
  let after = coordinate("after();", expression_kind);
  let hidden = document
    .root_node()
    .dfs()
    .find(|node| &source[node.range()] == "hidden()")
    .map(|node| NodeCoordinate::new(FileOrdinal::new(0), DocumentOrdinal::new(0), node.ordinal()))
    .unwrap();

  let descendants = projection
    .descendants(
      &projection.node_posting([function]).unwrap(),
      StructuralDistance::UntilKind(if_kind),
    )
    .unwrap();
  assert!(descendants.iter().any(|coordinate| coordinate == direct));
  assert!(descendants.iter().any(|coordinate| coordinate == barrier));
  assert!(descendants.iter().any(|coordinate| coordinate == after));
  assert!(!descendants.iter().any(|coordinate| coordinate == hidden));

  let ancestors = projection
    .ancestors(
      &projection.node_posting([hidden]).unwrap(),
      StructuralDistance::UntilKind(if_kind),
    )
    .unwrap();
  assert!(ancestors.iter().any(|coordinate| coordinate == barrier));
  assert!(!ancestors.iter().any(|coordinate| coordinate == function));

  let following = projection
    .following_siblings(
      &projection.node_posting([direct]).unwrap(),
      StructuralDistance::UntilKind(if_kind),
    )
    .unwrap();
  assert!(following.iter().any(|coordinate| coordinate == barrier));
  assert!(!following.iter().any(|coordinate| coordinate == after));

  let preceding = projection
    .preceding_siblings(
      &projection.node_posting([after]).unwrap(),
      StructuralDistance::UntilKind(if_kind),
    )
    .unwrap();
  assert!(preceding.iter().any(|coordinate| coordinate == barrier));
  assert!(!preceding.iter().any(|coordinate| coordinate == direct));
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
  assert!(
    neighbor
      .iter()
      .any(|coordinate| coordinate == previous_coordinate)
  );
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
      content_hash(document.shared_source().as_str()),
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
  let partial = partial.finish().unwrap();
  writer.add_projection(&partial).unwrap();
  assert!(matches!(
    writer.add_projection(&partial),
    Err(StorageError::InvalidManifest(
      "overlapping language projection shard documents"
    ))
  ));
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
fn complete_projection_read_rejects_same_file_document_omission() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const first = 1; const second = 2;";
  let primary = indexed_as(source, 0);
  let injected = indexed_as(source, 1);
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_file_documents(
      FileOrdinal::new(0),
      FileKey::new(100),
      LanguageKey::new("typescript"),
      content_hash(source),
      [
        (
          DocumentOrdinal::new(0),
          LanguageKey::new("typescript"),
          primary.encode(),
        ),
        (
          DocumentOrdinal::new(1),
          LanguageKey::new("typescript"),
          injected.encode(),
        ),
      ],
    )
    .unwrap();

  let mut partial = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  partial.add_file_source(FileOrdinal::new(0), source);
  partial.add_document(FileOrdinal::new(0), &primary).unwrap();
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
      content_hash(source),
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

#[test]
fn same_text_join_keeps_unindexed_short_capture_text() {
  let source = "import { a, foo } from 'pkg'; a(); foo(); bar();";
  let document = indexed(source);
  let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
  builder.add_file_source(FileOrdinal::new(0), source);
  builder
    .add_document(FileOrdinal::new(0), &document)
    .unwrap();
  let projection = builder.finish().unwrap();
  let identifier = TypeScript.kind_to_id("identifier");
  let import_specifier = TypeScript.kind_to_id("import_specifier");

  let joined = projection.same_text_nodes(identifier, import_specifier);
  let texts: Vec<_> = joined
    .iter()
    .map(|coordinate| {
      let node = document.node_by_ordinal(coordinate.node()).unwrap();
      source[node.range()].to_owned()
    })
    .collect();

  assert!(texts.iter().any(|text| text == "a"));
  assert!(texts.iter().any(|text| text == "foo"));
  assert!(texts.iter().all(|text| text == "a" || text == "foo"));
}
