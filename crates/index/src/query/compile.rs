//! Translation from config-owned normalized inspection to conservative IR.

use super::ir::{
  CandidatePlan, CandidatePosition, CandidateRange, NodeCandidates, RelationTraversal, TextJoin,
};
use crate::LanguageKey;
use ast_grep_config::{
  PositionInspection, RelationInspection, RuleCore, RuleInspection, StopByInspection,
};
use std::collections::BTreeMap;
use std::collections::BTreeSet;

/// Compiles a rule into a language-bound conservative candidate plan.
///
/// The returned expression is always a superset of exact matches. Regexes
/// without a proven required literal, opaque matchers, root metavariable
/// constraints, and other unsupported shapes widen to their applicable
/// universe. The borrowed [`RuleCore`] verifies plans that the projection
/// compiler cannot prove exactly.
pub fn compile_rule(language: LanguageKey, verifier: &RuleCore) -> CandidatePlan<'_> {
  let inspection = verifier.inspect();
  let exact_candidates = (!inspection.has_constraints())
    .then(|| compile_exact(inspection.rule()))
    .flatten();
  CandidatePlan {
    language,
    candidates: intersect(
      std::iter::once(compile_inspection(inspection.rule()))
        .chain(compile_constraint_text(&inspection))
        .collect(),
    ),
    verifier,
    verifier_has_constraints: inspection.has_constraints(),
    text_joins: compile_text_joins(inspection.rule()),
    exact_candidates,
  }
}

fn compile_constraint_text(
  inspection: &ast_grep_config::RuleCoreInspection,
) -> impl Iterator<Item = NodeCandidates> + '_ {
  let captures = guaranteed_root_captures(inspection.rule());
  inspection
    .constraints()
    .iter()
    .filter(move |(capture, _)| captures.contains(capture))
    .filter_map(|(_, constraint)| lift_required_text(compile_inspection(constraint)))
}

fn guaranteed_root_captures(inspection: &RuleInspection) -> BTreeSet<String> {
  match inspection {
    RuleInspection::Pattern { captures, .. } => captures.iter().cloned().collect(),
    RuleInspection::All(parts) => parts.iter().flat_map(guaranteed_root_captures).collect(),
    RuleInspection::Any(parts) => {
      let mut parts = parts.iter().map(guaranteed_root_captures);
      let Some(mut shared) = parts.next() else {
        return BTreeSet::new();
      };
      for captures in parts {
        shared.retain(|capture| captures.contains(capture));
      }
      shared
    }
    RuleInspection::Has(relation) => guaranteed_root_captures(&relation.rule),
    _ => BTreeSet::new(),
  }
}

fn lift_required_text(candidate: NodeCandidates) -> Option<NodeCandidates> {
  match candidate {
    NodeCandidates::RequiredText(text) | NodeCandidates::RequiredSyntaxText(text) => {
      Some(NodeCandidates::RequiredSyntaxText(text))
    }
    NodeCandidates::Intersect(parts) => {
      let required = parts.into_iter().filter_map(lift_required_text).collect();
      Some(intersect(required)).filter(|candidate| !matches!(candidate, NodeCandidates::All))
    }
    NodeCandidates::Union(parts) => parts
      .into_iter()
      .map(lift_required_text)
      .collect::<Option<Vec<_>>>()
      .map(union),
    _ => None,
  }
}

fn compile_text_joins(inspection: &RuleInspection) -> Vec<TextJoin> {
  let Some(root_kind) = direct_kind(inspection) else {
    return Vec::new();
  };
  let mut captures = BTreeMap::<String, Vec<u16>>::new();
  collect_capture_contexts(inspection, Some(root_kind), &mut captures);
  captures
    .into_values()
    .flat_map(|kinds| {
      let has_root = kinds.contains(&root_kind);
      kinds.into_iter().filter_map(move |related_kind| {
        (has_root && related_kind != root_kind).then_some(TextJoin {
          root_kind,
          related_kind,
        })
      })
    })
    .collect()
}

