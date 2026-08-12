use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::Language;
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc, LanguageKey, ParseIdentity,
  ProjectionBuilder, RepositoryId, SearchExecutor, SearchLimits, SearchRequest, SnapshotId,
  SnapshotReader, SnapshotStore, UpdateBatch, apply_updates, compile_rule, content_hash,
  discover_files,
};
use ast_grep_language::SupportLang;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let Some(corpus) = env::var_os("AST_GREP_INDEX_CORPUS").map(PathBuf::from) else {
    eprintln!(
      "repository benchmark skipped; set AST_GREP_INDEX_CORPUS to a pinned VS Code checkout"
    );
    return Ok(());
  };
  let store_directory = tempfile::tempdir()?;
  let store_path = env::var_os("AST_GREP_INDEX_DIR")
    .map(PathBuf::from)
    .unwrap_or_else(|| store_directory.path().to_path_buf());
  let discovery_started = Instant::now();
  let discovered = discover_files(
    &ast_grep_index::DiscoveryOptions::new([corpus.clone()])?,
    |path| SupportLang::from_path(path).is_some(),
  )?;
  let discovery_ms = elapsed_ms(discovery_started);

  let store = SnapshotStore::open(&store_path, RepositoryId::new(1))?;
  let source_bytes: u64 = discovered
    .files()
    .iter()
    .map(|file| file.source().len() as u64)
    .sum();
  let baseline_sources: Vec<_> = discovered
    .files()
    .iter()
    .enumerate()
    .filter_map(|(ordinal, file)| {
      let language = SupportLang::from_path(file.path())?;
      (language == SupportLang::TypeScript).then(|| {
        (
          FileOrdinal::new(ordinal as u32),
          language,
          file.source().to_owned(),
        )
      })
    })
    .collect();
  let reuse = env::var_os("AST_GREP_INDEX_REUSE").is_some();
  let build = if reuse {
    let existing = store.open_latest()?;
    let reader = if env::var_os("AST_GREP_INDEX_CANONICAL_ONLY").is_some() {
      let next_snapshot = SnapshotId::new(existing.snapshot().id().get() + 1);
      apply_updates(&store, &existing, next_snapshot, UpdateBatch::new())?
    } else {
      existing
    };
    BuildOutcome {
      reader,
      elapsed_ms: 0.0,
      document_count: 0,
      node_count: 0,
      injection_count: 0,
    }
  } else {
    build_snapshot(&store, &discovered)?
  };
  let BuildOutcome {
    reader,
    elapsed_ms: build_ms,
    document_count,
    node_count,
    injection_count,
  } = build;

  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    language_key(SupportLang::TypeScript),
    FileScope::all(&snapshot),
  )?;
  let executor = SearchExecutor::new(
    reader.clone(),
    SupportLang::TypeScript,
    identity(SupportLang::TypeScript),
  );
  let cases = [
    QueryCase::new("kind_identifier", "simple", "rule: { kind: identifier }"),
    QueryCase::new(
      "literal_pattern",
      "simple",
      "rule: { pattern: 'console.log($A)' }",
    ),
    QueryCase::new("broad_regex", "simple", "rule: { regex: 'TODO|FIXME' }"),
    QueryCase::new(
      "complex_relation",
      "complex",
      "rule:\n  kind: identifier\n  inside:\n    kind: lexical_declaration\n    stopBy: end",
    ),
    QueryCase::new(
      "constrained_pattern",
      "complex",
      "rule: { pattern: 'const $A = $B' }\nconstraints:\n  A: { regex: '^[A-Za-z_][A-Za-z0-9_]*$' }",
    ),
  ];
  let filter = env::var("AST_GREP_QUERY_FILTER").ok().map(|value| {
    value
      .split(',')
      .map(str::trim)
      .map(str::to_owned)
      .collect::<BTreeSet<_>>()
  });
  let mut queries = Vec::new();
  for case in cases {
    if filter
      .as_ref()
      .is_some_and(|selected| !selected.contains(case.name))
    {
      continue;
    }
    queries.push(run_query(case, &baseline_sources, &executor, &request)?);
  }
  if queries.is_empty() {
    return Err("AST_GREP_QUERY_FILTER selected no benchmark queries".into());
  }
  let first_result_ms = max_metric(&queries, "indexed_first_result_ms");
  let exhaustive_ms = max_metric(&queries, "indexed_exhaustive_ms");
  let baseline_ms = max_metric(&queries, "baseline_exhaustive_ms");
  let indexed_matches = queries
    .iter()
    .map(|query| query["matches"].as_u64().expect("query match count"))
    .sum::<u64>();

  let storage = reader.storage_bytes();
  let revision = git_revision(&corpus);
  let report = json!({
    "schema_version": 1,
    "parity_passed": 1,
    "bytes_per_source_byte": storage.total_bytes() as f64 / source_bytes.max(1) as f64,
    "cold_build_ms": build_ms,
    "warm_first_result_ms": first_result_ms,
    "indexed_exhaustive_ms": exhaustive_ms,
    "corpus": {"path": corpus, "git_revision": revision},
    "counts": {
      "files": discovered.files().len(),
      "source_bytes": source_bytes,
      "documents": document_count,
      "nodes": node_count,
      "injections": injection_count,
    },
    "timings_ms": {
      "discovery": discovery_ms,
      "cold_build_and_publish": build_ms,
      "baseline_exhaustive": baseline_ms,
      "warm_first_result": first_result_ms,
      "indexed_exhaustive": exhaustive_ms,
    },
    "query": {
      "rule": "suite",
      "matches": indexed_matches,
    },
    "queries": queries,
    "storage_bytes": {
      "canonical": storage.canonical_payload_bytes(),
      "projections": storage.projection_payload_bytes(),
      "pack_overhead": storage.pack_overhead_bytes(),
      "manifest": storage.manifest_bytes(),
      "total": storage.total_bytes(),
      "bytes_per_source_byte": storage.total_bytes() as f64 / source_bytes.max(1) as f64,
    }
  });
  println!("{}", serde_json::to_string_pretty(&report)?);
  Ok(())
}

