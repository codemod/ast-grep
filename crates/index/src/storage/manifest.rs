use crate::ProjectionBinding;
use crate::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey, RepositoryId, SnapshotId,
};
use serde::{Deserialize, Serialize};

pub(crate) const MANIFEST_VERSION: u16 = 10;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Manifest {
  pub(crate) version: u16,
  pub(crate) repository: RepositoryId,
  pub(crate) snapshot: SnapshotId,
  pub(crate) generation: u64,
  pub(crate) files: Vec<FileRecord>,
  pub(crate) packs: Vec<PackRecord>,
  #[serde(default)]
  pub(crate) projections: Vec<ProjectionRecord>,
  #[serde(default)]
  pub(crate) projection_routes: Vec<ProjectionRouteRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct FileRecord {
  pub(crate) ordinal: FileOrdinal,
  pub(crate) key: FileKey,
  pub(crate) language: LanguageKey,
  pub(crate) content_hash: ContentHash,
  pub(crate) documents: Vec<DocumentRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DocumentRecord {
  pub(crate) ordinal: DocumentOrdinal,
  pub(crate) language: LanguageKey,
  pub(crate) canonical: bool,
  pub(crate) hash: [u8; 32],
  pub(crate) byte_len: u64,
  pub(crate) source_bytes: u32,
  pub(crate) source_block: Option<u32>,
  pub(crate) blocks: Vec<BlockLocation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PackRecord {
  pub(crate) name: String,
  pub(crate) generation: u64,
  pub(crate) byte_len: u64,
  pub(crate) checksum: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct BlockLocation {
  pub(crate) hash: [u8; 32],
  pub(crate) pack: String,
  pub(crate) offset: u64,
  /// Physical bytes stored in the pack.
  pub(crate) byte_len: u64,
  /// Bytes produced after decoding this block.
  pub(crate) decoded_len: u64,
  /// Pack-local block codec identifier.
  pub(crate) codec: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ProjectionRecord {
  pub(crate) binding: ProjectionBinding,
  pub(crate) graph_block: BlockLocation,
  pub(crate) text_block: BlockLocation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ProjectionRouteRecord {
  pub(crate) snapshot: SnapshotId,
  pub(crate) generation: u64,
  pub(crate) language: LanguageKey,
  pub(crate) coverage: Vec<FileOrdinal>,
  pub(crate) shard_hashes: Vec<[u8; 32]>,
  pub(crate) block: BlockLocation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ManifestPointer {
  pub(crate) manifest: String,
  pub(crate) checksum: [u8; 32],
}
