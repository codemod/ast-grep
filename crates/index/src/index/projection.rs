use super::postings::{
  DocumentCoordinate, DocumentPosting, FilePosting, NodeCoordinate, NodePosting, PostingSet,
};
use super::stats::ProjectionStats;
use crate::document::IndexedDoc;
use crate::document::arena::NONE;
use crate::format::checksum;
use crate::query::{DocumentCandidates, FileCandidates, NodeCandidates, RelationTraversal};
use crate::{FileOrdinal, LanguageKey, NodeOrdinal, SnapshotId};
use ast_grep_core::language::Language;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use thiserror::Error;

const MAGIC: &[u8; 8] = b"SGCSTPRJ";
const CODEC_VERSION: u16 = 1;
const HEADER_LEN: usize = 52;
const MAX_PROJECTION_BYTES: usize = 1 << 30;

/// Current semantic schema of rebuildable projection blocks.
pub const PROJECTION_SCHEMA_VERSION: u16 = 1;

/// Snapshot and coverage identity embedded in every persisted projection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectionBinding {
  schema_version: u16,
  snapshot: SnapshotId,
  generation: u64,
  language: LanguageKey,
  coverage: Vec<FileOrdinal>,
}

impl ProjectionBinding {
  /// Returns the projection schema version.
  pub const fn schema_version(&self) -> u16 {
    self.schema_version
  }

  /// Returns the snapshot identity.
  pub const fn snapshot(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the immutable snapshot generation.
  pub const fn generation(&self) -> u64 {
    self.generation
  }

  /// Returns the language whose runtime kind IDs are used by this block.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the declared file coverage in ascending ordinal order.
  pub fn coverage(&self) -> &[FileOrdinal] {
    &self.coverage
  }

  pub(crate) fn validate_complete(
    &self,
    snapshot: SnapshotId,
    generation: u64,
    language: &LanguageKey,
    expected_coverage: &[FileOrdinal],
  ) -> Result<(), ProjectionError> {
    if self.schema_version != PROJECTION_SCHEMA_VERSION {
      return Err(ProjectionError::SchemaMismatch {
        expected: PROJECTION_SCHEMA_VERSION,
        actual: self.schema_version,
      });
    }
    if self.snapshot != snapshot {
      return Err(ProjectionError::SnapshotMismatch {
        expected: snapshot,
        actual: self.snapshot,
      });
    }
    if self.generation != generation {
      return Err(ProjectionError::GenerationMismatch {
        expected: generation,
        actual: self.generation,
      });
    }
    if &self.language != language {
      return Err(ProjectionError::LanguageMismatch {
        expected: language.clone(),
        actual: self.language.clone(),
      });
    }
    if self.coverage != expected_coverage {
      return Err(ProjectionError::PartialCoverage {
        expected: expected_coverage.len() as u32,
        actual: self.coverage.len() as u32,
      });
    }
    Ok(())
  }
}

/// A checked projection failure. Callers can fall back only for [`ProjectionAvailability::Missing`].
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ProjectionError {
  /// The projection block has the wrong magic bytes.
  #[error("invalid projection magic")]
  BadMagic,
  /// The projection codec version is not supported.
  #[error("unsupported projection codec version {0}")]
  UnsupportedVersion(u16),
  /// The projection ended before its declared payload was complete.
  #[error("truncated projection data")]
  Truncated,
  /// The projection payload checksum does not match.
  #[error("projection checksum mismatch")]
  ChecksumMismatch,
  /// A defensive projection size limit was exceeded.
  #[error("projection size limit exceeded")]
  LimitExceeded,
  /// The decoded projection violates a structural invariant.
  #[error("invalid projection data: {0}")]
  InvalidData(&'static str),
  /// Posting algebra was attempted across unequal coordinate universes.
  #[error("posting sets belong to different coordinate universes")]
  DomainMismatch,
  /// A coordinate is not part of this projection's declared domain.
  #[error("coordinate is outside the projection domain")]
  CoordinateOutsideDomain,
  /// The schema recorded by the projection is incompatible.
  #[error("projection schema mismatch: expected {expected}, found {actual}")]
  SchemaMismatch {
    /// Required schema.
    expected: u16,
    /// Encoded schema.
    actual: u16,
  },
  /// The projection belongs to another snapshot.
  #[error("projection snapshot mismatch: expected {expected}, found {actual}")]
  SnapshotMismatch {
    /// Required snapshot.
    expected: SnapshotId,
    /// Encoded snapshot.
    actual: SnapshotId,
  },
  /// The projection belongs to another snapshot generation.
  #[error("projection generation mismatch: expected {expected}, found {actual}")]
  GenerationMismatch {
    /// Required generation.
    expected: u64,
    /// Encoded generation.
    actual: u64,
  },
  /// The projection uses another language's runtime kind domain.
  #[error("projection language mismatch: expected {expected}, found {actual}")]
  LanguageMismatch {
    /// Required language.
    expected: LanguageKey,
    /// Encoded language.
    actual: LanguageKey,
  },
  /// A projection requested as complete does not cover exactly the snapshot's language files.
  #[error("partial projection coverage: expected {expected} files, found {actual}")]
  PartialCoverage {
    /// Expected file count.
    expected: u32,
    /// Declared file count.
    actual: u32,
  },
}

/// Whether a rebuildable projection exists for a pinned snapshot.
#[derive(Clone, Debug)]
pub enum ProjectionAvailability {
  /// No block exists; query execution must conservatively traverse canonical arenas.
  Missing,
  /// A complete, checked projection is available.
  Available(Box<ProjectionIndex>),
}

/// Whether a structural relation is limited to a neighbor or may traverse fully.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StructuralDistance {
  /// Only an immediate parent, child, or sibling.
  Neighbor,
  /// Every ancestor, descendant, or sibling in the requested direction.
  Unbounded,
}

impl From<RelationTraversal> for StructuralDistance {
  fn from(value: RelationTraversal) -> Self {
    match value {
      RelationTraversal::Neighbor => Self::Neighbor,
      RelationTraversal::Unbounded => Self::Unbounded,
    }
  }
}

#[derive(Clone, Debug)]
struct DocumentRecord {
  coordinate: DocumentCoordinate,
  first_node: u32,
  node_count: u32,
}

#[derive(Clone, Debug)]
struct NodeRecord {
  coordinate: NodeCoordinate,
  runtime_kind: u16,
  parent: Option<u32>,
  subtree_end: u32,
  previous_sibling: Option<u32>,
  next_sibling: Option<u32>,
  previous_observable: Option<u32>,
  next_observable: Option<u32>,
  previous_all_start: Option<u32>,
  next_all_start: Option<u32>,
}

#[derive(Clone, Debug)]
struct PostingRecord {
  atom: Vec<u8>,
  files: Vec<FileOrdinal>,
}

#[derive(Clone, Debug)]
struct KindPostingRecord {
  runtime_kind: u16,
  nodes: Vec<u32>,
}

#[derive(Clone, Debug)]
struct ProjectionPayload {
  binding: ProjectionBinding,
  documents: Vec<DocumentRecord>,
  nodes: Vec<NodeRecord>,
  kinds: Vec<KindPostingRecord>,
  bytes: Vec<PostingRecord>,
  pairs: Vec<PostingRecord>,
  trigrams: Vec<PostingRecord>,
}

/// Builder for one language-bound projection block.
pub struct ProjectionBuilder {
  snapshot: SnapshotId,
  generation: u64,
  language: LanguageKey,
  coverage: BTreeSet<FileOrdinal>,
  documents: Vec<DocumentRecord>,
  nodes: Vec<NodeRecord>,
  kinds: BTreeMap<u16, BTreeSet<u32>>,
  bytes: BTreeMap<[u8; 1], BTreeSet<FileOrdinal>>,
  pairs: BTreeMap<[u8; 2], BTreeSet<FileOrdinal>>,
  trigrams: BTreeMap<[u8; 3], BTreeSet<FileOrdinal>>,
}

impl ProjectionBuilder {
  /// Starts a projection bound to one immutable snapshot generation and language.
  pub fn new(snapshot: SnapshotId, generation: u64, language: LanguageKey) -> Self {
    Self {
      snapshot,
      generation,
      language,
      coverage: BTreeSet::new(),
      documents: Vec::new(),
      nodes: Vec::new(),
      kinds: BTreeMap::new(),
      bytes: BTreeMap::new(),
      pairs: BTreeMap::new(),
      trigrams: BTreeMap::new(),
    }
  }

