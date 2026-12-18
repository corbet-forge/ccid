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

/// `[deliver]`: how the delivery job of `.ci/delivery.toml` is rendered. The targets are the file's; what the
/// repository's declarations cannot say lives here.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Deliver {
    /// The Actions secret that holds the provider's deploy token. It reaches the delivery step and no other.
    pub secret: String,
    /// The product family's private declarations repository, as an `ssh://` URL: where the permit is read.
    pub permit_repo: String,
    /// The Actions secrets that hold read-only ssh deploy keys (the model of a job's `fetch_keys`): the permit is
    /// read with them. Required, and the manifest's top-level `known_hosts` must list the host.
    pub fetch_keys: Vec<String>,
    /// Seconds the new version has to answer before it is rolled back (default 120).
    #[serde(default = "default_deadline")]
    pub deadline_secs: u64,
    /// The Actions secret of a token that can write generic packages. The job token cannot (the forge answers 401), and the
    /// release files and the delivery journal are generic packages; with it set, the steps that write packages and the delivery
    /// step use it instead of the job token. Absent: the job token.
    #[serde(default)]
    pub package_secret: Option<String>,
}

fn default_deadline() -> u64 {
    120
}

/// `[publish]`: the secrets of the release workflow of `.ci/release.toml`. The table itself switches the workflow on.
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Publish {
    /// The Actions secret of a read-only forge token: the draft is read with it in the steps that fetch the draft.
    pub read_secret: Option<String>,
    /// The Actions secret of a token that can write generic packages (the job token cannot): the publish jobs write their
    /// journal with it. Absent: the job token.
    pub package_secret: Option<String>,
    /// The Actions secret of the crates.io token (required when a program is a crate).
    pub crates_secret: Option<String>,
    /// The Actions secret of the npm token (required when a program is an npm package).
    pub npm_secret: Option<String>,
    /// The Actions secret of the PyPI token (required when a program goes to PyPI).
    pub pypi_secret: Option<String>,
    /// The Actions secret of the JSR token (required when a program lists the channel `jsr`).
    pub jsr_secret: Option<String>,
    /// The Actions secret of the AUR ssh key (required when a program lists the channel `aur`).
    pub aur_secret: Option<String>,
    /// The Actions secret of the GitHub credential used only to open the Typst Universe pull request (channel `typst`).
    pub typst_secret: Option<String>,
    /// The Actions secret of the Debian package registry token (channel `deb`).
    pub deb_secret: Option<String>,
    /// The Actions secret of the token that writes the Homebrew tap (channel `homebrew`, declared by `[program.homebrew]`).
    pub homebrew_secret: Option<String>,
    /// The tap repository of the channel `homebrew`, `owner/name`, on the same forge.
    pub homebrew_tap: Option<String>,
    /// The bucket repository of the channel `scoop`, `owner/name`, on the same forge.
    pub scoop_tap: Option<String>,
    /// The Actions secret of the token that writes the Scoop bucket (channel `scoop`, declared by `[program.scoop]`).
    pub scoop_secret: Option<String>,
}

/// An Actions secret name: plain uppercase token, none of the prefixes the forge or ccid own.
pub(crate) fn secret_name(what: &str, name: &str) -> Result<()> {
    crate::jobs::validate_fetch_key_name(name).map_err(|error| failure(format!("{what}: {error}")))
}

/// The expression of the token that writes packages: the declared secret, else the job token.
pub(crate) fn package_token(secret: &Option<String>) -> String {
    match secret {
        Some(name) => format!("${{{{ secrets.{name} }}}}"),
        None => "${{ github.token }}".to_owned(),
    }
}

/// `ssh://host[:port]/owner/name.git` made of plain characters only (it ends up in a shell word).
pub(crate) fn ssh_url(what: &str, url: &str) -> Result<()> {
    let rest = url.strip_prefix("ssh://").unwrap_or("");
    let plain = !rest.is_empty()
        && rest.contains('/')
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@:._-/[]".contains(&b))
        && !rest.contains("..");
    if plain {
        Ok(())
    } else {
        Err(failure(format!(
            "{what} must be an ssh:// URL of plain characters, got {url:?}"
        )))
    }
}

/// A word for a shell script, always quoted.
pub(crate) fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The step that finds our tools by digest (see `tools`).
pub(crate) fn tools_step(names: &[&str], class: &str) -> Step {
    Step::run("Fetch our tools", Role::Fetch, tools::script(names, class))
        .env("CCID_FORGE_TOKEN", "${{ github.token }}")
}

/// Whether `rendered` (what this ccid renders for a path) is a pipeline workflow: it carries the role of every step, and the file in the
/// repository is then audited against the secret-isolation rule.
pub(crate) fn is_pipeline_workflow(rendered: &str) -> bool {
    rendered.contains("\n      # ccid-role: ")
}

/// The files the pipeline renders: nothing for a repository without `[deliver]` and `[publish]`.
pub(crate) fn outputs(
    repo: &Path,
    parsed: &crate::Manifest,
    marker: &str,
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
                deliver::render(marker, config, &parsed.known_hosts, &targets, programs)?,
            );
        }
    }
    let released = programs.iter().flatten().any(decl::Program::is_released);
    match (&parsed.publish, programs.as_deref()) {
        (None, _) if !released => {}
        (None, _) => {
            return Err(failure(format!(
                "{} declares a binary, crate or npm program but the manifest has no [publish] table: the release workflow is rendered from both",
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
            outputs.extend(release::render(marker, config, programs)?);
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