fn collect_capture_contexts(
  inspection: &RuleInspection,
  inherited_kind: Option<u16>,
  captures: &mut BTreeMap<String, Vec<u16>>,
) {
  match inspection {
    RuleInspection::Pattern {
      kind_id, capture, ..
    } => {
      if let (Some(capture), Some(kind)) = (capture, kind_id.or(inherited_kind)) {
        let kinds = captures.entry(capture.clone()).or_default();
        if !kinds.contains(&kind) {
          kinds.push(kind);
        }
      }
    }
    RuleInspection::All(parts) => {
      let context = direct_kind(inspection).or(inherited_kind);
      for part in parts {
        collect_capture_contexts(part, context, captures);
      }
    }
    // Captures from mutually exclusive branches do not coexist on every
    // successful path, so merging them cannot prove a required text join.
    RuleInspection::Any(_) => {}
    RuleInspection::Inside(relation)
    | RuleInspection::Has(relation)
    | RuleInspection::Precedes(relation)
    | RuleInspection::Follows(relation) => {
      collect_capture_contexts(&relation.rule, None, captures);
    }
    RuleInspection::Not(_) => {}
    _ => {}
  }
}

fn direct_kind(inspection: &RuleInspection) -> Option<u16> {
  match inspection {
    RuleInspection::Kind { kind_id } => Some(*kind_id),
    RuleInspection::Pattern { kind_id, .. } => *kind_id,
    RuleInspection::All(parts) => parts.iter().find_map(|part| match part {
      RuleInspection::Kind { kind_id } => Some(*kind_id),
      RuleInspection::Pattern { kind_id, .. } => *kind_id,
      _ => None,
    }),
    _ => None,
  }
}

fn compile_inspection(inspection: &RuleInspection) -> NodeCandidates {
  match inspection {
    RuleInspection::Pattern {
      kind_id,
      fixed_string,
      required_strings,
      structure,
      ..
    } => compile_pattern(
      *kind_id,
      fixed_string.as_deref(),
      required_strings,
      structure.as_ref(),
    ),
    RuleInspection::Kind { kind_id } => NodeCandidates::Kind(*kind_id),
    RuleInspection::Regex { source } => compile_regex(source),
    RuleInspection::Unknown => NodeCandidates::Unknown,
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
    RuleInspection::Not(inner) => compile_exact(inner)
      .map(|exact| NodeCandidates::ExcludeExact(Box::new(exact)))
      .unwrap_or_else(|| NodeCandidates::ExcludeUnknown(Box::new(compile_inspection(inner)))),
    RuleInspection::GlobalUtility(inner) => compile_inspection(inner),
    _ => NodeCandidates::Unknown,
  }
}

fn compile_exact(inspection: &RuleInspection) -> Option<NodeCandidates> {
  match inspection {
    RuleInspection::Kind { kind_id } => Some(NodeCandidates::Kind(*kind_id)),
    RuleInspection::Inside(relation) if relation.field_id.is_none() => exact_relation(relation)
      .map(|(outer, traversal)| NodeCandidates::Inside {
        outer: Box::new(outer),
        traversal,
        field_id: None,
      }),
    RuleInspection::Has(relation) if relation.field_id.is_none() => {
      exact_relation(relation).map(|(inner, traversal)| NodeCandidates::Has {
        inner: Box::new(inner),
        traversal,
        field_id: None,
      })
    }
    RuleInspection::All(parts) => parts
      .iter()
      .map(compile_exact)
      .collect::<Option<Vec<_>>>()
      .map(intersect),
    RuleInspection::Any(parts) => parts
      .iter()
      .map(compile_exact)
      .collect::<Option<Vec<_>>>()
      .map(union),
    _ => None,
  }
}

fn exact_relation(relation: &RelationInspection) -> Option<(NodeCandidates, RelationTraversal)> {
  let related = compile_exact(&relation.rule)?;
  let traversal = match relation.stop_by {
    StopByInspection::Neighbor => RelationTraversal::Neighbor,
    StopByInspection::End => RelationTraversal::Unbounded,
    _ => return None,
  };
  Some((related, traversal))
}

