use ast_grep_config::{
  DeserializeEnv, RuleInspection, SerializableRuleCore, StopByInspection, from_str,
};
use ast_grep_index::{
  FileCandidates, LanguageKey, NodeCandidates, RelationTraversal, compile_rule,
};
use ast_grep_language::TypeScript;

fn matcher(source: &str) -> ast_grep_config::RuleCore {
  let serializable: SerializableRuleCore = from_str(source).expect("rule core should deserialize");
  serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .expect("rule core should compile")
}

fn contains_required_text(candidates: &NodeCandidates) -> bool {
  match candidates {
    NodeCandidates::FromDocuments(documents) => match documents.as_ref() {
      ast_grep_index::DocumentCandidates::FromFiles(files) => {
        matches!(files.as_ref(), FileCandidates::RequiredText(text) if !text.is_empty())
      }
      _ => false,
    },
    NodeCandidates::Intersect(inner) | NodeCandidates::Union(inner) => {
      inner.iter().any(contains_required_text)
    }
    _ => false,
  }
}

#[test]
fn compiled_plan_is_language_bound_and_keeps_the_exact_verifier() {
  let verifier = matcher("rule: { pattern: 'let $A = 1' }");
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert_eq!(plan.language().as_str(), "typescript");
  assert!(std::ptr::eq(plan.verifier(), &verifier));
  assert!(contains_required_text(plan.candidates()));
}

#[test]
fn signature_patterns_do_not_claim_ignored_text_as_required() {
  let verifier = matcher(
    "rule:\n  pattern:\n    context: 'let value = 1'\n    selector: lexical_declaration\n    strictness: signature",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(!contains_required_text(plan.candidates()));
}

#[test]
fn ast_patterns_do_not_claim_ignored_anonymous_text_as_required() {
  let verifier = matcher(
    "rule:\n  pattern:\n    context: 'a === b'\n    selector: binary_expression\n    strictness: ast",
  );
  let inspection = verifier.inspect();

  assert!(matches!(
    inspection.rule(),
    RuleInspection::Pattern { fixed_string, .. }
      if fixed_string.as_deref().is_some_and(|text| text != "===")
  ));
}

#[test]
fn regex_without_a_proven_literal_and_root_constraints_widen() {
  let regex = matcher("rule: { regex: 'foo|bar' }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &regex).candidates(),
    NodeCandidates::Unknown
  ));

  let constrained_root =
    matcher("rule: { pattern: '$A' }\nconstraints:\n  A: { kind: identifier }");
  let plan = compile_rule(LanguageKey::new("typescript"), &constrained_root);
  assert!(plan.verifier_has_constraints());
  assert!(matches!(plan.candidates(), NodeCandidates::All));
}

