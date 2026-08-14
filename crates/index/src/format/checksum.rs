/// A deterministic 256-bit non-cryptographic integrity digest.
///
/// This is deliberately format-local rather than a security primitive. Four
/// independently seeded FNV-1a lanes make accidental corruption visible while
/// keeping the baseline format dependency-free.
pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
  let mut digest = Digest::new();
  digest.update(bytes);
  digest.finish()
}

/// Incremental form of the format-local integrity digest.
#[derive(Clone, Copy)]
pub(crate) struct Digest {
  lanes: [u64; 4],
}

impl Digest {
  pub(crate) const fn new() -> Self {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const SEEDS: [u64; 4] = [
      0,
      0x9e37_79b9_7f4a_7c15,
      0xd6e8_feb8_6659_fd93,
      0xa076_1d64_78bd_642f,
    ];
    Self {
      lanes: [
        OFFSET ^ SEEDS[0],
        OFFSET ^ SEEDS[1],
        OFFSET ^ SEEDS[2],
        OFFSET ^ SEEDS[3],
      ],
    }
  }

  pub(crate) fn update(&mut self, bytes: &[u8]) {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for &byte in bytes {
      for hash in &mut self.lanes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(PRIME);
        *hash ^= *hash >> 32;
      }
    }
  }

  pub(crate) fn finish(self) -> [u8; 32] {
    let mut output = [0; 32];
    for (lane, hash) in self.lanes.into_iter().enumerate() {
      output[lane * 8..(lane + 1) * 8].copy_from_slice(&hash.to_le_bytes());
    }
    output
  }
}

#[cfg(test)]
mod tests {
  use super::{Digest, digest};

  #[test]
  fn incremental_digest_is_independent_of_chunk_boundaries() {
    let bytes = b"the exact same persistent bytes must have one digest";
    let expected = digest(bytes);
    for width in 1..=bytes.len() {
      let mut incremental = Digest::new();
      for chunk in bytes.chunks(width) {
        incremental.update(chunk);
      }
      assert_eq!(incremental.finish(), expected, "chunk width {width}");
    }
  }
}
