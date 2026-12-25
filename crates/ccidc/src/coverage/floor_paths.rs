//! The floor and paths coverage gates.
//!
//! Both gates judge the uncovered lines and branch arms the source gate
//! already computed after its cross-checks and the manifest's exclusions
//! (see `source_gaps`): a report that gate refuses refuses here too. The
//! floor gate holds each file to the counts in `.ci/coverage-floor.<target>.tsv`
//! and, on a passing `ccid coverage run`, lowers a row whose gaps shrank; the
//! paths gate requires every file the manifest's `full` list names to have
//! no gap at all.

use super::diff::floor_moves;
use super::{
    holds_no_code, production_path, production_sources_below, resolve_root, source_gaps,
    unmeasured_source_message, Exclusion, GateContext, Target,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

/// The first line of a floor file: what it is and which command writes it.
pub(crate) const FLOOR_HEADER: &str =
    "# coverage floor: uncovered lines and branch arms per file; written by ccid coverage floor --write";

type Gaps = (usize, usize);

/// `.ci/coverage-floor.<target>.tsv` below `root`.
pub(crate) fn floor_file(root: &Path, target: Target) -> PathBuf {
    root.join(".ci")
        .join(format!("coverage-floor.{}.tsv", target.as_str()))
}

/// Parse a floor file into rows by path. Every refusal names the file and
/// both numbers where a row carries them.
fn parse_floor(text: &str, root: &Path) -> Result<BTreeMap<String, Gaps>, String> {
    let mut rows: BTreeMap<String, Gaps> = BTreeMap::new();
    let mut previous: Option<String> = None;
    for row in text.split('\n') {
        let row = row.strip_suffix('\r').unwrap_or(row);
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = row.split('\t').collect();
        if fields.len() != 3 {
            return Err(format!(
                "Floor file: line does not parse: {row:?} (expected <path>\\t<uncovered lines>\\t<uncovered branch arms>)"
            ));
        }
        let (path, lines, arms) = (fields[0], fields[1], fields[2]);
        let (Ok(lines), Ok(arms)) = (lines.parse::<usize>(), arms.parse::<usize>()) else {
            return Err(format!(
                "Floor file: line does not parse for {path}: lines {lines:?}, branch arms {arms:?}"
            ));
        };
        let path = path.trim();
        if path.is_empty() {
            return Err(format!(
                "Floor file: line does not parse: {row:?} has no path"
            ));
        }
        if Path::new(path).is_absolute()
            || Path::new(path)
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(format!(
                "Floor path {path} is outside the repository: lines {lines}, branch arms {arms}"
            ));
        }
        if production_path(&root.join(path), root).is_err() {
            return Err(format!(
                "Floor path {path} is not a production Rust source in the repository: lines {lines}, branch arms {arms}"
            ));
        }
        if rows.contains_key(path) {
            return Err(format!(
                "Floor file: path {path} appears twice: lines {lines}, branch arms {arms}"
            ));
        }
        if previous.as_deref().is_some_and(|prior| path <= prior) {
            return Err(format!(
                "Floor file: path {path} is out of order (after {previous:?}): lines {lines}, branch arms {arms}"
            ));
        }
        previous = Some(path.to_owned());
        rows.insert(path.to_owned(), (lines, arms));
    }
    Ok(rows)
}

fn render_floor(rows: &BTreeMap<String, Gaps>) -> String {
    let mut text = String::from(FLOOR_HEADER);
    text.push('\n');
    for (path, (lines, arms)) in rows {
        text.push_str(&format!("{path}\t{lines}\t{arms}\n"));
    }
    text
}

fn read_floor(root: &Path, target: Target) -> Result<BTreeMap<String, Gaps>, String> {
    let path = floor_file(root, target);
    let text = fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!(
                "No floor file {}: write it with ccid coverage floor --write",
                path.display()
            )
        } else {
            format!("{}: {error}", path.display())
        }
    })?;
    parse_floor(&text, root)
}

