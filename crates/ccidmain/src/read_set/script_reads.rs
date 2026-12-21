//! `ccid script-reads`: what a script test read of the repository, from an `strace -f -y` log.
//!
//! Port of `scripttrace/reads.py` preserving byte-for-byte CLI, JSON, and guard parity.

use super::{posix_join, posix_normpath, unescape};
use crate::Result;
use clap::Subcommand;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Subcommands of `ccid script-reads`.
#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// Record every repository path the test touched, listed directories, and whether it probed `.git`.
    Trace {
        /// Path to the strace log file.
        log: PathBuf,
        /// Repository root path as recorded in the strace log.
        repo: String,
        /// Output JSON file path.
        out: PathBuf,
    },
    /// Exit 1 when the test probed an undeclared path or listed an undeclared directory.
    Guard {
        /// Path to the strace log file.
        log: PathBuf,
        /// Repository root path as recorded in the strace log.
        repo: String,
        /// Declared inputs JSON file (`{"files": [...], "dirs": [...]}`).
        declared: PathBuf,
    },
}

const AT_CALLS: &[&str] = &[
    "openat",
    "openat2",
    "newfstatat",
    "fstatat64",
    "faccessat",
    "faccessat2",
    "statx",
    "readlinkat",
    "mkdirat",
    "mknodat",
    "unlinkat",
    "fchmodat",
    "fchmodat2",
    "fchownat",
    "utimensat",
    "futimesat",
    "execveat",
    "name_to_handle_at",
    "renameat",
    "renameat2",
    "linkat",
];

const PLAIN_CALLS: &[&str] = &[
    "open",
    "creat",
    "stat",
    "lstat",
    "stat64",
    "lstat64",
    "access",
    "execve",
    "chdir",
    "readlink",
    "mkdir",
    "rmdir",
    "unlink",
    "rename",
    "link",
    "symlink",
    "truncate",
    "chmod",
    "chown",
    "lchown",
    "statfs",
    "getxattr",
    "lgetxattr",
    "listxattr",
    "llistxattr",
    "utime",
    "utimes",
    "mknod",
];

const FORKS: &[&str] = &["clone", "clone3", "fork", "vfork"];

fn line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d+)\s+(.*)$").unwrap())
}

fn resumed_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^<\.\.\. (\w+) resumed>(.*)$").unwrap())
}

fn call_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\w+)\((.*)$").unwrap())
}

fn string_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""((?:[^"\\]|\\.)*)""#).unwrap())
}

fn fd_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*(AT_FDCWD|-?\d+)<((?:[^>\\]|\\.)*)>").unwrap())
}

fn unescape_utf8(s: &str) -> String {
    String::from_utf8_lossy(&unescape(s)).into_owned()
}

struct SyscallEvent {
    pid: String,
    name: String,
    args: String,
    result: String,
}

fn events(path: &Path) -> Result<Vec<SyscallEvent>> {
    let raw = fs::read(path)?;
    let text = String::from_utf8_lossy(&raw);
    let mut pending: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();

    let line_regex = line_re();
    let resumed_regex = resumed_re();
    let call_regex = call_re();

    for raw_line in text.lines() {
        let Some(m) = line_regex.captures(raw_line) else {
            continue;
        };
        let pid = m[1].to_owned();
        let rest_str = &m[2];
        if let Some(prefix) = rest_str.strip_suffix("<unfinished ...>") {
            pending.insert(pid, prefix.to_owned());
            continue;
        }
        let rest = if let Some(r) = resumed_regex.captures(rest_str) {
            let head = pending
                .remove(&pid)
                .unwrap_or_else(|| format!("{}(", &r[1]));
            format!("{head}{}", &r[2])
        } else {
            rest_str.to_owned()
        };
        if rest.starts_with("+++") || rest.starts_with("---") {
            continue;
        }
        let Some(call) = call_regex.captures(&rest) else {
            continue;
        };
        let name = call[1].to_owned();
        let tail = &call[2];
        let Some((args_raw, result_raw)) = tail.rsplit_once(" = ") else {
            continue;
        };
        let args = args_raw.strip_suffix(')').unwrap_or(args_raw).to_owned();
        let result = result_raw.trim().to_owned();
        out.push(SyscallEvent {
            pid,
            name,
            args,
            result,
        });
    }
    Ok(out)
}

fn leading_digits(s: &str) -> Option<&str> {
    let count = s.bytes().take_while(u8::is_ascii_digit).count();
    (count > 0).then(|| &s[..count])
}

fn is_missing_result(result: &str) -> bool {
    let Some(rest) = result.strip_prefix("-1 ") else {
        return false;
    };
    for code in ["ENOENT", "ENOTDIR"] {
        if let Some(after) = rest.strip_prefix(code) {
            let boundary = after
                .bytes()
                .next()
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'));
            if boundary {
                return true;
            }
        }
    }
    false
}

fn is_url_scheme_part(part: &str) -> bool {
    let Some(scheme) = part.strip_suffix(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

fn under_repo(path: &str, repo: &str) -> bool {
    if repo == "/" {
        path.starts_with('/')
    } else {
        path == repo || path.starts_with(&format!("{repo}/"))
    }
}

fn relpath_under<'a>(path: &'a str, repo: &str) -> &'a str {
    if path == repo {
        "."
    } else if repo == "/" {
        path.trim_start_matches('/')
    } else {
        &path[repo.len() + 1..]
    }
}

/// Output of `ccid script-reads trace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceReport {
    pub touched: BTreeMap<String, String>,
    pub listed: Vec<String>,
    pub git: bool,
}

