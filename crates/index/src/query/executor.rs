use super::planner::{canonical_plan, plan_projection};
use super::{CandidatePlan, SearchReport};
use crate::storage::QueryDocumentMetadata;
use crate::{
  ByteRange, CaptureRecord, CompletionSummary, FileOrdinal, IndexError, IndexedDoc, LabelRecord,
  LanguageKey, LimitKind, MatchCoordinates, MatchRecord, MetavariableValue, NodeOrdinal,
  ParseIdentity, ProjectionAvailability, SearchItem, SearchMetrics, SearchRequest, SnapshotReader,
};
use ast_grep_core::matcher::MatcherExt;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_core::{AstGrep, Node};
use std::collections::{BTreeMap, BTreeSet};

/// Executes compiled rules over a pinned persistent snapshot without reparsing corpus source.
pub struct SearchExecutor<L> {
  reader: SnapshotReader,
  language: L,
  identity: ParseIdentity,
}

impl<L: LanguageExt> SearchExecutor<L> {
  /// Creates an executor for one active language grammar and parse identity.
  pub const fn new(reader: SnapshotReader, language: L, identity: ParseIdentity) -> Self {
    Self {
      reader,
      language,
      identity,
    }
  }

  /// Plans and streams exact matches to `emit`, then returns mandatory completion data.
  ///
  /// The callback is invoked synchronously, so execution cannot outrun a slower
  /// consumer. Search never reparses indexed source: every exact match runs on
  /// an [`IndexedDoc`] reopened from canonical storage.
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
    let documents = self.reader.query_documents(request.language());
    let catalog: BTreeMap<_, _> = documents
      .iter()
      .cloned()
      .map(|metadata| ((metadata.file, metadata.document), metadata))
      .collect();
    let projection_bytes = self.reader.projection_bytes(request.language());
    let availability = match self.reader.read_projection(request.language()) {
      Ok(availability) => availability,
      Err(error) => {
        emit(Err(IndexError::SearchFailure(error.to_string())));
        return SearchReport::new(
          fallback_plan,
          CompletionSummary::failed(SearchMetrics::default(), 1, 0),
        );
      }
    };
    let mut state = ExecutionState::new(request);
    state.check_canceled();
    state.metrics.bytes_touched = projection_bytes;
    if state.bytes_limit_reached() {
      state.stop = Some(StopReason::Limited(LimitKind::BytesTouched));
    }

    let plan = match availability {
      ProjectionAvailability::Available(projection) => {
        let (posting, plan) = match plan_projection(
          request.language().clone(),
          candidate.candidates(),
          &projection,
          request.scope(),
          &snapshot,
        ) {
          Ok(planned) => planned,
          Err(error) => {
            emit(Err(IndexError::SearchFailure(error.to_string())));
            return SearchReport::new(
              fallback_plan,
              CompletionSummary::failed(state.metrics, 1, 0),
            );
          }
        };
        if state.stop.is_none() {
          let mut coordinates = posting.iter().peekable();
          while let Some(first) = coordinates.next() {
            let mut ordinals = vec![first.node()];
            while coordinates.peek().is_some_and(|next| {
              next.file() == first.file() && next.document() == first.document()
            }) {
              ordinals.push(coordinates.next().expect("peeked coordinate").node());
            }
            let Some(metadata) = catalog.get(&(first.file(), first.document())) else {
              state.fail(
                IndexError::SearchFailure("projection references a missing document".into()),
                &mut emit,
              );
              break;
            };
            self.process_document(metadata, Some(&ordinals), candidate, &mut state, &mut emit);
            if state.stop.is_some() {
              break;
            }
          }
        }
        plan
      }
      ProjectionAvailability::Missing => {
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
          for metadata in &documents {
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
      }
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
    if state
      .metrics
      .bytes_touched
      .saturating_add(metadata.encoded_bytes)
      > state.request.limits().max_bytes_touched.unwrap_or(u64::MAX)
    {
      state.stop = Some(StopReason::Limited(LimitKind::BytesTouched));
      return;
    }
    let bytes = match self.reader.read_document(metadata.file, metadata.document) {
      Ok(bytes) => bytes,
      Err(error) => {
        state.fail(IndexError::SearchFailure(error.to_string()), emit);
        return;
      }
    };
    state.metrics.bytes_touched = state
      .metrics
      .bytes_touched
      .saturating_add(bytes.len() as u64);
    let document = match IndexedDoc::open(&bytes, self.language.clone(), &self.identity) {
      Ok(document) => document,
      Err(error) => {
        state.fail(IndexError::SearchFailure(error.to_string()), emit);
        return;
      }
    };
    state.metrics.documents_examined += 1;
    let ast = AstGrep::doc(document);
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
      request_language(state.request),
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

fn request_language(request: &SearchRequest) -> LanguageKey {
  request.language().clone()
}

fn match_record<L: LanguageExt>(
  snapshot: crate::SnapshotId,
  metadata: &QueryDocumentMetadata,
  language: LanguageKey,
  matched: &ast_grep_core::NodeMatch<'_, IndexedDoc<L>>,
) -> Result<MatchRecord, IndexError> {
  let node = matched.get_node();
  let matched_ordinal = node_ordinal(node)?;
  let coordinates = MatchCoordinates::new(
    snapshot,
    metadata.file,
    metadata.file_key,
    metadata.document,
    matched_ordinal,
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
        node_ordinal(node)?,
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
        node_ordinal(&node)?,
        byte_range(&node)?,
      ));
    }
  }
  if let Some(labels) = env.get_labels("secondary") {
    for node in labels {
      record = record.with_label(LabelRecord::new(
        "secondary",
        metadata.document,
        node_ordinal(node)?,
        byte_range(node)?,
      ));
    }
  }
  Ok(record)
}

fn node_ordinal<L: LanguageExt>(node: &Node<'_, IndexedDoc<L>>) -> Result<NodeOrdinal, IndexError> {
  node
    .get_doc()
    .ordinal_for_node_id(node.node_id())
    .ok_or_else(|| IndexError::SearchFailure("matched node is outside its document".into()))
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

  fn bytes_limit_reached(&self) -> bool {
    self.metrics.bytes_touched > self.request.limits().max_bytes_touched.unwrap_or(u64::MAX)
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
