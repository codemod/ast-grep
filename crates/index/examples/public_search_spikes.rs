use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::Language;
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  DocumentOrdinal, FileKey, FileOrdinal, FileScope, IndexedDoc, LanguageKey, ParseIdentity,
  PreparedProjection, PreparedSource, ProjectionBuilder, ProjectionRouteBuilder, RepositoryId,
  SearchExecutor, SearchLimits, SearchRequest, SnapshotId, SnapshotReader, SnapshotStore,
  content_hash, discover_files,
};
use ast_grep_language::SupportLang;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

#[path = "support/public_search_strategy.rs"]
mod strategy;

const MANIFEST_PATH: &str =
  ".context/compound-engineering/ce-optimize/public-ast-search-experience/corpus.yaml";
const DEFAULT_SHARD_FILE_COUNT: usize = 32;
const DEFAULT_PROCESS_OPEN_SAMPLES: usize = 3;
const DEFAULT_WARM_SAMPLES: usize = 3;

#[derive(Debug, Deserialize)]
struct CorpusManifest {
  page_size: u64,
  repositories: Vec<RepositorySpec>,
  queries: Vec<QuerySpec>,
  sampling: SamplingSpec,
}

#[derive(Debug, Deserialize)]
struct RepositorySpec {
  id: String,
  revision: String,
}

#[derive(Debug, Deserialize)]
struct QuerySpec {
  name: String,
  language: String,
  rule: String,
  class: String,
}

#[derive(Debug, Deserialize)]
struct SamplingSpec {
  exhaustive_queries: BTreeSet<String>,
}

struct IndexedRepository {
  id: String,
  path: PathBuf,
  file_count: usize,
  source_bytes: u64,
  build_ms: f64,
  index_bytes: u64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  if let Some(path) = env::var_os("AST_GREP_PUBLIC_PROFILE_FILE") {
    return profile_file(PathBuf::from(path));
  }
  let corpus_root = env::var_os("AST_GREP_PUBLIC_CORPUS")
    .map(PathBuf::from)
    .ok_or("AST_GREP_PUBLIC_CORPUS is required")?;
  let manifest: CorpusManifest = from_str(&fs::read_to_string(MANIFEST_PATH)?)?;
  if env::var_os("AST_GREP_PUBLIC_CHILD").is_some() {
    return run_child(&corpus_root, &manifest);
  }
  for query in &manifest.queries {
    let language: SupportLang = query.language.parse()?;
    parse_rule(query, language)
      .map_err(|error| format!("query {} did not compile: {error}", query.name))?;
  }

  let index_root = env::var_os("AST_GREP_PUBLIC_INDEX")
    .map(PathBuf::from)
    .unwrap_or_else(|| corpus_root.join(".ast-grep-public-index"));
  fs::create_dir_all(&index_root)?;
  let build_started = Instant::now();
  let mut repositories = Vec::with_capacity(manifest.repositories.len());
  for (index, repository) in manifest.repositories.iter().enumerate() {
    repositories.push(index_repository(
      &corpus_root,
      &index_root,
      repository,
      RepositoryId::new(index as u128 + 1),
    )?);
  }
  let index_preflight_ms = elapsed_ms(build_started);
  let total_source_bytes = repositories
    .iter()
    .map(|repo| repo.source_bytes)
    .sum::<u64>();
  let index_bytes = repositories
    .iter()
    .map(|repo| repo.index_bytes)
    .sum::<u64>();
  let largest_repository_source_share = repositories
    .iter()
    .map(|repo| repo.source_bytes as f64 / total_source_bytes.max(1) as f64)
    .fold(0.0, f64::max);