  /// Indexes exact UTF-8 bytes once at file granularity and declares that file covered.
  pub fn add_file_source(&mut self, file: FileOrdinal, source: &str) {
    self.coverage.insert(file);
    let source = source.as_bytes();
    for &byte in source {
      self.bytes.entry([byte]).or_default().insert(file);
    }
    for pair in source.windows(2) {
      self
        .pairs
        .entry(pair.try_into().expect("two-byte window"))
        .or_default()
        .insert(file);
    }
    for trigram in source.windows(3) {
      self
        .trigrams
        .entry(trigram.try_into().expect("three-byte window"))
        .or_default()
        .insert(file);
    }
  }

  /// Adds exact kind and preorder structural data for one persistent document.
  pub fn add_document<L: Language>(
    &mut self,
    file: FileOrdinal,
    document: &IndexedDoc<L>,
  ) -> Result<(), ProjectionError> {
    if document.parse_identity().language_key() != self.language.as_str() {
      return Err(ProjectionError::LanguageMismatch {
        expected: self.language.clone(),
        actual: LanguageKey::new(document.parse_identity().language_key()),
      });
    }
    if !self.coverage.contains(&file) {
      return Err(ProjectionError::InvalidData(
        "document file has no indexed source",
      ));
    }
    let coordinate = DocumentCoordinate::new(file, document.document_ordinal());
    if self
      .documents
      .iter()
      .any(|record| record.coordinate == coordinate)
    {
      return Err(ProjectionError::InvalidData(
        "duplicate document coordinate",
      ));
    }
    let first_node = u32::try_from(self.nodes.len()).map_err(|_| ProjectionError::LimitExceeded)?;
    let node_count =
      u32::try_from(document.arena.nodes.len()).map_err(|_| ProjectionError::LimitExceeded)?;
    self.documents.push(DocumentRecord {
      coordinate,
      first_node,
      node_count,
    });
    for (local, packed) in document.arena.nodes.iter().enumerate() {
      let local = u32::try_from(local).map_err(|_| ProjectionError::LimitExceeded)?;
      let rank = first_node
        .checked_add(local)
        .ok_or(ProjectionError::LimitExceeded)?;
      let parent = (packed.parent_delta != 0).then_some(rank - packed.parent_delta);
      let global = |ordinal| {
        if ordinal == NONE {
          Ok(None)
        } else {
          first_node
            .checked_add(ordinal)
            .map(Some)
            .ok_or(ProjectionError::LimitExceeded)
        }
      };
      let previous_sibling = global(packed.previous_sibling)?;
      let next_sibling = global(packed.next_sibling)?;
      let previous_observable = global(packed.previous_observable)?;
      let next_observable = global(packed.next_observable)?;
      let previous_all_start = global(packed.previous_all_start)?;
      let next_all_start = global(packed.next_all_start)?;
      let runtime_kind = document.arena.kinds[packed.kind as usize].runtime_id;
      self.kinds.entry(runtime_kind).or_default().insert(rank);
      self.nodes.push(NodeRecord {
        coordinate: NodeCoordinate::new(file, document.document_ordinal(), NodeOrdinal::new(local)),
        runtime_kind,
        parent,
        subtree_end: first_node
          .checked_add(packed.subtree_end)
          .ok_or(ProjectionError::LimitExceeded)?,
        previous_sibling,
        next_sibling,
        previous_observable,
        next_observable,
        previous_all_start,
        next_all_start,
      });
    }
    Ok(())
  }

