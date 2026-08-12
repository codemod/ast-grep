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
    let ranks = (0..universe.len() as u32).collect();
    Self::from_ranks(universe, ranks)
  }

  pub(crate) fn empty(universe: Arc<[T]>) -> Self {
    Self::from_ranks(universe, Vec::new())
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
      Repr::Dense(bits) => bits
        .iter()
        .enumerate()
        .flat_map(|(word_index, &word)| {
          (0..64).filter_map(move |bit| {
            let rank = word_index * 64 + bit;
            (rank < self.universe.len() && word & (1 << bit) != 0).then_some(rank as u32)
          })
        })
        .collect(),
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
    self.same_universe(other).then(|| {
      let values = self.ranks().into_iter().chain(other.ranks());
      let ranks = values.collect::<BTreeSet<_>>().into_iter().collect();
      Self::from_ranks(Arc::clone(&self.universe), ranks)
    })
  }

  pub(crate) fn intersection(&self, other: &Self) -> Option<Self> {
    self.same_universe(other).then(|| {
      let left: BTreeSet<_> = self.ranks().into_iter().collect();
      let right: BTreeSet<_> = other.ranks().into_iter().collect();
      let ranks = left.intersection(&right).copied().collect();
      Self::from_ranks(Arc::clone(&self.universe), ranks)
    })
  }

  pub(crate) fn universe(&self) -> &Arc<[T]> {
    &self.universe
  }

  fn same_universe(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.universe, &other.universe) || self.universe == other.universe
  }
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
    }
  };
}

posting!(FilePosting, FileOrdinal);
posting!(DocumentPosting, DocumentCoordinate);
posting!(NodePosting, NodeCoordinate);
