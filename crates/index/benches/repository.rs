use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::Language;
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc, LanguageKey, ParseIdentity,
  ProjectionBuilder, RepositoryId, SearchExecutor, SearchLimits, SearchRequest, SnapshotId,
  SnapshotStore, compile_rule, content_hash, discover_files,
};
use ast_grep_language::SupportLang;
use serde_json::json;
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
  let snapshot_id = SnapshotId::new(1);
  let mut writer = store.begin_snapshot(snapshot_id)?;
  let generation = writer.generation();
  let build_started = Instant::now();
  let mut projections: BTreeMap<LanguageKey, ProjectionBuilder> = BTreeMap::new();
  let mut source_bytes = 0u64;
  let mut document_count = 0u64;
  let mut node_count = 0u64;
  let mut injection_count = 0u64;
  let mut baseline_sources = Vec::new();

  for (file_index, file) in discovered.files().iter().enumerate() {
    let language = SupportLang::from_path(file.path()).expect("discovery filtered language");
    let source = file.source();
    source_bytes += source.len() as u64;
    if language == SupportLang::TypeScript {
      baseline_sources.push((language, source.to_owned()));
    }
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
      let projection = projections
        .entry(language_key.clone())
        .or_insert_with(|| ProjectionBuilder::new(snapshot_id, generation, language_key.clone()));
      if source_added.insert(language_key.clone()) {
        projection.add_file_source(file_ordinal, source);
      }
      projection.add_document(file_ordinal, &document)?;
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
  let build_ms = elapsed_ms(build_started);

  let query_language = SupportLang::TypeScript;
  let serializable: SerializableRuleCore = from_str("rule: { kind: identifier }")?;
  let verifier = serializable.get_matcher(DeserializeEnv::new(query_language))?;
  let candidate = compile_rule(language_key(query_language), &verifier);
  let snapshot = reader.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    language_key(query_language),
    FileScope::all(&snapshot),
  )?;
  let executor = SearchExecutor::new(reader.clone(), query_language, identity(query_language));

  let baseline_started = Instant::now();
  let baseline_matches: u64 = baseline_sources
    .iter()
    .map(|(language, source)| {
      language
        .ast_grep(source)
        .root()
        .dfs()
        .filter(|node| verifier.match_node(node.clone()).is_some())
        .count() as u64
    })
    .sum();
  let baseline_ms = elapsed_ms(baseline_started);

  let first_request = request.clone().with_limits(SearchLimits {
    max_matches: Some(1),
    ..SearchLimits::unlimited()
  });
  let first_started = Instant::now();
  let first = executor.execute(&candidate, &first_request, |_| {});
  let first_result_ms = elapsed_ms(first_started);
  assert_eq!(first.completion().metrics().matches_emitted, 1);

  let exhaustive_started = Instant::now();
  let mut indexed_matches = 0u64;
  let exhaustive = executor.execute(&candidate, &request, |item| {
    item.expect("benchmark query item must be exact");
    indexed_matches += 1;
  });
  let exhaustive_ms = elapsed_ms(exhaustive_started);
  assert!(exhaustive.completion().is_exhaustive());
  assert_eq!(indexed_matches, baseline_matches, "indexed/oracle parity");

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
      "rule": "kind: identifier",
      "matches": indexed_matches,
      "candidates_examined": exhaustive.completion().metrics().candidates_examined,
      "files_examined": exhaustive.completion().metrics().files_examined,
      "bytes_touched": exhaustive.completion().metrics().bytes_touched,
    },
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
