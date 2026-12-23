//! Bounded command execution and owned process-tree cancellation.
use crate::{event, failure, validate_command, Environment, Result, INTERRUPTED};
#[cfg(unix)]
use process_wrap::std::{ChildWrapper, CommandWrap};
use serde_json::json;
use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    io::Read,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
};

/// A program given with a path separator is not looked up on `PATH`.
fn has_path_separator(program: &str) -> bool {
    program.contains('/') || (cfg!(windows) && program.contains('\\'))
}

/// Whether a bare program name resolves to a file in some `PATH` entry of the
/// job environment. A name that resolves but still cannot start (for example a
/// script whose `#!` interpreter is missing) is not absent from `PATH`.
fn resolves_on_path(program: &str, environment: &Environment) -> bool {
    let Some(path) = crate::value(environment, "PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        #[allow(unused_mut)]
        let mut found = dir.join(program).is_file();
        #[cfg(windows)]
        if !found {
            let pathext = crate::value(environment, "PATHEXT")
                .unwrap_or_else(|| "COM;EXE;BAT;CMD".to_owned());
            found = pathext
                .split(';')
                .any(|extension| dir.join(format!("{program}.{extension}")).is_file());
        }
        found
    })
}

/// Map only a spawn's own `NotFound` error: a bare name missing from the job
/// `PATH` names its `[runtime] tools` remedy, a program given with a path says
/// it does not exist or cannot be executed, and a program that does resolve
/// but cannot start is not reported as absent. Errors from before or after
/// the spawn (a missing working directory, an input file) keep their own
/// wording and never reach this mapping.
pub(crate) fn spawn_error(
    program: &str,
    environment: &Environment,
    root: &Path,
    error: std::io::Error,
) -> Box<dyn Error + Send + Sync> {
    if error.kind() != std::io::ErrorKind::NotFound {
        return Box::new(error);
    }
    // A spawn also reports NotFound when the working directory is missing:
    // which of the two failed is not observable from the error, so neither
    // claim is made and the original error stands.
    if !root.is_dir() {
        return Box::new(error);
    }
    if has_path_separator(program) {
        let candidate = Path::new(program);
        let candidate = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        };
        if candidate.is_file() {
            return failure(format!("`{program}` cannot be executed"));
        }
        return failure(format!("`{program}` does not exist or cannot be executed"));
    }
    if resolves_on_path(program, environment) {
        return failure(format!("`{program}` is on PATH but cannot be executed"));
    }
    failure(format!(
        "`{program}` is not on PATH; on a runner it comes from the repository's [runtime] tools (add \"{program}\")"
    ))
}

pub struct Runner {
    pub root: PathBuf,
    pub environment: Environment,
    pub deadline: Instant,
    pub nix_inventory: Option<(String, Vec<String>)>,
    events_to_stderr: bool,
    suppress_stderr: bool,
    suppress_stdout: bool,
    /// When set, what the commands print is forwarded through this process and the lines that say a test was skipped
    /// are collected here.
    pub notices: Option<crate::notices::Notices>,
}
/// One forwarding thread of a watched command.
#[cfg(unix)]
type Watcher = thread::JoinHandle<(Vec<u8>, crate::tee::Tail)>;

/// The last line a child has written, and when: what a command that its time limit ended was doing.
#[cfg(unix)]
#[derive(Default)]
struct LastLine {
    line: Vec<u8>,
    said: Option<(String, Instant)>,
}

#[cfg(unix)]
impl LastLine {
    fn hear(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if *byte == b'\n' || *byte == b'\r' {
                let text = String::from_utf8_lossy(&self.line).trim().to_owned();
                if !text.is_empty() {
                    self.said = Some((text.chars().take(300).collect(), Instant::now()));
                }
                self.line.clear();
            } else if self.line.len() < 1200 {
                self.line.push(*byte);
            }
        }
    }

    fn told(&self) -> String {
        match &self.said {
            Some((line, when)) => format!(
                "its last output, {} s before: {line}",
                when.elapsed().as_secs()
            ),
            None => "it had written no output".to_owned(),
        }
    }
}

/// A stream passed on to `out` and listened to for its last line.
#[cfg(unix)]
struct Heard<W> {
    out: W,
    last: std::sync::Arc<std::sync::Mutex<LastLine>>,
}