  /// Finishes and validates the immutable projection.
  pub fn finish(self) -> Result<ProjectionIndex, ProjectionError> {
    let payload = ProjectionPayload {
      binding: ProjectionBinding {
        schema_version: PROJECTION_SCHEMA_VERSION,
        snapshot: self.snapshot,
        generation: self.generation,
        language: self.language,
        coverage: self.coverage.into_iter().collect(),
      },
      documents: self.documents,
      nodes: self.nodes,
      kinds: self
        .kinds
        .into_iter()
        .map(|(runtime_kind, nodes)| KindPostingRecord {
          runtime_kind,
          nodes: nodes.into_iter().collect(),
        })
        .collect(),
      bytes: posting_records(self.bytes),
      pairs: posting_records(self.pairs),
      trigrams: posting_records(self.trigrams),
    };
    ProjectionIndex::from_payload(payload)
  }
}

fn posting_records<const N: usize>(
  postings: BTreeMap<[u8; N], BTreeSet<FileOrdinal>>,
) -> Vec<PostingRecord> {
  postings
    .into_iter()
    .map(|(atom, files)| PostingRecord {
      atom: atom.to_vec(),
      files: files.into_iter().collect(),
    })
    .collect()
}

/// Exact rebuildable postings and structural columns for one language.
#[derive(Clone, Debug)]
pub struct ProjectionIndex {
  payload: ProjectionPayload,
  file_universe: Arc<[FileOrdinal]>,
  document_universe: Arc<[DocumentCoordinate]>,
  node_universe: Arc<[NodeCoordinate]>,
  kind_postings: BTreeMap<u16, Vec<u32>>,
  byte_postings: BTreeMap<[u8; 1], Vec<FileOrdinal>>,
  pair_postings: BTreeMap<[u8; 2], Vec<FileOrdinal>>,
  trigram_postings: BTreeMap<[u8; 3], Vec<FileOrdinal>>,
  stats: ProjectionStats,
}

impl ProjectionIndex {
  fn from_payload(payload: ProjectionPayload) -> Result<Self, ProjectionError> {
    validate_payload(&payload)?;
    let file_universe: Arc<[FileOrdinal]> = payload.binding.coverage.clone().into();
    let document_universe: Arc<[DocumentCoordinate]> = payload
      .documents
      .iter()
      .map(|record| record.coordinate)
      .collect::<Vec<_>>()
      .into();
    let node_universe: Arc<[NodeCoordinate]> = payload
      .nodes
      .iter()
      .map(|record| record.coordinate)
      .collect::<Vec<_>>()
      .into();
    let kind_postings: BTreeMap<_, _> = payload
      .kinds
      .iter()
      .map(|record| (record.runtime_kind, record.nodes.clone()))
      .collect();
    let byte_postings = posting_map::<1>(&payload.bytes);
    let pair_postings = posting_map::<2>(&payload.pairs);
    let trigram_postings = posting_map::<3>(&payload.trigrams);
    let kind_cardinalities = payload
      .kinds
      .iter()
      .map(|posting| (posting.runtime_kind, posting.nodes.len() as u32))
      .collect();
    let posting_entries = payload
      .kinds
      .iter()
      .map(|posting| posting.nodes.len() as u64)
      .chain(
        payload
          .bytes
          .iter()
          .map(|posting| posting.files.len() as u64),
      )
      .chain(
        payload
          .pairs
          .iter()
          .map(|posting| posting.files.len() as u64),
      )
      .chain(
        payload
          .trigrams
          .iter()
          .map(|posting| posting.files.len() as u64),
      )
      .sum();
    let stats = ProjectionStats {
      file_count: payload.binding.coverage.len() as u32,
      document_count: payload.documents.len() as u32,
      node_count: payload.nodes.len() as u32,
      kind_cardinalities,
      trigram_count: payload.trigrams.len() as u32,
      posting_entries,
    };
    Ok(Self {
      payload,
      file_universe,
      document_universe,
      node_universe,
      kind_postings,
      byte_postings,
      pair_postings,
      trigram_postings,
      stats,
    })
  }

  /// Decodes and validates a versioned projection block.
  pub fn decode(bytes: &[u8]) -> Result<Self, ProjectionError> {
    let header = bytes.get(..HEADER_LEN).ok_or(ProjectionError::Truncated)?;
    if &header[..8] != MAGIC {
      return Err(ProjectionError::BadMagic);
    }
    let version = u16::from_le_bytes(header[8..10].try_into().expect("fixed range"));
    if version != CODEC_VERSION {
      return Err(ProjectionError::UnsupportedVersion(version));
    }
    if header[10..12] != [0, 0] {
      return Err(ProjectionError::InvalidData("non-zero codec flags"));
    }
    let payload_len = u64::from_le_bytes(header[12..20].try_into().expect("fixed range"));
    let payload_len = usize::try_from(payload_len).map_err(|_| ProjectionError::LimitExceeded)?;
    if payload_len > MAX_PROJECTION_BYTES {
      return Err(ProjectionError::LimitExceeded);
    }
    let payload = bytes
      .get(HEADER_LEN..HEADER_LEN.saturating_add(payload_len))
      .filter(|_| bytes.len() == HEADER_LEN + payload_len)
      .ok_or(ProjectionError::Truncated)?;
    let expected: [u8; 32] = header[20..52].try_into().expect("fixed range");
    if checksum::digest(payload) != expected {
      return Err(ProjectionError::ChecksumMismatch);
    }
    let payload = decode_payload(payload)?;
    Self::from_payload(payload)
  }

  /// Encodes a deterministic, checksummed projection block.
  pub fn encode(&self) -> Vec<u8> {
    self
      .try_encode()
      .expect("projection exceeds the persistent codec limit")
  }

  /// Encodes a projection only if it is small enough to be reopened safely.
  pub fn try_encode(&self) -> Result<Vec<u8>, ProjectionError> {
    self.encode_with_limit(MAX_PROJECTION_BYTES)
  }

