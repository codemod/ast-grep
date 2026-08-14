use super::postings::{
  DocumentCoordinate, DocumentPosting, FilePosting, NodeCoordinate, NodePosting, PostingSet,
};
use super::stats::ProjectionStats;
use crate::document::IndexedDoc;
use crate::document::arena::{ERROR, EXTRA, MISSING, NAMED, NONE, VALID_FLAGS};
use crate::format::checksum;
use crate::query::{DocumentCandidates, FileCandidates, NodeCandidates, RelationTraversal};
use crate::{ContentHash, FileOrdinal, LanguageKey, NodeOrdinal, ParseIdentity, SnapshotId};
use ast_grep_core::Position;
use ast_grep_core::language::Language;
use ast_grep_core::source::{Doc, Edit, SgNode};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use thiserror::Error;

const MAGIC: &[u8; 8] = b"SGCSTPRJ";
const CODEC_VERSION: u16 = 8;
const HEADER_LEN: usize = 52;
const MAX_PROJECTION_BYTES: usize = 1 << 30;
const TEXT_MAGIC: &[u8; 8] = b"SGCSTTXT";
const TEXT_CODEC_VERSION: u16 = 1;
const ROUTE_MAGIC: &[u8; 8] = b"SGCSTRTE";
const ROUTE_CODEC_VERSION: u16 = 9;
const TOKEN_ROUTE_GRAM_WIDTH: usize = 6;
const TOKEN_ROUTE_BITS_PER_GRAM: usize = 12;
const TOKEN_ROUTE_HASHES: u64 = 8;
const PATTERN_ROUTE_MAX_DEPTH: usize = 8;
const MAX_ROUTE_BYTES: usize = 256 << 20;

/// Current semantic schema of rebuildable projection blocks.
pub const PROJECTION_SCHEMA_VERSION: u16 = 9;

/// Snapshot and coverage identity embedded in every persisted projection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectionBinding {
  schema_version: u16,
  snapshot: SnapshotId,
  generation: u64,
  language: LanguageKey,
  parse_identity: Option<ParseIdentity>,
  coverage: Vec<FileOrdinal>,
  source_hashes: Vec<ContentHash>,
  document_coverage: Vec<DocumentCoordinate>,
}

impl ProjectionBinding {
  /// Returns the projection schema version.
  pub const fn schema_version(&self) -> u16 {
    self.schema_version
  }

  /// Returns the snapshot identity.
  pub const fn snapshot(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the immutable snapshot generation.
  pub const fn generation(&self) -> u64 {
    self.generation
  }

  /// Returns the language whose runtime kind IDs are used by this block.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the declared file coverage in ascending ordinal order.
  pub fn coverage(&self) -> &[FileOrdinal] {
    &self.coverage
  }

  /// Returns the exact source hash paired with a covered file.
  pub fn source_hash(&self, file: FileOrdinal) -> Option<ContentHash> {
    self
      .coverage
      .binary_search(&file)
      .ok()
      .map(|index| self.source_hashes[index])
  }

  /// Returns the exact covered document coordinates in ascending order.
  pub fn document_coverage(&self) -> &[DocumentCoordinate] {
    &self.document_coverage
  }

  /// Returns the parse identity shared by projected documents.
  pub const fn parse_identity(&self) -> Option<&ParseIdentity> {
    self.parse_identity.as_ref()
  }

  pub(crate) fn rebound(&self, snapshot: SnapshotId, generation: u64) -> Self {
    let mut binding = self.clone();
    binding.snapshot = snapshot;
    binding.generation = generation;
    binding
  }

  fn has_same_immutable_content(&self, other: &Self) -> bool {
    self.schema_version == other.schema_version
      && self.language == other.language
      && self.parse_identity == other.parse_identity
      && self.coverage == other.coverage
      && self.source_hashes == other.source_hashes
      && self.document_coverage == other.document_coverage
  }

  pub(crate) fn validate_complete(
    &self,
    snapshot: SnapshotId,
    generation: u64,
    language: &LanguageKey,
    expected_coverage: &[FileOrdinal],
    expected_documents: &[DocumentCoordinate],
  ) -> Result<(), ProjectionError> {
    self.validate_identity(snapshot, generation, language)?;
    if self.document_coverage != expected_documents {
      return Err(ProjectionError::PartialCoverage {
        expected: expected_documents.len() as u32,
        actual: self.document_coverage.len() as u32,
      });
    };
    if self.coverage != expected_coverage {
      return Err(ProjectionError::InvalidData(
        "file coverage differs from covered document files",
      ));
    }
    Ok(())
  }

  pub(crate) fn validate_identity(
    &self,
    snapshot: SnapshotId,
    generation: u64,
    language: &LanguageKey,
  ) -> Result<(), ProjectionError> {
    if self.schema_version != PROJECTION_SCHEMA_VERSION {
      return Err(ProjectionError::SchemaMismatch {
        expected: PROJECTION_SCHEMA_VERSION,
        actual: self.schema_version,
      });
    }
    if self.snapshot != snapshot {
      return Err(ProjectionError::SnapshotMismatch {
        expected: snapshot,
        actual: self.snapshot,
      });
    }
    if self.generation != generation {
      return Err(ProjectionError::GenerationMismatch {
        expected: generation,
        actual: self.generation,
      });
    }
    if &self.language != language {
      return Err(ProjectionError::LanguageMismatch {
        expected: language.clone(),
        actual: self.language.clone(),
      });
    }
    if !strictly_sorted(&self.coverage) {
      return Err(ProjectionError::InvalidData(
        "file coverage is not sorted and unique",
      ));
    }
    if self.source_hashes.len() != self.coverage.len() {
      return Err(ProjectionError::InvalidData(
        "projection source hashes do not match file coverage",
      ));
    }
    if !strictly_sorted(&self.document_coverage) {
      return Err(ProjectionError::InvalidData(
        "document coverage is not sorted and unique",
      ));
    }
    if self
      .document_coverage
      .iter()
      .any(|coordinate| self.coverage.binary_search(&coordinate.file()).is_err())
    {
      return Err(ProjectionError::InvalidData(
        "document coverage is outside file coverage",
      ));
    }
    Ok(())
  }
}

/// A checked projection failure. Callers can fall back only for [`ProjectionAvailability::Missing`].
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ProjectionError {
  /// The projection block has the wrong magic bytes.
  #[error("invalid projection magic")]
  BadMagic,
  /// The projection codec version is not supported.
  #[error("unsupported projection codec version {0}")]
  UnsupportedVersion(u16),
  /// The projection ended before its declared payload was complete.
  #[error("truncated projection data")]
  Truncated,
  /// The projection payload checksum does not match.
  #[error("projection checksum mismatch")]
  ChecksumMismatch,
  /// A defensive projection size limit was exceeded.
  #[error("projection size limit exceeded")]
  LimitExceeded,
  /// The decoded projection violates a structural invariant.
  #[error("invalid projection data: {0}")]
  InvalidData(&'static str),
  /// Posting algebra was attempted across unequal coordinate universes.
  #[error("posting sets belong to different coordinate universes")]
  DomainMismatch,
  /// A coordinate is not part of this projection's declared domain.
  #[error("coordinate is outside the projection domain")]
  CoordinateOutsideDomain,
  /// The schema recorded by the projection is incompatible.
  #[error("projection schema mismatch: expected {expected}, found {actual}")]
  SchemaMismatch {
    /// Required schema.
    expected: u16,
    /// Encoded schema.
    actual: u16,
  },
  /// The projection belongs to another snapshot.
  #[error("projection snapshot mismatch: expected {expected}, found {actual}")]
  SnapshotMismatch {
    /// Required snapshot.
    expected: SnapshotId,
    /// Encoded snapshot.
    actual: SnapshotId,
  },
  /// The projection belongs to another snapshot generation.
  #[error("projection generation mismatch: expected {expected}, found {actual}")]
  GenerationMismatch {
    /// Required generation.
    expected: u64,
    /// Encoded generation.
    actual: u64,
  },
  /// The projection uses another language's runtime kind domain.
  #[error("projection language mismatch: expected {expected}, found {actual}")]
  LanguageMismatch {
    /// Required language.
    expected: LanguageKey,
    /// Encoded language.
    actual: LanguageKey,
  },
  /// A projection requested as complete does not cover exactly the snapshot's language documents.
  #[error("partial projection coverage: expected {expected} documents, found {actual}")]
  PartialCoverage {
    /// Expected document count.
    expected: u32,
    /// Declared document count.
    actual: u32,
  },
}

/// Whether a rebuildable projection exists for a pinned snapshot.
#[derive(Clone, Debug)]
pub enum ProjectionAvailability {
  /// No block exists; query execution must conservatively traverse canonical arenas.
  Missing,
  /// A complete, checked projection is available.
  Available(Box<ProjectionIndex>),
}

/// Builder for a compact global term-to-shard routing index.
pub struct ProjectionRouteBuilder {
  snapshot: SnapshotId,
  generation: u64,
  language: LanguageKey,
  coverage: BTreeSet<FileOrdinal>,
  document_coverage: BTreeSet<DocumentCoordinate>,
  kinds: BTreeMap<u16, Vec<u32>>,
  bytes: Vec<Vec<u32>>,
  pairs: Vec<Vec<u32>>,
  trigrams: Vec<Vec<u32>>,
  token_gram_blooms: Vec<TokenGramBloom>,
  pattern_path_blooms: Vec<TokenGramBloom>,
  shard_hashes: Vec<[u8; 32]>,
  shard_count: u32,
}

impl ProjectionRouteBuilder {
  /// Creates an empty router for one snapshot generation and language.
  pub fn new(snapshot: SnapshotId, generation: u64, language: LanguageKey) -> Self {
    Self {
      snapshot,
      generation,
      language,
      coverage: BTreeSet::new(),
      document_coverage: BTreeSet::new(),
      kinds: BTreeMap::new(),
      bytes: vec![Vec::new(); 256],
      pairs: vec![Vec::new(); 65_536],
      trigrams: Vec::new(),
      token_gram_blooms: Vec::new(),
      pattern_path_blooms: Vec::new(),
      shard_hashes: Vec::new(),
      shard_count: 0,
    }
  }

  /// Adds one document-disjoint projection shard in persistent shard order.
  pub fn add_shard(&mut self, shard: &ProjectionIndex) -> Result<(), ProjectionError> {
    shard
      .binding()
      .validate_identity(self.snapshot, self.generation, &self.language)?;
    if shard
      .binding()
      .document_coverage()
      .iter()
      .any(|coordinate| self.document_coverage.contains(coordinate))
    {
      return Err(ProjectionError::InvalidData(
        "routing shards overlap at a document coordinate",
      ));
    }
    self
      .document_coverage
      .extend(shard.binding().document_coverage().iter().copied());
    self
      .coverage
      .extend(shard.binding().coverage().iter().copied());
    let shard_id = self.shard_count;
    self.shard_hashes.push(shard.graph_hash()?);
    self.shard_count = self
      .shard_count
      .checked_add(1)
      .ok_or(ProjectionError::LimitExceeded)?;
    for posting in &shard.payload.kinds {
      self
        .kinds
        .entry(posting.runtime_kind)
        .or_default()
        .push(shard_id);
    }
    add_dense_route_atoms(&mut self.bytes, &shard.payload.bytes, shard_id);
    add_dense_route_atoms(&mut self.pairs, &shard.payload.pairs, shard_id);
    debug_assert_eq!(self.trigrams.len(), shard_id as usize);
    self.trigrams.push(
      shard
        .payload
        .trigrams
        .iter()
        .map(|posting| atom_key(&posting.atom))
        .collect(),
    );
    debug_assert_eq!(self.token_gram_blooms.len(), shard_id as usize);
    self
      .token_gram_blooms
      .push(TokenGramBloom::from_hashes(&shard_token_grams(shard)));
    self
      .pattern_path_blooms
      .push(TokenGramBloom::from_hashes(&shard_pattern_paths(shard)));
    Ok(())
  }

  pub(crate) fn add_reused_shards(
    &mut self,
    route: &ProjectionRouteIndex,
    reused: &[(u32, ProjectionBinding)],
  ) -> Result<(), ProjectionError> {
    if route.language != self.language {
      return Err(ProjectionError::LanguageMismatch {
        expected: self.language.clone(),
        actual: route.language.clone(),
      });
    }
    let mut remap = vec![None; route.shard_count as usize];
    for (old_shard, binding) in reused {
      binding.validate_identity(self.snapshot, self.generation, &self.language)?;
      let old_index = *old_shard as usize;
      if old_index >= remap.len() || remap[old_index].is_some() {
        return Err(ProjectionError::InvalidData(
          "reused route shard is duplicated or out of range",
        ));
      }
      if binding
        .document_coverage()
        .iter()
        .any(|coordinate| self.document_coverage.contains(coordinate))
      {
        return Err(ProjectionError::InvalidData(
          "routing shards overlap at a document coordinate",
        ));
      }
      let new_shard = self.shard_count;
      remap[old_index] = Some(new_shard);
      self
        .token_gram_blooms
        .push(route.token_gram_blooms[old_index].clone());
      self
        .pattern_path_blooms
        .push(route.pattern_path_blooms[old_index].clone());
      self
        .document_coverage
        .extend(binding.document_coverage().iter().copied());
      self.coverage.extend(binding.coverage().iter().copied());
      self.shard_hashes.push(route.shard_hashes[old_index]);
      self.shard_count = self
        .shard_count
        .checked_add(1)
        .ok_or(ProjectionError::LimitExceeded)?;
    }
    import_reused_kind_routes(&mut self.kinds, &route.kinds, &remap);
    import_reused_dense_routes(&mut self.bytes, &route.bytes, &remap);
    import_reused_dense_routes(&mut self.pairs, &route.pairs, &remap);
    self
      .trigrams
      .resize_with(self.shard_count as usize, Vec::new);
    import_reused_trigram_routes(&mut self.trigrams, &route.trigrams, &remap);
    Ok(())
  }

  /// Finishes the immutable router.
  pub fn finish(self) -> ProjectionRouteIndex {
    ProjectionRouteIndex {
      snapshot: self.snapshot,
      generation: self.generation,
      language: self.language,
      coverage: self.coverage.into_iter().collect(),
      shard_hashes: self.shard_hashes,
      shard_count: self.shard_count,
      kinds: self.kinds.into_iter().collect(),
      bytes: dense_route_map(self.bytes, 1),
      pairs: dense_route_map(self.pairs, 2),
      trigrams: trigram_route_map(self.trigrams),
      token_gram_blooms: self.token_gram_blooms,
      pattern_path_blooms: self.pattern_path_blooms,
    }
  }
}

fn shard_token_grams(shard: &ProjectionIndex) -> Vec<u64> {
  let mut atoms = shard
    .payload
    .tokens
    .iter()
    .flat_map(|posting| {
      posting
        .token
        .windows(TOKEN_ROUTE_GRAM_WIDTH)
        .map(token_gram_hash)
    })
    .collect::<Vec<_>>();
  atoms.sort_unstable();
  atoms.dedup();
  atoms
}

fn token_gram_hash(gram: &[u8]) -> u64 {
  fnv1a(0xcbf2_9ce4_8422_2325, gram)
}

fn shard_pattern_paths(shard: &ProjectionIndex) -> Vec<u64> {
  let mut hashes = Vec::new();
  for posting in &shard.payload.tokens {
    for &leaf in &posting.nodes {
      let leaf_node = &shard.payload.nodes[leaf as usize];
      let leaf_len = leaf_node.end_byte.saturating_sub(leaf_node.start_byte) as usize;
      if leaf_node.flags & NAMED == 0
        || posting.token.len() != leaf_len
        || !is_structural_route_token(&posting.token)
      {
        continue;
      }
      let mut reversed_path = Vec::with_capacity(PATTERN_ROUTE_MAX_DEPTH);
      let mut current = Some(leaf);
      while let Some(rank) = current.filter(|_| reversed_path.len() < PATTERN_ROUTE_MAX_DEPTH) {
        let node = &shard.payload.nodes[rank as usize];
        reversed_path.push(node.runtime_kind);
        hashes.push(pattern_path_hash(
          &posting.token,
          reversed_path.iter().rev().copied(),
        ));
        current = node.parent;
      }
    }
  }
  hashes.sort_unstable();
  hashes.dedup();
  hashes
}

fn is_structural_route_token(text: &[u8]) -> bool {
  text.len() >= TOKEN_ROUTE_GRAM_WIDTH
    && text
      .iter()
      .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'$'))
}

fn pattern_path_hash(text: &[u8], kind_path: impl IntoIterator<Item = u16>) -> u64 {
  let mut hash = fnv1a(0xcbf2_9ce4_8422_2325, text);
  hash = fnv1a(hash, &[0xff]);
  for kind in kind_path {
    hash = fnv1a(hash, &kind.to_le_bytes());
  }
  hash
}

fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
  for &byte in bytes {
    hash = (hash ^ u64::from(byte)).wrapping_mul(0x1000_0000_01b3);
  }
  hash
}

#[derive(Clone, Debug)]
struct TokenGramBloom {
  bits: Vec<u64>,
}

impl TokenGramBloom {
  fn from_hashes(hashes: &[u64]) -> Self {
    let word_count = hashes
      .len()
      .saturating_mul(TOKEN_ROUTE_BITS_PER_GRAM)
      .div_ceil(64)
      .max(1);
    let mut bloom = Self {
      bits: vec![0; word_count],
    };
    for &hash in hashes {
      bloom.insert(hash);
    }
    bloom
  }

  fn insert(&mut self, hash: u64) {
    let second = hash.rotate_left(31) | 1;
    for index in 0..TOKEN_ROUTE_HASHES {
      let bit = hash.wrapping_add(index.wrapping_mul(second)) as usize % (self.bits.len() * 64);
      self.bits[bit / 64] |= 1 << (bit % 64);
    }
  }

