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

/// Asks an `io_uring` for the size of the file it is given, or the system when it gets no ring and may
/// do without.
const RING: &str = r#"import ctypes, errno, mmap, os, struct, sys
call = ctypes.CDLL(None, use_errno=True).syscall
parameters = ctypes.create_string_buffer(120)
ring = call(425, 4, parameters)
if ring < 0:
    assert ctypes.get_errno() == errno.ENOSYS and sys.argv[2] == "optional"
    print(os.stat(sys.argv[1]).st_size)
    sys.exit()
sq = struct.unpack_from("10I", parameters, 40)
cq = struct.unpack_from("10I", parameters, 80)
entries = struct.unpack_from("I", parameters, 0)[0]
rings = mmap.mmap(ring, max(sq[6] + 4 * entries, cq[5] + 16 * 2 * entries), offset=0)
work = mmap.mmap(ring, 64 * entries, offset=0x10000000)
path = ctypes.create_string_buffer(sys.argv[1].encode())
answer = ctypes.create_string_buffer(256)
struct.pack_into("BBHiQQIIQ", work, 0, 21, 0, 0, -100, ctypes.addressof(answer), ctypes.addressof(path), 0x200, 0, 0)
struct.pack_into("I", rings, sq[6], 0)
struct.pack_into("I", rings, sq[1], 1)
assert call(426, ring, 1, 1, 1, None, 0) == 1
result = struct.unpack_from("i", rings, cq[5] + 8)[0]
assert result == 0, os.strerror(-result)
print(struct.unpack_from("Q", answer, 40)[0])
"#;

/// A size asked for through a ring makes no system call. Without a ring the program asks the system, and a
/// program that cannot do without fails for a reason the message names.
#[test]
#[ignore]
fn measure_inputs_refuses_an_io_uring() {
    let script = tempfile::NamedTempFile::new().unwrap();
    fs::write(script.path(), RING).unwrap();
    let check = |need: &str| {
        format!(
            "cat src/a.txt >/dev/null && test $(python3 -I {} docs/guide.md {need}) = 6",
            script.path().display()
        )
    };
    // The program itself works, and does use its ring outside.
    let temp = fixture("true");
    let size = Command::new("python3")
        .arg("-I")
        .arg(script.path())
        .args(["docs/guide.md", "needed"])
        .current_dir(temp.path().join("repo"))
        .output()
        .unwrap();
    assert_eq!(size.stdout, b"6\n", "{size:?}");

    let (code, line, text) = measure(&fixture(&check("optional")));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        line["cache_inputs"],
        serde_json::json!([".ci/**", "docs/**", "src/**"]),
        "{text}"
    );
    let (code, line, text) = measure(&fixture(&check("needed")));
    assert_eq!(code, Some(1), "{text}");
    assert_eq!(line["measured"], false, "{text}");
    assert!(text.contains("it asked for an io_uring"), "{text}");
}
