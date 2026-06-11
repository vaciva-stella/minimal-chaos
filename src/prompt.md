# Build ChAOS — a Content-Addressable Object Store

Build a Rust project named `chaos`. It is a content-addressable object store
with a namespace, similar in spirit to git's object database but exposing
content as ordinary files via hard links rather than through a special
filesystem.

## High-level model

A **chaos store** lives in a `.chaos/` directory (like `.git/`). The parent
of `.chaos/` is the **namespace root** — an ordinary directory tree whose
files are "names" mapping to content-addressed **objects**.

Objects are immutable, named by their BLAKE3 hash, stored at
`.chaos/objects/<ab>/<62-hex>` where `<ab>` is the first two hex chars of
the hash and `<62-hex>` is the rest. A namespace file and its object share
a single inode via hard linking — there is no data duplication, and reading
the namespace file is reading the object directly.

## Directory layout

```
<namespace-root>/                     ← ordinary directory
  myfile.txt                          ← a name; hard link to objects/<hash>
  photos/beach.jpg                    ← another name
  .chaos/
    objects/<ab>/<62>                 ← content-addressed objects
    lost+found/
      mismatch/<ab>/<62>              ← content no longer matches hash
      removed/<ab>/<62>               ← removed while still referenced
    .staged-<pid>-<n>                 ← transient staging files
```

## Core design principles

**Permission-agnostic.** Chaos does not chmod anything. Files keep whatever
permissions they were created with (process umask). Integrity is guaranteed
by the hash, not by access bits. Replacing a file in the namespace works
without any chmod dance.

**Three-layer architecture in `main.rs`:**

```
main      — argument parsing, dispatch only
cmd_*     — terminal output (stdout for proto, stderr for diagnostics)
chaos_*   — implementation; each function maps directly to log records
```

`main` parses, `cmd_*` handles terminal concerns, `chaos_*` is the
log-generating library API. The `chaos_*` layer is deliberately structured
so each function corresponds to one or more proto records emitted to stdout —
this is the foundation for future replication.

**The wire protocol is the user interface.** All command output to stdout is
newline-delimited JSON arrays: `[hash_or_null, name_or_null, verb]`. Human
diagnostics go to stderr. Batch operations are silent on success — only
changes and errors produce output. Use `chaos find` or `chaos ls` for
explicit enumeration.

**`find(1)` is the enumeration primitive.** Anywhere chaos needs to walk
the filesystem, it spawns `find(1)` with `-print0` and parses null-delimited
paths. Batch operations (`nsync`, `fsck`) fork `chaos find` as a subprocess
and consume its proto output — the same enumeration primitive users invoke
directly.

## Project files

```
chaos/
  Cargo.toml
  src/
    lib.rs           ← re-exports
    main.rs          ← CLI: main + cmd_* + chaos_*
    error.rs         ← Error enum + Result alias
    hash.rs          ← ContentHash (BLAKE3)
    hash_store.rs    ← HashStore: <ab>/<62-hex> directory primitive
    store.rs         ← ObjectStore + .chaos discovery
    chaos_store.rs   ← Store (top-level handle)
    namespace.rs     ← Namespace (name → object hard links)
    proto.rs         ← Record, Verb, NDJSON wire format
```

Dependencies (`Cargo.toml`):

```toml
[package]
name = "chaos"
version = "0.1.0"
edition = "2021"

[dependencies]
blake3      = "=1.5.0"
thiserror   = "1"
hex         = "0.4"
serde       = { version = "1", features = ["derive"] }
serde_json  = "1"

[dev-dependencies]
tempfile    = "=3.8.1"
```

## `error.rs`

```rust
pub type Result<T> = std::result::Result<T, Error>;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("I/O error at {path}: {source}")]
    Io { path: std::path::PathBuf, source: std::io::Error },

    #[error("invalid hash: {0}")]
    InvalidHash(String),

    #[error("object not found: {0}")]
    NotFound(String),

    #[error("name not found: {0}")]
    NameNotFound(std::path::PathBuf),

    #[error("path traversal blocked: {0}")]
    PathTraversal(std::path::PathBuf),

    #[error("could not initialize store at {path}: {source}")]
    StoreInit { path: std::path::PathBuf, source: std::io::Error },
}

impl Error {
    pub fn io(path: impl AsRef<std::path::Path>, source: std::io::Error) -> Self {
        Error::Io { path: path.as_ref().to_path_buf(), source }
    }
}
```

