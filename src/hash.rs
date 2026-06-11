use std::fmt;
use std::str::FromStr;

use crate::error::{Error, Result};

/// A BLAKE3 content hash (32 bytes / 64 hex chars).
///
/// On disk the hash is split into a 2-char prefix directory and a 62-char
/// filename, mirroring Git's object layout.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Hash `data` in memory.
    pub fn of_bytes(data: &[u8]) -> Self {
        ContentHash(*blake3::hash(data).as_bytes())
    }

    /// Hash a reader incrementally (no full load into memory).
    pub fn of_reader(mut reader: impl std::io::Read) -> std::io::Result<Self> {
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 { break; }
            hasher.update(&buf[..n]);
        }
        Ok(Self::from_digest(*hasher.finalize().as_bytes()))
    }

    /// Wrap a raw BLAKE3 digest without re-hashing.
    pub(crate) fn from_digest(bytes: [u8; 32]) -> Self {
        ContentHash(bytes)
    }

    /// Full lowercase hex string (64 chars).
    pub fn to_hex(&self) -> String { hex::encode(self.0) }

    /// 2-char directory prefix.
    pub fn prefix(&self) -> String { hex::encode(&self.0[..1]) }

    /// 62-char filename within the prefix directory.
    pub fn suffix(&self) -> String { hex::encode(&self.0[1..]) }

    pub fn as_bytes(&self) -> &[u8; 32] { &self.0 }
}

impl FromStr for ContentHash {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        let bytes = hex::decode(s)
            .map_err(|e| Error::InvalidHash(s.to_owned(), e.to_string()))?;
        let arr: [u8; 32] = bytes.try_into()
            .map_err(|_| Error::InvalidHash(s.to_owned(), "expected 64 hex chars".into()))?;
        Ok(ContentHash(arr))
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.to_hex()) }
}
impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({})", self.to_hex())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_hex() {
        let h = ContentHash::of_bytes(b"hello world");
        let h2: ContentHash = h.to_hex().parse().unwrap();
        assert_eq!(h, h2);
    }

    #[test]
    fn prefix_suffix_concat() {
        let h = ContentHash::of_bytes(b"test");
        assert_eq!(h.prefix() + &h.suffix(), h.to_hex());
    }

    #[test]
    fn deterministic() {
        assert_eq!(ContentHash::of_bytes(b"x"), ContentHash::of_bytes(b"x"));
    }

    #[test]
    fn reader_matches_bytes() {
        let data = b"streaming";
        assert_eq!(ContentHash::of_bytes(data),
                   ContentHash::of_reader(data.as_slice()).unwrap());
    }

    #[test]
    fn invalid_hex_rejected() {
        assert!("not-hex".parse::<ContentHash>().is_err());
        assert!("deadbeef".parse::<ContentHash>().is_err()); // too short
    }
}
