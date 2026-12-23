//! What the pipeline workflows read from the repository's two tool declarations.
//!
//! `.ci/release.toml` belongs to the release tool and `.ci/delivery.toml` to the delivery tool; each tool validates its own
//! file in full (and `check`s it in the repository's ordinary CI). ccid reads only what shapes a workflow: which programs
//! exist and of which kind, which platform legs and whether a seal a binary has, which targets are delivered. Unknown keys are the tools' business
//! and are not refused here; a key ccid reads is validated here, because it ends up in a job name, an artifact name or a command.
//! An artifacts upstream entry is one such key: its `pin` file is read and each `{key}` of the name resolved from it here,
//! so a pin bump that breaks the name fails the render, not the release.

use crate::{failure, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path},
};

pub(crate) const RELEASE_FILE: &str = ".ci/release.toml";
pub(crate) const DELIVERY_FILE: &str = ".ci/delivery.toml";

/// The OS labels a platform leg can run on, in the order the legs run.
pub(crate) const LEG_OSES: [&str; 2] = ["windows", "macos"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A program released through the draft, platform legs, seal and promotion.
    Binary,
    /// A library packed for crates.io.
    Crate,
    /// A library packed for npm.
    Npm,
    /// A library packed for PyPI (sdist and wheels).
    Pypi,
    /// A library released once for every registry it names (crates, npm, pypi, jsr, aur, typst).
    Library,
    /// A Worker bundle published to the generic package registry and delivered by the delivery tool.
    Worker,
    /// Every other kind: not rendered and not removed.
    Other,
}

/// A destination a release feeds from the same built files (the forge release itself is every program's and is not listed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Channel {
    Crates,
    Npm,
    Pypi,
    /// JSR, through its HTTP API with the credential read from a file (the command line of `deno publish` cannot carry it).
    Jsr,
    /// The Arch User Repository: the recipe is checked and pushed over ssh with the key as a file.
    Aur,
    /// Typst Universe: a paced pull request to the packages repository, with a GitHub credential used only there.
    Typst,
    /// Debian packages, to the package registry the owner names.
    Deb,
    /// The Homebrew tap: the formula is generated from the release's versions and checksums and written to the tap.
    Homebrew,
    /// The Scoop bucket: the manifest is generated the same way.
    Scoop,
}

