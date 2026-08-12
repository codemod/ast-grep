use ast_grep_index::{DiscoveryOptions, DiscoverySkip, discover_files};
use std::fs;

#[test]
fn default_discovery_honors_gitignore_hidden_utf8_and_empty_rules() {
  let directory = tempfile::tempdir().unwrap();
  fs::create_dir(directory.path().join(".git")).unwrap();
  fs::write(directory.path().join(".gitignore"), "ignored.ts\n").unwrap();
  fs::write(directory.path().join("kept.ts"), "const kept = 1;").unwrap();
  fs::write(directory.path().join("ignored.ts"), "const ignored = 1;").unwrap();
  fs::write(directory.path().join(".hidden.ts"), "const hidden = 1;").unwrap();
  fs::write(directory.path().join("empty.ts"), "").unwrap();
  fs::write(directory.path().join("unsupported.txt"), "text").unwrap();
  fs::write(directory.path().join("invalid.ts"), [0xff, 0xfe]).unwrap();

  let options = DiscoveryOptions::new([directory.path().to_path_buf()]).unwrap();
  let report = discover_files(&options, |path| {
    path.extension().is_some_and(|extension| extension == "ts")
  })
  .unwrap();
  let names: Vec<_> = report
    .files()
    .iter()
    .map(|file| {
      file
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
    })
    .collect();

  assert_eq!(names, ["kept.ts"]);
  assert_eq!(report.skipped(DiscoverySkip::Empty), 1);
  assert_eq!(report.skipped(DiscoverySkip::Unreadable), 1);
  assert_eq!(report.skipped(DiscoverySkip::UnsupportedLanguage), 1);
}

#[test]
fn override_globs_can_reinclude_ignored_paths() {
  let directory = tempfile::tempdir().unwrap();
  fs::create_dir(directory.path().join(".git")).unwrap();
  fs::write(directory.path().join(".gitignore"), "ignored.ts\n").unwrap();
  fs::write(directory.path().join("ignored.ts"), "const included = 1;").unwrap();
  let options = DiscoveryOptions::new([directory.path().to_path_buf()])
    .unwrap()
    .with_glob("**/ignored.ts");
  let report = discover_files(&options, |_| true).unwrap();
  assert_eq!(report.files().len(), 1);
}
