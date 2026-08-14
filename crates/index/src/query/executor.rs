use super::planner::{canonical_plan, plan_projection};
use super::{CandidatePlan, SearchReport};
use crate::index::ProjectedDoc;
use crate::storage::QueryDocumentMetadata;
use crate::{
  ByteRange, CaptureRecord, CompletionSummary, DocumentCoordinate, FileOrdinal, IndexError,
  IndexedDoc, LabelRecord, LanguageKey, LimitKind, MatchCoordinates, MatchRecord,
  MetavariableValue, NodeOrdinal, ParseIdentity, PlanStep, ProjectionIndex, ProjectionKind,
  ProjectionRouteIndex, SearchItem, SearchMetrics, SearchPlan, SearchRequest, SnapshotReader,
};
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_core::{AstGrep, Node};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const SHARD_CACHE_CAPACITY: usize = 32;
const DOCUMENT_CACHE_CAPACITY: usize = 512;
type DocumentCache<L> = BTreeMap<(FileOrdinal, crate::DocumentOrdinal), AstGrep<IndexedDoc<L>>>;
type ProjectedDocumentCache<L> =
  BTreeMap<(FileOrdinal, crate::DocumentOrdinal), AstGrep<ProjectedDoc<L>>>;

/// Executes compiled rules over a pinned persistent snapshot without reparsing corpus source.
pub struct SearchExecutor<L: ast_grep_core::Language> {
  reader: SnapshotReader,
  language: L,
  identity: ParseIdentity,
  route_cache: RefCell<Option<Arc<ProjectionRouteIndex>>>,
  shard_cache: RefCell<BTreeMap<(u32, bool), Arc<ProjectionIndex>>>,
  document_cache: RefCell<DocumentCache<L>>,
  projected_document_cache: RefCell<ProjectedDocumentCache<L>>,
  source_cache: RefCell<BTreeMap<FileOrdinal, Arc<String>>>,
}

impl<L: LanguageExt> SearchExecutor<L> {
  /// Creates an executor for one active language grammar and parse identity.
  pub fn new(reader: SnapshotReader, language: L, identity: ParseIdentity) -> Self {
    Self {
      reader,
      language,
      identity,
      route_cache: RefCell::new(None),
      shard_cache: RefCell::new(BTreeMap::new()),
      document_cache: RefCell::new(BTreeMap::new()),
      projected_document_cache: RefCell::new(BTreeMap::new()),
      source_cache: RefCell::new(BTreeMap::new()),
    }
  }