## `hash.rs`

`ContentHash` wraps a BLAKE3 hash. Provides:

- `ContentHash::of_bytes(&[u8]) -> Self`
- `ContentHash::of_reader<R: Read>(reader: R) -> io::Result<Self>` (streaming)
- `prefix() -> &str` (first 2 hex chars) and `suffix() -> &str` (remaining 62)
- `to_hex() -> String`
- `FromStr` for parsing 64-hex-char strings (returns `Error::InvalidHash` on
  bad input)
- `Display`, `Debug`, `Clone`, `PartialEq`, `Eq`, `Hash`

Internally stores the 32-byte hash; hex conversion happens on demand.

## `hash_store.rs` — primitive

A `HashStore` is a content-addressed directory: files at `<root>/<ab>/<62>`.
Used by `ObjectStore` for `objects/`, `lost+found/mismatch/`, and
`lost+found/removed/`.

```rust
pub struct HashStore { root: PathBuf }

impl HashStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self>;
    pub fn path(&self, hash: &ContentHash) -> PathBuf;
    pub fn prefix_dir(&self, hash: &ContentHash) -> PathBuf;
    pub fn root(&self) -> &Path;
    pub fn contains(&self, hash: &ContentHash) -> bool;
    pub fn mv(&self, src: &Path, hash: &ContentHash) -> Result<()>;  // idempotent
    pub fn remove(&self, hash: &ContentHash) -> Result<()>;
}
```

No `iter()` method — enumeration is done via `find(1)` at the `cmd_find`
layer, not here.

## `store.rs` — ObjectStore + discovery

Combines `HashStore`s for `objects/`, `mismatch/`, and `removed/` into an
`ObjectStore`. Owns the write path (staging + commit).

```rust
pub const STORE_DIR: &str = ".chaos";

/// Walk up from `start` to find the nearest `.chaos` directory.
pub(crate) fn find_chaos_dir(start: &Path) -> Result<(PathBuf, PathBuf)>;
//   returns (chaos_dir, namespace_root)

/// Use find(1): find <root> -mindepth 2 -name .chaos -type d -print0
pub(crate) fn find_nested_stores(root: &Path) -> Vec<PathBuf>;

pub struct ObjectStore { /* HashStores for objects/mismatch/removed + chaos_dir */ }

impl ObjectStore {
    pub fn open(chaos_dir: impl AsRef<Path>) -> Result<Self>;

    pub fn object_path(&self, hash: &ContentHash) -> PathBuf;
    pub fn root(&self) -> &Path;
    pub fn contains(&self, hash: &ContentHash) -> bool;
    pub fn open_object(&self, hash: &ContentHash) -> Result<File>;
    pub fn read_bytes(&self, hash: &ContentHash) -> Result<Vec<u8>>;

    // Staging — copy bytes to .chaos/.staged-<pid>-<n>
    pub fn stage_bytes(&self, data: &[u8]) -> Result<PathBuf>;
    pub fn stage_reader(&self, reader: impl Read) -> Result<PathBuf>;

    // Commit — hash the staged file and rename into objects/
    pub fn ingest_staged(&self, staged: PathBuf) -> Result<(ContentHash, bool)>;
    //   second tuple element: true if the object is NEW to the store

    // Convenience: stage + ingest in one call
    pub fn write_bytes(&self, data: &[u8]) -> Result<ContentHash>;
    pub fn write_reader(&self, reader: impl Read) -> Result<ContentHash>;

    /// Remove object. Returns true if fully deleted, false if it had
    /// remaining hard-link references and was moved to lost+found/removed/.
    pub fn remove_object(&self, hash: &ContentHash) -> Result<bool>;

    pub fn quarantine_mismatch(&self, hash: &ContentHash, src: &Path) -> Result<()>;
}
```

