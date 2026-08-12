//! Database-independent domain types for persistent CST indexing.
//!
//! This crate is the embedded kernel boundary for persistent ast-grep search.
//! Its public API uses snapshot-bound ordinals and owned result data so callers
//! can attach filesystem, database, or service metadata without introducing
//! those concerns into the kernel.

#![deny(missing_docs)]

mod document;
mod error;
mod format;
mod ids;
mod index;
mod query;
mod request;
mod result;
mod storage;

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
  ProjectionBuilder, ProjectionError, ProjectionIndex, ProjectionStats, StructuralDistance,
};
pub use query::{
  CandidatePlan, CandidatePosition, CandidateRange, DocumentCandidates, FileCandidates, FileScope,
  FileSet, NodeCandidates, RelationTraversal, SearchExecutor, SearchReport, compile_rule,
};
pub use request::{
  CancellationToken, CandidateDomain, PlanStep, ProjectionKind, SearchLimits, SearchPlan,
  SearchRequest,
};
pub use result::{
  ByteRange, CaptureRecord, CompletionStatus, CompletionSummary, LabelRecord, LimitKind,
  MatchCoordinates, MatchRecord, MetavariableValue, SearchItem, SearchMetrics,
};
pub use storage::{
  SnapshotReader, SnapshotStore, SnapshotWriter, StorageByteAccounting, StorageError,
};
