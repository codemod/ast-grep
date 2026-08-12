use crate::{CompletionSummary, SearchPlan};

/// Explainable plan and mandatory terminal state for one streamed search.
#[derive(Clone, Debug)]
pub struct SearchReport {
  plan: SearchPlan,
  completion: CompletionSummary,
}

impl SearchReport {
  pub(crate) const fn new(plan: SearchPlan, completion: CompletionSummary) -> Self {
    Self { plan, completion }
  }

  /// Returns the cardinality-aware plan used for candidate selection.
  pub const fn plan(&self) -> &SearchPlan {
    &self.plan
  }

  /// Returns the mandatory terminal state and actual execution metrics.
  pub const fn completion(&self) -> &CompletionSummary {
    &self.completion
  }
}
