use super::{DocumentFormatError, Reader};

pub(crate) const MAGIC: [u8; 8] = *b"SGCSTIDX";
pub(crate) const VERSION: u16 = 2;
pub(crate) const HEADER_LEN: usize = 232;
pub(crate) const FORMAT_FINGERPRINT: [u8; 32] = [
  0xb2, 0xf4, 0x37, 0xa1, 0x89, 0x42, 0x67, 0xc0, 0x15, 0x36, 0x9e, 0x74, 0x04, 0xe8, 0xd0, 0x51,
  0xc9, 0x24, 0x2c, 0xad, 0x3a, 0x84, 0xf6, 0x1b, 0x90, 0x77, 0x12, 0xdf, 0x64, 0x2e, 0xa8, 0x09,
];

#[derive(Clone, Debug)]
pub(crate) struct Header {
  pub(crate) language_len: u32,
  pub(crate) source_len: u64,
  pub(crate) node_count: u32,
  pub(crate) kind_count: u32,
  pub(crate) field_count: u32,
  pub(crate) document_ordinal: u32,
  pub(crate) grammar_fingerprint: [u8; 32],
  pub(crate) injection_fingerprint: [u8; 32],
  pub(crate) parser_options_fingerprint: [u8; 32],
  pub(crate) source_hash: [u8; 32],
  pub(crate) payload_checksum: [u8; 32],
}

impl Header {
  pub(crate) fn write(&self, output: &mut Vec<u8>) {
    output.extend_from_slice(&MAGIC);
    output.extend_from_slice(&VERSION.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&FORMAT_FINGERPRINT);
    output.extend_from_slice(&self.language_len.to_le_bytes());
    output.extend_from_slice(&self.source_len.to_le_bytes());
    output.extend_from_slice(&self.node_count.to_le_bytes());
    output.extend_from_slice(&self.kind_count.to_le_bytes());
    output.extend_from_slice(&self.field_count.to_le_bytes());
    output.extend_from_slice(&self.document_ordinal.to_le_bytes());
    output.extend_from_slice(&self.grammar_fingerprint);
    output.extend_from_slice(&self.injection_fingerprint);
    output.extend_from_slice(&self.parser_options_fingerprint);
    output.extend_from_slice(&self.source_hash);
    output.extend_from_slice(&self.payload_checksum);
    debug_assert_eq!(output.len(), HEADER_LEN);
  }

  pub(crate) fn read(bytes: &[u8]) -> Result<Self, DocumentFormatError> {
    if bytes.len() < HEADER_LEN {
      return Err(DocumentFormatError::Truncated);
    }
    let mut reader = Reader::new(bytes);
    if reader.array::<8>()? != MAGIC {
      return Err(DocumentFormatError::BadMagic);
    }
    let version = reader.u16()?;
    if version != VERSION {
      return Err(DocumentFormatError::UnsupportedVersion(version));
    }
    if reader.u16()? != 0 {
      return Err(DocumentFormatError::InvalidData("nonzero header flags"));
    }
    if reader.array::<32>()? != FORMAT_FINGERPRINT {
      return Err(DocumentFormatError::FormatFingerprintMismatch);
    }
    let header = Self {
      language_len: reader.u32()?,
      source_len: reader.u64()?,
      node_count: reader.u32()?,
      kind_count: reader.u32()?,
      field_count: reader.u32()?,
      document_ordinal: reader.u32()?,
      grammar_fingerprint: reader.array()?,
      injection_fingerprint: reader.array()?,
      parser_options_fingerprint: reader.array()?,
      source_hash: reader.array()?,
      payload_checksum: reader.array()?,
    };
    debug_assert_eq!(reader.offset, HEADER_LEN);
    Ok(header)
  }
}
