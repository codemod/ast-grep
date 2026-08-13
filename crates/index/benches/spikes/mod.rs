use super::{CorpusFile, QueryCase, SearchOutcome, SpikeEngine, oracle_scan};
use std::error::Error;
use std::sync::Arc;

pub(super) fn build(files: Arc<[CorpusFile]>) -> Result<Box<dyn SpikeEngine>, Box<dyn Error>> {
  Ok(Box::new(CurrentScanner { files }))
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
    oracle_scan(&self.files, case, max_matches)
  }
}
