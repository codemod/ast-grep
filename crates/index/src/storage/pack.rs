use super::manifest::{BlockLocation, PackRecord};
use super::snapshot::StorageError;
use crate::format::checksum::{self, Digest};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const PACK_MAGIC: &[u8; 8] = b"SGCSTPAK";
const PACK_VERSION: u16 = 2;
const PACK_HEADER_LEN: u64 = 24;
const BLOCK_HEADER_LEN: u64 = 56;
pub(crate) const BLOCK_CODEC_RAW: u8 = 0;
pub(crate) const BLOCK_CODEC_LZ4: u8 = 1;

pub(crate) struct PreparedBlock {
  hash: [u8; 32],
  stored: Vec<u8>,
  decoded_len: u64,
  codec: u8,
}

impl PreparedBlock {
  pub(crate) fn new(bytes: &[u8]) -> Result<Self, StorageError> {
    let compressed = lz4_flex::compress_prepend_size(bytes);
    let (stored, codec) = if compressed.len() < bytes.len() {
      (compressed, BLOCK_CODEC_LZ4)
    } else {
      (bytes.to_vec(), BLOCK_CODEC_RAW)
    };
    Ok(Self {
      hash: checksum::digest(bytes),
      stored,
      decoded_len: u64::try_from(bytes.len())
        .map_err(|_| StorageError::InvalidManifest("block is too large"))?,
      codec,
    })
  }

  pub(crate) const fn hash(&self) -> [u8; 32] {
    self.hash
  }

  pub(crate) const fn decoded_len(&self) -> u64 {
    self.decoded_len
  }

  pub(crate) fn decode(&self) -> Result<Vec<u8>, StorageError> {
    decode_block(
      &BlockLocation {
        hash: self.hash,
        pack: String::new(),
        offset: 0,
        byte_len: self.stored.len() as u64,
        decoded_len: self.decoded_len,
        codec: self.codec,
      },
      self.stored.clone(),
    )
  }
}

pub(crate) const fn is_supported_codec(codec: u8) -> bool {
  matches!(codec, BLOCK_CODEC_RAW | BLOCK_CODEC_LZ4)
}

pub(crate) struct StagingPack {
  temporary: PathBuf,
  final_path: PathBuf,
  name: String,
  generation: u64,
  file: Option<BufWriter<File>>,
  locations: HashMap<[u8; 32], BlockLocation>,
  byte_len: u64,
  digest: Digest,
}

