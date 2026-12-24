//! A test that skips itself ends as passed. The lines of a check's output that say so are collected while they are
//! forwarded, so that a run that did not test everything is never kept as a reusable pass.

#[cfg(unix)]
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// What the watched output of a command said, shared by its two streams.
#[derive(Debug, Default)]
pub struct Seen {
    /// The skip notices.
    pub lines: Vec<String>,
    /// Some output was not read: a run like that cannot say that nothing was skipped.
    pub incomplete: bool,
}

pub type Notices = Arc<Mutex<Seen>>;

/// Enough to name what skipped; one notice already decides.
pub const MOST_NOTICES: usize = 50;
#[cfg(unix)]
const LONGEST_NOTICE: usize = 300;
/// What is read of one line; a longer one is cut, and the run then cannot say.
#[cfg(unix)]
const LONGEST_LINE: usize = 64 * 1024;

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

/// Whether the word at `at` stands alone, not as a part of a name, a path, a flag or a quoted identifier: `skip_empty`,
/// `skip-reconcile`, `--skip`, `skip.rs`, `parser.skip`, `skip::basic` and `` `skipped` `` say nothing about a test.
/// Punctuation that only touches the word does not hide it (`no docker...skipping`, `docker.Skipping`, `-skipped`,
/// `<skipped/>`, `"action":"skip"`), and a word with a count behind it is one (`TESTS_SKIPPED=3`). `written` is the line
/// as it was written, `text` the same in lower case.
fn stands_alone(written: &str, text: &str, at: usize, length: usize) -> bool {
    let (before, after) = (&text[..at], &text[at + length..]);
    if after
        .strip_prefix('=')
        .is_some_and(|count| count.starts_with(|c: char| c.is_ascii_digit()))
    {
        return true;
    }
    let mut previous = before.chars().rev();
    let held_before = match previous.next() {
        // A dot before a capital letter ends a sentence.
        Some('.') => {
            previous.next().is_some_and(char::is_alphanumeric)
                && !written[at..].starts_with(|c: char| c.is_ascii_uppercase())
        }
        Some('-') => previous
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '-'),
        next => next.is_some_and(|c| c.is_alphanumeric() || "_`/".contains(c)),
    };
    let mut next = after.chars();
    let held_after = match next.next() {
        Some('.' | '/') => next.next().is_some_and(char::is_alphanumeric),
        next => next.is_some_and(|c| c.is_alphanumeric() || "_-`".contains(c)),
    };
    !held_before && !held_after && !before.ends_with("::") && !after.starts_with("::")
}

/// Whether the word at `at` is one of the few exact shapes in which a tool reports that nothing was skipped:
/// `0 skipped`, `0 tests skipped`, `0 checks skipped`, `skipped=0`, `skipped: 0`, `skipped="0"` and node's
/// `# skipped 0`. Anything that only resembles one
/// (`SKIP: 0 GPUs found`, `skipped: 0 free devices`, `tool 2.0 skipped`, `12:34:00 SKIP`) counts as a skip.
fn reports_none(text: &str, at: usize, word: &str) -> bool {
    // bun's total.
    if text.trim() == "0 skip" {
        return true;
    }
    if word == "skip" || word == "skipping" {
        return false;
    }
    let (before, after) = (&text[..at], &text[at + word.len()..]);
    let ends = |rest: &str| {
        let rest = rest.trim_start();
        rest.is_empty()
            || rest == "."
            || rest.starts_with(". ")
            || rest.starts_with([',', ';', '|', ')', ']', '}'])
    };
    // `0 skipped`
    let counted = before.trim_end();
    let counted = [" tests", " test", " checks", " check"]
        .iter()
        .find_map(|noun| counted.strip_suffix(noun))
        .unwrap_or(counted);
    let zero_before = before.ends_with(' ')
        && counted
            .strip_suffix('0')
            .is_some_and(|rest| rest.is_empty() || rest.ends_with([' ', '(', '[', ',', ';', '|']));
    let rest = after.trim_start();
    if zero_before
        && (ends(after)
            || rest.starts_with('(')
            || rest
                .strip_prefix("in ")
                .is_some_and(|time| time.starts_with(|c: char| c.is_ascii_digit())))
    {
        return true;
    }
    // `skipped=0`, `skipped: 0`, `"skipped":0`
    let value = after.strip_prefix(['"', '\'']).unwrap_or(after);
    if let Some(value) = value.strip_prefix(['=', ':']) {
        let value = value.trim_start();
        return value.starts_with("\"0\"") || value.strip_prefix('0').is_some_and(ends);
    }
    (matches!(before, "# " | "\u{2139} ") && after == " 0")
        || (before == "<!-- " && after == " 0 -->")
}

/// Lines in which a tool uses the word for something else: an event of ccid's own, cargo-nextest's opening and closing
/// lines (what it calls skipped there are tests left out on purpose), two warnings of cargo about a dependency, and the
/// source lines a compiler quotes, and nix's mark
/// for an output it does not build.
fn is_about_something_else(lower: &str) -> bool {
    (lower.starts_with('{') && lower.contains("\"event\":\""))
        || lower.starts_with("summary [")
        || (lower.starts_with("starting ") && lower.contains(" tests across "))
        || lower.starts_with("warning: skipping duplicate package")
        || lower.starts_with("skipping git submodule")
        // `nix flake check`: an output that it does not build, in exactly this shape.
        || lower
            .strip_prefix("\u{2705} ")
            .and_then(|rest| rest.strip_suffix(" (build skipped)"))
            .is_some_and(|path| path.contains('.') && !path.contains(char::is_whitespace))
        || lower
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start()
            .starts_with('|')
}

