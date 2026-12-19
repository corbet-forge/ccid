//! The pipeline workflows: delivery (`deliver.yml`, from `.ci/delivery.toml` and `[deliver]`) and, in a later part of this
//! module, the release (`release.yml`, from `.ci/release.toml`). Both are native Forgejo Actions workflows
//! that run our own tools (the release tool and the delivery tool) and never the repository's own code in a step that holds a
//! credential; see `docs/pipeline.md`.
//!
//! * `audit` the rule about where a credential may appear, read back from the text of a workflow (`render --check`).
//! * `yaml` the workflow as a value and as text; every step carries its role.
//! * `decl` what is read from the two tool declarations.
//! * `tools` the one step that finds our tools through the central channel, by digest.

pub(crate) mod audit;
mod decl;
mod deliver;
mod release;
mod steps;
mod tools;
pub(crate) mod yaml;

use crate::{failure, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path, path::PathBuf};
use yaml::{Role, Step};

/// The runner label every pipeline job asks for (the tools of the pipeline are Linux binaries; a platform leg names its own).
pub(crate) const RUNNER: &str = "linux";

/// Why a credential key of a table is refused: no registry, provider or signing credential is an Actions secret.
const HOST_UNIT_ROUTE: &str = "no registry, provider or signing credential is an Actions secret (a push to any branch receives it): a job only starts the host unit that holds it (docs/pipeline.md, \"Publication and delivery are host units\")";

/// The keys of `[deliver]` and `[publish]` that earlier releases of ccid took and that are refused now, with the route that replaces them.
fn refuse_credential_keys(table: &str, keys: &[(&str, &Option<toml::Value>)]) -> Result<()> {
    for (key, value) in keys {
        if value.is_some() {
            return Err(failure(format!("[{table}] {key}: {HOST_UNIT_ROUTE}")));
        }
    }
    Ok(())
}

/// The command that starts a unit (`systemctl`, or a path to it): one word of plain characters, found on `PATH` when it has no `/`.
fn start_command(what: &str, command: &str) -> Result<()> {
    let plain = !command.is_empty()
        && command.len() <= 128
        && command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && !command.contains("..")
        && !command.starts_with('-');
    if plain {
        Ok(())
    } else {
        Err(failure(format!(
            "{what} must be one command word of letters, digits and . _ - /, got {command:?}"
        )))
    }
}

/// A systemd unit template name, `[a-z0-9-]+` (the instance is written after `@`).
fn unit_name(what: &str, name: &str) -> Result<()> {
    let plain = !name.is_empty()
        && name.len() <= 48
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.ends_with('-');
    if plain {
        Ok(())
    } else {
        Err(failure(format!(
            "{what} must be a unit name of lowercase letters, digits and hyphens, got {name:?}"
        )))
    }
}

/// `[deliver]`: the delivery of `.ci/delivery.toml`. The targets are the file's. The job builds with the job token and then only
/// STARTS the host unit that holds the provider's token, reads the permit, runs the delivery tool and checks every gate itself;
/// nothing here is a credential.
#[derive(Debug, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Deliver {
    /// The template of the host unit the job starts (`<unit>@<instance>.service`); not deployed by ccid. Default `delivery`.
    pub unit: String,
    /// The command that starts it (`<start> start --no-block <unit>@<instance>.service`): default `systemctl`, found on `PATH`.
    pub start: String,
    /// Where what is delivered comes from. `unit` (the default): the host unit builds from the commit it verified itself; the
    /// workflow's `build` job is a CI check and nothing it makes goes out. `release`: for a deployment that has no host unit, a
    /// `release` job puts the bundle into a forge release of this repository (writable by every run of the repository; not used where
    /// a host unit exists), rendered while the pinned release tool has `worker publish --to-release`. `package`: refused (the job token
    /// cannot write generic packages on this forge).
    pub destination: String,
    // The keys earlier releases took, kept only to refuse them with the route that replaces them.
    secret: Option<toml::Value>,
    permit_repo: Option<toml::Value>,
    fetch_keys: Option<toml::Value>,
    deadline_secs: Option<toml::Value>,
    package_secret: Option<toml::Value>,
}

