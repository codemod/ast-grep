use ast_grep_core::Language;
use ast_grep_index::{DiscoveryOptions, discover_files};
use ast_grep_language::SupportLang;
use serde_json::json;
use std::env;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[path = "spikes/mod.rs"]
mod spikes;

const VSCODE_REVISION: &str = "4999f77f384eb24c439fa67188b09af442c2c473";

fn main() -> Result<(), Box<dyn Error>> {
  let corpus = env::var_os("AST_GREP_INDEX_CORPUS")
    .map(PathBuf::from)
    .ok_or("set AST_GREP_INDEX_CORPUS to the pinned VS Code checkout")?;
  verify_revision(&corpus)?;
  let discovered = discover_files(&DiscoveryOptions::new([corpus.clone()])?, |path| {
    SupportLang::from_path(path) == Some(SupportLang::TypeScript)
  })?;
  let files: Arc<[CorpusFile]> = discovered
    .files()
    .iter()
    .enumerate()
    .map(|(ordinal, file)| CorpusFile {
      ordinal: ordinal as u32,
      source: Arc::from(file.source()),
    })
    .collect::<Vec<_>>()
    .into();
  let source_bytes = files
    .iter()
    .map(|file| file.source.len() as u64)
    .sum::<u64>();

  let build_started = Instant::now();
  let engine = spikes::build(Arc::clone(&files))?;
  let cold_build_ms = elapsed_ms(build_started);
  let cases = query_cases();
  let mut query_reports = Vec::new();
  let mut parity_passed = true;
  let mut selective_times = Vec::new();
  let mut selective_first_times = Vec::new();
  let mut regex_times = Vec::new();
  let mut relation_times = Vec::new();
  let mut selective_candidates = 0u64;
  let mut selective_oracle_candidates = 0u64;
  let mut broad_nodes_per_second = 0.0;

  for case in &cases {
    let oracle = spikes::oracle(&files, case, None)?;
    let first_started = Instant::now();
    let first = engine.search(case, Some(1))?;
    let first_ms = elapsed_ms(first_started);
    let search_started = Instant::now();
    let actual = engine.search(case, None)?;
    let exhaustive_ms = elapsed_ms(search_started);
    let first_exact = first.hits == oracle.hits.iter().copied().take(1).collect::<Vec<_>>();
    let exact = actual.hits == oracle.hits && first_exact;
    parity_passed &= exact;

    if case.class != QueryClass::Broad {
      selective_times.push(exhaustive_ms);
      selective_first_times.push(first_ms);
      selective_candidates += actual.candidates_examined;
      selective_oracle_candidates += oracle.candidates_examined;
    }
    if case.class == QueryClass::Regex {
      regex_times.push(exhaustive_ms);
    }
    if case.class == QueryClass::Relation {
      relation_times.push(exhaustive_ms);
    }
    if case.class == QueryClass::Broad {
      broad_nodes_per_second = actual.candidates_examined as f64 / (exhaustive_ms / 1_000.0);
    }
    query_reports.push(json!({
      "name": case.name,
      "class": case.class.as_str(),
      "required_text": case.required_text,
      "required_kind": case.required_kind,
      "matches": actual.hits.len(),
      "match_fingerprint": fingerprint(&actual.hits),
      "first_result_ms": first_ms,
      "exhaustive_ms": exhaustive_ms,
      "candidates_examined": actual.candidates_examined,
      "oracle_candidates": oracle.candidates_examined,
      "candidate_ratio": ratio(actual.candidates_examined, oracle.candidates_examined),
      "parity": exact,
    }));
  }

  let index_bytes = engine.persistent_bytes();
  let report = json!({
    "schema_version": 1,
    "engine": engine.name(),
    "corpus_revision": VSCODE_REVISION,
    "files": files.len(),
    "source_bytes": source_bytes,
    "parity_passed": u8::from(parity_passed),
    "index_bytes": index_bytes,
    "bytes_per_source_byte": ratio(index_bytes, source_bytes),
    "cold_build_ms": cold_build_ms,
    "peak_rss_bytes": engine.peak_rss_bytes(),
    "selective_first_result_p95_ms": percentile_95(&selective_first_times),
    "selective_exhaustive_geomean_ms": geometric_mean(&selective_times),
    "regex_exhaustive_geomean_ms": geometric_mean(&regex_times),
    "relation_exhaustive_geomean_ms": geometric_mean(&relation_times),
    "candidate_ratio": ratio(selective_candidates, selective_oracle_candidates),
    "broad_query_nodes_per_second": broad_nodes_per_second,
    "queries": query_reports,
  });
  println!("{}", serde_json::to_string_pretty(&report)?);
  Ok(())
}

