//! `ccid flake-reads`: what a flake check reads, and which checks a change selects.
//!
//! Port of `flakereads/check-reads.py` preserving byte-for-byte CLI, JSON, and Nix store-path
//! parity.

use super::{posix_join, posix_normpath};
use crate::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use clap::Subcommand;
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const STORE: &str = "/nix/store";
const NIX32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
const EMPTY_FRACTION: f64 = 0.1;

/// Subcommands of `ccid flake-reads`.
#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// Parse an strace log of one flake evaluation as JSON.
    Parse {
        /// Path to the strace log file.
        strace: PathBuf,
        /// Path to the evaluated flake root.
        root: PathBuf,
        /// The flake.lock the evaluation ran on.
        #[arg(long)]
        lock: Option<PathBuf>,
        /// The derivation of the traced evaluation.
        #[arg(long)]
        drv: Option<String>,
        /// The derivation of the perturbed-lock evaluation.
        #[arg(long = "drv-perturbed")]
        drv_perturbed: Option<String>,
    },
    /// Select checks touched by changed repository paths read from stdin.
    Select {
        /// Directory holding `<name>.json` trace files.
        reads_dir: PathBuf,
        /// Check names to evaluate.
        names: Vec<String>,
        /// Previous flake.lock for per-input selection.
        #[arg(long = "lock-old")]
        lock_old: Option<PathBuf>,
        /// New flake.lock for per-input selection.
        #[arg(long = "lock-new")]
        lock_new: Option<PathBuf>,
    },
    /// Output a flake.lock with perturbed rev, lastModified, and revCount while keeping narHash.
    PerturbLock {
        /// Path to flake.lock.
        file: PathBuf,
    },
    /// Print lock nodes whose locked source differs between two flake.lock files, or null when structure differs.
    LockDelta {
        /// Old flake.lock.
        old: PathBuf,
        /// New flake.lock.
        new: PathBuf,
    },
}

fn call_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:\[pid\s+)?(\d+)\]? ([a-z0-9_]+)\((.*)$").unwrap())
}

fn quoted_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""((?:[^"\\]|\\.)*)""#).unwrap())
}

fn fd_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(AT_FDCWD|-?\d+)(?:<([^>]*)>)?").unwrap())
}

/// Undo single-character backslash escapes, matching `re.sub(r"\\(.)", lambda m: m.group(1), s)`.
fn unescape_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\n') => {
                    out.push('\\');
                    out.push('\n');
                }
                Some(next) => out.push(next),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Nix's base-32 text of a byte string (the characters of a store path's hash part).
pub fn nix32(raw: &[u8]) -> String {
    let count = (raw.len() * 8).div_ceil(5);
    let mut out = String::with_capacity(count);
    for i in (0..count).rev() {
        let j = (i * 5) / 8;
        let k = (i * 5) % 8;
        let lo = u16::from(raw[j]) >> k;
        let hi = if j + 1 < raw.len() {
            u16::from(raw[j + 1]) << (8 - k)
        } else {
            0
        };
        let c = usize::from((lo | hi) & 0x1F);
        out.push(char::from(NIX32[c]));
    }
    out
}

/// The store path Nix gives the source tree of a locked input: a fixed-output path of its NAR hash
/// (`sha256-<base64>`).
pub fn source_path(nar_hash: &str, name: &str, store: &str) -> Option<String> {
    let (algo, b64) = nar_hash.split_once('-')?;
    if algo != "sha256" {
        return None;
    }
    let decoded = STANDARD.decode(b64).ok()?;
    let mut hex = String::with_capacity(decoded.len() * 2);
    for byte in decoded {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    let fingerprint = format!("source:sha256:{hex}:{store}:{name}");
    let digest = Sha256::digest(fingerprint.as_bytes());
    let mut folded = [0u8; 20];
    for (i, &byte) in digest.iter().enumerate() {
        folded[i % 20] ^= byte;
    }
    Some(format!("{store}/{}-{name}", nix32(&folded)))
}

/// Serialize a JSON value identically to Python's `json.dumps(value, sort_keys=True)`:
/// sorted object keys, `", "` and `": "` separators, and `ensure_ascii=True`.
pub(crate) fn to_python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_python_json_str(s, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_json_str(key, out);
                out.push_str(": ");
                write_python_json(&map[key], out);
            }
            out.push('}');
        }
    }
}

fn write_python_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x80 => out.push(c),
            c if (c as u32) <= 0xFFFF => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// A fingerprint of the structure of a `flake.lock`: which nodes exist, how they are wired, and
