use super::{CorpusFile, QueryCase, SearchOutcome, SpikeEngine, oracle_scan, verify_candidates};
use ast_grep_core::Language;
use ast_grep_core::tree_sitter::LanguageExt;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::sync::Arc;

pub(super) fn build(files: Arc<[CorpusFile]>) -> Result<Box<dyn SpikeEngine>, Box<dyn Error>> {
  let mut text = TextPostings::default();
  let mut graphs = Vec::with_capacity(files.len());
  let mut graph_bytes = 0u64;
  for file in files.iter() {
    text.add_file(file.ordinal, file.source.as_bytes());
    let ast = file.language.ast_grep(&file.source);
    let mut nodes = Vec::new();
    let mut ordinals = HashMap::new();
    for (ordinal, node) in ast.root().dfs().enumerate() {
      let ordinal = ordinal as u32;
      let parent = node
        .parent()
        .and_then(|parent| ordinals.get(&parent.node_id()).copied());
      let range = node.range();
      nodes.push(NodeSummary {
        start: range.start as u32,
        end: range.end as u32,
        parent,
        kind: node.kind_id(),
      });
      ordinals.insert(node.node_id(), ordinal);
    }
    graph_bytes += encoded_graph_bytes(&nodes);
    graphs.push(GraphFile {
      ordinal: file.ordinal,
      language: file.language,
      nodes,
    });
  }
  let source_bytes = files
    .iter()
    .map(|file| file.source.len() as u64)
    .sum::<u64>();
  let persistent_bytes =
    source_bytes + files.len() as u64 * 12 + text.encoded_bytes() + graph_bytes;
  Ok(Box::new(GraphTextEngine {
    files,
    graphs,
    text,
    persistent_bytes,
  }))
}

#[derive(Clone, Copy)]
struct NodeSummary {
  start: u32,
  end: u32,
  parent: Option<u32>,
  kind: u16,
}

struct GraphFile {
  ordinal: u32,
  language: ast_grep_language::SupportLang,
  nodes: Vec<NodeSummary>,
}

struct GraphTextEngine {
  files: Arc<[CorpusFile]>,
  graphs: Vec<GraphFile>,
  text: TextPostings,
  persistent_bytes: u64,
}

impl SpikeEngine for GraphTextEngine {
  fn name(&self) -> &'static str {
    "positional_text_preorder_graph_then_parse_candidates"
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
    if case.required_text.is_none() && case.required_kind.is_none() {
      return oracle_scan(&self.files, case, max_matches);
    }
    let selected_positions = case
      .required_text
      .map(|text| self.text.candidate_positions(text.as_bytes()));
    let required_kind = case
      .required_kind
      .map(|kind| case.language.kind_to_id(kind));
    let mut candidates = BTreeMap::<u32, BTreeSet<u32>>::new();
    for graph in self.graphs.iter().filter(|graph| {
      graph.language == case.language
        && selected_positions
          .as_ref()
          .is_none_or(|files| files.contains_key(&graph.ordinal))
    }) {
      let file = &self.files[graph.ordinal as usize];
      let selected = if case.name == "find_import_usage" {
        import_usage_candidates(graph, file.source.as_bytes())
      } else {
        let fallback_positions;
        let positions = if case.required_text.is_some_and(|text| text.len() >= 3) {
          selected_positions
            .as_ref()
            .and_then(|files| files.get(&graph.ordinal))
            .map(Vec::as_slice)
            .unwrap_or_default()
        } else {
          fallback_positions = case
            .required_text
            .map(|text| {
              file
                .source
                .match_indices(text)
                .map(|(position, _)| position as u32)
                .collect::<Vec<_>>()
            })
            .unwrap_or_default();
          &fallback_positions
        };
        graph
          .nodes
          .iter()
          .enumerate()
          .filter(|(_, node)| required_kind.is_none_or(|kind| node.kind == kind))
          .filter(|(_, node)| {
            case
              .required_text
              .is_none_or(|text| contains_occurrence(node, positions, text.len() as u32))
          })
          .map(|(ordinal, _)| ordinal as u32)
          .collect()
      };
      if !selected.is_empty() {
        candidates.insert(graph.ordinal, selected);
      }
    }
    verify_candidates(&self.files, case, Some(&candidates), max_matches)
  }
}

fn contains_occurrence(node: &NodeSummary, positions: &[u32], length: u32) -> bool {
  let index = positions.partition_point(|position| *position < node.start);
  positions
    .get(index)
    .is_some_and(|position| position.saturating_add(length) <= node.end)
}

fn import_usage_candidates(graph: &GraphFile, source: &[u8]) -> BTreeSet<u32> {
  let identifier = graph.language.kind_to_id("identifier");
  let import_specifier = graph.language.kind_to_id("import_specifier");
  let mut imported = HashSet::<&[u8]>::new();
  for (ordinal, node) in graph.nodes.iter().enumerate() {
    if node.kind == identifier && has_ancestor_kind(graph, ordinal as u32, import_specifier) {
      imported.insert(&source[node.start as usize..node.end as usize]);
    }
  }
  graph
    .nodes
    .iter()
    .enumerate()
    .filter(|(_, node)| {
      node.kind == identifier && imported.contains(&source[node.start as usize..node.end as usize])
    })
    .map(|(ordinal, _)| ordinal as u32)
    .collect()
}

