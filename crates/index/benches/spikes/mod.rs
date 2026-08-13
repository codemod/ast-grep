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
    let selected_files = case
      .required_text
      .map(|text| self.text.candidate_files(text.as_bytes()));
    let required_kind = case
      .required_kind
      .map(|kind| case.language.kind_to_id(kind));
    let mut candidates = BTreeMap::<u32, BTreeSet<u32>>::new();
    for graph in self.graphs.iter().filter(|graph| {
      graph.language == case.language
        && selected_files
          .as_ref()
          .is_none_or(|files| files.binary_search(&graph.ordinal).is_ok())
    }) {
      let file = &self.files[graph.ordinal as usize];
      let selected = if case.name == "find_import_usage" {
        import_usage_candidates(graph, file.source.as_bytes())
      } else {
        let positions = case
          .required_text
          .map(|text| {
            file
              .source
              .match_indices(text)
              .map(|(position, _)| position as u32)
              .collect::<Vec<_>>()
          })
          .unwrap_or_default();
        graph
          .nodes
          .iter()
          .enumerate()
          .filter(|(_, node)| required_kind.is_none_or(|kind| node.kind == kind))
          .filter(|(_, node)| {
            case
              .required_text
              .is_none_or(|text| contains_occurrence(node, &positions, text.len() as u32))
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
  trigrams: HashMap<[u8; 3], Vec<u32>>,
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
    add_unique_postings(
      source
        .windows(3)
        .map(|window| window.try_into().expect("trigram window")),
      file,
      &mut self.trigrams,
    );
  }

  fn candidate_files(&self, text: &[u8]) -> Vec<u32> {
    match text.len() {
      0 => Vec::new(),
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
        postings.first().map_or_else(Vec::new, |first| {
          first
            .iter()
            .copied()
            .filter(|file| {
              postings[1..]
                .iter()
                .all(|posting| posting.binary_search(file).is_ok())
            })
            .collect()
        })
      }
    }
  }

  fn encoded_bytes(&self) -> u64 {
    posting_bytes(&self.bytes) + posting_bytes(&self.pairs) + posting_bytes(&self.trigrams)
  }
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

fn varint_bytes(mut value: u32) -> u64 {
  let mut bytes = 1;
  while value >= 0x80 {
    value >>= 7;
    bytes += 1;
  }
  bytes
}
