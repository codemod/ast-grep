//! Translation from config-owned normalized inspection to conservative IR.

use super::ir::{
  CandidatePlan, CandidatePosition, CandidateRange, DocumentCandidates, FileCandidates,
  NodeCandidates, RelationTraversal,
};
use crate::LanguageKey;
use ast_grep_config::{
  PositionInspection, RelationInspection, RuleCore, RuleInspection, StopByInspection,
};

/// Compiles a rule into a language-bound conservative candidate plan.
///
/// The returned expression is always a superset of exact matches. Regexes
/// without a proven required literal, opaque matchers, root metavariable
/// constraints, and other unsupported shapes widen to their applicable
/// universe. The borrowed [`RuleCore`] remains the sole exact verifier.
pub fn compile_rule(language: LanguageKey, verifier: &RuleCore) -> CandidatePlan<'_> {
  let inspection = verifier.inspect();
  CandidatePlan {
    language,
    candidates: compile_inspection(inspection.rule()),
    verifier,
    verifier_has_constraints: inspection.has_constraints(),
  }
}

fn compile_inspection(inspection: &RuleInspection) -> NodeCandidates {
  match inspection {
    RuleInspection::Pattern {
      kind_id,
      fixed_string,
    } => compile_pattern(*kind_id, fixed_string.as_deref()),
    RuleInspection::Kind { kind_id } => NodeCandidates::Kind(*kind_id),
    RuleInspection::Regex | RuleInspection::Unknown => NodeCandidates::Unknown,
    RuleInspection::Range(range) => NodeCandidates::Range(CandidateRange {
      start: compile_position(&range.start),
      end: compile_position(&range.end),
    }),
    RuleInspection::NthChild(nth) if nth.of_rule.is_none() => NodeCandidates::NthChild {
      step_size: nth.step_size,
      offset: nth.offset,
      of_rule: None,
      reverse: nth.reverse,
    },
    RuleInspection::NthChild(_) => NodeCandidates::All,
    RuleInspection::Inside(relation) => NodeCandidates::Inside {
      outer: Box::new(compile_inspection(&relation.rule)),
      traversal: relation_traversal(relation),
      field_id: relation.field_id,
    },
    RuleInspection::Has(relation) => NodeCandidates::Has {
      inner: Box::new(compile_inspection(&relation.rule)),
      traversal: relation_traversal(relation),
      field_id: relation.field_id,
    },
    RuleInspection::Precedes(relation) => NodeCandidates::Precedes {
      later: Box::new(compile_inspection(&relation.rule)),
      traversal: relation_traversal(relation),
    },
    RuleInspection::Follows(relation) => NodeCandidates::Follows {
      former: Box::new(compile_inspection(&relation.rule)),
      traversal: relation_traversal(relation),
    },
    RuleInspection::All(rules) => intersect(rules.iter().map(compile_inspection).collect()),
    RuleInspection::Any(rules) => union(rules.iter().map(compile_inspection).collect()),
    RuleInspection::Not(_) => NodeCandidates::All,
    _ => NodeCandidates::Unknown,
  }
}

fn compile_pattern(kind_id: Option<u16>, fixed_string: Option<&str>) -> NodeCandidates {
  let mut candidates = Vec::with_capacity(2);
  if let Some(kind_id) = kind_id {
    candidates.push(NodeCandidates::Kind(kind_id));
  }
  if let Some(fixed_string) = fixed_string {
    candidates.push(NodeCandidates::FromDocuments(Box::new(
      DocumentCandidates::FromFiles(Box::new(FileCandidates::RequiredText(
        fixed_string.to_string(),
      ))),
    )));
  }
  intersect(candidates)
}

fn compile_position(position: &PositionInspection) -> CandidatePosition {
  CandidatePosition {
    line: position.line,
    column: position.column,
  }
}

fn relation_traversal(relation: &RelationInspection) -> RelationTraversal {
  match &relation.stop_by {
    StopByInspection::Neighbor => RelationTraversal::Neighbor,
    StopByInspection::End | StopByInspection::Rule(_) => RelationTraversal::Unbounded,
    _ => RelationTraversal::Unbounded,
  }
}

fn intersect(candidates: Vec<NodeCandidates>) -> NodeCandidates {
  let mut narrowed = Vec::with_capacity(candidates.len());
  let mut saw_unknown = false;
  for candidate in candidates {
    match candidate {
      NodeCandidates::None => return NodeCandidates::None,
      NodeCandidates::All => {}
      NodeCandidates::Unknown => saw_unknown = true,
      NodeCandidates::Intersect(inner) => narrowed.extend(inner),
      candidate => narrowed.push(candidate),
    }
  }
  match narrowed.len() {
    0 if saw_unknown => NodeCandidates::Unknown,
    0 => NodeCandidates::All,
    1 => narrowed.pop().expect("length was checked"),
    _ => NodeCandidates::Intersect(narrowed),
  }
}

fn union(candidates: Vec<NodeCandidates>) -> NodeCandidates {
  if candidates.is_empty() {
    return NodeCandidates::All;
  }
  let mut widened = Vec::with_capacity(candidates.len());
  for candidate in candidates {
    match candidate {
      NodeCandidates::None => {}
      NodeCandidates::All => return NodeCandidates::All,
      NodeCandidates::Unknown => return NodeCandidates::Unknown,
      NodeCandidates::Union(inner) => widened.extend(inner),
      candidate => widened.push(candidate),
    }
  }
  match widened.len() {
    0 => NodeCandidates::All,
    1 => widened.pop().expect("length was checked"),
    _ => NodeCandidates::Union(widened),
  }
}
