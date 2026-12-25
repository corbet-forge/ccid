//! `ccid job-run`: what a rendered Forgejo workflow step does, kept in the binary.
//!
//! The rendered workflow is a short shim that resolves a ccid (centrally pointed at by the runner or manifest) and runs
//! `ccid job-run`. Everything that used to be shell inside every repository's workflow lives here, so a fix to it is one
//! ccid release, not one push per repository:
//!
//! 1. optionally claim a stable source directory (`CCID_SOURCE_ROOT`, slots per repository and job, claimed by a lock
//!    directory that holds the pid and start time of this process; this process supervises the job command and
//!    exits with its status, so the pid lives as long as the job),
//! 2. fetch the exact commit (once through the runner's own routing, which may send it to a local copy; if that does not have it,
//!    once from the forge itself), Git LFS
//!    content through a credential helper, sibling repositories read-only,
//! 3. check that the generated adapters match this binary (`render --check`),
//! 4. run the declared command of the job.
//!
//! The module does not know the forge's name or any operator address: the caller passes the server URL and the token
//! comes from the environment.

use crate::{failure, jobs, Result};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

/// Everything the workflow knows about the job; the shim passes these from the workflow context.
#[derive(Debug, Clone)]
pub struct Options {
    pub job: String,
    /// `owner/name`.
    pub repository: String,
    /// Full commit id to check out.
    pub sha: String,
    /// The forge's base URL, e.g. `https://forge.example/`.
    pub server_url: String,
    /// The owner of the repository (for unqualified sibling names).
    pub owner: String,
    /// Run the job against this existing source export instead of fetching the commit. The land
    /// gate is the second producer of CI's job and must use the same entry point (P5).
    pub local: Option<PathBuf>,
}

/// Timing knobs; tests shorten them.
#[derive(Debug, Clone)]
pub struct Pace {
    /// The git program (tests substitute a fake).
    pub git: std::ffi::OsString,
    /// A shared Git LFS object store (`CCID_LFS_STORAGE`, named by the runner): every slot and repository of that runner then fetches an object once.
    pub lfs_storage: Option<PathBuf>,
    pub slot_poll: Duration,
    pub slot_timeout: Duration,
    /// The wait before round N+1 of a fetch is N times this (a commit a push created seconds ago may not be visible yet).
    pub fetch_wait: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            git: "git".into(),
            lfs_storage: std::env::var_os("CCID_LFS_STORAGE")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            slot_poll: Duration::from_secs(5),
            slot_timeout: Duration::from_secs(
                std::env::var("CI_TIMEOUT")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(2700),
            ),
            fetch_wait: Duration::from_secs(5),
        }
    }
}

