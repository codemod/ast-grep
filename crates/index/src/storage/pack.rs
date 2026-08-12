use super::manifest::{BlockLocation, PackRecord};
use super::snapshot::StorageError;
use crate::format::checksum::{self, Digest};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const PACK_MAGIC: &[u8; 8] = b"SGCSTPAK";
const PACK_VERSION: u16 = 1;
const PACK_HEADER_LEN: u64 = 24;
const BLOCK_HEADER_LEN: u64 = 40;

pub(crate) struct StagingPack {
  temporary: PathBuf,
  final_path: PathBuf,
  name: String,
  generation: u64,
  file: Option<File>,
  locations: HashMap<[u8; 32], BlockLocation>,
  byte_len: u64,
}

impl StagingPack {
  pub(crate) fn create(
    temporary: PathBuf,
    final_path: PathBuf,
    name: String,
    generation: u64,
  ) -> Result<Self, StorageError> {
    let mut file = File::create_new(&temporary)
      .map_err(|error| StorageError::io("create staging pack", error))?;
    file
      .write_all(PACK_MAGIC)
      .and_then(|()| file.write_all(&PACK_VERSION.to_le_bytes()))
      .and_then(|()| file.write_all(&0u16.to_le_bytes()))
      .and_then(|()| file.write_all(&generation.to_le_bytes()))
      .and_then(|()| file.write_all(&0u32.to_le_bytes()))
      .map_err(|error| StorageError::io("write pack header", error))?;
    Ok(Self {
      temporary,
      final_path,
      name,
      generation,
      file: Some(file),
      locations: HashMap::new(),
      byte_len: PACK_HEADER_LEN,
    })
  }

  pub(crate) fn insert(
    &mut self,
    hash: [u8; 32],
    bytes: &[u8],
  ) -> Result<BlockLocation, StorageError> {
    if let Some(location) = self.locations.get(&hash).cloned() {
      if self.read_staged(&location)? != bytes {
        return Err(StorageError::HashCollision);
      }
      return Ok(location);
    }
    let byte_len = u64::try_from(bytes.len())
      .map_err(|_| StorageError::InvalidManifest("block is too large"))?;
    let data_offset = self
      .byte_len
      .checked_add(BLOCK_HEADER_LEN)
      .ok_or(StorageError::InvalidManifest("pack length overflow"))?;
    let file = self.file.as_mut().expect("staging pack is open");
    file
      .seek(SeekFrom::Start(self.byte_len))
      .and_then(|_| file.write_all(&hash))
      .and_then(|_| file.write_all(&byte_len.to_le_bytes()))
      .and_then(|_| file.write_all(bytes))
      .map_err(|error| StorageError::io("write staged block", error))?;
    self.byte_len = data_offset
      .checked_add(byte_len)
      .ok_or(StorageError::InvalidManifest("pack length overflow"))?;
    let location = BlockLocation {
      hash,
      pack: self.name.clone(),
      offset: data_offset,
      byte_len,
    };
    self.locations.insert(hash, location.clone());
    Ok(location)
  }

  pub(crate) fn finish(mut self) -> Result<Option<PackRecord>, StorageError> {
    if self.locations.is_empty() {
      self.file.take();
      fs::remove_file(&self.temporary)
        .map_err(|error| StorageError::io("remove empty staging pack", error))?;
      return Ok(None);
    }
    let count = u32::try_from(self.locations.len())
      .map_err(|_| StorageError::InvalidManifest("too many blocks in pack"))?;
    let mut file = self.file.take().expect("staging pack is open");
    file
      .seek(SeekFrom::Start(20))
      .and_then(|_| file.write_all(&count.to_le_bytes()))
      .and_then(|_| file.sync_all())
      .map_err(|error| StorageError::io("flush staging pack", error))?;
    drop(file);
    let checksum = digest_file(&self.temporary)?;
    fs::rename(&self.temporary, &self.final_path)
      .map_err(|error| StorageError::io("publish pack", error))?;
    Ok(Some(PackRecord {
      name: self.name.clone(),
      generation: self.generation,
      byte_len: self.byte_len,
      checksum,
    }))
  }

  fn read_staged(&mut self, block: &BlockLocation) -> Result<Vec<u8>, StorageError> {
    let length = usize::try_from(block.byte_len)
      .map_err(|_| StorageError::InvalidManifest("block length exceeds address space"))?;
    let file = self.file.as_mut().expect("staging pack is open");
    file
      .seek(SeekFrom::Start(block.offset))
      .map_err(|error| StorageError::io("seek staged block", error))?;
    let mut bytes = vec![0; length];
    file
      .read_exact(&mut bytes)
      .map_err(|error| StorageError::io("read staged block", error))?;
    Ok(bytes)
  }
}

