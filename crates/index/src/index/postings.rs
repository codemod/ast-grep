use crate::{DocumentOrdinal, FileOrdinal, NodeOrdinal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;

const DENSE_DIVISOR: usize = 8;

/// Coordinates of one persistent document within a snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct DocumentCoordinate {
  file: FileOrdinal,
  document: DocumentOrdinal,
}

impl DocumentCoordinate {
  /// Creates document coordinates.
  pub const fn new(file: FileOrdinal, document: DocumentOrdinal) -> Self {
    Self { file, document }
  }

  /// Returns the file ordinal.
  pub const fn file(self) -> FileOrdinal {
    self.file
  }

  /// Returns the file-local document ordinal.
  pub const fn document(self) -> DocumentOrdinal {
    self.document
  }
}

/// Coordinates of one preorder node within a snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct NodeCoordinate {
  file: FileOrdinal,
  document: DocumentOrdinal,
  node: NodeOrdinal,
}

impl NodeCoordinate {
  /// Creates node coordinates.
  pub const fn new(file: FileOrdinal, document: DocumentOrdinal, node: NodeOrdinal) -> Self {
    Self {
      file,
      document,
      node,
    }
  }

  /// Returns the file ordinal.
  pub const fn file(self) -> FileOrdinal {
    self.file
  }

  /// Returns the file-local document ordinal.
  pub const fn document(self) -> DocumentOrdinal {
    self.document
  }

  /// Returns the document-local preorder ordinal.
  pub const fn node(self) -> NodeOrdinal {
    self.node
  }
}

/// Storage selected for one immutable posting set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PostingRepresentation {
  /// Sorted ranks, efficient for selective postings.
  Sparse,
  /// A bit per value in the declared universe.
  Dense,
}

#[derive(Clone, Debug)]
enum Repr {
  Sparse(Vec<u32>),
  Dense(Vec<u64>),
}

enum RankIter<'a> {
  Sparse(std::slice::Iter<'a, u32>),
  Dense {
    bits: &'a [u64],
    word_index: usize,
    word: u64,
  },
}

pub(crate) struct PostingIter<'a, T> {
  universe: &'a [T],
  ranks: RankIter<'a>,
  remaining: usize,
}

impl<'a, T: Copy> Iterator for PostingIter<'a, T> {
  type Item = T;

  fn next(&mut self) -> Option<Self::Item> {
    let rank = match &mut self.ranks {
      RankIter::Sparse(ranks) => *ranks.next()?,
      RankIter::Dense {
        bits,
        word_index,
        word,
      } => loop {
        if *word != 0 {
          let bit = word.trailing_zeros() as usize;
          *word &= *word - 1;
          break (*word_index * 64 + bit) as u32;
        }
        *word_index += 1;
        *word = *bits.get(*word_index)?;
      },
    };
    self.remaining -= 1;
    Some(self.universe[rank as usize])
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    (self.remaining, Some(self.remaining))
  }
}

impl<T: Copy> ExactSizeIterator for PostingIter<'_, T> {
  fn len(&self) -> usize {
    self.remaining
  }
}

#[derive(Clone, Debug)]
pub(crate) struct PostingSet<T> {
  universe: Arc<[T]>,
  repr: Repr,
  len: usize,
}

impl<T: Copy + Ord> PostingSet<T> {
  pub(crate) fn new(universe: Arc<[T]>, values: impl IntoIterator<Item = T>) -> Self {
    let ranks = values
      .into_iter()
      .filter_map(|value| universe.binary_search(&value).ok())
      .map(|rank| rank as u32)
      .collect::<BTreeSet<_>>()
      .into_iter()
      .collect();
    Self::from_ranks(universe, ranks)
  }

  pub(crate) fn all(universe: Arc<[T]>) -> Self {
    let len = universe.len();
    let mut bits = vec![u64::MAX; len.div_ceil(64)];
    if let Some(last) = bits.last_mut()
      && !len.is_multiple_of(64)
    {
      *last = (1u64 << (len % 64)) - 1;
    }
    Self {
      universe,
      repr: Repr::Dense(bits),
      len,
    }
  }

  pub(crate) fn empty(universe: Arc<[T]>) -> Self {
    Self::from_ranks(universe, Vec::new())
  }

  pub(crate) fn from_sorted_ranks(universe: Arc<[T]>, ranks: Vec<u32>) -> Option<Self> {
    let valid = ranks.iter().enumerate().all(|(index, &rank)| {
      (rank as usize) < universe.len()
        && index
          .checked_sub(1)
          .is_none_or(|previous| ranks[previous] < rank)
    });
    valid.then(|| Self::from_ranks(universe, ranks))
  }

