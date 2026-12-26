//! Whether Cargo's own configuration stands against a proving run. A compiler wrapper named there is in no
//! environment, so a run that must go without a compile cache cannot take it away. What is built in a `build-dir`
//! named there is not in the target directory, so it could not be removed after a failed proof.
use crate::{cache, value, Environment};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use toml::Value;

/// What a file that Cargo can read in a run of a check of `root` has against a proving run. A check runs in the
/// checkout, in a copy below the temporary directory or in the staged copy in the target directory, there also in a
/// folder of the repository, and Cargo reads the configuration of every folder above it.
pub(crate) fn obstacle(root: &Path, environment: &Environment) -> Option<&'static str> {
    let mut environment = environment.clone();
    cache::apply_canonical_rust_homes(&mut environment);
    let home = value(&environment, "CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(value(&environment, "HOME")?).join(".cargo")));
    // The identity only names the last folder.
    let target = cache::target_directory(root, "", &environment).ok();
    let mut folders: BTreeSet<PathBuf> = home.into_iter().collect();
    for start in [Some(root.to_path_buf()), Some(std::env::temp_dir()), target]
        .into_iter()
        .flatten()
    {
        let start = start.canonicalize().unwrap_or(start);
        folders.extend(start.ancestors().map(|folder| folder.join(".cargo")));
    }
    let Ok(tracked) = Command::new("git")
        .args(["ls-files", "-z", "--recurse-submodules", "--"])
        .args([":(glob)**/.cargo/config", ":(glob)**/.cargo/config.toml"])
        .current_dir(root)
        .env_clear()
        .envs(&environment)
        .output()
    else {
        return Some(UNREADABLE);
    };
    for name in String::from_utf8_lossy(&tracked.stdout).split_terminator('\0') {
        folders.extend(root.join(name).parent().map(Path::to_path_buf));
    }
    let mut seen = BTreeSet::new();
    folders
        .iter()
        .flat_map(|folder| [folder.join("config.toml"), folder.join("config")])
        .find_map(|file| obstacle_in(&file, true, &mut seen))
}

const WRAPPER: &str = "Cargo's configuration names a compiler wrapper";
const BUILD_DIR: &str = "Cargo's configuration names a build folder";
const UNREADABLE: &str = "Cargo's configuration cannot be read";