Implementation details:

- `stage_*` opens a uniquely named temp file inside `chaos_dir/` (atomic
  counter + pid). The staging file is on the same filesystem as
  `objects/`, so `rename` works for the commit step.
- `ingest_staged` hashes the staged file, then either renames into
  `objects/<ab>/<62>` (new object) or discards the staged file and returns
  `(hash, false)` (object already present). Includes a `find_or_restore`
  step: if the hash is in `removed/` or `mismatch/`, the object is restored
  by renaming from the quarantine into `objects/`.
- No `chmod` anywhere.

## `chaos_store.rs` — top-level handle

```rust
pub struct Store {
    pub chaos_dir: PathBuf,
    pub objects:   ObjectStore,
    pub namespace: Namespace,
}

impl Store {
    /// Walk up from `start` to find an existing .chaos and open it.
    pub fn find(start: impl AsRef<Path>) -> Result<Self>;

    /// Create .chaos in target_dir and return the opened store.
    /// Errors if .chaos already exists at or above target_dir,
    /// or if nested .chaos directories exist below it.
    pub fn init(target_dir: impl AsRef<Path>) -> Result<Self>;

    pub fn chaos_dir(&self) -> &Path;
}
```

No `InitOutcome` enum. "Already initialized" is just an error from `init`.

## `namespace.rs`

Namespace is the directory tree containing `.chaos/`. Names map to objects
via hard links.

```rust
pub struct Namespace { root: PathBuf }

impl Namespace {
    pub fn open(namespace_root: impl AsRef<Path>) -> Result<Self>;
    pub fn root(&self) -> &Path;

    /// Hard-link `hash` to `name`, atomically replacing if it already exists.
    pub fn ln(&self, store: &ObjectStore, hash: &ContentHash,
              name: impl AsRef<Path>) -> Result<()>;

    /// Remove a name. The underlying object is unaffected.
    pub fn rm(&self, name: impl AsRef<Path>) -> Result<()>;

    /// Hash the file at `name` by reading its content.
    pub fn hash_of(&self, name: impl AsRef<Path>) -> Result<ContentHash>;
}
```

Private helpers:

- `resolve(&self, rel: &Path) -> Result<PathBuf>` — joins to root, rejects
  `..` components, rejects paths inside `.chaos/`, rejects paths that
  canonicalize outside the namespace root.
- `make_link(&self, src: PathBuf, rel: &Path) -> Result<()>` — for the
  atomic-replace case: hard-link to a `~tmp-<pid>` sibling, then rename
  over the destination.

No `iter()`, no `LinkInfo`, no `stat`, no `open_name`/`read`/`exists`.
Enumeration is done by `chaos find names` at the cmd layer.

## `proto.rs` — wire format

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb { Put, Ln, Rm, Stat, Nsync, Fsck }

#[derive(Debug, Clone)]
pub struct Record {
    pub hash: Option<ContentHash>,
    pub name: Option<String>,
    pub verb: Verb,
}

impl Record {
    pub fn with_hash(hash: ContentHash, verb: Verb) -> Self;
    pub fn with_name(name: &Path, verb: Verb) -> Self;
    pub fn with_both(hash: ContentHash, name: &Path, verb: Verb) -> Self;