impl Default for Deliver {
    fn default() -> Deliver {
        Deliver {
            unit: "delivery".to_owned(),
            start: "systemctl".to_owned(),
            destination: "unit".to_owned(),
            secret: None,
            permit_repo: None,
            fetch_keys: None,
            deadline_secs: None,
            package_secret: None,
        }
    }
}

impl Deliver {
    pub(crate) fn validate(&self) -> Result<()> {
        refuse_credential_keys(
            "deliver",
            &[
                ("secret", &self.secret),
                ("package_secret", &self.package_secret),
                ("permit_repo", &self.permit_repo),
                ("fetch_keys", &self.fetch_keys),
                ("deadline_secs", &self.deadline_secs),
            ],
        )?;
        unit_name("[deliver] unit", &self.unit)?;
        start_command("[deliver] start", &self.start)?;
        if !["unit", "release", "package"].contains(&self.destination.as_str()) {
            return Err(failure(format!(
                "[deliver] destination must be \"unit\", \"release\" or \"package\", got {:?}",
                self.destination
            )));
        }
        Ok(())
    }
}

/// `[publish]`: the release workflow of `.ci/release.toml`. The table itself switches the workflow on. The job builds and records the
/// release with the job token and its last step only STARTS the host unit that holds the registry keys: the unit re-checks the gates
/// and publishes every channel the release table declares.
#[derive(Debug, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Publish {
    /// The template of the host unit the job starts (`<unit>@<commit>.service`). Default `release-publish`.
    pub unit: String,
    /// The command that starts it: default `systemctl`, found on `PATH`.
    pub start: String,
    // The keys earlier releases took, kept only to refuse them with the route that replaces them.
    read_secret: Option<toml::Value>,
    package_secret: Option<toml::Value>,
    crates_secret: Option<toml::Value>,
    npm_secret: Option<toml::Value>,
    pypi_secret: Option<toml::Value>,
    jsr_secret: Option<toml::Value>,
    aur_secret: Option<toml::Value>,
    typst_secret: Option<toml::Value>,
    deb_secret: Option<toml::Value>,
    homebrew_secret: Option<toml::Value>,
    homebrew_tap: Option<toml::Value>,
    scoop_secret: Option<toml::Value>,
    scoop_tap: Option<toml::Value>,
}

impl Default for Publish {
    fn default() -> Publish {
        Publish {
            unit: "release-publish".to_owned(),
            start: "systemctl".to_owned(),
            read_secret: None,
            package_secret: None,
            crates_secret: None,
            npm_secret: None,
            pypi_secret: None,
            jsr_secret: None,
            aur_secret: None,
            typst_secret: None,
            deb_secret: None,
            homebrew_secret: None,
            homebrew_tap: None,
            scoop_secret: None,
            scoop_tap: None,
        }
    }
}

impl Publish {
    pub(crate) fn validate(&self) -> Result<()> {
        refuse_credential_keys(
            "publish",
            &[
                ("read_secret", &self.read_secret),
                ("package_secret", &self.package_secret),
                ("crates_secret", &self.crates_secret),
                ("npm_secret", &self.npm_secret),
                ("pypi_secret", &self.pypi_secret),
                ("jsr_secret", &self.jsr_secret),
                ("aur_secret", &self.aur_secret),
                ("typst_secret", &self.typst_secret),
                ("deb_secret", &self.deb_secret),
                ("homebrew_secret", &self.homebrew_secret),
                ("scoop_secret", &self.scoop_secret),
                // The tap repositories are the unit's to name too: the credential that writes them is.
                ("homebrew_tap", &self.homebrew_tap),
                ("scoop_tap", &self.scoop_tap),
            ],
        )?;
        unit_name("[publish] unit", &self.unit)?;
        start_command("[publish] start", &self.start)
    }
}

