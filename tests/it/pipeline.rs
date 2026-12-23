//! The pipeline workflows `ccid render` writes from `.ci/delivery.toml` and `.ci/release.toml`: golden renders, the contract of
//! the delivery job with the delivery tool, the refusals, and the shell the steps run (the tool fetch, the status summary and
//! `ccid step-run`) executed for real against fakes.

use crate::Command;
use std::{
    fs,
    path::{Path, PathBuf},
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
    crate::render_with_fixture(root, Path::new(".ci/ccid.toml"), check)
}

fn read(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative)).unwrap()
}

/// Compare with the golden file, or write it with `CCID_BLESS_PIPELINE_GOLDEN=1`.
/// The `ccid-render-stamp` line is stripped on both sides before comparing:
/// it names the build that ran (version and revision), not the body, so no
/// golden holds one build's identity. Its presence is asserted by
/// `a_fresh_render_carries_the_stamp` in `crates/ccidmain/src/render.rs`.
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
    // Stripped on both sides (see above): the golden holds the fixed
    // `# ccid-render-stamp: 0.1.0 -` line a fresh render starts from.
    assert!(
        crate::without_stamp(&expected) == crate::without_stamp(actual),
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

/// `destination = "release"` (a deployment with no host unit): the pinned release tool has `worker publish --to-release`, so the
/// workflow renders a `release` job between the build and the hand-off. Only it holds a token (the job token, for the release
/// and the `release-sums` status), only on main; the build hands the bundle on as an artifact of the run.
#[test]
fn the_release_destination_renders_a_release_job_as_the_golden() {
    let root = repository(
        &format!("{MANIFEST}[deliver]\ndestination = \"release\"\n"),
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    golden("deliver-release.yml", &workflow);
    render(root.path(), true).unwrap();
    let release = job(&workflow, "release");
    assert!(release.contains("needs: [build]"), "{release}");
    assert!(release.contains("contents: write") && release.contains("statuses: write"));
    let publish = script(&workflow, "release", "Publish site");
    assert!(
        publish.contains("worker publish --out \"$RUNNER_TEMP/release/site\" --forge \"$GITHUB_SERVER_URL\" --repo \"$GITHUB_REPOSITORY\" --program 'site' --commit \"$GITHUB_SHA\" --token-file \"$token_file\" --to-release"),
        "{publish}"
    );
    assert!(job(&workflow, "deliver-site").contains("needs: [release]"));
    // No other job may write: the build holds no write permission, the hand-off nothing.
    assert_eq!(workflow.matches("contents: write").count(), 1, "{workflow}");
    assert!(!workflow.contains("secrets."));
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
fn no_job_of_the_delivery_workflow_holds_a_secret_and_the_jobs_after_the_build_only_start_the_unit()
{
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    // Not one secret, not one job token below the steps that fetch the tool and the source: a push to any branch receives a secret.
    assert!(!workflow.contains("secrets."), "{workflow}");
    for id in ["deliver-site", "rollback-site"] {
        let text = job(&workflow, id);
        assert!(
            !text.contains("github.token") && !text.contains("secrets."),
            "{id}\n{text}"
        );
        let all = steps(text);
        assert_eq!(all.len(), 1, "{id}: one step");
        assert_eq!(all[0].1, "handoff", "{id}");
        // No checkout, no repository code, no tools: the step starts a unit.
        assert!(
            !text.contains("git init")
                && !text.contains("actions/checkout")
                && !text.contains("CIDD_BIN"),
            "{id}"
        );
        assert!(!text.contains("set -x"), "{id}");
    }
    assert!(!workflow.contains("set -x"));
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
    // Only the job token reaches a step, and only the steps that fetch the tool and the source.
    for (name, role, body) in steps(job(&workflow, "build")) {
        if body.contains("github.token") {
            assert_eq!(role, "fetch", "{name}");
        }
    }
}

#[test]
fn a_delivery_starts_the_unit_with_a_request_that_names_the_repository_the_target_and_the_run() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let text = script(&workflow, "deliver-site", "Hand site to the delivery unit");
    assert!(
        text.contains("dir=\"${CCID_DELIVERY_REQUEST_DIR:-$HOME/requests/delivery}\""),
        "{text}"
    );
    assert!(text.contains("instance=\"$GITHUB_SHA.site\""));
    assert!(text.contains("printf 'REPO=%s\\nTARGET=%s\\nRUN=%s-%s\\n' \"$GITHUB_REPOSITORY\" 'site' \"${GITHUB_RUN_ID:?}\" \"${GITHUB_RUN_ATTEMPT:?}\""));
    assert!(text.contains("systemctl start --no-block \"delivery@$instance.service\""));
    assert!(!text.contains("ROLLBACK_TO"));
    // The rollback names the version and refuses anything but a plain version id before it writes anything.
    let text = script(
        &workflow,
        "rollback-site",
        "Hand the rollback of site to the delivery unit",
    );
    assert!(
        text.contains("instance=\"$GITHUB_SHA.site.rollback-${GITHUB_RUN_ID:?}\""),
        "{text}"
    );
    assert!(text.contains("ROLLBACK_TO=%s\\n") && text.contains("\"$ROLLBACK_VERSION\""));
    assert!(text.contains("case \"${ROLLBACK_VERSION:?}\" in *[!A-Za-z0-9._-]*)"));
    let step = &steps(job(&workflow, "rollback-site"))[0].2;
    assert!(step.contains("ROLLBACK_VERSION: ${{ inputs.version }}") && !step.contains("secrets"));
    // The run's build is the CI check: nothing it makes is handed on (the host side builds from the commit it verified itself).
    assert!(!job(&workflow, "build").contains("upload-artifact"));
    assert!(!workflow.contains("release-sums-site"));
}

#[test]
fn the_unit_is_a_parameter_with_a_default() {
    let manifest = format!("{MANIFEST}\n[deliver]\nunit = \"site-delivery\"\n");
    let root = repository(
        &manifest,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    assert!(
        workflow.contains("\"site-delivery@$instance.service\"")
            && !workflow.contains("\"delivery@")
    );
    for bad in ["Delivery", "a b", "x;y", "-a", "a-", ""] {
        let manifest = format!("{MANIFEST}\n[deliver]\nunit = \"{bad}\"\n");
        let root = repository(
            &manifest,
            &[
                (".ci/release.toml", RELEASE_TOML),
                (".ci/delivery.toml", DELIVERY_TOML),
            ],
        );
        assert!(
            render(root.path(), false)
                .unwrap_err()
                .to_string()
                .contains("unit name"),
            "{bad:?}"
        );
    }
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
    for id in ["build", "deliver-site"] {
        assert!(
            job(&workflow, id).contains(
                "if: ${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}"
            ),
            "{id}"
        );
    }
    // A delivery starts only after the check (the build) of the same run is green; no job in between holds anything.
    assert!(job(&workflow, "deliver-site").contains("needs: [build]"));
    let rollback = job(&workflow, "rollback-site");
    assert!(rollback.contains("github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main' && inputs.target == 'site'"));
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
    // Every credential key of the earlier design is refused with the route that replaces it.
    for key in [
        "secret = \"PROVIDER_DEPLOY_TOKEN\"",
        "package_secret = \"FORGE_PACKAGE_TOKEN\"",
        "permit_repo = \"ssh://git@git.example.test/o/r.git\"",
        "fetch_keys = [\"READ_KEY\"]",
        "deadline_secs = 120",
    ] {
        let root = repository(&format!("{MANIFEST}\n[deliver]\n{key}\n"), &files);
        let error = render(root.path(), false).unwrap_err().to_string();
        assert!(
            error.contains("no registry, provider or signing credential is an Actions secret")
                && error.contains("host unit"),
            "{key}: {error}"
        );
    }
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

#[test]
fn a_workflow_that_maps_a_publishing_credential_is_refused_naming_the_host_unit_route() {
    // Whatever writes it: a fetch key named like a registry token, or a committed file that gained such a secret.
    let manifest = MANIFEST.replace(
        "command = [\"ccid:run-declared-checks\"]\n",
        "command = [\"ccid:run-declared-checks\"]\nfetch_keys = [\"CRATES_IO_TOKEN\"]\n",
    );
    let error = render(repository(&manifest, &[]).path(), false)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "the secret CRATES_IO_TOKEN looks like a registry, provider or signing credential"
        ) && error.contains("host unit"),
        "{error}"
    );
    // A committed workflow that gained one is named by `--check`, whatever else differs.
    let root = delivering();
    render(root.path(), false).unwrap();
    let path = ".forgejo/workflows/deliver.yml";
    let workflow = read(root.path(), path);
    write(
        root.path(),
        path,
        &workflow.replace(
            "      - name: Build site\n",
            "      - name: Build site\n        env:\n          X: ${{ secrets.NPM_PUBLISH_TOKEN }}\n",
        ),
    );
    let error = render(root.path(), true).unwrap_err().to_string();
    assert!(
        error.contains("NPM_PUBLISH_TOKEN") && error.contains("host unit"),
        "{error}"
    );
    // The read-only fetch keys and read tokens a job legitimately has are not publishing credentials.
    for ok in [
        "DECLARATIONS_READ_KEY",
        "CGSD_READ_KEY",
        "CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN",
    ] {
        assert!(audit_names(ok).is_empty(), "{ok}");
    }
}

fn audit_names(name: &str) -> Vec<String> {
    // The same function `render --check` uses, on one mapped secret.
    ccid::render::pipeline::publishing_secrets(&format!("env:\n  X: ${{{{ secrets.{name} }}}}\n"))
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
    crate::write_program(path, content);
}

#[cfg(unix)]
#[test]
fn the_tools_step_fetches_a_channel_member_by_digest_and_refuses_a_binary_that_does_not_match() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    let tools = script(&workflow, "build", "Fetch our tools");
    let work = tempfile::tempdir().unwrap();
    let packages = work.path().join("packages");
    let binary = "#!/bin/sh\necho cidr\n";
    // `cidr` is a member of the channel; ccid is its own release. Both are served from a package base by revision.
    let revision = "1111111111111111111111111111111111111111";
    let ccid_revision = "2222222222222222222222222222222222222222";
    let triple = "x86_64-unknown-linux-gnu";
    for (name, rev, body) in [
        ("cidr", revision, binary),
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
        "tools": {"cidr": {"default": {"revision": revision, "sha256": sha256(binary.as_bytes())}}}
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
                "CIDR_TOOL_URL".to_owned(),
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
    let output = run("cidr");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let exported = fs::read_to_string(&github_env).unwrap();
    assert!(
        exported.contains("CIDR_BIN=") && !exported.contains("CCID_BIN="),
        "{exported}"
    );
    assert!(exported.contains(&format!(
        "CIDR_CHANNEL_FILE={}",
        temp.join("ccid-channel.json").display()
    )));
    let cidr = exported
        .lines()
        .find_map(|line| line.strip_prefix("CIDR_BIN="))
        .unwrap();
    assert!(
        cidr.contains(&format!("/cidr/{revision}/{triple}/cidr")),
        "{cidr}"
    );
    assert_eq!(fs::read_to_string(cidr).unwrap(), binary);
    // A cached copy whose digest has moved on is fetched again from the package base and
    // replaced by the atomic rename over the 0555 file, not refused: the evil bytes never
    // run and the tool on disk is the release.
    fs::remove_file(cidr).unwrap();
    executable(Path::new(cidr), "#!/bin/sh\necho evil\n");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(cidr, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let output = run("cidr");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(cidr).unwrap(), binary);
    // Without a package base, a copy that does not match the digest is still refused.
    let mut no_base = envs("cidr");
    no_base.retain(|(key, _)| key != "CIDR_TOOL_URL");
    fs::remove_file(cidr).unwrap();
    executable(Path::new(cidr), "#!/bin/sh\necho evil\n");
    let borrowed: Vec<(&str, &str)> = no_base
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let output = bash(&tools, work.path(), &borrowed);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("refusing to run it"));
    // A tool's own variables win over the CCID_* ones the runner already provides: its own tool root is used.
    let own_root = work.path().join("own-root");
    let mut owned = envs("cidr");
    owned.push(("CIDR_TOOL_ROOT".to_owned(), own_root.display().to_string()));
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
        .join(format!("cidr/{revision}/{triple}/cidr"))
        .exists());
    // A channel without an entry for a requested tool selects nothing.
    let channel = serde_json::json!({"default": {"revision": ccid_revision, "sha256": sha256(b"#!/bin/sh\necho ccid\n")}});
    fs::write(&channel_path, channel.to_string()).unwrap();
    fs::remove_file(work.path().join("cache/ccid-channel/last-good.json")).unwrap();
    let output = run("cidr");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no cidr release is selected"));
}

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
    let leak = "        env:\n          LEAK: ${{ secrets.PLAIN_VALUE }}\n";
    for (what, edited, expected) in [
        (
            "the build step",
            workflow.replace("      - name: Build site\n", &format!("      - name: Build site\n{leak}")),
            "job build, step Build site: runs repository code and is given a credential (secrets)",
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
                "  build:\n    env:\n      LEAK: ${{ secrets.PLAIN_VALUE }}\n    if:",
            ),
            "job build holds a credential at job level (secrets)",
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
                "      - name: Hand site to the delivery unit\n",
                "      - name: Hand site to the delivery unit\n        uses: actions/checkout@v4\n",
                1,
            ),
            "persist-credentials",
        ),
        (
            "a step without a role",
            workflow.replacen("      # ccid-role: handoff\n", "", 1),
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
"#;

const BINARY_TOML: &str = r#"schema = 1

[[program]]
name = "tool"
kind = "binary"
version = "Cargo.toml"
platforms = ["linux-x86_64", "macos-arm64", "windows-x86_64"]
build = ["sh", ".ci/build.sh"]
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
            "handoff"
        ]
    );
    // The channels (taps here) are declared in the table and published by the host unit: no job of this workflow holds a secret, and
    // the last job only starts the unit with the request of the commit.
    assert!(!workflow.contains("secrets.") && !workflow.contains("CIDR_TAP_TOKEN"));
    let handoff = script(
        &workflow,
        "handoff",
        "Hand the release to the publication unit",
    );
    assert!(
        handoff.contains("dir=\"${CCID_RELEASE_REQUEST_DIR:-$HOME/requests/release}\""),
        "{handoff}"
    );
    assert!(
        handoff.contains("printf 'REPO=%s\\nTAG=%s\\n' \"$GITHUB_REPOSITORY\" \"$RELEASE_TAG\" > \"$dir/.$GITHUB_SHA.tmp\""),
        "{handoff}"
    );
    assert!(handoff.contains("systemctl start --no-block \"release-publish@$GITHUB_SHA.service\""));
    assert!(job(&workflow, "handoff").contains("needs: [upload, promote]"));
    assert!(job(&workflow, "upload").contains("        id: upload\n"));
    assert!(job(&workflow, "upload")
        .contains("    outputs:\n      version: ${{ steps.upload.outputs.version }}\n      tag: ${{ steps.upload.outputs.tag }}\n"));
    // The tag is the release tool's, never derived here.
    assert!(job(&workflow, "handoff")
        .contains("        env:\n          RELEASE_TAG: ${{ needs.upload.outputs.tag }}\n"));
    assert_eq!(steps(job(&workflow, "handoff"))[0].1, "handoff");
    assert!(workflow.contains("# Declared channels: homebrew, scoop.\n"));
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
    // No secret anywhere: the steps that hold anything hold the job token, and the last job holds nothing.
    assert!(!workflow.contains("secrets."), "{workflow}");
    for (name, role, body) in steps(job(&workflow, "handoff")) {
        assert_eq!(role, "handoff", "{name}");
        assert!(
            !body.contains("github.token") && !body.contains("CIDR_FORGE_TOKEN"),
            "{name}"
        );
    }
    // The seal, the build and the leg commands run the repository's code: separate steps, no credential.
    let seal = steps(job(&workflow, "promote"))
        .into_iter()
        .find(|(name, _, _)| name == "Seal")
        .unwrap();
    assert_eq!(seal.1, "code");
    // Nothing writes `set -x`, nothing keeps a checkout credential.
    assert!(!workflow.contains("set -x") && !workflow.contains("actions/checkout"));
}

