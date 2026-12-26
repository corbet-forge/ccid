//! What a proving run opened that is not in the read-set.
//!
//! The proving copy holds every file outside the read-set with placeholder content, and a check that needs
//! the content fails there. A check that tolerates garbage does not: `! grep -q refused docs/guide.md` passes
//! on a placeholder. So the files themselves are watched (inotify), and a run in which one of them was opened
//! has proven nothing, whatever it answered.
//!
//! * The watch lies on each file, not on its folder: an inode is opened by whatever name reaches it, a hard
//!   link, a link, a bind mount, `/proc/self/fd`, a folder opened before. A file can only leave its place by
//!   being moved or linked, and it keeps its watch then; one that is copied is opened for it. Files the run
//!   makes itself were never left out. A read counts as an opening: the caller may have had the file open.
//! * Watched are the copy, the staged copy the commands run in when there is one, git's object with the
//!   placeholder content (`git show` opens no file of the tree), and the same files in the checkout the copy was
//!   made from, which a script may name by an absolute path.
//! * Our own copying and staging are over when the watch is set: `ccid check` announces itself right before
//!   the first command and waits until every watch stands. Between the two nothing of ours opens such a file.
//! * The events are read when every process of the run has ended. The supervising `ccid check` adopts what the
//!   commands leave behind; one that is still alive then is reported, and the run proves nothing.
//! * Anything that is not known is no proof: a watch that cannot be set, a lost event, a run that announced
//!   nothing or did not say how it ended, a system without inotify.
use crate::{failure, set, Environment, Result};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The folder in which the proving run and its watcher find each other.
pub(crate) const VARIABLE: &str = "CCID_PROOF_WATCH";
/// Set for the `ccid check` below the one that supervises it.
const SUPERVISED: &str = "CCID_PROOF_SUPERVISED";
/// The run is about to start its first command; holds the folder it runs in.
const READY: &str = "ready";
/// Every watch stands, or (when it holds a text) none could be set.
const ARMED: &str = "armed";
/// Every process of the run has ended, or (when it holds a text) one has not.
const ENDED: &str = "ended";
/// The watched files, relative to the folder of the run, each with a zero byte after it.
const LEFT_OUT: &str = "left-out";

/// The build folder is empty: nothing was started.
const EMPTY: &str = "empty";
/// The mark on what this run builds (`cache::mark_unproven`), which goes when no watched file was opened.
const BUILT: &str = "built";

/// Files outside the read-set, as the watch needs them.
pub(crate) struct Watched<'a> {
    /// Relative paths: the same file in every root.
    pub files: &'a [String],
    pub copy: &'a Path,
    /// The checkout the copy was made from.
    pub checkout: &'a Path,
    /// Git's objects with the placeholder content, in the copy.
    pub objects: &'a [PathBuf],
}

/// What is known of a proving run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Watched from the first command to the last process, and none of the files was opened.
    Untouched,
    /// At least one was opened: the first, and how many others. `outside`: only in the checkout, where
    /// another program (an editor, a search) may have been the one.
    Opened {
        first: String,
        others: usize,
        outside: bool,
    },
    /// It cannot be told: an event was lost, or a process of the run still lives.
    Unknown(String),
    /// No watch could be set, so no command was started.
    Refused(String),
    /// The run ended before its first command.
    Unstarted,
    /// It would have built everything without the compile cache, so no command was started.
    EmptyFolder,
}

/// Write `text` as `name`, whole or not at all.
fn put(folder: &Path, name: &str, text: &str) -> Result<()> {
    let part = folder.join(format!("{name}.part"));
    fs::write(&part, text)?;
    fs::rename(part, folder.join(name))?;
    Ok(())
}

fn get(folder: &Path, name: &str) -> Option<String> {
    fs::read_to_string(folder.join(name)).ok()
}

/// The folder a watcher named for this run, taken out of the environment of the check's commands.
pub(crate) fn take(environment: &mut Environment) -> Option<PathBuf> {
    environment.remove(OsStr::new(SUPERVISED));
    environment.remove(OsStr::new(VARIABLE)).map(PathBuf::from)
}

