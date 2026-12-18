//! The secret-isolation rule of the pipeline workflows, read back from the text of a workflow.
//!
//! The risk that matters is code we did not write running where a credential is: a dependency's build script that arrives
//! through an automatic dependency update. It is closed by construction in what the renderer writes, and `ccid render --check`
//! enforces it on the file in the repository, whoever wrote it:
//!
//! | Role (`# ccid-role:` above every step) | May hold | Must |
//! |---|---|---|
//! | `code`: runs the repository's or a dependency's code | no credential at all | remove every variable named like one first; never `uses:` |
//! | `fetch`: fetches our tool, the source or an artifact, shows a status | the job token | never run a build, leg or seal command |
//! | `holder`: runs one of our own binaries on files whose sums it checks | the job token and the read-only fetch credentials | run our binary (`$CIDR_BIN`, `$CIDD_BIN`, `ccid step-run`) and none of the build, leg and seal commands |
//! | `handoff`: writes a request and starts a host unit | no credential at all | contain `systemctl start --no-block`, run no build, leg or seal command |
//!
//! No registry, provider or signing credential is an Actions secret, ever: a run of a push to any branch receives the repository's
//! secrets, and the forge cannot scope a secret to a branch. Those credentials live in a HOST UNIT (a systemd credential of a unit
//! the job can only START); [`publishing_secrets`] refuses a workflow that maps one.
//!
//! No job holds a credential at job level. A delivery or rollback job has no checkout and no `code` step. No step traces its
//! commands (`set -x`), and a checkout action keeps no credential (`persist-credentials: false`).

const SECRET_WORDS: [&str; 6] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "CREDENTIAL",
    "PRIVATE_KEY",
    "API_KEY",
];

/// The subcommands that run the repository's code (the build, a platform leg, the seal).
const CODE_COMMANDS: [&str; 4] = [
    "worker build",
    "release build",
    "release leg run",
    "release seal",
];

/// What our own binaries look like in a `holder` step.
const OUR_BINARIES: [&str; 3] = ["\"$CIDR_BIN\"", "\"$CIDD_BIN\"", "step-run"];

/// Whether the name of an environment variable can hold a credential.
fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    SECRET_WORDS.iter().any(|word| upper.contains(word))
}

/// Names that look like a registry, provider or signing credential: an Actions secret of that kind is refused in every workflow.
const PUBLISHING_WORDS: [&str; 14] = [
    "CRATES",
    "NPM",
    "PYPI",
    "JSR",
    "CLOUDFLARE",
    "PUBLISH",
    "SIGNING",
    "GPG",
    "PGP",
    "AUR_",
    "_AUR",
    "REGISTRY",
    "PROVIDER",
    "TAP_",
];

/// The Actions secrets a workflow maps whose names look like a publishing credential, one message each. Empty when there is none.
pub(crate) fn publishing_secrets(workflow: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for part in workflow.split("secrets.").skip(1) {
        let name: String = part
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let upper = name.to_ascii_uppercase();
        // `CARGO_REGISTRIES_<NAME>_TOKEN` is the READ token of `fetch_tokens`, the name cargo itself reads.
        if upper.starts_with("CARGO_REGISTRIES_") && upper.ends_with("_TOKEN") {
            continue;
        }
        if PUBLISHING_WORDS.iter().any(|word| upper.contains(word)) && !found.contains(&name) {
            found.push(name);
        }
    }
    found
        .into_iter()
        .map(|name| {
            format!(
                "the secret {name} looks like a registry, provider or signing credential: no such credential is an Actions secret (a push to any branch receives it); a job only starts the host unit that holds it (docs/pipeline.md, \"Publication and delivery are host units\")"
            )
        })
        .collect()
}

/// A credential reference in text: an Actions secret, the job token, or a runner token variable.
fn credential(text: &str) -> Option<&'static str> {
    [
        "secrets.",
        "github.token",
        "ACTIONS_RUNTIME_TOKEN",
        "ACTIONS_ID_TOKEN",
    ]
    .into_iter()
    .find(|needle| text.contains(needle))
}

struct Step {
    name: String,
    role: Option<String>,
    text: String,
}

struct Job {
    id: String,
    header: String,
    steps: Vec<Step>,
}