  fn encode_with_limit(&self, max_payload_bytes: usize) -> Result<Vec<u8>, ProjectionError> {
    let payload = encode_payload(&self.payload);
    if payload.len() > max_payload_bytes {
      return Err(ProjectionError::LimitExceeded);
    }
    let mut encoded = Vec::with_capacity(HEADER_LEN + payload.len());
    encoded.extend_from_slice(MAGIC);
    encoded.extend_from_slice(&CODEC_VERSION.to_le_bytes());
    encoded.extend_from_slice(&0u16.to_le_bytes());
    encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    encoded.extend_from_slice(&checksum::digest(&payload));
    encoded.extend_from_slice(&payload);
    Ok(encoded)
  }

  /// Returns the snapshot/generation/language/coverage binding.
  pub const fn binding(&self) -> &ProjectionBinding {
    &self.payload.binding
  }

  /// Returns cardinalities used by later cost planning.
  pub const fn stats(&self) -> &ProjectionStats {
    &self.stats
  }

  /// Returns the standalone encoded payload size for storage accounting.
  pub fn encoded_bytes(&self) -> u64 {
    let payload_bytes = encode_payload(&self.payload).len();
    u64::try_from(HEADER_LEN.saturating_add(payload_bytes)).unwrap_or(u64::MAX)
  }

  /// Returns all files in the projection domain.
  pub fn all_files(&self) -> FilePosting {
    FilePosting(PostingSet::all(Arc::clone(&self.file_universe)))
  }

  /// Returns all documents in the projection domain.
  pub fn all_documents(&self) -> DocumentPosting {
    DocumentPosting(PostingSet::all(Arc::clone(&self.document_universe)))
  }

  /// Returns all nodes in the projection domain.
  pub fn all_nodes(&self) -> NodePosting {
    NodePosting(PostingSet::all(Arc::clone(&self.node_universe)))
  }

  /// Creates a checked posting over this projection's file domain.
  pub fn file_posting(
    &self,
    files: impl IntoIterator<Item = FileOrdinal>,
  ) -> Result<FilePosting, ProjectionError> {
    let values: Vec<_> = files.into_iter().collect();
    if values
      .iter()
      .any(|value| self.file_universe.binary_search(value).is_err())
    {
      return Err(ProjectionError::CoordinateOutsideDomain);
    }
    Ok(FilePosting(PostingSet::new(
      Arc::clone(&self.file_universe),
      values,
    )))
  }

  /// Creates a checked posting over this projection's document domain.
  pub fn document_posting(
    &self,
    documents: impl IntoIterator<Item = DocumentCoordinate>,
  ) -> Result<DocumentPosting, ProjectionError> {
    let values: Vec<_> = documents.into_iter().collect();
    if values
      .iter()
      .any(|value| self.document_universe.binary_search(value).is_err())
    {
      return Err(ProjectionError::CoordinateOutsideDomain);
    }
    Ok(DocumentPosting(PostingSet::new(
      Arc::clone(&self.document_universe),
      values,
    )))
  }

