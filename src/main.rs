//! ChAOS CLI
//!
//! Layers:
//!   main      — argument parsing, dispatch to cmd_*
//!   cmd_*     — terminal output (stdout/stderr), calls chaos_*
//!   chaos_*   — implementation; no I/O assumptions; closures for streaming

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use chaos::proto::{Record, Verb};
use chaos::{ContentHash, Store, STORE_DIR};

// ── main ──────────────────────────────────────────────────────────────────────

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 { usage(); process::exit(1); }

    let cmd  = args[1].as_str();
    let rest = &args[2..];

    if cmd == "init" { cmd_init(); return; }

    let cwd   = env::current_dir().unwrap_or_else(|e| die(e));
    let store = Store::find(&cwd).unwrap_or_else(|_| {
        eprintln!("chaos: no {STORE_DIR} found (run 'chaos init')");
        process::exit(1);
    });

    match cmd {
        "which" => {
            exact(cmd, rest, 0, "which");
            cmd_which(&store);
        }

        "find" => {
            at_most(cmd, rest, 2, "find <objects|names> [path]");
            let target = require_arg(cmd, rest, 0, "find <objects|names> [path]");
            let path   = rest.get(1).map(|s| s.as_str()).unwrap_or("");
            cmd_find(&store, target, path);
        }

        "put" => {
            exact(cmd, rest, 0, "put");
            let mut data = Vec::new();
            io::stdin().read_to_end(&mut data).unwrap_or_else(|e| die(e));
            cmd_put(&store, &data);
        }

        "cp" => {
            exact(cmd, rest, 1, "cp <file>");
            cmd_cp(&store, &rest[0]);
        }

        "cat" => {
            exact(cmd, rest, 1, "cat <hash>");
            cmd_cat(&store, &parse_hash(&rest[0]));
        }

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
            0 => { eprintln!("usage: chaos stat <hash|name>  or  chaos stat <hash> <name>"); process::exit(1); }
            _ => { eprintln!("chaos stat: too many arguments"); process::exit(1); }
        },

        "ls" => {
            at_most(cmd, rest, 1, "ls [prefix]");
            cmd_ls(&store, rest.first().map(|s| s.as_str()).unwrap_or(""));
        }

        "nsync" => {
            at_most(cmd, rest, 1, "nsync [path]");
            cmd_nsync(&store, rest.first().map(|s| s.as_str()).unwrap_or(""));
        }

        "fsck" => {
            exact(cmd, rest, 0, "fsck");
            cmd_fsck(&store);
        }

        other => { eprintln!("chaos: unknown command '{other}'"); usage(); process::exit(1); }
    }
}
// ── cmd_* — terminal output layer ────────────────────────────────────────────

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

fn cmd_find(store: &Store, target: &str, path: &str) {
    match target {
        "objects" => run_find(
            store.objects.root(),
            &["-mindepth", "2", "-maxdepth", "2", "-type", "f"],
            |p| {
                if let Some(h) = hash_from_object_path(&p) {
                    Record::with_hash(h, Verb::Stat).emit();
                }
            },
        ),
        "names" => {
            let ns_root = store.namespace.root().to_path_buf();
            let start   = if path.is_empty() { ns_root.clone() } else { ns_root.join(path) };
            run_find(&start,
                &["-mindepth", "1", "-path", "*/.chaos", "-prune", "-o", "-type", "f"],
                |p| {
                    if let Ok(rel) = p.strip_prefix(&ns_root) {
                        Record::with_name(rel, Verb::Ln).emit();
                    }
                },
            );
        }
        other => { eprintln!("chaos find: unknown target '{other}'"); process::exit(1); }
    }
}

fn cmd_put(store: &Store, data: &[u8]) {
    let staged = store.objects.stage_bytes(data).unwrap_or_else(|e| die(e));
    chaos_ingest(store, &staged).unwrap_or_else(|e| die(e));
}

fn cmd_cp(store: &Store, path: &str) {
    chaos_ingest(store, Path::new(path)).unwrap_or_else(|e| die_path(path, e));
}

