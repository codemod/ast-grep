use super::DocumentFormatError;

pub(crate) const MAGIC: [u8; 8] = *b"SGCSTIDX";
pub(crate) const VERSION: u16 = 1;
pub(crate) const HEADER_LEN: usize = 236;
pub(crate) const FORMAT_FINGERPRINT: [u8; 32] = [
  0xf4, 0x1c, 0x4d, 0x51, 0x72, 0x07, 0x4e, 0x39, 0x88, 0xa6, 0xd0, 0xce, 0x77, 0x68, 0xaa, 0x13,
  0x9d, 0x52, 0xee, 0xa9, 0x05, 0xbd, 0x2f, 0x68, 0xda, 0xc4, 0xe3, 0xfb, 0x8c, 0x54, 0x91, 0x01,
];

#[derive(Clone, Debug)]
pub(crate) struct Header {
  pub(crate) language_len: u32,
  pub(crate) source_len: u64,
  pub(crate) node_count: u32,
  pub(crate) kind_count: u32,
  pub(crate) field_count: u32,
  pub(crate) newline_count: u32,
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
    output.extend_from_slice(&self.newline_count.to_le_bytes());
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
    let mut reader = HeaderReader::new(bytes);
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
      newline_count: reader.u32()?,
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

struct HeaderReader<'a> {
  bytes: &'a [u8],
  offset: usize,
}

impl<'a> HeaderReader<'a> {
  const fn new(bytes: &'a [u8]) -> Self {
    Self { bytes, offset: 0 }
  }

  fn array<const N: usize>(&mut self) -> Result<[u8; N], DocumentFormatError> {
    let end = self
      .offset
      .checked_add(N)
      .ok_or(DocumentFormatError::Truncated)?;
    let value = self
      .bytes
      .get(self.offset..end)
      .ok_or(DocumentFormatError::Truncated)?
      .try_into()
      .expect("slice length was checked");
    self.offset = end;
    Ok(value)
  }

  fn u16(&mut self) -> Result<u16, DocumentFormatError> {
    Ok(u16::from_le_bytes(self.array()?))
  }

  fn u32(&mut self) -> Result<u32, DocumentFormatError> {
    Ok(u32::from_le_bytes(self.array()?))
  }

  fn u64(&mut self) -> Result<u64, DocumentFormatError> {
    Ok(u64::from_le_bytes(self.array()?))
  }
}
