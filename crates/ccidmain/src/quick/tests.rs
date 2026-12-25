use super::*;

fn words(command: &str) -> Vec<String> {
    command.split_whitespace().map(str::to_owned).collect()
}

fn check(toml: &str) -> Check {
    toml::from_str(toml).unwrap()
}

#[test]
fn a_command_is_quick_by_the_program_and_subcommand_it_names() {
    for command in [
        "cargo fmt --all --check",
        "cargo fmt --manifest-path nested/Cargo.toml -- --check",
        "cargo +nightly fmt --check",
        "cargo --config a=1 --color never fmt --check",
        "rustup run stable cargo fmt --check",
        "rustfmt --edition 2024 --check a.rs",
        "cargo deny --locked check advisories licenses",
        "ccid first-party",
        "ccid portable-paths --mode enforce",
        "ccid content-pins",
        "ccid render --check",
    ] {
        assert_eq!(need(&words(command)), Need::Nothing, "{command}");
    }
    for command in ["ccid advisories", "ccid first-party --metadata m.json"] {
        assert_eq!(need(&words(command)), Need::Earlier, "{command}");
    }
    for command in [
        "cargo fmt --all",
        "rustfmt a.rs",
        "cargo test --locked",
        "cargo clippy",
        "cargo deny fetch",
        "cargo --locked",
        "cargo hack check",
        "ccid coverage run",
        "ccid render",
        "python3 check.py",
        "/usr/bin/cargo fmt --check",
    ] {
        assert_eq!(need(&words(command)), Need::Build, "{command}");
    }
}

#[test]
fn a_shell_script_is_quick_only_when_it_is_nothing_but_quick_commands() {
    for (script, expected) in [
        ("rustfmt --edition 2024 --check a/src/*.rs", Need::Nothing),
        (
            "set -euo pipefail\n# nested\ncargo fmt --check && ccid first-party;",
            Need::Nothing,
        ),
        ("cargo fmt --check\nccid advisories", Need::Earlier),
        ("ccid advisories\ncargo fmt --check", Need::Earlier),
        ("cargo fmt --check\ncargo test", Need::Build),
        ("cd nested && cargo fmt --check", Need::Build),
        ("cargo fmt --check || true", Need::Build),
        ("cargo fmt --check > log", Need::Build),
        ("rustfmt --check $(git ls-files)", Need::Build),
        ("set -e", Need::Build),
    ] {
        let command = ["bash", "-euc", script].map(str::to_owned);
        assert_eq!(need(&command), expected, "{script}");
    }
}

#[test]
fn either_shell_is_read_and_only_with_a_script_flag() {
    let run = |words: [&str; 3]| need(&words.map(str::to_owned));
    assert_eq!(run(["sh", "-c", "cargo fmt --check"]), Need::Nothing);
    assert_eq!(run(["sh", "-x", "cargo fmt --check"]), Need::Build);
}

#[test]
fn a_cargo_check_gives_its_formatting_with_its_toolchain() {
    let view = view(
        "test",
        &check("kind = 'cargo'\ntoolchain = 'nightly'\nworkspace = true"),
        false,
    )
    .unwrap();
    assert_eq!(
        view.run,
        [words("rustup run nightly cargo fmt --all -- --check")]
    );
    assert_eq!(view.left_out, ["test: compiles", "clippy: compiles"]);
}

#[test]
fn a_command_that_reads_what_was_left_out_is_left_out() {
    let view = view(
        "verify",
        &check("kind = 'commands'\ncommands = [['ccid', 'advisories'], ['make'], ['ccid', 'advisories']]"),
        false,
    )
    .unwrap();
    assert_eq!(view.run, [words("ccid advisories")]);
    assert_eq!(view.left_out.len(), 2);
    assert!(
        view.left_out[1].contains("may write"),
        "{:?}",
        view.left_out
    );
}

#[test]
fn every_other_kind_says_why_it_is_left_out() {
    for kind in ["javascript", "nix", "pack", "ccmp"] {
        let view = view("one", &check(&format!("kind = '{kind}'")), false).unwrap();
        assert!(view.run.is_empty(), "{kind}");
        assert!(view.left_out[0].starts_with(kind), "{:?}", view.left_out);
    }
}

#[test]
fn only_the_standard_portable_paths_check_is_taken_by_its_name() {
    let script = check("kind = 'commands'\ncommands = [['/bin/sh', '-c', 'x || true']]");
    let standard = view(portable_paths::CHECK, &script, true).unwrap();
    assert_eq!(standard.run, script.commands);
    let declared = view(portable_paths::CHECK, &script, false).unwrap();
    assert!(declared.run.is_empty());
}

#[test]
fn the_declared_order_is_the_order_of_the_file() {
    let manifest = b"[checks.z]\nkind = 'a'\n[checks.a]\nkind = 'b'\n[checks.m.env]\n[checks.m]\n";
    assert_eq!(declared_order(manifest).unwrap(), ["z", "a", "m"]);
    assert!(declared_order(b"project = 'x'").unwrap().is_empty());
}
