//! Database-neutral search requests, plans, limits, and cancellation.

use crate::{FileScope, IndexError, LanguageKey, Snapshot, SnapshotId};
use serde::{Deserialize, Serialize};
use std::sync::{
  Arc,
  atomic::{AtomicBool, Ordering},
};

/// Cooperative cancellation shared by a caller and a running search.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken {
  canceled: Arc<AtomicBool>,
}

impl CancellationToken {
  /// Creates a token in the active state.
  pub fn new() -> Self {
    Self::default()
  }

  /// Requests cancellation.
  pub fn cancel(&self) {
    self.canceled.store(true, Ordering::Release);
  }

  /// Returns whether cancellation has been requested.
  pub fn is_canceled(&self) -> bool {
    self.canceled.load(Ordering::Acquire)
  }
}

/// Optional bounds for work performed by a search.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SearchLimits {
  /// Stop after emitting this many matches.
  pub max_matches: Option<u64>,
  /// Stop after examining this many files.
  pub max_files_examined: Option<u64>,
  /// Stop after examining this many candidate nodes.
  pub max_candidates_examined: Option<u64>,
  /// Stop after touching this many indexed source bytes.
  pub max_bytes_touched: Option<u64>,
}

impl SearchLimits {
  /// Creates a limit set with no bounds.
  pub const fn unlimited() -> Self {
    Self {
      max_matches: None,
      max_files_examined: None,
      max_candidates_examined: None,
      max_bytes_touched: None,
    }
  }
}

/// Domain in which a query-plan step operates.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum CandidateDomain {
  /// Snapshot-local file ordinals.
  Files,
  /// File-local document ordinals.
  Documents,
  /// Document-local preorder node ordinals.
  Nodes,
}

/// Database-neutral name of a projection used during candidate selection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[non_exhaustive]
pub enum ProjectionKind {
  /// Canonical CST traversal without a secondary projection.
  CanonicalTraversal,
  /// Node-kind postings.
  Kind,
  /// File-level text-trigram postings.
  TextTrigram,
  /// Conservative pattern-atom postings.
  PatternAtom,
  /// Same-text token join across structural contexts.
  TextJoin,
  /// Structural interval or sibling data.
  Structure,
}

/// One explainable candidate-selection step.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PlanStep {
  domain: CandidateDomain,
  projection: ProjectionKind,
  estimated_candidates: u64,
}

impl PlanStep {
  /// Creates an explain-plan step.
  pub const fn new(
    domain: CandidateDomain,
    projection: ProjectionKind,
    estimated_candidates: u64,
  ) -> Self {
    Self {
      domain,
      projection,
      estimated_candidates,
    }
  }

  /// Returns the ordinal domain used by this step.
  pub const fn domain(&self) -> CandidateDomain {
    self.domain
  }

  /// Returns the projection used by this step.
  pub const fn projection(&self) -> &ProjectionKind {
    &self.projection
  }

  /// Returns the estimated output cardinality.
  pub const fn estimated_candidates(&self) -> u64 {
    self.estimated_candidates
  }
}

/// Explainable, storage-independent summary of a compiled search plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SearchPlan {
  language: LanguageKey,
  estimated_files: u64,
  estimated_candidates: u64,
  steps: Vec<PlanStep>,
}

impl SearchPlan {
  /// Creates a compiled-plan summary.
  pub fn new(
    language: LanguageKey,
    estimated_files: u64,
    estimated_candidates: u64,
    steps: Vec<PlanStep>,
  ) -> Self {
    Self {
      language,
      estimated_files,
      estimated_candidates,
      steps,
    }
  }

  /// Returns the language against which the plan was compiled.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the estimated number of files examined.
  pub const fn estimated_files(&self) -> u64 {
    self.estimated_files
  }

  /// Returns the estimated number of candidate nodes examined.
  pub const fn estimated_candidates(&self) -> u64 {
    self.estimated_candidates
  }

  /// Returns candidate-selection steps in execution order.
  pub fn steps(&self) -> &[PlanStep] {
    &self.steps
  }
}

/// Snapshot, language, scope, limits, and cancellation for one search.
///
/// The exact rule is deliberately not stored in this foundation type. A later
/// query compiler can accept its rule input separately without exposing
/// storage readers or prematurely coupling this API to configuration internals.
#[derive(Clone, Debug)]
pub struct SearchRequest {
  snapshot: SnapshotId,
  language: LanguageKey,
  scope: FileScope,
  limits: SearchLimits,
  cancellation: CancellationToken,
}

impl SearchRequest {
  /// Creates a request after validating its snapshot-bound scope.
  pub fn new(
    snapshot: &Snapshot,
    language: LanguageKey,
    scope: FileScope,
  ) -> Result<Self, IndexError> {
    scope.validate(snapshot)?;
    Ok(Self {
      snapshot: snapshot.id(),
      language,
      scope,
      limits: SearchLimits::unlimited(),
      cancellation: CancellationToken::new(),
    })
  }

  /// Replaces the request's work limits.
  pub fn with_limits(mut self, limits: SearchLimits) -> Self {
    self.limits = limits;
    self
  }

  /// Replaces the request's cancellation token.
  pub fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
    self.cancellation = cancellation;
    self
  }

  /// Returns the immutable snapshot requested.
  pub const fn snapshot(&self) -> SnapshotId {
    self.snapshot
  }

  /// Returns the language against which the query must execute.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the validated file scope.
  pub const fn scope(&self) -> &FileScope {
    &self.scope
  }

  /// Returns the work limits.
  pub const fn limits(&self) -> &SearchLimits {
    &self.limits
  }

  /// Returns the cooperative cancellation token.
  pub const fn cancellation(&self) -> &CancellationToken {
    &self.cancellation
  }
}
