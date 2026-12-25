//! Ask each branch for its head before Cargo is started: a package whose lock already pins that
//! commit has nothing to float. Cargo fetches the sources of `update -p` one after the other and
//! holds the shared package-cache lock while it does; one `git ls-remote` per source, side by
//! side, takes no lock.

use super::{branch_tracking, Selection};
use crate::{compile_cache, failure, Environment, Result};
use ccidl::is_hex;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Questions in flight at once. They all go to the one forge: enough that forty sources take a
/// few round trips, few enough to be an ordinary client of it.
const PARALLEL: usize = 8;
/// A question that takes this long has failed. A healthy answer takes well under a second, and a
/// failed one only hands the source to Cargo.
const TIMEOUT: Duration = Duration::from_secs(30);

/// One `(address, branch)` to ask about.
type Question = (String, String);

/// What the branches said.
pub(super) struct Moved {
    /// The selected packages whose lock does not pin their branch's head, per lock path.
    pub(super) packages: Selection,
    /// The answered head of every moved source, per lock path and source URL (without `git+`
    /// and without `#<commit>`): the commit a hash swap writes behind `#`. A lock with any
    /// moved package that did not answer contributes nothing: its moved packages all reach
    /// Cargo, never a partial swap.
    pub(super) heads: BTreeMap<(String, String), String>,
    /// Distinct `(address, branch)` pairs asked.
    pub(super) asked: usize,
    /// How many of them have a head that some lock does not pin, or did not answer.
    pub(super) moved: usize,
}

/// The part of `selected` that Cargo has to resolve. A question without an answer counts as
/// moved: Cargo then decides, and reports its own error.
pub(super) fn moved(
    committed: &BTreeMap<String, Vec<u8>>,
    selected: &Selection,
    environment: &Environment,
) -> Result<Moved> {
    let mut packages = Vec::new();
    for (lock, specs) in selected {
        let text = committed
            .get(lock)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .ok_or_else(|| failure(format!("Lock {lock} is not UTF-8")))?;
        packages.extend(
            branch_tracking(lock, text)?
                .into_iter()
                .filter(|package| specs.contains(&package.spec)),
        );
    }
    let questions: Vec<Question> = packages
        .iter()
        .filter_map(|package| package.question.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let heads = ask(&questions, environment);
    let mut result = Selection::new();
    let mut answered = BTreeMap::new();
    let mut moved = BTreeSet::new();
    // Only a lock whose every moved-or-asked package was answered is complete enough for a
    // hash swap: a missing answer for one source must never let the others swap alone, or
    // Cargo accepts the partial lock from its cache and the missing move is silently lost.
    let mut complete: BTreeSet<String> = packages
        .iter()
        .map(|package| package.lock.clone())
        .collect();
    for package in &packages {
        let head = package
            .question
            .as_ref()
            .and_then(|question| heads.get(question));
        if head.is_none() {
            complete.remove(&package.lock);
        }
    }
    for package in packages {
        let head = package
            .question
            .as_ref()
            .and_then(|question| heads.get(question));
        if head != Some(&package.commit) {
            moved.insert(package.question.clone());
            if let (Some(head), true) = (head, complete.contains(&package.lock)) {
                answered.insert((package.lock.clone(), package.url.clone()), head.clone());
            }
            result
                .entry(package.lock.clone())
                .or_default()
                .insert(package.spec.clone());
        }
    }
    Ok(Moved {
        packages: result,
        heads: answered,
        asked: questions.len(),
        moved: moved.len(),
    })
}

/// The heads that answered.
fn ask(questions: &[Question], environment: &Environment) -> BTreeMap<Question, String> {
    let Some(git) = compile_cache::executable(environment, "git") else {
        return BTreeMap::new();
    };
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut heads = Vec::new();
        while let Some(question) = questions.get(next.fetch_add(1, Ordering::Relaxed)) {
            let mut command = Command::new(&git);
            command.env_clear().envs(environment.iter());
            if let Some(head) = head_of(command, question) {
                heads.push((question.clone(), head));
            }
        }
        heads
    };
    thread::scope(|scope| {
        let workers: Vec<_> = (0..PARALLEL.min(questions.len()))
            .map(|_| scope.spawn(worker))
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap_or_default())
            .collect()
    })
}

/// The commit of one branch, or nothing when git does not say it in time.
fn head_of(mut git: Command, (address, branch): &Question) -> Option<String> {
    let reference = format!("refs/heads/{branch}");
    // Outside every repository, as Cargo's own fetches are: no checkout's configuration applies.
    let mut child = git
        .args(["ls-remote", "--quiet", "--", address, &reference])
        .current_dir("/")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                // The pipe is not read: a transport helper of the killed git may still hold it.
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut listing = String::new();
    child.stdout.take()?.read_to_string(&mut listing).ok()?;
    // The pattern also matches the tail of longer names: only the exact reference counts.
    listing.lines().find_map(|line| {
        let (commit, name) = line.split_once('\t')?;
        (name == reference && is_hex(commit, 40)).then(|| commit.to_owned())
    })
}
