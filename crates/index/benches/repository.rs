use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::Language;
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc, LanguageKey, ParseIdentity,
  PreparedFile, PreparedProjection, PreparedSource, ProjectionBuilder, ProjectionRouteBuilder,
  RepositoryId, SearchExecutor, SearchLimits, SearchRequest, SnapshotId, SnapshotReader,
  SnapshotStore, UpdateBatch, apply_updates, compile_rule, content_hash, discover_files,
};
use ast_grep_language::SupportLang;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

const DEFAULT_PROJECTION_SHARD_FILE_COUNT: usize = 32;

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
      matches!(language, SupportLang::TypeScript | SupportLang::Tsx).then(|| {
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
      source_staging_ms: 0.0,
      projection_staging_ms: 0.0,
      projection_route_merge_ms: 0.0,
      projection_write_ms: 0.0,
      route_staging_ms: 0.0,
      publish_ms: 0.0,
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
    source_staging_ms,
    projection_staging_ms,
    projection_route_merge_ms,
    projection_write_ms,
    route_staging_ms,
    publish_ms,
  } = build;

  let cases = [
    QueryCase::new("kind_identifier", "simple", "rule: { kind: identifier }"),
    QueryCase::new(
      "literal_pattern",
      "simple",
      "rule: { pattern: 'console.log($A)' }",
    ),
    QueryCase::new(
      "variadic_console_pattern",
      "simple",
      "rule: { pattern: 'console.log($A, $$$ARGS)' }",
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
    QueryCase::new(
      "find_import_usage",
      "complex",
      "rule:\n  kind: identifier\n  pattern: $MOD\n  inside:\n    stopBy: end\n    kind: program\n    has:\n      kind: import_statement\n      has:\n        stopBy: end\n        kind: import_specifier\n        pattern: $MOD",
    ),
    QueryCase::tsx(
      "tsx_boolean_jsx",
      "complex",
      "rule:\n  kind: jsx_expression\n  has:\n    pattern: $A && $B\n  not:\n    inside:\n      kind: jsx_attribute",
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
  let repetitions = benchmark_repetitions()?;
  for case in cases {
    if filter
      .as_ref()
      .is_some_and(|selected| !selected.contains(case.name))
    {
      continue;
    }
    let snapshot = reader.snapshot();
    let request = SearchRequest::new(
      &snapshot,
      language_key(case.language),
      FileScope::all(&snapshot),
    )?;
    let executor = SearchExecutor::new(reader.clone(), case.language, identity(case.language));
    queries.push(run_query(
      case,
      &baseline_sources,
      &executor,
      &request,
      repetitions,
    )?);
  }
  if queries.is_empty() {
    return Err("AST_GREP_QUERY_FILTER selected no benchmark queries".into());
  }
  let first_result_ms = max_metric(&queries, "indexed_first_result_ms");
  let first_result_p95_ms = max_metric(&queries, "indexed_first_result_p95_ms");
  let process_open_first_result_ms = max_metric(&queries, "indexed_process_open_first_result_ms");
  let exhaustive_ms = max_metric(&queries, "indexed_exhaustive_ms");
  let exhaustive_p95_ms = max_metric(&queries, "indexed_exhaustive_p95_ms");
  let baseline_ms = max_metric(&queries, "baseline_exhaustive_ms");
  let indexed_matches = queries
    .iter()
    .map(|query| query["matches"].as_u64().expect("query match count"))
    .sum::<u64>();

  let storage = reader.storage_bytes();
  let incremental_update = if env::var_os("AST_GREP_BENCH_UPDATE").is_some() {
    benchmark_one_file_update(&store, &reader, &baseline_sources)?
  } else {
    Value::Null
  };
  let revision = git_revision(&corpus);
  let report = json!({
    "schema_version": 1,
    "parity_passed": 1,
    "bytes_per_source_byte": storage.total_bytes() as f64 / source_bytes.max(1) as f64,
    "cold_build_ms": build_ms,
    "warm_first_result_ms": first_result_ms,
    "warm_first_result_p95_ms": first_result_p95_ms,
    "process_open_first_result_ms": process_open_first_result_ms,
    "indexed_exhaustive_ms": exhaustive_ms,
    "indexed_exhaustive_p95_ms": exhaustive_p95_ms,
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
      "warm_first_result_p95": first_result_p95_ms,
      "process_open_first_result": process_open_first_result_ms,
      "indexed_exhaustive": exhaustive_ms,
      "indexed_exhaustive_p95": exhaustive_p95_ms,
    },
    "build_breakdown_ms": {
      "source_staging": source_staging_ms,
      "projection_staging": projection_staging_ms,
      "projection_route_merge": projection_route_merge_ms,
      "projection_write": projection_write_ms,
      "route_staging": route_staging_ms,
      "publish": publish_ms,
      "parallel_prepare_and_wait": (build_ms - source_staging_ms - projection_staging_ms - route_staging_ms - publish_ms).max(0.0),
    },
    "query": {
      "rule": "suite",
      "matches": indexed_matches,
    },
    "queries": queries,
    "incremental_update": incremental_update,
    "storage_bytes": {
      "source": storage.source_payload_bytes(),
      "canonical_cst": storage.canonical_cst_payload_bytes(),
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

fn benchmark_one_file_update(
  store: &SnapshotStore,
  reader: &SnapshotReader,
  sources: &[(FileOrdinal, SupportLang, String)],
) -> Result<Value, Box<dyn std::error::Error>> {
  let files = reader.files();
  let (file, _, source) = sources
    .iter()
    .find(|(file, language, _)| {
      *language == SupportLang::TypeScript && files[file.get() as usize].documents().len() == 1
    })
    .ok_or("benchmark corpus has no single-document TypeScript file")?;
  let metadata = &files[file.get() as usize];
  let probe = "__ast_grep_incremental_probe";
  let updated_source = format!("{source}\nconst {probe} = 1;\n");
  let parsed = SupportLang::TypeScript.ast_grep(&updated_source);
  let document = IndexedDoc::from_tree(
    parsed.root().get_doc(),
    DocumentOrdinal::new(0),
    identity(SupportLang::TypeScript),
  )?;
  let mut projection = ProjectionBuilder::new(
    reader.snapshot().id(),
    reader.generation(),
    language_key(SupportLang::TypeScript),
  );
  projection.add_file_source(*file, &updated_source);
  projection.add_document(*file, &document)?;
  let prepared = PreparedFile::projection_native(
    metadata.key(),
    metadata.language().clone(),
    content_hash(&updated_source),
    updated_source,
    vec![projection.finish()?],
  );

  let started = Instant::now();
  let updated = apply_updates(
    store,
    reader,
    SnapshotId::new(reader.snapshot().id().get() + 1),
    UpdateBatch::new().upsert(prepared),
  )?;
  let publish_ms = elapsed_ms(started);

  let serializable: SerializableRuleCore = from_str(&format!(
    "rule:\n  all:\n    - kind: identifier\n    - regex: '^{probe}$'"
  ))?;
  let verifier = serializable.get_matcher(DeserializeEnv::new(SupportLang::TypeScript))?;
  let candidate = compile_rule(language_key(SupportLang::TypeScript), &verifier);
  let snapshot = updated.snapshot();
  let request = SearchRequest::new(
    &snapshot,
    language_key(SupportLang::TypeScript),
    FileScope::all(&snapshot),
  )?;
  let executor = SearchExecutor::new(
    updated.clone(),
    SupportLang::TypeScript,
    identity(SupportLang::TypeScript),
  );
  let mut matches = 0u64;
  let report = executor.execute(&candidate, &request, |item| {
    item.expect("incremental benchmark query must be exact");
    matches += 1;
  });
  assert!(report.completion().is_exhaustive());
  assert_eq!(matches, 1, "updated probe match parity");

  let bytes = updated.storage_bytes();
  Ok(json!({
    "file": file.get(),
    "publish_ms": publish_ms,
    "matches": matches,
    "canonical_cst_bytes": bytes.canonical_cst_payload_bytes(),
    "total_persistent_bytes": bytes.total_bytes(),
    "packs": updated.pack_count(),
  }))
}

#[derive(Clone, Copy)]
struct QueryCase {
  name: &'static str,
  complexity: &'static str,
  rule: &'static str,
  language: SupportLang,
}

impl QueryCase {
  const fn new(name: &'static str, complexity: &'static str, rule: &'static str) -> Self {
    Self {
      name,
      complexity,
      rule,
      language: SupportLang::TypeScript,
    }
  }

  const fn tsx(name: &'static str, complexity: &'static str, rule: &'static str) -> Self {
    Self {
      name,
      complexity,
      rule,
      language: SupportLang::Tsx,
    }
  }
}

fn run_query(
  case: QueryCase,
  baseline_sources: &[(FileOrdinal, SupportLang, String)],
  executor: &SearchExecutor<SupportLang>,
  request: &SearchRequest,
  repetitions: usize,
) -> Result<Value, Box<dyn std::error::Error>> {
  let serializable: SerializableRuleCore = from_str(case.rule)?;
  let verifier = serializable.get_matcher(DeserializeEnv::new(case.language))?;
  let candidate = compile_rule(language_key(case.language), &verifier);
  let baseline_started = Instant::now();
  let mut baseline_matches = 0u64;
  let mut baseline_fingerprint = MatchFingerprint::new();
  for (file, language, source) in baseline_sources {
    if *language != case.language {
      continue;
    }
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
  let mut first_result_samples = Vec::with_capacity(5);
  let mut process_open_first_result_ms = 0.0;
  for sample in 0..5 {
    let first_started = Instant::now();
    let mut first_error = None;
    let first = executor.execute(&candidate, &first_request, |item| {
      if let Err(error) = item {
        first_error = Some(error.to_string());
      }
    });
    let elapsed = elapsed_ms(first_started);
    if sample == 0 {
      process_open_first_result_ms = elapsed;
    } else {
      first_result_samples.push(elapsed);
    }
    assert_eq!(
      first.completion().metrics().matches_emitted,
      u64::from(baseline_matches > 0),
      "{} first-result search ended as {:?}: {first_error:?}",
      case.name,
      first.completion().status(),
    );
  }
  let first_result_ms = percentile(&first_result_samples, 0.5);
  let first_result_p95_ms = percentile(&first_result_samples, 0.95);

  let mut indexed_samples = Vec::with_capacity(repetitions);
  let mut indexed_matches = 0u64;
  let mut indexed_fingerprint = MatchFingerprint::new();
  let mut exhaustive = None;
  for _ in 0..repetitions {
    indexed_matches = 0;
    indexed_fingerprint = MatchFingerprint::new();
    let exhaustive_started = Instant::now();
    let report = executor.execute(&candidate, request, |item| {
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
    indexed_samples.push(elapsed_ms(exhaustive_started));
    assert!(
      report.completion().is_exhaustive(),
      "{} ended as {:?}",
      case.name,
      report.completion().status()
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
    exhaustive = Some(report);
  }
  let exhaustive = exhaustive.expect("at least one benchmark repetition");
  let indexed_ms = percentile(&indexed_samples, 0.5);
  let indexed_p95_ms = percentile(&indexed_samples, 0.95);
  Ok(json!({
    "name": case.name,
    "complexity": case.complexity,
    "language": case.language.to_string(),
    "rule": case.rule,
    "matches": indexed_matches,
    "match_fingerprint": indexed_fingerprint.hex(),
    "baseline_exhaustive_ms": baseline_ms,
    "indexed_process_open_first_result_ms": process_open_first_result_ms,
    "indexed_first_result_ms": first_result_ms,
    "indexed_first_result_p95_ms": first_result_p95_ms,
    "indexed_exhaustive_ms": indexed_ms,
    "indexed_exhaustive_p95_ms": indexed_p95_ms,
    "indexed_exhaustive_samples_ms": indexed_samples,
    "indexed_over_baseline": indexed_ms / baseline_ms.max(f64::EPSILON),
    "candidates_examined": exhaustive.completion().metrics().candidates_examined,
    "files_examined": exhaustive.completion().metrics().files_examined,
    "bytes_touched": exhaustive.completion().metrics().bytes_touched,
    "source_bytes_touched": exhaustive.completion().metrics().source_bytes_touched,
    "canonical_cst_bytes_touched": exhaustive.completion().metrics().canonical_cst_bytes_touched,
    "projection_graph_bytes_touched": exhaustive.completion().metrics().projection_graph_bytes_touched,
    "projection_text_bytes_touched": exhaustive.completion().metrics().projection_text_bytes_touched,
    "plan": exhaustive.plan().steps().iter().map(|step| json!({
      "projection": format!("{:?}", step.projection()),
      "estimated_candidates": step.estimated_candidates(),
    })).collect::<Vec<_>>(),
  }))
}

fn benchmark_repetitions() -> Result<usize, Box<dyn std::error::Error>> {
  let repetitions = env::var("AST_GREP_BENCH_REPETITIONS")
    .ok()
    .map_or(Ok(1), |value| value.parse::<usize>())?;
  if repetitions == 0 {
    return Err("AST_GREP_BENCH_REPETITIONS must be positive".into());
  }
  Ok(repetitions)
}

fn percentile(samples: &[f64], quantile: f64) -> f64 {
  let mut samples = samples.to_vec();
  samples.sort_by(f64::total_cmp);
  let index = ((samples.len() - 1) as f64 * quantile).ceil() as usize;
  samples[index]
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
  source_staging_ms: f64,
  projection_staging_ms: f64,
  projection_route_merge_ms: f64,
  projection_write_ms: f64,
  route_staging_ms: f64,
  publish_ms: f64,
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
  let mut document_count = 0u64;
  let mut node_count = 0u64;
  let mut injection_count = 0u64;
  let mut source_staging_ms = 0.0;
  let mut projection_staging_ms = 0.0;
  let mut projection_route_merge_ms = 0.0;
  let mut projection_write_ms = 0.0;
  let mut routes: BTreeMap<LanguageKey, ProjectionRouteBuilder> = BTreeMap::new();
  let shard_file_count = env::var("AST_GREP_BENCH_SHARD_FILES")
    .ok()
    .map(|value| value.parse::<usize>())
    .transpose()?
    .unwrap_or(DEFAULT_PROJECTION_SHARD_FILE_COUNT);
  if shard_file_count == 0 {
    return Err("AST_GREP_BENCH_SHARD_FILES must be positive".into());
  }
  let shard_count = discovered.files().len().div_ceil(shard_file_count);
  let worker_limit = env::var("AST_GREP_BENCH_WORKERS")
    .ok()
    .map(|value| value.parse::<usize>())
    .transpose()?
    .unwrap_or(16);
  if worker_limit == 0 {
    return Err("AST_GREP_BENCH_WORKERS must be positive".into());
  }
  let worker_count = std::thread::available_parallelism()
    .map_or(1, usize::from)
    .min(worker_limit)
    .min(shard_count.max(1));
  let next_shard = AtomicUsize::new(0);
  let (sender, receiver) = mpsc::sync_channel(worker_count * 2);
  std::thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
    for _ in 0..worker_count {
      let sender = sender.clone();
      let next_shard = &next_shard;
      scope.spawn(move || {
        loop {
          let shard = next_shard.fetch_add(1, Ordering::Relaxed);
          if shard >= shard_count {
            break;
          }
          let result = prepare_benchmark_shard(
            discovered,
            shard,
            snapshot_id,
            generation,
            build_projections,
            shard_file_count,
          )
          .map_err(|error| error.to_string());
          if sender.send((shard, result)).is_err() {
            break;
          }
        }
      });
    }
    drop(sender);

    let mut next_to_publish = 0usize;
    let mut pending = BTreeMap::new();
    while let Ok((shard, result)) = receiver.recv() {
      pending.insert(shard, result);
      while let Some(result) = pending.remove(&next_to_publish) {
        let prepared = result.map_err(std::io::Error::other)?;
        document_count += prepared.document_count;
        node_count += prepared.node_count;
        injection_count += prepared.injection_count;
        let source_started = Instant::now();
        for file in prepared.files {
          if build_projections {
            writer.add_prepared_projection_native_file(
              file.ordinal,
              file.key,
              file.language,
              file.content_hash,
              file
                .prepared_source
                .as_ref()
                .expect("projection source was prepared"),
              file
                .documents
                .into_iter()
                .map(|(ordinal, language, _)| (ordinal, language)),
            )?;
          } else {
            writer.add_file_documents(
              file.ordinal,
              file.key,
              file.language,
              file.content_hash,
              file.documents,
            )?;
          }
        }
        source_staging_ms += elapsed_ms(source_started);
        let projection_started = Instant::now();
        for (language, projection, prepared_projection) in prepared.projections {
          let route_merge_started = Instant::now();
          routes
            .entry(language.clone())
            .or_insert_with(|| ProjectionRouteBuilder::new(snapshot_id, generation, language))
            .add_shard(&projection)?;
          projection_route_merge_ms += elapsed_ms(route_merge_started);
          let projection_write_started = Instant::now();
          writer.add_prepared_projection(&prepared_projection)?;
          projection_write_ms += elapsed_ms(projection_write_started);
        }
        projection_staging_ms += elapsed_ms(projection_started);
        next_to_publish += 1;
      }
    }
    if next_to_publish != shard_count {
      return Err("parallel index preparation ended before every shard completed".into());
    }
    Ok(())
  })?;
  let route_started = Instant::now();
  for route in routes.into_values() {
    writer.add_projection_route(&route.finish())?;
  }
  let route_staging_ms = elapsed_ms(route_started);
  let publish_started = Instant::now();
  let reader = writer.publish()?;
  let publish_ms = elapsed_ms(publish_started);
  Ok(BuildOutcome {
    reader,
    elapsed_ms: elapsed_ms(build_started),
    document_count,
    node_count,
    injection_count,
    source_staging_ms,
    projection_staging_ms,
    projection_route_merge_ms,
    projection_write_ms,
    route_staging_ms,
    publish_ms,
  })
}

struct PreparedBenchmarkFile {
  ordinal: FileOrdinal,
  key: FileKey,
  language: LanguageKey,
  content_hash: ast_grep_index::ContentHash,
  prepared_source: Option<PreparedSource>,
  documents: Vec<(DocumentOrdinal, LanguageKey, Vec<u8>)>,
}

struct PreparedBenchmarkShard {
  files: Vec<PreparedBenchmarkFile>,
  projections: Vec<(
    LanguageKey,
    ast_grep_index::ProjectionIndex,
    PreparedProjection,
  )>,
  document_count: u64,
  node_count: u64,
  injection_count: u64,
}

fn prepare_benchmark_shard(
  discovered: &ast_grep_index::DiscoveryReport,
  shard: usize,
  snapshot: SnapshotId,
  generation: u64,
  build_projections: bool,
  shard_file_count: usize,
) -> Result<PreparedBenchmarkShard, Box<dyn std::error::Error>> {
  let start = shard * shard_file_count;
  let end = (start + shard_file_count).min(discovered.files().len());
  let mut files = Vec::with_capacity(end - start);
  let mut projections: BTreeMap<LanguageKey, ProjectionBuilder> = BTreeMap::new();
  let mut document_count = 0u64;
  let mut node_count = 0u64;
  let mut injection_count = 0u64;
  for (offset, file) in discovered.files()[start..end].iter().enumerate() {
    let file_index = start + offset;
    let language = SupportLang::from_path(file.path()).expect("discovery filtered language");
    let source = file.source();
    let primary = language.ast_grep(source);
    let mut roots = vec![primary.clone()];
    let injections = primary.get_injections(|name| name.parse::<SupportLang>().ok());
    injection_count += injections.len() as u64;
    roots.extend(injections);
    let file_ordinal = FileOrdinal::new(file_index as u32);
    let mut documents = Vec::with_capacity(roots.len());
    let mut source_added = BTreeSet::new();
    for (document_index, root) in roots.iter().enumerate() {
      let document_language = *root.lang();
      let document_language_key = language_key(document_language);
      let document = IndexedDoc::from_tree(
        root.root().get_doc(),
        DocumentOrdinal::new(document_index as u32),
        identity(document_language),
      )?;
      document_count += 1;
      node_count += document.node_count() as u64;
      if build_projections {
        let projection = projections
          .entry(document_language_key.clone())
          .or_insert_with(|| {
            ProjectionBuilder::new(snapshot, generation, document_language_key.clone())
          });
        if source_added.insert(document_language_key.clone()) {
          projection.add_file_source(file_ordinal, source);
        }
        projection.add_document(file_ordinal, &document)?;
      }
      documents.push((
        document.document_ordinal(),
        document_language_key,
        if build_projections {
          Vec::new()
        } else {
          document.encode()
        },
      ));
    }
    let prepared_source = build_projections
      .then(|| PreparedSource::new(source))
      .transpose()?;
    files.push(PreparedBenchmarkFile {
      ordinal: file_ordinal,
      key: FileKey::new(path_key(file.path())),
      language: language_key(language),
      content_hash: prepared_source
        .as_ref()
        .map_or_else(|| content_hash(source), PreparedSource::content_hash),
      prepared_source,
      documents,
    });
  }
  let projections = projections
    .into_iter()
    .map(|(language, projection)| {
      let projection = projection.finish()?;
      let prepared = PreparedProjection::new(&projection)?;
      Ok((language, projection, prepared))
    })
    .collect::<Result<Vec<_>, ast_grep_index::StorageError>>()?;
  Ok(PreparedBenchmarkShard {
    files,
    projections,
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
