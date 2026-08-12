use crate::ProjectionBinding;
use crate::{
  ContentHash, DocumentOrdinal, FileKey, FileOrdinal, LanguageKey, RepositoryId, SnapshotId,
};
use serde::{Deserialize, Serialize};

pub(crate) const MANIFEST_VERSION: u16 = 2;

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
  pub(crate) hash: [u8; 32],
  pub(crate) byte_len: u64,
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
  pub(crate) byte_len: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ProjectionRecord {
  pub(crate) binding: ProjectionBinding,
  pub(crate) block: BlockLocation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ManifestPointer {
  pub(crate) manifest: String,
  pub(crate) checksum: [u8; 32],
}
