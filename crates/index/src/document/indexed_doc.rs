use super::DocumentBuilder;
use super::arena::{Arena, ERROR, EXTRA, MISSING, NAMED, NONE};
use crate::format;
use crate::{DocumentFormatError, DocumentOrdinal, LanguageKey, NodeOrdinal};
use ast_grep_core::Position;
use ast_grep_core::language::Language;
use ast_grep_core::source::{Doc, Edit, SgNode};
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::sync::Arc;

/// Deterministic error returned when an edit is attempted on an immutable index.
pub const IMMUTABLE_EDIT_ERROR: &str = "indexed documents are immutable; rebuild the index to edit";

/// A caller-supplied identity for every input that can affect parsing.
///
/// The format itself supplies and verifies a separate layout fingerprint.
/// Callers must change the grammar, injection, or parser-options fingerprints
/// whenever the corresponding configuration changes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ParseIdentity {
  pub(crate) language_key: LanguageKey,
  pub(crate) grammar_fingerprint: [u8; 32],
  pub(crate) injection_fingerprint: [u8; 32],
  pub(crate) parser_options_fingerprint: [u8; 32],
}

impl ParseIdentity {
  /// Creates a complete parse identity.
  pub fn new(
    language_key: impl Into<String>,
    grammar_fingerprint: [u8; 32],
    injection_fingerprint: [u8; 32],
    parser_options_fingerprint: [u8; 32],
  ) -> Self {
    Self {
      language_key: LanguageKey::new(language_key.into()),
      grammar_fingerprint,
      injection_fingerprint,
      parser_options_fingerprint,
    }
  }

  /// Returns the stable language key.
  pub fn language_key(&self) -> &str {
    self.language_key.as_str()
  }

  /// Returns the caller-supplied grammar fingerprint.
  pub const fn grammar_fingerprint(&self) -> &[u8; 32] {
    &self.grammar_fingerprint
  }

  /// Returns the caller-supplied injection-configuration fingerprint.
  pub const fn injection_fingerprint(&self) -> &[u8; 32] {
    &self.injection_fingerprint
  }

  /// Returns the caller-supplied parser-options fingerprint.
  pub const fn parser_options_fingerprint(&self) -> &[u8; 32] {
    &self.parser_options_fingerprint
  }
}

/// An immutable exact CST document backed by a packed preorder arena.
///
/// Clones share source and arena storage. Reopening validates the format and
/// maps persisted stable kind/field names to IDs in the active grammar without
/// reparsing the stored source.
#[derive(Clone)]
pub struct IndexedDoc<L: Language> {
  pub(crate) lang: L,
  pub(crate) source: Arc<String>,
  pub(crate) arena: Arc<Arena>,
  pub(crate) identity: ParseIdentity,
  pub(crate) document: DocumentOrdinal,
}

impl<L: LanguageExt> IndexedDoc<L> {
  /// Builds an indexed document by copying one existing Tree-sitter parse.
  pub fn from_tree(
    parsed: &StrDoc<L>,
    document: DocumentOrdinal,
    identity: ParseIdentity,
  ) -> Result<Self, DocumentFormatError> {
    DocumentBuilder::new(&identity, document).build(parsed)
  }

  /// Opens and validates encoded CST data against the active grammar and parse identity.
  pub fn open(
    bytes: &[u8],
    lang: L,
    expected_identity: &ParseIdentity,
  ) -> Result<Self, DocumentFormatError> {
    format::decode(bytes, lang, expected_identity)
  }

  pub(crate) fn open_trusted(
    bytes: &[u8],
    lang: L,
    expected_identity: &ParseIdentity,
  ) -> Result<Self, DocumentFormatError> {
    format::decode_trusted(bytes, lang, expected_identity)
  }
}

impl<L: Language> IndexedDoc<L> {
  pub(crate) fn from_parts(
    lang: L,
    source: Arc<String>,
    arena: Arc<Arena>,
    identity: ParseIdentity,
    document: DocumentOrdinal,
  ) -> Self {
    Self {
      lang,
      source,
      arena,
      identity,
      document,
    }
  }

