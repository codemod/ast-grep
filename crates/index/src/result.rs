//! Owned streamed match records, execution metrics, and completion state.

use crate::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, IndexError, LanguageKey, NodeOrdinal,
  SnapshotId,
};
use serde::{Deserialize, Serialize};

/// A half-open byte range in the indexed source.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ByteRange {
  start: u32,
  end: u32,
}

impl ByteRange {
  /// Creates a validated half-open range.
  pub const fn new(start: u32, end: u32) -> Result<Self, IndexError> {
    if end < start {
      return Err(IndexError::InvalidByteRange { start, end });
    }
    Ok(Self { start, end })
  }

  /// Returns the inclusive start offset.
  pub const fn start(self) -> u32 {
    self.start
  }

  /// Returns the exclusive end offset.
  pub const fn end(self) -> u32 {
    self.end
  }

  /// Returns the byte length of this range.
  pub const fn len(self) -> u32 {
    self.end - self.start
  }

  /// Returns whether this range is empty.
  pub const fn is_empty(self) -> bool {
    self.start == self.end
  }
}

/// Snapshot, file, document, and node coordinates for one exact match.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MatchCoordinates {
  snapshot: SnapshotId,
  file_ordinal: FileOrdinal,
  file_key: FileKey,
  document_ordinal: DocumentOrdinal,
  node_ordinal: NodeOrdinal,
  language: LanguageKey,
  byte_range: ByteRange,
  indexed_content_hash: ContentHash,
}

impl MatchCoordinates {
  /// Creates a complete coordinate record.
  #[allow(clippy::too_many_arguments)]
  pub fn new(
    snapshot: SnapshotId,
    file_ordinal: FileOrdinal,
    file_key: FileKey,
    document_ordinal: DocumentOrdinal,
    node_ordinal: NodeOrdinal,
    language: LanguageKey,
    byte_range: ByteRange,
    indexed_content_hash: ContentHash,
  ) -> Self {
    Self {
      snapshot,
      file_ordinal,
      file_key,
      document_ordinal,
      node_ordinal,
      language,
      byte_range,
      indexed_content_hash,
    }
  }

  /// Returns the immutable snapshot containing the match.
  pub const fn snapshot(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the dense snapshot-local file ordinal.
  pub const fn file_ordinal(&self) -> FileOrdinal {
    self.file_ordinal
  }

  /// Returns the opaque catalog-assigned file key.
  pub const fn file_key(&self) -> FileKey {
    self.file_key
  }

  /// Returns the document ordinal within the indexed file.
  pub const fn document_ordinal(&self) -> DocumentOrdinal {
    self.document_ordinal
  }

  /// Returns the preorder node ordinal within the document.
  pub const fn node_ordinal(&self) -> NodeOrdinal {
    self.node_ordinal
  }

  /// Returns the document language.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the match's half-open byte range.
  pub const fn byte_range(&self) -> ByteRange {
    self.byte_range
  }

  /// Returns the hash of the exact source bytes searched.
  pub const fn indexed_content_hash(&self) -> ContentHash {
    self.indexed_content_hash
  }
}

/// One named metavariable capture and its indexed node coordinates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CaptureRecord {
  name: String,
  document_ordinal: DocumentOrdinal,
  node_ordinal: NodeOrdinal,
  byte_range: ByteRange,
}

impl CaptureRecord {
  /// Creates an owned capture record.
  pub fn new(
    name: impl Into<String>,
    document_ordinal: DocumentOrdinal,
    node_ordinal: NodeOrdinal,
    byte_range: ByteRange,
  ) -> Self {
    Self {
      name: name.into(),
      document_ordinal,
      node_ordinal,
      byte_range,
    }
  }

  /// Returns the metavariable name.
  pub fn name(&self) -> &str {
    &self.name
  }

  /// Returns the captured document ordinal.
  pub const fn document_ordinal(&self) -> DocumentOrdinal {
    self.document_ordinal
  }

  /// Returns the captured preorder node ordinal.
  pub const fn node_ordinal(&self) -> NodeOrdinal {
    self.node_ordinal
  }

  /// Returns the captured source range.
  pub const fn byte_range(&self) -> ByteRange {
    self.byte_range
  }
}

/// A relation label and the node to which exact matching attached it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LabelRecord {
  label: String,
  document_ordinal: DocumentOrdinal,
  node_ordinal: NodeOrdinal,
  byte_range: ByteRange,
}

impl LabelRecord {
  /// Creates an owned label record.
  pub fn new(
    label: impl Into<String>,
    document_ordinal: DocumentOrdinal,
    node_ordinal: NodeOrdinal,
    byte_range: ByteRange,
  ) -> Self {
    Self {
      label: label.into(),
      document_ordinal,
      node_ordinal,
      byte_range,
    }
  }

  /// Returns the label name.
  pub fn label(&self) -> &str {
    &self.label
  }

  /// Returns the labelled document ordinal.
  pub const fn document_ordinal(&self) -> DocumentOrdinal {
    self.document_ordinal
  }

