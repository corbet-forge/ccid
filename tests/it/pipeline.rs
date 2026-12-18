//! The pipeline workflows `ccid render` writes from `.ci/delivery.toml` and `.ci/release.toml`: golden renders, the contract of
//! the delivery job with the delivery tool, the refusals, and the shell the steps run (the tool fetch, the status summary and
//! `ccid step-run`) executed for real against fakes.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const GOLDEN: &str = "tests/it/fixtures/pipeline";
const HOST: &str =
    "[git.example.test]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

const MANIFEST: &str = r#"schema = 1
project = "demo"
known_hosts = ["[git.example.test]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"]

[render]
render_schema = 3

[checks.test]
kind = "commands"
commands = [["true"]]

[jobs.verify]
scheduler = "forgejo"
checks = ["test"]
workflow = "ci"
command = ["ccid:run-declared-checks"]
"#;

const DELIVER: &str = r#"
[deliver]
secret = "CLOUDFLARE_DEPLOY_TOKEN"
permit_repo = "ssh://git@git.example.test:2222/example/declarations.git"
fetch_keys = ["DECLARATIONS_READ_KEY"]
"#;

const RELEASE_TOML: &str = r#"schema = 1

[[program]]
name = "site"
kind = "worker"
dir = "apps/site"
"#;

const DELIVERY_TOML: &str = r#"schema = 1

[[target]]
name = "site"
driver = "cloudflare-worker"
program = "site"

[[target.check]]
url = "https://site.example.test/"
expect = 200
"#;

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn repository(manifest: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), ".ci/ccid.toml", manifest);
    for (relative, content) in files {
        write(root.path(), relative, content);
    }
    root
}

/// The delivery repository of the golden: a manifest with `[deliver]`, one worker, one target.
fn delivering() -> tempfile::TempDir {
    repository(
        &format!("{MANIFEST}{DELIVER}"),
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    )
}

fn render(root: &Path, check: bool) -> ccid::Result<ccid::render::Report> {
    ccid::render::render(root, Path::new(".ci/ccid.toml"), check)
}

fn read(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative)).unwrap()
}

/// Compare with the golden file, or write it with `CCID_BLESS_PIPELINE_GOLDEN=1`.
fn golden(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(GOLDEN)
        .join(name);
    if std::env::var_os("CCID_BLESS_PIPELINE_GOLDEN").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing golden {name}: run with CCID_BLESS_PIPELINE_GOLDEN=1"));
    assert!(
        expected == actual,
        "golden {name} differs; review the diff and bless with CCID_BLESS_PIPELINE_GOLDEN=1\n--- actual ---\n{actual}"
    );
}

/// The text of one job of a rendered workflow.
fn job<'a>(workflow: &'a str, id: &str) -> &'a str {
    let head = format!("\n  {id}:\n");
    let start = workflow
        .find(&head)
        .unwrap_or_else(|| panic!("no job {id} in\n{workflow}"))
        + 1;
    let rest = &workflow[start..];
    let mut offset = 0;
    let mut end = rest.len();
    for line in rest.split_inclusive('\n') {
        // The next job header is a line indented by exactly two spaces.
        if offset > 0 && line.starts_with("  ") && !line.starts_with("   ") {
            end = offset;
            break;
        }
        offset += line.len();
    }
    &rest[..end]
}

/// The steps of a job text: (name, role, body).
fn steps(job: &str) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut role = String::new();
    for line in job.lines() {
        if let Some(word) = line.strip_prefix("      # ccid-role: ") {
            role = word.to_owned();
        } else if let Some(name) = line.strip_prefix("      - name: ") {
            out.push((name.to_owned(), role.clone(), String::new()));
        } else if let Some(last) = out.last_mut() {
            if line.starts_with("        ") {
                last.2.push_str(line);
                last.2.push('\n');
            }
        }
    }
    out
}

/// The script of a step (its `run: |` block, unindented).
fn script(workflow: &str, job_id: &str, step_name: &str) -> String {
    let steps = steps(job(workflow, job_id));
    let (_, _, body) = steps
        .iter()
        .find(|(name, _, _)| name == step_name)
        .unwrap_or_else(|| panic!("no step {step_name} in {job_id}"));
    let mut lines = body.lines().skip_while(|line| *line != "        run: |");
    lines.next().expect("the step has a run block");
    lines
        .map(|line| line.strip_prefix("          ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[test]
fn the_delivery_workflow_is_rendered_as_the_golden_and_checks_clean() {
    let root = delivering();
    let report = render(root.path(), false).unwrap();
    assert!(report
        .files
        .contains(&".forgejo/workflows/deliver.yml".into()));
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    assert!(workflow.starts_with("# Generated by ccid render v1; edit .ci/ccid.toml instead.\n"));
    golden("deliver.yml", &workflow);
    // Stable: the check passes and a second render writes the same bytes.
    render(root.path(), true).unwrap();
    render(root.path(), false).unwrap();
    assert_eq!(
        read(root.path(), ".forgejo/workflows/deliver.yml"),
        workflow
    );
    // A hand edit of the workflow is stale.
    write(
        root.path(),
        ".forgejo/workflows/deliver.yml",
        &workflow.replace("deliver-site", "deliver-other"),
    );
    assert!(render(root.path(), true).is_err());
}

#[test]
fn a_repository_without_the_tables_renders_no_pipeline_file() {
    let root = repository(MANIFEST, &[]);
    let report = render(root.path(), false).unwrap();
    assert!(report
        .files
        .iter()
        .all(|file| !file.ends_with("deliver.yml")));
}

#[test]
fn the_provider_secret_reaches_the_deliver_step_and_no_other() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let holders: Vec<String> = workflow
        .lines()
        .filter(|line| line.contains("secrets."))
        .map(str::to_owned)
        .collect();
    // The deploy token and the read-only fetch key, each once, nowhere else in the file.
    assert_eq!(holders.len(), 4, "{holders:#?}"); // deliver-site and rollback-site: two secrets each
    let mut seen = 0;
    for id in ["build", "release", "deliver-site", "rollback-site"] {
        for (name, role, body) in steps(job(&workflow, id)) {
            if body.contains("secrets.") {
                seen += 1;
                assert!(
                    name == "Deliver site" || name == "Roll site back",
                    "{id}: {name}"
                );
                assert_eq!(role, "holder");
                assert!(
                    body.contains("CIDD_CLOUDFLARE_TOKEN: ${{ secrets.CLOUDFLARE_DEPLOY_TOKEN }}")
                );
            }
        }
        // Never at job level.
        let header: String = job(&workflow, id)
            .lines()
            .take_while(|line| *line != "    steps:")
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !header.contains("secrets.") && !header.contains("env:"),
            "{id}\n{header}"
        );
    }
    assert_eq!(seen, 2);
    // The repository's code runs in `build` only, which holds no credential at all.
    for (name, role, body) in steps(job(&workflow, "build")) {
        if role == "code" {
            assert!(
                !body.contains("secrets.") && !body.contains("github.token"),
                "{name}"
            );
            assert!(body.contains("unset \"$name\""), "{name}");
        }
    }
}

#[test]
fn the_deliver_job_has_no_checkout_runs_no_repository_code_and_never_traces() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    for id in ["deliver-site", "rollback-site"] {
        let text = job(&workflow, id);
        assert!(
            !text.contains("git init") && !text.contains("fetch --quiet"),
            "{id}"
        );
        assert!(!text.contains("actions/checkout"), "{id}");
        assert!(!text.contains("set -x") && !text.contains("xtrace"), "{id}");
        for (name, role, _) in steps(text) {
            assert_ne!(role, "code", "{id}: {name}");
        }
    }
    // The workflow as a whole never traces.
    assert!(!workflow.contains("set -x"));
}