fn judge_floor(
    rows: &BTreeMap<String, Gaps>,
    gaps: &BTreeMap<String, Gaps>,
    root: &Path,
    moves: &[(String, String)],
    no_base: Option<&str>,
) -> Result<(), String> {
    // Judged by the row of their old path; a move of a file without a row brings none along.
    let moved_targets: BTreeSet<&str> = moves
        .iter()
        .filter(|(from, _)| rows.contains_key(from))
        .map(|(_, to)| to.as_str())
        .collect();
    let mut refusals: Vec<String> = Vec::new();
    for (path, (lines, arms)) in rows {
        if let Some((_, to)) = moves.iter().find(|(from, _)| from == path) {
            match gaps.get(to) {
                Some((actual_lines, actual_arms)) => {
                    if *actual_lines > *lines || *actual_arms > *arms {
                        refusals.push(format!(
                            "{to}: {actual_lines} uncovered lines, {actual_arms} uncovered branch arms; floor is {lines} lines, {arms} branch arms (moved from {path})"
                        ));
                    }
                }
                None if holds_no_code(root, to) => {}
                None => refusals.push(format!(
                    "{to}: in the floor file ({lines} lines, {arms} branch arms) but not measured by this run (moved from {path})"
                )),
            }
            continue;
        }
        match gaps.get(path) {
            Some((actual_lines, actual_arms)) => {
                if *actual_lines > *lines || *actual_arms > *arms {
                    refusals.push(format!(
                        "{path}: {actual_lines} uncovered lines, {actual_arms} uncovered branch arms; floor is {lines} lines, {arms} branch arms"
                    ));
                }
            }
            None => {
                if holds_no_code(root, path) {
                    // Nothing to measure: the row is dropped like that of a gone file.
                } else if root.join(path).is_file() {
                    refusals.push(format!(
                        "{path}: in the floor file ({lines} lines, {arms} branch arms) but not measured by this run"
                    ));
                } else if let Some(reason) = no_base {
                    refusals.push(format!(
                        "{path}: floor row ({lines} lines, {arms} branch arms) for a file that no longer exists: {reason}; remove it with ccid coverage floor --write"
                    ));
                } else {
                    refusals.push(format!(
                        "{path}: floor row ({lines} lines, {arms} branch arms) for a file that no longer exists; remove it with ccid coverage floor --write"
                    ));
                }
            }
        }
    }
    for (path, (lines, arms)) in gaps {
        if *lines == 0 && *arms == 0 {
            continue;
        }
        if moved_targets.contains(path.as_str()) {
            continue;
        }
        if !rows.contains_key(path) {
            refusals.push(format!(
                "{path}: {lines} uncovered lines, {arms} uncovered branch arms; floor is 0 lines, 0 branch arms (no row)"
            ));
        }
    }
    if refusals.is_empty() {
        Ok(())
    } else {
        Err(refusals.join("; "))
    }
}

/// The result of writing a floor file: one line per change.
#[derive(Debug, Default)]
pub struct FloorWrite {
    /// Printed lines, one per change.
    pub output: Vec<String>,
}

/// The new floor rows of an execution: every measured file with a gap, at
/// its measured counts, and nothing else.
fn measured_rows(gaps: &BTreeMap<String, Gaps>) -> BTreeMap<String, Gaps> {
    gaps.iter()
        .filter(|(_, gap)| **gap != (0, 0))
        .map(|(path, gap)| (path.clone(), *gap))
        .collect()
}