fn compile_regex(source: &str) -> NodeCandidates {
  let Ok(hir) = regex_syntax::Parser::new().parse(source) else {
    return NodeCandidates::Unknown;
  };
  if let Some(prefix) = exact_anchored_literal(&hir) {
    return NodeCandidates::RequiredPrefix(prefix.to_owned());
  }
  regex_nodes(&hir)
}

fn exact_anchored_literal(hir: &regex_syntax::hir::Hir) -> Option<&str> {
  use regex_syntax::hir::{HirKind, Look};
  let HirKind::Concat(parts) = hir.kind() else {
    return None;
  };
  let [start, literal] = parts.as_slice() else {
    return None;
  };
  if !matches!(start.kind(), HirKind::Look(Look::Start)) {
    return None;
  }
  let HirKind::Literal(literal) = literal.kind() else {
    return None;
  };
  let prefix = std::str::from_utf8(&literal.0).ok()?;
  ((3..=128).contains(&prefix.len())
    && prefix
      .bytes()
      .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')))
  .then_some(prefix)
}

fn regex_nodes(hir: &regex_syntax::hir::Hir) -> NodeCandidates {
  use regex_syntax::hir::HirKind;
  match hir.kind() {
    HirKind::Literal(literal) => std::str::from_utf8(&literal.0)
      .ok()
      .filter(|literal| !literal.is_empty())
      .map_or(NodeCandidates::All, |literal| {
        NodeCandidates::RequiredText(literal.to_owned())
      }),
    HirKind::Capture(capture) => regex_nodes(&capture.sub),
    HirKind::Repetition(repetition) if repetition.min > 0 => regex_nodes(&repetition.sub),
    HirKind::Concat(parts) => intersect(parts.iter().map(regex_nodes).collect()),
    HirKind::Alternation(parts) => union(parts.iter().map(regex_nodes).collect()),
    HirKind::Empty | HirKind::Class(_) | HirKind::Look(_) | HirKind::Repetition(_) => {
      NodeCandidates::All
    }
  }
}

fn compile_pattern(
  kind_id: Option<u16>,
  fixed_string: Option<&str>,
  required_strings: &[String],
  structure: Option<&ast_grep_config::PatternStructureInspection>,
) -> NodeCandidates {
  if let Some((root_kind, structure)) = kind_id.zip(structure).filter(|(_, structure)| {
    structure.terminals.iter().all(|terminal| {
      !terminal.text.is_empty() && terminal.text.len() <= 128 && !terminal.kind_path.is_empty()
    })
  }) {
    return NodeCandidates::PatternStructure {
      root_kind,
      terminals: structure
        .terminals
        .iter()
        .map(|terminal| crate::query::PatternTerminalPath {
          text: terminal.text.clone(),
          kind_path: terminal.kind_path.clone(),
        })
        .collect(),
    };
  }
  let mut candidates = Vec::with_capacity(1 + required_strings.len());
  if let Some(kind_id) = kind_id {
    candidates.push(NodeCandidates::Kind(kind_id));
  }
  if required_strings.is_empty() {
    if let Some(fixed_string) = fixed_string {
      candidates.push(NodeCandidates::RequiredSyntaxText(fixed_string.to_string()));
    }
  } else {
    candidates.extend(
      required_strings
        .iter()
        .cloned()
        .map(NodeCandidates::RequiredSyntaxText),
    );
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
    StopByInspection::End => RelationTraversal::Unbounded,
    StopByInspection::Rule(stop) => match stop.as_ref() {
      RuleInspection::Kind { kind_id } => RelationTraversal::UntilKind(*kind_id),
      _ => RelationTraversal::Unbounded,
    },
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn extracts_only_plain_start_anchored_identifier_prefixes() {
    let parse = |source| regex_syntax::Parser::new().parse(source).unwrap();

    assert_eq!(exact_anchored_literal(&parse("^unsafe")), Some("unsafe"));
    assert_eq!(exact_anchored_literal(&parse("unsafe")), None);
    assert_eq!(exact_anchored_literal(&parse("^unsafe$")), None);
    assert_eq!(exact_anchored_literal(&parse("(?m)^unsafe")), None);
  }
}