  /// Encodes the exact source, dictionaries, coordinates, and packed arena.
  pub fn encode(&self) -> Vec<u8> {
    format::encode(self)
  }

  /// Returns this document's ordinal within its source file.
  pub const fn document_ordinal(&self) -> DocumentOrdinal {
    self.document
  }

  /// Returns the complete parse identity stored with this document.
  pub fn parse_identity(&self) -> &ParseIdentity {
    &self.identity
  }

  /// Returns shared ownership of the exact source allocation.
  pub fn shared_source(&self) -> Arc<String> {
    Arc::clone(&self.source)
  }

  /// Returns the number of nodes in the packed preorder arena.
  pub fn node_count(&self) -> usize {
    self.arena.nodes.len()
  }

  /// Returns a persistent node directly by its document-local preorder ordinal.
  pub fn node_by_ordinal(&self, ordinal: NodeOrdinal) -> Option<IndexedNode<'_>> {
    ((ordinal.get() as usize) < self.arena.nodes.len()).then(|| self.arena.node(ordinal.get()))
  }
}

impl<L: Language> Doc for IndexedDoc<L> {
  type Source = String;
  type Lang = L;
  type Node<'r> = IndexedNode<'r>;

  fn get_lang(&self) -> &Self::Lang {
    &self.lang
  }

  fn get_source(&self) -> &Self::Source {
    self.source.as_ref()
  }

  fn do_edit(&mut self, _edit: &Edit<Self::Source>) -> Result<(), String> {
    Err(IMMUTABLE_EDIT_ERROR.to_owned())
  }

  fn root_node(&self) -> Self::Node<'_> {
    self.arena.node(0)
  }

  fn get_node_text<'a>(&'a self, node: &Self::Node<'a>) -> Cow<'a, str> {
    let range = node.range();
    Cow::Borrowed(&self.source[range])
  }
}

/// A cloneable node handle identified by its document-local preorder ordinal.
#[derive(Clone)]
pub struct IndexedNode<'r> {
  pub(crate) arena: &'r Arena,
  pub(crate) ordinal: u32,
}

impl IndexedNode<'_> {
  fn packed(&self) -> &super::arena::PackedNode {
    &self.arena.nodes[self.ordinal as usize]
  }

  fn with_ordinal(&self, ordinal: u32) -> Self {
    self.arena.node(ordinal)
  }

  /// Returns the stable preorder ordinal within this document.
  pub const fn ordinal(&self) -> NodeOrdinal {
    NodeOrdinal::new(self.ordinal)
  }
}