  fn contains(&self, hash: u64) -> bool {
    let second = hash.rotate_left(31) | 1;
    (0..TOKEN_ROUTE_HASHES).all(|index| {
      let bit = hash.wrapping_add(index.wrapping_mul(second)) as usize % (self.bits.len() * 64);
      self.bits[bit / 64] & (1 << (bit % 64)) != 0
    })
  }
}

fn import_reused_kind_routes(
  target: &mut BTreeMap<u16, Vec<u32>>,
  source: &[(u16, Vec<u32>)],
  remap: &[Option<u32>],
) {
  for (key, shards) in source {
    let mapped = shards
      .iter()
      .filter_map(|&shard| remap[shard as usize])
      .collect::<Vec<_>>();
    if !mapped.is_empty() {
      target.entry(*key).or_default().extend(mapped);
    }
  }
}

fn import_reused_dense_routes(
  target: &mut [Vec<u32>],
  source: &[(Vec<u8>, Vec<u32>)],
  remap: &[Option<u32>],
) {
  for (key, shards) in source {
    let mapped = shards
      .iter()
      .filter_map(|&shard| remap[shard as usize])
      .collect::<Vec<_>>();
    if !mapped.is_empty() {
      target[atom_key(key) as usize].extend(mapped);
    }
  }
}

fn import_reused_trigram_routes(
  target: &mut [Vec<u32>],
  source: &[(Vec<u8>, Vec<u32>)],
  remap: &[Option<u32>],
) {
  for (key, shards) in source {
    let key = atom_key(key);
    for shard in shards.iter().filter_map(|&shard| remap[shard as usize]) {
      target[shard as usize].push(key);
    }
  }
}

fn add_dense_route_atoms(routes: &mut [Vec<u32>], postings: &[PostingRecord], shard: u32) {
  for posting in postings {
    routes[atom_key(&posting.atom) as usize].push(shard);
  }
}

fn atom_key(atom: &[u8]) -> u32 {
  atom
    .iter()
    .fold(0, |key, &byte| (key << 8) | u32::from(byte))
}

fn atom_bytes(key: u32, width: usize) -> Vec<u8> {
  key.to_be_bytes()[4 - width..].to_vec()
}

fn dense_route_map(routes: Vec<Vec<u32>>, width: usize) -> Vec<(Vec<u8>, Vec<u32>)> {
  routes
    .into_iter()
    .enumerate()
    .filter_map(|(key, shards)| {
      (!shards.is_empty()).then(|| (atom_bytes(key as u32, width), shards))
    })
    .collect()
}

fn trigram_route_map(shards: Vec<Vec<u32>>) -> Vec<(Vec<u8>, Vec<u32>)> {
  let worker_count = std::thread::available_parallelism()
    .map_or(1, usize::from)
    .min(16)
    .min(256);
  let next_prefix = AtomicUsize::new(0);
  let (sender, receiver) = mpsc::sync_channel(worker_count * 2);
  let mut prefixes = (0..256).map(|_| None).collect::<Vec<_>>();
  std::thread::scope(|scope| {
    for _ in 0..worker_count {
      let sender = sender.clone();
      let next_prefix = &next_prefix;
      let shards = &shards;
      scope.spawn(move || {
        loop {
          let prefix = next_prefix.fetch_add(1, Ordering::Relaxed);
          if prefix >= 256 {
            break;
          }
          if sender
            .send((prefix, trigram_prefix_routes(shards, prefix as u32)))
            .is_err()
          {
            break;
          }
        }
      });
    }
    drop(sender);
    for (prefix, routes) in receiver {
      prefixes[prefix] = Some(routes);
    }
  });
  prefixes.into_iter().flatten().flatten().collect()
}

fn trigram_prefix_routes(shards: &[Vec<u32>], prefix: u32) -> Vec<(Vec<u8>, Vec<u32>)> {
  let lower = prefix << 16;
  let upper = (prefix + 1) << 16;
  let mut routes = vec![Vec::new(); 65_536];
  for (shard, atoms) in shards.iter().enumerate() {
    let start = atoms.partition_point(|&atom| atom < lower);
    let end = atoms.partition_point(|&atom| atom < upper);
    for &atom in &atoms[start..end] {
      routes[(atom & 0xFFFF) as usize].push(shard as u32);
    }
  }
  routes
    .into_iter()
    .enumerate()
    .filter_map(|(suffix, shards)| {
      (!shards.is_empty()).then(|| (atom_bytes(lower | suffix as u32, 3), shards))
    })
    .collect()
}

/// Compact exact routing from query atoms to projection shard ordinals.
#[derive(Clone, Debug)]
pub struct ProjectionRouteIndex {
  snapshot: SnapshotId,
  generation: u64,
  language: LanguageKey,
  coverage: Vec<FileOrdinal>,
  shard_hashes: Vec<[u8; 32]>,
  shard_count: u32,
  kinds: Vec<(u16, Vec<u32>)>,
  bytes: Vec<(Vec<u8>, Vec<u32>)>,
  pairs: Vec<(Vec<u8>, Vec<u32>)>,
  trigrams: Vec<(Vec<u8>, Vec<u32>)>,
  token_gram_blooms: Vec<TokenGramBloom>,
  pattern_path_blooms: Vec<TokenGramBloom>,
}

impl ProjectionRouteIndex {
  /// Returns the bound snapshot.
  pub const fn snapshot(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the bound generation.
  pub const fn generation(&self) -> u64 {
    self.generation
  }

  /// Returns the bound language.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the exact covered files.
  pub fn coverage(&self) -> &[FileOrdinal] {
    &self.coverage
  }

  pub(crate) fn shard_hashes(&self) -> &[[u8; 32]] {
    &self.shard_hashes
  }

  /// Returns a sound ordered shard superset for a compiled candidate expression.
  pub fn candidate_shards(&self, candidates: &NodeCandidates) -> Vec<u32> {
    self.route_nodes(candidates).into_iter().collect()
  }

  /// Encodes the checksummed routing block.
  pub fn encode(&self) -> Vec<u8> {
    let mut payload = BinaryWriter::default();
    payload.u128(self.snapshot.get());
    payload.u64(self.generation);
    payload.bytes_with_len(self.language.as_str().as_bytes());
    payload.delta_files(&self.coverage);
    payload.u32(self.shard_count);
    for hash in &self.shard_hashes {
      payload.0.extend_from_slice(hash);
    }
    write_route_section(&mut payload, &self.kinds, |writer, kind| writer.u16(*kind));
    write_route_section(&mut payload, &self.bytes, |writer, atom| {
      writer.0.extend_from_slice(atom)
    });
    write_route_section(&mut payload, &self.pairs, |writer, atom| {
      writer.0.extend_from_slice(atom)
    });
    write_route_section(&mut payload, &self.trigrams, |writer, atom| {
      writer.0.extend_from_slice(atom)
    });
    payload.len(self.token_gram_blooms.len());
    for bloom in &self.token_gram_blooms {
      payload.len(bloom.bits.len());
      for &word in &bloom.bits {
        payload.u64(word);
      }
    }
    payload.len(self.pattern_path_blooms.len());
    for bloom in &self.pattern_path_blooms {
      payload.len(bloom.bits.len());
      for &word in &bloom.bits {
        payload.u64(word);
      }
    }
    assert!(
      payload.0.len() <= MAX_ROUTE_BYTES,
      "projection route exceeds codec limit"
    );
    let mut encoded = Vec::with_capacity(HEADER_LEN + payload.0.len());
    encoded.extend_from_slice(ROUTE_MAGIC);
    encoded.extend_from_slice(&ROUTE_CODEC_VERSION.to_le_bytes());
    encoded.extend_from_slice(&0u16.to_le_bytes());
    encoded.extend_from_slice(&(payload.0.len() as u64).to_le_bytes());
    encoded.extend_from_slice(&checksum::digest(&payload.0));
    encoded.extend_from_slice(&payload.0);
    encoded
  }

  /// Decodes and validates a routing block.
  pub fn decode(bytes: &[u8]) -> Result<Self, ProjectionError> {
    let header = bytes.get(..HEADER_LEN).ok_or(ProjectionError::Truncated)?;
    if &header[..8] != ROUTE_MAGIC {
      return Err(ProjectionError::BadMagic);
    }
    let version = u16::from_le_bytes(header[8..10].try_into().unwrap());
    if version != ROUTE_CODEC_VERSION {
      return Err(ProjectionError::UnsupportedVersion(version));
    }
    let payload_len = usize::try_from(u64::from_le_bytes(header[12..20].try_into().unwrap()))
      .map_err(|_| ProjectionError::LimitExceeded)?;
    if payload_len > MAX_ROUTE_BYTES || bytes.len() != HEADER_LEN + payload_len {
      return Err(ProjectionError::Truncated);
    }
    let payload = &bytes[HEADER_LEN..];
    if checksum::digest(payload) != header[20..52] {
      return Err(ProjectionError::ChecksumMismatch);
    }
    let mut reader = BinaryReader::new(payload);
    let snapshot = SnapshotId::new(reader.u128()?);
    let generation = reader.u64()?;
    let language = std::str::from_utf8(reader.bytes_with_len(1 << 20)?)
      .map_err(|_| ProjectionError::InvalidData("route language is not UTF-8"))?;
    let coverage = reader.delta_files(20_000_000)?;
    let shard_count = reader.u32()?;
    if shard_count > 20_000_000 {
      return Err(ProjectionError::LimitExceeded);
    }
    let mut shard_hashes = Vec::with_capacity(shard_count as usize);
    for _ in 0..shard_count {
      shard_hashes.push(reader.take(32)?.try_into().expect("fixed shard hash"));
    }
    let kinds = read_kind_routes(&mut reader, shard_count)?;
    let bytes = read_atom_routes(&mut reader, 1, shard_count)?;
    let pairs = read_atom_routes(&mut reader, 2, shard_count)?;
    let trigrams = read_atom_routes(&mut reader, 3, shard_count)?;
    let token_bloom_shards = reader.count(shard_count as usize)?;
    if token_bloom_shards != shard_count as usize {
      return Err(ProjectionError::InvalidData(
        "token bloom count does not match shard count",
      ));
    }
    let mut token_gram_blooms = Vec::with_capacity(token_bloom_shards);
    for _ in 0..token_bloom_shards {
      let word_count = reader.count(MAX_ROUTE_BYTES / 8)?;
      if word_count == 0 {
        return Err(ProjectionError::InvalidData("token bloom is empty"));
      }
      let mut bits = Vec::with_capacity(word_count);
      for _ in 0..word_count {
        bits.push(reader.u64()?);
      }
      token_gram_blooms.push(TokenGramBloom { bits });
    }
    let pattern_bloom_shards = reader.count(shard_count as usize)?;
    if pattern_bloom_shards != shard_count as usize {
      return Err(ProjectionError::InvalidData(
        "pattern bloom count does not match shard count",
      ));
    }
    let mut pattern_path_blooms = Vec::with_capacity(pattern_bloom_shards);
    for _ in 0..pattern_bloom_shards {
      let word_count = reader.count(MAX_ROUTE_BYTES / 8)?;
      if word_count == 0 {
        return Err(ProjectionError::InvalidData("pattern bloom is empty"));
      }
      let mut bits = Vec::with_capacity(word_count);
      for _ in 0..word_count {
        bits.push(reader.u64()?);
      }
      pattern_path_blooms.push(TokenGramBloom { bits });
    }
    reader.finish()?;
    Ok(Self {
      snapshot,
      generation,
      language: LanguageKey::new(language),
      coverage,
      shard_hashes,
      shard_count,
      kinds,
      bytes,
      pairs,
      trigrams,
      token_gram_blooms,
      pattern_path_blooms,
    })
  }

  fn all_shards(&self) -> BTreeSet<u32> {
    (0..self.shard_count).collect()
  }

  fn route_nodes(&self, candidate: &NodeCandidates) -> BTreeSet<u32> {
    match candidate {
      NodeCandidates::None => BTreeSet::new(),
      NodeCandidates::Kind(kind) => route_lookup_kind(&self.kinds, *kind)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .collect(),
      NodeCandidates::RequiredText(text) => self.route_text(text),
      NodeCandidates::RequiredSyntaxText(text) => self.route_syntax_text(text),
      NodeCandidates::PatternStructure {
        root_kind,
        terminals,
      } => route_intersection(
        self.all_shards(),
        std::iter::once(
          route_lookup_kind(&self.kinds, *root_kind)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect(),
        )
        .chain(
          terminals
            .iter()
            .map(|terminal| self.route_syntax_text(&terminal.text)),
        )
        .chain(
          terminals
            .iter()
            .filter(|terminal| {
              terminal.kind_path.len() <= PATTERN_ROUTE_MAX_DEPTH
                && is_structural_route_token(terminal.text.as_bytes())
            })
            .map(|terminal| self.route_pattern_path(terminal.text.as_bytes(), &terminal.kind_path)),
        ),
      ),
      NodeCandidates::RequiredPrefix(text) => self.route_text(text),
      NodeCandidates::FromDocuments(documents) => self.route_documents(documents),
      NodeCandidates::Inside { outer, .. } => self.route_nodes(outer),
      NodeCandidates::Has { inner, .. } => self.route_nodes(inner),
      NodeCandidates::Precedes { later, .. } => self.route_nodes(later),
      NodeCandidates::Follows { former, .. } => self.route_nodes(former),
      NodeCandidates::Intersect(parts) => route_intersection(
        self.all_shards(),
        parts.iter().map(|part| self.route_nodes(part)),
      ),
      NodeCandidates::Union(parts) => route_union(parts.iter().map(|part| self.route_nodes(part))),
      NodeCandidates::ExcludeExact(_) | NodeCandidates::ExcludeUnknown(_) => self.all_shards(),
      NodeCandidates::All
      | NodeCandidates::Unknown
      | NodeCandidates::Range(_)
      | NodeCandidates::NthChild { .. } => self.all_shards(),
    }
  }

  fn route_documents(&self, candidate: &DocumentCandidates) -> BTreeSet<u32> {
    match candidate {
      DocumentCandidates::None => BTreeSet::new(),
      DocumentCandidates::FromFiles(files) => self.route_files(files),
      DocumentCandidates::Intersect(parts) => route_intersection(
        self.all_shards(),
        parts.iter().map(|part| self.route_documents(part)),
      ),
      DocumentCandidates::Union(parts) => {
        route_union(parts.iter().map(|part| self.route_documents(part)))
      }
      DocumentCandidates::All | DocumentCandidates::Unknown => self.all_shards(),
    }
  }

  fn route_files(&self, candidate: &FileCandidates) -> BTreeSet<u32> {
    match candidate {
      FileCandidates::None => BTreeSet::new(),
      FileCandidates::RequiredText(text) => self.route_text(text),
      FileCandidates::Intersect(parts) => route_intersection(
        self.all_shards(),
        parts.iter().map(|part| self.route_files(part)),
      ),
      FileCandidates::Union(parts) => route_union(parts.iter().map(|part| self.route_files(part))),
      FileCandidates::All | FileCandidates::Unknown => self.all_shards(),
    }
  }

  fn route_text(&self, text: &str) -> BTreeSet<u32> {
    // Route by direct byte atoms. Scanning the global token dictionary makes
    // query startup proportional to the repository vocabulary. Shard-local
    // token postings still narrow node candidates after this O(query length)
    // lookup, and byte atoms preserve substring matches such as `TODO` in
    // `TODO123`.
    let bytes = text.as_bytes();
    if bytes.is_empty() {
      return self.all_shards();
    }
    let routes = match bytes.len() {
      1 => route_lookup_atom(&self.bytes, bytes)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>(),
      2 => route_lookup_atom(&self.pairs, bytes)
        .into_iter()
        .cloned()
        .collect(),
      _ => bytes
        .windows(3)
        .filter_map(|atom| route_lookup_atom(&self.trigrams, atom).cloned())
        .collect(),
    };
    if bytes.len() >= 3 && routes.len() != bytes.len() - 2 {
      return BTreeSet::new();
    }
    route_intersection(
      self.all_shards(),
      routes.into_iter().map(|route| route.into_iter().collect()),
    )
  }

  fn route_syntax_text(&self, text: &str) -> BTreeSet<u32> {
    let Some(token) = required_identifier_token(text) else {
      return self.route_text(text);
    };
    if token.len() < TOKEN_ROUTE_GRAM_WIDTH {
      return self.route_text(text);
    }
    self
      .token_gram_blooms
      .iter()
      .enumerate()
      .filter_map(|(shard, bloom)| {
        token
          .windows(TOKEN_ROUTE_GRAM_WIDTH)
          .all(|gram| bloom.contains(token_gram_hash(gram)))
          .then_some(shard as u32)
      })
      .collect()
  }

  fn route_pattern_path(&self, text: &[u8], kind_path: &[u16]) -> BTreeSet<u32> {
    let hash = pattern_path_hash(text, kind_path.iter().copied());
    self
      .pattern_path_blooms
      .iter()
      .enumerate()
      .filter_map(|(shard, bloom)| bloom.contains(hash).then_some(shard as u32))
      .collect()
  }
}

fn route_lookup_kind(routes: &[(u16, Vec<u32>)], kind: u16) -> Option<&Vec<u32>> {
  routes
    .binary_search_by_key(&kind, |(indexed, _)| *indexed)
    .ok()
    .map(|index| &routes[index].1)
}

fn route_lookup_atom<'a>(routes: &'a [(Vec<u8>, Vec<u32>)], atom: &[u8]) -> Option<&'a Vec<u32>> {
  routes
    .binary_search_by(|(indexed, _)| indexed.as_slice().cmp(atom))
    .ok()
    .map(|index| &routes[index].1)
}

