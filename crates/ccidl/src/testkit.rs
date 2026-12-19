//! Helpers for tests only: writing fake programs without the race the integration tests avoid.

/// Write a program a test, or a process it starts, will run. The file is written by a child
/// process, so this test process never holds a writable descriptor of it: a fork on another test
/// thread cannot carry one into its own child, and running the file never meets "Text file busy"
/// (ETXTBSY), which writing and running in the same process does under load.
#[cfg(unix)]
pub fn write_program(path: &std::path::Path, content: impl AsRef<[u8]>) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut writer = std::process::Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(content.as_ref())
        .unwrap();
    assert!(
        writer.wait().unwrap().success(),
        "cannot write {}",
        path.display()
    );
}

/// Elsewhere a plain write: the race is a property of fork and exec.
#[cfg(not(unix))]
pub fn write_program(path: &std::path::Path, content: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}
