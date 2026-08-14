use ast_grep_config::{DeserializeEnv, SerializableGlobalRule, SerializableRuleCore, from_str};
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  CompletionStatus, DocumentOrdinal, FileKey, FileOrdinal, FileScope, FileSet, IndexedDoc,
  LanguageKey, LimitKind, ParseIdentity, ProjectionBuilder, ProjectionRouteBuilder, RepositoryId,
  SearchExecutor, SearchLimits, SearchRequest, SnapshotId, SnapshotStore, compile_rule,
  content_hash,
};
use ast_grep_language::TypeScript;
use std::collections::BTreeSet;

const SOURCES: [&str; 3] = [
  "const foo = 1; const bar = 2;",
  "function foo() { const TODO123 = 3; return TODO123; }",
  "function gated() { direct(); if (flag) { hidden(); } }",
];

fn identity() -> ParseIdentity {
  ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32])
}

fn rule(source: &str) -> ast_grep_config::RuleCore {
  let serializable: SerializableRuleCore = from_str(source).unwrap();
  serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .unwrap()
}

fn rule_with_globals(source: &str, globals: &str) -> ast_grep_config::RuleCore {
  let globals: Vec<SerializableGlobalRule<TypeScript>> = from_str(globals).unwrap();
  let globals = DeserializeEnv::parse_global_utils(globals).unwrap();
  let serializable: SerializableRuleCore = from_str(source).unwrap();
  serializable
    .get_matcher(DeserializeEnv::new(TypeScript).with_globals(&globals))
    .unwrap()
}

fn snapshot(with_projection: bool) -> (tempfile::TempDir, ast_grep_index::SnapshotReader) {
  snapshot_with_projection_shard_size(with_projection.then_some(SOURCES.len()))
}

fn snapshot_with_projection_shard_size(
  shard_size: Option<usize>,
) -> (tempfile::TempDir, ast_grep_index::SnapshotReader) {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let documents: Vec<_> = SOURCES
    .iter()
    .map(|source| {
      let parsed = TypeScript.ast_grep(source);
      IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap()
    })
    .collect();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  for (index, document) in documents.iter().enumerate() {
    if shard_size.is_some() {
      writer
        .add_projection_native_file(
          FileOrdinal::new(index as u32),
          FileKey::new(100 + index as u128),
          LanguageKey::new("typescript"),
          content_hash(document.shared_source().as_str()),
          &document.shared_source(),
          [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
        )
        .unwrap();
    } else {
      writer
        .add_file(
          FileOrdinal::new(index as u32),
          FileKey::new(100 + index as u128),
          LanguageKey::new("typescript"),
          content_hash(document.shared_source().as_str()),
          [(DocumentOrdinal::new(0), document.encode())],
        )
        .unwrap();
    }
  }
  if let Some(shard_size) = shard_size {
    let mut route = ProjectionRouteBuilder::new(
      writer.snapshot_id(),
      writer.generation(),
      LanguageKey::new("typescript"),
    );
    for (shard_index, shard) in documents.chunks(shard_size).enumerate() {
      let first = shard_index * shard_size;
      let mut projection = ProjectionBuilder::new(
        writer.snapshot_id(),
        writer.generation(),
        LanguageKey::new("typescript"),
      );
      for (offset, document) in shard.iter().enumerate() {
        let index = first + offset;
        projection.add_file_source(FileOrdinal::new(index as u32), &document.shared_source());
        projection
          .add_document(FileOrdinal::new(index as u32), document)
          .unwrap();
      }
      let projection = projection.finish().unwrap();
      route.add_shard(&projection).unwrap();
      writer.add_projection(&projection).unwrap();
    }
    writer.add_projection_route(&route.finish()).unwrap();
  }
  let reader = writer.publish().unwrap();
  (directory, reader)
}

#[test]
fn independently_addressed_projection_shards_preserve_exact_results() {
  let verifier = rule("rule: { kind: identifier }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot_with_projection_shard_size(Some(1));
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut matches = Vec::new();

  let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));

  assert!(report.completion().is_exhaustive());
  assert_eq!(indexed_shapes(&matches), oracle(&verifier));
  assert_eq!(report.completion().metrics().documents_examined, 0);
}

