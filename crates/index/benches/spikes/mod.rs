use super::{CorpusFile, QueryCase, SearchOutcome, SpikeEngine, oracle_scan};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::Arc;

pub(super) fn build(files: Arc<[CorpusFile]>) -> Result<Box<dyn SpikeEngine>, Box<dyn Error>> {
  let mut bytes = HashMap::<[u8; 1], Vec<u32>>::new();
  let mut pairs = HashMap::<[u8; 2], Vec<u32>>::new();
  let mut trigrams = HashMap::<[u8; 3], Vec<u32>>::new();
  for file in files.iter() {
    let source = file.source.as_bytes();
    add_unique_postings(source.iter().map(|&byte| [byte]), file.ordinal, &mut bytes);
    add_unique_postings(
      source
        .windows(2)
        .map(|window| window.try_into().expect("pair window")),
      file.ordinal,
      &mut pairs,
    );
    add_unique_postings(
      source
        .windows(3)
        .map(|window| window.try_into().expect("trigram window")),
      file.ordinal,
      &mut trigrams,
    );
  }
  let persistent_bytes = files
    .iter()
    .map(|file| file.source.len() as u64)
    .sum::<u64>()
    + files.len() as u64 * 8
    + posting_bytes(&bytes)
    + posting_bytes(&pairs)
    + posting_bytes(&trigrams);
  Ok(Box::new(TextFirstEngine {
    files,
    bytes,
    pairs,
    trigrams,
    persistent_bytes,
  }))
}

fn add_unique_postings<const N: usize>(
  atoms: impl Iterator<Item = [u8; N]>,
  file: u32,
  postings: &mut HashMap<[u8; N], Vec<u32>>,
) {
  let mut unique = HashSet::new();
  for atom in atoms {
    unique.insert(atom);
  }
  for atom in unique {
    postings.entry(atom).or_default().push(file);
  }
}

struct TextFirstEngine {
  files: Arc<[CorpusFile]>,
  bytes: HashMap<[u8; 1], Vec<u32>>,
  pairs: HashMap<[u8; 2], Vec<u32>>,
  trigrams: HashMap<[u8; 3], Vec<u32>>,
  persistent_bytes: u64,
}

impl SpikeEngine for TextFirstEngine {
  fn name(&self) -> &'static str {
    "file_text_postings_then_parse"
  }

  fn persistent_bytes(&self) -> u64 {
    self.persistent_bytes
  }

  fn peak_rss_bytes(&self) -> u64 {
    0
  }

  fn search(
    &self,
    case: &QueryCase,
    max_matches: Option<usize>,
  ) -> Result<SearchOutcome, Box<dyn Error>> {
    let Some(required) = case.required_text else {
      return oracle_scan(&self.files, case, max_matches);
    };
    let candidate_ordinals = self.candidate_files(required.as_bytes());
    let selected = self
      .files
      .iter()
      .filter(|file| {
        file.language == case.language
          && candidate_ordinals.binary_search(&file.ordinal).is_ok()
          && file.source.contains(required)
      })
      .cloned()
      .collect::<Vec<_>>();
    oracle_scan(&selected, case, max_matches)
  }
}

impl TextFirstEngine {
  fn candidate_files(&self, text: &[u8]) -> Vec<u32> {
    match text.len() {
      0 => self.files.iter().map(|file| file.ordinal).collect(),
      1 => self.bytes.get(&[text[0]]).cloned().unwrap_or_default(),
      2 => {
        let pair: [u8; 2] = text.try_into().expect("two-byte text");
        self.pairs.get(&pair).cloned().unwrap_or_default()
      }
      _ => {
        let mut postings = text
          .windows(3)
          .filter_map(|window| {
            let trigram: [u8; 3] = window.try_into().expect("trigram text");
            self.trigrams.get(&trigram)
          })
          .collect::<Vec<_>>();
        if postings.len() != text.len() - 2 {
          return Vec::new();
        }
        postings.sort_by_key(|posting| posting.len());
        let Some(first) = postings.first() else {
          return Vec::new();
        };
        first
          .iter()
          .copied()
          .filter(|file| {
            postings[1..]
              .iter()
              .all(|posting| posting.binary_search(file).is_ok())
          })
          .collect()
      }
    }
  }
}

fn posting_bytes<const N: usize>(postings: &HashMap<[u8; N], Vec<u32>>) -> u64 {
  postings
    .values()
    .map(|files| {
      let mut previous = 0u32;
      let deltas = files
        .iter()
        .map(|&file| {
          let delta = file - previous;
          previous = file;
          varint_bytes(delta)
        })
        .sum::<u64>();
      N as u64 + 4 + deltas
    })
    .sum()
}

fn varint_bytes(mut value: u32) -> u64 {
  let mut bytes = 1;
  while value >= 0x80 {
    value >>= 7;
    bytes += 1;
  }
  bytes
}