  /// Plans and streams exact matches to `emit`, then returns mandatory completion data.
  ///
  /// The callback is invoked synchronously, so execution cannot outrun a slower
  /// consumer. Search never reparses indexed source. Exact projection plans
  /// emit from graph columns; other plans run `RuleCore` over a source-backed
  /// projected document or an [`IndexedDoc`] fallback.
  pub fn execute(
    &self,
    candidate: &CandidatePlan<'_>,
    request: &SearchRequest,
    mut emit: impl FnMut(SearchItem),
  ) -> SearchReport {
    let fallback_plan = canonical_plan(request.language().clone(), 0);
    if let Err(error) = self.validate(candidate, request) {
      emit(Err(error));
      return SearchReport::new(
        fallback_plan,
        CompletionSummary::failed(SearchMetrics::default(), 1, 0),
      );
    }

    let snapshot = self.reader.snapshot();
    let mut state = ExecutionState::new(request);
    state.check_canceled();
    let projection_records = match self.reader.projection_shards(request.language()) {
      Ok(shards) => shards,
      Err(error) => {
        emit(Err(IndexError::SearchFailure(error.to_string())));
        return SearchReport::new(
          fallback_plan,
          CompletionSummary::failed(SearchMetrics::default(), 1, 0),
        );
      }
    };
    let projection_available = !projection_records.is_empty();
    let route = match self.cached_route(request.language()) {
      Ok(route) => route,
      Err(error) => {
        emit(Err(IndexError::SearchFailure(error.to_string())));
        return SearchReport::new(
          fallback_plan,
          CompletionSummary::failed(SearchMetrics::default(), 1, 0),
        );
      }
    };
    let projection_shards: Vec<_> = if let Some((route, route_bytes)) = route {
      state.charge_bytes(route_bytes);
      route
        .candidate_shards(candidate.candidates())
        .into_iter()
        .filter_map(|shard| {
          projection_records
            .get(shard as usize)
            .cloned()
            .map(|record| (shard, record))
        })
        .collect()
    } else {
      projection_records
        .iter()
        .enumerate()
        .map(|(shard, record)| (shard as u32, record.clone()))
        .collect()
    };
    state.metrics.eligible_projection_shards = projection_records.len() as u64;
    state.metrics.routed_projection_shards = projection_shards.len() as u64;
    let plan = if !projection_available {
      let documents = self.reader.query_documents(request.language());
      state.metrics.catalog_documents_consulted = documents.len() as u64;
      let selected_files: BTreeSet<_> = documents
        .iter()
        .filter(|metadata| {
          request
            .scope()
            .contains(&snapshot, metadata.file)
            .unwrap_or(false)
        })
        .map(|metadata| metadata.file)
        .collect();
      let plan = canonical_plan(request.language().clone(), selected_files.len() as u64);
      if state.stop.is_none() {
        for metadata in documents.iter() {
          if !selected_files.contains(&metadata.file) {
            continue;
          }
          self.process_document(metadata, None, candidate, &mut state, &mut emit);
          if state.stop.is_some() {
            break;
          }
        }
      }
      plan
    } else {
      let include_text = candidate.requires_text_projection();
      let mut estimated_files = 0u64;
      let mut estimated_candidates = 0u64;
      let mut aggregate_steps: Vec<(crate::CandidateDomain, ProjectionKind, u64)> = Vec::new();
      for (shard_id, record) in &projection_shards {
        if state.stop.is_some() {
          break;
        }
        let matches_before_shard = state.metrics.matches_emitted;
        let text_bytes = if include_text {
          record.text_block.byte_len
        } else {
          0
        };
        let shard_bytes = record.graph_block.byte_len.saturating_add(text_bytes);
        if !state.can_touch_bytes(shard_bytes) {
          break;
        }
        let projection = match self.cached_projection(*shard_id, record, include_text) {
          Ok(projection) => projection,
          Err(error) => {
            state.fail(IndexError::SearchFailure(error.to_string()), &mut emit);
            break;
          }
        };
        state.metrics.projection_shards_consulted =
          state.metrics.projection_shards_consulted.saturating_add(1);
        if projection.binding().parse_identity() != Some(&self.identity) {
          state.fail(
            IndexError::SearchFailure(
              "projection parse identity does not match query grammar".into(),
            ),
            &mut emit,
          );
          break;
        }
        state.charge_bytes(shard_bytes);
        state.metrics.projection_graph_bytes_touched = state
          .metrics
          .projection_graph_bytes_touched
          .saturating_add(record.graph_block.byte_len);
        if include_text {
          state.metrics.projection_text_bytes_touched = state
            .metrics
            .projection_text_bytes_touched
            .saturating_add(record.text_block.byte_len);
        }
        let (mut posting, shard_plan, mut planning_metrics) = match plan_projection(
          request.language().clone(),
          candidate.candidates(),
          &projection,
          request.scope(),
          &snapshot,
        ) {
          Ok(planned) => planned,
          Err(error) => {
            state.fail(IndexError::SearchFailure(error.to_string()), &mut emit);
            break;
          }
        };
        estimated_files = estimated_files.saturating_add(shard_plan.estimated_files());
        merge_plan_steps(&mut aggregate_steps, shard_plan.steps());
        for join in candidate.text_joins() {
          let joined = projection.same_text_nodes(join.root_kind, join.related_kind);
          let joined_len = joined.len() as u64;
          posting = match posting.intersection(&joined) {
            Ok(posting) => posting,
            Err(error) => {
              state.fail(IndexError::SearchFailure(error.to_string()), &mut emit);
              break;
            }
          };
          merge_plan_steps(
            &mut aggregate_steps,
            &[PlanStep::new(
              crate::CandidateDomain::Nodes,
              ProjectionKind::TextJoin,
              joined_len,
            )],
          );
        }
        planning_metrics.candidate_nodes = posting.len() as u64;
        state.metrics.projection_node_universe = state
          .metrics
          .projection_node_universe
          .saturating_add(planning_metrics.node_universe);
        state.metrics.projection_candidate_nodes = state
          .metrics
          .projection_candidate_nodes
          .saturating_add(planning_metrics.candidate_nodes);
        state.metrics.negative_relation_input_nodes = state
          .metrics
          .negative_relation_input_nodes
          .saturating_add(planning_metrics.negative_relation_input_nodes);
        state.metrics.negative_relation_output_nodes = state
          .metrics
          .negative_relation_output_nodes
          .saturating_add(planning_metrics.negative_relation_output_nodes);
        state.metrics.negative_relation_unknown_nodes = state
          .metrics
          .negative_relation_unknown_nodes
          .saturating_add(planning_metrics.negative_relation_unknown_nodes);
        if !posting.is_empty() {
          state.metrics.projection_shards_with_candidates = state
            .metrics
            .projection_shards_with_candidates
            .saturating_add(1);
        }
        estimated_candidates = estimated_candidates.saturating_add(posting.len() as u64);

        if let Some(exact_candidates) = candidate.exact_candidates() {
          let mut ranks = posting.ranks().into_iter().peekable();
          while let Some(first_rank) = ranks.next() {
            let Some(first) = projection.node_coordinate_at_rank(first_rank) else {
              state.fail(
                IndexError::SearchFailure("projection rank is outside its node domain".into()),
                &mut emit,
              );
              break;
            };
            state.metrics.catalog_documents_consulted =
              state.metrics.catalog_documents_consulted.saturating_add(1);
            let Some(metadata) = self.reader.query_document(
              request.language(),
              DocumentCoordinate::new(first.file(), first.document()),
            ) else {
              state.fail(
                IndexError::SearchFailure("projection references a missing document".into()),
                &mut emit,
              );
              break;
            };
            self.process_projected_match_rank(
              first_rank,
              &metadata,
              &projection,
              exact_candidates,
              &mut state,
              &mut emit,
            );
            while state.stop.is_none()
              && ranks.peek().is_some_and(|&rank| {
                projection
                  .node_coordinate_at_rank(rank)
                  .is_some_and(|next| {
                    next.file() == first.file() && next.document() == first.document()
                  })
              })
            {
              self.process_projected_match_rank(
                ranks.next().expect("peeked rank"),
                &metadata,
                &projection,
                exact_candidates,
                &mut state,
                &mut emit,
              );
            }
            if state.stop.is_some() {
              break;
            }
          }
          if state.metrics.matches_emitted > matches_before_shard {
            state.metrics.projection_shards_with_matches = state
              .metrics
              .projection_shards_with_matches
              .saturating_add(1);
          }
          continue;
        }

        let mut coordinates = posting.iter().peekable();
        while let Some(first) = coordinates.next() {
          let mut ordinals = vec![first.node()];
          while coordinates
            .peek()
            .is_some_and(|next| next.file() == first.file() && next.document() == first.document())
          {
            ordinals.push(coordinates.next().expect("peeked coordinate").node());
          }
          state.metrics.catalog_documents_consulted =
            state.metrics.catalog_documents_consulted.saturating_add(1);
          let Some(metadata) = self.reader.query_document(
            request.language(),
            DocumentCoordinate::new(first.file(), first.document()),
          ) else {
            state.fail(
              IndexError::SearchFailure("projection references a missing document".into()),
              &mut emit,
            );
            break;
          };
          self.process_projection_document(
            &projection,
            &metadata,
            &ordinals,
            candidate,
            &mut state,
            &mut emit,
          );
          if state.stop.is_some() {
            break;
          }
        }
        if state.metrics.matches_emitted > matches_before_shard {
          state.metrics.projection_shards_with_matches = state
            .metrics
            .projection_shards_with_matches
            .saturating_add(1);
        }
      }
      SearchPlan::new(
        request.language().clone(),
        estimated_files,
        estimated_candidates,
        aggregate_steps
          .into_iter()
          .map(|(domain, projection, candidates)| PlanStep::new(domain, projection, candidates))
          .collect(),
      )
    };
    SearchReport::new(plan, state.completion())
  }

