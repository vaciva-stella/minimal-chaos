//! Bulk import of a pre-existing directory tree into a ChAOS store.
//!
//! Files are classified as:
//!
//! | Class         | Condition                                  | Action              |
//! |---------------|--------------------------------------------|---------------------|
//! | **ingested**  | read-only, not yet in the store            | hashed + stored     |
//! | **duplicate** | read-only, content already in the store    | counted, skipped    |
//! | **skipped**   | writable (mutable) file                    | not touched         |
//! | **error**     | any I/O failure                            | reported, continued |
//!
//! Directories and symlinks are silently traversed/ignored.
//!
//! Progress is printed to stdout as files are processed.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::hash::ContentHash;
use crate::store::ObjectStore;

/// Outcome for a single file during a bulk import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOutcome {
    /// File was hashed and added to the store.
    Ingested { path: PathBuf, hash: ContentHash },
    /// File's content was already present; no write needed.
    Duplicate { path: PathBuf, hash: ContentHash },
    /// File is writable and was not imported (mutable content is untrusted).
    Skipped { path: PathBuf },
    /// An error occurred; the file was skipped.
    Error { path: PathBuf, message: String },
}

/// Aggregate statistics from [`import_tree`].
#[derive(Debug, Default, Clone)]
pub struct ImportSummary {
    pub ingested:   u64,
    pub duplicates: u64,
    pub skipped:    u64,
    pub errors:     u64,
    pub bytes_stored: u64,
}

impl ImportSummary {
    pub fn total_files(&self) -> u64 {
        self.ingested + self.duplicates + self.skipped + self.errors
    }

    /// Print a human-readable summary to `out`.
    pub fn print(&self, out: &mut dyn Write) {
        let _ = writeln!(out, "── import summary ────────────────────");
        let _ = writeln!(out, "  ingested:   {:>8}", self.ingested);
        let _ = writeln!(out, "  duplicates: {:>8}", self.duplicates);
        let _ = writeln!(out, "  skipped:    {:>8}  (writable files)", self.skipped);
        let _ = writeln!(out, "  errors:     {:>8}", self.errors);
        let _ = writeln!(out, "  total:      {:>8}", self.total_files());
        let _ = writeln!(out, "  bytes stored: {}", fmt_bytes(self.bytes_stored));
        let _ = writeln!(out, "──────────────────────────────────────");
    }
}

/// Recursively import every read-only file under `dir` into `store`.
///
/// Progress lines are written to `stdout`.  Errors are non-fatal: they are
/// reported and counted, but the walk continues.
///
/// Returns a [`ImportSummary`] and the per-file outcomes.
pub fn import_tree(
    dir: impl AsRef<Path>,
    store: &ObjectStore,
    stdout: &mut dyn Write,
) -> Result<(ImportSummary, Vec<FileOutcome>)> {
    let dir = dir.as_ref();
    let mut summary = ImportSummary::default();
    let mut outcomes = Vec::new();

    walk(dir, &mut |path: &Path| {
        let outcome = process_file(path, store);
        match &outcome {
            FileOutcome::Ingested { path, hash } => {
                summary.ingested += 1;
                if let Ok(meta) = fs::metadata(path) {
                    summary.bytes_stored += meta.len();
                }
                let _ = writeln!(stdout, "  ingested   {} → {}", path.display(), hash);
            }
            FileOutcome::Duplicate { path, hash } => {
                summary.duplicates += 1;
                let _ = writeln!(stdout, "  duplicate  {} ({})", path.display(), &hash.to_hex()[..12]);
            }
            FileOutcome::Skipped { path } => {
                summary.skipped += 1;
                let _ = writeln!(stdout, "  skipped    {} (writable)", path.display());
            }
            FileOutcome::Error { path, message } => {
                summary.errors += 1;
                let _ = writeln!(stdout, "  error      {}: {}", path.display(), message);
            }
        }
        outcomes.push(outcome);
    });

    Ok((summary, outcomes))
}

// ── Private helpers ───────────────────────────────────────────────────────────

