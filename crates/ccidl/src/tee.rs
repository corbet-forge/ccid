//! Streaming a child's output instead of capturing it.
//!
//! A hung build must leave its output in the job log as it is written: output captured with
//! `.output()` vanishes when the job is killed, and a log that only appears at the end cannot be
//! watched. So a child whose failure line wants the last lines of its output is piped, and a
//! reader thread per stream tees each chunk to the parent's same stream (flushed as it arrives)
//! while keeping the last [`TAIL_LINES`] non-empty lines in a ring buffer for that line.
//!
//! After the child exits the readers get a short grace ([`READER_GRACE`]) to reach EOF. A reader
//! that is still blocked then is left behind (detached): the child may have left a background
//! process holding the inherited pipe — a fixture not stopped, a compiler-cache server — in
//! which case EOF never comes and an unbounded join would hang the run until the job timeout,
//! long after the child itself exited. A detached reader is reported in the result
//! ([`StreamedOutput::detached`]) and the tail collected so far is used.

use crate::{failure, Result};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Command, ExitStatus},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// How many lines of a streamed child's output a failure line repeats.
pub const TAIL_LINES: usize = 20;

/// How long the readers may still run after the child has exited before they are left behind:
/// long enough for the last chunk in flight to be read, short enough that a pipe held open by a
/// background process the child started does not hang the run.
pub const READER_GRACE: Duration = Duration::from_secs(5);

/// The last [`TAIL_LINES`] non-empty lines of one streamed output (or several, combined in order).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tail {
    lines: VecDeque<String>,
}

impl Tail {
    pub fn new() -> Self {
        Tail {
            lines: VecDeque::new(),
        }
    }

    /// Record one line (without its terminator); empty lines are not shown.
    pub fn push_line(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return;
        }
        if self.lines.len() >= TAIL_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line.to_owned());
    }

    /// The tails combined in the order given, capped at [`TAIL_LINES`] lines overall: a later
    /// tail's lines come last, as the captured stdout-then-stderr concatenation read.
    pub fn combined(tails: &[Tail]) -> Self {
        let mut combined = Tail::new();
        for tail in tails {
            for line in &tail.lines {
                combined.push_line(line);
            }
        }
        combined
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The lines joined with `\n`, no leading or trailing newline; empty when there are none.
    pub fn joined(&self) -> String {
        self.lines
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The lines as a suffix for a naming line: a leading `\n` and the joined lines, or empty
    /// when there is nothing to show.
    pub fn prefixed(&self) -> String {
        if self.is_empty() {
            String::new()
        } else {
            format!("\n{}", self.joined())
        }
    }
}

/// Where one piped stream goes: onto the parent's matching stream as it is written, or captured
/// without being shown (data the parent parses, like `nix build --print-out-paths`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDest {
    ParentStdout,
    ParentStderr,
    Capture,
}

/// The outcome of [`run_streamed`]: the child's status, the bytes it wrote to a captured stream
/// (empty for a streamed one), and the tail of each stream. When a reader was still blocked at
/// the end of [`READER_GRACE`] it is left running (detached) and [`StreamedOutput::detached`]
/// says so; the tails (and any captured bytes) are then what had been collected by then.
#[derive(Debug)]
pub struct StreamedOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stdout_tail: Tail,
    pub stderr_tail: Tail,
    pub detached: bool,
}

/// The state a reader thread publishes as it goes, so that a reader left behind at the grace
/// deadline still leaves its tail (and captured bytes) collected so far behind for the caller.
#[derive(Debug, Default)]
struct SharedOutput {
    tail: Tail,
    /// A final line without its terminator yet; counted in the tail only in a snapshot.
    pending: Vec<u8>,
    captured: Vec<u8>,
}

impl SharedOutput {
    fn snapshot(&self) -> (Vec<u8>, Tail) {
        let mut tail = self.tail.clone();
        if !self.pending.is_empty() {
            tail.push_line(&String::from_utf8_lossy(&self.pending));
        }
        (self.captured.clone(), tail)
    }
}

