//! The diff coverage gate.
//!
//! The gate starts from the uncovered lines and branch arms `source_gaps`
//! hands out as data (file and line number, exclusions already applied):
//! every such line, and every branch arm on a changed line, must be covered
//! when its line was added or changed since the base. The changed lines come
//! from `git diff --unified=0 --find-renames <base>` of the working tree,
//! restricted to the files the reports measure; a renamed file counts only
//! with its changed lines, and a measured source git does not track counts whole.
//! A base git cannot settle refuses: "cannot tell" is never "nothing
//! changed".

use super::{
    holds_no_code, is_production_source, resolve_root, source_gaps, unmeasured_source_message,
    Exclusion, GateContext, Target,
};
use std::ffi::OsStr;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::Path,
    process::Command,
};

/// Where the diff gate's base came from, named in its success line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BaseSource {
    Flag,
    PushBefore,
    MergeBase,
    FirstParent,
    FirstCommit,
    Rewind,
}

impl BaseSource {
    fn label(self) -> &'static str {
        match self {
            BaseSource::Flag => "--base",
            BaseSource::PushBefore => "CCID_PUSH_BEFORE",
            BaseSource::MergeBase => "merge base",
            BaseSource::FirstParent => "first parent",
            BaseSource::FirstCommit => "first commit",
            BaseSource::Rewind => "HEAD is behind the named commit, nothing new came in",
        }
    }
}

/// The base commit of the diff gate. A named base (`--base`, else
/// `CCID_PUSH_BEFORE`) is never replaced by a guess: an ancestor of `HEAD` is
/// the base, another commit that is there (a forced push) gives its merge base
/// with `HEAD`, an absent one refuses, and all zeros (a new branch) is the
/// merge base with the default branch. Only with nothing named: that merge
/// base, and when it is `HEAD` or there is none, the first parent; the very
/// first commit is judged whole. Nothing is fetched.
pub(crate) fn resolved_base(
    root: &Path,
    base: Option<&str>,
    env_value: Option<&str>,
    ignores: &[String],
) -> std::result::Result<(String, BaseSource), String> {
    let head = git_text(root, &["rev-parse", "--verify", "HEAD"])
        .ok_or_else(|| "Diff gate: no base: HEAD cannot be read in this repository".to_owned())?;
    let named = match base {
        Some(flag) => Some((flag.trim(), BaseSource::Flag)),
        None => env_value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| (value, BaseSource::PushBefore)),
    };
    let Some((named, source)) = named else {
        let merge_base = default_merge_base(root);
        let shallow = git_text(root, &["rev-parse", "--is-shallow-repository"]);
        if merge_base.is_none() && shallow.as_deref() != Some("false") {
            return Err(
                "Diff gate: no base: this shallow checkout has no merge base with a default branch, so only its tip \
                 could be seen; declare history = true on the check, or name a base with --base"
                    .to_owned(),
            );
        }
        return match merge_base {
            Some(found) if found != head => Ok((found, BaseSource::MergeBase)),
            _ => match git_text(root, &["rev-parse", "--verify", "--quiet", "HEAD^"]) {
                Some(parent) => Ok((parent, BaseSource::FirstParent)),
                None => first_commit(root),
            },
        };
    };
    let new_branch = !named.is_empty() && named.bytes().all(|byte| byte == b'0');
    let (found, source) = if new_branch {
        let found = default_merge_base(root).ok_or_else(|| {
            "Diff gate: no base: a new branch, and no merge base of HEAD with origin/HEAD or origin/main"
                .to_owned()
        })?;
        if found == head && !has_judgeable_change(root, ignores) {
            // The first commit of all has nothing before it to be the base.
            if git_text(root, &["rev-parse", "--verify", "--quiet", "HEAD^"]).is_none() {
                return first_commit(root);
            }
            return Err(
                "Diff gate: nothing to judge: a new branch whose HEAD the default branch already holds, which also \
                 is what the first push of the default branch looks like; push a commit, or name a base with --base"
                    .to_owned(),
            );
        }
        (found, BaseSource::MergeBase)
    } else {
        let object = format!("{named}^{{commit}}");
        let resolved = git_text(root, &["rev-parse", "--verify", "--quiet", &object])
            .filter(|hash| is_full_hash(hash))
            .ok_or_else(|| format!("Diff base {named:?} is not a commit of this repository"))?;
        let ancestor =
            git_output(root, &["merge-base", "--is-ancestor", &resolved, "HEAD"]).is_some();
        if ancestor {
            (resolved, source)
        } else {
            let found = git_text(root, &["merge-base", &resolved, "HEAD"]).ok_or_else(|| {
                format!("Diff gate: no base: {named:?} has no merge base with HEAD")
            })?;
            // HEAD behind the named commit: a rewound branch, judged against itself.
            if found == head {
                return Ok((head, BaseSource::Rewind));
            }
            (found, BaseSource::MergeBase)
        }
    };
    if found == head && !has_judgeable_change(root, ignores) {
        let by = match source {
            BaseSource::PushBefore => " (CCID_PUSH_BEFORE names HEAD)",
            _ => "",
        };
        return Err(format!(
            "Diff gate: nothing to judge: the base is HEAD itself{by}"
        ));
    }
    Ok((found, source))
}

