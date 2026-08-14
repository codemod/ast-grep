use super::arena::{Arena, ERROR, EXTRA, FieldEntry, KindEntry, MISSING, NAMED, NONE, PackedNode};
use super::{IndexedDoc, ParseIdentity};
use crate::{DocumentFormatError, DocumentOrdinal};
use ast_grep_core::source::Doc;
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc};
use std::collections::HashMap;
use std::sync::Arc;
use tree_sitter::Node;

/// Builds a persistent document from a Tree-sitter parse.
///
/// Tree-sitter is used only here. The resulting [`IndexedDoc`] owns the source
/// and packed node data and does not retain a `Tree` or parser pointers.
pub struct DocumentBuilder<'a> {
  identity: &'a ParseIdentity,
  document: DocumentOrdinal,
}

impl<'a> DocumentBuilder<'a> {
  /// Creates a builder for one primary or injected document.
  pub const fn new(identity: &'a ParseIdentity, document: DocumentOrdinal) -> Self {
    Self { identity, document }
  }

  /// Copies observable CST data out of an existing Tree-sitter document.
  pub fn build<L: LanguageExt>(
    self,
    parsed: &StrDoc<L>,
  ) -> Result<IndexedDoc<L>, DocumentFormatError> {
    self.build_with_shared_source(parsed, Arc::new(parsed.get_source().clone()))
  }

  /// Builds while reusing a caller-owned source allocation.
  ///
  /// This supports a primary document and injected documents sharing one exact
  /// source block. The supplied source must exactly match the parsed input.
  pub fn build_with_shared_source<L: LanguageExt>(
    self,
    parsed: &StrDoc<L>,
    source: Arc<String>,
  ) -> Result<IndexedDoc<L>, DocumentFormatError> {
    if source.as_str() != parsed.get_source() {
      return Err(DocumentFormatError::InvalidData(
        "shared source differs from parsed source",
      ));
    }
    if source.len() > crate::format::MAX_SOURCE_BYTES {
      return Err(DocumentFormatError::LimitExceeded("source bytes"));
    }
    if self.identity.language_key.as_str().len() > crate::format::MAX_STRING_BYTES {
      return Err(DocumentFormatError::LimitExceeded("language key"));
    }

    let mut state = BuildState::default();
    state.push_node(parsed.tree.root_node(), None, None)?;
    state.finish_subtree_ends()?;
    let newline_offsets = source
      .bytes()
      .enumerate()
      .filter_map(|(offset, byte)| (byte == b'\n').then_some(offset as u32))
      .collect();
    let mut fields_by_runtime_id: Vec<_> = state
      .fields
      .iter()
      .enumerate()
      .map(|(ordinal, field)| (field.runtime_id, ordinal as u32))
      .collect();
    fields_by_runtime_id.sort_unstable();
    let arena = Arc::new(Arena {
      nodes: state.nodes,
      kinds: state.kinds,
      fields: state.fields,
      fields_by_runtime_id,
      newline_offsets,
    });

    Ok(IndexedDoc::from_parts(
      parsed.lang.clone(),
      source,
      arena,
      self.identity.clone(),
      self.document,
    ))
  }
}

#[derive(Default)]
struct BuildState {
  nodes: Vec<PackedNode>,
  kinds: Vec<KindEntry>,
  kind_ordinals: HashMap<(u16, bool), u32>,
  fields: Vec<FieldEntry>,
  field_ordinals: HashMap<String, u32>,
}