#[test]
fn the_deliver_job_declares_fetch_keys_and_known_hosts_and_starts_the_tool_through_step_run() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let text = script(&workflow, "deliver-site", "Deliver site");
    assert!(text.contains("exec \"$CCID_BIN\" step-run"), "{text}");
    assert!(text.contains("--fetch-key 'DECLARATIONS_READ_KEY'"));
    assert!(text.contains(&format!("--known-host '{HOST}'")));
    assert!(text.contains("\"$CIDD_BIN\" deliver"));
    let step = &steps(job(&workflow, "deliver-site"))
        .into_iter()
        .find(|(name, _, _)| name == "Deliver site")
        .unwrap()
        .2;
    assert!(
        step.contains("CCID_FETCH_KEY_DECLARATIONS_READ_KEY: ${{ secrets.DECLARATIONS_READ_KEY }}")
    );
    assert!(step.contains("CIDD_FORGE_TOKEN: ${{ github.token }}"));
    // Without a fetch key or a host key there is no delivery job.
    let no_key = MANIFEST.to_owned() + &DELIVER.replace("[\"DECLARATIONS_READ_KEY\"]", "[]");
    let root = repository(
        &no_key,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    assert!(render(root.path(), false)
        .unwrap_err()
        .to_string()
        .contains("fetch_keys"));
    let no_hosts =
        format!("{MANIFEST}{DELIVER}").replace(&format!("known_hosts = [\"{HOST}\"]\n"), "");
    let root = repository(
        &no_hosts,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    assert!(render(root.path(), false)
        .unwrap_err()
        .to_string()
        .contains("known_hosts"));
}

#[test]
fn the_sums_come_from_the_build_job_of_this_run_never_from_the_registry() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let text = job(&workflow, "deliver-site");
    assert!(text.contains("needs: [release]"));
    assert!(text.contains("uses: actions/download-artifact@v3"));
    assert!(text.contains("name: release-sums-site"));
    assert!(text.contains("--expect-sums \"$RUNNER_TEMP/SHA256SUMS\""));
    assert!(
        !text.contains("api/packages"),
        "the registry copy is never the reference"
    );
    // The artifact is uploaded by the build job, from the files `worker build` just wrote.
    let build = job(&workflow, "build");
    assert!(build.contains("name: release-sums-site") && build.contains("release/site/SHA256SUMS"));
    // The registry is written by the release job, after the build, from the build's artifact.
    let release = job(&workflow, "release");
    assert!(release.contains("needs: [build]") && release.contains("name: release-site"));
}

#[test]
fn the_run_id_names_the_attempt_and_the_job_has_a_timeout_and_a_sigterm_grace() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let text = script(&workflow, "deliver-site", "Deliver site");
    assert!(
        text.contains("--run \"${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}\""),
        "{text}"
    );
    // Deadline 120 s: the job may take 420 s (7 minutes); the backstop sends SIGTERM at 360 s and SIGKILL 30 s later.
    assert!(job(&workflow, "deliver-site").contains("    timeout-minutes: 7\n"));
    assert!(
        text.contains("timeout --signal=TERM --kill-after=30 360 \"$CIDD_BIN\""),
        "{text}"
    );
    assert!(text.contains("--deadline-secs 120"));
    // A longer deadline moves all three.
    let longer = format!("{MANIFEST}{DELIVER}deadline_secs = 600\n");
    let root = repository(
        &longer,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    assert!(job(&workflow, "deliver-site").contains("    timeout-minutes: 15\n"));
    assert!(script(&workflow, "deliver-site", "Deliver site")
        .contains("timeout --signal=TERM --kill-after=30 840 "));
}

#[test]
fn deliveries_are_serialised_per_target_and_run_on_main_only() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    for id in ["deliver-site", "rollback-site"] {
        assert!(
            job(&workflow, id).contains(
                "concurrency:\n      group: deliver-site\n      cancel-in-progress: false\n"
            ),
            "{id}"
        );
    }
    for id in ["build", "release", "deliver-site"] {
        assert!(
            job(&workflow, id).contains(
                "if: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}"
            ),
            "{id}"
        );
    }
    let rollback = job(&workflow, "rollback-site");
    assert!(rollback.contains("github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main' && inputs.target == 'site'"));
    assert!(rollback.contains("ROLLBACK_VERSION: ${{ inputs.version }}"));
    let text = script(&workflow, "rollback-site", "Roll site back");
    assert!(
        text.contains("rollback --forge") && text.contains("--to-version \"$ROLLBACK_VERSION\""),
        "{text}"
    );
    assert!(!text.contains("--expect-sums"));
}

