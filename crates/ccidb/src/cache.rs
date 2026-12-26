//! Cache ownership and freshness for verified, disposable archive sources.
use super::*;
use serde::Serialize;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{Read, Write},
    path::PathBuf,
    process::Command,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

/// Name the operation and path in a filesystem error, so a bare OS error
/// from CI carries the path it failed on.
fn at<T>(result: io::Result<T>, operation: &str, path: &Path) -> Result<T> {
    result.map_err(|error| failure(format!("cannot {operation} {}: {error}", path.display())))
}

/// Name both paths in a filesystem error, for a copy from one path to another.
fn at2<T>(result: io::Result<T>, operation: &str, from: &Path, to: &Path) -> Result<T> {
    result.map_err(|error| {
        failure(format!(
            "cannot {operation} {} to {}: {error}",
            from.display(),
            to.display()
        ))
    })
}

pub fn repository_identity(root: &Path, env: &Environment, archive: bool) -> Result<String> {
    if archive
        && ![
            "CARGO_HOME",
            "CI_CACHE_ROOT",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_TARGET_DIR",
        ]
        .iter()
        .any(|name| value(env, name).is_some())
    {
        return Err(failure("Archive checks require an explicit persistent CARGO_HOME or target-cache root; per-job HOME is not a cache"));
    }
    if let Some(url) = value(env, "CI_REPOSITORY_URL") {
        return canonical_repository(&url);
    }
    if archive {
        return Err(failure(
            "Archive checks require canonical CI_REPOSITORY_URL",
        ));
    }
    let origin = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(root)
        .output();
    if let Ok(output) = origin {
        if output.status.success() {
            return canonical_repository(std::str::from_utf8(&output.stdout)?.trim());
        }
    }
    // A local directory without an origin never shares a manifest-slug cache.
    Ok(format!("local:{}", root.display()))
}

pub fn canonical_repository(url: &str) -> Result<String> {
    let location = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        rest.to_owned()
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        rest.rsplit_once('@')
            .map_or(rest, |(_, path)| path)
            .to_owned()
    } else if let Some((host, path)) = url.strip_prefix("git@").and_then(|v| v.split_once(':')) {
        format!("{host}/{path}")
    } else {
        return Err(failure(
            "Repository identity requires an HTTP(S) or SSH forge URL",
        ));
    };
    let location = location.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<_> = location.split('/').collect();
    if parts.len() < 3
        || parts.iter().any(|part| {
            part.is_empty()
                || *part == "."
                || *part == ".."
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
        })
    {
        return Err(failure("Repository identity must contain a plain forge host and repository path, without credentials"));
    }
    Ok(format!(
        "{}/{}",
        parts[0].to_ascii_lowercase(),
        parts[1..].join("/")
    ))
}

