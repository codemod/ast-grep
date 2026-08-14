use ast_grep_index::{CompletionSummary, LimitKind, SearchMetrics};

fn measured() -> SearchMetrics {
  SearchMetrics {
    candidates_examined: 500,
    matches_emitted: 100,
    eligible_projection_shards: 100,
    projection_shards_with_candidates: 5,
    projection_shards_with_matches: 2,
    projection_node_universe: 100_000,
    projection_candidate_nodes: 500,
    negative_relation_input_nodes: 1_000,
    negative_relation_output_nodes: 100,
    negative_relation_unknown_nodes: 20,
    ..SearchMetrics::default()
  }
}

#[test]
fn exhaustive_completion_reports_normalized_pruning_metrics() {
  let completion = CompletionSummary::exhaustive(measured());

  assert_eq!(
    completion.node_pruning_efficiency(),
    Some(99_500.0 / 99_900.0)
  );
  assert_eq!(completion.shard_pruning_efficiency(), Some(95.0 / 98.0));
  assert_eq!(
    completion.negative_relation_pruning_efficiency(),
    Some(900.0 / 900.0)
  );
  assert_eq!(completion.negative_proof_coverage(), Some(0.98));
  assert_eq!(completion.metrics().candidate_precision(), Some(0.2));
}

#[test]
fn zero_result_queries_still_have_meaningful_pruning_efficiency() {
  let mut metrics = measured();
  metrics.matches_emitted = 0;
  let completion = CompletionSummary::exhaustive(metrics);

  assert_eq!(completion.node_pruning_efficiency(), Some(0.995));
}

#[test]
fn limited_searches_do_not_claim_exact_pruning_efficiency() {
  let completion = CompletionSummary::limited(measured(), LimitKind::Matches, 0, 0);

  assert_eq!(completion.node_pruning_efficiency(), None);
  assert_eq!(completion.shard_pruning_efficiency(), None);
  assert_eq!(completion.negative_relation_pruning_efficiency(), None);
  assert_eq!(completion.negative_proof_coverage(), None);
  assert_eq!(completion.metrics().candidate_precision(), Some(0.2));
}