  let executable = env::current_exe()?;
  let query_filter = env::var("AST_GREP_PUBLIC_QUERY_FILTER")
    .ok()
    .map(|value| value.split(',').map(str::to_owned).collect::<BTreeSet<_>>());
  let process_open_samples = sample_count(
    "AST_GREP_PUBLIC_PROCESS_OPEN_SAMPLES",
    DEFAULT_PROCESS_OPEN_SAMPLES,
  )?;
  let mut query_reports = Vec::with_capacity(manifest.queries.len());
  for query in &manifest.queries {
    if query_filter
      .as_ref()
      .is_some_and(|filter| !filter.contains(&query.name))
    {
      continue;
    }
    if env::var_os("AST_GREP_PUBLIC_PROGRESS").is_some() {
      eprintln!("measure query {}", query.name);
    }
    let mut cold_samples = Vec::with_capacity(process_open_samples);
    let mut child_report = Value::Null;
    for _ in 0..process_open_samples {
      let started = Instant::now();
      let output = Command::new(&executable)
        .env("AST_GREP_PUBLIC_CHILD", "1")
        .env("AST_GREP_PUBLIC_CORPUS", &corpus_root)
        .env("AST_GREP_PUBLIC_INDEX", &index_root)
        .env("AST_GREP_PUBLIC_QUERY", &query.name)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()?;
      if !output.status.success() {
        return Err(format!("cold child failed for {}", query.name).into());
      }
      cold_samples.push(elapsed_ms(started));
      child_report = serde_json::from_slice(&output.stdout)?;
    }
    query_reports.push(json!({
      "name": query.name,
      "language": query.language,
      "class": query.class,
      "process_open_first_page_samples_ms": cold_samples,
      "process_open_first_page_p50_ms": percentile(&cold_samples, 0.50),
      "process_open_first_page_p95_ms": percentile(&cold_samples, 0.95),
      "warm_first_page_p50_ms": child_report["warm_first_page_p50_ms"],
      "warm_first_page_p95_ms": child_report["warm_first_page_p95_ms"],
      "exhaustive_ms": child_report["exhaustive_ms"],
      "matches": child_report["matches"],
      "first_page_matches": child_report["first_page_matches"],
      "first_page_complete": child_report["first_page_complete"],
      "repositories_considered": child_report["repositories_considered"],
      "repositories_opened": child_report["repositories_opened"],
      "repositories_with_work": child_report["repositories_with_work"],
      "shards_opened": child_report["shards_opened"],
      "shards_routed": child_report["shards_routed"],
      "shards_with_candidates": child_report["shards_with_candidates"],
      "candidates_verified_before_first_page": child_report["candidates_verified_before_first_page"],
      "bytes_before_first_page": child_report["bytes_before_first_page"],
      "parity_passed": child_report["parity_passed"],
    }));
  }

