use ast_grep_index::{
  ByteRange, CancellationToken, CaptureRecord, CompletionStatus, CompletionSummary, ContentHash,
  DocumentOrdinal, FileKey, FileOrdinal, FileScope, FileSet, IndexError, LabelRecord, LanguageKey,
  LimitKind, MatchCoordinates, MatchRecord, MetavariableValue, NodeOrdinal, RepositoryId,
  SearchLimits, SearchMetrics, SearchRequest, Snapshot, SnapshotId,
};

fn snapshot(id: u128, file_count: u32) -> Snapshot {
  Snapshot::new(RepositoryId::new(7), SnapshotId::new(id), file_count)
}

#[test]
fn scope_is_rejected_by_a_different_snapshot() {
  let first = snapshot(1, 4);
  let second = snapshot(2, 4);
  let files = FileSet::new(&first, [FileOrdinal::new(1), FileOrdinal::new(3)]).unwrap();
  let scope = FileScope::include(files);

  assert_eq!(
    scope.validate(&second),
    Err(IndexError::SnapshotMismatch {
      expected: SnapshotId::new(1),
      actual: SnapshotId::new(2),
    })
  );
}

#[test]
fn file_set_rejects_an_ordinal_outside_the_snapshot() {
  let snapshot = snapshot(1, 2);

  assert_eq!(
    FileSet::new(&snapshot, [FileOrdinal::new(2)]),
    Err(IndexError::InvalidFileOrdinal {
      snapshot: SnapshotId::new(1),
      ordinal: FileOrdinal::new(2),
      file_count: 2,
    })
  );
}

#[test]
fn empty_include_selects_no_files() {
  let snapshot = snapshot(1, 3);
  let scope = FileScope::include(FileSet::new(&snapshot, []).unwrap());

  assert!(scope.selects_no_files(&snapshot).unwrap());
  assert!(!scope.contains(&snapshot, FileOrdinal::new(0)).unwrap());
}

#[test]
fn requests_are_language_bound_and_cancellation_and_limits_are_explicit() {
  let snapshot = snapshot(1, 3);
  let cancellation = CancellationToken::new();
  let limits = SearchLimits {
    max_matches: Some(5),
    max_files_examined: Some(2),
    ..SearchLimits::unlimited()
  };
  let request = SearchRequest::new(
    &snapshot,
    LanguageKey::new("typescript"),
    FileScope::all(&snapshot),
  )
  .unwrap()
  .with_limits(limits.clone())
  .with_cancellation(cancellation.clone());

  assert_eq!(request.snapshot(), snapshot.id());
  assert_eq!(request.language().as_str(), "typescript");
  assert_eq!(request.limits(), &limits);
  assert!(!request.cancellation().is_canceled());

  cancellation.cancel();
  assert!(request.cancellation().is_canceled());
}

#[test]
fn completion_status_never_infers_exhaustiveness_from_stream_closure() {
  let metrics = SearchMetrics {
    files_examined: 2,
    candidates_examined: 10,
    matches_emitted: 1,
    ..SearchMetrics::default()
  };

  let exhaustive = CompletionSummary::exhaustive(metrics.clone());
  assert!(exhaustive.is_exhaustive());
  assert_eq!(exhaustive.status(), &CompletionStatus::Exhaustive);

  let canceled = CompletionSummary::canceled(metrics.clone(), 0, 0);
  assert!(!canceled.is_exhaustive());
  assert_eq!(canceled.status(), &CompletionStatus::Canceled);

  let limited = CompletionSummary::limited(metrics.clone(), LimitKind::Matches, 0, 0);
  assert!(!limited.is_exhaustive());
  assert_eq!(
    limited.status(),
    &CompletionStatus::Limited(LimitKind::Matches)
  );

  let failed = CompletionSummary::failed(metrics, 1, 0);
  assert!(!failed.is_exhaustive());
  assert_eq!(failed.status(), &CompletionStatus::Failed);
  assert_eq!(failed.error_count(), 1);
}

#[test]
fn match_record_coordinates_and_owned_transforms_round_trip() {
  let coordinates = MatchCoordinates::new(
    SnapshotId::new(9),
    FileOrdinal::new(2),
    FileKey::new(44),
    DocumentOrdinal::new(1),
    NodeOrdinal::new(12),
    LanguageKey::new("typescript"),
    ByteRange::new(10, 20).unwrap(),
    ContentHash::new([0xAB; 32]),
  );
  let record = MatchRecord::new(coordinates)
    .with_capture(CaptureRecord::new(
      "$A",
      DocumentOrdinal::new(1),
      NodeOrdinal::new(13),
      ByteRange::new(11, 15).unwrap(),
    ))
    .with_label(LabelRecord::new(
      "inside",
      DocumentOrdinal::new(1),
      NodeOrdinal::new(4),
      ByteRange::new(0, 30).unwrap(),
    ))
    .with_transformed_value(MetavariableValue::new("UPPER_A", "OWNED VALUE"));

  let encoded = serde_json::to_vec(&record).unwrap();
  let decoded: MatchRecord = serde_json::from_slice(&encoded).unwrap();

  assert_eq!(decoded, record);
  assert_eq!(decoded.coordinates().file_key(), FileKey::new(44));
  assert_eq!(decoded.transformed_values()[0].value(), "OWNED VALUE");
}