    pub fn to_wire(&self) -> String;             // JSON: [hash|null, name|null, "verb"]
    pub fn from_wire(line: &str) -> Option<Self>;
    pub fn emit(&self);                          // println! to stdout
}
```

Wire format: `["<hash>", "<name>", "<verb>"]`. Either hash or name may be
null but not both. Verb strings: `put`, `ln`, `rm`, `stat`, `nsync`, `fsck`.

`from_wire` is load-bearing — `for_each_find_record` uses it to parse output
from a forked `chaos find` subprocess.

## `lib.rs`

```rust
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
```

## `main.rs` — the three layers

### Layer 1: `main` — parsing and dispatch

Every command enforces exact argument counts. Extra arguments are never
silently ignored.

```rust
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 { usage(); process::exit(1); }
    let cmd  = args[1].as_str();
    let rest = &args[2..];

    if cmd == "init" { cmd_init(); return; }

    let cwd   = env::current_dir().unwrap_or_else(|e| die(e));
    let store = Store::find(&cwd).unwrap_or_else(|_| { /* error: not in a store */ });

    match cmd {
        "which" => { exact(cmd, rest, 0, "which"); cmd_which(&store); }

        "find" => {
            at_most(cmd, rest, 2, "find <objects|names> [path]");
            let target = require_arg(cmd, rest, 0, "find <objects|names> [path]");
            let path   = rest.get(1).map(|s| s.as_str()).unwrap_or("");
            cmd_find(&store, target, path);
        }

        "put" => {
            exact(cmd, rest, 0, "put");
            // read stdin to Vec<u8>, then cmd_put(&store, &data);
        }

        "cp" => { exact(cmd, rest, 1, "cp <file>"); cmd_cp(&store, &rest[0]); }

        "cat" => { exact(cmd, rest, 1, "cat <hash>"); cmd_cat(&store, &parse_hash(&rest[0])); }

        "rm" => {
            exact(cmd, rest, 1, "rm <hash|name>");
            cmd_rm(&store, &rest[0], rest[0].parse::<ContentHash>().ok().as_ref());
        }

        "ln" => match rest.len() {
            1 => cmd_ingest(&store, Path::new(&rest[0])),
            2 => cmd_ln(&store, &parse_hash(&rest[0]), Path::new(&rest[1])),
            0 => { eprintln!("usage: chaos ln <hash> <name>  or  chaos ln <name>"); process::exit(1); }
            _ => { eprintln!("chaos ln: too many arguments"); process::exit(1); }
        },

        "stat" => match rest.len() {
            1 => cmd_stat(&store, &rest[0]),
            2 => cmd_stat_named(&store, &parse_hash(&rest[0]), Path::new(&rest[1])),
            0 => { /* usage error */ }
            _ => { /* too many args error */ }
        },

        "ls" => {
            at_most(cmd, rest, 1, "ls [prefix]");
            cmd_ls(&store, rest.first().map(|s| s.as_str()).unwrap_or(""));
        }

        "nsync" => {
            at_most(cmd, rest, 1, "nsync [path]");
            cmd_nsync(&store, rest.first().map(|s| s.as_str()).unwrap_or(""));
        }

        "fsck" => { exact(cmd, rest, 0, "fsck"); cmd_fsck(&store); }

        other => { /* unknown command */ }
    }
}
```

Helpers: `exact(cmd, args, n, usage)`, `at_most(cmd, args, max, usage)`,
`require_arg`, `parse_hash`, `die`, `die_path`, `usage`.

### Layer 2: `cmd_*` — terminal I/O

Each cmd function is small. They emit proto records via `Record::emit()`
(stdout), and human messages via `eprintln!` (stderr).

```rust
fn cmd_init() {
    let cwd = env::current_dir().unwrap_or_else(|e| die(e));
    match Store::init(&cwd) {
        Ok(s)  => eprintln!("Initialised {}", s.chaos_dir().display()),
        Err(e) => { eprintln!("chaos init: {e}"); process::exit(1); }
    }
}

fn cmd_which(store: &Store) {
    eprintln!("{}", store.chaos_dir().display());
}

/// Enumerate objects or names via find(1), emitting proto records.
/// `path` is appended to the find root (for "names" it restricts to a subdirectory).
fn cmd_find(store: &Store, target: &str, path: &str) {
    match target {
        "objects" => run_find(
            store.objects.root(),
            &["-mindepth", "2", "-maxdepth", "2", "-type", "f"],
            |p| if let Some(h) = hash_from_object_path(&p) {
                Record::with_hash(h, Verb::Stat).emit();
            },
        ),
        "names" => {
            let ns_root = store.namespace.root().to_path_buf();
            let start   = if path.is_empty() { ns_root.clone() } else { ns_root.join(path) };
            run_find(&start,
                &["-mindepth", "1", "-path", "*/.chaos", "-prune", "-o", "-type", "f"],
                |p| if let Ok(rel) = p.strip_prefix(&ns_root) {
                    Record::with_name(rel, Verb::Ln).emit();
                },
            );
        }
        other => { /* error */ }
    }
}

