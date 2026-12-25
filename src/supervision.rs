//! Keep command cleanup alive when an enclosing executor kills only its child.
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    process::{Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub fn execute() -> io::Result<ExitStatus> {
    // The hook goes before `--`: what follows it is a command's own.
    let mut arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let end = arguments.iter().position(|argument| argument == "--");
    arguments.insert(end.unwrap_or(arguments.len()), "--parent-watch".into());
    let mut child = Command::new(std::env::current_exe()?)
        .args(arguments)
        .process_group(0)
        .stdin(Stdio::piped())
        .spawn()?;
    // Only this process retains the writer. The kernel closes it even on
    // SIGKILL; the isolated supervisor then performs its ordinary cleanup.
    let mut liveness = child.stdin.take();
    let mut stopped: Option<Instant> = None;
    loop {
        // The first signal closes the pipe. The supervised process has a group of its own, so the
        // signal of a second stop is passed on to it (it ends a fixture's teardown).
        if ccid::INTERRUPTED.swap(false, Ordering::SeqCst) {
            match stopped {
                None => {
                    stopped = Some(Instant::now());
                    drop(liveness.take());
                }
                Some(first) if first.elapsed() > ccid::ONE_STOP => ccid::terminate(child.id()),
                Some(_) => {}
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                ccid::INTERRUPTED.fetch_or(stopped.is_some(), Ordering::SeqCst);
                return Ok(status);
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                drop(liveness.take());
                return Err(error);
            }
        }
    }
}

pub fn watch_parent() -> io::Result<()> {
    // Whether this process was signalled itself: a stop that reaches both processes must count once,
    // not once more when the pipe closes afterwards.
    let signalled = Arc::new(AtomicBool::new(false));
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&signalled))?;
    }
    thread::Builder::new()
        .name("ccid-parent".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            let mut byte = [0];
            loop {
                match input.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !signalled.load(Ordering::SeqCst) {
                ccid::INTERRUPTED.store(true, Ordering::SeqCst);
            }
        })?;
    Ok(())
}