/// The merge base of `HEAD` with `origin/HEAD`, else with `origin/main`.
fn default_merge_base(root: &Path) -> Option<String> {
    ["origin/HEAD", "origin/main"]
        .iter()
        .find_map(|reference| git_text(root, &["merge-base", "HEAD", reference]))
}

/// The empty tree, as the base of the very first commit. A shallow checkout
/// only looks like one and refuses.
fn first_commit(root: &Path) -> std::result::Result<(String, BaseSource), String> {
    git_text(root, &["rev-parse", "--is-shallow-repository"])
        .filter(|shallow| shallow == "false")
        .and_then(|_| git_text(root, &["hash-object", "-t", "tree", "/dev/null"]))
        .map(|tree| (tree, BaseSource::FirstCommit))
        .ok_or_else(|| "Diff gate: no base: HEAD has no parent to judge against".to_owned())
}

/// Whether judging against HEAD itself would see something: a production
/// source differs from HEAD or is untracked. Anything else (a lock file, a
/// text, a test) is nothing the gate looks at. An invalid ignore pattern
/// counts as a change: judging then refuses on the pattern itself instead of
/// passing as nothing changed.
fn has_judgeable_change(root: &Path, ignores: &[String]) -> bool {
    let production = |path: &str| is_production_source(root, path, ignores).unwrap_or(true);
    if let Some(bytes) = git_output(
        root,
        &[
            "diff",
            "--name-status",
            "-z",
            "--find-renames",
            "--relative",
            "HEAD",
        ],
    ) {
        match parse_name_status(&bytes) {
            Ok(entries) => {
                if entries
                    .iter()
                    .flat_map(|(_, paths)| paths)
                    .any(|path| production(path))
                {
                    return true;
                }
            }
            Err(_) => return true,
        }
    }
    git_output(root, &["ls-files", "--others", "--exclude-standard", "-z"]).is_some_and(|bytes| {
        bytes
            .split(|byte| *byte == 0)
            .filter(|raw| !raw.is_empty())
            .any(|raw| production(&String::from_utf8_lossy(raw)))
    })
}

pub(crate) fn is_run_output(rel: &str) -> bool {
    matches!(rel, "coverage.json" | "coverage.lcov" | "coverage.txt")
        || rel.starts_with(".ci/coverage-floor.")
}
/// Parse `git diff --name-status -z` completely: R and C take two paths,
/// every other status one. An unknown status refuses.
pub(crate) fn parse_name_status(
    bytes: &[u8],
) -> std::result::Result<Vec<(String, Vec<String>)>, String> {
    let mut out = Vec::new();
    let mut fields = bytes.split(|b| *b == 0);
    while let Some(status_raw) = fields.next() {
        if status_raw.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_raw).into_owned();
        let kind = status
            .chars()
            .next()
            .ok_or_else(|| "unknown status".to_owned())?;
        match kind {
            'R' | 'C' => {
                let old = fields
                    .next()
                    .ok_or_else(|| format!("truncated rename entry {status:?}"))?;
                let new = fields
                    .next()
                    .ok_or_else(|| format!("truncated rename entry {status:?}"))?;
                out.push((
                    status,
                    vec![
                        String::from_utf8_lossy(old).into_owned(),
                        String::from_utf8_lossy(new).into_owned(),
                    ],
                ));
            }
            'M' | 'A' | 'D' | 'T' | 'U' | 'X' | 'B' => {
                let path = fields
                    .next()
                    .ok_or_else(|| format!("truncated entry {status:?}"))?;
                out.push((status, vec![String::from_utf8_lossy(path).into_owned()]));
            }
            _ => return Err(format!("unknown git status {status:?}")),
        }
    }
    Ok(out)
}