fn cmd_put(store: &Store, data: &[u8]) {
    // Stage stdin bytes; chaos_ingest detects the file is already in .chaos/
    // and renames rather than copies.
    let staged = store.objects.stage_bytes(data).unwrap_or_else(|e| die(e));
    chaos_ingest(store, &staged).unwrap_or_else(|e| die(e));
}

fn cmd_cp(store: &Store, path: &str) {
    chaos_ingest(store, Path::new(path)).unwrap_or_else(|e| die_path(path, e));
}

fn cmd_cat(store: &Store, hash: &ContentHash) {
    io::stdout()
        .write_all(&store.objects.read_bytes(hash).unwrap_or_else(|e| die(e)))
        .unwrap();
}

fn cmd_rm(store: &Store, target: &str, hash: Option<&ContentHash>) {
    let result = if let Some(h) = hash {
        chaos_rm(store, Some(h), None)
    } else {
        chaos_rm(store, None, Some(target))
    };
    match result {
        Err(e)    => { eprintln!("chaos rm: {e}"); process::exit(1); }
        Ok(false) => eprintln!("chaos: object still referenced; moved to lost+found/removed/"),
        Ok(true)  => {}
    }
}

/// 2-arg ln: link existing object to name.
fn cmd_ln(store: &Store, hash: &ContentHash, name: &Path) {
    if let Err(e) = chaos_ln(store, hash, name) {
        eprintln!("chaos ln: {e}"); process::exit(1);
    }
}

/// 1-arg ln: ingest a namespace file, then link it.
fn cmd_ingest(store: &Store, name: &Path) {
    let abs  = store.namespace.root().join(name);
    let file = fs::File::open(&abs).unwrap_or_else(|e| die_path(&abs.display().to_string(), e));
    let hash = ContentHash::of_reader(file).unwrap_or_else(|e| die(e));

    if is_pure(store, &hash, &abs) { return; }  // already linked — silent

    chaos_ingest(store, &abs).unwrap_or_else(|e| die(e));  // emits put if new
    cmd_ln(store, &hash, name);                             // verifies + emits ln
}

/// 1-arg stat: hash or name.
fn cmd_stat(store: &Store, target: &str) {
    let hash = if let Ok(h) = target.parse::<ContentHash>() {
        h
    } else {
        store.namespace.hash_of(target).unwrap_or_else(|e| die(e))
    };
    match chaos_stat(store, &hash) {
        Ok(())  => { Record::with_hash(hash.clone(), Verb::Stat).emit(); eprintln!("chaos stat: ok  hash={hash}"); }
        Err(e)  => { eprintln!("chaos stat: {e}"); process::exit(2); }
    }
}

/// 2-arg stat: verify that `name` points to `hash`, then stat.
fn cmd_stat_named(store: &Store, hash: &ContentHash, name: &Path) {
    match store.namespace.hash_of(name) {
        Err(e) => { eprintln!("chaos stat: {}: {e}", name.display()); process::exit(1); }
        Ok(nh) if nh != *hash => {
            eprintln!("chaos stat: {} → {nh}, not {hash}", name.display());
            process::exit(2);
        }
        Ok(_) => {}
    }
    match chaos_stat(store, hash) {
        Ok(())  => { Record::with_hash(hash.clone(), Verb::Stat).emit(); eprintln!("chaos stat: ok  hash={hash}  name={}", name.display()); }
        Err(e)  => { eprintln!("chaos stat: {e}"); process::exit(2); }
    }
}

fn cmd_ls(store: &Store, prefix: &str) {
    cmd_find(store, "names", prefix);
}