/// Whether a structural relation is limited to a neighbor or may traverse fully.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StructuralDistance {
  /// Only an immediate parent, child, or sibling.
  Neighbor,
  /// Every ancestor, descendant, or sibling in the requested direction.
  Unbounded,
  /// Traverse through the first node having this exact runtime kind.
  UntilKind(u16),
}

impl From<RelationTraversal> for StructuralDistance {
  fn from(value: RelationTraversal) -> Self {
    match value {
      RelationTraversal::Neighbor => Self::Neighbor,
      RelationTraversal::Unbounded => Self::Unbounded,
      RelationTraversal::UntilKind(kind) => Self::UntilKind(kind),
    }
  }
}

#[derive(Clone, Debug)]
struct DocumentRecord {
  coordinate: DocumentCoordinate,
  first_node: u32,
  node_count: u32,
}

#[derive(Clone, Debug)]
struct NodeRecord {
  coordinate: NodeCoordinate,
  runtime_kind: u16,
  start_byte: u32,
  end_byte: u32,
  parent: Option<u32>,
  subtree_end: u32,
  previous_sibling: Option<u32>,
  next_sibling: Option<u32>,
  field_id: Option<u16>,
  flags: u8,
}

struct ExactProof {
  returned: u32,
  labels: Vec<u32>,
}

impl ExactProof {
  fn new(returned: u32) -> Self {
    Self {
      returned,
      labels: Vec::new(),
    }
  }
}

#[derive(Clone, Debug)]
struct PostingRecord {
  atom: Vec<u8>,
  files: Vec<FileOrdinal>,
}

#[derive(Clone, Debug)]
struct TokenPostingRecord {
  token: Vec<u8>,
  nodes: Vec<u32>,
}

#[derive(Clone, Debug)]
struct KindPostingRecord {
  runtime_kind: u16,
  name: String,
  named: bool,
  nodes: Vec<u32>,
}

#[derive(Clone, Debug)]
struct FieldRecord {
  runtime_id: u16,
  name: String,
}

#[derive(Clone, Debug)]
struct KindBuildRecord {
  name: String,
  named: bool,
  nodes: Vec<u32>,
}

#[derive(Clone, Debug)]
struct ProjectionPayload {
  binding: ProjectionBinding,
  documents: Vec<DocumentRecord>,
  nodes: Vec<NodeRecord>,
  kinds: Vec<KindPostingRecord>,
  fields: Vec<FieldRecord>,
  bytes: Vec<PostingRecord>,
  pairs: Vec<PostingRecord>,
  trigrams: Vec<PostingRecord>,
  tokens: Vec<TokenPostingRecord>,
}

#[derive(Clone)]
pub(crate) struct ProjectedDoc<L: Language> {
  language: L,
  source: Arc<String>,
  positions: ProjectedPositionIndex,
  projection: Arc<ProjectionIndex>,
  document: DocumentRecord,
}

impl<L: Language> ProjectedDoc<L> {
  pub(crate) fn node_by_ordinal(&self, ordinal: NodeOrdinal) -> Option<ProjectedNode<'_, L>> {
    (ordinal.get() < self.document.node_count).then(|| ProjectedNode {
      document: self,
      rank: self.document.first_node + ordinal.get(),
    })
  }
}

impl<L: Language> Doc for ProjectedDoc<L> {
  type Source = String;
  type Lang = L;
  type Node<'r> = ProjectedNode<'r, L>;

  fn get_lang(&self) -> &Self::Lang {
    &self.language
  }

  fn get_source(&self) -> &Self::Source {
    &self.source
  }

  fn do_edit(&mut self, _edit: &Edit<Self::Source>) -> Result<(), String> {
    Err(crate::IMMUTABLE_EDIT_ERROR.to_owned())
  }

  fn root_node(&self) -> Self::Node<'_> {
    ProjectedNode {
      document: self,
      rank: self.document.first_node,
    }
  }

  fn get_node_text<'a>(&'a self, node: &Self::Node<'a>) -> Cow<'a, str> {
    Cow::Borrowed(&self.source[node.range()])
  }
}

#[derive(Clone)]
pub(crate) struct ProjectedNode<'r, L: Language> {
  document: &'r ProjectedDoc<L>,
  rank: u32,
}

impl<'r, L: Language> ProjectedNode<'r, L> {
  fn record(&self) -> &NodeRecord {
    &self.document.projection.payload.nodes[self.rank as usize]
  }

  pub(crate) fn ordinal(&self) -> NodeOrdinal {
    NodeOrdinal::new(self.rank - self.document.document.first_node)
  }

  fn at(&self, rank: u32) -> Self {
    Self {
      document: self.document,
      rank,
    }
  }

  fn first_child_rank(&self) -> Option<u32> {
    let child = self.rank + 1;
    (child < self.record().subtree_end
      && self.document.projection.payload.nodes[child as usize].parent == Some(self.rank))
    .then_some(child)
  }

  fn child_count(&self) -> u32 {
    let mut count = 0;
    let mut child = self.first_child_rank();
    while let Some(rank) = child {
      count += 1;
      child = self.document.projection.payload.nodes[rank as usize].next_sibling;
    }
    count
  }
}

impl<'r, L: Language> SgNode<'r> for ProjectedNode<'r, L> {
  fn parent(&self) -> Option<Self> {
    self.record().parent.map(|rank| self.at(rank))
  }

  fn children(&self) -> impl ExactSizeIterator<Item = Self> {
    ProjectedChildIter {
      node: self.clone(),
      next: self.first_child_rank(),
      remaining: self.child_count(),
    }
  }

  fn kind(&self) -> Cow<'_, str> {
    let kind = self.record().runtime_kind;
    let metadata = self
      .document
      .projection
      .payload
      .kinds
      .binary_search_by_key(&kind, |entry| entry.runtime_kind)
      .ok()
      .map(|index| &self.document.projection.payload.kinds[index]);
    Cow::Borrowed(metadata.map_or("", |metadata| metadata.name.as_str()))
  }

  fn kind_id(&self) -> u16 {
    self.record().runtime_kind
  }

  fn node_id(&self) -> usize {
    let projection = Arc::as_ptr(&self.document.projection) as usize;
    projection.rotate_left(17) ^ self.rank as usize
  }

  fn range(&self) -> std::ops::Range<usize> {
    self.record().start_byte as usize..self.record().end_byte as usize
  }

  fn start_pos(&self) -> Position {
    self.document.positions.position(self.record().start_byte)
  }

  fn end_pos(&self) -> Position {
    self.document.positions.position(self.record().end_byte)
  }

  fn dfs(&self) -> impl Iterator<Item = Self> {
    let start = self.rank;
    let end = self.record().subtree_end;
    let node = self.clone();
    (start..end).map(move |rank| node.at(rank))
  }

  fn next(&self) -> Option<Self> {
    self.record().next_sibling.map(|rank| self.at(rank))
  }

  fn prev(&self) -> Option<Self> {
    self.record().previous_sibling.map(|rank| self.at(rank))
  }

  fn next_all(&self) -> impl Iterator<Item = Self> {
    let next = if self.rank == self.document.document.first_node {
      self
        .first_child_rank()
        .and_then(|rank| self.document.projection.payload.nodes[rank as usize].next_sibling)
    } else {
      self.record().next_sibling
    };
    ProjectedSiblingIter {
      node: self.clone(),
      next,
      previous: false,
    }
  }

  fn prev_all(&self) -> impl Iterator<Item = Self> {
    ProjectedSiblingIter {
      node: self.clone(),
      next: (self.rank != self.document.document.first_node)
        .then_some(self.record().previous_sibling)
        .flatten(),
      previous: true,
    }
  }

  fn is_named(&self) -> bool {
    self.record().flags & NAMED != 0
  }

  fn is_named_leaf(&self) -> bool {
    self.children().all(|child| !child.is_named())
  }

  fn is_missing(&self) -> bool {
    self.record().flags & MISSING != 0
  }

  fn is_error(&self) -> bool {
    self.record().flags & ERROR != 0
  }

  fn is_extra(&self) -> bool {
    self.record().flags & EXTRA != 0
  }

  fn field(&self, name: &str) -> Option<Self> {
    let field = self
      .document
      .projection
      .payload
      .fields
      .iter()
      .find(|field| field.name == name)?
      .runtime_id;
    self
      .children()
      .find(|child| child.record().field_id == Some(field))
  }

  fn field_children(&self, field_id: Option<u16>) -> impl Iterator<Item = Self> {
    self
      .children()
      .filter(move |child| field_id.is_some_and(|field| child.record().field_id == Some(field)))
  }

  fn child_by_field_id(&self, field_id: u16) -> Option<Self> {
    self.field_children(Some(field_id)).next()
  }
}

struct ProjectedChildIter<'r, L: Language> {
  node: ProjectedNode<'r, L>,
  next: Option<u32>,
  remaining: u32,
}

impl<'r, L: Language> Iterator for ProjectedChildIter<'r, L> {
  type Item = ProjectedNode<'r, L>;

  fn next(&mut self) -> Option<Self::Item> {
    let rank = self.next?;
    let node = self.node.at(rank);
    self.next = node.record().next_sibling;
    self.remaining -= 1;
    Some(node)
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    let remaining = self.remaining as usize;
    (remaining, Some(remaining))
  }
}

impl<L: Language> ExactSizeIterator for ProjectedChildIter<'_, L> {
  fn len(&self) -> usize {
    self.remaining as usize
  }
}

struct ProjectedSiblingIter<'r, L: Language> {
  node: ProjectedNode<'r, L>,
  next: Option<u32>,
  previous: bool,
}

impl<'r, L: Language> Iterator for ProjectedSiblingIter<'r, L> {
  type Item = ProjectedNode<'r, L>;

  fn next(&mut self) -> Option<Self::Item> {
    let rank = self.next?;
    let node = self.node.at(rank);
    self.next = if self.previous {
      node.record().previous_sibling
    } else {
      node.record().next_sibling
    };
    Some(node)
  }
}

#[derive(Clone, Debug)]
struct ProjectedPositionIndex {
  newline_offsets: Arc<[u32]>,
  source_len: u32,
  #[cfg(test)]
  source_bytes_indexed: usize,
}

impl ProjectedPositionIndex {
  fn new(source: &str) -> Result<Self, ProjectionError> {
    let source_len = u32::try_from(source.len()).map_err(|_| ProjectionError::LimitExceeded)?;
    #[cfg(test)]
    let mut source_bytes_indexed = 0;
    let newline_offsets = source
      .as_bytes()
      .iter()
      .enumerate()
      .filter_map(|(offset, byte)| {
        #[cfg(test)]
        {
          source_bytes_indexed += 1;
        }
        (*byte == b'\n').then_some(offset as u32)
      })
      .collect::<Vec<_>>()
      .into();
    Ok(Self {
      newline_offsets,
      source_len,
      #[cfg(test)]
      source_bytes_indexed,
    })
  }

  fn position(&self, byte: u32) -> Position {
    debug_assert!(byte <= self.source_len);
    let row = self
      .newline_offsets
      .partition_point(|&newline| newline < byte);
    let line_start = row
      .checked_sub(1)
      .map_or(0, |previous| self.newline_offsets[previous] + 1);
    Position::new(row, (byte - line_start) as usize, byte as usize)
  }

  #[cfg(test)]
  const fn source_bytes_indexed(&self) -> usize {
    self.source_bytes_indexed
  }
}

/// Builder for one language-bound projection block.
pub struct ProjectionBuilder {
  snapshot: SnapshotId,
  generation: u64,
  language: LanguageKey,
  parse_identity: Option<ParseIdentity>,
  source_hashes: BTreeMap<FileOrdinal, ContentHash>,
  source_conflict: bool,
  documents: Vec<DocumentRecord>,
  nodes: Vec<NodeRecord>,
  kinds: BTreeMap<u16, KindBuildRecord>,
  fields: BTreeMap<u16, String>,
  bytes: BTreeMap<[u8; 1], BTreeSet<FileOrdinal>>,
  pairs: BTreeMap<[u8; 2], BTreeSet<FileOrdinal>>,
  trigrams: BTreeMap<[u8; 3], BTreeSet<FileOrdinal>>,
  tokens: BTreeMap<Vec<u8>, Vec<u32>>,
  seen_trigrams: Vec<u64>,
  touched_trigrams: Vec<u32>,
}

impl ProjectionBuilder {
  /// Starts a projection bound to one immutable snapshot generation and language.
  pub fn new(snapshot: SnapshotId, generation: u64, language: LanguageKey) -> Self {
    Self {
      snapshot,
      generation,
      language,
      parse_identity: None,
      source_hashes: BTreeMap::new(),
      source_conflict: false,
      documents: Vec::new(),
      nodes: Vec::new(),
      kinds: BTreeMap::new(),
      fields: BTreeMap::new(),
      bytes: BTreeMap::new(),
      pairs: BTreeMap::new(),
      trigrams: BTreeMap::new(),
      tokens: BTreeMap::new(),
      seen_trigrams: vec![0; (1 << 24) / 64],
      touched_trigrams: Vec::new(),
    }
  }

  /// Indexes exact UTF-8 bytes once at file granularity and declares that file covered.
  pub fn add_file_source(&mut self, file: FileOrdinal, source: &str) {
    let source_hash = ContentHash::new(checksum::digest(source.as_bytes()));
    if self
      .source_hashes
      .insert(file, source_hash)
      .is_some_and(|previous| previous != source_hash)
    {
      self.source_conflict = true;
    }
    let source = source.as_bytes();
    let mut seen_bytes = [false; 256];
    for &byte in source {
      seen_bytes[byte as usize] = true;
    }
    for byte in seen_bytes
      .into_iter()
      .enumerate()
      .filter_map(|(byte, seen)| seen.then_some(byte))
    {
      self.bytes.entry([byte as u8]).or_default().insert(file);
    }
    let mut seen_pairs = [0u64; (1 << 16) / 64];
    let mut touched_pairs = Vec::new();
    for pair in source.windows(2) {
      let atom = (u32::from(pair[0]) << 8) | u32::from(pair[1]);
      if mark_atom(&mut seen_pairs, atom) {
        touched_pairs.push(atom);
      }
    }
    for atom in touched_pairs {
      self
        .pairs
        .entry([(atom >> 8) as u8, atom as u8])
        .or_default()
        .insert(file);
    }
    for trigram in source.windows(3) {
      let atom =
        (u32::from(trigram[0]) << 16) | (u32::from(trigram[1]) << 8) | u32::from(trigram[2]);
      if mark_atom(&mut self.seen_trigrams, atom) {
        self.touched_trigrams.push(atom);
      }
    }
    for atom in self.touched_trigrams.drain(..) {
      self.seen_trigrams[atom as usize / 64] &= !(1 << (atom % 64));
      self
        .trigrams
        .entry([(atom >> 16) as u8, (atom >> 8) as u8, atom as u8])
        .or_default()
        .insert(file);
    }
  }

  /// Adds exact kind and preorder structural data for one persistent document.
  pub fn add_document<L: Language>(
    &mut self,
    file: FileOrdinal,
    document: &IndexedDoc<L>,
  ) -> Result<(), ProjectionError> {
    if document.parse_identity().language_key() != self.language.as_str() {
      return Err(ProjectionError::LanguageMismatch {
        expected: self.language.clone(),
        actual: LanguageKey::new(document.parse_identity().language_key()),
      });
    }
    if let Some(identity) = &self.parse_identity {
      if identity != document.parse_identity() {
        return Err(ProjectionError::InvalidData(
          "projection documents use mixed parse identities",
        ));
      }
    } else {
      self.parse_identity = Some(document.parse_identity().clone());
    }
    if !self.source_hashes.contains_key(&file) {
      return Err(ProjectionError::InvalidData(
        "document file has no indexed source",
      ));
    }
    let coordinate = DocumentCoordinate::new(file, document.document_ordinal());
    if self
      .documents
      .iter()
      .any(|record| record.coordinate == coordinate)
    {
      return Err(ProjectionError::InvalidData(
        "duplicate document coordinate",
      ));
    }
    let first_node = u32::try_from(self.nodes.len()).map_err(|_| ProjectionError::LimitExceeded)?;
    let node_count =
      u32::try_from(document.arena.nodes.len()).map_err(|_| ProjectionError::LimitExceeded)?;
    self.documents.push(DocumentRecord {
      coordinate,
      first_node,
      node_count,
    });
    for field in &document.arena.fields {
      match self.fields.entry(field.runtime_id) {
        std::collections::btree_map::Entry::Vacant(entry) => {
          entry.insert(field.name.clone());
        }
        std::collections::btree_map::Entry::Occupied(entry) if entry.get() == &field.name => {}
        std::collections::btree_map::Entry::Occupied(_) => {
          return Err(ProjectionError::InvalidData(
            "field ID has inconsistent names",
          ));
        }
      }
    }
    for (local, packed) in document.arena.nodes.iter().enumerate() {
      let local = u32::try_from(local).map_err(|_| ProjectionError::LimitExceeded)?;
      let rank = first_node
        .checked_add(local)
        .ok_or(ProjectionError::LimitExceeded)?;
      let parent = (packed.parent_delta != 0).then_some(rank - packed.parent_delta);
      let kind = &document.arena.kinds[packed.kind as usize];
      let runtime_kind = kind.runtime_id;
      match self.kinds.entry(runtime_kind) {
        std::collections::btree_map::Entry::Vacant(entry) => {
          entry.insert(KindBuildRecord {
            name: kind.name.clone(),
            named: kind.named,
            nodes: vec![rank],
          });
        }
        std::collections::btree_map::Entry::Occupied(mut entry)
          if entry.get().name == kind.name && entry.get().named == kind.named =>
        {
          entry.get_mut().nodes.push(rank);
        }
        std::collections::btree_map::Entry::Occupied(_) => {
          return Err(ProjectionError::InvalidData(
            "kind ID has inconsistent metadata",
          ));
        }
      }
      if packed.subtree_end == local + 1 {
        let leaf = &document.shared_source()[packed.start_byte as usize..packed.end_byte as usize];
        for token in identifier_tokens(leaf) {
          push_unique_rank(self.tokens.entry(token).or_default(), rank);
        }
        if (kind.named || is_indexed_syntax_atom(leaf.as_bytes()))
          && !leaf.is_empty()
          && leaf.len() <= 128
        {
          push_unique_rank(
            self.tokens.entry(leaf.as_bytes().to_vec()).or_default(),
            rank,
          );
        }
      }
      self.nodes.push(NodeRecord {
        coordinate: NodeCoordinate::new(file, document.document_ordinal(), NodeOrdinal::new(local)),
        runtime_kind,
        start_byte: packed.start_byte,
        end_byte: packed.end_byte,
        parent,
        subtree_end: first_node
          .checked_add(packed.subtree_end)
          .ok_or(ProjectionError::LimitExceeded)?,
        previous_sibling: None,
        next_sibling: None,
        field_id: (packed.field != NONE)
          .then(|| document.arena.fields[packed.field as usize].runtime_id),
        flags: packed.flags,
      });
    }
    Ok(())
  }

