use super::manifest::{BlockLocation, PackRecord};
use super::snapshot::StorageError;
use crate::format::checksum::{self, Digest};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const PACK_MAGIC: &[u8; 8] = b"SGCSTPAK";
const PACK_VERSION: u16 = 1;
const PACK_HEADER_LEN: u64 = 24;
const BLOCK_HEADER_LEN: u64 = 40;

pub(crate) struct PendingBlock {
  pub(crate) hash: [u8; 32],
  pub(crate) bytes: Vec<u8>,
}

pub(crate) fn write_pack(
  temporary: &Path,
  final_path: &Path,
  name: String,
  generation: u64,
  blocks: &[PendingBlock],
) -> Result<(PackRecord, HashMap<[u8; 32], BlockLocation>), StorageError> {
  let mut file = File::create(temporary).map_err(|error| StorageError::io("create pack", error))?;
  let mut digest = Digest::new();
  write_hashed(&mut file, &mut digest, PACK_MAGIC)?;
  write_hashed(&mut file, &mut digest, &PACK_VERSION.to_le_bytes())?;
  write_hashed(&mut file, &mut digest, &0u16.to_le_bytes())?;
  write_hashed(&mut file, &mut digest, &generation.to_le_bytes())?;
  let count = u32::try_from(blocks.len())
    .map_err(|_| StorageError::InvalidManifest("too many blocks in pack"))?;
  write_hashed(&mut file, &mut digest, &count.to_le_bytes())?;

  let mut locations = HashMap::with_capacity(blocks.len());
  let mut offset = PACK_HEADER_LEN;
  for block in blocks {
    let byte_len = u64::try_from(block.bytes.len())
      .map_err(|_| StorageError::InvalidManifest("block is too large"))?;
    write_hashed(&mut file, &mut digest, &block.hash)?;
    write_hashed(&mut file, &mut digest, &byte_len.to_le_bytes())?;
    let data_offset = offset + BLOCK_HEADER_LEN;
    write_hashed(&mut file, &mut digest, &block.bytes)?;
    locations.insert(
      block.hash,
      BlockLocation {
        hash: block.hash,
        pack: name.clone(),
        offset: data_offset,
        byte_len,
      },
    );
    offset = data_offset
      .checked_add(byte_len)
      .ok_or(StorageError::InvalidManifest("pack length overflow"))?;
  }
  file
    .sync_all()
    .map_err(|error| StorageError::io("flush pack", error))?;
  drop(file);
  fs::rename(temporary, final_path).map_err(|error| StorageError::io("publish pack", error))?;

  Ok((
    PackRecord {
      name,
      generation,
      byte_len: offset,
      checksum: digest.finish(),
    },
    locations,
  ))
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
  validate_block_location(path, block)?;
  let length = usize::try_from(block.byte_len)
    .map_err(|_| StorageError::InvalidManifest("block length exceeds address space"))?;
  let mut file = File::open(path).map_err(|error| StorageError::io("open pack", error))?;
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

pub(crate) fn validate_block_location(
  path: &Path,
  block: &BlockLocation,
) -> Result<(), StorageError> {
  let header_offset =
    block
      .offset
      .checked_sub(BLOCK_HEADER_LEN)
      .ok_or(StorageError::InvalidManifest(
        "block offset precedes its header",
      ))?;
  let mut file = File::open(path).map_err(|error| StorageError::io("open pack", error))?;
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

fn write_hashed(file: &mut File, digest: &mut Digest, bytes: &[u8]) -> Result<(), StorageError> {
  file
    .write_all(bytes)
    .map_err(|error| StorageError::io("write pack", error))?;
  digest.update(bytes);
  Ok(())
}