fn cmd_nsync(store: &Store, path: &str) {
    let mut changed = 0u64;
    let mut errors  = 0u64;
    chaos_nsync(store, path, |name, result| match result {
        Ok(())  => changed += 1,  // ln (and put if new) already emitted by chaos_* layer
        Err(e)  => { Record::with_name(name, Verb::Nsync).emit(); eprintln!("chaos nsync: {name:?}: {e}"); errors += 1; }
    });
    if changed > 0 || errors > 0 {
        eprintln!("chaos nsync: {changed} linked, {errors} errors");
    }
}

fn cmd_fsck(store: &Store) {
    let mut problems = 0u64;
    chaos_fsck(store, |_hash, result| {
        if let Err(e) = result {
            // fsck record already emitted by chaos_stat on mismatch
            eprintln!("chaos fsck: {e}");
            problems += 1;
        }
    });
    if problems > 0 {
        eprintln!("chaos fsck: {problems} problem(s) found");
        process::exit(2);
    }
}
```

### Layer 3: `chaos_*` — log-generating implementation

Each function maps directly to log records. These are the functions you
would call from a replication layer to apply received operations.

```rust
/// Ingest a file into the object store.
///
/// Accepts any file path: a staged file inside .chaos/, a namespace file,
/// or an external file.  Files already inside .chaos/ are renamed directly
/// into objects/; all others are copied to a staging temp file first.
///
/// Emits a `put` record if the object is new to this store.
fn chaos_ingest(store: &Store, path: &Path) -> chaos::Result<ContentHash> {
    let staged = if path.starts_with(store.chaos_dir()) {
        path.to_path_buf()
    } else {
        store.objects.stage_reader(
            fs::File::open(path).map_err(|e| chaos::Error::io(path, e))?
        )?
    };
    let (hash, is_new) = store.objects.ingest_staged(staged)?;
    if is_new { Record::with_hash(hash.clone(), Verb::Put).emit(); }
    Ok(hash)
}

/// Verify object integrity by hashing its content.
/// Emits a `fsck` record and quarantines to lost+found/mismatch/ on mismatch.
fn chaos_stat(store: &Store, hash: &ContentHash) -> chaos::Result<()> {
    let path   = store.objects.object_path(hash);
    let file   = fs::File::open(&path).map_err(|e| chaos::Error::io(&path, e))?;
    let actual = ContentHash::of_reader(file).map_err(|e| chaos::Error::io(&path, e))?;
    if actual != *hash {
        store.objects.quarantine_mismatch(hash, &path)?;
        Record::with_hash(hash.clone(), Verb::Fsck).emit();
        Err(chaos::Error::io(&path, std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("hash mismatch: claimed {hash}, actual {actual}"),
        )))
    } else {
        Ok(())
    }
}

/// Link `name` to `hash`, emitting a `ln` record.
///
/// Requires the object to already exist in the store.
/// Verifies integrity via chaos_stat before linking — a corrupt object is
/// quarantined (emitting fsck) and the link is refused.
fn chaos_ln(store: &Store, hash: &ContentHash, name: &Path) -> chaos::Result<()> {
    if !store.objects.contains(hash) {
        return Err(chaos::Error::NotFound(hash.to_hex()));
    }
    chaos_stat(store, hash)?;
    store.namespace.ln(&store.objects, hash, name)?;
    Record::with_both(hash.clone(), name, Verb::Ln).emit();
    Ok(())
}

/// Remove an object, a name, or both.  Emits a `rm` record.
/// Returns Ok(false) if the object had remaining hard-link references
/// and was moved to lost+found/removed/ instead of being deleted.
fn chaos_rm(store: &Store, hash: Option<&ContentHash>,
            name: Option<&str>) -> chaos::Result<bool> {
    assert!(hash.is_some() || name.is_some(), "chaos_rm: needs at least one argument");
    let mut fully = true;
    if let Some(h) = hash {
        fully = store.objects.remove_object(h)?;
        match name {
            Some(n) => {
                store.namespace.rm(n)?;
                Record::with_both(h.clone(), Path::new(n), Verb::Rm).emit();
            }
            None => Record::with_hash(h.clone(), Verb::Rm).emit(),
        }
    } else if let Some(n) = name {
        store.namespace.rm(n)?;
        Record::with_name(Path::new(n), Verb::Rm).emit();
    }
    Ok(fully)
}