fn parse(workflow: &str) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut in_jobs = false;
    let mut in_steps = false;
    let mut role: Option<String> = None;
    for line in workflow.lines() {
        if line == "jobs:" {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        if line.starts_with("  ") && !line.starts_with("   ") && line.trim_end().ends_with(':') {
            jobs.push(Job {
                id: line.trim().trim_end_matches(':').to_owned(),
                header: String::new(),
                steps: Vec::new(),
            });
            in_steps = false;
            role = None;
            continue;
        }
        let Some(job) = jobs.last_mut() else {
            continue;
        };
        if line == "    steps:" {
            in_steps = true;
            continue;
        }
        if !in_steps {
            job.header.push_str(line);
            job.header.push('\n');
            continue;
        }
        if let Some(word) = line.strip_prefix("      # ccid-role: ") {
            role = Some(word.trim().to_owned());
        } else if let Some(name) = line.strip_prefix("      - name: ") {
            job.steps.push(Step {
                name: name.trim().to_owned(),
                role: role.take(),
                text: format!("{line}\n"),
            });
        } else if let Some(step) = job.steps.last_mut() {
            step.text.push_str(line);
            step.text.push('\n');
        }
    }
    jobs
}

/// The names of the environment variables a step maps (`env:` block entries).
fn env_names(step: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut inside = false;
    for line in step.lines() {
        if line == "        env:" {
            inside = true;
        } else if inside {
            match line.strip_prefix("          ") {
                Some(entry) if !entry.starts_with(' ') => {
                    if let Some((name, _)) = entry.split_once(':') {
                        names.push(name.trim().to_owned());
                    }
                }
                _ => inside = false,
            }
        }
    }
    names
}