  /// Creates a checked posting over this projection's node domain.
  pub fn node_posting(
    &self,
    nodes: impl IntoIterator<Item = NodeCoordinate>,
  ) -> Result<NodePosting, ProjectionError> {
    let values: Vec<_> = nodes.into_iter().collect();
    if values
      .iter()
      .any(|value| self.node_universe.binary_search(value).is_err())
    {
      return Err(ProjectionError::CoordinateOutsideDomain);
    }
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      values,
    )))
  }

  /// Looks up exact runtime-kind postings in this projection's language domain.
  pub fn kind_nodes(&self, runtime_kind: u16) -> NodePosting {
    let values = self
      .kind_postings
      .get(&runtime_kind)
      .into_iter()
      .flatten()
      .map(|&rank| self.node_universe[rank as usize]);
    NodePosting(PostingSet::new(Arc::clone(&self.node_universe), values))
  }

  /// Returns a sound file superset for one proven-required UTF-8 literal.
  ///
  /// Empty literals widen to all files. One- and two-byte literals use exact
  /// byte/pair presence postings, including two-byte Unicode scalar values.
  pub fn required_text_files(&self, literal: &str) -> FilePosting {
    let bytes = literal.as_bytes();
    match bytes.len() {
      0 => self.all_files(),
      1 => self.files_for_atom(self.byte_postings.get(&[bytes[0]])),
      2 => self.files_for_atom(self.pair_postings.get(&[bytes[0], bytes[1]])),
      _ => {
        let mut windows = bytes.windows(3);
        let first: [u8; 3] = windows.next().expect("length checked").try_into().unwrap();
        let mut posting = self.files_for_atom(self.trigram_postings.get(&first));
        for window in windows {
          let atom: [u8; 3] = window.try_into().expect("three-byte window");
          let next = self.files_for_atom(self.trigram_postings.get(&atom));
          posting = posting
            .intersection(&next)
            .expect("projection postings share one universe");
        }
        posting
      }
    }
  }

  fn files_for_atom(&self, posting: Option<&Vec<FileOrdinal>>) -> FilePosting {
    FilePosting(PostingSet::new(
      Arc::clone(&self.file_universe),
      posting.into_iter().flatten().copied(),
    ))
  }

  /// Lifts files monotonically to every document in those files.
  pub fn files_to_documents(
    &self,
    files: &FilePosting,
  ) -> Result<DocumentPosting, ProjectionError> {
    ensure_universe(files.0.universe(), &self.file_universe)?;
    let selected: BTreeSet<_> = files.iter().collect();
    Ok(DocumentPosting(PostingSet::new(
      Arc::clone(&self.document_universe),
      self
        .document_universe
        .iter()
        .copied()
        .filter(|coordinate| selected.contains(&coordinate.file())),
    )))
  }

  /// Lifts documents monotonically to every node in those documents.
  pub fn documents_to_nodes(
    &self,
    documents: &DocumentPosting,
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(documents.0.universe(), &self.document_universe)?;
    let selected: BTreeSet<_> = documents.iter().collect();
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      self.node_universe.iter().copied().filter(|coordinate| {
        selected.contains(&DocumentCoordinate::new(
          coordinate.file(),
          coordinate.document(),
        ))
      }),
    )))
  }

  /// Lifts files directly to every node in those files.
  pub fn files_to_nodes(&self, files: &FilePosting) -> Result<NodePosting, ProjectionError> {
    self.documents_to_nodes(&self.files_to_documents(files)?)
  }

  /// Converts nodes monotonically to their containing documents.
  pub fn nodes_to_documents(
    &self,
    nodes: &NodePosting,
  ) -> Result<DocumentPosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    let coordinates = nodes
      .iter()
      .map(|coordinate| DocumentCoordinate::new(coordinate.file(), coordinate.document()));
    Ok(DocumentPosting(PostingSet::new(
      Arc::clone(&self.document_universe),
      coordinates,
    )))
  }

  /// Converts documents monotonically to their containing files.
  pub fn documents_to_files(
    &self,
    documents: &DocumentPosting,
  ) -> Result<FilePosting, ProjectionError> {
    ensure_universe(documents.0.universe(), &self.document_universe)?;
    Ok(FilePosting(PostingSet::new(
      Arc::clone(&self.file_universe),
      documents.iter().map(DocumentCoordinate::file),
    )))
  }

  /// Converts nodes monotonically to their containing files.
  pub fn nodes_to_files(&self, nodes: &NodePosting) -> Result<FilePosting, ProjectionError> {
    self.documents_to_files(&self.nodes_to_documents(nodes)?)
  }

  /// Expands nodes to descendants without crossing a persistent document domain.
  pub fn descendants(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    self.expand(nodes, |rank, records, selected| match distance {
      StructuralDistance::Neighbor => {
        selected.extend(
          records
            .iter()
            .enumerate()
            .filter_map(|(candidate, record)| {
              (record.parent == Some(rank)).then_some(candidate as u32)
            }),
        );
      }
      StructuralDistance::Unbounded => {
        selected.extend(rank + 1..records[rank as usize].subtree_end)
      }
    })
  }

  /// Expands nodes to ancestors without crossing a persistent document domain.
  pub fn ancestors(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    self.expand(nodes, |rank, records, selected| {
      let mut parent = records[rank as usize].parent;
      while let Some(current) = parent {
        selected.insert(current);
        if distance == StructuralDistance::Neighbor {
          break;
        }
        parent = records[current as usize].parent;
      }
    })
  }

  /// Expands nodes to following siblings without crossing a parent/document domain.
  pub fn following_siblings(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    self.siblings(
      nodes,
      distance,
      |record| record.next_observable,
      |record| record.next_all_start,
      |record| record.next_sibling,
    )
  }

  /// Expands nodes to preceding siblings without crossing a parent/document domain.
  pub fn preceding_siblings(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    self.siblings(
      nodes,
      distance,
      |record| record.previous_observable,
      |record| record.previous_all_start,
      |record| record.previous_sibling,
    )
  }

  fn siblings(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
    neighbor: impl Fn(&NodeRecord) -> Option<u32>,
    all_start: impl Fn(&NodeRecord) -> Option<u32>,
    raw_next: impl Fn(&NodeRecord) -> Option<u32>,
  ) -> Result<NodePosting, ProjectionError> {
    self.expand(nodes, |rank, records, selected| {
      let mut sibling = match distance {
        StructuralDistance::Neighbor => neighbor(&records[rank as usize]),
        StructuralDistance::Unbounded => all_start(&records[rank as usize]),
      };
      while let Some(current) = sibling {
        selected.insert(current);
        if distance == StructuralDistance::Neighbor {
          break;
        }
        sibling = raw_next(&records[current as usize]);
      }
    })
  }

  fn expand(
    &self,
    nodes: &NodePosting,
    expand: impl Fn(u32, &[NodeRecord], &mut BTreeSet<u32>),
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    let mut selected = BTreeSet::new();
    for rank in nodes.0.ranks() {
      expand(rank, &self.payload.nodes, &mut selected);
    }
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      selected
        .into_iter()
        .map(|rank| self.node_universe[rank as usize]),
    )))
  }

  /// Evaluates proven kind/text/pattern/structural atoms as conservative candidates.
  /// Unsupported predicates widen to the applicable universe.
  pub fn candidate_nodes(
    &self,
    candidates: &NodeCandidates,
  ) -> Result<NodePosting, ProjectionError> {
    match candidates {
      NodeCandidates::All
      | NodeCandidates::Unknown
      | NodeCandidates::Range(_)
      | NodeCandidates::NthChild { .. } => Ok(self.all_nodes()),
      NodeCandidates::None => Ok(NodePosting(PostingSet::empty(Arc::clone(
        &self.node_universe,
      )))),
      NodeCandidates::FromDocuments(documents) => {
        let documents = self.candidate_documents(documents)?;
        self.documents_to_nodes(&documents)
      }
      NodeCandidates::Kind(kind) => Ok(self.kind_nodes(*kind)),
      NodeCandidates::Inside {
        outer, traversal, ..
      } => self.descendants(&self.candidate_nodes(outer)?, (*traversal).into()),
      NodeCandidates::Has {
        inner, traversal, ..
      } => self.ancestors(&self.candidate_nodes(inner)?, (*traversal).into()),
      NodeCandidates::Precedes { later, traversal } => {
        self.preceding_siblings(&self.candidate_nodes(later)?, (*traversal).into())
      }
      NodeCandidates::Follows { former, traversal } => {
        self.following_siblings(&self.candidate_nodes(former)?, (*traversal).into())
      }
      NodeCandidates::Intersect(parts) => {
        let mut postings = parts
          .iter()
          .map(|part| self.candidate_nodes(part))
          .collect::<Result<Vec<_>, _>>()?;
        postings.sort_by_key(NodePosting::len);
        let mut result = self.all_nodes();
        for posting in postings {
          result = result.intersection(&posting)?;
          if result.is_empty() {
            break;
          }
        }
        Ok(result)
      }
      NodeCandidates::Union(parts) => {
        let mut postings = parts
          .iter()
          .map(|part| self.candidate_nodes(part))
          .collect::<Result<Vec<_>, _>>()?;
        postings.sort_by_key(NodePosting::len);
        let mut result = NodePosting(PostingSet::empty(Arc::clone(&self.node_universe)));
        for posting in postings {
          result = result.union(&posting)?;
        }
        Ok(result)
      }
    }
  }

  fn candidate_documents(
    &self,
    candidates: &DocumentCandidates,
  ) -> Result<DocumentPosting, ProjectionError> {
    match candidates {
      DocumentCandidates::All | DocumentCandidates::Unknown => Ok(self.all_documents()),
      DocumentCandidates::None => Ok(DocumentPosting(PostingSet::empty(Arc::clone(
        &self.document_universe,
      )))),
      DocumentCandidates::FromFiles(files) => {
        self.files_to_documents(&self.candidate_files(files)?)
      }
      DocumentCandidates::Intersect(parts) => {
        let mut result = self.all_documents();
        for part in parts {
          result = result.intersection(&self.candidate_documents(part)?)?;
        }
        Ok(result)
      }
      DocumentCandidates::Union(parts) => {
        let mut result = DocumentPosting(PostingSet::empty(Arc::clone(&self.document_universe)));
        for part in parts {
          result = result.union(&self.candidate_documents(part)?)?;
        }
        Ok(result)
      }
    }
  }

  fn candidate_files(&self, candidates: &FileCandidates) -> Result<FilePosting, ProjectionError> {
    match candidates {
      FileCandidates::All | FileCandidates::Unknown => Ok(self.all_files()),
      FileCandidates::None => Ok(FilePosting(PostingSet::empty(Arc::clone(
        &self.file_universe,
      )))),
      FileCandidates::RequiredText(text) => Ok(self.required_text_files(text)),
      FileCandidates::Intersect(parts) => {
        let mut result = self.all_files();
        for part in parts {
          result = result.intersection(&self.candidate_files(part)?)?;
        }
        Ok(result)
      }
      FileCandidates::Union(parts) => {
        let mut result = FilePosting(PostingSet::empty(Arc::clone(&self.file_universe)));
        for part in parts {
          result = result.union(&self.candidate_files(part)?)?;
        }
        Ok(result)
      }
    }
  }
}

