use ast_grep_core::Doc;
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_index::{DocumentFormatError, DocumentOrdinal, IndexedDoc, ParseIdentity};
use ast_grep_language::{Json, TypeScript};

const VERSION_OFFSET: usize = 8;
const FORMAT_FINGERPRINT_OFFSET: usize = 12;
const SOURCE_LENGTH_OFFSET: usize = 48;
const GRAMMAR_FINGERPRINT_OFFSET: usize = 72;
const SOURCE_HASH_OFFSET: usize = 168;

fn identity() -> ParseIdentity {
  ParseIdentity::new("typescript", [1; 32], [2; 32], [3; 32])
}

fn encoded() -> Vec<u8> {
  let parsed = TypeScript.ast_grep("const value = { answer: 42 };\n");
  IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity())
    .unwrap()
    .encode()
}

#[test]
fn binary_encoding_is_deterministic_and_round_trips() {
  let first = encoded();
  let second = encoded();
  assert_eq!(first, second);

  let reopened = IndexedDoc::open(&first, TypeScript, &identity()).unwrap();
  assert_eq!(reopened.get_source(), "const value = { answer: 42 };\n");
}

#[test]
fn rejects_bad_magic_version_truncation_and_payload_corruption() {
  let bytes = encoded();

  let mut bad_magic = bytes.clone();
  bad_magic[0] ^= 1;
  assert!(matches!(
    IndexedDoc::open(&bad_magic, TypeScript, &identity()),
    Err(DocumentFormatError::BadMagic)
  ));

  let mut bad_version = bytes.clone();
  bad_version[VERSION_OFFSET..VERSION_OFFSET + 2].copy_from_slice(&3u16.to_le_bytes());
  assert!(matches!(
    IndexedDoc::open(&bad_version, TypeScript, &identity()),
    Err(DocumentFormatError::UnsupportedVersion(3))
  ));

  let mut bad_format = bytes.clone();
  bad_format[FORMAT_FINGERPRINT_OFFSET] ^= 1;
  assert!(matches!(
    IndexedDoc::open(&bad_format, TypeScript, &identity()),
    Err(DocumentFormatError::FormatFingerprintMismatch)
  ));

  assert!(matches!(
    IndexedDoc::open(&bytes[..bytes.len() - 1], TypeScript, &identity()),
    Err(DocumentFormatError::Truncated | DocumentFormatError::ChecksumMismatch)
  ));

  let mut corrupted = bytes;
  *corrupted.last_mut().unwrap() ^= 1;
  assert!(matches!(
    IndexedDoc::open(&corrupted, TypeScript, &identity()),
    Err(DocumentFormatError::ChecksumMismatch)
  ));
}

#[test]
fn rejects_source_hash_and_oversized_declared_sections() {
  let bytes = encoded();
  let mut bad_source_hash = bytes.clone();
  bad_source_hash[SOURCE_HASH_OFFSET] ^= 1;
  assert!(matches!(
    IndexedDoc::open(&bad_source_hash, TypeScript, &identity()),
    Err(DocumentFormatError::SourceHashMismatch)
  ));

  let mut oversized = bytes;
  oversized[SOURCE_LENGTH_OFFSET..SOURCE_LENGTH_OFFSET + 8]
    .copy_from_slice(&u64::MAX.to_le_bytes());
  assert!(matches!(
    IndexedDoc::open(&oversized, TypeScript, &identity()),
    Err(DocumentFormatError::LimitExceeded("source bytes"))
  ));
}

#[test]
fn rejects_language_grammar_injection_and_parser_option_mismatches() {
  let bytes = encoded();

  let different_language = ParseIdentity::new("javascript", [1; 32], [2; 32], [3; 32]);
  assert!(matches!(
    IndexedDoc::open(&bytes, TypeScript, &different_language),
    Err(DocumentFormatError::LanguageMismatch { .. })
  ));

  for (identity, label) in [
    (
      ParseIdentity::new("typescript", [9; 32], [2; 32], [3; 32]),
      "grammar",
    ),
    (
      ParseIdentity::new("typescript", [1; 32], [9; 32], [3; 32]),
      "injection configuration",
    ),
    (
      ParseIdentity::new("typescript", [1; 32], [2; 32], [9; 32]),
      "parser options",
    ),
  ] {
    assert_eq!(
      IndexedDoc::open(&bytes, TypeScript, &identity).unwrap_err(),
      DocumentFormatError::ParseIdentityMismatch(label)
    );
  }

  assert!(matches!(
    IndexedDoc::open(&bytes, Json, &identity()),
    Err(DocumentFormatError::GrammarMapping { .. })
  ));
}

#[test]
fn rejects_header_grammar_fingerprint_corruption_before_decoding() {
  let mut bytes = encoded();
  bytes[GRAMMAR_FINGERPRINT_OFFSET] ^= 1;
  assert_eq!(
    IndexedDoc::open(&bytes, TypeScript, &identity()).unwrap_err(),
    DocumentFormatError::ParseIdentityMismatch("grammar")
  );
}

#[test]
fn compact_codec_uses_less_than_twenty_bytes_per_node_excluding_source() {
  let source = "const value = { answer: 42 };\n".repeat(2_000);
  let parsed = TypeScript.ast_grep(&source);
  let document =
    IndexedDoc::from_tree(parsed.root().get_doc(), DocumentOrdinal::new(0), identity()).unwrap();
  let encoded = document.encode();
  let non_source_bytes = encoded.len() - source.len();

  assert!(
    non_source_bytes < document.node_count() * 20,
    "{non_source_bytes} bytes for {} nodes",
    document.node_count()
  );
}