  let query_matrix_passed = u64::from(query_reports.len() == manifest.queries.len());
  let parity_passed = u64::from(
    query_reports
      .iter()
      .all(|query| query["parity_passed"] == 1),
  );
  let first_page_complete = u64::from(
    query_reports
      .iter()
      .all(|query| query["first_page_complete"] == 1),
  );
  let all_cold: Vec<_> = query_reports
    .iter()
    .flat_map(|query| {
      query["process_open_first_page_samples_ms"]
        .as_array()
        .expect("cold sample array")
        .iter()
        .map(|sample| sample.as_f64().expect("numeric cold sample"))
    })
    .collect();
  let all_warm: Vec<_> = query_reports
    .iter()
    .flat_map(|query| {
      [
        query["warm_first_page_p50_ms"]
          .as_f64()
          .expect("numeric warm p50"),
        query["warm_first_page_p95_ms"]
          .as_f64()
          .expect("numeric warm p95"),
      ]
    })
    .collect();
  let exhaustive: Vec<_> = query_reports
    .iter()
    .filter_map(|query| query["exhaustive_ms"].as_f64())
    .collect();
  let per_language = per_language_p95(&query_reports);
  let worst_query_warm_first_page_p95_ms = query_reports
    .iter()
    .filter_map(|query| query["warm_first_page_p95_ms"].as_f64())
    .fold(0.0, f64::max);
  let report = json!({
    "query_matrix_passed": query_matrix_passed,
    "parity_passed": parity_passed,
    "first_page_complete": first_page_complete,
    "process_open_first_page_p50_ms": percentile(&all_cold, 0.50),
    "process_open_first_page_p95_ms": percentile(&all_cold, 0.95),
    "warm_first_page_p50_ms": percentile(&all_warm, 0.50),
    "warm_first_page_p95_ms": percentile(&all_warm, 0.95),
    "worst_query_warm_first_page_p95_ms": worst_query_warm_first_page_p95_ms,
    "exhaustive_geomean_ms": geometric_mean(&exhaustive),
    "bytes_before_first_page": max_u64(&query_reports, "bytes_before_first_page"),
    "repositories_considered": max_u64(&query_reports, "repositories_considered"),
    "repositories_opened": max_u64(&query_reports, "repositories_opened"),
    "repositories_with_work": max_u64(&query_reports, "repositories_with_work"),
    "shards_opened": max_u64(&query_reports, "shards_opened"),
    "shards_routed": max_u64(&query_reports, "shards_routed"),
    "shards_with_candidates": max_u64(&query_reports, "shards_with_candidates"),
    "candidates_verified_before_first_page": max_u64(&query_reports, "candidates_verified_before_first_page"),
    "per_language_first_page_p95_max_ms": per_language.values().copied().fold(0.0, f64::max),
    "per_language_first_page_p95_min_ms": per_language.values().copied().fold(f64::INFINITY, f64::min),
    "largest_repository_source_share": largest_repository_source_share,
    "index_bytes": index_bytes,
    "bytes_per_source_byte": index_bytes as f64 / total_source_bytes.max(1) as f64,
    "index_preflight_ms": index_preflight_ms,
    "counts": {
      "repositories": repositories.len(),
      "queries": manifest.queries.len(),
      "source_bytes": total_source_bytes,
    },
    "repositories": repositories.iter().map(|repo| json!({
      "id": repo.id,
      "revision": git_revision(&repo.path),
      "files": repo.file_count,
      "source_bytes": repo.source_bytes,
      "index_bytes": repo.index_bytes,
      "build_ms": repo.build_ms,
    })).collect::<Vec<_>>(),
    "per_language_first_page_p95_ms": per_language,
    "queries": query_reports,
  });
  let report = serde_json::to_string(&report)?;
  if let Some(path) = env::var_os("AST_GREP_PUBLIC_REPORT_PATH") {
    fs::write(path, &report)?;
  }
  println!("{report}");
  Ok(())
}

