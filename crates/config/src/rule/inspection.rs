//! Read-only, owned rule shapes for conservative query planning.

use super::Rule;
use ast_grep_core::matcher::{PatternNode, kind_utils};
use ast_grep_core::{MatchStrictness, Matcher, Pattern};

/// A normalized rule shape that exposes only immutable planning information.
///
/// The exact matcher remains [`crate::RuleCore`]. Consumers must interpret
/// [`RuleInspection::Unknown`] as an unbounded candidate universe.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RuleInspection {
  /// A structural pattern with safe root-kind and required-text hints.
  Pattern {
    /// The root kind required by the pattern, when one is known.
    kind_id: Option<u16>,
    /// A literal that every exact match contains, when one is known.
    fixed_string: Option<String>,
    /// Every non-empty terminal text that an exact match must contain.
    required_strings: Vec<String>,
    /// Conservative root-to-terminal paths that every exact match must contain.
    structure: Option<PatternStructureInspection>,
    /// A pattern made of one captured metavariable, when applicable.
    capture: Option<String>,
    /// Required single-node captures bound while this pattern matches.
    captures: Vec<String>,
  },
  /// An exact tree-sitter kind identifier.
  Kind {
    /// The language-local tree-sitter kind identifier.
    kind_id: u16,
  },
  /// A regex source that a conservative planner can inspect for required text.
  Regex {
    /// The exact regex source accepted by the verifier.
    source: String,
  },
  /// A sibling-position predicate.
  NthChild(NthChildInspection),
  /// An exact source-position predicate.
  Range(RangeInspection),
  /// An ancestor predicate.
  Inside(RelationInspection),
  /// A descendant predicate.
  Has(RelationInspection),
  /// A following-sibling predicate.
  Precedes(RelationInspection),
  /// A preceding-sibling predicate.
  Follows(RelationInspection),
  /// A conjunction of normalized rules.
  All(Vec<RuleInspection>),
  /// A disjunction of normalized rules.
  Any(Vec<RuleInspection>),
  /// A negative rule. Candidate planners must not narrow from this variant.
  Not(Box<RuleInspection>),
  /// A global utility rule evaluated with a private metavariable environment.
  ///
  /// Candidate planners may inspect the wrapped rule for conservative hints,
  /// but must not replay it as an exact predicate or export its captures and
  /// relation labels.
  GlobalUtility(Box<RuleInspection>),
  /// An opaque or programmatic matcher that must widen to the universe.
  Unknown,
}

/// A conservative structural view of one parsed pattern.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatternStructureInspection {
  /// Required terminal paths anchored at that root.
  pub terminals: Vec<PatternTerminalInspection>,
}

/// One exact terminal and its language-local kind path from the pattern root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatternTerminalInspection {
  /// Exact terminal source text.
  pub text: String,
  /// Root-to-leaf kind path, including both endpoints.
  pub kind_path: Vec<u16>,
}

/// Read-only normalized shape of an `nthChild` predicate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NthChildInspection {
  /// Coefficient A in the CSS-style `An+B` expression.
  pub step_size: i32,
  /// Offset B in the CSS-style `An+B` expression.
  pub offset: i32,
  /// Optional rule used to select counted siblings.
  pub of_rule: Option<Box<RuleInspection>>,
  /// Whether sibling positions are counted from the end.
  pub reverse: bool,
}

/// A zero-based source position used by normalized range inspection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PositionInspection {
  /// Zero-based line number.
  pub line: usize,
  /// Optional zero-based character column.
  pub column: Option<usize>,
}

/// Read-only normalized shape of an exact range predicate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangeInspection {
  /// Inclusive start position required by the matcher.
  pub start: PositionInspection,
  /// Exclusive end position required by the matcher.
  pub end: PositionInspection,
}

/// Read-only normalized shape shared by relational predicates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelationInspection {
  /// The related node rule.
  pub rule: Box<RuleInspection>,
  /// How far the relation may traverse.
  pub stop_by: StopByInspection,
  /// Language-local field identifier, when the relation is field-constrained.
  pub field_id: Option<u16>,
}