fn cmd_cat(store: &Store, hash: &ContentHash) {
    use std::io::Write;
    io::stdout().write_all(&store.objects.read_bytes(hash).unwrap_or_else(|e| die(e))).unwrap();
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

/// Link an existing object to a name.  The object must already be in the store.
fn cmd_ln(store: &Store, hash: &ContentHash, name: &Path) {
    if let Err(e) = chaos_ln(store, hash, name) {
        eprintln!("chaos ln: {e}"); process::exit(1);
    }
}

/// Ingest a namespace file and link it.
/// Hashes the file, calls chaos_ingest, then cmd_ln.
fn cmd_ingest(store: &Store, name: &Path) {
    let abs  = store.namespace.root().join(name);
    let file = fs::File::open(&abs).unwrap_or_else(|e| die_path(&abs.display().to_string(), e));
    let hash = ContentHash::of_reader(file).unwrap_or_else(|e| die(e));

    if is_pure(store, &hash, &abs) { return; }  // already linked — silent

    chaos_ingest(store, &abs).unwrap_or_else(|e| die(e));  // emits put if new
    cmd_ln(store, &hash, name);                             // verifies + emits ln
}

/// Stat a single object by hash or name.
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

/// Verify that `name` points to `hash`, then stat the object.
fn cmd_stat_named(store: &Store, hash: &ContentHash, name: &Path) {
    match store.namespace.hash_of(name) {
        Err(e)             => { eprintln!("chaos stat: {}: {e}", name.display()); process::exit(1); }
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
            // fsck record already emitted by chaos_stat
            eprintln!("chaos fsck: {e}");
            problems += 1;
        }
    });
    if problems > 0 {
        eprintln!("chaos fsck: {problems} problem(s) found");
        process::exit(2);
    }
}

// ── chaos_* — implementation layer ───────────────────────────────────────────

/// Link `name` to an object.
///
/// - `Some(hash)`: object must exist; verify integrity first, then link.
/// - `None`:       hash the file, check purity, ingest if needed, link.
///
/// Returns `Ok(None)` if already pure (no change), `Ok(Some(hash))` if linked.
// ── chaos_* — log-generating implementation layer ────────────────────────────
//
// Every function here maps directly to one or more log records.
// Callers resolve arguments before calling into this layer.

/// Ingest a file into the object store.
///
/// Accepts any file path: a staged file inside `.chaos/`, a namespace file,
/// or an external file.  Files already inside `.chaos/` are renamed directly
/// into `objects/`; all others are copied to a staging temp file first.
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
    if is_new {
        Record::with_hash(hash.clone(), Verb::Put).emit();
    }
    Ok(hash)
}

/// Verify object integrity.
/// Emits a `fsck` record and quarantines to `lost+found/mismatch/` on mismatch.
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
/// Verifies integrity via `chaos_stat` before linking — a corrupt object is
/// quarantined (emitting `fsck`) and the link is refused.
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
/// Returns `Ok(false)` if the object had remaining hard-link references
/// and was moved to `lost+found/removed/` instead of being deleted.
fn chaos_rm(store: &Store, hash: Option<&ContentHash>, name: Option<&str>) -> chaos::Result<bool> {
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

/// Call `cb(name, result)` for every file in the namespace.
/// Skips already-pure files (cb not called).
fn chaos_nsync<F>(store: &Store, path: &str, mut cb: F)
where
    F: FnMut(&Path, chaos::Result<()>),
{
    for_each_find_record(store, "names", path, |rec| {
        if let Some(name_str) = rec.name {
            let name = PathBuf::from(&name_str);
            let abs  = store.namespace.root().join(&name);

            // Hash first to check purity (avoids staging for already-pure files).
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
                let _ = chaos_stat(store, &hash);
                // On error, chaos_stat already emitted the fsck record and
                // quarantined the corrupt object.  We continue: the object
                // is now absent, so chaos_ingest will install our staged copy.
            }

            if is_pure(store, &hash, &abs) { return; }  // already linked — skip cb

            // Ingest (copies file, emits put if new), then link (emits ln).
            if let Err(e) = chaos_ingest(store, &abs) {
                cb(&name, Err(e)); return;
            }
            cb(&name, chaos_ln(store, &hash, &name));
        }
    });
}

