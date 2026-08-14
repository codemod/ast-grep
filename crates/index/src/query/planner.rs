use super::{DocumentCandidates, FileCandidates, NodeCandidates};
use crate::{
  CandidateDomain, FileScope, NodePosting, PlanStep, ProjectionError, ProjectionIndex,
  ProjectionKind, SearchPlan, Snapshot,
};
use std::collections::BTreeSet;

pub(crate) fn plan_projection(
  language: crate::LanguageKey,
  candidates: &NodeCandidates,
  projection: &ProjectionIndex,
  scope: &FileScope,
  snapshot: &Snapshot,
) -> Result<(NodePosting, SearchPlan), ProjectionError> {
  let mut evaluated = top_level_parts(candidates)
    .into_iter()
    .map(|part| {
      let posting = projection.candidate_nodes(part)?;
      Ok((projection_kind(part), posting))
    })
    .collect::<Result<Vec<_>, ProjectionError>>()?;
  evaluated.sort_by_key(|(_, posting)| posting.len());
  let mut postings = evaluated.iter().map(|(_, posting)| posting);
  let mut posting = postings
    .next()
    .cloned()
    .unwrap_or_else(|| projection.all_nodes());
  for next in postings {
    posting = posting.intersection(next)?;
    if posting.is_empty() {
      break;
    }
  }
  scope
    .validate(snapshot)
    .map_err(|_| ProjectionError::DomainMismatch)?;
  let posting = projection.filter_nodes_by_scope(posting, scope)?;
  let files: BTreeSet<_> = posting.iter().map(|coordinate| coordinate.file()).collect();
  let steps = evaluated
    .into_iter()
    .map(|(kind, posting)| PlanStep::new(CandidateDomain::Nodes, kind, posting.len() as u64))
    .collect();
  let plan = SearchPlan::new(language, files.len() as u64, posting.len() as u64, steps);
  Ok((posting, plan))
}

pub(crate) fn canonical_plan(language: crate::LanguageKey, files: u64) -> SearchPlan {
  SearchPlan::new(
    language,
    files,
    u64::MAX,
    vec![PlanStep::new(
      CandidateDomain::Nodes,
      ProjectionKind::CanonicalTraversal,
      u64::MAX,
    )],
  )
}

fn top_level_parts(candidates: &NodeCandidates) -> Vec<&NodeCandidates> {
  match candidates {
    NodeCandidates::Intersect(parts) => parts.iter().collect(),
    _ => vec![candidates],
  }
}

fn projection_kind(candidates: &NodeCandidates) -> ProjectionKind {
  match candidates {
    NodeCandidates::Kind(_) => ProjectionKind::Kind,
    NodeCandidates::RequiredText(_) | NodeCandidates::RequiredSyntaxText(_) => {
      ProjectionKind::TextTrigram
    }
    NodeCandidates::FromDocuments(documents) if has_required_text(documents) => {
      ProjectionKind::TextTrigram
    }
    NodeCandidates::Inside { .. }
    | NodeCandidates::Has { .. }
    | NodeCandidates::Precedes { .. }
    | NodeCandidates::Follows { .. }
    | NodeCandidates::ExcludeExact(_) => ProjectionKind::Structure,
    NodeCandidates::Intersect(parts) | NodeCandidates::Union(parts)
      if parts.iter().any(is_structural) =>
    {
      ProjectionKind::Structure
    }
    _ => ProjectionKind::CanonicalTraversal,
  }
}

fn is_structural(candidate: &NodeCandidates) -> bool {
  matches!(
    candidate,
    NodeCandidates::Inside { .. }
      | NodeCandidates::Has { .. }
      | NodeCandidates::Precedes { .. }
      | NodeCandidates::Follows { .. }
      | NodeCandidates::ExcludeExact(_)
  )
}

fn has_required_text(documents: &DocumentCandidates) -> bool {
  match documents {
    DocumentCandidates::FromFiles(files) => has_file_text(files),
    DocumentCandidates::Intersect(parts) | DocumentCandidates::Union(parts) => {
      parts.iter().any(has_required_text)
    }
    _ => false,
  }
}

fn has_file_text(files: &FileCandidates) -> bool {
  match files {
    FileCandidates::RequiredText(_) => true,
    FileCandidates::Intersect(parts) | FileCandidates::Union(parts) => {
      parts.iter().any(has_file_text)
    }
    _ => false,
  }
}
