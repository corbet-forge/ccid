//! `ccid measure-inputs` end to end with a real strace. Ignored by default: it needs strace on
//! PATH, which build workers do not carry. Run it with
//! `cargo test --test it -- --ignored measure_inputs` and strace on PATH.
use crate::Command;
use std::{fs, path::Path};

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(repo)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn fixture(check: &str) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    for (path, content) in [
        ("src/a.txt", "a\n"),
        ("inputs/interviews/README.md", "kept\n"),
        ("README.md", "readme\n"),
        ("docs/guide.md", "guide\n"),
    ] {
        let file = repo.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        format!(
            "schema = 1\nproject = \"fixture\"\n\n[checks.probe]\nkind = \"commands\"\ncache = false\ncommands = [[\"sh\", \"-c\", {check:?}]]\n"
        ),
    )
    .unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "fixture"]);
    temp
}

fn measure(temp: &tempfile::TempDir) -> (Option<i32>, serde_json::Value, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["measure-inputs", "--check", "probe", "--repo"])
        .arg(temp.path().join("repo"))
        .env("TMPDIR", temp.path())
        .env("CARGO_TARGET_DIR", temp.path().join("target"))
        .env("CI_JOBS", "1")
        .env("CI_MIN_AVAILABLE_MB", "1")
        .env_remove("CCID_TARGET_LOCK_HELD")
        .env_remove("CCID_RESULT_CACHE")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.contains("\"measured\""))
        .unwrap_or("null");
    (
        output.status.code(),
        serde_json::from_str(line).unwrap_or(serde_json::Value::Null),
        format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr)),
    )
}

#[test]
#[ignore]
fn measure_inputs_keeps_what_the_check_touched_and_verifies_it() {
    // Reads a file below src/, lists a directory a test asserts, probes an optional file; never
    // looks at README.md or docs/.
    let temp = fixture(
        "cat src/a.txt >/dev/null && ls inputs >/dev/null && { test -e optional.txt || true; }",
    );
    let (code, line, text) = measure(&temp);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        line["cache_inputs"],
        serde_json::json!([
            ".ci/**",
            "inputs/**",
            "optional.txt",
            "optional.txt/**",
            "src/**"
        ]),
        "{text}"
    );
    assert_eq!(line["verified"], true, "{text}");
    // The provenance that lets the verdict key narrow to these inputs.
    let measured = &line["cache_inputs_measured"];
    assert_eq!(
        measured["commands"].as_str().map(str::len),
        Some(64),
        "{text}"
    );
    assert_eq!(
        measured["layout"].as_str().map(str::len),
        Some(64),
        "{text}"
    );
    assert_eq!(measured["date"].as_str().map(str::len), Some(10), "{text}");
}

/// A check that lists the repository root narrows: the listing shows names and kinds (bound by the
/// key), and only what the check stats, probes or reads after it is an input. Every runtime lists
/// a directory with the same syscall (`getdents64`); the ones on PATH are measured here.
#[test]
#[ignore]
fn measure_inputs_narrows_a_check_that_lists_the_root() {
    let mut listers = vec![(
        "sh",
        "ls . >/dev/null && test -e README.md && cat src/a.txt >/dev/null".to_owned(),
    )];
    let on_path = |program: &str| {
        std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
    };
    if on_path("node") {
        listers.push((
            "node",
            r#"node -e "const fs=require('fs'); fs.readdirSync('.'); fs.statSync('README.md'); fs.readFileSync('src/a.txt')""#.to_owned(),
        ));
    }
    if on_path("deno") {
        listers.push((
            "deno",
            r#"deno eval --quiet "for (const _ of Deno.readDirSync('.')) {} Deno.statSync('README.md'); Deno.readTextFileSync('src/a.txt')""#.to_owned(),
        ));
    }
    for (runtime, check) in listers {
        let temp = fixture(&check);
        let (code, line, text) = measure(&temp);
        assert_eq!(code, Some(0), "{runtime}: {text}");
        assert_eq!(line["narrowed"], true, "{runtime}: {text}");
        assert_eq!(line["verified"], true, "{runtime}: {text}");
        assert_eq!(
            line["cache_inputs_measured"]["root_listed"], true,
            "{runtime}: {text}"
        );
        let inputs: Vec<&str> = line["cache_inputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|glob| glob.as_str())
            .collect();
        // Stat'ed (README.md) and read (src/) entries are inputs; docs/ and inputs/ were only seen
        // by name in the listing.
        for kept in [".ci/**", "README.md", "src/**"] {
            assert!(inputs.contains(&kept), "{runtime}: {kept} in {inputs:?}");
        }
        for listed_only in ["docs/**", "inputs/**"] {
            assert!(
                !inputs.contains(&listed_only),
                "{runtime}: {listed_only} in {inputs:?}"
            );
        }
    }
}

#[test]
#[ignore]
fn measure_inputs_refuses_a_failing_check() {
    let temp = fixture("cat missing.txt");
    let (code, line, text) = measure(&temp);
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(line["measured"], false, "{text}");
}

/// Git's objects hold the content of every tracked file: no list of paths covers a check that opens one.
#[test]
#[ignore]
fn measure_inputs_narrows_nothing_for_a_check_that_reads_objects() {
    let temp = fixture("git show HEAD:docs/guide.md >/dev/null");
    let (code, line, text) = measure(&temp);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(line["narrowed"], false, "{text}");
    assert_eq!(line["cache_inputs"], serde_json::Value::Null, "{text}");
}