  /// Returns the labelled preorder node ordinal.
  pub const fn node_ordinal(&self) -> NodeOrdinal {
    self.node_ordinal
  }

  /// Returns the labelled source range.
  pub const fn byte_range(&self) -> ByteRange {
    self.byte_range
  }
}

/// An owned value produced by an ast-grep metavariable transformation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MetavariableValue {
  name: String,
  value: String,
}

impl MetavariableValue {
  /// Creates an owned transformed metavariable value.
  pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
    Self {
      name: name.into(),
      value: value.into(),
    }
  }

  /// Returns the transformed metavariable's name.
  pub fn name(&self) -> &str {
    &self.name
  }

  /// Returns the owned transformed value.
  pub fn value(&self) -> &str {
    &self.value
  }
}

/// Database-neutral owned data for one exact match.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MatchRecord {
  coordinates: MatchCoordinates,
  captures: Vec<CaptureRecord>,
  labels: Vec<LabelRecord>,
  transformed_values: Vec<MetavariableValue>,
}

impl MatchRecord {
  /// Creates a match with no captures, labels, or transformed values.
  pub fn new(coordinates: MatchCoordinates) -> Self {
    Self {
      coordinates,
      captures: Vec::new(),
      labels: Vec::new(),
      transformed_values: Vec::new(),
    }
  }

  /// Appends one capture.
  pub fn with_capture(mut self, capture: CaptureRecord) -> Self {
    self.captures.push(capture);
    self
  }

  /// Appends one relation label.
  pub fn with_label(mut self, label: LabelRecord) -> Self {
    self.labels.push(label);
    self
  }

  /// Appends one owned transformed metavariable value.
  pub fn with_transformed_value(mut self, value: MetavariableValue) -> Self {
    self.transformed_values.push(value);
    self
  }

  /// Returns the match coordinates.
  pub const fn coordinates(&self) -> &MatchCoordinates {
    &self.coordinates
  }

  /// Returns named captures in matcher order.
  pub fn captures(&self) -> &[CaptureRecord] {
    &self.captures
  }

  /// Returns relation labels in matcher order.
  pub fn labels(&self) -> &[LabelRecord] {
    &self.labels
  }

  /// Returns owned transformed metavariable values.
  pub fn transformed_values(&self) -> &[MetavariableValue] {
    &self.transformed_values
  }
}

/// One item emitted by a search before its separate completion summary.
///
/// Exhaustiveness must never be inferred from iterator or channel closure;
/// callers must also receive and inspect a [`CompletionSummary`].
pub type SearchItem = Result<MatchRecord, IndexError>;

/// Actual work performed by a search.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SearchMetrics {
  /// Files whose canonical data or projections were examined.
  pub files_examined: u64,
  /// Snapshot catalog documents consulted while resolving candidate coordinates.
  #[serde(default)]
  pub catalog_documents_consulted: u64,
  /// Primary and injected documents examined.
  pub documents_examined: u64,
  /// Candidate nodes presented for exact verification.
  pub candidates_examined: u64,
  /// Indexed source and projection bytes touched.
  pub bytes_touched: u64,
  /// Exact source bytes read without decoding the canonical CST payload.
  pub source_bytes_touched: u64,
  /// Canonical CST bytes decoded for fallback verification.
  pub canonical_cst_bytes_touched: u64,
  /// Persisted structural projection bytes decoded for candidate lookup.
  #[serde(default)]
  pub projection_graph_bytes_touched: u64,
  /// Persisted text projection bytes decoded for candidate lookup.
  #[serde(default)]
  pub projection_text_bytes_touched: u64,
  /// Projection shards consulted after route-level elimination.
  #[serde(default)]
  pub projection_shards_consulted: u64,
  /// Projection shards available before route-level elimination.
  #[serde(default)]
  pub eligible_projection_shards: u64,
  /// Projection shards selected by the global route.
  #[serde(default)]
  pub routed_projection_shards: u64,
  /// Routed projection shards that produced at least one node candidate.
  #[serde(default)]
  pub projection_shards_with_candidates: u64,
  /// Projection shards that emitted at least one exact match.
  #[serde(default)]
  pub projection_shards_with_matches: u64,
  /// Nodes in the consulted, scope-filtered projection universes.
  #[serde(default)]
  pub projection_node_universe: u64,
  /// Nodes produced by projection filtering before exact verification.
  #[serde(default)]
  pub projection_candidate_nodes: u64,
  /// Root-domain candidates before negative relation filtering.
  #[serde(default)]
  pub negative_relation_input_nodes: u64,
  /// Root-domain candidates after negative relation filtering.
  #[serde(default)]
  pub negative_relation_output_nodes: u64,
  /// Negative-relation candidates that still require exact verification.
  #[serde(default)]
  pub negative_relation_unknown_nodes: u64,
  /// Exact matches emitted to the caller.
  pub matches_emitted: u64,
}

