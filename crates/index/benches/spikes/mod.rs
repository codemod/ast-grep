use super::{CorpusFile, QueryCase, SearchHit, SearchOutcome, SpikeEngine};
use ast_grep_config::{Fixer, GlobalRules, RuleCore, SerializableRuleConfig, from_str};
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use std::error::Error;
use std::sync::Arc;

pub(super) fn build(files: Arc<[CorpusFile]>) -> Result<Box<dyn SpikeEngine>, Box<dyn Error>> {
  Ok(Box::new(CurrentScanner { files }))
}

pub(super) fn oracle(
  files: &Arc<[CorpusFile]>,
  case: &QueryCase,
  max_matches: Option<usize>,
) -> Result<SearchOutcome, Box<dyn Error>> {
  scan(files, case, max_matches)
}

struct CurrentScanner {
  files: Arc<[CorpusFile]>,
}

impl SpikeEngine for CurrentScanner {
  fn name(&self) -> &'static str {
    "current_ast_grep_scanner"
  }

  fn persistent_bytes(&self) -> u64 {
    0
  }

  fn peak_rss_bytes(&self) -> u64 {
    0
  }

  fn search(
    &self,
    case: &QueryCase,
    max_matches: Option<usize>,
  ) -> Result<SearchOutcome, Box<dyn Error>> {
    scan(&self.files, case, max_matches)
  }
}

fn scan(
  files: &[CorpusFile],
  case: &QueryCase,
  max_matches: Option<usize>,
) -> Result<SearchOutcome, Box<dyn Error>> {
  let serialized: SerializableRuleConfig<SupportLang> = from_str(case.yaml)?;
  let matcher = serialized.get_matcher(&GlobalRules::default())?;
  let fixers = if let Some(fix) = &serialized.fix {
    let env = matcher.get_env(serialized.language);
    Fixer::parse(fix, &env, &serialized.core.transform)?
  } else {
    Vec::new()
  };
  let mut hits = Vec::new();
  let mut candidates_examined = 0u64;
  'files: for file in files {
    if file.language != case.language {
      continue;
    }
    let ast = case.language.ast_grep(&file.source);
    for node in ast.root().dfs() {
      candidates_examined += 1;
      if let Some(matched) = matcher.match_node(node) {
        let range = matched.range();
        hits.push(SearchHit {
          file: file.ordinal,
          start: range.start as u32,
          end: range.end as u32,
          semantic_digest: semantic_digest(&matcher, &fixers, &matched),
        });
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
