//! Content-addressable object store, and `.chaos` directory discovery.
//!
//! ## Directory layout
//!
//! ```text
//! <namespace-root>/           ← ordinary directory; files here are "names"
//!   .chaos/                   ← store directory
//!     objects/<ab>/<62>       ← content-addressed objects
//!     lost+found/
//!       mismatch/             — content no longer matches filename hash
//!       removed/              — removed while still referenced (nlink > 1)
//!     .staged-<pid>-<n>       ← transient staging files
//! ```
//!
//! ## Permissions
//!
//! ChAOS is agnostic to file permissions.  Objects are created with the
//! process's default umask and left alone.  Integrity is guaranteed by the
//! hash, not by access bits.
//!
//! ## Write path
//!
//! ```text
//! write_bytes / write_reader
//!   └─ staged_file()         — temp file inside .chaos/
//!      └─ write_staged(staged)
//!           1. hash staged
//!           2. find_or_restore(hash) — already present? discard staged
//!           3. create prefix dir
//!           4. rename staged → objects/<ab>/<62>
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};
use crate::hash::ContentHash;
use crate::hash_store::HashStore;

// ── Constants ─────────────────────────────────────────────────────────────────

pub const STORE_DIR: &str = ".chaos";

// ── Discovery ─────────────────────────────────────────────────────────────────

/// Walk up from `start` to find the nearest `.chaos` directory.
/// Returns `(chaos_dir, namespace_root)` or an error.
pub(crate) fn find_chaos_dir(start: &Path) -> Result<(PathBuf, PathBuf)> {
    let mut dir = start.canonicalize().map_err(|e| Error::io(start, e))?;
    loop {
        let candidate = dir.join(STORE_DIR);
        if candidate.is_dir() {
            return Ok((candidate, dir));
        }
        match dir.parent() {
            Some(p) => dir = p.to_path_buf(),
            None => return Err(Error::io(
                start,
                std::io::Error::new(std::io::ErrorKind::NotFound,
                    format!("no {STORE_DIR} directory found in hierarchy")))),
        }
    }
}