#[test]
fn utility_references_expand_before_candidate_compilation() {
  let verifier = matcher(
    "rule: { matches: helper }\nutils:\n  helper:\n    all:\n      - { kind: identifier }\n      - { regex: foo }",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(matches!(plan.candidates(), NodeCandidates::Kind(_)));
  let inspection = verifier.inspect();
  assert!(
    matches!(
      inspection.rule(),
      RuleInspection::All(rules)
        if matches!(rules.as_slice(), [RuleInspection::Kind { .. }, RuleInspection::Regex])
    ),
    "unexpected utility inspection: {:?}",
    inspection.rule()
  );
}

#[test]
fn normalized_inspection_preserves_rule_families_without_matcher_access() {
  let verifier = matcher(
    "rule:\n  all:\n    - { pattern: 'let $A = 1' }\n    - { range: { start: { line: 0 }, end: { line: 0 } } }\n    - { nthChild: 1 }\n    - { not: { regex: '^_' } }\n    - has:\n        kind: identifier\n        stopBy: { kind: statement_block }",
  );
  let inspection = verifier.inspect();
  let RuleInspection::All(root) = inspection.rule() else {
    panic!("combined rule should normalize to all");
  };
  assert!(
    root
      .iter()
      .any(|rule| matches!(rule, RuleInspection::Pattern { .. }))
  );
  assert!(
    root
      .iter()
      .any(|rule| matches!(rule, RuleInspection::Range(_)))
  );
  assert!(
    root
      .iter()
      .any(|rule| matches!(rule, RuleInspection::NthChild(_)))
  );
  assert!(
    root
      .iter()
      .any(|rule| matches!(rule, RuleInspection::Not(_)))
  );
  assert!(root.iter().any(|rule| matches!(
    rule,
    RuleInspection::Has(relation)
      if matches!(relation.stop_by, StopByInspection::Rule(_))
  )));
}

#[test]
fn relations_preserve_safe_traversal_for_every_stop_by_shape() {
  let cases = [
    ("neighbor", RelationTraversal::Neighbor),
    ("end", RelationTraversal::Unbounded),
    ("{ kind: statement_block }", RelationTraversal::Unbounded),
  ];
  for relation in ["inside", "has", "precedes", "follows"] {
    for (stop_by, expected) in &cases {
      let verifier = matcher(&format!(
        "rule:\n  pattern: '$A'\n  {relation}:\n    kind: identifier\n    stopBy: {stop_by}"
      ));
      let plan = compile_rule(LanguageKey::new("typescript"), &verifier);
      let traversal = match plan.candidates() {
        NodeCandidates::Inside { traversal, .. }
        | NodeCandidates::Has { traversal, .. }
        | NodeCandidates::Precedes { traversal, .. }
        | NodeCandidates::Follows { traversal, .. } => traversal,
        candidate => panic!("unexpected relation plan: {candidate:?}"),
      };
      assert_eq!(*traversal, *expected, "{relation} with stopBy {stop_by}");
    }
  }
}

#[test]
fn field_constrained_relations_preserve_the_resolved_field_id() {
  for relation in ["inside", "has"] {
    let verifier = matcher(&format!(
      "rule:\n  pattern: '$A'\n  {relation}:\n    kind: identifier\n    field: name"
    ));
    let plan = compile_rule(LanguageKey::new("typescript"), &verifier);
    let field_id = match plan.candidates() {
      NodeCandidates::Inside { field_id, .. } | NodeCandidates::Has { field_id, .. } => field_id,
      candidate => panic!("unexpected field relation plan: {candidate:?}"),
    };
    assert!(field_id.is_some());
  }
}

#[test]
fn negative_rules_never_narrow_but_positive_all_members_still_can() {
  let only_not = matcher("rule: { not: { kind: identifier } }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &only_not).candidates(),
    NodeCandidates::All
  ));

  let positive_and_negative =
    matcher("rule:\n  all:\n    - { kind: identifier }\n    - { not: { regex: '^_' } }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &positive_and_negative).candidates(),
    NodeCandidates::Kind(_)
  ));
}

#[test]
fn range_and_nth_child_keep_typed_node_predicates() {
  let range =
    matcher("rule:\n  range:\n    start: { line: 1, column: 2 }\n    end: { line: 1, column: 5 }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &range).candidates(),
    NodeCandidates::Range(range)
      if range.start.line == 1
        && range.start.column == Some(2)
        && range.end.line == 1
        && range.end.column == Some(5)
  ));

  let nth = matcher("rule:\n  nthChild:\n    position: 2n+1\n    reverse: true");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &nth).candidates(),
    NodeCandidates::NthChild {
      step_size: 2,
      offset: 1,
      reverse: true,
      of_rule: None,
    }
  ));

  let filtered_nth = matcher(
    "rule:\n  nthChild:\n    position: 2n+1\n    reverse: true\n    ofRule: { kind: identifier }",
  );
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &filtered_nth).candidates(),
    NodeCandidates::All
  ));
}

#[test]
fn any_uses_union_and_an_uninspectable_branch_widens_it() {
  let selective = matcher("rule:\n  any:\n    - { kind: identifier }\n    - { kind: string }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &selective).candidates(),
    NodeCandidates::Union(candidates) if candidates.len() == 2
  ));

  let widened = matcher("rule:\n  any:\n    - { kind: identifier }\n    - { regex: 'foo|bar' }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &widened).candidates(),
    NodeCandidates::Unknown
  ));
}