/// Apply chaos_ingest + chaos_ln to every namespace file (under `path`).
/// Callback `cb` is invoked only on change or error — already-pure files
/// are silent.
fn chaos_nsync<F>(store: &Store, path: &str, mut cb: F)
where F: FnMut(&Path, chaos::Result<()>) {
    for_each_find_record(store, "names", path, |rec| {
        if let Some(name_str) = rec.name {
            let name = PathBuf::from(&name_str);
            let abs  = store.namespace.root().join(&name);

            let hash = match fs::File::open(&abs)
                .map_err(|e| chaos::Error::io(&abs, e))
                .and_then(|f| ContentHash::of_reader(f).map_err(|e| chaos::Error::io(&abs, e)))
            {
                Err(e) => { cb(&name, Err(e)); return; }
                Ok(h)  => h,
            };

            // If the store already holds an object at this hash, verify it
            // before trusting it.  Without this check, a corrupt pre-existing
            // object would cause chaos_ingest to discard our (known-good)
            // staged copy, after which chaos_ln would quarantine the corrupt
            // object and refuse the link — losing data.  By stat'ing first,
            // a corrupt object is quarantined now, and chaos_ingest will
            // proceed to ingest our content.
            if store.objects.contains(&hash) {
                if let Err(e) = chaos_stat(store, &hash) {
                    // chaos_stat already emitted the fsck record and
                    // quarantined.  We continue: the object is now absent,
                    // so chaos_ingest below will install our staged copy.
                    let _ = e;
                }
            }

            if is_pure(store, &hash, &abs) { return; }  // skip cb

            if let Err(e) = chaos_ingest(store, &abs) {
                cb(&name, Err(e)); return;
            }
            cb(&name, chaos_ln(store, &hash, &name));
        }
    });
}

/// Apply chaos_stat to every object.  Callback `cb` is invoked only on failure.
fn chaos_fsck<F>(store: &Store, mut cb: F)
where F: FnMut(&ContentHash, chaos::Result<()>) {
    for_each_find_record(store, "objects", "", |rec| {
        if let Some(hash) = rec.hash {
            let result = chaos_stat(store, &hash);
            if result.is_err() { cb(&hash, result); }
        }
    });
}
```

### Helpers in `main.rs`

```rust
/// True if `abs` and the object for `hash` share the same inode.
fn is_pure(store: &Store, hash: &ContentHash, abs: &Path) -> bool {
    let obj = store.objects.object_path(hash);
    if !obj.exists() { return false; }
    let obj_ino  = fs::metadata(&obj).map(|m| m.ino()).unwrap_or(0);
    let file_ino = fs::metadata(abs).map(|m| m.ino()).unwrap_or(0);
    obj_ino != 0 && obj_ino == file_ino
}

/// Spawn `find <dir> -xdev <extra> -print0` and call cb per null-delimited path.
fn run_find<F: FnMut(PathBuf)>(dir: &Path, extra: &[&str], mut cb: F) {
    if !dir.exists() { return; }
    // Command::new("find").arg(dir).arg("-xdev").args(extra).arg("-print0")
    // Read stdout, split on null, call cb for each non-empty path.
}

/// Fork `chaos find <target> [path]` as a subprocess, parse proto records,
/// call cb for each.  The child inherits cwd and re-locates the same store.
fn for_each_find_record<F: FnMut(Record)>(_store: &Store, target: &str,
                                          path: &str, mut cb: F) {
    let exe = std::env::current_exe().unwrap_or_else(|e| die(e));
    let mut args = vec!["find".to_owned(), target.to_owned()];
    if !path.is_empty() { args.push(path.to_owned()); }
    let mut child = Command::new(&exe).args(&args)
        .stdout(Stdio::piped()).stderr(Stdio::inherit())
        .spawn().unwrap_or_else(|e| die(e));
    let stdout = child.stdout.take().unwrap();
    for line in BufReader::new(stdout).lines().flatten() {
        if let Some(rec) = Record::from_wire(&line) { cb(rec); }
    }
    child.wait().ok();
}

