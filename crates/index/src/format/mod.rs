pub(crate) mod checksum;
mod header;

use crate::DocumentOrdinal;
use crate::document::arena::{Arena, FieldEntry, KindEntry, NAMED, NONE, PackedNode, VALID_FLAGS};
use crate::document::{IndexedDoc, ParseIdentity};
use ast_grep_core::tree_sitter::LanguageExt;
use header::{HEADER_LEN, Header};
use std::collections::HashSet;
use std::sync::Arc;
use thiserror::Error;

const NODE_BYTES: usize = 81;
pub(crate) const MAX_SOURCE_BYTES: usize = 1 << 30;
const MAX_NODES: usize = 20_000_000;
const MAX_DICTIONARY_ENTRIES: usize = 1_000_000;
pub(crate) const MAX_STRING_BYTES: usize = 1 << 20;

/// A failure while encoding, decoding, or validating a persistent CST document.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum DocumentFormatError {
  /// The byte stream does not start with the persistent CST magic number.
  #[error("invalid persistent CST magic")]
  BadMagic,
  /// The byte stream uses a format version this crate does not understand.
  #[error("unsupported persistent CST version {0}")]
  UnsupportedVersion(u16),
  /// The encoded layout fingerprint does not match this build.
  #[error("persistent CST format fingerprint mismatch")]
  FormatFingerprintMismatch,
  /// The exact payload digest does not match its header.
  #[error("persistent CST payload checksum mismatch")]
  ChecksumMismatch,
  /// The separately recorded exact-source digest does not match the source block.
  #[error("persistent CST source hash mismatch")]
  SourceHashMismatch,
  /// The caller opened the document using a different language key.
  #[error("persistent CST language mismatch: expected {expected}, found {actual}")]
  LanguageMismatch {
    /// Language key requested by the caller.
    expected: String,
    /// Language key stored in the document.
    actual: String,
  },
  /// One of the caller-supplied parse-affecting fingerprints differs.
  #[error("persistent CST {0} fingerprint mismatch")]
  ParseIdentityMismatch(&'static str),
  /// The byte stream ended before a declared section was complete.
  #[error("truncated persistent CST data")]
  Truncated,
  /// A decoded count or allocation exceeds the format's defensive limit.
  #[error("persistent CST limit exceeded for {0}")]
  LimitExceeded(&'static str),
  /// A string section is not valid UTF-8.
  #[error("persistent CST contains invalid UTF-8 in {0}")]
  InvalidUtf8(&'static str),
  /// The stream is complete but violates a CST arena invariant.
  #[error("invalid persistent CST data: {0}")]
  InvalidData(&'static str),
  /// The active grammar cannot map a stored kind or field descriptor.
  #[error("active grammar is incompatible with stored {category} `{name}`")]
  GrammarMapping {
    /// Whether the descriptor names a kind or field.
    category: &'static str,
    /// Stable descriptor that could not be mapped.
    name: String,
  },
}

pub(crate) fn encode<L: ast_grep_core::Language>(document: &IndexedDoc<L>) -> Vec<u8> {
  let estimated_payload = document
    .identity
    .language_key
    .as_str()
    .len()
    .saturating_add(document.source.len())
    .saturating_add(document.arena.nodes.len().saturating_mul(NODE_BYTES));
  let mut output = vec![0; HEADER_LEN];
  output.reserve(estimated_payload);
  output.extend_from_slice(document.identity.language_key.as_str().as_bytes());
  output.extend_from_slice(document.source.as_bytes());
  for kind in &document.arena.kinds {
    write_string(&mut output, &kind.name);
    output.push(u8::from(kind.named));
  }
  for field in &document.arena.fields {
    write_string(&mut output, &field.name);
  }
  for node in &document.arena.nodes {
    for value in [
      node.parent_delta,
      node.subtree_end,
      node.first_child,
      node.next_sibling,
      node.previous_sibling,
      node.next_observable,
      node.previous_observable,
      node.next_all_start,
      node.previous_all_start,
      node.child_count,
      node.kind,
      node.field,
    ] {
      output.extend_from_slice(&value.to_le_bytes());
    }
    output.extend_from_slice(&node.start_byte.to_le_bytes());
    output.extend_from_slice(&node.end_byte.to_le_bytes());
    for value in [
      node.start_row,
      node.start_column,
      node.end_row,
      node.end_column,
    ] {
      output.extend_from_slice(&value.to_le_bytes());
    }
    output.push(node.flags);
  }

  let payload_checksum = checksum::digest(&output[HEADER_LEN..]);
  let header = Header {
    language_len: document.identity.language_key.as_str().len() as u32,
    source_len: document.source.len() as u64,
    node_count: document.arena.nodes.len() as u32,
    kind_count: document.arena.kinds.len() as u32,
    field_count: document.arena.fields.len() as u32,
    document_ordinal: document.document.get(),
    grammar_fingerprint: document.identity.grammar_fingerprint,
    injection_fingerprint: document.identity.injection_fingerprint,
    parser_options_fingerprint: document.identity.parser_options_fingerprint,
    source_hash: checksum::digest(document.source.as_bytes()),
    payload_checksum,
  };
  let mut header_bytes = Vec::with_capacity(HEADER_LEN);
  header.write(&mut header_bytes);
  output[..HEADER_LEN].copy_from_slice(&header_bytes);
  output
}

pub(crate) fn decode<L: LanguageExt>(
  bytes: &[u8],
  lang: L,
  expected: &ParseIdentity,
) -> Result<IndexedDoc<L>, DocumentFormatError> {
  let header = Header::read(bytes)?;
  check_limits(&header, bytes.len())?;
  let payload = bytes
    .get(HEADER_LEN..)
    .ok_or(DocumentFormatError::Truncated)?;
  if checksum::digest(payload) != header.payload_checksum {
    return Err(DocumentFormatError::ChecksumMismatch);
  }
  check_identity(&header, expected)?;

  let mut reader = Reader::new(payload);
  let language_key = reader.string(header.language_len as usize, "language key")?;
  if language_key != expected.language_key.as_str() {
    return Err(DocumentFormatError::LanguageMismatch {
      expected: expected.language_key.as_str().to_owned(),
      actual: language_key.to_owned(),
    });
  }
  let source_bytes = reader.bytes(header.source_len as usize)?;
  if checksum::digest(source_bytes) != header.source_hash {
    return Err(DocumentFormatError::SourceHashMismatch);
  }
  let source = std::str::from_utf8(source_bytes)
    .map_err(|_| DocumentFormatError::InvalidUtf8("source"))?
    .to_owned();

  let ts_language = lang.get_ts_language();
  let mut kinds = Vec::with_capacity(header.kind_count as usize);
  let mut seen_kinds = HashSet::with_capacity(header.kind_count as usize);
  for _ in 0..header.kind_count {
    let name = reader.length_prefixed_string("kind name")?.to_owned();
    let named = match reader.u8()? {
      0 => false,
      1 => true,
      _ => return Err(DocumentFormatError::InvalidData("invalid kind named flag")),
    };
    if !seen_kinds.insert((name.clone(), named)) {
      return Err(DocumentFormatError::InvalidData(
        "duplicate kind descriptor",
      ));
    }
    let runtime_id = ts_language.id_for_node_kind(&name, named);
    if runtime_id == 0
      || ts_language.node_kind_for_id(runtime_id) != Some(name.as_str())
      || ts_language.node_kind_is_named(runtime_id) != named
    {
      return Err(DocumentFormatError::GrammarMapping {
        category: "kind",
        name,
      });
    }
    kinds.push(KindEntry {
      name,
      named,
      runtime_id,
    });
  }

  let mut fields = Vec::with_capacity(header.field_count as usize);
  let mut seen_fields = HashSet::with_capacity(header.field_count as usize);
  for _ in 0..header.field_count {
    let name = reader.length_prefixed_string("field name")?.to_owned();
    if !seen_fields.insert(name.clone()) {
      return Err(DocumentFormatError::InvalidData(
        "duplicate field descriptor",
      ));
    }
    let runtime_id = ts_language
      .field_id_for_name(&name)
      .ok_or_else(|| DocumentFormatError::GrammarMapping {
        category: "field",
        name: name.clone(),
      })?
      .get();
    fields.push(FieldEntry { name, runtime_id });
  }

  let mut nodes = Vec::with_capacity(header.node_count as usize);
  for _ in 0..header.node_count {
    nodes.push(PackedNode {
      parent_delta: reader.u32()?,
      subtree_end: reader.u32()?,
      first_child: reader.u32()?,
      next_sibling: reader.u32()?,
      previous_sibling: reader.u32()?,
      next_observable: reader.u32()?,
      previous_observable: reader.u32()?,
      next_all_start: reader.u32()?,
      previous_all_start: reader.u32()?,
      child_count: reader.u32()?,
      kind: reader.u32()?,
      field: reader.u32()?,
      start_byte: reader.u64()?,
      end_byte: reader.u64()?,
      start_row: reader.u32()?,
      start_column: reader.u32()?,
      end_row: reader.u32()?,
      end_column: reader.u32()?,
      flags: reader.u8()?,
    });
  }
  if !reader.is_empty() {
    return Err(DocumentFormatError::InvalidData("trailing bytes"));
  }

  validate_arena(&source, &nodes, &kinds, &fields)?;
  Ok(IndexedDoc::from_parts(
    lang,
    Arc::new(source),
    Arc::new(Arena {
      nodes,
      kinds,
      fields,
    }),
    expected.clone(),
    DocumentOrdinal::new(header.document_ordinal),
  ))
}

pub(crate) struct EncodedDocumentMetadata {
  pub(crate) document: DocumentOrdinal,
  pub(crate) language: crate::LanguageKey,
  pub(crate) source_hash: crate::ContentHash,
}

pub(crate) fn inspect_metadata(
  bytes: &[u8],
) -> Result<EncodedDocumentMetadata, DocumentFormatError> {
  let header = Header::read(bytes)?;
  check_limits(&header, bytes.len())?;
  let payload = bytes
    .get(HEADER_LEN..)
    .ok_or(DocumentFormatError::Truncated)?;
  if checksum::digest(payload) != header.payload_checksum {
    return Err(DocumentFormatError::ChecksumMismatch);
  }
  let mut reader = Reader::new(payload);
  let language = reader
    .string(header.language_len as usize, "language key")?
    .to_owned();
  let source = reader.bytes(header.source_len as usize)?;
  if checksum::digest(source) != header.source_hash {
    return Err(DocumentFormatError::SourceHashMismatch);
  }
  Ok(EncodedDocumentMetadata {
    document: DocumentOrdinal::new(header.document_ordinal),
    language: crate::LanguageKey::new(language),
    source_hash: crate::ContentHash::new(header.source_hash),
  })
}

/// Splits a valid-format document at its exact source section for pack-level deduplication.
///
/// The chunks concatenate to the original byte stream. Invalid or foreign
/// input remains one opaque chunk so storage can still carry caller-owned data.
pub(crate) fn storage_chunks(bytes: &[u8]) -> Vec<&[u8]> {
  let Ok(header) = Header::read(bytes) else {
    return vec![bytes];
  };
  let Ok(source_len) = usize::try_from(header.source_len) else {
    return vec![bytes];
  };
  let Some(source_start) = HEADER_LEN.checked_add(header.language_len as usize) else {
    return vec![bytes];
  };
  let Some(source_end) = source_start.checked_add(source_len) else {
    return vec![bytes];
  };
  if source_end > bytes.len() {
    return vec![bytes];
  }
  [
    &bytes[..source_start],
    &bytes[source_start..source_end],
    &bytes[source_end..],
  ]
  .into_iter()
  .filter(|chunk| !chunk.is_empty())
  .collect()
}

fn check_identity(header: &Header, expected: &ParseIdentity) -> Result<(), DocumentFormatError> {
  for (actual, expected, label) in [
    (
      &header.grammar_fingerprint,
      &expected.grammar_fingerprint,
      "grammar",
    ),
    (
      &header.injection_fingerprint,
      &expected.injection_fingerprint,
      "injection configuration",
    ),
    (
      &header.parser_options_fingerprint,
      &expected.parser_options_fingerprint,
      "parser options",
    ),
  ] {
    if actual != expected {
      return Err(DocumentFormatError::ParseIdentityMismatch(label));
    }
  }
  Ok(())
}

fn check_limits(header: &Header, total_bytes: usize) -> Result<(), DocumentFormatError> {
  let source_len = usize::try_from(header.source_len)
    .map_err(|_| DocumentFormatError::LimitExceeded("source bytes"))?;
  if source_len > MAX_SOURCE_BYTES {
    return Err(DocumentFormatError::LimitExceeded("source bytes"));
  }
  if header.node_count as usize > MAX_NODES {
    return Err(DocumentFormatError::LimitExceeded("node count"));
  }
  if header.kind_count as usize > MAX_DICTIONARY_ENTRIES
    || header.field_count as usize > MAX_DICTIONARY_ENTRIES
  {
    return Err(DocumentFormatError::LimitExceeded("dictionary entries"));
  }
  if header.language_len as usize > MAX_STRING_BYTES {
    return Err(DocumentFormatError::LimitExceeded("language key"));
  }
  let node_bytes = (header.node_count as usize)
    .checked_mul(NODE_BYTES)
    .ok_or(DocumentFormatError::LimitExceeded("declared lengths"))?;
  let fixed_minimum = HEADER_LEN
    .checked_add(header.language_len as usize)
    .and_then(|size| size.checked_add(source_len))
    .and_then(|size| size.checked_add(node_bytes))
    .ok_or(DocumentFormatError::LimitExceeded("declared lengths"))?;
  if fixed_minimum > total_bytes {
    return Err(DocumentFormatError::Truncated);
  }
  Ok(())
}

fn validate_arena(
  source: &str,
  nodes: &[PackedNode],
  kinds: &[KindEntry],
  fields: &[FieldEntry],
) -> Result<(), DocumentFormatError> {
  if nodes.is_empty() {
    return Err(DocumentFormatError::InvalidData("empty node arena"));
  }
  let expected_newlines: Vec<_> = source
    .bytes()
    .enumerate()
    .filter_map(|(offset, byte)| (byte == b'\n').then_some(offset as u64))
    .collect();
  if nodes[0].parent_delta != 0 || nodes[0].subtree_end as usize != nodes.len() {
    return Err(DocumentFormatError::InvalidData("invalid root topology"));
  }

  for (ordinal, node) in nodes.iter().enumerate() {
    if node.flags & !VALID_FLAGS != 0 {
      return Err(DocumentFormatError::InvalidData("unknown node flags"));
    }
    let kind = kinds
      .get(node.kind as usize)
      .ok_or(DocumentFormatError::InvalidData(
        "kind ordinal out of bounds",
      ))?;
    if kind.named != (node.flags & NAMED != 0) {
      return Err(DocumentFormatError::InvalidData("node/kind named mismatch"));
    }
    if node.field != NONE && fields.get(node.field as usize).is_none() {
      return Err(DocumentFormatError::InvalidData(
        "field ordinal out of bounds",
      ));
    }
    let start = usize::try_from(node.start_byte)
      .map_err(|_| DocumentFormatError::InvalidData("node range out of bounds"))?;
    let end = usize::try_from(node.end_byte)
      .map_err(|_| DocumentFormatError::InvalidData("node range out of bounds"))?;
    if start > end
      || end > source.len()
      || !source.is_char_boundary(start)
      || !source.is_char_boundary(end)
    {
      return Err(DocumentFormatError::InvalidData("invalid node range"));
    }
    validate_position(
      start,
      node.start_row,
      node.start_column,
      source.len(),
      &expected_newlines,
    )?;
    validate_position(
      end,
      node.end_row,
      node.end_column,
      source.len(),
      &expected_newlines,
    )?;

    let subtree_end = node.subtree_end as usize;
    if subtree_end <= ordinal || subtree_end > nodes.len() {
      return Err(DocumentFormatError::InvalidData("invalid subtree end"));
    }
    if ordinal == 0 {
      if node.field != NONE || node.next_sibling != NONE || node.previous_sibling != NONE {
        return Err(DocumentFormatError::InvalidData(
          "root has an incoming edge",
        ));
      }
    } else {
      if node.parent_delta == 0 || node.parent_delta as usize > ordinal {
        return Err(DocumentFormatError::InvalidData("invalid parent delta"));
      }
      let parent = ordinal - node.parent_delta as usize;
      if nodes[parent].subtree_end as usize <= ordinal {
        return Err(DocumentFormatError::InvalidData(
          "parent does not contain child",
        ));
      }
    }
    for sibling in [
      node.next_observable,
      node.previous_observable,
      node.next_all_start,
      node.previous_all_start,
    ] {
      if sibling != NONE {
        let sibling = sibling as usize;
        let sibling_node = nodes.get(sibling).ok_or(DocumentFormatError::InvalidData(
          "observable sibling out of bounds",
        ))?;
        let sibling_parent = sibling
          .checked_sub(sibling_node.parent_delta as usize)
          .ok_or(DocumentFormatError::InvalidData(
            "observable sibling has invalid parent",
          ))?;
        let parent = ordinal
          .checked_sub(node.parent_delta as usize)
          .unwrap_or(ordinal);
        if sibling_parent != parent {
          return Err(DocumentFormatError::InvalidData(
            "observable sibling has wrong parent",
          ));
        }
      }
    }
    for sibling in [node.next_observable, node.next_all_start] {
      if sibling != NONE && sibling as usize <= ordinal {
        return Err(DocumentFormatError::InvalidData(
          "forward sibling does not point forward",
        ));
      }
    }
    for sibling in [node.previous_observable, node.previous_all_start] {
      if sibling != NONE && sibling as usize >= ordinal {
        return Err(DocumentFormatError::InvalidData(
          "previous sibling does not point backward",
        ));
      }
    }

    if node.child_count == 0 {
      if node.first_child != NONE || subtree_end != ordinal + 1 {
        return Err(DocumentFormatError::InvalidData("invalid leaf topology"));
      }
      continue;
    }
    if node.first_child as usize != ordinal + 1 {
      return Err(DocumentFormatError::InvalidData(
        "first child is not preorder-adjacent",
      ));
    }
    let mut child = node.first_child;
    let mut previous_child = NONE;
    for child_index in 0..node.child_count {
      let child_ordinal = child as usize;
      let child_node = nodes
        .get(child_ordinal)
        .ok_or(DocumentFormatError::InvalidData(
          "child ordinal out of bounds",
        ))?;
      if child_node.parent_delta as usize != child_ordinal - ordinal {
        return Err(DocumentFormatError::InvalidData("child has wrong parent"));
      }
      if child_node.previous_sibling != previous_child {
        return Err(DocumentFormatError::InvalidData(
          "invalid previous sibling topology",
        ));
      }
      let is_last = child_index + 1 == node.child_count;
      if is_last {
        if child_node.next_sibling != NONE || child_node.subtree_end != node.subtree_end {
          return Err(DocumentFormatError::InvalidData(
            "invalid last child topology",
          ));
        }
      } else {
        if child_node.next_sibling != child_node.subtree_end {
          return Err(DocumentFormatError::InvalidData(
            "non-contiguous sibling topology",
          ));
        }
        child = child_node.next_sibling;
      }
      previous_child = child_ordinal as u32;
    }
  }
  Ok(())
}

fn validate_position(
  offset: usize,
  row: u32,
  column: u32,
  source_len: usize,
  newline_offsets: &[u64],
) -> Result<(), DocumentFormatError> {
  let row = row as usize;
  if row > newline_offsets.len() {
    return Err(DocumentFormatError::InvalidData("invalid node position"));
  }
  let line_start = row
    .checked_sub(1)
    .and_then(|previous| newline_offsets.get(previous))
    .map_or(0, |newline| *newline as usize + 1);
  let line_end = newline_offsets
    .get(row)
    .map_or(source_len, |newline| *newline as usize);
  if offset < line_start || offset > line_end || offset - line_start != column as usize {
    return Err(DocumentFormatError::InvalidData("invalid node position"));
  }
  Ok(())
}

fn write_string(output: &mut Vec<u8>, value: &str) {
  output.extend_from_slice(&(value.len() as u32).to_le_bytes());
  output.extend_from_slice(value.as_bytes());
}

pub(super) struct Reader<'a> {
  bytes: &'a [u8],
  offset: usize,
}

impl<'a> Reader<'a> {
  pub(super) const fn new(bytes: &'a [u8]) -> Self {
    Self { bytes, offset: 0 }
  }

  fn bytes(&mut self, count: usize) -> Result<&'a [u8], DocumentFormatError> {
    let end = self
      .offset
      .checked_add(count)
      .ok_or(DocumentFormatError::Truncated)?;
    let bytes = self
      .bytes
      .get(self.offset..end)
      .ok_or(DocumentFormatError::Truncated)?;
    self.offset = end;
    Ok(bytes)
  }

  fn string(
    &mut self,
    count: usize,
    category: &'static str,
  ) -> Result<&'a str, DocumentFormatError> {
    std::str::from_utf8(self.bytes(count)?).map_err(|_| DocumentFormatError::InvalidUtf8(category))
  }

  fn length_prefixed_string(
    &mut self,
    category: &'static str,
  ) -> Result<&'a str, DocumentFormatError> {
    let count = self.u32()? as usize;
    if count > MAX_STRING_BYTES {
      return Err(DocumentFormatError::LimitExceeded(category));
    }
    self.string(count, category)
  }

  fn u8(&mut self) -> Result<u8, DocumentFormatError> {
    Ok(self.bytes(1)?[0])
  }

  pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N], DocumentFormatError> {
    Ok(self.bytes(N)?.try_into().expect("slice length was checked"))
  }

  pub(super) fn u16(&mut self) -> Result<u16, DocumentFormatError> {
    Ok(u16::from_le_bytes(self.array()?))
  }

  pub(super) fn u32(&mut self) -> Result<u32, DocumentFormatError> {
    Ok(u32::from_le_bytes(self.array()?))
  }

  pub(super) fn u64(&mut self) -> Result<u64, DocumentFormatError> {
    Ok(u64::from_le_bytes(self.array()?))
  }

  fn is_empty(&self) -> bool {
    self.offset == self.bytes.len()
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::document::arena::NAMED;

  fn valid_root() -> PackedNode {
    PackedNode {
      parent_delta: 0,
      subtree_end: 1,
      first_child: NONE,
      next_sibling: NONE,
      previous_sibling: NONE,
      next_observable: NONE,
      previous_observable: NONE,
      next_all_start: NONE,
      previous_all_start: NONE,
      child_count: 0,
      kind: 0,
      field: NONE,
      start_byte: 0,
      end_byte: 1,
      start_row: 0,
      start_column: 0,
      end_row: 0,
      end_column: 1,
      flags: NAMED,
    }
  }

  fn kinds() -> Vec<KindEntry> {
    vec![KindEntry {
      name: "program".to_owned(),
      named: true,
      runtime_id: 1,
    }]
  }

  #[test]
  fn arena_validation_rejects_invalid_node_range() {
    let mut root = valid_root();
    root.end_byte = 2;
    assert_eq!(
      validate_arena("x", &[root], &kinds(), &[]),
      Err(DocumentFormatError::InvalidData("invalid node range"))
    );
  }

  #[test]
  fn arena_validation_rejects_invalid_node_topology() {
    let mut root = valid_root();
    root.child_count = 1;
    root.first_child = 1;
    assert!(matches!(
      validate_arena("x", &[root], &kinds(), &[]),
      Err(DocumentFormatError::InvalidData(_))
    ));
  }
}