  fn from_ranks(universe: Arc<[T]>, ranks: Vec<u32>) -> Self {
    let len = ranks.len();
    let dense = !universe.is_empty() && len.saturating_mul(DENSE_DIVISOR) >= universe.len();
    let repr = if dense {
      let mut bits = vec![0; universe.len().div_ceil(64)];
      for rank in ranks {
        bits[rank as usize / 64] |= 1 << (rank % 64);
      }
      Repr::Dense(bits)
    } else {
      Repr::Sparse(ranks)
    };
    Self {
      universe,
      repr,
      len,
    }
  }

  fn from_dense(universe: Arc<[T]>, bits: Vec<u64>) -> Self {
    let len: usize = bits.iter().map(|word| word.count_ones() as usize).sum();
    if len.saturating_mul(DENSE_DIVISOR) < universe.len() {
      let ranks = dense_ranks(&bits, universe.len()).collect();
      Self::from_ranks(universe, ranks)
    } else {
      Self {
        universe,
        repr: Repr::Dense(bits),
        len,
      }
    }
  }

  pub(crate) fn representation(&self) -> PostingRepresentation {
    match self.repr {
      Repr::Sparse(_) => PostingRepresentation::Sparse,
      Repr::Dense(_) => PostingRepresentation::Dense,
    }
  }

  pub(crate) const fn len(&self) -> usize {
    self.len
  }

  pub(crate) const fn is_empty(&self) -> bool {
    self.len == 0
  }

  pub(crate) fn ranks(&self) -> Vec<u32> {
    match &self.repr {
      Repr::Sparse(ranks) => ranks.clone(),
      Repr::Dense(bits) => dense_ranks(bits, self.universe.len()).collect(),
    }
  }

  pub(crate) fn iter(&self) -> PostingIter<'_, T> {
    let ranks = match &self.repr {
      Repr::Sparse(ranks) => RankIter::Sparse(ranks.iter()),
      Repr::Dense(bits) => RankIter::Dense {
        bits,
        word_index: 0,
        word: bits.first().copied().unwrap_or(0),
      },
    };
    PostingIter {
      universe: &self.universe,
      ranks,
      remaining: self.len,
    }
  }

  pub(crate) fn union(&self, other: &Self) -> Option<Self> {
    self
      .same_universe(other)
      .then(|| match (&self.repr, &other.repr) {
        (Repr::Sparse(left), Repr::Sparse(right)) => Self::from_ranks(
          Arc::clone(&self.universe),
          merge_sparse(left, right, MergeOperation::Union),
        ),
        (Repr::Dense(left), Repr::Dense(right)) => Self::from_dense(
          Arc::clone(&self.universe),
          left
            .iter()
            .zip(right)
            .map(|(left, right)| left | right)
            .collect(),
        ),
        (Repr::Sparse(sparse), Repr::Dense(dense)) | (Repr::Dense(dense), Repr::Sparse(sparse)) => {
          let mut bits = dense.clone();
          for &rank in sparse {
            bits[rank as usize / 64] |= 1 << (rank % 64);
          }
          Self::from_dense(Arc::clone(&self.universe), bits)
        }
      })
  }

  pub(crate) fn intersection(&self, other: &Self) -> Option<Self> {
    self
      .same_universe(other)
      .then(|| match (&self.repr, &other.repr) {
        (Repr::Sparse(left), Repr::Sparse(right)) => Self::from_ranks(
          Arc::clone(&self.universe),
          merge_sparse(left, right, MergeOperation::Intersection),
        ),
        (Repr::Dense(left), Repr::Dense(right)) => Self::from_dense(
          Arc::clone(&self.universe),
          left
            .iter()
            .zip(right)
            .map(|(left, right)| left & right)
            .collect(),
        ),
        (Repr::Sparse(sparse), Repr::Dense(dense)) | (Repr::Dense(dense), Repr::Sparse(sparse)) => {
          Self::from_ranks(
            Arc::clone(&self.universe),
            sparse
              .iter()
              .copied()
              .filter(|rank| dense[*rank as usize / 64] & (1 << (*rank % 64)) != 0)
              .collect(),
          )
        }
      })
  }

  pub(crate) fn difference(&self, other: &Self) -> Option<Self> {
    self
      .same_universe(other)
      .then(|| match (&self.repr, &other.repr) {
        (Repr::Sparse(left), Repr::Sparse(right)) => {
          Self::from_ranks(Arc::clone(&self.universe), difference_sparse(left, right))
        }
        (Repr::Dense(left), Repr::Dense(right)) => Self::from_dense(
          Arc::clone(&self.universe),
          left
            .iter()
            .zip(right)
            .map(|(left, right)| left & !right)
            .collect(),
        ),
        (Repr::Dense(dense), Repr::Sparse(sparse)) => {
          let mut bits = dense.clone();
          for &rank in sparse {
            bits[rank as usize / 64] &= !(1 << (rank % 64));
          }
          Self::from_dense(Arc::clone(&self.universe), bits)
        }
        (Repr::Sparse(sparse), Repr::Dense(dense)) => Self::from_ranks(
          Arc::clone(&self.universe),
          sparse
            .iter()
            .copied()
            .filter(|rank| dense[*rank as usize / 64] & (1 << (*rank % 64)) == 0)
            .collect(),
        ),
      })
  }

  pub(crate) fn universe(&self) -> &Arc<[T]> {
    &self.universe
  }

  fn same_universe(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.universe, &other.universe) || self.universe == other.universe
  }
}