impl Drop for StagingPack {
  fn drop(&mut self) {
    self.file.take();
    let _ = fs::remove_file(&self.temporary);
  }
}

pub(crate) fn validate_pack_metadata(
  path: &Path,
  expected: &PackRecord,
) -> Result<(), StorageError> {
  let metadata = fs::metadata(path).map_err(|error| StorageError::io("stat pack", error))?;
  if metadata.len() != expected.byte_len {
    return Err(StorageError::PackCorrupt(expected.name.clone()));
  }
  validate_pack_header(path, expected.generation)
}

pub(crate) fn verify_pack(path: &Path, expected: &PackRecord) -> Result<(), StorageError> {
  validate_pack_metadata(path, expected)?;
  let mut file = File::open(path).map_err(|error| StorageError::io("open pack", error))?;
  let mut digest = Digest::new();
  let mut buffer = [0; 64 * 1024];
  loop {
    let read = file
      .read(&mut buffer)
      .map_err(|error| StorageError::io("read pack", error))?;
    if read == 0 {
      break;
    }
    digest.update(&buffer[..read]);
  }
  if digest.finish() != expected.checksum {
    return Err(StorageError::PackCorrupt(expected.name.clone()));
  }
  Ok(())
}

pub(crate) fn read_block(path: &Path, block: &BlockLocation) -> Result<Vec<u8>, StorageError> {
  let length = usize::try_from(block.byte_len)
    .map_err(|_| StorageError::InvalidManifest("block length exceeds address space"))?;
  let mut file = File::open(path).map_err(|error| StorageError::io("open pack", error))?;
  validate_block_header(&mut file, block)?;
  file
    .seek(SeekFrom::Start(block.offset))
    .map_err(|error| StorageError::io("seek pack", error))?;
  let mut bytes = vec![0; length];
  file
    .read_exact(&mut bytes)
    .map_err(|error| StorageError::io("read block", error))?;
  if checksum::digest(&bytes) != block.hash {
    return Err(StorageError::BlockCorrupt);
  }
  Ok(bytes)
}

fn validate_block_header(file: &mut File, block: &BlockLocation) -> Result<(), StorageError> {
  let header_offset =
    block
      .offset
      .checked_sub(BLOCK_HEADER_LEN)
      .ok_or(StorageError::InvalidManifest(
        "block offset precedes its header",
      ))?;
  file
    .seek(SeekFrom::Start(header_offset))
    .map_err(|error| StorageError::io("seek block header", error))?;
  let mut header = [0; BLOCK_HEADER_LEN as usize];
  file
    .read_exact(&mut header)
    .map_err(|error| StorageError::io("read block header", error))?;
  let hash: [u8; 32] = header[..32].try_into().expect("fixed range");
  let byte_len = u64::from_le_bytes(header[32..].try_into().expect("fixed range"));
  if hash != block.hash || byte_len != block.byte_len {
    return Err(StorageError::InvalidManifest(
      "block address does not match pack record",
    ));
  }
  Ok(())
}

fn validate_pack_header(path: &Path, generation: u64) -> Result<(), StorageError> {
  let mut file = File::open(path).map_err(|error| StorageError::io("open pack", error))?;
  let mut header = [0; PACK_HEADER_LEN as usize];
  file
    .read_exact(&mut header)
    .map_err(|error| StorageError::io("read pack header", error))?;
  if &header[..8] != PACK_MAGIC
    || u16::from_le_bytes(header[8..10].try_into().expect("fixed range")) != PACK_VERSION
    || u16::from_le_bytes(header[10..12].try_into().expect("fixed range")) != 0
    || u64::from_le_bytes(header[12..20].try_into().expect("fixed range")) != generation
  {
    return Err(StorageError::PackCorrupt(
      path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown")
        .to_owned(),
    ));
  }
  Ok(())
}

fn digest_file(path: &Path) -> Result<[u8; 32], StorageError> {
  let mut file = File::open(path).map_err(|error| StorageError::io("open staged pack", error))?;
  let mut digest = Digest::new();
  let mut buffer = [0; 64 * 1024];
  loop {
    let read = file
      .read(&mut buffer)
      .map_err(|error| StorageError::io("read staged pack", error))?;
    if read == 0 {
      return Ok(digest.finish());
    }
    digest.update(&buffer[..read]);
  }
}