impl BuildState {
  fn push_node(
    &mut self,
    node: Node<'_>,
    parent: Option<u32>,
    field_name: Option<&str>,
  ) -> Result<u32, DocumentFormatError> {
    let ordinal = u32::try_from(self.nodes.len())
      .map_err(|_| DocumentFormatError::LimitExceeded("node count"))?;
    let kind = self.kind_ordinal(node.kind(), node.is_named(), node.kind_id())?;
    let field = match field_name {
      Some(name) => self.field_ordinal(name, node.language())?,
      None => NONE,
    };
    let child_count = u32::try_from(node.child_count())
      .map_err(|_| DocumentFormatError::LimitExceeded("child count"))?;
    self.nodes.push(PackedNode {
      parent_delta: parent.map_or(0, |parent| ordinal - parent),
      subtree_end: 0,
      first_child: NONE,
      next_sibling: NONE,
      previous_sibling: NONE,
      next_observable: NONE,
      previous_observable: NONE,
      next_all_start: NONE,
      previous_all_start: NONE,
      child_count,
      kind,
      field,
      start_byte: checked_u32(node.start_byte(), "start byte")?,
      end_byte: checked_u32(node.end_byte(), "end byte")?,
      flags: (u8::from(node.is_named()) * NAMED)
        | (u8::from(node.is_missing()) * MISSING)
        | (u8::from(node.is_error()) * ERROR)
        | (u8::from(node.is_extra()) * EXTRA),
    });

    let mut previous = None;
    let mut children = Vec::with_capacity(child_count as usize);
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
      loop {
        let child = cursor.node();
        let child_ordinal = self.push_node(child, Some(ordinal), cursor.field_name())?;
        if let Some(previous) = previous {
          self.nodes[previous as usize].next_sibling = child_ordinal;
          self.nodes[child_ordinal as usize].previous_sibling = previous;
        } else {
          self.nodes[ordinal as usize].first_child = child_ordinal;
        }
        children.push((child, child_ordinal));
        previous = Some(child_ordinal);
        if !cursor.goto_next_sibling() {
          break;
        }
      }
    }
    if children.len() != child_count as usize {
      return Err(DocumentFormatError::InvalidData(
        "Tree-sitter child count differs from cursor traversal",
      ));
    }
    let mut first_child_ending_after_start = 0;
    let mut next_observable = 1;
    for (index, (child, child_ordinal)) in children.iter().enumerate() {
      let previous = index.checked_sub(1).map_or(NONE, |index| children[index].1);
      next_observable = next_observable.max(index + 1);
      while children.get(next_observable).is_some_and(|(candidate, _)| {
        candidate.end_byte() <= child.end_byte()
          || (!child.is_missing() && candidate.start_byte() <= child.start_byte())
      }) {
        next_observable += 1;
      }
      let next = children
        .get(next_observable)
        .map_or(NONE, |candidate| candidate.1);
      self.nodes[*child_ordinal as usize].previous_observable = previous;
      self.nodes[*child_ordinal as usize].next_observable = next;

      while children
        .get(first_child_ending_after_start)
        .is_some_and(|(candidate, _)| candidate.end_byte() <= child.start_byte())
      {
        first_child_ending_after_start += 1;
      }
      set_all_sibling_starts(
        &mut self.nodes[*child_ordinal as usize],
        &children,
        first_child_ending_after_start,
      );
    }
    // Tree-sitter defines root `next_all`/`prev_all` through a cursor on the
    // root itself, so it can expose root children despite having no parent.
    if parent.is_none() {
      let first_child_ending_after_start = children
        .iter()
        .position(|(child, _)| child.end_byte() > node.start_byte())
        .unwrap_or(children.len());
      set_all_sibling_starts(
        &mut self.nodes[ordinal as usize],
        &children,
        first_child_ending_after_start,
      );
    }
    self.nodes[ordinal as usize].subtree_end = u32::try_from(self.nodes.len())
      .map_err(|_| DocumentFormatError::LimitExceeded("node count"))?;
    Ok(ordinal)
  }

  fn kind_ordinal(
    &mut self,
    name: &str,
    named: bool,
    runtime_id: u16,
  ) -> Result<u32, DocumentFormatError> {
    let key = (runtime_id, named);
    if let Some(&ordinal) = self.kind_ordinals.get(&key) {
      return Ok(ordinal);
    }
    let ordinal = u32::try_from(self.kinds.len())
      .map_err(|_| DocumentFormatError::LimitExceeded("kind dictionary"))?;
    self.kinds.push(KindEntry {
      name: name.to_owned(),
      named,
      runtime_id,
    });
    self.kind_ordinals.insert(key, ordinal);
    Ok(ordinal)
  }

  fn field_ordinal(
    &mut self,
    name: &str,
    language: tree_sitter::LanguageRef<'_>,
  ) -> Result<u32, DocumentFormatError> {
    if let Some(&ordinal) = self.field_ordinals.get(name) {
      return Ok(ordinal);
    }
    let runtime_id = language
      .field_id_for_name(name)
      .ok_or(DocumentFormatError::InvalidData(
        "unknown Tree-sitter field",
      ))?
      .get();
    let ordinal = u32::try_from(self.fields.len())
      .map_err(|_| DocumentFormatError::LimitExceeded("field dictionary"))?;
    self.fields.push(FieldEntry {
      name: name.to_owned(),
      runtime_id,
    });
    self.field_ordinals.insert(name.to_owned(), ordinal);
    Ok(ordinal)
  }

  fn finish_subtree_ends(&self) -> Result<(), DocumentFormatError> {
    if self.nodes.is_empty() || self.nodes[0].subtree_end as usize != self.nodes.len() {
      return Err(DocumentFormatError::InvalidData(
        "incomplete preorder arena",
      ));
    }
    Ok(())
  }
}

fn checked_u32(value: usize, label: &'static str) -> Result<u32, DocumentFormatError> {
  u32::try_from(value).map_err(|_| DocumentFormatError::LimitExceeded(label))
}

fn set_all_sibling_starts(node: &mut PackedNode, children: &[(Node<'_>, u32)], pivot: usize) {
  let Some((_, _)) = children.get(pivot) else {
    return;
  };
  node.next_all_start = children.get(pivot + 1).map_or(NONE, |child| child.1);
  node.previous_all_start = pivot.checked_sub(1).map_or(NONE, |index| children[index].1);
}