fn encode_payload(payload: &ProjectionPayload) -> Vec<u8> {
  let mut writer = BinaryWriter::default();
  writer.u16(payload.binding.schema_version);
  writer.u128(payload.binding.snapshot.get());
  writer.u64(payload.binding.generation);
  writer.bytes_with_len(payload.binding.language.as_str().as_bytes());
  writer.delta_files(&payload.binding.coverage);
  writer.len(payload.documents.len());
  for document in &payload.documents {
    writer.u32(document.coordinate.file().get());
    writer.u32(document.coordinate.document().get());
    writer.u32(document.first_node);
    writer.u32(document.node_count);
  }
  writer.len(payload.nodes.len());
  for node in &payload.nodes {
    writer.u16(node.runtime_kind);
    writer.optional_u32(node.parent);
    writer.u32(node.subtree_end);
    writer.optional_u32(node.previous_sibling);
    writer.optional_u32(node.next_sibling);
    writer.optional_u32(node.previous_observable);
    writer.optional_u32(node.next_observable);
    writer.optional_u32(node.previous_all_start);
    writer.optional_u32(node.next_all_start);
  }
  writer.len(payload.kinds.len());
  for posting in &payload.kinds {
    writer.u16(posting.runtime_kind);
    writer.delta_u32(&posting.nodes);
  }
  writer.posting_section(&payload.bytes, 1);
  writer.posting_section(&payload.pairs, 2);
  writer.posting_section(&payload.trigrams, 3);
  writer.0
}

fn decode_payload(bytes: &[u8]) -> Result<ProjectionPayload, ProjectionError> {
  let mut reader = BinaryReader::new(bytes);
  let schema_version = reader.u16()?;
  let snapshot = SnapshotId::new(reader.u128()?);
  let generation = reader.u64()?;
  let language_bytes = reader.bytes_with_len(1 << 20)?;
  let language = std::str::from_utf8(language_bytes)
    .map_err(|_| ProjectionError::InvalidData("projection language is not UTF-8"))?;
  let coverage = reader.delta_files(20_000_000)?;
  let document_count = reader.count(20_000_000)?;
  let mut documents = Vec::with_capacity(document_count);
  for _ in 0..document_count {
    documents.push(DocumentRecord {
      coordinate: DocumentCoordinate::new(
        FileOrdinal::new(reader.u32()?),
        crate::DocumentOrdinal::new(reader.u32()?),
      ),
      first_node: reader.u32()?,
      node_count: reader.u32()?,
    });
  }
  let node_count = reader.count(100_000_000)?;
  let mut nodes = Vec::with_capacity(node_count);
  let mut document_index = 0usize;
  for rank in 0..node_count {
    while documents.get(document_index).is_some_and(|document| {
      rank as u32 >= document.first_node.saturating_add(document.node_count)
    }) {
      document_index += 1;
    }
    let document = documents
      .get(document_index)
      .filter(|document| {
        rank as u32 >= document.first_node
          && (rank as u32) < document.first_node.saturating_add(document.node_count)
      })
      .ok_or(ProjectionError::InvalidData(
        "node is outside declared document ranges",
      ))?;
    nodes.push(NodeRecord {
      coordinate: NodeCoordinate::new(
        document.coordinate.file(),
        document.coordinate.document(),
        NodeOrdinal::new(rank as u32 - document.first_node),
      ),
      runtime_kind: reader.u16()?,
      parent: reader.optional_u32()?,
      subtree_end: reader.u32()?,
      previous_sibling: reader.optional_u32()?,
      next_sibling: reader.optional_u32()?,
      previous_observable: reader.optional_u32()?,
      next_observable: reader.optional_u32()?,
      previous_all_start: reader.optional_u32()?,
      next_all_start: reader.optional_u32()?,
    });
  }
  let kind_count = reader.count(u16::MAX as usize + 1)?;
  let mut kinds = Vec::with_capacity(kind_count);
  for _ in 0..kind_count {
    kinds.push(KindPostingRecord {
      runtime_kind: reader.u16()?,
      nodes: reader.delta_u32(100_000_000)?,
    });
  }
  let bytes = reader.posting_section(1, 256)?;
  let pairs = reader.posting_section(2, 65_536)?;
  let trigrams = reader.posting_section(3, 16_777_216)?;
  reader.finish()?;
  Ok(ProjectionPayload {
    binding: ProjectionBinding {
      schema_version,
      snapshot,
      generation,
      language: LanguageKey::new(language),
      coverage,
    },
    documents,
    nodes,
    kinds,
    bytes,
    pairs,
    trigrams,
  })
}

