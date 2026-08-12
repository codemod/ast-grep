//! Typed failures exposed by the index kernel.

use crate::{FileOrdinal, LanguageKey, SnapshotId};
use thiserror::Error;

/// A failure produced while validating or using index domain values.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[non_exhaustive]
pub enum IndexError {
  /// A value created for one immutable snapshot was used with another.
  #[error("scope belongs to snapshot {expected}, not snapshot {actual}")]
  SnapshotMismatch {
    /// Snapshot to which the value is bound.
    expected: SnapshotId,
    /// Snapshot supplied by the caller.
    actual: SnapshotId,
  },

  /// A file ordinal is outside its snapshot's dense file universe.
  #[error(
    "file ordinal {ordinal} is outside snapshot {snapshot}, which contains {file_count} files"
  )]
  InvalidFileOrdinal {
    /// Snapshot whose file universe was checked.
    snapshot: SnapshotId,
    /// Invalid ordinal.
    ordinal: FileOrdinal,
    /// Number of valid dense ordinals in the snapshot.
    file_count: u32,
  },

  /// Two descriptions of the same snapshot disagree about its file universe.
  #[error(
    "snapshot {snapshot} file count changed from {expected_file_count} to {actual_file_count}"
  )]
  SnapshotFileCountMismatch {
    /// Snapshot with inconsistent metadata.
    snapshot: SnapshotId,
    /// File count recorded when the value was created.
    expected_file_count: u32,
    /// File count supplied during validation.
    actual_file_count: u32,
  },

  /// A byte range has its end before its start.
  #[error("invalid byte range {start}..{end}: end precedes start")]
  InvalidByteRange {
    /// Inclusive start offset.
    start: u32,
    /// Exclusive end offset.
    end: u32,
  },

  /// A compiled plan, request, or persisted document uses another language.
  #[error("query language mismatch: expected {expected}, found {actual}")]
  LanguageMismatch {
    /// Language required by the executor.
    expected: LanguageKey,
    /// Language supplied by the incompatible value.
    actual: LanguageKey,
  },

  /// Persistent query execution failed after the request was accepted.
  #[error("persistent search failed: {0}")]
  SearchFailure(String),
}
