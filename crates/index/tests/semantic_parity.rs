use ast_grep_core::matcher::{KindMatcher, MatcherExt};
use ast_grep_core::source::{Doc, Edit};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_core::{AstGrep, Node};
use ast_grep_index::{
  DocumentBuilder, DocumentFormatError, DocumentOrdinal, IMMUTABLE_EDIT_ERROR, IndexedDoc,
  ParseIdentity,
};
use ast_grep_language::{Language, TypeScript};

fn identity() -> ParseIdentity {
  ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32])
}

fn round_trip(source: &str) -> IndexedDoc<TypeScript> {
  let parsed = TypeScript.ast_grep(source);
  let indexed =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(3), identity()).unwrap();
  IndexedDoc::open(&indexed.encode(), TypeScript, &identity()).unwrap()
}

#[derive(Debug, Eq, PartialEq)]
struct ObservedNode {
  kind: String,
  kind_id: u16,
  text: String,
  range: std::ops::Range<usize>,
  start_byte_point: (usize, usize),
  end_byte_point: (usize, usize),
  start_character_column: usize,
  end_character_column: usize,
  named: bool,
  named_leaf: bool,
  missing: bool,
  error: bool,
  extra: bool,
  parent: Option<usize>,
  children: Vec<usize>,
  previous: Option<usize>,
  next: Option<usize>,
  previous_all: Vec<usize>,
  next_all: Vec<usize>,
}

fn observe<D: Doc>(root: Node<'_, D>) -> Vec<ObservedNode> {
  let nodes: Vec<_> = root.dfs().collect();
  nodes
    .iter()
    .map(|node| {
      let ordinal = |candidate: Node<'_, D>| {
        nodes
          .iter()
          .position(|node| node.node_id() == candidate.node_id())
          .unwrap()
      };
      ObservedNode {
        kind: node.kind().into_owned(),
        kind_id: node.kind_id(),
        text: node.text().into_owned(),
        range: node.range(),
        start_byte_point: node.start_pos().byte_point(),
        end_byte_point: node.end_pos().byte_point(),
        start_character_column: node.start_pos().column(node),
        end_character_column: node.end_pos().column(node),
        named: node.is_named(),
        named_leaf: node.is_named_leaf(),
        missing: node.is_missing(),
        error: node.is_error(),
        extra: node.is_extra(),
        parent: node.parent().map(ordinal),
        children: node.children().map(ordinal).collect(),
        previous: node.prev().map(ordinal),
        next: node.next().map(ordinal),
        previous_all: node.prev_all().map(ordinal).collect(),
        next_all: node.next_all().map(ordinal).collect(),
      }
    })
    .collect()
}

#[test]
fn reopened_document_has_tree_sitter_semantic_parity() {
  let source = "// café ☕\nclass Café { value = 1; method(x: string) { return x } }";
  let parsed = TypeScript.ast_grep(source);
  let reopened = round_trip(source);
  let reopened_root = AstGrep::doc(reopened);

  assert_eq!(observe(parsed.root()), observe(reopened_root.root()));
  assert!(observe(parsed.root()).iter().any(|node| !node.named));
  assert!(observe(parsed.root()).iter().any(|node| node.extra));
}

#[test]
fn reopened_document_preserves_fields_and_node_identity() {
  let reopened = AstGrep::doc(round_trip("class Café { value = 1 }"));
  let class = KindMatcher::new("class_declaration", TypeScript)
    .find_node(reopened.root())
    .unwrap()
    .get_node()
    .clone();
  let name = class.field("name").unwrap();

  assert_eq!(name.text(), "Café");
  assert_eq!(class.field_children("name").count(), 1);
  assert_eq!(
    class
      .child_by_field_id(TypeScript.field_to_id("name").unwrap())
      .unwrap()
      .node_id(),
    name.node_id()
  );
  assert!(class.field("does_not_exist").is_none());
  assert_eq!(
    class
      .child(
        class
          .children()
          .position(|node| node.node_id() == name.node_id())
          .unwrap()
      )
      .unwrap()
      .node_id(),
    name.node_id()
  );
}

