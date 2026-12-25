//! The notice of `ccid render` about two checks that run the same tests.
use crate::Command;
use std::fs;
use tempfile::TempDir;

#[test]
fn render_says_which_checks_run_the_same_tests_and_passes() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for (path, content) in [
        ("Cargo.toml", "[package]\nname='one'\nversion='0.1.0'\nedition='2021'\n"),
        ("src/lib.rs", ""),
        (
            ".ci/ccid.toml",
            "schema=1\nproject='demo'\n[render]\nrender_schema=2\n\
             [checks.test]\nkind='cargo'\nall_features=true\n\
             [checks.default-features]\nkind='cargo'\nactions=['test']\n\
             [jobs.verify]\nscheduler='forgejo'\nruns_on='linux'\nchecks=['test','default-features']\nworkflow='ci'\ncommand=['ccid:run-declared-checks']\n",
        ),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    for arguments in [&["render"][..], &["render", "--check"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
            .args(arguments)
            .current_dir(root)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        assert!(
            said.contains(
                "ccid render: notice: checks default-features and test run the same tests"
            ),
            "{said}"
        );
    }
}