#[cfg(unix)]
impl<W: std::io::Write> std::io::Write for Heard<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.out.write_all(bytes)?;
        self.last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hear(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Forward both piped streams of `child` as they are written, noting the skip notices in them and the last line.
#[cfg(unix)]
fn watch(
    child: &mut OwnedChild,
    found: Option<&crate::notices::Notices>,
    last: &std::sync::Arc<std::sync::Mutex<LastLine>>,
) -> Result<Vec<Watcher>> {
    use crate::notices::Watched;
    let (Some(stdout), Some(stderr)) = (child.0.stdout().take(), child.0.stderr().take()) else {
        return Err(failure("Missing piped output"));
    };
    let out = Heard {
        out: std::io::stdout(),
        last: last.clone(),
    };
    let err = Heard {
        out: std::io::stderr(),
        last: last.clone(),
    };
    Ok(match found {
        Some(found) => vec![
            crate::tee::spawn_tee(stdout, Watched::new(out, found), false),
            crate::tee::spawn_tee(stderr, Watched::new(err, found), false),
        ],
        None => vec![
            crate::tee::spawn_tee(stdout, out, false),
            crate::tee::spawn_tee(stderr, err, false),
        ],
    })
}

/// What a child wrote last is still on its way once it has ended; a process that left its group may hold the pipes
/// open, so the wait is bounded.
#[cfg(unix)]
fn drain(watchers: &[Watcher]) {
    let drained = Instant::now() + crate::tee::READER_GRACE;
    while watchers.iter().any(|watcher| !watcher.is_finished()) && Instant::now() < drained {
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
struct OwnedChild(Box<dyn ChildWrapper>);
#[cfg(unix)]
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}
impl Runner {
    pub fn new(root: PathBuf, environment: Environment, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| failure("Deadline is out of range"))?;
        Self::until(root, environment, deadline)
    }

    pub fn until(root: PathBuf, environment: Environment, deadline: Instant) -> Result<Self> {
        Ok(Self {
            root,
            environment,
            deadline,
            nix_inventory: None,
            events_to_stderr: false,
            suppress_stderr: false,
            suppress_stdout: false,
            notices: None,
        })
    }
    /// Keep machine-readable stdout separate from process timing diagnostics.
    /// A runner with the same root, environment and deadline: a fixture's own commands.
    pub fn clone_for_fixture(&self) -> Self {
        Self {
            root: self.root.clone(),
            environment: self.environment.clone(),
            deadline: self.deadline,
            nix_inventory: None,
            events_to_stderr: self.events_to_stderr,
            suppress_stderr: self.suppress_stderr,
            suppress_stdout: self.suppress_stdout,
            notices: self.notices.clone(),
        }
    }
    pub fn with_stderr_events(mut self) -> Self {
        self.events_to_stderr = true;
        self
    }

    /// Remote diagnostics can contain credentials or attacker-controlled text.
    /// Retain exit status and timing, without forwarding the untrusted stream.
    pub fn without_child_stderr(mut self) -> Self {
        self.suppress_stderr = true;
        self
    }

    /// Never forward a subprocess's stdout (untrusted upstream logs or large
    /// evidence dumps); exit status and timing are retained. An explicit
    /// capture still takes precedence for trusted version probes.
    pub fn without_child_stdout(mut self) -> Self {
        self.suppress_stdout = true;
        self
    }

    pub fn command_event(&self, value: serde_json::Value) {
        if self.events_to_stderr {
            eprintln!("{value}");
        } else {
            event(value);
        }
    }
    pub fn run(&self, argv: &[String], capture: bool) -> Result<String> {
        validate_command(argv)?;
        if INTERRUPTED.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
            return Err(failure("Check interrupted or total deadline exceeded"));
        }
        self.run_command(argv, capture)
    }

    fn run_command(&self, argv: &[String], capture: bool) -> Result<String> {
        #[cfg(all(windows, feature = "windows-experimental"))]
        {
            crate::windows::run(self, argv, capture)
        }
        #[cfg(all(windows, not(feature = "windows-experimental")))]
        {
            Err(failure("Windows check execution requires an experimental native build; process-tree cancellation remains unverified"))
        }
        #[cfg(unix)]
        {
            self.run_unix(argv, capture)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(failure(
                "Owned process cancellation is unsupported on this platform",
            ))
        }
    }
    /// Capture bounded binary output with stdin read from a caller-owned file.
    /// The file is opened read-only; ownership, contents and lifetime remain the
    /// caller's responsibility. The ordinary `run` path keeps null stdin.
    pub fn run_bytes_with_input_file(
        &self,
        argv: &[String],
        input: &std::path::Path,
    ) -> Result<Vec<u8>> {
        validate_command(argv)?;
        if INTERRUPTED.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
            return Err(failure("Check interrupted or total deadline exceeded"));
        }
        #[cfg(unix)]
        {
            self.run_unix_bytes(argv, true, Some(input), None)
        }
        #[cfg(not(unix))]
        {
            let _ = input;
            Err(failure(
                "Binary input execution requires the verified Unix backend",
            ))
        }
    }
    #[cfg(unix)]
    fn run_unix(&self, argv: &[String], capture: bool) -> Result<String> {
        Ok(
            String::from_utf8(self.run_unix_bytes(argv, capture, None, None)?)?
                .trim()
                .to_owned(),
        )
    }
    #[cfg(unix)]
    fn run_unix_bytes(
        &self,
        argv: &[String],
        capture: bool,
        input: Option<&Path>,
        prefix: Option<usize>,
    ) -> Result<Vec<u8>> {
        let started = Instant::now();
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .current_dir(&self.root)
            .env_clear()
            .envs(&self.environment);
        command
            .stdin(match input {
                Some(path) => Stdio::from(std::fs::File::open(path)?),
                None => Stdio::null(),
            })
            .stderr(if self.suppress_stderr {
                Stdio::null()
            } else {
                Stdio::inherit()
            });
        command.stdout(if capture {
            Stdio::piped()
        } else if self.suppress_stdout {
            Stdio::null()
        } else {
            Stdio::inherit()
        });
        // Output is passed through ccid where it is watched for skip notices, and everywhere outside a terminal, so
        // that a command ended by its time limit can be told by what it said last.
        let shown = !capture && !self.suppress_stdout && !self.suppress_stderr;
        let watched = self.notices.as_ref().filter(|_| shown);
        let listen = shown
            && (watched.is_some()
                || !std::io::IsTerminal::is_terminal(&std::io::stdout())
                || cfg!(test));
        if listen {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut command = CommandWrap::from(command);
        #[cfg(unix)]
        command.wrap(process_wrap::std::ProcessGroup::leader());
        let mut child = OwnedChild(
            command
                .spawn()
                .map_err(|error| spawn_error(&argv[0], &self.environment, &self.root, error))?,
        );
        let last = std::sync::Arc::default();
        let watchers = if listen {
            watch(&mut child, watched, &last)?
        } else {
            Vec::new()
        };
        let reader = if capture {
            let stdout = child
                .0
                .stdout()
                .take()
                .ok_or_else(|| failure("Missing captured stdout"))?;
            let (send, receive) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout
                    .take(prefix.unwrap_or(16 * 1024 * 1024 + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes);
                let _ = send.send(result);
            });
            Some(receive)
        } else {
            None
        };
        let status = loop {
            if INTERRUPTED.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
                #[cfg(unix)]
                {
                    let _ = child.0.signal(15);
                    let grace = Instant::now() + Duration::from_secs(10);
                    while Instant::now() < grace {
                        if child.0.try_wait()?.is_some() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
                let _ = child.0.start_kill();
                let _ = child.0.wait();
                drain(&watchers);
                let mut why = if INTERRUPTED.load(Ordering::SeqCst) {
                    "interrupted"
                } else {
                    "time limit: it did not end within CI_TIMEOUT, which is no failed assertion"
                }
                .to_owned();
                if listen {
                    why.push_str("; ");
                    why.push_str(
                        &last
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .told(),
                    );
                }
                return Err(failure(format!(
                    "Check interrupted or timed out; its owned process group/job was terminated ({why})"
                )));
            }
            if prefix.is_some() {
                if let Some(Ok(output)) = reader.as_ref().map(|reader| reader.try_recv()) {
                    let bytes = output?;
                    let _ = child.0.start_kill();
                    let _ = child.0.wait();
                    if Some(bytes.len()) != prefix {
                        return Err(failure("Truncated object prefix"));
                    }
                    return Ok(bytes);
                }
            }
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            thread::sleep(Duration::from_millis(20));
        };
        // Do not let detached descendants retain the shared project cache or pipes.
        let _ = child.0.start_kill();
        drain(&watchers);
        #[cfg(unix)]
        if let Some(found) = watched.filter(|_| watchers.iter().any(|one| !one.is_finished())) {
            found
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .incomplete = true;
        }
        self.command_event(
            json!({"event":"command", "executable":Path::new(&argv[0]).file_name().map(|s|s.to_string_lossy()), "seconds":started.elapsed().as_secs_f64(), "exit_code":status.code()}),
        );
        if !status.success() && prefix.is_none() {
            return Err(failure(format!(
                "the command {} failed: {status}",
                Path::new(&argv[0])
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            )));
        }
        if let Some(reader) = reader {
            let bytes = reader.recv_timeout(Duration::from_secs(10)).map_err(|_| {
                failure("Captured output did not close after command termination")
            })??;
            if let Some(expected) = prefix {
                if bytes.len() != expected {
                    return Err(failure("Truncated object prefix"));
                }
            }
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(failure("Captured command output exceeded 16 MiB"));
            }
            return Ok(bytes);
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_command_ended_by_its_limit_is_told_by_its_last_line_and_its_silence() {
        let directory = tempfile::tempdir().unwrap();
        let runner = |seconds| {
            Runner::new(
                directory.path().into(),
                Environment::from([("PATH".into(), std::env::var_os("PATH").unwrap())]),
                Duration::from_secs(seconds),
            )
            .unwrap()
        };
        let run = |script: &str| {
            runner(2)
                .run(&["sh".into(), "-c".into(), script.into()], false)
                .unwrap_err()
                .to_string()
        };
        let told = run("echo Checking first; echo 'Checking last' >&2; exec sleep 30");
        assert!(told.contains("time limit"), "{told}");
        assert!(told.contains("its last output, "), "{told}");
        assert!(told.contains("s before: Checking"), "{told}");
        let told = run("exec sleep 30");
        assert!(told.contains("it had written no output"), "{told}");
    }

    #[test]
    fn suppressed_streams_discard_output_but_keep_status() {
        let directory = tempfile::tempdir().unwrap();
        let runner = Runner::new(
            directory.path().into(),
            Environment::new(),
            Duration::from_secs(5),
        )
        .unwrap()
        .without_child_stdout()
        .without_child_stderr();
        runner
            .run(&["echo".to_owned(), "upstream-noise".to_owned()], false)
            .unwrap();
        runner.run(&["false".to_owned()], false).unwrap_err();
    }

    #[test]
    fn explicit_capture_takes_precedence_over_suppression() {
        // Suppression without capture is unobservable by construction (the
        // stream goes to /dev/null), so this locks the documented precedence:
        // trusted probes still receive their output when capture is requested.
        let directory = tempfile::tempdir().unwrap();
        let runner = Runner::new(
            directory.path().into(),
            Environment::new(),
            Duration::from_secs(5),
        )
        .unwrap()
        .without_child_stdout()
        .without_child_stderr();
        assert_eq!(
            runner
                .run(&["echo".to_owned(), "probe-line".to_owned()], true)
                .unwrap(),
            "probe-line"
        );
    }

    #[cfg(unix)]
    fn runner_with_path(root: &Path, path: &Path) -> Runner {
        let mut environment = Environment::new();
        crate::set(&mut environment, "PATH", path.as_os_str());
        Runner::new(root.to_owned(), environment, Duration::from_secs(5)).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_bare_program_names_the_path_remedy() {
        let directory = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let runner = runner_with_path(directory.path(), empty.path());
        let error = runner
            .run(&["ccid-no-such-program".to_owned()], false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "`ccid-no-such-program` is not on PATH; on a runner it comes from the repository's [runtime] tools (add \"ccid-no-such-program\")"
            ),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_path_program_names_the_path_not_the_remedy() {
        let directory = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let runner = runner_with_path(directory.path(), empty.path());
        let missing = directory.path().join("no-such-program");
        let error = runner
            .run(&[missing.to_string_lossy().into_owned()], false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("does not exist or cannot be executed"),
            "{error}"
        );
        assert!(!error.contains("is not on PATH"), "{error}");
        assert!(!error.contains("[runtime]"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_found_but_unstartable_is_not_reported_absent() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let script = tools.path().join("ccid-broken-interpreter");
        // Written by a child process: a test that starts a program while this process holds the file open for writing lends
        // that descriptor to its child, and starting the file in that moment fails with "Text file busy" instead.
        std::fs::write(
            tools.path().join("text"),
            "#!/ccid/no/such/interpreter\necho hi\n",
        )
        .unwrap();
        assert!(std::process::Command::new("cp")
            .arg(tools.path().join("text"))
            .arg(&script)
            .status()
            .unwrap()
            .success());
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runner = runner_with_path(directory.path(), tools.path());
        let error = runner
            .run(&["ccid-broken-interpreter".to_owned()], false)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("is not on PATH"), "{error}");
        assert!(error.contains("cannot be executed"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_working_directory_is_not_reported_as_a_missing_program() {
        let directory = tempfile::tempdir().unwrap();
        let runner = Runner::new(
            directory.path().join("no-such-root"),
            Environment::new(),
            Duration::from_secs(5),
        )
        .unwrap();
        let error = runner
            .run(&["true".to_owned()], false)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("is not on PATH"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_input_file_is_not_reported_as_a_missing_program() {
        let directory = tempfile::tempdir().unwrap();
        let runner = runner_with_path(directory.path(), directory.path());
        let error = runner
            .run_bytes_with_input_file(
                &["true".to_owned()],
                &directory.path().join("no-such-input"),
            )
            .unwrap_err()
            .to_string();
        assert!(!error.contains("is not on PATH"), "{error}");
    }
}