fn is_full_hash(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Run git in `root` with a clean, ambient-free environment. `None` when git
/// is absent or the call fails.
pub(crate) fn git_output(root: &Path, arguments: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn git_text(root: &Path, arguments: &[&str]) -> Option<String> {
    git_output(root, arguments).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
}

/// Renames between `base` and the working tree, as `(old, new)` pairs.
/// Only status `R` is a move; a copy leaves the original file in place.
pub(crate) fn renames_from_base(root: &Path, base: &str) -> Option<Vec<(String, String)>> {
    let bytes = git_output(
        root,
        &[
            "-c",
            "diff.renames=true",
            "diff",
            "--find-renames",
            "--name-status",
            "-z",
            "--relative",
            base,
        ],
    )?;
    let entries = parse_name_status(&bytes).ok()?;
    Some(
        entries
            .into_iter()
            .filter_map(|(status, paths)| {
                if status.starts_with('R') && paths.len() == 2 {
                    Some((paths[0].clone(), paths[1].clone()))
                } else {
                    None
                }
            })
            .collect(),
    )
}

/// The moves of one run: `resolved_base` once, with the flag and environment
/// the context carries. `Err` is the refusal `resolved_base` gave, plus the
/// note that moves are then unknown.
pub(crate) fn floor_moves(
    root: &Path,
    context: &GateContext,
) -> std::result::Result<Vec<(String, String)>, String> {
    let env_value = context
        .environment
        .get(OsStr::new("CCID_PUSH_BEFORE"))
        .map(|v| v.to_string_lossy().into_owned());
    let ignores = context.ignores.as_slice();
    match resolved_base(root, context.base.as_deref(), env_value.as_deref(), ignores) {
        Ok((base, source)) if source != BaseSource::FirstCommit => {
            Ok(renames_from_base(root, &base).unwrap_or_default())
        }
        other => {
            let reason = other
                .err()
                .unwrap_or_else(|| "Diff gate: no base: HEAD has no parent".to_owned());
            // A clean tree has no HEAD-to-working-tree moves to find, and a
            // base of HEAD itself names exactly that range.
            if has_judgeable_change(root, ignores) {
                if let Some(head) = git_text(root, &["rev-parse", "--verify", "HEAD"]) {
                    return Ok(renames_from_base(root, &head).unwrap_or_default());
                }
            }
            Err(format!("{reason}; no base was found to look for a move"))
        }
    }
}

/// Changed lines per measured file, from `git diff --unified=0
/// --find-renames <base>` of the working tree, plus every line of a measured
/// source git does not track. Paths are relative to `root`, also when it is a
/// folder of a larger repository. An unparseable diff refuses.
pub(crate) fn changed_lines(
    root: &Path,
    base: &str,
    measured: &BTreeSet<String>,
    context: &GateContext,
) -> Result<BTreeMap<String, BTreeSet<u64>>, String> {
    let ignores = context.ignores.as_slice();
    // Validate the patterns once: an invalid one refuses here instead of
    // being swallowed wherever a candidate is tested.
    for pattern in ignores {
        crate::coverage::validate_ignore_pattern(pattern)?;
    }
    let arguments = [
        "-c",
        "core.quotePath=false",
        "-c",
        "diff.renames=true",
        "-c",
        "diff.interHunkContext=0",
        "diff",
        "--unified=0",
        "--find-renames",
        "--relative",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        // Neither an attribute nor a NUL byte makes a source binary and unjudged.
        "--text",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        base,
        // Only what the gate judges: nothing else is dumped as text.
        "--",
        "*.rs",
    ];
    let bytes = git_output(root, &arguments).ok_or_else(|| {
        format!(
            "Diff gate: git diff against base {} failed or git is absent",
            short(base)
        )
    })?;
    let mut changed = parse_changed(&String::from_utf8_lossy(&bytes))
        .ok_or_else(|| "Diff gate: the git diff output does not parse".to_owned())?;
    let tracked = git_output(root, &["ls-files", "-z"])
        .ok_or_else(|| "Diff gate: git ls-files failed".to_owned())?;
    let tracked: BTreeSet<&[u8]> = tracked.split(|byte| *byte == 0).collect();
    for file in measured {
        if !tracked.contains(file.as_bytes()) {
            let text = std::fs::read(root.join(file))
                .map_err(|error| format!("Diff gate: {file}: {error}"))?;
            let lines = text.split(|byte| *byte == b'\n').count() as u64;
            changed.insert(file.clone(), (1..=lines).collect());
        }
    }
    changed.retain(|file, _| measured.contains(file));
    // Every new path of the name-status list is a candidate, hunks or not:
    // a file moved unchanged (100 %) from a non-production path into a
    // production one counts as new, every line. A rename reading that
    // fails refuses instead of being read as no moves.
    let moves = renames_from_base(root, base).ok_or_else(|| {
        format!(
            "Diff gate: the renames against base {} cannot be read",
            short(base)
        )
    })?;
    for (old, new) in &moves {
        let old_is_production = is_production_source(root, old, ignores)?;
        let new_is_production = is_production_source(root, new, ignores)?;
        if new_is_production && !old_is_production && measured.contains(new) {
            let text = std::fs::read(root.join(new))
                .map_err(|error| format!("Diff gate: {new}: {error}"))?;
            let lines = text.split(|byte| *byte == b'\n').count() as u64;
            changed.insert(new.clone(), (1..=lines).collect());
        }
    }
    if !context.defer_unmeasured {
        refuse_unmeasured(root, base, measured, ignores)?;
    }
    Ok(changed)
}

/// Refuse the changed, moved and untracked production sources that hold code
/// and are not among `measured`: the files of one execution for a standalone
/// command, of every execution for a run.
pub(crate) fn refuse_unmeasured(
    root: &Path,
    base: &str,
    measured: &BTreeSet<String>,
    ignores: &[String],
) -> Result<(), String> {
    let bytes = git_output(
        root,
        &[
            "-c",
            "diff.renames=true",
            "diff",
            "--find-renames",
            "--name-status",
            "-z",
            "--relative",
            base,
        ],
    )
    .ok_or_else(|| format!("Diff gate: git diff against base {} failed", short(base)))?;
    let entries = parse_name_status(&bytes)?;
    let untracked = git_output(root, &["ls-files", "--others", "--exclude-standard", "-z"])
        .ok_or_else(|| "Diff gate: git ls-files --others failed".to_owned())?;
    // The new path of every entry, hunks or not.
    let mut candidates: BTreeSet<String> = entries
        .into_iter()
        .filter(|(status, _)| !status.starts_with('D'))
        .filter_map(|(_, mut paths)| paths.pop())
        .collect();
    candidates.extend(
        untracked
            .split(|b| *b == 0)
            .filter(|raw| !raw.is_empty())
            .map(|raw| String::from_utf8_lossy(raw).into_owned())
            .filter(|rel| !is_run_output(rel)),
    );
    let mut refusals: Vec<String> = Vec::new();
    for file in &candidates {
        if !measured.contains(file)
            && is_production_source(root, file, ignores)?
            && !holds_no_code(root, file)
        {
            refusals.push(unmeasured_source_message(file));
        }
    }
    if refusals.is_empty() {
        Ok(())
    } else {
        Err(refusals.join("; "))
    }
}

/// The added lines per file of one `git diff --unified=0` output; `None` when
/// it does not parse, so a diff the gate cannot read is never taken for
/// "nothing changed". The lines of a hunk are counted off by its header: a
/// changed line may itself look like a header.
pub(crate) fn parse_changed(text: &str) -> Option<BTreeMap<String, BTreeSet<u64>>> {
    let mut changed: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut file: Option<String> = None;
    let mut skip_hunks = false;
    let mut lines = text.split('\n');
    while let Some(line) = lines.next() {
        if line.starts_with("diff --git ") {
            file = None;
            skip_hunks = false;
        } else if let Some(path) = line.strip_prefix("+++ ") {
            let raw = path.strip_suffix('\t').unwrap_or(path);
            if is_quoted_path(raw) {
                // Refuse only a quoted path that is a Rust source; skip any
                // other file together with its hunks by ignoring entries.
                let inner = raw.trim_start_matches('"').trim_end_matches('"');
                if inner.ends_with(".rs") {
                    return None;
                }
                file = None;
                skip_hunks = true;
            } else if raw == "/dev/null" {
                file = None;
            } else {
                file = Some(raw.strip_prefix("b/")?.to_owned());
                skip_hunks = false;
            }
        } else if line.starts_with("@@") {
            let (removed, added) = parse_hunk(line)?;
            let f = file.clone();
            for _ in 0..removed + (added.end - added.start) {
                let content = lines.next()?;
                if !content.starts_with(['-', '+']) {
                    return None;
                }
                let mut ahead = lines.clone();
                if ahead.next().is_some_and(|next| next.starts_with('\\')) {
                    lines = ahead;
                }
            }
            if skip_hunks {
                continue;
            }
            if let Some(f) = f {
                changed.entry(f).or_default().extend(added);
            }
        }
    }
    Some(changed)
}

fn is_quoted_path(raw: &str) -> bool {
    raw.starts_with('"')
        || raw.contains('"')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control())
}

/// How many lines a `@@ -a[,b] +c[,d] @@` header removes, and the numbers of
/// those it adds (none for `+c,0`).
fn parse_hunk(line: &str) -> Option<(u64, Range<u64>)> {
    let (header, _) = line.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = header.split_once(" +")?;
    let range = |text: &str| -> Option<(u64, u64)> {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let (_, removed) = range(old)?;
    let (start, count) = range(new)?;
    Some((removed, start..start.checked_add(count)?))
}

fn short(base: &str) -> &str {
    &base[..base.len().min(12)]
}

/// Judge the diff gate over one execution. `Ok` carries the line to print;
/// a refusal names each file with its uncovered changed lines, sorted,
/// without repeating a line that has several arms.
pub fn diff(
    lcov: &str,
    raw_json: &serde_json::Value,
    annotated: &str,
    root: &Path,
    exclusions: &[Exclusion],
    target: Target,
    context: &GateContext,
) -> std::result::Result<Vec<String>, String> {
    let environment = &context.environment;
    let base = context.base.as_deref();
    let root = resolve_root(root);
    let gaps = source_gaps(lcov, raw_json, annotated, &root, exclusions, target)?;
    let env_value = environment
        .get(OsStr::new("CCID_PUSH_BEFORE"))
        .map(|v| v.to_string_lossy().into_owned());
    let (base, source) = resolved_base(&root, base, env_value.as_deref(), &context.ignores)?;
    let changed = changed_lines(&root, &base, &gaps.files, context)?;
    let on_changed =
        |file: &str, line: u64| changed.get(file).is_some_and(|lines| lines.contains(&line));
    let judged_lines = gaps
        .emitted_lines
        .iter()
        .filter(|(file, line)| on_changed(file, *line))
        .count();
    let judged_arms = gaps
        .emitted_arms
        .iter()
        .filter(|(file, line, _, _)| on_changed(file, *line))
        .count();
    let mut uncovered: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for (file, line) in &gaps.gap_lines {
        if on_changed(file, *line) {
            uncovered.entry(file.clone()).or_default().insert(*line);
        }
    }
    for (file, line, _, _) in &gaps.gap_arms {
        if on_changed(file, *line) {
            uncovered.entry(file.clone()).or_default().insert(*line);
        }
    }
    if !uncovered.is_empty() {
        let refusals: Vec<String> = uncovered
            .iter()
            .map(|(file, lines)| {
                let shown: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
                format!("{file}: uncovered changed lines {}", shown.join(", "))
            })
            .collect();
        return Err(refusals.join("; "));
    }
    Ok(vec![format!(
        "diff: base {} ({}) ({} changed lines, {} changed branch arms judged)",
        short(&base),
        source.label(),
        judged_lines,
        judged_arms,
    )])
}