#[derive(Clone, Copy)]
enum MergeOperation {
  Union,
  Intersection,
}

fn merge_sparse(left: &[u32], right: &[u32], operation: MergeOperation) -> Vec<u32> {
  let mut merged = Vec::with_capacity(match operation {
    MergeOperation::Union => left.len().saturating_add(right.len()),
    MergeOperation::Intersection => left.len().min(right.len()),
  });
  let (mut left_index, mut right_index) = (0, 0);
  while left_index < left.len() && right_index < right.len() {
    match left[left_index].cmp(&right[right_index]) {
      std::cmp::Ordering::Less => {
        if matches!(operation, MergeOperation::Union) {
          merged.push(left[left_index]);
        }
        left_index += 1;
      }
      std::cmp::Ordering::Greater => {
        if matches!(operation, MergeOperation::Union) {
          merged.push(right[right_index]);
        }
        right_index += 1;
      }
      std::cmp::Ordering::Equal => {
        merged.push(left[left_index]);
        left_index += 1;
        right_index += 1;
      }
    }
  }
  if matches!(operation, MergeOperation::Union) {
    merged.extend_from_slice(&left[left_index..]);
    merged.extend_from_slice(&right[right_index..]);
  }
  merged
}

fn difference_sparse(left: &[u32], right: &[u32]) -> Vec<u32> {
  let mut output = Vec::with_capacity(left.len());
  let (mut left_index, mut right_index) = (0, 0);
  while left_index < left.len() && right_index < right.len() {
    match left[left_index].cmp(&right[right_index]) {
      std::cmp::Ordering::Less => {
        output.push(left[left_index]);
        left_index += 1;
      }
      std::cmp::Ordering::Greater => right_index += 1,
      std::cmp::Ordering::Equal => {
        left_index += 1;
        right_index += 1;
      }
    }
  }
  output.extend_from_slice(&left[left_index..]);
  output
}

fn dense_ranks(bits: &[u64], universe_len: usize) -> impl Iterator<Item = u32> + '_ {
  bits
    .iter()
    .enumerate()
    .flat_map(move |(word_index, &word)| {
      (0..64).filter_map(move |bit| {
        let rank = word_index * 64 + bit;
        (rank < universe_len && word & (1 << bit) != 0).then_some(rank as u32)
      })
    })
}

macro_rules! posting {
  ($name:ident, $item:ty) => {
    #[doc = concat!("An adaptive, domain-typed posting set over `", stringify!($item), "` values.")]
    #[derive(Clone, Debug)]
    pub struct $name(pub(crate) PostingSet<$item>);

    impl $name {
      /// Returns the selected representation.
      pub fn representation(&self) -> PostingRepresentation {
        self.0.representation()
      }

      /// Returns the number of coordinates in this posting.
      pub const fn len(&self) -> usize {
        self.0.len()
      }

      /// Returns whether this posting is empty.
      pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
      }

      /// Iterates coordinates in ascending domain order.
      pub fn iter(&self) -> impl ExactSizeIterator<Item = $item> + '_ {
        self.0.iter()
      }

      /// Computes a monotone union in the same declared domain.
      pub fn union(&self, other: &Self) -> Result<Self, super::ProjectionError> {
        self
          .0
          .union(&other.0)
          .map(Self)
          .ok_or(super::ProjectionError::DomainMismatch)
      }

      /// Computes a monotone intersection in the same declared domain.
      pub fn intersection(&self, other: &Self) -> Result<Self, super::ProjectionError> {
        self
          .0
          .intersection(&other.0)
          .map(Self)
          .ok_or(super::ProjectionError::DomainMismatch)
      }

      /// Removes coordinates in `other` from this posting in the same domain.
      pub fn difference(&self, other: &Self) -> Result<Self, super::ProjectionError> {
        self
          .0
          .difference(&other.0)
          .map(Self)
          .ok_or(super::ProjectionError::DomainMismatch)
      }
    }
  };
}

posting!(FilePosting, FileOrdinal);
posting!(DocumentPosting, DocumentCoordinate);
posting!(NodePosting, NodeCoordinate);

impl NodePosting {
  pub(crate) fn ranks(&self) -> Vec<u32> {
    self.0.ranks()
  }
}