#[test]
fn the_delivery_tables_are_refused_where_they_cannot_work() {
    let files = [
        (".ci/release.toml", RELEASE_TOML),
        (".ci/delivery.toml", DELIVERY_TOML),
    ];
    // The delivery declaration without the table, and the table without the declaration.
    let error = render(repository(MANIFEST, &files).path(), false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no [deliver] table"), "{error}");
    let error = render(
        repository(
            &format!("{MANIFEST}{DELIVER}"),
            &[(".ci/release.toml", RELEASE_TOML)],
        )
        .path(),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains(".ci/delivery.toml"), "{error}");
    // Not at render_schema 1.
    let pinned = format!("{MANIFEST}{DELIVER}").replace(
        "render_schema = 3",
        "tool_revision = \"1234567890abcdef1234567890abcdef12345678\"",
    );
    let error = render(repository(&pinned, &files).path(), false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("render_schema = 2 or 3"), "{error}");
    // A target must deliver a worker program of .ci/release.toml.
    for (release, expected) in [
        (RELEASE_TOML.replace("worker", "binary"), "not a worker"),
        (
            RELEASE_TOML.replace("\"site\"", "\"other\""),
            "does not declare",
        ),
    ] {
        let root = repository(
            &format!("{MANIFEST}{DELIVER}"),
            &[
                (".ci/release.toml", &release),
                (".ci/delivery.toml", DELIVERY_TOML),
            ],
        );
        let error = render(root.path(), false).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    // The settings the workflow embeds are validated.
    for (from, to, expected) in [
        ("CLOUDFLARE_DEPLOY_TOKEN", "github_token", "secret"),
        ("CLOUDFLARE_DEPLOY_TOKEN", "FORGEJO_TOKEN", "reserved"),
        (
            "ssh://git@git.example.test:2222/example/declarations.git",
            "https://x.example/y.git",
            "ssh://",
        ),
        (
            "ssh://git@git.example.test:2222/example/declarations.git",
            "ssh://x/y'; rm -rf ~ #",
            "plain characters",
        ),
    ] {
        let manifest = format!("{MANIFEST}{DELIVER}").replace(from, to);
        let root = repository(&manifest, &files);
        let error = render(root.path(), false).unwrap_err().to_string();
        assert!(error.contains(expected), "{from} -> {to}: {error}");
    }
    let manifest = format!("{MANIFEST}{DELIVER}deadline_secs = 5\n");
    assert!(render(repository(&manifest, &files).path(), false)
        .unwrap_err()
        .to_string()
        .contains("deadline_secs"));
}

#[test]
fn the_ccid_toml_stays_the_only_other_input_and_a_changed_target_changes_the_workflow() {
    let root = delivering();
    render(root.path(), false).unwrap();
    // Declaring a second target changes the workflow: the check fails until the next render.
    write(
        root.path(),
        ".ci/delivery.toml",
        &format!(
            "{DELIVERY_TOML}\n[[target]]\nname = \"docs\"\ndriver = \"cloudflare-worker\"\nprogram = \"site\"\n[[target.check]]\nurl = \"https://docs.example.test/\"\nexpect = 200\n"
        ),
    );
    assert!(render(root.path(), true).is_err());
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    // One program, built once, delivered to two targets.
    assert_eq!(workflow.matches("      - name: Build site\n").count(), 1);
    assert!(workflow.contains("  deliver-docs:\n") && workflow.contains("  rollback-docs:\n"));
    render(root.path(), true).unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// The shell of the steps, run for real.

fn bash(script: &str, dir: &Path, envs: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new("bash");
    command
        .args(["-ec", script])
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .env("HOME", dir);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(unix)]
fn executable(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn the_tools_step_fetches_a_channel_member_by_digest_and_refuses_a_binary_that_does_not_match() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let tools = script(&workflow, "deliver-site", "Fetch our tools");
    let work = tempfile::tempdir().unwrap();
    let packages = work.path().join("packages");
    let binary = "#!/bin/sh\necho cidd\n";
    // `cidd` is a member of the channel; ccid is its own release. Both are served from a package base by revision.
    let revision = "1111111111111111111111111111111111111111";
    let ccid_revision = "2222222222222222222222222222222222222222";
    let triple = "x86_64-unknown-linux-gnu";
    for (name, rev, body) in [
        ("cidd", revision, binary),
        ("ccid", ccid_revision, "#!/bin/sh\necho ccid\n"),
    ] {
        let path = packages
            .join(name)
            .join(rev)
            .join(format!("{name}-{triple}"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
    }
    let channel = serde_json::json!({
        "default": {"revision": ccid_revision, "sha256": sha256(b"#!/bin/sh\necho ccid\n")},
        "classes": {},
        "tools": {"cidd": {"default": {"revision": revision, "sha256": sha256(binary.as_bytes())}}}
    });
    let channel_path = work.path().join("channel.json");
    fs::write(&channel_path, channel.to_string()).unwrap();
    let github_env = work.path().join("env");
    let temp = work.path().join("temp");
    fs::create_dir_all(&temp).unwrap();
    let envs = |tool: &str| {
        vec![
            (
                "CCID_FORGE_TOKEN".to_owned(),
                "not-used-by-file-urls".to_owned(),
            ),
            (
                "CCID_CHANNEL_URL".to_owned(),
                format!("file://{}", channel_path.display()),
            ),
            (
                "CCID_TOOL_ROOT".to_owned(),
                work.path().join("root").display().to_string(),
            ),
            (
                "CCID_TOOL_URL".to_owned(),
                format!("file://{}", packages.join("ccid").display()),
            ),
            (
                "CIDD_TOOL_URL".to_owned(),
                format!("file://{}", packages.join(tool).display()),
            ),
            ("GITHUB_ENV".to_owned(), github_env.display().to_string()),
            ("RUNNER_TEMP".to_owned(), temp.display().to_string()),
            (
                "XDG_CACHE_HOME".to_owned(),
                work.path().join("cache").display().to_string(),
            ),
        ]
    };
    let run = |tool: &str| {
        let owned = envs(tool);
        let borrowed: Vec<(&str, &str)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        bash(&tools, work.path(), &borrowed)
    };
    let output = run("cidd");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let exported = fs::read_to_string(&github_env).unwrap();
    assert!(
        exported.contains("CCID_BIN=") && exported.contains("CIDD_BIN="),
        "{exported}"
    );
    assert!(exported.contains(&format!(
        "CIDR_CHANNEL_FILE={}",
        temp.join("ccid-channel.json").display()
    )));
    let cidd = exported
        .lines()
        .find_map(|line| line.strip_prefix("CIDD_BIN="))
        .unwrap();
    assert!(
        cidd.contains(&format!("/cidd/{revision}/{triple}/cidd")),
        "{cidd}"
    );
    assert_eq!(fs::read_to_string(cidd).unwrap(), binary);
    // A binary that no longer matches the channel's digest is refused on the next run, before anything runs.
    fs::remove_file(cidd).unwrap();
    executable(Path::new(cidd), "#!/bin/sh\necho evil\n");
    let output = run("cidd");
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("refusing to run it"));
    // A tool's own variables win over the CCID_* ones the runner already provides: its own tool root is used.
    let own_root = work.path().join("own-root");
    let mut owned = envs("cidd");
    owned.push(("CIDD_TOOL_ROOT".to_owned(), own_root.display().to_string()));
    let borrowed: Vec<(&str, &str)> = owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let output = bash(&tools, work.path(), &borrowed);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(own_root
        .join(format!("cidd/{revision}/{triple}/cidd"))
        .exists());
    // A channel without an entry for a requested tool selects nothing.
    let channel = serde_json::json!({"default": {"revision": ccid_revision, "sha256": sha256(b"#!/bin/sh\necho ccid\n")}});
    fs::write(&channel_path, channel.to_string()).unwrap();
    fs::remove_file(work.path().join("cache/ccid-channel/last-good.json")).unwrap();
    let output = run("cidd");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no cidd release is selected"));
}

#[cfg(unix)]
#[test]
fn a_pending_delivery_status_is_shown_in_the_run_summary() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let text = script(&workflow, "deliver-site", "Show the delivery status");
    let work = tempfile::tempdir().unwrap();
    // A forge that answers the statuses of the commit, newest first, with other contexts around ours.
    executable(
        &work.path().join("bin/curl"),
        "#!/bin/sh\ncat <<'EOF'\n[{\"context\":\"ci/verify\",\"status\":\"success\",\"description\":\"ok\"},{\"context\":\"delivery/site\",\"status\":\"pending\",\"description\":\"awaiting the permit\"},{\"context\":\"delivery/site\",\"status\":\"pending\",\"description\":\"older\"}]\nEOF\n",
    );
    let summary = work.path().join("summary.md");
    let path = format!(
        "{}:{}",
        work.path().join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let envs = [
        ("PATH", path.as_str()),
        ("CCID_FORGE_TOKEN", "t"),
        ("GITHUB_SERVER_URL", "https://forge.example"),
        ("GITHUB_REPOSITORY", "o/r"),
        ("GITHUB_SHA", "abc"),
        ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap()),
    ];
    let mut command = Command::new("bash");
    command
        .args(["-ec", &text])
        .env_clear()
        .current_dir(work.path());
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "delivery/site pending: awaiting the permit\n"
    );
    assert_eq!(
        fs::read_to_string(&summary).unwrap(),
        "### delivery/site\n\npending: awaiting the permit\n"
    );
}

#[cfg(unix)]
#[test]
fn step_run_gives_the_command_the_ssh_command_and_none_of_the_key_material() {
    use base64::Engine;
    let work = tempfile::tempdir().unwrap();
    let key = base64::engine::general_purpose::STANDARD.encode("PRIVATE KEY BYTES");
    let binary = env!("CARGO_BIN_EXE_ccid");
    let run = |extra: &[(&str, &str)], arguments: &[&str]| {
        let mut command = Command::new(binary);
        command
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .env("RUNNER_TEMP", work.path())
            .env("CCID_FETCH_KEY_READ_KEY", &key)
            .args(["step-run"])
            .args(arguments);
        for (name, value) in extra {
            command.env(name, value);
        }
        command.output().unwrap()
    };
    let arguments = [
        "--fetch-key",
        "READ_KEY",
        "--known-host",
        HOST,
        "--",
        "sh",
        "-c",
        "echo \"$GIT_SSH_COMMAND\"; env | grep -c CCID_FETCH_KEY || true",
    ];
    let output = run(&[], &arguments);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let ssh = lines.next().unwrap();
    assert!(
        ssh.contains("StrictHostKeyChecking=yes") && ssh.contains("IdentitiesOnly=yes"),
        "{ssh}"
    );
    assert_eq!(
        lines.next(),
        Some("0"),
        "no CCID_FETCH_KEY_* reaches the command"
    );
    // The key file holds the decoded key (0600), the host keys are exactly the given line.
    let key_path = ssh.split(" -i '").nth(1).unwrap().trim_end_matches('\'');
    assert_eq!(fs::read_to_string(key_path).unwrap(), "PRIVATE KEY BYTES");
    let known = ssh
        .split("UserKnownHostsFile='")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap();
    assert_eq!(fs::read_to_string(known).unwrap(), format!("{HOST}\n"));
    // The exit code is the command's own.
    let mut failing = arguments.to_vec();
    *failing.last_mut().unwrap() = "exit 7";
    assert_eq!(run(&[], &failing).status.code(), Some(7));
    // Refusals: a secret that is not there, an ssh command already set, a host line that is not one.
    let output = run(&[("CCID_FETCH_KEY_READ_KEY", "")], &arguments);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("CCID_FETCH_KEY_READ_KEY is missing or empty"));
    let output = run(&[("GIT_SSH_COMMAND", "ssh -i /elsewhere")], &arguments);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("already set"));
    let mut bad = arguments.to_vec();
    bad[3] = "not a host key line";
    assert!(!run(&[], &bad).status.success());
}

