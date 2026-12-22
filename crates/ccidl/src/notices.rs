//! A test that skips itself ends as passed. The lines of a check's output that say so are collected while they are
//! forwarded, so that a run that did not test everything is never kept as a reusable pass.

#[cfg(unix)]
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// The skip notices seen so far, shared by the two streams of a command.
pub type Notices = Arc<Mutex<Vec<String>>>;

/// Enough to name what skipped; one notice already decides.
pub const MOST_NOTICES: usize = 50;
#[cfg(unix)]
const LONGEST_NOTICE: usize = 300;

/// Without the terminal escapes a tool forced to colour puts around its words.
fn plain(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            text.push(character);
        } else if characters.next() == Some('[') {
            for next in characters.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    text
}

/// Whether the word at `at` stands alone, not as a part of a name, a path, a flag or a quotation: `skip_empty`,
/// `skip-reconcile`, `--skip`, `skip.rs` and `` `skipped` `` say nothing about a test.
fn stands_alone(text: &str, at: usize, length: usize) -> bool {
    let joined = |next: char| next.is_alphanumeric() || "_-`/'\"".contains(next);
    if text[..at]
        .chars()
        .next_back()
        .is_some_and(|previous| joined(previous) || previous == '.')
    {
        return false;
    }
    let mut after = text[at + length..].chars();
    match after.next() {
        Some('.') => !after.next().is_some_and(char::is_alphanumeric),
        next => !next.is_some_and(joined),
    }
}