/// The same for `file` and those it includes. One that cannot be read or understood counts; one that is missing
/// only when it is not `optional`.
fn obstacle_in(file: &Path, optional: bool, seen: &mut BTreeSet<PathBuf>) -> Option<&'static str> {
    // Two files can include each other.
    if !seen.insert(file.canonicalize().unwrap_or(file.to_path_buf())) {
        return None;
    }
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) => {
            let missing = [io::ErrorKind::NotFound, io::ErrorKind::NotADirectory];
            let harmless = optional && missing.contains(&error.kind());
            return (!harmless).then_some(UNREADABLE);
        }
    };
    let Ok(configuration) = text.parse::<Value>() else {
        return Some(UNREADABLE);
    };
    let named = |key: &str| {
        let named = configuration.get("build").and_then(|build| build.get(key));
        // An empty one switches a wrapper off.
        named.is_some_and(|named| named.as_str() != Some(""))
    };
    if named("rustc-wrapper") || named("rustc-workspace-wrapper") {
        return Some(WRAPPER);
    }
    if named("build-dir") {
        return Some(BUILD_DIR);
    }
    let included = match configuration.get("include") {
        None => return None,
        Some(Value::Array(included)) => included.as_slice(),
        Some(one) => std::slice::from_ref(one),
    };
    included.iter().find_map(|entry| {
        let Some(path) = entry.as_str().or_else(|| entry.get("path")?.as_str()) else {
            return Some(UNREADABLE);
        };
        let optional = entry.get("optional").and_then(Value::as_bool) == Some(true);
        let folder = file.parent().unwrap_or(Path::new(""));
        obstacle_in(&folder.join(path), optional, seen)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CACHE: &str = "[build]\nrustc-wrapper = \"cache\"\n";

    struct Place {
        temp: tempfile::TempDir,
        environment: Environment,
    }

    impl Place {
        /// A repository in `above/repository`, with a target directory and a Cargo home elsewhere.
        fn new() -> Self {
            let temp = tempfile::TempDir::new().unwrap();
            let mut environment: Environment = std::env::vars_os()
                .filter(|(name, _)| name == "PATH")
                .collect();
            for (name, folder) in [("CARGO_HOME", "home"), ("CARGO_TARGET_DIR", "built/target")] {
                environment.insert(name.into(), temp.path().join(folder).into());
            }
            let place = Self { temp, environment };
            place.write("above/repository/Cargo.toml", "");
            place.git(&["init", "-q"]);
            place
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.temp.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn git(&self, arguments: &[&str]) {
            let root = self.temp.path().join("above/repository");
            let git = Command::new("git")
                .args(arguments)
                .current_dir(root)
                .status();
            assert!(git.unwrap().success());
        }

        fn obstacle(&self) -> Option<&'static str> {
            obstacle(
                &self.temp.path().join("above/repository"),
                &self.environment,
            )
        }
    }

    #[test]
    fn a_wrapper_is_found_wherever_cargo_reads_it() {
        assert!(Place::new().obstacle().is_none());
        for name in [
            "home/config.toml",
            "home/config",
            "above/repository/.cargo/config.toml",
            "above/.cargo/config.toml",
            "built/.cargo/config.toml",
        ] {
            let place = Place::new();
            place.write(name, CACHE);
            assert!(place.obstacle() == Some(WRAPPER), "{name}");
        }
        let place = Place::new();
        place.write("above/repository/deep/er/.cargo/config.toml", CACHE);
        assert!(place.obstacle().is_none());
        place.git(&["add", "."]);
        assert!(place.obstacle() == Some(WRAPPER), "a tracked folder");

        let mut place = Place::new();
        place.write("runner/config.toml", CACHE);
        let runner = place.temp.path().join("runner").into();
        place.environment.insert("CCID_CARGO_HOME".into(), runner);
        assert!(place.obstacle() == Some(WRAPPER), "the home a runner names");
    }

    #[test]
    fn an_include_is_followed_and_is_no_obstacle_itself() {
        for (include, included, expected) in [
            ("include = ['../fleet/more.toml']", "[profile.dev]\n", None),
            ("include = '../fleet/more.toml'", CACHE, Some(WRAPPER)),
            ("include = ['../fleet/more.toml']", CACHE, Some(WRAPPER)),
            (
                "include = [{ path = '../fleet/more.toml' }]",
                CACHE,
                Some(WRAPPER),
            ),
            (
                "include = ['../fleet/more.toml']",
                "include = ['../home/config.toml']",
                None,
            ),
            (
                "include = ['../fleet/more.toml']",
                "include = ['deep.toml']",
                Some(WRAPPER),
            ),
            (
                "include = ['../fleet/more.toml']",
                "not TOML",
                Some(UNREADABLE),
            ),
            ("include = ['../fleet/absent.toml']", "", Some(UNREADABLE)),
            (
                "include = [{ path = '../fleet/absent.toml', optional = true }]",
                "",
                None,
            ),
            ("include = [1]", "", Some(UNREADABLE)),
            (
                "include = '../fleet/more.toml'",
                "[build]\nbuild-dir = '/built'",
                Some(BUILD_DIR),
            ),
            ("[build]\ntarget-dir = 'target'", "", None),
            (
                "[build]\nrustc-workspace-wrapper = 'lint'",
                "",
                Some(WRAPPER),
            ),
            (
                "# rustc-wrapper = 'cache'\n[build]\nrustc-wrapper = ''",
                "",
                None,
            ),
        ] {
            let place = Place::new();
            place.write("home/config.toml", include);
            place.write("fleet/more.toml", included);
            place.write("fleet/deep.toml", CACHE);
            assert_eq!(place.obstacle(), expected, "{include} -> {included}");
        }
    }
}
