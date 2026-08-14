//! Index a local source tree and run ast-grep's public rule catalog against it.

#![recursion_limit = "256"]

use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::Language;
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{
  DiscoverySkip, DocumentOrdinal, FileKey, FileOrdinal, FileScope, FileSet, IndexedDoc,
  LanguageKey, ParseIdentity, PreparedProjection, PreparedSource, ProjectionBuilder,
  ProjectionRouteBuilder, RepositoryId, SearchExecutor, SearchLimits, SearchRequest, SnapshotId,
  SnapshotReader, SnapshotStore, content_hash, discover_files,
};
use ast_grep_language::SupportLang;
use ignore::overrides::OverrideBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

const DEFAULT_SHARD_FILE_COUNT: usize = 32;
const DEFAULT_PAGE_SIZE: u64 = 20;
const SLOW_RULES: [&str; 4] = [
  "import-openai",
  "missing-component-decorator",
  "no-await-in-promise-all",
  "no-nested-links",
];
const FOCUS_RULES: [&str; 2] = ["import-openai", "missing-component-decorator"];

struct CatalogRule {
  id: String,
  language: SupportLang,
  source: PathBuf,
  files: Vec<String>,
  core: SerializableRuleCore,
}

#[derive(Deserialize)]
struct CatalogRuleWire {
  id: String,
  language: Option<SupportLang>,
  #[serde(default)]
  files: Vec<String>,
  #[serde(flatten)]
  core: SerializableRuleCore,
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

#[derive(Clone, Copy)]
struct SearchMode {
  exhaustive: bool,
  verify_baseline: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let mut arguments = env::args_os().skip(1).map(PathBuf::from);
  let source_root = arguments
    .next()
    .ok_or("usage: local_catalog_search SOURCE_ROOT CATALOG_ROOT [INDEX_ROOT] [REPORT_PATH]")?;
  let catalog_root = arguments
    .next()
    .ok_or("usage: local_catalog_search SOURCE_ROOT CATALOG_ROOT [INDEX_ROOT] [REPORT_PATH]")?;
  let requested_index_root = arguments
    .next()
    .unwrap_or_else(|| PathBuf::from("/private/tmp/ast-grep-local-index"));
  let temporary_index = (requested_index_root == Path::new("TEMP"))
    .then(tempfile::tempdir)
    .transpose()?;
  let index_root = temporary_index
    .as_ref()
    .map_or(requested_index_root.as_path(), |directory| directory.path());
  let report_path = arguments
    .next()
    .unwrap_or_else(|| PathBuf::from("/private/tmp/ast-grep-local-catalog-report.json"));
  let page_size = env::var("AST_GREP_LOCAL_PAGE_SIZE")
    .ok()
    .map(|value| value.parse::<u64>())
    .transpose()?
    .unwrap_or(DEFAULT_PAGE_SIZE);
  if page_size == 0 {
    return Err("AST_GREP_LOCAL_PAGE_SIZE must be greater than zero".into());
  }
  let warm_samples = env::var("AST_GREP_LOCAL_WARM_SAMPLES")
    .ok()
    .map(|value| value.parse::<usize>())
    .transpose()?
    .unwrap_or(1);
  if warm_samples == 0 {
    return Err("AST_GREP_LOCAL_WARM_SAMPLES must be greater than zero".into());
  }
  let rule_filter = env::var("AST_GREP_LOCAL_RULE_FILTER")
    .ok()
    .map(|value| value.split(',').map(str::to_owned).collect::<BTreeSet<_>>());
  let exhaustive_metrics = env::var("AST_GREP_LOCAL_EXHAUSTIVE_METRICS")
    .ok()
    .is_some_and(|value| value == "1");
  let discovery_exclude = env::var_os("AST_GREP_LOCAL_DISCOVERY_EXCLUDE").map(PathBuf::from);
  let verify_baseline = env::var("AST_GREP_LOCAL_VERIFY_BASELINE")
    .ok()
    .is_some_and(|value| value == "1");
  let exhaustive_rule = env::var("AST_GREP_LOCAL_EXHAUSTIVE_RULE").ok();

