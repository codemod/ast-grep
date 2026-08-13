use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{DocumentOrdinal, IndexedDoc, ParseIdentity};
use ast_grep_language::TypeScript;
use std::time::{Duration, Instant};

fn identity() -> ParseIdentity {
  ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32])
}

#[test]
fn wide_root_cst_build_is_linear() {
  let source = "// x\n".repeat(10_000);
  let parsed = TypeScript.ast_grep(&source);

  let started = Instant::now();
  let indexed =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap();
  let elapsed = started.elapsed();

  assert!(indexed.node_count() >= 10_000);
  assert!(
    elapsed < Duration::from_secs(2),
    "wide-root CST construction took {elapsed:?}; indexed child traversal must stay linear"
  );
}