/// Declared inputs JSON for `ccid script-reads guard`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Declared {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub dirs: Vec<String>,
}

/// Analyse an strace log relative to `repo`.
pub fn analyse(log: &Path, repo: &str) -> Result<TraceReport> {
    let repo = posix_normpath(repo);
    let parsed = events(log)?;

    let mut parent: HashMap<String, String> = HashMap::new();
    for event in &parsed {
        if FORKS.contains(&event.name.as_str()) {
            if let Some(child) = leading_digits(&event.result) {
                parent.insert(child.to_owned(), event.pid.clone());
            }
        }
    }

    let mut cwd: HashMap<String, String> = HashMap::new();
    let mut touched: BTreeMap<String, String> = BTreeMap::new();
    let mut listed: BTreeSet<String> = BTreeSet::new();
    let mut created: BTreeSet<String> = BTreeSet::new();
    let mut git = false;

    let current = |pid: &str, cwd: &mut HashMap<String, String>| -> String {
        if let Some(dir) = cwd.get(pid) {
            return dir.clone();
        }
        let inherited = parent
            .get(pid)
            .and_then(|p| cwd.get(p))
            .cloned()
            .unwrap_or_else(|| repo.clone());
        cwd.insert(pid.to_owned(), inherited.clone());
        inherited
    };

    let fd_regex = fd_re();
    let string_regex = string_re();

    for event in &parsed {
        let ok = !event.result.starts_with("-1");
        let missing = is_missing_result(&event.result);
        let name = event.name.as_str();

        if FORKS.contains(&name) {
            if ok {
                if let Some(child) = leading_digits(&event.result) {
                    let inherited = current(&event.pid, &mut cwd);
                    cwd.entry(child.to_owned()).or_insert(inherited);
                }
            }
            continue;
        }
        if name == "getdents64" || name == "getdents" {
            if ok {
                if let Some(fd) = fd_regex.captures(&event.args) {
                    let p = posix_normpath(&unescape_utf8(&fd[2]));
                    if under_repo(&p, &repo) {
                        listed.insert(relpath_under(&p, &repo).to_owned());
                    }
                }
            }
            continue;
        }
        if name == "fchdir" {
            if ok {
                if let Some(fd) = fd_regex.captures(&event.args) {
                    cwd.insert(event.pid.clone(), posix_normpath(&unescape_utf8(&fd[2])));
                }
            }
            continue;
        }

        let Some(first_str) = string_regex.captures(&event.args).map(|c| c[1].to_owned()) else {
            continue;
        };

        let full: Option<String> = if AT_CALLS.contains(&name) {
            let fd = fd_regex.captures(&event.args);
            let base = if let Some(ref fd_caps) = fd {
                let decoded = unescape_utf8(&fd_caps[2]);
                if &fd_caps[1] == "AT_FDCWD" {
                    cwd.insert(event.pid.clone(), posix_normpath(&decoded));
                }
                decoded
            } else {
                current(&event.pid, &mut cwd)
            };
            let target = unescape_utf8(&first_str);
            if matches!(name, "renameat" | "renameat2" | "linkat" | "unlinkat") {
                None
            } else {
                Some(posix_join(&base, &target))
            }
        } else if PLAIN_CALLS.contains(&name) {
            let target = unescape_utf8(&first_str);
            let full_path = if target.starts_with('/') {
                target
            } else {
                let base = current(&event.pid, &mut cwd);
                posix_join(&base, &target)
            };
            if matches!(
                name,
                "rename" | "link" | "symlink" | "rmdir" | "unlink" | "creat"
            ) {
                None
            } else {
                Some(full_path)
            }
        } else {
            continue;
        };

        if name == "chdir" && ok {
            if let Some(ref full_path) = full {
                cwd.insert(event.pid.clone(), posix_normpath(full_path));
            }
        }
        if matches!(name, "mkdir" | "mkdirat") && ok {
            if let Some(ref full_path) = full {
                created.insert(posix_normpath(full_path));
            }
            continue;
        }
        let Some(full_path) = full else {
            continue;
        };
        if ok || missing {
            let p = posix_normpath(&full_path);
            if !under_repo(&p, &repo) {
                continue;
            }
            let rel = relpath_under(&p, &repo);
            if rel == "." {
                continue;
            }
            if rel.split('/').any(is_url_scheme_part) {
                continue;
            }
            if rel == ".git" || rel.starts_with(".git/") {
                git = true;
                continue;
            }
            if ok {
                touched.insert(rel.to_owned(), "ok".to_owned());
            } else {
                touched
                    .entry(rel.to_owned())
                    .or_insert_with(|| "missing".to_owned());
            }
        }
    }

    let made: BTreeSet<String> = created
        .iter()
        .filter(|c| under_repo(c, &repo) && c.as_str() != repo.as_str())
        .map(|c| relpath_under(c, &repo).to_owned())
        .collect();

    let is_own = |rel: &str| -> bool {
        made.iter()
            .any(|m| rel == m || rel.starts_with(&format!("{m}/")))
    };

    touched.retain(|rel, _| !is_own(rel));
    let listed: Vec<String> = listed.into_iter().filter(|rel| !is_own(rel)).collect();

    Ok(TraceReport {
        touched,
        listed,
        git,
    })
}

