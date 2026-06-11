//! Namespace — maps user-chosen names to objects via hard links.
//!
//! The namespace root is the directory containing `.chaos/`.
//! Hard-linking a name never copies data; the name entry and the object entry
//! share one inode.  `rm` decrements the link count; the object survives.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};
use crate::hash::ContentHash;
use crate::store::ObjectStore;

pub struct Namespace {
    root: PathBuf,
}

impl Namespace {
    pub fn open(namespace_root: impl AsRef<Path>) -> Result<Self> {
        Ok(Namespace { root: namespace_root.as_ref().to_path_buf() })
    }

    pub fn root(&self) -> &Path { &self.root }

    /// Hard-link `hash` to `name`, atomically replacing if it already exists.
    pub fn ln(&self, store: &ObjectStore, hash: &ContentHash, name: impl AsRef<Path>) -> Result<()> {
        if !store.contains(hash) {
            return Err(Error::NotFound(hash.to_hex()));
        }
        self.make_link(store.object_path(hash), name.as_ref())
    }

    /// Remove a name. The underlying object is unaffected.
    pub fn rm(&self, name: impl AsRef<Path>) -> Result<()> {
        let abs = self.resolve(name.as_ref())?;
        fs::remove_file(&abs).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::NameNotFound(name.as_ref().to_path_buf())
            } else {
                Error::io(&abs, e)
            }
        })
    }

    /// Hash the file at `name` by reading its content.
    pub fn hash_of(&self, name: impl AsRef<Path>) -> Result<ContentHash> {
        let abs = self.resolve(name.as_ref())?;
        let mut f = fs::File::open(&abs).map_err(|e| Error::io(&abs, e))?;
        ContentHash::of_reader(&mut f).map_err(|e| Error::io(&abs, e))
    }

    // ── Private ───────────────────────────────────────────────────────────────

    fn resolve(&self, rel: &Path) -> Result<PathBuf> {
        let mut out = self.root.clone();
        for c in rel.components() {
            match c {
                Component::Normal(p) => out.push(p),
                Component::CurDir    => {}
                _                    => return Err(Error::PathTraversal(rel.to_path_buf())),
            }
        }
        let chaos_dir = self.root.join(crate::store::STORE_DIR);
        if out.starts_with(&chaos_dir) {
            return Err(Error::PathTraversal(rel.to_path_buf()));
        }
        if out.exists() {
            let canon = out.canonicalize().map_err(|e| Error::io(&out, e))?;
            if !canon.starts_with(&self.root) {
                return Err(Error::PathTraversal(rel.to_path_buf()));
            }
        }
        Ok(out)
    }

    fn make_link(&self, src: PathBuf, rel: &Path) -> Result<()> {
        let dest = self.resolve(rel)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        if dest.exists() {
            let tmp = dest.with_extension(format!("~tmp-{}", std::process::id()));
            fs::hard_link(&src, &tmp).map_err(|e| Error::io(&tmp, e))?;
            fs::rename(&tmp, &dest).map_err(|e| {
                fs::remove_file(&tmp).ok();
                Error::io(&dest, e)
            })?;
        } else {
            fs::hard_link(&src, &dest).map_err(|e| Error::io(&dest, e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use tempfile::TempDir;
    use crate::store::ObjectStore;

    fn setup() -> (TempDir, ObjectStore, Namespace) {
        let d = TempDir::new().unwrap();
        let store = crate::chaos_store::Store::find_or_create_at(d.path());
        (d, store.objects, store.namespace)
    }

    #[test] fn ln_and_hash_of() {
        let (_d, s, n) = setup();
        let h = s.write_bytes(b"hello").unwrap();
        n.ln(&s, &h, "greet.txt").unwrap();
        assert_eq!(n.hash_of("greet.txt").unwrap(), h);
    }

    #[test] fn dedup_shares_inode() {
        let (_d, s, n) = setup();
        let h = s.write_bytes(b"same").unwrap();
        n.ln(&s, &h, "a.txt").unwrap();
        n.ln(&s, &h, "b.txt").unwrap();
        assert_eq!(
            fs::metadata(n.root.join("a.txt")).unwrap().ino(),
            fs::metadata(n.root.join("b.txt")).unwrap().ino()
        );
    }

    #[test] fn ln_overwrites_atomically() {
        let (_d, s, n) = setup();
        let h1 = s.write_bytes(b"v1").unwrap();
        let h2 = s.write_bytes(b"v2").unwrap();
        n.ln(&s, &h1, "f.txt").unwrap();
        n.ln(&s, &h2, "f.txt").unwrap();
        assert_eq!(n.hash_of("f.txt").unwrap(), h2);
    }

    #[test] fn rm_removes_name_not_object() {
        let (_d, s, n) = setup();
        let h = s.write_bytes(b"persist").unwrap();
        n.ln(&s, &h, "tmp.txt").unwrap();
        let before = fs::metadata(s.object_path(&h)).unwrap().nlink();
        n.rm("tmp.txt").unwrap();
        assert!(!n.root.join("tmp.txt").exists());
        assert!(s.contains(&h));
        assert_eq!(fs::metadata(s.object_path(&h)).unwrap().nlink(), before - 1);
    }

    #[test] fn path_traversal_blocked() {
        let (_d, s, n) = setup();
        let h = s.write_bytes(b"x").unwrap();
        assert!(matches!(n.ln(&s, &h, "../escape"), Err(Error::PathTraversal(_))));
    }

    #[test] fn nested_name() {
        let (_d, s, n) = setup();
        let h = s.write_bytes(b"deep").unwrap();
        n.ln(&s, &h, "a/b/c/deep.txt").unwrap();
        assert_eq!(n.hash_of("a/b/c/deep.txt").unwrap(), h);
    }
}