#[derive(Default)]
struct BinaryWriter(Vec<u8>);

impl BinaryWriter {
  fn u16(&mut self, value: u16) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn u32(&mut self, value: u32) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn u64(&mut self, value: u64) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn u128(&mut self, value: u128) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn len(&mut self, value: usize) {
    self.u32(u32::try_from(value).expect("projection count validated"));
  }
  fn bytes_with_len(&mut self, bytes: &[u8]) {
    self.len(bytes.len());
    self.0.extend_from_slice(bytes);
  }
  fn optional_u32(&mut self, value: Option<u32>) {
    self.u32(value.unwrap_or(u32::MAX));
  }
  fn varint(&mut self, mut value: u32) {
    while value >= 0x80 {
      self.0.push((value as u8 & 0x7f) | 0x80);
      value >>= 7;
    }
    self.0.push(value as u8);
  }
  fn delta_u32(&mut self, values: &[u32]) {
    self.len(values.len());
    let mut previous = 0u32;
    for (index, &value) in values.iter().enumerate() {
      self.varint(if index == 0 { value } else { value - previous });
      previous = value;
    }
  }
  fn delta_files(&mut self, values: &[FileOrdinal]) {
    self.delta_u32(&values.iter().map(|value| value.get()).collect::<Vec<_>>());
  }
  fn posting_section(&mut self, postings: &[PostingRecord], atom_len: usize) {
    self.len(postings.len());
    for posting in postings {
      debug_assert_eq!(posting.atom.len(), atom_len);
      self.0.extend_from_slice(&posting.atom);
      self.delta_files(&posting.files);
    }
  }
}

struct BinaryReader<'a> {
  bytes: &'a [u8],
  offset: usize,
}

impl<'a> BinaryReader<'a> {
  const fn new(bytes: &'a [u8]) -> Self {
    Self { bytes, offset: 0 }
  }
  fn take(&mut self, len: usize) -> Result<&'a [u8], ProjectionError> {
    let end = self
      .offset
      .checked_add(len)
      .ok_or(ProjectionError::LimitExceeded)?;
    let bytes = self
      .bytes
      .get(self.offset..end)
      .ok_or(ProjectionError::Truncated)?;
    self.offset = end;
    Ok(bytes)
  }
  fn u16(&mut self) -> Result<u16, ProjectionError> {
    Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
  }
  fn u32(&mut self) -> Result<u32, ProjectionError> {
    Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
  }
  fn u64(&mut self) -> Result<u64, ProjectionError> {
    Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
  }
  fn u128(&mut self) -> Result<u128, ProjectionError> {
    Ok(u128::from_le_bytes(self.take(16)?.try_into().unwrap()))
  }
  fn count(&mut self, maximum: usize) -> Result<usize, ProjectionError> {
    let count = self.u32()? as usize;
    (count <= maximum)
      .then_some(count)
      .ok_or(ProjectionError::LimitExceeded)
  }
  fn bytes_with_len(&mut self, maximum: usize) -> Result<&'a [u8], ProjectionError> {
    let len = self.count(maximum)?;
    self.take(len)
  }
  fn optional_u32(&mut self) -> Result<Option<u32>, ProjectionError> {
    let value = self.u32()?;
    Ok((value != u32::MAX).then_some(value))
  }
  fn varint(&mut self) -> Result<u32, ProjectionError> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
      let byte = self.take(1)?[0];
      if shift == 28 && byte > 0x0f {
        return Err(ProjectionError::InvalidData(
          "overflowing projection varint",
        ));
      }
      value |= u32::from(byte & 0x7f) << shift;
      if byte & 0x80 == 0 {
        return Ok(value);
      }
    }
    Err(ProjectionError::InvalidData(
      "unterminated projection varint",
    ))
  }
  fn delta_u32(&mut self, maximum: usize) -> Result<Vec<u32>, ProjectionError> {
    let count = self.count(maximum)?;
    let mut values = Vec::with_capacity(count);
    let mut previous = 0u32;
    for index in 0..count {
      let delta = self.varint()?;
      if index > 0 && delta == 0 {
        return Err(ProjectionError::InvalidData(
          "duplicate delta posting value",
        ));
      }
      let value = if index == 0 {
        delta
      } else {
        previous
          .checked_add(delta)
          .ok_or(ProjectionError::InvalidData("overflowing delta posting"))?
      };
      values.push(value);
      previous = value;
    }
    Ok(values)
  }
  fn delta_files(&mut self, maximum: usize) -> Result<Vec<FileOrdinal>, ProjectionError> {
    Ok(
      self
        .delta_u32(maximum)?
        .into_iter()
        .map(FileOrdinal::new)
        .collect(),
    )
  }
  fn posting_section(
    &mut self,
    atom_len: usize,
    maximum_atoms: usize,
  ) -> Result<Vec<PostingRecord>, ProjectionError> {
    let count = self.count(maximum_atoms)?;
    let mut postings = Vec::with_capacity(count);
    for _ in 0..count {
      postings.push(PostingRecord {
        atom: self.take(atom_len)?.to_vec(),
        files: self.delta_files(20_000_000)?,
      });
    }
    Ok(postings)
  }
  fn finish(self) -> Result<(), ProjectionError> {
    (self.offset == self.bytes.len())
      .then_some(())
      .ok_or(ProjectionError::InvalidData(
        "trailing projection payload bytes",
      ))
  }
}