/// cidr's promote refuses a draft without its seal marker (`sealed.ok`), which only `release seal` writes; the seal runs with
/// or without a declared command. A program that declares none still gets the Seal step, and its promote job fetches only
/// the release tool (no ccid: no repository command runs there).
#[test]
fn the_promote_job_seals_also_when_the_program_declares_no_seal_command() {
    let unsealed = BINARY_TOML.replace("seal = [\"sh\", \".ci/seal.sh\"]\n", "");
    assert_ne!(unsealed, BINARY_TOML);
    let root = releasing(&unsealed);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let steps = steps(job(&workflow, "promote"));
    let names: Vec<&str> = steps.iter().map(|(name, _, _)| name.as_str()).collect();
    let at = |name: &str| {
        names
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("{name}: {names:?}"))
    };
    assert!(
        at("Stage the draft") < at("Seal") && at("Seal") < at("Promote"),
        "{names:?}"
    );
    let seal = &steps[at("Seal")];
    assert_eq!(seal.1, "code");
    assert!(seal.2.contains("release seal"), "{}", seal.2);
    assert!(
        !job(&workflow, "promote").contains("Put ccid on PATH"),
        "{workflow}"
    );
}

const LIBRARY_TOML: &str = r#"schema = 1

[[program]]
name = "cgreet"
kind = "library"
version = "Cargo.toml"
build = ["ccid", "check", "--repo", ".", "--check", "pack"]
channels = ["crates", "npm", "pypi"]
packages = [
  { registry = "crates", name = "cgreet", file = "cgreet-{version}.crate" },
  { registry = "npm", name = "@corbet-labs/cgreet", file = "corbet-labs-cgreet-{version}.tgz" },
  { registry = "pypi", name = "cgreet", file = "cgreet-{version}.tar.gz" },
  { registry = "pypi", name = "cgreet", file = "cgreet-{version}-py3-none-any.whl" },
]
"#;