/// Whether the word at `at` counts nothing: `0 skipped`, `0 tests skipped`, `skipped=0`, `skipped: 0`.
fn counts_none(text: &str, at: usize, length: usize) -> bool {
    let before = text[..at].trim_end();
    let before = before
        .strip_suffix(" tests")
        .or_else(|| before.strip_suffix(" test"))
        .unwrap_or(before);
    let number = &before[before.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
    if !number.is_empty() && number.bytes().all(|digit| digit == b'0') {
        return true;
    }
    text[at + length..]
        .trim_start_matches([' ', '=', ':', '('])
        .strip_prefix('0')
        .is_some_and(|rest| !rest.starts_with(|next: char| next.is_ascii_digit()))
}

/// Lines in which a tool uses the word for something else: a structured event, cargo-nextest's opening and closing
/// lines (what it calls skipped there are tests left out on purpose), two warnings of cargo about a dependency, and the
/// source lines a compiler quotes.
fn is_about_something_else(lower: &str) -> bool {
    lower.starts_with('{')
        || lower.starts_with("summary [")
        || (lower.starts_with("starting ") && lower.contains(" tests across "))
        || lower.starts_with("warning: skipping duplicate package")
        || lower.starts_with("skipping git submodule")
        || lower
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start()
            .starts_with('|')
}

/// Whether a line says that a test was skipped: it holds "skip", "skipped" or "skipping" as a word of its own, wherever
/// in the line (`SKIP: no key`, `CRATE_URL unset: skipping the live test`, `no grim: skipped`, `OK (skipped=2)`). The
/// rule leans wide on purpose: a line taken for a notice costs a run, one that is missed makes a pass out of nothing. Of
/// a libtest result line only what follows the name counts.
pub fn is_skip_notice(line: &str) -> bool {
    let line = plain(line);
    let lower = line.trim().to_ascii_lowercase();
    if is_about_something_else(&lower) {
        return false;
    }
    let said = lower
        .strip_prefix("test ")
        .and_then(|rest| rest.split_once(" ... "))
        .map_or(lower.as_str(), |(_, said)| said);
    ["skip", "skipped", "skipping"].iter().any(|word| {
        said.match_indices(word)
            .any(|(at, _)| stands_alone(said, at, word.len()) && !counts_none(said, at, word.len()))
    })
}

/// Forwards everything to `out` as it arrives and notes the skip notices among the complete lines.
#[cfg(unix)]
pub(crate) struct Watched<W: Write> {
    out: W,
    line: Vec<u8>,
    found: Notices,
}

#[cfg(unix)]
impl<W: Write> Watched<W> {
    pub(crate) fn new(out: W, found: &Notices) -> Self {
        Self {
            out,
            line: Vec::new(),
            found: Arc::clone(found),
        }
    }

    fn note(&mut self) {
        let line = String::from_utf8_lossy(&self.line);
        if is_skip_notice(&line) {
            let mut found = self
                .found
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if found.len() < MOST_NOTICES {
                found.push(line.trim().chars().take(LONGEST_NOTICE).collect());
            }
        }
        self.line.clear();
    }
}

#[cfg(unix)]
impl<W: Write> Write for Watched<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.out.write_all(bytes)?;
        for byte in bytes {
            // A carriage return ends a line that a progress display is about to overwrite.
            if *byte == b'\n' || *byte == b'\r' {
                self.note();
            } else if self.line.len() < 4 * LONGEST_NOTICE {
                self.line.push(*byte);
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[cfg(unix)]
impl<W: Write> Drop for Watched<W> {
    fn drop(&mut self) {
        self.note();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_says_a_test_was_skipped_is_a_notice() {
        for line in [
            "SKIPPED: poorbox-tool is not here: nothing was tested",
            "skipping: no sandbox on this machine",
            "  Skip the live test, no key",
            "test tests::needs_network ... skipped, offline",
            "release_path/b_valid: the path was skipped: by asking",
            "OK (skipped=2)",
            "3 passed, 1 skipped in 0.2s",
            "      Tests  12 passed | 1 skipped (13)",
            "\u{1b}[33mSKIPPED\u{1b}[0m needs a real server",
            "SPORE_IT_CRATE_URL unset: skipping the real CrateDB test",
            "CVST_CCVL_DIR unset; skipping",
            "CNVG_LIVE_MOTIS not set: skipping the live MOTIS test",
            "no grim: skipped",
            "node not found: web tests skipped",
            "model de not in models/, skipped",
            "CCID_TOOL_URL is not set: published-digest check skipped",
            "bump-genai: missing a wheel \u{2014} skipping",
            "wasm32-unknown-unknown is not installed on this runner: wasm build skipped",
            "git init failed or git is not installed; skipped.",
            "browser tests skipped: chromedriver or ccid not available",
            "land: TESTS SKIPPED by --no-test: asked",
            "--- SKIP: TestLive (0.00s)",
            "test live ... CRATE_URL unset: skipping",
        ] {
            assert!(is_skip_notice(line), "{line}");
        }
    }

    #[test]
    fn a_line_about_something_else_is_not() {
        for line in [
            "test skip_empty_lines ... ok",
            "test parser::skips_comments ... ignored",
            "skipper loaded",
            "12 passed, 0 skipped",
            "OK (skipped=0)",
            "test result: ok. 5 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out",
            "     Summary [   0.512s] 10 tests run: 10 passed, 2 skipped",
            "   Compiling skipmap v1.0.0",
            "{\"event\":\"check-success\",\"skips\":{\"skipped\":[]}}",
            "warning: unused variable: `skipped`",
            "0 tests skipped",
            "skipped: 0",
            "   Running `target/debug/it --skip slow`",
            "    Checking crate::skip.rs",
            "note: the guard does skip-reconcile now",
            "    Skipping git submodule `https://example.invalid/x` due to update = none",
            "warning: skipping duplicate package `a` found at `/x`",
            "    Starting 10 tests across 3 binaries (2 tests skipped)",
            "12 |     let skipped = 0;",
            "test skip::basic ... ok",
        ] {
            assert!(!is_skip_notice(line), "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_passes_through_is_unchanged_and_notices_are_collected() {
        let found = Notices::default();
        let mut shown = Vec::new();
        {
            let mut watched = Watched::new(&mut shown, &found);
            for piece in [
                &b"running 2 tests\nSKIP"[..],
                b"PED: no key\rdone\n",
                b"skipping the last, unterminated",
            ] {
                watched.write_all(piece).unwrap();
            }
        }
        assert_eq!(
            shown,
            b"running 2 tests\nSKIPPED: no key\rdone\nskipping the last, unterminated"
        );
        assert_eq!(
            *found.lock().unwrap(),
            ["SKIPPED: no key", "skipping the last, unterminated"]
        );
    }
}