/// Find all `.chaos` subdirectories nested below `root` using find(1).
pub(crate) fn find_nested_stores(root: &Path) -> Vec<PathBuf> {
    use std::process::{Command, Stdio};
    let Ok(output) = Command::new("find")
        .arg(root)
        .args(["-mindepth", "2", "-name", STORE_DIR, "-type", "d", "-print0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output() else { return Vec::new(); };
    output.stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| PathBuf::from(String::from_utf8_lossy(s).as_ref()))
        .collect()
}

// ── ObjectStore ───────────────────────────────────────────────────────────────

pub struct ObjectStore {
    /// `.chaos/objects/`
    objects:  HashStore,
    /// `.chaos/lost+found/mismatch/`
    mismatch: HashStore,
    /// `.chaos/lost+found/removed/`
    removed:  HashStore,
    /// `.chaos/` — staging files live here, sibling to `objects/`
    chaos_dir: PathBuf,
}

impl ObjectStore {
    pub fn open(chaos_dir: impl AsRef<Path>) -> Result<Self> {
        let chaos_dir = chaos_dir.as_ref();
        let laf = chaos_dir.join("lost+found");
        Ok(ObjectStore {
            objects:   HashStore::open(chaos_dir.join("objects"))?,
            mismatch:  HashStore::open(laf.join("mismatch"))?,
            removed:   HashStore::open(laf.join("removed"))?,
            chaos_dir: chaos_dir.to_path_buf(),
        })
    }

    // ── Path helpers ──────────────────────────────────────────────────────────

    pub fn object_path(&self, hash: &ContentHash) -> PathBuf {
        self.objects.path(hash)
    }

    pub fn root(&self) -> &Path { self.objects.root() }

    // ── Queries ───────────────────────────────────────────────────────────────

    pub fn contains(&self, hash: &ContentHash) -> bool {
        self.objects.contains(hash)
    }

    pub fn open_object(&self, hash: &ContentHash) -> Result<File> {
        let path = self.object_path(hash);
        File::open(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound { Error::NotFound(hash.to_hex()) }
            else { Error::io(&path, e) }
        })
    }

    pub fn read_bytes(&self, hash: &ContentHash) -> Result<Vec<u8>> {
        let mut f = self.open_object(hash)?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).map_err(|e| Error::io(self.object_path(hash), e))?;
        Ok(buf)
    }

    // ── Writes ────────────────────────────────────────────────────────────────

    /// Copy `data` into a staging file inside `.chaos/`.  No hashing yet.
    pub fn stage_bytes(&self, data: &[u8]) -> Result<PathBuf> {
        let (staged, mut w) = self.staged_file()?;
        w.write_all(data).map_err(|e| Error::io(&staged, e))?;
        w.flush().map_err(|e| Error::io(&staged, e))?;
        Ok(staged)
    }

    /// Copy `reader` into a staging file inside `.chaos/`.  No hashing yet.
    pub fn stage_reader(&self, reader: impl Read) -> Result<PathBuf> {
        let (staged, w) = self.staged_file()?;
        stream_to_file(reader, w, &staged)?;
        Ok(staged)
    }

    /// Hash a staged file and rename it into `objects/`.
    ///
    /// Returns `(hash, is_new)` where `is_new` is true only if this object
    /// was not already present in the store.  If the object already existed
    /// (including via restoration from quarantine), the staged file is
    /// discarded and `is_new` is false.
    pub fn ingest_staged(&self, staged: PathBuf) -> Result<(ContentHash, bool)> {
        let hash = {
            let f = File::open(&staged).map_err(|e| Error::io(&staged, e))?;
            ContentHash::of_reader(f).map_err(|e| Error::io(&staged, e))?
        };

        if self.find_or_restore(&hash)? {
            fs::remove_file(&staged).ok();
            return Ok((hash, false));
        }

        let dest = self.object_path(&hash);
        let dir  = self.objects.prefix_dir(&hash);
        fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;

        match fs::rename(&staged, &dest) {
            Ok(()) => Ok((hash, true)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists || dest.exists() => {
                fs::remove_file(&staged).ok();
                Ok((hash, false))
            }
            Err(e) => {
                fs::remove_file(&staged).ok();
                Err(Error::io(&dest, e))
            }
        }
    }

    /// Convenience: stage bytes and ingest in one call.
    pub fn write_bytes(&self, data: &[u8]) -> Result<ContentHash> {
        let staged = self.stage_bytes(data)?;
        Ok(self.ingest_staged(staged)?.0)
    }

    /// Convenience: stage a reader and ingest in one call.
    pub fn write_reader(&self, reader: impl Read) -> Result<ContentHash> {
        let staged = self.stage_reader(reader)?;
        Ok(self.ingest_staged(staged)?.0)
    }

    // ── Removal ───────────────────────────────────────────────────────────────

    /// Remove an object.
    ///
    /// - `nlink == 1`: no other references — hard-delete.
    /// - `nlink > 1`: names still point here — move to `removed/` so those
    ///   hard links keep working while the object is absent from `objects/`.
    ///
    /// Returns `true` if fully deleted, `false` if moved to `removed/`.
    pub fn remove_object(&self, hash: &ContentHash) -> Result<bool> {
        let path = self.object_path(hash);
        let meta = fs::metadata(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound { Error::NotFound(hash.to_hex()) }
            else { Error::io(&path, e) }
        })?;

        if meta.nlink() == 1 {
            fs::remove_file(&path).map_err(|e| Error::io(&path, e))?;
            Ok(true)
        } else {
            self.removed.mv(&path, hash)?;
            Ok(false)
        }
    }

    // ── Quarantine ────────────────────────────────────────────────────────────

    /// Move `src` to `mismatch/` — content no longer matches its hash.
    pub fn quarantine_mismatch(&self, hash: &ContentHash, src: &Path) -> Result<()> {
        self.mismatch.mv(src, hash)
    }

    // ── Private ───────────────────────────────────────────────────────────────

    fn staged_file(&self) -> Result<(PathBuf, BufWriter<File>)> {
        static CTR: AtomicU64 = AtomicU64::new(0);
        let name = format!(".staged-{}-{}", std::process::id(), CTR.fetch_add(1, Ordering::Relaxed));
        let path = self.chaos_dir.join(name);
        let f = OpenOptions::new().write(true).create_new(true).open(&path)
            .map_err(|e| Error::io(&path, e))?;
        Ok((path, BufWriter::new(f)))
    }

    fn find_or_restore(&self, hash: &ContentHash) -> Result<bool> {
        if self.objects.contains(hash) {
            return Ok(true);
        }

        let dest = self.object_path(hash);
        let quarantines = [&self.removed, &self.mismatch];
        let mut restored = false;

        for store in quarantines {
            let src = store.path(hash);
            if !src.exists() { continue; }

            if !restored {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
                }
                fs::rename(&src, &dest).map_err(|e| Error::io(&dest, e))?;
                restored = true;
            } else {
                store.remove(hash)?;
            }
        }

        Ok(restored)
    }
}