/// A library program renders one `release.yml` like a binary without legs: preflight, build,
/// upload, promote (with the always-rendered Seal step), handoff. Its build starts `ccid`, so
/// the build job fetches ccid too.
#[test]
fn a_library_program_renders_its_release_workflow_as_the_golden() {
    let root = releasing(LIBRARY_TOML);
    let report = render(root.path(), false).unwrap();
    assert!(report
        .files
        .contains(&".forgejo/workflows/release.yml".into()));
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    golden("library-release.yml", &workflow);
    render(root.path(), true).unwrap();
    let ids: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != "jobs:")
        .filter(|line| line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':'))
        .map(|line| line.trim().trim_end_matches(':'))
        .collect();
    assert_eq!(ids, ["preflight", "build", "upload", "promote", "handoff"]);
    assert!(workflow.contains("# Declared channels: crates, npm, pypi.\n"));
    assert!(job(&workflow, "build").contains("Put ccid on PATH"));
    let promote = job(&workflow, "promote");
    assert!(promote.contains("release seal"), "{promote}");
}

#[test]
fn a_library_going_to_homebrew_is_refused() {
    let toml = LIBRARY_TOML.replace(
        "channels = [\"crates\", \"npm\", \"pypi\"]",
        "channels = [\"crates\", \"homebrew\"]",
    );
    let error = render(releasing(&toml).path(), false)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("homebrew") && error.contains("channel of tools"),
        "{error}"
    );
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
    assert!(
        error.contains("binary, crate, npm, pypi or library"),
        "{error}"
    );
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
    // Every credential key of the earlier design is refused with the route that replaces it, and the unit is a plain name.
    for key in [
        "read_secret = \"FORGE_READ_TOKEN\"",
        "package_secret = \"FORGE_PACKAGE_TOKEN\"",
        "crates_secret = \"CRATES_IO_TOKEN\"",
        "npm_secret = \"NPM_PUBLISH_TOKEN\"",
        "homebrew_secret = \"TAP_HOMEBREW_TOKEN\"",
        "homebrew_tap = \"owner/homebrew-tap\"",
    ] {
        let error = render(
            repository(
                &manifest(&format!("[publish]\n{key}\n")),
                &files(BINARY_TOML),
            )
            .path(),
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("no registry, provider or signing credential is an Actions secret")
                && error.contains("host unit"),
            "{key}: {error}"
        );
    }
    let error = render(
        repository(
            &manifest("[publish]\nunit = \"Release Publish\"\n"),
            &files(BINARY_TOML),
        )
        .path(),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("unit name"), "{error}");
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
                "      - name: Build\n        env:\n          CRATES: ${{ secrets.PLAIN_VALUE }}\n",
                1,
            ),
        ),
        (
            "the seal",
            workflow.replacen(
                "      - name: Seal\n",
                "      - name: Seal\n        env:\n          READ: ${{ secrets.PLAIN_VALUE }}\n",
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
                "    env:\n      CI_COMMIT_SHA: ${{ github.sha }}\n      FORGE_VALUE: ${{ secrets.PLAIN_VALUE }}\n    steps:",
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

/// The handoff derives no tag: a repository of several programs and a single program that declares itself a product (both
/// `<program>-v<version>` in the release tool) hand off the tag the upload named, like any other release.
#[test]
fn the_release_handoff_takes_the_tag_the_upload_named_for_every_program() {
    let second = BINARY_TOML.replace(
        "[[program]]\nname = \"wheel\"\nkind = \"tap\"\n",
        "[[program]]\nname = \"other\"\nkind = \"crate\"\nversion = \"Cargo.toml\"\n",
    );
    assert_ne!(second, BINARY_TOML);
    let product = BINARY_TOML.replacen(
        "kind = \"binary\"\n",
        "kind = \"binary\"\nproduct = true\n",
        1,
    );
    assert_ne!(product, BINARY_TOML);
    for (text, file) in [
        (&second, ".forgejo/workflows/release-other.yml"),
        (&product, ".forgejo/workflows/release.yml"),
    ] {
        let root = releasing(text);
        let report = render(root.path(), false).unwrap();
        assert!(report.files.contains(&file.into()), "{file}");
        let workflow = read(root.path(), file);
        let handoff = script(
            &workflow,
            "handoff",
            "Hand the release to the publication unit",
        );
        assert!(handoff.contains("\"$RELEASE_TAG\" >"), "{handoff}");
        assert!(!handoff.contains("RELEASE_VERSION"), "{handoff}");
    }
}

#[cfg(unix)]
#[test]
fn the_release_handoff_writes_the_repository_and_the_tag() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let handoff = script(
        &workflow,
        "handoff",
        "Hand the release to the publication unit",
    );
    let work = tempfile::tempdir().unwrap();
    let requests = work.path().join("requests");
    fs::create_dir_all(&requests).unwrap();
    executable(&work.path().join("systemctl"), "#!/bin/sh\nexit 0\n");
    let path = format!(
        "{}:{}",
        work.path().display(),
        std::env::var("PATH").unwrap()
    );
    let home = work.path().to_str().unwrap().to_owned();
    let requests_dir = requests.to_str().unwrap().to_owned();
    let run = |version: &str| {
        bash(
            &handoff,
            work.path(),
            &[
                ("HOME", home.as_str()),
                ("CCID_RELEASE_REQUEST_DIR", requests_dir.as_str()),
                ("GITHUB_REPOSITORY", "o/r"),
                ("GITHUB_SHA", "abc"),
                ("RELEASE_TAG", version),
                ("PATH", path.as_str()),
            ],
        )
    };
    let output = run("v1.2.3");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(requests.join("abc")).unwrap(),
        "REPO=o/r\nTAG=v1.2.3\n"
    );
    fs::remove_file(requests.join("abc")).unwrap();
    let output = run("v1.2.3;rm");
    assert!(!output.status.success(), "{output:?}");
    assert!(!requests.join("abc").exists());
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

#[test]
#[cfg(unix)]
fn a_release_job_has_the_whole_history_and_the_tags_or_fails() {
    // A version named or checked from the history was passed over in a shallow checkout (cimx would have published a wrong number).
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let (forge, first) = forge_with_one_commit();
    let bare = forge.path().join("o/r.git");
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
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
    let work = forge.path().join("work");
    git(&work, &["commit", "-q", "--allow-empty", "-m", "feat: two"]);
    let second = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"],
    );
    // A local copy that lags: shallow, and taken before the tag existed.
    let copies = tempfile::tempdir().unwrap();
    git(
        copies.path(),
        &[
            "clone",
            "-q",
            "--bare",
            "--depth",
            "1",
            &format!("file://{}", bare.display()),
            "o/r.git",
        ],
    );
    git(&bare, &["tag", "v1.0.0", &first]);
    let server = format!("file://{}", forge.path().display());
    let run = |server: &str, copy: Option<&Path>| {
        let source = script(
            &workflow,
            "build",
            "Fetch the source without keeping a credential",
        )
        .replace("${{ github.server_url }}", server)
        .replace("${{ github.repository }}", "o/r")
        .replace("${{ github.sha }}", &second);
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let mut command = Command::new("bash");
        command
            .args(["-ec", &source])
            .env_clear()
            .current_dir(workspace.path())
            .env("PATH", std::env::var("PATH").unwrap())
            .env("HOME", home.path())
            .env("CCID_FORGE_TOKEN", "t")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        if let Some(copy) = copy {
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env(
                    "GIT_CONFIG_KEY_0",
                    format!("url.file://{}/.insteadOf", copy.display()),
                )
                .env("GIT_CONFIG_VALUE_0", format!("{server}/"));
        }
        (command.output().unwrap(), workspace)
    };
    for copy in [None, Some(copies.path())] {
        let (output, workspace) = run(&server, copy);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let at = workspace.path();
        assert_eq!(git(at, &["rev-parse", "--is-shallow-repository"]), "false");
        assert_eq!(git(at, &["rev-list", "--count", "HEAD"]), "2");
        assert_eq!(git(at, &["tag", "--list"]), "v1.0.0");
        assert_eq!(git(at, &["rev-parse", "HEAD"]), second);
    }
    // The copy holds the commit and the forge does not answer: no tags, no release.
    let (output, _workspace) = run("file:///nonexistent-forge", Some(copies.path()));
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("cannot fetch the whole history and the tags"));
}

