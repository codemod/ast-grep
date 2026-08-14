//! Deliberately simple baseline policy for public-repository fan-out.

/// Returns the stable repository order used before a global routing index exists.
///
/// This baseline considers every repository and keeps manifest order. Later
/// experiments can replace this policy without changing the measurement harness.
pub fn repository_order(repository_count: usize) -> Vec<usize> {
  (0..repository_count).collect()
}