/// Evaluate the guard rule against `report` and `declared`, returning stderr lines (empty if pass).
pub fn guard_problems(report: &TraceReport, declared: &Declared) -> Vec<String> {
    let files: BTreeSet<&str> = declared.files.iter().map(String::as_str).collect();
    let dirs: BTreeSet<&str> = declared.dirs.iter().map(String::as_str).collect();

    let covered = |rel: &str| -> bool {
        files.contains(rel)
            || dirs
                .iter()
                .any(|d| rel == *d || rel.starts_with(&format!("{d}/")))
    };

    let mut problems = Vec::new();
    for (rel, state) in &report.touched {
        if state == "missing" && !covered(rel) {
            problems.push(format!(
                "script test guard: the test probed {rel}, which is not among its inputs"
            ));
        }
    }
    for rel in &report.listed {
        if !dirs.contains(rel.as_str()) && !dirs.iter().any(|d| rel.starts_with(&format!("{d}/"))) {
            problems.push(format!(
                "script test guard: the test listed the directory {rel}, which is not among its inputs as a whole"
            ));
        }
    }
    if !problems.is_empty() {
        problems.push(
            "script test guard: refresh its inputs with tools/script-tests-trace.sh <name> (checks/script-tests.json)"
                .to_owned(),
        );
    }
    problems
}

