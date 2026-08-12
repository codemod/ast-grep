use std::sync::Arc;

pub(crate) const NONE: u32 = u32::MAX;

pub(crate) const NAMED: u8 = 1 << 0;
pub(crate) const MISSING: u8 = 1 << 1;
pub(crate) const ERROR: u8 = 1 << 2;
pub(crate) const EXTRA: u8 = 1 << 3;
pub(crate) const VALID_FLAGS: u8 = NAMED | MISSING | ERROR | EXTRA;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct KindEntry {
  pub(crate) name: String,
  pub(crate) named: bool,
  pub(crate) runtime_id: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FieldEntry {
  pub(crate) name: String,
  pub(crate) runtime_id: u16,
}

/// One node in the document-local preorder arena.
///
/// Relationships are compact ordinals into the same allocation. `parent_delta`
/// is zero only for the root and otherwise points backwards. `subtree_end` is
/// the exclusive preorder end, which makes DFS a contiguous slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PackedNode {
  pub(crate) parent_delta: u32,
  pub(crate) subtree_end: u32,
  pub(crate) first_child: u32,
  pub(crate) next_sibling: u32,
  pub(crate) previous_sibling: u32,
  pub(crate) next_observable: u32,
  pub(crate) previous_observable: u32,
  pub(crate) next_all_start: u32,
  pub(crate) previous_all_start: u32,
  pub(crate) child_count: u32,
  pub(crate) kind: u32,
  pub(crate) field: u32,
  pub(crate) start_byte: u64,
  pub(crate) end_byte: u64,
  pub(crate) start_row: u32,
  pub(crate) start_column: u32,
  pub(crate) end_row: u32,
  pub(crate) end_column: u32,
  pub(crate) flags: u8,
}

#[derive(Clone, Debug)]
pub(crate) struct Arena {
  pub(crate) nodes: Vec<PackedNode>,
  pub(crate) kinds: Vec<KindEntry>,
  pub(crate) fields: Vec<FieldEntry>,
  pub(crate) newline_offsets: Vec<u64>,
}

impl Arena {
  pub(crate) fn node(self: &Arc<Self>, ordinal: u32) -> super::IndexedNode {
    super::IndexedNode {
      arena: Arc::clone(self),
      ordinal,
    }
  }
}