pub fn target_directory(root: &Path, identity: &str, env: &Environment) -> Result<PathBuf> {
    let explicit = value(env, "CARGO_TARGET_DIR").or_else(|| value(env, "CARGO_BUILD_TARGET_DIR"));
    let path = if let Some(path) = explicit {
        PathBuf::from(path)
    } else {
        let base =
            if let Some(path) = value(env, "CI_CACHE_ROOT").or_else(|| value(env, "CARGO_HOME")) {
                PathBuf::from(path)
            } else {
                PathBuf::from(
                    value(env, "HOME")
                        .or_else(|| value(env, "USERPROFILE"))
                        .ok_or_else(|| failure("Set CARGO_HOME or an explicit CARGO_TARGET_DIR"))?,
                )
                .join(".cargo")
            };
        let readable: String = identity
            .rsplit('/')
            .next()
            .unwrap_or("local")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "_.-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .take(48)
            .collect();
        let digest = format!("{:x}", Sha256::digest(identity.as_bytes()));
        base.join("targets").join(format!("{readable}-{digest}"))
    };
    Ok(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

/// The canonical target directory and its (not yet locked) `.ccid/lock`, both created when absent.
fn target_lock_file(target: &Path) -> Result<(PathBuf, File)> {
    fs::create_dir_all(target)?;
    let target = target.canonicalize()?;
    let metadata = target.join(".ccid");
    fs::create_dir_all(&metadata)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(metadata.join("lock"))?;
    Ok((target, lock))
}

/// Where Linux names this boot. macOS and Windows have no such file: no mark is kept there.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// A held target directory. While it is held, `.ccid/boot` says which boot the build in it began in; the
/// mark goes with the lock, however the job ends. A mark of an earlier boot that is still there therefore
/// names a build the machine cut off (crash, power loss): its files can have their length and hold only
/// zero bytes, and Cargo, which compares times, would take them as finished on every later run.
#[derive(Debug)]
pub struct TargetLock {
    // Declared before the lock: the mark is removed while the directory is still ours.
    _mark: Option<BootMark>,
    _lock: File,
    aside: PathBuf,
}

#[derive(Debug)]
struct BootMark(PathBuf);

impl Drop for BootMark {
    fn drop(&mut self) {
        // A mark that stays costs one fresh build after the next boot, nothing else.
        let _ = fs::remove_file(&self.0);
    }
}

impl TargetLock {
    /// The holder succeeded: whatever an earlier cut-off build left aside is not needed any more.
    pub fn succeeded(&self) {
        if self.aside.exists() {
            if let Err(error) = remove_owned_tree(&self.aside) {
                event(
                    serde_json::json!({"event":"target-cut-off-kept","path":self.aside,"error":error.to_string()}),
                );
            }
        }
    }
}

/// Files Cargo keeps at the top of a build directory. It writes `CACHEDIR.TAG` only into a directory it
/// creates itself, which one that ccid locked first is not.
const CARGO_FILES: [&str; 2] = [".rustc_info.json", "CACHEDIR.TAG"];

/// Below `.ccid`: one mark for each proving run whose build may hold something made from a placeholder.
const UNPROVEN: &str = "unproven";

/// Below `.ccid`: one file for each toolchain that has built here, named by the digest of its `rustc -vV`.
const TOOLCHAINS: &str = "toolchains";

/// Say that what is built in the held `target` from now on is not to be used, until the returned file is
/// removed. A proving run compiles placeholders, and Cargo would take the result as finished where a macro
/// read one without telling the compiler. The mark stays when the run is killed.
pub fn mark_unproven(target: &Path) -> Result<PathBuf> {
    let folder = target.join(".ccid").join(UNPROVEN);
    at(fs::create_dir_all(&folder), "create", &folder)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH);
    let nanos = stamp.map_or(0, |time| time.as_nanos());
    let mark = folder.join(format!("{}-{nanos}", std::process::id()));
    at(fs::write(&mark, ""), "write", &mark)?;
    Ok(mark)
}

/// Remove what proving runs built that did not take their mark back ([`mark_unproven`]): every file that
/// changed since the oldest mark. The time is that of the inode, which no program can set back. Where a link
/// leads out of the directory everything is set aside: what was built behind it is not ours to remove, and a
/// single link that is gone, in what a build script made, is not made again.
#[cfg(unix)]
fn remove_unproven(target: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let changed = |path: &Path| -> Result<(i64, i64)> {
        let metadata = at(fs::symlink_metadata(path), "inspect", path)?;
        Ok((metadata.ctime(), metadata.ctime_nsec()))
    };
    fn remove(
        folder: &Path,
        since: (i64, i64),
        changed: &dyn Fn(&Path) -> Result<(i64, i64)>,
        leads_out: &dyn Fn(&Path) -> bool,
    ) -> Result<u64> {
        let mut removed = 0;
        for entry in at(fs::read_dir(folder), "read", folder)? {
            let entry = at(entry, "read", folder)?;
            let path = entry.path();
            if entry.file_name() == ".ccid" {
                continue;
            }
            let kind = at(entry.file_type(), "inspect", &path)?;
            if kind.is_symlink() && leads_out(&path) {
                return Err(failure(format!("{} is a link out of it", path.display())));
            }
            if kind.is_dir() {
                let within = remove(&path, since, changed, leads_out)?;
                removed += within;
                // The compiler's incremental state of a unit is one whole.
                if within > 0 && folder.ends_with("incremental") {
                    at(remove_owned_tree(&path), "remove", &path)?;
                }
            } else if changed(&path)? >= since {
                at(fs::remove_file(&path), "remove", &path)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
    let folder = target.join(".ccid").join(UNPROVEN);
    let mut marks = Vec::new();
    match fs::read_dir(&folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => {
            for entry in at(entries, "read", &folder)? {
                let mark = at(entry, "read", &folder)?.path();
                marks.push((changed(&mark)?, mark));
            }
        }
    }
    let Some(since) = marks.iter().map(|(time, _)| *time).min() else {
        return Ok(());
    };
    // A link to one unchanged file outside, a library of the system, is no such way.
    let leads_out = |link: &Path| {
        let Ok(end) = link.canonicalize() else {
            return true;
        };
        !end.starts_with(target)
            && (end.is_dir() || changed(&end).map_or(true, |time| time >= since))
    };
    let typescript = target.join(".ccid/typescript");
    let removed = remove(target, since, &changed, &leads_out).and_then(|products| {
        Ok(products
            + if typescript.exists() {
                remove(&typescript, since, &changed, &leads_out)?
            } else {
                0
            })
    });
    let removed = match removed {
        Ok(removed) => removed.to_string(),
        // Half removed is not removed: nothing that is here may be used.
        Err(error) => {
            set_aside(target, &target.join(".ccid/cut-off"))?;
            format!("all: {error}")
        }
    };
    event(serde_json::json!({
        "event": "target-unproven",
        "target_directory": target,
        "removed": removed,
        "reason": "a proving run that proved nothing had built here",
    }));
    for (_, mark) in marks {
        at(fs::remove_file(&mark), "remove", &mark)?;
    }
    Ok(())
}

/// Where the files' own times cannot be read no proving run was made.
#[cfg(not(unix))]
fn remove_unproven(_target: &Path) -> Result<()> {
    Ok(())
}

/// The toolchain a check at `root` builds with, as `rustc -vV` says it. `None`: git tracks no `Cargo.toml`
/// there, so nothing is built in the target directory.
pub fn toolchain(root: &Path, environment: &Environment) -> Option<String> {
    let tracked = git(root, &["ls-files", "--", ":(glob)**/Cargo.toml"]);
    if tracked.is_ok_and(|names| names.trim().is_empty()) {
        return None;
    }
    let output = Command::new("rustc")
        .arg("-vV")
        .current_dir(root)
        .env_clear()
        .envs(environment)
        .output();
    Some(output.map_or_else(
        |_| String::new(),
        |output| String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

fn toolchain_file(target: &Path, toolchain: &str) -> PathBuf {
    let digest = format!("{:x}", Sha256::digest(toolchain.as_bytes()));
    target.join(".ccid").join(TOOLCHAINS).join(digest)
}

/// Whether something was built in `target`: a folder for a profile or a platform is there. The files Cargo
/// keeps beside them come with a mere `cargo metadata`.
fn holds_a_build(target: &Path) -> bool {
    fs::read_dir(target).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_name() != ".ccid" && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
    })
}

/// Whether the held `target` holds a build and this toolchain has passed there ([`remember_toolchain`]).
pub fn built_with(target: &Path, toolchain: &str) -> bool {
    toolchain_file(target, toolchain).is_file() && holds_a_build(target)
}

/// A run in the held `target` has passed. It counts when something was built there: a check that compiles
/// nothing, or in a folder of its own, leaves this one empty.
pub fn remember_toolchain(target: &Path, toolchain: &str) -> Result<()> {
    let file = toolchain_file(target, toolchain);
    if file.is_file() || !holds_a_build(target) {
        return Ok(());
    }
    let folder = target.join(".ccid").join(TOOLCHAINS);
    at(fs::create_dir_all(&folder), "create", &folder)?;
    at(fs::write(&file, toolchain), "write", &file)
}

/// Take over a locked target directory: remove what an unproven run built, set aside what a cut-off build of
/// an earlier boot left, then mark this boot.
fn take_target(target: &Path, lock: File) -> Result<TargetLock> {
    remove_unproven(target)?;
    let metadata = target.join(".ccid");
    let aside = metadata.join("cut-off");
    let mark = metadata.join("boot");
    let boot = fs::read_to_string(BOOT_ID).ok();
    let Some(boot) = boot.as_deref().map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(TargetLock {
            _mark: None,
            _lock: lock,
            aside,
        });
    };
    let earlier = match fs::read(&mark) {
        // The crash can leave the mark itself empty or zeroed: anything but this boot is an earlier one.
        Ok(held) => held != boot.as_bytes(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return at(Err(error), "read", &mark),
    };
    // Only a directory Cargo has built in is ever moved: a caller may name one that holds other things.
    if earlier && CARGO_FILES.iter().any(|name| target.join(name).exists()) {
        set_aside(target, &aside)?;
        event(
            serde_json::json!({"event":"target-cut-off","target_directory":target,"reason":"a build of an earlier boot never ended and its files may be empty: set aside, building fresh"}),
        );
    }
    at(fs::write(&mark, boot), "write", &mark)?;
    Ok(TargetLock {
        _mark: Some(BootMark(mark)),
        _lock: lock,
        aside,
    })
}

/// Move every build product below `aside`; the lock and the other state of `.ccid` stay where they are.
fn set_aside(target: &Path, aside: &Path) -> Result<()> {
    if aside.exists() {
        at(remove_owned_tree(aside), "remove", aside)?;
    }
    at(fs::create_dir(aside), "create", aside)?;
    let mut products = Vec::new();
    for entry in at(fs::read_dir(target), "read", target)? {
        let entry = at(entry, "read", target)?;
        if entry.file_name() != ".ccid" {
            products.push((entry.path(), aside.join(entry.file_name())));
        }
    }
    // The TypeScript build state and the records of what was built, from which sources and with which toolchain,
    // are products too.
    for name in ["typescript", "source-state.json", TOOLCHAINS] {
        let from = target.join(".ccid").join(name);
        if from.exists() {
            products.push((from, aside.join(format!("ccid-{name}"))));
        }
    }
    // Cargo's own files last: while one is there, an interrupted move is taken up again.
    products.sort_by_key(|(from, _)| CARGO_FILES.iter().any(|n| from.ends_with(n)));
    for (from, to) in products {
        let moved = match fs::rename(&from, &to) {
            // Moving a directory rewrites its `..`: a read-only one a job left has to be writable for that.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                writable_for_owner(&from);
                fs::rename(&from, &to)
            }
            result => result,
        };
        at2(moved, "move", &from, &to)?;
    }
    Ok(())
}

/// Instance `n` of a derived target directory: instance 0 is the directory itself (the only one
/// before instances existed, so its compiled state carries over), instance `n` is `<directory>.<n>`
/// beside it. A derived directory ends in a 64-hex digest, so no instance name is another
/// repository's directory.
pub(crate) fn target_instance(base: &Path, instance: usize) -> PathBuf {
    if instance == 0 {
        return base.to_owned();
    }
    let mut name = base.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{instance}"));
    base.with_file_name(name)
}

/// The derived target directory of a repository, taken by one check at a time: the first instance
/// that no other check holds, in order, so a lone check always gets instance 0 (the warmest) and
/// concurrent checks of one repository get one each instead of waiting. An instance that does not
/// exist yet is created, so there is always a free one: the number of instances is the largest
/// number of checks of the repository that ever ran at once on this cache root. Nothing here removes
/// an instance. Its compiled state is its own (Cargo locks a build directory for one build); the
/// compile cache restores what another instance compiled, its keys name no target path. Taking an instance stamps its `.ccid/lock` mtime.
pub fn lock_target_pool(base: &Path) -> Result<(PathBuf, TargetLock, usize)> {
    let mut instance = 0;
    loop {
        let (target, lock) = target_lock_file(&target_instance(base, instance))?;
        match lock.try_lock() {
            Ok(()) => {
                // The last-use stamp: the mtime of the lock file. A directory that was only read (everything cached) writes nothing else, and the
                // host's sweep of unused target directories (infra tools/runner-dispatch/ci-target-gc) reads this to tell it from an abandoned one.
                let _ = lock.set_modified(SystemTime::now());
                let lock = take_target(&target, lock)?;
                return Ok((target, lock, instance));
            }
            Err(TryLockError::WouldBlock) => instance += 1,
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// A target directory the caller named (`CARGO_TARGET_DIR`): exactly that directory, waiting for
/// another holder up to `overall_deadline`.
pub fn lock_target(target: &Path, overall_deadline: Instant) -> Result<(PathBuf, TargetLock)> {
    let (target, lock) = target_lock_file(target)?;
    // The wait is bounded by the check's own deadline, not by a fixed minute: another run of the same repository (a queue batch beside a push) holds this lock for as long as its
    // check runs (a Nix evaluation takes minutes), and giving up after 60 s made the later run red for a collision, not for a fault (infra shadow run, 2026-11-14).
    let lock_deadline = overall_deadline;
    loop {
        match lock.try_lock() {
            Ok(()) => {
                let lock = take_target(&target, lock)?;
                return Ok((target, lock));
            }
            Err(TryLockError::WouldBlock)
                if Instant::now() < lock_deadline && !INTERRUPTED.load(Ordering::SeqCst) =>
            {
                thread::sleep(Duration::from_millis(100))
            }
            Err(TryLockError::WouldBlock) => {
                return Err(failure(
                    "Target cache is in use or check interrupted; no duplicate work started",
                ))
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// A Unix socket path (`sockaddr_un.sun_path`) holds 108 bytes including the
/// terminating NUL, so 107 bytes of path.
#[cfg(unix)]
const SUN_PATH_MAX: usize = 107;
/// Room a checked program keeps below its scratch root for its own socket
/// paths (a `/` plus nested directories and the socket file name).
#[cfg(unix)]
const SOCKET_SUFFIX_BUDGET: usize = 64;
/// Length of the per-job leaf `ccid-job-` plus six random characters.
#[cfg(unix)]
const JOB_LEAF_LEN: usize = "ccid-job-".len() + 6;
/// A scratch root the platform provides (a short owner-only directory on a
/// path whose ancestors nobody else can write). It is a candidate only while
/// it passes the hygiene rules below; ccid creates it, owner-only, when absent.
#[cfg(unix)]
const SCRATCH_ROOT_ENV: &str = "CCID_SCRATCH_ROOT";

/// Whether a job directory directly below a root of `root_len` bytes leaves
/// [`SOCKET_SUFFIX_BUDGET`] bytes for a checked program's socket paths.
#[cfg(unix)]
fn fits_socket_budget(root_len: usize) -> bool {
    root_len + 1 + JOB_LEAF_LEN + SOCKET_SUFFIX_BUDGET <= SUN_PATH_MAX
}

/// A place a job scratch directory could live and the reason it was not used.
#[cfg(unix)]
struct Rejected {
    source: &'static str,
    path: PathBuf,
    reason: String,
}

/// Where the job scratch landed. `hygienic` is false only when no candidate
/// passed both rules and the pre-hygiene behaviour had to be used.
#[cfg(unix)]
struct ScratchChoice {
    source: &'static str,
    hygienic: bool,
    rejected: Vec<Rejected>,
}

/// A per-job runtime directory (sockets, locks) for the `kache` compiler cache. Only when the job's `RUSTC_WRAPPER` is
/// `kache` and the job did not name `KACHE_RUNTIME_DIR` itself: the directory lives in the job's scratch root, which is
/// owner-only and short enough for Unix socket paths, and disappears with the job. Returns the directory when it was set.
pub fn prepare_kache_runtime(env: &mut Environment, scratch: &Path) -> Option<PathBuf> {
    let wrapper = value(env, "RUSTC_WRAPPER")?;
    if Path::new(&wrapper)
        .file_name()
        .and_then(|name| name.to_str())
        != Some("kache")
        || value(env, "KACHE_RUNTIME_DIR").is_some()
    {
        return None;
    }
    let directory = scratch.join("kache-run");
    fs::create_dir_all(&directory).ok()?;
    set(env, "KACHE_RUNTIME_DIR", directory.as_os_str());
    Some(directory)
}

/// `CCID_RUSTUP_HOME` and `CCID_CARGO_HOME` (named by the runner) replace `RUSTUP_HOME` and `CARGO_HOME` for everything ccid runs. Absent or empty: nothing changes.
pub fn apply_canonical_rust_homes(env: &mut Environment) {
    for (from, to) in [
        ("CCID_RUSTUP_HOME", "RUSTUP_HOME"),
        ("CCID_CARGO_HOME", "CARGO_HOME"),
    ] {
        if let Some(path) = value(env, from).filter(|path| !path.is_empty()) {
            set(env, to, path);
        }
    }
}

/// `CARGO_INCREMENTAL` for a cargo check: 1 for every target, unless the job sets `CARGO_INCREMENTAL` itself (`None`).
///
/// Incremental compilation stays on everywhere, CI included. A forge job runs with `CI=true`, and Cargo then
/// builds the workspace members (PATH crates) non-incrementally even when the profile says `incremental = true`. The
/// setting is part of the unit's `-C metadata`, so a CI build of a PATH crate never had the key of the same
/// crate built in a lane. `CARGO_INCREMENTAL=1` in the environment wins over both the CI default and the profile, so
/// lanes and CI key PATH crates alike. Measured with a test binary: lane `-C metadata` 32f89583; CI=true alone 97031b36;
/// CI=true with CARGO_INCREMENTAL=1 32f89583. A compile cache that strips `-C incremental` from its key (kache) still
/// caches these units. A fresh or seeded target gets the same value; its incremental state just goes unused. ccid never
/// removes incremental state (build caches are never deleted to free space). Dependencies from registries and git stay
/// non-incremental either way (Cargo applies it to workspace members only).
pub fn incremental_default(env: &Environment) -> Option<&'static str> {
    if value(env, "CARGO_INCREMENTAL").is_some() {
        return None;
    }
    Some("1")
}

/// Per-job scratch directory; exports it as `TMPDIR` to the checked programs.
///
/// The scratch path never enters a cache key (`TMPDIR` and `RUNNER_TEMP` are
/// refused in `cache_env`), so where it lives is free to change. Two hygiene
/// rules decide where, because checked programs bind Unix sockets and keep
/// private state below `TMPDIR`:
///
/// 1. the root plus a job directory and [`SOCKET_SUFFIX_BUDGET`] bytes stays
///    within `sun_path`;
/// 2. the root is an owner-only directory (0700; so is each job directory
///    in it) and none of its ancestors is
///    writable by group or others (Arti's `fs-mistrust` refuses state below
///    a world-writable ancestor such as `/tmp`) or owned by anyone but root
///    and this user.
///
/// Candidates are tried in order and the first that passes both is used: the
/// platform-provided `CCID_SCRATCH_ROOT`, `XDG_RUNTIME_DIR`, the inherited
/// `TMPDIR`, then the short per-user base `/tmp/c<uid>`. When none passes the
/// scratch degrades to the earlier behaviour (the inherited `TMPDIR` while it
/// leaves socket room, else the short base, else the inherited parent), never
/// fails. The decision and every rejection are logged as a `scratch-root`
/// event.
pub fn scratch(env: &mut Environment) -> Result<tempfile::TempDir> {
    scratch_with_short_base(env, Path::new("/tmp"), true)
}

/// [`scratch`] without the `scratch-root` event, for a command whose standard output is one
/// machine-readable line (`ccid float`).
pub fn quiet_scratch(env: &mut Environment) -> Result<tempfile::TempDir> {
    scratch_with_short_base(env, Path::new("/tmp"), false)
}

fn scratch_with_short_base(
    env: &mut Environment,
    short_parent: &Path,
    log: bool,
) -> Result<tempfile::TempDir> {
    #[cfg(unix)]
    {
        let (scratch, choice) = choose_scratch(env, short_parent, Path::new("/"))?;
        if log {
            log_scratch_choice(scratch.path(), &choice);
        }
        Ok(scratch)
    }
    #[cfg(not(unix))]
    {
        let _ = (short_parent, log);
        let parent = scratch_parent(env)?;
        scratch_in(env, parent)
    }
}

/// The selection behind [`scratch`]. `boundary` is the topmost ancestor whose
/// hygiene is examined (production passes `/`, so every ancestor counts).
#[cfg(unix)]
fn choose_scratch(
    env: &mut Environment,
    short_parent: &Path,
    boundary: &Path,
) -> Result<(tempfile::TempDir, ScratchChoice)> {
    let parent = scratch_parent(env)?;
    let mut rejected = Vec::new();
    let mut chosen = None;
    if let Some(root) = value(env, SCRATCH_ROOT_ENV).filter(|root| !root.is_empty()) {
        chosen = try_root(SCRATCH_ROOT_ENV, root.into(), true, boundary, &mut rejected)
            .map(|scratch| (SCRATCH_ROOT_ENV, scratch));
    }
    if chosen.is_none() {
        if let Some(runtime) = value(env, "XDG_RUNTIME_DIR").filter(|root| !root.is_empty()) {
            chosen = try_root(
                "XDG_RUNTIME_DIR",
                runtime.into(),
                false,
                boundary,
                &mut rejected,
            )
            .map(|scratch| ("XDG_RUNTIME_DIR", scratch));
        }
    }
    if chosen.is_none() {
        chosen = try_root(
            "inherited TMPDIR",
            parent.clone(),
            false,
            boundary,
            &mut rejected,
        )
        .map(|scratch| ("inherited TMPDIR", scratch));
    }
    if chosen.is_none() {
        match short_base(short_parent) {
            Some(base) => {
                chosen = try_root("short base", base, false, boundary, &mut rejected)
                    .map(|scratch| ("short base", scratch));
            }
            None => rejected.push(Rejected {
                source: "short base",
                path: short_parent.join(format!("c{}", rustix::process::geteuid().as_raw())),
                reason: "not creatable as an owner-only real directory".into(),
            }),
        }
    }
    if let Some((source, scratch)) = chosen {
        set(env, "TMPDIR", scratch.path().as_os_str());
        return Ok((
            scratch,
            ScratchChoice {
                source,
                hygienic: true,
                rejected,
            },
        ));
    }
    // No candidate passes both rules: keep the earlier behaviour, never fail.
    if !fits_socket_budget(parent.as_os_str().len()) {
        if let Some(scratch) = short_base(short_parent).and_then(|base| job_scratch_in(&base).ok())
        {
            set(env, "TMPDIR", scratch.path().as_os_str());
            return Ok((
                scratch,
                ScratchChoice {
                    source: "short base",
                    hygienic: false,
                    rejected,
                },
            ));
        }
    }
    let scratch = scratch_in(env, parent)?;
    Ok((
        scratch,
        ScratchChoice {
            source: "inherited TMPDIR",
            hygienic: false,
            rejected,
        },
    ))
}

#[cfg(unix)]
fn try_root(
    source: &'static str,
    path: PathBuf,
    create: bool,
    boundary: &Path,
    rejected: &mut Vec<Rejected>,
) -> Option<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    // The job directory is owner-only as well, whatever the umask says.
    let outcome = vet_scratch_root(&path, create, boundary).and_then(|root| {
        job_scratch_in(&root)
            .and_then(|scratch| {
                fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o700))?;
                Ok(scratch)
            })
            .map_err(|error| format!("job directory not creatable: {error}"))
    });
    match outcome {
        Ok(scratch) => Some(scratch),
        Err(reason) => {
            rejected.push(Rejected {
                source,
                path,
                reason,
            });
            None
        }
    }
}

/// Check both hygiene rules for `candidate` and return its resolved path. With
/// `create` an absent root is created owner-only (one level, never recursive).
/// Ancestors are checked on the resolved path, so a link cannot smuggle a
/// scratch below a directory the chain never examined, up to `boundary`.
#[cfg(unix)]
fn vet_scratch_root(
    candidate: &Path,
    create: bool,
    boundary: &Path,
) -> std::result::Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if !candidate.is_absolute() {
        return Err("not an absolute path".into());
    }
    let uid = rustix::process::geteuid().as_raw();
    if create {
        match fs::DirBuilder::new().mode(0o700).create(candidate) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(format!("not creatable: {error}")),
        }
    }
    let root = fs::canonicalize(candidate).map_err(|error| format!("not resolvable: {error}"))?;
    let meta = fs::metadata(&root).map_err(|error| format!("not readable: {error}"))?;
    if !meta.is_dir() {
        return Err("not a directory".into());
    }
    if meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "root is not owner-only: mode {:04o}, owner uid {} (want 0700, uid {uid})",
            meta.mode() & 0o7777,
            meta.uid()
        ));
    }
    let widest = root.as_os_str().len() + 1 + JOB_LEAF_LEN + SOCKET_SUFFIX_BUDGET;
    if !fits_socket_budget(root.as_os_str().len()) {
        return Err(format!(
            "too long for Unix sockets: {widest} bytes with a job directory and a \
             {SOCKET_SUFFIX_BUDGET}-byte suffix, limit {SUN_PATH_MAX}"
        ));
    }
    for ancestor in root.ancestors().skip(1) {
        let meta = fs::metadata(ancestor)
            .map_err(|error| format!("ancestor {} not readable: {error}", ancestor.display()))?;
        if meta.uid() != 0 && meta.uid() != uid {
            return Err(format!(
                "ancestor {} is owned by uid {}, neither root nor uid {uid}",
                ancestor.display(),
                meta.uid()
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(format!(
                "ancestor {} is writable by group or others (mode {:04o})",
                ancestor.display(),
                meta.mode() & 0o7777
            ));
        }
        if ancestor == boundary {
            break;
        }
    }
    Ok(root)
}

#[cfg(unix)]
fn log_scratch_choice(scratch: &Path, choice: &ScratchChoice) {
    let rejected: Vec<serde_json::Value> = choice
        .rejected
        .iter()
        .map(|other| {
            json!({
                "source": other.source,
                "path": other.path.display().to_string(),
                "reason": other.reason,
            })
        })
        .collect();
    event(json!({
        "event": "scratch-root",
        "path": scratch.display().to_string(),
        "source": choice.source,
        "hygienic": choice.hygienic,
        "rejected": rejected,
    }));
}

fn scratch_parent(env: &Environment) -> Result<PathBuf> {
    let parent = value(env, "TMPDIR").map(PathBuf::from).unwrap_or_else(|| {
        #[cfg(unix)]
        {
            PathBuf::from("/tmp")
        }
        #[cfg(not(unix))]
        {
            std::env::temp_dir()
        }
    });
    if parent.as_os_str().is_empty() {
        return Err(failure("Temporary-directory parent must not be empty"));
    }
    Ok(parent)
}

fn job_scratch_in(parent: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("ccid-job-")
        .tempdir_in(parent)
}

fn scratch_in(env: &mut Environment, parent: PathBuf) -> Result<tempfile::TempDir> {
    let scratch = job_scratch_in(&parent)?;
    set(env, "TMPDIR", scratch.path().as_os_str());
    #[cfg(windows)]
    for name in ["TEMP", "TMP"] {
        set(env, name, scratch.path().as_os_str());
    }
    Ok(scratch)
}

/// The short per-user base `<parent>/c<uid>`. It is created owner-only; an
/// existing path is accepted only as a real directory (never a link) owned by
/// this user without group or other access. Anything else, or an unwritable
/// parent, returns `None` and the caller degrades to the inherited `TMPDIR`.
#[cfg(unix)]
fn short_base(parent: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = rustix::process::geteuid().as_raw();
    let base = parent.join(format!("c{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&base) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(_) => return None,
    }
    let meta = fs::symlink_metadata(&base).ok()?;
    (meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0).then_some(base)
}

/// Make `root` absent and `marker` a valid ownership marker, so the caller creates `root` afresh. A disposable
/// directory ccid owns in the target cache (the stable source, the stable scratch) never stops a check: an entry
/// ccid cannot prove it owns (no marker, a foreign or half-written marker, a link or file in the directory's place),
/// or an owned directory it cannot remove, is moved aside beside it (`<name>.aside-<nanoseconds>`), never deleted on
/// the spot: the move is logged with both paths, and the entry is kept for [`ASIDE_KEPT_FOR`], then pruned.
fn fresh_owned_directory(root: &Path, marker: &Path, owner: &[u8]) -> Result<()> {
    prune_asides(root);
    prune_asides(marker);
    let owned = fs::symlink_metadata(marker).is_ok_and(|meta| meta.is_file())
        && fs::read(marker).is_ok_and(|bytes| bytes == owner);
    if !owned {
        if fs::symlink_metadata(marker).is_ok() {
            move_aside(marker, "not a valid ownership marker")?;
        }
        if fs::symlink_metadata(root).is_ok() {
            move_aside(root, "no valid ownership marker beside it")?;
        }
        let mut file = at(
            OpenOptions::new().write(true).create_new(true).open(marker),
            "create",
            marker,
        )?;
        at(file.write_all(owner), "write", marker)?;
    }
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => {
            if let Err(error) = remove_owned_tree(root) {
                // Whatever is left could not be removed even writable: set it aside.
                move_aside(root, &format!("cannot remove it: {error}"))?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Ok(_) => move_aside(root, "a link or file in the directory's place")?,
        Err(error) => {
            return Err(failure(format!(
                "cannot inspect {}: {error}",
                root.display()
            )))
        }
    }
    Ok(())
}

/// How long an entry set aside is kept: it is only evidence of a fault (the moved-aside event names it), so it is
/// pruned by age, never by size.
const ASIDE_KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(3 * 24 * 60 * 60);

/// Remove the entries [`move_aside`] set aside beside `path` (`<name>.aside-<nanoseconds>`) longer ago than
/// [`ASIDE_KEPT_FOR`], made writable first; each is logged. An entry this user cannot remove is left and logged.
fn prune_asides(path: &Path) {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let prefix = format!("{}.aside-", name.to_string_lossy());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(nanos) = file_name
            .to_string_lossy()
            .strip_prefix(&prefix)
            .and_then(|suffix| suffix.parse::<u128>().ok())
        else {
            continue;
        };
        if now.saturating_sub(nanos) <= ASIDE_KEPT_FOR.as_nanos() {
            continue;
        }
        let aside = entry.path();
        let removed = match fs::symlink_metadata(&aside) {
            Ok(meta) if meta.is_dir() => remove_owned_tree(&aside),
            Ok(_) => fs::remove_file(&aside),
            Err(error) => Err(error),
        };
        match removed {
            Ok(()) => event(json!({"event":"pruned-aside","path":aside})),
            Err(error) => {
                event(json!({"event":"aside-not-pruned","path":aside,"error":error.to_string()}))
            }
        }
    }
}

/// Remove a tree ccid owns. A tool or test run inside it may leave directories without owner write (a read-only
/// module cache, a retained store); those are made writable for the owner, never following a link, and the removal is
/// tried once more.
fn remove_owned_tree(root: &Path) -> io::Result<()> {
    match fs::remove_dir_all(root) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            writable_for_owner(root);
            fs::remove_dir_all(root)
        }
        result => result,
    }
}

#[cfg(unix)]
fn writable_for_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        let mode = meta.permissions().mode() | 0o700;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            writable_for_owner(&entry.path());
        }
    }
}