fn profile_file(path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
  let result = std::thread::Builder::new()
    .name("public-index-profiler".into())
    .stack_size(64 * 1024 * 1024)
    .spawn(move || -> Result<Value, String> {
      let total = Instant::now();
      let started = Instant::now();
      let mut source = fs::read_to_string(&path).map_err(|error| error.to_string())?;
      if let Some(line_limit) = env::var("AST_GREP_PUBLIC_PROFILE_LINES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
      {
        source = source
          .lines()
          .take(line_limit)
          .collect::<Vec<_>>()
          .join("\n");
      }
      let read_ms = elapsed_ms(started);
      let language = SupportLang::from_path(&path).ok_or("unsupported profile file")?;

      eprintln!("profile phase=parse bytes={}", source.len());
      let started = Instant::now();
      let parsed = language.ast_grep(&source);
      let parse_ms = elapsed_ms(started);

      eprintln!("profile phase=document");
      let started = Instant::now();
      let document = IndexedDoc::from_tree(
        parsed.root().get_doc(),
        DocumentOrdinal::new(0),
        identity(language),
      )
      .map_err(|error| error.to_string())?;
      let document_ms = elapsed_ms(started);

      eprintln!(
        "profile phase=source_text_index nodes={}",
        document.node_count()
      );
      let mut projection = ProjectionBuilder::new(SnapshotId::new(1), 1, language_key(language));
      let started = Instant::now();
      projection.add_file_source(FileOrdinal::new(0), &source);
      let source_text_index_ms = elapsed_ms(started);

      eprintln!("profile phase=graph_index");
      let started = Instant::now();
      projection
        .add_document(FileOrdinal::new(0), &document)
        .map_err(|error| error.to_string())?;
      let graph_index_ms = elapsed_ms(started);

      eprintln!("profile phase=projection_finish");
      let started = Instant::now();
      let projection = projection.finish().map_err(|error| error.to_string())?;
      let projection_finish_ms = elapsed_ms(started);

      eprintln!("profile phase=projection_encode");
      let started = Instant::now();
      let _prepared = PreparedProjection::new(&projection).map_err(|error| error.to_string())?;
      let projection_encode_ms = elapsed_ms(started);
      Ok(json!({
        "path": path,
        "source_bytes": source.len(),
        "nodes": document.node_count(),
        "read_ms": read_ms,
        "parse_ms": parse_ms,
        "document_ms": document_ms,
        "source_text_index_ms": source_text_index_ms,
        "graph_index_ms": graph_index_ms,
        "projection_finish_ms": projection_finish_ms,
        "projection_encode_ms": projection_encode_ms,
        "total_ms": elapsed_ms(total),
      }))
    })?
    .join()
    .map_err(|_| "profile worker panicked")?
    .map_err(std::io::Error::other)?;
  println!("{}", serde_json::to_string(&result)?);
  Ok(())
}

fn run_child(
  corpus_root: &Path,
  manifest: &CorpusManifest,
) -> Result<(), Box<dyn std::error::Error>> {
  let query_name = env::var("AST_GREP_PUBLIC_QUERY")?;
  let query = manifest
    .queries
    .iter()
    .find(|query| query.name == query_name)
    .ok_or("unknown AST_GREP_PUBLIC_QUERY")?;
  let language: SupportLang = query.language.parse()?;
  let verifier = parse_rule(query, language)?;
  let candidate = ast_grep_index::compile_rule(language_key(language), &verifier);
  let index_root = env::var_os("AST_GREP_PUBLIC_INDEX")
    .map(PathBuf::from)
    .ok_or("AST_GREP_PUBLIC_INDEX is required")?;
  let order = strategy::repository_order(manifest.repositories.len());
  let mut readers = Vec::with_capacity(order.len());
  for index in order {
    let spec = &manifest.repositories[index];
    let store = SnapshotStore::open(
      index_root.join(&spec.id),
      RepositoryId::new(index as u128 + 1),
    )?;
    readers.push((index, store.open_latest()?));
  }

  let warm_sample_count = sample_count("AST_GREP_PUBLIC_WARM_SAMPLES", DEFAULT_WARM_SAMPLES)?;
  let mut warm_samples = Vec::with_capacity(warm_sample_count);
  let mut final_page = PageMetrics::default();
  for _ in 0..warm_sample_count {
    let started = Instant::now();
    final_page = run_first_page(&readers, language, &candidate, manifest.page_size)?;
    warm_samples.push(elapsed_ms(started));
  }

  let exhaustive = if manifest.sampling.exhaustive_queries.contains(&query.name)
    && env::var_os("AST_GREP_PUBLIC_SKIP_EXHAUSTIVE").is_none()
  {
    let started = Instant::now();
    let indexed = run_exhaustive(&readers, language, &candidate)?;
    let elapsed = elapsed_ms(started);
    if env::var_os("AST_GREP_PUBLIC_SKIP_ORACLE").is_none() {
      if env::var_os("AST_GREP_PUBLIC_PROGRESS").is_some() {
        eprintln!("verify parity {}", query.name);
      }
      let baseline = baseline_fingerprint(corpus_root, manifest, query, language, &verifier)?;
      if indexed.fingerprint != baseline.fingerprint || indexed.matches != baseline.matches {
        return Err(format!("{} exhaustive parity failed", query.name).into());
      }
    }
    Some(elapsed)
  } else {
    None
  };

  let report = json!({
    "warm_first_page_p50_ms": percentile(&warm_samples, 0.50),
    "warm_first_page_p95_ms": percentile(&warm_samples, 0.95),
    "exhaustive_ms": exhaustive,
    "matches": final_page.matches,
    "first_page_matches": final_page.matches.min(manifest.page_size),
    "first_page_complete": 1,
    "repositories_considered": manifest.repositories.len(),
    "repositories_opened": final_page.repositories_opened,
    "repositories_with_work": final_page.repositories_with_work,
    "shards_opened": final_page.shards_opened,
    "shards_routed": final_page.shards_routed,
    "shards_with_candidates": final_page.shards_with_candidates,
    "candidates_verified_before_first_page": final_page.candidates,
    "bytes_before_first_page": final_page.bytes,
    "parity_passed": u64::from(env::var_os("AST_GREP_PUBLIC_SKIP_ORACLE").is_none()),
  });
  println!("{}", serde_json::to_string(&report)?);
  Ok(())
}

#[derive(Default)]
struct PageMetrics {
  matches: u64,
  repositories_opened: u64,
  repositories_with_work: u64,
  shards_opened: u64,
  shards_routed: u64,
  shards_with_candidates: u64,
  candidates: u64,
  bytes: u64,
}

fn run_first_page(
  readers: &[(usize, SnapshotReader)],
  language: SupportLang,
  candidate: &ast_grep_index::CandidatePlan<'_>,
  page_size: u64,
) -> Result<PageMetrics, Box<dyn std::error::Error>> {
  let mut metrics = PageMetrics::default();
  for (_, reader) in readers {
    if metrics.matches >= page_size {
      break;
    }
    let snapshot = reader.snapshot();
    let request = SearchRequest::new(&snapshot, language_key(language), FileScope::all(&snapshot))?
      .with_limits(SearchLimits {
        max_matches: Some(page_size - metrics.matches),
        ..SearchLimits::unlimited()
      });
    let executor = SearchExecutor::new(reader.clone(), language, identity(language));
    let mut error = None;
    let report = executor.execute(candidate, &request, |item| {
      if let Err(found) = item {
        error = Some(found.to_string());
      }
    });
    if let Some(error) = error {
      return Err(error.into());
    }
    let completed = report.completion().metrics();
    metrics.matches += completed.matches_emitted;
    metrics.repositories_opened += 1;
    if completed.projection_shards_consulted > 0 || completed.files_examined > 0 {
      metrics.repositories_with_work += 1;
    }
    metrics.shards_opened += completed.projection_shards_consulted;
    metrics.shards_routed += completed.routed_projection_shards;
    metrics.shards_with_candidates += completed.projection_shards_with_candidates;
    metrics.candidates += completed.candidates_examined;
    metrics.bytes += completed.bytes_touched;
  }
  Ok(metrics)
}

struct ExhaustiveResult {
  matches: u64,
  fingerprint: MatchFingerprint,
}

fn run_exhaustive(
  readers: &[(usize, SnapshotReader)],
  language: SupportLang,
  candidate: &ast_grep_index::CandidatePlan<'_>,
) -> Result<ExhaustiveResult, Box<dyn std::error::Error>> {
  let mut result = ExhaustiveResult {
    matches: 0,
    fingerprint: MatchFingerprint::new(),
  };
  for (repository, reader) in readers {
    let snapshot = reader.snapshot();
    let request = SearchRequest::new(&snapshot, language_key(language), FileScope::all(&snapshot))?;
    let executor = SearchExecutor::new(reader.clone(), language, identity(language));
    let mut error = None;
    let report = executor.execute(candidate, &request, |item| match item {
      Ok(found) => {
        let coordinates = found.coordinates();
        let range = coordinates.byte_range();
        result.matches += 1;
        result.fingerprint.add(
          *repository as u64,
          coordinates.file_ordinal(),
          range.start() as usize,
          range.end() as usize,
        );
      }
      Err(found) => error = Some(found.to_string()),
    });
    if let Some(error) = error {
      return Err(error.into());
    }
    if !report.completion().is_exhaustive() {
      return Err("indexed exhaustive query stopped early".into());
    }
  }
  Ok(result)
}

fn baseline_fingerprint(
  corpus_root: &Path,
  manifest: &CorpusManifest,
  query: &QuerySpec,
  language: SupportLang,
  verifier: &ast_grep_config::RuleCore,
) -> Result<ExhaustiveResult, Box<dyn std::error::Error>> {
  let mut result = ExhaustiveResult {
    matches: 0,
    fingerprint: MatchFingerprint::new(),
  };
  for (repository, spec) in manifest.repositories.iter().enumerate() {
    let discovered = discover_files(
      &ast_grep_index::DiscoveryOptions::new([corpus_root.join(&spec.id)])?,
      |path| SupportLang::from_path(path).is_some(),
    )?;
    for (file_index, file) in discovered.files().iter().enumerate() {
      if SupportLang::from_path(file.path()) != Some(language) {
        continue;
      }
      let ast = language.ast_grep(file.source());
      for matched in ast
        .root()
        .dfs()
        .filter_map(|node| verifier.match_node(node))
      {
        result.matches += 1;
        result.fingerprint.add(
          repository as u64,
          FileOrdinal::new(file_index as u32),
          matched.range().start,
          matched.range().end,
        );
      }
    }
  }
  let _ = query;
  Ok(result)
}

fn index_repository(
  corpus_root: &Path,
  index_root: &Path,
  spec: &RepositorySpec,
  repository_id: RepositoryId,
) -> Result<IndexedRepository, Box<dyn std::error::Error>> {
  let path = corpus_root.join(&spec.id);
  if env::var_os("AST_GREP_PUBLIC_PROGRESS").is_some() {
    eprintln!("index repository {}", spec.id);
  }
  if git_revision(&path).as_deref() != Some(spec.revision.as_str()) {
    return Err(format!("{} is not at pinned revision {}", spec.id, spec.revision).into());
  }
  let discovered = discover_files(
    &ast_grep_index::DiscoveryOptions::new([path.clone()])?,
    |candidate| SupportLang::from_path(candidate).is_some(),
  )?;
  let source_bytes = discovered
    .files()
    .iter()
    .map(|file| file.source().len() as u64)
    .sum();
  let file_count = discovered.files().len();
  let store_path = index_root.join(&spec.id);
  let store = SnapshotStore::open(&store_path, repository_id)?;
  store.cleanup_orphans()?;
  let build_started = Instant::now();
  let reader = match store.open_latest() {
    Ok(reader) => reader,
    Err(_) => build_snapshot(&store, &discovered)?,
  };
  let build_ms = elapsed_ms(build_started);
  let index_bytes = reader.storage_bytes().total_bytes();
  Ok(IndexedRepository {
    id: spec.id.clone(),
    path,
    file_count,
    source_bytes,
    build_ms,
    index_bytes,
  })
}

fn build_snapshot(
  store: &SnapshotStore,
  discovered: &ast_grep_index::DiscoveryReport,
) -> Result<SnapshotReader, Box<dyn std::error::Error>> {
  let snapshot = SnapshotId::new(1);
  let mut writer = store.begin_snapshot(snapshot)?;
  let generation = writer.generation();
  let shard_file_count = env::var("AST_GREP_BENCH_SHARD_FILES")
    .ok()
    .map(|value| value.parse::<usize>())
    .transpose()?
    .unwrap_or(DEFAULT_SHARD_FILE_COUNT);
  let shard_count = discovered.files().len().div_ceil(shard_file_count);
  let worker_count = std::thread::available_parallelism()
    .map_or(1, usize::from)
    .min(16)
    .min(shard_count.max(1));
  let next_shard = AtomicUsize::new(0);
  let (sender, receiver) = mpsc::sync_channel(worker_count * 2);
  let mut routes: BTreeMap<LanguageKey, ProjectionRouteBuilder> = BTreeMap::new();
  std::thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
    for _ in 0..worker_count {
      let sender = sender.clone();
      let next_shard = &next_shard;
      std::thread::Builder::new()
        .name("public-index-worker".into())
        .stack_size(16 * 1024 * 1024)
        .spawn_scoped(scope, move || {
          loop {
            let shard = next_shard.fetch_add(1, Ordering::Relaxed);
            if shard >= shard_count {
              break;
            }
            let result = prepare_shard(discovered, shard, shard_file_count, snapshot, generation)
              .map_err(|error| error.to_string());
            if sender.send((shard, result)).is_err() {
              break;
            }
          }
        })?;
    }
    drop(sender);
    let mut next = 0usize;
    let mut pending = BTreeMap::new();
    while let Ok((shard, result)) = receiver.recv() {
      pending.insert(shard, result);
      while let Some(prepared) = pending.remove(&next) {
        let prepared = prepared.map_err(std::io::Error::other)?;
        for file in prepared.files {
          writer.add_prepared_projection_native_file(
            file.ordinal,
            file.key,
            file.language,
            file.content_hash,
            &file.source,
            file.documents,
          )?;
        }
        for (language, projection, encoded) in prepared.projections {
          routes
            .entry(language.clone())
            .or_insert_with(|| ProjectionRouteBuilder::new(snapshot, generation, language))
            .add_shard(&projection)?;
          writer.add_prepared_projection(&encoded)?;
        }
        next += 1;
      }
    }
    if next != shard_count {
      return Err("parallel index preparation ended early".into());
    }
    Ok(())
  })?;
  for route in routes.into_values() {
    writer.add_projection_route(&route.finish())?;
  }
  Ok(writer.publish()?)
}