/// Execute a `ccid script-reads` subcommand.
pub fn run(action: &Action) -> Result<u8> {
    match action {
        Action::Trace { log, repo, out } => {
            let report = analyse(log, repo)?;
            fs::write(out, serde_json::to_string_pretty(&report)?)?;
            Ok(0)
        }
        Action::Guard {
            log,
            repo,
            declared,
        } => {
            let report = analyse(log, repo)?;
            let declared: Declared = serde_json::from_slice(&fs::read(declared)?)?;
            let problems = guard_problems(&report, &declared);
            for line in &problems {
                eprintln!("{line}");
            }
            Ok(if problems.is_empty() { 0 } else { 1 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const REPO: &str = "/build/repo";

    fn sample_log() -> String {
        format!(
            r#"10 openat(AT_FDCWD<{REPO}>, "a/one.sh", O_RDONLY) = 3<{REPO}/a/one.sh>
10 newfstatat(AT_FDCWD<{REPO}>, "a/missing", 0x7ffc, 0) = -1 ENOENT (No such file or directory)
10 openat(AT_FDCWD<{REPO}>, "/nix/store/x-glibc/lib/libc.so.6", O_RDONLY) = 3</nix/store/x-glibc/lib/libc.so.6>
10 chdir("b") = 0
10 access("rel-in-b", R_OK) = -1 ENOENT (No such file or directory)
10 clone(child_stack=NULL, flags=CLONE_CHILD_SETTID|SIGCHLD <unfinished ...>
11 stat("child-sees-b", 0x7ffc) = -1 ENOENT (No such file or directory)
10 <... clone resumed>) = 11
11 openat(5<{REPO}/c>, "via-dirfd", O_RDONLY) = 4<{REPO}/c/via-dirfd>
11 getdents64(4<{REPO}/d>, 0x5f9d /* 3 entries */, 32768) = 72
10 mkdir("{REPO}/.tmp-own", 0700) = 0
10 openat(AT_FDCWD<{REPO}/b>, "{REPO}/.tmp-own/x", O_RDONLY) = -1 ENOENT (No such file or directory)
10 getdents64(6<{REPO}/.tmp-own>, 0x5f9d /* 2 entries */, 32768) = 48
10 newfstatat(AT_FDCWD<{REPO}/b>, "file:/build/tmp.abc/upstream", 0x7ffc, 0) = -1 ENOENT (No such file or directory)
10 newfstatat(AT_FDCWD<{REPO}>, ".git", 0x7ffc, 0) = -1 ENOENT (No such file or directory)
10 openat(AT_FDCWD<{REPO}/b>, "{REPO}/r/Role-x:leaderelection.yaml", O_RDONLY) = 3<{REPO}/r/Role-x:leaderelection.yaml>
10 execve("{REPO}/a/two.sh", ["{REPO}/a/two.sh", "not/a/path"], 0x7ffc /* 3 vars */) = 0
10 +++ exited with 0 +++
"#
        )
    }

    fn write_sample_log(dir: &Path) -> PathBuf {
        let log = dir.join("strace.log");
        fs::write(&log, sample_log()).unwrap();
        log
    }

    #[test]
    fn trace_extracts_touched_listed_and_git() {
        let dir = tempdir().unwrap();
        let log = write_sample_log(dir.path());
        let report = analyse(&log, REPO).unwrap();
        let expected_touched = BTreeMap::from([
            ("a/missing".to_owned(), "missing".to_owned()),
            ("a/one.sh".to_owned(), "ok".to_owned()),
            ("a/two.sh".to_owned(), "ok".to_owned()),
            ("b".to_owned(), "ok".to_owned()),
            ("b/child-sees-b".to_owned(), "missing".to_owned()),
            ("b/rel-in-b".to_owned(), "missing".to_owned()),
            ("c/via-dirfd".to_owned(), "ok".to_owned()),
            ("r/Role-x:leaderelection.yaml".to_owned(), "ok".to_owned()),
        ]);
        assert_eq!(report.touched, expected_touched);
        assert_eq!(report.listed, vec!["d"]);
        assert!(report.git);
    }

    #[test]
    fn guard_accepts_the_declared_set() {
        let dir = tempdir().unwrap();
        let log = write_sample_log(dir.path());
        let report = analyse(&log, REPO).unwrap();
        let declared = Declared {
            files: vec![
                "a/missing".into(),
                "b/child-sees-b".into(),
                "b/rel-in-b".into(),
            ],
            dirs: vec!["d".into()],
        };
        assert!(guard_problems(&report, &declared).is_empty());
    }

    #[test]
    fn guard_refuses_an_undeclared_probe() {
        let dir = tempdir().unwrap();
        let log = write_sample_log(dir.path());
        let report = analyse(&log, REPO).unwrap();
        let declared = Declared {
            files: vec!["a/missing".into(), "b/child-sees-b".into()],
            dirs: vec!["d".into()],
        };
        let problems = guard_problems(&report, &declared);
        assert!(!problems.is_empty());
        assert!(problems.join("\n").contains("probed b/rel-in-b"));
    }

    #[test]
    fn guard_refuses_an_undeclared_listing() {
        let dir = tempdir().unwrap();
        let log = write_sample_log(dir.path());
        let report = analyse(&log, REPO).unwrap();
        let declared = Declared {
            files: vec![
                "a/missing".into(),
                "b/child-sees-b".into(),
                "b/rel-in-b".into(),
                "d/x".into(),
            ],
            dirs: vec![],
        };
        let problems = guard_problems(&report, &declared);
        assert!(!problems.is_empty());
        assert!(problems.join("\n").contains("listed the directory d"));
    }

    #[test]
    fn declared_parent_directory_covers() {
        let dir = tempdir().unwrap();
        let log = write_sample_log(dir.path());
        let report = analyse(&log, REPO).unwrap();
        let declared = Declared {
            files: vec![],
            dirs: vec!["a".into(), "b".into(), "d".into()],
        };
        assert!(guard_problems(&report, &declared).is_empty());
    }

    #[test]
    fn child_absolute_execve_before_clone_resumes_keeps_parent_cwd() {
        let dir = tempdir().unwrap();
        let log = dir.path().join("strace.log");
        let content = r#"10 chdir("sub") = 0
10 clone(child_stack=NULL, flags=CLONE_CHILD_SETTID|SIGCHLD <unfinished ...>
11 execve("/bin/true", ["/bin/true"], 0x7ffc) = 0
10 <... clone resumed>) = 11
11 access("inside-sub", R_OK) = -1 ENOENT (No such file or directory)
10 +++ exited with 0 +++
11 +++ exited with 0 +++
"#;
        fs::write(&log, content).unwrap();
        let report = analyse(&log, REPO).unwrap();
        assert_eq!(
            report.touched.get("sub/inside-sub").map(String::as_str),
            Some("missing")
        );
        assert!(!report.touched.contains_key("inside-sub"));
    }
}