#[derive(Clone)]
pub(crate) struct CorpusFile {
  pub(crate) ordinal: u32,
  pub(crate) source: Arc<str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueryClass {
  Pattern,
  Regex,
  Relation,
  Composite,
  Broad,
}

impl QueryClass {
  const fn as_str(self) -> &'static str {
    match self {
      Self::Pattern => "pattern",
      Self::Regex => "regex",
      Self::Relation => "relation",
      Self::Composite => "composite",
      Self::Broad => "broad",
    }
  }
}

#[derive(Clone, Copy)]
pub(crate) struct QueryCase {
  pub(crate) name: &'static str,
  pub(crate) class: QueryClass,
  pub(crate) rule: &'static str,
  pub(crate) required_text: Option<&'static str>,
  pub(crate) required_kind: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct SearchHit {
  pub(crate) file: u32,
  pub(crate) start: u32,
  pub(crate) end: u32,
}

pub(crate) struct SearchOutcome {
  pub(crate) hits: Vec<SearchHit>,
  pub(crate) candidates_examined: u64,
}

pub(crate) trait SpikeEngine {
  fn name(&self) -> &'static str;
  fn persistent_bytes(&self) -> u64;
  fn peak_rss_bytes(&self) -> u64;
  fn search(
    &self,
    case: &QueryCase,
    max_matches: Option<usize>,
  ) -> Result<SearchOutcome, Box<dyn Error>>;
}

fn query_cases() -> [QueryCase; 6] {
  [
    QueryCase {
      name: "literal_pattern",
      class: QueryClass::Pattern,
      rule: "rule: { pattern: 'console.log($A)' }",
      required_text: Some("console.log"),
      required_kind: None,
    },
    QueryCase {
      name: "required_literal_regex",
      class: QueryClass::Regex,
      rule: "rule: { regex: 'TODO[A-Za-z0-9 _:-]*' }",
      required_text: Some("TODO"),
      required_kind: None,
    },
    QueryCase {
      name: "fallback_regex",
      class: QueryClass::Regex,
      rule: "rule: { regex: 'T.DO|FIX.E' }",
      required_text: None,
      required_kind: None,
    },
    QueryCase {
      name: "text_tree_relation",
      class: QueryClass::Relation,
      rule: "rule:\n  pattern: 'console.log($A)'\n  inside:\n    kind: expression_statement\n    stopBy: end",
      required_text: Some("console.log"),
      required_kind: None,
    },
    QueryCase {
      name: "kind_text_composite",
      class: QueryClass::Composite,
      rule: "rule:\n  all:\n    - kind: identifier\n    - regex: '^dispose$'",
      required_text: Some("dispose"),
      required_kind: Some("identifier"),
    },
    QueryCase {
      name: "broad_kind_throughput",
      class: QueryClass::Broad,
      rule: "rule: { kind: identifier }",
      required_text: None,
      required_kind: Some("identifier"),
    },
  ]
}

fn verify_revision(corpus: &Path) -> Result<(), Box<dyn Error>> {
  let output = std::process::Command::new("git")
    .args([
      "-C",
      corpus.to_str().ok_or("non-UTF-8 corpus path")?,
      "rev-parse",
      "HEAD",
    ])
    .output()?;
  if !output.status.success() {
    return Err("failed to read corpus Git revision".into());
  }
  let revision = std::str::from_utf8(&output.stdout)?.trim();
  if revision != VSCODE_REVISION {
    return Err(format!("expected VS Code {VSCODE_REVISION}, found {revision}").into());
  }
  Ok(())
}

fn fingerprint(hits: &[SearchHit]) -> String {
  let mut value = 0x6c62272e07bb014262b821756295c58du128;
  for hit in hits {
    for part in [
      u64::from(hit.file),
      u64::from(hit.start),
      u64::from(hit.end),
    ] {
      for byte in part.to_le_bytes() {
        value ^= u128::from(byte);
        value = value.wrapping_mul(0x0000000001000000000000000000013b);
      }
    }
  }
  format!("{value:032x}")
}

fn ratio(numerator: u64, denominator: u64) -> f64 {
  numerator as f64 / denominator.max(1) as f64
}

fn elapsed_ms(started: Instant) -> f64 {
  started.elapsed().as_secs_f64() * 1_000.0
}

fn geometric_mean(values: &[f64]) -> f64 {
  if values.is_empty() {
    return 0.0;
  }
  (values.iter().map(|value| value.ln()).sum::<f64>() / values.len() as f64).exp()
}

fn percentile_95(values: &[f64]) -> f64 {
  if values.is_empty() {
    return 0.0;
  }
  let mut values = values.to_vec();
  values.sort_by(f64::total_cmp);
  let index = ((values.len() as f64 * 0.95).ceil() as usize)
    .saturating_sub(1)
    .min(values.len() - 1);
  values[index]
}
