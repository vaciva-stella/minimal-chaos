//! A single content-addressed directory: files stored as `<ab>/<62-char>`.
//!
//! Used for: `objects/`, `lost+found/mismatch/`, `lost+found/removed/`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::hash::ContentHash;

pub struct HashStore {
    root: PathBuf,
}

impl HashStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)
            .map_err(|e| Error::StoreInit { path: root.clone(), source: e })?;
        Ok(HashStore { root })
    }

    pub fn path(&self, hash: &ContentHash) -> PathBuf {
        self.root.join(hash.prefix()).join(hash.suffix())
    }

    pub fn prefix_dir(&self, hash: &ContentHash) -> PathBuf {
        self.root.join(hash.prefix())
    }

    pub fn root(&self) -> &Path { &self.root }

    pub fn contains(&self, hash: &ContentHash) -> bool {
        self.path(hash).exists()
    }

    /// Move `src` into this store under `hash`.  Idempotent.
    pub fn mv(&self, src: &Path, hash: &ContentHash) -> Result<()> {
        let dest = self.path(hash);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        if dest.exists() {
            fs::remove_file(&dest).map_err(|e| Error::io(&dest, e))?;
        }
        fs::rename(src, &dest).map_err(|e| Error::io(&dest, e))?;
        Ok(())
    }

    pub fn remove(&self, hash: &ContentHash) -> Result<()> {
        let path = self.path(hash);
        if path.exists() {
            fs::remove_file(&path).map_err(|e| Error::io(&path, e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tmp() -> (TempDir, HashStore) {
        let d = TempDir::new().unwrap();
        let s = HashStore::open(d.path()).unwrap();
        (d, s)
    }

    #[test] fn mv_and_contains() {
        let (d, s) = tmp();
        let h = ContentHash::of_bytes(b"hi");
        let src = d.path().join("staged");
        fs::write(&src, b"hi").unwrap();
        s.mv(&src, &h).unwrap();
        assert!(s.contains(&h));
        assert!(!src.exists());
    }

    #[test] fn remove_clears_entry() {
        let (d, s) = tmp();
        let h = ContentHash::of_bytes(b"bye");
        let src = d.path().join("f");
        fs::write(&src, b"bye").unwrap();
        s.mv(&src, &h).unwrap();
        s.remove(&h).unwrap();
        assert!(!s.contains(&h));
    }
}
