use super::{CorpusFile, QueryCase, SearchHit, SearchOutcome, SpikeEngine};
use ast_grep_config::{DeserializeEnv, SerializableRuleCore, from_str};
use ast_grep_core::matcher::MatcherExt;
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
  let serializable: SerializableRuleCore = from_str(case.rule)?;
  let verifier = serializable.get_matcher(DeserializeEnv::new(SupportLang::TypeScript))?;
  let mut hits = Vec::new();
  let mut candidates_examined = 0u64;
  'files: for file in files {
    let ast = SupportLang::TypeScript.ast_grep(&file.source);
    for node in ast.root().dfs() {
      candidates_examined += 1;
      if let Some(matched) = verifier.match_node(node) {
        let range = matched.range();
        hits.push(SearchHit {
          file: file.ordinal,
          start: range.start as u32,
          end: range.end as u32,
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
