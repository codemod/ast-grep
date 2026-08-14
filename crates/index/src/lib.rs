//! Database-independent domain types for persistent CST indexing.
//!
//! This crate is the embedded kernel boundary for persistent ast-grep search.
//! Its public API uses snapshot-bound ordinals and owned result data so callers
//! can attach filesystem, database, or service metadata without introducing
//! those concerns into the kernel.

#![deny(missing_docs)]

mod discovery;
mod document;
mod error;
mod format;
mod ids;
mod index;
mod query;
mod request;
mod result;
mod rewrite;
mod storage;
mod update;

pub use discovery::{
  DiscoveredFile, DiscoveryError, DiscoveryOptions, DiscoveryReport, DiscoverySkip,
  MAX_INDEXED_FILE_BYTES, discover_files,
};
pub use document::{DocumentBuilder, IMMUTABLE_EDIT_ERROR, IndexedDoc, IndexedNode, ParseIdentity};
pub use error::IndexError;
pub use format::DocumentFormatError;
pub use ids::{
  ContentHash, DocumentId, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey, NodeOrdinal,
  RepositoryId, Snapshot, SnapshotId,
};
pub use index::{
  DocumentCoordinate, DocumentPosting, FilePosting, NodeCoordinate, NodePosting,
  PROJECTION_SCHEMA_VERSION, PostingRepresentation, ProjectionAvailability, ProjectionBinding,
  ProjectionBuilder, ProjectionError, ProjectionIndex, ProjectionRouteBuilder,
  ProjectionRouteIndex, ProjectionStats, StructuralDistance,
};
pub use query::{
  CandidatePlan, CandidatePosition, CandidateRange, DocumentCandidates, FileCandidates, FileScope,
  FileSet, NodeCandidates, PatternTerminalPath, RelationTraversal, SearchExecutor, SearchReport,
  TextJoin, compile_rule,
};
pub use request::{
  CancellationToken, CandidateDomain, PlanStep, ProjectionKind, SearchLimits, SearchPlan,
  SearchRequest,
};
pub use result::{
  ByteRange, CaptureRecord, CompletionStatus, CompletionSummary, LabelRecord, LimitKind,
  MatchCoordinates, MatchRecord, MetavariableValue, SearchItem, SearchMetrics,
};
pub use rewrite::{RewritePreflightError, with_revalidated_match};
pub use storage::{
  PreparedProjection, PreparedSource, SnapshotDocument, SnapshotFile, SnapshotReader,
  SnapshotStore, SnapshotWriter, StorageByteAccounting, StorageError,
};
pub use update::{
  FileMutation, PreparedDocument, PreparedFile, UpdateBatch, apply_updates, compact_snapshot,
  content_hash,
};
