//! Release levels: which platforms a release builds (`catalog/release-platforms.toml` of the infrastructure repository).
//!
//! The catalog names tiers (`vip`, `major`, `minor`). A tier lists the release levels it is built for and the platforms
//! it holds. A platform's tier is the HIGHEST tier that lists it; a platform no tier lists belongs to the lowest tier
//! (`minor`). A release of a level builds every platform of the product whose tier is built for that level:
//! a patch builds `vip`, a minor `vip` and `major`, a major every supported platform.
//!
//! Where the catalog comes from: a release job reads the `release_platforms` member of the ccid release channel
//! (`channel.json`, the file the runner names in `CCID_CHANNEL_FILE`, else the shim's last fetched copy). The member is
//! the infrastructure catalog in JSON, generated from `catalog/release-platforms.toml`, never kept by hand.
//! `CCID_RELEASE_PLATFORMS_FILE` names a catalog file (TOML) instead, for a local run.
//!
//! The catalog's platform ids (`linux-x64`, `macos-arm64`, `windows-x64`) are mapped to ccid's own vocabulary
//! (`<os>-<arch>` with `x86_64` spelled out) in [`to_ccid`], the one place that knows both.

use super::version::Class;
use crate::{failure, Result};
use serde::Deserialize;
use std::collections::BTreeMap;

/// The environment variable that names the catalog file on a runner.
pub const FILE_ENV: &str = "CCID_RELEASE_PLATFORMS_FILE";

/// The tiers from the lowest to the highest rank.
const RANK: [&str; 3] = ["minor", "major", "vip"];

