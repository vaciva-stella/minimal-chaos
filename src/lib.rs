//! # ChAOS — Content-Addressable Object Store

pub mod error;
pub mod hash;
pub mod hash_store;
pub mod store;
pub mod namespace;
pub mod chaos_store;
pub mod proto;

pub use error::{Error, Result};
pub use hash::ContentHash;
pub use hash_store::HashStore;
pub use store::{ObjectStore, STORE_DIR};
pub use namespace::Namespace;
pub use chaos_store::Store;
pub use proto::{Record, Verb};