#[test]
fn every_command_and_flag_of_the_release_tool_a_workflow_calls_exists_in_the_tool() {
    // The commands of cidr at dfc5207 (`cidr release ...` and `cidr worker build`). A job that calls anything else could only fail
    // at run time (`release publish` and the taps belong to the host unit): ccid renders none. The flags are checked against the
    // table the generators ask (`CIDR_FLAGS`) by the library's own test over these goldens; here the commands are listed.
    const EXISTING: [&str; 11] = [
        "release preflight",
        "release platforms",
        "release build",
        "release upload",
        "release leg fetch",
        "release leg run",
        "release leg put",
        "release stage",
        "release seal",
        "release promote",
        "worker build",
    ];
    let mut seen = std::collections::BTreeSet::new();
    for root in [releasing(BINARY_TOML), delivering()] {
        render(root.path(), false).unwrap();
        for file in [
            ".forgejo/workflows/release.yml",
            ".forgejo/workflows/deliver.yml",
        ] {
            let Ok(text) = fs::read_to_string(root.path().join(file)) else {
                continue;
            };
            for line in text.lines() {
                let Some((_, rest)) = line.split_once("\"$CIDR_BIN\" ") else {
                    continue;
                };
                let words: Vec<&str> = rest.split_whitespace().collect();
                let command = if words.first() == Some(&"release") && words.get(1) == Some(&"leg") {
                    words[..3].join(" ")
                } else {
                    words[..2].join(" ")
                };
                assert!(EXISTING.contains(&command.as_str()), "{file}: {command}");
                seen.insert(command);
            }
        }
    }
    // The flow of a binary with both legs and a seal, and a worker build, call all of them but the repeat of `platforms`.
    assert_eq!(seen.len(), EXISTING.len(), "{seen:?}");
}