  fn validate(
    &self,
    candidate: &CandidatePlan<'_>,
    request: &SearchRequest,
  ) -> Result<(), IndexError> {
    let snapshot = self.reader.snapshot();
    if request.snapshot() != snapshot.id() {
      return Err(IndexError::SnapshotMismatch {
        expected: request.snapshot(),
        actual: snapshot.id(),
      });
    }
    request.scope().validate(&snapshot)?;
    let expected = request.language();
    for actual in [candidate.language().as_str(), self.identity.language_key()] {
      if actual != expected.as_str() {
        return Err(IndexError::LanguageMismatch {
          expected: expected.clone(),
          actual: LanguageKey::new(actual),
        });
      }
    }
    Ok(())
  }

  fn cached_route(
    &self,
    language: &LanguageKey,
  ) -> Result<Option<(Arc<ProjectionRouteIndex>, u64)>, crate::StorageError> {
    if let Some(route) = self.route_cache.borrow().as_ref() {
      return Ok(Some((Arc::clone(route), 0)));
    }
    let Some((route, bytes)) = self.reader.read_projection_route(language)? else {
      return Ok(None);
    };
    *self.route_cache.borrow_mut() = Some(Arc::clone(&route));
    Ok(Some((route, bytes)))
  }

  fn cached_projection(
    &self,
    shard: u32,
    record: &crate::storage::ProjectionRecord,
    include_text: bool,
  ) -> Result<Arc<ProjectionIndex>, crate::StorageError> {
    let key = (shard, include_text);
    if let Some(projection) = self.shard_cache.borrow().get(&key) {
      return Ok(Arc::clone(projection));
    }
    let projection = Arc::new(self.reader.read_projection_shard(record, include_text)?);
    let mut cache = self.shard_cache.borrow_mut();
    if cache.len() >= SHARD_CACHE_CAPACITY {
      cache.pop_first();
    }
    cache.insert(key, Arc::clone(&projection));
    Ok(projection)
  }