// ---------------------------------------------------------------------------------------------------------------
// The secret-isolation rule: `render --check` refuses a workflow that exposes a credential, and a step that runs the
// repository's code sees none.

#[test]
fn a_credential_injected_into_a_step_that_runs_repository_code_is_refused_by_check() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let path = ".forgejo/workflows/deliver.yml";
    let workflow = read(root.path(), path);
    render(root.path(), true).unwrap();
    let leak = "        env:\n          LEAK: ${{ secrets.CLOUDFLARE_DEPLOY_TOKEN }}\n";
    for (what, edited, expected) in [
        (
            "the build step",
            workflow.replace("      - name: Build site\n", &format!("      - name: Build site\n{leak}")),
            "job build, step Build site: runs repository code and is given a credential (secrets.)",
        ),
        (
            "the job token in the build step",
            workflow.replace(
                "      - name: Build site\n",
                "      - name: Build site\n        env:\n          X: ${{ github.token }}\n",
            ),
            "job build, step Build site: runs repository code and is given a credential (github.token)",
        ),
        (
            "the job level",
            workflow.replace(
                "  build:\n    if:",
                "  build:\n    env:\n      LEAK: ${{ secrets.CLOUDFLARE_DEPLOY_TOKEN }}\n    if:",
            ),
            "job build holds a credential at job level (secrets.)",
        ),
        (
            "a fetching step",
            workflow.replacen(
                "      - name: Fetch the source without keeping a credential\n",
                &format!("      - name: Fetch the source without keeping a credential\n{leak}"),
                1,
            ),
            "fetches and is given a secret",
        ),
        (
            "the delivery job gaining a checkout",
            workflow.replacen(
                "      - name: Show the delivery status\n",
                "      - name: Show the delivery status\n        uses: actions/checkout@v4\n",
                1,
            ),
            "persist-credentials",
        ),
        (
            "a step without a role",
            workflow.replacen("      # ccid-role: holder\n", "", 1),
            "no role",
        ),
    ] {
        assert_ne!(edited, workflow, "{what}: the edit did not apply");
        write(root.path(), path, &edited);
        let error = render(root.path(), true).unwrap_err().to_string();
        assert!(
            error.contains("exposes a credential") && error.contains(expected),
            "{what}: {error}"
        );
    }
    // A plain render repairs the file; the check passes again.
    render(root.path(), false).unwrap();
    render(root.path(), true).unwrap();
    assert_eq!(read(root.path(), path), workflow);
}

/// A bare repository `owner/name.git` under the returned directory with one commit; the commit's id.
fn forge_with_one_commit() -> (tempfile::TempDir, String) {
    let forge = tempfile::tempdir().unwrap();
    let bare = forge.path().join("o/r.git");
    let work = forge.path().join("work");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&work).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&bare, &["init", "-q", "--bare"]);
    git(&work, &["init", "-q"]);
    fs::write(work.join("file"), "x\n").unwrap();
    git(&work, &["add", "file"]);
    git(&work, &["commit", "-q", "-m", "one"]);
    git(
        &work,
        &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"],
    );
    let sha = git(&work, &["rev-parse", "HEAD"]);
    (forge, sha)
}

