//! Local repository discovery matching ast-grep's default ignore behavior.

use ignore::{WalkBuilder, overrides::OverrideBuilder};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// The first byte offset that does not fit in the index's unsigned 22-bit domain.
pub const MAX_INDEXED_FILE_BYTES: usize = 1 << 22;

/// Filesystem discovery configuration independent of any language registry.
#[derive(Clone, Debug)]
pub struct DiscoveryOptions {
  roots: Vec<PathBuf>,
  follow_links: bool,
  globs: Vec<String>,
}

impl DiscoveryOptions {
  /// Creates discovery rooted at one or more paths.
  pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, DiscoveryError> {
    let roots: Vec<_> = roots.into_iter().collect();
    if roots.is_empty() {
      return Err(DiscoveryError::NoRoots);
    }
    Ok(Self {
      roots,
      follow_links: false,
      globs: Vec::new(),
    })
  }

  /// Enables or disables following symbolic links.
  pub const fn follow_links(mut self, follow: bool) -> Self {
    self.follow_links = follow;
    self
  }

  /// Adds an override glob using the same syntax and precedence as `.gitignore` rules.
  pub fn with_glob(mut self, glob: impl Into<String>) -> Self {
    self.globs.push(glob.into());
    self
  }
}

/// One supported, non-empty UTF-8 source file yielded by discovery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredFile {
  path: PathBuf,
  source: String,
}

impl DiscoveredFile {
  /// Returns the discovered path.
  pub fn path(&self) -> &Path {
    &self.path
  }

  /// Returns the exact UTF-8 source read from disk.
  pub fn source(&self) -> &str {
    &self.source
  }
}

/// Why a walked file did not enter the indexing corpus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoverySkip {
  /// No registered language accepted the path.
  UnsupportedLanguage,
  /// The file was empty, matching current CLI scan behavior.
  Empty,
  /// The file cannot fit in the index's unsigned 22-bit byte-offset domain.
  Oversized,
  /// The file was not valid UTF-8 or could not be read.
  Unreadable,
  /// The ignore walker reported an entry error.
  WalkError,
}

/// Complete discovered corpus plus explicit skip counts.
#[derive(Clone, Debug, Default)]
pub struct DiscoveryReport {
  files: Vec<DiscoveredFile>,
  skip_counts: [u64; 5],
}

impl DiscoveryReport {
  /// Returns supported files in deterministic path order.
  pub fn files(&self) -> &[DiscoveredFile] {
    &self.files
  }

  /// Returns the number of inputs skipped for one reason.
  pub const fn skipped(&self, reason: DiscoverySkip) -> u64 {
    self.skip_counts[reason as usize]
  }
}

/// A fatal discovery configuration failure.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DiscoveryError {
  /// At least one root is required.
  #[error("repository discovery requires at least one root")]
  NoRoots,
  /// An override glob is invalid.
  #[error("invalid discovery glob: {0}")]
  InvalidGlob(String),
}

/// Discovers the default ast-grep filesystem corpus.
///
/// `supports_path` is supplied by the language adapter so this crate remains
/// independent of the built-in language registry and dynamic language loading.
pub fn discover_files(
  options: &DiscoveryOptions,
  mut supports_path: impl FnMut(&Path) -> bool,
) -> Result<DiscoveryReport, DiscoveryError> {
  let mut roots = options.roots.iter();
  let first = roots.next().ok_or(DiscoveryError::NoRoots)?;
  let mut walker = WalkBuilder::new(first);
  for root in roots {
    walker.add(root);
  }
  let base = std::env::current_dir().unwrap_or_else(|_| first.clone());
  let mut overrides = OverrideBuilder::new(base);
  for glob in &options.globs {
    overrides
      .add(glob)
      .map_err(|error| DiscoveryError::InvalidGlob(error.to_string()))?;
  }
  let overrides = overrides
    .build()
    .map_err(|error| DiscoveryError::InvalidGlob(error.to_string()))?;
  walker
    .follow_links(options.follow_links)
    .hidden(true)
    .parents(true)
    .ignore(true)
    .git_global(true)
    .git_ignore(true)
    .git_exclude(true)
    .overrides(overrides);

  let mut report = DiscoveryReport::default();
  for entry in walker.build() {
    let entry = match entry {
      Ok(entry) => entry,
      Err(_) => {
        report.skip_counts[DiscoverySkip::WalkError as usize] += 1;
        continue;
      }
    };
    if !entry.file_type().is_some_and(|kind| kind.is_file()) {
      continue;
    }
    let path = entry.into_path();
    if !supports_path(&path) {
      report.skip_counts[DiscoverySkip::UnsupportedLanguage as usize] += 1;
      continue;
    }
    if entry_size(&path).is_some_and(|size| size >= MAX_INDEXED_FILE_BYTES as u64) {
      report.skip_counts[DiscoverySkip::Oversized as usize] += 1;
      continue;
    }
    let source = match fs::read_to_string(&path) {
      Ok(source) => source,
      Err(_) => {
        report.skip_counts[DiscoverySkip::Unreadable as usize] += 1;
        continue;
      }
    };
    if source.is_empty() {
      report.skip_counts[DiscoverySkip::Empty as usize] += 1;
      continue;
    }
    if source.len() >= MAX_INDEXED_FILE_BYTES {
      report.skip_counts[DiscoverySkip::Oversized as usize] += 1;
      continue;
    }
    report.files.push(DiscoveredFile { path, source });
  }
  report
    .files
    .sort_by(|left, right| left.path.cmp(&right.path));
  Ok(report)
}

fn entry_size(path: &Path) -> Option<u64> {
  fs::metadata(path).ok().map(|metadata| metadata.len())
}