/// what the flake asked for.
pub fn lock_shape(lock: &Value) -> String {
    let mut nodes_out = Map::new();
    if let Some(nodes) = lock.get("nodes").and_then(Value::as_object) {
        for (name, node) in nodes {
            let mut entry = Map::new();
            let inputs = node
                .get("inputs")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            let original = node.get("original").cloned().unwrap_or(Value::Null);
            let flake = node.get("flake").cloned().unwrap_or(Value::Bool(true));
            entry.insert("inputs".to_owned(), inputs);
            entry.insert("original".to_owned(), original);
            entry.insert("flake".to_owned(), flake);
            nodes_out.insert(name.clone(), Value::Object(entry));
        }
    }
    let mut shape = Map::new();
    shape.insert(
        "root".to_owned(),
        lock.get("root").cloned().unwrap_or(Value::Null),
    );
    shape.insert(
        "version".to_owned(),
        lock.get("version").cloned().unwrap_or(Value::Null),
    );
    shape.insert("nodes".to_owned(), Value::Object(nodes_out));
    let serialized = to_python_json(&Value::Object(shape));
    let digest = Sha256::digest(serialized.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// The names of the lock nodes whose locked source differs, or `None` when the structure differs.
pub fn lock_delta(old: &Value, new: &Value) -> Option<BTreeSet<String>> {
    if lock_shape(old) != lock_shape(new) {
        return None;
    }
    let old_nodes = old.get("nodes").and_then(Value::as_object)?;
    let new_nodes = new.get("nodes").and_then(Value::as_object)?;
    let mut changed = BTreeSet::new();
    for (name, old_node) in old_nodes {
        let old_locked = old_node.get("locked").unwrap_or(&Value::Null);
        let new_locked = new_nodes
            .get(name)
            .and_then(|n| n.get("locked"))
            .unwrap_or(&Value::Null);
        if old_locked != new_locked {
            changed.insert(name.clone());
        }
    }
    Some(changed)
}

/// Read and validate a `flake.lock` JSON file; returns `None` when unreadable or invalid.
pub fn read_lock(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    let lock: Value = serde_json::from_slice(&bytes).ok()?;
    if lock.get("nodes").is_some_and(Value::is_object) {
        Some(lock)
    } else {
        None
    }
}

/// Return a copy of `lock` with perturbed `rev`, `lastModified`, and `revCount` in every locked
/// node while keeping `narHash` identical.
pub fn perturb_lock(lock: &Value) -> Value {
    let mut out = lock.clone();
    if let Some(nodes) = out.get_mut("nodes").and_then(Value::as_object_mut) {
        for node in nodes.values_mut() {
            let Some(locked) = node.get_mut("locked").and_then(Value::as_object_mut) else {
                continue;
            };
            if locked.is_empty() {
                continue;
            }
            if let Some(rev) = locked.get("rev").and_then(Value::as_str) {
                if let Some(first) = rev.chars().next() {
                    let prefix = if first == 'f' { 'e' } else { 'f' };
                    let perturbed = format!("{prefix}{}", &rev[first.len_utf8()..]);
                    locked.insert("rev".to_owned(), Value::String(perturbed));
                }
            }
            for key in ["lastModified", "revCount"] {
                if let Some(val) = locked.get(key) {
                    if let Some(n) = val.as_i64() {
                        locked.insert(key.to_owned(), Value::from(n + 7));
                    } else if let Some(n) = val.as_u64() {
                        locked.insert(key.to_owned(), Value::from(n + 7));
                    }
                }
            }
        }
    }
    out
}

/// Build the `"lock"` section of a parsed trace.
pub fn lock_reads(
    store_roots: &BTreeSet<String>,
    lock_opens: usize,
    lock: &Value,
    drv: Option<&str>,
    drv_perturbed: Option<&str>,
) -> Value {
    let mut by_path: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(nodes) = lock.get("nodes").and_then(Value::as_object) {
        for (name, node) in nodes {
            let nar_hash = node
                .get("locked")
                .and_then(Value::as_object)
                .and_then(|locked| locked.get("narHash"))
                .and_then(Value::as_str);
            if let Some(path) = nar_hash.and_then(|h| source_path(h, "source", STORE)) {
                by_path.entry(path).or_default().push(name.clone());
            }
        }
    }
    let mut inputs = BTreeSet::new();
    for root in store_roots {
        if let Some(names) = by_path.get(root) {
            for name in names {
                inputs.insert(name.clone());
            }
        }
    }
    let mut section = Map::new();
    section.insert(
        "inputs".to_owned(),
        Value::Array(inputs.into_iter().map(Value::String).collect()),
    );
    section.insert("opens".to_owned(), Value::from(lock_opens));
    section.insert("shape".to_owned(), Value::String(lock_shape(lock)));
    if let (Some(a), Some(b)) = (drv, drv_perturbed) {
        section.insert(
            "sensitive".to_owned(),
            Value::Bool(a.is_empty() || b.is_empty() || a != b),
        );
    }
    Value::Object(section)
}

/// Parse a flake evaluation strace log into `{"absent": [...], "dirs": [...], "files": [...]}`
/// (and optional `"lock"`).
pub fn parse(
    trace: &Path,
    root: &Path,
    lock: Option<&Value>,
    drv: Option<&str>,
    drv_perturbed: Option<&str>,
) -> Result<Value> {
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    #[cfg(unix)]
    let root_str = posix_normpath(&canonical_root.to_string_lossy());
    #[cfg(not(unix))]
    let root_str = posix_normpath(&canonical_root.to_string_lossy().replace('\\', "/"));

    let raw = fs::read(trace)?;
    let text = String::from_utf8_lossy(&raw);

    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut absent = BTreeSet::new();
    let mut store_roots = BTreeSet::new();
    let mut lock_opens = 0usize;

    let store_prefix = format!("{STORE}/");
    let root_prefix = format!("{root_str}/");
    let call_regex = call_re();
    let quoted_regex = quoted_re();
    let fd_regex = fd_re();

    for line in text.lines() {
        let Some(caps) = call_regex.captures(line) else {
            continue;
        };
        let call = &caps[2];
        let args = &caps[3];
        let mut path: Option<String> = None;
        if call == "getdents64" {
            if let Some(fd) = fd_regex.captures(args) {
                path = fd.get(2).map(|m| m.as_str().to_owned());
            }
        } else if args.starts_with('"') {
            if let Some(q) = quoted_regex.captures(args) {
                if q.get(0).is_some_and(|m| m.start() == 0) {
                    path = Some(unescape_simple(&q[1]));
                }
            }
        } else if let Some(fd) = fd_regex.captures(args) {
            let fd_end = fd.get(0).map_or(0, |m| m.end());
            let fd_num = &fd[1];
            let fd_path = fd.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty());
            if let Some(q) = quoted_regex.captures(&args[fd_end..]) {
                let rel = unescape_simple(&q[1]);
                if rel.starts_with('/') {
                    path = Some(rel);
                } else if let Some(base) = fd_path {
                    path = Some(if rel.is_empty() {
                        base.to_owned()
                    } else {
                        posix_join(base, &rel)
                    });
                } else if fd_num == "AT_FDCWD" {
                    path = None;
                }
            } else if let Some(base) = fd_path {
                path = Some(base.to_owned());
            }
        }

        let Some(raw_path) = path.filter(|p| !p.is_empty()) else {
            continue;
        };
        let norm = posix_normpath(&raw_path);
        if norm.starts_with(&store_prefix) {
            let root_entry: Vec<&str> = norm.split('/').take(4).collect();
            store_roots.insert(root_entry.join("/"));
            continue;
        }
        let rel = if norm == root_str {
            "."
        } else if let Some(stripped) = norm.strip_prefix(&root_prefix) {
            stripped
        } else {
            continue;
        };

        if rel == "flake.lock"
            && matches!(call, "open" | "openat" | "openat2")
            && !line.contains(") = -1 ")
        {
            lock_opens += 1;
        }
        if call == "getdents64" {
            dirs.insert(rel.to_owned());
        } else if !line.contains("<unfinished ...>") && line.contains(") = -1 ENOENT") {
            absent.insert(rel.to_owned());
        } else {
            files.insert(rel.to_owned());
        }
    }

    absent.retain(|entry| !files.contains(entry));
    files.retain(|entry| !canonical_root.join(entry).is_dir());

    let mut out = Map::new();
    out.insert(
        "files".to_owned(),
        Value::Array(files.into_iter().map(Value::String).collect()),
    );
    out.insert(
        "dirs".to_owned(),
        Value::Array(dirs.into_iter().map(Value::String).collect()),
    );
    out.insert(
        "absent".to_owned(),
        Value::Array(absent.into_iter().map(Value::String).collect()),
    );
    if let Some(lock) = lock {
        out.insert(
            "lock".to_owned(),
            lock_reads(&store_roots, lock_opens, lock, drv, drv_perturbed),
        );
    }
    Ok(Value::Object(out))
}

/// The reason a changed path touches these reads, or `None`.
pub fn touches(reads: &Value, path: &str, files: bool) -> Option<String> {
    if files {
        if let Some(read_files) = reads.get("files").and_then(Value::as_array) {
            if read_files.iter().any(|v| v.as_str() == Some(path)) {
                return Some(format!("reads {path}"));
            }
        }
    }
    if let Some(read_dirs) = reads.get("dirs").and_then(Value::as_array) {
        for dir in read_dirs.iter().filter_map(Value::as_str) {
            if dir == "." || path.starts_with(&format!("{dir}/")) {
                return Some(format!("lists {dir}/"));
            }
        }
    }
    if let Some(read_absent) = reads.get("absent").and_then(Value::as_array) {
        let parts: Vec<&str> = path.split('/').collect();
        for i in 1..=parts.len() {
            let prefix = parts[..i].join("/");
            if read_absent.iter().any(|v| v.as_str() == Some(&prefix)) {
                return Some(format!("probed {prefix}, which {path} creates"));
            }
        }
    }
    None
}

/// The reason a `flake.lock` change touches these reads, or `None`.
pub fn lock_touches(reads: &Value, delta: &BTreeSet<String>, shape: &str) -> Option<String> {
    let lock = reads.get("lock").and_then(Value::as_object);
    let Some(lock) = lock.filter(|m| !m.is_empty()) else {
        return Some(
            "its trace has no lock section (traced before the per-input selection)".to_owned(),
        );
    };
    if lock.get("shape").and_then(Value::as_str) != Some(shape) {
        return Some("the structure of flake.lock differs from the one it was traced with".into());
    }
    let opens = lock.get("opens");
    if opens.and_then(Value::as_u64) != Some(1) {
        let repr = match opens {
            Some(Value::Null) | None => "None".to_owned(),
            Some(v) => v.to_string(),
        };
        return Some(format!(
            "a Nix expression reads flake.lock itself ({repr} opens)"
        ));
    }
    if lock.get("sensitive") != Some(&Value::Bool(false)) {
        return Some(
            "its derivation moves with the metadata of the inputs (or that was not measured)"
                .to_owned(),
        );
    }
    let inputs = lock.get("inputs").and_then(Value::as_array);
    let Some(inputs) = inputs.filter(|a| !a.is_empty()) else {
        return Some("no input it touched could be identified".to_owned());
    };
    let mut hits: Vec<&str> = inputs
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| delta.contains(*name))
        .collect();
    hits.sort_unstable();
    hits.first()
        .map(|first| format!("touches the changed input {first}"))
}