impl StagingPack {
  pub(crate) fn create(
    temporary: PathBuf,
    final_path: PathBuf,
    name: String,
    generation: u64,
  ) -> Result<Self, StorageError> {
    let file = File::create_new(&temporary)
      .map_err(|error| StorageError::io("create staging pack", error))?;
    let mut file = BufWriter::with_capacity(4 << 20, file);
    let mut header = Vec::with_capacity(PACK_HEADER_LEN as usize);
    header.extend_from_slice(PACK_MAGIC);
    header.extend_from_slice(&PACK_VERSION.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&generation.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    file
      .write_all(&header)
      .map_err(|error| StorageError::io("write pack header", error))?;
    let mut digest = Digest::new();
    digest.update(&header);
    Ok(Self {
      temporary,
      final_path,
      name,
      generation,
      file: Some(file),
      locations: HashMap::new(),
      byte_len: PACK_HEADER_LEN,
      digest,
    })
  }

  pub(crate) fn insert(
    &mut self,
    hash: [u8; 32],
    bytes: &[u8],
  ) -> Result<BlockLocation, StorageError> {
    let prepared = PreparedBlock::new(bytes)?;
    if prepared.hash != hash {
      return Err(StorageError::InvalidManifest(
        "prepared block hash differs from caller hash",
      ));
    }
    self.insert_prepared(&prepared)
  }

  pub(crate) fn insert_prepared(
    &mut self,
    prepared: &PreparedBlock,
  ) -> Result<BlockLocation, StorageError> {
    let hash = prepared.hash;
    if let Some(location) = self.locations.get(&hash).cloned() {
      let decoded = decode_block(
        &BlockLocation {
          hash,
          pack: String::new(),
          offset: 0,
          byte_len: prepared.stored.len() as u64,
          decoded_len: prepared.decoded_len,
          codec: prepared.codec,
        },
        prepared.stored.clone(),
      )?;
      if self.read_staged(&location)? != decoded {
        return Err(StorageError::HashCollision);
      }
      return Ok(location);
    }
    let byte_len = u64::try_from(prepared.stored.len())
      .map_err(|_| StorageError::InvalidManifest("block is too large"))?;
    let decoded_len = prepared.decoded_len;
    let codec = prepared.codec;
    let data_offset = self
      .byte_len
      .checked_add(BLOCK_HEADER_LEN)
      .ok_or(StorageError::InvalidManifest("pack length overflow"))?;
    let file = self.file.as_mut().expect("staging pack is open");
    self.digest.update(&hash);
    self.digest.update(&byte_len.to_le_bytes());
    self.digest.update(&decoded_len.to_le_bytes());
    self.digest.update(&[codec]);
    self.digest.update(&[0; 7]);
    self.digest.update(&prepared.stored);
    file
      .write_all(&hash)
      .and_then(|_| file.write_all(&byte_len.to_le_bytes()))
      .and_then(|_| file.write_all(&decoded_len.to_le_bytes()))
      .and_then(|_| file.write_all(&[codec]))
      .and_then(|_| file.write_all(&[0; 7]))
      .and_then(|_| file.write_all(&prepared.stored))
      .map_err(|error| StorageError::io("write staged block", error))?;
    self.byte_len = data_offset
      .checked_add(byte_len)
      .ok_or(StorageError::InvalidManifest("pack length overflow"))?;
    let location = BlockLocation {
      hash,
      pack: self.name.clone(),
      offset: data_offset,
      byte_len,
      decoded_len,
      codec,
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
    let mut file = self.file.take().expect("staging pack is open");
    file
      .flush()
      .map_err(|error| StorageError::io("flush staging pack", error))?;
    let file = file
      .into_inner()
      .map_err(|error| StorageError::io("flush staging pack", error.into_error()))?;
    file
      .sync_all()
      .map_err(|error| StorageError::io("flush staging pack", error))?;
    drop(file);
    let checksum = self.digest.finish();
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
      .flush()
      .map_err(|error| StorageError::io("flush staged block", error))?;
    let file = file.get_mut();
    file
      .seek(SeekFrom::Start(block.offset))
      .map_err(|error| StorageError::io("seek staged block", error))?;
    let mut bytes = vec![0; length];
    file
      .read_exact(&mut bytes)
      .map_err(|error| StorageError::io("read staged block", error))?;
    file
      .seek(SeekFrom::Start(self.byte_len))
      .map_err(|error| StorageError::io("restore staged pack cursor", error))?;
    decode_block(block, bytes)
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
  read_blocks(path, &[block]).map(|mut blocks| blocks.pop().unwrap())
}

pub(crate) fn read_blocks(
  path: &Path,
  blocks: &[&BlockLocation],
) -> Result<Vec<Vec<u8>>, StorageError> {
  let mut file = File::open(path).map_err(|error| StorageError::io("open pack", error))?;
  read_blocks_from(&mut file, blocks)
}

pub(crate) fn read_blocks_from(
  file: &mut File,
  blocks: &[&BlockLocation],
) -> Result<Vec<Vec<u8>>, StorageError> {
  let mut output = Vec::with_capacity(blocks.len());
  for block in blocks {
    let length = usize::try_from(block.byte_len)
      .map_err(|_| StorageError::InvalidManifest("block length exceeds address space"))?;
    validate_block_header(file, block)?;
    file
      .seek(SeekFrom::Start(block.offset))
      .map_err(|error| StorageError::io("seek pack", error))?;
    let mut stored = vec![0; length];
    file
      .read_exact(&mut stored)
      .map_err(|error| StorageError::io("read block", error))?;
    let bytes = decode_block(block, stored)?;
    if checksum::digest(&bytes) != block.hash {
      return Err(StorageError::BlockCorrupt);
    }
    output.push(bytes);
  }
  Ok(output)
}

pub(crate) fn read_block_from(
  file: &mut File,
  block: &BlockLocation,
) -> Result<Vec<u8>, StorageError> {
  read_blocks_from(file, &[block]).map(|mut blocks| blocks.pop().unwrap())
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
  let byte_len = u64::from_le_bytes(header[32..40].try_into().expect("fixed range"));
  let decoded_len = u64::from_le_bytes(header[40..48].try_into().expect("fixed range"));
  let codec = header[48];
  if hash != block.hash
    || byte_len != block.byte_len
    || decoded_len != block.decoded_len
    || codec != block.codec
    || header[49..].iter().any(|byte| *byte != 0)
  {
    return Err(StorageError::InvalidManifest(
      "block address does not match pack record",
    ));
  }
  Ok(())
}

fn decode_block(block: &BlockLocation, stored: Vec<u8>) -> Result<Vec<u8>, StorageError> {
  let decoded = match block.codec {
    BLOCK_CODEC_RAW => stored,
    BLOCK_CODEC_LZ4 => {
      lz4_flex::decompress_size_prepended(&stored).map_err(|_| StorageError::BlockCorrupt)?
    }
    _ => return Err(StorageError::InvalidManifest("unknown block codec")),
  };
  if decoded.len() as u64 != block.decoded_len {
    return Err(StorageError::BlockCorrupt);
  }
  Ok(decoded)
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
