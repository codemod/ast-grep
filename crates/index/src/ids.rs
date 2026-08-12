//! Stable identities and compact local ordinals.

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! numeric_identity {
  ($(#[$meta:meta])* $name:ident, $inner:ty) => {
    $(#[$meta])*
    #[derive(
      Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
    )]
    #[serde(transparent)]
    pub struct $name($inner);

    impl $name {
      /// Creates an identity from its caller-assigned numeric value.
      pub const fn new(value: $inner) -> Self {
        Self(value)
      }

      /// Returns the underlying value.
      pub const fn get(self) -> $inner {
        self.0
      }
    }

    impl fmt::Display for $name {
      fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
      }
    }
  };
}

numeric_identity!(
  /// Stable identity of an indexed repository.
  RepositoryId,
  u128
);
numeric_identity!(
  /// Stable identity of one immutable repository snapshot.
  SnapshotId,
  u128
);
numeric_identity!(
  /// Stable identity of an immutable indexed document.
  DocumentId,
  u128
);
numeric_identity!(
  /// Dense, snapshot-local ordinal of a file.
  FileOrdinal,
  u32
);
numeric_identity!(
  /// Dense ordinal of a primary or injected document within a file.
  DocumentOrdinal,
  u32
);
numeric_identity!(
  /// Preorder ordinal of a node within one immutable document.
  NodeOrdinal,
  u32
);

/// Opaque stable identity assigned to a file by the caller or catalog.
///
/// A `FileKey` is deliberately neither a path nor a content hash. In
/// particular, this crate does not define whether it survives a rename; that
/// policy belongs to the catalog that assigns keys.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct FileKey(u128);

impl FileKey {
  /// Creates a key from its catalog-assigned value.
  pub const fn new(value: u128) -> Self {
    Self(value)
  }

  /// Returns the opaque catalog-assigned value.
  pub const fn get(self) -> u128 {
    self.0
  }
}

impl fmt::Display for FileKey {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(formatter)
  }
}

/// Stable name of the language used to parse and query a document.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct LanguageKey(String);

impl LanguageKey {
  /// Creates a language key from an adapter-defined stable name.
  pub fn new(value: impl Into<String>) -> Self {
    Self(value.into())
  }

  /// Returns the stable language name.
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for LanguageKey {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(formatter)
  }
}

/// Hash of the exact source bytes stored in the indexed snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
  /// Creates a content hash from its canonical 32-byte representation.
  pub const fn new(bytes: [u8; 32]) -> Self {
    Self(bytes)
  }

  /// Returns the canonical hash bytes.
  pub const fn as_bytes(&self) -> &[u8; 32] {
    &self.0
  }
}

impl fmt::Display for ContentHash {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    for byte in self.0 {
      write!(formatter, "{byte:02x}")?;
    }
    Ok(())
  }
}

/// Immutable snapshot identity plus the size of its dense file universe.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Snapshot {
  repository: RepositoryId,
  id: SnapshotId,
  file_count: u32,
}

impl Snapshot {
  /// Describes an immutable snapshot.
  pub const fn new(repository: RepositoryId, id: SnapshotId, file_count: u32) -> Self {
    Self {
      repository,
      id,
      file_count,
    }
  }

  /// Returns the repository containing this snapshot.
  pub const fn repository(self) -> RepositoryId {
    self.repository
  }

  /// Returns this snapshot's stable identity.
  pub const fn id(self) -> SnapshotId {
    self.id
  }

  /// Returns the size of the valid `FileOrdinal` universe.
  pub const fn file_count(self) -> u32 {
    self.file_count
  }

  pub(crate) fn validate_ordinal(self, ordinal: FileOrdinal) -> Result<(), crate::IndexError> {
    if ordinal.get() >= self.file_count {
      return Err(crate::IndexError::InvalidFileOrdinal {
        snapshot: self.id,
        ordinal,
        file_count: self.file_count,
      });
    }
    Ok(())
  }
}