/// Read-only normalized shape of relation stopping behavior.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum StopByInspection {
  /// Inspect only the immediate neighbor.
  Neighbor,
  /// Inspect every applicable ancestor, descendant, or sibling.
  End,
  /// Stop after visiting a node that exactly matches this rule.
  ///
  /// Candidate planners may inspect the rule for explanation, but must not use
  /// it to stop early unless that optimization has its own soundness proof.
  Rule(Box<RuleInspection>),
}

/// Owned normalized inspection of a complete exact rule core.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleCoreInspection {
  rule: RuleInspection,
  constraints: Vec<(String, RuleInspection)>,
}

impl RuleCoreInspection {
  pub(crate) fn new(rule: RuleInspection, constraints: Vec<(String, RuleInspection)>) -> Self {
    Self { rule, constraints }
  }

  /// Returns the normalized root rule.
  pub const fn rule(&self) -> &RuleInspection {
    &self.rule
  }

  /// Returns whether exact metavariable constraints remain verifier-only.
  pub const fn has_constraints(&self) -> bool {
    !self.constraints.is_empty()
  }

  /// Returns normalized exact constraints keyed by captured metavariable.
  pub fn constraints(&self) -> &[(String, RuleInspection)] {
    &self.constraints
  }
}

pub(crate) fn inspect_rule(rule: &Rule) -> RuleInspection {
  match rule {
    Rule::Pattern(pattern) => RuleInspection::Pattern {
      kind_id: one_potential_kind(pattern),
      fixed_string: required_pattern_text(pattern),
      required_strings: required_pattern_texts(pattern),
      structure: inspect_pattern_structure(pattern),
      capture: single_capture(pattern),
      captures: pattern_captures(pattern),
    },
    Rule::Kind(kind) => one_potential_kind(kind)
      .map(|kind_id| RuleInspection::Kind { kind_id })
      .unwrap_or(RuleInspection::Unknown),
    Rule::Regex(regex) => RuleInspection::Regex {
      source: regex.source().to_owned(),
    },
    Rule::NthChild(nth_child) => RuleInspection::NthChild(nth_child.inspection()),
    Rule::Range(range) => RuleInspection::Range(range.inspection()),
    Rule::Inside(inside) => RuleInspection::Inside(inside.inspection()),
    Rule::Has(has) => RuleInspection::Has(has.inspection()),
    Rule::Precedes(precedes) => RuleInspection::Precedes(precedes.inspection()),
    Rule::Follows(follows) => RuleInspection::Follows(follows.inspection()),
    Rule::All(all) => normalize_all(all.inner().iter().map(inspect_rule).collect()),
    Rule::Any(any) => normalize_any(any.inner().iter().map(inspect_rule).collect()),
    Rule::Not(not) => RuleInspection::Not(Box::new(inspect_rule(not.inner()))),
    Rule::Matches(referent) => referent.inspection(),
  }
}

fn inspect_pattern_structure(pattern: &Pattern) -> Option<PatternStructureInspection> {
  one_potential_kind(pattern)?;
  match pattern.strictness {
    MatchStrictness::Cst | MatchStrictness::Smart | MatchStrictness::Ast => {}
    MatchStrictness::Relaxed | MatchStrictness::Signature | MatchStrictness::Template => {
      return None;
    }
  }

  fn contains_error_kind(node: &PatternNode) -> bool {
    match node {
      PatternNode::MetaVar { .. } => false,
      PatternNode::Terminal { kind_id, .. } => kind_utils::is_error_kind(*kind_id),
      PatternNode::Internal { kind_id, children } => {
        kind_utils::is_error_kind(*kind_id) || children.iter().any(contains_error_kind)
      }
    }
  }
  if contains_error_kind(&pattern.node) {
    return None;
  }

  fn collect(
    node: &PatternNode,
    path: &mut Vec<u16>,
    terminals: &mut Vec<PatternTerminalInspection>,
  ) {
    match node {
      PatternNode::MetaVar { .. } => {}
      PatternNode::Terminal {
        text,
        is_named,
        kind_id,
      } => {
        if text.is_empty() || !*is_named {
          return;
        }
        path.push(*kind_id);
        terminals.push(PatternTerminalInspection {
          text: text.clone(),
          kind_path: path.clone(),
        });
        path.pop();
      }
      PatternNode::Internal { kind_id, children } => {
        path.push(*kind_id);
        for child in children {
          collect(child, path, terminals);
        }
        path.pop();
      }
    }
  }

  let mut terminals = Vec::new();
  collect(&pattern.node, &mut Vec::new(), &mut terminals);
  (!terminals.is_empty()).then_some(PatternStructureInspection { terminals })
}

