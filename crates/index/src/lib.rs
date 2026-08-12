//! Database-independent domain types for persistent CST indexing.
//!
//! This crate is the embedded kernel boundary for persistent ast-grep search.
//! Its public API uses snapshot-bound ordinals and owned result data so callers
//! can attach filesystem, database, or service metadata without introducing
//! those concerns into the kernel.

#![deny(missing_docs)]

mod error;
mod ids;
mod query;
mod request;
mod result;

pub use error::IndexError;
pub use ids::{
  ContentHash, DocumentId, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey, NodeOrdinal,
  RepositoryId, Snapshot, SnapshotId,
};
pub use query::{FileScope, FileSet};
pub use request::{
  CancellationToken, CandidateDomain, PlanStep, ProjectionKind, SearchLimits, SearchPlan,
  SearchRequest,
};
pub use result::{
  ByteRange, CaptureRecord, CompletionStatus, CompletionSummary, LabelRecord, LimitKind,
  MatchCoordinates, MatchRecord, MetavariableValue, SearchItem, SearchMetrics,
};
