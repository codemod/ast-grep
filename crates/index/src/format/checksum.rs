/// A deterministic 256-bit non-cryptographic integrity digest.
///
/// This is deliberately format-local rather than a security primitive. Four
/// independently seeded FNV-1a lanes make accidental corruption visible while
/// keeping the baseline format dependency-free.
pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
  const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
  const PRIME: u64 = 0x0000_0100_0000_01b3;
  const SEEDS: [u64; 4] = [
    0,
    0x9e37_79b9_7f4a_7c15,
    0xd6e8_feb8_6659_fd93,
    0xa076_1d64_78bd_642f,
  ];
  let mut output = [0; 32];
  for (lane, seed) in SEEDS.into_iter().enumerate() {
    let mut hash = OFFSET ^ seed;
    for &byte in bytes {
      hash ^= u64::from(byte);
      hash = hash.wrapping_mul(PRIME);
      hash ^= hash >> 32;
    }
    output[lane * 8..(lane + 1) * 8].copy_from_slice(&hash.to_le_bytes());
  }
  output
}
