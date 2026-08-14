//! Domain-typed, conservative candidate-set algebra.

use crate::LanguageKey;
use ast_grep_config::RuleCore;

/// Candidate expression over snapshot-local files.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FileCandidates {
  /// Every file in the active scope.
  All,
  /// No files, used only when impossibility has been proven independently.
  None,
  /// An uninspectable file predicate, semantically equivalent to [`Self::All`].
  Unknown,
  /// Files whose exact source contains this required literal.
  RequiredText(String),
  /// Intersection of conservative file supersets.
  Intersect(Vec<FileCandidates>),
  /// Union of conservative file supersets.
  Union(Vec<FileCandidates>),
}

/// Candidate expression over file-local indexed documents.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DocumentCandidates {
  /// Every document belonging to files in the active scope.
  All,
  /// No documents, used only when impossibility has been proven independently.
  None,
  /// An uninspectable document predicate, semantically equivalent to [`Self::All`].
  Unknown,
  /// Monotone lifting of file candidates to all documents in those files.
  FromFiles(Box<FileCandidates>),
  /// Intersection of conservative document supersets.
  Intersect(Vec<DocumentCandidates>),
  /// Union of conservative document supersets.
  Union(Vec<DocumentCandidates>),
}

/// Candidate expression over document-local preorder nodes.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum NodeCandidates {
  /// Every node in candidate documents.
  All,
  /// No nodes, used only when impossibility has been proven independently.
  None,
  /// An uninspectable node predicate, semantically equivalent to [`Self::All`].
  Unknown,
  /// Monotone lifting of document candidates to all their nodes.
  FromDocuments(Box<DocumentCandidates>),
  /// Nodes having one exact language-local kind identifier.
  Kind(u16),
  /// Nodes whose exact source range contains one proven-required literal.
  RequiredText(String),
  /// Nodes containing one exact syntax terminal required by a pattern.
  RequiredSyntaxText(String),
  /// Root nodes containing exact terminals at their required grammar paths.
  PatternStructure {
    /// Exact kind of the pattern root.
    root_kind: u16,
    /// Required root-to-terminal paths.
    terminals: Vec<PatternTerminalPath>,
  },
  /// Nodes whose source may start with an indexed identifier prefix.
  RequiredPrefix(String),
  /// Nodes having an exact source range.
  Range(CandidateRange),
  /// Nodes satisfying a sibling-position expression.
  NthChild {
    /// Coefficient A in `An+B`.
    step_size: i32,
    /// Offset B in `An+B`.
    offset: i32,
    /// Optional conservative candidates for the sibling-counting rule.
    ///
    /// This is present only in inspection-oriented IR. Candidate compilation
    /// currently widens `nthChild` with `ofRule` to [`Self::All`] because
    /// counting a superset of sibling matches is not position-monotone.
    of_rule: Option<Box<NodeCandidates>>,
    /// Whether positions are counted from the end.
    reverse: bool,
  },
  /// Nodes inside a conservative set of matching ancestors.
  Inside {
    /// Conservative candidates for the required ancestor.
    outer: Box<NodeCandidates>,
    /// Safe traversal breadth derived from `stopBy`.
    traversal: RelationTraversal,
    /// Optional exact field identifier. Omitting it only widens candidates.
    field_id: Option<u16>,
  },
  /// Nodes having a conservative set of matching descendants.
  Has {
    /// Conservative candidates for the required descendant.
    inner: Box<NodeCandidates>,
    /// Safe traversal breadth derived from `stopBy`.
    traversal: RelationTraversal,
    /// Optional exact field identifier. Omitting it only widens candidates.
    field_id: Option<u16>,
  },
  /// Nodes with a later sibling in the conservative related-node set.
  Precedes {
    /// Conservative candidates for the later sibling.
    later: Box<NodeCandidates>,
    /// Safe traversal breadth derived from `stopBy`.
    traversal: RelationTraversal,
  },
  /// Nodes with a former sibling in the conservative related-node set.
  Follows {
    /// Conservative candidates for the former sibling.
    former: Box<NodeCandidates>,
    /// Safe traversal breadth derived from `stopBy`.
    traversal: RelationTraversal,
  },
  /// Intersection of conservative node supersets.
  Intersect(Vec<NodeCandidates>),
  /// Union of conservative node supersets.
  Union(Vec<NodeCandidates>),
  /// Complement of a predicate proven exact by the compiler.
  ExcludeExact(Box<NodeCandidates>),
  /// A negative predicate that the index cannot prove exactly.
  ///
  /// This evaluates to the complete node universe. Keeping the inner
  /// conservative expression makes the lost pruning opportunity observable
  /// without risking false negatives.
  ExcludeUnknown(Box<NodeCandidates>),
}

/// One exact pattern terminal anchored by its root-to-leaf grammar path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatternTerminalPath {
  /// Exact terminal source text.
  pub text: String,
  /// Root-to-leaf language-local kind path, including both endpoints.
  pub kind_path: Vec<u16>,
}

/// Safe relation traversal used during candidate expansion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelationTraversal {
  /// Only the immediate parent, child, or sibling can satisfy the relation.
  Neighbor,
  /// Traverse the full structural direction and leave exact stopping to verification.
  Unbounded,
  /// Traverse until an exact kind barrier is reached, including the barrier.
  UntilKind(u16),
}

/// Exact zero-based source position used by a range candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidatePosition {
  /// Zero-based line number.
  pub line: usize,
  /// Optional zero-based character column.
  pub column: Option<usize>,
}

/// Exact source range used by a node candidate predicate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateRange {
  /// Inclusive required start position.
  pub start: CandidatePosition,
  /// Exclusive required end position.
  pub end: CandidatePosition,
}