fn pattern_captures(pattern: &Pattern) -> Vec<String> {
  fn collect(node: &PatternNode, captures: &mut Vec<String>) {
    match node {
      PatternNode::MetaVar {
        meta_var: ast_grep_core::meta_var::MetaVariable::Capture(name, _),
      } => captures.push(name.clone()),
      PatternNode::Internal { children, .. } => {
        for child in children {
          collect(child, captures);
        }
      }
      _ => {}
    }
  }
  let mut captures = Vec::new();
  collect(&pattern.node, &mut captures);
  captures.sort();
  captures.dedup();
  captures
}

fn single_capture(pattern: &Pattern) -> Option<String> {
  let PatternNode::MetaVar {
    meta_var: ast_grep_core::meta_var::MetaVariable::Capture(name, _),
  } = &pattern.node
  else {
    return None;
  };
  Some(name.clone())
}

fn normalize_all(rules: Vec<RuleInspection>) -> RuleInspection {
  let mut normalized = Vec::with_capacity(rules.len());
  for rule in rules {
    match rule {
      RuleInspection::All(inner) => normalized.extend(inner),
      rule => normalized.push(rule),
    }
  }
  if normalized.len() == 1 {
    normalized.pop().expect("length was checked")
  } else {
    RuleInspection::All(normalized)
  }
}

fn normalize_any(rules: Vec<RuleInspection>) -> RuleInspection {
  let mut normalized = Vec::with_capacity(rules.len());
  for rule in rules {
    match rule {
      RuleInspection::Any(inner) => normalized.extend(inner),
      rule => normalized.push(rule),
    }
  }
  if normalized.len() == 1 {
    normalized.pop().expect("length was checked")
  } else {
    RuleInspection::Any(normalized)
  }
}

fn one_potential_kind(matcher: &impl Matcher) -> Option<u16> {
  let potential_kinds = matcher.potential_kinds()?;
  let mut kinds = potential_kinds.iter();
  let kind = u16::try_from(kinds.next()?).ok()?;
  kinds.next().is_none().then_some(kind)
}

fn nonempty(value: String) -> Option<String> {
  (!value.is_empty()).then_some(value)
}

fn required_pattern_text(pattern: &Pattern) -> Option<String> {
  match &pattern.strictness {
    MatchStrictness::Cst | MatchStrictness::Smart | MatchStrictness::Template => {
      nonempty(pattern.fixed_string().into_owned())
    }
    MatchStrictness::Ast => named_fixed_string(&pattern.node).map(ToOwned::to_owned),
    // Relaxed matching may ignore both anonymous terminals and comments. The
    // normalized pattern tree does not retain a language-neutral comment flag,
    // so no text atom is proven required. Signature ignores terminal text.
    MatchStrictness::Relaxed | MatchStrictness::Signature => None,
  }
}

fn required_pattern_texts(pattern: &Pattern) -> Vec<String> {
  fn collect(node: &PatternNode, named_only: bool, output: &mut Vec<String>) {
    match node {
      PatternNode::Terminal { text, is_named, .. }
        if !text.is_empty() && (!named_only || *is_named) =>
      {
        output.push(text.clone())
      }
      PatternNode::Internal { children, .. } => {
        for child in children {
          collect(child, named_only, output);
        }
      }
      _ => {}
    }
  }
  let named_only = match pattern.strictness {
    MatchStrictness::Cst | MatchStrictness::Smart | MatchStrictness::Template => false,
    MatchStrictness::Ast => true,
    MatchStrictness::Relaxed | MatchStrictness::Signature => return Vec::new(),
  };
  let mut required = Vec::new();
  collect(&pattern.node, named_only, &mut required);
  required.sort();
  required.dedup();
  required
}

fn named_fixed_string(pattern: &PatternNode) -> Option<&str> {
  match pattern {
    PatternNode::MetaVar { .. } => None,
    PatternNode::Terminal {
      text,
      is_named: true,
      ..
    } => Some(text),
    PatternNode::Terminal { .. } => None,
    PatternNode::Internal { children, .. } => children
      .iter()
      .filter_map(named_fixed_string)
      .max_by_key(|text| text.len()),
  }
}