  /// Finishes and validates the immutable projection.
  pub fn finish(self) -> Result<ProjectionIndex, ProjectionError> {
    if self.source_conflict {
      return Err(ProjectionError::InvalidData(
        "projection file was indexed from conflicting source bytes",
      ));
    }
    let document_coverage = self
      .documents
      .iter()
      .map(|document| document.coordinate)
      .collect();
    let (coverage, source_hashes): (Vec<_>, Vec<_>) = self.source_hashes.into_iter().unzip();
    let payload = ProjectionPayload {
      binding: ProjectionBinding {
        schema_version: PROJECTION_SCHEMA_VERSION,
        snapshot: self.snapshot,
        generation: self.generation,
        language: self.language,
        parse_identity: self.parse_identity,
        coverage,
        source_hashes,
        document_coverage,
      },
      documents: self.documents,
      nodes: self.nodes,
      kinds: self
        .kinds
        .into_iter()
        .map(|(runtime_kind, record)| KindPostingRecord {
          runtime_kind,
          name: record.name,
          named: record.named,
          nodes: record.nodes,
        })
        .collect(),
      fields: self
        .fields
        .into_iter()
        .map(|(runtime_id, name)| FieldRecord { runtime_id, name })
        .collect(),
      bytes: posting_records(self.bytes),
      pairs: posting_records(self.pairs),
      trigrams: posting_records(self.trigrams),
      tokens: self
        .tokens
        .into_iter()
        .map(|(token, nodes)| TokenPostingRecord { token, nodes })
        .collect(),
    };
    ProjectionIndex::from_payload(payload)
  }
}

fn posting_records<const N: usize>(
  postings: BTreeMap<[u8; N], BTreeSet<FileOrdinal>>,
) -> Vec<PostingRecord> {
  postings
    .into_iter()
    .map(|(atom, files)| PostingRecord {
      atom: atom.to_vec(),
      files: files.into_iter().collect(),
    })
    .collect()
}

fn push_unique_rank(ranks: &mut Vec<u32>, rank: u32) {
  if ranks.last() != Some(&rank) {
    ranks.push(rank);
  }
}

fn mark_atom(bits: &mut [u64], atom: u32) -> bool {
  let word = &mut bits[atom as usize / 64];
  let mask = 1 << (atom % 64);
  let unseen = *word & mask == 0;
  *word |= mask;
  unseen
}

fn merge_sorted_intersection(left: &[u32], right: &[u32]) -> Vec<u32> {
  let mut output = Vec::with_capacity(left.len().min(right.len()));
  let (mut left_index, mut right_index) = (0, 0);
  while left_index < left.len() && right_index < right.len() {
    match left[left_index].cmp(&right[right_index]) {
      std::cmp::Ordering::Less => left_index += 1,
      std::cmp::Ordering::Greater => right_index += 1,
      std::cmp::Ordering::Equal => {
        output.push(left[left_index]);
        left_index += 1;
        right_index += 1;
      }
    }
  }
  output
}

fn identifier_tokens(text: &str) -> impl Iterator<Item = Vec<u8>> + '_ {
  text
    .as_bytes()
    .split(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'$'))
    .filter(|token| token.len() >= 3 && token.len() <= 128)
    .map(<[u8]>::to_vec)
}

fn required_identifier_token(text: &str) -> Option<&[u8]> {
  text
    .as_bytes()
    .split(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'$'))
    .filter(|token| token.len() >= 3 && token.len() <= 128)
    .max_by_key(|token| token.len())
}

fn is_indexed_syntax_atom(text: &[u8]) -> bool {
  !text.is_empty()
    && text.len() <= 8
    && text
      .iter()
      .all(|byte| byte.is_ascii_punctuation() && !byte.is_ascii_whitespace())
}

/// Exact rebuildable postings and structural columns for one language.
#[derive(Clone, Debug)]
pub struct ProjectionIndex {
  payload: ProjectionPayload,
  file_universe: Arc<[FileOrdinal]>,
  document_universe: Arc<[DocumentCoordinate]>,
  node_universe: Arc<[NodeCoordinate]>,
  stats: ProjectionStats,
  leaf_tokens: OnceLock<Vec<(u32, u32)>>,
  token_trigrams: OnceLock<BTreeMap<[u8; 3], Vec<u32>>>,
  encoded: OnceLock<Vec<u8>>,
  graph_encoded: OnceLock<Vec<u8>>,
}

fn projection_stats(payload: &ProjectionPayload) -> ProjectionStats {
  let kind_cardinalities = payload
    .kinds
    .iter()
    .map(|posting| (posting.runtime_kind, posting.nodes.len() as u32))
    .collect();
  let posting_entries = payload
    .kinds
    .iter()
    .map(|posting| posting.nodes.len() as u64)
    .chain(
      payload
        .bytes
        .iter()
        .map(|posting| posting.files.len() as u64),
    )
    .chain(
      payload
        .pairs
        .iter()
        .map(|posting| posting.files.len() as u64),
    )
    .chain(
      payload
        .trigrams
        .iter()
        .map(|posting| posting.files.len() as u64),
    )
    .sum();
  ProjectionStats {
    file_count: payload.binding.coverage.len() as u32,
    document_count: payload.documents.len() as u32,
    node_count: payload.nodes.len() as u32,
    kind_cardinalities,
    trigram_count: payload.trigrams.len() as u32,
    posting_entries,
  }
}

impl ProjectionIndex {
  fn from_payload(mut payload: ProjectionPayload) -> Result<Self, ProjectionError> {
    restore_projection_kinds_and_links(&mut payload.nodes, &payload.kinds)?;
    validate_payload(&payload)?;
    let file_universe: Arc<[FileOrdinal]> = payload.binding.coverage.clone().into();
    let document_universe: Arc<[DocumentCoordinate]> = payload
      .documents
      .iter()
      .map(|record| record.coordinate)
      .collect::<Vec<_>>()
      .into();
    let node_universe: Arc<[NodeCoordinate]> = payload
      .nodes
      .iter()
      .map(|record| record.coordinate)
      .collect::<Vec<_>>()
      .into();
    let stats = projection_stats(&payload);
    Ok(Self {
      payload,
      file_universe,
      document_universe,
      node_universe,
      stats,
      leaf_tokens: OnceLock::new(),
      token_trigrams: OnceLock::new(),
      encoded: OnceLock::new(),
      graph_encoded: OnceLock::new(),
    })
  }

  pub(crate) fn rebind_to(mut self, binding: &ProjectionBinding) -> Result<Self, ProjectionError> {
    if !self.payload.binding.has_same_immutable_content(binding) {
      return Err(ProjectionError::InvalidData(
        "reused projection binding changes immutable graph content",
      ));
    }
    binding.validate_identity(binding.snapshot, binding.generation, binding.language())?;
    self.payload.binding = binding.clone();
    self.encoded = OnceLock::new();
    self.graph_encoded = OnceLock::new();
    Ok(self)
  }

  pub(crate) fn retarget_files(
    &self,
    snapshot: SnapshotId,
    generation: u64,
    files: &BTreeMap<FileOrdinal, FileOrdinal>,
  ) -> Result<Option<Self>, ProjectionError> {
    let mut previous = None;
    for &target in files.values() {
      if previous.is_some_and(|previous| previous >= target) {
        return Err(ProjectionError::InvalidData(
          "file retargeting must be injective and order-preserving",
        ));
      }
      previous = Some(target);
    }

    let coverage: Vec<_> = self
      .payload
      .binding
      .coverage
      .iter()
      .filter_map(|file| files.get(file).copied())
      .collect();
    let source_hashes: Vec<_> = self
      .payload
      .binding
      .coverage
      .iter()
      .zip(&self.payload.binding.source_hashes)
      .filter_map(|(file, hash)| files.contains_key(file).then_some(*hash))
      .collect();
    if coverage.is_empty() {
      return Ok(None);
    }

    let mut ranks = vec![None; self.payload.nodes.len()];
    let mut documents = Vec::new();
    let mut nodes = Vec::new();
    for document in &self.payload.documents {
      let Some(&new_file) = files.get(&document.coordinate.file()) else {
        continue;
      };
      let old_first = document.first_node;
      let old_end = old_first
        .checked_add(document.node_count)
        .ok_or(ProjectionError::LimitExceeded)?;
      let new_first = u32::try_from(nodes.len()).map_err(|_| ProjectionError::LimitExceeded)?;
      documents.push(DocumentRecord {
        coordinate: DocumentCoordinate::new(new_file, document.coordinate.document()),
        first_node: new_first,
        node_count: document.node_count,
      });
      for old_rank in old_first..old_end {
        let new_rank = new_first
          .checked_add(old_rank - old_first)
          .ok_or(ProjectionError::LimitExceeded)?;
        ranks[old_rank as usize] = Some(new_rank);
        let old = &self.payload.nodes[old_rank as usize];
        let remap_related =
          |related: Option<u32>| related.map(|rank| new_first + (rank - old_first));
        nodes.push(NodeRecord {
          coordinate: NodeCoordinate::new(
            new_file,
            old.coordinate.document(),
            old.coordinate.node(),
          ),
          runtime_kind: old.runtime_kind,
          start_byte: old.start_byte,
          end_byte: old.end_byte,
          parent: remap_related(old.parent),
          subtree_end: new_first + (old.subtree_end - old_first),
          previous_sibling: remap_related(old.previous_sibling),
          next_sibling: remap_related(old.next_sibling),
          field_id: old.field_id,
          flags: old.flags,
        });
      }
    }

    let remap_node_postings = |old: &[u32]| {
      old
        .iter()
        .filter_map(|&rank| ranks[rank as usize])
        .collect::<Vec<_>>()
    };
    let remap_file_postings = |postings: &[PostingRecord]| {
      postings
        .iter()
        .filter_map(|posting| {
          let mapped = posting
            .files
            .iter()
            .filter_map(|file| files.get(file).copied())
            .collect::<Vec<_>>();
          (!mapped.is_empty()).then(|| PostingRecord {
            atom: posting.atom.clone(),
            files: mapped,
          })
        })
        .collect::<Vec<_>>()
    };
    let document_coverage = documents
      .iter()
      .map(|document| document.coordinate)
      .collect();
    let payload = ProjectionPayload {
      binding: ProjectionBinding {
        schema_version: PROJECTION_SCHEMA_VERSION,
        snapshot,
        generation,
        language: self.payload.binding.language.clone(),
        parse_identity: self.payload.binding.parse_identity.clone(),
        coverage,
        source_hashes,
        document_coverage,
      },
      documents,
      nodes,
      kinds: self
        .payload
        .kinds
        .iter()
        .filter_map(|posting| {
          let nodes = remap_node_postings(&posting.nodes);
          (!nodes.is_empty()).then(|| KindPostingRecord {
            runtime_kind: posting.runtime_kind,
            name: posting.name.clone(),
            named: posting.named,
            nodes,
          })
        })
        .collect(),
      fields: self.payload.fields.clone(),
      bytes: remap_file_postings(&self.payload.bytes),
      pairs: remap_file_postings(&self.payload.pairs),
      trigrams: remap_file_postings(&self.payload.trigrams),
      tokens: self
        .payload
        .tokens
        .iter()
        .filter_map(|posting| {
          let nodes = remap_node_postings(&posting.nodes);
          (!nodes.is_empty()).then(|| TokenPostingRecord {
            token: posting.token.clone(),
            nodes,
          })
        })
        .collect(),
    };
    Self::from_payload(payload).map(Some)
  }

  /// Decodes and validates a versioned projection block.
  pub fn decode(bytes: &[u8]) -> Result<Self, ProjectionError> {
    let payload = decode_payload(decode_projection_block(bytes, MAGIC, CODEC_VERSION)?)?;
    Self::from_payload(payload)
  }

  /// Encodes a deterministic, checksummed projection block.
  pub fn encode(&self) -> Vec<u8> {
    self
      .try_encode()
      .expect("projection exceeds the persistent codec limit")
  }

  /// Encodes a projection only if it is small enough to be reopened safely.
  pub fn try_encode(&self) -> Result<Vec<u8>, ProjectionError> {
    Ok(self.cached_encoding()?.to_vec())
  }

  /// Precomputes the immutable persistent representation for parallel ingestion.
  pub fn prepare_encoding(&self) -> Result<(), ProjectionError> {
    self.cached_encoding().map(|_| ())
  }

  pub(crate) fn cached_encoding(&self) -> Result<&[u8], ProjectionError> {
    if self.encoded.get().is_none() {
      let encoded = self.encode_with_limit(MAX_PROJECTION_BYTES)?;
      let _ = self.encoded.set(encoded);
    }
    Ok(
      self
        .encoded
        .get()
        .expect("projection encoding was initialized"),
    )
  }

  pub(crate) fn graph_hash(&self) -> Result<[u8; 32], ProjectionError> {
    Ok(checksum::digest(self.cached_graph_encoding()?))
  }

  pub(crate) fn cached_graph_encoding(&self) -> Result<&[u8], ProjectionError> {
    if self.graph_encoded.get().is_none() {
      let encoded = self.encode_sections(false)?;
      let _ = self.graph_encoded.set(encoded);
    }
    Ok(
      self
        .graph_encoded
        .get()
        .expect("graph projection encoding was initialized"),
    )
  }

  pub(crate) fn text_encoding(&self, graph_hash: [u8; 32]) -> Result<Vec<u8>, ProjectionError> {
    let mut writer = BinaryWriter::default();
    writer.0.extend_from_slice(&graph_hash);
    writer.posting_section(&self.payload.bytes, 1);
    writer.posting_section(&self.payload.pairs, 2);
    writer.posting_section(&self.payload.trigrams, 3);
    writer.len(self.payload.tokens.len());
    for posting in &self.payload.tokens {
      writer.bytes_with_len(&posting.token);
      writer.delta_u32(&posting.nodes);
    }
    encode_projection_block(TEXT_MAGIC, TEXT_CODEC_VERSION, writer.0)
  }

  pub(crate) fn attach_text_encoding(
    mut self,
    bytes: &[u8],
    graph_hash: [u8; 32],
  ) -> Result<Self, ProjectionError> {
    let payload = decode_projection_block(bytes, TEXT_MAGIC, TEXT_CODEC_VERSION)?;
    let mut reader = BinaryReader::new(payload);
    if reader.take(32)? != graph_hash {
      return Err(ProjectionError::InvalidData(
        "text projection references a different graph block",
      ));
    }
    let text_bytes = reader.posting_section(1, 256)?;
    let pairs = reader.posting_section(2, 65_536)?;
    let trigrams = reader.posting_section(3, 16_777_216)?;
    let token_count = reader.count(16_777_216)?;
    let mut tokens = Vec::with_capacity(token_count);
    for _ in 0..token_count {
      tokens.push(TokenPostingRecord {
        token: reader.bytes_with_len(128)?.to_vec(),
        nodes: reader.delta_u32(100_000_000)?,
      });
    }
    reader.finish()?;

    self.payload.bytes = text_bytes;
    self.payload.pairs = pairs;
    self.payload.trigrams = trigrams;
    self.payload.tokens = tokens;
    validate_text_payload(&self.payload)?;
    self.stats = projection_stats(&self.payload);
    self.leaf_tokens = OnceLock::new();
    self.token_trigrams = OnceLock::new();
    self.encoded = OnceLock::new();
    Ok(self)
  }

  fn encode_with_limit(&self, max_payload_bytes: usize) -> Result<Vec<u8>, ProjectionError> {
    let payload = encode_payload(&self.payload, true);
    if payload.len() > max_payload_bytes {
      return Err(ProjectionError::LimitExceeded);
    }
    encode_projection_block(MAGIC, CODEC_VERSION, payload)
  }

  fn encode_sections(&self, include_text: bool) -> Result<Vec<u8>, ProjectionError> {
    let payload = encode_payload(&self.payload, include_text);
    if payload.len() > MAX_PROJECTION_BYTES {
      return Err(ProjectionError::LimitExceeded);
    }
    encode_projection_block(MAGIC, CODEC_VERSION, payload)
  }

  /// Returns the snapshot/generation/language/coverage binding.
  pub const fn binding(&self) -> &ProjectionBinding {
    &self.payload.binding
  }

  /// Returns cardinalities used by later cost planning.
  pub const fn stats(&self) -> &ProjectionStats {
    &self.stats
  }