#[derive(Clone, Copy)]
struct QueryCase {
  name: &'static str,
  complexity: &'static str,
  rule: &'static str,
}

impl QueryCase {
  const fn new(name: &'static str, complexity: &'static str, rule: &'static str) -> Self {
    Self {
      name,
      complexity,
      rule,
    }
  }
}

fn run_query(
  case: QueryCase,
  baseline_sources: &[(FileOrdinal, SupportLang, String)],
  executor: &SearchExecutor<SupportLang>,
  request: &SearchRequest,
) -> Result<Value, Box<dyn std::error::Error>> {
  let serializable: SerializableRuleCore = from_str(case.rule)?;
  let verifier = serializable.get_matcher(DeserializeEnv::new(SupportLang::TypeScript))?;
  let candidate = compile_rule(language_key(SupportLang::TypeScript), &verifier);
  let baseline_started = Instant::now();
  let mut baseline_matches = 0u64;
  let mut baseline_fingerprint = MatchFingerprint::new();
  for (file, language, source) in baseline_sources {
    let ast = language.ast_grep(source);
    for matched in ast
      .root()
      .dfs()
      .filter_map(|node| verifier.match_node(node))
    {
      baseline_matches += 1;
      baseline_fingerprint.add(*file, matched.range().start, matched.range().end);
    }
  }
  let baseline_ms = elapsed_ms(baseline_started);

  let first_request = request.clone().with_limits(SearchLimits {
    max_matches: Some(1),
    ..SearchLimits::unlimited()
  });
  let first_started = Instant::now();
  let mut first_error = None;
  let first = executor.execute(&candidate, &first_request, |item| {
    if let Err(error) = item {
      first_error = Some(error.to_string());
    }
  });
  let first_result_ms = elapsed_ms(first_started);
  assert_eq!(
    first.completion().metrics().matches_emitted,
    u64::from(baseline_matches > 0),
    "{} first-result search ended as {:?}: {first_error:?}",
    case.name,
    first.completion().status(),
  );

  let exhaustive_started = Instant::now();
  let mut indexed_matches = 0u64;
  let mut indexed_fingerprint = MatchFingerprint::new();
  let exhaustive = executor.execute(&candidate, request, |item| {
    let matched = item.expect("benchmark query item must be exact");
    indexed_matches += 1;
    let coordinates = matched.coordinates();
    let range = coordinates.byte_range();
    indexed_fingerprint.add(
      coordinates.file_ordinal(),
      range.start() as usize,
      range.end() as usize,
    );
  });
  let indexed_ms = elapsed_ms(exhaustive_started);
  assert!(
    exhaustive.completion().is_exhaustive(),
    "{} ended as {:?}",
    case.name,
    exhaustive.completion().status()
  );
  assert_eq!(
    indexed_matches, baseline_matches,
    "{} count parity",
    case.name
  );
  assert_eq!(
    indexed_fingerprint, baseline_fingerprint,
    "{} match-range parity",
    case.name
  );
  Ok(json!({
    "name": case.name,
    "complexity": case.complexity,
    "rule": case.rule,
    "matches": indexed_matches,
    "match_fingerprint": indexed_fingerprint.hex(),
    "baseline_exhaustive_ms": baseline_ms,
    "indexed_first_result_ms": first_result_ms,
    "indexed_exhaustive_ms": indexed_ms,
    "indexed_over_baseline": indexed_ms / baseline_ms.max(f64::EPSILON),
    "candidates_examined": exhaustive.completion().metrics().candidates_examined,
    "files_examined": exhaustive.completion().metrics().files_examined,
    "bytes_touched": exhaustive.completion().metrics().bytes_touched,
    "plan": exhaustive.plan().steps().iter().map(|step| json!({
      "projection": format!("{:?}", step.projection()),
      "estimated_candidates": step.estimated_candidates(),
    })).collect::<Vec<_>>(),
  }))
}

