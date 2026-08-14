//! Snapshot-bound query domain values.

mod compile;
mod executor;
mod explain;
mod ir;
mod planner;
mod scope;

pub use compile::compile_rule;
pub use executor::SearchExecutor;
pub use explain::SearchReport;
pub use ir::{
  CandidatePlan, CandidatePosition, CandidateRange, DocumentCandidates, FileCandidates,
  NodeCandidates, PatternTerminalPath, RelationTraversal, TextJoin,
};
pub use scope::{FileScope, FileSet};