  /// Returns the standalone encoded payload size for storage accounting.
  pub fn encoded_bytes(&self) -> u64 {
    let payload_bytes = encode_payload(&self.payload, true).len();
    u64::try_from(HEADER_LEN.saturating_add(payload_bytes)).unwrap_or(u64::MAX)
  }

  /// Returns all files in the projection domain.
  pub fn all_files(&self) -> FilePosting {
    FilePosting(PostingSet::all(Arc::clone(&self.file_universe)))
  }

  /// Returns all documents in the projection domain.
  pub fn all_documents(&self) -> DocumentPosting {
    DocumentPosting(PostingSet::all(Arc::clone(&self.document_universe)))
  }

  /// Returns all nodes in the projection domain.
  pub fn all_nodes(&self) -> NodePosting {
    NodePosting(PostingSet::all(Arc::clone(&self.node_universe)))
  }

  /// Creates a checked posting over this projection's file domain.
  pub fn file_posting(
    &self,
    files: impl IntoIterator<Item = FileOrdinal>,
  ) -> Result<FilePosting, ProjectionError> {
    let values: Vec<_> = files.into_iter().collect();
    if values
      .iter()
      .any(|value| self.file_universe.binary_search(value).is_err())
    {
      return Err(ProjectionError::CoordinateOutsideDomain);
    }
    Ok(FilePosting(PostingSet::new(
      Arc::clone(&self.file_universe),
      values,
    )))
  }

  /// Creates a checked posting over this projection's document domain.
  pub fn document_posting(
    &self,
    documents: impl IntoIterator<Item = DocumentCoordinate>,
  ) -> Result<DocumentPosting, ProjectionError> {
    let values: Vec<_> = documents.into_iter().collect();
    if values
      .iter()
      .any(|value| self.document_universe.binary_search(value).is_err())
    {
      return Err(ProjectionError::CoordinateOutsideDomain);
    }
    Ok(DocumentPosting(PostingSet::new(
      Arc::clone(&self.document_universe),
      values,
    )))
  }

  /// Creates a checked posting over this projection's node domain.
  pub fn node_posting(
    &self,
    nodes: impl IntoIterator<Item = NodeCoordinate>,
  ) -> Result<NodePosting, ProjectionError> {
    let values: Vec<_> = nodes.into_iter().collect();
    if values
      .iter()
      .any(|value| self.node_universe.binary_search(value).is_err())
    {
      return Err(ProjectionError::CoordinateOutsideDomain);
    }
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      values,
    )))
  }

  pub(crate) fn filter_nodes_by_scope(
    &self,
    nodes: NodePosting,
    scope: &crate::FileScope,
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    if scope.is_all() {
      return Ok(nodes);
    }
    let ranks = nodes
      .ranks()
      .into_iter()
      .filter(|&rank| scope.contains_validated(self.payload.nodes[rank as usize].coordinate.file()))
      .collect();
    Ok(NodePosting(
      PostingSet::from_sorted_ranks(Arc::clone(&self.node_universe), ranks)
        .expect("filtered projection ranks remain sorted and in range"),
    ))
  }

  /// Looks up exact runtime-kind postings in this projection's language domain.
  pub fn kind_nodes(&self, runtime_kind: u16) -> NodePosting {
    let ranks = self
      .kind_posting(runtime_kind)
      .into_iter()
      .flatten()
      .copied()
      .collect();
    NodePosting(
      PostingSet::from_sorted_ranks(Arc::clone(&self.node_universe), ranks)
        .expect("validated kind postings contain sorted projection ranks"),
    )
  }

  pub(crate) fn node_coordinate_at_rank(&self, rank: u32) -> Option<NodeCoordinate> {
    self.node_universe.get(rank as usize).copied()
  }

  pub(crate) fn node_range_at_rank(&self, rank: u32) -> Option<std::ops::Range<u32>> {
    let node = self.payload.nodes.get(rank as usize)?;
    Some(node.start_byte..node.end_byte)
  }

  /// Returns the exact half-open source range of a projected node.
  pub fn node_range(&self, coordinate: NodeCoordinate) -> Option<std::ops::Range<u32>> {
    let rank = self.node_universe.binary_search(&coordinate).ok()?;
    let node = &self.payload.nodes[rank];
    Some(node.start_byte..node.end_byte)
  }

  pub(crate) fn document_view<L: Language>(
    self: &Arc<Self>,
    coordinate: DocumentCoordinate,
    language: L,
    source: Arc<String>,
  ) -> Result<ProjectedDoc<L>, ProjectionError> {
    let document = self
      .payload
      .documents
      .binary_search_by_key(&coordinate, |record| record.coordinate)
      .ok()
      .map(|index| self.payload.documents[index].clone())
      .ok_or(ProjectionError::CoordinateOutsideDomain)?;
    let first = document.first_node as usize;
    let end = first
      .checked_add(document.node_count as usize)
      .filter(|end| *end <= self.payload.nodes.len())
      .ok_or(ProjectionError::InvalidData(
        "document node range is invalid",
      ))?;
    if self.payload.nodes[first..end]
      .iter()
      .any(|node| node.end_byte as usize > source.len())
    {
      return Err(ProjectionError::InvalidData(
        "projected node range exceeds source",
      ));
    }

    Ok(ProjectedDoc {
      language,
      positions: ProjectedPositionIndex::new(&source)?,
      source,
      projection: Arc::clone(self),
      document,
    })
  }

  /// Replays an exact graph predicate and returns relation-label witnesses.
  pub fn exact_relation_labels(
    &self,
    candidates: &NodeCandidates,
    coordinate: NodeCoordinate,
  ) -> Option<Vec<NodeCoordinate>> {
    let rank = self.node_universe.binary_search(&coordinate).ok()? as u32;
    self.exact_proof(candidates, rank).map(|proof| {
      proof
        .labels
        .into_iter()
        .map(|rank| self.node_universe[rank as usize])
        .collect()
    })
  }

  pub(crate) fn exact_relation_label_ranks(
    &self,
    candidates: &NodeCandidates,
    rank: u32,
  ) -> Option<Vec<u32>> {
    self.exact_proof(candidates, rank).map(|proof| proof.labels)
  }

  fn exact_proof(&self, candidates: &NodeCandidates, rank: u32) -> Option<ExactProof> {
    match candidates {
      NodeCandidates::All => Some(ExactProof::new(rank)),
      NodeCandidates::None => None,
      NodeCandidates::Kind(kind) => {
        (self.payload.nodes[rank as usize].runtime_kind == *kind).then(|| ExactProof::new(rank))
      }
      NodeCandidates::Intersect(parts) => {
        let mut proof = ExactProof::new(rank);
        for part in parts {
          proof.labels.extend(self.exact_proof(part, rank)?.labels);
        }
        Some(proof)
      }
      NodeCandidates::Union(parts) => parts.iter().find_map(|part| {
        self.exact_proof(part, rank).map(|mut proof| {
          proof.returned = rank;
          proof
        })
      }),
      NodeCandidates::ExcludeExact(inner) => self
        .exact_proof(inner, rank)
        .is_none()
        .then(|| ExactProof::new(rank)),
      NodeCandidates::Inside {
        outer, traversal, ..
      } => {
        let mut current = self.payload.nodes[rank as usize].parent;
        while let Some(ancestor) = current {
          if let Some(mut proof) = self.exact_proof(outer, ancestor) {
            proof.labels.push(proof.returned);
            return Some(proof);
          }
          if matches!(traversal, RelationTraversal::Neighbor)
            || matches!(traversal, RelationTraversal::UntilKind(kind)
              if self.payload.nodes[ancestor as usize].runtime_kind == *kind)
          {
            break;
          }
          current = self.payload.nodes[ancestor as usize].parent;
        }
        None
      }
      NodeCandidates::Has {
        inner, traversal, ..
      } => {
        let end = self.payload.nodes[rank as usize].subtree_end;
        let mut current = rank + 1;
        while current < end {
          let record = &self.payload.nodes[current as usize];
          let is_direct = record.parent == Some(rank);
          if !matches!(traversal, RelationTraversal::Neighbor) || is_direct {
            if let Some(mut proof) = self.exact_proof(inner, current) {
              proof.labels.push(proof.returned);
              return Some(proof);
            }
          }
          current = match traversal {
            RelationTraversal::Neighbor => record.subtree_end,
            RelationTraversal::UntilKind(kind) if record.runtime_kind == *kind => {
              record.subtree_end
            }
            _ => current + 1,
          };
        }
        None
      }
      _ => None,
    }
  }

  /// Returns a sound file superset for one proven-required UTF-8 literal.
  ///
  /// Empty literals widen to all files. One- and two-byte literals use exact
  /// byte/pair presence postings, including two-byte Unicode scalar values.
  pub fn required_text_files(&self, literal: &str) -> FilePosting {
    let bytes = literal.as_bytes();
    match bytes.len() {
      0 => self.all_files(),
      1 => self.files_for_atom(self.text_posting(&self.payload.bytes, &[bytes[0]])),
      2 => self.files_for_atom(self.text_posting(&self.payload.pairs, &[bytes[0], bytes[1]])),
      _ => {
        let mut windows = bytes.windows(3);
        let first: [u8; 3] = windows.next().expect("length checked").try_into().unwrap();
        let mut posting = self.files_for_atom(self.text_posting(&self.payload.trigrams, &first));
        for window in windows {
          let atom: [u8; 3] = window.try_into().expect("three-byte window");
          let next = self.files_for_atom(self.text_posting(&self.payload.trigrams, &atom));
          posting = posting
            .intersection(&next)
            .expect("projection postings share one universe");
        }
        posting
      }
    }
  }

  /// Returns token leaves and their ancestors for one required text atom.
  pub fn nodes_containing_text(&self, literal: &str) -> NodePosting {
    let Some(token) = required_identifier_token(literal) else {
      return self
        .files_to_nodes(&self.required_text_files(literal))
        .expect("projection domains are coherent");
    };
    let leaves: Vec<_> = self
      .token_ids_containing(token)
      .into_iter()
      .flat_map(|token| self.payload.tokens[token as usize].nodes.iter().copied())
      .collect();
    if leaves.is_empty() {
      if self.required_text_files(literal).is_empty() {
        return NodePosting(PostingSet::empty(Arc::clone(&self.node_universe)));
      }
      return self
        .files_to_nodes(&self.required_text_files(literal))
        .expect("projection domains are coherent");
    }
    self.nodes_and_ancestors(leaves)
  }

  /// Returns exact syntax leaves and their ancestors for a required pattern terminal.
  pub fn nodes_containing_syntax_text(&self, literal: &str) -> NodePosting {
    if !is_indexed_syntax_atom(literal.as_bytes()) {
      return self.nodes_containing_text(literal);
    }
    let leaves = self
      .token_posting(literal.as_bytes())
      .into_iter()
      .flatten()
      .copied();
    self.nodes_and_ancestors(leaves)
  }

  fn nodes_matching_pattern_structure(
    &self,
    root_kind: u16,
    terminals: &[crate::query::PatternTerminalPath],
  ) -> Result<NodePosting, ProjectionError> {
    let mut roots = self.kind_nodes(root_kind);
    for terminal in terminals {
      let Some(leaves) = self.token_posting(terminal.text.as_bytes()) else {
        return Ok(NodePosting(PostingSet::empty(Arc::clone(
          &self.node_universe,
        ))));
      };
      let mut selected = Vec::new();
      for &leaf in leaves {
        let mut rank = leaf;
        let mut matched = true;
        for (index, &expected_kind) in terminal.kind_path.iter().rev().enumerate() {
          let node = &self.payload.nodes[rank as usize];
          if node.runtime_kind != expected_kind {
            matched = false;
            break;
          }
          if index + 1 < terminal.kind_path.len() {
            let Some(parent) = node.parent else {
              matched = false;
              break;
            };
            rank = parent;
          }
        }
        if matched {
          selected.push(rank);
        }
      }
      selected.sort_unstable();
      selected.dedup();
      let terminal_roots = NodePosting(
        PostingSet::from_sorted_ranks(Arc::clone(&self.node_universe), selected)
          .expect("pattern paths resolve to sorted in-range root ranks"),
      );
      roots = roots.intersection(&terminal_roots)?;
      if roots.is_empty() {
        break;
      }
    }
    Ok(roots)
  }

  fn nodes_and_ancestors(&self, leaves: impl IntoIterator<Item = u32>) -> NodePosting {
    let mut selected = vec![false; self.payload.nodes.len()];
    for leaf in leaves {
      let mut current = Some(leaf);
      while let Some(node_rank) = current {
        if selected[node_rank as usize] {
          break;
        }
        selected[node_rank as usize] = true;
        current = self.payload.nodes[node_rank as usize].parent;
      }
    }
    self.node_posting_from_selection(selected)
  }

  /// Joins root-kind nodes to equal token text found below related-kind nodes.
  pub fn same_text_nodes(&self, root_kind: u16, related_kind: u16) -> NodePosting {
    let leaf_tokens = self.leaf_tokens();
    let mut related_by_file = BTreeMap::<FileOrdinal, BTreeSet<u32>>::new();
    if let Some(related_nodes) = self.kind_posting(related_kind) {
      for &rank in related_nodes {
        let node = &self.payload.nodes[rank as usize];
        let start = leaf_tokens.partition_point(|&(leaf, _)| leaf < rank);
        let end = leaf_tokens.partition_point(|&(leaf, _)| leaf < node.subtree_end);
        related_by_file
          .entry(node.coordinate.file())
          .or_default()
          .extend(leaf_tokens[start..end].iter().map(|&(_, token)| token));
      }
    }
    // A token join is exact only for roots represented by the token index.
    // Keep every other root as a conservative fallback. This includes short,
    // non-ASCII, oversized, and non-leaf capture text.
    let mut selected = vec![false; self.payload.nodes.len()];
    if let Some(root_nodes) = self.kind_posting(root_kind) {
      for &rank in root_nodes {
        let start = leaf_tokens.partition_point(|&(leaf, _)| leaf < rank);
        let end = leaf_tokens.partition_point(|&(leaf, _)| leaf <= rank);
        let root_tokens = &leaf_tokens[start..end];
        selected[rank as usize] = root_tokens.is_empty()
          || related_by_file
            .get(&self.payload.nodes[rank as usize].coordinate.file())
            .is_some_and(|related| {
              root_tokens
                .iter()
                .any(|&(_, token)| related.contains(&token))
            });
      }
    }
    self.node_posting_from_selection(selected)
  }

  fn leaf_tokens(&self) -> &[(u32, u32)] {
    self.leaf_tokens.get_or_init(|| {
      let mut leaves = self
        .payload
        .tokens
        .iter()
        .enumerate()
        .flat_map(|(token, posting)| {
          posting
            .nodes
            .iter()
            .copied()
            .map(move |leaf| (leaf, token as u32))
        })
        .collect::<Vec<_>>();
      leaves.sort_unstable();
      leaves
    })
  }

  fn token_ids_containing(&self, required: &[u8]) -> Vec<u32> {
    let mut grams = required.windows(3);
    let Some(first) = grams.next() else {
      return Vec::new();
    };
    let index = self.token_trigrams.get_or_init(|| {
      let mut index = BTreeMap::<[u8; 3], Vec<u32>>::new();
      for (token_id, posting) in self.payload.tokens.iter().enumerate() {
        let token_id = token_id as u32;
        let mut seen = HashSet::new();
        for gram in posting.token.windows(3) {
          let gram: [u8; 3] = gram.try_into().expect("three-byte window");
          if seen.insert(gram) {
            index.entry(gram).or_default().push(token_id);
          }
        }
      }
      index
    });
    let first: [u8; 3] = first.try_into().expect("three-byte window");
    let Some(mut candidates) = index.get(&first).cloned() else {
      return Vec::new();
    };
    for gram in grams {
      let gram: [u8; 3] = gram.try_into().expect("three-byte window");
      let Some(next) = index.get(&gram) else {
        return Vec::new();
      };
      candidates = merge_sorted_intersection(&candidates, next);
      if candidates.is_empty() {
        return candidates;
      }
    }
    candidates.retain(|&token| {
      self.payload.tokens[token as usize]
        .token
        .windows(required.len())
        .any(|window| window == required)
    });
    candidates
  }

  fn token_ids_starting_with(&self, required: &[u8]) -> Vec<u32> {
    let mut candidates = self.token_ids_containing(required);
    candidates.retain(|&token| {
      self.payload.tokens[token as usize]
        .token
        .starts_with(required)
    });
    candidates
  }

  fn nodes_starting_with_token(&self, prefix: &[u8]) -> NodePosting {
    let mut selected = vec![false; self.payload.nodes.len()];
    let mut represented_leaf = vec![false; self.payload.nodes.len()];
    for posting in &self.payload.tokens {
      for &leaf in &posting.nodes {
        let node = &self.payload.nodes[leaf as usize];
        if node.end_byte - node.start_byte == posting.token.len() as u32 {
          represented_leaf[leaf as usize] = true;
        }
      }
    }
    for token in self.token_ids_starting_with(prefix) {
      let posting = &self.payload.tokens[token as usize];
      for &leaf in &posting.nodes {
        let leaf_node = &self.payload.nodes[leaf as usize];
        if leaf_node.end_byte - leaf_node.start_byte != posting.token.len() as u32 {
          continue;
        }
        let start_byte = leaf_node.start_byte;
        let mut current = Some(leaf);
        while let Some(rank) = current {
          let node = &self.payload.nodes[rank as usize];
          if node.start_byte != start_byte {
            break;
          }
          selected[rank as usize] = true;
          current = node.parent;
        }
      }
    }
    for (leaf, represented) in represented_leaf.into_iter().enumerate() {
      let leaf = leaf as u32;
      if represented || self.payload.nodes[leaf as usize].subtree_end != leaf + 1 {
        continue;
      }
      let start_byte = self.payload.nodes[leaf as usize].start_byte;
      let mut current = Some(leaf);
      while let Some(rank) = current {
        let node = &self.payload.nodes[rank as usize];
        if node.start_byte != start_byte {
          break;
        }
        selected[rank as usize] = true;
        current = node.parent;
      }
    }
    self.node_posting_from_selection(selected)
  }

  fn node_posting_from_selection(&self, selected: Vec<bool>) -> NodePosting {
    let ranks = selected
      .into_iter()
      .enumerate()
      .filter_map(|(rank, selected)| selected.then_some(rank as u32))
      .collect();
    NodePosting(
      PostingSet::from_sorted_ranks(Arc::clone(&self.node_universe), ranks)
        .expect("projection selections contain sorted in-range ranks"),
    )
  }

  fn files_for_atom(&self, posting: Option<&Vec<FileOrdinal>>) -> FilePosting {
    FilePosting(PostingSet::new(
      Arc::clone(&self.file_universe),
      posting.into_iter().flatten().copied(),
    ))
  }

  fn kind_posting(&self, kind: u16) -> Option<&Vec<u32>> {
    self
      .payload
      .kinds
      .binary_search_by_key(&kind, |posting| posting.runtime_kind)
      .ok()
      .map(|index| &self.payload.kinds[index].nodes)
  }

  fn text_posting<'a>(
    &self,
    postings: &'a [PostingRecord],
    atom: &[u8],
  ) -> Option<&'a Vec<FileOrdinal>> {
    postings
      .binary_search_by(|posting| posting.atom.as_slice().cmp(atom))
      .ok()
      .map(|index| &postings[index].files)
  }

  fn token_posting(&self, token: &[u8]) -> Option<&Vec<u32>> {
    self
      .payload
      .tokens
      .binary_search_by(|posting| posting.token.as_slice().cmp(token))
      .ok()
      .map(|index| &self.payload.tokens[index].nodes)
  }

  /// Lifts files monotonically to every document in those files.
  pub fn files_to_documents(
    &self,
    files: &FilePosting,
  ) -> Result<DocumentPosting, ProjectionError> {
    ensure_universe(files.0.universe(), &self.file_universe)?;
    let selected: BTreeSet<_> = files.iter().collect();
    Ok(DocumentPosting(PostingSet::new(
      Arc::clone(&self.document_universe),
      self
        .document_universe
        .iter()
        .copied()
        .filter(|coordinate| selected.contains(&coordinate.file())),
    )))
  }

  /// Lifts documents monotonically to every node in those documents.
  pub fn documents_to_nodes(
    &self,
    documents: &DocumentPosting,
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(documents.0.universe(), &self.document_universe)?;
    let selected: BTreeSet<_> = documents.iter().collect();
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      self.node_universe.iter().copied().filter(|coordinate| {
        selected.contains(&DocumentCoordinate::new(
          coordinate.file(),
          coordinate.document(),
        ))
      }),
    )))
  }

  /// Lifts files directly to every node in those files.
  pub fn files_to_nodes(&self, files: &FilePosting) -> Result<NodePosting, ProjectionError> {
    self.documents_to_nodes(&self.files_to_documents(files)?)
  }

  /// Converts nodes monotonically to their containing documents.
  pub fn nodes_to_documents(
    &self,
    nodes: &NodePosting,
  ) -> Result<DocumentPosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    let coordinates = nodes
      .iter()
      .map(|coordinate| DocumentCoordinate::new(coordinate.file(), coordinate.document()));
    Ok(DocumentPosting(PostingSet::new(
      Arc::clone(&self.document_universe),
      coordinates,
    )))
  }

  /// Converts documents monotonically to their containing files.
  pub fn documents_to_files(
    &self,
    documents: &DocumentPosting,
  ) -> Result<FilePosting, ProjectionError> {
    ensure_universe(documents.0.universe(), &self.document_universe)?;
    Ok(FilePosting(PostingSet::new(
      Arc::clone(&self.file_universe),
      documents.iter().map(DocumentCoordinate::file),
    )))
  }

  /// Converts nodes monotonically to their containing files.
  pub fn nodes_to_files(&self, nodes: &NodePosting) -> Result<FilePosting, ProjectionError> {
    self.documents_to_files(&self.nodes_to_documents(nodes)?)
  }

  /// Expands nodes to descendants without crossing a persistent document domain.
  pub fn descendants(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    let selected_ranks = nodes.0.ranks();
    let mut selected = vec![false; self.payload.nodes.len()];
    match distance {
      StructuralDistance::Neighbor => {
        let parents: BTreeSet<_> = selected_ranks.into_iter().collect();
        for (rank, record) in self.payload.nodes.iter().enumerate() {
          selected[rank] = record
            .parent
            .is_some_and(|parent| parents.contains(&parent));
        }
      }
      StructuralDistance::Unbounded => {
        let mut intervals: Vec<_> = selected_ranks
          .into_iter()
          .map(|rank| (rank + 1, self.payload.nodes[rank as usize].subtree_end))
          .filter(|(start, end)| start < end)
          .collect();
        intervals.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (start, end) in intervals {
          if let Some((_, current_end)) = merged.last_mut()
            && start <= *current_end
          {
            *current_end = (*current_end).max(end);
          } else {
            merged.push((start, end));
          }
        }
        for (start, end) in merged {
          selected[start as usize..end as usize].fill(true);
        }
      }
      StructuralDistance::UntilKind(barrier_kind) => {
        let mut outer = vec![false; self.payload.nodes.len()];
        for rank in selected_ranks {
          outer[rank as usize] = true;
        }
        let mut reaches_children = vec![false; self.payload.nodes.len()];
        for (rank, record) in self.payload.nodes.iter().enumerate() {
          let inherited = record
            .parent
            .is_some_and(|parent| reaches_children[parent as usize]);
          selected[rank] = inherited;
          reaches_children[rank] =
            outer[rank] || (inherited && record.runtime_kind != barrier_kind);
        }
      }
    }
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      selected
        .into_iter()
        .enumerate()
        .filter_map(|(rank, selected)| selected.then_some(self.node_universe[rank])),
    )))
  }

  /// Expands nodes to ancestors without crossing a persistent document domain.
  pub fn ancestors(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    let mut selected = vec![false; self.payload.nodes.len()];
    for rank in nodes.0.ranks() {
      let mut parent = self.payload.nodes[rank as usize].parent;
      while let Some(current) = parent {
        if distance == StructuralDistance::Unbounded && selected[current as usize] {
          break;
        }
        selected[current as usize] = true;
        if distance == StructuralDistance::Neighbor
          || matches!(
            distance,
            StructuralDistance::UntilKind(kind)
              if self.payload.nodes[current as usize].runtime_kind == kind
          )
        {
          break;
        }
        parent = self.payload.nodes[current as usize].parent;
      }
    }
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      selected
        .into_iter()
        .enumerate()
        .filter_map(|(rank, selected)| selected.then_some(self.node_universe[rank])),
    )))
  }

  /// Expands nodes to following siblings without crossing a parent/document domain.
  pub fn following_siblings(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    self.siblings(nodes, distance, |record| record.next_sibling)
  }

  /// Expands nodes to preceding siblings without crossing a parent/document domain.
  pub fn preceding_siblings(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
  ) -> Result<NodePosting, ProjectionError> {
    self.siblings(nodes, distance, |record| record.previous_sibling)
  }

  fn siblings(
    &self,
    nodes: &NodePosting,
    distance: StructuralDistance,
    raw_next: impl Fn(&NodeRecord) -> Option<u32>,
  ) -> Result<NodePosting, ProjectionError> {
    self.expand(nodes, |rank, records, selected| {
      let mut sibling = raw_next(&records[rank as usize]);
      while let Some(current) = sibling {
        selected.insert(current);
        if distance == StructuralDistance::Neighbor
          || matches!(
            distance,
            StructuralDistance::UntilKind(kind)
              if records[current as usize].runtime_kind == kind
          )
        {
          break;
        }
        sibling = raw_next(&records[current as usize]);
      }
    })
  }

  fn expand(
    &self,
    nodes: &NodePosting,
    expand: impl Fn(u32, &[NodeRecord], &mut BTreeSet<u32>),
  ) -> Result<NodePosting, ProjectionError> {
    ensure_universe(nodes.0.universe(), &self.node_universe)?;
    let mut selected = BTreeSet::new();
    for rank in nodes.0.ranks() {
      expand(rank, &self.payload.nodes, &mut selected);
    }
    Ok(NodePosting(PostingSet::new(
      Arc::clone(&self.node_universe),
      selected
        .into_iter()
        .map(|rank| self.node_universe[rank as usize]),
    )))
  }

  /// Evaluates proven kind/text/pattern/structural atoms as conservative candidates.
  /// Unsupported predicates widen to the applicable universe.
  pub fn candidate_nodes(
    &self,
    candidates: &NodeCandidates,
  ) -> Result<NodePosting, ProjectionError> {
    match candidates {
      NodeCandidates::All
      | NodeCandidates::Unknown
      | NodeCandidates::Range(_)
      | NodeCandidates::NthChild { .. } => Ok(self.all_nodes()),
      NodeCandidates::None => Ok(NodePosting(PostingSet::empty(Arc::clone(
        &self.node_universe,
      )))),
      NodeCandidates::FromDocuments(documents) => {
        let documents = self.candidate_documents(documents)?;
        self.documents_to_nodes(&documents)
      }
      NodeCandidates::Kind(kind) => Ok(self.kind_nodes(*kind)),
      NodeCandidates::RequiredText(text) => Ok(self.nodes_containing_text(text)),
      NodeCandidates::RequiredSyntaxText(text) => Ok(self.nodes_containing_syntax_text(text)),
      NodeCandidates::PatternStructure {
        root_kind,
        terminals,
      } => self.nodes_matching_pattern_structure(*root_kind, terminals),
      NodeCandidates::RequiredPrefix(prefix) => {
        Ok(self.nodes_starting_with_token(prefix.as_bytes()))
      }
      NodeCandidates::Inside {
        outer, traversal, ..
      } => self.descendants(&self.candidate_nodes(outer)?, (*traversal).into()),
      NodeCandidates::Has {
        inner, traversal, ..
      } => self.ancestors(&self.candidate_nodes(inner)?, (*traversal).into()),
      NodeCandidates::Precedes { later, traversal } => {
        self.preceding_siblings(&self.candidate_nodes(later)?, (*traversal).into())
      }
      NodeCandidates::Follows { former, traversal } => {
        self.following_siblings(&self.candidate_nodes(former)?, (*traversal).into())
      }
      NodeCandidates::Intersect(parts) => {
        let mut postings = parts
          .iter()
          .map(|part| self.candidate_nodes(part))
          .collect::<Result<Vec<_>, _>>()?;
        postings.sort_by_key(NodePosting::len);
        let mut result = self.all_nodes();
        for posting in postings {
          result = result.intersection(&posting)?;
          if result.is_empty() {
            break;
          }
        }
        Ok(result)
      }
      NodeCandidates::Union(parts) => {
        let mut postings = parts
          .iter()
          .map(|part| self.candidate_nodes(part))
          .collect::<Result<Vec<_>, _>>()?;
        postings.sort_by_key(NodePosting::len);
        let mut result = NodePosting(PostingSet::empty(Arc::clone(&self.node_universe)));
        for posting in postings {
          result = result.union(&posting)?;
        }
        Ok(result)
      }
      NodeCandidates::ExcludeExact(exact) => {
        let excluded = self.candidate_nodes(exact)?;
        self.all_nodes().difference(&excluded)
      }
      NodeCandidates::ExcludeUnknown(_) => Ok(self.all_nodes()),
    }
  }

  pub(crate) fn candidate_nodes_ignoring_negation(
    &self,
    candidates: &NodeCandidates,
  ) -> Result<NodePosting, ProjectionError> {
    match candidates {
      NodeCandidates::ExcludeExact(_) | NodeCandidates::ExcludeUnknown(_) => Ok(self.all_nodes()),
      NodeCandidates::Inside {
        outer, traversal, ..
      } => self.descendants(
        &self.candidate_nodes_ignoring_negation(outer)?,
        (*traversal).into(),
      ),
      NodeCandidates::Has {
        inner, traversal, ..
      } => self.ancestors(
        &self.candidate_nodes_ignoring_negation(inner)?,
        (*traversal).into(),
      ),
      NodeCandidates::Precedes { later, traversal } => self.preceding_siblings(
        &self.candidate_nodes_ignoring_negation(later)?,
        (*traversal).into(),
      ),
      NodeCandidates::Follows { former, traversal } => self.following_siblings(
        &self.candidate_nodes_ignoring_negation(former)?,
        (*traversal).into(),
      ),
      NodeCandidates::Intersect(parts) => {
        let mut postings = parts
          .iter()
          .map(|part| self.candidate_nodes_ignoring_negation(part))
          .collect::<Result<Vec<_>, _>>()?;
        postings.sort_by_key(NodePosting::len);
        let mut result = self.all_nodes();
        for posting in postings {
          result = result.intersection(&posting)?;
          if result.is_empty() {
            break;
          }
        }
        Ok(result)
      }
      NodeCandidates::Union(parts) => {
        let mut result = NodePosting(PostingSet::empty(Arc::clone(&self.node_universe)));
        for part in parts {
          result = result.union(&self.candidate_nodes_ignoring_negation(part)?)?;
        }
        Ok(result)
      }
      _ => self.candidate_nodes(candidates),
    }
  }

  fn candidate_documents(
    &self,
    candidates: &DocumentCandidates,
  ) -> Result<DocumentPosting, ProjectionError> {
    match candidates {
      DocumentCandidates::All | DocumentCandidates::Unknown => Ok(self.all_documents()),
      DocumentCandidates::None => Ok(DocumentPosting(PostingSet::empty(Arc::clone(
        &self.document_universe,
      )))),
      DocumentCandidates::FromFiles(files) => {
        self.files_to_documents(&self.candidate_files(files)?)
      }
      DocumentCandidates::Intersect(parts) => {
        let mut result = self.all_documents();
        for part in parts {
          result = result.intersection(&self.candidate_documents(part)?)?;
        }
        Ok(result)
      }
      DocumentCandidates::Union(parts) => {
        let mut result = DocumentPosting(PostingSet::empty(Arc::clone(&self.document_universe)));
        for part in parts {
          result = result.union(&self.candidate_documents(part)?)?;
        }
        Ok(result)
      }
    }
  }

  fn candidate_files(&self, candidates: &FileCandidates) -> Result<FilePosting, ProjectionError> {
    match candidates {
      FileCandidates::All | FileCandidates::Unknown => Ok(self.all_files()),
      FileCandidates::None => Ok(FilePosting(PostingSet::empty(Arc::clone(
        &self.file_universe,
      )))),
      FileCandidates::RequiredText(text) => Ok(self.required_text_files(text)),
      FileCandidates::Intersect(parts) => {
        let mut result = self.all_files();
        for part in parts {
          result = result.intersection(&self.candidate_files(part)?)?;
        }
        Ok(result)
      }
      FileCandidates::Union(parts) => {
        let mut result = FilePosting(PostingSet::empty(Arc::clone(&self.file_universe)));
        for part in parts {
          result = result.union(&self.candidate_files(part)?)?;
        }
        Ok(result)
      }
    }
  }
}