/// Write `rows` to `path`, unless the file already carries those rows:
/// comments and CRLF endings alone are no reason to rewrite it. `root` is
/// the repository the rows' paths are read against.
pub(crate) fn write_floor_rows(
    root: &Path,
    path: &Path,
    rows: &BTreeMap<String, Gaps>,
) -> Result<(), String> {
    let rendered = render_floor(rows);
    if let Ok(existing) = fs::read_to_string(path) {
        if existing == rendered {
            return Ok(());
        }
        if let Ok(parsed) = parse_floor(&existing, root) {
            if &parsed == rows {
                return Ok(());
            }
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    fs::write(path, &rendered).map_err(|error| format!("{}: {error}", path.display()))
}

/// The moves since the base, and why none are known when no base was found.
fn known_moves(root: &Path, context: &GateContext) -> (Vec<(String, String)>, Option<String>) {
    match floor_moves(root, context) {
        Ok(moves) => (moves, None),
        Err(reason) => (Vec::new(), Some(reason)),
    }
}

/// Judge the floor gate over one execution, writing nothing. `Ok` carries
/// the lines to print; a refusal names the file and both numbers.
pub fn floor(
    lcov: &str,
    raw_json: &serde_json::Value,
    annotated: &str,
    root: &Path,
    exclusions: &[Exclusion],
    target: Target,
    context: &GateContext,
) -> Result<Vec<String>, String> {
    let root = resolve_root(root);
    let gaps = source_gaps(lcov, raw_json, annotated, &root, exclusions, target)?;
    let rows = read_floor(&root, target)?;
    let (moves, no_base) = known_moves(&root, context);
    judge_floor(&rows, &gaps.gaps, &root, &moves, no_base.as_deref())?;
    Ok(vec![format!(
        "floor: {} rows, {} uncovered lines, {} uncovered branch arms",
        rows.len(),
        gaps.gaps.values().map(|gap| gap.0).sum::<usize>(),
        gaps.gaps.values().map(|gap| gap.1).sum::<usize>(),
    )])
}

/// Compute the lowered floor without writing it: the plan `produce` writes
/// once, after every gate of both stages passed.
pub(crate) fn floor_lower_plan(
    gaps: &BTreeMap<String, Gaps>,
    root: &Path,
    target: Target,
    context: &GateContext,
) -> Result<super::FloorPlan, String> {
    let rows = read_floor(root, target)?;
    let (moves, no_base) = known_moves(root, context);
    judge_floor(&rows, gaps, root, &moves, no_base.as_deref())?;
    let move_of: BTreeMap<&str, &str> = moves
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    let mut lowered: BTreeMap<String, Gaps> = BTreeMap::new();
    let mut output: Vec<String> = Vec::new();
    for (path, (lines, arms)) in &rows {
        let (dest, gap) = match move_of.get(path.as_str()) {
            Some(to) => (*to, gaps.get(*to)),
            None => (path.as_str(), gaps.get(path)),
        };
        match gap {
            Some(gap) if *gap != (0, 0) => {
                if dest != path.as_str() {
                    output.push(format!(
                        "floor: {dest}: moved from {path} ({} lines, {} branch arms)",
                        gap.0, gap.1
                    ));
                } else if gap != &(*lines, *arms) {
                    output.push(format!(
                        "floor: {path}: {lines} lines, {arms} branch arms -> {} lines, {} branch arms",
                        gap.0, gap.1
                    ));
                }
                lowered.insert(dest.to_owned(), *gap);
            }
            Some(_) => {
                if dest != path.as_str() {
                    output.push(format!(
                        "floor: {dest}: moved from {path} (0 lines, 0 branch arms)"
                    ));
                } else {
                    output.push(format!(
                        "floor: {path}: {lines} lines, {arms} branch arms -> removed (fully covered)"
                    ));
                }
            }
            None if holds_no_code(root, dest) => {
                output.push(format!(
                    "floor: {dest}: {lines} lines, {arms} branch arms -> removed (holds no code)"
                ));
            }
            None => {
                lowered.insert(dest.to_owned(), (*lines, *arms));
            }
        }
    }
    if lowered != rows {
        output.push(format!(
            "floor: {} has to be committed",
            floor_file(root, target).display()
        ));
    }
    Ok(super::FloorPlan {
        path: floor_file(root, target),
        rows: lowered,
        output,
    })
}

/// Write the floor file of `target` from the gaps of one execution, with
/// higher numbers and new rows where the execution has them: the explicit
/// command. Every rise prints; a rise that `git diff --find-renames` shows
/// as a move prints as a move instead. The old rows are the floor file's,
/// read and judged for shape first, so a malformed floor refuses here too.
pub fn floor_write(
    lcov: &str,
    raw_json: &serde_json::Value,
    annotated: &str,
    root: &Path,
    exclusions: &[Exclusion],
    target: Target,
    context: &GateContext,
) -> Result<FloorWrite, String> {
    let root = resolve_root(root);
    let gaps = source_gaps(lcov, raw_json, annotated, &root, exclusions, target)?;
    let path = floor_file(&root, target);
    let rows = match fs::read_to_string(&path) {
        Ok(text) => parse_floor(&text, &root)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut new_rows = measured_rows(&gaps.gaps);
    // "Not measured" is never "no gap": only a gone file loses its row unseen.
    let mut kept = 0;
    for (path, row) in &rows {
        if !gaps.files.contains(path) && root.join(path).is_file() && !holds_no_code(&root, path) {
            new_rows.insert(path.clone(), *row);
            kept += 1;
        }
    }
    let (moves, _) = known_moves(&root, context);
    let mut output: Vec<String> = Vec::new();
    for (path, gap) in &new_rows {
        match rows.get(path) {
            Some(allow) if gap == allow => {}
            Some(allow) => {
                output.push(format!(
                    "floor: {path}: {} lines, {} branch arms (was {} lines, {} branch arms)",
                    gap.0, gap.1, allow.0, allow.1
                ));
            }
            None => {
                // A new row for a file a rename moved here is a move, not a rise.
                let moved = moves
                    .iter()
                    .find(|(_, to)| to == path)
                    .and_then(|(from, _)| Some((from, rows.get(from)?)));
                output.push(match moved {
                    Some((from, old)) if gap.0 <= old.0 && gap.1 <= old.1 => format!(
                        "floor: {path}: moved from {from} ({} lines, {} branch arms)",
                        gap.0, gap.1
                    ),
                    Some((from, old)) => format!(
                        "floor: {path}: {} lines, {} branch arms (was {} lines, {} branch arms, moved from {from})",
                        gap.0, gap.1, old.0, old.1
                    ),
                    None => format!(
                        "floor: {path}: new row {} lines, {} branch arms",
                        gap.0, gap.1
                    ),
                });
            }
        }
    }
    for (path, (lines, arms)) in &rows {
        if !new_rows.contains_key(path) {
            output.push(format!(
                "floor: {path}: row removed ({lines} lines, {arms} branch arms)"
            ));
        }
    }
    if kept > 0 {
        output.push(format!(
            "floor: {kept} rows of existing files this run did not measure kept"
        ));
    }
    write_floor_rows(&root, &floor_file(&root, target), &new_rows)?;
    Ok(FloorWrite { output })
}

/// What `full` entry `entry` names and `measured` lacks: a production source
/// with code below it, the file itself, or any measured file at all.
pub(crate) fn unmeasured_entry(
    root: &Path,
    entry: &str,
    measured: &BTreeSet<String>,
    ignores: &[String],
    refusals: &mut Vec<String>,
) -> Result<(), String> {
    if root.join(entry).is_dir() || !entry.ends_with(".rs") {
        for rel in production_sources_below(root, &root.join(entry), ignores)? {
            if !measured.contains(&rel) && !holds_no_code(root, &rel) {
                refusals.push(unmeasured_source_message(&rel));
            }
        }
    } else if !measured.contains(entry) && root.join(entry).is_file() && !holds_no_code(root, entry)
    {
        refusals.push(format!(
            "{entry}: not measured by this run (required by full entry {entry})"
        ));
    }
    let prefix = format!("{entry}/");
    if !measured
        .iter()
        .any(|file| file == entry || file.starts_with(&prefix))
    {
        refusals.push(format!("full entry {entry} matches no measured file"));
    }
    Ok(())
}

/// Gate the files and folders of the manifest's `full` list: every measured
/// file they name must have no uncovered line or arm. An entry that matches
/// no measured file refuses.
pub fn paths(
    lcov: &str,
    raw_json: &serde_json::Value,
    annotated: &str,
    root: &Path,
    exclusions: &[Exclusion],
    target: Target,
    context: &GateContext,
) -> Result<Vec<String>, String> {
    let full = context.full.as_slice();
    let ignores = context.ignores.as_slice();
    let root = resolve_root(root);
    if full.is_empty() {
        return Err("full must name at least one file or folder".to_owned());
    }
    let gaps = source_gaps(lcov, raw_json, annotated, &root, exclusions, target)?;
    let mut refusals: Vec<String> = Vec::new();
    let mut checked: BTreeSet<String> = BTreeSet::new();
    for entry in full {
        let entry = entry.trim_end_matches('/');
        if entry.is_empty()
            || Path::new(entry).is_absolute()
            || Path::new(entry)
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            refusals.push(format!(
                "full entry {entry:?} is not a path inside the repository"
            ));
            continue;
        }
        let prefix = format!("{entry}/");
        let matched: Vec<&String> = gaps
            .files
            .iter()
            .filter(|file| file.as_str() == entry || file.starts_with(&prefix))
            .collect();
        if !context.defer_unmeasured {
            unmeasured_entry(&root, entry, &gaps.files, ignores, &mut refusals)?;
        }
        for file in matched {
            checked.insert(file.clone());
            let (lines, arms) = gaps.gaps[file.as_str()];
            if lines != 0 || arms != 0 {
                refusals.push(format!(
                    "{file}: {lines} uncovered lines, {arms} uncovered branch arms (required by full entry {entry})"
                ));
            }
        }
    }
    if !refusals.is_empty() {
        return Err(refusals.join("; "));
    }
    Ok(vec![format!(
        "paths: {} files fully covered",
        checked.len()
    )])
}
