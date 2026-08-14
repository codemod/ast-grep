//! Compact, snapshot-bound file selection.

use crate::{FileOrdinal, IndexError, Snapshot, SnapshotId};

#[derive(Clone, Debug, Eq, PartialEq)]
enum FileSetRepr {
  Sorted(Vec<FileOrdinal>),
}

/// A compact set of dense file ordinals bound to one immutable snapshot.
///
/// The representation is intentionally private so it can become adaptive
/// without changing the public API.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileSet {
  snapshot: SnapshotId,
  file_count: u32,
  repr: FileSetRepr,
}

impl FileSet {
  /// Creates a set, validating every ordinal against `snapshot`.
  pub fn new(
    snapshot: &Snapshot,
    ordinals: impl IntoIterator<Item = FileOrdinal>,
  ) -> Result<Self, IndexError> {
    let mut ordinals: Vec<_> = ordinals.into_iter().collect();
    for &ordinal in &ordinals {
      snapshot.validate_ordinal(ordinal)?;
    }
    ordinals.sort_unstable();
    ordinals.dedup();
    Ok(Self {
      snapshot: snapshot.id(),
      file_count: snapshot.file_count(),
      repr: FileSetRepr::Sorted(ordinals),
    })
  }

  /// Returns the snapshot to which this set is bound.
  pub const fn snapshot(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the number of selected ordinals.
  pub fn len(&self) -> usize {
    match &self.repr {
      FileSetRepr::Sorted(ordinals) => ordinals.len(),
    }
  }

  /// Returns whether the set contains no ordinals.
  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  /// Iterates over selected ordinals in ascending order.
  pub fn iter(&self) -> impl ExactSizeIterator<Item = FileOrdinal> + '_ {
    match &self.repr {
      FileSetRepr::Sorted(ordinals) => ordinals.iter().copied(),
    }
  }

  fn validate(&self, snapshot: &Snapshot) -> Result<(), IndexError> {
    validate_snapshot(self.snapshot, self.file_count, snapshot)
  }

  fn contains(&self, ordinal: FileOrdinal) -> bool {
    match &self.repr {
      FileSetRepr::Sorted(ordinals) => ordinals.binary_search(&ordinal).is_ok(),
    }
  }
}

/// A snapshot-bound selection of files to search.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileScope {
  /// Search every file in the bound snapshot.
  All {
    /// Snapshot to which the scope is bound.
    snapshot: SnapshotId,
    /// File-universe size recorded when the scope was created.
    file_count: u32,
  },
  /// Search only the supplied files.
  Include(FileSet),
  /// Search every file except the supplied files.
  Exclude(FileSet),
}

impl FileScope {
  /// Creates a scope containing every file in `snapshot`.
  pub const fn all(snapshot: &Snapshot) -> Self {
    Self::All {
      snapshot: snapshot.id(),
      file_count: snapshot.file_count(),
    }
  }

  /// Creates an inclusive scope from a validated file set.
  pub const fn include(files: FileSet) -> Self {
    Self::Include(files)
  }

  /// Creates an exclusive scope from a validated file set.
  pub const fn exclude(files: FileSet) -> Self {
    Self::Exclude(files)
  }

  /// Returns the snapshot to which this scope is bound.
  pub const fn snapshot(&self) -> SnapshotId {
    match self {
      Self::All { snapshot, .. } => *snapshot,
      Self::Include(files) | Self::Exclude(files) => files.snapshot(),
    }
  }

  /// Validates that this scope belongs to `snapshot`.
  pub fn validate(&self, snapshot: &Snapshot) -> Result<(), IndexError> {
    match self {
      Self::All {
        snapshot: expected,
        file_count,
      } => validate_snapshot(*expected, *file_count, snapshot),
      Self::Include(files) | Self::Exclude(files) => files.validate(snapshot),
    }
  }

  /// Returns whether `ordinal` is selected by this scope.
  pub fn contains(&self, snapshot: &Snapshot, ordinal: FileOrdinal) -> Result<bool, IndexError> {
    self.validate(snapshot)?;
    snapshot.validate_ordinal(ordinal)?;
    Ok(self.contains_validated(ordinal))
  }

  pub(crate) const fn is_all(&self) -> bool {
    matches!(self, Self::All { .. })
  }

  pub(crate) fn contains_validated(&self, ordinal: FileOrdinal) -> bool {
    match self {
      Self::All { .. } => true,
      Self::Include(files) => files.contains(ordinal),
      Self::Exclude(files) => !files.contains(ordinal),
    }
  }

  /// Returns whether the validated scope selects no files.
  pub fn selects_no_files(&self, snapshot: &Snapshot) -> Result<bool, IndexError> {
    self.validate(snapshot)?;
    Ok(match self {
      Self::All { file_count, .. } => *file_count == 0,
      Self::Include(files) => files.is_empty(),
      Self::Exclude(files) => files.len() == snapshot.file_count() as usize,
    })
  }
}

fn validate_snapshot(
  expected: SnapshotId,
  expected_file_count: u32,
  actual: &Snapshot,
) -> Result<(), IndexError> {
  if expected != actual.id() {
    return Err(IndexError::SnapshotMismatch {
      expected,
      actual: actual.id(),
    });
  }
  if expected_file_count != actual.file_count() {
    return Err(IndexError::SnapshotFileCountMismatch {
      snapshot: expected,
      expected_file_count,
      actual_file_count: actual.file_count(),
    });
  }
  Ok(())
}