impl Channel {
    /// The names a `channels = [...]` entry may use, in the order the jobs are rendered.
    pub(crate) const ALL: [Channel; 9] = [
        Channel::Crates,
        Channel::Npm,
        Channel::Pypi,
        Channel::Jsr,
        Channel::Aur,
        Channel::Typst,
        Channel::Deb,
        Channel::Homebrew,
        Channel::Scoop,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Channel::Crates => "crates",
            Channel::Npm => "npm",
            Channel::Pypi => "pypi",
            Channel::Jsr => "jsr",
            Channel::Aur => "aur",
            Channel::Typst => "typst",
            Channel::Deb => "deb",
            Channel::Homebrew => "homebrew",
            Channel::Scoop => "scoop",
        }
    }

    fn parse(name: &str) -> Option<Channel> {
        Channel::ALL
            .into_iter()
            .find(|channel| channel.name() == name)
    }

    /// A channel of libraries: a program that is a binary does not go to it.
    fn libraries_only(self) -> bool {
        matches!(self, Channel::Jsr | Channel::Typst)
    }

    /// A channel of tools: only a binary goes to it (a Debian package carries the program).
    fn binaries_only(self) -> bool {
        matches!(self, Channel::Deb | Channel::Homebrew | Channel::Scoop)
    }

    /// The kind whose package this channel carries, for a channel that is a registry of one kind of library.
    fn own_kind(self) -> Option<Kind> {
        match self {
            Channel::Crates => Some(Kind::Crate),
            Channel::Npm => Some(Kind::Npm),
            Channel::Pypi => Some(Kind::Pypi),
            Channel::Jsr
            | Channel::Aur
            | Channel::Typst
            | Channel::Deb
            | Channel::Homebrew
            | Channel::Scoop => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Program {
    pub name: String,
    pub kind: Kind,
    /// The platform legs the program declares (`windows`, `macos`), in run order.
    pub legs: Vec<&'static str>,
    /// The program declares a seal command that derives its manifests from the complete draft.
    pub seal: bool,
    /// A build, leg or seal command starts `ccid` (a release converted from `[release]`, F14): the jobs that run them fetch
    /// ccid by digest and put it on `PATH`, since cidr passes no `CCID_BIN` to a command.
    pub calls_ccid: bool,
    /// The destinations besides the forge release, in the order of [`Channel::ALL`]: the registry of the program's own kind and every
    /// `channels = [...]` entry.
    pub channels: Vec<Channel>,
}

impl Program {
    /// A program the release workflow is rendered for (the others are not touched).
    pub(crate) fn is_released(&self) -> bool {
        matches!(
            self.kind,
            Kind::Binary | Kind::Crate | Kind::Npm | Kind::Pypi | Kind::Library
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub name: String,
    pub program: String,
}

#[derive(Deserialize)]
struct RawRelease {
    #[serde(default)]
    program: Vec<RawProgram>,
}

#[derive(Deserialize)]
struct RawProgram {
    name: String,
    kind: String,
    #[serde(default)]
    legs: BTreeMap<String, toml::Value>,
    #[serde(default)]
    seal: Option<toml::Value>,
    /// The build command (argv); read only to see whether it starts `ccid`.
    #[serde(default)]
    build: Option<toml::Value>,
    /// The destinations besides the forge release (`channels = ["jsr"]`).
    #[serde(default)]
    channels: Vec<String>,
    /// The package files of the package channels; read only for the `registry` each names (the rest is the release tool's).
    #[serde(default)]
    packages: Vec<toml::Value>,
    /// A tap is declared by its table (`[program.homebrew]`, `[program.scoop]`: what a formula or manifest needs besides the release).
    #[serde(default)]
    homebrew: Option<toml::Value>,
    #[serde(default)]
    scoop: Option<toml::Value>,
    /// Platform to the file a user installs (`artifacts = { macos-arm64 = "..." }`); its keys are platforms too.
    #[serde(default)]
    artifacts: BTreeMap<String, toml::Value>,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default)]
    supported: Vec<String>,
}

#[derive(Deserialize)]
struct RawDelivery {
    #[serde(default)]
    target: Vec<RawTarget>,
}

#[derive(Deserialize)]
struct RawTarget {
    name: String,
    driver: String,
    program: String,
}

/// A name that ends up in a job id, an artifact name, a file name or a shell word.
pub(crate) fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.ends_with('-')
}

fn read(repo: &Path, relative: &str) -> Result<Option<String>> {
    let path = repo.join(relative);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(failure(format!("{relative} must be a regular file"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failure(format!("cannot read {relative}: {error}"))),
    }
    fs::read_to_string(&path)
        .map(Some)
        .map_err(|error| failure(format!("cannot read {relative}: {error}")))
}

/// The programs of `.ci/release.toml`; `None` when the file does not exist.
pub(crate) fn release(repo: &Path) -> Result<Option<Vec<Program>>> {
    let Some(text) = read(repo, RELEASE_FILE)? else {
        return Ok(None);
    };
    let raw: RawRelease = toml::from_str(&text)
        .map_err(|error| failure(format!("{RELEASE_FILE} does not parse: {error}")))?;
    let mut programs: Vec<Program> = Vec::new();
    for program in raw.program {
        if !plain_name(&program.name) {
            return Err(failure(format!(
                "{RELEASE_FILE}: program name {:?} must be lowercase letters, digits and hyphens, starting with a letter",
                program.name
            )));
        }
        if programs.iter().any(|known| known.name == program.name) {
            return Err(failure(format!(
                "{RELEASE_FILE}: program {} is declared twice",
                program.name
            )));
        }
        let kind = match program.kind.as_str() {
            "binary" => Kind::Binary,
            "crate" => Kind::Crate,
            "npm" => Kind::Npm,
            "pypi" => Kind::Pypi,
            "library" => Kind::Library,
            "worker" => Kind::Worker,
            _ => Kind::Other,
        };
        for key in program.legs.keys() {
            if !LEG_OSES.contains(&key.as_str()) {
                return Err(failure(format!(
                    "{RELEASE_FILE}: program {} declares a leg for {key:?}; the legs are {}",
                    program.name,
                    LEG_OSES.join(" and ")
                )));
            }
        }
        let legs: Vec<&'static str> = LEG_OSES
            .into_iter()
            .filter(|os| program.legs.contains_key(*os))
            .collect();
        if !legs.is_empty() && kind != Kind::Binary {
            return Err(failure(format!(
                "{RELEASE_FILE}: program {} is not a binary and has no platform legs",
                program.name
            )));
        }
        // Platforms are the tool's to validate; one is refused here because of where it would run: the `macos` label is an
        // Apple-silicon machine, and an Intel build is never made on it (a standing rule; no Intel runner exists).
        if let Some(intel) = program
            .platforms
            .iter()
            .chain(&program.supported)
            .chain(program.artifacts.keys())
            .find(|id| id.starts_with("macos-x"))
        {
            return Err(failure(format!(
                "{RELEASE_FILE}: program {} lists {intel}: the macos runner is Apple silicon and an Intel build is never made on it",
                program.name
            )));
        }
        upstream_pins(repo, &program.name, &program.artifacts)?;
        let mut channels: Vec<Channel> = Vec::new();
        for name in &program.channels {
            if name == "forge" {
                continue;
            }
            let channel = Channel::parse(name).ok_or_else(|| {
                failure(format!(
                    "{RELEASE_FILE}: program {} names the channel {name:?}; the channels are forge, {}",
                    program.name,
                    Channel::ALL.map(Channel::name).join(", ")
                ))
            })?;
            channels.push(channel);
        }
        for (declared, channel) in [
            (program.homebrew.is_some(), Channel::Homebrew),
            (program.scoop.is_some(), Channel::Scoop),
        ] {
            if declared {
                channels.push(channel);
            }
        }
        // The registry of the program's own kind is a channel of it.
        if let Some(own) = Channel::ALL
            .into_iter()
            .find(|c| c.own_kind() == Some(kind))
        {
            channels.push(own);
        }
        for channel in &channels {
            if channel.libraries_only() && kind == Kind::Binary {
                return Err(failure(format!(
                    "{RELEASE_FILE}: program {} is a binary and cannot go to {}, a channel of libraries",
                    program.name,
                    channel.name()
                )));
            }
            if channel.binaries_only() && kind != Kind::Binary {
                return Err(failure(format!(
                    "{RELEASE_FILE}: program {} is not a binary and cannot go to {}, a channel of tools",
                    program.name,
                    channel.name()
                )));
            }
            if let Some(own) = channel.own_kind() {
                // A library carries every registry's packages in one program, and a binary goes to a registry it
                // declares a package for, as the release tool takes it; the single-kind kinds carry only their own.
                if kind == Kind::Binary {
                    let packaged = program.packages.iter().any(|package| {
                        package.get("registry").and_then(toml::Value::as_str)
                            == Some(channel.name())
                    });
                    if !packaged {
                        // The release tool's own words for it (`cidr release spool`).
                        return Err(failure(format!(
                            "{RELEASE_FILE}: program {} asks for the {name} channel and declares no package for it (packages = [{{ registry = \"{name}\", name = ..., file = ... }}])",
                            program.name,
                            name = channel.name()
                        )));
                    }
                } else if own != kind && kind != Kind::Library {
                    return Err(failure(format!(
                        "{RELEASE_FILE}: program {} is not a {} package and cannot go to {}",
                        program.name,
                        channel.name(),
                        channel.name()
                    )));
                }
            }
        }
        channels.sort();
        channels.dedup();
        let calls_ccid = program
            .build
            .iter()
            .chain(program.seal.iter())
            .chain(program.legs.values())
            .any(starts_ccid);
        programs.push(Program {
            name: program.name,
            kind,
            legs,
            seal: program.seal.is_some(),
            calls_ccid,
            channels,
        });
    }
    Ok(Some(programs))
}

/// The templates of an artifacts upstream entry (`{ upstream = "<name>", pin = "<file>" }`).
///
/// `pin` is optional, as is any placeholder in `upstream`: without a pin the name is taken as it stands, and a `{` in it is refused (it holds no placeholder, as cidr refuses it). With a pin, each `{key}` is replaced by that key's value from the pin file. The parse and the resolution are cidl's `pinfile` (see that crate for the rules); a pin that is absolute, holds `..` or is missing, refuses the render naming the file.
fn upstream_pins(
    repo: &Path,
    program: &str,
    artifacts: &BTreeMap<String, toml::Value>,
) -> Result<()> {
    for (platform, artifact) in artifacts {
        let mut entries: Vec<&toml::Value> = Vec::new();
        if let Some(list) = artifact.as_array() {
            entries.extend(list);
        } else {
            entries.push(artifact);
        }
        for entry in entries {
            let Some(table) = entry.as_table() else {
                continue;
            };
            let Some(raw) = table.get("upstream") else {
                continue;
            };
            let Some(name) = raw.as_str() else {
                return Err(failure(format!(
                    "{RELEASE_FILE}: program {program} platform {platform}: upstream must be a name (a string); placeholders come from its pin file"
                )));
            };
            let pin = match table.get("pin") {
                None => None,
                Some(raw) => Some(raw.as_str().ok_or_else(|| {
                    failure(format!(
                        "{RELEASE_FILE}: program {program} platform {platform}: pin must name a pin file (a string)"
                    ))
                })?),
            };
            let Some(pin) = pin else {
                if name.contains('{') {
                    return Err(failure(format!(
                        "{RELEASE_FILE}: program {program} platform {platform}: upstream {name:?} holds a placeholder but no pin file names its values; add pin = \"<file>\" (each {{key}} is replaced from the pin file)"
                    )));
                }
                continue;
            };
            // The pin stays inside the repository: relative, never above it.
            let pin_path = Path::new(pin);
            if pin_path.is_absolute()
                || pin_path
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(failure(format!(
                    "{RELEASE_FILE}: program {program} platform {platform}: pin {pin:?} must be a relative path inside the repository (no absolute path, no ..)"
                )));
            }
            let Some(text) = read(repo, pin)? else {
                return Err(failure(format!(
                    "{RELEASE_FILE}: program {program} platform {platform}: pin {pin:?} is missing (the upstream name {name:?} is resolved from it)"
                )));
            };
            let pin_values =
                pinfile::parse(pin, &text).map_err(|error| failure(error.to_string()))?;
            pin_values
                .resolve(name)
                .map_err(|error| failure(error.to_string()))?;
        }
    }
    Ok(())
}

/// Whether a command (argv) starts `ccid`: its first word is `ccid` or a path ending in `/ccid`.
fn starts_ccid(command: &toml::Value) -> bool {
    command
        .as_array()
        .and_then(|argv| argv.first())
        .and_then(toml::Value::as_str)
        .is_some_and(|program| program == "ccid" || program.ends_with("/ccid"))
}

/// The targets of `.ci/delivery.toml`; `None` when the file does not exist.
pub(crate) fn delivery(repo: &Path) -> Result<Option<Vec<Target>>> {
    let Some(text) = read(repo, DELIVERY_FILE)? else {
        return Ok(None);
    };
    let raw: RawDelivery = toml::from_str(&text)
        .map_err(|error| failure(format!("{DELIVERY_FILE} does not parse: {error}")))?;
    let mut targets: Vec<Target> = Vec::new();
    for target in raw.target {
        if !plain_name(&target.name) || !plain_name(&target.program) {
            return Err(failure(format!(
                "{DELIVERY_FILE}: target {:?} and its program {:?} must be lowercase letters, digits and hyphens, starting with a letter",
                target.name, target.program
            )));
        }
        if target.driver != "cloudflare-worker" {
            return Err(failure(format!(
                "{DELIVERY_FILE}: target {} names the driver {:?}; the delivery job renders the cloudflare-worker driver only",
                target.name, target.driver
            )));
        }
        if targets.iter().any(|known| known.name == target.name) {
            return Err(failure(format!(
                "{DELIVERY_FILE}: target {} is declared twice",
                target.name
            )));
        }
        targets.push(Target {
            name: target.name,
            program: target.program,
        });
    }
    Ok(Some(targets))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        dir
    }

    #[test]
    fn absent_files_are_none_and_programs_are_read_with_their_legs() {
        let empty = repo_with(&[]);
        assert!(release(empty.path()).unwrap().is_none());
        assert!(delivery(empty.path()).unwrap().is_none());
        let repo = repo_with(&[(
            RELEASE_FILE,
            "schema = 1\n[[program]]\nname = \"tool\"\nkind = \"binary\"\nfuture = 1\nseal = [\"sh\", \"s.sh\"]\nlegs = { macos = [\"sh\", \"m.sh\"], windows = [\"sh\", \"w.sh\"] }\n[[program]]\nname = \"site\"\nkind = \"worker\"\n[[program]]\nname = \"wheel\"\nkind = \"tap\"\n",
        )]);
        let programs = release(repo.path()).unwrap().unwrap();
        assert_eq!(programs.len(), 3);
        assert_eq!(programs[0].kind, Kind::Binary);
        assert_eq!(
            programs[0].legs,
            ["windows", "macos"],
            "run order, not file order"
        );
        assert!(programs[0].seal && !programs[1].seal);
        assert_eq!(programs[1].kind, Kind::Worker);
        assert_eq!(programs[2].kind, Kind::Other);
    }

    #[test]
    fn a_name_that_cannot_be_a_job_or_artifact_name_is_refused() {
        for bad in ["Tool", "a b", "a/b", "-a", "a-", "1a", ""] {
            let repo = repo_with(&[(
                RELEASE_FILE,
                &format!("[[program]]\nname = \"{bad}\"\nkind = \"binary\"\n"),
            )]);
            assert!(release(repo.path()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn channels_follow_the_kind_and_a_package_does_not_cross_registries() {
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"lib\"\nkind = \"crate\"\nchannels = [\"forge\", \"crates\"]\n\
             [[program]]\nname = \"wheel\"\nkind = \"pypi\"\n\
             [[program]]\nname = \"tool\"\nkind = \"binary\"\n",
        )]);
        let programs = release(repo.path()).unwrap().unwrap();
        assert_eq!(
            programs[0].channels,
            [Channel::Crates],
            "listed and implied: once"
        );
        assert_eq!(programs[1].channels, [Channel::Pypi]);
        assert!(
            programs[2].channels.is_empty(),
            "the forge release is every program's"
        );
        // A crate does not go to PyPI, and an unknown channel is named with the known ones.
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"lib\"\nkind = \"crate\"\nchannels = [\"pypi\"]\n",
        )]);
        assert!(release(repo.path())
            .unwrap_err()
            .to_string()
            .contains("cannot go to pypi"));
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"lib\"\nkind = \"crate\"\nchannels = [\"gopher\"]\n",
        )]);
        let error = release(repo.path()).unwrap_err().to_string();
        assert!(
            error.contains("gopher")
                && error.contains("crates, npm, pypi, jsr, aur, typst, deb, homebrew, scoop"),
            "{error}"
        );
    }

    #[test]
    fn a_binary_goes_to_a_registry_it_declares_a_package_for() {
        let one = |channel: &str, packages: &str| {
            let repo = repo_with(&[(
                RELEASE_FILE,
                &format!(
                    "[[program]]\nname = \"tool\"\nkind = \"binary\"\nchannels = [\"{channel}\"]\n{packages}"
                ),
            )]);
            release(repo.path())
        };
        let package = |registry: &str| {
            format!("packages = [{{ registry = \"{registry}\", name = \"tool\", file = \"tool-{{version}}.pkg\" }}]\n")
        };
        for (name, channel) in [
            ("crates", Channel::Crates),
            ("npm", Channel::Npm),
            ("pypi", Channel::Pypi),
        ] {
            let programs = one(name, &package(name)).unwrap().unwrap();
            assert_eq!(programs[0].channels, [channel]);
            // No package, or only another registry's.
            for packages in [String::new(), package("aur")] {
                let error = one(name, &packages).unwrap_err().to_string();
                assert!(
                    error.contains(&format!(
                        "program tool asks for the {name} channel and declares no package for it (packages = [{{ registry = \"{name}\", name = ..., file = ... }}])"
                    )),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn libraries_and_tools_keep_to_their_own_channels() {
        let one = |kind: &str, channel: &str| {
            let repo = repo_with(&[(
                RELEASE_FILE,
                &format!(
                    "[[program]]\nname = \"p\"\nkind = \"{kind}\"\nchannels = [\"{channel}\"]\n"
                ),
            )]);
            release(repo.path())
        };
        assert!(
            one("binary", "deb").is_ok()
                && one("binary", "aur").is_ok()
                && one("binary", "homebrew").is_ok()
        );
        assert!(
            one("crate", "aur").is_ok()
                && one("npm", "typst").is_ok()
                && one("crate", "jsr").is_ok()
        );
        assert!(one("crate", "deb")
            .unwrap_err()
            .to_string()
            .contains("a channel of tools"));
        assert!(one("binary", "jsr")
            .unwrap_err()
            .to_string()
            .contains("a channel of libraries"));
        assert!(one("binary", "typst")
            .unwrap_err()
            .to_string()
            .contains("a channel of libraries"));
    }

    #[test]
    fn an_intel_macos_platform_is_refused_whatever_the_key() {
        for line in [
            "platforms = [\"linux-x86_64\", \"macos-x86_64\"]",
            "supported = [\"macos-x64\"]",
            "artifacts = { linux-x86_64 = \"t-linux\", macos-x86_64 = \"t-intel\" }",
        ] {
            let repo = repo_with(&[(
                RELEASE_FILE,
                &format!("[[program]]\nname = \"t\"\nkind = \"binary\"\n{line}\n"),
            )]);
            let error = release(repo.path()).unwrap_err().to_string();
            assert!(error.contains("Apple silicon"), "{line}: {error}");
        }
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"t\"\nkind = \"binary\"\nplatforms = [\"linux-x86_64\", \"macos-arm64\", \"windows-x86_64\"]\n",
        )]);
        assert!(release(repo.path()).is_ok());
    }

    #[test]
    fn legs_belong_to_binaries_and_to_a_known_os() {
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"a\"\nkind = \"crate\"\nlegs = { macos = [\"x\"] }\n",
        )]);
        assert!(release(repo.path())
            .unwrap_err()
            .to_string()
            .contains("no platform legs"));
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"a\"\nkind = \"binary\"\nlegs = { freebsd = [\"x\"] }\n",
        )]);
        assert!(release(repo.path()).is_err());
    }

    #[test]
    fn delivery_targets_need_the_one_driver_and_unique_names() {
        let repo = repo_with(&[(
            DELIVERY_FILE,
            "schema = 1\n[[target]]\nname = \"site\"\ndriver = \"cloudflare-worker\"\nprogram = \"site\"\n[[target.check]]\nurl = \"https://x.example/\"\nexpect = 200\n",
        )]);
        let targets = delivery(repo.path()).unwrap().unwrap();
        assert_eq!(
            (targets[0].name.as_str(), targets[0].program.as_str()),
            ("site", "site")
        );
        let repo = repo_with(&[(
            DELIVERY_FILE,
            "[[target]]\nname = \"site\"\ndriver = \"other\"\nprogram = \"site\"\n",
        )]);
        assert!(delivery(repo.path()).is_err());
        let repo = repo_with(&[(
            DELIVERY_FILE,
            "[[target]]\nname = \"s\"\ndriver = \"cloudflare-worker\"\nprogram = \"s\"\n[[target]]\nname = \"s\"\ndriver = \"cloudflare-worker\"\nprogram = \"s\"\n",
        )]);
        assert!(delivery(repo.path())
            .unwrap_err()
            .to_string()
            .contains("twice"));
    }

    #[test]
    fn an_upstream_pin_resolves_and_a_broken_one_is_refused_naming_file_and_key() {
        // The declared form: the name is resolved from the pin file (quoted and unquoted values, a comment line).
        let repo = repo_with(&[
            (
                RELEASE_FILE,
                "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
                 artifacts = { linux-x86_64 = [\"cswd-v{version}\", { upstream = \"seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz\", pin = \"patches/seaweedfs.pin\" }] }\n",
            ),
            (
                "patches/seaweedfs.pin",
                "# seaweedfs build pin\nversion=4.51\npatch_level=\"cw2\"\n",
            ),
        ]);
        assert!(release(repo.path()).is_ok());
        // A placeholder without a pin is today's rule: refused.
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
             artifacts = { linux-x86_64 = [{ upstream = \"seaweedfs-cw-{version}-linux-amd64.tar.gz\" }] }\n",
        )]);
        let error = release(repo.path()).unwrap_err().to_string();
        assert!(
            error.contains("no pin") && error.contains("{version}"),
            "{error}"
        );
        // A pin the file lacks: refused, naming the pin file and the key.
        let repo = repo_with(&[
            (
                RELEASE_FILE,
                "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
                 artifacts = { linux-x86_64 = [{ upstream = \"seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz\", pin = \"patches/seaweedfs.pin\" }] }\n",
            ),
            ("patches/seaweedfs.pin", "version=4.51\n"),
        ]);
        let error = release(repo.path()).unwrap_err().to_string();
        assert!(
            error.contains("patches/seaweedfs.pin") && error.contains("patch_level"),
            "{error}"
        );
        // A pin that is absolute, holds .. or is missing: refused, naming it.
        for pin in [
            "/etc/seaweedfs.pin",
            "../seaweedfs.pin",
            "patches/../seaweedfs.pin",
        ] {
            let repo = repo_with(&[(
                RELEASE_FILE,
                &format!(
                    "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
                     artifacts = {{ linux-x86_64 = [{{ upstream = \"x-{{version}}.tgz\", pin = \"{pin}\" }}] }}\n"
                ),
            )]);
            let error = release(repo.path()).unwrap_err().to_string();
            assert!(error.contains(pin), "{pin}: {error}");
        }
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
             artifacts = { linux-x86_64 = [{ upstream = \"x-{version}.tgz\", pin = \"patches/nope.pin\" }] }\n",
        )]);
        let error = release(repo.path()).unwrap_err().to_string();
        assert!(
            error.contains("patches/nope.pin") && error.contains("missing"),
            "{error}"
        );
        // A pin with no placeholder to fill is refused: it does nothing.
        let repo = repo_with(&[
            (
                RELEASE_FILE,
                "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
                 artifacts = { linux-x86_64 = [{ upstream = \"x-4.51.tgz\", pin = \"patches/seaweedfs.pin\" }] }\n",
            ),
            ("patches/seaweedfs.pin", "version=4.51\n"),
        ]);
        assert!(release(repo.path()).is_err());
        // Without a pin and without a placeholder, an upstream entry is unchanged.
        let repo = repo_with(&[(
            RELEASE_FILE,
            "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
             artifacts = { linux-x86_64 = [{ upstream = \"x-4.51.tgz\" }] }\n",
        )]);
        assert!(release(repo.path()).is_ok());
    }

    #[test]
    fn every_pinfile_bad_example_is_refused_through_render_with_the_parsers_message() {
        for (case, text, upstream) in pinfile::BAD_EXAMPLES {
            let parser_message = pinfile::parse("patches/seaweedfs.pin", text)
                .and_then(|pin| pin.resolve(upstream).map(|_| ()))
                .unwrap_err()
                .to_string();
            let repo = repo_with(&[
                (
                    RELEASE_FILE,
                    &format!(
                        "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
                         artifacts = {{ linux-x86_64 = [{{ upstream = {:?}, pin = \"patches/seaweedfs.pin\" }}] }}\n",
                        upstream
                    ),
                ),
                ("patches/seaweedfs.pin", text),
            ]);
            let error = release(repo.path()).unwrap_err().to_string();
            assert!(
                error.contains(&parser_message),
                "{case}: render said {error:?}, the parser said {parser_message:?}"
            );
        }
        let (text, upstream) = pinfile::GOOD_EXAMPLE;
        let repo = repo_with(&[
            (
                RELEASE_FILE,
                &format!(
                    "[[program]]\nname = \"cswd\"\nkind = \"binary\"\n\
                     artifacts = {{ linux-x86_64 = [{{ upstream = {:?}, pin = \"patches/seaweedfs.pin\" }}] }}\n",
                    upstream
                ),
            ),
            ("patches/seaweedfs.pin", text),
        ]);
        assert!(release(repo.path()).is_ok());
    }
}