#[cfg(unix)]
#[test]
fn the_acceptance_probe_in_build_position_prints_nothing_and_zero() {
    // The probe the release reviewer asked for: a throwaway step where the build runs, after the source step, that prints the
    // git credential configuration and counts the variables named like a credential. Both must show nothing.
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let (forge, sha) = forge_with_one_commit();
    let substitute = |text: String| {
        text.replace(
            "${{ github.server_url }}",
            &format!("file://{}", forge.path().display()),
        )
        .replace("${{ github.repository }}", "o/r")
        .replace("${{ github.sha }}", &sha)
    };
    let source = substitute(script(
        &workflow,
        "build",
        "Fetch the source without keeping a credential",
    ));
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let path = std::env::var("PATH").unwrap();
    // What the runner gives every step, and what the job maps into the source step.
    let runner = [
        ("PATH", path.as_str()),
        ("HOME", home.path().to_str().unwrap()),
        ("GITHUB_TOKEN", "s3cr3t-job-token"),
        ("GITEA_TOKEN", "s3cr3t-job-token"),
        ("FORGEJO_TOKEN", "s3cr3t-job-token"),
        ("ACTIONS_RUNTIME_TOKEN", "s3cr3t-runtime"),
        ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "s3cr3t-id"),
        ("CCID_FORGE_TOKEN", "s3cr3t-job-token"),
        ("CIDR_FORGE_TOKEN", "s3cr3t-job-token"),
        ("CIDR_FORGE_READ_TOKEN_FILE", "/run/credentials/read"),
        ("CREDENTIALS_DIRECTORY", "/run/credentials"),
        ("DEPLOY_PASSWORD", "s3cr3t-password"),
        ("SIGNING_PRIVATE_KEY", "s3cr3t-key"),
        ("SERVICE_API_KEY", "s3cr3t-api"),
        ("CIDR_BIN", "/bin/true"),
        // The runner's account holds no git credential (its duty): this machine's own system configuration is not read.
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    let run = |text: &str, envs: &[(&str, &str)]| {
        let mut command = Command::new("bash");
        command
            .args(["-ec", text])
            .env_clear()
            .current_dir(workspace.path());
        for (key, value) in envs {
            command.env(key, value);
        }
        command.output().unwrap()
    };
    let output = run(&source, &runner);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        workspace.path().join("file").exists(),
        "the commit is checked out"
    );
    // The credential was handed to one git command: nothing of it is in the repository.
    let found = Command::new("grep")
        .args(["-r", "-l", "s3cr3t", ".git"])
        .current_dir(workspace.path())
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&found.stdout).is_empty(),
        "{}",
        String::from_utf8_lossy(&found.stdout)
    );
    // The build step, with its last line (the build) replaced by the probe.
    let build = script(&workflow, "build", "Build site");
    let (prelude, _) = build.rsplit_once("exec \"$CIDR_BIN\"").unwrap();
    let probe = "git config --get-regexp 'extraheader|credential' || true\nenv | grep -ci -E 'token|secret|password|credential' || true\n";
    let output = run(&format!("{prelude}{probe}"), &runner);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "0\n",
        "the step printed {:?}",
        output
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The probe has teeth: without the step's own preparation the same environment shows the credentials.
    let output = run(probe, &runner);
    let count: usize = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap();
    assert!(count >= 10, "{count}");
}

// ---------------------------------------------------------------------------------------------------------------
// The release workflow of `.ci/release.toml` (`[publish]`).

const PUBLISH: &str = r#"
[publish]
read_secret = "FORGE_READ_TOKEN"
crates_secret = "CRATES_IO_TOKEN"
npm_secret = "NPM_PUBLISH_TOKEN"
pypi_secret = "PYPI_PUBLISH_TOKEN"
jsr_secret = "JSR_PUBLISH_TOKEN"
aur_secret = "AUR_SSH_KEY"
typst_secret = "TYPST_PR_TOKEN"
deb_secret = "DEB_REGISTRY_TOKEN"
homebrew_secret = "TAP_HOMEBREW_TOKEN"
scoop_secret = "TAP_SCOOP_TOKEN"
"#;

const BINARY_TOML: &str = r#"schema = 1

[[program]]
name = "tool"
kind = "binary"
version = "Cargo.toml"
platforms = ["linux-x86_64", "macos-arm64", "windows-x86_64"]
build = ["sh", ".ci/build.sh"]
channels = ["forge", "aur", "deb"]
legs = { macos = ["sh", ".ci/leg-macos.sh"], windows = ["sh", ".ci/leg-windows.sh"] }
seal = ["sh", ".ci/seal.sh"]
manifests = ["manifest.json"]

[program.homebrew]
description = "A tool"
homepage = "https://example.test/tool"
license = "MIT"

[program.scoop]
description = "A tool"
homepage = "https://example.test/tool"
license = "MIT"

[[program]]
name = "wheel"
kind = "tap"
"#;

const LIBRARIES_TOML: &str = r#"schema = 1

[[program]]
name = "cvlib"
kind = "crate"
version = "Cargo.toml"
channels = ["forge", "jsr"]

[[program]]
name = "cvpkg"
kind = "npm"
version = "package.json"
channels = ["typst"]

[[program]]
name = "cvwheel"
kind = "pypi"
version = "pyproject.toml"
"#;

fn releasing(toml: &str) -> tempfile::TempDir {
    repository(
        &format!("{MANIFEST}{PUBLISH}"),
        &[(".ci/release.toml", toml)],
    )
}

#[test]
fn a_binary_release_renders_the_flow_of_the_release_tool_as_the_golden() {
    let root = releasing(BINARY_TOML);
    let report = render(root.path(), false).unwrap();
    assert!(report
        .files
        .contains(&".forgejo/workflows/release.yml".into()));
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    golden("release.yml", &workflow);
    render(root.path(), true).unwrap();
    // The ids and their order: preflight, build, upload, one leg per declared OS in run order, promote. No registry job for a binary.
    let ids: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "jobs:")
        .filter(|line| line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':'))
        .map(|line| line.trim().trim_end_matches(':'))
        .collect();
    assert_eq!(
        ids,
        [
            "preflight",
            "build",
            "upload",
            "leg-windows",
            "leg-macos",
            "promote",
            "publish-aur",
            "publish-deb",
            "tap-homebrew",
            "tap-scoop"
        ]
    );
    // The taps are written, not published: `release tap <name>`, each with the token of its own repository.
    for (id, name, secret) in [
        ("tap-homebrew", "homebrew", "TAP_HOMEBREW_TOKEN"),
        ("tap-scoop", "scoop", "TAP_SCOOP_TOKEN"),
    ] {
        let text = script(&workflow, id, &format!("Write the tap of {name}"));
        assert!(
            text.contains(&format!(
                "release tap {name} --repo . --program 'tool' --token-file \"$token_file\""
            )),
            "{text}"
        );
        assert_eq!(workflow.matches(secret).count(), 1, "{secret}");
        assert!(job(&workflow, id).contains("needs: [promote]"));
    }
    // The recipe's key and the package registry's token: one job each, one secret each, as files, in that step only.
    for (id, name, secret) in [
        ("publish-aur", "aur", "AUR_SSH_KEY"),
        ("publish-deb", "deb", "DEB_REGISTRY_TOKEN"),
    ] {
        let text = script(&workflow, id, &format!("Publish to {name}"));
        assert!(
            text.contains(&format!(
                "release publish {name} --repo . --program 'tool' --token-file \"$token_file\""
            )),
            "{text}"
        );
        assert_eq!(workflow.matches(secret).count(), 1, "{secret}");
        assert!(steps(job(&workflow, id))
            .last()
            .unwrap()
            .2
            .contains(&format!("CHANNEL_TOKEN: ${{{{ secrets.{secret} }}}}")));
    }
    // A release is a deliberate dispatch, never a push.
    assert!(workflow.contains("on:\n  workflow_dispatch:\nconcurrency:\n  group: ccid-release-${{ github.ref }}\n  cancel-in-progress: false\n"));
    // The program of another kind (a tap) is neither rendered nor mentioned.
    assert!(!workflow.contains("wheel"));
    // Legs run on their own label, only when the build says the version holds the platform, one after the other.
    assert!(job(&workflow, "leg-windows").contains("    runs-on: windows\n"));
    assert!(job(&workflow, "leg-macos").contains("    runs-on: macos\n"));
    assert!(job(&workflow, "leg-macos").contains("needs: [build, upload, leg-windows]"));
    assert!(job(&workflow, "leg-macos").contains("contains(needs.build.outputs.legs, 'macos') && (needs.leg-windows.result == 'success' || needs.leg-windows.result == 'skipped')"));
    assert!(job(&workflow, "promote").contains("needs: [upload, leg-windows, leg-macos]"));
    // The commit the tool releases is the run's own.
    for id in [
        "preflight",
        "build",
        "upload",
        "leg-windows",
        "leg-macos",
        "promote",
    ] {
        assert!(
            job(&workflow, id).contains("    env:\n      CI_COMMIT_SHA: ${{ github.sha }}\n"),
            "{id}"
        );
    }
}