/// The files that nobody in this proving run may open, ccid's own steps after the check included.
pub(crate) fn left_out(folder: &Path) -> Vec<PathBuf> {
    get(folder, LEFT_OUT)
        .unwrap_or_default()
        .split_terminator('\0')
        .map(PathBuf::from)
        .collect()
}

/// Prepare the build folder `target`, which this run holds. One in which this toolchain has not built yet is
/// refused: the run gets no compile cache and would build everything there.
pub(crate) fn build_in(folder: &Path, target: &Path, toolchain: Option<&str>) -> Result<()> {
    if toolchain.is_some_and(|toolchain| !crate::cache::built_with(target, toolchain)) {
        put(folder, EMPTY, "")?;
        return Err(failure("The build folder is empty: no proving run"));
    }
    let mark = crate::cache::mark_unproven(target)?;
    let mark = mark
        .to_str()
        .ok_or_else(|| failure("The build folder's path is not UTF-8"))?;
    put(folder, BUILT, mark)
}

/// Say that the first command is about to run in `root`, and wait until the watch stands.
pub(crate) fn announce(folder: &Path, root: &Path, deadline: Instant) -> Result<()> {
    let root = root
        .to_str()
        .ok_or_else(|| failure("The proving run's folder is not UTF-8"))?;
    put(folder, READY, root)?;
    loop {
        match get(folder, ARMED) {
            Some(reason) if reason.is_empty() => return Ok(()),
            Some(reason) => {
                return Err(failure(format!(
                    "The proving run cannot be watched: {reason}"
                )))
            }
            None if Instant::now() >= deadline
                || crate::INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) =>
            {
                return Err(failure("The proving run was never watched"));
            }
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{supervise, watch};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use rustix::{
        fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
        io::Errno,
        process::{set_child_subreaper, waitpid, Pid, WaitOptions},
    };
    use std::{
        collections::{BTreeSet, HashMap},
        mem::MaybeUninit,
        os::fd::OwnedFd,
        process::Command,
        sync::atomic::{AtomicBool, Ordering},
    };

    /// A watched file: its name (none for an object of git's), and whether it is the checkout's.
    #[derive(Clone, Default)]
    pub(super) struct File {
        pub name: String,
        pub checkout: bool,
    }

    /// The watches of one run.
    pub(super) struct Watches {
        queue: OwnedFd,
        /// The file behind each watch.
        names: HashMap<i32, File>,
    }

    impl Watches {
        pub(super) fn set(
            files: impl Iterator<Item = (PathBuf, File)>,
        ) -> std::result::Result<Self, String> {
            let queue = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)
                .map_err(|error| format!("inotify: {error}"))?;
            let mut names = HashMap::new();
            for (path, file) in files {
                let watch = inotify::add_watch(
                    &queue,
                    &path,
                    WatchFlags::OPEN | WatchFlags::ACCESS | WatchFlags::DONT_FOLLOW,
                )
                .map_err(|error| match error {
                    Errno::NOSPC => {
                        "the system's limit of inotify watches is reached (fs.inotify.max_user_watches)"
                            .to_owned()
                    }
                    error => format!("no watch on {}: {error}", path.display()),
                })?;
                names.entry(watch).or_insert(file);
            }
            Ok(Self { queue, names })
        }

        /// What the queue holds now.
        pub(super) fn read(&self) -> Answer {
            let mut buffer = [MaybeUninit::uninit(); 16 << 10];
            let mut reader = inotify::Reader::new(&self.queue, &mut buffer);
            let mut events = Vec::new();
            let error = loop {
                match reader.next() {
                    Ok(event) => events.push((event.wd(), event.events())),
                    Err(Errno::AGAIN) => break None,
                    Err(Errno::INTR) => {}
                    Err(error) => break Some(format!("the watch cannot be read: {error}")),
                }
            };
            answer(&self.names, &events, error)
        }
    }

    pub(super) fn answer(
        names: &HashMap<i32, File>,
        events: &[(i32, ReadFlags)],
        error: Option<String>,
    ) -> Answer {
        let mut first: Option<File> = None;
        let mut outside = true;
        let mut opened = BTreeSet::new();
        let mut unknown = error;
        for (watch, what) in events {
            if what.intersects(ReadFlags::OPEN | ReadFlags::ACCESS) {
                if opened.insert(*watch) {
                    let file = names.get(watch).cloned().unwrap_or_default();
                    outside &= file.checkout;
                    if first.as_ref().is_none_or(|known| known.name.is_empty()) {
                        first = Some(file);
                    }
                }
            } else if what.intersects(ReadFlags::QUEUE_OVERFLOW | ReadFlags::UNMOUNT) {
                unknown.get_or_insert_with(|| "events of the watch were lost".to_owned());
            }
        }
        match (first, unknown) {
            (Some(first), _) => Answer::Opened {
                first: if first.name.is_empty() {
                    "an object of git's with the content of a file outside the read-set".into()
                } else {
                    first.name
                },
                others: opened.len() - 1,
                outside,
            },
            (None, Some(reason)) => Answer::Unknown(reason),
            (None, None) => Answer::Untouched,
        }
    }

    /// Carry out the proving run `run`, which gets the folder to name in its environment ([`VARIABLE`]), and
    /// tell what it opened of `watched`.
    pub(crate) fn watch(
        watched: &Watched<'_>,
        run: impl FnOnce(&Path) -> Result<()>,
    ) -> (Result<()>, Answer) {
        let folder = match tempfile::Builder::new().prefix("ccid-watch-").tempdir() {
            Ok(folder) => folder,
            Err(error) => {
                let reason = format!("no folder for the watch: {error}");
                return (Err(failure(reason.clone())), Answer::Refused(reason));
            }
        };
        let folder = folder.path();
        let mut names = watched.files.join("\0");
        names.push('\0');
        if let Err(error) = put(folder, LEFT_OUT, &names) {
            let reason = format!("no folder for the watch: {error}");
            return (Err(failure(reason.clone())), Answer::Refused(reason));
        }
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let watcher = scope.spawn(|| arm(folder, watched, &over));
            let outcome = run(folder);
            over.store(true, Ordering::SeqCst);
            let answer = match watcher.join() {
                Ok(Ok(watches)) => match get(folder, ENDED) {
                    Some(text) if text.is_empty() => watches.read(),
                    Some(text) => Answer::Unknown(text),
                    None => Answer::Unknown("the proving run did not say how it ended".into()),
                },
                Ok(Err(_)) if get(folder, EMPTY).is_some() => Answer::EmptyFolder,
                Ok(Err(answer)) => answer,
                Err(_) => Answer::Refused("the watch failed".into()),
            };
            // Nothing of a placeholder is in what was built. A mark that stays costs a second build.
            if let (Answer::Untouched, Some(mark)) = (&answer, get(folder, BUILT)) {
                let _ = fs::remove_file(mark);
            }
            (outcome, answer)
        })
    }

    /// Wait for the run to announce itself, then set every watch.
    fn arm(
        folder: &Path,
        watched: &Watched<'_>,
        over: &AtomicBool,
    ) -> std::result::Result<Watches, Answer> {
        let root = loop {
            if let Some(root) = get(folder, READY) {
                break PathBuf::from(root);
            }
            if over.load(Ordering::SeqCst) {
                return Err(Answer::Unstarted);
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let staged = (!same(&root, watched.copy)).then_some(root.as_path());
        let named = |folder: &Path, checkout: bool| -> Vec<(PathBuf, File)> {
            let suffix = if checkout { " (in the checkout)" } else { "" };
            watched
                .files
                .iter()
                .map(|file| {
                    let name = format!("{file}{suffix}");
                    (folder.join(file), File { name, checkout })
                })
                .collect()
        };
        let files = named(watched.copy, false)
            .into_iter()
            .chain(staged.into_iter().flat_map(|stage| named(stage, false)))
            .chain(named(watched.checkout, true))
            .chain(
                watched
                    .objects
                    .iter()
                    .map(|path| (path.clone(), File::default())),
            );
        let watches = Watches::set(files);
        let refusal = watches.as_ref().err().cloned().unwrap_or_default();
        put(folder, ARMED, &refusal).map_err(|error| Answer::Refused(error.to_string()))?;
        watches.map_err(Answer::Refused)
    }

    fn same(one: &Path, other: &Path) -> bool {
        match (one.canonicalize(), other.canonicalize()) {
            (Ok(one), Ok(other)) => one == other,
            _ => false,
        }
    }

    /// In a proving run, start this very command once more and wait for every process it leaves behind. `None`:
    /// this is no proving run, or the supervised one, and the caller goes on.
    pub(crate) fn supervise() -> Option<Result<()>> {
        let folder = PathBuf::from(std::env::var_os(VARIABLE)?);
        if std::env::var_os(SUPERVISED).is_some() {
            return None;
        }
        Some(supervised(&folder))
    }

    fn supervised(folder: &Path) -> Result<()> {
        set_child_subreaper(Some(rustix::process::getpid()))?;
        let status = Command::new(std::env::current_exe()?)
            .args(std::env::args_os().skip(1))
            .env(SUPERVISED, "1")
            .status()?;
        put(folder, ENDED, &left_behind().unwrap_or_default())?;
        if status.success() {
            Ok(())
        } else {
            Err(failure(format!("the proving run failed ({status})")))
        }
    }

    /// A process of the run that has not ended. What the run killed at its end gets two seconds to go.
    fn left_behind() -> Option<String> {
        let limit = Instant::now() + Duration::from_secs(2);
        loop {
            let alive = match children() {
                Ok(alive) => alive,
                Err(error) => return Some(format!("its processes cannot be listed: {error}")),
            };
            let (pid, name) = alive.into_iter().next()?;
            if Instant::now() >= limit {
                return Some(format!("a process of the check still runs: {name} ({pid})"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The living children of this process. Those that have ended are reaped.
    fn children() -> std::io::Result<Vec<(i32, String)>> {
        let own = rustix::process::getpid().as_raw_nonzero().get();
        let mut alive = Vec::new();
        for entry in fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i32>().ok())
            else {
                continue;
            };
            // `pid (name) state parent ...`; the name may hold anything. A process that is gone has none.
            let Ok(stat) = fs::read(entry.path().join("stat")) else {
                continue;
            };
            let stat = String::from_utf8_lossy(&stat).into_owned();
            let Some((head, tail)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = tail.split_whitespace();
            let (state, parent) = (fields.next(), fields.next());
            if parent != Some(own.to_string().as_str()) {
                continue;
            }
            if matches!(state, Some("Z" | "X")) {
                let _ = waitpid(Pid::from_raw(pid), WaitOptions::NOHANG);
                continue;
            }
            let name = head.split_once('(').map_or(head, |(_, name)| name);
            alive.push((pid, name.to_owned()));
        }
        Ok(alive)
    }
}

/// Without inotify nothing can be told, so nothing is run.
#[cfg(not(target_os = "linux"))]
pub(crate) fn watch(
    _watched: &Watched<'_>,
    _run: impl FnOnce(&Path) -> Result<()>,
) -> (Result<()>, Answer) {
    let reason = "this system has no inotify".to_owned();
    (Err(failure(reason.clone())), Answer::Refused(reason))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn supervise() -> Option<Result<()>> {
    None
}

/// The environment of a proving run in `copy`: a variable that names the checkout, or something in it that
/// the copy holds, names the copy instead.
pub(crate) fn relocated(environment: &Environment, checkout: &Path, copy: &Path) -> Environment {
    let mut moved = environment.clone();
    for (name, value) in environment {
        let path = Path::new(value);
        if !path.is_absolute() {
            continue;
        }
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        let Ok(below) = path.strip_prefix(checkout) else {
            continue;
        };
        let there = if below.as_os_str().is_empty() {
            copy.to_owned()
        } else {
            copy.join(below)
        };
        if fs::symlink_metadata(&there).is_ok() {
            if let Some(name) = name.to_str() {
                set(&mut moved, name, there.as_os_str());
            }
        }
    }
    moved
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