  fn process_document(
    &self,
    metadata: &QueryDocumentMetadata,
    candidates: Option<&[NodeOrdinal]>,
    plan: &CandidatePlan<'_>,
    state: &mut ExecutionState<'_>,
    emit: &mut impl FnMut(SearchItem),
  ) {
    if state.check_canceled() || !state.begin_file(metadata.file) {
      return;
    }
    if !state.can_touch_bytes(metadata.encoded_bytes) {
      return;
    }
    let key = (metadata.file, metadata.document);
    let ast = if let Some(ast) = self.document_cache.borrow().get(&key).cloned() {
      ast
    } else {
      let bytes = match self.reader.read_document(metadata.file, metadata.document) {
        Ok(bytes) => bytes,
        Err(error) => {
          state.fail(IndexError::SearchFailure(error.to_string()), emit);
          return;
        }
      };
      state.charge_bytes(bytes.len() as u64);
      state.metrics.canonical_cst_bytes_touched = state
        .metrics
        .canonical_cst_bytes_touched
        .saturating_add(bytes.len() as u64);
      let document = match IndexedDoc::open_trusted(&bytes, self.language.clone(), &self.identity) {
        Ok(document) => document,
        Err(error) => {
          state.fail(IndexError::SearchFailure(error.to_string()), emit);
          return;
        }
      };
      let ast = AstGrep::doc(document);
      let mut cache = self.document_cache.borrow_mut();
      if cache.len() >= DOCUMENT_CACHE_CAPACITY {
        cache.pop_first();
      }
      cache.insert(key, ast.clone());
      ast
    };
    state.metrics.documents_examined += 1;
    if let Some(candidates) = candidates {
      let root = ast.root();
      let document = root.get_doc();
      for &ordinal in candidates {
        let Some(inner) = document.node_by_ordinal(ordinal) else {
          state.fail(
            IndexError::SearchFailure("candidate ordinal is outside its document".into()),
            emit,
          );
          return;
        };
        self.process_node(ast.adopt(inner), metadata, plan, state, emit);
        if state.stop.is_some() {
          return;
        }
      }
    } else {
      for node in ast.root().dfs() {
        self.process_node(node, metadata, plan, state, emit);
        if state.stop.is_some() {
          return;
        }
      }
    }
  }