fn process_file(path: &Path, store: &ObjectStore) -> FileOutcome {
    // Check permissions first — skip writable files.
    let meta = match fs::metadata(path) {
        Err(e) => return FileOutcome::Error { path: path.to_path_buf(), message: e.to_string() },
        Ok(m) => m,
    };

    let mode = meta.permissions().mode();
    let is_writable = mode & 0o200 != 0; // owner write bit
    if is_writable {
        return FileOutcome::Skipped { path: path.to_path_buf() };
    }

    // Hash the file to check for duplicates before writing.
    let file = match fs::File::open(path) {
        Err(e) => return FileOutcome::Error { path: path.to_path_buf(), message: e.to_string() },
        Ok(f) => f,
    };

    let hash = match ContentHash::of_reader(file) {
        Err(e) => return FileOutcome::Error { path: path.to_path_buf(), message: e.to_string() },
        Ok(h) => h,
    };

    if store.contains(&hash) {
        return FileOutcome::Duplicate { path: path.to_path_buf(), hash };
    }

    // Re-open to actually store it.
    let file = match fs::File::open(path) {
        Err(e) => return FileOutcome::Error { path: path.to_path_buf(), message: e.to_string() },
        Ok(f) => f,
    };

    match store.write_reader(file) {
        Ok(h) => FileOutcome::Ingested { path: path.to_path_buf(), hash: h },
        Err(e) => FileOutcome::Error { path: path.to_path_buf(), message: e.to_string() },
    }
}

/// Depth-first walk; calls `cb` for every regular file.
fn walk(dir: &Path, cb: &mut impl FnMut(&Path)) {
    let rd = match fs::read_dir(dir) {
        Err(_) => return,
        Ok(r) => r,
    };
    for entry in rd.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => walk(&path, cb),
            Ok(ft) if ft.is_file() => cb(&path),
            _ => {} // symlinks and other special files are ignored
        }
    }
}

fn fmt_bytes(n: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;
    use crate::store::ObjectStore;

    fn make_file(dir: &Path, name: &str, content: &[u8], writable: bool) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        let mode = if writable { 0o644 } else { 0o444 };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn ingests_readonly_files() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let store = ObjectStore::open(dst.path()).unwrap();

        make_file(src.path(), "a.txt", b"alpha", false);
        make_file(src.path(), "b.txt", b"beta",  false);

        let mut out = Vec::new();
        let (summary, _) = import_tree(src.path(), &store, &mut out).unwrap();
        assert_eq!(summary.ingested, 2);
        assert_eq!(summary.skipped, 0);
    }

    #[test]
    fn skips_writable_files() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let store = ObjectStore::open(dst.path()).unwrap();

        make_file(src.path(), "mutable.txt", b"data", true);

        let mut out = Vec::new();
        let (summary, outcomes) = import_tree(src.path(), &store, &mut out).unwrap();
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.ingested, 0);
        assert!(matches!(outcomes[0], FileOutcome::Skipped { .. }));
    }

    #[test]
    fn detects_duplicates() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let store = ObjectStore::open(dst.path()).unwrap();

        // Pre-load the content.
        store.write_bytes(b"dup content").unwrap();
        make_file(src.path(), "dup.txt", b"dup content", false);

        let mut out = Vec::new();
        let (summary, outcomes) = import_tree(src.path(), &store, &mut out).unwrap();
        assert_eq!(summary.duplicates, 1);
        assert_eq!(summary.ingested, 0);
        assert!(matches!(outcomes[0], FileOutcome::Duplicate { .. }));
    }

    #[test]
    fn mixed_directory() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let store = ObjectStore::open(dst.path()).unwrap();

        // Pre-store one to get a duplicate.
        store.write_bytes(b"already here").unwrap();

        make_file(src.path(), "new.txt",      b"brand new",    false);
        make_file(src.path(), "dup.txt",      b"already here", false);
        make_file(src.path(), "writable.txt", b"mutable",      true);

        let mut out = Vec::new();
        let (summary, _) = import_tree(src.path(), &store, &mut out).unwrap();
        assert_eq!(summary.ingested,   1);
        assert_eq!(summary.duplicates, 1);
        assert_eq!(summary.skipped,    1);
        assert_eq!(summary.errors,     0);
    }

    #[test]
    fn summary_print() {
        let s = ImportSummary { ingested: 10, duplicates: 3, skipped: 2, errors: 1, bytes_stored: 2048 };
        let mut out = Vec::new();
        s.print(&mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("ingested"));
        assert!(text.contains("2.0 KiB"));
    }
}