#[test]
fn kind_only_queries_do_not_read_text_projection_blocks() {
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();

  let kind_rule = rule("rule: { kind: identifier }");
  let kind_plan = compile_rule(LanguageKey::new("typescript"), &kind_rule);
  let kind_executor = SearchExecutor::new(reader.clone(), TypeScript, identity());
  let kind_report = kind_executor.execute(&kind_plan, &request, |_| {});

  let text_rule = rule("rule: { kind: identifier, regex: 'TODO123' }");
  let text_plan = compile_rule(LanguageKey::new("typescript"), &text_rule);
  let text_executor = SearchExecutor::new(reader, TypeScript, identity());
  let text_report = text_executor.execute(&text_plan, &request, |_| {});

  assert!(kind_report.completion().is_exhaustive());
  assert!(text_report.completion().is_exhaustive());
  assert!(
    kind_report
      .completion()
      .metrics()
      .projection_graph_bytes_touched
      > 0
  );
  assert_eq!(
    kind_report
      .completion()
      .metrics()
      .projection_text_bytes_touched,
    0
  );
  assert!(
    text_report
      .completion()
      .metrics()
      .projection_graph_bytes_touched
      > 0
  );
  assert!(
    text_report
      .completion()
      .metrics()
      .projection_text_bytes_touched
      > 0
  );
}

#[test]
fn same_file_document_shards_keep_injected_identities_distinct() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let source = "const shared = 1;";
  let parsed = TypeScript.ast_grep(source);
  let documents: Vec<_> = [0, 1]
    .into_iter()
    .map(|ordinal| {
      IndexedDoc::from_tree(
        parsed.root().get_doc(),
        DocumentOrdinal::new(ordinal),
        identity(),
      )
      .unwrap()
    })
    .collect();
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
  let mut route = ProjectionRouteBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  for document in &documents {
    let mut projection = ProjectionBuilder::new(
      writer.snapshot_id(),
      writer.generation(),
      LanguageKey::new("typescript"),
    );
    projection.add_file_source(FileOrdinal::new(0), source);
    projection
      .add_document(FileOrdinal::new(0), document)
      .unwrap();
    let projection = projection.finish().unwrap();
    route.add_shard(&projection).unwrap();
    writer.add_projection(&projection).unwrap();
  }
  writer.add_projection_route(&route.finish()).unwrap();
  let reader = writer.publish().unwrap();

  let verifier = rule("rule: { kind: identifier }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut documents_seen = BTreeSet::new();
  let report = executor.execute(&candidate, &request, |item| {
    documents_seen.insert(item.unwrap().coordinates().document_ordinal());
  });

  assert!(report.completion().is_exhaustive());
  assert_eq!(
    documents_seen,
    [DocumentOrdinal::new(0), DocumentOrdinal::new(1)]
      .into_iter()
      .collect()
  );
}

#[test]
fn global_term_router_skips_shards_that_cannot_contain_required_text() {
  let verifier = rule("rule: { regex: 'bar' }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot_with_projection_shard_size(Some(1));
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());

  let report = executor.execute(&candidate, &request, |_| {});

  assert!(report.completion().is_exhaustive());
  assert_eq!(report.completion().metrics().files_examined, 1);
  assert_eq!(
    report.completion().metrics().catalog_documents_consulted,
    1,
    "selective routing must consult metadata only for candidate documents"
  );
  assert_eq!(report.plan().estimated_files(), 1);
  assert!(report.completion().metrics().candidates_examined < 10);
}

#[test]
fn projection_route_rejects_projection_shards_in_a_divergent_order() {
  let directory = tempfile::tempdir().unwrap();
  let store = SnapshotStore::open(directory.path(), RepositoryId::new(7)).unwrap();
  let documents: Vec<_> = SOURCES[..2]
    .iter()
    .map(|source| {
      let parsed = TypeScript.ast_grep(source);
      IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap()
    })
    .collect();
  let mut writer = store.begin_snapshot(SnapshotId::new(1)).unwrap();
  let mut projections = Vec::new();
  for (index, document) in documents.iter().enumerate() {
    writer
      .add_projection_native_file(
        FileOrdinal::new(index as u32),
        FileKey::new(100 + index as u128),
        LanguageKey::new("typescript"),
        content_hash(document.shared_source().as_str()),
        &document.shared_source(),
        [(DocumentOrdinal::new(0), LanguageKey::new("typescript"))],
      )
      .unwrap();
    let mut projection = ProjectionBuilder::new(
      writer.snapshot_id(),
      writer.generation(),
      LanguageKey::new("typescript"),
    );
    projection.add_file_source(FileOrdinal::new(index as u32), &document.shared_source());
    projection
      .add_document(FileOrdinal::new(index as u32), document)
      .unwrap();
    projections.push(projection.finish().unwrap());
  }
  for projection in &projections {
    writer.add_projection(projection).unwrap();
  }
  let mut route = ProjectionRouteBuilder::new(
    writer.snapshot_id(),
    writer.generation(),
    LanguageKey::new("typescript"),
  );
  route.add_shard(&projections[1]).unwrap();
  route.add_shard(&projections[0]).unwrap();

  assert!(matches!(
    writer.add_projection_route(&route.finish()),
    Err(ast_grep_index::StorageError::InvalidManifest(
      "projection route shard order differs from stored projections"
    ))
  ));
}

