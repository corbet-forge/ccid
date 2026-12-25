//! A proving run that opened a file outside the read-set has proven nothing, whatever it answered
//! (`docs/verdicts.md`). The real program runs here, without an executor and without a tracer: the
//! measurement comes from a stand-in that names one file.
use crate::Command;
use std::{
    fs,
    path::{Path, PathBuf},
};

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

/// A repository whose check reads `src/a.txt` and is measured so.
struct Measured {
    temp: tempfile::TempDir,
    path: std::ffi::OsString,
}

/// Runs what it is asked to trace and says that it read `src/a.txt`.
pub(crate) const TRACER: &str = r#"#!/bin/sh
while [ "$1" != -- ]; do [ "$1" != -o ] || prefix=$2; shift; done
shift; "$@" || exit $?
{
  printf 'execve("/bin/sh", ["sh"], ["CCID_TARGET_LOCK_HELD=/nonexistent/stage"]) = 0\n'
  printf 'openat(AT_FDCWD<%s>, "src/a.txt", O_RDONLY) = 3<%s/src/a.txt>\n' "$PWD" "$PWD"
} >"$prefix.1"
"#;

/// The executor's cache, out of order: it says that it was asked, and the check runs without it.
const MOON: &str = "#!/bin/sh\necho \"$*\" >>\"${0%/*}/asked\"\nexit 1\n";

