use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc, LanguageKey, ParseIdentity,
  ProjectionBuilder, RepositoryId, RewritePreflightError, SearchExecutor, SearchRequest,
  SnapshotId, SnapshotStore, compile_rule, content_hash, with_revalidated_match,
};
use ast_grep_language::SupportLang;

fn language_key(language: SupportLang) -> LanguageKey {
  LanguageKey::new(language.to_string())
}

fn identity(language: SupportLang) -> ParseIdentity {
  ParseIdentity::new(language.to_string(), [language as u8; 32], [0; 32], [0; 32])
}

fn rule(language: SupportLang, source: &str) -> ast_grep_config::RuleCore {
  let serializable: SerializableRuleCore = from_str(source).unwrap();
  serializable
    .get_matcher(DeserializeEnv::new(language))
    .unwrap()
}

#[test]
fn injected_language_query_matches_the_current_tree_sitter_oracle() {
  let source = "<script>const embedded = 1;</script>";
  let html = SupportLang::Html;
  let primary = html.ast_grep(source);
  let injections = primary.get_injections(|name| name.parse::<SupportLang>().ok());
  let injected_root = injections
    .iter()
    .find(|root| *root.lang() == SupportLang::JavaScript)
    .unwrap();
  let primary_doc = IndexedDoc::from_tree(
    primary.root().get_doc(),
    DocumentOrdinal::new(0),
    identity(html),
  )
  .unwrap();
  let injected_doc = IndexedDoc::from_tree(
    injected_root.root().get_doc(),
    DocumentOrdinal::new(1),
    identity(SupportLang::JavaScript),
  )
  .unwrap();

  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  writer
    .add_file_documents(
      FileOrdinal::new(0),
      FileKey::new(1),
      language_key(html),
      content_hash(source),
      [
        (
          DocumentOrdinal::new(0),
          language_key(html),
          primary_doc.encode(),
        ),
        (
          DocumentOrdinal::new(1),
          language_key(SupportLang::JavaScript),
          injected_doc.encode(),
        ),
      ],
    )
    .unwrap();
  let mut projection = ProjectionBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    language_key(SupportLang::JavaScript),
  );
  projection.add_file_source(FileOrdinal::new(0), source);
  projection
    .add_document(FileOrdinal::new(0), &injected_doc)
    .unwrap();
  writer
    .add_projection(&projection.finish().unwrap())
    .unwrap();
  let reader = writer.publish().unwrap();

  let verifier = rule(SupportLang::JavaScript, "rule: { kind: identifier }");
  let oracle: Vec<_> = injected_root
    .root()
    .dfs()
    .filter_map(|node| verifier.match_node(node))
    .map(|matched| matched.range())
    .collect();
  let plan = compile_rule(language_key(SupportLang::JavaScript), &verifier);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    language_key(SupportLang::JavaScript),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(
    reader,
    SupportLang::JavaScript,
    identity(SupportLang::JavaScript),
  );
  let mut indexed = Vec::new();
  let report = executor.execute(&plan, &request, |item| {
    let matched = item.unwrap();
    indexed.push(
      matched.coordinates().byte_range().start() as usize
        ..matched.coordinates().byte_range().end() as usize,
    );
    assert_eq!(
      matched.coordinates().document_ordinal(),
      DocumentOrdinal::new(1)
    );
  });
  assert!(report.completion().is_exhaustive());
  assert_eq!(indexed, oracle);
}

#[test]
fn rewrite_preflight_rejects_stale_source_and_supplies_a_fresh_match() {
  let source = "const value = 1;";
  let language = SupportLang::TypeScript;
  let verifier = rule(language, "rule: { pattern: 'const $A = 1' }");
  let parsed = language.ast_grep(source);
  let exact = verifier.find_node(parsed.root()).unwrap();
  let range = exact.range();
  let record = ast_grep_index::MatchRecord::new(ast_grep_index::MatchCoordinates::new(
    SnapshotId::new(1),
    FileOrdinal::new(0),
    FileKey::new(1),
    DocumentOrdinal::new(0),
    ast_grep_index::NodeOrdinal::new(0),
    language_key(language),
    ast_grep_index::ByteRange::new(range.start as u32, range.end as u32).unwrap(),
    content_hash(source),
  ));
  let fresh_text = with_revalidated_match(&record, source, language, &verifier, |matched| {
    matched.text().into_owned()
  })
  .unwrap();
  assert_eq!(fresh_text, source);
  assert_eq!(
    with_revalidated_match(&record, "const value = 2;", language, &verifier, |_| ()),
    Err(RewritePreflightError::StaleContent)
  );
}
