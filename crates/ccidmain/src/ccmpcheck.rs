//! `kind = "ccmp"`: a release build ships binaries built by the `ccmp` library, one row per platform (the twin
//! of `kind = "pack"`).
//!
//! ```toml
//! [checks.release-build]
//! kind = "ccmp"
//! bins = ["ccmp"]                           # required, non-empty: the cargo binaries to ship
//! packages = ["ccmp"]                       # optional: cargo -p selection
//! rows = { "linux-x86_64" = "linux-x64-musl" }   # optional: platform -> ccmp row id, where the table's own
//!                                                 # id or alias would differ
//! ```
//!
//! It runs only inside a release build, which the release tool marks with `CIDR_RELEASE_DIR` (and
//! `CIDR_RELEASE_VERSION` and `CIDR_RELEASE_PLATFORMS`). For each platform it resolves one row of the ccmp
//! table -- the declared `rows` override wins, else the table's row for the platform id or one of its aliases
//! (`linux-x86_64` is `linux-x64`) -- builds the named binaries for that row through
//! [`ccmp::build::build_row`] into a scratch directory and installs each as
//! `$CIDR_RELEASE_DIR/<bin>-v<version>-<row triple><exe suffix>` (mode 0755), printing one line per file with
//! its sha256. It is never a check of a job and it is never cached: a release run makes its files from the
//! commit. A repository that declares no `kind = "ccmp"` is untouched: the new keys serialize only when set.
//!
//! The tools file is read by `ccmp::tools::Tools::from_env` from ccid's own process environment, not from
//! the runner's declared environment: inside a release cidr sets the compile settings on the `ccid check`
//! command itself, so that is where they are.
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf};

use crate::{failure, value, Check, Result, Runner};

/// The `kind` of a ccmp check.
pub(crate) const KIND: &str = "ccmp";

/// The row of `platform`: the declared `rows` override wins, else the table's row for the platform id or one
/// of its aliases. A `rows` key applies to every spelling of its row (`linux-x64` and `linux-x86_64`), so an
/// override is never passed over for the other spelling. An unknown platform is refused by name.
fn resolve<'a>(
    table: &'a ccmp::table::Table,
    rows: &BTreeMap<String, String>,
    platform: &str,
) -> Result<&'a ccmp::table::Row> {
    let id = rows
        .get(platform)
        .or_else(|| {
            let row = &table.row(platform).ok()?.id;
            rows.iter()
                .find(|(key, _)| table.row(key).is_ok_and(|k| &k.id == row))
                .map(|(_, value)| value)
        })
        .map(String::as_str)
        .unwrap_or(platform);
    table.row(id).map_err(|error| {
        failure(format!(
            "kind = \"ccmp\": platform {platform:?} names no row of the ccmp table ({error})"
        ))
    })
}