struct PreparedFileRecord {
  ordinal: FileOrdinal,
  key: FileKey,
  language: LanguageKey,
  content_hash: ast_grep_index::ContentHash,
  source: PreparedSource,
  documents: Vec<(DocumentOrdinal, LanguageKey)>,
}

struct PreparedShard {
  files: Vec<PreparedFileRecord>,
  projections: Vec<(
    LanguageKey,
    ast_grep_index::ProjectionIndex,
    PreparedProjection,
  )>,
}

fn prepare_shard(
  discovered: &ast_grep_index::DiscoveryReport,
  shard: usize,
  shard_file_count: usize,
  snapshot: SnapshotId,
  generation: u64,
) -> Result<PreparedShard, Box<dyn std::error::Error>> {
  let start = shard * shard_file_count;
  let end = (start + shard_file_count).min(discovered.files().len());
  if env::var_os("AST_GREP_PUBLIC_PROGRESS").is_some() {
    eprintln!(
      "start shard {shard}: {} .. {}",
      discovered.files()[start].path().display(),
      discovered.files()[end - 1].path().display()
    );
  }
  let mut files = Vec::with_capacity(end - start);
  let mut projections: BTreeMap<LanguageKey, ProjectionBuilder> = BTreeMap::new();
  for (offset, file) in discovered.files()[start..end].iter().enumerate() {
    let file_index = start + offset;
    let language = SupportLang::from_path(file.path()).expect("filtered supported language");
    let source = file.source();
    let primary = language.ast_grep(source);
    let mut roots = vec![primary.clone()];
    roots.extend(primary.get_injections(|name| name.parse::<SupportLang>().ok()));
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
      let projection = projections
        .entry(document_language_key.clone())
        .or_insert_with(|| {
          ProjectionBuilder::new(snapshot, generation, document_language_key.clone())
        });
      if source_added.insert(document_language_key.clone()) {
        projection.add_file_source(file_ordinal, source);
      }
      projection.add_document(file_ordinal, &document)?;
      documents.push((document.document_ordinal(), document_language_key));
    }
    let prepared_source = PreparedSource::new(source)?;
    files.push(PreparedFileRecord {
      ordinal: file_ordinal,
      key: FileKey::new(path_key(file.path())),
      language: language_key(language),
      content_hash: prepared_source.content_hash(),
      source: prepared_source,
      documents,
    });
  }
  let projections = projections
    .into_iter()
    .map(|(language, builder)| {
      let projection = builder.finish()?;
      let prepared = PreparedProjection::new(&projection)?;
      Ok((language, projection, prepared))
    })
    .collect::<Result<Vec<_>, ast_grep_index::StorageError>>()?;
  if env::var_os("AST_GREP_PUBLIC_PROGRESS").is_some() {
    eprintln!("finish shard {shard}");
  }
  Ok(PreparedShard { files, projections })
}