impl Measured {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        for (name, text) in [("tracer", TRACER), ("moon", MOON)] {
            use std::os::unix::fs::PermissionsExt;
            fs::write(bin.join(name), text).unwrap();
            fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths(
            [
                Path::new(env!("CARGO_BIN_EXE_ccid"))
                    .parent()
                    .unwrap()
                    .to_owned(),
                bin.clone(),
            ]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let fixture = Self { temp, path };
        let repo = fixture.repo();
        for (file, content) in [
            (".gitignore", ".ccid/\n.moon/\n/moon.yml\n"),
            (".ci/check.sh", "cat src/a.txt >/dev/null\n"),
            ("src/a.txt", "a\n"),
            ("docs/guide.md", "guide\n"),
            ("docs/deep/page.md", "page\n"),
        ] {
            let file = repo.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        let manifest = "schema = 1\nproject = 'watched'\n[checks.probe]\nkind = 'commands'\n\
                        commands = [['sh', '.ci/check.sh']]\ncache_tools = [['git', '--version']]\n";
        fs::write(repo.join(".ci/ccid.toml"), manifest).unwrap();
        git(&repo, &["init", "-q"]);
        fixture.commit("fixture");
        let output = fixture
            .ccid(&["measure-inputs", "--check", "probe", "--no-verify"])
            .arg("--strace")
            .arg(bin.join("tracer"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let line: serde_json::Value = text
            .lines()
            .rev()
            .find(|line| line.contains("\"measured\""))
            .and_then(|line| serde_json::from_str(line).ok())
            .unwrap_or_else(|| panic!("not measured: {output:?}"));
        assert_eq!(
            line["cache_inputs"],
            serde_json::json!([".ci/**", "src/**"]),
            "{text}"
        );
        // Only a released ccid's measurement narrows.
        let lines = line["manifest"]
            .as_str()
            .unwrap()
            .replace("\"unversioned\"", &format!("{:?}", "a".repeat(40)));
        fs::write(repo.join(".ci/ccid.toml"), format!("{manifest}{lines}\n")).unwrap();
        fixture.commit("measured");
        fixture
    }

    fn repo(&self) -> PathBuf {
        self.temp.path().join("repo")
    }

    fn commit(&self, message: &str) {
        git(&self.repo(), &["add", "-A"]);
        git(&self.repo(), &["commit", "-q", "-m", message]);
    }

    /// The check from now on: it reads `src/a.txt` as measured, and then does `more`.
    fn edit(&self, more: &str) {
        fs::write(
            self.repo().join(".ci/check.sh"),
            format!("cat src/a.txt >/dev/null\n{more}\n"),
        )
        .unwrap();
        self.commit("the check is edited");
    }

    fn ccid(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .args(args)
            .current_dir(self.repo())
            .env("PATH", &self.path)
            .env("TMPDIR", self.temp.path())
            .env("CARGO_TARGET_DIR", self.temp.path().join("target"))
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/checks/watched",
            )
            .env("CI_WORKSPACE", self.repo())
            .env("CI_JOBS", "1")
            .env("CI_MIN_AVAILABLE_MB", "1");
        for name in [
            "CCID_TARGET_LOCK_HELD",
            "CCID_RESULT_CACHE",
            "CCID_CHANNEL_FILE",
            "CI_COMMIT_SHA",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn cached(&self) -> Command {
        self.cached_check("probe")
    }

    fn cached_check(&self, check: &str) -> Command {
        let store = self.temp.path().join("store");
        fs::create_dir_all(&store).unwrap();
        let mut command = self.ccid(&["cached", "--check", check]);
        command.env("CCID_RESULT_CACHE", store);
        command
    }

    /// One cached run: whether it passed, and what it said.
    fn run(&self) -> (bool, String) {
        said(&mut self.cached())
    }
}

fn said(command: &mut std::process::Command) -> (bool, String) {
    let output = command.output().unwrap();
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// A check that refuses a content passes on a placeholder. Its proof would skip the commit that holds it.
#[test]
fn a_check_that_refuses_a_content_is_not_proven_by_a_copy_without_it() {
    let fixture = Measured::new();
    let (passed, text) = fixture.run();
    assert!(passed && text.contains("verdict-proof"), "{text}");
    fixture.edit("! grep -q refused docs/guide.md");
    let (passed, text) = fixture.run();
    assert!(passed, "{text}");
    fs::write(fixture.repo().join("docs/guide.md"), "refused\n").unwrap();
    fixture.commit("a refused content");
    let (passed, text) = fixture.run();
    assert!(!passed, "the refused content was skipped: {text}");
}

/// Every way to the content of a file outside the read-set is seen, and said in one line that names the
/// check and the file.
#[test]
fn a_file_outside_the_read_set_is_seen_whatever_way_it_is_opened() {
    let checkout = "docs/guide.md (in the checkout)";
    let object = "an object of git's";
    for (way, more, opened) in [
        ("its name", "cat docs/guide.md", "docs/guide.md"),
        (
            "a hard link",
            "ln docs/guide.md x; cat x; rm x",
            "docs/guide.md",
        ),
        (
            "a link",
            "ln -s docs/guide.md x; cat x; rm x",
            "docs/guide.md",
        ),
        (
            "another place",
            "mv docs/guide.md x; cat x; mv x docs/guide.md",
            "docs/guide.md",
        ),
        (
            "a descriptor",
            "exec 3<docs/guide.md; cat /proc/self/fd/3",
            "docs/guide.md",
        ),
        ("a copy of the tree", "cp -r docs x; rm -r x", "docs/"),
        ("an archive", "tar cf - docs | cat", "docs/"),
        ("a search", "grep -r refused . || true", "docs/"),
        ("git's objects", "git show HEAD:docs/guide.md", object),
        ("git's archive", "git archive HEAD | cat", object),
        ("an absolute path", "cat @REPO@/docs/guide.md", checkout),
        (
            "the folder it runs in",
            "cat \"$PWD/docs/guide.md\"",
            "docs/guide.md",
        ),
        (
            "a process in the background",
            "(cat docs/guide.md >/dev/null &) ; sleep 0.3",
            "docs/guide.md",
        ),
    ] {
        let fixture = Measured::new();
        let more = more.replace("@REPO@", fixture.repo().to_str().unwrap());
        fixture.edit(&format!("{{ {more}; }} >/dev/null"));
        let (passed, text) = fixture.run();
        assert!(passed, "{way}: {text}");
        let said: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("outside its measured inputs"))
            .collect();
        assert_eq!(said.len(), 1, "{way}: {text}");
        for part in [
            "\"probe\"",
            "\"remeasure\":true",
            &format!("opened {opened}"),
        ] {
            assert!(said[0].contains(part), "{way}: {part}: {}", said[0]);
        }
        // The pass counts for the whole tree only.
        fs::write(fixture.repo().join("docs/guide.md"), "another\n").unwrap();
        fixture.commit("another content");
        let (_, text) = fixture.run();
        assert!(!text.contains("\"verdict\":\"hit\""), "{way}: {text}");
    }
}

/// The proving run never asks the executor's cache, because a stored answer runs nothing, and neither does a
/// run that is told another commit than the one it finds.
#[test]
fn a_run_that_may_not_take_a_stored_answer_does_not_ask_for_one() {
    let fixture = Measured::new();
    let asked = || fixture.temp.path().join("bin/asked").exists();
    let (passed, text) = fixture.run();
    assert!(passed && text.contains("verdict-proof"), "{text}");
    assert!(!asked(), "{text}");

    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(fixture.repo())
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    fixture.edit("cat docs/guide.md >/dev/null");
    let (passed, text) = said(fixture.cached().env("CI_COMMIT_SHA", head.trim()));
    assert!(text.contains("no stored pass is read or written"), "{text}");
    assert!(passed && !asked(), "{text}");

    // The run on the whole tree does ask.
    let (passed, text) = fixture.run();
    assert!(passed && asked(), "{text}");
}

/// A change outside the read-set: the check with a list stays skipped, the one without runs. The digest of the
/// whole tree in the executor's keys takes nothing from the first.
fn only_the_check_without_a_list_runs_again(fixture: &Measured) {
    let repo = fixture.repo();
    let script = |name: &str| format!("cat src/a.txt >/dev/null\necho {name} >>../runs\n");
    fs::write(repo.join(".ci/check.sh"), script("listed")).unwrap();
    fs::write(repo.join(".ci/whole.sh"), script("whole")).unwrap();
    let manifest = repo.join(".ci/ccid.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        format!(
            "{text}[checks.whole]\nkind = 'commands'\ncommands = [['sh', '.ci/whole.sh']]\n\
             cache_tools = [['git', '--version']]\n"
        ),
    )
    .unwrap();
    fixture.commit("a check without a list");
    let runs = || {
        for check in ["probe", "whole"] {
            let (passed, text) = said(&mut fixture.cached_check(check));
            assert!(passed, "{check}: {text}");
        }
        fs::read_to_string(fixture.temp.path().join("runs")).unwrap()
    };
    assert_eq!(runs(), "listed\nwhole\n");
    assert_eq!(runs(), "listed\nwhole\n", "nothing changed");
    fs::write(repo.join("docs/guide.md"), "another\n").unwrap();
    fixture.commit("a change outside the list");
    assert_eq!(runs(), "listed\nwhole\nwhole\n");
}

#[test]
fn a_change_outside_the_list_runs_only_the_check_without_one() {
    only_the_check_without_a_list_runs_again(&Measured::new());
}

#[test]
#[ignore = "needs moon: CCID_TEST_MOON"]
fn a_change_outside_the_list_runs_only_the_check_without_one_with_the_executors_cache() {
    let fixture = Measured::new();
    let moon = fixture.temp.path().join("bin/moon");
    fs::remove_file(&moon).unwrap();
    std::os::unix::fs::symlink(std::env::var_os("CCID_TEST_MOON").unwrap(), moon).unwrap();
    only_the_check_without_a_list_runs_again(&fixture);
}

/// Looking at files is no opening: names, sizes, git's index. The run proves the read-set, and a changed
/// content outside it is skipped.
#[test]
fn a_check_that_only_looks_at_the_other_files_is_proven() {
    let fixture = Measured::new();
    fixture.edit(
        "{ ls -lR .; find . -newer src/a.txt; test -s docs/guide.md; git ls-files; \
         git status --porcelain; } >/dev/null",
    );
    let (passed, text) = fixture.run();
    assert!(passed && !text.contains("\"remeasure\":true"), "{text}");
    fs::write(fixture.repo().join("docs/guide.md"), "another\n").unwrap();
    fixture.commit("another content");
    let (passed, text) = fixture.run();
    assert!(passed && text.contains("\"verdict\":\"hit\""), "{text}");
}

/// A process that outlives the check may open a file after the last look, so its run proves nothing.
#[test]
fn a_process_that_outlives_the_check_leaves_no_proof() {
    let fixture = Measured::new();
    fixture.edit("setsid sleep 8 >/dev/null 2>&1 </dev/null &\nsleep 0.2");
    let (passed, text) = fixture.run();
    assert!(passed, "{text}");
    assert!(
        text.contains("a process of the check still runs: sleep"),
        "{text}"
    );
    assert!(text.contains("\"remeasure\":true"), "{text}");
}

/// The same in namespaces of its own, where the tracer loses a process and a mount gives a file another place.
#[test]
#[ignore = "needs user namespaces"]
fn a_file_is_seen_when_another_namespace_opens_it() {
    for (way, more) in [
        (
            "process ids",
            "unshare -r --pid --fork env -i PATH=\"$PATH\" cat docs/guide.md",
        ),
        (
            "a bind mount",
            "unshare -rm sh -c 'mkdir -p ../m && mount --bind docs ../m && cat ../m/guide.md'",
        ),
        (
            "an overlay",
            "unshare -rm sh -c 'mkdir -p ../m ../u ../w && mount -t overlay overlay \
             -o lowerdir=docs,upperdir=../u,workdir=../w,userxattr ../m && cat ../m/guide.md'",
        ),
    ] {
        let fixture = Measured::new();
        fixture.edit(&format!("{more} >/dev/null"));
        let (passed, text) = fixture.run();
        assert!(passed, "{way}: {text}");
        assert!(
            text.contains("the check opened docs/guide.md"),
            "{way}: {text}"
        );
    }
}

/// Opens and reads the file it is given through an `io_uring`: no system call names the file.
const RING: &str = r#"import ctypes, mmap, os, struct, sys
call = ctypes.CDLL(None, use_errno=True).syscall
parameters = ctypes.create_string_buffer(120)
ring = call(425, 4, parameters)
assert ring >= 0, os.strerror(ctypes.get_errno())
sq = struct.unpack_from("10I", parameters, 40)
cq = struct.unpack_from("10I", parameters, 80)
entries = struct.unpack_from("I", parameters, 0)[0]
rings = mmap.mmap(ring, max(sq[6] + 4 * entries, cq[5] + 16 * 2 * entries), offset=0)
work = mmap.mmap(ring, 64 * entries, offset=0x10000000)
path = ctypes.create_string_buffer(sys.argv[1].encode())
struct.pack_into("BBHiQQII", work, 0, 18, 0, 0, -100, 0, ctypes.addressof(path), 0, 0)
struct.pack_into("I", rings, sq[6], 0)
struct.pack_into("I", rings, sq[1], 1)
assert call(426, ring, 1, 1, 1, None, 0) == 1
file = struct.unpack_from("i", rings, cq[5] + 8)[0]
assert file >= 0, os.strerror(-file)
print(os.read(file, 99))
"#;

/// The tracer cannot see such an opening, the watch does.
#[test]
#[ignore = "needs python3 and io_uring"]
fn a_file_is_seen_when_an_io_uring_opens_it() {
    let fixture = Measured::new();
    let ring = fixture.temp.path().join("ring.py");
    fs::write(&ring, RING).unwrap();
    fixture.edit(&format!(
        "python3 -I {} docs/guide.md >/dev/null",
        ring.display()
    ));
    let (passed, text) = fixture.run();
    assert!(passed, "{text}");
    assert!(text.contains("the check opened docs/guide.md"), "{text}");
}

/// The system's limit of watches is reached half way: no proof is tried, and the read-set is not to blame.
#[test]
#[ignore = "needs strace"]
fn a_run_beyond_the_limit_of_watches_is_no_proof() {
    let fixture = Measured::new();
    let plain = fixture.cached();
    let mut limited = Command::new("strace");
    limited.args([
        "-f",
        "-qq",
        "-o",
        "/dev/null",
        "-e",
        "trace=inotify_add_watch",
        "-e",
        "inject=inotify_add_watch:error=ENOSPC:when=3+",
    ]);
    limited.arg(plain.get_program()).args(plain.get_args());
    limited.current_dir(fixture.repo());
    for (name, value) in plain.get_envs() {
        match value {
            Some(value) => limited.env(name, value),
            None => limited.env_remove(name),
        };
    }
    let (passed, text) = said(&mut limited);
    assert!(passed, "{text}");
    assert!(
        text.contains("limit of inotify watches is reached"),
        "{text}"
    );
    assert!(!text.contains("\"remeasure\":true"), "{text}");
    // One run of the check, and none in the copy.
    assert_eq!(text.matches("\"check-success\"").count(), 1, "{text}");
}