#[test]
fn global_term_router_preserves_identifier_substring_matches() {
  let verifier = rule("rule: { regex: 'TODO' }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot_with_projection_shard_size(Some(1));
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut matches = Vec::new();

  let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));

  assert!(report.completion().is_exhaustive());
  assert_eq!(indexed_shapes(&matches), oracle(&verifier));
  assert_eq!(report.completion().metrics().files_examined, 1);
}

#[test]
fn exact_kind_stop_barrier_candidates_preserve_query_parity() {
  let verifier = rule(
    "rule:\n  kind: identifier\n  inside:\n    kind: function_declaration\n    stopBy: { kind: if_statement }",
  );
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot_with_projection_shard_size(Some(1));
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut matches = Vec::new();

  let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));

  assert!(report.completion().is_exhaustive());
  assert_eq!(indexed_shapes(&matches), oracle(&verifier));
  assert!(matches.iter().all(|item| {
    let coordinates = item.coordinates();
    let range = coordinates.byte_range();
    let text = &SOURCES[coordinates.file_ordinal().get() as usize]
      [range.start() as usize..range.end() as usize];
    text != "flag" && text != "hidden"
  }));
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Shape {
  file: u32,
  range: (u32, u32),
  captures: Vec<(String, usize, usize)>,
  labels: Vec<(String, usize, usize)>,
  transformed: Vec<(String, String)>,
}

fn oracle(verifier: &ast_grep_config::RuleCore) -> Vec<Shape> {
  let mut shapes = Vec::new();
  for (file, source) in SOURCES.iter().enumerate() {
    let ast = TypeScript.ast_grep(source);
    for matched in ast
      .root()
      .dfs()
      .filter_map(|node| verifier.match_node(node))
    {
      let env = matched.get_env();
      let mut captures = Vec::new();
      let mut transformed = Vec::new();
      let mut seen_single = BTreeSet::new();
      for variable in env.get_matched_variables() {
        match variable {
          MetaVariable::Capture(name, _) if seen_single.insert(name.clone()) => {
            if let Some(node) = env.get_match(&name) {
              captures.push((name.clone(), node.range().start, node.range().end));
            }
            if let Some(value) = env.get_transformed(&name) {
              transformed.push((name, String::from_utf8(value.clone()).unwrap()));
            }
          }
          MetaVariable::MultiCapture(name) if name != "secondary" => {
            for node in env.get_multiple_matches(&name) {
              captures.push((name.clone(), node.range().start, node.range().end));
            }
          }
          _ => {}
        }
      }
      let labels = env
        .get_labels("secondary")
        .into_iter()
        .flatten()
        .map(|node| {
          (
            "secondary".to_string(),
            node.range().start,
            node.range().end,
          )
        })
        .collect();
      captures.sort();
      transformed.sort();
      shapes.push(Shape {
        file: file as u32,
        range: (matched.range().start as u32, matched.range().end as u32),
        captures,
        labels,
        transformed,
      });
    }
  }
  shapes.sort();
  shapes
}

fn indexed_shapes(matches: &[ast_grep_index::MatchRecord]) -> Vec<Shape> {
  let mut shapes: Vec<_> = matches
    .iter()
    .map(|matched| {
      let mut captures: Vec<_> = matched
        .captures()
        .iter()
        .map(|capture| {
          (
            capture.name().to_string(),
            capture.byte_range().start() as usize,
            capture.byte_range().end() as usize,
          )
        })
        .collect();
      let labels = matched
        .labels()
        .iter()
        .map(|label| {
          (
            label.label().to_string(),
            label.byte_range().start() as usize,
            label.byte_range().end() as usize,
          )
        })
        .collect();
      let mut transformed: Vec<_> = matched
        .transformed_values()
        .iter()
        .map(|value| (value.name().to_string(), value.value().to_string()))
        .collect();
      captures.sort();
      transformed.sort();
      Shape {
        file: matched.coordinates().file_ordinal().get(),
        range: (
          matched.coordinates().byte_range().start(),
          matched.coordinates().byte_range().end(),
        ),
        captures,
        labels,
        transformed,
      }
    })
    .collect();
  shapes.sort();
  shapes
}

