//! Immutable pack storage and atomically published snapshots.

mod manifest;
mod pack;
mod snapshot;

pub(crate) use snapshot::QueryDocumentMetadata;
pub use snapshot::{
  SnapshotReader, SnapshotStore, SnapshotWriter, StorageByteAccounting, StorageError,
};
