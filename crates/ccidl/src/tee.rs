//! Streaming a child's output instead of capturing it.
//!
//! A hung build must leave its output in the job log as it is written: output captured with
//! `.output()` vanishes when the job is killed, and a log that only appears at the end cannot be
//! watched. So a child whose failure line wants the last lines of its output is piped, and a
//! reader thread per stream tees each chunk to the parent's same stream (flushed as it arrives)
//! while keeping the last [`TAIL_LINES`] non-empty lines in a ring buffer for that line.

use crate::{failure, Result};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Command, ExitStatus},
    thread,
};

/// How many lines of a streamed child's output a failure line repeats.
pub const TAIL_LINES: usize = 20;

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
/// (empty for a streamed one), and the tail of each stream.
#[derive(Debug)]
pub struct StreamedOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stdout_tail: Tail,
    pub stderr_tail: Tail,
}

/// Tee `reader` to `sink`: every chunk is written and flushed to the sink as it arrives, its lines
/// feed a [`Tail`], and when `capture` the bytes are also returned. The thread returns once the
/// reader reaches EOF (or errors), with a final unterminated line still counted in the tail.
pub fn spawn_tee<R, W>(
    mut reader: R,
    mut sink: W,
    capture: bool,
) -> thread::JoinHandle<(Vec<u8>, Tail)>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut tail = Tail::new();
        let mut pending: Vec<u8> = Vec::new();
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
            if capture {
                captured.extend_from_slice(chunk);
            }
            pending.extend_from_slice(chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                tail.push_line(&String::from_utf8_lossy(&line));
            }
        }
        if !pending.is_empty() {
            tail.push_line(&String::from_utf8_lossy(&pending));
        }
        (captured, tail)
    })
}

fn spawn_reader<R>(reader: R, dest: StreamDest) -> thread::JoinHandle<(Vec<u8>, Tail)>
where
    R: Read + Send + 'static,
{
    match dest {
        StreamDest::ParentStdout => spawn_tee(reader, io::stdout(), false),
        StreamDest::ParentStderr => spawn_tee(reader, io::stderr(), false),
        StreamDest::Capture => spawn_tee(reader, io::sink(), true),
    }
}

/// Run `command` with stdout and stderr piped to tee readers ([`spawn_tee`]), streaming each to
/// its [`StreamDest`] as the child writes it, and wait for the child and both readers. Stdin is
/// the caller's to set; the reader that finds no pipe fails the run.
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
    let (stdout, stdout_tail) = stdout_tee
        .join()
        .map_err(|_| failure("the stdout streaming thread failed"))?;
    let (_, stderr_tail) = stderr_tee
        .join()
        .map_err(|_| failure("the stderr streaming thread failed"))?;
    Ok(StreamedOutput {
        status,
        stdout,
        stdout_tail,
        stderr_tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::time::Duration;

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
}