fn non_empty_array(value: &Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}

/// Why the traces in `reads_dir` cannot be trusted, or `None`.
pub fn degenerate_map(reads_dir: &Path, names: &[String]) -> Option<String> {
    let mut traced = 0usize;
    let mut empty = 0usize;
    for name in names {
        let file = reads_dir.join(format!("{name}.json"));
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        let Ok(reads) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if !reads.is_object() {
            continue;
        }
        traced += 1;
        if !(non_empty_array(&reads, "files")
            || non_empty_array(&reads, "dirs")
            || non_empty_array(&reads, "absent"))
        {
            empty += 1;
        }
    }
    if traced > 0 && (empty as f64) > (traced as f64) * EMPTY_FRACTION {
        return Some(format!("{empty} of {traced} traces read nothing"));
    }
    None
}

/// Select touched checks, returning `(selected_names, stderr_reasons)`.
pub fn select(
    reads_dir: &Path,
    names: &[String],
    changed: &[String],
    lock_old: Option<&Path>,
    lock_new: Option<&Path>,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut delta: Option<BTreeSet<String>> = None;
    let mut shape: Option<String> = None;
    if changed.iter().any(|p| p == "flake.lock") {
        if let (Some(old_path), Some(new_path)) = (lock_old, lock_new) {
            if let (Some(old), Some(new)) = (read_lock(old_path), read_lock(new_path)) {
                delta = lock_delta(&old, &new);
                shape = Some(lock_shape(&new));
            }
        }
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    if let Some(degenerate) = degenerate_map(reads_dir, names) {
        err.push(format!(
            "check-reads: DEGENERATE MAP: {degenerate}; selecting EVERY check ({}) instead of trusting it",
            names.len()
        ));
        out.extend(names.iter().cloned());
        return Ok((out, err));
    }

    for name in names {
        let file = reads_dir.join(format!("{name}.json"));
        if !file.exists() {
            err.push(format!("{name}: not traced yet"));
            out.push(name.clone());
            continue;
        }
        let reads: Value = serde_json::from_slice(&fs::read(&file)?)?;
        for path in changed {
            let why = if path == "flake.lock" {
                if let (Some(delta_set), Some(shape_str)) = (&delta, &shape) {
                    touches(&reads, path, false)
                        .or_else(|| lock_touches(&reads, delta_set, shape_str))
                } else {
                    touches(&reads, path, true)
                }
            } else {
                touches(&reads, path, true)
            };
            if let Some(reason) = why {
                err.push(format!("{name}: {reason}"));
                out.push(name.clone());
                break;
            }
        }
    }
    Ok((out, err))
}

/// Execute a `ccid flake-reads` subcommand.
pub fn run(action: &Action) -> Result<u8> {
    match action {
        Action::Parse {
            strace,
            root,
            lock,
            drv,
            drv_perturbed,
        } => {
            let lock_value = lock.as_deref().and_then(read_lock);
            let parsed = parse(
                strace,
                root,
                lock_value.as_ref(),
                drv.as_deref(),
                drv_perturbed.as_deref(),
            )?;
            println!("{}", serde_json::to_string(&parsed)?);
            Ok(0)
        }
        Action::Select {
            reads_dir,
            names,
            lock_old,
            lock_new,
        } => {
            let stdin = io::stdin();
            let mut changed = Vec::new();
            for line in stdin.lock().lines() {
                let line = line?;
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    changed.push(trimmed.to_owned());
                }
            }
            let (selected, reasons) = select(
                reads_dir,
                names,
                &changed,
                lock_old.as_deref(),
                lock_new.as_deref(),
            )?;
            for reason in reasons {
                eprintln!("{reason}");
            }
            for name in selected {
                println!("{name}");
            }
            Ok(0)
        }
        Action::PerturbLock { file } => {
            let Some(lock) = read_lock(file) else {
                eprintln!("check-reads: the lock file could not be read");
                return Ok(2);
            };
            println!("{}", serde_json::to_string_pretty(&perturb_lock(&lock))?);
            Ok(0)
        }
        Action::LockDelta { old, new } => {
            let (Some(old_lock), Some(new_lock)) = (read_lock(old), read_lock(new)) else {
                eprintln!("check-reads: a lock file could not be read");
                return Ok(2);
            };
            let value = match lock_delta(&old_lock, &new_lock) {
                None => Value::Null,
                Some(nodes) => Value::Array(nodes.into_iter().map(Value::String).collect()),
            };
            println!("{}", serde_json::to_string(&value)?);
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    const VECTORS: [(&str, &str); 4] = [
        (
            "sha256-H83yz/do+hjOO0uujHyH8RgtIQP2v7Mw+cLwcZK/xKc=",
            "/nix/store/2010s04mqpq7q1kch0ddc9b429s2vh9v-source",
        ),
        (
            "sha256-l0KFg5HjrsfsO/JpG+r7fRrqm12kzFHyUHqHCVpMMbI=",
            "/nix/store/01x5k4nlxcpyd85nnr0b9gm89rm8ff4x-source",
        ),
        (
            "sha256-eINUtQW48bf9G3EYprthHMll8VDKxaXQP52TZFuwMmE=",
            "/nix/store/v3yzs42ycmx17dfl5qzn00x6wxw4xrgz-source",
        ),
        (
            "sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768=",
            "/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source",
        ),
    ];

    fn make_lock(nodes: &[(&str, &str, &str)]) -> Value {
        let mut root_inputs = Map::new();
        let mut nodes_map = Map::new();
        for &(name, nar_hash, rev) in nodes {
            root_inputs.insert(name.to_owned(), Value::String(name.to_owned()));
            nodes_map.insert(
                name.to_owned(),
                json!({
                    "locked": {
                        "narHash": nar_hash,
                        "rev": rev,
                        "type": "github"
                    },
                    "original": {
                        "type": "github",
                        "repo": name
                    }
                }),
            );
        }
        nodes_map.insert("root".to_owned(), json!({ "inputs": root_inputs }));
        json!({
            "nodes": nodes_map,
            "root": "root",
            "version": 7
        })
    }

    fn write_json(path: &Path, doc: &Value) {
        fs::write(path, serde_json::to_vec(doc).unwrap()).unwrap();
    }

    #[test]
    fn source_path_matches_real_nix_vectors() {
        for (hash, expected) in VECTORS {
            assert_eq!(
                source_path(hash, "source", STORE).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(source_path("sha1-AAAA", "source", STORE), None);
    }

    #[test]
    fn parse_and_select_basic_reads() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("export");
        for sub in ["nix", "catalog/providers", "machines/a"] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        for file in [
            "flake.nix",
            "nix/a.nix",
            "nix/b.nix",
            "catalog/providers/x.toml",
            "machines/a/machine.toml",
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        let canon = fs::canonicalize(&root).unwrap();
        #[cfg(unix)]
        let r = canon.to_string_lossy().into_owned();
        #[cfg(not(unix))]
        let r = canon.to_string_lossy().replace('\\', "/");

        let trace = dir.path().join("st");
        fs::write(
            &trace,
            format!(
                r#"101 openat(AT_FDCWD, "{r}/flake.nix", O_RDONLY|O_CLOEXEC) = 5</x>
101 openat(7<{r}/nix>, "a.nix", O_RDONLY|O_NOFOLLOW|O_CLOEXEC) = 8<{r}/nix/a.nix>
102 newfstatat(7<{r}/nix>, "b.nix" <unfinished ...>
101 newfstatat(7<{r}/nix>, "missing.nix", 0x7ffd, AT_SYMLINK_NOFOLLOW) = -1 ENOENT (No such file or directory)
102 <... newfstatat resumed>{{st_mode=S_IFREG|0644, st_size=1, ...}}, AT_SYMLINK_NOFOLLOW) = 0
101 getdents64(9<{r}/catalog/providers>, 0x55 /* 3 entries */, 32768) = 80
101 newfstatat(AT_FDCWD, "{r}/catalog", {{st_mode=S_IFDIR|0755, ...}}, 0) = 0
101 access("{r}/hosts/new.nix", F_OK) = -1 ENOENT (No such file or directory)
101 openat(AT_FDCWD, "/nix/store/abc-source/x.nix", O_RDONLY) = 3
101 openat(AT_FDCWD, "eval", O_RDONLY) = -1 ENOENT (No such file or directory)
"#
            ),
        )
        .unwrap();

        let reads = parse(&trace, &root, None, None, None).unwrap();
        assert_eq!(
            reads["files"],
            json!(["flake.nix", "nix/a.nix", "nix/b.nix"])
        );
        assert_eq!(reads["dirs"], json!(["catalog/providers"]));
        assert_eq!(reads["absent"], json!(["hosts/new.nix", "nix/missing.nix"]));

        let rd = dir.path().join("reads");
        fs::create_dir(&rd).unwrap();
        write_json(&rd.join("a.json"), &reads);
        write_json(
            &rd.join("b.json"),
            &json!({"files": ["nix/b.nix"], "dirs": [], "absent": []}),
        );
        let names = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];

        let run_select = |changed: &[&str]| -> Vec<String> {
            let changed: Vec<String> = changed.iter().map(|s| (*s).to_owned()).collect();
            select(&rd, &names, &changed, None, None).unwrap().0
        };

        assert_eq!(run_select(&["docs/x.md"]), vec!["c"]);
        assert_eq!(run_select(&["nix/a.nix"]), vec!["a", "c"]);
        assert_eq!(run_select(&["nix/b.nix"]), vec!["a", "b", "c"]);
        assert_eq!(run_select(&["catalog/providers/new.toml"]), vec!["a", "c"]);
        assert_eq!(run_select(&["hosts/new.nix"]), vec!["a", "c"]);
        assert_eq!(run_select(&["nix/missing.nix/inner"]), vec!["a", "c"]);
        assert_eq!(run_select(&["catalog/other.toml"]), vec!["c"]);
        assert_eq!(run_select(&[]), vec!["c"]);
    }

    #[test]
    fn parse_lock_and_per_input_selection() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("export");
        fs::create_dir_all(root.join("nix")).unwrap();
        fs::write(
            root.join("flake.nix"),
            "{ outputs = { self }: { rev = self.rev or self.dirtyRev; }; }",
        )
        .unwrap();
        fs::write(root.join("flake.lock"), "{}").unwrap();
        fs::write(root.join("nix/a.nix"), "{ x = 1; }").unwrap();

        let (nixpkgs_hash, nixpkgs_path) = VECTORS[0];
        let (utils_hash, utils_path) = VECTORS[1];
        let (deploy_hash, _) = VECTORS[2];
        let (systems_hash, _) = VECTORS[3];

        let lk_path = dir.path().join("flake.lock");
        let lk_doc = make_lock(&[
            ("nixpkgs", nixpkgs_hash, "r1"),
            ("utils", utils_hash, "r2"),
            ("deploy", deploy_hash, "r3"),
            ("systems", systems_hash, "r4"),
        ]);
        write_json(&lk_path, &lk_doc);

        let canon = fs::canonicalize(&root).unwrap();
        #[cfg(unix)]
        let r = canon.to_string_lossy().into_owned();
        #[cfg(not(unix))]
        let r = canon.to_string_lossy().replace('\\', "/");

        let trace = dir.path().join("st");
        let trace_body = format!(
            r#"101 openat(AT_FDCWD, "{r}/flake.nix", O_RDONLY|O_CLOEXEC) = 5</x>
101 openat2(7<{r}>, "flake.lock", {{flags=O_RDONLY|O_CLOEXEC, resolve=RESOLVE_NO_SYMLINKS|RESOLVE_BENEATH}}, 24) = 8<{r}/flake.lock>
101 newfstatat(7<{r}>, "flake.lock", {{st_mode=S_IFREG|0664, st_size=2, ...}}, AT_SYMLINK_NOFOLLOW) = 0
101 openat(AT_FDCWD, "{nixpkgs_path}", O_RDONLY|O_NOFOLLOW|O_CLOEXEC) = 9<{nixpkgs_path}>
101 openat2(9<{nixpkgs_path}>, "flake.nix", {{flags=O_RDONLY|O_CLOEXEC}}, 24) = 12<{nixpkgs_path}/flake.nix>
102 openat2(12<{nixpkgs_path}/lib>, "default.nix" <unfinished ...>
101 newfstatat(AT_FDCWD, "{utils_path}/flake.nix", {{st_mode=S_IFREG|0444, ...}}, 0) = 0
101 openat(AT_FDCWD, "/nix/store/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz-bash-5.3/bin/bash", O_RDONLY) = 3
101 openat(AT_FDCWD, "{r}/nix/a.nix", O_RDONLY) = 3
"#
        );
        fs::write(&trace, &trace_body).unwrap();

        let lock_val = read_lock(&lk_path).unwrap();
        let reads = parse(&trace, &root, Some(&lock_val), None, None).unwrap();
        assert_eq!(reads["lock"]["inputs"], json!(["nixpkgs", "utils"]));
        assert_eq!(reads["lock"]["opens"], json!(1));
        assert!(reads["lock"].get("sensitive").is_none());
        assert_eq!(reads["lock"]["shape"], json!(lock_shape(&lock_val)));

        let same_drv = parse(
            &trace,
            &root,
            Some(&lock_val),
            Some("/nix/store/a.drv"),
            Some("/nix/store/a.drv"),
        )
        .unwrap();
        assert_eq!(same_drv["lock"]["sensitive"], json!(false));

        let diff_drv = parse(
            &trace,
            &root,
            Some(&lock_val),
            Some("/nix/store/a.drv"),
            Some("/nix/store/b.drv"),
        )
        .unwrap();
        assert_eq!(diff_drv["lock"]["sensitive"], json!(true));

        let empty_perturbed = parse(
            &trace,
            &root,
            Some(&lock_val),
            Some("/nix/store/a.drv"),
            Some(""),
        )
        .unwrap();
        assert_eq!(empty_perturbed["lock"]["sensitive"], json!(true));

        let both_empty = parse(&trace, &root, Some(&lock_val), Some(""), Some("")).unwrap();
        assert_eq!(both_empty["lock"]["sensitive"], json!(true));

        let plain = parse(&trace, &root, None, None, None).unwrap();
        assert!(plain.get("lock").is_none());

        fs::write(
            &trace,
            format!("{trace_body}103 openat(AT_FDCWD, \"{r}/flake.lock\", O_RDONLY) = 11</x>\n"),
        )
        .unwrap();
        let again = parse(&trace, &root, Some(&lock_val), None, None).unwrap();
        assert_eq!(again["lock"]["opens"], json!(2));

        let broken = dir.path().join("broken.lock");
        fs::write(&broken, "{ not json").unwrap();
        assert!(read_lock(&broken).is_none());

        // Selection with two lock files
        let old = make_lock(&[
            ("nixpkgs", nixpkgs_hash, "r1"),
            ("utils", utils_hash, "r2"),
            ("deploy", deploy_hash, "r3"),
        ]);
        let bump_hash = format!("sha256-{}=", "A".repeat(43));
        let bump = make_lock(&[
            ("nixpkgs", nixpkgs_hash, "r1"),
            ("utils", utils_hash, "r2"),
            ("deploy", &bump_hash, "r9"),
        ]);
        let shape = lock_shape(&old);
        let rd = dir.path().join("reads2");
        fs::create_dir(&rd).unwrap();

        let trace_of = |inputs: &[&str], opens: u64, sensitive: Option<bool>, s: &str| -> Value {
            let mut lock_obj = Map::new();
            lock_obj.insert("inputs".to_owned(), json!(inputs));
            lock_obj.insert("opens".to_owned(), json!(opens));
            lock_obj.insert("shape".to_owned(), json!(s));
            if let Some(sens) = sensitive {
                lock_obj.insert("sensitive".to_owned(), json!(sens));
            }
            json!({
                "files": ["flake.nix", "flake.lock"],
                "dirs": [],
                "absent": [],
                "lock": lock_obj
            })
        };

        write_json(
            &rd.join("uses-deploy.json"),
            &trace_of(&["nixpkgs", "deploy"], 1, Some(false), &shape),
        );
        write_json(
            &rd.join("uses-utils.json"),
            &trace_of(&["nixpkgs", "utils"], 1, Some(false), &shape),
        );
        write_json(
            &rd.join("reads-the-lock.json"),
            &trace_of(&["nixpkgs"], 2, Some(false), &shape),
        );
        write_json(
            &rd.join("uses-metadata.json"),
            &trace_of(&["nixpkgs"], 1, Some(true), &shape),
        );
        write_json(
            &rd.join("not-measured.json"),
            &trace_of(&["nixpkgs"], 1, None, &shape),
        );
        write_json(
            &rd.join("no-input.json"),
            &trace_of(&[], 1, Some(false), &shape),
        );
        write_json(
            &rd.join("stale-shape.json"),
            &trace_of(&["nixpkgs"], 1, Some(false), &"0".repeat(64)),
        );
        write_json(
            &rd.join("old-format.json"),
            &json!({"files": ["flake.nix", "flake.lock"], "dirs": [], "absent": []}),
        );
        write_json(
            &rd.join("whole-repo.json"),
            &json!({
                "files": ["catalog/x.toml"],
                "dirs": ["."],
                "absent": [],
                "lock": {"inputs": ["nixpkgs"], "opens": 1, "sensitive": false, "shape": shape}
            }),
        );
        write_json(
            &rd.join("pure.json"),
            &json!({
                "files": ["catalog/x.toml"],
                "dirs": [],
                "absent": [],
                "lock": {"inputs": ["nixpkgs"], "opens": 1, "sensitive": false, "shape": shape}
            }),
        );

        let names: Vec<String> = [
            "uses-deploy",
            "uses-utils",
            "reads-the-lock",
            "uses-metadata",
            "not-measured",
            "no-input",
            "stale-shape",
            "old-format",
            "whole-repo",
            "pure",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let lo = dir.path().join("old.lock");
        let ln = dir.path().join("new.lock");
        write_json(&lo, &old);
        write_json(&ln, &bump);

        let (sel, why) = select(&rd, &names, &["flake.lock".into()], Some(&lo), Some(&ln)).unwrap();
        assert_eq!(
            sel,
            vec![
                "uses-deploy",
                "reads-the-lock",
                "uses-metadata",
                "not-measured",
                "no-input",
                "stale-shape",
                "old-format",
                "whole-repo",
            ]
        );
        let why_joined = why.join("\n");
        assert!(why_joined.contains("touches the changed input deploy"));
        assert!(!why_joined.contains("uses-utils"));
        assert_eq!(
            lock_delta(&old, &bump),
            Some(BTreeSet::from(["deploy".to_owned()]))
        );

        // Renamed node -> structural change -> lock_delta is None
        let renamed = make_lock(&[
            ("nixpkgs", nixpkgs_hash, "r1"),
            ("utils", utils_hash, "r2"),
            ("other", deploy_hash, "r3"),
        ]);
        write_json(&ln, &renamed);
        assert_eq!(lock_delta(&old, &renamed), None);
        let (sel, _) = select(&rd, &names, &["flake.lock".into()], Some(&lo), Some(&ln)).unwrap();
        let all_except_pure: Vec<String> = names.iter().filter(|n| *n != "pure").cloned().collect();
        assert_eq!(sel, all_except_pure);

        // Follows change -> structural change
        let mut follows = old.clone();
        follows["nodes"]["root"]["inputs"]["deploy"] = json!(["utils"]);
        assert_eq!(lock_delta(&old, &follows), None);

        // Missing new lock -> selects all reading flake.lock
        write_json(&ln, &bump);
        let (sel, _) = select(&rd, &names, &["flake.lock".into()], Some(&lo), None).unwrap();
        assert_eq!(sel, all_except_pure);

        // Unreadable new lock -> selects all reading flake.lock
        fs::write(&ln, "not json").unwrap();
        let (sel, _) = select(&rd, &names, &["flake.lock".into()], Some(&lo), Some(&ln)).unwrap();
        assert_eq!(sel, all_except_pure);

        // Restored valid bump + other changed paths
        write_json(&ln, &bump);
        let (sel, _) = select(
            &rd,
            &names,
            &["flake.nix".into(), "flake.lock".into()],
            Some(&lo),
            Some(&ln),
        )
        .unwrap();
        assert_eq!(sel, all_except_pure);

        let (sel, _) = select(
            &rd,
            &names,
            &["catalog/x.toml".into(), "flake.lock".into()],
            Some(&lo),
            Some(&ln),
        )
        .unwrap();
        assert!(sel.contains(&"pure".to_owned()));
        assert!(!sel.contains(&"uses-utils".to_owned()));

        let (sel, _) = select(&rd, &names, &["nix/a.nix".into()], Some(&lo), Some(&ln)).unwrap();
        assert_eq!(sel, vec!["whole-repo"]);

        // perturb_lock preserves narHash, structure, and root node, while perturbing rev
        let perturbed = perturb_lock(&old);
        assert_eq!(
            perturbed["nodes"]["deploy"]["locked"]["narHash"],
            old["nodes"]["deploy"]["locked"]["narHash"]
        );
        let old_rev = old["nodes"]["deploy"]["locked"]["rev"].as_str().unwrap();
        let new_rev = perturbed["nodes"]["deploy"]["locked"]["rev"]
            .as_str()
            .unwrap();
        assert_ne!(old_rev, new_rev);
        assert_eq!(old_rev.len(), new_rev.len());
        assert_eq!(lock_shape(&perturbed), lock_shape(&old));
        assert_eq!(perturbed["nodes"]["root"], old["nodes"]["root"]);
    }

    #[test]
    fn degenerate_map_selects_all_loudly() {
        let dir = tempdir().unwrap();
        let names = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        for n in &names {
            write_json(
                &dir.path().join(format!("{n}.json")),
                &json!({"files": [], "dirs": [], "absent": []}),
            );
        }
        let (sel, err) = select(dir.path(), &names, &["hosts/x.nix".into()], None, None).unwrap();
        assert_eq!(sel, names);
        assert!(err.join("\n").contains("DEGENERATE MAP"));

        write_json(
            &dir.path().join("a.json"),
            &json!({"files": ["flake.nix"], "dirs": [], "absent": []}),
        );
        write_json(
            &dir.path().join("b.json"),
            &json!({"files": ["flake.nix"], "dirs": [], "absent": []}),
        );
        let (sel, err) = select(dir.path(), &names, &["hosts/x.nix".into()], None, None).unwrap();
        assert_eq!(sel, names);
        assert!(err.join("\n").contains("DEGENERATE MAP"));

        write_json(
            &dir.path().join("c.json"),
            &json!({"files": ["hosts/x.nix"], "dirs": [], "absent": []}),
        );
        let (sel, err) = select(dir.path(), &names, &["hosts/x.nix".into()], None, None).unwrap();
        assert_eq!(sel, vec!["c"]);
        assert!(!err.join("\n").contains("DEGENERATE"));
    }

    #[test]
    fn perturb_lock_flips_f_and_e_and_adds_seven() {
        let doc = json!({
            "nodes": {
                "a": { "locked": { "rev": "f123", "lastModified": 100, "revCount": 5, "narHash": "sha256-abc" } },
                "b": { "locked": { "rev": "a123", "lastModified": 200, "narHash": "sha256-def" } }
            },
            "root": "root",
            "version": 7
        });
        let p = perturb_lock(&doc);
        assert_eq!(p["nodes"]["a"]["locked"]["rev"], "e123");
        assert_eq!(p["nodes"]["a"]["locked"]["lastModified"], 107);
        assert_eq!(p["nodes"]["a"]["locked"]["revCount"], 12);
        assert_eq!(p["nodes"]["b"]["locked"]["rev"], "f123");
        assert_eq!(p["nodes"]["b"]["locked"]["lastModified"], 207);
    }
}
