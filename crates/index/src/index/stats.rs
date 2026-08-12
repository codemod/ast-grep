use std::collections::BTreeMap;

/// Cardinality and payload statistics for one language projection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjectionStats {
  pub(crate) file_count: u32,
  pub(crate) document_count: u32,
  pub(crate) node_count: u32,
  pub(crate) kind_cardinalities: BTreeMap<u16, u32>,
  pub(crate) trigram_count: u32,
  pub(crate) posting_entries: u64,
}

impl ProjectionStats {
  /// Returns the number of covered files.
  pub const fn file_count(&self) -> u32 {
    self.file_count
  }

  /// Returns the number of persistent documents.
  pub const fn document_count(&self) -> u32 {
    self.document_count
  }

  /// Returns the number of persistent nodes.
  pub const fn node_count(&self) -> u32 {
    self.node_count
  }

  /// Returns the exact cardinality of one runtime kind posting.
  pub fn kind_cardinality(&self, runtime_kind: u16) -> u32 {
    self
      .kind_cardinalities
      .get(&runtime_kind)
      .copied()
      .unwrap_or(0)
  }

  /// Returns the number of distinct UTF-8 byte trigrams.
  pub const fn trigram_count(&self) -> u32 {
    self.trigram_count
  }

  /// Returns the total number of coordinate references in persisted postings.
  pub const fn posting_entries(&self) -> u64 {
    self.posting_entries
  }
}