#[test]
fn only_the_steps_of_the_release_tool_that_publish_upload_or_fetch_hold_a_token() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    // (job, step) -> the steps that hold the job token or a secret, by role; everything else holds nothing.
    let holders = [
        ("preflight", "Preflight"),
        ("upload", "Upload"),
        ("leg-windows", "Fetch the draft for the windows leg"),
        ("leg-windows", "Put the windows leg's files into the draft"),
        ("leg-macos", "Fetch the draft for the macos leg"),
        ("leg-macos", "Put the macos leg's files into the draft"),
        ("promote", "Stage the draft"),
        ("promote", "Promote"),
    ];
    for id in [
        "preflight",
        "build",
        "upload",
        "leg-windows",
        "leg-macos",
        "promote",
    ] {
        for (name, role, body) in steps(job(&workflow, id)) {
            let holds = body.contains("secrets.") || body.contains("CIDR_FORGE_TOKEN");
            if holders.contains(&(id, name.as_str())) {
                assert_eq!(role, "holder", "{id}: {name}");
                assert!(holds, "{id}: {name}");
            } else if role == "code" {
                assert!(
                    !body.contains("secrets.") && !body.contains("github.token"),
                    "{id}: {name}"
                );
                assert!(
                    body.contains("release build")
                        || body.contains("leg run")
                        || body.contains("release seal")
                        || body.contains("release platforms"),
                    "{id}: {name}"
                );
            } else {
                assert!(
                    !body.contains("secrets.") && !body.contains("CIDR_FORGE_TOKEN"),
                    "{id}: {name}"
                );
            }
        }
    }
    // The read-only token reaches only the steps that read the draft (the fetch of a leg, stage, promote).
    let readers: Vec<String> = ["preflight", "upload", "leg-windows", "leg-macos", "promote"]
        .iter()
        .flat_map(|id| {
            steps(job(&workflow, id))
                .into_iter()
                .filter(|(_, _, body)| body.contains("secrets.FORGE_READ_TOKEN"))
                .map(move |(name, _, _)| format!("{id}: {name}"))
        })
        .collect();
    assert_eq!(
        readers,
        [
            "leg-windows: Fetch the draft for the windows leg",
            "leg-macos: Fetch the draft for the macos leg",
            "promote: Stage the draft",
            "promote: Promote"
        ]
    );
    // The seal, the build and the leg commands run the repository's code: separate steps, no credential.
    let seal = steps(job(&workflow, "promote"))
        .into_iter()
        .find(|(name, _, _)| name == "Seal")
        .unwrap();
    assert_eq!(seal.1, "code");
    // Nothing writes `set -x`, nothing keeps a checkout credential.
    assert!(!workflow.contains("set -x") && !workflow.contains("actions/checkout"));
}

#[test]
fn a_library_release_publishes_to_its_registry_with_that_registrys_token_only() {
    let root = releasing(LIBRARIES_TOML);
    let report = render(root.path(), false).unwrap();
    // Two programs: one workflow each; no leg, no seal.
    for file in [
        ".forgejo/workflows/release-cvlib.yml",
        ".forgejo/workflows/release-cvpkg.yml",
    ] {
        assert!(report.files.contains(&file.into()), "{file}");
    }
    assert!(!root.path().join(".forgejo/workflows/release.yml").exists());
    // The Python package goes to PyPI in the same shape: its own job and its own token.
    let wheel_flow = read(root.path(), ".forgejo/workflows/release-cvwheel.yml");
    golden("release-cvwheel.yml", &wheel_flow);
    assert!(job(&wheel_flow, "publish-pypi").contains("needs: [promote]"));
    assert!(script(&wheel_flow, "publish-pypi", "Publish to pypi")
        .contains("release publish pypi --repo . --program 'cvwheel' --token-file"));
    assert_eq!(wheel_flow.matches("PYPI_PUBLISH_TOKEN").count(), 1);
    assert!(!wheel_flow.contains("publish-crates") && !wheel_flow.contains("publish-npm"));
    let crate_flow = read(root.path(), ".forgejo/workflows/release-cvlib.yml");
    let npm_flow = read(root.path(), ".forgejo/workflows/release-cvpkg.yml");
    golden("release-cvlib.yml", &crate_flow);
    assert!(
        crate_flow.contains("name: release-cvlib\n") && npm_flow.contains("name: release-cvpkg\n")
    );
    for flow in [&crate_flow, &npm_flow] {
        assert!(!flow.contains("leg-") && !flow.contains("\"$CIDR_BIN\" release seal"));
        assert!(job(flow, "promote").contains("needs: [upload]"));
    }
    assert!(job(&crate_flow, "publish-crates").contains("needs: [promote]"));
    assert!(job(&npm_flow, "publish-npm").contains("needs: [promote]"));
    // JSR: the same shape, the key as a file (never a command line), its own secret in that step only; a crate that goes to both
    // registries has one job each, and neither job holds the other's token.
    let jsr = script(&crate_flow, "publish-jsr", "Publish to jsr");
    assert!(
        jsr.contains("release publish jsr --repo . --program 'cvlib' --token-file \"$token_file\""),
        "{jsr}"
    );
    assert!(
        !jsr.contains("JSR_PUBLISH_TOKEN"),
        "the secret is in the env block, not in the script"
    );
    assert!(steps(job(&crate_flow, "publish-jsr"))
        .last()
        .unwrap()
        .2
        .contains("CHANNEL_TOKEN: ${{ secrets.JSR_PUBLISH_TOKEN }}"));
    assert_eq!(crate_flow.matches("JSR_PUBLISH_TOKEN").count(), 1);
    assert_eq!(crate_flow.matches("CRATES_IO_TOKEN").count(), 1);
    assert!(!npm_flow.contains("publish-jsr"));
    // Typst Universe: a channel of the npm-packaged library, its GitHub credential in that one step.
    assert!(script(&npm_flow, "publish-typst", "Publish to typst")
        .contains("release publish typst --repo . --program 'cvpkg' --token-file"));
    assert_eq!(npm_flow.matches("TYPST_PR_TOKEN").count(), 1);
    assert!(job(&npm_flow, "publish-typst").contains("needs: [promote]"));
    // One job per destination: a crate program has no npm job and the other way round.
    assert!(!crate_flow.contains("publish-npm") && !npm_flow.contains("publish-crates"));
    let publish = steps(job(&crate_flow, "publish-crates"));
    let (_, role, body) = publish.last().unwrap();
    assert_eq!(role, "holder");
    assert!(body.contains("CHANNEL_TOKEN: ${{ secrets.CRATES_IO_TOKEN }}"));
    assert!(!body.contains("NPM_PUBLISH_TOKEN"));
    // The token goes to the tool in a file that exists for this step only, never through argv or the tool's environment.
    let text = script(&crate_flow, "publish-crates", "Publish to crates");
    assert!(
        text.contains(
            "release publish crates --repo . --program 'cvlib' --token-file \"$token_file\""
        ),
        "{text}"
    );
    assert!(
        text.contains("unset CHANNEL_TOKEN") && text.contains("trap 'rm -f \"$token_file\"' EXIT")
    );
    assert!(
        script(&npm_flow, "publish-npm", "Publish to npm").contains("release publish npm --repo .")
    );
    assert!(steps(job(&npm_flow, "publish-npm"))
        .last()
        .unwrap()
        .2
        .contains("CHANNEL_TOKEN: ${{ secrets.NPM_PUBLISH_TOKEN }}"));
    // The registry token is in no other job and no other step of either workflow.
    for (flow, secret) in [
        (&crate_flow, "CRATES_IO_TOKEN"),
        (&npm_flow, "NPM_PUBLISH_TOKEN"),
    ] {
        assert_eq!(flow.matches(secret).count(), 1, "{secret}");
    }
    render(root.path(), true).unwrap();
}