impl<'r> SgNode<'r> for IndexedNode<'r> {
  fn parent(&self) -> Option<Self> {
    let delta = self.packed().parent_delta;
    (delta != 0).then(|| self.with_ordinal(self.ordinal - delta))
  }

  fn children(&self) -> impl ExactSizeIterator<Item = Self> {
    ChildIter {
      arena: self.arena,
      next: self.packed().first_child,
      remaining: self.packed().child_count,
    }
  }

  fn kind(&self) -> Cow<'_, str> {
    Cow::Borrowed(&self.arena.kinds[self.packed().kind as usize].name)
  }

  fn kind_id(&self) -> u16 {
    self.arena.kinds[self.packed().kind as usize].runtime_id
  }

  fn node_id(&self) -> usize {
    let arena = self.arena as *const Arena as usize;
    arena.rotate_left(17) ^ self.ordinal as usize
  }

  fn range(&self) -> std::ops::Range<usize> {
    self.packed().start_byte as usize..self.packed().end_byte as usize
  }

  fn start_pos(&self) -> Position {
    position(self.arena, self.packed().start_byte)
  }

  fn end_pos(&self) -> Position {
    position(self.arena, self.packed().end_byte)
  }

  fn dfs(&self) -> impl Iterator<Item = Self> {
    let arena = self.arena;
    let range = self.ordinal..self.packed().subtree_end;
    range.map(move |ordinal| arena.node(ordinal))
  }

  fn next(&self) -> Option<Self> {
    let next = self.packed().next_observable;
    (next != NONE).then(|| self.with_ordinal(next))
  }

  fn prev(&self) -> Option<Self> {
    let previous = self.packed().previous_observable;
    (previous != NONE).then(|| self.with_ordinal(previous))
  }

  fn next_all(&self) -> impl Iterator<Item = Self> {
    StructuralSiblingIter {
      arena: self.arena,
      next: self.packed().next_all_start,
      direction: SiblingDirection::Next,
    }
  }

  fn prev_all(&self) -> impl Iterator<Item = Self> {
    StructuralSiblingIter {
      arena: self.arena,
      next: self.packed().previous_all_start,
      direction: SiblingDirection::Previous,
    }
  }

  fn is_named(&self) -> bool {
    self.packed().flags & NAMED != 0
  }

  fn is_named_leaf(&self) -> bool {
    self.children().all(|child| !child.is_named())
  }

  fn is_missing(&self) -> bool {
    self.packed().flags & MISSING != 0
  }

  fn is_error(&self) -> bool {
    self.packed().flags & ERROR != 0
  }

  fn is_extra(&self) -> bool {
    self.packed().flags & EXTRA != 0
  }

  fn field(&self, name: &str) -> Option<Self> {
    let ordinal = self
      .arena
      .fields
      .iter()
      .position(|field| field.name == name)? as u32;
    self
      .children()
      .find(|child| child.packed().field == ordinal)
  }

  fn field_children(&self, field_id: Option<u16>) -> impl Iterator<Item = Self> {
    let field = field_id.and_then(|field_id| {
      self
        .arena
        .fields_by_runtime_id
        .binary_search_by_key(&field_id, |(runtime_id, _)| *runtime_id)
        .ok()
        .map(|index| self.arena.fields_by_runtime_id[index].1)
    });
    self
      .children()
      .filter(move |child| field.is_some_and(|field| child.packed().field == field))
  }

  fn child_by_field_id(&self, field_id: u16) -> Option<Self> {
    self.field_children(Some(field_id)).next()
  }
}

fn position(arena: &Arena, byte: u32) -> Position {
  let row = arena
    .newline_offsets
    .partition_point(|&newline| newline < byte);
  let line_start = row
    .checked_sub(1)
    .map_or(0, |previous| arena.newline_offsets[previous] + 1);
  Position::new(row, (byte - line_start) as usize, byte as usize)
}

struct ChildIter<'r> {
  arena: &'r Arena,
  next: u32,
  remaining: u32,
}

impl<'r> Iterator for ChildIter<'r> {
  type Item = IndexedNode<'r>;

  fn next(&mut self) -> Option<Self::Item> {
    if self.remaining == 0 {
      return None;
    }
    let ordinal = self.next;
    let node = self.arena.node(ordinal);
    self.next = node.packed().next_sibling;
    self.remaining -= 1;
    Some(node)
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    let remaining = self.remaining as usize;
    (remaining, Some(remaining))
  }
}

impl ExactSizeIterator for ChildIter<'_> {
  fn len(&self) -> usize {
    self.remaining as usize
  }
}

enum SiblingDirection {
  Next,
  Previous,
}

struct StructuralSiblingIter<'r> {
  arena: &'r Arena,
  next: u32,
  direction: SiblingDirection,
}

impl<'r> Iterator for StructuralSiblingIter<'r> {
  type Item = IndexedNode<'r>;

  fn next(&mut self) -> Option<Self::Item> {
    if self.next == NONE {
      return None;
    }
    let node = self.arena.node(self.next);
    self.next = match self.direction {
      SiblingDirection::Next => node.packed().next_sibling,
      SiblingDirection::Previous => node.packed().previous_sibling,
    };
    Some(node)
  }
}

impl<L: Language> std::fmt::Debug for IndexedDoc<L> {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter
      .debug_struct("IndexedDoc")
      .field("document", &self.document)
      .field("identity", &self.identity)
      .field("source_len", &self.source.len())
      .field("node_count", &self.arena.nodes.len())
      .finish_non_exhaustive()
  }
}

impl std::fmt::Debug for IndexedNode<'_> {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter
      .debug_struct("IndexedNode")
      .field("ordinal", &self.ordinal)
      .finish()
  }
}