fn lock_shared(shared: &Mutex<SharedOutput>) -> std::sync::MutexGuard<'_, SharedOutput> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Tee `reader` to `sink`: every chunk is written and flushed to the sink as it arrives, its lines
/// feed a [`Tail`], and when `capture` the bytes are also kept. Publishes into `shared` as it goes
/// (so a caller that stops waiting still sees the tail collected so far) and returns once the
/// reader reaches EOF (or errors), with a final unterminated line still counted in the tail.
fn tee_loop<R, W>(mut reader: R, mut sink: W, capture: bool, shared: &Arc<Mutex<SharedOutput>>)
where
    R: Read,
    W: Write,
{
    let mut buffer = [0u8; 8192];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let chunk = &buffer[..read];
        let _ = sink.write_all(chunk);
        let _ = sink.flush();
        let mut state = lock_shared(shared);
        if capture {
            state.captured.extend_from_slice(chunk);
        }
        state.pending.extend_from_slice(chunk);
        while let Some(end) = state.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = state.pending.drain(..=end).collect();
            state.tail.push_line(&String::from_utf8_lossy(&line));
        }
    }
}

/// Tee `reader` to `sink`, streaming and tailing as [`tee_loop`] does; the thread returns once
/// the reader reaches EOF (or errors), with the captured bytes and the tail.
pub fn spawn_tee<R, W>(reader: R, sink: W, capture: bool) -> thread::JoinHandle<(Vec<u8>, Tail)>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let shared = Arc::new(Mutex::new(SharedOutput::default()));
    let published = Arc::clone(&shared);
    thread::spawn(move || {
        tee_loop(reader, sink, capture, &published);
        lock_shared(&published).snapshot()
    })
}

/// One reader of [`run_streamed`]: the thread sends its result on `receiver` when it finishes,
/// and `shared` holds what it has published so far for the case that it is left behind.
struct ReaderHandle {
    receiver: Receiver<(Vec<u8>, Tail)>,
    shared: Arc<Mutex<SharedOutput>>,
}

fn spawn_reader<R>(reader: R, dest: StreamDest) -> ReaderHandle
where
    R: Read + Send + 'static,
{
    let (sink, capture): (Box<dyn Write + Send>, bool) = match dest {
        StreamDest::ParentStdout => (Box::new(io::stdout()), false),
        StreamDest::ParentStderr => (Box::new(io::stderr()), false),
        StreamDest::Capture => (Box::new(io::sink()), true),
    };
    let shared = Arc::new(Mutex::new(SharedOutput::default()));
    let (send, receiver) = mpsc::channel();
    let published = Arc::clone(&shared);
    thread::spawn(move || {
        tee_loop(reader, sink, capture, &published);
        let _ = send.send(lock_shared(&published).snapshot());
    });
    ReaderHandle { receiver, shared }
}

/// Collect one reader's result, waiting only until the shared `deadline` (the end of
/// [`READER_GRACE`] after the child exited). `Ok(Some(_))` is the reader's result, `Ok(None)`
/// means it had not finished by the deadline and is left running, its published state then
/// being the result so far; a reader that died without sending fails the run, as a failed
/// thread join did.
fn collect_reader(
    reader: &ReaderHandle,
    deadline: Instant,
    name: &str,
) -> Result<Option<(Vec<u8>, Tail)>> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match reader.receiver.recv_timeout(remaining) {
        Ok(result) => Ok(Some(result)),
        // Not finished by the deadline: left running; the snapshot is what it had collected.
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(RecvTimeoutError::Disconnected) => {
            Err(failure(format!("the {name} streaming thread failed")))
        }
    }
}