fn encode_projection_block(
  magic: &[u8; 8],
  version: u16,
  payload: Vec<u8>,
) -> Result<Vec<u8>, ProjectionError> {
  if payload.len() > MAX_PROJECTION_BYTES {
    return Err(ProjectionError::LimitExceeded);
  }
  let mut encoded = Vec::with_capacity(HEADER_LEN + payload.len());
  encoded.extend_from_slice(magic);
  encoded.extend_from_slice(&version.to_le_bytes());
  encoded.extend_from_slice(&0u16.to_le_bytes());
  encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
  encoded.extend_from_slice(&checksum::digest(&payload));
  encoded.extend_from_slice(&payload);
  Ok(encoded)
}

fn decode_projection_block<'a>(
  bytes: &'a [u8],
  magic: &[u8; 8],
  version: u16,
) -> Result<&'a [u8], ProjectionError> {
  let header = bytes.get(..HEADER_LEN).ok_or(ProjectionError::Truncated)?;
  if &header[..8] != magic {
    return Err(ProjectionError::BadMagic);
  }
  let actual_version = u16::from_le_bytes(header[8..10].try_into().expect("fixed range"));
  if actual_version != version {
    return Err(ProjectionError::UnsupportedVersion(actual_version));
  }
  if header[10..12] != [0, 0] {
    return Err(ProjectionError::InvalidData("non-zero codec flags"));
  }
  let payload_len = u64::from_le_bytes(header[12..20].try_into().expect("fixed range"));
  let payload_len = usize::try_from(payload_len).map_err(|_| ProjectionError::LimitExceeded)?;
  if payload_len > MAX_PROJECTION_BYTES {
    return Err(ProjectionError::LimitExceeded);
  }
  let payload = bytes
    .get(HEADER_LEN..HEADER_LEN.saturating_add(payload_len))
    .filter(|_| bytes.len() == HEADER_LEN + payload_len)
    .ok_or(ProjectionError::Truncated)?;
  let expected: [u8; 32] = header[20..52].try_into().expect("fixed range");
  if checksum::digest(payload) != expected {
    return Err(ProjectionError::ChecksumMismatch);
  }
  Ok(payload)
}