#[test]
fn projected_and_canonical_fallback_search_return_the_same_exact_results() {
  let verifier = rule("rule: { pattern: 'const $A = $B' }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let mut results = Vec::new();
  let mut metrics = Vec::new();

  for projected in [false, true] {
    let (_directory, reader) = snapshot(projected);
    let snapshot = reader.snapshot();
    let request = SearchRequest::new(
      &snapshot,
      LanguageKey::new("typescript"),
      FileScope::all(&snapshot),
    )
    .unwrap();
    let executor = SearchExecutor::new(reader, TypeScript, identity());
    let mut matches = Vec::new();
    let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));

    assert_eq!(report.completion().status(), &CompletionStatus::Exhaustive);
    assert_eq!(report.completion().metrics().matches_emitted, 3);
    assert!(!report.plan().steps().is_empty());
    metrics.push(report.completion().metrics().clone());
    results.push(matches);
  }
  assert_eq!(results[0], results[1]);
  assert_eq!(results[0][0].captures()[0].name(), "A");
  assert!(metrics[0].canonical_cst_bytes_touched > 0);
  assert_eq!(metrics[0].source_bytes_touched, 0);
  assert_eq!(metrics[1].canonical_cst_bytes_touched, 0);
  assert!(metrics[1].source_bytes_touched > 0);
}

#[test]
fn scope_limits_and_cancellation_never_report_exhaustive_completion() {
  let verifier = rule("rule: { kind: identifier }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap()
  .with_limits(SearchLimits {
    max_matches: Some(1),
    ..SearchLimits::unlimited()
  });
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut count = 0;
  let report = executor.execute(&candidate, &request, |_| count += 1);
  assert_eq!(count, 1);
  assert!(matches!(
    report.completion().status(),
    CompletionStatus::Limited(_)
  ));
  assert!(!report.completion().is_exhaustive());
}

#[test]
fn projected_candidates_preserve_full_rule_core_match_parity() {
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let rules = [
    "rule: { kind: identifier }",
    "rule: { regex: 'foo|inner' }",
    "rule:\n  all:\n    - { kind: identifier }\n    - { regex: 'foo|inner' }",
    "rule:\n  any:\n    - { kind: identifier }\n    - { kind: number }",
    "rule:\n  all:\n    - { kind: identifier }\n    - { not: { regex: '^bar$' } }",
    "rule: { pattern: 'const $A = $B' }\nconstraints:\n  A: { regex: 'foo|inner' }",
    "rule:\n  kind: identifier\n  inside: { kind: function_declaration }",
    "rule:\n  kind: function_declaration\n  has: { regex: inner }",
    "rule:\n  kind: identifier\n  precedes: { kind: number }",
    "rule:\n  kind: number\n  follows: { kind: identifier }",
    "rule: { nthChild: 1 }",
    "rule: { matches: helper }\nutils:\n  helper: { kind: identifier }",
    "rule: { pattern: 'const $A = $B' }\ntransform:\n  NAME: { substring: { source: $A } }",
  ];

  for source in rules {
    let verifier = rule(source);
    let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
    let mut matches = Vec::new();
    let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));
    assert!(report.completion().is_exhaustive(), "rule: {source}");
    assert_eq!(
      indexed_shapes(&matches),
      oracle(&verifier),
      "rule: {source}"
    );
  }
}

#[test]
fn alternative_capture_branches_preserve_tree_sitter_match_parity() {
  let verifier = rule(
    "rule:\n  kind: identifier\n  any:\n    - { pattern: $A }\n    - has:\n        kind: string\n        pattern: $A",
  );
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut matches = Vec::new();

  let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));

  assert!(report.completion().is_exhaustive());
  assert_eq!(indexed_shapes(&matches), oracle(&verifier));
}

#[test]
fn global_utility_relation_uses_verifier_without_exporting_private_labels_or_captures() {
  let verifier = rule_with_globals(
    "rule: { matches: global-relation }",
    "- id: global-relation\n  language: TypeScript\n  rule:\n    kind: identifier\n    inside: { kind: function_declaration }",
  );
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let mut matches = Vec::new();

  let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));

  assert!(report.completion().is_exhaustive());
  assert_eq!(indexed_shapes(&matches), oracle(&verifier));
  assert!(matches.iter().all(|matched| matched.labels().is_empty()));
  assert!(matches.iter().all(|matched| matched.captures().is_empty()));
  assert!(report.completion().metrics().source_bytes_touched > 0);
}