/// A catalog platform id in ccid's vocabulary: `linux-x64` is `linux-x86_64`; every other arch is kept.
pub fn to_ccid(id: &str) -> String {
    match id.rsplit_once('-') {
        Some((os, "x64")) => format!("{os}-x86_64"),
        _ => id.to_owned(),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tier {
    releases: Vec<String>,
    #[serde(default)]
    platforms: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u32,
    tier: BTreeMap<String, Tier>,
}

/// The validated catalog.
#[derive(Debug, Clone)]
pub struct Tiers {
    /// Per tier (lowest rank first): the levels it is built for, and its platforms in ccid's vocabulary.
    tiers: Vec<(&'static str, Vec<Class>, Vec<String>)>,
}

fn level(text: &str) -> Result<Class> {
    match text {
        "patch" => Ok(Class::Patch),
        "minor" => Ok(Class::Minor),
        "major" => Ok(Class::Major),
        other => Err(failure(format!(
            "release-platforms: {other:?} is not a release level (patch, minor or major)"
        ))),
    }
}

impl Tiers {
    pub fn parse(text: &str) -> Result<Tiers> {
        let file: File =
            toml::from_str(text).map_err(|error| failure(format!("release-platforms: {error}")))?;
        Tiers::from_file(file)
    }

    /// The `release_platforms` member of a release channel document.
    pub fn from_channel(bytes: &[u8]) -> Result<Tiers> {
        let document: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|error| failure(format!("the release channel is not JSON: {error}")))?;
        let member = document
            .get("release_platforms")
            .cloned()
            .ok_or_else(|| failure("the release channel carries no release_platforms member"))?;
        let file: File = serde_json::from_value(member)
            .map_err(|error| failure(format!("release-platforms: {error}")))?;
        Tiers::from_file(file)
    }

    fn from_file(file: File) -> Result<Tiers> {
        if file.schema != 1 {
            return Err(failure("release-platforms: schema must be 1"));
        }
        if let Some(name) = file.tier.keys().find(|name| !RANK.contains(&name.as_str())) {
            return Err(failure(format!(
                "release-platforms: [tier.{name}] is not a tier (minor, major or vip)"
            )));
        }
        let mut tiers = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for name in RANK.iter().rev() {
            // Highest first, so that a platform listed twice keeps its highest tier.
            let (levels, platforms) = match file.tier.get(*name) {
                Some(tier) => (
                    tier.releases
                        .iter()
                        .map(|l| level(l))
                        .collect::<Result<Vec<_>>>()?,
                    tier.platforms
                        .iter()
                        .map(|p| to_ccid(p))
                        .collect::<Vec<_>>(),
                ),
                None => (Vec::new(), Vec::new()),
            };
            let held: Vec<String> = platforms
                .into_iter()
                .filter(|p| !seen.contains(p))
                .collect();
            seen.extend(held.iter().cloned());
            tiers.push((*name, levels, held));
        }
        tiers.reverse();
        Ok(Tiers { tiers })
    }

    /// The catalog of this run: the file `CCID_RELEASE_PLATFORMS_FILE` names, else the release channel's member.
    pub fn from_env() -> Result<Tiers> {
        let environment: crate::Environment = std::env::vars_os().collect();
        if let Some(path) = std::env::var_os(FILE_ENV).filter(|path| !path.is_empty()) {
            let text = std::fs::read_to_string(&path).map_err(|error| {
                failure(format!(
                    "cannot read the release-platforms catalog {path:?}: {error}"
                ))
            })?;
            return Tiers::parse(&text);
        }
        let channel = std::env::var_os("CCID_CHANNEL_FILE")
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| crate::fleet::shim_channel_copy(&environment));
        let bytes = crate::fleet::read_regular(&channel).map_err(|error| {
            failure(format!(
                "no release-platforms catalog: {FILE_ENV} is unset and the release channel copy {} is unreadable ({error}); a product that declares `supported` needs it",
                channel.display()
            ))
        })?;
        Tiers::from_channel(&bytes)
    }

    /// The platforms of `supported` (ccid vocabulary) that a release of `class` builds, in `supported`'s order.
    pub fn select(&self, class: Class, supported: &[String]) -> Vec<String> {
        let lowest = self.tiers.first();
        supported
            .iter()
            .filter(|platform| {
                let tier = self
                    .tiers
                    .iter()
                    .rev()
                    .find(|(_, _, held)| held.contains(platform))
                    .or(lowest);
                tier.is_some_and(|(_, levels, _)| levels.contains(&class))
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = "schema = 1\n\
        [tier.vip]\nreleases = [\"patch\", \"minor\", \"major\"]\nplatforms = [\"linux-x64\", \"macos-x64\", \"macos-arm64\"]\n\
        [tier.major]\nreleases = [\"minor\", \"major\"]\nplatforms = [\"linux-x64\", \"windows-x64\", \"macos-x64\", \"macos-arm64\"]\n\
        [tier.minor]\nreleases = [\"major\"]\nplatforms = []\n";

    fn all() -> Vec<String> {
        [
            "linux-x64",
            "linux-arm64",
            "macos-x64",
            "macos-arm64",
            "windows-x64",
            "windows-arm64",
        ]
        .iter()
        .map(|p| to_ccid(p))
        .collect()
    }

    #[test]
    fn ids_map_to_the_ccid_vocabulary() {
        assert_eq!(to_ccid("linux-x64"), "linux-x86_64");
        assert_eq!(to_ccid("windows-x64"), "windows-x86_64");
        assert_eq!(to_ccid("macos-arm64"), "macos-arm64");
    }

    #[test]
    fn a_patch_builds_vip_a_minor_adds_major_a_major_builds_everything() {
        let tiers = Tiers::parse(CATALOG).unwrap();
        assert_eq!(
            tiers.select(Class::Patch, &all()),
            vec!["linux-x86_64", "macos-x86_64", "macos-arm64"]
        );
        assert_eq!(
            tiers.select(Class::Minor, &all()),
            vec![
                "linux-x86_64",
                "macos-x86_64",
                "macos-arm64",
                "windows-x86_64"
            ]
        );
        assert_eq!(tiers.select(Class::Major, &all()), all());
    }

    #[test]
    fn a_product_builds_only_what_it_supports() {
        let tiers = Tiers::parse(CATALOG).unwrap();
        let supported = vec!["linux-x86_64".to_owned(), "windows-x86_64".to_owned()];
        assert_eq!(tiers.select(Class::Patch, &supported), vec!["linux-x86_64"]);
    }

    #[test]
    fn a_platform_keeps_its_highest_tier_and_an_unlisted_one_is_minor() {
        let tiers = Tiers::parse(CATALOG).unwrap();
        // linux-x64 is in vip and major: vip wins, so a patch builds it. linux-arm64 is unlisted: minor, major only.
        assert!(tiers
            .select(Class::Minor, &["linux-arm64".to_owned()])
            .is_empty());
        assert_eq!(
            tiers
                .select(Class::Major, &["linux-arm64".to_owned()])
                .len(),
            1
        );
    }

    #[test]
    fn the_channel_member_carries_the_same_catalog() {
        let channel = br#"{"default":{},"release_platforms":{"schema":1,"tier":{
            "vip":{"releases":["patch","minor","major"],"platforms":["linux-x64"]},
            "major":{"releases":["minor","major"],"platforms":["windows-x64"]},
            "minor":{"releases":["major"],"platforms":[]}}}}"#;
        let tiers = Tiers::from_channel(channel).unwrap();
        assert_eq!(tiers.select(Class::Patch, &all()), vec!["linux-x86_64"]);
        assert!(Tiers::from_channel(br#"{"default":{}}"#).is_err());
    }

    #[test]
    fn a_bad_catalog_is_refused() {
        assert!(Tiers::parse("schema = 2\n[tier.vip]\nreleases = []\n").is_err());
        assert!(Tiers::parse("schema = 1\n[tier.gold]\nreleases = []\n").is_err());
        assert!(Tiers::parse("schema = 1\n[tier.vip]\nreleases = [\"daily\"]\n").is_err());
    }
}