fn encode_payload(payload: &ProjectionPayload, include_text: bool) -> Vec<u8> {
  let mut writer = BinaryWriter::default();
  writer.u16(payload.binding.schema_version);
  writer.u128(payload.binding.snapshot.get());
  writer.u64(payload.binding.generation);
  writer.bytes_with_len(payload.binding.language.as_str().as_bytes());
  match payload.binding.parse_identity.as_ref() {
    Some(identity) => {
      writer.0.push(1);
      writer.0.extend_from_slice(identity.grammar_fingerprint());
      writer.0.extend_from_slice(identity.injection_fingerprint());
      writer
        .0
        .extend_from_slice(identity.parser_options_fingerprint());
    }
    None => writer.0.push(0),
  }
  writer.delta_files(&payload.binding.coverage);
  for hash in &payload.binding.source_hashes {
    writer.0.extend_from_slice(hash.as_bytes());
  }
  writer.len(payload.binding.document_coverage.len());
  for coordinate in &payload.binding.document_coverage {
    writer.u32(coordinate.file().get());
    writer.u32(coordinate.document().get());
  }
  writer.len(payload.documents.len());
  for document in &payload.documents {
    writer.u32(document.coordinate.file().get());
    writer.u32(document.coordinate.document().get());
    writer.u32(document.first_node);
    writer.u32(document.node_count);
  }
  writer.len(payload.nodes.len());
  let mut previous_document = None;
  let mut previous_start = 0u32;
  for (rank, node) in payload.nodes.iter().enumerate() {
    let rank = rank as u32;
    let document = (node.coordinate.file(), node.coordinate.document());
    if previous_document != Some(document) {
      previous_document = Some(document);
      previous_start = 0;
    }
    writer.varint(backward_optional(rank, node.parent));
    writer.varint(node.subtree_end - rank);
    writer.varint(node.start_byte - previous_start);
    writer.varint(node.end_byte - node.start_byte);
    writer.0.push(node.flags);
    writer.varint(node.field_id.map_or(0, |field| u32::from(field) + 1));
    previous_start = node.start_byte;
  }
  writer.len(payload.kinds.len());
  for posting in &payload.kinds {
    writer.u16(posting.runtime_kind);
    writer.bytes_with_len(posting.name.as_bytes());
    writer.0.push(u8::from(posting.named));
    writer.delta_u32(&posting.nodes);
  }
  writer.len(payload.fields.len());
  for field in &payload.fields {
    writer.u16(field.runtime_id);
    writer.bytes_with_len(field.name.as_bytes());
  }
  if include_text {
    writer.posting_section(&payload.bytes, 1);
    writer.posting_section(&payload.pairs, 2);
    writer.posting_section(&payload.trigrams, 3);
    writer.len(payload.tokens.len());
    for posting in &payload.tokens {
      writer.bytes_with_len(&posting.token);
      writer.delta_u32(&posting.nodes);
    }
  } else {
    writer.len(0);
    writer.len(0);
    writer.len(0);
    writer.len(0);
  }
  writer.0
}

fn decode_payload(bytes: &[u8]) -> Result<ProjectionPayload, ProjectionError> {
  let mut reader = BinaryReader::new(bytes);
  let schema_version = reader.u16()?;
  let snapshot = SnapshotId::new(reader.u128()?);
  let generation = reader.u64()?;
  let language_bytes = reader.bytes_with_len(1 << 20)?;
  let language = std::str::from_utf8(language_bytes)
    .map_err(|_| ProjectionError::InvalidData("projection language is not UTF-8"))?;
  let parse_identity = match reader.take(1)?[0] {
    0 => None,
    1 => {
      let grammar: [u8; 32] = reader.take(32)?.try_into().expect("fixed range");
      let injection: [u8; 32] = reader.take(32)?.try_into().expect("fixed range");
      let parser_options: [u8; 32] = reader.take(32)?.try_into().expect("fixed range");
      Some(ParseIdentity::new(
        language,
        grammar,
        injection,
        parser_options,
      ))
    }
    _ => return Err(ProjectionError::InvalidData("invalid parse identity flag")),
  };
  let coverage = reader.delta_files(20_000_000)?;
  let mut source_hashes = Vec::with_capacity(coverage.len());
  for _ in 0..coverage.len() {
    source_hashes.push(ContentHash::new(
      reader.take(32)?.try_into().expect("fixed source hash"),
    ));
  }
  let document_coverage_count = reader.count(20_000_000)?;
  let mut document_coverage = Vec::with_capacity(document_coverage_count);
  for _ in 0..document_coverage_count {
    document_coverage.push(DocumentCoordinate::new(
      FileOrdinal::new(reader.u32()?),
      crate::DocumentOrdinal::new(reader.u32()?),
    ));
  }
  let document_count = reader.count(20_000_000)?;
  let mut documents = Vec::with_capacity(document_count);
  for _ in 0..document_count {
    documents.push(DocumentRecord {
      coordinate: DocumentCoordinate::new(
        FileOrdinal::new(reader.u32()?),
        crate::DocumentOrdinal::new(reader.u32()?),
      ),
      first_node: reader.u32()?,
      node_count: reader.u32()?,
    });
  }
  let node_count = reader.count(100_000_000)?;
  let mut nodes = Vec::with_capacity(node_count);
  let mut document_index = 0usize;
  let mut previous_document = None;
  let mut previous_start = 0u32;
  for rank in 0..node_count {
    while documents.get(document_index).is_some_and(|document| {
      rank as u32 >= document.first_node.saturating_add(document.node_count)
    }) {
      document_index += 1;
    }
    let document = documents
      .get(document_index)
      .filter(|document| {
        rank as u32 >= document.first_node
          && (rank as u32) < document.first_node.saturating_add(document.node_count)
      })
      .ok_or(ProjectionError::InvalidData(
        "node is outside declared document ranges",
      ))?;
    let rank = rank as u32;
    if previous_document != Some(document.coordinate) {
      previous_document = Some(document.coordinate);
      previous_start = 0;
    }
    let parent = decode_backward_optional(rank, reader.varint()?)?;
    let subtree_end = rank
      .checked_add(reader.varint()?)
      .ok_or(ProjectionError::InvalidData("subtree interval overflow"))?;
    let start_byte = previous_start
      .checked_add(reader.varint()?)
      .ok_or(ProjectionError::InvalidData("node start overflow"))?;
    let end_byte = start_byte
      .checked_add(reader.varint()?)
      .ok_or(ProjectionError::InvalidData("node end overflow"))?;
    let flags = reader.take(1)?[0];
    let field_id = match reader.varint()? {
      0 => None,
      value => Some(
        u16::try_from(value - 1)
          .map_err(|_| ProjectionError::InvalidData("field ID exceeds u16"))?,
      ),
    };
    previous_start = start_byte;
    nodes.push(NodeRecord {
      coordinate: NodeCoordinate::new(
        document.coordinate.file(),
        document.coordinate.document(),
        NodeOrdinal::new(rank - document.first_node),
      ),
      runtime_kind: 0,
      start_byte,
      end_byte,
      parent,
      subtree_end,
      previous_sibling: None,
      next_sibling: None,
      field_id,
      flags,
    });
  }
  let kind_count = reader.count(u16::MAX as usize + 1)?;
  let mut kinds = Vec::with_capacity(kind_count);
  for _ in 0..kind_count {
    kinds.push(KindPostingRecord {
      runtime_kind: reader.u16()?,
      name: std::str::from_utf8(reader.bytes_with_len(1 << 20)?)
        .map_err(|_| ProjectionError::InvalidData("kind name is not UTF-8"))?
        .to_owned(),
      named: match reader.take(1)?[0] {
        0 => false,
        1 => true,
        _ => return Err(ProjectionError::InvalidData("invalid named-kind flag")),
      },
      nodes: reader.delta_u32(100_000_000)?,
    });
  }
  let field_count = reader.count(u16::MAX as usize + 1)?;
  let mut fields = Vec::with_capacity(field_count);
  for _ in 0..field_count {
    fields.push(FieldRecord {
      runtime_id: reader.u16()?,
      name: std::str::from_utf8(reader.bytes_with_len(1 << 20)?)
        .map_err(|_| ProjectionError::InvalidData("field name is not UTF-8"))?
        .to_owned(),
    });
  }
  restore_projection_kinds_and_links(&mut nodes, &kinds)?;
  let bytes = reader.posting_section(1, 256)?;
  let pairs = reader.posting_section(2, 65_536)?;
  let trigrams = reader.posting_section(3, 16_777_216)?;
  let token_count = reader.count(16_777_216)?;
  let mut tokens = Vec::with_capacity(token_count);
  for _ in 0..token_count {
    tokens.push(TokenPostingRecord {
      token: reader.bytes_with_len(128)?.to_vec(),
      nodes: reader.delta_u32(100_000_000)?,
    });
  }
  reader.finish()?;
  Ok(ProjectionPayload {
    binding: ProjectionBinding {
      schema_version,
      snapshot,
      generation,
      language: LanguageKey::new(language),
      parse_identity,
      coverage,
      source_hashes,
      document_coverage,
    },
    documents,
    nodes,
    kinds,
    fields,
    bytes,
    pairs,
    trigrams,
    tokens,
  })
}

fn write_route_section<K: Ord>(
  writer: &mut BinaryWriter,
  routes: &[(K, Vec<u32>)],
  mut write_key: impl FnMut(&mut BinaryWriter, &K),
) {
  writer.len(routes.len());
  for (key, shards) in routes {
    write_key(writer, key);
    writer.delta_u32(shards);
  }
}

fn read_kind_routes(
  reader: &mut BinaryReader<'_>,
  shard_count: u32,
) -> Result<Vec<(u16, Vec<u32>)>, ProjectionError> {
  let count = reader.count(u16::MAX as usize + 1)?;
  let mut routes = Vec::with_capacity(count);
  for _ in 0..count {
    let kind = reader.u16()?;
    let shards = reader.delta_u32(shard_count as usize)?;
    validate_shard_route(&shards, shard_count)?;
    if routes.last().is_some_and(|(previous, _)| *previous >= kind) {
      return Err(ProjectionError::InvalidData("unsorted route kind"));
    }
    routes.push((kind, shards));
  }
  Ok(routes)
}

type AtomRoutes = Vec<(Vec<u8>, Vec<u32>)>;

fn read_atom_routes(
  reader: &mut BinaryReader<'_>,
  atom_len: usize,
  shard_count: u32,
) -> Result<AtomRoutes, ProjectionError> {
  let count = reader.count(16_777_216)?;
  let mut routes = Vec::with_capacity(count);
  for _ in 0..count {
    let atom = reader.take(atom_len)?.to_vec();
    let shards = reader.delta_u32(shard_count as usize)?;
    validate_shard_route(&shards, shard_count)?;
    if routes.last().is_some_and(|(previous, _)| previous >= &atom) {
      return Err(ProjectionError::InvalidData("unsorted route atom"));
    }
    routes.push((atom, shards));
  }
  Ok(routes)
}

fn validate_shard_route(shards: &[u32], shard_count: u32) -> Result<(), ProjectionError> {
  if shards.is_empty() || shards.last().is_some_and(|shard| *shard >= shard_count) {
    return Err(ProjectionError::InvalidData("invalid route shard posting"));
  }
  Ok(())
}

fn route_intersection(
  mut result: BTreeSet<u32>,
  parts: impl IntoIterator<Item = BTreeSet<u32>>,
) -> BTreeSet<u32> {
  for part in parts {
    result.retain(|shard| part.contains(shard));
    if result.is_empty() {
      break;
    }
  }
  result
}

fn route_union(parts: impl IntoIterator<Item = BTreeSet<u32>>) -> BTreeSet<u32> {
  parts.into_iter().flatten().collect()
}

fn backward_optional(rank: u32, target: Option<u32>) -> u32 {
  target.map_or(0, |target| rank - target)
}

fn decode_backward_optional(rank: u32, delta: u32) -> Result<Option<u32>, ProjectionError> {
  if delta == 0 {
    Ok(None)
  } else {
    rank
      .checked_sub(delta)
      .map(Some)
      .ok_or(ProjectionError::InvalidData(
        "backward projection link overflow",
      ))
  }
}

fn restore_projection_kinds_and_links(
  nodes: &mut [NodeRecord],
  kinds: &[KindPostingRecord],
) -> Result<(), ProjectionError> {
  let mut assigned = vec![false; nodes.len()];
  for posting in kinds {
    for &rank in &posting.nodes {
      let node = nodes
        .get_mut(rank as usize)
        .ok_or(ProjectionError::InvalidData(
          "kind posting node is out of bounds",
        ))?;
      if std::mem::replace(&mut assigned[rank as usize], true) {
        return Err(ProjectionError::InvalidData(
          "node has multiple kind postings",
        ));
      }
      node.runtime_kind = posting.runtime_kind;
    }
  }
  if assigned.iter().any(|assigned| !assigned) {
    return Err(ProjectionError::InvalidData("node has no kind posting"));
  }
  for rank in 0..nodes.len() {
    let Some(parent) = nodes[rank].parent else {
      continue;
    };
    let candidate = nodes[rank].subtree_end as usize;
    if candidate < nodes[parent as usize].subtree_end as usize
      && nodes[candidate].parent == Some(parent)
    {
      nodes[rank].next_sibling = Some(candidate as u32);
      nodes[candidate].previous_sibling = Some(rank as u32);
    }
  }
  Ok(())
}

#[derive(Default)]
struct BinaryWriter(Vec<u8>);

impl BinaryWriter {
  fn u16(&mut self, value: u16) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn u32(&mut self, value: u32) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn u64(&mut self, value: u64) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn u128(&mut self, value: u128) {
    self.0.extend_from_slice(&value.to_le_bytes());
  }
  fn len(&mut self, value: usize) {
    self.u32(u32::try_from(value).expect("projection count validated"));
  }
  fn bytes_with_len(&mut self, bytes: &[u8]) {
    self.len(bytes.len());
    self.0.extend_from_slice(bytes);
  }
  fn varint(&mut self, value: u32) {
    crate::format::write_varint(&mut self.0, value);
  }
  fn delta_u32(&mut self, values: &[u32]) {
    self.len(values.len());
    let mut previous = 0u32;
    for (index, &value) in values.iter().enumerate() {
      self.varint(if index == 0 { value } else { value - previous });
      previous = value;
    }
  }
  fn delta_files(&mut self, values: &[FileOrdinal]) {
    self.delta_u32(&values.iter().map(|value| value.get()).collect::<Vec<_>>());
  }
  fn posting_section(&mut self, postings: &[PostingRecord], atom_len: usize) {
    self.len(postings.len());
    for posting in postings {
      debug_assert_eq!(posting.atom.len(), atom_len);
      self.0.extend_from_slice(&posting.atom);
      self.delta_files(&posting.files);
    }
  }
}

struct BinaryReader<'a> {
  bytes: &'a [u8],
  offset: usize,
}

impl<'a> BinaryReader<'a> {
  const fn new(bytes: &'a [u8]) -> Self {
    Self { bytes, offset: 0 }
  }
  fn take(&mut self, len: usize) -> Result<&'a [u8], ProjectionError> {
    let end = self
      .offset
      .checked_add(len)
      .ok_or(ProjectionError::LimitExceeded)?;
    let bytes = self
      .bytes
      .get(self.offset..end)
      .ok_or(ProjectionError::Truncated)?;
    self.offset = end;
    Ok(bytes)
  }
  fn u16(&mut self) -> Result<u16, ProjectionError> {
    Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
  }
  fn u32(&mut self) -> Result<u32, ProjectionError> {
    Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
  }
  fn u64(&mut self) -> Result<u64, ProjectionError> {
    Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
  }
  fn u128(&mut self) -> Result<u128, ProjectionError> {
    Ok(u128::from_le_bytes(self.take(16)?.try_into().unwrap()))
  }
  fn count(&mut self, maximum: usize) -> Result<usize, ProjectionError> {
    let count = self.u32()? as usize;
    (count <= maximum)
      .then_some(count)
      .ok_or(ProjectionError::LimitExceeded)
  }
  fn bytes_with_len(&mut self, maximum: usize) -> Result<&'a [u8], ProjectionError> {
    let len = self.count(maximum)?;
    self.take(len)
  }
  fn varint(&mut self) -> Result<u32, ProjectionError> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
      let byte = self.take(1)?[0];
      if shift == 28 && byte > 0x0f {
        return Err(ProjectionError::InvalidData(
          "overflowing projection varint",
        ));
      }
      value |= u32::from(byte & 0x7f) << shift;
      if byte & 0x80 == 0 {
        return Ok(value);
      }
    }
    Err(ProjectionError::InvalidData(
      "unterminated projection varint",
    ))
  }
  fn delta_u32(&mut self, maximum: usize) -> Result<Vec<u32>, ProjectionError> {
    let count = self.count(maximum)?;
    let mut values = Vec::with_capacity(count);
    let mut previous = 0u32;
    for index in 0..count {
      let delta = self.varint()?;
      if index > 0 && delta == 0 {
        return Err(ProjectionError::InvalidData(
          "duplicate delta posting value",
        ));
      }
      let value = if index == 0 {
        delta
      } else {
        previous
          .checked_add(delta)
          .ok_or(ProjectionError::InvalidData("overflowing delta posting"))?
      };
      values.push(value);
      previous = value;
    }
    Ok(values)
  }
  fn delta_files(&mut self, maximum: usize) -> Result<Vec<FileOrdinal>, ProjectionError> {
    Ok(
      self
        .delta_u32(maximum)?
        .into_iter()
        .map(FileOrdinal::new)
        .collect(),
    )
  }
  fn posting_section(
    &mut self,
    atom_len: usize,
    maximum_atoms: usize,
  ) -> Result<Vec<PostingRecord>, ProjectionError> {
    let count = self.count(maximum_atoms)?;
    let mut postings = Vec::with_capacity(count);
    for _ in 0..count {
      postings.push(PostingRecord {
        atom: self.take(atom_len)?.to_vec(),
        files: self.delta_files(20_000_000)?,
      });
    }
    Ok(postings)
  }
  fn finish(self) -> Result<(), ProjectionError> {
    (self.offset == self.bytes.len())
      .then_some(())
      .ok_or(ProjectionError::InvalidData(
        "trailing projection payload bytes",
      ))
  }
}

