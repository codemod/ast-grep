//! Snapshot-bound query domain values.

mod compile;
mod ir;
mod scope;

pub use compile::compile_rule;
pub use ir::{
  CandidatePlan, CandidatePosition, CandidateRange, DocumentCandidates, FileCandidates,
  NodeCandidates, RelationTraversal,
};
pub use scope::{FileScope, FileSet};
