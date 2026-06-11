//! ChAOS wire protocol — newline-delimited JSON arrays.
//!
//! Each record: `[hash_or_null, name_or_null, verb]`
//!
//! See `chaos-proto.md` for the full specification.

use std::path::Path;

use serde_json::{json, Value};

use crate::hash::ContentHash;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Put,
    Ln,
    Rm,
    Stat,
    Nsync,
    Fsck,
}

impl Verb {
    pub fn as_str(self) -> &'static str {
        match self {
            Verb::Put   => "put",
            Verb::Ln    => "ln",
            Verb::Rm    => "rm",
            Verb::Stat  => "stat",
            Verb::Nsync => "nsync",
            Verb::Fsck  => "fsck",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "put"   => Some(Verb::Put),
            "ln"    => Some(Verb::Ln),
            "rm"    => Some(Verb::Rm),
            "stat"  => Some(Verb::Stat),
            "nsync" => Some(Verb::Nsync),
            "fsck"  => Some(Verb::Fsck),
            _       => None,
        }
    }
}

/// A single proto record.
/// Invariant: at least one of `hash` and `name` is `Some`.
#[derive(Debug, Clone)]
pub struct Record {
    pub hash: Option<ContentHash>,
    pub name: Option<String>,
    pub verb: Verb,
}

impl Record {
    pub fn with_hash(hash: ContentHash, verb: Verb) -> Self {
        Record { hash: Some(hash), name: None, verb }
    }

    pub fn with_name(name: &Path, verb: Verb) -> Self {
        Record { hash: None, name: Some(name.to_string_lossy().into_owned()), verb }
    }

    pub fn with_both(hash: ContentHash, name: &Path, verb: Verb) -> Self {
        Record { hash: Some(hash), name: Some(name.to_string_lossy().into_owned()), verb }
    }

    pub fn to_wire(&self) -> String {
        let h: Value = match &self.hash {
            Some(h) => Value::String(h.to_hex()),
            None    => Value::Null,
        };
        let n: Value = match &self.name {
            Some(n) => Value::String(n.clone()),
            None    => Value::Null,
        };
        json!([h, n, self.verb.as_str()]).to_string()
    }

    pub fn from_wire(line: &str) -> Option<Self> {
        let arr: Value = serde_json::from_str(line.trim()).ok()?;
        let arr = arr.as_array()?;
        if arr.len() < 3 { return None; }

        let hash = match &arr[0] {
            Value::Null      => None,
            Value::String(s) => Some(s.parse::<ContentHash>().ok()?),
            _ => return None,
        };
        let name = match &arr[1] {
            Value::Null      => None,
            Value::String(s) => Some(s.clone()),
            _ => return None,
        };
        let verb = Verb::from_str(arr[2].as_str()?)?;

        if hash.is_none() && name.is_none() { return None; }
        Some(Record { hash, name, verb })
    }

    pub fn emit(&self) {
        println!("{}", self.to_wire());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash() -> ContentHash { ContentHash::of_bytes(b"test") }
    fn p() -> &'static Path { Path::new("docs/readme.md") }

    #[test] fn roundtrip_both() {
        let r = Record::with_both(hash(), p(), Verb::Ln);
        let back = Record::from_wire(&r.to_wire()).unwrap();
        assert_eq!(back.hash.unwrap().to_hex(), hash().to_hex());
        assert_eq!(back.name.unwrap(), "docs/readme.md");
        assert_eq!(back.verb, Verb::Ln);
    }

    #[test] fn roundtrip_hash_only() {
        let r = Record::with_hash(hash(), Verb::Stat);
        let back = Record::from_wire(&r.to_wire()).unwrap();
        assert!(back.hash.is_some());
        assert!(back.name.is_none());
        assert_eq!(back.verb, Verb::Stat);
    }

    #[test] fn roundtrip_name_only() {
        let r = Record::with_name(p(), Verb::Ln);
        let back = Record::from_wire(&r.to_wire()).unwrap();
        assert!(back.hash.is_none());
        assert_eq!(back.name.unwrap(), "docs/readme.md");
        assert_eq!(back.verb, Verb::Ln);
    }

    #[test] fn rejects_both_null() {
        assert!(Record::from_wire("[null, null, \"stat\"]").is_none());
    }

    #[test] fn rejects_unknown_verb() {
        assert!(Record::from_wire("[null, \"foo.txt\", \"ingested\"]").is_none());
    }

    #[test] fn escapes_special_chars() {
        let tricky = Path::new("dir/file \"q\" and\\bs\nnl.txt");
        let r = Record::with_name(tricky, Verb::Ln);
        let back = Record::from_wire(&r.to_wire()).unwrap();
        assert_eq!(back.name.unwrap(), tricky.to_string_lossy().as_ref());
    }

    #[test] fn ignores_extra_slots() {
        let h = ContentHash::of_bytes(b"x").to_hex();
        assert!(Record::from_wire(&format!("[\"{h}\", null, \"stat\", 42]")).is_some());
    }
}