fn stream_to_file(mut reader: impl Read, mut writer: BufWriter<File>, staged: &Path) -> Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| Error::io(staged, e))?;
        if n == 0 { break; }
        writer.write_all(&buf[..n]).map_err(|e| Error::io(staged, e))?;
    }
    writer.flush().map_err(|e| Error::io(staged, e))?;
    Ok(())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup() -> (TempDir, ObjectStore) {
        let d = TempDir::new().unwrap();
        let store = crate::chaos_store::Store::find_or_create_at(d.path());
        (d, store.objects)
    }

    // ── discovery ─────────────────────────────────────────────────────────

    #[test]
    fn find_chaos_dir_walks_up() {
        let d = TempDir::new().unwrap();
        let chaos = d.path().join(STORE_DIR);
        fs::create_dir(&chaos).unwrap();
        let (found, ns_root) = find_chaos_dir(d.path()).unwrap();
        assert_eq!(found, chaos);
        assert_eq!(ns_root, d.path().canonicalize().unwrap());
        let sub = d.path().join("a/b/c");
        fs::create_dir_all(&sub).unwrap();
        let (found2, _) = find_chaos_dir(&sub).unwrap();
        assert_eq!(found2, chaos);
    }

    #[test]
    fn find_chaos_dir_fails_when_absent() {
        let d = TempDir::new().unwrap();
        assert!(find_chaos_dir(d.path()).is_err());
    }

    #[test]
    fn find_nested_stores_finds_children() {
        let d = TempDir::new().unwrap();
        let nested = d.path().join("sub").join(STORE_DIR);
        fs::create_dir_all(&nested).unwrap();
        let found = find_nested_stores(d.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], nested);
    }

    // ── object store ──────────────────────────────────────────────────────

    #[test] fn write_and_read() {
        let (_d, s) = setup();
        let h = s.write_bytes(b"hello").unwrap();
        assert_eq!(s.read_bytes(&h).unwrap(), b"hello");
    }

    #[test] fn write_bytes_and_reader_agree() {
        let (_d, s) = setup();
        let data = b"same content";
        let h1 = s.write_bytes(data).unwrap();
        let _ = s.remove_object(&h1);
        let h2 = s.write_reader(data.as_slice()).unwrap();
        assert_eq!(h1, h2);
    }

    #[test] fn idempotent() {
        let (_d, s) = setup();
        assert_eq!(s.write_bytes(b"same").unwrap(), s.write_bytes(b"same").unwrap());
    }

    #[test] fn streaming_write() {
        let (_d, s) = setup();
        let h = s.write_reader(b"streaming data".as_slice()).unwrap();
        assert_eq!(s.read_bytes(&h).unwrap(), b"streaming data");
    }

    #[test] fn not_found() {
        let (_d, s) = setup();
        let h = ContentHash::of_bytes(b"absent");
        assert!(matches!(s.open_object(&h), Err(crate::Error::NotFound(_))));
    }

    #[test] fn remove_sole_reference_deletes() {
        let (_d, s) = setup();
        let h = s.write_bytes(b"solo").unwrap();
        assert!(s.remove_object(&h).unwrap());
        assert!(!s.contains(&h));
    }

    #[test] fn remove_with_references_quarantines() {
        let (d, s) = setup();
        let h = s.write_bytes(b"referenced").unwrap();
        let extra = d.path().join("extra_link");
        fs::hard_link(s.object_path(&h), &extra).unwrap();
        assert!(!s.remove_object(&h).unwrap());
        assert!(!s.object_path(&h).exists());
        assert!(s.removed.contains(&h));
    }

    #[test] fn write_after_remove_restores() {
        let (d, s) = setup();
        let h = s.write_bytes(b"restore me").unwrap();
        let extra = d.path().join("xlink");
        fs::hard_link(s.object_path(&h), &extra).unwrap();
        s.remove_object(&h).unwrap();
        assert!(s.removed.contains(&h));
        let h2 = s.write_bytes(b"restore me").unwrap();
        assert_eq!(h, h2);
        assert!(s.contains(&h));
        assert!(!s.removed.contains(&h));
    }

    #[test] fn write_after_mismatch_quarantine_restores() {
        let (_d, s) = setup();
        let data = b"correct content";
        let h = s.write_bytes(data).unwrap();
        let obj = s.object_path(&h);
        s.quarantine_mismatch(&h, &obj).unwrap();
        assert!(!s.contains(&h));
        let h2 = s.write_bytes(data).unwrap();
        assert_eq!(h, h2);
        assert!(s.contains(&h));
        assert!(!s.mismatch.contains(&h));
    }

    #[test] fn no_staged_files_left_behind() {
        let (_d, s) = setup();
        s.write_bytes(b"clean").unwrap();
        s.write_reader(b"also clean".as_slice()).unwrap();
        let leftover: Vec<_> = fs::read_dir(s.objects.root().parent().unwrap()).unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".staged-"))
            .collect();
        assert!(leftover.is_empty(), "staged files left behind: {leftover:?}");
    }

    #[test] fn deleting_chaos_preserves_namespace_files() {
        use std::os::unix::fs::MetadataExt;
        let d = TempDir::new().unwrap();
        let cs = crate::chaos_store::Store::find_or_create_at(d.path());
        let hash = cs.objects.write_bytes(b"user content").unwrap();
        cs.namespace.ln(&cs.objects, &hash, "myfile.txt").unwrap();
        let name_file = d.path().join("myfile.txt");
        assert_eq!(fs::metadata(&name_file).unwrap().nlink(), 2);
        fs::remove_dir_all(&cs.chaos_dir).unwrap();
        assert!(name_file.exists());
        assert_eq!(fs::read(&name_file).unwrap(), b"user content");
        assert_eq!(fs::metadata(&name_file).unwrap().nlink(), 1);
    }

    #[test] fn deleting_chaos_loses_orphaned_objects() {
        let d = TempDir::new().unwrap();
        let cs = crate::chaos_store::Store::find_or_create_at(d.path());
        let hash = cs.objects.write_bytes(b"orphan").unwrap();
        let obj_path = cs.objects.object_path(&hash);
        fs::remove_dir_all(&cs.chaos_dir).unwrap();
        assert!(!obj_path.exists());
    }
}