  fn process_projection_document(
    &self,
    projection: &Arc<ProjectionIndex>,
    metadata: &QueryDocumentMetadata,
    candidates: &[NodeOrdinal],
    plan: &CandidatePlan<'_>,
    state: &mut ExecutionState<'_>,
    emit: &mut impl FnMut(SearchItem),
  ) {
    if state.check_canceled() || !state.begin_file(metadata.file) {
      return;
    }
    if !state.can_touch_bytes(metadata.source_bytes) {
      return;
    }
    let key = (metadata.file, metadata.document);
    let ast = if let Some(ast) = self.projected_document_cache.borrow().get(&key).cloned() {
      ast
    } else {
      let source = if let Some(source) = self.source_cache.borrow().get(&metadata.file).cloned() {
        source
      } else {
        let bytes = match self
          .reader
          .read_document_source(metadata.file, metadata.document)
        {
          Ok(bytes) => bytes,
          Err(error) => {
            state.fail(IndexError::SearchFailure(error.to_string()), emit);
            return;
          }
        };
        let source = match String::from_utf8(bytes) {
          Ok(source) => Arc::new(source),
          Err(_) => {
            state.fail(
              IndexError::SearchFailure("indexed source is not valid UTF-8".into()),
              emit,
            );
            return;
          }
        };
        state.charge_bytes(source.len() as u64);
        state.metrics.source_bytes_touched = state
          .metrics
          .source_bytes_touched
          .saturating_add(source.len() as u64);
        let mut cache = self.source_cache.borrow_mut();
        if cache.len() >= DOCUMENT_CACHE_CAPACITY {
          cache.pop_first();
        }
        cache.insert(metadata.file, Arc::clone(&source));
        source
      };
      let document = match projection.document_view(
        DocumentCoordinate::new(metadata.file, metadata.document),
        self.language.clone(),
        source,
      ) {
        Ok(document) => document,
        Err(error) => {
          state.fail(IndexError::SearchFailure(error.to_string()), emit);
          return;
        }
      };
      let ast = AstGrep::doc(document);
      let mut cache = self.projected_document_cache.borrow_mut();
      if cache.len() >= DOCUMENT_CACHE_CAPACITY {
        cache.pop_first();
      }
      cache.insert(key, ast.clone());
      ast
    };
    state.metrics.documents_examined += 1;
    let root = ast.root();
    let document = root.get_doc();
    for &ordinal in candidates {
      let Some(inner) = document.node_by_ordinal(ordinal) else {
        state.fail(
          IndexError::SearchFailure("candidate ordinal is outside its document".into()),
          emit,
        );
        return;
      };
      self.process_projected_node(ast.adopt(inner), metadata, plan, state, emit);
      if state.stop.is_some() {
        return;
      }
    }
  }

