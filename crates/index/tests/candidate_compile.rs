use ast_grep_config::{
  DeserializeEnv, RuleInspection, SerializableGlobalRule, SerializableRuleCore, StopByInspection,
  from_str,
};
use ast_grep_core::Language;
use ast_grep_index::{
  FileCandidates, LanguageKey, NodeCandidates, RelationTraversal, compile_rule,
};
use ast_grep_language::{Python, TypeScript};

fn matcher(source: &str) -> ast_grep_config::RuleCore {
  let serializable: SerializableRuleCore = from_str(source).expect("rule core should deserialize");
  serializable
    .get_matcher(DeserializeEnv::new(TypeScript))
    .expect("rule core should compile")
}

fn matcher_with_globals(source: &str, globals: &str) -> ast_grep_config::RuleCore {
  let globals: Vec<SerializableGlobalRule<TypeScript>> =
    from_str(globals).expect("global rules should deserialize");
  let globals = DeserializeEnv::parse_global_utils(globals).expect("global rules should compile");
  let serializable: SerializableRuleCore = from_str(source).expect("rule core should deserialize");
  serializable
    .get_matcher(DeserializeEnv::new(TypeScript).with_globals(&globals))
    .expect("rule core should compile")
}

fn contains_required_text(candidates: &NodeCandidates) -> bool {
  fn files_contain_required_text(files: &FileCandidates) -> bool {
    match files {
      FileCandidates::RequiredText(text) => !text.is_empty(),
      FileCandidates::Intersect(parts) | FileCandidates::Union(parts) => {
        parts.iter().any(files_contain_required_text)
      }
      _ => false,
    }
  }
  match candidates {
    NodeCandidates::RequiredText(text) | NodeCandidates::RequiredSyntaxText(text) => {
      !text.is_empty()
    }
    NodeCandidates::PatternStructure { terminals, .. } => {
      terminals.iter().any(|terminal| !terminal.text.is_empty())
    }
    NodeCandidates::FromDocuments(documents) => match documents.as_ref() {
      ast_grep_index::DocumentCandidates::FromFiles(files) => files_contain_required_text(files),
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
fn pattern_compilation_keeps_all_required_terminals() {
  let serializable: SerializableRuleCore = from_str("rule: { pattern: 'import openai' }").unwrap();
  let verifier = serializable
    .get_matcher(DeserializeEnv::new(Python))
    .unwrap();
  let plan = compile_rule(LanguageKey::new("python"), &verifier);
  assert!(matches!(
    plan.candidates(),
    NodeCandidates::PatternStructure { terminals, .. }
      if terminals.iter().any(|terminal| terminal.text == "openai")
  ));
}

#[test]
fn pattern_structure_uses_named_terminals_and_omits_punctuation() {
  let verifier = matcher("rule: { pattern: 'console.log(\"[hello]\", $$$ARGS)' }");
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);
  let NodeCandidates::PatternStructure { terminals, .. } = plan.candidates() else {
    panic!("selective pattern should compile to a structural candidate");
  };

  assert!(terminals.iter().any(|terminal| terminal.text == "console"));
  assert!(terminals.iter().any(|terminal| terminal.text == "[hello]"));
  assert!(
    terminals
      .iter()
      .all(|terminal| ![".", "(", ")", ",", "\""].contains(&terminal.text.as_str()))
  );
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
fn regex_alternatives_compile_to_sound_text_unions_and_constraints_stay_exact() {
  let regex = matcher("rule: { regex: 'foo|bar' }");
  assert!(contains_required_text(
    compile_rule(LanguageKey::new("typescript"), &regex).candidates()
  ));

  let optional = matcher("rule: { regex: '(foo)?' }");
  assert!(!contains_required_text(
    compile_rule(LanguageKey::new("typescript"), &optional).candidates()
  ));

  let constrained_root =
    matcher("rule: { pattern: '$A' }\nconstraints:\n  A: { kind: identifier }");
  let plan = compile_rule(LanguageKey::new("typescript"), &constrained_root);
  assert!(plan.verifier_has_constraints());
  assert!(matches!(plan.candidates(), NodeCandidates::All));
}

#[test]
fn regex_constraint_on_guaranteed_capture_narrows_its_root_subtree() {
  let verifier = matcher(
    "rule:\n  pattern:\n    context: 'class Hi { $METHOD() { $$$_ } }'\n    selector: method_definition\nconstraints:\n  METHOD:\n    regex: ngOnInit|ngOnDestroy",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(plan.verifier_has_constraints());
  let NodeCandidates::Intersect(parts) = plan.candidates() else {
    panic!("root kind and constrained capture text should intersect");
  };
  assert!(parts.iter().any(|part| matches!(
    part,
    NodeCandidates::Union(alternatives)
      if alternatives.iter().all(|alternative| matches!(
        alternative,
        NodeCandidates::RequiredSyntaxText(text)
          if text == "ngOnInit" || text == "ngOnDestroy"
      ))
  )));
}

#[test]
fn constraint_on_capture_missing_from_one_alternative_stays_verifier_only() {
  let verifier = matcher(
    "rule:\n  any:\n    - { pattern: '$METHOD' }\n    - { kind: identifier }\nconstraints:\n  METHOD:\n    regex: ngOnInit|ngOnDestroy",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(!contains_required_text(plan.candidates()));
}

#[test]
fn utility_references_expand_before_candidate_compilation() {
  let verifier = matcher(
    "rule: { matches: helper }\nutils:\n  helper:\n    all:\n      - { kind: identifier }\n      - { regex: foo }",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(matches!(plan.candidates(), NodeCandidates::Intersect(_)));
  let inspection = verifier.inspect();
  assert!(
    matches!(
      inspection.rule(),
      RuleInspection::All(rules)
        if matches!(rules.as_slice(), [RuleInspection::Kind { .. }, RuleInspection::Regex { .. }])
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
  let statement_block = TypeScript.kind_to_id("statement_block");
  let cases = [
    ("neighbor", RelationTraversal::Neighbor),
    ("end", RelationTraversal::Unbounded),
    (
      "{ kind: statement_block }",
      RelationTraversal::UntilKind(statement_block),
    ),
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
fn exact_negated_inside_rule_compiles_to_posting_exclusion() {
  let verifier =
    matcher("rule:\n  kind: identifier\n  not:\n    inside:\n      kind: lexical_declaration");
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);
  let NodeCandidates::Intersect(parts) = plan.candidates() else {
    panic!("root kind and exact exclusion should intersect");
  };

  assert!(parts.iter().any(|part| matches!(
    part,
    NodeCandidates::ExcludeExact(inner)
      if matches!(inner.as_ref(), NodeCandidates::Inside {
        outer,
        traversal: RelationTraversal::Neighbor,
        field_id: None,
      } if matches!(outer.as_ref(), NodeCandidates::Kind(_)))
  )));
}

#[test]
fn only_proven_exact_negative_rules_narrow_candidates() {
  let only_not = matcher("rule: { not: { kind: identifier } }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &only_not).candidates(),
    NodeCandidates::ExcludeExact(inner)
      if matches!(inner.as_ref(), NodeCandidates::Kind(_))
  ));

  let positive_and_negative =
    matcher("rule:\n  all:\n    - { kind: identifier }\n    - { not: { regex: '^_' } }");
  let plan = compile_rule(LanguageKey::new("typescript"), &positive_and_negative);
  let NodeCandidates::Intersect(parts) = plan.candidates() else {
    panic!("unknown negation should stay observable without narrowing");
  };
  assert!(
    parts
      .iter()
      .any(|part| matches!(part, NodeCandidates::Kind(_)))
  );
  assert!(parts.iter().any(|part| matches!(
    part,
    NodeCandidates::ExcludeUnknown(inner)
      if matches!(inner.as_ref(), NodeCandidates::RequiredText(text) if text == "_")
  )));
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
fn any_uses_union_for_kinds_and_regex_text_alternatives() {
  let selective = matcher("rule:\n  any:\n    - { kind: identifier }\n    - { kind: string }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &selective).candidates(),
    NodeCandidates::Union(candidates) if candidates.len() == 2
  ));

  let widened = matcher("rule:\n  any:\n    - { kind: identifier }\n    - { regex: 'foo|bar' }");
  assert!(matches!(
    compile_rule(LanguageKey::new("typescript"), &widened).candidates(),
    NodeCandidates::Union(_)
  ));
}

#[test]
fn repeated_metavariable_captures_compile_to_a_same_text_kind_join() {
  let verifier = matcher(
    "rule:\n  kind: identifier\n  pattern: $MOD\n  inside:\n    stopBy: end\n    kind: program\n    has:\n      kind: import_statement\n      has:\n        stopBy: end\n        kind: import_specifier\n        pattern: $MOD",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert_eq!(plan.text_joins().len(), 1);
  assert_ne!(
    plan.text_joins()[0].root_kind,
    plan.text_joins()[0].related_kind
  );
}

#[test]
fn mutually_exclusive_capture_branches_do_not_compile_a_text_join() {
  let verifier = matcher(
    "rule:\n  kind: identifier\n  any:\n    - { pattern: $A }\n    - has:\n        kind: string\n        pattern: $A",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(plan.text_joins().is_empty());
}

#[test]
fn isolated_stop_rule_captures_do_not_compile_a_text_join() {
  let verifier = matcher(
    "rule:\n  kind: identifier\n  pattern: $A\n  inside:\n    kind: function_declaration\n    stopBy:\n      kind: string\n      pattern: $A",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(plan.text_joins().is_empty());
}

#[test]
fn global_utility_relations_remain_on_the_exact_verifier_path() {
  let verifier = matcher_with_globals(
    "rule: { matches: global-relation }",
    "- id: global-relation\n  language: TypeScript\n  rule:\n    kind: identifier\n    inside: { kind: function_declaration }",
  );
  let plan = compile_rule(LanguageKey::new("typescript"), &verifier);

  assert!(matches!(plan.candidates(), NodeCandidates::Intersect(_)));
  assert!(plan.exact_candidates().is_none());
}
