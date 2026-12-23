//! Real Cargo verifies routing without injecting storage paths into compiler env.
#![forbid(unsafe_code)]
use crate::Command;
use std::fs;

#[test]
fn typed_cargo_routes_owned_targets_without_overwriting_declared_environment() {
    let temp = tempfile::tempdir().unwrap();
    for explicit in [false, true] {
        let root = temp
            .path()
            .join(if explicit { "explicit" } else { "automatic" });
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='target-routing-fixture'\nversion='0.0.0'\nedition='2021'\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.lock"),
            "version=4\n[[package]]\nname='target-routing-fixture'\nversion='0.0.0'\n",
        )
        .unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn value() -> u32 { 7 }\n").unwrap();
        fs::write(
            root.join("build.rs"),
            r#"fn main() {
            std::fs::write(std::env::var_os("CCID_FIXTURE_TARGET_REPORT").unwrap(),
                std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "absent".into())).unwrap();
        }"#,
        )
        .unwrap();
        fs::write(root.join("ccid.toml"), "schema=1\nproject='target-routing-fixture'\n[checks.build]\nkind='cargo'\nactions=['build','clippy']\n").unwrap();
        let report = root.join("observed-target");
        let target = root.join("explicit-target");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .args(["check", "--repo"])
            .arg(&root)
            .args(["--manifest", "ccid.toml", "--check", "build"])
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/fixtures/target-routing",
            )
            .env("CI_CACHE_ROOT", root.join("cache"))
            .env("CCID_FIXTURE_TARGET_REPORT", &report)
            .env("CI_JOBS", "2")
            .env("CI_TIMEOUT", "90")
            .env_remove("CCID_RESULT_CACHE")
            .env_remove("CCID_CACHE_CHILD")
            .env_remove("CCID_TARGET_LOCK_HELD")
            .env_remove("CCID_RECEIPT")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER");
        if explicit {
            command.env("CARGO_TARGET_DIR", &target);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(&report).unwrap(),
            if explicit {
                target.to_string_lossy().into_owned()
            } else {
                "absent".into()
            }
        );
        let plan: serde_json::Value = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|v| v["event"] == "plan")
            .unwrap();
        assert!(
            std::path::Path::new(plan["target_directory"].as_str().unwrap())
                .join("debug/libtarget_routing_fixture.rlib")
                .is_file()
        );
    }
}

/// A crash can leave a build product at its full length and holding only zero bytes; Cargo compares times
/// and takes it as finished. A mark of an earlier boot in the directory says so, and the build starts afresh.
#[test]
#[cfg(target_os = "linux")]
fn a_build_cut_off_in_an_earlier_boot_is_built_afresh() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let target = root.join("target");
    for (path, text) in [
        ("Cargo.toml", "[package]\nname='cut-off-fixture'\nversion='0.0.0'\nedition='2021'\n[dependencies]\nshout={path='shout'}\n[workspace]\n"),
        ("Cargo.lock", "version=4\n[[package]]\nname='cut-off-fixture'\nversion='0.0.0'\ndependencies=['shout']\n[[package]]\nname='shout'\nversion='0.0.0'\n"),
        ("src/lib.rs", "shout::nothing!();\n"),
        ("shout/Cargo.toml", "[package]\nname='shout'\nversion='0.0.0'\nedition='2021'\n[lib]\nproc-macro=true\n"),
        ("shout/src/lib.rs", "#[proc_macro]\npub fn nothing(_: proc_macro::TokenStream) -> proc_macro::TokenStream { proc_macro::TokenStream::new() }\n"),
        ("ccid.toml", "schema=1\nproject='cut-off-fixture'\n[checks.build]\nkind='cargo'\nactions=['build']\n"),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
            .args(["check", "--repo"])
            .arg(&root)
            .args(["--manifest", "ccid.toml", "--check", "build"])
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/fixtures/cut-off",
            )
            .env("CI_CACHE_ROOT", root.join("cache"))
            .env("CARGO_TARGET_DIR", &target)
            .env("CI_JOBS", "2")
            .env("CI_TIMEOUT", "90")
            .env_remove("CI_COMMIT_SHA")
            .env_remove("CCID_RESULT_CACHE")
            .env_remove("CCID_CACHE_CHILD")
            .env_remove("CCID_TARGET_LOCK_HELD")
            .env_remove("CCID_RECEIPT")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .output()
            .unwrap();
        (
            output.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
    };
    let (passed, said) = run();
    assert!(passed, "{said}");
    let mark = target.join(".ccid/boot");
    assert!(!mark.exists(), "the mark goes with the job");

    // Where Cargo keeps a unit differs between its build layouts.
    let library = find_library(&target).expect("the macro was built");
    let built = fs::metadata(&library).unwrap();
    fs::write(&library, vec![0; usize::try_from(built.len()).unwrap()]).unwrap();
    fs::File::options()
        .write(true)
        .open(&library)
        .unwrap()
        .set_modified(built.modified().unwrap())
        .unwrap();
    // A new commit: the crate that uses the macro is compiled again.
    fs::write(
        root.join("src/lib.rs"),
        "shout::nothing!();\npub fn more() {}\n",
    )
    .unwrap();

    // Without a mark of an earlier boot the cache is kept, also by a job that fails.
    for held in [
        None,
        Some(fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap()),
    ] {
        if let Some(boot) = held {
            fs::write(&mark, boot.trim()).unwrap();
        }
        let (passed, said) = run();
        assert!(!passed, "{said}");
        assert!(!said.contains("target-cut-off"), "{said}");
        assert!(library.exists() && !mark.exists(), "{said}");
    }

    fs::write(&mark, "an-earlier-boot").unwrap();
    let (passed, said) = run();
    assert!(passed, "{said}");
    assert!(said.contains("\"event\":\"target-cut-off\""), "{said}");
    assert!(
        !mark.exists() && !target.join(".ccid/cut-off").exists(),
        "{said}"
    );
}

#[cfg(target_os = "linux")]
fn find_library(directory: &std::path::Path) -> Option<std::path::PathBuf> {
    fs::read_dir(directory).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            find_library(&path)
        } else {
            path.extension().is_some_and(|e| e == "so").then_some(path)
        }
    })
}
