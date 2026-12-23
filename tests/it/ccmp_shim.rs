//! `kind = "ccmp"`, Apple rows: the library links the running program as `ccmp-zig` and hands that name to
//! cargo-zigbuild, so ccid started under it has to be the zig shim.
use std::process::Command;

#[test]
fn started_as_ccmp_zig_it_runs_the_real_zig() {
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("ccmp-zig");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ccid"), &shim).unwrap();
    let zig = dir.path().join("zig");
    crate::write_program(&zig, "#!/bin/sh\necho \"real zig: $*\"\n");
    let out = Command::new(&shim)
        .arg("version")
        .env("CCMP_ZIG_REAL", &zig)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "real zig: version\n");
}