  eprintln!("discover {}", source_root.display());
  let discovery_started = Instant::now();
  let discovered = discover_files(
    &ast_grep_index::DiscoveryOptions::new([source_root.clone()])?,
    |path| {
      !discovery_exclude
        .as_deref()
        .is_some_and(|excluded| path.starts_with(excluded))
        && SupportLang::from_path(path).is_some()
    },
  )?;
  let discovery_ms = elapsed_ms(discovery_started);
  let source_bytes = discovered
    .files()
    .iter()
    .map(|file| file.source().len() as u64)
    .sum::<u64>();
  eprintln!(
    "discovered {} files ({:.2} MiB) in {:.0} ms",
    discovered.files().len(),
    source_bytes as f64 / 1_048_576.0,
    discovery_ms
  );

  eprintln!("load catalog {}", catalog_root.display());
  let mut catalog = load_catalog(&catalog_root)?;
  if let Some(filter) = &rule_filter {
    catalog.retain(|rule| filter.contains(&rule.id));
  }
  eprintln!("loaded {} catalog rules", catalog.len());

  fs::create_dir_all(index_root)?;
  let store = SnapshotStore::open(index_root, RepositoryId::new(1))?;
  store.cleanup_orphans()?;
  let build_started = Instant::now();
  let (reader, reused_index) = match store.open_latest() {
    Ok(reader) if snapshot_matches_discovery(&reader, &discovered) => (reader, true),
    Ok(_) => {
      return Err(
        format!(
          "the index at {} is stale; use a new index path",
          index_root.display()
        )
        .into(),
      );
    }
    Err(_) => (build_snapshot(&store, &discovered)?, false),
  };
  let build_ms = elapsed_ms(build_started);
  let index_bytes = reader.storage_bytes().total_bytes();
  eprintln!(
    "{} index in {:.0} ms ({:.2} MiB)",
    if reused_index { "opened" } else { "built" },
    build_ms,
    index_bytes as f64 / 1_048_576.0
  );

