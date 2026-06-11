//! [`Store`] — the top-level handle to an open ChAOS store.
//!
//! A `Store` combines the object store, the namespace, and the path to
//! `.chaos/` into one value.  Every command receives `&Store`.
//!
//! ## Constructors
//!
//! - [`Store::find`]  — walk up from a directory, open the first `.chaos` found.
//! - [`Store::init`]  — create `.chaos` in a directory (or report existing one).

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::namespace::Namespace;
use crate::store::ObjectStore;
use crate::store::{find_chaos_dir, find_nested_stores, STORE_DIR};

/// An open ChAOS store: `.chaos/` path, object store, and namespace.
///
/// `ObjectStore` and `Namespace` share the same filesystem because both
/// are rooted inside `.chaos/`.  Hard links between them are always valid.
pub struct Store {
    /// Absolute path to the `.chaos` directory.
    pub chaos_dir: PathBuf,
    /// The object store (`objects/`, `lost+found/`).
    pub objects: ObjectStore,
    /// The namespace (the directory tree containing `.chaos/`).
    pub namespace: Namespace,
}

impl Store {
    /// Walk up from `start` to find the nearest `.chaos`, then open it.
    pub fn find(start: impl AsRef<Path>) -> Result<Self> {
        let (chaos_dir, namespace_root) = find_chaos_dir(start.as_ref())?;
        Self::open_at(chaos_dir, namespace_root)
    }

    /// Create `.chaos` in `target_dir` and return the opened store.
    ///
    /// Fails if a `.chaos` already exists at or above `target_dir`, or if
    /// nested `.chaos` directories exist below it.
    pub fn init(target_dir: impl AsRef<Path>) -> Result<Self> {
        let target_dir = target_dir.as_ref().canonicalize()
            .map_err(|e| Error::io(target_dir.as_ref(), e))?;

        if let Ok(existing) = Self::find(&target_dir) {
            return Err(Error::io(&target_dir,
                std::io::Error::new(std::io::ErrorKind::AlreadyExists,
                    format!("already managed by {}", existing.chaos_dir().display()))));
        }

        let nested = find_nested_stores(&target_dir);
        if !nested.is_empty() {
            return Err(Error::io(&target_dir,
                std::io::Error::new(std::io::ErrorKind::AlreadyExists,
                    format!("nested {STORE_DIR} directories found:\n  {}",
                        nested.iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n  ")))));
        }

        let chaos_dir = target_dir.join(STORE_DIR);
        fs::create_dir_all(&chaos_dir)
            .map_err(|e| Error::StoreInit { path: chaos_dir.clone(), source: e })?;

        Self::open_at(chaos_dir, target_dir)
    }

    /// Absolute path to the `.chaos` directory.
    pub fn chaos_dir(&self) -> &Path { &self.chaos_dir }

    /// Open a store given explicit paths.
    fn open_at(chaos_dir: PathBuf, namespace_root: PathBuf) -> Result<Self> {
        let objects   = ObjectStore::open(&chaos_dir)?;
        let namespace = Namespace::open(&namespace_root)?;
        Ok(Store { chaos_dir, objects, namespace })
    }
}

/// Test helper: create a store at `dir` unconditionally.
#[cfg(test)]
impl Store {
    pub fn find_or_create_at(dir: impl AsRef<Path>) -> Store {
        Store::init(dir).unwrap()
    }
}