/// Run `command` with stdout and stderr piped to tee readers ([`spawn_tee`]), streaming each to
/// its [`StreamDest`] as the child writes it, and wait for the child. Then the readers get
/// [`READER_GRACE`] to reach EOF: one still blocked after that (a background process the child
/// left holding the inherited pipe) is detached — left running, with the tail collected so far
/// used and [`StreamedOutput::detached`] set — rather than hanging the run. Stdin is the
/// caller's to set; the reader that finds no pipe fails the run.
pub fn run_streamed(
    command: &mut Command,
    stdout: StreamDest,
    stderr: StreamDest,
) -> Result<StreamedOutput> {
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    let stdout_reader = child
        .stdout
        .take()
        .ok_or_else(|| failure("the streamed child has no stdout"))?;
    let stderr_reader = child
        .stderr
        .take()
        .ok_or_else(|| failure("the streamed child has no stderr"))?;
    let stdout_tee = spawn_reader(stdout_reader, stdout);
    let stderr_tee = spawn_reader(stderr_reader, stderr);
    let status = child.wait()?;
    let deadline = Instant::now() + READER_GRACE;
    let stdout_result = collect_reader(&stdout_tee, deadline, "stdout")?;
    let stderr_result = collect_reader(&stderr_tee, deadline, "stderr")?;
    let detached = stdout_result.is_none() || stderr_result.is_none();
    // A reader left behind still leaves what it collected so far.
    let (stdout, stdout_tail) =
        stdout_result.unwrap_or_else(|| lock_shared(&stdout_tee.shared).snapshot());
    let (_, stderr_tail) =
        stderr_result.unwrap_or_else(|| lock_shared(&stderr_tee.shared).snapshot());
    Ok(StreamedOutput {
        status,
        stdout,
        stdout_tail,
        stderr_tail,
        detached,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::time::Instant as TestInstant;

    #[test]
    fn the_tail_keeps_the_last_twenty_non_empty_lines() {
        let mut tail = Tail::new();
        for line in ["out1", "out2", "", "err-final"] {
            tail.push_line(line);
        }
        assert_eq!(tail.prefixed(), "\nout1\nout2\nerr-final");
        for n in 0..30 {
            tail.push_line(&format!("line{n}"));
        }
        let shown = tail.prefixed();
        assert!(!shown.contains("line0"), "{shown}");
        assert!(shown.contains("line29"), "{shown}");
        assert!(shown.ends_with("line29"), "{shown}");
        assert_eq!(Tail::new().prefixed(), "");
        let mut one = Tail::new();
        one.push_line("ok");
        assert_eq!(one.prefixed(), "\nok");
        // Combined in order, stdout's tail then stderr's, capped overall.
        let mut head = Tail::new();
        for n in 0..15 {
            head.push_line(&format!("out{n}"));
        }
        let mut last = Tail::new();
        for n in 0..15 {
            last.push_line(&format!("err{n}"));
        }
        let both = Tail::combined(&[head, last]).joined();
        assert!(!both.contains("out0"), "{both}");
        assert!(both.contains("out14"), "{both}");
        assert!(both.ends_with("err14"), "{both}");
        assert_eq!(both.lines().count(), TAIL_LINES);
    }

    /// A line the child prints before sleeping must reach the stream before the child ends:
    /// it is read here, through a pipe, with a timeout shorter than the sleep. Captured output
    /// (`.output()`) would not surface it until the child exited — and never, if killed.
    #[cfg(unix)]
    #[test]
    fn a_printed_line_reaches_the_stream_before_the_child_ends() {
        use std::io::BufRead;
        let (read_end, write_end) = io::pipe().unwrap();
        let mut child = Command::new("sh")
            .args(["-c", "printf 'early\\n'; sleep 3; printf 'late\\n' >&2"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let tee = spawn_tee(stdout, write_end, false);
        let (send, receive) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut reader = io::BufReader::new(read_end);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = send.send(line);
        });
        let line = receive
            .recv_timeout(Duration::from_secs(2))
            .expect("the printed line streamed before the child ended");
        assert_eq!(line, "early\n");
        assert!(
            child.try_wait().unwrap().is_none(),
            "the child still sleeps"
        );
        assert!(child.wait().unwrap().success());
        let (_, tail) = tee.join().unwrap();
        assert_eq!(tail.joined(), "early");
    }

    /// A background process holding the inherited pipe must not hang the run after the child
    /// exits: the readers get their grace, are then left behind (reported detached), and what
    /// they collected so far — here the child's one line — is the tail.
    #[cfg(unix)]
    #[test]
    fn a_background_process_holding_the_pipe_does_not_hang_the_run() {
        let start = TestInstant::now();
        let output = run_streamed(
            Command::new("sh").args(["-c", "sleep 30 & echo x"]),
            StreamDest::ParentStdout,
            StreamDest::ParentStderr,
        )
        .unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "the run returned after {elapsed:?}, past the grace and a margin"
        );
        assert!(output.status.success());
        assert!(output.detached, "the held reader is reported detached");
        assert_eq!(output.stdout_tail.joined(), "x");
    }
}