fn ensure_universe<T: Eq>(left: &Arc<[T]>, right: &Arc<[T]>) -> Result<(), ProjectionError> {
  if Arc::ptr_eq(left, right) || left == right {
    Ok(())
  } else {
    Err(ProjectionError::DomainMismatch)
  }
}

fn validate_payload(payload: &ProjectionPayload) -> Result<(), ProjectionError> {
  if payload.binding.language.as_str().len() > 1 << 20
    || payload.binding.coverage.len() > 20_000_000
    || payload.binding.document_coverage.len() > 20_000_000
    || payload.documents.len() > 20_000_000
    || payload.nodes.len() > 100_000_000
    || payload.kinds.len() > u16::MAX as usize + 1
    || payload.fields.len() > u16::MAX as usize + 1
    || payload.bytes.len() > 256
    || payload.pairs.len() > 65_536
    || payload.trigrams.len() > 16_777_216
    || payload.tokens.len() > 16_777_216
  {
    return Err(ProjectionError::LimitExceeded);
  }
  if payload
    .binding
    .parse_identity
    .as_ref()
    .is_some_and(|identity| identity.language_key() != payload.binding.language.as_str())
  {
    return Err(ProjectionError::InvalidData(
      "projection parse identity language differs from binding",
    ));
  }
  if payload.binding.schema_version != PROJECTION_SCHEMA_VERSION {
    return Err(ProjectionError::SchemaMismatch {
      expected: PROJECTION_SCHEMA_VERSION,
      actual: payload.binding.schema_version,
    });
  }
  payload.binding.validate_identity(
    payload.binding.snapshot,
    payload.binding.generation,
    &payload.binding.language,
  )?;
  if payload.binding.document_coverage.len() != payload.documents.len()
    || payload
      .binding
      .document_coverage
      .iter()
      .zip(&payload.documents)
      .any(|(coordinate, document)| *coordinate != document.coordinate)
  {
    return Err(ProjectionError::InvalidData(
      "document coverage differs from projection documents",
    ));
  }
  let mut expected_first = 0u32;
  let mut previous_document = None;
  for document in &payload.documents {
    if !payload
      .binding
      .coverage
      .contains(&document.coordinate.file())
    {
      return Err(ProjectionError::InvalidData(
        "document is outside file coverage",
      ));
    }
    if previous_document.is_some_and(|previous| previous >= document.coordinate) {
      return Err(ProjectionError::InvalidData(
        "documents are not sorted and unique",
      ));
    }
    if document.first_node != expected_first || document.node_count == 0 {
      return Err(ProjectionError::InvalidData(
        "invalid document node coverage",
      ));
    }
    expected_first = expected_first
      .checked_add(document.node_count)
      .ok_or(ProjectionError::LimitExceeded)?;
    previous_document = Some(document.coordinate);
  }
  if expected_first as usize != payload.nodes.len() {
    return Err(ProjectionError::InvalidData(
      "documents do not cover all nodes",
    ));
  }
  for (rank, node) in payload.nodes.iter().enumerate() {
    let rank = rank as u32;
    if node.subtree_end <= rank
      || node.subtree_end as usize > payload.nodes.len()
      || node.end_byte < node.start_byte
      || node.end_byte as usize >= crate::MAX_INDEXED_FILE_BYTES
      || node.flags & !VALID_FLAGS != 0
    {
      return Err(ProjectionError::InvalidData("invalid subtree interval"));
    }
    for related in [node.parent, node.previous_sibling, node.next_sibling]
      .into_iter()
      .flatten()
    {
      let related = payload
        .nodes
        .get(related as usize)
        .ok_or(ProjectionError::InvalidData("invalid structural ordinal"))?;
      if related.coordinate.file() != node.coordinate.file()
        || related.coordinate.document() != node.coordinate.document()
      {
        return Err(ProjectionError::InvalidData(
          "structural edge crosses document",
        ));
      }
    }
  }
  let mut kinds_seen = BTreeSet::new();
  for posting in &payload.kinds {
    if !kinds_seen.insert(posting.runtime_kind)
      || posting.name.len() > 1 << 20
      || !strictly_sorted(&posting.nodes)
    {
      return Err(ProjectionError::InvalidData("invalid kind posting order"));
    }
    for &rank in &posting.nodes {
      let Some(node) = payload.nodes.get(rank as usize) else {
        return Err(ProjectionError::InvalidData(
          "kind posting node is out of bounds",
        ));
      };
      if node.runtime_kind != posting.runtime_kind || (node.flags & NAMED != 0) != posting.named {
        return Err(ProjectionError::InvalidData(
          "kind posting does not match node",
        ));
      }
    }
  }
  let mut fields_seen = BTreeSet::new();
  for field in &payload.fields {
    if !fields_seen.insert(field.runtime_id) || field.name.is_empty() || field.name.len() > 1 << 20
    {
      return Err(ProjectionError::InvalidData("invalid field dictionary"));
    }
  }
  if payload
    .nodes
    .iter()
    .filter_map(|node| node.field_id)
    .any(|field| !fields_seen.contains(&field))
  {
    return Err(ProjectionError::InvalidData(
      "node references an unknown field",
    ));
  }
  validate_text_payload(payload)
}

fn validate_text_payload(payload: &ProjectionPayload) -> Result<(), ProjectionError> {
  validate_text_postings::<1>(&payload.binding.coverage, &payload.bytes)?;
  validate_text_postings::<2>(&payload.binding.coverage, &payload.pairs)?;
  validate_text_postings::<3>(&payload.binding.coverage, &payload.trigrams)?;
  let mut previous_token: Option<&[u8]> = None;
  for token in &payload.tokens {
    if token.token.is_empty()
      || token.token.len() > 128
      || previous_token.is_some_and(|previous| previous >= token.token.as_slice())
      || !strictly_sorted(&token.nodes)
      || token
        .nodes
        .iter()
        .any(|rank| *rank as usize >= payload.nodes.len())
    {
      return Err(ProjectionError::InvalidData("invalid token postings"));
    }
    previous_token = Some(&token.token);
  }
  Ok(())
}

fn validate_text_postings<const N: usize>(
  coverage: &[FileOrdinal],
  postings: &[PostingRecord],
) -> Result<(), ProjectionError> {
  let mut previous: Option<&[u8]> = None;
  for posting in postings {
    if posting.atom.len() != N
      || previous.is_some_and(|atom| atom >= posting.atom.as_slice())
      || !strictly_sorted(&posting.files)
    {
      return Err(ProjectionError::InvalidData("invalid text posting order"));
    }
    if posting.files.iter().any(|file| !coverage.contains(file)) {
      return Err(ProjectionError::InvalidData(
        "text posting is outside file coverage",
      ));
    }
    previous = Some(&posting.atom);
  }
  Ok(())
}

fn strictly_sorted<T: Ord>(values: &[T]) -> bool {
  values.is_sorted_by(|left, right| left < right)
}

#[cfg(test)]
mod tests {
  use super::*;
  use ast_grep_core::matcher::RegexMatcher;
  use ast_grep_core::source::SgNode;
  use ast_grep_core::tree_sitter::LanguageExt;
  use ast_grep_language::TypeScript;

  #[test]
  fn required_prefix_projection_is_sound_for_anchored_regex() {
    let source = "unsafe; unsafeThing; xunsafe; /* unsafe */ unsafe_other;";
    let parsed = TypeScript.ast_grep(source);
    let document = IndexedDoc::from_tree(
      parsed.root().get_doc(),
      crate::DocumentOrdinal::new(0),
      ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]),
    )
    .unwrap();
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    builder.add_file_source(FileOrdinal::new(0), source);
    builder
      .add_document(FileOrdinal::new(0), &document)
      .unwrap();
    let projection = builder.finish().unwrap();

    let indexed_ranges: Vec<_> = projection
      .candidate_nodes(&NodeCandidates::RequiredPrefix("unsafe".into()))
      .unwrap()
      .iter()
      .map(|coordinate| projection.node_range(coordinate).unwrap())
      .collect();
    let baseline_ranges: Vec<_> = parsed
      .root()
      .find_all(RegexMatcher::try_new("^unsafe").unwrap())
      .map(|matched| {
        let range = matched.range();
        range.start as u32..range.end as u32
      })
      .collect();

    assert!(
      baseline_ranges
        .iter()
        .all(|range| indexed_ranges.contains(range))
    );
    let xunsafe = source.find("xunsafe").unwrap() as u32;
    assert!(indexed_ranges.iter().all(|range| range.start != xunsafe));
  }

  #[test]
  fn split_graph_and_text_blocks_round_trip_and_bind_by_hash() {
    let source = "const alpha = beta;";
    let document = IndexedDoc::from_tree(
      TypeScript.ast_grep(source).root().get_doc(),
      crate::DocumentOrdinal::new(0),
      ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]),
    )
    .unwrap();
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    builder.add_file_source(FileOrdinal::new(0), source);
    builder
      .add_document(FileOrdinal::new(0), &document)
      .unwrap();
    let projection = builder.finish().unwrap();
    let graph = projection.cached_graph_encoding().unwrap().to_vec();
    let graph_hash = checksum::digest(&graph);
    let text = projection.text_encoding(graph_hash).unwrap();

    let reopened = ProjectionIndex::decode(&graph)
      .unwrap()
      .attach_text_encoding(&text, graph_hash)
      .unwrap();
    assert_eq!(reopened.stats(), projection.stats());
    assert_eq!(
      reopened
        .required_text_files("alpha")
        .iter()
        .collect::<Vec<_>>(),
      [FileOrdinal::new(0)]
    );

    assert_eq!(
      ProjectionIndex::decode(&graph)
        .unwrap()
        .attach_text_encoding(&text, [9; 32])
        .unwrap_err(),
      ProjectionError::InvalidData("text projection references a different graph block")
    );
    let mut corrupted = text;
    *corrupted.last_mut().unwrap() ^= 1;
    assert_eq!(
      ProjectionIndex::decode(&graph)
        .unwrap()
        .attach_text_encoding(&corrupted, graph_hash)
        .unwrap_err(),
      ProjectionError::ChecksumMismatch
    );
  }

  #[test]
  fn retarget_files_removes_files_and_reranks_the_exact_graph() {
    let sources = [
      "const removed = 0;",
      "function kept() { return alpha; }",
      "const shifted = beta;",
    ];
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    for (file, source) in sources.iter().enumerate() {
      let document = IndexedDoc::from_tree(
        TypeScript.ast_grep(source).root().get_doc(),
        crate::DocumentOrdinal::new(0),
        ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]),
      )
      .unwrap();
      let file = FileOrdinal::new(file as u32);
      builder.add_file_source(file, source);
      builder.add_document(file, &document).unwrap();
    }
    let projection = builder.finish().unwrap();
    let mapping = BTreeMap::from([
      (FileOrdinal::new(1), FileOrdinal::new(0)),
      (FileOrdinal::new(2), FileOrdinal::new(1)),
    ]);

    let retargeted = projection
      .retarget_files(SnapshotId::new(2), 2, &mapping)
      .unwrap()
      .unwrap();
    assert_eq!(retargeted.binding().snapshot(), SnapshotId::new(2));
    assert_eq!(retargeted.binding().generation(), 2);
    assert_eq!(
      retargeted.binding().coverage(),
      [FileOrdinal::new(0), FileOrdinal::new(1)]
    );
    assert_eq!(
      retargeted
        .required_text_files("alpha")
        .iter()
        .collect::<Vec<_>>(),
      [FileOrdinal::new(0)]
    );
    assert_eq!(
      retargeted
        .required_text_files("beta")
        .iter()
        .collect::<Vec<_>>(),
      [FileOrdinal::new(1)]
    );

    let function_kind = TypeScript
      .get_ts_language()
      .id_for_node_kind("function_declaration", true);
    let function = retargeted.kind_nodes(function_kind).iter().next().unwrap();
    let decoded = ProjectionIndex::decode(&retargeted.encode()).unwrap();
    assert_eq!(
      decoded.node_range(function),
      retargeted.node_range(function)
    );
    let projected = Arc::new(decoded)
      .document_view(
        DocumentCoordinate::new(FileOrdinal::new(0), crate::DocumentOrdinal::new(0)),
        TypeScript,
        Arc::new(sources[1].to_owned()),
      )
      .unwrap();
    let root = projected.root_node();
    assert!(
      root
        .children()
        .any(|child| child.kind() == "function_declaration")
    );
  }

  #[test]
  fn retarget_files_rejects_non_injective_and_non_monotone_mappings() {
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    builder.add_file_source(FileOrdinal::new(0), "a");
    builder.add_file_source(FileOrdinal::new(1), "b");
    let projection = builder.finish().unwrap();

    let duplicate = BTreeMap::from([
      (FileOrdinal::new(0), FileOrdinal::new(0)),
      (FileOrdinal::new(1), FileOrdinal::new(0)),
    ]);
    assert!(
      projection
        .retarget_files(SnapshotId::new(2), 2, &duplicate)
        .is_err()
    );
    let reversed = BTreeMap::from([
      (FileOrdinal::new(0), FileOrdinal::new(1)),
      (FileOrdinal::new(1), FileOrdinal::new(0)),
    ]);
    assert!(
      projection
        .retarget_files(SnapshotId::new(2), 2, &reversed)
        .is_err()
    );
  }

  #[test]
  fn builder_rejects_conflicting_source_for_one_file() {
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    builder.add_file_source(FileOrdinal::new(0), "const first = 1;");
    builder.add_file_source(FileOrdinal::new(0), "const second = 2;");

    assert_eq!(
      builder.finish().unwrap_err(),
      ProjectionError::InvalidData("projection file was indexed from conflicting source bytes")
    );
  }

  #[test]
  fn projected_position_index_handles_multiline_boundaries_and_byte_columns() {
    let source = "éx\n☃z\n";
    let positions = ProjectedPositionIndex::new(source).unwrap();

    let expected = [
      (0, (0, 0)),
      (1, (0, 1)),
      (2, (0, 2)),
      (3, (0, 3)),
      (4, (1, 0)),
      (7, (1, 3)),
      (8, (1, 4)),
      (9, (2, 0)),
    ];
    for (byte, byte_point) in expected {
      assert_eq!(positions.position(byte).byte_point(), byte_point);
    }

    let consecutive_newlines = ProjectedPositionIndex::new("a\n\n").unwrap();
    assert_eq!(consecutive_newlines.position(1).byte_point(), (0, 1));
    assert_eq!(consecutive_newlines.position(2).byte_point(), (1, 0));
    assert_eq!(consecutive_newlines.position(3).byte_point(), (2, 0));
  }

  #[test]
  fn projected_position_lookup_indexes_source_bytes_once() {
    let source = "first line\nééé\nlast line\n".repeat(1_000);
    let positions = ProjectedPositionIndex::new(&source).unwrap();
    assert_eq!(positions.source_bytes_indexed(), source.len());

    for byte in 0..=source.len() as u32 {
      let _ = positions.position(byte);
    }

    assert_eq!(positions.source_bytes_indexed(), source.len());
  }

  #[test]
  fn projected_node_positions_match_canonical_multiline_unicode_positions() {
    let source = "const café = 1;\n\nconst snowman = '☃';\nfunction f() {\n  return café;\n}\n";
    let parsed = TypeScript.ast_grep(source);
    let canonical = IndexedDoc::from_tree(
      parsed.root().get_doc(),
      crate::DocumentOrdinal::new(0),
      ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32]),
    )
    .unwrap();
    let mut builder = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"));
    builder.add_file_source(FileOrdinal::new(0), source);
    builder
      .add_document(FileOrdinal::new(0), &canonical)
      .unwrap();
    let projection = Arc::new(builder.finish().unwrap());
    let projected = projection
      .document_view(
        DocumentCoordinate::new(FileOrdinal::new(0), crate::DocumentOrdinal::new(0)),
        TypeScript,
        canonical.shared_source(),
      )
      .unwrap();

    for ordinal in 0..canonical.node_count() as u32 {
      let ordinal = NodeOrdinal::new(ordinal);
      let canonical_node = canonical.node_by_ordinal(ordinal).unwrap();
      let projected_node = projected.node_by_ordinal(ordinal).unwrap();
      assert_eq!(projected_node.range(), canonical_node.range());
      assert_eq!(
        projected_node.start_pos(),
        canonical_node.start_pos(),
        "start position differs for {ordinal:?}"
      );
      assert_eq!(
        projected_node.end_pos(),
        canonical_node.end_pos(),
        "end position differs for {ordinal:?}"
      );
    }
  }

  #[test]
  fn checked_binary_codec_rejects_oversized_counts_before_allocating() {
    let projection = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"))
      .finish()
      .unwrap();
    let mut encoded = projection.encode();
    let coverage_count = HEADER_LEN + 2 + 16 + 8 + 4 + "typescript".len() + 1;
    encoded[coverage_count..coverage_count + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let checksum = checksum::digest(&encoded[HEADER_LEN..]);
    encoded[20..52].copy_from_slice(&checksum);

    assert_eq!(
      ProjectionIndex::decode(&encoded).unwrap_err(),
      ProjectionError::LimitExceeded
    );
  }

  #[test]
  fn checked_binary_codec_rejects_payloads_too_large_to_reopen() {
    let projection = ProjectionBuilder::new(SnapshotId::new(1), 1, LanguageKey::new("typescript"))
      .finish()
      .unwrap();

    assert_eq!(
      projection.encode_with_limit(0).unwrap_err(),
      ProjectionError::LimitExceeded
    );
  }
}