/// Windows refuses to delete a read-only file, so the attribute is cleared down the tree.
#[cfg(windows)]
fn writable_for_owner(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            writable_for_owner(&entry.path());
        }
    }
}

/// Rename `path` to `<path>.aside-<nanoseconds>` (a rename moves a link itself, never its target) and log it.
fn move_aside(path: &Path, reason: &str) -> Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".aside-{nanos}"));
    let aside = PathBuf::from(name);
    at2(fs::rename(path, &aside), "move aside", path, &aside)?;
    event(json!({"event":"moved-aside","path":path,"to":aside,"reason":reason}));
    Ok(())
}

/// Disposable contents at a stable path. Never retain generated files between
/// runs. The enclosing target lock protects both this path and Cargo's outputs.
pub struct StableSource(PathBuf);
impl StableSource {
    /// Cached Cargo runs have generated executor state in their checkout.
    /// Strip only the copies inside this guard's owned disposable source.
    pub fn prepare_cached(source: &Path, target: &Path) -> Result<Self> {
        Self::prepare_inner(source, target, true)
    }

    pub fn prepare(source: &Path, target: &Path) -> Result<Self> {
        Self::prepare_inner(source, target, false)
    }

    fn prepare_inner(source: &Path, target: &Path, cached: bool) -> Result<Self> {
        if target.starts_with(source) {
            return Err(failure(
                "Stable archive source cannot contain its target cache",
            ));
        }
        let root = target.join(".ccid/source-v1");
        let marker = target.join(".ccid/source-v1.owner");
        const OWNER: &[u8] = b"ccid-verified-source-v1\n";
        fresh_owned_directory(&root, &marker, OWNER)?;
        at(fs::create_dir(&root), "create", &root)?;
        let owned = Self(root);
        copy_source(source, owned.path(), cached)?;
        event(json!({"event":"stable-source","path":owned.path()}));
        Ok(owned)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The target lock also owns this fixed scratch location. A changing
    /// temporary path in compiler flags would invalidate Cargo fingerprints.
    /// Checked programs create Unix sockets below TMPDIR and `sun_path` holds
    /// fewer than 108 bytes, so the root stays short on Unix instead of living
    /// inside the long, digest-named target cache.
    pub fn scratch(target: &Path, environment: &mut Environment) -> Result<Self> {
        #[cfg(unix)]
        if let Some(owned) = Self::short_scratch(target) {
            for name in ["TMPDIR", "RUNNER_TEMP", "TEMP", "TMP"] {
                set(environment, name, owned.path().as_os_str());
            }
            return Ok(owned);
        }
        let root = target.join(".ccid/scratch-v1");
        let marker = target.join(".ccid/scratch-v1.owner");
        const OWNER: &[u8] = b"ccid-scratch-v1\n";
        fresh_owned_directory(&root, &marker, OWNER)?;
        at(fs::create_dir(&root), "create", &root)?;
        for name in ["TMPDIR", "RUNNER_TEMP", "TEMP", "TMP"] {
            set(environment, name, root.as_os_str());
        }
        Ok(Self(root))
    }

    /// Deterministic short scratch directory for one target cache. Only a
    /// missing path or a real directory owned by this user is replaced; any
    /// other state, or an unwritable /tmp, selects the target-local location.
    #[cfg(unix)]
    fn short_scratch(target: &Path) -> Option<Self> {
        use std::os::unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
        };
        let digest = format!("{:x}", Sha256::digest(target.as_os_str().as_bytes()));
        let root = Path::new("/tmp").join(format!("ccid-{}", &digest[..16]));
        prune_asides(&root);
        match fs::symlink_metadata(&root) {
            Ok(meta) if meta.is_dir() && meta.uid() == rustix::process::geteuid().as_raw() => {
                if remove_owned_tree(&root).is_err() {
                    move_aside(&root, "cannot remove it").ok()?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return None,
        }
        fs::DirBuilder::new().mode(0o700).create(&root).ok()?;
        Some(Self(root))
    }
}

impl Drop for StableSource {
    fn drop(&mut self) {
        // remove_dir_all does not follow symlinks. Only this versioned,
        // ccid-owned directory is disposable; no cache artifact is removed.
        if let Err(error) = remove_owned_tree(&self.0) {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!(
                    "ccid: cannot remove owned source {}: {error}",
                    self.0.display()
                );
            }
        }
    }
}

/// Build output and tool state, by name. A file that git tracks is never one of them.
const LEFT_OUT: [&str; 6] = [
    ".git",
    ".moon",
    ".ccid",
    "target",
    "node_modules",
    "moon.yml",
];

fn git_output(root: &Path, arguments: &[&str]) -> Result<std::process::Output> {
    at(
        std::process::Command::new("git")
            .args(arguments)
            .current_dir(root)
            .output(),
        "run git in",
        root,
    )
}

/// What git answers in the checkout at `root` (nothing without a repository).
fn git(root: &Path, arguments: &[&str]) -> Result<String> {
    if !root.join(".git").exists() {
        return Ok(String::new());
    }
    let output = git_output(root, arguments)?;
    if !output.status.success() {
        return Err(failure(format!(
            "git {} failed in {}: {}",
            arguments.join(" "),
            root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// The tracked files whose path holds a name that is otherwise left out.
fn tracked_left_out(root: &Path) -> Result<Vec<String>> {
    Ok(git(root, &["ls-files", "--cached", "-z"])?
        .split('\0')
        .filter(|path| path.split('/').any(|part| LEFT_OUT.contains(&part)))
        .map(str::to_owned)
        .collect())
}

/// The digest of everything git tracks in the checkout at `root`: the committed tree, the index with its
/// modes, links and submodule commits, and each tracked file as it is where it differs from the index. A
/// submodule that is checked out counts the same way, with the commit it stands on. Untracked files and the
/// commit id of `root` itself are not in it. `None` without a repository.
pub fn tracked_digest(root: &Path) -> Result<Option<String>> {
    if !root.join(".git").exists() {
        return Ok(None);
    }
    let mut hash = Sha256::new();
    let mut part = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    // Before the first commit there is none, and git says so with an error.
    part(&git_output(root, &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"])?.stdout);
    let index = git(root, &["ls-files", "--stage", "-v", "-z"])?;
    part(index.as_bytes());
    let changed = git(root, &["ls-files", "--modified", "-z"])?;
    let mut changed: std::collections::BTreeSet<&str> = changed
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    let mut submodules = Vec::new();
    for entry in index.split('\0') {
        let Some((state, path)) = entry.split_once('\t') else {
            continue;
        };
        if state.contains(" 160000 ") {
            changed.remove(path);
            submodules.push(path);
        } else if !state.starts_with('H') {
            // Git was told not to look at this file, so it does not report a change.
            changed.insert(path);
        }
    }
    for path in changed {
        part(path.as_bytes());
        if fs::symlink_metadata(root.join(path)).is_err() {
            part(b"removed");
        } else {
            part(scan(root, Path::new(path), &mut BTreeMap::new())?.as_bytes());
        }
    }
    for path in submodules {
        let module = root.join(path);
        part(path.as_bytes());
        if let Some(files) = tracked_digest(&module)? {
            part(files.as_bytes());
            part(&git_output(&module, &["rev-parse", "--verify", "--quiet", "HEAD"])?.stdout);
        }
    }
    Ok(Some(format!("{:x}", hash.finalize())))
}

/// Copy a source tree. `cached` leaves out build output and tool state (see `LEFT_OUT`).
pub fn copy_source(source: &Path, destination: &Path, cached: bool) -> Result<()> {
    for child in at(fs::read_dir(source), "list", source)? {
        let name = at(child, "list", source)?.file_name();
        if cached && LEFT_OUT.iter().any(|left| name == *left) {
            continue;
        }
        copy_entry(&source.join(&name), &destination.join(&name), cached)?;
    }
    if cached {
        for path in tracked_left_out(source)? {
            let (from, to) = (source.join(&path), destination.join(&path));
            // Removed without a commit, or copied already.
            if fs::symlink_metadata(&from).is_err() || fs::symlink_metadata(&to).is_ok() {
                continue;
            }
            if let Some(parent) = to.parent() {
                at(fs::create_dir_all(parent), "create", parent)?;
            }
            copy_entry(&from, &to, cached)?;
        }
    }
    Ok(())
}

fn copy_entry(from: &Path, to: &Path, cached: bool) -> Result<()> {
    let kind = at(fs::symlink_metadata(from), "inspect", from)?.file_type();
    if kind.is_dir() {
        at(fs::create_dir(to), "create", to)?;
        copy_source(from, to, cached)
    } else if kind.is_file() {
        at2(ccidl::copy::copy_file(from, to), "copy", from, to)?;
        Ok(())
    } else if kind.is_symlink() {
        let target = at(fs::read_link(from), "read", from)?;
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, to);
        #[cfg(windows)]
        let linked = if from.is_dir() {
            std::os::windows::fs::symlink_dir(&target, to)
        } else {
            std::os::windows::fs::symlink_file(&target, to)
        };
        at(linked, "link", to)
    } else {
        Err(failure("Unexpected special file in verified source"))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Stamp {
    seconds: u64,
    nanos: u32,
}
impl Stamp {
    fn from_time(time: SystemTime) -> Result<Self> {
        let d = time.duration_since(UNIX_EPOCH)?;
        Ok(Self {
            seconds: d.as_secs(),
            nanos: d.subsec_nanos(),
        })
    }
    fn time(self) -> Result<SystemTime> {
        if self.nanos >= 1_000_000_000 {
            return Err(failure("Invalid source-state timestamp"));
        }
        UNIX_EPOCH
            .checked_add(Duration::new(self.seconds, self.nanos))
            .ok_or_else(|| failure("Source-state timestamp is out of range"))
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    digest: String,
    kind: String,
    mtime: Stamp,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema: u32,
    identity: String,
    #[serde(default)]
    source_root: Option<PathBuf>,
    completed: Stamp,
    entries: BTreeMap<PathBuf, Entry>,
}

fn scan(root: &Path, relative: &Path, entries: &mut BTreeMap<PathBuf, Entry>) -> Result<String> {
    scan_except(root, relative, entries, &BTreeMap::new())
}

/// [`scan`] that opens no file `known` has an entry for: that entry stands for it.
fn scan_except(
    root: &Path,
    relative: &Path,
    entries: &mut BTreeMap<PathBuf, Entry>,
    known: &BTreeMap<PathBuf, Entry>,
) -> Result<String> {
    if let Some(entry) = known.get(relative) {
        entries.insert(relative.into(), entry.clone());
        return Ok(entry.digest.clone());
    }
    let path = root.join(relative);
    let metadata = at(fs::symlink_metadata(&path), "inspect", &path)?;
    let mut hash = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        hash.update(metadata.permissions().mode().to_le_bytes());
    }
    let kind = if metadata.is_symlink() {
        hash.update(b"link");
        let target = at(fs::read_link(&path), "read", &path)?;
        hash.update(target.as_os_str().as_encoded_bytes());
        "link"
    } else if metadata.is_file() {
        hash.update(b"file");
        let mut file = at(File::open(&path), "open", &path)?;
        let mut buffer = [0; 65536];
        loop {
            let count = at(file.read(&mut buffer), "read", &path)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        "file"
    } else if metadata.is_dir() {
        hash.update(b"directory");
        let mut children = at(
            at(fs::read_dir(&path), "list", &path)?.collect::<io::Result<Vec<_>>>(),
            "list",
            &path,
        )?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            let name = child.file_name();
            hash.update((name.as_encoded_bytes().len() as u64).to_le_bytes());
            hash.update(name.as_encoded_bytes());
            hash.update(scan_except(root, &relative.join(name), entries, known)?.as_bytes());
        }
        "directory"
    } else {
        return Err(failure(
            "Source freshness only supports regular files, directories and verified symlinks",
        ));
    };
    let digest = format!("{:x}", hash.finalize());
    let modified = at(metadata.modified(), "inspect", &path)?;
    entries.insert(
        relative.into(),
        Entry {
            digest: digest.clone(),
            kind: kind.into(),
            mtime: Stamp::from_time(modified)?,
        },
    );
    Ok(digest)
}

pub fn source_tree_digest(root: &Path) -> Result<String> {
    scan(root, Path::new(""), &mut BTreeMap::new())
}

/// Only used while the actual target lock is held, on ccid-owned verified source.
/// State is removed BEFORE reuse; a failed/killed run can never publish freshness.
pub struct Freshness {
    path: PathBuf,
    root: PathBuf,
    state: State,
}
impl Freshness {
    pub fn invalidate(target: &Path) -> Result<()> {
        match fs::remove_file(target.join(".ccid/source-state.json")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn prepare(root: &Path, target: &Path, identity: &str) -> Result<Self> {
        if target.starts_with(root) {
            return Err(failure(
                "Archive target cache must be outside its disposable source",
            ));
        }
        let path = target.join(".ccid/source-state.json");
        let previous = match fs::read(&path) {
            Ok(bytes) => {
                at(fs::remove_file(&path), "remove", &path)?; // Only ccid-owned metadata; preserve all compiled artifacts.
                let state: State = serde_json::from_slice(&bytes)?;
                if state.schema != 1 {
                    return Err(failure("Unknown source-state schema"));
                }
                Some(state)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(at::<Vec<u8>>(Err(error), "read", &path).unwrap_err()),
        };
        let now = SystemTime::now();
        let fresh = if let Some(old) = &previous {
            now.max(
                old.completed
                    .time()?
                    .checked_add(Duration::from_nanos(1))
                    .ok_or_else(|| failure("Source-state time overflow"))?,
            )
        } else {
            now
        };
        let fresh = Stamp::from_time(fresh)?;
        let mut entries = BTreeMap::new();
        scan(root, Path::new(""), &mut entries)?;
        let mut reused = 0;
        for (relative, entry) in &mut entries {
            // Keep symlink metadata untouched: File::set_times follows links.
            // Their fresh mtime can cause extra work, but cannot mask a changed target.
            if entry.kind == "link" {
                continue;
            }
            let old = previous
                .as_ref()
                .filter(|s| s.identity == identity && s.source_root.as_deref() == Some(root))
                .and_then(|s| s.entries.get(relative))
                .filter(|old| old.digest == entry.digest && old.kind == entry.kind);
            entry.mtime = if let Some(old) = old {
                reused += 1;
                old.mtime
            } else {
                fresh
            };
            let joined = root.join(relative);
            let file = at(File::open(&joined), "open", &joined)?;
            at(
                file.set_times(fs::FileTimes::new().set_modified(entry.mtime.time()?)),
                "set the time of",
                &joined,
            )?;
        }
        event(
            json!({"event":"source-freshness","reused_inputs":reused,"total_inputs":entries.len()}),
        );
        Ok(Self {
            path,
            root: root.into(),
            state: State {
                schema: 1,
                identity: identity.into(),
                source_root: Some(root.into()),
                completed: fresh,
                entries,
            },
        })
    }

    /// Publish what this run built from, unless it changed on the way. A file of `unread` is not opened, and it is
    /// not published: the next run gives it a new time, so what was built from it is built again and opens it.
    pub fn complete(mut self, unread: &[PathBuf]) -> Result<()> {
        // Cheaply detect added/generated children before hashing potentially huge outputs.
        for (relative, entry) in &self.state.entries {
            let path = self.root.join(relative);
            let metadata = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => return Ok(()),
            };
            let modified = at(metadata.modified(), "inspect", &path)?;
            if Stamp::from_time(modified)? != entry.mtime {
                return Ok(());
            }
            if entry.kind == "directory" {
                for child in at(fs::read_dir(&path), "list", &path)? {
                    let child = at(child, "list", &path)?;
                    if !self
                        .state
                        .entries
                        .contains_key(&relative.join(child.file_name()))
                    {
                        return Ok(());
                    }
                }
            }
        }
        let mut observed = BTreeMap::new();
        let known = unread
            .iter()
            .filter_map(|path| Some((path.clone(), self.state.entries.get(path)?.clone())))
            .filter(|(_, entry)| entry.kind == "file")
            .collect();
        scan_except(&self.root, Path::new(""), &mut observed, &known)?;
        if observed.len() != self.state.entries.len()
            || observed.iter().any(|(path, entry)| {
                self.state
                    .entries
                    .get(path)
                    .is_none_or(|old| old.digest != entry.digest || old.kind != entry.kind)
            })
        {
            return Ok(());
        }
        for path in unread {
            self.state.entries.remove(path);
        }
        self.state.completed = self
            .state
            .completed
            .max(Stamp::from_time(SystemTime::now())?);
        let parent = self
            .path
            .parent()
            .ok_or_else(|| failure("Missing metadata parent"))?;
        let mut file = at(tempfile::NamedTempFile::new_in(parent), "create", parent)?;
        match serde_json::to_writer(&mut file, &self.state) {
            Ok(()) => (),
            Err(error) => {
                return Err(failure(format!(
                    "cannot write {}: {error}",
                    self.path.display()
                )));
            }
        }
        at(file.flush(), "write", &self.path)?;
        match file.persist(&self.path) {
            Ok(_) => (),
            Err(error) => {
                return Err(failure(format!(
                    "cannot write {}: {error}",
                    self.path.display()
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn stable_scratch_is_short_deterministic_and_disposable() {
        let parent = tempfile::tempdir().unwrap();
        let target = parent.path().join("targets").join("x".repeat(96));
        std::fs::create_dir_all(target.join(".ccid")).unwrap();
        let mut first = super::Environment::new();
        first.insert("RUNNER_TEMP".into(), "/jobs/one".into());
        let mut second = first.clone();
        second.insert("RUNNER_TEMP".into(), "/jobs/two".into());
        let path = {
            let scratch = super::StableSource::scratch(&target, &mut first).unwrap();
            assert!(scratch.path().is_dir());
            assert!(scratch.path().as_os_str().len() < 32);
            for name in ["TMPDIR", "RUNNER_TEMP", "TEMP", "TMP"] {
                assert_eq!(
                    super::value(&first, name).as_deref(),
                    scratch.path().to_str()
                );
            }
            scratch.path().to_owned()
        };
        assert!(!path.exists());
        let _scratch = super::StableSource::scratch(&target, &mut second).unwrap();
        assert_eq!(super::value(&second, "TMPDIR").as_deref(), path.to_str());
        assert_eq!(first, second);
    }
    use super::*;

    /// A worker-nested `TMPDIR` shaped like the one that broke Unix sockets:
    /// outer job scratch, `nix-shell` scratch, inner job scratch.
    #[cfg(unix)]
    fn nested_tmpdir(root: &Path) -> PathBuf {
        let nested = root.join("ccid-job-qtHmRu/nix-shell-258690-3654363251/ccid-job-p1d4KH");
        fs::create_dir_all(&nested).unwrap();
        nested
    }

    #[cfg(unix)]
    fn tmpdir_environment(path: &Path) -> Environment {
        let mut environment = Environment::new();
        environment.insert("TMPDIR".into(), path.as_os_str().into());
        environment
    }

    #[cfg(unix)]
    #[test]
    fn job_scratch_under_a_nested_tmpdir_is_short_single_level_and_socket_safe() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let outer = tempfile::Builder::new()
            .prefix("t")
            .tempdir_in("/tmp")
            .unwrap();
        let nested = nested_tmpdir(outer.path());
        let mut environment = tmpdir_environment(&nested);
        let before = environment.clone();
        let path = {
            let scratch = scratch(&mut environment).unwrap();
            let path = scratch.path().to_owned();
            assert!(path.is_dir());
            assert!(!path.starts_with(&nested), "scratch must not nest");
            assert_eq!(
                path.parent().unwrap(),
                Path::new("/tmp").join(format!("c{}", rustix::process::geteuid().as_raw())),
                "one level below the short per-user base"
            );
            assert!(path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("ccid-job-")));
            assert_eq!(value(&environment, "TMPDIR").as_deref(), path.to_str());
            // The scratch root plus a 64-byte suffix stays under sun_path.
            assert!(path.as_os_str().len() + SOCKET_SUFFIX_BUDGET <= SUN_PATH_MAX);
            // A real socket at the full suffix budget binds under the root.
            let socket = path.join("s".repeat(SOCKET_SUFFIX_BUDGET - 1));
            assert_eq!(socket.as_os_str().len(), path.as_os_str().len() + 64);
            drop(UnixListener::bind(&socket).unwrap());
            let base = fs::metadata(path.parent().unwrap()).unwrap();
            assert_eq!(base.permissions().mode() & 0o077, 0, "base is owner only");
            path
        };
        assert!(!path.exists(), "owned scratch is removed with its guard");
        // Only TMPDIR changes: nothing that could reach a cache key is added.
        let mut expected = before;
        expected.insert("TMPDIR".into(), path.as_os_str().into());
        assert_eq!(environment, expected);
    }

    #[test]
    fn kache_gets_a_per_job_runtime_directory_only_when_it_is_the_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let mut sccache = Environment::from([("RUSTC_WRAPPER".into(), "sccache-corbet".into())]);
        assert_eq!(prepare_kache_runtime(&mut sccache, dir.path()), None);
        let mut none = Environment::new();
        assert_eq!(prepare_kache_runtime(&mut none, dir.path()), None);
        let mut kache = Environment::from([("RUSTC_WRAPPER".into(), "/opt/bin/kache".into())]);
        let runtime = prepare_kache_runtime(&mut kache, dir.path()).unwrap();
        assert_eq!(runtime, dir.path().join("kache-run"));
        assert!(runtime.is_dir());
        assert_eq!(
            value(&kache, "KACHE_RUNTIME_DIR").as_deref(),
            runtime.to_str()
        );
        // A job that names its own runtime directory keeps it.
        let mut own = Environment::from([
            ("RUSTC_WRAPPER".into(), "kache".into()),
            ("KACHE_RUNTIME_DIR".into(), "/mine".into()),
        ]);
        assert_eq!(prepare_kache_runtime(&mut own, dir.path()), None);
        assert_eq!(value(&own, "KACHE_RUNTIME_DIR").as_deref(), Some("/mine"));
    }

    #[test]
    fn the_runners_canonical_rust_homes_override_what_a_script_exported() {
        let mut env = Environment::from([
            ("CARGO_HOME".into(), "/repo/cache/cargo".into()),
            ("RUSTUP_HOME".into(), "/repo/cache/rustup".into()),
            ("CCID_CARGO_HOME".into(), "/opt/runner/.cargo".into()),
            ("CCID_RUSTUP_HOME".into(), "/opt/runner/.rustup".into()),
        ]);
        apply_canonical_rust_homes(&mut env);
        assert_eq!(
            value(&env, "CARGO_HOME").as_deref(),
            Some("/opt/runner/.cargo")
        );
        assert_eq!(
            value(&env, "RUSTUP_HOME").as_deref(),
            Some("/opt/runner/.rustup")
        );
        // Without the runner's names (a workstation, a plain run) the script's values stand.
        let mut plain = Environment::from([("CARGO_HOME".into(), "/mine".into())]);
        apply_canonical_rust_homes(&mut plain);
        assert_eq!(value(&plain, "CARGO_HOME").as_deref(), Some("/mine"));
        assert_eq!(value(&plain, "RUSTUP_HOME"), None);
    }

    #[test]
    fn incremental_is_on_for_every_target_and_never_overrides_the_job() {
        let none = Environment::new();
        assert_eq!(incremental_default(&none), Some("1"));
        let declared = Environment::from([("CARGO_INCREMENTAL".into(), "0".into())]);
        assert_eq!(incremental_default(&declared), None);
        let declared = Environment::from([("CARGO_INCREMENTAL".into(), "1".into())]);
        assert_eq!(incremental_default(&declared), None);
    }

    #[cfg(unix)]
    #[test]
    fn job_scratch_stays_beneath_a_short_tmpdir_and_the_longest_short_root_fits() {
        let parent = tempfile::Builder::new()
            .prefix("s")
            .tempdir_in("/tmp")
            .unwrap();
        let mut environment = tmpdir_environment(parent.path());
        let scratch = scratch(&mut environment).unwrap();
        assert_eq!(scratch.path().parent(), Some(parent.path()));
        // Worst case of the short root: a 10-digit uid.
        let widest_base = format!("/tmp/c{}/", u32::MAX);
        assert!(widest_base.len() + JOB_LEAF_LEN + SOCKET_SUFFIX_BUDGET <= SUN_PATH_MAX);
    }

    #[cfg(unix)]
    #[test]
    fn job_scratch_degrades_to_the_inherited_tmpdir_when_the_short_base_is_unusable() {
        use std::os::unix::fs::PermissionsExt;
        let outer = tempfile::Builder::new()
            .prefix("t")
            .tempdir_in("/tmp")
            .unwrap();
        let nested = nested_tmpdir(outer.path());
        let uid = rustix::process::geteuid().as_raw();
        // A link planted at the base is never followed.
        let linked = outer.path().join("linked");
        let elsewhere = outer.path().join("elsewhere");
        fs::create_dir_all(&linked).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, linked.join(format!("c{uid}"))).unwrap();
        // A group- or other-accessible base is refused.
        let open = outer.path().join("open");
        fs::create_dir_all(open.join(format!("c{uid}"))).unwrap();
        fs::set_permissions(
            open.join(format!("c{uid}")),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        // An unwritable (absent) parent is refused too.
        let absent = outer.path().join("absent");
        for short_parent in [&linked, &open, &absent] {
            let mut environment = tmpdir_environment(&nested);
            let scratch = scratch_with_short_base(&mut environment, short_parent, true).unwrap();
            assert_eq!(scratch.path().parent(), Some(nested.as_path()));
            assert_eq!(
                value(&environment, "TMPDIR").as_deref(),
                scratch.path().to_str()
            );
        }
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    /// A fresh directory below `/tmp` that serves as the examined boundary of a
    /// test: only the directories under it are inspected, so the world-writable
    /// `/tmp` above does not decide the outcome. Returns the guard and its
    /// resolved path.
    #[cfg(unix)]
    fn hygiene_top() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::Builder::new()
            .prefix(".h")
            .tempdir_in("/tmp")
            .unwrap();
        // tempfile creates directories with 0777 minus the umask; pin the
        // top to owner-only so the hygiene rules never depend on the ambient
        // umask (0002 gives 0775, which the group-writable-ancestor rule
        // rightly rejects).
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let top = temp.path().canonicalize().unwrap();
        (temp, top)
    }

    #[cfg(unix)]
    fn make_dir(parent: &Path, name: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = parent.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[cfg(unix)]
    fn platform_environment<P: AsRef<std::ffi::OsStr>>(pairs: &[(&str, P)]) -> Environment {
        let mut environment = Environment::new();
        for (name, path) in pairs {
            environment.insert((*name).into(), path.as_ref().into());
        }
        environment
    }

    #[cfg(unix)]
    fn rejected_sources(choice: &ScratchChoice) -> Vec<&'static str> {
        choice.rejected.iter().map(|other| other.source).collect()
    }

    #[cfg(unix)]
    #[test]
    fn socket_budget_is_exact_at_the_sun_path_limit() {
        // root + `/` + `ccid-job-XXXXXX` + 64 bytes == 107.
        assert!(fits_socket_budget(27));
        assert!(!fits_socket_budget(28));
        assert_eq!(27 + 1 + JOB_LEAF_LEN + SOCKET_SUFFIX_BUDGET, SUN_PATH_MAX);
    }

    #[cfg(unix)]
    #[test]
    fn platform_root_passing_both_rules_is_used_and_nothing_else_changes() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let (_guard, top) = hygiene_top();
        let root = make_dir(&top, "s", 0o700);
        let nested = nested_tmpdir(&top);
        let mut environment = platform_environment(&[("TMPDIR", &nested)]);
        environment.insert(SCRATCH_ROOT_ENV.into(), root.as_os_str().into());
        let before = environment.clone();
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        let path = scratch.path().to_owned();
        assert_eq!(path.parent(), Some(root.as_path()));
        assert_eq!(choice.source, SCRATCH_ROOT_ENV);
        assert!(choice.hygienic);
        assert!(choice.rejected.is_empty());
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "job directory is owner only");
        assert!(path.as_os_str().len() + SOCKET_SUFFIX_BUDGET <= SUN_PATH_MAX);
        drop(UnixListener::bind(path.join("s".repeat(SOCKET_SUFFIX_BUDGET - 1))).unwrap());
        // Only TMPDIR changes: scratch paths never reach a cache key.
        let mut expected = before;
        expected.insert("TMPDIR".into(), path.as_os_str().into());
        assert_eq!(environment, expected);
    }

    #[cfg(unix)]
    #[test]
    fn an_absent_platform_root_is_created_owner_only_one_level_deep() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, top) = hygiene_top();
        let root = top.join("fresh");
        let mut environment = platform_environment(&[(SCRATCH_ROOT_ENV, &root)]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert_eq!(choice.source, SCRATCH_ROOT_ENV);
        assert_eq!(scratch.path().parent(), Some(root.as_path()));
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A missing parent is not created: the candidate is rejected instead.
        let deep = top.join("missing/deeper");
        let mut environment = platform_environment(&[(SCRATCH_ROOT_ENV, &deep)]);
        let (_scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert!(!choice.hygienic);
        assert!(!top.join("missing").exists());
        assert!(choice.rejected[0].reason.starts_with("not creatable"));
    }

    #[cfg(unix)]
    #[test]
    fn the_platform_root_wins_over_the_runtime_dir_which_wins_over_the_rest() {
        let (_guard, top) = hygiene_top();
        let root = make_dir(&top, "s", 0o700);
        let runtime = make_dir(&top, "run", 0o700);
        let inherited = make_dir(&top, "t", 0o700);
        let mut environment = platform_environment(&[
            (SCRATCH_ROOT_ENV, &root),
            ("XDG_RUNTIME_DIR", &runtime),
            ("TMPDIR", &inherited),
        ]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert_eq!(scratch.path().parent(), Some(root.as_path()));
        assert_eq!(choice.source, SCRATCH_ROOT_ENV);
        drop(scratch);
        let mut environment =
            platform_environment(&[("XDG_RUNTIME_DIR", &runtime), ("TMPDIR", &inherited)]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert_eq!(scratch.path().parent(), Some(runtime.as_path()));
        assert_eq!(choice.source, "XDG_RUNTIME_DIR");
        drop(scratch);
        let mut environment = platform_environment(&[("TMPDIR", &inherited)]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert_eq!(scratch.path().parent(), Some(inherited.as_path()));
        assert_eq!(choice.source, "inherited TMPDIR");
        // An unset or empty candidate is skipped without a rejection entry.
        let mut environment = platform_environment(&[("TMPDIR", &inherited)]);
        environment.insert(SCRATCH_ROOT_ENV.into(), "".into());
        environment.insert("XDG_RUNTIME_DIR".into(), "".into());
        let (_scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert!(choice.rejected.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_ancestor_writable_by_group_or_others_rejects_the_root() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, top) = hygiene_top();
        let runtime = make_dir(&top, "run", 0o700);
        // World-writable with and without the sticky bit (what `/tmp` is), and
        // group-writable: none of them is acceptable above a scratch root.
        for (index, mode) in [0o777, 0o1777, 0o2777, 0o775, 0o770, 0o757]
            .into_iter()
            .enumerate()
        {
            let open = make_dir(&top, &format!("open{index}"), 0o755);
            let root = make_dir(&open, "s", 0o700);
            fs::set_permissions(&open, fs::Permissions::from_mode(mode)).unwrap();
            let mut environment =
                platform_environment(&[(SCRATCH_ROOT_ENV, &root), ("XDG_RUNTIME_DIR", &runtime)]);
            let (scratch, choice) =
                choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
            assert_eq!(choice.source, "XDG_RUNTIME_DIR", "mode {mode:o}");
            assert_eq!(scratch.path().parent(), Some(runtime.as_path()));
            assert_eq!(rejected_sources(&choice), [SCRATCH_ROOT_ENV]);
            let reason = &choice.rejected[0].reason;
            assert!(
                reason.contains("writable by group or others")
                    && reason.contains(&format!("{:o}", mode & 0o777))
                    && reason.contains(open.to_str().unwrap()),
                "{reason}"
            );
            // Restore a mode the temporary directory can clean up.
            fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The same tree with a non-writable ancestor is accepted.
        for mode in [0o755, 0o750, 0o700] {
            let open = make_dir(&top, &format!("ok{mode:o}"), mode);
            let root = make_dir(&open, "s", 0o700);
            let mut environment = platform_environment(&[(SCRATCH_ROOT_ENV, &root)]);
            let (_scratch, choice) =
                choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
            assert_eq!(choice.source, SCRATCH_ROOT_ENV, "mode {mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_real_boundary_rejects_the_world_writable_tmp_above_any_root() {
        let temp = tempfile::Builder::new()
            .prefix("t")
            .tempdir_in("/tmp")
            .unwrap();
        // Owner-only whatever the umask is, so /tmp is the first violation.
        make_dir(
            temp.path().parent().unwrap(),
            temp.path().file_name().unwrap().to_str().unwrap(),
            0o700,
        );
        let root = make_dir(temp.path(), "s", 0o700);
        let reason = vet_scratch_root(&root, false, Path::new("/")).unwrap_err();
        // The chain is checked on resolved paths: /tmp is a link on macOS.
        let tmp = Path::new("/tmp").canonicalize().unwrap();
        assert!(
            // /tmp is judged first: world-writable, or (in a sandbox where it is owned by an unmapped uid) not owned by
            // root or this user. Either way the refusal names /tmp as the ancestor.
            reason.contains(&format!(
                "ancestor {} is writable by group or others",
                tmp.display()
            )) || reason.contains(&format!("ancestor {} is owned by uid", tmp.display())),
            "{reason}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_is_not_owner_only_is_rejected() {
        let (_guard, top) = hygiene_top();
        let runtime = make_dir(&top, "run", 0o700);
        for mode in [0o755, 0o750, 0o770, 0o707] {
            let root = make_dir(&top, &format!("r{mode:o}"), mode);
            let mut environment =
                platform_environment(&[(SCRATCH_ROOT_ENV, &root), ("XDG_RUNTIME_DIR", &runtime)]);
            let (_scratch, choice) =
                choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
            assert_eq!(choice.source, "XDG_RUNTIME_DIR", "mode {mode:o}");
            assert!(
                choice.rejected[0]
                    .reason
                    .starts_with("root is not owner-only"),
                "{}",
                choice.rejected[0].reason
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_root_too_long_for_unix_sockets_is_rejected() {
        let (_guard, top) = hygiene_top();
        let long = make_dir(&top, &"x".repeat(80), 0o700);
        let runtime = make_dir(&top, "run", 0o700);
        let mut environment =
            platform_environment(&[(SCRATCH_ROOT_ENV, &long), ("XDG_RUNTIME_DIR", &runtime)]);
        let (_scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert_eq!(choice.source, "XDG_RUNTIME_DIR");
        assert!(
            choice.rejected[0]
                .reason
                .starts_with("too long for Unix sockets"),
            "{}",
            choice.rejected[0].reason
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_resolved_and_its_real_ancestors_are_what_count() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, top) = hygiene_top();
        let good = make_dir(&top, "run", 0o700);
        let link = top.join("link");
        std::os::unix::fs::symlink(&good, &link).unwrap();
        let mut environment = platform_environment(&[(SCRATCH_ROOT_ENV, &link)]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert_eq!(choice.source, SCRATCH_ROOT_ENV);
        assert_eq!(
            scratch.path().parent(),
            Some(good.as_path()),
            "resolved path"
        );
        drop(scratch);
        // The link itself sits in a clean directory but points below a
        // world-writable one: the real chain is examined, so it is rejected.
        let open = make_dir(&top, "open", 0o777);
        let bad = make_dir(&open, "s", 0o700);
        let bad_link = top.join("bad-link");
        std::os::unix::fs::symlink(&bad, &bad_link).unwrap();
        let mut environment = platform_environment(&[(SCRATCH_ROOT_ENV, &bad_link)]);
        let (_scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert!(!choice.hygienic);
        assert!(choice.rejected[0]
            .reason
            .contains("writable by group or others"));
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_inherited_tmpdir_is_never_chosen_while_a_passing_candidate_exists() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, top) = hygiene_top();
        let open = make_dir(&top, "open", 0o777);
        let inherited = make_dir(&open, "t", 0o700);
        // The inherited TMPDIR fits the socket budget, as the old rule wanted,
        // but sits below a world-writable directory; the short base is clean.
        assert!(fits_socket_budget(inherited.as_os_str().len()));
        let short_parent = make_dir(&top, "base", 0o755);
        let mut environment = platform_environment(&[("TMPDIR", &inherited)]);
        let (scratch, choice) = choose_scratch(&mut environment, &short_parent, &top).unwrap();
        let uid = rustix::process::geteuid().as_raw();
        assert_eq!(choice.source, "short base");
        assert!(choice.hygienic);
        assert_eq!(
            scratch.path().parent(),
            Some(short_parent.join(format!("c{uid}")).as_path())
        );
        assert_eq!(rejected_sources(&choice), ["inherited TMPDIR"]);
        assert_eq!(
            value(&environment, "TMPDIR").as_deref(),
            scratch.path().to_str()
        );
        drop(scratch);
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn with_no_passing_candidate_the_earlier_behaviour_applies_and_never_fails() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, top) = hygiene_top();
        let open = make_dir(&top, "open", 0o777);
        let inherited = make_dir(&open, "t", 0o700);
        let file = top.join("not-a-directory");
        fs::write(&file, "x").unwrap();
        let mut environment = platform_environment(&[
            (SCRATCH_ROOT_ENV, &top.join("missing/root")),
            ("XDG_RUNTIME_DIR", &file),
            ("TMPDIR", &inherited),
        ]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        // Short inherited TMPDIR: the old rule keeps the scratch beneath it.
        assert!(!choice.hygienic);
        assert_eq!(choice.source, "inherited TMPDIR");
        assert_eq!(scratch.path().parent(), Some(inherited.as_path()));
        assert_eq!(
            rejected_sources(&choice),
            [
                SCRATCH_ROOT_ENV,
                "XDG_RUNTIME_DIR",
                "inherited TMPDIR",
                "short base"
            ]
        );
        drop(scratch);
        // A nested, too-long inherited TMPDIR with an unusable short base: the
        // old degradation to the inherited parent, still no failure.
        let nested = nested_tmpdir(&inherited);
        let mut environment = platform_environment(&[("TMPDIR", &nested)]);
        let (scratch, choice) =
            choose_scratch(&mut environment, &top.join("absent"), &top).unwrap();
        assert!(!choice.hygienic);
        assert_eq!(scratch.path().parent(), Some(nested.as_path()));
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A staged copy leaves out build output and tool state by name, but never a file git tracks.
    #[test]
    fn a_staged_copy_holds_every_tracked_file() {
        let temp = tempfile::TempDir::new().unwrap();
        let source = temp.path().join("source");
        let git = |arguments: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(arguments)
                .current_dir(&source)
                .status()
                .unwrap()
                .success());
        };
        let tracked = [
            "src/a",
            "src/target/kept",
            "node_modules/m/kept",
            "moon.yml",
        ];
        let left = ["src/target/built", "target/debug/built", ".ccid/state"];
        for path in tracked.iter().chain(&left) {
            let file = source.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, path).unwrap();
        }
        git(&["init", "--quiet"]);
        git(&[&["add", "--force", "--"][..], &tracked].concat());
        let copy = temp.path().join("copy");
        fs::create_dir(&copy).unwrap();
        copy_source(&source, &copy, true).unwrap();
        for path in tracked {
            assert_eq!(fs::read_to_string(copy.join(path)).unwrap(), path);
        }
        for path in left.iter().chain(&[".git/HEAD"]) {
            assert!(!copy.join(path).exists(), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_digest_of_a_checkout_holds_everything_git_tracks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::TempDir::new().unwrap();
        let git_in = |root: &Path, arguments: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "protocol.file.allow=always"
                ])
                .args(arguments)
                .current_dir(root)
                .status()
                .unwrap()
                .success());
        };
        let module = temp.path().join("module");
        let source = temp.path().join("source");
        for (root, file) in [(&module, "part"), (&source, "a")] {
            fs::create_dir_all(root.join("target")).unwrap();
            fs::write(root.join(file), "one").unwrap();
            fs::write(root.join("target/kept"), "one").unwrap();
            git_in(root, &["init", "--quiet"]);
        }
        assert_eq!(tracked_digest(temp.path()).unwrap(), None);
        let digest = || tracked_digest(&source).unwrap().unwrap();
        // Before the first commit.
        let mut seen = std::collections::BTreeSet::from([digest()]);
        let mut is_new = |what: &str| assert!(seen.insert(digest()), "{what}");

        git_in(&module, &["add", "--force", "."]);
        git_in(&module, &["commit", "--quiet", "-m", "1"]);
        symlink("a", source.join("link")).unwrap();
        git_in(&source, &["add", "--force", "."]);
        is_new("added");
        git_in(
            &source,
            &[
                "submodule",
                "--quiet",
                "add",
                module.to_str().unwrap(),
                "dep",
            ],
        );
        is_new("a submodule");
        git_in(&source, &["commit", "--quiet", "-m", "1"]);
        is_new("committed");

        // Neither a commit without a change nor what git does not track.
        let before = digest();
        git_in(&source, &["commit", "--quiet", "--allow-empty", "-m", "2"]);
        fs::write(source.join("target/built"), "x").unwrap();
        fs::write(source.join("moon.yml"), "x").unwrap();
        assert_eq!(digest(), before);

        for file in ["a", "target/kept", "dep/part", "dep/target/kept"] {
            fs::write(source.join(file), "two!").unwrap();
            is_new(file);
        }
        fs::set_permissions(source.join("a"), fs::Permissions::from_mode(0o755)).unwrap();
        is_new("executable");
        fs::remove_file(source.join("link")).unwrap();
        is_new("removed");
        symlink("target/kept", source.join("link")).unwrap();
        is_new("another target");
        git_in(
            &source,
            &["update-index", "--assume-unchanged", "target/kept"],
        );
        is_new("not looked at");
        fs::write(source.join("target/kept"), "three").unwrap();
        is_new("changed where git does not look");
        git_in(
            &source.join("dep"),
            &["commit", "--quiet", "--allow-empty", "-m", "2"],
        );
        is_new("the submodule stands on another commit");
        git_in(
            &source.join("dep"),
            &["commit", "--quiet", "--allow-empty", "-m", "3"],
        );
        is_new("and on another one");
        git_in(&source, &["add", "dep"]);
        is_new("the index names that commit");
        fs::remove_dir_all(source.join("dep")).unwrap();
        fs::create_dir(source.join("dep")).unwrap();
        is_new("the submodule is not checked out");
    }

    #[cfg(unix)]
    #[test]
    fn stable_sources_remove_only_owned_contents_and_refuse_symlink_roots() {
        let temp = tempfile::TempDir::new().unwrap();
        let source = temp.path().join("input");
        let target = temp.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(target.join(".ccid/source-v1")).unwrap();
        fs::write(target.join(".ccid/source-v1/foreign"), "kept").unwrap();
        fs::write(source.join("value"), "source").unwrap();
        // An unowned directory is set aside with its contents (pruned only days later), and the source is built afresh.
        drop(StableSource::prepare(&source, &target).unwrap());
        assert_eq!(
            fs::read_to_string(aside(&target, "source-v1").join("foreign")).unwrap(),
            "kept"
        );
        fs::remove_dir_all(aside(&target, "source-v1")).unwrap();
        std::os::unix::fs::symlink("value", source.join("link")).unwrap();
        {
            let owned = StableSource::prepare(&source, &target).unwrap();
            assert_eq!(
                fs::read_link(owned.path().join("link")).unwrap(),
                PathBuf::from("value")
            );
            fs::write(owned.path().join("generated"), "discard").unwrap();
        }
        assert!(!target.join(".ccid/source-v1").exists());
        {
            let owned = StableSource::prepare(&source, &target).unwrap();
            assert!(!owned.path().join("generated").exists());
        }
        // A link in the directory's place is set aside itself; what it points at is never touched.
        std::os::unix::fs::symlink(&source, target.join(".ccid/source-v1")).unwrap();
        drop(StableSource::prepare(&source, &target).unwrap());
        assert!(fs::symlink_metadata(aside(&target, "source-v1"))
            .unwrap()
            .is_symlink());
        assert_eq!(fs::read_to_string(source.join("value")).unwrap(), "source");
    }

    /// Entries set aside are pruned by age (made writable first); recent ones and foreign names stay.
    #[cfg(unix)]
    #[test]
    fn entries_set_aside_are_pruned_after_some_days() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().unwrap();
        let source = temp.path().join("input");
        let target = temp.path().join("target");
        let ccid = target.join(".ccid");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&ccid).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let old = (now - ASIDE_KEPT_FOR - std::time::Duration::from_secs(60)).as_nanos();
        let recent = (now - std::time::Duration::from_secs(60)).as_nanos();
        let old_tree = ccid.join(format!("source-v1.aside-{old}"));
        fs::create_dir_all(old_tree.join("locked")).unwrap();
        fs::set_permissions(old_tree.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
        let old_marker = ccid.join(format!("source-v1.owner.aside-{old}"));
        fs::write(&old_marker, "half").unwrap();
        let recent_tree = ccid.join(format!("source-v1.aside-{recent}"));
        fs::create_dir_all(&recent_tree).unwrap();
        let other = ccid.join("source-v1.aside-notes");
        fs::create_dir_all(&other).unwrap();
        drop(StableSource::prepare(&source, &target).unwrap());
        assert!(!old_tree.exists() && !old_marker.exists());
        assert!(recent_tree.is_dir() && other.is_dir());
    }

    /// The one entry set aside beside `.ccid/<name>`.
    #[cfg(unix)]
    fn aside(target: &Path, name: &str) -> PathBuf {
        let prefix = format!("{name}.aside-");
        let found: Vec<PathBuf> = fs::read_dir(target.join(".ccid"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&prefix)
            })
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        found.into_iter().next().unwrap()
    }

    /// A half-written `.ccid` (a marker without its directory, a directory without its marker, a foreign marker) never
    /// stops a check, for the stable source and the stable scratch alike.
    #[cfg(unix)]
    #[test]
    fn a_half_written_ccid_entry_never_stops_a_check() {
        let temp = tempfile::TempDir::new().unwrap();
        let source = temp.path().join("input");
        let target = temp.path().join("target");
        let ccid = target.join(".ccid");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&ccid).unwrap();
        fs::write(source.join("value"), "source").unwrap();
        // A marker without its directory: the source is built.
        fs::write(ccid.join("source-v1.owner"), b"ccid-verified-source-v1\n").unwrap();
        drop(StableSource::prepare(&source, &target).unwrap());
        // A foreign marker beside a directory: both are set aside.
        fs::create_dir_all(ccid.join("source-v1")).unwrap();
        fs::write(ccid.join("source-v1.owner"), b"half").unwrap();
        drop(StableSource::prepare(&source, &target).unwrap());
        assert_eq!(
            fs::read(aside(&target, "source-v1.owner")).unwrap(),
            b"half"
        );
        assert_eq!(
            fs::read(ccid.join("source-v1.owner")).unwrap(),
            b"ccid-verified-source-v1\n"
        );
        // The scratch, with the short location unavailable: a marker without its directory, then a directory
        // without its marker.
        let target = temp.path().join("scratch-target");
        let ccid = target.join(".ccid");
        fs::create_dir_all(&ccid).unwrap();
        for (marker_only, directory_only) in [(true, false), (false, true)] {
            if marker_only {
                fs::write(ccid.join("scratch-v1.owner"), b"ccid-scratch-v1\n").unwrap();
            } else {
                let _ = fs::remove_file(ccid.join("scratch-v1.owner"));
            }
            if directory_only {
                fs::create_dir_all(ccid.join("scratch-v1")).unwrap();
            }
            let root = ccid.join("scratch-v1");
            let marker = ccid.join("scratch-v1.owner");
            fresh_owned_directory(&root, &marker, b"ccid-scratch-v1\n").unwrap();
            assert!(!root.exists());
            assert_eq!(fs::read(&marker).unwrap(), b"ccid-scratch-v1\n");
        }
        assert!(aside(&target, "scratch-v1").is_dir());
    }
    #[test]
    fn identity_preserves_forge_and_owner_not_just_project_slug() {
        assert_eq!(
            canonical_repository("git@github.com:owner/repo.git").unwrap(),
            canonical_repository("https://github.com/owner/repo").unwrap()
        );
        assert_ne!(
            canonical_repository("https://forge.example/owner/repo").unwrap(),
            canonical_repository("https://github.com/owner/repo").unwrap()
        );
        assert!(canonical_repository("https://token@github.com/owner/repo").is_err());
        assert!(canonical_repository("https://github.com/../repo").is_err());
    }
    #[test]
    fn canonical_namespace_is_stable_and_separates_owners() {
        let env = Environment::from([("CARGO_HOME".into(), "/cargo".into())]);
        let first = target_directory(Path::new("/source"), "forge/one/repo", &env).unwrap();
        assert!(first.starts_with("/cargo/targets"));
        assert_ne!(
            first,
            target_directory(Path::new("/source"), "forge/two/repo", &env).unwrap()
        );
    }
    #[cfg(unix)]
    #[test]
    fn target_aliases_share_the_same_lock() {
        let temp = tempfile::TempDir::new().unwrap();
        let original = temp.path().join("original");
        let (target, _held) =
            lock_target(&original, Instant::now() + Duration::from_secs(1)).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let second = OpenOptions::new()
            .read(true)
            .write(true)
            .open(alias.join(".ccid/lock"))
            .unwrap();
        assert!(matches!(second.try_lock(), Err(TryLockError::WouldBlock)));
    }

    #[test]
    fn instance_zero_is_the_derived_directory_and_the_others_sit_beside_it() {
        let base = Path::new("/cache/targets/repo-0123abcd");
        assert_eq!(target_instance(base, 0), base);
        assert_eq!(
            target_instance(base, 1),
            Path::new("/cache/targets/repo-0123abcd.1")
        );
        assert_eq!(
            target_instance(base, 12),
            Path::new("/cache/targets/repo-0123abcd.12")
        );
    }

    #[test]
    fn concurrent_checks_take_one_target_instance_each_and_never_wait() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().join("targets").join("repo-digest");
        let (first, first_lock, zero) = lock_target_pool(&base).unwrap();
        assert_eq!((zero, &first), (0, &base.canonicalize().unwrap()));
        let started = Instant::now();
        let (second, second_lock, one) = lock_target_pool(&base).unwrap();
        let (third, third_lock, two) = lock_target_pool(&base).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "no wait");
        assert_eq!((one, two), (1, 2));
        assert_eq!(second, target_instance(&base, 1).canonicalize().unwrap());
        assert_eq!(third, target_instance(&base, 2).canonicalize().unwrap());
        // Each instance is held by exactly its check.
        for target in [&first, &second, &third] {
            let other = OpenOptions::new()
                .write(true)
                .open(target.join(".ccid/lock"))
                .unwrap();
            assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
        }
        // A free instance is reused before a new one is made: the lowest free one.
        drop(second_lock);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // A child forked by another test thread holds a copy of the descriptor until its exec.
            let (again, lock, instance) = lock_target_pool(&base).unwrap();
            if instance == 1 {
                assert_eq!(again, second);
                drop(lock);
                break;
            }
            assert_eq!(
                instance, 3,
                "only a new instance may stand in for a busy one"
            );
            drop(lock);
            assert!(Instant::now() < deadline, "instance 1 was never free again");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop((first_lock, third_lock));
    }

    #[test]
    fn taking_a_target_instance_stamps_its_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("repo-1");
        let (target, lock) = target_lock_file(&base).unwrap();
        drop(lock);
        let lock_path = target.join(".ccid/lock");
        let old = SystemTime::now() - Duration::from_secs(20 * 86_400);
        OpenOptions::new()
            .write(true)
            .open(&lock_path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let (_, held, _) = lock_target_pool(&base).unwrap();
        let stamp = fs::metadata(&lock_path).unwrap().modified().unwrap();
        assert!(stamp > old + Duration::from_secs(86_400));
        drop(held);
    }

    #[test]
    fn target_lock_wait_cannot_outlive_the_overall_deadline() {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("target");
        let (_target, _held) =
            lock_target(&target, Instant::now() + Duration::from_secs(1)).unwrap();
        let started = Instant::now();
        assert!(lock_target(&target, started + Duration::from_millis(80)).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn target_lock_waits_for_the_holder_up_to_the_deadline() {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("target");
        let (_target, held) =
            lock_target(&target, Instant::now() + Duration::from_secs(5)).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        assert!(lock_target(&target, Instant::now() + Duration::from_secs(5)).is_ok());
        releaser.join().unwrap();
    }

    /// A watched proving run may build from a placeholder, and the next check of the same commit from the same
    /// one. With the same time nothing would be built again, and nobody would see that the file is an input.
    #[test]
    fn a_file_that_may_not_be_opened_gets_a_new_time_in_the_next_run() {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("target");
        let root = temp.path().join("root");
        fs::create_dir_all(target.join(".ccid")).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("input"), "same").unwrap();
        fs::write(root.join("docs/guide"), "same").unwrap();
        let run = || {
            Freshness::prepare(&root, &target, "forge/owner/repo")
                .unwrap()
                .complete(&["docs/guide".into()])
                .unwrap();
            ["input", "docs/guide"]
                .map(|file| fs::metadata(root.join(file)).unwrap().modified().unwrap())
        };
        let (first, second) = (run(), run());
        assert_eq!(first[0], second[0]);
        assert!(first[1] < second[1]);
    }

    #[test]
    fn freshness_reuses_only_the_same_canonical_source_root() {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("target");
        fs::create_dir_all(target.join(".ccid")).unwrap();
        let first = temp.path().join("first");
        let moved = temp.path().join("moved");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&moved).unwrap();
        fs::write(first.join("input"), "same").unwrap();
        fs::write(moved.join("input"), "same").unwrap();

        Freshness::prepare(&first, &target, "forge/owner/repo")
            .unwrap()
            .complete(&[])
            .unwrap();
        let retained = fs::metadata(first.join("input"))
            .unwrap()
            .modified()
            .unwrap();
        Freshness::prepare(&first, &target, "forge/owner/repo")
            .unwrap()
            .complete(&[])
            .unwrap();
        assert_eq!(
            fs::metadata(first.join("input"))
                .unwrap()
                .modified()
                .unwrap(),
            retained
        );

        let state_path = target.join(".ccid/source-state.json");
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("source_root");
        fs::write(&state_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        Freshness::prepare(&first, &target, "forge/owner/repo")
            .unwrap()
            .complete(&[])
            .unwrap();
        let legacy_rebuilt = fs::metadata(first.join("input"))
            .unwrap()
            .modified()
            .unwrap();
        assert!(legacy_rebuilt > retained);

        Freshness::prepare(&moved, &target, "forge/owner/repo")
            .unwrap()
            .complete(&[])
            .unwrap();
        assert!(
            fs::metadata(moved.join("input"))
                .unwrap()
                .modified()
                .unwrap()
                > legacy_rebuilt
        );
    }

    /// Read-only directories a run leaves in an owned tree (the stable source, its drop, the short scratch) never stop the
    /// next check: they are made writable and removed, nothing is set aside.
    #[cfg(unix)]
    #[test]
    fn an_owned_tree_with_read_only_directories_is_removed() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let temp = tempfile::TempDir::new().unwrap();
        let source = temp.path().join("input");
        let target = temp.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("value"), "source").unwrap();
        let ccid = target.join(".ccid");
        fs::create_dir_all(&ccid).unwrap();
        fs::write(ccid.join("source-v1.owner"), b"ccid-verified-source-v1\n").unwrap();
        // The state a slot was left in: a retained store of a test's child, read-only, inside the owned root.
        read_only_store(&ccid.join("source-v1"));
        let owned = StableSource::prepare(&source, &target).unwrap();
        assert!(fs::read_dir(&ccid).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".aside-")));
        assert_eq!(
            fs::read_to_string(owned.path().join("value")).unwrap(),
            "source"
        );
        // Dropping the source removes it even when a run left read-only directories in it.
        read_only_store(owned.path());
        let path = owned.path().to_owned();
        drop(owned);
        assert!(!path.exists());
        // The short scratch, `/tmp/ccid-<digest>`, in exactly that state.
        let Some(scratch) = StableSource::short_scratch(&target) else {
            return; // no writable /tmp here
        };
        read_only_store(scratch.path());
        let root = scratch.path().to_owned();
        std::mem::forget(scratch);
        let scratch = StableSource::short_scratch(&target).unwrap();
        assert_eq!(scratch.path(), root);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        drop(scratch);
        assert!(!root.exists());
    }

    /// Read-only directories in a cut-off target, at its top or deeper, stop neither the move nor the removal, also not
    /// when the next build is cut off too.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_cut_off_target_with_read_only_directories_is_set_aside() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().is_root() {
            return;
        }
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("target");
        let deadline = Instant::now() + Duration::from_secs(5);
        drop(lock_target(&target, deadline).unwrap());
        let aside = target.join(".ccid/cut-off");
        for _ in 0..2 {
            read_only_store(&target.join("tmp"));
            fs::create_dir(target.join("top")).unwrap();
            fs::set_permissions(target.join("top"), fs::Permissions::from_mode(0o555)).unwrap();
            fs::write(target.join(".rustc_info.json"), "{}").unwrap();
            fs::write(target.join(".ccid/boot"), "an-earlier-boot").unwrap();
            // This job fails: what was set aside stays.
            drop(lock_target(&target, deadline).unwrap());
            assert!(!target.join("tmp").exists() && !target.join("top").exists());
            assert!(aside.join("tmp").exists() && aside.join("top").exists());
        }
        let (_, held) = lock_target(&target, deadline).unwrap();
        held.succeeded();
        assert!(!aside.exists());
    }

    /// Cargo's files alone are no build: `cargo metadata` leaves them too.
    #[test]
    fn a_target_is_warm_for_the_toolchain_that_built_there() {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path();
        let warm = |toolchain: &str| {
            remember_toolchain(target, "rustc 1").unwrap();
            built_with(target, toolchain)
        };
        fs::create_dir(target.join(".ccid")).unwrap();
        fs::write(target.join(".rustc_info.json"), "{}").unwrap();
        assert!(!warm("rustc 1"));
        fs::create_dir(target.join("debug")).unwrap();
        assert!(warm("rustc 1") && !warm("rustc 2"));
        fs::remove_dir(target.join("debug")).unwrap();
        assert!(!built_with(target, "rustc 1"));
        fs::create_dir(target.join("debug")).unwrap();
        set_aside(target, &target.join(".ccid/cut-off")).unwrap();
        fs::create_dir(target.join("debug")).unwrap();
        assert!(!built_with(target, "rustc 1"));
    }

    /// What a proving run built is gone for whoever holds the target next, whatever time the files claim.
    #[cfg(unix)]
    #[test]
    fn what_an_unproven_run_built_is_removed_before_the_next_use() {
        let temp = tempfile::TempDir::new().unwrap();
        let deadline = || Instant::now() + Duration::from_secs(5);
        let (target, held) = lock_target(&temp.path().join("target"), deadline()).unwrap();
        let write = |name: &str| {
            let path = target.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, name).unwrap();
            let old = UNIX_EPOCH + Duration::from_secs(1);
            File::open(&path).unwrap().set_modified(old).unwrap();
        };
        let there = |name: &str| target.join(name).exists();
        write("debug/deps/before");
        write("debug/deps/rewritten");
        write("debug/incremental/unit/before");
        write("debug/incremental/other/before");
        write(".ccid/typescript/before");
        thread::sleep(Duration::from_millis(50));
        let mark = mark_unproven(&target).unwrap();
        write("debug/deps/rewritten");
        write("debug/deps/new");
        write("debug/incremental/unit/new");
        write(".ccid/typescript/new");
        drop(held);

        let (_, held) = lock_target(&target, deadline()).unwrap();
        assert!(!mark.exists() && !there("debug/deps/rewritten") && !there("debug/deps/new"));
        assert!(!there("debug/incremental/unit") && !there(".ccid/typescript/new"));
        assert!(there("debug/deps/before") && there(".ccid/typescript/before"));
        assert!(there("debug/incremental/other/before"));

        let mark = mark_unproven(&target).unwrap();
        write("debug/deps/new");
        fs::remove_file(mark).unwrap();
        drop(held);
        drop(lock_target(&target, deadline()).unwrap());
        assert!(there("debug/deps/new"), "a proven run keeps what it built");
    }

    /// Cargo builds through a linked profile folder, and what is behind it is not in the target directory.
    #[cfg(unix)]
    #[test]
    fn an_unproven_build_behind_a_link_is_not_used() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::TempDir::new().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        let library = temp.path().join("library");
        fs::create_dir_all(elsewhere.join("debug")).unwrap();
        fs::write(&library, "").unwrap();
        thread::sleep(Duration::from_millis(50));
        let deadline = || Instant::now() + Duration::from_secs(5);
        // Whether the products are still in their place when the next run takes the directory.
        let kept = |name: &str, link: &dyn Fn(&Path)| {
            let (target, held) =
                lock_target(&temp.path().join("targets").join(name), deadline()).unwrap();
            fs::create_dir(target.join("release")).unwrap();
            let mark = mark_unproven(&target).unwrap();
            link(&target);
            drop(held);
            drop(lock_target(&target, deadline()).unwrap());
            assert!(!mark.exists());
            assert!(
                elsewhere.join("debug").exists(),
                "nothing outside is removed"
            );
            target.join("release").exists()
        };
        assert!(kept("plain", &|_| ()));
        assert!(kept("inside", &|target| symlink(
            target.join("release"),
            target.join("debug")
        )
        .unwrap()));
        assert!(kept("library", &|target| symlink(
            &library,
            target.join("release/lib")
        )
        .unwrap()));
        assert!(!kept("folder", &|target| symlink(
            &elsewhere,
            target.join("debug")
        )
        .unwrap()));
        assert!(!kept("dangling", &|target| symlink(
            "nothing",
            target.join("release/lib")
        )
        .unwrap()));
        assert!(!kept("file", &|target| {
            fs::write(&library, "built").unwrap();
            symlink(&library, target.join("release/lib")).unwrap();
        }));
    }

    /// `<dir>/.tmpX/k/<digest>/content`, every directory 0o555, as the retained store leaves its entries.
    #[cfg(unix)]
    fn read_only_store(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let content = dir.join(".tmpX/k").join("ab".repeat(32)).join("content");
        fs::create_dir_all(&content).unwrap();
        fs::write(content.join("file"), "held").unwrap();
        for path in content.ancestors().take(4) {
            fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
        }
    }

    #[test]
    fn a_filesystem_error_names_the_operation_and_the_path() {
        let path = Path::new("/nowhere/.ccid/source-v1");
        let error = at::<()>(
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            "remove",
            path,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("cannot remove /nowhere/.ccid/source-v1"),
            "{error}"
        );
    }
}
