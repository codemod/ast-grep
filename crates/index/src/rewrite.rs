//! Safe handoff from indexed coordinates to a fresh editable parse.

use crate::{MatchRecord, content_hash};
use ast_grep_core::matcher::{Matcher, MatcherExt, NodeMatch};
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc};
use thiserror::Error;

/// A stale or no-longer-matching indexed rewrite target.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum RewritePreflightError {
  /// The current source differs from the exact bytes searched in the snapshot.
  #[error("indexed rewrite target is stale because the file content changed")]
  StaleContent,
  /// Fresh parsing and exact matching no longer produce the indexed match range.
  #[error("indexed rewrite target no longer matches on a fresh parse")]
  MatchGone,
}

/// Revalidates an indexed result on a fresh Tree-sitter parse before invoking `action`.
///
/// This is the mutation boundary: indexed CSTs remain immutable, while edit
/// generation receives the live [`NodeMatch`] only after both exact-source hash
/// and exact-rule verification succeed.
pub fn with_revalidated_match<L, M, R>(
  indexed: &MatchRecord,
  live_source: &str,
  language: L,
  matcher: &M,
  action: impl FnOnce(NodeMatch<'_, StrDoc<L>>) -> R,
) -> Result<R, RewritePreflightError>
where
  L: LanguageExt,
  M: Matcher,
{
  if content_hash(live_source) != indexed.coordinates().indexed_content_hash() {
    return Err(RewritePreflightError::StaleContent);
  }
  let expected = indexed.coordinates().byte_range();
  let ast = language.ast_grep(live_source);
  let matched = ast
    .root()
    .dfs()
    .filter_map(|node| matcher.match_node(node))
    .find(|matched| {
      matched.range().start == expected.start() as usize
        && matched.range().end == expected.end() as usize
    })
    .ok_or(RewritePreflightError::MatchGone)?;
  Ok(action(matched))
}