#[test]
fn the_publish_table_is_refused_where_it_cannot_work() {
    let manifest = |extra: &str| format!("{MANIFEST}{extra}");
    let files = |toml: &'static str| [(".ci/release.toml", toml)];
    // A release program without the table, the table without the declaration, the table with no program to release.
    let error = render(repository(MANIFEST, &files(BINARY_TOML)).path(), false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no [publish] table"), "{error}");
    let error = render(repository(&manifest(PUBLISH), &[]).path(), false)
        .unwrap_err()
        .to_string();
    assert!(error.contains(".ci/release.toml"), "{error}");
    let worker_only = RELEASE_TOML;
    let error = render(
        repository(&manifest(PUBLISH), &files(worker_only)).path(),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("binary, crate or npm"), "{error}");
    // A worker-only declaration needs no [publish]: it belongs to [deliver].
    render(repository(MANIFEST, &files(worker_only)).path(), false).unwrap();
    // Both flows at once.
    let both = manifest(&format!(
        "{PUBLISH}\n[checks.build]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n[release]\nkind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"build\"]\nregistries = [\"crates\"]\n"
    ));
    let error = render(repository(&both, &files(LIBRARIES_TOML)).path(), false)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("both render the release workflow"),
        "{error}"
    );
    // A registry without its secret, one secret for two purposes, a name that is not an Actions secret, not on the central channel.
    let error = render(
        repository(
            &manifest("[publish]\nnpm_secret = \"NPM_PUBLISH_TOKEN\"\n"),
            &files(LIBRARIES_TOML),
        )
        .path(),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("[publish] needs crates_secret"), "{error}");
    let error = render(
        repository(
            &manifest("[publish]\ncrates_secret = \"X_TOKEN\"\nnpm_secret = \"X_TOKEN\"\n"),
            &files(LIBRARIES_TOML),
        )
        .path(),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("one secret, one purpose"), "{error}");
    let error = render(
        repository(
            &manifest("[publish]\nread_secret = \"lower\"\n"),
            &files(BINARY_TOML),
        )
        .path(),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("read_secret"), "{error}");
    let pinned = manifest(PUBLISH).replace(
        "render_schema = 3",
        "tool_revision = \"1234567890abcdef1234567890abcdef12345678\"",
    );
    let error = render(repository(&pinned, &files(BINARY_TOML)).path(), false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("render_schema = 2 or 3"), "{error}");
}

#[test]
fn a_release_workflow_that_exposes_a_credential_to_the_build_is_refused_by_check() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let path = ".forgejo/workflows/release.yml";
    let workflow = read(root.path(), path);
    for (what, edited) in [
        (
            "the build step",
            workflow.replacen(
                "      - name: Build\n",
                "      - name: Build\n        env:\n          CRATES: ${{ secrets.CRATES_IO_TOKEN }}\n",
                1,
            ),
        ),
        (
            "the seal",
            workflow.replacen(
                "      - name: Seal\n",
                "      - name: Seal\n        env:\n          READ: ${{ secrets.FORGE_READ_TOKEN }}\n",
                1,
            ),
        ),
        (
            "the leg command",
            workflow.replacen(
                "      - name: Run the macos leg\n",
                "      - name: Run the macos leg\n        env:\n          GITHUB_TOKEN: ${{ github.token }}\n",
                1,
            ),
        ),
        (
            "job level",
            workflow.replacen(
                "    env:\n      CI_COMMIT_SHA: ${{ github.sha }}\n    steps:",
                "    env:\n      CI_COMMIT_SHA: ${{ github.sha }}\n      FORGE_READ_TOKEN: ${{ secrets.FORGE_READ_TOKEN }}\n    steps:",
                1,
            ),
        ),
    ] {
        assert_ne!(edited, workflow, "{what}");
        write(root.path(), path, &edited);
        let error = render(root.path(), true).unwrap_err().to_string();
        assert!(error.contains("exposes a credential"), "{what}: {error}");
    }
}

#[cfg(unix)]
#[test]
fn the_plan_step_names_the_legs_the_version_holds() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let plan = script(&workflow, "build", "Plan the legs");
    let work = tempfile::tempdir().unwrap();
    for (platforms, expected) in [
        ("linux-x86_64\n", "legs="),
        (
            "linux-x86_64\nmacos-arm64\nwindows-x86_64\n",
            "legs=windows macos",
        ),
        ("linux-x86_64\nwindows-x86_64\n", "legs=windows"),
    ] {
        executable(
            &work.path().join("cidr"),
            &format!("#!/bin/sh\nprintf '{}'\n", platforms.replace('\n', "\\n")),
        );
        let output_file = work.path().join("output");
        fs::write(&output_file, "").unwrap();
        let output = bash(
            &plan,
            work.path(),
            &[
                ("CIDR_BIN", work.path().join("cidr").to_str().unwrap()),
                ("GITHUB_OUTPUT", output_file.to_str().unwrap()),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(&output_file).unwrap(),
            format!("{expected}\n")
        );
    }
}