fn posting_map<const N: usize>(records: &[PostingRecord]) -> BTreeMap<[u8; N], Vec<FileOrdinal>> {
  records
    .iter()
    .map(|record| {
      (
        record
          .atom
          .as_slice()
          .try_into()
          .expect("atom length validated"),
        record.files.clone(),
      )
    })
    .collect()
}

fn ensure_universe<T: Eq>(left: &Arc<[T]>, right: &Arc<[T]>) -> Result<(), ProjectionError> {
  if Arc::ptr_eq(left, right) || left == right {
    Ok(())
  } else {
    Err(ProjectionError::DomainMismatch)
  }
}

fn validate_payload(payload: &ProjectionPayload) -> Result<(), ProjectionError> {
  if payload.binding.language.as_str().len() > 1 << 20
    || payload.binding.coverage.len() > 20_000_000
    || payload.documents.len() > 20_000_000
    || payload.nodes.len() > 100_000_000
    || payload.kinds.len() > u16::MAX as usize + 1
    || payload.bytes.len() > 256
    || payload.pairs.len() > 65_536
    || payload.trigrams.len() > 16_777_216
  {
    return Err(ProjectionError::LimitExceeded);
  }
  if payload.binding.schema_version != PROJECTION_SCHEMA_VERSION {
    return Err(ProjectionError::SchemaMismatch {
      expected: PROJECTION_SCHEMA_VERSION,
      actual: payload.binding.schema_version,
    });
  }
  if !strictly_sorted(&payload.binding.coverage) {
    return Err(ProjectionError::InvalidData(
      "file coverage is not sorted and unique",
    ));
  }
  let mut expected_first = 0u32;
  let mut previous_document = None;
  for document in &payload.documents {
    if !payload
      .binding
      .coverage
      .contains(&document.coordinate.file())
    {
      return Err(ProjectionError::InvalidData(
        "document is outside file coverage",
      ));
    }
    if previous_document.is_some_and(|previous| previous >= document.coordinate) {
      return Err(ProjectionError::InvalidData(
        "documents are not sorted and unique",
      ));
    }
    if document.first_node != expected_first || document.node_count == 0 {
      return Err(ProjectionError::InvalidData(
        "invalid document node coverage",
      ));
    }
    expected_first = expected_first
      .checked_add(document.node_count)
      .ok_or(ProjectionError::LimitExceeded)?;
    previous_document = Some(document.coordinate);
  }
  if expected_first as usize != payload.nodes.len() {
    return Err(ProjectionError::InvalidData(
      "documents do not cover all nodes",
    ));
  }
  for (rank, node) in payload.nodes.iter().enumerate() {
    let rank = rank as u32;
    if node.subtree_end <= rank || node.subtree_end as usize > payload.nodes.len() {
      return Err(ProjectionError::InvalidData("invalid subtree interval"));
    }
    for related in [
      node.parent,
      node.previous_sibling,
      node.next_sibling,
      node.previous_observable,
      node.next_observable,
      node.previous_all_start,
      node.next_all_start,
    ]
    .into_iter()
    .flatten()
    {
      let related = payload
        .nodes
        .get(related as usize)
        .ok_or(ProjectionError::InvalidData("invalid structural ordinal"))?;
      if related.coordinate.file() != node.coordinate.file()
        || related.coordinate.document() != node.coordinate.document()
      {
        return Err(ProjectionError::InvalidData(
          "structural edge crosses document",
        ));
      }
    }
  }
  let mut kinds_seen = BTreeSet::new();
  for posting in &payload.kinds {
    if !kinds_seen.insert(posting.runtime_kind) || !strictly_sorted(&posting.nodes) {
      return Err(ProjectionError::InvalidData("invalid kind posting order"));
    }
    for &rank in &posting.nodes {
      if payload
        .nodes
        .get(rank as usize)
        .map(|node| node.runtime_kind)
        != Some(posting.runtime_kind)
      {
        return Err(ProjectionError::InvalidData(
          "kind posting does not match node",
        ));
      }
    }
  }
  validate_text_postings::<1>(&payload.binding.coverage, &payload.bytes)?;
  validate_text_postings::<2>(&payload.binding.coverage, &payload.pairs)?;
  validate_text_postings::<3>(&payload.binding.coverage, &payload.trigrams)?;
  Ok(())
}

fn validate_text_postings<const N: usize>(
  coverage: &[FileOrdinal],
  postings: &[PostingRecord],
) -> Result<(), ProjectionError> {
  let mut previous: Option<&[u8]> = None;
  for posting in postings {
    if posting.atom.len() != N
      || previous.is_some_and(|atom| atom >= posting.atom.as_slice())
      || !strictly_sorted(&posting.files)
    {
      return Err(ProjectionError::InvalidData("invalid text posting order"));
    }
    if posting.files.iter().any(|file| !coverage.contains(file)) {
      return Err(ProjectionError::InvalidData(
        "text posting is outside file coverage",
      ));
    }
    previous = Some(&posting.atom);
  }
  Ok(())
}

fn strictly_sorted<T: Ord>(values: &[T]) -> bool {
  values.windows(2).all(|window| window[0] < window[1])
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn checked_binary_codec_rejects_oversized_counts_before_allocating() {
    let projection = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"))
      .finish()
      .unwrap();
    let mut encoded = projection.encode();
    let coverage_count = HEADER_LEN + 2 + 16 + 8 + 4 + "typescript".len();
    encoded[coverage_count..coverage_count + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let checksum = checksum::digest(&encoded[HEADER_LEN..]);
    encoded[20..52].copy_from_slice(&checksum);

    assert_eq!(
      ProjectionIndex::decode(&encoded).unwrap_err(),
      ProjectionError::LimitExceeded
    );
  }

  #[test]
  fn checked_binary_codec_rejects_payloads_too_large_to_reopen() {
    let projection = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"))
      .finish()
      .unwrap();

    assert_eq!(
      projection.encode_with_limit(0).unwrap_err(),
      ProjectionError::LimitExceeded
    );
  }
}