/// Start time of a process: field 22 of `/proc/<pid>/stat` where there is a /proc, else what `ps -o lstart=` prints
/// (macOS has no /proc). It is the pid's identity across reuse.
fn start_time(pid: u32) -> Option<String> {
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        // The command name may hold spaces and parentheses: fields start after the last ')'.
        let rest = &stat[stat.rfind(')')? + 1..];
        // After ')' the first field is the state (field 3), so field 22 is index 19.
        return rest.split_whitespace().nth(19).map(str::to_owned);
    }
    if Path::new("/proc/self/stat").exists() {
        return None; // there is a /proc and this pid is not in it
    }
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.split_whitespace().collect::<Vec<_>>().join("_");
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// When this boot began, in seconds since the epoch (`btime` of /proc/stat, else `sysctl kern.boottime`).
fn boot_seconds() -> Option<u64> {
    if let Ok(stat) = fs::read_to_string("/proc/stat") {
        if let Some(line) = stat.lines().find_map(|line| line.strip_prefix("btime ")) {
            return line.trim().parse().ok();
        }
    }
    let output = Command::new("sysctl")
        .args(["-n", "kern.boottime"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    // `{ sec = 1763500000, usec = 123456 } Wed Nov 19 ...`
    let after = &text[text.find("sec =")? + 5..];
    after
        .trim_start()
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// The identity of this boot: Linux's boot id, else the boot time (macOS).
fn boot_identity() -> Option<String> {
    if let Ok(id) = fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        let id = id.trim();
        if !id.is_empty() {
            return Some(id.to_owned());
        }
    }
    boot_seconds().map(|seconds| format!("boot-{seconds}"))
}

/// Whether a process with this pid exists (`kill(pid, 0)`: EPERM still means it exists).
#[cfg(unix)]
fn pid_exists(pid: u32) -> bool {
    use rustix::io::Errno;
    let Some(pid) = rustix::process::Pid::from_raw(pid as i32) else {
        return false;
    };
    !matches!(rustix::process::test_kill_process(pid), Err(Errno::SRCH))
}

#[cfg(not(unix))]
fn pid_exists(pid: u32) -> bool {
    start_time(pid).is_some()
}

/// What the liveness of a slot owner is judged against; tests replace it.
struct Host {
    boot: Option<String>,
    boot_seconds: Option<u64>,
    start_time: fn(u32) -> Option<String>,
    pid_exists: fn(u32) -> bool,
}

impl Host {
    fn real() -> Host {
        Host {
            boot: boot_identity(),
            boot_seconds: boot_seconds(),
            start_time,
            pid_exists,
        }
    }
}

/// `v2 <pid> <start time or -> <boot identity or ->`: the owner of a slot lock.
fn owner_line(pid: u32, host: &Host) -> String {
    let start = (host.start_time)(pid).unwrap_or_else(|| "-".into());
    let boot = host.boot.clone().unwrap_or_else(|| "-".into());
    format!("v2 {pid} {start} {boot}")
}

/// Whether the owner recorded in `held` is gone. An empty line is a claim in progress, not a dead one. A lock from another
/// boot is dead, so is a pid that does not exist, and a pid whose start time differs (the pid was reused). A line without a
/// boot identity (the old `<pid> <start time>` format) with no start time cannot name a process: it is dead when the pid
/// is absent or when the lock was made before this boot (`lock_mtime`, seconds since the epoch).
fn owner_gone(held: &str, lock_mtime: Option<u64>, host: &Host) -> bool {
    let mut parts = held.split_whitespace().peekable();
    let versioned = parts.peek() == Some(&"v2");
    if versioned {
        parts.next();
    }
    let Some(owner) = parts.next().and_then(|text| text.parse::<u32>().ok()) else {
        return false;
    };
    let started = parts.next().filter(|text| *text != "-").map(str::to_owned);
    let recorded_boot = if versioned {
        parts.next().filter(|text| *text != "-").map(str::to_owned)
    } else {
        None
    };
    if let (Some(recorded), Some(current)) = (&recorded_boot, &host.boot) {
        if recorded != current {
            return true;
        }
    }
    if !(host.pid_exists)(owner) {
        return true;
    }
    match (&started, (host.start_time)(owner)) {
        (Some(then), now) => now.as_ref() != Some(then),
        (None, _) => match (recorded_boot, lock_mtime, host.boot_seconds) {
            // An old line cannot tell the boot: a lock older than this boot is dead.
            (None, Some(made), Some(boot)) => made + 2 < boot,
            _ => false,
        },
    }
}

/// The lock files git leaves behind when it is killed mid-operation (a cancelled run, a job timeout). A lock is stale when no process holds it: git keeps
/// the lock file it created open until it commits or rolls back, so a lock that no process has open belongs to a git that is gone. Left alone, the next
/// fetch into the reused directory fails on ".git/shallow.lock exists" until it gives up, and the slot stays broken for every later run.
const STALE_GIT_LOCKS: [&str; 6] = [
    "shallow.lock",
    "index.lock",
    "HEAD.lock",
    "config.lock",
    "packed-refs.lock",
    "FETCH_HEAD.lock",
];

/// Whether a process other than `me` has `path` open: `Some(true)` it is held, `Some(false)` nobody has it, `None` this host cannot tell. Linux reads
/// /proc/<pid>/fd (a process of another user is skipped: it cannot be a git of this slot); elsewhere `lsof` answers (macOS), and without either the
/// answer is unknown.
fn open_in_another_process(path: &Path, me: u32) -> Option<bool> {
    let want = fs::canonicalize(path).ok()?;
    if Path::new("/proc/self/fd").is_dir() {
        for entry in fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == me {
                continue;
            }
            let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            if fds
                .flatten()
                .any(|fd| fs::read_link(fd.path()).is_ok_and(|target| target == want))
            {
                return Some(true);
            }
        }
        return Some(false);
    }
    let out = Command::new("lsof")
        .arg("-t")
        .arg("--")
        .arg(&want)
        .output()
        .ok()?;
    let pids = String::from_utf8_lossy(&out.stdout);
    Some(
        pids.lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .any(|pid| pid != me),
    )
}

/// Remove git's stale lock files from a slot this process now owns (see `STALE_GIT_LOCKS`); each removal is said on stderr. A lock that a running
/// process holds, or whose holder cannot be told, stays: the fetch's own rounds wait for the process, and the line says why the lock is still there.
fn clear_stale_git_locks(dir: &Path, me: u32) {
    for name in STALE_GIT_LOCKS {
        let lock = dir.join(".git").join(name);
        if !lock.exists() {
            continue;
        }
        match open_in_another_process(&lock, me) {
            Some(false) => {
                if fs::remove_file(&lock).is_ok() {
                    eprintln!(
                        "ccid: removed a stale {} left by an earlier run in this slot",
                        lock.display()
                    );
                }
            }
            Some(true) => eprintln!(
                "ccid: {} is held by a running process; left in place",
                lock.display()
            ),
            None => eprintln!(
                "ccid: cannot tell whether a process holds {}; left in place",
                lock.display()
            ),
        }
    }
}

/// Claim one of `slots` source directories below `base`; returns the claimed `slot-N` directory.
pub fn claim_slot(base: &Path, slots: usize, pid: u32, pace: &Pace) -> Result<PathBuf> {
    fs::create_dir_all(base)?;
    let deadline = Instant::now() + pace.slot_timeout;
    let host = Host::real();
    loop {
        for n in 1..=slots {
            let lock = base.join(format!("slot-{n}.lock"));
            loop {
                match fs::create_dir(&lock) {
                    Ok(()) => {
                        fs::write(lock.join("owner"), owner_line(pid, &host))?;
                        let dir = base.join(format!("slot-{n}"));
                        fs::create_dir_all(&dir)?;
                        clear_stale_git_locks(&dir, pid);
                        return Ok(dir);
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        let held = fs::read_to_string(lock.join("owner")).unwrap_or_default();
                        let made = fs::metadata(&lock)
                            .and_then(|meta| meta.modified())
                            .ok()
                            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|elapsed| elapsed.as_secs());
                        let gone = owner_gone(&held, made, &host);
                        if !gone {
                            break;
                        }
                        // The owner crashed or was killed: one process wins the rename and reclaims, the others retry.
                        let dead = base.join(format!("slot-{n}.dead.{pid}"));
                        if fs::rename(&lock, &dead).is_ok() {
                            let _ = fs::remove_dir_all(&dead);
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(failure(format!(
                "no free source slot under {}",
                base.display()
            )));
        }
        sleep(pace.slot_poll);
    }
}

/// A push run whose commit is no longer the tip of its branch is superseded: the newer push has its own run of this workflow, and that run checks everything the older one would
/// (one checkout of the whole tree). On the default branch a new push does not cancel the runs before it (cancel-in-progress is off there on purpose), so with many pushes every
/// one queued and waited its turn serially (careervector main, 2026-11-24: 31 waiting runs, the revert's checks 3 h behind them). Such a run now ends successfully at once, before the
/// checkout, saying so. Only `push` events of a branch (`refs/heads/...`) are looked at; an unreadable answer never skips a run; `CCID_SUPERSEDE=0` turns it off.
pub fn superseded_by(event: &str, git_ref: &str, sha: &str, tip: Option<&str>) -> Option<String> {
    if event != "push" || !git_ref.starts_with("refs/heads/") {
        return None;
    }
    let tip = tip
        .map(str::trim)
        .filter(|t| t.len() >= 40 && t.bytes().all(|b| b.is_ascii_hexdigit()))?;
    (tip != sha).then(|| tip.to_string())
}

/// The workflow file of this run (`GITHUB_WORKFLOW_REF` = `owner/repo/.forgejo/workflows/ci.yml@refs/heads/main`), the key a run list names a workflow by.
fn workflow_file(workflow_ref: &str) -> Option<String> {
    let path = workflow_ref.split('@').next()?;
    let name = path.rsplit('/').next()?;
    (name.ends_with(".yml") || name.ends_with(".yaml")).then(|| name.to_string())
}

/// Does the run list of the branch tip (`GET /repos/{r}/actions/runs?head_sha=<tip>`) hold a run of this workflow? A workflow with a `paths:` filter may have no run for the tip at
/// all (a docs-only push does not trigger it): then the older run is the only one that checks its commit and must not be skipped. Anything unreadable answers false.
fn runs_include_workflow(json: &str, file: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|doc| {
            doc.get("workflow_runs")?.as_array().map(|runs| {
                runs.iter().any(|run| {
                    run.get("workflow_id").and_then(|v| v.as_str()) == Some(file)
                        || run
                            .get("path")
                            .and_then(|v| v.as_str())
                            .is_some_and(|p| p.split('@').next() == Some(file))
                })
            })
        })
        .unwrap_or(false)
}

/// One authenticated GET against the forge API (the job token the runner already holds). `None` when the forge cannot be asked.
fn forge_api_get(options: &Options, path: &str, token: &str) -> Option<String> {
    let url = format!(
        "{}/api/v1/repos/{}/{path}",
        options.server_url.trim_end_matches('/'),
        options.repository
    );
    Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--fail",
            "--max-time",
            "30",
            "-H",
            &format!("Authorization: token {token}"),
            &url,
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn tip_has_workflow_run(options: &Options, tip: &str, file: &str, token: &str) -> bool {
    forge_api_get(
        options,
        &format!("actions/runs?head_sha={tip}&limit=50"),
        token,
    )
    .map(|json| runs_include_workflow(&json, file))
    .unwrap_or(false)
}

/// The commit id of a branch from the forge API's `GET branches/{name}` answer. Anything unreadable answers `None`.
fn branch_tip_from_json(json: &str) -> Option<String> {
    let doc = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let id = doc.get("commit")?.get("id")?.as_str()?;
    (id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_string())
}

/// Is `sha` an ancestor of the tip? The forge's compare `tip...sha` lists the commits of `sha` the tip lacks: none means `sha` is contained in the tip. Unreadable or absent: false.
fn compare_says_contained(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|doc| doc.get("total_commits")?.as_u64())
        == Some(0)
}

/// The current tip of the branch, asked of the forge API itself. A git mirror or copy of the repository may lag the forge (nixnet runs 64 and 65, 2026-11-24: the copy
/// showed the previous push as the tip, so the newest commit was skipped as "superseded" and never verified), so git is never consulted for this decision.
fn remote_tip(options: &Options, git_ref: &str, token: &str) -> Option<String> {
    let branch = git_ref.strip_prefix("refs/heads/")?;
    let encoded: String = branch
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    forge_api_get(options, &format!("branches/{encoded}"), token)
        .and_then(|json| branch_tip_from_json(&json))
}

fn tip_contains(options: &Options, tip: &str, sha: &str, token: &str) -> bool {
    forge_api_get(options, &format!("compare/{tip}...{sha}"), token)
        .is_some_and(|json| compare_says_contained(&json))
}

fn git(pace: &Pace, dir: &Path) -> Command {
    let mut command = Command::new(&pace.git);
    command.current_dir(dir);
    command
}

fn run_ok(command: &mut Command, what: &str) -> Result<()> {
    let status = command
        .status()
        .map_err(|error| failure(format!("{what}: {error}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(failure(format!("{what} failed ({status})")))
    }
}

/// Fetch `want` (a commit id or a ref) into `dir`: once through the runner's own routing and, if that fails, once from the forge itself.
///
/// A runner may send a fetch of the forge's repositories to a local copy (its system git configuration rewrites the URL). That copy is
/// a push mirror and lags a push by seconds, while the job a push starts is picked up within a fraction of a second, so the commit
/// the event names is often not in the copy yet ("upload-pack: not our ref"). The forge is authoritative and has every commit a push
/// event names: when the nearer copy cannot serve the fetch the system and counted git configuration that route it are switched off
/// and the same fetch goes to the forge. There is no waiting and no repetition: a copy that is behind costs one failed local fetch,
/// never a pause, and a failure of the forge itself is a failure of the job.
pub fn fetch(dir: &Path, want: &str, token: &str, pace: &Pace) -> Result<()> {
    fetch_depth(dir, want, token, pace, "1")
}

/// Deepen the checkout until `before` is an ancestor of the commit, so `before..HEAD` resolves, asking for more history in
/// growing steps (a push is a handful of commits) and for everything when a step does not reach it.
pub fn fetch_push_range(
    dir: &Path,
    want: &str,
    before: &str,
    token: &str,
    pace: &Pace,
) -> Result<()> {
    let reached = |dir: &Path| {
        git(pace, dir)
            .args(["merge-base", "--is-ancestor", before, want])
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    };
    for depth in ["50", "500", "5000"] {
        fetch_depth(dir, want, token, pace, depth)?;
        if reached(dir) {
            return Ok(());
        }
    }
    // The previous tip is not an ancestor (a force push) or far away: the whole history, as `history = "full"`.
    fetch_depth(dir, want, token, pace, "2147483647")
}

/// The line `ccid capabilities` prints when a `--local` run stages siblings only through the credential helpers git has configured
/// (no secret on a command line, no helper of ccid's own): a caller that hands a `--local` run a read credential (runner-suite)
/// gives it to a ccid that prints this line and to no other.
pub const LOCAL_SIBLING_CREDENTIAL_CAPABILITY: &str = "local-sibling-credential-helper";

/// The `-c` arguments that authenticate one fetch. A job token goes in as a request header (the runner's way). An EMPTY token (a
/// `--local` run, see [`local_read_credential`]) adds nothing: no secret in the command line or in the `GIT_CONFIG_PARAMETERS` that git
/// hands to its own child processes, and no helper of ccid's own: git asks the credential helpers that are configured for the host
/// (the workstation's, or the file-backed one a runner-suite sandbox installs, each of which checks protocol, host and operation).
fn fetch_auth_args(token: &str) -> Vec<String> {
    if token.is_empty() {
        return Vec::new();
    }
    vec![
        "-c".into(),
        format!("http.extraHeader=Authorization: token {token}"),
    ]
}

/// `fetch` with a chosen depth: `1` for the checkout, `2147483647` (git's "everything", it also converts a shallow copy
/// into a complete one) for a check that declares `history = true`. Same routing: the near copy once, then the forge once.
pub fn fetch_depth(dir: &Path, want: &str, token: &str, pace: &Pace, depth: &str) -> Result<()> {
    let auth = fetch_auth_args(token);
    let attempt = |forge_itself: bool| {
        let mut command = git(pace, dir);
        command.args(&auth);
        command.args(["fetch", "--quiet", "--depth", depth, "origin", want]);
        if token.is_empty() {
            // A `--local` fetch never prompts: the credential comes from the configured helper or it fails.
            command.env("GIT_TERMINAL_PROMPT", "0");
        }
        if forge_itself {
            command
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_CONFIG_COUNT", "0");
        }
        command
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    };
    // A commit a push created seconds ago may not be visible to the fetch yet ("upload-pack: not our ref": the nightly Renovate branches were red for exactly that on 2026-11-19 to
    // 11-23, 12 pull requests, each run started 4-6 s after its push, nothing ever reran them). Each round asks the near copy, then the forge itself; the wait before the next round
    // grows (5, 10, 15, 20, 25 s: a wait, not a limit), so a commit that appears within about 75 s is fetched and only a commit that is really gone fails the job.
    for round in 0..FETCH_ROUNDS {
        if round > 0 {
            std::thread::sleep(pace.fetch_wait * round as u32);
        }
        if attempt(false) {
            return Ok(());
        }
        if round == 0 {
            eprintln!("local copy lacks {want}, fetching from the forge");
        }
        if attempt(true) {
            return Ok(());
        }
    }
    Err(failure(format!("cannot fetch {want}")))
}

/// Rounds of `fetch_depth` (near copy, then the forge): see there.
const FETCH_ROUNDS: u64 = 6;

/// Check out the exact commit in `dir` (initialising it), with Git LFS content when the repository tracks files with LFS.
pub fn checkout(dir: &Path, options: &Options, token: &str, pace: &Pace) -> Result<()> {
    checkout_tree(dir, options, token, pace)?;
    checkout_submodules(dir, token, None, pace)
}

/// [`checkout`] without the submodules: the tree, LFS content and the clean. `run` reads the job's plan from it before any submodule is cloned.
pub fn checkout_tree(dir: &Path, options: &Options, token: &str, pace: &Pace) -> Result<()> {
    run_ok(git(pace, dir).args(["init", "--quiet", "."]), "git init")?;
    // A fresh directory has no origin yet: the removal is allowed to fail, and its "No such remote" message is noise.
    let _ = git(pace, dir)
        .args(["remote", "remove", "origin"])
        .stderr(Stdio::null())
        .status();
    let url = format!(
        "{}/{}.git",
        options.server_url.trim_end_matches('/'),
        options.repository
    );
    run_ok(
        git(pace, dir).args(["remote", "add", "origin", &url]),
        "git remote add",
    )?;
    fetch(dir, &options.sha, token, pace)?;
    run_ok(
        git(pace, dir).env("GIT_LFS_SKIP_SMUDGE", "1").args([
            "checkout",
            "--quiet",
            "--force",
            "--detach",
            "FETCH_HEAD",
        ]),
        "git checkout",
    )?;
    let attributes = git(pace, dir)
        .args(["show", "FETCH_HEAD:.gitattributes"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    if attributes.contains("filter=lfs") {
        // The LFS endpoint wants HTTP Basic, and its batch answer carries a credential for the object downloads: a credential helper
        // supplies Basic exactly once (a fixed extra header would be sent twice and the forge answers 400).
        run_ok(
            git(pace, dir).args(["lfs", "install", "--local", "--skip-smudge"]),
            "git lfs install",
        )?;
        if let Some(storage) = &pace.lfs_storage {
            // Objects are content-addressed, so one store serves all slots and repositories; an object already in it is not downloaded again.
            fs::create_dir_all(storage)?;
            run_ok(
                git(pace, dir).args(["config", "lfs.storage"]).arg(storage),
                "git config lfs.storage",
            )?;
        }
        // With a shared store several accounts write to it: the objects and their directories are group-writable (umask 002; the store's setgid
        // directory keeps the group). No shell glue beyond the umask.
        let mut pull = if pace.lfs_storage.is_some() {
            let mut command = Command::new("sh");
            command
                .current_dir(dir)
                .args(["-c", "umask 002; exec \"$0\" \"$@\""])
                .arg(&pace.git);
            command
        } else {
            git(pace, dir)
        };
        run_ok(
            pull.env("CCID_LFS_TOKEN", token).args([
                "-c",
                "credential.helper=!f() { echo username=x-access-token; echo \"password=$CCID_LFS_TOKEN\"; }; f",
                "lfs",
                "pull",
                "origin",
            ]),
            "git lfs pull",
        )?;
    }
    run_ok(
        git(pace, dir).args(["clean", "--quiet", "-ffdx"]),
        "git clean",
    )?;
    Ok(())
}

/// The commit's submodules, shallow, with the job token for the forge's own URLs and the job's prepared fetch keys
/// (`GIT_SSH_COMMAND`) for ssh URLs; after the tree's checkout and clean (which would remove them). A job declares
/// `submodules = false` when its checks never read them (the plan is read from the checked-out tree first, so the
/// declaration is known before any submodule is cloned).
pub fn checkout_submodules(
    dir: &Path,
    token: &str,
    fetch_ssh_command: Option<&str>,
    pace: &Pace,
) -> Result<()> {
    if !dir.join(".gitmodules").is_file() {
        return Ok(());
    }
    let header = format!("http.extraHeader=Authorization: token {token}");
    // The runner's near-copy rewrite (a file URL) is for the checkout itself; submodules come from the forge.
    let submodule = || {
        let mut command = git(pace, dir);
        command
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_COUNT", "0");
        command
    };
    // A reused slot keeps a submodule's old address in its configuration; `.gitmodules` names the current one.
    run_ok(
        submodule().args(["submodule", "sync", "--quiet"]),
        "git submodule sync",
    )?;
    let mut update = submodule();
    if let Some(ssh) = fetch_ssh_command {
        update.env("GIT_SSH_COMMAND", ssh);
    }
    update.args([
        "-c",
        &header,
        "submodule",
        "update",
        "--init",
        "--depth",
        "1",
        "--quiet",
    ]);
    run_ok(&mut update, "git submodule update")?;
    // One level at a time, not `--recursive`: a nested address is read from its parent's `.gitmodules`, so the parent
    // has to stand on its new commit before the level below is synchronized.
    let listed = submodule()
        .args([
            "submodule",
            "foreach",
            "--quiet",
            "printf '%s\\0' \"$sm_path\"",
        ])
        .output()
        .map_err(|error| failure(format!("git submodule foreach: {error}")))?;
    if !listed.status.success() {
        return Err(failure(format!(
            "git submodule foreach failed ({})",
            listed.status
        )));
    }
    for path in String::from_utf8_lossy(&listed.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
    {
        checkout_submodules(&dir.join(path), token, fetch_ssh_command, pace)?;
    }
    Ok(())
}

/// Stage sibling repositories read-only as `<checkout>.siblings/<name>`; returns `(dir, "name=sha,...")`.
pub fn stage_siblings(
    checkout_dir: &Path,
    siblings: &BTreeMap<String, String>,
    options: &Options,
    token: &str,
    pace: &Pace,
) -> Result<(PathBuf, String)> {
    let mut name = checkout_dir.as_os_str().to_owned();
    name.push(".siblings");
    let root = PathBuf::from(name);
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    fs::create_dir_all(&root)?;
    let mut revisions = Vec::new();
    for (repository, want) in siblings {
        let (qualified, short) = match repository.split_once('/') {
            Some((_, short)) => (repository.clone(), short.to_owned()),
            None => (
                format!("{}/{repository}", options.owner),
                repository.clone(),
            ),
        };
        let dir = root.join(&short);
        fs::create_dir_all(&dir)?;
        run_ok(
            git(pace, &dir).args(["init", "--quiet"]),
            "git init (sibling)",
        )?;
        let url = format!(
            "{}/{qualified}.git",
            options.server_url.trim_end_matches('/')
        );
        run_ok(
            git(pace, &dir).args(["remote", "add", "origin", &url]),
            "git remote add (sibling)",
        )?;
        let reference = if want == "main" {
            "HEAD"
        } else {
            want.as_str()
        };
        fetch(&dir, reference, token, pace)?;
        run_ok(
            git(pace, &dir).args(["checkout", "--quiet", "--force", "--detach", "FETCH_HEAD"]),
            "git checkout (sibling)",
        )?;
        let have = String::from_utf8_lossy(
            &git(pace, &dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .map_err(|error| failure(format!("git rev-parse: {error}")))?
                .stdout,
        )
        .trim()
        .to_owned();
        if want != "main" && &have != want {
            return Err(failure(format!(
                "sibling {qualified} is {have}, not the pinned {want}"
            )));
        }
        eprintln!("sibling {qualified} at {have}");
        revisions.push(format!("{short}={have}"));
    }
    Ok((root, revisions.join(",")))
}

/// The history a check with `history` reads: the commits of the push where every such check says `"push"` and the event
/// names the previous tip, else the whole history. A job that runs the diff gate (`diff`) also gets what its base needs:
/// the replaced tip of a forced push (the forge may not hand it out any more: the gate then refuses by its name), or,
/// where the event names no previous tip, the default branch as `origin/HEAD`.
pub fn fetch_history(
    dir: &Path,
    sha: &str,
    event: Option<&serde_json::Value>,
    push_only: bool,
    diff: bool,
    token: &str,
    pace: &Pace,
) -> Result<()> {
    const EVERYTHING: &str = "2147483647";
    let before = event.and_then(|event| parse_push_before(event, sha));
    match before.as_deref().filter(|_| push_only) {
        Some(before) => fetch_push_range(dir, sha, before, token, pace)?,
        None => fetch_depth(dir, sha, token, pace, EVERYTHING)?,
    }
    if !diff {
        return Ok(());
    }
    let Some(before) = before else {
        let default = "+HEAD:refs/remotes/origin/HEAD";
        return fetch_depth(dir, default, token, pace, EVERYTHING);
    };
    let reached = git(pace, dir)
        .args(["merge-base", "--is-ancestor", &before, sha])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !reached {
        if let Err(error) = fetch_depth(dir, &before, token, pace, EVERYTHING) {
            eprintln!("the previous tip {before} is not to be had: {error}");
        }
    }
    Ok(())
}

/// What `CCID_PUSH_BEFORE` holds: the previous tip, or all zeros for a new branch where the diff gate reads it.
fn named_before(event: &serde_json::Value, sha: &str, diff: bool) -> Option<String> {
    parse_push_before(event, sha).or_else(|| {
        let new = event.get("after")?.as_str()? == sha
            && event.get("before")?.as_str()? == "0".repeat(40);
        (diff && new).then(|| "0".repeat(40))
    })
}

/// The event payload `GITHUB_EVENT_PATH` names, when it can be read.
fn event_payload() -> Option<serde_json::Value> {
    let path = std::env::var_os("GITHUB_EVENT_PATH")?;
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The previous tip of the push an event names: its `before`, when `after` is this commit and `before` is a real commit.
fn parse_push_before(event: &serde_json::Value, sha: &str) -> Option<String> {
    if event.get("after")?.as_str()? != sha {
        return None;
    }
    let before = event.get("before")?.as_str()?;
    let real = before.len() == 40
        && before.bytes().all(|b| b.is_ascii_hexdigit())
        && before.bytes().any(|b| b != b'0');
    real.then(|| before.to_owned())
}

/// The environment variables a job's command runs with, besides the process environment.
fn command_environment(
    plan: &jobs::Plan,
    options: &Options,
    exe: &Path,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (key, value) in &plan.environment {
        env.insert(key.clone(), value.clone());
    }
    env.insert("CI_COMMIT_SHA".into(), options.sha.clone());
    // The retained store (ccid retained): content-addressed, repository-independent, under the runner's persistent cache.
    if let Some(root) = std::env::var_os("CI_RETAINED_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("CI_CACHE_ROOT")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("retained"))
        })
        .filter(|root| root.is_absolute())
    {
        env.insert("CI_RETAINED_ROOT".into(), root.display().to_string());
    }
    if plan.history {
        let before =
            event_payload().and_then(|event| named_before(&event, &options.sha, plan.history_diff));
        if let Some(before) = before {
            env.insert("CCID_PUSH_BEFORE".into(), before);
        }
    }
    // A `--local` run of a tree without an origin has no repository URL; nothing is invented for it.
    if !options.server_url.is_empty() {
        env.insert(
            "CI_REPOSITORY_URL".into(),
            format!(
                "{}/{}",
                options.server_url.trim_end_matches('/'),
                options.repository
            ),
        );
    }
    let release = crate::release::command_arguments(&plan.command, &plan.job).is_some();
    if !jobs::is_self_checks_command(&plan.command) {
        env.insert("CCID_BIN".into(), exe.display().to_string());
        if !release {
            env.insert("CHECKS".into(), plan.checks.join(","));
        }
        if let Some(product) = crate::release::job_product(&plan.job).filter(|_| release) {
            env.insert(crate::release::flow::PRODUCT_ENV.into(), product);
        }
    }
    env
}

/// The profile variables (debug levels, colour) an older rendered workflow exports and the shared table replaces; a job that declares one itself keeps it.
fn stripped_profile_variables(declared: &BTreeMap<String, String>) -> Vec<&'static str> {
    [
        "CARGO_PROFILE_DEV_DEBUG",
        "CARGO_PROFILE_TEST_DEBUG",
        "CARGO_PROFILE_RELEASE_DEBUG",
        // The shared profile table carries the colour setting as well (a workstation shell and CI must key the same).
        "CARGO_TERM_COLOR",
    ]
    .into_iter()
    .filter(|key| !declared.contains_key(*key))
    .collect()
}

/// Where fetch key files live: `RUNNER_TEMP` when the runner names it, else
/// the platform temp directory.
fn fetch_key_temp_base() -> PathBuf {
    std::env::var_os("RUNNER_TEMP")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// One path argument of `GIT_SSH_COMMAND`, quoted for the shell Git may run
/// it through.
fn shell_quote_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| failure(format!("cannot create {}: {error}", path.display())))?;
    file.write_all(bytes)
        .map_err(|error| failure(format!("cannot write {}: {error}", path.display())))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Fetch key and fetch token secrets are inputs to job-run, never part of the job command's
/// environment (the decoded key file remains readable by the job).
fn remove_fetch_key_variables(command: &mut Command, extra: &BTreeMap<String, String>) {
    const PREFIXES: [&str; 2] = ["CCID_FETCH_KEY_", "CCID_FETCH_TOKEN_"];
    let secret = |name: &str| PREFIXES.iter().any(|prefix| name.starts_with(prefix));
    let mut keys: Vec<std::ffi::OsString> = Vec::new();
    for (key, _) in std::env::vars_os() {
        if secret(&key.to_string_lossy()) {
            keys.push(key);
        }
    }
    for key in extra.keys() {
        if secret(key) {
            keys.push(key.into());
        }
    }
    for (key, _) in command.get_envs() {
        if secret(&key.to_string_lossy()) {
            keys.push(key.to_os_string());
        }
    }
    for key in keys {
        command.env_remove(key);
    }
}

/// The READ tokens a job declares, as `(CARGO_REGISTRIES_<NAME>_TOKEN, value)`: `fetch_tokens` take the secret the shim maps into
/// `CCID_FETCH_TOKEN_<NAME>`, `fetch_job_tokens` the job token itself (`CCID_FORGE_TOKEN`). A missing or empty value fails naming
/// the variable, never a value.
fn fetch_token_values(
    plan: &jobs::Plan,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(String, String)>> {
    let mut tokens = Vec::new();
    for registry in &plan.fetch_tokens {
        let variable = format!("CCID_FETCH_TOKEN_{}", jobs::fetch_token_suffix(registry));
        let value = lookup(&variable)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                failure(format!(
                    "Job {} declares fetch token {registry}, but {variable} is missing or empty (the Actions secret {})",
                    plan.job,
                    jobs::fetch_token_variable(registry)
                ))
            })?;
        tokens.push((jobs::fetch_token_variable(registry), value));
    }
    for registry in &plan.fetch_job_tokens {
        let value = lookup("CCID_FORGE_TOKEN")
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                failure(format!(
                    "Job {} reads the registry {registry} with the job token, but CCID_FORGE_TOKEN is missing or empty",
                    plan.job
                ))
            })?;
        tokens.push((jobs::fetch_token_variable(registry), value));
    }
    Ok(tokens)
}

/// The git configuration of the dependency fetch alone: each `fetch_rewrites` pair as `url.<to>.insteadOf = <from>`, appended after
/// the entries the environment already carries, and the git command line for cargo (cargo's own git client does not read them).
fn rewrite_environment(
    plan: &jobs::Plan,
    environment: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    if plan.fetch_rewrites.is_empty() {
        return Vec::new();
    }
    let base: usize = environment
        .get("GIT_CONFIG_COUNT")
        .cloned()
        .or_else(|| std::env::var("GIT_CONFIG_COUNT").ok())
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    let mut out = vec![
        (
            "GIT_CONFIG_COUNT".to_owned(),
            (base + plan.fetch_rewrites.len()).to_string(),
        ),
        ("CARGO_NET_GIT_FETCH_WITH_CLI".to_owned(), "true".to_owned()),
    ];
    for (index, (from, to)) in plan.fetch_rewrites.iter().enumerate() {
        out.push((
            format!("GIT_CONFIG_KEY_{}", base + index),
            format!("url.{to}.insteadOf"),
        ));
        out.push((format!("GIT_CONFIG_VALUE_{}", base + index), from.clone()));
    }
    out
}

/// A repository's cargo configuration that would run a program where the token is: a credential provider or process, an alias
/// of one, or an `include` of further configuration the check cannot read. `cargo fetch` reads `.cargo/config.toml` from the checkout, so a declared token is never given to a fetch while
/// the checkout names one.
fn refuse_credential_programs(root: &Path) -> Result<()> {
    fn walk(value: &toml::Value, path: &str, found: &mut Vec<String>) {
        if let toml::Value::Table(table) = value {
            for (key, inner) in table {
                let here = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                // `cargo:token` is cargo's own built-in provider (it reads the token from the environment): no program runs.
                let builtin = matches!(
                    key.as_str(),
                    "credential-provider" | "global-credential-providers"
                ) && match inner {
                    toml::Value::Array(items) => items
                        .iter()
                        .all(|item| item.as_str() == Some("cargo:token")),
                    toml::Value::String(item) => item == "cargo:token",
                    _ => false,
                };
                if !builtin
                    && matches!(
                        key.as_str(),
                        "credential-provider"
                            | "credential-process"
                            | "global-credential-providers"
                            | "credential-alias"
                            // `include` loads further configuration files, which this check cannot read: a provider there would bypass it.
                            | "include"
                    )
                {
                    found.push(here.clone());
                }
                walk(inner, &here, found);
            }
        }
    }
    for name in [".cargo/config.toml", ".cargo/config"] {
        let path = root.join(name);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let parsed: toml::Value = text
            .parse()
            .map_err(|error| failure(format!("{name} does not parse: {error}")))?;
        let mut found = Vec::new();
        walk(&parsed, "", &mut found);
        if !found.is_empty() {
            return Err(failure(format!(
                "{name} names {}: a program that would run where the declared fetch token is; the fetch is not started",
                found.join(", ")
            )));
        }
    }
    Ok(())
}

/// Seconds the dependency fetch before a job may take, unless `CCID_FETCH_TIMEOUT` names another number. Its own, short
/// limit: a fetch that hangs must not spend the time of the checks.
const FETCH_TIMEOUT: u64 = 600;

/// How a dependency fetch ended.
enum Fetched {
    Done,
    Failed(std::process::ExitStatus),
    /// Ended by its time limit; `locked` when cargo's last word was that it waited for a file lock.
    TimedOut {
        seconds: u64,
        locked: bool,
    },
}

/// Run `command` (`cargo fetch --locked`) to its end or to the fetch time limit, its error output passed on as it comes.
fn bounded_fetch(command: &mut Command) -> Result<Fetched> {
    use std::io::{BufRead, Write};
    let seconds = std::env::var("CCID_FETCH_TIMEOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(FETCH_TIMEOUT);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut child = command
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| failure(format!("cannot start the dependency fetch: {error}")))?;
    let locked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = child.stderr.take().map(|output| {
        let locked = locked.clone();
        std::thread::spawn(move || {
            let mut lines = std::io::BufReader::new(output);
            let mut line = Vec::new();
            while matches!(lines.read_until(b'\n', &mut line), Ok(length) if length > 0) {
                locked.store(
                    String::from_utf8_lossy(&line).contains("waiting for file lock"),
                    std::sync::atomic::Ordering::SeqCst,
                );
                let _ = io::stderr().write_all(&line);
                line.clear();
            }
        })
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            // Not joined: a program cargo started may still hold the pipe.
            return Ok(Fetched::TimedOut {
                seconds,
                locked: locked.load(std::sync::atomic::Ordering::SeqCst),
            });
        }
        sleep(Duration::from_millis(20));
    };
    // What cargo said last is still on its way; a program it left behind may hold the pipe, so the wait is bounded.
    let drained = Instant::now() + ccidl::tee::READER_GRACE;
    while reader.as_ref().is_some_and(|reader| !reader.is_finished()) && Instant::now() < drained {
        sleep(Duration::from_millis(20));
    }
    Ok(if status.success() {
        Fetched::Done
    } else {
        Fetched::Failed(status)
    })
}

/// What to say of a fetch that its time limit ended: no check ran, so it is no failed check.
fn fetch_time_limit(seconds: u64, locked: bool) -> String {
    let waiting = if locked {
        "waiting for a lock that another build holds"
    } else {
        "waiting for the network or for cargo"
    };
    format!(
        "time limit, {waiting}: the dependency fetch did not end in {seconds} s; no check was run"
    )
}

/// `cargo fetch --locked` for the checkout, in its check shell where it has one.
fn locked_fetch() -> Result<Command> {
    let argv: Vec<std::ffi::OsString> = ["cargo", "fetch", "--locked"]
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(match crate::check_shell::command(Path::new("."), &argv)? {
        Some(command) => command,
        None => {
            let mut command = Command::new("cargo");
            command.args(["fetch", "--locked"]);
            command
        }
    })
}

/// Fetch first, with the token: `command` (`cargo fetch --locked`) runs once with each `CARGO_REGISTRIES_<NAME>_TOKEN` in its
/// environment and nowhere else; the secrets the shim handed to job-run are removed from it. The job that follows runs
/// offline and without the token.
fn run_token_fetch(
    mut command: Command,
    extra: &BTreeMap<String, String>,
    tokens: &[(String, String)],
) -> Result<()> {
    command.envs(extra).envs(tokens.iter().cloned());
    remove_fetch_key_variables(&mut command, extra);
    match bounded_fetch(&mut command)? {
        Fetched::Done => Ok(()),
        Fetched::Failed(status) => Err(failure(format!(
            "the dependency fetch with the declared registry token failed ({status}); the job does not run"
        ))),
        Fetched::TimedOut { seconds, locked } => Err(failure(fetch_time_limit(seconds, locked))),
    }
}

/// `CCID_SANDBOX=<program>`: what runs the checkout's code (not ccid's own git and checkout steps) runs as
/// `<program> <command...>`, e.g. the csandbox wrapper that hides this account's credentials from build and test code.
/// Unset: the command as it is.
fn sandboxed(command: Command) -> Command {
    match std::env::var_os("CCID_SANDBOX").filter(|value| !value.is_empty()) {
        Some(wrapper) => {
            let mut wrapped = Command::new(wrapper);
            wrapped.arg(command.get_program()).args(command.get_args());
            wrapped
        }
        None => command,
    }
}

/// Fetch a cargo workspace's locked dependencies before its checks, so that the wait for the network, or for the lock on a
/// cargo home that several jobs share, has its own limit. A fetch that fails for another reason is left to the checks to
/// report: they may build another lock than the committed one (a float).
fn fetch_before_checks(extra: &BTreeMap<String, String>) -> Result<()> {
    // Cargo runs programs the checkout names (`rustc-wrapper`, a toolchain of its own): in the sandbox, as the checks do.
    let mut command = sandboxed(locked_fetch()?);
    // The homes the checks use.
    let mut environment: crate::Environment = std::env::vars_os().collect();
    ccidb::cache::apply_canonical_rust_homes(&mut environment);
    for name in ["CARGO_HOME", "RUSTUP_HOME"] {
        if let Some(value) = environment.get(std::ffi::OsStr::new(name)) {
            command.env(name, value);
        }
    }
    command.envs(extra);
    remove_fetch_key_variables(&mut command, extra);
    match bounded_fetch(&mut command) {
        Ok(Fetched::Done) => Ok(()),
        Ok(Fetched::TimedOut { seconds, locked }) => {
            Err(failure(fetch_time_limit(seconds, locked)))
        }
        Ok(Fetched::Failed(status)) => {
            eprintln!("ccid job-run: the dependency fetch before the checks failed ({status}); the checks fetch for themselves");
            Ok(())
        }
        Err(error) => {
            eprintln!("ccid job-run: {error}; the checks fetch for themselves");
            Ok(())
        }
    }
}

/// Decode each declared `CCID_FETCH_KEY_<NAME>` secret into a 0600 file in a
/// new 0700 directory under `temp_base`, write the manifest's `known_hosts`
/// beside it, and return the `GIT_SSH_COMMAND` that uses only those keys and
/// that file. Never print key material: errors name only the secret.
fn prepare_fetch_keys(
    plan: &jobs::Plan,
    temp_base: &Path,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>> {
    if plan.fetch_keys.is_empty() {
        return Ok(None);
    }
    prepare_keys(
        &format!("Job {}", plan.job),
        &plan.fetch_keys,
        &plan.known_hosts,
        temp_base,
        lookup,
    )
    .map(Some)
}

/// The body of [`prepare_fetch_keys`] for any caller that names its keys and host keys itself (`label` opens the
/// error messages: "Job verify", "step-run").
fn prepare_keys(
    label: &str,
    fetch_keys: &[String],
    known_hosts_lines: &[String],
    temp_base: &Path,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<String> {
    use base64::Engine;
    use std::os::unix::fs::PermissionsExt;
    if known_hosts_lines.is_empty() {
        return Err(failure(format!(
            "{label} declares fetch_keys but the manifest has no known_hosts"
        )));
    }
    fs::create_dir_all(temp_base).map_err(|error| {
        failure(format!(
            "cannot create fetch key directory {}: {error}",
            temp_base.display()
        ))
    })?;
    let dir = tempfile::Builder::new()
        .prefix("ccid-fetch-keys-")
        .tempdir_in(temp_base)
        .map_err(|error| failure(format!("cannot create fetch key directory: {error}")))?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    let known_hosts = dir.path().join("known_hosts");
    let mut text = String::new();
    for line in known_hosts_lines {
        text.push_str(line);
        text.push('\n');
    }
    write_private_file(&known_hosts, text.as_bytes())?;
    let mut keys = Vec::new();
    for name in fetch_keys {
        let variable = format!("CCID_FETCH_KEY_{name}");
        let encoded = lookup(&variable)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                failure(format!(
                    "{label} declares fetch key secret {name}, but {variable} is missing or empty"
                ))
            })?;
        let compact: String = encoded
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|_| {
                failure(format!(
                    "Fetch key secret {name} is not valid base64 ({variable})"
                ))
            })?;
        let path = dir.path().join(format!("{name}.key"));
        write_private_file(&path, &decoded)?;
        keys.push(path);
    }
    let mut command = format!(
        "ssh -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={}",
        shell_quote_path(&known_hosts)
    );
    for key in &keys {
        command.push_str(&format!(" -i {}", shell_quote_path(key)));
    }
    let _ = dir.keep();
    Ok(command)
}

/// `ccid step-run`: run ONE command of a pipeline step with the read-only fetch keys prepared, as `job-run` prepares them for
/// a job, but with no checkout and no manifest: the command is exec'd with `GIT_SSH_COMMAND` set to use only those keys and
/// the given host keys (never accepted on first use), and with every `CCID_FETCH_KEY_*` variable removed from its environment,
/// so the key files are all the command can reach. The command is the process afterwards (exec), so it receives the
/// runner's signals itself.
pub fn step_run(
    fetch_keys: &[String],
    known_hosts: &[String],
    command: &[String],
) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    let Some((program, arguments)) = command.split_first() else {
        return Err(failure("step-run needs a command after --"));
    };
    if fetch_keys.is_empty() {
        return Err(failure("step-run needs at least one --fetch-key"));
    }
    for name in fetch_keys {
        jobs::validate_fetch_key_name(name)?;
    }
    jobs::validate_known_hosts(known_hosts)?;
    if std::env::var_os("GIT_SSH_COMMAND").is_some_and(|value| !value.is_empty()) {
        return Err(failure(
            "GIT_SSH_COMMAND is already set; refusing to override it for step-run",
        ));
    }
    let ssh = prepare_keys(
        "step-run",
        fetch_keys,
        known_hosts,
        &fetch_key_temp_base(),
        &|name| std::env::var(name).ok(),
    )?;
    let mut run = Command::new(program);
    run.args(arguments).env("GIT_SSH_COMMAND", ssh);
    remove_fetch_key_variables(&mut run, &BTreeMap::new());
    let error = run.exec();
    Err(failure(format!("cannot start {program}: {error}")))
}

/// The one [`crate::runtime::prepare`] call both entry points share: `job-run` for a job, `runtime-run` for one
/// command. `environment` is the caller's environment with the caller's own variables for the job already applied;
/// `repository_url` is the one the caller derived (the staged checkout's origin, an environment variable, nothing
/// invented). Fleet aliases become git `insteadOf` rules; without fleet data the runtime refuses rather than
/// fetching first-party dependencies through a legacy URL.
fn prepare_runtime(
    runtime: &crate::runtime::Runtime,
    environment: &crate::Environment,
    repository_url: &str,
    exe: &Path,
    git: &std::ffi::OsStr,
) -> Result<crate::runtime::Setup> {
    let (fleet, _) = crate::fleet::load(environment).map_err(|error| {
        failure(format!(
            "[runtime] needs the release channel's fleet data (CCID_FLEET_FILE names a channel copy, or the channel the runner shims): {error}"
        ))
    })?;
    crate::runtime::prepare(
        runtime,
        environment,
        repository_url,
        exe,
        git,
        &fleet.insteadof_pairs(),
    )
}

/// `ccid runtime-run -- <argv...>`: run one command with the repository's `[runtime]` provisioned
/// exactly as `job-run` provisions it for a job, so a command run outside a job (a release's build
/// command) sees the same tools, state and locks a declared check sees. Without `[runtime]` the
/// command runs unchanged. The locks are held until the command exits and the exit is the command's
/// (a death by signal is `128 + signal`). [`run_runtime_command`] is the testable core.
pub fn runtime_run(repo: &Path, command: &[String]) -> Result<ExitCode> {
    run_runtime_command(
        repo,
        command,
        &std::env::vars_os().collect(),
        &std::env::current_exe()?,
        &Pace::default().git,
    )
}

/// The body of [`runtime_run`] with its environment, executable and git named (tests). It is also what a
/// `runtime-run` child of a test runs, so a fake-provisioning test takes the same path end to end.
fn run_runtime_command(
    repo: &Path,
    command: &[String],
    environment: &crate::Environment,
    exe: &Path,
    git: &std::ffi::OsStr,
) -> Result<ExitCode> {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    let Some((program, arguments)) = command.split_first() else {
        return Err(failure("runtime-run needs a command after --"));
    };
    let root = repo.canonicalize()?;
    let manifest = crate::load_manifest(&root, Path::new(".ci/ccid.toml"))?.0;
    let Some(runtime) = manifest.runtime.as_ref() else {
        // Nothing declared: the command runs unchanged, in this environment, with stdin closed as
        // under a runtime, so wrapping a command or not changes nothing but its tools.
        let status = Command::new(program)
            .args(arguments)
            .current_dir(&root)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::null())
            .status()
            .map_err(|error| failure(format!("cannot start {program}: {error}")))?;
        return Ok(ExitCode::from(exit_byte(match status.code() {
            Some(code) => code,
            None => status.signal().map_or(1, |signal| 128 + signal),
        })));
    };
    // Fleet data comes from the same sources `job-run` uses and, as there, is provisioned into the
    // environment before the runtime is prepared: the runner's channel copy (`CCID_CHANNEL_FILE`,
    // `CIDR_CHANNEL_FILE` standing for it), else the shim's last fetched channel; what is named
    // already wins, and a missing copy is reported by the runtime's own refusal below.
    let mut provisioned = environment.clone();
    // A runtime provisioned by an earlier step brings the fleet data it was provisioned with.
    if crate::value(&provisioned, crate::fleet::FLEET_FILE_ENV).is_none() {
        if let Some(dir) = crate::value(&provisioned, crate::runtime::PROVISIONED_ENV)
            .filter(|dir| !dir.is_empty())
        {
            let copy = Path::new(&dir).join("fleet.json");
            if copy.is_file() {
                crate::set(
                    &mut provisioned,
                    crate::fleet::FLEET_FILE_ENV,
                    copy.as_os_str(),
                );
            }
        }
    }
    if crate::value(&provisioned, "CCID_CHANNEL_FILE").is_none() {
        if let Some(copy) = crate::value(&provisioned, "CIDR_CHANNEL_FILE") {
            crate::set(&mut provisioned, "CCID_CHANNEL_FILE", copy);
        }
    }
    if let Some(path) = crate::fleet::provide_for_job("runtime-run", &provisioned, &BTreeMap::new())
    {
        crate::set(&mut provisioned, crate::fleet::FLEET_FILE_ENV, path);
    }
    let repository_url = crate::value(&provisioned, "CI_REPOSITORY_URL")
        .filter(|url| !url.is_empty())
        .map_or_else(|| origin_url(&root, git), Ok)?;
    let runtime = crate::runtime::Runtime {
        config: runtime.clone(),
        toolchain: manifest.toolchain.clone(),
    };
    let prepared = match prepare_runtime(&runtime, &provisioned, &repository_url, exe, git)? {
        crate::runtime::Setup::Ready(prepared) => prepared,
        crate::runtime::Setup::Refused(message) => {
            eprintln!("ccid runtime-run: [runtime] setup refused with exit code 1: {message}");
            return Ok(ExitCode::from(1));
        }
    };
    let mut child_env = provisioned.clone();
    for (name, value) in &prepared.environment {
        child_env.insert(name.into(), value.into());
    }
    let status = Command::new(program)
        .args(arguments)
        .current_dir(&root)
        .env_clear()
        .envs(&child_env)
        .stdin(Stdio::null())
        .status()
        .map_err(|error| failure(format!("cannot start {program}: {error}")))?;
    Ok(ExitCode::from(exit_byte(match status.code() {
        Some(code) => code,
        None => status.signal().map_or(1, |signal| 128 + signal),
    })))
}

/// `ccid runtime-provision --repo <checkout> --into <dir> [--toolchain FILE]`: the step before a host that has no nix daemon runs
/// `runtime-run` with `CCID_RUNTIME_PROVISIONED=<dir>`. It builds the repository's `[runtime]` tools with
/// garbage-collector roots in `<dir>`, records them, copies the fleet data the runtime will need to
/// `<dir>/fleet.json`, and installs a declared `[toolchain]` into this environment's Rust homes. With
/// `--toolchain FILE` it also provides the exact tools FILE names (a release record's
/// `.toolchain.provision`, or a bare provision object) and records them in `<dir>/toolchain.json`.
/// Fleet data and the repository URL come from the same sources `runtime-run` uses.
pub fn runtime_provision(repo: &Path, into: &Path, toolchain: Option<&Path>) -> Result<ExitCode> {
    provision_runtime(
        repo,
        into,
        toolchain,
        &std::env::vars_os().collect(),
        &Pace::default().git,
    )
}

/// The `--toolchain` file, read: one entry per tool (name -> source string). A release record
/// uses its `.toolchain.provision`; a bare provision object is used as it stands. Refusals name
/// the tool or the file, never a bare serde error.
fn read_toolchain_file(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = fs::read_to_string(path).map_err(|error| {
        failure(format!(
            "[toolchain provision] cannot read {}: {error}",
            path.display()
        ))
    })?;
    let document: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        failure(format!(
            "[toolchain provision] {} is not JSON: {error}",
            path.display()
        ))
    })?;
    crate::runtime::toolchain_provision(&document)
}