#[test]
fn reopened_document_runs_existing_kind_matcher() {
  let source = "class Café { value = 1 }";
  let parsed = TypeScript.ast_grep(source);
  let expected = KindMatcher::new("class_declaration", TypeScript)
    .find_node(parsed.root())
    .unwrap()
    .get_node()
    .range();
  let reopened = AstGrep::doc(round_trip(source));
  let actual = KindMatcher::new("class_declaration", TypeScript)
    .find_node(reopened.root())
    .unwrap();

  assert_eq!(actual.get_node().range(), expected);
  assert_eq!(actual.get_node().text(), source);
}

#[test]
fn reopened_document_runs_existing_structural_pattern_matcher() {
  let source = "const value = call(42);";
  let parsed = TypeScript.ast_grep(source);
  let expected = parsed
    .root()
    .find("const $NAME = call($ARG)")
    .unwrap()
    .get_node()
    .range();
  let reopened = AstGrep::doc(round_trip(source));
  let actual = reopened.root().find("const $NAME = call($ARG)").unwrap();

  assert_eq!(actual.get_node().range(), expected);
  assert_eq!(actual.get_node().text(), source);
}

#[test]
fn reopened_document_preserves_error_and_missing_nodes() {
  let sources = ["const value = ;", "class {}", "function broken(value {}"];
  let mut saw_error = false;
  let mut saw_missing = false;
  for source in sources {
    let parsed = TypeScript.ast_grep(source);
    let expected = observe(parsed.root());
    saw_error |= expected.iter().any(|node| node.error);
    saw_missing |= expected.iter().any(|node| node.missing);

    let reopened = AstGrep::doc(round_trip(source));
    assert_eq!(observe(reopened.root()), expected);
  }
  assert!(saw_error, "fixtures must contain an ERROR node");
  assert!(saw_missing, "fixtures must contain a missing node");
}

#[test]
fn round_trip_keeps_source_document_coordinates_and_shared_ownership() {
  let source = "const π = '🦀';\n";
  let document = round_trip(source);
  let shared = document.shared_source();

  assert_eq!(document.get_source(), source);
  assert_eq!(document.document_ordinal(), DocumentOrdinal::new(3));
  assert_eq!(document.parse_identity(), &identity());
  assert_eq!(shared.as_str(), source);
  assert!(std::sync::Arc::ptr_eq(&shared, &document.shared_source()));
}

#[test]
fn primary_and_injected_documents_can_share_one_source_allocation() {
  let parsed = TypeScript.ast_grep("const value = 1;");
  let source = std::sync::Arc::new(parsed.source().to_owned());
  let primary = DocumentBuilder::new(&identity(), DocumentOrdinal::new(0))
    .build_with_shared_source(parsed.root().get_doc(), source.clone())
    .unwrap();
  let injected = DocumentBuilder::new(&identity(), DocumentOrdinal::new(1))
    .build_with_shared_source(parsed.root().get_doc(), source.clone())
    .unwrap();

  assert!(std::sync::Arc::ptr_eq(
    &primary.shared_source(),
    &injected.shared_source()
  ));
  let different = std::sync::Arc::new("different".to_owned());
  assert_eq!(
    DocumentBuilder::new(&identity(), DocumentOrdinal::new(2))
      .build_with_shared_source(parsed.root().get_doc(), different)
      .unwrap_err(),
    DocumentFormatError::InvalidData("shared source differs from parsed source")
  );
}

#[test]
fn indexed_document_rejects_edits_deterministically() {
  let mut document = round_trip("let value = 1;");
  let error = document
    .do_edit(&Edit {
      position: 0,
      deleted_length: 0,
      inserted_text: b"//".to_vec(),
    })
    .unwrap_err();

  assert_eq!(error, IMMUTABLE_EDIT_ERROR);
  assert_eq!(document.get_source(), "let value = 1;");
}
