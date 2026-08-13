use ast_grep_config::{Fixer, GlobalRules, RuleCore, SerializableRuleConfig, from_str};
use ast_grep_core::Language;
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{DiscoveryOptions, discover_files};
use ast_grep_language::SupportLang;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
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
    matches!(
      SupportLang::from_path(path),
      Some(SupportLang::TypeScript | SupportLang::Tsx)
    )
  })?;
  let files: Arc<[CorpusFile]> = discovered
    .files()
    .iter()
    .enumerate()
    .map(|(ordinal, file)| CorpusFile {
      ordinal: ordinal as u32,
      language: SupportLang::from_path(file.path()).expect("discovery filtered language"),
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
  let mut import_usage_matches_per_second = 0.0;
  let mut selective_candidates = 0u64;
  let mut selective_oracle_candidates = 0u64;
  let mut broad_nodes_per_second = 0.0;

  for case in &cases {
    let oracle = oracle_scan(&files, case, None)?;
    let first_started = Instant::now();
    let first = engine.search(case, Some(1))?;
    let first_ms = elapsed_ms(first_started);
    let search_started = Instant::now();
    let actual = engine.search(case, None)?;
    let exhaustive_ms = elapsed_ms(search_started);
    let first_exact = first.hits == oracle.hits.iter().copied().take(1).collect::<Vec<_>>();
    let exact = actual.hits == oracle.hits && first_exact;
    parity_passed &= exact;

    if case.class.is_selective() {
      selective_times.push(exhaustive_ms);
      selective_first_times.push(first_ms);
      selective_candidates += actual.candidates_examined;
      selective_oracle_candidates += oracle.candidates_examined;
    }
    if case.class == QueryClass::Regex {
      regex_times.push(exhaustive_ms);
    }
    if case.class.is_relation() {
      relation_times.push(exhaustive_ms);
    }
    if case.class == QueryClass::RelationThroughput {
      import_usage_matches_per_second = actual.hits.len() as f64 / (exhaustive_ms / 1_000.0);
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
    "import_usage_matches_per_second": import_usage_matches_per_second,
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
  pub(crate) language: SupportLang,
  pub(crate) source: Arc<str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueryClass {
  Pattern,
  Regex,
  Relation,
  RelationThroughput,
  Broad,
}

impl QueryClass {
  const fn as_str(self) -> &'static str {
    match self {
      Self::Pattern => "pattern",
      Self::Regex => "regex",
      Self::Relation => "relation",
      Self::RelationThroughput => "relation_throughput",
      Self::Broad => "broad",
    }
  }

  const fn is_selective(self) -> bool {
    !matches!(self, Self::RelationThroughput | Self::Broad)
  }

  const fn is_relation(self) -> bool {
    matches!(self, Self::Relation | Self::RelationThroughput)
  }
}

#[derive(Clone, Copy)]
pub(crate) struct QueryCase {
  pub(crate) name: &'static str,
  pub(crate) class: QueryClass,
  pub(crate) language: SupportLang,
  pub(crate) yaml: &'static str,
  pub(crate) required_text: Option<&'static str>,
  pub(crate) required_kind: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct SearchHit {
  pub(crate) file: u32,
  pub(crate) start: u32,
  pub(crate) end: u32,
  pub(crate) semantic_digest: u128,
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

pub(crate) fn oracle_scan(
  files: &[CorpusFile],
  case: &QueryCase,
  max_matches: Option<usize>,
) -> Result<SearchOutcome, Box<dyn Error>> {
  verify_candidates(files, case, None, max_matches)
}

pub(crate) fn verify_candidates(
  files: &[CorpusFile],
  case: &QueryCase,
  candidates: Option<&BTreeMap<u32, BTreeSet<u32>>>,
  max_matches: Option<usize>,
) -> Result<SearchOutcome, Box<dyn Error>> {
  let compiled = compile_query(case)?;
  let mut hits = Vec::new();
  let mut candidates_examined = 0u64;
  'files: for file in files {
    if file.language != case.language {
      continue;
    }
    let selected = candidates.and_then(|by_file| by_file.get(&file.ordinal));
    if candidates.is_some() && selected.is_none() {
      continue;
    }
    let ast = case.language.ast_grep(&file.source);
    for (ordinal, node) in ast.root().dfs().enumerate() {
      if selected.is_some_and(|ordinals| !ordinals.contains(&(ordinal as u32))) {
        continue;
      }
      candidates_examined += 1;
      if let Some(matched) = compiled.matcher.match_node(node) {
        hits.push(compiled.hit(file.ordinal, &matched));
        if max_matches.is_some_and(|limit| hits.len() >= limit) {
          break 'files;
        }
      }
    }
  }
  hits.sort_unstable();
  Ok(SearchOutcome {
    hits,
    candidates_examined,
  })
}

pub(crate) struct CompiledQuery {
  pub(crate) matcher: RuleCore,
  fixers: Vec<Fixer>,
}

pub(crate) fn compile_query(case: &QueryCase) -> Result<CompiledQuery, Box<dyn Error>> {
  let serialized: SerializableRuleConfig<SupportLang> = from_str(case.yaml)?;
  let matcher = serialized.get_matcher(&GlobalRules::default())?;
  let fixers = if let Some(fix) = &serialized.fix {
    let env = matcher.get_env(serialized.language);
    Fixer::parse(fix, &env, &serialized.core.transform)?
  } else {
    Vec::new()
  };
  Ok(CompiledQuery { matcher, fixers })
}

impl CompiledQuery {
  pub(crate) fn hit<D: ast_grep_core::Doc>(
    &self,
    file: u32,
    matched: &ast_grep_core::NodeMatch<'_, D>,
  ) -> SearchHit
  where
    D::Source: ast_grep_core::source::Content<Underlying = u8>,
  {
    let range = matched.range();
    SearchHit {
      file,
      start: range.start as u32,
      end: range.end as u32,
      semantic_digest: semantic_digest(&self.matcher, &self.fixers, matched),
    }
  }
}

fn semantic_digest<D: ast_grep_core::Doc>(
  matcher: &RuleCore,
  fixers: &[Fixer],
  matched: &ast_grep_core::NodeMatch<'_, D>,
) -> u128
where
  D::Source: ast_grep_core::source::Content<Underlying = u8>,
{
  let env = matched.get_env();
  let mut captures = env
    .get_matched_variables()
    .filter_map(|variable| match variable {
      MetaVariable::Capture(name, _) => {
        let value = env
          .get_match(&name)
          .map(|node| node.text().into_owned().into_bytes())
          .or_else(|| env.get_transformed(&name).cloned())?;
        Some((name, vec![value]))
      }
      MetaVariable::MultiCapture(name) => Some((
        name.clone(),
        env
          .get_multiple_matches(&name)
          .into_iter()
          .map(|node| node.text().into_owned().into_bytes())
          .collect(),
      )),
      MetaVariable::Dropped(_) | MetaVariable::Multiple => None,
    })
    .collect::<Vec<_>>();
  captures.sort_by(|left, right| left.0.cmp(&right.0));
  let mut digest = Digest::new();
  for (name, values) in captures {
    digest.add(name.as_bytes());
    for value in values {
      digest.add(&value);
    }
  }
  if let Some(fixer) = fixers.first() {
    let edit = matched.make_edit(matcher, fixer);
    digest.add(&edit.position.to_le_bytes());
    digest.add(&edit.deleted_length.to_le_bytes());
    digest.add(&edit.inserted_text);
  }
  digest.finish()
}

struct Digest(u128);

impl Digest {
  const fn new() -> Self {
    Self(0x6c62272e07bb014262b821756295c58d)
  }

  fn add(&mut self, bytes: &[u8]) {
    for &byte in bytes {
      self.0 ^= u128::from(byte);
      self.0 = self.0.wrapping_mul(0x0000000001000000000000000000013b);
    }
    self.0 ^= 0xff;
  }

  const fn finish(self) -> u128 {
    self.0
  }
}

fn query_cases() -> [QueryCase; 6] {
  [
    QueryCase {
      name: "literal_pattern",
      class: QueryClass::Pattern,
      language: SupportLang::TypeScript,
      yaml: "id: literal-pattern\nlanguage: typescript\nrule: { pattern: 'console.log($A)' }",
      required_text: Some("console.log"),
      required_kind: None,
    },
    QueryCase {
      name: "required_literal_regex",
      class: QueryClass::Regex,
      language: SupportLang::TypeScript,
      yaml: "id: required-literal-regex\nlanguage: typescript\nrule: { regex: 'TODO[A-Za-z0-9 _:-]*' }",
      required_text: Some("TODO"),
      required_kind: None,
    },
    QueryCase {
      name: "fallback_regex",
      class: QueryClass::Regex,
      language: SupportLang::TypeScript,
      yaml: "id: fallback-regex\nlanguage: typescript\nrule: { regex: 'T.DO|FIX.E' }",
      required_text: None,
      required_kind: None,
    },
    QueryCase {
      name: "do_what_brooooooklyn_said",
      class: QueryClass::Relation,
      language: SupportLang::Tsx,
      yaml: r#"id: do-what-brooooooklyn-said
language: Tsx
rule:
  kind: jsx_expression
  has:
    pattern: $A && $B
  not:
    inside:
      kind: jsx_attribute
fix: "{$A ? $B : null}""#,
      required_text: Some("&&"),
      required_kind: Some("jsx_expression"),
    },
    QueryCase {
      name: "find_import_usage",
      class: QueryClass::RelationThroughput,
      language: SupportLang::TypeScript,
      yaml: r#"id: find-import-usage
language: typescript
rule:
  kind: identifier
  pattern: $MOD
  inside:
    stopBy: end
    kind: program
    has:
      kind: import_statement
      has:
        stopBy: end
        kind: import_specifier
        pattern: $MOD"#,
      required_text: Some("import"),
      required_kind: Some("identifier"),
    },
    QueryCase {
      name: "broad_kind_throughput",
      class: QueryClass::Broad,
      language: SupportLang::TypeScript,
      yaml: "id: broad-kind-throughput\nlanguage: typescript\nrule: { kind: identifier }",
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
      u128::from(hit.file),
      u128::from(hit.start),
      u128::from(hit.end),
      hit.semantic_digest,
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
