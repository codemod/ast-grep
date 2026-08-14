//! Rebuildable search projections over canonical persistent CST documents.

mod postings;
mod projection;
mod stats;

pub use postings::{
  DocumentCoordinate, DocumentPosting, FilePosting, NodeCoordinate, NodePosting,
  PostingRepresentation,
};
pub(crate) use projection::ProjectedDoc;
pub use projection::{
  PROJECTION_SCHEMA_VERSION, ProjectionAvailability, ProjectionBinding, ProjectionBuilder,
  ProjectionError, ProjectionIndex, ProjectionRouteBuilder, ProjectionRouteIndex,
  StructuralDistance,
};
pub use stats::ProjectionStats;