#[test]
fn the_delivery_is_the_check_and_the_hand_off_by_default_and_has_no_release_job() {
    let root = delivering();
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/deliver.yml");
    // build (the check, no credential) -> deliver-<target> (one hand-off step); no job publishes anything.
    assert!(!workflow.contains("\n  release:\n"), "{workflow}");
    assert!(!workflow.contains("--to-release") && !workflow.contains("worker publish"));
    assert!(!workflow.contains("contents: write") && !workflow.contains("packages:"));
    assert!(!workflow.contains("secrets."));
    for (name, role, body) in steps(job(&workflow, "build")) {
        assert!(!body.contains("github.token") || role == "fetch", "{name}");
    }
    assert!(job(&workflow, "deliver-site").contains("needs: [build]"));
    for id in ["deliver-site", "rollback-site"] {
        let all = steps(job(&workflow, id));
        assert_eq!(all.len(), 1, "{id}");
        assert_eq!(all[0].1, "handoff", "{id}");
    }
    // Spelled out, the default is the same render.
    let spelled = repository(
        &format!("{MANIFEST}\n[deliver]\ndestination = \"unit\"\n"),
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    render(spelled.path(), false).unwrap();
    assert_eq!(
        read(spelled.path(), ".forgejo/workflows/deliver.yml"),
        workflow
    );
}

#[test]
fn a_package_destination_is_refused_in_every_spelling_and_a_variant_of_release_is_no_destination() {
    let files = [
        (".ci/release.toml", RELEASE_TOML),
        (".ci/delivery.toml", DELIVERY_TOML),
    ];
    // `package` needs a package credential no job token has.
    for spelling in ["package", "Package", " PACKAGE\\t"] {
        let root = repository(
            &format!("{MANIFEST}\n[deliver]\ndestination = \"{spelling}\"\n"),
            &files,
        );
        let error = render(root.path(), false).unwrap_err().to_string();
        assert!(
            error.contains("is refused") && error.contains("generic packages"),
            "{spelling:?}: {error}"
        );
        // Neither `render` nor `render --check` leaves a workflow behind.
        assert!(!root.path().join(".forgejo/workflows/deliver.yml").exists());
        assert!(render(root.path(), true).is_err(), "{spelling:?}");
    }
    // Only the plain word is the release destination; anything else is no destination at all.
    for bad in [
        "Release",
        "RELEASE",
        " release ",
        "\\trelease",
        "cloud",
        "host",
        "",
    ] {
        let root = repository(
            &format!("{MANIFEST}\n[deliver]\ndestination = \"{bad}\"\n"),
            &files,
        );
        let error = render(root.path(), false).unwrap_err().to_string();
        assert!(error.contains("destination must be"), "{bad:?}: {error}");
        assert!(!root.path().join(".forgejo/workflows/deliver.yml").exists());
    }
}

#[test]
fn a_release_dispatch_off_main_starts_no_job_that_writes() {
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let main = "github.ref == 'refs/heads/main'";
    // The first job stops a dispatch on any other branch; `upload` and `promote` (the job token's release write) say it themselves.
    for id in ["preflight", "upload", "promote", "handoff"] {
        let text = job(&workflow, id);
        let condition = text
            .lines()
            .find(|line| line.trim_start().starts_with("if:"))
            .unwrap_or_else(|| panic!("{id} has no condition:\n{text}"));
        assert!(condition.contains(main), "{id}: {condition}");
    }
    // Every other job is chained to them: a job that needs a skipped job does not run.
    assert!(job(&workflow, "build").contains("needs: [preflight]"));
    assert!(job(&workflow, "upload").contains("needs: [build]"));
}

#[test]
fn only_the_promotion_may_write_commit_statuses_and_it_keeps_the_main_only_condition() {
    // `release promote` records the digest of SHA256SUMS as the commit status `release-sums`; no other job writes statuses.
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let promote = job(&workflow, "promote");
    assert!(promote.contains("statuses: write"), "{promote}");
    assert!(promote.contains("contents: write"), "{promote}");
    assert!(
        promote.contains("github.ref == 'refs/heads/main'"),
        "{promote}"
    );
    for id in [
        "preflight",
        "build",
        "upload",
        "leg-macos",
        "leg-windows",
        "handoff",
    ] {
        let text = job(&workflow, id);
        assert!(!text.contains("statuses: write"), "{id}:\n{text}");
    }
    assert_eq!(workflow.matches("statuses: write").count(), 1);
}

#[test]
fn the_start_command_is_a_key_that_defaults_to_systemctl_and_the_release_handoff_runs_on_main_only()
{
    let root = releasing(BINARY_TOML);
    render(root.path(), false).unwrap();
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    let handoff = script(
        &workflow,
        "handoff",
        "Hand the release to the publication unit",
    );
    assert!(
        handoff.contains("\nsystemctl start --no-block \"release-publish@$GITHUB_SHA.service\"\n"),
        "{handoff}"
    );
    assert!(!workflow.contains("/run/current-system"));
    assert!(job(&workflow, "handoff")
        .contains("needs.promote.result == 'success' && github.ref == 'refs/heads/main'"));
    // A path to the command, for a host where it is not on PATH; a word that is no command is refused.
    let manifest = format!("{MANIFEST}\n[publish]\nstart = \"/usr/bin/systemctl\"\n");
    let custom = repository(&manifest, &[(".ci/release.toml", BINARY_TOML)]);
    render(custom.path(), false).unwrap();
    assert!(read(custom.path(), ".forgejo/workflows/release.yml")
        .contains("/usr/bin/systemctl start --no-block "));
    for bad in ["a b", "x;y", "../x", "-x", ""] {
        let manifest = format!("{MANIFEST}\n[publish]\nstart = \"{bad}\"\n");
        let root = repository(&manifest, &[(".ci/release.toml", BINARY_TOML)]);
        assert!(
            render(root.path(), false)
                .unwrap_err()
                .to_string()
                .contains("command word"),
            "{bad:?}"
        );
    }
    let delivery = delivering();
    render(delivery.path(), false).unwrap();
    let deliver = read(delivery.path(), ".forgejo/workflows/deliver.yml");
    assert!(
        deliver.contains("\n          systemctl start --no-block \"delivery@$instance.service\"\n")
            && !deliver.contains("/run/current-system")
    );
    let manifest = format!("{MANIFEST}\n[deliver]\nstart = \"/usr/bin/systemctl\"\n");
    let custom = repository(
        &manifest,
        &[
            (".ci/release.toml", RELEASE_TOML),
            (".ci/delivery.toml", DELIVERY_TOML),
        ],
    );
    render(custom.path(), false).unwrap();
    assert!(read(custom.path(), ".forgejo/workflows/deliver.yml")
        .contains("/usr/bin/systemctl start --no-block"));
}

#[test]
fn a_converted_release_renders_the_release_workflow() {
    // A repository on the old `[release]` form, converted with the real binary.
    let checks = "\n\
         [checks.release-build]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n\
         [checks.windows-leg]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n\
         [checks.seal-a]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n";
    let manifest = format!(
        "{MANIFEST}{checks}\
         [release]\nkind = \"binary\"\nversion = \"Cargo.toml\"\n\
         platforms = [\"linux-x86_64\", \"windows-x86_64\"]\n\
         build = [\"release-build\"]\nlegs = {{ windows = \"windows-leg\" }}\n\
         seal = [\"seal-a\"]\nmanifests = [\"manifest.json\"]\nnotes = \"CHANGELOG.md\"\n"
    );
    let root = repository(&manifest, &[]);
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["release", "convert", "--write", "--name", "prog"])
        .arg("--repo")
        .arg(root.path())
        .args([
            "--artifact",
            "linux-x86_64=prog-v{version}-linux-x86_64",
            "--artifact",
            "windows-x86_64=prog-v{version}-windows-x86_64.exe",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The converter wrote `.ci/release.toml`; each named check is kept as a `ccid check` argv for cidr to run.
    let converted = read(root.path(), ".ci/release.toml");
    assert!(
        converted.contains(
            "build = [\"ccid\", \"check\", \"--repo\", \".\", \"--check\", \"release-build\"]"
        ),
        "{converted}"
    );
    assert!(
        converted.contains("\"--check\", \"windows-leg\""),
        "{converted}"
    );
    assert!(converted.contains("\"--check\", \"seal-a\""), "{converted}");
    // A second convert refuses the file it wrote.
    let refused = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["release", "convert", "--write", "--name", "prog"])
        .arg("--repo")
        .arg(root.path())
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    // The migration finished by hand: `[release]` out, `[publish]` in; the checks stay, cidr runs them.
    write(
        root.path(),
        ".ci/ccid.toml",
        &format!("{MANIFEST}{checks}{PUBLISH}"),
    );
    let report = render(root.path(), false).unwrap();
    assert!(report
        .files
        .contains(&".forgejo/workflows/release.yml".into()));
    let workflow = read(root.path(), ".forgejo/workflows/release.yml");
    // The workflow names the converted program and builds it with cidr (which runs the converted argv).
    assert!(workflow.contains("--program 'prog'"), "{workflow}");
    assert!(job(&workflow, "build").contains("release build --repo . --program 'prog'"));
    assert!(job(&workflow, "leg-windows").contains("runs-on: windows"));
    // The converted commands start `ccid`: the jobs that run them fetch it by digest and put it on PATH; the others do not.
    for id in ["build", "leg-windows", "promote"] {
        let job = job(&workflow, id);
        assert!(job.contains("for tool_name in cidr ccid"), "{id}: {job}");
        assert!(
            job.contains("dirname \"$CCID_BIN\" >> \"$GITHUB_PATH\""),
            "{id}: {job}"
        );
    }
    for id in ["preflight", "upload"] {
        assert!(!job(&workflow, id).contains("ccid on PATH"), "{id}");
    }
}

#[test]
fn a_check_run_by_a_release_gets_this_binary_as_ccid_bin() {
    // Under cidr a release runs `ccid check --check <name>`; ccid-era scripts call "$CCID_BIN" as the old flow set it.
    let manifest = format!(
        "{MANIFEST}\n[checks.show-bin]\nkind = \"commands\"\ncache = false\n\
         commands = [[\"sh\", \"-c\", \"printf '%s' \\\"$CCID_BIN\\\" > \\\"$OUT\\\"\"]]\n"
    );
    let root = repository(&manifest, &[]);
    // The release tool's own name (`CIDR_RELEASE_DIR`) and its transition alias (`CCID_RELEASE_DIR`) both mark a release run,
    // so the alias can be retired without a release-run check losing CCID_BIN.
    let run = |release_dir: Option<(&str, &Path)>| {
        let out = root.path().join("bin.txt");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .args(["check", "--repo", ".", "--check", "show-bin"])
            .current_dir(root.path())
            .env("OUT", &out)
            .env_remove("CCID_BIN")
            .env_remove("CCID_RELEASE_DIR")
            .env_remove("CIDR_RELEASE_DIR");
        if let Some((name, dir)) = release_dir {
            command.env(name, dir);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::read_to_string(out).unwrap()
    };
    assert_eq!(run(None), "", "an ordinary check is not given CCID_BIN");
    for name in ["CIDR_RELEASE_DIR", "CCID_RELEASE_DIR"] {
        let given = run(Some((name, root.path())));
        assert!(given.ends_with("ccid"), "{name}: {given:?}");
    }
}