/// The static rules of a ccmp check (refused when the manifest is read).
pub(crate) fn validate(check: &Check) -> Result<()> {
    if check.bins.is_empty() || check.bins.iter().any(|bin| bin.is_empty()) {
        return Err(failure(
            "kind = \"ccmp\" names the cargo binaries it ships: bins = [...] must be non-empty",
        ));
    }
    let table = ccmp::table::Table::builtin();
    let mut named: BTreeMap<String, &str> = BTreeMap::new();
    for (platform, row) in &check.rows {
        // A key nobody asks for would be passed over, and the platform's own row (another libc) would ship.
        let key = table.row(platform).map_err(|error| {
            failure(format!(
                "kind = \"ccmp\": the key {platform:?} of rows is no row or alias of the ccmp table ({error})"
            ))
        })?;
        if let Some(other) = named.insert(key.id.clone(), platform) {
            return Err(failure(format!(
                "kind = \"ccmp\": rows names the row {:?} twice ({other:?} and {platform:?})",
                key.id
            )));
        }
        // A row value is an id of the table (an alias names the row; it is never what ships).
        table.row(row).map_err(|error| {
            failure(format!(
                "kind = \"ccmp\": rows[{platform:?}] = {row:?} is no row of the ccmp table ({error})"
            ))
        })?;
    }
    if check.cache == Some(true) {
        return Err(failure(
            "kind = \"ccmp\" is never cached: a release run makes its files from the commit (cache = true is refused)",
        ));
    }
    // The outputs are not tree files and the result is never reused: no other key means anything here -- the
    // bare copy is the check with only the ccmp keys, so any other key (commands, cache_* or another kind's)
    // refuses. `packages` is a ccmp key (the cargo -p selection).
    let bare = Check {
        kind: KIND.into(),
        bins: check.bins.clone(),
        packages: check.packages.clone(),
        rows: check.rows.clone(),
        ..Check::default()
    };
    if check.cache.is_some() {
        return Err(failure(
            "kind = \"ccmp\" takes no cache key at all (not even cache = false): a ccmp build is never cached",
        ));
    }
    if serde_json::to_value(check)? != serde_json::to_value(&bare)? {
        return Err(failure(
            "kind = \"ccmp\" takes bins, packages and rows only: no commands, cache_* or other keys (a ccmp build is never cached)",
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Run a ccmp check. Called with the release build's environment: the release is described by `CIDR_RELEASE_*`.
pub(crate) fn run(check: &Check, runner: &Runner) -> Result<()> {
    let need = |name: &str| {
        value(&runner.environment, name)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                failure(format!(
                    "kind = \"ccmp\" runs only inside a release build ({name} is not set)"
                ))
            })
    };
    // All three marks are required; the message names the missing one (the release tool sets all three).
    let out_dir = PathBuf::from(need("CIDR_RELEASE_DIR")?);
    let version = need("CIDR_RELEASE_VERSION")?;
    let platforms = need("CIDR_RELEASE_PLATFORMS")?;
    validate(check)?;

    let table = ccmp::table::Table::builtin();
    let resolved: Vec<(&ccmp::table::Row, String)> = platforms
        .split_whitespace()
        .map(|platform| {
            let row = resolve(&table, &check.rows, platform)?;
            Ok((row, platform.to_owned()))
        })
        .collect::<Result<Vec<_>>>()?;
    if resolved.is_empty() {
        return Err(failure(
            "kind = \"ccmp\" runs only inside a release build (CIDR_RELEASE_DIR is not set)",
        ));
    }

    let tools = ccmp::tools::Tools::from_env()
        .map_err(|error| failure(format!("kind = \"ccmp\": {error}")))?;
    let manifest = runner.root.join("Cargo.toml");
    let manifest = manifest
        .canonicalize()
        .map_err(|error| failure(format!("kind = \"ccmp\": {}: {error}", manifest.display())))?;

    let scratch = tempfile::Builder::new()
        .prefix("ccid-ccmp-")
        .tempdir_in(
            value(&runner.environment, "TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from),
        )
        .map_err(|error| failure(format!("kind = \"ccmp\": {error}")))?;
    // ccmp's Request wants absolute paths, and a relative TMPDIR would make the scratch directory relative.
    let scratch_dir = scratch.path().canonicalize().map_err(|error| {
        failure(format!(
            "kind = \"ccmp\": {}: {error}",
            scratch.path().display()
        ))
    })?;

    // Build every row first; only after every row is built does anything reach the release directory.
    let mut installs: Vec<(PathBuf, String)> = Vec::new();
    for (row, platform) in &resolved {
        let out: PathBuf = scratch_dir.join(row.id.clone());
        let outcome = ccmp::build::build_row(
            &ccmp::build::Request {
                row: row.id.clone(),
                packages: check.packages.clone(),
                bins: check.bins.clone(),
                profile: "release".into(),
                tests: false,
                manifest: manifest.clone(),
                out: Some(out.clone()),
                root: None,
                sources: vec![],
                cargo_args: vec![],
            },
            &tools,
        )
        .map_err(|error| {
            failure(format!(
                "kind = \"ccmp\": platform {platform:?} (row {}): {error}",
                row.id
            ))
        })?;
        for bin in &check.bins {
            // ccmp writes `<bin>-<row id><exe suffix>` and lists it in the manifest's files.
            let name_in_out = format!("{bin}-{}{}", row.id, row.exe_suffix());
            let source = outcome
                .manifest
                .files
                .iter()
                .find(|f| f.kind == "bin" && f.path == name_in_out)
                .map(|f| outcome.out.join(&f.path))
                .filter(|p| p.is_file())
                .or_else(|| {
                    let candidate = out.join(&name_in_out);
                    candidate.is_file().then_some(candidate)
                })
                .ok_or_else(|| {
                    failure(format!(
                        "kind = \"ccmp\": row {} produced no {name_in_out} for {bin}",
                        row.id
                    ))
                })?;
            let name = format!("{bin}-v{version}-{}{}", row.triple, row.exe_suffix());
            installs.push((source, name));
        }
    }

    fs::create_dir_all(&out_dir)
        .map_err(|error| failure(format!("kind = \"ccmp\": {}: {error}", out_dir.display())))?;
    for (from, name) in &installs {
        let to = out_dir.join(name);
        fs::copy(from, &to).map_err(|error| {
            failure(format!(
                "kind = \"ccmp\": cannot place {name} in $CIDR_RELEASE_DIR: {error}"
            ))
        })?;
        // Windows has no mode bits: the copy is the whole install there.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&to, fs::Permissions::from_mode(0o755))
                .map_err(|error| failure(format!("kind = \"ccmp\": {}: {error}", to.display())))?;
        }
        let bytes = fs::read(&to)
            .map_err(|error| failure(format!("kind = \"ccmp\": {}: {error}", to.display())))?;
        eprintln!("ccid ccmp: {name} sha256 {}", sha256_hex(&bytes));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn check(bins: &[&str], rows: &[(&str, &str)], cache: Option<bool>) -> Check {
        Check {
            kind: KIND.into(),
            bins: bins.iter().map(|b| (*b).to_owned()).collect(),
            rows: rows
                .iter()
                .map(|(p, r)| ((*p).to_owned(), (*r).to_owned()))
                .collect(),
            cache,
            ..Check::default()
        }
    }

    fn runner(root: &Path, env: &[(&str, &str)]) -> Runner {
        let mut environment = crate::Environment::new();
        for (k, v) in env {
            crate::set(&mut environment, k, *v);
        }
        Runner::until(
            root.to_path_buf(),
            environment,
            std::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .unwrap()
    }

    #[test]
    fn a_rows_key_that_names_no_row_is_refused_and_every_spelling_applies() {
        let musl = "linux-x64-musl";
        let e = validate(&check(&["ccmp"], &[("linux-x86-64", musl)], None))
            .unwrap_err()
            .to_string();
        assert!(e.contains("linux-x86-64"), "{e}");
        let twice = [("linux-x64", musl), ("linux-x86_64", musl)];
        assert!(validate(&check(&["ccmp"], &twice, None)).is_err());
        let table = ccmp::table::Table::builtin();
        for (key, platform) in [("linux-x86_64", "linux-x64"), ("linux-x64", "linux-x86_64")] {
            let rows = BTreeMap::from([(key.to_owned(), musl.to_owned())]);
            assert_eq!(resolve(&table, &rows, platform).unwrap().id, musl);
        }
    }

    #[test]
    fn validation_refuses_empty_bins_unknown_row_and_cache() {
        assert!(validate(&check(&["ccmp"], &[], None)).is_ok());
        // Any cache key is refused with its own message: cache = true and cache = false alike.
        for cache in [Some(true), Some(false)] {
            let e = validate(&check(&["ccmp"], &[], cache))
                .unwrap_err()
                .to_string();
            assert!(e.contains("cache"), "{e}");
        }
        assert!(validate(&check(
            &["ccmp"],
            &[("linux-x86_64", "linux-x64-musl")],
            None
        ))
        .is_ok());
        for bad in [
            check(&[], &[], None),
            check(&[""], &[], None),
            check(&["ccmp"], &[("linux-x86_64", "linux-riscv64")], None),
            check(&["ccmp"], &[("x", "nope-nope")], None),
            check(&["ccmp"], &[], Some(true)),
        ] {
            assert!(validate(&bad).is_err(), "{bad:?}");
        }
        let refusal = validate(&check(
            &["ccmp"],
            &[("linux-x86_64", "linux-riscv64")],
            None,
        ))
        .unwrap_err()
        .to_string();
        assert!(refusal.contains("linux-riscv64"), "{refusal}");
        assert!(refusal.contains("linux-x86_64"), "{refusal}");
        // No other keys mean anything here: a command or a cache key refuses, like pack.
        let mut with_commands = check(&["ccmp"], &[], None);
        with_commands.commands = vec![vec!["true".into()]];
        assert!(validate(&with_commands).is_err());
        let mut cached = check(&["ccmp"], &[], None);
        cached.cache_inputs = Some(vec!["src/**".into()]);
        assert!(validate(&cached).is_err());
        let mut tools = check(&["ccmp"], &[], None);
        tools.cache_tools = vec![vec!["cargo".into(), "--version".into()]];
        assert!(validate(&tools).is_err());
    }

    #[test]
    fn the_ccmp_keys_belong_to_kind_ccmp_only() {
        let mut stray = Check {
            kind: "commands".into(),
            commands: vec![vec!["true".into()]],
            ..Check::default()
        };
        stray.bins = vec!["ccmp".into()];
        assert!(crate::checks::validate_check(&stray).is_err());
        let mut stray_rows = Check {
            kind: "commands".into(),
            commands: vec![vec!["true".into()]],
            ..Check::default()
        };
        stray_rows
            .rows
            .insert("linux-x86_64".into(), "linux-x64-musl".into());
        assert!(crate::checks::validate_check(&stray_rows).is_err());
        assert!(crate::checks::validate_check(&check(&["ccmp"], &[], None)).is_ok());
    }

    #[test]
    fn platform_to_row_resolution_alias_override_and_unknown() {
        let table = ccmp::table::Table::builtin();
        let none: BTreeMap<String, String> = BTreeMap::new();
        // the alias resolves to the glibc row; an override wins (the musl row a release ships)
        assert_eq!(
            resolve(&table, &none, "linux-x86_64").unwrap().id,
            "linux-x64"
        );
        assert_eq!(resolve(&table, &none, "linux-x64").unwrap().id, "linux-x64");
        let rows: BTreeMap<String, String> =
            [("linux-x86_64".to_owned(), "linux-x64-musl".to_owned())].into();
        let row = resolve(&table, &rows, "linux-x86_64").unwrap();
        assert_eq!(row.id, "linux-x64-musl");
        assert_eq!(row.triple, "x86_64-unknown-linux-musl");
        assert_eq!(row.exe_suffix(), "");
        // unknown refused, the platform named
        let refusal = resolve(&table, &none, "linux-riscv64")
            .unwrap_err()
            .to_string();
        assert!(refusal.contains("linux-riscv64"), "{refusal}");
        let refusal = resolve(&table, &rows, "plan9-x64").unwrap_err().to_string();
        assert!(refusal.contains("plan9-x64"), "{refusal}");
    }

    #[test]
    fn the_run_refuses_outside_a_release() {
        let dir = tempfile::tempdir().unwrap();
        let refusal = run(&check(&["ccmp"], &[], None), &runner(dir.path(), &[]))
            .unwrap_err()
            .to_string();
        assert!(refusal.contains("CIDR_RELEASE_DIR is not set"), "{refusal}");
        assert!(refusal.contains("kind = \"ccmp\""), "{refusal}");
        // Some but not all marks still refuses, with the same message.
        let refusal = run(
            &check(&["ccmp"], &[], None),
            &runner(dir.path(), &[("CIDR_RELEASE_VERSION", "1.0.0")]),
        )
        .unwrap_err()
        .to_string();
        assert!(refusal.contains("CIDR_RELEASE_DIR is not set"), "{refusal}");
    }

    #[test]
    fn declaration_parses_like_the_brief() {
        let parsed: Check = toml::from_str(
            "kind = 'ccmp'\nbins = ['ccmp']\nrows = { 'linux-x86_64' = 'linux-x64-musl' }\n",
        )
        .unwrap();
        assert_eq!(parsed.bins, ["ccmp"]);
        assert_eq!(parsed.rows["linux-x86_64"], "linux-x64-musl");
        // A check that declares nothing of the kind serializes as before: no bins/rows keys.
        let plain: Check = toml::from_str("kind='commands'\ncommands=[['true']]").unwrap();
        let value = serde_json::to_value(&plain).unwrap();
        assert!(value.get("bins").is_none(), "{value}");
        assert!(value.get("rows").is_none(), "{value}");
        let ccmp = serde_json::to_value(&parsed).unwrap();
        assert_eq!(ccmp["bins"], serde_json::json!(["ccmp"]));
        assert_eq!(ccmp["rows"]["linux-x86_64"], "linux-x64-musl");
    }
}