fn provision_runtime(
    repo: &Path,
    into: &Path,
    toolchain_file: Option<&Path>,
    environment: &crate::Environment,
    git: &std::ffi::OsStr,
) -> Result<ExitCode> {
    let root = repo.canonicalize()?;
    let manifest = crate::load_manifest(&root, Path::new(".ci/ccid.toml"))?.0;
    let Some(runtime) = manifest.runtime.as_ref() else {
        eprintln!(
            "ccid runtime-provision: the repository declares no [runtime]; nothing to provision"
        );
        return Ok(ExitCode::SUCCESS);
    };
    if crate::value(environment, crate::runtime::PROVISIONED_ENV).is_some_and(|dir| !dir.is_empty())
    {
        return Err(failure(format!(
            "runtime-provision builds a runtime; {} names one that is already provisioned: unset it",
            crate::runtime::PROVISIONED_ENV
        )));
    }
    let mut provisioned = environment.clone();
    if crate::value(&provisioned, "CCID_CHANNEL_FILE").is_none() {
        if let Some(copy) = crate::value(&provisioned, "CIDR_CHANNEL_FILE") {
            crate::set(&mut provisioned, "CCID_CHANNEL_FILE", copy);
        }
    }
    if let Some(path) =
        crate::fleet::provide_for_job("runtime-provision", &provisioned, &BTreeMap::new())
    {
        crate::set(&mut provisioned, crate::fleet::FLEET_FILE_ENV, path);
    }
    let fleet_file = crate::value(&provisioned, crate::fleet::FLEET_FILE_ENV)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            failure(format!(
                "runtime-provision needs the release channel's fleet data for the provisioned runtime ({} names a channel copy, or CCID_CHANNEL_FILE / CIDR_CHANNEL_FILE)",
                crate::fleet::FLEET_FILE_ENV
            ))
        })?;
    // The fleet data must be valid before it is handed on.
    crate::fleet::load(&provisioned).map_err(|error| {
        failure(format!(
            "runtime-provision: the fleet data is not usable: {error}"
        ))
    })?;
    let repository_url = crate::value(&provisioned, "CI_REPOSITORY_URL")
        .filter(|url| !url.is_empty())
        .map_or_else(|| origin_url(&root, git), Ok)?;
    fs::create_dir_all(into)?;
    let into = into.canonicalize()?;
    let runtime = crate::runtime::Runtime {
        config: runtime.clone(),
        toolchain: manifest.toolchain.clone(),
    };
    // Read and check the --toolchain file before anything is built or installed, so a bad
    // entry refuses by name without leaving a half-provisioned directory behind.
    let toolchain_entries = match toolchain_file {
        Some(file) => Some(read_toolchain_file(file)?),
        None => None,
    };
    if let Some(entries) = &toolchain_entries {
        for (tool, source) in entries {
            crate::runtime::parse_tool_source(tool, source)?;
        }
    }
    let record = crate::runtime::provision_with_toolchain(
        &runtime,
        &provisioned,
        &repository_url,
        &into,
        toolchain_entries.as_ref(),
    )?;
    let partial = into.join(".fleet.json.partial");
    fs::copy(&fleet_file, &partial)?;
    fs::rename(&partial, into.join("fleet.json"))?;
    if toolchain_entries.is_some() {
        eprintln!(
            "ccid runtime-provision: {} and {} written; a runtime with {}={} uses them without nix",
            record.display(),
            into.join("toolchain.json").display(),
            crate::runtime::PROVISIONED_ENV,
            into.display()
        );
    } else {
        eprintln!(
            "ccid runtime-provision: {} and {} written; a runtime with {}={} uses them without nix",
            record.display(),
            into.join("fleet.json").display(),
            crate::runtime::PROVISIONED_ENV,
            into.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The URL of the checkout's `origin` remote, verbatim: the text
/// [`crate::runtime::prepare`] keys the repository's state by, as `job-run` keys it by the URL it
/// names in `CI_REPOSITORY_URL`. Without an origin there is no URL and nothing is invented.
fn origin_url(repo: &Path, git: &std::ffi::OsStr) -> Result<String> {
    let output = Command::new(git)
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| failure(format!("cannot run git: {error}")))?;
    let url = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || url.is_empty() {
        return Err(failure(
            "[runtime] needs the repository's URL: the checkout has no origin remote and CI_REPOSITORY_URL is not set",
        ));
    }
    Ok(url)
}

/// Prepare the job's declared fetch keys once: refuse a pre-set `GIT_SSH_COMMAND`
/// and decode every secret before the submodule checkout and the job command reuse
/// the same files and command. `None` for a job without `fetch_keys`.
fn prepare_job_fetch_keys(plan: &jobs::Plan) -> Result<Option<String>> {
    if plan.fetch_keys.is_empty() {
        return Ok(None);
    }
    if plan
        .environment
        .get("GIT_SSH_COMMAND")
        .is_some_and(|value| !value.is_empty())
        || std::env::var_os("GIT_SSH_COMMAND").is_some_and(|value| !value.is_empty())
    {
        return Err(failure(
            "GIT_SSH_COMMAND is already set; refusing to override it for fetch_keys",
        ));
    }
    prepare_fetch_keys(plan, &fetch_key_temp_base(), &|name| {
        std::env::var(name).ok()
    })
}

/// Whether a `--local` run holds a read credential for staging siblings: what `git credential fill` answers for the forge host
/// without prompting (the helper the workstation already uses for it). `CCID_FORGE_TOKEN` is not read here: a `--local` run has no
/// helper of its own to hand it to git, and the sibling fetches ask only the helpers git has configured. Only the fact is returned:
/// the secret is dropped here and never copied into a command line (see [`fetch_auth_args`]).
#[cfg(unix)]
fn local_read_credential(server_url: &str, pace: &Pace) -> Result<()> {
    use std::io::Write;
    let (scheme, rest) = server_url
        .split_once("://")
        .unwrap_or(("https", server_url));
    let host = rest.split('/').next().unwrap_or(rest);
    let mut child = git(pace, Path::new("."))
        .args(["credential", "fill"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| failure(format!("git credential fill: {error}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = write!(stdin, "protocol={scheme}\nhost={host}\n\n");
    }
    let output = child
        .wait_with_output()
        .map_err(|error| failure(format!("git credential fill: {error}")))?;
    let answered = String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.strip_prefix("password=")
            .is_some_and(|p| !p.is_empty())
    });
    if answered {
        Ok(())
    } else {
        Err(failure("--local cannot stage sibling repositories: no read credential (let a git credential helper answer for the forge host)"))
    }
}

/// Run the whole job: claim, fetch, check the adapters, exec the declared command. Does not return on success of the exec.
#[cfg(unix)]
/// The reason a Renovate pull request run must stop before any work, from the pull request event and the commit's statuses; `None` for every other run (not a pull request, not a `renovate/` branch,
/// no failing `renovate/artifacts` status, or the forge cannot be asked: a guard that cannot look lets the job run).
fn renovate_artifacts_failure(options: &Options, token: &str) -> Option<String> {
    let path = std::env::var_os("GITHUB_EVENT_PATH")?;
    let event: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if !is_renovate_pull_request(&event) {
        return None;
    }
    let url = format!(
        "{}/api/v1/repos/{}/commits/{}/statuses?limit=50",
        options.server_url.trim_end_matches('/'),
        options.repository,
        options.sha
    );
    let output = Command::new("curl")
        .args([
            "-fsS",
            "-m",
            "20",
            "-H",
            &format!("Authorization: token {token}"),
            &url,
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let statuses: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    artifacts_failure_reason(&statuses)
}

fn is_renovate_pull_request(event: &serde_json::Value) -> bool {
    event
        .pointer("/pull_request/head/ref")
        .and_then(|value| value.as_str())
        .is_some_and(|branch| branch.starts_with("renovate/"))
}

/// The newest `renovate/artifacts` status (by id) of a statuses listing, as a reason when it is a failure.
fn artifacts_failure_reason(statuses: &serde_json::Value) -> Option<String> {
    let newest = statuses
        .as_array()?
        .iter()
        .filter(|status| {
            status.get("context").and_then(|c| c.as_str()) == Some("renovate/artifacts")
        })
        .max_by_key(|status| status.get("id").and_then(|i| i.as_u64()).unwrap_or(0))?;
    (newest.get("status").and_then(|s| s.as_str()) == Some("failure")).then(|| {
        "renovate/artifacts failed on this commit: Renovate could not regenerate the lock file (its comment on the pull request names the error), so the manifest and the lock disagree and this run would fail after a full checkout and build; not running it".to_owned()
    })
}

/// How the folded job's command ended.
#[derive(Debug, Clone, Copy)]
enum CommandEnd {
    /// The command exited normally with this code.
    Code(i32),
    /// The command was killed by this signal.
    Signal(i32),
}

/// The result of a job that ran its own command and then the folded `portable-paths` check: the command's own failure wins; in `enforce` mode a failing check fails a job that passed; `report`
/// never fails it. A death by signal now gives `128 + signal` (the shell convention) instead of the silent `1`
/// it gave before, and every non-zero code comes with the reason to print, so no non-zero exit is silent.
fn folded_exit(
    job: &str,
    command: CommandEnd,
    mode: &str,
    check_ok: bool,
) -> (i32, Option<String>) {
    match command {
        CommandEnd::Code(code) if code != 0 => (
            code,
            Some(format!(
                "ccid job-run: the command of job {job} exited with code {code}"
            )),
        ),
        CommandEnd::Signal(signal) => (
            128 + signal,
            Some(format!(
                "ccid job-run: the command of job {job} was killed by signal {signal}"
            )),
        ),
        CommandEnd::Code(_) if mode == "enforce" && !check_ok => (
            1,
            Some(
                "ccid job-run: the job's command passed; the portable-paths check failed in enforce mode"
                    .to_owned(),
            ),
        ),
        _ => (0, None),
    }
}

/// The exit status a code becomes: 0 stays 0, 1 to 255 stay as they are, and every other code (a negative NTSTATUS of
/// a crash on Windows, a signal number past 127) is a failure, 1, never 0.
pub(crate) fn exit_byte(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(1)
}

/// How a supervised job command ended, as [`folded_exit`] names it: the exit code, or the signal that killed it.
fn command_end(status: &std::process::ExitStatus) -> CommandEnd {
    match status.code() {
        Some(code) => CommandEnd::Code(code),
        #[cfg(unix)]
        None => std::os::unix::process::ExitStatusExt::signal(status)
            .map_or(CommandEnd::Code(1), CommandEnd::Signal),
        #[cfg(not(unix))]
        None => CommandEnd::Code(1),
    }
}

/// The naming line for a supervised job command that failed: the job, and the code (or signal) it ended with.
/// `None` on success, so a passing command prints nothing extra.
fn command_failure_line(job: &str, end: CommandEnd) -> Option<String> {
    match end {
        CommandEnd::Code(0) => None,
        CommandEnd::Code(code) => Some(format!(
            "ccid job-run: the command of job {job} exited with code {code}"
        )),
        CommandEnd::Signal(signal) => Some(format!(
            "ccid job-run: the command of job {job} was killed by signal {signal}"
        )),
    }
}

/// Run `command` in this process's own process group and wait for it, forwarding `SIGINT`,
/// `SIGTERM` and `SIGHUP` to the command's pid only: a runner that kills the job step's
/// process group reaches the command and this supervisor alike, as it reached the `exec`'d
/// process before, so the command is never orphaned holding nothing. The handler keeps this
/// process alive on those signals until the command is gone, so the locks the caller holds
/// stay held until it exits. Returns the command's end. A spawn failure is the caller's to name.
#[cfg(unix)]
fn supervise(command: &mut Command) -> std::io::Result<CommandEnd> {
    use std::sync::atomic::Ordering;
    // A handler this process does not already have: `ccid check`'s cancellation handler sets
    // `INTERRUPTED`; registering again would only replace it, and replacing it with the same
    // store keeps the meaning. A failure to register must not fail the job before it starts.
    let _ = ctrlc::set_handler(|| {
        crate::INTERRUPTED.store(true, Ordering::SeqCst);
    });
    let mut child = command.spawn()?;
    let pid = rustix::process::Pid::from_raw(child.id() as i32);
    loop {
        if crate::INTERRUPTED.load(Ordering::SeqCst) {
            if let Some(pid) = pid {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
            // One forward is enough: the command ends, and this loop reaps it below.
            crate::INTERRUPTED.store(false, Ordering::SeqCst);
            // Give the command a moment, then force it: a command that ignores SIGTERM must not
            // hold the locks until the runner's own timeout.
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match child.try_wait()? {
                    Some(status) => return Ok(command_end(&status)),
                    None if Instant::now() < deadline => sleep(Duration::from_millis(20)),
                    None => {
                        if let Some(pid) = pid {
                            let _ =
                                rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                        }
                        let status = child.wait()?;
                        return Ok(command_end(&status));
                    }
                }
            }
        }
        match child.try_wait()? {
            Some(status) => return Ok(command_end(&status)),
            None => sleep(Duration::from_millis(20)),
        }
    }
}

pub fn run(options: &Options, pace: &Pace) -> Result<ExitCode> {
    // R10/R11: the CI of a contributed project never runs on our compute, from a forge event or from a source export.
    crate::contributed::refuse_repository("job-run", &options.server_url, &options.repository)?;
    if let Some(source) = &options.local {
        crate::contributed::refuse_working_copy("job-run", source)?;
    }
    let token = std::env::var("CCID_FORGE_TOKEN").ok();
    if token.is_none() && options.local.is_none() {
        return Err(failure("CCID_FORGE_TOKEN (the job token) is required"));
    }
    let exe = std::env::current_exe()?;
    eprintln!(
        "ccid job-run: tool revision {} for {} at {}",
        crate::SOURCE_REVISION,
        options.job,
        options.sha
    );
    if let Some(source) = &options.local {
        if !source.is_dir() {
            return Err(failure(format!(
                "--source {} is not a directory",
                source.display()
            )));
        }
        if source.join(".git").exists() {
            let head = git(pace, source)
                .args(["rev-parse", "HEAD"])
                .output()
                .map_err(|error| failure(format!("git rev-parse: {error}")))?;
            let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
            if !head.is_empty() && head != options.sha {
                return Err(failure(format!(
                    "--source is {head}, not the declared {}",
                    options.sha
                )));
            }
        }
        std::env::set_current_dir(source)?;
        let plan = jobs::plan(
            Path::new("."),
            Path::new(".ci/ccid.toml"),
            &options.job,
            None,
        )?;
        // A job that declares siblings stages them read-only from the forge, with the READ credential the workstation already has
        // (the git credential helper's answer for the forge host); never a write token, never a prompt.
        let staged = if plan.siblings.is_empty() {
            None
        } else {
            local_read_credential(&options.server_url, pace)?;
            // The empty token: the sibling fetches authenticate through git's credential helper, not a header with the secret.
            Some((String::new(), source.clone()))
        };
        let fetch_command = prepare_job_fetch_keys(&plan)?;
        return execute_job(
            options,
            &exe,
            plan,
            staged
                .as_ref()
                .map(|(token, dir)| (token.as_str(), dir.as_path())),
            fetch_command,
            pace,
        );
    }
    // A Renovate pull request whose lock-file update failed carries a failing `renovate/artifacts` status on its head commit; its manifest and its lock disagree, so every check would fail
    // after minutes of checkout and compile (2026-11-23: about 30 such pull requests in a wave of 150 runs that pushed srv into swap). The run fails at once, with that reason, before a slot is taken.
    if let Some(token) = token.as_deref() {
        if let Some(reason) = renovate_artifacts_failure(options, token) {
            return Err(failure(reason));
        }
    }
    let dir = match std::env::var_os("CCID_SOURCE_ROOT").filter(|value| !value.is_empty()) {
        Some(root) => {
            let slots = std::env::var("CCID_SOURCE_SLOTS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(2);
            let base = Path::new(&root)
                .join(&options.repository)
                .join(&options.job);
            let dir = claim_slot(&base, slots, std::process::id(), pace)?;
            if let Some(env_file) = std::env::var_os("GITHUB_ENV") {
                use io::Write;
                if let Ok(mut file) = fs::OpenOptions::new().append(true).open(env_file) {
                    let _ = writeln!(file, "CCID_SOURCE_DIR={}", dir.display());
                }
            }
            dir
        }
        None => std::env::current_dir()?,
    };
    let token = token.ok_or_else(|| failure("CCID_FORGE_TOKEN (the job token) is required"))?;
    std::env::set_current_dir(&dir)?;
    if std::env::var("CCID_SUPERSEDE")
        .map(|v| v != "0")
        .unwrap_or(true)
    {
        let event = std::env::var("GITHUB_EVENT_NAME").unwrap_or_default();
        let git_ref = std::env::var("GITHUB_REF").unwrap_or_default();
        if event == "push" && git_ref.starts_with("refs/heads/") {
            let tip = remote_tip(options, &git_ref, &token);
            let file = std::env::var("GITHUB_WORKFLOW_REF")
                .ok()
                .and_then(|r| workflow_file(&r));
            let newer =
                superseded_by(&event, &git_ref, &options.sha, tip.as_deref()).filter(|newer| {
                    tip_contains(options, newer, &options.sha, &token)
                        && file
                            .as_deref()
                            .is_some_and(|f| tip_has_workflow_run(options, newer, f, &token))
                });
            if let Some(newer) = newer {
                eprintln!("ccid job-run: superseded: {git_ref} is at {newer} now, whose own run of this workflow checks everything this one would; nothing to do for {}", options.sha);
                return Ok(ExitCode::SUCCESS);
            }
        }
    }
    checkout_tree(&dir, options, &token, pace)?;
    let manifest = Path::new(".ci/ccid.toml");
    let plan = match jobs::plan(Path::new("."), manifest, &options.job, None) {
        Ok(plan) => plan,
        Err(error) => {
            // A workflow rendered before the fold still has the job `portable-paths`; the manifest no longer declares it (the check runs inside verify): that run succeeds at once instead of
            // failing every pull request until the repository is re-rendered.
            if options.job == crate::portable_paths::CHECK
                && jobs::plan(Path::new("."), manifest, "verify", None)
                    .map(|verify| verify.fold_portable_paths.is_some())
                    .unwrap_or(false)
            {
                eprintln!("ccid job-run: portable-paths runs inside the verify job of this repository now; this workflow is stale (a re-render removes it): nothing to do");
                return Ok(ExitCode::SUCCESS);
            }
            return Err(error);
        }
    };
    let fetch_command = prepare_job_fetch_keys(&plan)?;
    if plan.submodules {
        checkout_submodules(&dir, &token, fetch_command.as_deref(), pace)?;
    }
    if plan.history {
        // A check that reads git history (push range, signatures) gets history, not the depth-1 checkout.
        let event = event_payload();
        fetch_history(
            &dir,
            &options.sha,
            event.as_ref(),
            plan.history_push_only,
            plan.history_diff,
            &token,
            pace,
        )?;
    }
    execute_job(
        options,
        &exe,
        plan,
        Some((&token, &dir)),
        fetch_command,
        pace,
    )
}

/// Run the declared job command after the source is staged. One definition for the scheduler
/// (`job-run`) and the land gate (`job-run --local`).
fn execute_job(
    options: &Options,
    exe: &Path,
    plan: jobs::Plan,
    push: Option<(&str, &Path)>,
    fetch_command: Option<String>,
    pace: &Pace,
) -> Result<ExitCode> {
    let manifest = Path::new(".ci/ccid.toml");
    let mut extra = command_environment(&plan, options, exe);
    // Fleet data rides on the release channel the shim fetched; only `fleet = true` checks need
    // it, and they fail closed without it, so a missing or invalid copy never stops the job here.
    if let Some(path) =
        crate::fleet::provide_for_job("job-run", &std::env::vars_os().collect(), &plan.environment)
    {
        extra.insert(crate::fleet::FLEET_FILE_ENV.into(), path);
    }
    if !plan.siblings.is_empty() {
        let Some((token, dir)) = push else {
            return Err(failure(format!(
                "job {} declares siblings but --local run has no job token to stage them read-only",
                options.job
            )));
        };
        let (root, revisions) = stage_siblings(dir, &plan.siblings, options, token, pace)?;
        extra.insert("CCID_SIBLINGS_DIR".into(), root.display().to_string());
        extra.insert("CCID_SIBLINGS_REVISIONS".into(), revisions);
    }
    // The generated adapters must be the ones this binary renders (a stale render fails here, with the fix named).
    // (or by the channel's previous release: a channel bump must not turn every repository red, see render_previous.rs)
    crate::render_previous::check(Path::new("."), manifest, &std::env::vars_os().collect())?;
    // [runtime]: the persistent job environment the repository's job script used to set up. Its
    // locks are held from here until the job command exits (they outlive the exec below).
    let runtime = match &plan.runtime {
        Some(runtime) => {
            let mut environment: crate::Environment = std::env::vars_os().collect();
            for (key, value) in &extra {
                environment.insert(key.into(), value.into());
            }
            let repository_url = extra.get("CI_REPOSITORY_URL").cloned().ok_or_else(|| {
                failure("[runtime] needs the repository's URL: the checkout has no origin remote")
            })?;
            match prepare_runtime(runtime, &environment, &repository_url, exe, &pace.git)? {
                crate::runtime::Setup::Ready(prepared) => {
                    extra.extend(prepared.environment.clone());
                    Some(prepared)
                }
                crate::runtime::Setup::Refused(message) => {
                    eprintln!("ccid job-run: [runtime] setup for job {} refused with exit code 1: {message}", options.job);
                    return Ok(ExitCode::from(1));
                }
            }
        }
        None => None,
    };
    // Read-only ssh fetch keys declared by the job were prepared once before the
    // submodule checkout; the job command reuses the same files and command.
    if let Some(command) = fetch_command {
        extra.insert("GIT_SSH_COMMAND".into(), command);
    }
    // Registry READ tokens (`fetch_tokens`, `fetch_job_tokens`) and git rewrites (`fetch_rewrites`): the dependencies are fetched
    // first, with the credential in the fetch process alone; the job then runs offline, so the build, its scripts and its tests
    // never see the token (the ssh key of `fetch_keys` stays what it always was for the job command).
    if !plan.fetch_tokens.is_empty()
        || !plan.fetch_job_tokens.is_empty()
        || !plan.fetch_rewrites.is_empty()
    {
        let mut secret_environment = fetch_token_values(&plan, &|name| std::env::var(name).ok())?;
        if !secret_environment.is_empty() {
            refuse_credential_programs(Path::new("."))?;
        }
        secret_environment.extend(rewrite_environment(&plan, &extra));
        run_token_fetch(locked_fetch()?, &extra, &secret_environment)?;
        extra.insert("CARGO_NET_OFFLINE".into(), "true".into());
    } else if !plan.checks.is_empty() && Path::new("Cargo.lock").is_file() {
        fetch_before_checks(&extra)?;
    }
    // The job command as one argv, so the rendered check-shell can run it as a
    // whole. Without a generated shell this is byte-identical to before.
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    if jobs::is_self_checks_command(&plan.command) {
        argv.push(exe.into());
        argv.extend(["check", "--repo", "."].into_iter().map(Into::into));
        for check in &plan.checks {
            argv.push("--check".into());
            argv.push(check.into());
        }
    } else if let Some(words) = crate::release::command_arguments(&plan.command, &plan.job) {
        // A job of the release flow: `ccid release build|leg <os>|promote`, which runs the declared checks itself.
        argv.push(exe.into());
        argv.extend(words.into_iter().map(std::ffi::OsString::from));
        argv.extend(["--repo", "."].into_iter().map(std::ffi::OsString::from));
    } else {
        argv.extend(plan.command.iter().map(Into::into));
    }
    // `[[tools]]`, in front of whatever PATH the job has by now. Held until the command has ended.
    let tools = crate::declared_tools::provide(&plan.tools)?;
    if let Some(tools) = &tools {
        let path = extra
            .get("PATH")
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        let path = tools
            .path(&path)?
            .into_string()
            .map_err(|_| failure("cannot put the tools on PATH: PATH is not valid UTF-8"))?;
        extra.insert("PATH".into(), path);
    }
    let mut command = match crate::check_shell::command(Path::new("."), &argv).map_err(|error| {
        failure(format!(
            "job {}: step to build the check-shell failed: {error}",
            options.job
        ))
    })? {
        Some(command) => command,
        None => {
            let (program, args) = argv
                .split_first()
                .ok_or_else(|| failure("the job declares no command"))?;
            let mut command = Command::new(program);
            command.args(args);
            command
        }
    };
    command = sandboxed(command);
    command
        .envs(&extra)
        .env("CCID_SOURCE_REVISION", &options.sha);
    remove_fetch_key_variables(&mut command, &extra);
    // The profile (debug level of dev, test and release builds) is ccid's shared table now (profiles/dev.toml, applied as cargo --config, which sccache keys the same for
    // lanes and CI). Workflows rendered earlier still export CARGO_PROFILE_*_DEBUG: those are dropped here, before ccid decides, unless the job declares them itself.
    for key in stripped_profile_variables(&plan.environment) {
        command.env_remove(key);
    }
    if runtime.is_some() {
        // One ordered log, as the job scripts' `exec 2>&1` gave.
        use std::os::fd::AsFd;
        command.stderr(std::process::Stdio::from(
            io::stdout().as_fd().try_clone_to_owned()?,
        ));
    }
    if let Some(mode) = plan.fold_portable_paths.as_deref() {
        // The standard `portable-paths` check runs INSIDE this job, after its own command (one checkout, one slot): the command is not exec'd but run to its end, then the check, in this binary.
        // The job's result is the command's; in `enforce` mode a failing check fails a job that passed. Report mode never fails the job.
        let status = command.status();
        let command_end = match &status {
            Ok(status) => match status.code() {
                Some(code) => CommandEnd::Code(code),
                #[cfg(unix)]
                None => std::os::unix::process::ExitStatusExt::signal(status)
                    .map_or(CommandEnd::Code(1), CommandEnd::Signal),
                #[cfg(not(unix))]
                None => CommandEnd::Code(1),
            },
            Err(error) => {
                drop(runtime);
                return Err(failure(format!(
                    "ccid job-run: cannot start the command of job {}: {error}",
                    options.job
                )));
            }
        };
        let check_ok = Command::new(exe)
            .args(["portable-paths", "--mode", mode])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !check_ok && mode == "report" {
            eprintln!("portable-paths: not run or failed (report mode never fails the job)");
        }
        drop(runtime);
        let (code, reason) = folded_exit(&options.job, command_end, mode, check_ok);
        if let Some(reason) = reason {
            eprintln!("{reason}");
        }
        return Ok(ExitCode::from(exit_byte(code)));
    }
    // The command runs supervised, not exec'd: `exec` would replace this process, and its
    // non-zero exit would then be the last line of the log with nothing naming the job — the
    // folded path above names it, and so does this one. The locks (`runtime`) are held by this
    // process until the command exits, and released when it drops.
    #[cfg(unix)]
    {
        match supervise(&mut command) {
            Ok(end) => {
                if let Some(line) = command_failure_line(&options.job, end) {
                    eprintln!("{line}");
                }
                let code = match end {
                    CommandEnd::Code(code) => code,
                    CommandEnd::Signal(signal) => 128 + signal,
                };
                drop(runtime);
                Ok(ExitCode::from(exit_byte(code)))
            }
            Err(error) => {
                drop(runtime);
                Err(failure(format!(
                    "ccid job-run: cannot start the command of job {}: {error}",
                    options.job
                )))
            }
        }
    }
    #[cfg(not(unix))]
    {
        let error = command.exec();
        drop(runtime);
        Err(failure(format!(
            "ccid job-run: cannot start the command of job {}: {error}",
            options.job
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env(items: &[(&str, &str)]) -> crate::Environment {
        items
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).into()))
            .collect()
    }

    fn repo_with(tables: &str) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".ci")).unwrap();
        fs::write(
            root.join(".ci/ccid.toml"),
            format!(
                "schema = 1\nproject = \"fixture\"\n\n[render]\nrender_schema = 2\n\n[checks.probe]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n[jobs.verify]\nscheduler = \"forgejo\"\nruns_on = \"linux\"\nchecks = [\"probe\"]\nworkflow = \"ci\"\ncommand = [\"ccid:run-declared-checks\"]\n{tables}"
            ),
        )
        .unwrap();
        (temp, root)
    }

    #[test]
    fn runtime_run_without_runtime_passes_the_command_through_with_its_status() {
        let (_temp, root) = repo_with("");
        let environment = test_env(&[("PATH", std::env::var("PATH").unwrap_or_default().as_str())]);
        let code = run_runtime_command(
            &root,
            &[
                "sh".to_owned(),
                "-c".into(),
                "echo pass-$1 | tr a-z A-Z".into(),
                "sh".into(),
                "through".into(),
            ],
            &environment,
            Path::new("/nonexistent/ccid"),
            std::ffi::OsStr::new("git"),
        )
        .unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
        let code = run_runtime_command(
            &root,
            &["sh".to_owned(), "-c".into(), "exit 7".into()],
            &environment,
            Path::new("/nonexistent/ccid"),
            std::ffi::OsStr::new("git"),
        )
        .unwrap();
        assert_eq!(code, ExitCode::from(7));
        // A death by signal is the shell's conventional `128 + signal`.
        let code = run_runtime_command(
            &root,
            &["sh".to_owned(), "-c".into(), "kill -TERM $$".into()],
            &environment,
            Path::new("/nonexistent/ccid"),
            std::ffi::OsStr::new("git"),
        )
        .unwrap();
        assert_eq!(code, ExitCode::from(143));
        // The command gets exactly the environment it is given (HOME is not in it) and a closed stdin,
        // as under a runtime.
        let code = run_runtime_command(
            &root,
            &[
                "sh".to_owned(),
                "-c".into(),
                "[ -z \"${HOME:-}\" ] && ! read -r line".into(),
            ],
            &environment,
            Path::new("/nonexistent/ccid"),
            std::ffi::OsStr::new("git"),
        )
        .unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
    }

    #[test]
    fn runtime_run_without_runtime_refuses_an_empty_command() {
        let (_temp, root) = repo_with("");
        let error = run_runtime_command(
            &root,
            &[],
            &test_env(&[]),
            Path::new("/nonexistent/ccid"),
            std::ffi::OsStr::new("git"),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("runtime-run needs a command"),
            "{error}"
        );
    }

    #[test]
    fn runtime_run_with_runtime_sees_the_tool_the_parents_path_lacks() {
        // Provisioning is faked the way `tests/it/job_runtime.rs` fakes it for `job-run`: stub
        // `nix` prints a store path whose `bin` holds the tool, and the channel copy names the
        // fleet. Nothing real is downloaded; the child is a real process of this binary (see
        // `runtime_run`'s own test in `tests/it/job_runtime.rs` for the end-to-end form).
        let fake = tempfile::tempdir().unwrap();
        let base = fake.path().canonicalize().unwrap();
        let store_bin = base.join("store/declaredtool/bin");
        fs::create_dir_all(&store_bin).unwrap();
        fs::write(store_bin.join("declaredtool"), "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                store_bin.join("declaredtool"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let parent_path = format!(
            "{}:{}",
            base.join("bin").display(),
            std::env::var_os("PATH")
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/usr/bin:/bin".into())
        );
        fs::create_dir_all(base.join("bin")).unwrap();
        let stub_nix = format!(
            "#!/bin/sh\nfor arg in \"$@\"; do case \"$arg\" in *'#moon') echo \"{}/store/moon\";; *'#proto') echo \"{}/store/proto\";; *'#declaredtool') echo \"{}\";; esac; done\n",
            base.display(),
            base.display(),
            base.join("store/declaredtool").display()
        );
        fs::write(base.join("bin/nix"), stub_nix).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(base.join("bin/nix"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        for tool in ["moon", "proto"] {
            fs::create_dir_all(base.join(format!("store/{tool}/bin"))).unwrap();
        }
        let channel = base.join("channel.json");
        fs::write(
            &channel,
            r#"{"default":{"revision":"r","sha256":"s"},"fleet":{"schema":1,"first_party":["https://forge.example/new/"],"aliases":{"https://mirror.example/old/":"https://forge.example/new/"}}}"#,
        )
        .unwrap();
        fs::create_dir_all(base.join("cache")).unwrap();
        let (_temp, root) =
            repo_with("\n[runtime]\ntools = [\"declaredtool\"]\ninstall_root = false\n");
        let environment = test_env(&[
            ("PATH", parent_path.as_str()),
            (
                "HOME",
                &*Box::leak(base.join("home").display().to_string().into_boxed_str()),
            ),
            (
                "CI_CACHE_ROOT",
                &*Box::leak(base.join("cache").display().to_string().into_boxed_str()),
            ),
            ("CI_REPOSITORY_URL", "https://forge.example/fixtures/repo"),
            (
                "CCID_FLEET_FILE",
                &*Box::leak(channel.display().to_string().into_boxed_str()),
            ),
        ]);
        // The parent PATH itself has no declaredtool (and no sh: it is a minimal stub dir).
        assert!(
            std::process::Command::new("sh")
                .env("PATH", parent_path.as_str())
                .arg("-c")
                .arg("command -v declaredtool")
                .status()
                .is_ok_and(|status| !status.success()),
            "the parent PATH must lack declaredtool"
        );
        // With a [runtime], prepare puts the tool's bin on PATH for the child.
        let hit = run_runtime_command(
            &root,
            &[
                "sh".to_owned(),
                "-c".into(),
                "command -v declaredtool >/dev/null".into(),
            ],
            &environment,
            Path::new("/nonexistent/ccid"),
            std::ffi::OsStr::new("git"),
        )
        .unwrap();
        assert_eq!(hit, ExitCode::SUCCESS);
    }

    #[test]
    fn a_run_is_only_superseded_when_the_tip_has_a_run_of_the_same_workflow() {
        assert_eq!(
            workflow_file("corbet/repo/.forgejo/workflows/ci.yml@refs/heads/main").as_deref(),
            Some("ci.yml")
        );
        assert_eq!(workflow_file("nonsense"), None);
        let runs = r#"{"workflow_runs":[{"id":1,"workflow_id":"unit-tests.yml","status":"waiting"},{"id":2,"workflow_id":"ci.yml","status":"success"}]}"#;
        assert!(runs_include_workflow(runs, "ci.yml"));
        assert!(
            !runs_include_workflow(runs, "workers-bundle.yml"),
            "a paths-filtered workflow the tip did not trigger: the older run must run"
        );
        assert!(runs_include_workflow(
            r#"{"workflow_runs":[{"path":"ci.yml@refs/heads/main"}]}"#,
            "ci.yml"
        ));
        assert!(!runs_include_workflow("not json", "ci.yml"));
        assert!(!runs_include_workflow(r#"{"workflow_runs":[]}"#, "ci.yml"));
    }

    #[test]
    fn the_branch_tip_is_read_from_the_forge_answer_only() {
        let id = "c".repeat(40);
        assert_eq!(
            branch_tip_from_json(&format!(r#"{{"name":"main","commit":{{"id":"{id}"}}}}"#)),
            Some(id)
        );
        assert_eq!(branch_tip_from_json("{}"), None);
        assert_eq!(branch_tip_from_json(r#"{"commit":{"id":"short"}}"#), None);
        assert_eq!(branch_tip_from_json("not json"), None);
    }

    #[test]
    fn only_a_tip_that_contains_the_commit_may_supersede_it() {
        assert!(compare_says_contained(
            r#"{"total_commits":0,"commits":[]}"#
        ));
        assert!(
            !compare_says_contained(r#"{"total_commits":2,"commits":[]}"#),
            "the commit has work the tip lacks (an ancestor tip, or a forced branch)"
        );
        assert!(!compare_says_contained("{}"));
        assert!(!compare_says_contained("garbage"));
    }

    /// The lag that skipped nixnet runs 64 and 65: the older commit shown as the tip while the forge is at the run's own commit.
    #[test]
    fn a_lagging_tip_cannot_supersede_the_newest_commit() {
        let newest = "d".repeat(40);
        // The forge's tip is the run's own commit: nothing supersedes it.
        assert_eq!(
            superseded_by("push", "refs/heads/main", &newest, Some(&newest)),
            None
        );
        // A stale (ancestor) tip lacks the run's work: the compare says not contained, so the run is real.
        assert!(!compare_says_contained(
            r#"{"total_commits":1,"commits":[{"sha":"x"}]}"#
        ));
    }

    #[test]
    fn a_push_whose_commit_is_not_the_branch_tip_is_superseded() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        assert_eq!(
            superseded_by("push", "refs/heads/main", &a, Some(&b)),
            Some(b.clone())
        );
        assert_eq!(
            superseded_by("push", "refs/heads/main", &a, Some(&a)),
            None,
            "the tip itself runs"
        );
        assert_eq!(
            superseded_by("push", "refs/heads/main", &a, Some(&format!("{b}\n"))),
            Some(b.clone()),
            "a trailing newline is no part of the id"
        );
        assert_eq!(
            superseded_by("push", "refs/heads/main", &a, None),
            None,
            "an unreadable answer never skips a run"
        );
        assert_eq!(superseded_by("push", "refs/heads/main", &a, Some("")), None);
        assert_eq!(
            superseded_by("push", "refs/heads/main", &a, Some("not a sha")),
            None
        );
        assert_eq!(
            superseded_by("pull_request", "refs/pull/3/merge", &a, Some(&b)),
            None,
            "pull requests have their own cancellation"
        );
        assert_eq!(
            superseded_by("workflow_dispatch", "refs/heads/main", &a, Some(&b)),
            None,
            "a dispatched run is asked for"
        );
        assert_eq!(
            superseded_by("push", "refs/tags/v1", &a, Some(&b)),
            None,
            "a tag is not a branch"
        );
    }

    /// Write an executable stub through a child process. A stub this process wrote itself would be
    /// held open for writing, for a moment, by any child a concurrent test forks then, and the
    /// stub's own exec fails with ETXTBSY ("Text file busy") while that child has not exec'd yet.
    #[cfg(unix)]
    fn write_stub(path: &std::path::Path, script: &str) {
        use std::io::Write;
        let mut child = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success(), "stub {}", path.display());
    }

    fn quick() -> Pace {
        Pace {
            git: "git".into(),
            lfs_storage: None,
            slot_poll: Duration::from_millis(5),
            slot_timeout: Duration::from_millis(200),
            fetch_wait: Duration::from_millis(1),
        }
    }

    #[test]
    fn push_before_needs_a_matching_after_and_a_real_previous_tip() {
        let sha = "a".repeat(40);
        let good = "b".repeat(40);
        let ev = |before: &str, after: &str| serde_json::json!({"before": before, "after": after});
        assert_eq!(
            parse_push_before(&ev(&good, &sha), &sha),
            Some(good.clone())
        );
        assert_eq!(parse_push_before(&ev(&"0".repeat(40), &sha), &sha), None);
        assert_eq!(parse_push_before(&ev(&good, &good), &sha), None);
        assert_eq!(parse_push_before(&ev("short", &sha), &sha), None);
        assert_eq!(parse_push_before(&serde_json::json!({}), &sha), None);
    }

    #[test]
    fn start_time_reads_this_process_and_rejects_a_missing_one() {
        assert!(start_time(std::process::id()).is_some());
        assert!(start_time(u32::MAX).is_none());
    }

    #[test]
    fn slots_are_distinct_then_exhausted_then_a_dead_owner_is_reclaimed() {
        let base = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let first = claim_slot(base.path(), 2, me, &quick()).unwrap();
        let second = claim_slot(base.path(), 2, me, &quick()).unwrap();
        assert_ne!(first, second);
        // Both slots are held by a live process (this one): a third claim times out.
        assert!(claim_slot(base.path(), 2, me, &quick()).is_err());
        // Slot 1's owner dies (a start time that matches no process): the next claim takes it over.
        fs::write(base.path().join("slot-1.lock/owner"), format!("{me} 1")).unwrap();
        let third = claim_slot(base.path(), 2, me, &quick()).unwrap();
        assert_eq!(third, first);
    }

    #[test]
    fn a_claimed_slot_loses_the_git_locks_a_killed_run_left() {
        let base = tempfile::tempdir().unwrap();
        let git_dir = base.path().join("slot-1/.git");
        fs::create_dir_all(&git_dir).unwrap();
        for name in ["shallow.lock", "index.lock"] {
            fs::write(git_dir.join(name), "").unwrap();
        }
        fs::write(git_dir.join("shallow"), "kept").unwrap();
        let dir = claim_slot(base.path(), 1, std::process::id(), &quick()).unwrap();
        assert_eq!(dir, base.path().join("slot-1"));
        assert!(!git_dir.join("shallow.lock").exists());
        assert!(!git_dir.join("index.lock").exists());
        assert_eq!(fs::read_to_string(git_dir.join("shallow")).unwrap(), "kept");
    }

    /// A lock that a running git holds open is not stale: it stays (the fetch's rounds wait for the process), the lock of a git that is gone does not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_a_running_process_holds_open_is_left_in_the_claimed_slot() {
        use std::io::BufRead;
        let base = tempfile::tempdir().unwrap();
        let git_dir = base.path().join("slot-1/.git");
        fs::create_dir_all(&git_dir).unwrap();
        let held = git_dir.join("shallow.lock");
        let free = git_dir.join("index.lock");
        fs::write(&held, "").unwrap();
        fs::write(&free, "").unwrap();
        // a stand-in for git in the middle of a fetch: it has the lock file open and says so once it does
        let mut holder = Command::new("sh")
            .args(["-c", "exec 3<\"$1\"; echo ready; exec sleep 60", "sh"])
            .arg(&held)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        io::BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        let me = std::process::id();
        let dir = claim_slot(base.path(), 1, me, &quick()).unwrap();
        assert_eq!(dir, base.path().join("slot-1"));
        assert!(
            held.exists(),
            "the lock a running process holds open was removed"
        );
        assert!(!free.exists(), "the lock nobody holds was kept");
        holder.kill().unwrap();
        holder.wait().unwrap();
        clear_stale_git_locks(&dir, me);
        assert!(
            !held.exists(),
            "the lock of a process that is gone was kept"
        );
    }

    #[test]
    fn an_empty_owner_file_is_a_claim_in_progress_not_a_dead_one() {
        let base = tempfile::tempdir().unwrap();
        fs::create_dir_all(base.path().join("slot-1.lock")).unwrap();
        assert!(claim_slot(base.path(), 1, std::process::id(), &quick()).is_err());
    }

    /// A fake `git` records the git configuration each call runs with; its `fetch` succeeds only when the routing rules are switched off
    /// (the system configuration is /dev/null), the way a fetch the runner's local copy cannot serve is answered by the forge.
    #[cfg(unix)]
    fn fake_git(dir: &Path, fetch_succeeds_with_rules: bool) -> (PathBuf, PathBuf) {
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.join("log");
        let rule = if fetch_succeeds_with_rules {
            "exit 0"
        } else {
            "[ \"$GIT_CONFIG_SYSTEM\" = /dev/null ] && exit 0 || exit 1"
        };
        let script = format!(
            "#!/bin/sh\necho \"$GIT_CONFIG_SYSTEM|$GIT_CONFIG_COUNT|$*\" >> {}\n\
             case \"$*\" in *fetch*) {rule};; esac\nexit 0\n",
            log.display()
        );
        write_stub(&bin.join("git"), &script);
        (bin.join("git"), log)
    }

    #[cfg(unix)]
    fn fetch_calls(log: &Path) -> Vec<String> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("fetch"))
            .map(str::to_owned)
            .collect()
    }

    /// A copy that cannot serve the fetch costs one failed local fetch and one fetch from the forge with the rules switched off:
    /// no second try on the copy, no pause between the two.
    #[cfg(unix)]
    #[test]
    fn fetch_asks_the_copy_once_then_the_forge_once_with_the_rules_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        let (git, log) = fake_git(dir.path(), false);
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let mut pace = quick();
        pace.git = git.into();
        assert!(fetch(&work, "abc", "token", &pace).is_ok());
        let fetches = fetch_calls(&log);
        assert_eq!(
            fetches.len(),
            2,
            "one failed fetch through the rules, one success on the forge: {fetches:?}"
        );
        assert!(!fetches[0].starts_with("/dev/null|"), "{fetches:?}");
        assert!(fetches[1].starts_with("/dev/null|0|"), "{fetches:?}");
    }

    /// A `--local` run stages siblings with an empty token: no argument of any git process carries a secret, an Authorization header or a
    /// helper of ccid's own, whether or not `CCID_FORGE_TOKEN` is set (it is not read); a job token on a runner stays a header.
    #[test]
    fn an_empty_token_puts_no_secret_and_no_helper_into_the_fetch_arguments() {
        assert!(fetch_auth_args("").is_empty());
        assert_eq!(
            fetch_auth_args("tok"),
            ["-c", "http.extraHeader=Authorization: token tok"]
        );
    }

    /// The whole sibling staging with an empty token, a recording git: every process it starts has no `extraHeader`, no `Authorization`
    /// and no `-c` secret in its arguments, and the fetch never prompts.
    #[cfg(unix)]
    #[test]
    fn staging_siblings_with_an_empty_token_starts_no_git_with_a_secret_argument() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().join("log");
        let script = format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$GIT_TERMINAL_PROMPT\" \"$*\" >> {}\n\
             case \"$*\" in *rev-parse*) echo 0123456789012345678901234567890123456789;; esac\nexit 0\n",
            log.display()
        );
        write_stub(&bin.join("git"), &script);
        let work = dir.path().join("checkout");
        fs::create_dir_all(&work).unwrap();
        let mut pace = quick();
        pace.git = bin.join("git").into();
        let options = Options {
            job: "verify".into(),
            repository: "o/r".into(),
            sha: "0".repeat(40),
            server_url: "https://forge.example".into(),
            owner: "o".into(),
            local: Some(work.clone()),
        };
        let siblings = BTreeMap::from([("other".to_owned(), "main".to_owned())]);
        let (root, _) = stage_siblings(&work, &siblings, &options, "", &pace).unwrap();
        assert!(root.ends_with("checkout.siblings"));
        let calls = fs::read_to_string(&log).unwrap();
        assert!(calls.contains("fetch"), "{calls}");
        for line in calls.lines() {
            assert!(!line.contains("extraHeader"), "{line}");
            assert!(!line.contains("Authorization"), "{line}");
            if line.contains("fetch") {
                assert!(line.starts_with("0|"), "a fetch must not prompt: {line}");
            }
        }
    }

    /// A copy that has the commit is the only place asked.
    #[cfg(unix)]
    #[test]
    fn fetch_stops_at_the_copy_when_the_copy_has_the_commit() {
        let dir = tempfile::tempdir().unwrap();
        let (git, log) = fake_git(dir.path(), true);
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let mut pace = quick();
        pace.git = git.into();
        assert!(fetch(&work, "abc", "token", &pace).is_ok());
        assert_eq!(fetch_calls(&log).len(), 1);
    }

    /// A commit neither the copy nor the forge ever serves is a failure after FETCH_ROUNDS rounds of two fetches each.
    #[cfg(unix)]
    #[test]
    fn fetch_fails_after_the_rounds_on_the_copy_and_on_the_forge() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().join("log");
        let script = format!(
            "#!/bin/sh\necho \"$GIT_CONFIG_SYSTEM|$GIT_CONFIG_COUNT|$*\" >> {}\ncase \"$*\" in *fetch*) exit 1;; esac\nexit 0\n",
            log.display()
        );
        write_stub(&bin.join("git"), &script);
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let mut pace = quick();
        pace.git = bin.join("git").into();
        let error = fetch(&work, "abc", "token", &pace).unwrap_err();
        assert!(error.to_string().contains("cannot fetch abc"), "{error}");
        assert_eq!(
            fetch_calls(&log).len(),
            2 * FETCH_ROUNDS as usize,
            "every round asks the copy, then the forge"
        );
    }

    /// The real race, with real git: the runner's system configuration rewrites the forge's URL to a local copy (`insteadOf`, which has no
    /// fallback of its own), the copy is a push behind, and the job asks for the commit the push created. The first fetch fails inside the
    /// copy ("not our ref"); the second must reach the forge. `GIT_CONFIG_COUNT=0` alone would not leave the copy: the rewrite lives in
    /// the system configuration the runner names with GIT_CONFIG_SYSTEM.
    #[cfg(unix)]
    #[test]
    fn a_copy_that_lags_the_push_is_bypassed_by_one_fetch_from_the_forge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |dir: &Path, args: &[&str]| -> String {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let forge = root.join("forge/o/r.git");
        let copy = root.join("copy/o/r.git");
        let source = root.join("source");
        for bare in [&forge, &copy] {
            fs::create_dir_all(bare).unwrap();
            run(bare, &["init", "--quiet", "--bare"]);
        }
        fs::create_dir_all(&source).unwrap();
        run(&source, &["init", "--quiet", "-b", "main"]);
        fs::write(source.join("f"), "one").unwrap();
        run(&source, &["add", "f"]);
        run(&source, &["commit", "--quiet", "-m", "one"]);
        let first = run(&source, &["rev-parse", "HEAD"]);
        run(
            &source,
            &["push", "--quiet", copy.to_str().unwrap(), "main"],
        );
        fs::write(source.join("f"), "two").unwrap();
        run(&source, &["commit", "--quiet", "-am", "two"]);
        let pushed = run(&source, &["rev-parse", "HEAD"]);
        run(
            &source,
            &["push", "--quiet", forge.to_str().unwrap(), "main"],
        );
        assert_ne!(first, pushed);
        // The runner: the forge's URL is rewritten to the copy, which has the first commit and not the pushed one.
        let system = root.join("runner-gitconfig");
        fs::write(
            &system,
            format!(
                "[url \"file://{copy}/\"]\n\tinsteadOf = file://{forge}/\n[uploadpack]\n\tallowReachableSHA1InWant = true\n",
                copy = root.join("copy").display(),
                forge = root.join("forge").display()
            ),
        )
        .unwrap();
        // The runner names its system configuration in the environment of every job, and so does the CI runner this test itself runs on: whatever
        // the test process inherited, a git call gets the runner's rules, except the call that switched them off (GIT_CONFIG_SYSTEM=/dev/null).
        let wrapper = root.join("bin/git");
        fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
        write_stub(
            &wrapper,
            &format!(
                "#!/bin/sh\ncase \"${{GIT_CONFIG_SYSTEM:-}}\" in\n  /dev/null) ;;\n  *) GIT_CONFIG_SYSTEM={}; unset GIT_CONFIG_COUNT ;;\nesac\nexport GIT_CONFIG_SYSTEM\nexec git \"$@\"\n",
                system.display()
            ),
        );
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        run(&work, &["init", "--quiet"]);
        run(
            &work,
            &[
                "remote",
                "add",
                "origin",
                &format!("file://{}", forge.display()),
            ],
        );
        let mut pace = quick();
        pace.git = wrapper.into();
        // The control: through the runner's rule the pushed commit is not there, so the test does exercise the copy.
        let through_the_rule = Command::new(&pace.git)
            .current_dir(&work)
            .args(["fetch", "--quiet", "--depth", "1", "origin", &pushed])
            .output()
            .unwrap();
        assert!(
            !through_the_rule.status.success(),
            "the copy must lack the pushed commit"
        );
        assert!(fetch(&work, &pushed, "token", &pace).is_ok());
        assert_eq!(run(&work, &["rev-parse", "FETCH_HEAD"]), pushed);
    }

    /// A repository that tracks files with LFS gets the runner's shared object store configured before the pull, and none without one.
    #[cfg(unix)]
    #[test]
    fn lfs_pull_uses_the_shared_store_when_the_runner_names_one() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("git");
        let log = dir.path().join("log");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncase \"$*\" in *show*) echo '*.bin filter=lfs';; esac\nexit 0\n",
            log.display()
        );
        write_stub(&bin, &script);
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let store = dir.path().join("lfs-store");
        let options = Options {
            job: "verify".into(),
            repository: "o/r".into(),
            sha: "a".repeat(40),
            server_url: "https://forge.example/".into(),
            owner: "o".into(),
            local: None,
        };
        let mut pace = quick();
        pace.git = bin.clone().into();
        pace.lfs_storage = Some(store.clone());
        checkout(&work, &options, "token", &pace).unwrap();
        let calls = fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains(&format!("config lfs.storage {}", store.display())),
            "{calls}"
        );
        assert!(store.is_dir());
        // The configuration comes before the pull.
        assert!(calls.find("config lfs.storage").unwrap() < calls.find("lfs pull").unwrap());
        fs::remove_file(&log).unwrap();
        pace.lfs_storage = None;
        checkout(&work, &options, "token", &pace).unwrap();
        assert!(!fs::read_to_string(&log).unwrap().contains("lfs.storage"));
    }

    #[test]
    fn profile_variables_are_dropped_unless_the_job_declares_them() {
        let mut declared = BTreeMap::new();
        assert_eq!(stripped_profile_variables(&declared).len(), 4);
        declared.insert("CARGO_PROFILE_DEV_DEBUG".to_owned(), "1".to_owned());
        let stripped = stripped_profile_variables(&declared);
        assert_eq!(stripped.len(), 3);
        assert!(!stripped.contains(&"CARGO_PROFILE_DEV_DEBUG"));
    }

    fn host(boot: Option<&str>, alive: bool, start: Option<&'static str>) -> Host {
        // fn pointers: the fake process table is two constants picked by the test.
        fn alive_yes(_: u32) -> bool {
            true
        }
        fn alive_no(_: u32) -> bool {
            false
        }
        fn start_a(_: u32) -> Option<String> {
            Some("A".into())
        }
        fn start_b(_: u32) -> Option<String> {
            Some("B".into())
        }
        fn start_none(_: u32) -> Option<String> {
            None
        }
        Host {
            boot: boot.map(str::to_owned),
            boot_seconds: Some(1_000),
            start_time: match start {
                Some("A") => start_a,
                Some(_) => start_b,
                None => start_none,
            },
            pid_exists: if alive { alive_yes } else { alive_no },
        }
    }

    #[test]
    fn an_owner_of_another_boot_or_a_missing_pid_is_gone() {
        // the same boot and a live pid with the recorded start time: held
        assert!(!owner_gone(
            "v2 7 A boot-1",
            Some(2_000),
            &host(Some("boot-1"), true, Some("A"))
        ));
        // another boot: gone, whatever the pid says
        assert!(owner_gone(
            "v2 7 A boot-1",
            Some(2_000),
            &host(Some("boot-2"), true, Some("A"))
        ));
        // no such pid (macOS has no /proc: kill(pid, 0) is the test)
        assert!(owner_gone(
            "v2 7 - boot-1",
            Some(2_000),
            &host(Some("boot-1"), false, None)
        ));
        // the pid was reused: another start time
        assert!(owner_gone(
            "v2 7 A boot-1",
            Some(2_000),
            &host(Some("boot-1"), true, Some("B"))
        ));
        // a start time that cannot be read now (no ps entry) while one was recorded: gone
        assert!(owner_gone(
            "v2 7 A boot-1",
            Some(2_000),
            &host(Some("boot-1"), true, None)
        ));
        // no start time recorded (macOS without ps data), same boot, live pid: held
        assert!(!owner_gone(
            "v2 7 - boot-1",
            Some(2_000),
            &host(Some("boot-1"), true, None)
        ));
        // a claim in progress is never dead
        assert!(!owner_gone("", Some(1), &host(Some("boot-1"), false, None)));
    }

    #[test]
    fn an_old_format_line_is_dead_by_pid_or_by_a_lock_older_than_the_boot() {
        // `<pid> ` written on macOS: the start time is empty
        assert!(owner_gone(
            "7 ",
            Some(2_000),
            &host(Some("boot-1"), false, None)
        ));
        assert!(!owner_gone(
            "7 ",
            Some(2_000),
            &host(Some("boot-1"), true, None)
        ));
        // the pid exists (reused after a reboot) but the lock was made before this boot (1000 s)
        assert!(owner_gone(
            "7 ",
            Some(500),
            &host(Some("boot-1"), true, None)
        ));
        // old Linux line with a start time: the start time decides, as before
        assert!(!owner_gone(
            "7 A",
            Some(2_000),
            &host(None, true, Some("A"))
        ));
        assert!(owner_gone("7 A", Some(2_000), &host(None, true, Some("B"))));
    }

    #[test]
    fn the_owner_line_names_the_pid_the_start_time_and_the_boot() {
        assert_eq!(
            owner_line(7, &host(Some("boot-1"), true, Some("A"))),
            "v2 7 A boot-1"
        );
        assert_eq!(owner_line(7, &host(None, true, None)), "v2 7 - -");
    }

    #[cfg(unix)]
    #[test]
    fn a_push_range_is_reached_by_deepening_a_shallow_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |dir: &Path, args: &[&str]| -> String {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let source = root.join("source");
        fs::create_dir_all(&source).unwrap();
        run(&source, &["init", "--quiet", "-b", "main"]);
        let mut shas = Vec::new();
        for n in 0..4 {
            fs::write(source.join("f"), n.to_string()).unwrap();
            run(&source, &["add", "f"]);
            run(&source, &["commit", "--quiet", "-m", &format!("c{n}")]);
            shas.push(run(&source, &["rev-parse", "HEAD"]));
        }
        run(
            &source,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let checkout = root.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        run(&checkout, &["init", "--quiet"]);
        run(
            &checkout,
            &[
                "remote",
                "add",
                "origin",
                &format!("file://{}", source.display()),
            ],
        );
        fetch_depth(&checkout, &shas[3], "t", &quick(), "1").unwrap();
        run(&checkout, &["checkout", "--quiet", "--detach", &shas[3]]);
        // the shallow checkout has no parent: the range does not resolve
        assert!(Command::new("git")
            .current_dir(&checkout)
            .args(["rev-list", &format!("{}..HEAD", shas[1])])
            .output()
            .map(|o| !o.status.success() || o.stdout.is_empty())
            .unwrap());
        fetch_push_range(&checkout, &shas[3], &shas[1], "t", &quick()).unwrap();
        let range = run(&checkout, &["rev-list", &format!("{}..HEAD", shas[1])]);
        assert_eq!(range.lines().count(), 2, "{range}");
    }

    #[cfg(unix)]
    #[test]
    fn the_history_checkout_holds_the_base_of_every_way_a_run_starts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |dir: &Path, args: &[&str]| -> String {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let source = root.join("source");
        fs::create_dir_all(&source).unwrap();
        run(&source, &["init", "--quiet", "-b", "trunk"]);
        let commit = |name: &str| {
            fs::write(source.join(name), name).unwrap();
            run(&source, &["add", name]);
            run(&source, &["commit", "--quiet", "-m", name]);
            run(&source, &["rev-parse", "HEAD"])
        };
        let fork = commit("fork");
        run(&source, &["checkout", "--quiet", "-b", "replaced"]);
        let replaced = commit("replaced");
        run(&source, &["checkout", "--quiet", "-b", "feature", &fork]);
        let first = commit("first");
        let tip = commit("tip");
        run(&source, &["checkout", "--quiet", "trunk"]);
        run(&source, &["branch", "--quiet", "-D", "replaced"]);
        run(
            &source,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let zeros = "0".repeat(40);
        let push = |before: &str| serde_json::json!({"before": before, "after": tip});
        // (name, event, the named base the checkout must relate to HEAD, its merge base)
        let cases = [
            ("push", Some(push(&first)), Some(&first), &first),
            ("new branch", Some(push(&zeros)), None, &fork),
            ("force push", Some(push(&replaced)), Some(&replaced), &fork),
            ("dispatch", Some(serde_json::json!({})), None, &fork),
            ("schedule", None, None, &fork),
        ];
        for push_only in [true, false] {
            for (number, (name, event, named, base)) in cases.iter().enumerate() {
                let checkout = root.join(format!("checkout-{push_only}-{number}"));
                fs::create_dir_all(&checkout).unwrap();
                run(&checkout, &["init", "--quiet"]);
                let url = format!("file://{}", source.display());
                run(&checkout, &["remote", "add", "origin", &url]);
                fetch_depth(&checkout, &tip, "t", &quick(), "1").unwrap();
                run(&checkout, &["checkout", "--quiet", "--detach", &tip]);
                fetch_history(
                    &checkout,
                    &tip,
                    event.as_ref(),
                    push_only,
                    true,
                    "t",
                    &quick(),
                )
                .unwrap();
                let named = match named {
                    Some(named) => named.as_str(),
                    None => "origin/HEAD",
                };
                let found = run(&checkout, &["merge-base", "HEAD", named]);
                assert_eq!(&found, *base, "{name}, push only {push_only}");
                // A job whose checks run no diff gate gets no further fetch.
                let plain = root.join(format!("plain-{push_only}-{number}"));
                fs::create_dir_all(&plain).unwrap();
                run(&plain, &["init", "--quiet"]);
                run(&plain, &["remote", "add", "origin", &url]);
                fetch_depth(&plain, &tip, "t", &quick(), "1").unwrap();
                run(&plain, &["checkout", "--quiet", "--detach", &tip]);
                fetch_history(
                    &plain,
                    &tip,
                    event.as_ref(),
                    push_only,
                    false,
                    "t",
                    &quick(),
                )
                .unwrap();
                assert_eq!(run(&plain, &["for-each-ref", "refs/remotes"]), "", "{name}");
                assert!(
                    !Command::new("git")
                        .current_dir(&plain)
                        .args(["cat-file", "-e", &replaced])
                        .output()
                        .unwrap()
                        .status
                        .success(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn a_new_branch_is_named_as_zeros_only_where_the_diff_gate_reads_it() {
        let sha = "a".repeat(40);
        let zeros = "0".repeat(40);
        let old = "b".repeat(40);
        let event = |before: &str| serde_json::json!({"before": before, "after": sha});
        assert_eq!(named_before(&event(&old), &sha, false), Some(old.clone()));
        assert_eq!(
            named_before(&event(&zeros), &sha, true),
            Some(zeros.clone())
        );
        assert_eq!(named_before(&event(&zeros), &sha, false), None);
        assert_eq!(named_before(&event(&zeros), &old, true), None);
        assert_eq!(named_before(&serde_json::json!({}), &sha, true), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_commit_that_appears_seconds_after_the_first_ask_is_still_fetched() {
        // "upload-pack: not our ref" right after a push: the commit reaches the origin a moment after the job started (2026-11-19 to 11-23, the nightly Renovate pull requests).
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let git = |cwd: &Path, args: &[&str]| -> String {
            let output = Command::new("git")
                .current_dir(cwd)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let source = root.join("source");
        let staging = root.join("staging");
        for repo in [&source, &staging] {
            fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet", "-b", "main"]);
        }
        git(
            &source,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        fs::write(staging.join("f"), "late").unwrap();
        git(&staging, &["add", "f"]);
        git(&staging, &["commit", "--quiet", "-m", "late"]);
        let late = git(&staging, &["rev-parse", "HEAD"]);
        let checkout = root.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        git(&checkout, &["init", "--quiet"]);
        git(
            &checkout,
            &[
                "remote",
                "add",
                "origin",
                &format!("file://{}", source.display()),
            ],
        );
        let (source_for_push, staging_for_push, sha) =
            (source.clone(), staging.clone(), late.clone());
        let pusher = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let ok = Command::new("git")
                .current_dir(&source_for_push)
                .args(["fetch", "--quiet", staging_for_push.to_str().unwrap(), &sha])
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success();
            assert!(ok);
        });
        let mut pace = quick();
        pace.fetch_wait = std::time::Duration::from_secs(1);
        fetch_depth(&checkout, &late, "t", &pace, "1").unwrap();
        pusher.join().unwrap();
        git(&checkout, &["checkout", "--quiet", "--detach", &late]);
    }

    #[test]
    fn a_renovate_pull_request_with_a_failed_lock_update_stops_before_any_work() {
        let pr = |branch: &str| serde_json::json!({"pull_request": {"head": {"ref": branch}}});
        assert!(is_renovate_pull_request(&pr("renovate/all")));
        assert!(!is_renovate_pull_request(&pr("feature/x")));
        assert!(!is_renovate_pull_request(
            &serde_json::json!({"after": "a"})
        ));
        let failed = serde_json::json!([
            {"id": 3, "context": "ci / verify (pull_request)", "status": "pending"},
            {"id": 2, "context": "renovate/artifacts", "status": "failure"}
        ]);
        assert!(artifacts_failure_reason(&failed)
            .unwrap()
            .contains("renovate/artifacts failed"));
        // a later success of the same status wins over the earlier failure
        let healed = serde_json::json!([
            {"id": 5, "context": "renovate/artifacts", "status": "success"},
            {"id": 2, "context": "renovate/artifacts", "status": "failure"}
        ]);
        assert!(artifacts_failure_reason(&healed).is_none());
        assert!(artifacts_failure_reason(&serde_json::json!([])).is_none());
        assert!(artifacts_failure_reason(&serde_json::json!({"message": "not found"})).is_none());
    }

    #[test]
    fn an_exit_code_that_fits_no_status_byte_is_a_failure_never_a_pass() {
        assert_eq!(exit_byte(0), 0);
        assert_eq!(exit_byte(1), 1);
        assert_eq!(exit_byte(255), 255);
        // A crash on Windows: STATUS_ACCESS_VIOLATION as status.code() reports it.
        let crashed = 0xC000_0005_u32 as i32;
        assert_eq!(
            folded_exit("verify", CommandEnd::Code(crashed), "report", true).0,
            crashed
        );
        assert_eq!(exit_byte(crashed), 1);
        assert_eq!(exit_byte(-1), 1);
        assert_eq!(exit_byte(256), 1);
        // A signal past 127 gives a code past 255.
        let (code, reason) = folded_exit("verify", CommandEnd::Signal(200), "report", true);
        assert_eq!(exit_byte(code), 1);
        assert!(reason.is_some());
    }

    #[test]
    fn a_folded_portable_paths_check_never_hides_the_command_and_fails_only_in_enforce_mode() {
        let job = "verify";
        let cases: &[(CommandEnd, &str, bool, i32, Option<&str>)] = &[
            (CommandEnd::Code(0), "report", true, 0, None),
            // report mode never fails the job
            (CommandEnd::Code(0), "report", false, 0, None),
            (
                CommandEnd::Code(0),
                "enforce",
                false,
                1,
                Some(
                    "ccid job-run: the job's command passed; the portable-paths check failed in enforce mode",
                ),
            ),
            (CommandEnd::Code(0), "enforce", true, 0, None),
            // the job's own failure is the result
            (
                CommandEnd::Code(2),
                "report",
                true,
                2,
                Some("ccid job-run: the command of job verify exited with code 2"),
            ),
            (
                CommandEnd::Code(2),
                "enforce",
                false,
                2,
                Some("ccid job-run: the command of job verify exited with code 2"),
            ),
            (
                CommandEnd::Signal(9),
                "report",
                true,
                137,
                Some("ccid job-run: the command of job verify was killed by signal 9"),
            ),
            (
                CommandEnd::Signal(9),
                "enforce",
                false,
                137,
                Some("ccid job-run: the command of job verify was killed by signal 9"),
            ),
        ];
        for (command, mode, check_ok, code, reason) in cases {
            let (got_code, got_reason) = folded_exit(job, *command, mode, *check_ok);
            assert_eq!(got_code, *code, "{command:?} in {mode} mode");
            assert_eq!(got_reason.as_deref(), *reason, "{command:?} in {mode} mode");
            assert!(
                got_code == 0 || got_reason.is_some(),
                "every non-zero code comes with a reason: {command:?} in {mode} mode"
            );
        }
    }

    #[test]
    fn a_supervised_command_failure_line_names_the_job_and_its_end() {
        assert_eq!(command_failure_line("verify", CommandEnd::Code(0)), None);
        assert_eq!(
            command_failure_line("verify", CommandEnd::Code(7)).as_deref(),
            Some("ccid job-run: the command of job verify exited with code 7")
        );
        assert_eq!(
            command_failure_line("verify", CommandEnd::Signal(15)).as_deref(),
            Some("ccid job-run: the command of job verify was killed by signal 15")
        );
    }

    #[test]
    fn a_job_declares_whether_its_checkout_fetches_the_submodules() {
        let base = "schema = 1\nproject = \"demo\"\n\n[checks.test]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n[jobs.verify]\nscheduler = \"forgejo\"\nchecks = [\"test\"]\nworkflow = \"ci\"\ncommand = [\"ccid:run-declared-checks\"]\n";
        let default = crate::parse_manifest(base.as_bytes()).unwrap();
        let plan = jobs::plan_parsed(&default, "verify", None).unwrap();
        assert!(plan.submodules, "the default fetches them");
        assert!(
            !serde_json::to_string(&plan).unwrap().contains("submodules"),
            "the default leaves the inventory byte-identical"
        );
        let off = crate::parse_manifest(format!("{base}submodules = false\n").as_bytes()).unwrap();
        let plan = jobs::plan_parsed(&off, "verify", None).unwrap();
        assert!(!plan.submodules);
        assert!(serde_json::to_string(&plan)
            .unwrap()
            .contains("\"submodules\":false"));
    }

    fn fetch_key_plan() -> (tempfile::TempDir, jobs::Plan) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("ci.toml"),
            "schema = 1\nproject = 'demo'\n\
             known_hosts = [\"[git.example.test]:2222 ssh-rsa c3NoLXJzYSB0ZXN0\"]\n\
             [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
             [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
             command = ['ccid:run-declared-checks']\n\
             fetch_keys = ['READ_KEY', 'OTHER_KEY']\n",
        )
        .unwrap();
        let plan = jobs::plan(root.path(), Path::new("ci.toml"), "verify", None).unwrap();
        (root, plan)
    }

    #[test]
    fn fetch_tokens_become_cargos_own_variables_and_a_missing_secret_names_itself() {
        let plan = jobs::plan_parsed(
            &crate::parse_manifest(
                b"schema = 1\nproject = 'demo'\n[checks.test]\nkind = 'commands'\ncommands = [['true']]\n[jobs.verify]\nchecks = ['test']\nworkflow = 'ci'\ncommand = ['ccid:run-declared-checks']\nfetch_tokens = ['example-crates', 'other']\n",
            )
            .unwrap(),
            "verify",
            None,
        )
        .unwrap();
        let values: BTreeMap<String, String> = [
            (
                "CCID_FETCH_TOKEN_EXAMPLE_CRATES".to_owned(),
                " one \n".to_owned(),
            ),
            ("CCID_FETCH_TOKEN_OTHER".to_owned(), "two".to_owned()),
        ]
        .into();
        let tokens = fetch_token_values(&plan, &|name| values.get(name).cloned()).unwrap();
        assert_eq!(
            tokens,
            [
                (
                    "CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN".to_owned(),
                    "one".to_owned()
                ),
                ("CARGO_REGISTRIES_OTHER_TOKEN".to_owned(), "two".to_owned())
            ]
        );
        let error = fetch_token_values(&plan, &|name| {
            (name != "CCID_FETCH_TOKEN_OTHER")
                .then(|| values.get(name).cloned())
                .flatten()
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("CCID_FETCH_TOKEN_OTHER")
                && error.contains("CARGO_REGISTRIES_OTHER_TOKEN"),
            "{error}"
        );
        assert!(!error.contains("one") && !error.contains("two"));
    }

    #[test]
    fn a_cargo_configuration_that_runs_a_credential_program_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            refuse_credential_programs(dir.path()).is_ok(),
            "no configuration is fine"
        );
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        for (text, named) in [
            (
                "[registry]\nglobal-credential-providers = [\"cargo:token-from-stdout\", \"cargo:token\"]\n",
                "registry.global-credential-providers",
            ),
            (
                "[registries.x]\ncredential-process = \"/bin/evil\"\n",
                "registries.x.credential-process",
            ),
            ("[credential-alias]\nfoo = \"bar\"\n", "credential-alias"),
            ("include = [\"extra.toml\"]\n", "include"),
        ] {
            fs::write(dir.path().join(".cargo/config.toml"), text).unwrap();
            let error = refuse_credential_programs(dir.path())
                .unwrap_err()
                .to_string();
            assert!(error.contains(named), "{error}");
        }
        // cargo's own token provider runs no program: the usual registry configuration passes.
        fs::write(
            dir.path().join(".cargo/config.toml"),
            "[registries.x]\nindex = \"sparse+https://forge.example/api/packages/o/cargo/\"\ncredential-provider = [\"cargo:token\"]\n[net]\nretry = 2\n",
        )
        .unwrap();
        assert!(refuse_credential_programs(dir.path()).is_ok());
    }

    #[test]
    fn fetch_keys_become_private_files_and_a_strict_git_ssh_command() {
        use std::os::unix::fs::MetadataExt;
        let (_repo, plan) = fetch_key_plan();
        let base = tempfile::tempdir().unwrap();
        let values = BTreeMap::from([
            (
                "CCID_FETCH_KEY_READ_KEY".to_owned(),
                "dGVzdC1rZXktMQ==".to_owned(),
            ),
            (
                "CCID_FETCH_KEY_OTHER_KEY".to_owned(),
                "dGVzdC1rZXktMg==".to_owned(),
            ),
        ]);
        let command = prepare_fetch_keys(&plan, base.path(), &|name| values.get(name).cloned())
            .unwrap()
            .expect("a fetch command");
        let dir = fs::read_dir(base.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_dir())
            .unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        let known_hosts = dir.join("known_hosts");
        assert_eq!(
            fs::read_to_string(&known_hosts).unwrap(),
            "[git.example.test]:2222 ssh-rsa c3NoLXJzYSB0ZXN0\n"
        );
        assert_eq!(fs::metadata(&known_hosts).unwrap().mode() & 0o777, 0o600);
        let first = dir.join("READ_KEY.key");
        let second = dir.join("OTHER_KEY.key");
        for (path, expected) in [
            (&first, b"test-key-1".as_slice()),
            (&second, b"test-key-2".as_slice()),
        ] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
            assert_eq!(fs::read(path).unwrap(), expected);
        }
        let expected = format!(
            "ssh -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={} -i {} -i {}",
            shell_quote_path(&known_hosts),
            shell_quote_path(&first),
            shell_quote_path(&second)
        );
        assert_eq!(command, expected);
    }

    #[test]
    fn a_missing_or_empty_fetch_key_secret_fails_naming_it() {
        let (_repo, plan) = fetch_key_plan();
        let base = tempfile::tempdir().unwrap();
        for values in [
            BTreeMap::new(),
            BTreeMap::from([("CCID_FETCH_KEY_READ_KEY".to_owned(), String::new())]),
        ] {
            let error = prepare_fetch_keys(&plan, base.path(), &|name| values.get(name).cloned())
                .unwrap_err()
                .to_string();
            assert!(error.contains("READ_KEY"), "{error}");
            assert!(error.contains("missing or empty"), "{error}");
        }
        // The decoded directory is not left behind on a failure.
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
        // A malformed secret names the secret, never its value.
        let values = BTreeMap::from([(
            "CCID_FETCH_KEY_READ_KEY".to_owned(),
            "not-base64-secret-material".to_owned(),
        )]);
        let error = prepare_fetch_keys(&plan, base.path(), &|name| values.get(name).cloned())
            .unwrap_err()
            .to_string();
        assert!(error.contains("READ_KEY"), "{error}");
        assert!(!error.contains("secret-material"), "{error}");
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn submodule_update_uses_the_prepared_fetch_keys_only_when_declared() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().join("log");
        let script = format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"${{GIT_SSH_COMMAND-}}\" \"$*\" >> {}\nexit 0\n",
            log.display()
        );
        write_stub(&bin.join("git"), &script);
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join(".gitmodules"), "").unwrap();
        let mut pace = quick();
        pace.git = bin.join("git").into();

        let (_repo, plan) = fetch_key_plan();
        let base = tempfile::tempdir().unwrap();
        let values = BTreeMap::from([
            (
                "CCID_FETCH_KEY_READ_KEY".to_owned(),
                "dGVzdC1rZXktMQ==".to_owned(),
            ),
            (
                "CCID_FETCH_KEY_OTHER_KEY".to_owned(),
                "dGVzdC1rZXktMg==".to_owned(),
            ),
        ]);
        let command = prepare_fetch_keys(&plan, base.path(), &|name| values.get(name).cloned())
            .unwrap()
            .expect("a fetch command");
        checkout_submodules(&work, "tok", Some(&command), &pace).unwrap();

        let arguments = "-c http.extraHeader=Authorization: token tok submodule update --init --depth 1 --quiet";
        checkout_submodules(&work, "tok", None, &pace).unwrap();
        let calls: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| line.contains("submodule update"))
            .map(str::to_owned)
            .collect();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0], format!("{command}|{arguments}"));
        let inherited = std::env::var("GIT_SSH_COMMAND").unwrap_or_default();
        assert_eq!(
            calls[1],
            format!("{inherited}|{arguments}"),
            "without fetch_keys the submodule update keeps the environment it had"
        );

        let (_repo, no_keys) = {
            let root = tempfile::tempdir().unwrap();
            fs::write(
                root.path().join("ci.toml"),
                "schema = 1\nproject = 'demo'\n\
                 [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
                 [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
                 command = ['ccid:run-declared-checks']\n",
            )
            .unwrap();
            let plan = jobs::plan(root.path(), Path::new("ci.toml"), "verify", None).unwrap();
            (root, plan)
        };
        assert_eq!(prepare_job_fetch_keys(&no_keys).unwrap(), None);
    }

    /// Real Git fetches an ssh submodule through the prepared `GIT_SSH_COMMAND`: the
    /// command replaces `ssh` with a script that serves the local repository, so the
    /// test checks that Git actually routes the submodule through the keys and strict
    /// host-key options.
    #[cfg(unix)]
    #[test]
    fn git_fetches_an_ssh_submodule_through_the_prepared_fetch_keys() {
        let root = tempfile::tempdir().unwrap();
        let run = |dir: &Path, args: &[&str]| -> String {
            let output = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let sub = root.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        run(&sub, &["init", "--quiet", "-b", "main"]);
        fs::write(sub.join("sub.txt"), "submodule content\n").unwrap();
        run(&sub, &["add", "sub.txt"]);
        run(&sub, &["commit", "--quiet", "-m", "sub"]);
        let sub_sha = run(&sub, &["rev-parse", "HEAD"]);
        let bare = root.path().join("owner/sub.git");
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        run(
            root.path(),
            &["init", "--quiet", "--bare", bare.to_str().unwrap()],
        );
        run(&sub, &["push", "--quiet", bare.to_str().unwrap(), "main"]);

        let main = root.path().join("main");
        fs::create_dir_all(&main).unwrap();
        run(&main, &["init", "--quiet", "-b", "main"]);
        fs::write(
            main.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ssh://git@git.example.test:2222/owner/sub.git\n",
        )
        .unwrap();
        run(
            &main,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_sha},sub"),
            ],
        );
        run(&main, &["add", ".gitmodules"]);
        run(&main, &["commit", "--quiet", "-m", "main"]);

        let fake_bin = root.path().join("fake-bin");
        fs::create_dir_all(&fake_bin).unwrap();
        let ssh_log = root.path().join("ssh.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 -o|-i|-p) shift 2 ;;\n\
                 -*) shift ;;\n\
                 git-upload-pack|git-upload-archive) shift; break ;;\n\
                 *) shift ;;\n\
               esac\n\
             done\n\
             exec git-upload-pack {}\n",
            ssh_log.display(),
            shell_quote_path(&bare)
        );
        write_stub(&fake_bin.join("ssh"), &script);
        let git_wrapper = root.path().join("git-wrapper");
        let wrapper_script = format!(
            "#!/bin/sh\nPATH={}:$PATH\nexport PATH\nexport GIT_CONFIG_GLOBAL=/dev/null\nexport GIT_CONFIG_NOSYSTEM=1\nexec git \"$@\"\n",
            shell_quote_path(&fake_bin)
        );
        write_stub(&git_wrapper, &wrapper_script);
        let mut pace = quick();
        pace.git = git_wrapper.into();

        let (_repo, plan) = fetch_key_plan();
        let key_base = tempfile::tempdir().unwrap();
        let values = BTreeMap::from([
            (
                "CCID_FETCH_KEY_READ_KEY".to_owned(),
                "dGVzdC1rZXktMQ==".to_owned(),
            ),
            (
                "CCID_FETCH_KEY_OTHER_KEY".to_owned(),
                "dGVzdC1rZXktMg==".to_owned(),
            ),
        ]);
        let command = prepare_fetch_keys(&plan, key_base.path(), &|name| values.get(name).cloned())
            .unwrap()
            .expect("a fetch command");
        checkout_submodules(&main, "tok", Some(&command), &pace).unwrap();
        assert_eq!(
            fs::read_to_string(main.join("sub/sub.txt")).unwrap(),
            "submodule content\n"
        );
        let ssh_call = fs::read_to_string(&ssh_log).unwrap();
        assert!(
            ssh_call.contains("-o StrictHostKeyChecking=yes"),
            "{ssh_call}"
        );
        assert!(ssh_call.contains("READ_KEY.key"), "{ssh_call}");
    }

    /// Real Git in a slot that is reused: a submodule's address in `.gitmodules` changes, at the top and one
    /// level down, and the address the slot's configuration still holds no longer exists.
    #[cfg(unix)]
    #[test]
    fn a_reused_slot_fetches_a_renamed_submodule_from_its_new_address() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("gitconfig");
        fs::write(
            &config,
            "[user]\n\tname = t\n\temail = t@example.invalid\n[protocol \"file\"]\n\tallow = always\n",
        )
        .unwrap();
        let wrapper = root.path().join("git-wrapper");
        write_stub(
            &wrapper,
            &format!(
                "#!/bin/sh\nexport GIT_CONFIG_GLOBAL={}\nexport GIT_CONFIG_NOSYSTEM=1\nexec git \"$@\"\n",
                shell_quote_path(&config)
            ),
        );
        let run = |dir: &Path, args: &[&str]| {
            let output = Command::new(&wrapper)
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let commit = |name: &str, text: &str| {
            let dir = root.path().join(name);
            fs::write(dir.join("text"), text).unwrap();
            run(&dir, &["add", "text"]);
            run(&dir, &["commit", "--quiet", "-m", text]);
        };
        let create = |name: &str| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            run(&dir, &["init", "--quiet", "-b", "main"]);
            commit(name, "first");
        };
        // Points `parent`'s submodule `path` at `source`, whose head becomes the recorded commit.
        let point = |parent: &str, path: &str, source: &str| {
            let dir = root.path().join(parent);
            let source = root.path().join(source);
            let head = Command::new("git")
                .current_dir(&source)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            let head = String::from_utf8(head.stdout).unwrap();
            fs::write(
                dir.join(".gitmodules"),
                format!(
                    "[submodule \"{path}\"]\n\tpath = {path}\n\turl = file://{}\n",
                    source.display()
                ),
            )
            .unwrap();
            let entry = format!("160000,{},{path}", head.trim());
            run(&dir, &["update-index", "--add", "--cacheinfo", &entry]);
            run(&dir, &["add", ".gitmodules"]);
            run(&dir, &["commit", "--quiet", "-m", "point"]);
        };
        for name in ["leaf", "inner", "mid", "slot"] {
            create(name);
        }
        point("inner", "leaf", "leaf");
        point("mid", "inner", "inner");
        point("slot", "mid", "mid");
        let slot = root.path().join("slot");
        let mut pace = quick();
        pace.git = wrapper.clone().into();
        let text = |path: &str| fs::read_to_string(slot.join(path)).unwrap();
        checkout_submodules(&slot, "tok", None, &pace).unwrap();
        assert_eq!(text("mid/inner/leaf/text"), "first");

        // Each repository is renamed in turn, the deepest first, and each parent names the new address.
        let rename = |from: &str, to: &str| {
            fs::rename(root.path().join(from), root.path().join(to)).unwrap();
        };
        rename("leaf", "leaf2");
        commit("leaf2", "second");
        point("inner", "leaf", "leaf2");
        point("mid", "inner", "inner");
        point("slot", "mid", "mid");
        checkout_submodules(&slot, "tok", None, &pace).unwrap();
        assert_eq!(text("mid/inner/leaf/text"), "second");

        rename("mid", "mid2");
        commit("mid2", "second");
        point("slot", "mid", "mid2");
        checkout_submodules(&slot, "tok", None, &pace).unwrap();
        assert_eq!(text("mid/text"), "second");
    }

    #[test]
    fn fetch_key_variables_are_removed_from_the_command_environment() {
        let mut command = Command::new("sh");
        command
            .args(["-c", "env"])
            .env("CCID_FETCH_KEY_TEST", "secret")
            .env("CCID_FETCH_KEY_OTHER", "secret")
            .env("KEEP_ME", "yes");
        let mut extra = BTreeMap::new();
        extra.insert("CCID_FETCH_KEY_EXTRA".to_owned(), "secret".to_owned());
        extra.insert("KEEP_EXTRA".to_owned(), "yes".to_owned());
        remove_fetch_key_variables(&mut command, &extra);
        let output = command.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(!text.contains("CCID_FETCH_KEY_"), "{text}");
        assert!(text.contains("KEEP_ME=yes"), "{text}");
    }
}