impl SearchMetrics {
  /// Returns the observed fraction of verifier candidates that became matches.
  pub fn candidate_precision(&self) -> Option<f64> {
    (self.candidates_examined != 0)
      .then(|| self.matches_emitted as f64 / self.candidates_examined as f64)
  }
}

/// Limit that stopped a non-exhaustive search.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum LimitKind {
  /// Match emission limit.
  Matches,
  /// Files-examined limit.
  FilesExamined,
  /// Candidates-examined limit.
  CandidatesExamined,
  /// Bytes-touched limit.
  BytesTouched,
}

/// Mandatory terminal state of a search.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompletionStatus {
  /// Every applicable input was examined successfully.
  Exhaustive,
  /// The caller requested cancellation.
  Canceled,
  /// A configured work limit stopped the search.
  Limited(LimitKind),
  /// A failure prevented exhaustive completion.
  Failed,
}

/// Mandatory completion data delivered separately from streamed items.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionSummary {
  status: CompletionStatus,
  metrics: SearchMetrics,
  error_count: u64,
  skipped_inputs: u64,
}

impl CompletionSummary {
  /// Records successful exhaustive completion.
  pub const fn exhaustive(metrics: SearchMetrics) -> Self {
    Self {
      status: CompletionStatus::Exhaustive,
      metrics,
      error_count: 0,
      skipped_inputs: 0,
    }
  }

  /// Records cancellation before exhaustive completion.
  pub const fn canceled(metrics: SearchMetrics, error_count: u64, skipped_inputs: u64) -> Self {
    Self {
      status: CompletionStatus::Canceled,
      metrics,
      error_count,
      skipped_inputs,
    }
  }

  /// Records termination at a configured limit.
  pub const fn limited(
    metrics: SearchMetrics,
    limit: LimitKind,
    error_count: u64,
    skipped_inputs: u64,
  ) -> Self {
    Self {
      status: CompletionStatus::Limited(limit),
      metrics,
      error_count,
      skipped_inputs,
    }
  }

  /// Records a failed, non-exhaustive search.
  pub const fn failed(metrics: SearchMetrics, error_count: u64, skipped_inputs: u64) -> Self {
    Self {
      status: CompletionStatus::Failed,
      metrics,
      error_count,
      skipped_inputs,
    }
  }

  /// Returns the explicit terminal state.
  pub const fn status(&self) -> &CompletionStatus {
    &self.status
  }

  /// Returns whether the search explicitly completed exhaustively.
  pub const fn is_exhaustive(&self) -> bool {
    matches!(self.status, CompletionStatus::Exhaustive)
  }

  /// Returns actual execution metrics.
  pub const fn metrics(&self) -> &SearchMetrics {
    &self.metrics
  }

  /// Returns the fraction of removable projection-node work eliminated by the index.
  ///
  /// This is available only for exhaustive searches because a limited page does
  /// not know the complete exact-match count.
  pub fn node_pruning_efficiency(&self) -> Option<f64> {
    self.is_exhaustive().then(|| {
      pruning_efficiency(
        self.metrics.projection_node_universe,
        self.metrics.projection_candidate_nodes,
        self.metrics.matches_emitted,
      )
    })
  }

  /// Returns the fraction of removable shards eliminated before verification.
  pub fn shard_pruning_efficiency(&self) -> Option<f64> {
    self.is_exhaustive().then(|| {
      pruning_efficiency(
        self.metrics.eligible_projection_shards,
        self.metrics.projection_shards_with_candidates,
        self.metrics.projection_shards_with_matches,
      )
    })
  }

  /// Returns the fraction of removable root candidates eliminated by negative relations.
  pub fn negative_relation_pruning_efficiency(&self) -> Option<f64> {
    (self.is_exhaustive() && self.metrics.negative_relation_input_nodes != 0).then(|| {
      pruning_efficiency(
        self.metrics.negative_relation_input_nodes,
        self.metrics.negative_relation_output_nodes,
        self.metrics.matches_emitted,
      )
    })
  }

  /// Returns the fraction of negative-relation inputs decided by exact index proof.
  pub fn negative_proof_coverage(&self) -> Option<f64> {
    (self.is_exhaustive() && self.metrics.negative_relation_input_nodes != 0).then(|| {
      1.0
        - self.metrics.negative_relation_unknown_nodes as f64
          / self.metrics.negative_relation_input_nodes as f64
    })
  }

  /// Returns the number of per-item or terminal errors observed.
  pub const fn error_count(&self) -> u64 {
    self.error_count
  }

  /// Returns the number of inputs deliberately skipped.
  pub const fn skipped_inputs(&self) -> u64 {
    self.skipped_inputs
  }
}

fn pruning_efficiency(universe: u64, candidates: u64, matches: u64) -> f64 {
  let removable = universe.saturating_sub(matches);
  if removable == 0 {
    return 1.0;
  }
  universe.saturating_sub(candidates) as f64 / removable as f64
}