#[derive(Debug, Eq, PartialEq)]
struct MatchFingerprint(u128);

impl MatchFingerprint {
  const fn new() -> Self {
    Self(0x6c62272e07bb014262b821756295c58d)
  }

  fn add(&mut self, file: FileOrdinal, start: usize, end: usize) {
    for value in [u64::from(file.get()), start as u64, end as u64] {
      for byte in value.to_le_bytes() {
        self.0 ^= u128::from(byte);
        self.0 = self.0.wrapping_mul(0x0000000001000000000000000000013b);
      }
    }
  }

  fn hex(&self) -> String {
    format!("{:032x}", self.0)
  }
}

fn max_metric(queries: &[Value], name: &str) -> f64 {
  queries
    .iter()
    .map(|query| query[name].as_f64().expect("numeric query metric"))
    .fold(0.0, f64::max)
}

struct BuildOutcome {
  reader: SnapshotReader,
  elapsed_ms: f64,
  document_count: u64,
  node_count: u64,
  injection_count: u64,
}

fn build_snapshot(
  store: &SnapshotStore,
  discovered: &ast_grep_index::DiscoveryReport,
) -> Result<BuildOutcome, Box<dyn std::error::Error>> {
  let snapshot_id = SnapshotId::new(1);
  let mut writer = store.begin_snapshot(snapshot_id)?;
  let generation = writer.generation();
  let build_started = Instant::now();
  let build_projections = env::var_os("AST_GREP_INDEX_SKIP_PROJECTIONS").is_none();
  let mut projections: BTreeMap<LanguageKey, ProjectionBuilder> = BTreeMap::new();
  let mut document_count = 0u64;
  let mut node_count = 0u64;
  let mut injection_count = 0u64;
  for (file_index, file) in discovered.files().iter().enumerate() {
    let language = SupportLang::from_path(file.path()).expect("discovery filtered language");
    let source = file.source();
    let primary = language.ast_grep(source);
    let mut roots = vec![primary.clone()];
    let injections = primary.get_injections(|name| name.parse::<SupportLang>().ok());
    injection_count += injections.len() as u64;
    roots.extend(injections);
    let file_ordinal = FileOrdinal::new(file_index as u32);
    let mut indexed = Vec::new();
    let mut source_added = BTreeSet::new();
    for (document_index, root) in roots.iter().enumerate() {
      let document_language = *root.lang();
      let language_key = language_key(document_language);
      let document = IndexedDoc::from_tree(
        root.root().get_doc(),
        DocumentOrdinal::new(document_index as u32),
        identity(document_language),
      )?;
      document_count += 1;
      node_count += document.node_count() as u64;
      if build_projections {
        let projection = projections
          .entry(language_key.clone())
          .or_insert_with(|| ProjectionBuilder::new(snapshot_id, generation, language_key.clone()));
        if source_added.insert(language_key.clone()) {
          projection.add_file_source(file_ordinal, source);
        }
        projection.add_document(file_ordinal, &document)?;
      }
      indexed.push((document.document_ordinal(), language_key, document.encode()));
    }
    writer.add_file_documents(
      file_ordinal,
      FileKey::new(path_key(file.path())),
      language_key(language),
      content_hash(source),
      indexed,
    )?;
  }
  for projection in projections.into_values() {
    writer.add_projection(&projection.finish()?)?;
  }
  let reader = writer.publish()?;
  Ok(BuildOutcome {
    reader,
    elapsed_ms: elapsed_ms(build_started),
    document_count,
    node_count,
    injection_count,
  })
}

fn language_key(language: SupportLang) -> LanguageKey {
  LanguageKey::new(language.to_string())
}

fn identity(language: SupportLang) -> ParseIdentity {
  let language = language.to_string();
  let fingerprint = *content_hash(&language).as_bytes();
  ParseIdentity::new(language, fingerprint, [0; 32], [0; 32])
}

fn path_key(path: &Path) -> u128 {
  path
    .as_os_str()
    .to_string_lossy()
    .bytes()
    .fold(0xcbf29ce484222325u128, |hash, byte| {
      (hash ^ u128::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn elapsed_ms(started: Instant) -> f64 {
  started.elapsed().as_secs_f64() * 1000.0
}

fn git_revision(corpus: &Path) -> Option<String> {
  std::process::Command::new("git")
    .args(["-C", corpus.to_str()?, "rev-parse", "HEAD"])
    .output()
    .ok()
    .filter(|output| output.status.success())
    .and_then(|output| String::from_utf8(output.stdout).ok())
    .map(|revision| revision.trim().to_owned())
}