/// A language-bound candidate plan paired with its unchanged exact verifier.
pub struct CandidatePlan<'rule> {
  pub(crate) language: LanguageKey,
  pub(crate) candidates: NodeCandidates,
  pub(crate) verifier: &'rule RuleCore,
  pub(crate) verifier_has_constraints: bool,
  pub(crate) text_joins: Vec<TextJoin>,
  pub(crate) exact_candidates: Option<NodeCandidates>,
}

/// A conservative same-text join between two exact node-kind domains.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextJoin {
  /// Kind of root candidates returned by the join.
  pub root_kind: u16,
  /// Kind containing another capture of the same metavariable.
  pub related_kind: u16,
}

impl CandidatePlan<'_> {
  /// Returns the stable language key used to compile this plan.
  pub const fn language(&self) -> &LanguageKey {
    &self.language
  }

  /// Returns the conservative root-node candidate expression.
  pub const fn candidates(&self) -> &NodeCandidates {
    &self.candidates
  }

  /// Returns the exact matcher that must verify every candidate.
  pub const fn verifier(&self) -> &RuleCore {
    self.verifier
  }

  /// Returns whether metavariable constraints remain on the exact verifier.
  pub const fn verifier_has_constraints(&self) -> bool {
    self.verifier_has_constraints
  }

  /// Returns same-text joins proven by repeated metavariable captures.
  pub fn text_joins(&self) -> &[TextJoin] {
    &self.text_joins
  }

  /// Returns whether the projection expression fully proves exact matches.
  pub const fn exact_candidates(&self) -> Option<&NodeCandidates> {
    self.exact_candidates.as_ref()
  }

  pub(crate) fn requires_text_projection(&self) -> bool {
    !self.text_joins.is_empty()
      || self.candidates.requires_text_projection()
      || self
        .exact_candidates
        .as_ref()
        .is_some_and(NodeCandidates::requires_text_projection)
  }
}

impl FileCandidates {
  fn requires_text_projection(&self) -> bool {
    match self {
      Self::RequiredText(_) => true,
      Self::Intersect(parts) | Self::Union(parts) => {
        parts.iter().any(Self::requires_text_projection)
      }
      Self::All | Self::None | Self::Unknown => false,
    }
  }
}

impl DocumentCandidates {
  fn requires_text_projection(&self) -> bool {
    match self {
      Self::FromFiles(files) => files.requires_text_projection(),
      Self::Intersect(parts) | Self::Union(parts) => {
        parts.iter().any(Self::requires_text_projection)
      }
      Self::All | Self::None | Self::Unknown => false,
    }
  }
}

impl NodeCandidates {
  fn requires_text_projection(&self) -> bool {
    match self {
      Self::RequiredText(_)
      | Self::RequiredSyntaxText(_)
      | Self::RequiredPrefix(_)
      | Self::PatternStructure { .. } => true,
      Self::FromDocuments(documents) => documents.requires_text_projection(),
      Self::NthChild { of_rule, .. } => of_rule
        .as_deref()
        .is_some_and(Self::requires_text_projection),
      Self::Inside { outer, .. } => outer.requires_text_projection(),
      Self::Has { inner, .. } => inner.requires_text_projection(),
      Self::Precedes { later, .. } => later.requires_text_projection(),
      Self::Follows { former, .. } => former.requires_text_projection(),
      Self::Intersect(parts) | Self::Union(parts) => {
        parts.iter().any(Self::requires_text_projection)
      }
      Self::ExcludeExact(inner) | Self::ExcludeUnknown(inner) => inner.requires_text_projection(),
      Self::All | Self::None | Self::Unknown | Self::Kind(_) | Self::Range(_) => false,
    }
  }

  pub(crate) fn contains_negation(&self) -> bool {
    match self {
      Self::ExcludeExact(_) | Self::ExcludeUnknown(_) => true,
      Self::FromDocuments(_) => false,
      Self::NthChild { of_rule, .. } => of_rule.as_deref().is_some_and(Self::contains_negation),
      Self::Inside { outer, .. } => outer.contains_negation(),
      Self::Has { inner, .. } => inner.contains_negation(),
      Self::Precedes { later, .. } => later.contains_negation(),
      Self::Follows { former, .. } => former.contains_negation(),
      Self::Intersect(parts) | Self::Union(parts) => parts.iter().any(Self::contains_negation),
      Self::All
      | Self::None
      | Self::Unknown
      | Self::Kind(_)
      | Self::RequiredText(_)
      | Self::RequiredSyntaxText(_)
      | Self::RequiredPrefix(_)
      | Self::PatternStructure { .. }
      | Self::Range(_) => false,
    }
  }

  pub(crate) fn contains_unknown_negation(&self) -> bool {
    match self {
      Self::ExcludeUnknown(_) => true,
      Self::ExcludeExact(inner) => inner.contains_unknown_negation(),
      Self::FromDocuments(_) => false,
      Self::NthChild { of_rule, .. } => of_rule
        .as_deref()
        .is_some_and(Self::contains_unknown_negation),
      Self::Inside { outer, .. } => outer.contains_unknown_negation(),
      Self::Has { inner, .. } => inner.contains_unknown_negation(),
      Self::Precedes { later, .. } => later.contains_unknown_negation(),
      Self::Follows { former, .. } => former.contains_unknown_negation(),
      Self::Intersect(parts) | Self::Union(parts) => {
        parts.iter().any(Self::contains_unknown_negation)
      }
      Self::All
      | Self::None
      | Self::Unknown
      | Self::Kind(_)
      | Self::RequiredText(_)
      | Self::RequiredSyntaxText(_)
      | Self::RequiredPrefix(_)
      | Self::PatternStructure { .. }
      | Self::Range(_) => false,
    }
  }
}