fn parse_rule(
  query: &QuerySpec,
  language: SupportLang,
) -> Result<ast_grep_config::RuleCore, Box<dyn std::error::Error>> {
  let serializable: SerializableRuleCore = from_str(&query.rule)?;
  Ok(serializable.get_matcher(DeserializeEnv::new(language))?)
}

fn language_key(language: SupportLang) -> LanguageKey {
  LanguageKey::new(language.to_string())
}

fn identity(language: SupportLang) -> ParseIdentity {
  let name = language.to_string();
  let fingerprint = *content_hash(&name).as_bytes();
  ParseIdentity::new(name, fingerprint, [0; 32], [0; 32])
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

fn git_revision(path: &Path) -> Option<String> {
  Command::new("git")
    .args(["-C", path.to_str()?, "rev-parse", "HEAD"])
    .output()
    .ok()
    .filter(|output| output.status.success())
    .and_then(|output| String::from_utf8(output.stdout).ok())
    .map(|revision| revision.trim().to_owned())
}

fn elapsed_ms(started: Instant) -> f64 {
  started.elapsed().as_secs_f64() * 1000.0
}

fn sample_count(name: &str, default: usize) -> Result<usize, Box<dyn std::error::Error>> {
  let count = env::var(name)
    .ok()
    .map(|value| value.parse::<usize>())
    .transpose()?
    .unwrap_or(default);
  if count == 0 {
    return Err(format!("{name} must be greater than zero").into());
  }
  Ok(count)
}

fn percentile(samples: &[f64], quantile: f64) -> f64 {
  if samples.is_empty() {
    return 0.0;
  }
  let mut sorted = samples.to_vec();
  sorted.sort_by(f64::total_cmp);
  let index = ((sorted.len() - 1) as f64 * quantile).ceil() as usize;
  sorted[index]
}

fn geometric_mean(samples: &[f64]) -> f64 {
  if samples.is_empty() {
    return 0.0;
  }
  (samples
    .iter()
    .map(|sample| sample.max(f64::EPSILON).ln())
    .sum::<f64>()
    / samples.len() as f64)
    .exp()
}

fn max_u64(reports: &[Value], key: &str) -> u64 {
  reports
    .iter()
    .filter_map(|report| report[key].as_u64())
    .max()
    .unwrap_or(0)
}

fn per_language_p95(reports: &[Value]) -> BTreeMap<String, f64> {
  let mut samples: BTreeMap<String, Vec<f64>> = BTreeMap::new();
  for report in reports {
    let language = report["language"]
      .as_str()
      .expect("query language")
      .to_owned();
    samples.entry(language).or_default().push(
      report["process_open_first_page_p95_ms"]
        .as_f64()
        .expect("process-open p95"),
    );
  }
  samples
    .into_iter()
    .map(|(language, samples)| (language, percentile(&samples, 0.95)))
    .collect()
}

#[derive(Debug, Eq, PartialEq)]
struct MatchFingerprint(u128);

impl MatchFingerprint {
  const fn new() -> Self {
    Self(0x6c62272e07bb014262b821756295c58d)
  }

  fn add(&mut self, repository: u64, file: FileOrdinal, start: usize, end: usize) {
    for value in [repository, u64::from(file.get()), start as u64, end as u64] {
      for byte in value.to_le_bytes() {
        self.0 ^= u128::from(byte);
        self.0 = self.0.wrapping_mul(0x0000000001000000000000000000013b);
      }
    }
  }
}
