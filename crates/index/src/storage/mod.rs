//! Immutable pack storage and atomically published snapshots.

mod manifest;
mod pack;
mod snapshot;

pub(crate) use manifest::ProjectionRecord;
pub(crate) use snapshot::QueryDocumentMetadata;
pub use snapshot::{
  PreparedProjection, PreparedSource, SnapshotDocument, SnapshotFile, SnapshotReader,
  SnapshotStore, SnapshotWriter, StorageByteAccounting, StorageError,
};
