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

/// Whether `text` begins with `word` as a whole word.
fn begins_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|rest| !rest.starts_with(|next: char| next.is_alphanumeric()))
}

/// Whether a line says that a test was skipped: a line that begins with "skip", "skipped" or "skipping" (also after
/// libtest's "test name ... "), "skipped:", "... skipped", "skipped=N" or "N skipped" with N above zero. The summary of
/// cargo-nextest does not count: what it calls skipped are tests left out on purpose (ignored or filtered).
pub fn is_skip_notice(line: &str) -> bool {
    let line = plain(line);
    let lower = line.trim().to_ascii_lowercase();
    if lower.starts_with('{') || lower.starts_with("summary [") {
        return false;
    }
    let after_name = lower
        .strip_prefix("test ")
        .and_then(|rest| rest.split_once(" ... "))
        .map_or(lower.as_str(), |(_, said)| said);
    if ["skip", "skipped", "skipping"]
        .iter()
        .any(|word| begins_with_word(after_name, word))
    {
        return true;
    }
    if lower.contains("skipped:") || lower.contains("... skipped") {
        return true;
    }
    lower.match_indices("skipped").any(|(at, word)| {
        let (before, after) = (&lower[..at], &lower[at + word.len()..]);
        if let Some(count) = after.strip_prefix('=') {
            return count.starts_with(|digit: char| ('1'..='9').contains(&digit));
        }
        if after.starts_with(|next: char| next.is_alphanumeric()) {
            return false;
        }
        let Some(before) = before.strip_suffix(' ') else {
            return false;
        };
        let digits = before.len()
            - before
                .trim_end_matches(|digit: char| digit.is_ascii_digit())
                .len();
        digits > 0 && !before[before.len() - digits..].starts_with('0')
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