  let mut query_reports = Vec::with_capacity(catalog.len());
  let mut executors = HashMap::new();
  for (index, rule) in catalog.iter().enumerate() {
    if index % 10 == 0 {
      eprintln!("search rule {}/{}", index + 1, catalog.len());
    }
    let executor = executors.entry(rule.language).or_insert_with(|| {
      SearchExecutor::new(reader.clone(), rule.language, identity(rule.language))
    });
    let mut samples = (0..warm_samples)
      .map(|_| {
        search_rule(
          &reader,
          executor,
          &discovered,
          rule,
          page_size,
          SearchMode {
            exhaustive: exhaustive_metrics,
            verify_baseline,
          },
          &source_root,
        )
      })
      .collect::<Vec<_>>();
    samples.sort_by(|left, right| report_elapsed(left).total_cmp(&report_elapsed(right)));
    query_reports.push(samples.swap_remove(warm_samples / 2));
  }
  let exhaustive_rule_report = exhaustive_rule.as_deref().and_then(|rule_id| {
    let rule = catalog.iter().find(|rule| rule.id == rule_id)?;
    let executor = executors.entry(rule.language).or_insert_with(|| {
      SearchExecutor::new(reader.clone(), rule.language, identity(rule.language))
    });
    Some(search_rule(
      &reader,
      executor,
      &discovered,
      rule,
      page_size,
      SearchMode {
        exhaustive: true,
        verify_baseline: true,
      },
      &source_root,
    ))
  });
  let compiled = query_reports
    .iter()
    .filter(|report| report["compile_error"].is_null())
    .count();
  let searched = query_reports
    .iter()
    .filter(|report| report["compile_error"].is_null() && report["search_error"].is_null())
    .count();
  let total_matches = query_reports
    .iter()
    .filter_map(|report| report["matches"].as_u64())
    .sum::<u64>();
  let elapsed = query_reports.iter().map(report_elapsed).collect::<Vec<_>>();
  let slow_elapsed = query_reports
    .iter()
    .filter(|report| {
      report["id"]
        .as_str()
        .is_some_and(|id| SLOW_RULES.contains(&id))
    })
    .map(report_elapsed)
    .collect::<Vec<_>>();
  let focus_elapsed = query_reports
    .iter()
    .filter(|report| {
      report["id"]
        .as_str()
        .is_some_and(|id| FOCUS_RULES.contains(&id))
    })
    .map(report_elapsed)
    .collect::<Vec<_>>();
  let expected_report = env::var_os("AST_GREP_LOCAL_EXPECTED_REPORT").map(PathBuf::from);
  let measured_parity = query_reports
    .iter()
    .chain(exhaustive_rule_report.iter())
    .all(|report| report["match_parity"].as_u64() == Some(1));
  let match_parity = expected_report
    .as_deref()
    .map(|path| reports_match_expected(path, &query_reports))
    .transpose()?
    .unwrap_or(measured_parity);
  let candidate_soundness = env::var("AST_GREP_CANDIDATE_SOUNDNESS")
    .ok()
    .and_then(|value| value.parse::<u64>().ok())
    .unwrap_or_else(|| {
      u64::from((verify_baseline || exhaustive_rule_report.is_some()) && measured_parity)
    });
  let metric_reports = exhaustive_rule_report
    .as_ref()
    .map(std::slice::from_ref)
    .unwrap_or(query_reports.as_slice());
  let report = json!({
    "source_root": source_root,
    "catalog_root": catalog_root,
    "index_root": index_root,
    "page_size": page_size,
    "warm_samples": warm_samples,
    "exhaustive_metrics": exhaustive_metrics,
    "discovery_ms": discovery_ms,
    "build_or_open_ms": build_ms,
    "reused_index": reused_index,
    "source_files": discovered.files().len(),
    "source_bytes": source_bytes,
    "index_bytes": index_bytes,
    "index_bytes_per_source_byte": index_bytes as f64 / source_bytes.max(1) as f64,
    "skipped": {
      "unsupported_language": discovered.skipped(DiscoverySkip::UnsupportedLanguage),
      "empty": discovered.skipped(DiscoverySkip::Empty),
      "oversized": discovered.skipped(DiscoverySkip::Oversized),
      "unreadable": discovered.skipped(DiscoverySkip::Unreadable),
      "walk_error": discovered.skipped(DiscoverySkip::WalkError),
    },
    "catalog_rules": catalog.len(),
    "compiled_rules": compiled,
    "searched_rules": searched,
    "page_matches": total_matches,
    "match_parity": u64::from(match_parity),
    "candidate_soundness": candidate_soundness,
    "completed_queries": searched,
    "index_build_seconds": build_ms / 1000.0,
    "slow_query_geomean_ms": geometric_mean(&slow_elapsed),
    "focus_query_p95_ms": percentile(&focus_elapsed, 0.95),
    "p95_query_ms": percentile(&elapsed, 0.95),
    "max_query_ms": elapsed.iter().copied().fold(0.0, f64::max),
    "candidates_examined": sum_metric(&query_reports, "candidates"),
    "shards_opened": sum_metric(&query_reports, "projection_shards_consulted"),
    "node_pruning_efficiency": rule_metric(metric_reports, "missing-component-decorator", "node_pruning_efficiency"),
    "shard_pruning_efficiency": rule_metric(metric_reports, "missing-component-decorator", "shard_pruning_efficiency"),
    "negative_relation_pruning_efficiency": rule_metric(metric_reports, "missing-component-decorator", "negative_relation_pruning_efficiency"),
    "negative_proof_coverage": rule_metric(metric_reports, "missing-component-decorator", "negative_proof_coverage"),
    "candidate_precision": rule_metric(metric_reports, "missing-component-decorator", "candidate_precision"),
    "negative_relation_input_nodes": sum_metric(metric_reports, "negative_relation_input_nodes"),
    "negative_relation_output_nodes": sum_metric(metric_reports, "negative_relation_output_nodes"),
    "negative_relation_unknown_nodes": sum_metric(metric_reports, "negative_relation_unknown_nodes"),
    "bytes_touched": sum_metric(&query_reports, "bytes_touched"),
    "canonical_cst_bytes_touched": sum_metric(&query_reports, "canonical_cst_bytes_touched"),
    "projection_graph_bytes_touched": sum_metric(&query_reports, "projection_graph_bytes_touched"),
    "projection_text_bytes_touched": sum_metric(&query_reports, "projection_text_bytes_touched"),
    "exhaustive_rule": exhaustive_rule_report,
    "rules": query_reports,
  });
  fs::write(&report_path, serde_json::to_vec_pretty(&report)?)?;
  println!("{}", serde_json::to_string(&report)?);
  eprintln!("report {}", report_path.display());
  Ok(())
}

fn search_rule(
  reader: &SnapshotReader,
  executor: &SearchExecutor<SupportLang>,
  discovered: &ast_grep_index::DiscoveryReport,
  rule: &CatalogRule,
  page_size: u64,
  mode: SearchMode,
  source_root: &Path,
) -> Value {
  let verifier = match rule.core.get_matcher(DeserializeEnv::new(rule.language)) {
    Ok(verifier) => verifier,
    Err(error) => {
      return rule_report(
        rule,
        json!({
          "compile_error": error.to_string(),
          "search_error": Value::Null,
        }),
      );
    }
  };
  let candidate = ast_grep_index::compile_rule(language_key(rule.language), &verifier);
  let snapshot = reader.snapshot();
  let scope = match file_scope(&snapshot, discovered, source_root, &rule.files) {
    Ok(scope) => scope,
    Err(error) => {
      return rule_report(
        rule,
        json!({
          "compile_error": Value::Null,
          "search_error": error.to_string(),
        }),
      );
    }
  };
  let request = match SearchRequest::new(&snapshot, language_key(rule.language), scope.clone()) {
    Ok(request) if mode.exhaustive => request,
    Ok(request) => request.with_limits(SearchLimits {
      max_matches: Some(page_size),
      ..SearchLimits::unlimited()
    }),
    Err(error) => {
      return rule_report(
        rule,
        json!({
          "compile_error": Value::Null,
          "search_error": error.to_string(),
        }),
      );
    }
  };
  let started = Instant::now();
  let mut matches = Vec::new();
  let mut indexed_ranges = BTreeSet::new();
  let mut search_error = None;
  let search = executor.execute(&candidate, &request, |item| match item {
    Ok(found) => {
      let coordinates = found.coordinates();
      let ordinal = coordinates.file_ordinal().get() as usize;
      indexed_ranges.insert((
        coordinates.file_ordinal(),
        coordinates.byte_range().start(),
        coordinates.byte_range().end(),
      ));
      let path = discovered.files().get(ordinal).map(|file| {
        file
          .path()
          .strip_prefix(source_root)
          .unwrap_or_else(|_| file.path())
          .to_string_lossy()
          .into_owned()
      });
      if matches.len() < page_size as usize {
        matches.push(json!({
          "path": path,
          "start": coordinates.byte_range().start(),
          "end": coordinates.byte_range().end(),
        }));
      }
    }
    Err(error) => search_error = Some(error.to_string()),
  });
  let elapsed = elapsed_ms(started);
  let metrics = search.completion().metrics();
  let baseline_started = Instant::now();
  let baseline_ranges = mode
    .verify_baseline
    .then(|| baseline_ranges(reader, discovered, rule, &verifier, &scope));
  let baseline_ms = mode.verify_baseline.then(|| elapsed_ms(baseline_started));
  let match_parity = baseline_ranges
    .as_ref()
    .is_none_or(|baseline| baseline == &indexed_ranges);
  rule_report(
    rule,
    json!({
      "compile_error": Value::Null,
      "search_error": search_error,
      "elapsed_ms": elapsed,
      "completion": format!("{:?}", search.completion().status()),
      "match_parity": u64::from(match_parity),
      "baseline_matches": baseline_ranges.as_ref().map(BTreeSet::len),
      "baseline_ms": baseline_ms,
      "matches": metrics.matches_emitted,
      "candidates": metrics.candidates_examined,
      "files_examined": metrics.files_examined,
      "documents_examined": metrics.documents_examined,
      "bytes_touched": metrics.bytes_touched,
      "canonical_cst_bytes_touched": metrics.canonical_cst_bytes_touched,
      "projection_graph_bytes_touched": metrics.projection_graph_bytes_touched,
      "projection_text_bytes_touched": metrics.projection_text_bytes_touched,
      "projection_shards_consulted": metrics.projection_shards_consulted,
      "eligible_projection_shards": metrics.eligible_projection_shards,
      "routed_projection_shards": metrics.routed_projection_shards,
      "projection_shards_with_candidates": metrics.projection_shards_with_candidates,
      "projection_shards_with_matches": metrics.projection_shards_with_matches,
      "projection_node_universe": metrics.projection_node_universe,
      "projection_candidate_nodes": metrics.projection_candidate_nodes,
      "negative_relation_input_nodes": metrics.negative_relation_input_nodes,
      "negative_relation_output_nodes": metrics.negative_relation_output_nodes,
      "negative_relation_unknown_nodes": metrics.negative_relation_unknown_nodes,
      "node_pruning_efficiency": search.completion().node_pruning_efficiency(),
      "shard_pruning_efficiency": search.completion().shard_pruning_efficiency(),
      "negative_relation_pruning_efficiency": search.completion().negative_relation_pruning_efficiency(),
      "negative_proof_coverage": search.completion().negative_proof_coverage(),
      "candidate_precision": metrics.candidate_precision(),
      "examples": matches,
    }),
  )
}

fn baseline_ranges(
  reader: &SnapshotReader,
  discovered: &ast_grep_index::DiscoveryReport,
  rule: &CatalogRule,
  verifier: &ast_grep_config::RuleCore,
  scope: &FileScope,
) -> BTreeSet<(FileOrdinal, u32, u32)> {
  let snapshot = reader.snapshot();
  let mut ranges = BTreeSet::new();
  for (ordinal, file) in discovered.files().iter().enumerate() {
    let ordinal = FileOrdinal::new(ordinal as u32);
    if SupportLang::from_path(file.path()) != Some(rule.language)
      || !scope.contains(&snapshot, ordinal).unwrap_or(false)
    {
      continue;
    }
    let ast = rule.language.ast_grep(file.source());
    for matched in ast
      .root()
      .dfs()
      .filter_map(|node| verifier.match_node(node))
    {
      ranges.insert((
        ordinal,
        matched.range().start as u32,
        matched.range().end as u32,
      ));
    }
  }
  ranges
}

fn rule_report(rule: &CatalogRule, details: Value) -> Value {
  let mut report = json!({
    "id": rule.id,
    "language": rule.language.to_string(),
    "catalog_source": rule.source,
    "file_patterns": rule.files,
  });
  report
    .as_object_mut()
    .expect("rule report is an object")
    .extend(details.as_object().expect("details are an object").clone());
  report
}

fn report_elapsed(report: &Value) -> f64 {
  report["elapsed_ms"].as_f64().unwrap_or(f64::INFINITY)
}

fn sum_metric(reports: &[Value], name: &str) -> u64 {
  reports
    .iter()
    .filter_map(|report| report[name].as_u64())
    .sum()
}

fn rule_metric(reports: &[Value], id: &str, name: &str) -> Option<f64> {
  reports
    .iter()
    .find(|report| report["id"].as_str() == Some(id))
    .and_then(|report| report[name].as_f64())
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
  (samples.iter().map(|sample| sample.ln()).sum::<f64>() / samples.len() as f64).exp()
}

fn reports_match_expected(
  path: &Path,
  actual: &[Value],
) -> Result<bool, Box<dyn std::error::Error>> {
  let expected: Value = serde_json::from_slice(&fs::read(path)?)?;
  let Some(expected_rules) = expected["rules"].as_array() else {
    return Ok(false);
  };
  Ok(actual.iter().all(|actual_rule| {
    let id = &actual_rule["id"];
    expected_rules.iter().any(|expected_rule| {
      expected_rule["id"] == *id
        && expected_rule["matches"] == actual_rule["matches"]
        && expected_rule["examples"] == actual_rule["examples"]
    })
  }))
}

fn load_catalog(root: &Path) -> Result<Vec<CatalogRule>, Box<dyn std::error::Error>> {
  let mut markdown = Vec::new();
  collect_markdown(root, &mut markdown)?;
  markdown.sort();
  let mut rules = Vec::new();
  for path in markdown {
    let file_name = path.file_name().and_then(|name| name.to_str());
    if matches!(file_name, Some("index.md" | "rule-template.md")) {
      continue;
    }
    let fallback_language = path
      .parent()
      .and_then(Path::file_name)
      .and_then(|name| name.to_str())
      .and_then(|name| name.parse::<SupportLang>().ok());
    let contents = fs::read_to_string(&path)?;
    let mut page_rules = BTreeMap::new();
    for yaml in yaml_fences(&contents) {
      for document in split_yaml_documents(&yaml) {
        let Ok(wire) = from_str::<CatalogRuleWire>(document) else {
          continue;
        };
        let Some(language) = wire.language.or(fallback_language) else {
          continue;
        };
        page_rules.insert(
          wire.id.clone(),
          CatalogRule {
            id: wire.id,
            language,
            source: path.clone(),
            files: wire.files,
            core: wire.core,
          },
        );
      }
    }
    rules.extend(page_rules.into_values());
  }
  Ok(rules)
}

fn collect_markdown(root: &Path, output: &mut Vec<PathBuf>) -> std::io::Result<()> {
  for entry in fs::read_dir(root)? {
    let entry = entry?;
    let path = entry.path();
    if entry.file_type()?.is_dir() {
      collect_markdown(&path, output)?;
    } else if path.extension().is_some_and(|extension| extension == "md") {
      output.push(path);
    }
  }
  Ok(())
}

fn yaml_fences(markdown: &str) -> Vec<String> {
  let mut blocks = Vec::new();
  let mut current = None;
  for line in markdown.lines() {
    let trimmed = line.trim();
    if current.is_none() && (trimmed.starts_with("```yaml") || trimmed.starts_with("```yml")) {
      current = Some(String::new());
    } else if trimmed == "```" {
      if let Some(block) = current.take() {
        blocks.push(block);
      }
    } else if let Some(block) = current.as_mut() {
      block.push_str(line);
      block.push('\n');
    }
  }
  blocks
}

fn split_yaml_documents(yaml: &str) -> Vec<&str> {
  let mut documents = Vec::new();
  let mut start = 0;
  let mut offset = 0;
  for line in yaml.split_inclusive('\n') {
    if line.trim() == "---" {
      if !yaml[start..offset].trim().is_empty() {
        documents.push(&yaml[start..offset]);
      }
      start = offset + line.len();
    }
    offset += line.len();
  }
  if !yaml[start..].trim().is_empty() {
    documents.push(&yaml[start..]);
  }
  if documents.is_empty() && !yaml.trim().is_empty() {
    documents.push(yaml);
  }
  documents
}

fn file_scope(
  snapshot: &ast_grep_index::Snapshot,
  discovered: &ast_grep_index::DiscoveryReport,
  source_root: &Path,
  patterns: &[String],
) -> Result<FileScope, Box<dyn std::error::Error>> {
  if patterns.is_empty() {
    return Ok(FileScope::all(snapshot));
  }
  let mut builder = OverrideBuilder::new(source_root);
  for pattern in patterns {
    builder.add(pattern)?;
    builder.add(&format!("**/{pattern}"))?;
  }
  let globs = builder.build()?;
  let ordinals = discovered
    .files()
    .iter()
    .enumerate()
    .filter(|(_, file)| {
      globs
        .matched(
          file
            .path()
            .strip_prefix(source_root)
            .unwrap_or_else(|_| file.path()),
          false,
        )
        .is_whitelist()
    })
    .map(|(ordinal, _)| FileOrdinal::new(ordinal as u32));
  Ok(FileScope::include(FileSet::new(snapshot, ordinals)?))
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
  if shard_count == 0 {
    return Err("no supported source files were discovered".into());
  }
  let worker_count = std::thread::available_parallelism()
    .map_or(1, usize::from)
    .min(16)
    .min(shard_count);
  let next_shard = AtomicUsize::new(0);
  let (sender, receiver) = mpsc::sync_channel(worker_count * 2);
  let mut routes: BTreeMap<LanguageKey, ProjectionRouteBuilder> = BTreeMap::new();
  std::thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
    for _ in 0..worker_count {
      let sender = sender.clone();
      let next_shard = &next_shard;
      std::thread::Builder::new()
        .name("local-index-worker".into())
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
        if next % 500 == 0 || next == shard_count {
          eprintln!("indexed shard {next}/{shard_count}");
        }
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

fn snapshot_matches_discovery(
  reader: &SnapshotReader,
  discovered: &ast_grep_index::DiscoveryReport,
) -> bool {
  let indexed = reader.files();
  indexed.len() == discovered.files().len()
    && indexed
      .iter()
      .zip(discovered.files())
      .enumerate()
      .all(|(ordinal, (stored, file))| {
        stored.ordinal().get() as usize == ordinal
          && stored.key() == FileKey::new(path_key(file.path()))
          && stored.content_hash() == content_hash(file.source())
      })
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
  Ok(PreparedShard { files, projections })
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

fn elapsed_ms(started: Instant) -> f64 {
  started.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn catalog_uses_the_last_complete_rule_with_the_same_id() {
    let directory = tempfile::tempdir().unwrap();
    let language = directory.path().join("typescript");
    fs::create_dir(&language).unwrap();
    fs::write(
      language.join("sample.md"),
      r#"
```yaml
id: sample
language: TypeScript
rule:
  kind: identifier
```

```yaml
id: sample
language: TypeScript
rule:
  pattern: console.log($A)
```
"#,
    )
    .unwrap();

    let rules = load_catalog(directory.path()).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].id, "sample");
  }

  #[test]
  fn catalog_uses_directory_language_when_yaml_omits_it() {
    let directory = tempfile::tempdir().unwrap();
    let language = directory.path().join("kotlin");
    fs::create_dir(&language).unwrap();
    fs::write(
      language.join("sample.md"),
      "```yaml\nid: sample\nrule:\n  kind: identifier\n```\n",
    )
    .unwrap();

    let rules = load_catalog(directory.path()).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].language, SupportLang::Kotlin);
  }

  #[test]
  fn yaml_document_split_keeps_every_document() {
    assert_eq!(
      split_yaml_documents("id: one\n---\nid: two\n"),
      ["id: one\n", "id: two\n"]
    );
  }
}