#[test]
fn include_scope_and_pre_cancellation_are_snapshot_bound() {
  let verifier = rule("rule: { kind: identifier }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let included = FileSet::new(&snapshot, [FileOrdinal::new(1)]).unwrap();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::include(included),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader.clone(), TypeScript, identity());
  let mut matches = Vec::new();
  let report = executor.execute(&candidate, &request, |item| matches.push(item.unwrap()));
  assert!(report.completion().is_exhaustive());
  assert!(
    matches
      .iter()
      .all(|matched| matched.coordinates().file_ordinal() == FileOrdinal::new(1))
  );

  let token = ast_grep_index::CancellationToken::new();
  token.cancel();
  let canceled = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap()
  .with_cancellation(token);
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let report = executor.execute(&candidate, &canceled, |_| panic!("must not emit"));
  assert_eq!(report.completion().status(), &CompletionStatus::Canceled);
}

#[test]
fn explain_cardinalities_match_execution_and_order_selective_intersections() {
  let verifier = rule(
    "rule:\n  all:\n    - { kind: identifier }\n    - { pattern: '$A' }\n    - { regex: 'foo|inner' }",
  );
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(reader, TypeScript, identity());
  let report = executor.execute(&candidate, &request, |_| {});
  let estimates: Vec<_> = report
    .plan()
    .steps()
    .iter()
    .map(|step| step.estimated_candidates())
    .collect();
  assert!(estimates.windows(2).all(|pair| pair[0] <= pair[1]));
  assert_eq!(
    report.plan().estimated_candidates(),
    report.completion().metrics().candidates_examined
  );
  assert_eq!(
    report.plan().estimated_files(),
    report.completion().metrics().files_examined
  );
}

#[test]
fn incompatible_parse_identity_emits_an_error_and_failed_completion() {
  let verifier = rule("rule: { kind: identifier }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap();
  let executor = SearchExecutor::new(
    reader,
    TypeScript,
    ParseIdentity::new("typescript", [9; 32], [2; 32], [3; 32]),
  );
  let mut errors = Vec::new();
  let report = executor.execute(&candidate, &request, |item| {
    errors.push(item.unwrap_err().to_string())
  });
  assert_eq!(report.completion().status(), &CompletionStatus::Failed);
  assert_eq!(report.completion().error_count(), 1);
  assert_eq!(errors.len(), 1);
}

#[test]
fn every_work_limit_has_an_explicit_non_exhaustive_terminal_state() {
  let verifier = rule("rule: { kind: identifier }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot(true);
  let snapshot = reader.snapshot();
  let cases = [
    (
      SearchLimits {
        max_files_examined: Some(0),
        ..SearchLimits::unlimited()
      },
      LimitKind::FilesExamined,
    ),
    (
      SearchLimits {
        max_candidates_examined: Some(0),
        ..SearchLimits::unlimited()
      },
      LimitKind::CandidatesExamined,
    ),
    (
      SearchLimits {
        max_bytes_touched: Some(0),
        ..SearchLimits::unlimited()
      },
      LimitKind::BytesTouched,
    ),
  ];
  for (limits, expected) in cases {
    let request = SearchRequest::new(
      &snapshot,
      LanguageKey::new("typescript"),
      FileScope::all(&snapshot),
    )
    .unwrap()
    .with_limits(limits);
    let executor = SearchExecutor::new(reader.clone(), TypeScript, identity());
    let report = executor.execute(&candidate, &request, |_| panic!("must not emit"));
    assert_eq!(
      report.completion().status(),
      &CompletionStatus::Limited(expected)
    );
  }
}

#[test]
fn zero_shard_route_still_enforces_the_bytes_touched_limit() {
  let verifier = rule("rule: { regex: 'not-present-in-any-projection-shard' }");
  let candidate = compile_rule(LanguageKey::new("typescript"), &verifier);
  let (_directory, reader) = snapshot_with_projection_shard_size(Some(1));
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap()
  .with_limits(SearchLimits {
    max_bytes_touched: Some(0),
    ..SearchLimits::unlimited()
  });
  let executor = SearchExecutor::new(reader, TypeScript, identity());

  let report = executor.execute(&candidate, &request, |_| panic!("must not emit"));

  assert_eq!(
    report.completion().status(),
    &CompletionStatus::Limited(LimitKind::BytesTouched)
  );
  assert!(!report.completion().is_exhaustive());
  assert!(report.completion().metrics().bytes_touched > 0);
  assert_eq!(report.plan().estimated_files(), 0);
}
