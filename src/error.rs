use thiserror::Error;
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    /// A hash string could not be decoded as valid hex.
    #[error("invalid hash '{0}': {1}")]
    InvalidHash(String, String),

    /// The store or namespace root could not be created.
    #[error("could not initialise store at {path}: {source}")]
    StoreInit {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The hash referenced does not exist in the object store.
    #[error("object not found: {0}")]
    NotFound(String),

    /// The named path does not exist in the namespace.
    #[error("name not found: {0}")]
    NameNotFound(PathBuf),

    /// The path escapes the namespace root (path-traversal guard).
    #[error("path escapes the namespace root: {0}")]
    PathTraversal(PathBuf),

    /// A raw I/O error.
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io { path: path.into(), source }
    }
}