/// A word for a shell script, always quoted.
pub(crate) fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The step that finds our tools by digest, from the tools-step body `body` (a declared previous body during a transition check).
pub(crate) fn tools_step_with(names: &[&str], class: &str, body: &str) -> Step {
    Step::run(
        "Fetch our tools",
        Role::Fetch,
        tools::script_with(names, class, body),
    )
    .env("CCID_FORGE_TOKEN", "${{ github.token }}")
}

/// The Actions secrets of `workflow` whose names look like a registry, provider or signing credential, one message each.
pub fn publishing_secrets(workflow: &str) -> Vec<String> {
    audit::publishing_secrets(workflow)
}

/// A workflow that maps a registry, provider or signing credential as an Actions secret is refused (`audit::publishing_secrets`).
pub(crate) fn refuse_publishing_secrets(path: &Path, text: &str) -> Result<()> {
    let found = audit::publishing_secrets(text);
    if found.is_empty() {
        Ok(())
    } else {
        Err(failure(format!("{}: {}", path.display(), found.join("; "))))
    }
}

/// Whether `rendered` (what this ccid renders for a path) is a pipeline workflow: it carries the role of every step, and the file in the
/// repository is then audited against the secret-isolation rule.
pub(crate) fn is_pipeline_workflow(rendered: &str) -> bool {
    rendered.contains("\n      # ccid-role: ")
}

/// The files the pipeline renders with the tools-step body `tools_body` (a declared previous body during a transition check); nothing for a repository without `[deliver]` and `[publish]`.
pub(crate) fn outputs_with_tools_body(
    repo: &Path,
    parsed: &crate::Manifest,
    marker: &str,
    tools_body: &str,
) -> Result<BTreeMap<PathBuf, String>> {
    let mut outputs = BTreeMap::new();
    let programs = decl::release(repo)?;
    let targets = decl::delivery(repo)?;
    match (&parsed.deliver, targets) {
        (None, None) => {}
        (None, Some(_)) => {
            return Err(failure(format!(
                "{} exists but the manifest declares no [deliver] table: the delivery job is rendered from both",
                decl::DELIVERY_FILE
            )))
        }
        (Some(_), None) => {
            return Err(failure(format!(
                "[deliver] needs {}: the targets are declared there",
                decl::DELIVERY_FILE
            )))
        }
        (Some(config), Some(targets)) => {
            let programs = programs.as_deref().ok_or_else(|| {
                failure(format!(
                    "[deliver] needs {}: every target names a worker program declared there",
                    decl::RELEASE_FILE
                ))
            })?;
            outputs.insert(
                PathBuf::from(deliver::WORKFLOW),
                deliver::render_with_tools_body(marker, config, &targets, programs, tools_body)?,
            );
        }
    }
    let released = programs.iter().flatten().any(decl::Program::is_released);
    match (&parsed.publish, programs.as_deref()) {
        (None, _) if !released => {}
        (None, _) => {
            return Err(failure(format!(
                "{} declares a binary, crate, npm, pypi or library program but the manifest has no [publish] table: the release workflow is rendered from both",
                decl::RELEASE_FILE
            )))
        }
        (Some(_), None) => {
            return Err(failure(format!(
                "[publish] needs {}: the programs are declared there",
                decl::RELEASE_FILE
            )))
        }
        (Some(config), Some(programs)) => {
            if parsed.release.is_some() {
                return Err(failure(
                    "[publish] and [release] both render the release workflow: move the repository's releases to .ci/release.toml and remove [release]",
                ));
            }
            outputs.extend(release::render_with_tools_body(
                marker,
                config,
                programs,
                tools_body,
            )?);
        }
    }
    // What this renderer writes obeys the rule it enforces on the committed file; a violation here is a defect of ccid.
    for (path, text) in &outputs {
        audit::check(text).map_err(|problems| {
            failure(format!(
                "ccid would render {} against the secret-isolation rule: {}",
                path.display(),
                problems.join("; ")
            ))
        })?;
    }
    Ok(outputs)
}