/// Call `cb(hash, result)` for every object in the store.
/// Skips clean objects (cb not called).
fn chaos_fsck<F>(store: &Store, mut cb: F)
where
    F: FnMut(&ContentHash, chaos::Result<()>),
{
    for_each_find_record(store, "objects", "", |rec| {
        if let Some(hash) = rec.hash {
            let result = chaos_stat(store, &hash);
            if result.is_err() {
                cb(&hash, result);
            }
        }
    });
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// True if `abs` and the object for `hash` share the same inode.
fn is_pure(store: &Store, hash: &ContentHash, abs: &Path) -> bool {
    let obj = store.objects.object_path(hash);
    if !obj.exists() { return false; }
    let obj_ino  = fs::metadata(&obj).map(|m| m.ino()).unwrap_or(0);
    let file_ino = fs::metadata(abs).map(|m| m.ino()).unwrap_or(0);
    obj_ino != 0 && obj_ino == file_ino
}

/// Spawn `find <dir> -xdev <extra> -print0`, call `cb` per null-delimited path.
fn run_find<F: FnMut(PathBuf)>(dir: &Path, extra: &[&str], mut cb: F) {
    if !dir.exists() { return; }
    let mut child = Command::new("find")
        .arg(dir).arg("-xdev").args(extra).arg("-print0")
        .stdout(Stdio::piped()).stderr(Stdio::inherit())
        .spawn().unwrap_or_else(|e| die(e));
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(0, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if buf.last() == Some(&0) { buf.pop(); }
                if !buf.is_empty() {
                    cb(PathBuf::from(String::from_utf8_lossy(&buf).as_ref()));
                }
            }
        }
    }
    child.wait().ok();
}

/// Fork `chaos find <target>`, parse proto records, call `cb` for each.
fn for_each_find_record<F: FnMut(Record)>(store: &Store, target: &str, path: &str, mut cb: F) {
    let exe = std::env::current_exe().unwrap_or_else(|e| die(e));
    let mut args = vec!["find".to_owned(), target.to_owned()];
    if !path.is_empty() { args.push(path.to_owned()); }
    let mut child = Command::new(&exe)
        .args(&args)
        .stdout(Stdio::piped()).stderr(Stdio::inherit())
        .spawn().unwrap_or_else(|e| die(e));
    let stdout = child.stdout.take().unwrap();
    for line in BufReader::new(stdout).lines().flatten() {
        if let Some(rec) = Record::from_wire(&line) { cb(rec); }
    }
    child.wait().ok();
    let _ = store;
}

/// Parse an object path `…/<ab>/<62>` into a ContentHash.
fn hash_from_object_path(path: &Path) -> Option<ContentHash> {
    let suffix = path.file_name()?.to_str()?;
    let prefix = path.parent()?.file_name()?.to_str()?;
    if suffix.len() != 62 || prefix.len() != 2 { return None; }
    format!("{prefix}{suffix}").parse().ok()
}

fn exact(cmd: &str, args: &[String], n: usize, usage: &str) {
    if args.len() != n {
        eprintln!("usage: chaos {usage}");
        eprintln!("       '{cmd}' takes exactly {n} argument{}", if n == 1 { "" } else { "s" });
        process::exit(1);
    }
}

fn at_most(cmd: &str, args: &[String], max: usize, usage: &str) {
    if args.len() > max {
        eprintln!("usage: chaos {usage}");
        eprintln!("       '{cmd}' takes at most {max} argument{}, got {}", if max == 1 { "" } else { "s" }, args.len());
        process::exit(1);
    }
}

fn require_arg<'a>(cmd: &str, args: &'a [String], n: usize, usage: &str) -> &'a str {
    if args.len() <= n {
        eprintln!("usage: chaos {usage}");
        eprintln!("       ('{cmd}' requires {} argument{})", n + 1, if n == 0 { "" } else { "s" });
        process::exit(1);
    }
    &args[n]
}

fn parse_hash(s: &str) -> ContentHash {
    s.parse().unwrap_or_else(|e| die(e))
}

fn die<T, E: std::fmt::Display>(e: E) -> T {
    eprintln!("chaos: error: {e}"); process::exit(1);
}

fn die_path<T>(path: &str, e: impl std::fmt::Display) -> T {
    eprintln!("chaos: {path}: {e}"); process::exit(1);
}

fn usage() {
    eprintln!("Usage: chaos <command> [args…]");
    eprintln!();
    eprintln!("  init                   create {STORE_DIR} in current directory");
    eprintln!("  which                  show enclosing {STORE_DIR}");
    eprintln!("  find <objects|names>   enumerate via find(1) (proto output)");
    eprintln!("  put                    stdin  → store  (proto: put)");
    eprintln!("  cp  <file>             file   → store  (proto: put)");
    eprintln!("  cat <hash>             object → stdout (raw bytes)");
    eprintln!("  rm  <hash|name>        remove (proto: rm)");
    eprintln!("  ln  [<hash>] <name>    link; ingest from file if no hash (proto: ln)");
    eprintln!("  stat <hash|name>       verify or report (proto: stat/fsck)");
    eprintln!("  ls  [prefix]           list names (proto: ln)");
    eprintln!("  nsync                  resync namespace (proto: ln on changes only)");
    eprintln!("  fsck                   audit objects   (proto: fsck on problems only)");
}