  fn process_projected_node(
    &self,
    node: Node<'_, ProjectedDoc<L>>,
    metadata: &QueryDocumentMetadata,
    plan: &CandidatePlan<'_>,
    state: &mut ExecutionState<'_>,
    emit: &mut impl FnMut(SearchItem),
  ) {
    if state.check_canceled() || !state.begin_candidate() {
      return;
    }
    let Some(matched) = plan.verifier().match_node(node) else {
      return;
    };
    let record = match projected_match_record(
      self.reader.snapshot().id(),
      metadata,
      state.request.language().clone(),
      &matched,
    ) {
      Ok(record) => record,
      Err(error) => {
        state.fail(error, emit);
        return;
      }
    };
    emit(Ok(record));
    state.metrics.matches_emitted += 1;
    if state.metrics.matches_emitted >= state.request.limits().max_matches.unwrap_or(u64::MAX) {
      state.stop = Some(StopReason::Limited(LimitKind::Matches));
    }
  }

  fn process_projected_match_rank(
    &self,
    rank: u32,
    metadata: &QueryDocumentMetadata,
    projection: &ProjectionIndex,
    candidates: &super::NodeCandidates,
    state: &mut ExecutionState<'_>,
    emit: &mut impl FnMut(SearchItem),
  ) {
    if state.check_canceled() || !state.begin_file(metadata.file) || !state.begin_candidate() {
      return;
    }
    let Some(coordinate) = projection.node_coordinate_at_rank(rank) else {
      state.fail(
        IndexError::SearchFailure("projection rank is outside its node domain".into()),
        emit,
      );
      return;
    };
    let Some(range) = projection.node_range_at_rank(rank) else {
      state.fail(
        IndexError::SearchFailure("projection node has no source range".into()),
        emit,
      );
      return;
    };
    let range = match ByteRange::new(range.start, range.end) {
      Ok(range) => range,
      Err(error) => {
        state.fail(error, emit);
        return;
      }
    };
    let mut record = MatchRecord::new(MatchCoordinates::new(
      self.reader.snapshot().id(),
      metadata.file,
      metadata.file_key,
      metadata.document,
      coordinate.node(),
      state.request.language().clone(),
      range,
      metadata.content_hash,
    ));
    let Some(labels) = projection.exact_relation_label_ranks(candidates, rank) else {
      state.fail(
        IndexError::SearchFailure("exact projection proof did not match its posting".into()),
        emit,
      );
      return;
    };
    for label_rank in labels {
      let Some(label) = projection.node_coordinate_at_rank(label_rank) else {
        state.fail(
          IndexError::SearchFailure("projection label rank is outside its node domain".into()),
          emit,
        );
        return;
      };
      let Some(range) = projection.node_range_at_rank(label_rank) else {
        state.fail(
          IndexError::SearchFailure("projection label has no source range".into()),
          emit,
        );
        return;
      };
      let range = match ByteRange::new(range.start, range.end) {
        Ok(range) => range,
        Err(error) => {
          state.fail(error, emit);
          return;
        }
      };
      record = record.with_label(LabelRecord::new(
        "secondary",
        label.document(),
        label.node(),
        range,
      ));
    }
    emit(Ok(record));
    state.metrics.matches_emitted += 1;
    if state.metrics.matches_emitted >= state.request.limits().max_matches.unwrap_or(u64::MAX) {
      state.stop = Some(StopReason::Limited(LimitKind::Matches));
    }
  }

  fn process_node(
    &self,
    node: Node<'_, IndexedDoc<L>>,
    metadata: &QueryDocumentMetadata,
    plan: &CandidatePlan<'_>,
    state: &mut ExecutionState<'_>,
    emit: &mut impl FnMut(SearchItem),
  ) {
    if state.check_canceled() || !state.begin_candidate() {
      return;
    }
    let Some(matched) = plan.verifier().match_node(node) else {
      return;
    };
    let record = match match_record(
      self.reader.snapshot().id(),
      metadata,
      state.request.language().clone(),
      &matched,
    ) {
      Ok(record) => record,
      Err(error) => {
        state.fail(error, emit);
        return;
      }
    };
    emit(Ok(record));
    state.metrics.matches_emitted += 1;
    if state.metrics.matches_emitted >= state.request.limits().max_matches.unwrap_or(u64::MAX) {
      state.stop = Some(StopReason::Limited(LimitKind::Matches));
    }
  }
}