/// Parse `…/<ab>/<62>` back into a ContentHash.
fn hash_from_object_path(path: &Path) -> Option<ContentHash> {
    let suffix = path.file_name()?.to_str()?;
    let prefix = path.parent()?.file_name()?.to_str()?;
    if suffix.len() != 62 || prefix.len() != 2 { return None; }
    format!("{prefix}{suffix}").parse().ok()
}
```

## CLI command reference

```
chaos init                          Create .chaos in cwd (error if exists or nested)
chaos which                         Print path of enclosing .chaos
chaos find <objects|names> [path]   Enumerate via find(1), emit proto records
chaos put                           stdin → store (emit: put)
chaos cp <file>                     file  → store (emit: put)
chaos cat <hash>                    object → stdout (raw bytes)
chaos rm <hash|name>                Remove (emit: rm)
chaos ln <name>                     Ingest namespace file + link (emit: put? + ln)
chaos ln <hash> <name>              Link existing object to name (emit: ln)
chaos stat <hash|name>              Verify object or resolve name (emit: stat | fsck)
chaos stat <hash> <name>            Verify name → hash, then stat (emit: stat | fsck)
chaos ls [prefix]                   List names (emit: ln); just calls find names
chaos nsync [path]                  Resync namespace files into store (emit: ln on change)
chaos fsck                          Audit all objects (emit: fsck on problems)
```

## Verb semantics

| Verb | Meaning |
|------|---------|
| `put` | New object entered the store |
| `ln` | This name now maps to this hash; object is present here |
| `rm` | Name or object removed |
| `stat` | Object verified clean (emitted on success of integrity check) |
| `fsck` | Corruption detected; object quarantined |
| `nsync` | nsync encountered an anomaly with this name |

`put` and `ln` are always separate log entries. A new ingestion that gives
a name produces both: `put` if the object is new, then `ln`. A `ln` against
a pre-existing object emits only `ln`. The `ln` record implies "the object
is present here and you should have it too."

## Behavioral invariants

1. **Silence on success for batch commands.** `chaos nsync` and `chaos fsck`
   emit proto records only for changes/errors. A clean store produces no
   output. Use `chaos find` or `chaos ls` for full enumeration.

2. **Inode equality is the purity test.** A namespace file is "pure" iff
   its inode equals the corresponding object's inode. Same content in
   different inodes is *not* pure — `nsync` will re-link it.

3. **No permission manipulation.** Chaos never calls `chmod`. Files use
   process umask. Replacing a namespace file in place works.

4. **`chaos_ln` requires the hash to exist.** The library API does not
   accept "link to a hash that might not be there." Callers (`cmd_ingest`)
   handle the no-hash case by ingesting first.

5. **`chaos_stat` is called before every `chaos_ln`.** The object is
   verified before being linked; a corrupt object is quarantined and the
   link is refused. This matters for replication: applying a received
   `ln` record always re-verifies.

6. **Exact argument parsing everywhere.** No command silently ignores
   extra arguments. The `exact` and `at_most` helpers enforce this in
   the main dispatcher.

## Tests

Each module has a `#[cfg(test)] mod tests` with `tempfile` for fixtures.
Target ~35 tests covering:

- Hash: byte/reader hashing, hex roundtrip, invalid hash rejection
- HashStore: mv idempotent, remove, path computation
- Store: write/read, dedup, restore from quarantine, mismatch detection,
  removal with/without references, staged file cleanup, finding/initing
  with nested stores
- Namespace: ln + hash_of, dedup shares inode, atomic overwrite, rm
  preserves object, path traversal blocked, nested name
- Proto: roundtrip records (all variants), rejects null+null, escapes
  special characters, ignores extra slots
- chaos_store: find vs init, init in already-managed/nested cases

Total source line count target: ~1600 lines across all `.rs` files.