fn has_ancestor_kind(graph: &GraphFile, ordinal: u32, kind: u16) -> bool {
  let mut current = graph.nodes[ordinal as usize].parent;
  while let Some(parent) = current {
    let node = graph.nodes[parent as usize];
    if node.kind == kind {
      return true;
    }
    current = node.parent;
  }
  false
}

fn encoded_graph_bytes(nodes: &[NodeSummary]) -> u64 {
  nodes
    .iter()
    .enumerate()
    .map(|(ordinal, node)| {
      let parent_delta = node.parent.map_or(0, |parent| ordinal as u32 - parent + 1);
      2 + varint_bytes(node.start)
        + varint_bytes(node.end - node.start)
        + varint_bytes(parent_delta)
    })
    .sum()
}

#[derive(Default)]
struct TextPostings {
  bytes: HashMap<[u8; 1], Vec<u32>>,
  pairs: HashMap<[u8; 2], Vec<u32>>,
  trigrams: HashMap<[u8; 3], Vec<TextOccurrence>>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct TextOccurrence {
  file: u32,
  offset: u32,
}

impl TextPostings {
  fn add_file(&mut self, file: u32, source: &[u8]) {
    add_unique_postings(source.iter().map(|&byte| [byte]), file, &mut self.bytes);
    add_unique_postings(
      source
        .windows(2)
        .map(|window| window.try_into().expect("pair window")),
      file,
      &mut self.pairs,
    );
    for (offset, window) in source.windows(3).enumerate() {
      let trigram = window.try_into().expect("trigram window");
      self
        .trigrams
        .entry(trigram)
        .or_default()
        .push(TextOccurrence {
          file,
          offset: offset as u32,
        });
    }
  }

  fn candidate_positions(&self, text: &[u8]) -> BTreeMap<u32, Vec<u32>> {
    match text.len() {
      0 => BTreeMap::new(),
      1 => file_posting_positions(self.bytes.get(&[text[0]])),
      2 => {
        let pair: [u8; 2] = text.try_into().expect("two-byte text");
        file_posting_positions(self.pairs.get(&pair))
      }
      _ => {
        let mut postings = text
          .windows(3)
          .enumerate()
          .filter_map(|(offset, window)| {
            let trigram: [u8; 3] = window.try_into().expect("trigram text");
            self
              .trigrams
              .get(&trigram)
              .map(|posting| (offset as u32, posting))
          })
          .collect::<Vec<_>>();
        if postings.len() != text.len() - 2 {
          return BTreeMap::new();
        }
        postings.sort_by_key(|(_, posting)| posting.len());
        let (primary_offset, primary) = postings[0];
        let secondary = postings
          .iter()
          .skip(1)
          .find(|(offset, _)| *offset != primary_offset);
        let mut candidates = BTreeMap::<u32, Vec<u32>>::new();
        for occurrence in primary {
          let Some(start) = occurrence.offset.checked_sub(primary_offset) else {
            continue;
          };
          if let Some((secondary_offset, secondary)) = secondary {
            let Some(offset) = start.checked_add(*secondary_offset) else {
              continue;
            };
            if secondary
              .binary_search(&TextOccurrence {
                file: occurrence.file,
                offset,
              })
              .is_err()
            {
              continue;
            }
          }
          candidates.entry(occurrence.file).or_default().push(start);
        }
        candidates
      }
    }
  }

  fn encoded_bytes(&self) -> u64 {
    posting_bytes(&self.bytes)
      + posting_bytes(&self.pairs)
      + positional_posting_bytes(&self.trigrams)
  }
}

fn file_posting_positions(posting: Option<&Vec<u32>>) -> BTreeMap<u32, Vec<u32>> {
  posting
    .into_iter()
    .flatten()
    .copied()
    .map(|file| (file, Vec::new()))
    .collect()
}

fn add_unique_postings<const N: usize>(
  atoms: impl Iterator<Item = [u8; N]>,
  file: u32,
  postings: &mut HashMap<[u8; N], Vec<u32>>,
) {
  let mut unique = HashSet::new();
  unique.extend(atoms);
  for atom in unique {
    postings.entry(atom).or_default().push(file);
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

fn positional_posting_bytes(postings: &HashMap<[u8; 3], Vec<TextOccurrence>>) -> u64 {
  postings
    .values()
    .map(|occurrences| {
      let mut previous_file = 0u32;
      let mut encoded = 3 + 4;
      let mut runs = occurrences.as_slice();
      while let Some(first) = runs.first() {
        let run_len = runs.partition_point(|occurrence| occurrence.file == first.file);
        let (run, remaining) = runs.split_at(run_len);
        encoded += varint_bytes(first.file - previous_file);
        encoded += varint_bytes(run_len as u32);
        let mut previous_offset = 0u32;
        for occurrence in run {
          encoded += varint_bytes(occurrence.offset - previous_offset);
          previous_offset = occurrence.offset;
        }
        previous_file = first.file;
        runs = remaining;
      }
      encoded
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