fn merge_plan_steps(
  aggregate: &mut Vec<(crate::CandidateDomain, ProjectionKind, u64)>,
  steps: &[PlanStep],
) {
  for step in steps {
    if let Some((_, _, candidates)) = aggregate
      .iter_mut()
      .find(|(domain, projection, _)| *domain == step.domain() && projection == step.projection())
    {
      *candidates = candidates.saturating_add(step.estimated_candidates());
    } else {
      aggregate.push((
        step.domain(),
        step.projection().clone(),
        step.estimated_candidates(),
      ));
    }
  }
}

fn match_record<L: LanguageExt>(
  snapshot: crate::SnapshotId,
  metadata: &QueryDocumentMetadata,
  language: LanguageKey,
  matched: &ast_grep_core::NodeMatch<'_, IndexedDoc<L>>,
) -> Result<MatchRecord, IndexError> {
  build_match_record(snapshot, metadata, language, matched, |node| {
    Ok(node.get_inner_node().ordinal())
  })
}

fn projected_match_record<L: LanguageExt>(
  snapshot: crate::SnapshotId,
  metadata: &QueryDocumentMetadata,
  language: LanguageKey,
  matched: &ast_grep_core::NodeMatch<'_, ProjectedDoc<L>>,
) -> Result<MatchRecord, IndexError> {
  build_match_record(snapshot, metadata, language, matched, |node| {
    Ok(node.get_inner_node().ordinal())
  })
}

fn build_match_record<D: ast_grep_core::Doc<Source = String>>(
  snapshot: crate::SnapshotId,
  metadata: &QueryDocumentMetadata,
  language: LanguageKey,
  matched: &ast_grep_core::NodeMatch<'_, D>,
  ordinal: impl Fn(&Node<'_, D>) -> Result<NodeOrdinal, IndexError> + Copy,
) -> Result<MatchRecord, IndexError> {
  let node = matched.get_node();
  let coordinates = MatchCoordinates::new(
    snapshot,
    metadata.file,
    metadata.file_key,
    metadata.document,
    ordinal(node)?,
    language,
    byte_range(node)?,
    metadata.content_hash,
  );
  let env = matched.get_env();
  let mut record = MatchRecord::new(coordinates);
  let mut singles = BTreeSet::new();
  let mut multiples = BTreeSet::new();
  for variable in env.get_matched_variables() {
    match variable {
      MetaVariable::Capture(name, _) => {
        singles.insert(name);
      }
      MetaVariable::MultiCapture(name) => {
        multiples.insert(name);
      }
      MetaVariable::Dropped(_) | MetaVariable::Multiple => {}
    }
  }
  for name in singles {
    if let Some(node) = env.get_match(&name) {
      record = record.with_capture(CaptureRecord::new(
        name.clone(),
        metadata.document,
        ordinal(node)?,
        byte_range(node)?,
      ));
    }
    if let Some(value) = env.get_transformed(&name) {
      let value = String::from_utf8(value.clone())
        .map_err(|_| IndexError::SearchFailure("transformation produced invalid UTF-8".into()))?;
      record = record.with_transformed_value(MetavariableValue::new(name, value));
    }
  }
  for name in multiples {
    if name == "secondary" {
      continue;
    }
    for node in env.get_multiple_matches(&name) {
      record = record.with_capture(CaptureRecord::new(
        name.clone(),
        metadata.document,
        ordinal(&node)?,
        byte_range(&node)?,
      ));
    }
  }
  if let Some(labels) = env.get_labels("secondary") {
    for node in labels {
      record = record.with_label(LabelRecord::new(
        "secondary",
        metadata.document,
        ordinal(node)?,
        byte_range(node)?,
      ));
    }
  }
  Ok(record)
}

fn byte_range<D: ast_grep_core::Doc>(node: &Node<'_, D>) -> Result<ByteRange, IndexError> {
  let range = node.range();
  let start = u32::try_from(range.start)
    .map_err(|_| IndexError::SearchFailure("node range exceeds persistent format".into()))?;
  let end = u32::try_from(range.end)
    .map_err(|_| IndexError::SearchFailure("node range exceeds persistent format".into()))?;
  ByteRange::new(start, end)
}

struct ExecutionState<'a> {
  request: &'a SearchRequest,
  metrics: SearchMetrics,
  files_seen: BTreeSet<FileOrdinal>,
  stop: Option<StopReason>,
  error_count: u64,
}