#[cfg(unix)]
#[test]
fn the_read_token_is_a_file_that_exists_for_one_step_and_is_not_in_the_commands_environment() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let stage = script(&workflow, "promote", "Stage the draft");
    let work = tempfile::tempdir().unwrap();
    let seen = work.path().join("seen");
    executable(
        &work.path().join("cidr"),
        &format!(
            "#!/bin/sh\n{{ cat \"$CIDR_FORGE_READ_TOKEN_FILE\"; echo; stat -c %a \"$CIDR_FORGE_READ_TOKEN_FILE\"; echo \"${{FORGE_READ_TOKEN-unset}}\"; echo \"$CIDR_FORGE_READ_TOKEN_FILE\"; }} > {}\n",
            seen.display()
        ),
    );
    let temp = work.path().join("temp");
    fs::create_dir_all(&temp).unwrap();
    let output = bash(
        &stage,
        work.path(),
        &[
            ("CIDR_BIN", work.path().join("cidr").to_str().unwrap()),
            ("RUNNER_TEMP", temp.to_str().unwrap()),
            ("FORGE_READ_TOKEN", "read-token-value"),
            ("CIDR_FORGE_TOKEN", "job-token-value"),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seen = fs::read_to_string(&seen).unwrap();
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(&lines[..3], ["read-token-value", "600", "unset"]);
    // The file is gone when the step ends.
    assert!(!Path::new(lines[3]).exists());
}

#[cfg(unix)]
#[test]
fn the_acceptance_probe_shows_nothing_in_every_step_that_runs_the_repositorys_code() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let (forge, sha) = forge_with_one_commit();
    let probe = "git config --get-regexp 'extraheader|credential' || true\nenv | grep -ci -E 'token|secret|password|credential' || true\n";
    let path = std::env::var("PATH").unwrap();
    for (job_id, step) in [
        ("build", "Build"),
        ("build", "Plan the legs"),
        ("leg-macos", "Run the macos leg"),
        ("promote", "Seal"),
    ] {
        let source = script(
            &workflow,
            job_id,
            "Fetch the source without keeping a credential",
        )
        .replace(
            "${{ github.server_url }}",
            &format!("file://{}", forge.path().display()),
        )
        .replace("${{ github.repository }}", "o/r")
        .replace("${{ github.sha }}", &sha);
        let code = script(&workflow, job_id, step);
        let (prelude, _) = code
            .split_once("exec \"$CIDR_BIN\"")
            .or_else(|| code.split_once("platforms=$("))
            .unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let runner = [
            ("PATH", path.as_str()),
            ("HOME", home.path().to_str().unwrap()),
            ("GITHUB_TOKEN", "s3cr3t"),
            ("GITEA_TOKEN", "s3cr3t"),
            ("ACTIONS_RUNTIME_TOKEN", "s3cr3t"),
            ("CCID_FORGE_TOKEN", "s3cr3t"),
            ("CIDR_FORGE_TOKEN", "s3cr3t"),
            ("CIDR_FORGE_READ_TOKEN_FILE", "/run/credentials/read"),
            ("FORGE_READ_TOKEN", "s3cr3t"),
            ("CRATES_REGISTRY_PASSWORD", "s3cr3t"),
            ("CREDENTIALS_DIRECTORY", "/run/credentials"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ];
        let run = |text: &str| {
            let mut command = Command::new("bash");
            command
                .args(["-ec", text])
                .env_clear()
                .current_dir(workspace.path());
            for (key, value) in runner {
                command.env(key, value);
            }
            command.output().unwrap()
        };
        assert!(
            run(&source).status.success(),
            "{job_id}: {step}: the source step"
        );
        let output = run(&format!("{prelude}{probe}"));
        assert!(
            output.status.success(),
            "{job_id}: {step}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "0\n",
            "{job_id}: {step}"
        );
    }
}

#[test]
fn a_package_secret_replaces_the_job_token_where_packages_are_written() {
    // The job token cannot write generic packages (the forge answers 401), so a repository can name the secret of a token that can.
    let manifest = format!("{MANIFEST}{DELIVER}package_secret = \"FORGE_PACKAGE_TOKEN\"\n");
    let root = repository(
        &manifest,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    render(root.path(), false).unwrap();
    render(root.path(), true).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let secret = "${{ secrets.FORGE_PACKAGE_TOKEN }}";
    let of = |id: &str, step: &str| {
        steps(job(&workflow, id))
            .into_iter()
            .find(|(name, _, _)| name == step)
            .unwrap()
            .2
    };
    assert!(of("release", "Publish site").contains(&format!("CIDR_FORGE_TOKEN: {secret}")));
    assert!(of("deliver-site", "Deliver site").contains(&format!("CIDD_FORGE_TOKEN: {secret}")));
    assert!(of("rollback-site", "Roll site back").contains(&format!("CIDD_FORGE_TOKEN: {secret}")));
    assert_eq!(workflow.matches(secret).count(), 3);
    // Only holder steps carry it: the audit passes, and the default workflow carries no such secret.
    let default = delivering();
    render(default.path(), false).unwrap();
    assert!(!read(default.path(), ".forgejo/workflows/deliver.yml").contains("FORGE_PACKAGE_TOKEN"));
    // It is a secret of its own, not one of the others.
    let clash = manifest.replace("FORGE_PACKAGE_TOKEN", "CLOUDFLARE_DEPLOY_TOKEN");
    let root = repository(
        &clash,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    assert!(render(root.path(), false)
        .unwrap_err()
        .to_string()
        .contains("package_secret"));
}

#[cfg(unix)]
#[test]
fn the_source_step_asks_the_forge_itself_when_the_runners_local_copy_lacks_the_commit() {
    // Found by a real run: the runner's git configuration routes the forge's address to a local copy that does not hold a new
    // repository yet, and the fetch failed with "correct access rights". The step asks again, then without that configuration.
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let (forge, sha) = forge_with_one_commit();
    let source = script(
        &workflow,
        "build",
        "Fetch the source without keeping a credential",
    )
    .replace(
        "${{ github.server_url }}",
        &format!("file://{}", forge.path().display()),
    )
    .replace("${{ github.repository }}", "o/r")
    .replace("${{ github.sha }}", &sha);
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let missing = format!("file://{}/", forge.path().display());
    let output = Command::new("bash")
        .args(["-ec", &source])
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap())
        .env("HOME", home.path())
        .env("CCID_FORGE_TOKEN", "t")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // The configuration that routes the forge's address to a copy that is not there.
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            "url.file:///nonexistent-local-copy/.insteadOf",
        )
        .env("GIT_CONFIG_VALUE_0", &missing)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("fetching from the forge"));
    assert!(workspace.path().join("file").exists());
}