/// Whether a line says that a test was skipped: it holds "skip", "skipped" or "skipping" as a word of its own,
/// wherever in the line (`SKIP: no key`, `CRATE_URL unset: skipping the live test`, `no grim: skipped`,
/// `OK (skipped=2)`), and is not one of the exact reports of zero. The rule leans wide on purpose: a line taken for a
/// notice costs a run, one that is missed makes a pass out of nothing. Of a libtest result line only what follows the
/// name counts.
pub fn is_skip_notice(line: &str) -> bool {
    let line = plain(line);
    let mut written = line.trim();
    // libtest `-q` leaves its progress marks before what a test prints: `..iSKIP: no key`.
    let glued = written.trim_start_matches(['.', 'i', 'F']);
    if glued
        .get(..4)
        .is_some_and(|word| word.eq_ignore_ascii_case("skip"))
    {
        written = glued;
    }
    let lower = written.to_ascii_lowercase();
    if is_about_something_else(&lower) {
        return false;
    }
    let said = lower
        .strip_prefix("test ")
        .and_then(|rest| rest.split_once(" ... "))
        .map_or(lower.as_str(), |(_, said)| said);
    let written = &written[lower.len() - said.len()..];
    ["skip", "skipped", "skipping"].iter().any(|word| {
        said.match_indices(word).any(|(at, _)| {
            stands_alone(written, said, at, word.len()) && !reports_none(said, at, word)
        })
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
            if found.lines.len() < MOST_NOTICES {
                found
                    .lines
                    .push(line.trim().chars().take(LONGEST_NOTICE).collect());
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
            } else if self.line.len() < LONGEST_LINE {
                self.line.push(*byte);
            } else {
                self.found
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .incomplete = true;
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
            "SKIPPED: the tool is not here: nothing was tested",
            "skipping: no sandbox on this machine",
            "  Skip the live test, no key",
            "test tests::needs_network ... skipped, offline",
            "paths/valid: the path was skipped: by asking",
            "OK (skipped=2)",
            "3 passed, 1 skipped in 0.2s",
            "      Tests  12 passed | 1 skipped (13)",
            "\u{1b}[33mSKIPPED\u{1b}[0m needs a real server",
            "DB_URL unset: skipping the real database test",
            "FIXTURE_DIR unset; skipping",
            "LIVE_SERVER not set: skipping the live server test",
            "no grim: skipped",
            "packages.x86_64-linux.default (build skipped)",
            "\u{2705} the live test (build skipped)",
            "\u{2705} checks.x86_64-linux.live (build skipped), no key",
            "node not found: web tests skipped",
            "model de not in models/, skipped",
            "CCID_TOOL_URL is not set: published-digest check skipped",
            "bump: missing a wheel \u{2014} skipping",
            "wasm32-unknown-unknown is not installed on this runner: wasm build skipped",
            "git init failed or git is not installed; skipped.",
            "browser tests skipped: chromedriver or ccid not available",
            "land: TESTS SKIPPED by --no-test: asked",
            "--- SKIP: TestLive (0.00s)",
            "test live ... CRATE_URL unset: skipping",
            "SKIP: 0 GPUs found, nothing tested",
            "skipped: 0 free loop devices",
            "needs tool 2.0 skipped",
            "12:34:00 SKIP b: not mounted",
            "12:00:00 skipped: not mounted",
            "rc=0 skipped",
            "0 skipped: no GPU",
            "no docker...skipping",
            "1 failed, 5 passed, 1 skipped",
            "3 skipped",
            "OK (expected failures=1, skipped=2)",
            "ok 3 - live # SKIP",
            "# skipped 2",
            "iSKIP: no key",
            "..i.SKIP: no key",
            "No docker.Skipping",
            "live test -skipped",
            "TESTS_SKIPPED=3",
            "    <skipped/>",
            "{\"Action\":\"skip\",\"Test\":\"TestLive\"}",
            "'skip' is what the probe said",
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
            "\u{2705} packages.x86_64-linux.default (build skipped)",
            "PASS [   0.004s] app skips::tests::reads_a_line",
            "Tests: 0 skipped, 5 total",
            "[0 skipped]",
            "3 passed, 0 skipped in 0.2s",
            "Tests run: 5, Failures: 0, Errors: 0, Skipped: 0",
            "Skipped: 0, Time elapsed: 1 s",
            "{\"skipped\":0,\"passed\":3}",
            "# skipped 0",
            "\u{2139} skipped 0",
            "the parser.skip field",
            "0 checks skipped",
            " 0 skip",
            "<testsuite name=\"a\" skipped=\"0\" time=\"0.0\">",
            "\t<!-- skipped 0 -->",
            "\u{2714} parser skips blanks (0.1ms)",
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
            found.lock().unwrap().lines,
            ["SKIPPED: no key", "skipping the last, unterminated"]
        );
        assert!(!found.lock().unwrap().incomplete);
    }

    #[cfg(unix)]
    #[test]
    fn a_long_line_is_read_and_a_cut_one_is_told() {
        let read = |line: String| {
            let found = Notices::default();
            Watched::new(Vec::new(), &found)
                .write_all(line.as_bytes())
                .unwrap();
            let found = found.lock().unwrap();
            (found.lines.len(), found.incomplete)
        };
        let behind = |bytes: usize| format!("{} skipped: no key\n", "x".repeat(bytes));
        assert_eq!(read(behind(5000)), (1, false));
        assert_eq!(read(behind(LONGEST_LINE)), (0, true));
    }
}