/// The rule, applied to the text of a rendered or committed pipeline workflow: every violation, one line each.
pub(crate) fn check(workflow: &str) -> Result<(), Vec<String>> {
    let mut problems = Vec::new();
    for job in parse(workflow) {
        let id = &job.id;
        if let Some(found) = credential(&job.header) {
            problems.push(format!(
                "job {id} holds a credential at job level ({found}): a credential belongs to one step"
            ));
        }
        let header_env = job
            .header
            .lines()
            .skip_while(|line| *line != "    env:")
            .skip(1)
            .take_while(|line| line.starts_with("      "))
            .filter_map(|line| line.trim().split_once(':').map(|(name, _)| name.to_owned()))
            .find(|name| secret_name(name));
        if let Some(name) = header_env {
            problems.push(format!("job {id} maps {name} at job level"));
        }
        let delivery_job = id.starts_with("deliver-") || id.starts_with("rollback-");
        for step in &job.steps {
            let name = &step.name;
            let at = format!("job {id}, step {name}");
            let text = &step.text;
            if text.contains("set -x") || text.contains("xtrace") {
                problems.push(format!("{at}: traces its commands"));
            }
            if text.contains("uses: actions/checkout")
                && !text.contains("persist-credentials: false")
            {
                problems.push(format!("{at}: a checkout keeps the job's credential (persist-credentials: false is missing)"));
            }
            if delivery_job && (text.contains("git init") || text.contains("actions/checkout")) {
                problems.push(format!("{at}: a delivery job has no checkout"));
            }
            let runs_code = CODE_COMMANDS.iter().any(|command| text.contains(command));
            match step.role.as_deref() {
                None => problems.push(format!(
                    "{at}: no role (# ccid-role: code, fetch or holder)"
                )),
                Some("code") => {
                    if delivery_job {
                        problems.push(format!("{at}: a delivery job runs no repository code"));
                    }
                    if let Some(found) = credential(text) {
                        problems.push(format!(
                            "{at}: runs repository code and is given a credential ({found})"
                        ));
                    }
                    if let Some(variable) = env_names(text).into_iter().find(|n| secret_name(n)) {
                        problems.push(format!("{at}: runs repository code and maps {variable}"));
                    }
                    if !text.contains("unset \"$name\"") {
                        problems.push(format!("{at}: runs repository code without removing the variables that can hold a credential"));
                    }
                    if text.contains("        uses:") {
                        problems.push(format!("{at}: runs repository code through an action"));
                    }
                }
                Some("fetch") => {
                    if text.contains("secrets.") {
                        problems.push(format!("{at}: fetches and is given a secret (only the job token may reach a fetching step)"));
                    }
                    if runs_code {
                        problems.push(format!("{at}: fetches and runs repository code"));
                    }
                }
                Some("holder") => {
                    if !OUR_BINARIES.iter().any(|binary| text.contains(binary)) {
                        problems.push(format!(
                            "{at}: holds a credential but runs none of our own binaries"
                        ));
                    }
                    if runs_code {
                        problems.push(format!("{at}: holds a credential and runs repository code"));
                    }
                    if text.contains("        uses:") {
                        problems.push(format!("{at}: holds a credential and runs an action"));
                    }
                }
                Some("handoff") => {
                    if let Some(found) = credential(text) {
                        problems.push(format!("{at}: hands a request to a host unit and is given a credential ({found})"));
                    }
                    if let Some(variable) = env_names(text).into_iter().find(|n| secret_name(n)) {
                        problems.push(format!(
                            "{at}: hands a request to a host unit and maps {variable}"
                        ));
                    }
                    if !text.contains("systemctl start --no-block") {
                        problems.push(format!(
                            "{at}: a handoff starts a host unit with systemctl start --no-block"
                        ));
                    }
                    if runs_code || text.contains("        uses:") {
                        problems.push(format!(
                            "{at}: a handoff runs no repository code and no action"
                        ));
                    }
                }
                Some(other) => problems.push(format!("{at}: unknown role {other:?}")),
            }
        }
    }
    problems.extend(publishing_secrets(workflow));
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workflow(steps: &str) -> String {
        format!(
            "# m\nname: w\non:\n  push:\njobs:\n  build:\n    runs-on: linux\n    steps:\n{steps}"
        )
    }

    const PRELUDE: &str =
        "          for name in $(env); do\n            unset \"$name\"\n          done\n";

    #[test]
    fn a_clean_workflow_passes() {
        let text = workflow(&format!(
            "      # ccid-role: code\n      - name: build\n        run: |\n{PRELUDE}          exec \"$CIDR_BIN\" worker build\n      # ccid-role: holder\n      - name: publish\n        env:\n          CIDR_FORGE_TOKEN: ${{{{ github.token }}}}\n          OTHER_TOKEN: ${{{{ secrets.PLAIN }}}}\n        run: |\n          \"$CIDR_BIN\" release promote\n"
        ));
        assert_eq!(check(&text), Ok(()));
    }

    #[test]
    fn a_credential_in_a_step_that_runs_repository_code_is_refused() {
        for injected in [
            "          X: ${{ secrets.PLAIN }}\n",
            "          X: ${{ github.token }}\n",
            "          GITHUB_TOKEN: ''\n",
        ] {
            let text = workflow(&format!(
                "      # ccid-role: code\n      - name: build\n        env:\n{injected}        run: |\n{PRELUDE}          exec \"$CIDR_BIN\" worker build\n"
            ));
            let problems = check(&text).unwrap_err();
            assert!(
                problems
                    .iter()
                    .any(|p| p.contains("job build, step build: runs repository code")),
                "{problems:?}"
            );
        }
    }

    #[test]
    fn a_secret_at_job_level_or_in_a_fetching_step_is_refused() {
        let mut text = workflow(
            "      # ccid-role: fetch\n      - name: tools\n        run: |\n          echo\n",
        );
        text = text.replace(
            "    runs-on: linux\n",
            "    runs-on: linux\n    env:\n      NPM_TOKEN: ${{ secrets.PLAIN }}\n",
        );
        let problems = check(&text).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("at job level")),
            "{problems:?}"
        );
        let text = workflow("      # ccid-role: fetch\n      - name: tools\n        env:\n          X: ${{ secrets.PLAIN }}\n        run: |\n          echo\n");
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("fetches and is given a secret")));
    }

    #[test]
    fn a_holder_that_is_not_ours_or_runs_the_repository_is_refused() {
        let text = workflow("      # ccid-role: holder\n      - name: publish\n        env:\n          T: ${{ secrets.PLAIN }}\n        run: |\n          npm publish\n");
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("none of our own binaries")));
        let text = workflow("      # ccid-role: holder\n      - name: publish\n        env:\n          T: ${{ secrets.PLAIN }}\n        run: |\n          \"$CIDR_BIN\" release build\n");
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("runs repository code")));
        let text = workflow(
            "      # ccid-role: holder\n      - name: publish\n        uses: some/action@v1\n",
        );
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("runs an action")));
    }

    #[test]
    fn a_step_needs_a_role_and_no_step_traces_or_keeps_a_checkout_credential() {
        let text = workflow("      - name: x\n        run: |\n          set -x\n");
        let problems = check(&text).unwrap_err();
        assert!(problems.iter().any(|p| p.contains("no role")));
        assert!(problems.iter().any(|p| p.contains("traces")));
        let text = workflow(
            "      # ccid-role: fetch\n      - name: x\n        uses: actions/checkout@v4\n",
        );
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("persist-credentials")));
        let text = workflow("      # ccid-role: fetch\n      - name: x\n        uses: actions/checkout@v4\n        with:\n          persist-credentials: false\n");
        assert_eq!(check(&text), Ok(()));
    }

    #[test]
    fn a_delivery_job_has_no_checkout_and_no_code_step() {
        let text =
            workflow("      # ccid-role: fetch\n      - name: x\n        run: |\n          echo\n")
                .replace("  build:", "  deliver-site:");
        assert_eq!(check(&text), Ok(()));
        let text = text.replace("run: |\n          echo", "run: |\n          git init .");
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("no checkout")));
        let text = workflow(&format!(
            "      # ccid-role: code\n      - name: x\n        run: |\n{PRELUDE}"
        ))
        .replace("  build:", "  rollback-site:");
        assert!(check(&text)
            .unwrap_err()
            .iter()
            .any(|p| p.contains("runs no repository code")));
    }

    #[test]
    fn a_handoff_holds_nothing_and_starts_a_unit_without_blocking() {
        let step = "      # ccid-role: handoff\n      - name: hand\n        run: |\n          systemctl start --no-block u@1.service\n";
        assert_eq!(check(&workflow(step)), Ok(()));
        let with_token = step.replace(
            "      - name: hand\n",
            "      - name: hand\n        env:\n          T: ${{ github.token }}\n",
        );
        assert!(check(&workflow(&with_token))
            .unwrap_err()
            .iter()
            .any(|p| p.contains("is given a credential")));
        let blocking = step.replace(" --no-block", "");
        assert!(check(&workflow(&blocking))
            .unwrap_err()
            .iter()
            .any(|p| p.contains("--no-block")));
        let code = step.replace("systemctl", "\"$CIDR_BIN\" release build; systemctl");
        assert!(check(&workflow(&code))
            .unwrap_err()
            .iter()
            .any(|p| p.contains("runs no repository code")));
    }

    #[test]
    fn a_secret_named_like_a_registry_provider_or_signing_credential_is_refused_everywhere() {
        for name in [
            "CRATES_IO_TOKEN",
            "NPM_TOKEN",
            "PYPI_PUBLISH",
            "JSR_KEY",
            "CLOUDFLARE_API",
            "GPG_SIGNING_KEY",
            "AUR_KEY",
            "TAP_TOKEN",
            "REGISTRY_TOKEN",
        ] {
            let found = publishing_secrets(&format!("x: ${{{{ secrets.{name} }}}}"));
            assert_eq!(found.len(), 1, "{name}");
            assert!(
                found[0].contains(name) && found[0].contains("host unit"),
                "{found:?}"
            );
        }
        // Read-only fetch keys, the read token of fetch_tokens and ordinary secrets stay.
        for name in [
            "DECLARATIONS_READ_KEY",
            "CGSD_READ_KEY",
            "DEPLOY_READ_KEY",
            "CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN",
            "PLAIN",
        ] {
            assert!(
                publishing_secrets(&format!("x: ${{{{ secrets.{name} }}}}")).is_empty(),
                "{name}"
            );
        }
        // One message per name, however often it is mapped.
        assert_eq!(
            publishing_secrets("a: ${{ secrets.NPM_TOKEN }} b: ${{ secrets.NPM_TOKEN }}").len(),
            1
        );
    }
}