impl<'a> ExecutionState<'a> {
  fn new(request: &'a SearchRequest) -> Self {
    let mut state = Self {
      request,
      metrics: SearchMetrics::default(),
      files_seen: BTreeSet::new(),
      stop: None,
      error_count: 0,
    };
    if request.limits().max_matches == Some(0) {
      state.stop = Some(StopReason::Limited(LimitKind::Matches));
    }
    state
  }

  fn check_canceled(&mut self) -> bool {
    if self.request.cancellation().is_canceled() {
      self.stop = Some(StopReason::Canceled);
      true
    } else {
      false
    }
  }

  fn can_touch_bytes(&mut self, bytes: u64) -> bool {
    if self.metrics.bytes_touched.saturating_add(bytes)
      > self.request.limits().max_bytes_touched.unwrap_or(u64::MAX)
    {
      if self.stop.is_none() {
        self.stop = Some(StopReason::Limited(LimitKind::BytesTouched));
      }
      false
    } else {
      self.stop.is_none()
    }
  }

  fn charge_bytes(&mut self, bytes: u64) -> bool {
    self.metrics.bytes_touched = self.metrics.bytes_touched.saturating_add(bytes);
    if self.metrics.bytes_touched > self.request.limits().max_bytes_touched.unwrap_or(u64::MAX) {
      if self.stop.is_none() {
        self.stop = Some(StopReason::Limited(LimitKind::BytesTouched));
      }
      false
    } else {
      self.stop.is_none()
    }
  }

  fn begin_file(&mut self, file: FileOrdinal) -> bool {
    if self.files_seen.contains(&file) {
      return true;
    }
    if self.metrics.files_examined >= self.request.limits().max_files_examined.unwrap_or(u64::MAX) {
      self.stop = Some(StopReason::Limited(LimitKind::FilesExamined));
      return false;
    }
    self.files_seen.insert(file);
    self.metrics.files_examined += 1;
    true
  }

  fn begin_candidate(&mut self) -> bool {
    if self.metrics.candidates_examined
      >= self
        .request
        .limits()
        .max_candidates_examined
        .unwrap_or(u64::MAX)
    {
      self.stop = Some(StopReason::Limited(LimitKind::CandidatesExamined));
      return false;
    }
    self.metrics.candidates_examined += 1;
    true
  }

  fn fail(&mut self, error: IndexError, emit: &mut impl FnMut(SearchItem)) {
    emit(Err(error));
    self.error_count += 1;
    self.stop = Some(StopReason::Failed);
  }

  fn completion(self) -> CompletionSummary {
    match self.stop {
      None => CompletionSummary::exhaustive(self.metrics),
      Some(StopReason::Canceled) => CompletionSummary::canceled(self.metrics, self.error_count, 0),
      Some(StopReason::Limited(limit)) => {
        CompletionSummary::limited(self.metrics, limit, self.error_count, 0)
      }
      Some(StopReason::Failed) => CompletionSummary::failed(self.metrics, self.error_count, 0),
    }
  }
}

#[derive(Clone, Copy)]
enum StopReason {
  Canceled,
  Limited(LimitKind),
  Failed,
}
