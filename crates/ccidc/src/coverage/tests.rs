//! Ports of the four Python gate test files, plus decision-table coverage.
use super::*;
use std::fs;

const ROOT: &str = "/tmp/policy-coverage-fixture";

fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

fn raw() -> serde_json::Value {
    serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{ROOT}/src/lib.rs"),
            "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
            "summary": {
                "lines": {"count": 2, "covered": 2},
                "branches": {"count": 2, "covered": 2},
            },
        }]}],
    })
}

fn lcov() -> String {
    format!(
        "SF:{ROOT}/src/lib.rs\nDA:1,3\nDA:2,1\nLF:2\nLH:2\n\
         BRDA:1,0,0,2\nBRDA:1,0,1,1\nBRF:2\nBRH:2\nend_of_record\n"
    )
}

fn text() -> String {
    format!("{ROOT}/src/lib.rs:\n 1| 3|source\n 2| 1|source\n")
}

fn bare(
    lcov: &str,
    raw: &serde_json::Value,
    annotated: &str,
) -> std::result::Result<Report, String> {
    gate(lcov, raw, annotated, &root(), &[], Target::Native)
}

fn refused(result: &std::result::Result<Report, String>) -> String {
    result.as_ref().expect_err("gate must refuse").clone()
}

// clbs:.github/test-source-coverage.py

#[test]
fn clbs_complete_source_coverage() {
    let report = bare(&lcov(), &raw(), &text()).expect("complete coverage passes");
    assert_eq!(report.output, ["lines: 2/2", "branches: 2/2"]);
}

#[test]
fn clbs_merged_generic_source_is_not_instantiation_coverage() {
    let mut raw = raw();
    let file = &mut raw["data"][0]["files"][0];
    let arm = file["branches"][0].clone();
    file["branches"]
        .as_array_mut()
        .expect("branches array")
        .push(arm);
    file["summary"]["lines"] = serde_json::json!({"count": 3, "covered": 2});
    file["summary"]["branches"] = serde_json::json!({"count": 4, "covered": 3});
    let report = lcov()
        .replace("LF:2", "LF:3")
        .replace("BRF:2", "BRF:4")
        .replace("BRH:2", "BRH:3");
    let outcome = bare(&report, &raw, &text());
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[test]
fn clbs_no_instrumentable_branches() {
    let value: String = lcov()
        .split('\n')
        .filter(|row| !row.starts_with("BR"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut raw = raw();
    raw["data"][0]["files"][0]["summary"]["branches"] =
        serde_json::json!({"count": 0, "covered": 0});
    raw["data"][0]["files"][0]["branches"] = serde_json::json!([]);
    assert!(bare(&value, &raw, &text()).is_ok());
}

#[test]
fn clbs_refuses_missing_malformed_or_uncovered_records() {
    let base = lcov();
    let bad = [
        String::new(),
        base.replace("DA:2,1\n", ""),
        base.replace("DA:2,1", "DA:2,0"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,0"),
        base.replace("BRDA:1,0,1,1\n", ""),
        base.replace("DA:2,1", "DA:2,0").replace("LH:2", "LH:1"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,0")
            .replace("BRH:2", "BRH:1"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,-")
            .replace("BRH:2", "BRH:1"),
        base.replace("DA:1,3", "DA:1,-1"),
        base.replace("BRDA:1,0,0,2", "BRDA:1,0,0,-2"),
        base.replace("DA:1,3", "DA:1,3\nDA:1,3"),
        base.replace("BRDA:1,0,0,2", "BRDA:1,0,0,2\nBRDA:1,0,0,2"),
        base.replace("LF:2", "LF:3"),
        base.replace("BRH:2", "BRH:1"),
        base.replace("LF:2", "LF:2\nLF:2"),
        base.replace("end_of_record\n", ""),
        base.clone() + &base,
        base.replace("/src/lib.rs", "/tests/lib.rs"),
        base.replace("/src/lib.rs", "/../outside.rs"),
        base.replace("DA:1,3", "DA:0,3"),
        base.clone() + "DA:4,1\n",
        base.replace("LF:2\n", ""),
        base.replace("BRF:2\n", ""),
    ];
    assert_eq!(bad.len(), 23);
    for (index, report) in bad.iter().enumerate() {
        assert!(
            bare(report, &raw(), &text()).is_err(),
            "case {index} must refuse"
        );
    }
}

#[test]
fn clbs_companion_inventory_cannot_be_missing_or_truncated() {
    let mut raw = raw();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(serde_json::json!({
            "filename": format!("{ROOT}/src/missing.rs"),
            "branches": [],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 2, "covered": 2}},
        }));
    for report in [
        serde_json::json!({}),
        serde_json::json!({"type": "other", "data": []}),
        raw,
    ] {
        assert!(bare(&lcov(), &report, &text()).is_err());
    }
}

#[test]
fn clbs_upstream_single_file_report_omits_heading() {
    let heading_free = text().split_once('\n').expect("heading line").1.to_owned();
    assert!(bare(&lcov(), &raw(), &heading_free).is_ok());
}

#[test]
fn clbs_duplicate_raw_source_refused() {
    let mut raw = raw();
    let copy = raw["data"][0]["files"][0].clone();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(copy);
    assert!(bare(&lcov(), &raw, &text()).is_err());
}

#[test]
fn clbs_annotated_inventory_and_hit_consistency() {
    let base = text();
    for report in [
        String::new(),
        base.clone() + &base,
        base.replace(" 2| 1|source\n", ""),
        base.replace("2| 1|", "2| 0|"),
    ] {
        assert!(bare(&lcov(), &raw(), &report).is_err());
    }
}

// cgts:.github/test-source-coverage.py, GateTests (same algorithm as clbs)

#[test]
fn cgts_complete_source_coverage() {
    assert!(bare(&lcov(), &raw(), &text()).is_ok());
}

#[test]
fn cgts_merged_generic_source_is_not_instantiation_coverage() {
    let mut raw = raw();
    let file = &mut raw["data"][0]["files"][0];
    let arm = file["branches"][0].clone();
    file["branches"]
        .as_array_mut()
        .expect("branches array")
        .push(arm);
    file["summary"]["lines"] = serde_json::json!({"count": 3, "covered": 2});
    file["summary"]["branches"] = serde_json::json!({"count": 4, "covered": 3});
    let report = lcov()
        .replace("LF:2", "LF:3")
        .replace("BRF:2", "BRF:4")
        .replace("BRH:2", "BRH:3");
    let outcome = bare(&report, &raw, &text());
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[test]
fn cgts_no_instrumentable_branches() {
    let value: String = lcov()
        .split('\n')
        .filter(|row| !row.starts_with("BR"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut raw = raw();
    raw["data"][0]["files"][0]["summary"]["branches"] =
        serde_json::json!({"count": 0, "covered": 0});
    raw["data"][0]["files"][0]["branches"] = serde_json::json!([]);
    assert!(bare(&value, &raw, &text()).is_ok());
}

#[test]
fn cgts_refuses_missing_malformed_or_uncovered_records() {
    let base = lcov();
    let bad = [
        String::new(),
        base.replace("DA:2,1\n", ""),
        base.replace("DA:2,1", "DA:2,0"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,0"),
        base.replace("BRDA:1,0,1,1\n", ""),
        base.replace("DA:2,1", "DA:2,0").replace("LH:2", "LH:1"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,0")
            .replace("BRH:2", "BRH:1"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,-")
            .replace("BRH:2", "BRH:1"),
        base.replace("DA:1,3", "DA:1,-1"),
        base.replace("BRDA:1,0,0,2", "BRDA:1,0,0,-2"),
        base.replace("DA:1,3", "DA:1,3\nDA:1,3"),
        base.replace("BRDA:1,0,0,2", "BRDA:1,0,0,2\nBRDA:1,0,0,2"),
        base.replace("LF:2", "LF:3"),
        base.replace("BRH:2", "BRH:1"),
        base.replace("LF:2", "LF:2\nLF:2"),
        base.replace("end_of_record\n", ""),
        base.clone() + &base,
        base.replace("/src/lib.rs", "/tests/lib.rs"),
        base.replace("/src/lib.rs", "/../outside.rs"),
        base.replace("DA:1,3", "DA:0,3"),
        base.clone() + "DA:4,1\n",
        base.replace("LF:2\n", ""),
        base.replace("BRF:2\n", ""),
    ];
    for (index, report) in bad.iter().enumerate() {
        assert!(
            bare(report, &raw(), &text()).is_err(),
            "case {index} must refuse"
        );
    }
}

#[test]
fn cgts_companion_inventory_cannot_be_missing_or_truncated() {
    let mut raw = raw();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(serde_json::json!({
            "filename": format!("{ROOT}/src/missing.rs"),
            "branches": [],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 2, "covered": 2}},
        }));
    for report in [
        serde_json::json!({}),
        serde_json::json!({"type": "other", "data": []}),
        raw,
    ] {
        assert!(bare(&lcov(), &report, &text()).is_err());
    }
}

#[test]
fn cgts_upstream_single_file_report_omits_heading() {
    let heading_free = text().split_once('\n').expect("heading line").1.to_owned();
    assert!(bare(&lcov(), &raw(), &heading_free).is_ok());
}

#[test]
fn cgts_duplicate_raw_source_refused() {
    let mut raw = raw();
    let copy = raw["data"][0]["files"][0].clone();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(copy);
    assert!(bare(&lcov(), &raw, &text()).is_err());
}

#[test]
fn cgts_annotated_inventory_and_hit_consistency() {
    let base = text();
    for report in [
        String::new(),
        base.clone() + &base,
        base.replace(" 2| 1|source\n", ""),
        base.replace("2| 1|", "2| 0|"),
    ] {
        assert!(bare(&lcov(), &raw(), &report).is_err());
    }
}

// cgts ExceptionTests: real repository roots with pinned sources.

struct ExceptionFixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    lcov: String,
    raw: serde_json::Value,
    text: String,
}

fn exception_fixture() -> ExceptionFixture {
    let directory = tempfile::tempdir().expect("fixture directory");
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("src")).expect("fixture src");
    fs::write(root.join("src/lib.rs"), "predicate\nmapper\n").expect("fixture source");
    let lcov = format!(
        "SF:{}/src/lib.rs\nDA:1,3\nDA:2,1\nLF:2\nLH:2\n\
         BRDA:1,0,0,2\nBRDA:1,0,1,0\nBRF:2\nBRH:1\nend_of_record\n",
        root.display()
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", root.display()),
            "branches": [[1, 1, 1, 2, 2, 0, 0, 0, 4]],
            "summary": {
                "lines": {"count": 2, "covered": 2},
                "branches": {"count": 2, "covered": 1},
            },
        }]}],
    });
    let text = format!(
        "{}/src/lib.rs:\n 1| 3|source\n 2| 1|source\n",
        root.display()
    );
    ExceptionFixture {
        _directory: directory,
        root,
        lcov,
        raw,
        text,
    }
}

fn branch_table(block: i64, id: toml::Value) -> toml::Value {
    let mut table = toml::map::Map::new();
    table.insert("block".to_owned(), toml::Value::Integer(block));
    table.insert("id".to_owned(), id);
    toml::Value::Table(table)
}

fn source_map(entries: &[(&str, &str)]) -> toml::Value {
    let mut table = toml::map::Map::new();
    for (name, digest) in entries {
        table.insert(
            (*name).to_owned(),
            toml::Value::String((*digest).to_owned()),
        );
    }
    toml::Value::Table(table)
}

fn branch_exclusion(fixture: &ExceptionFixture) -> Exclusion {
    let bytes = fs::read(fixture.root.join("src/lib.rs")).expect("fixture source");
    let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
    Exclusion {
        file: "src/lib.rs".to_owned(),
        line: 1,
        source: Some("predicate".to_owned()),
        context: None,
        reason: "Fixture invariant".to_owned(),
        evidence: Some("Fixture evidence only".to_owned()),
        targets: vec!["native".to_owned()],
        branch: Some(branch_table(0, toml::Value::Integer(1))),
        evidence_sources: Some(source_map(&[("src/lib.rs", &digest)])),
        evidence_packages: None,
        evidence_locked: None,
    }
}

fn exception_check(
    fixture: &ExceptionFixture,
    entries: &[Exclusion],
    target: Target,
) -> std::result::Result<Report, String> {
    gate(
        &fixture.lcov,
        &fixture.raw,
        &fixture.text,
        &fixture.root,
        entries,
        target,
    )
}

#[test]
fn cgts_exact_unreachable_branch_keeps_the_other_arm_and_all_inventories() {
    let mut changed = exception_fixture();
    let entry = branch_exclusion(&changed);
    let report =
        exception_check(&changed, &[entry], Target::Native).expect("branch exclusion passes");
    assert!(report
        .output
        .iter()
        .any(|line| line.starts_with("Excluded branch: src/lib.rs:1:0:1")));
    changed.lcov = changed.lcov.replace("BRDA:1,0,0,2\n", "");
    let entry = branch_exclusion(&changed);
    assert!(exception_check(&changed, &[entry], Target::Native).is_err());
}

#[test]
fn cgts_refuses_executed_missing_duplicate_or_unpinned_branch() {
    let fixture = exception_fixture();
    let entry = branch_exclusion(&fixture);
    // Exercised arm, absent arm, negative and boolean coordinates, a branch
    // arm without both coordinates, a missing source hash, an empty reason.
    let mut variants: Vec<Exclusion> = Vec::new();
    let mut exercised = branch_exclusion(&fixture);
    exercised.branch = Some(branch_table(0, toml::Value::Integer(0)));
    variants.push(exercised);
    let mut absent = branch_exclusion(&fixture);
    absent.branch = Some(branch_table(1, toml::Value::Integer(1)));
    variants.push(absent);
    let mut negative = branch_exclusion(&fixture);
    negative.branch = Some(branch_table(0, toml::Value::Integer(-1)));
    variants.push(negative);
    let mut boolean = branch_exclusion(&fixture);
    boolean.branch = Some(branch_table(0, toml::Value::Boolean(true)));
    variants.push(boolean);
    let mut partial = branch_exclusion(&fixture);
    let mut table = toml::map::Map::new();
    table.insert("block".to_owned(), toml::Value::Integer(0));
    partial.branch = Some(toml::Value::Table(table));
    variants.push(partial);
    let mut unpinned = branch_exclusion(&fixture);
    unpinned.evidence_sources = Some(source_map(&[]));
    variants.push(unpinned);
    let mut unreasoned = branch_exclusion(&fixture);
    unreasoned.reason = String::new();
    variants.push(unreasoned);
    let mut moved = branch_exclusion(&fixture);
    moved.source = Some("changed".to_owned());
    variants.push(moved);
    let mut zero = branch_exclusion(&fixture);
    zero.line = 0;
    variants.push(zero);
    for (index, variant) in variants.iter().enumerate() {
        assert!(
            exception_check(&fixture, std::slice::from_ref(variant), Target::Native).is_err(),
            "variant {index} must refuse"
        );
    }
    // The legacy `evidence` field is optional now: an empty evidence string
    // passes where the script refused it.
    let mut no_evidence = branch_exclusion(&fixture);
    no_evidence.evidence = Some(String::new());
    assert!(exception_check(&fixture, &[no_evidence], Target::Native).is_ok());
    // A duplicated branch exclusion refuses.
    assert!(exception_check(&fixture, &[entry.clone(), entry], Target::Native).is_err());
}

#[test]
fn cgts_line_bool_is_not_a_line_at_manifest_level() {
    let parsed: std::result::Result<ManifestFile, _> = toml::from_str(
        "[[coverage.exclusions]]\nfile = \"src/lib.rs\"\nline = true\nsource = \"x\"\nreason = \"y\"\n",
    );
    assert!(parsed.is_err(), "a boolean line is no valid manifest");
}

#[test]
fn cgts_invariant_source_change_elsewhere_invalidates_exception() {
    let fixture = exception_fixture();
    let entry = branch_exclusion(&fixture);
    fs::write(
        fixture.root.join("src/lib.rs"),
        "predicate\nchanged earlier validation\n",
    )
    .expect("rewrite fixture source");
    // The pinned hash no longer matches the rewritten file.
    assert!(exception_check(&fixture, &[entry], Target::Native).is_err());
}

#[test]
fn cgts_wrong_target_cannot_hide_a_missing_arm() {
    let fixture = exception_fixture();
    let mut entry = branch_exclusion(&fixture);
    entry.targets = vec!["wasm".to_owned()];
    assert!(exception_check(&fixture, &[entry], Target::Native).is_err());
}

#[test]
fn cgts_line_exception_cannot_hide_a_branch_or_executed_line() {
    let fixture = exception_fixture();
    let mut line = branch_exclusion(&fixture);
    line.branch = None;
    line.evidence_sources = None;
    assert!(exception_check(&fixture, &[line], Target::Native).is_err());
    let mut fixture = exception_fixture();
    fixture.lcov = fixture
        .lcov
        .replace("DA:2,1", "DA:2,0")
        .replace("LH:2", "LH:1");
    fixture.raw["data"][0]["files"][0]["summary"]["lines"]["covered"] = serde_json::json!(1);
    fixture.text = fixture.text.replace("2| 1|", "2| 0|");
    let branch = branch_exclusion(&fixture);
    let mut second = branch_exclusion(&fixture);
    second.line = 2;
    second.source = Some("mapper".to_owned());
    second.branch = None;
    second.evidence_sources = None;
    let report = exception_check(&fixture, &[branch, second], Target::Native)
        .expect("line exclusion passes");
    assert!(report
        .output
        .iter()
        .any(|line| line.starts_with("Excluded line: src/lib.rs:2")));
    let mut broken = exception_fixture();
    broken.lcov = fixture.lcov.clone();
    broken.raw = fixture.raw.clone();
    broken.text = fixture.text.replace(" 2| 0|source\n", "");
    let branch = branch_exclusion(&broken);
    let mut second = branch_exclusion(&broken);
    second.line = 2;
    second.source = Some("mapper".to_owned());
    second.branch = None;
    second.evidence_sources = None;
    assert!(exception_check(&broken, &[branch, second], Target::Native).is_err());
}

#[test]
fn cgts_unreachable_condition_requires_all_source_bound_arms() {
    let mut fixture = exception_fixture();
    fixture.lcov = fixture
        .lcov
        .replace("DA:1,3", "DA:1,0")
        .replace("LH:2", "LH:1")
        .replace("BRDA:1,0,0,2", "BRDA:1,0,0,0")
        .replace("BRH:1", "BRH:0");
    let file = &mut fixture.raw["data"][0]["files"][0];
    file["summary"]["lines"]["covered"] = serde_json::json!(1);
    file["summary"]["branches"]["covered"] = serde_json::json!(0);
    file["branches"][0][4] = serde_json::json!(0);
    fixture.text = fixture.text.replace("1| 3|", "1| 0|");
    let branch = branch_exclusion(&fixture);
    let mut line = branch_exclusion(&fixture);
    line.branch = None;
    line.evidence_sources = None;
    let mut first = branch_exclusion(&fixture);
    first.branch = Some(branch_table(0, toml::Value::Integer(0)));
    for entries in [
        vec![line.clone()],
        vec![line.clone(), first.clone()],
        vec![line.clone(), branch.clone()],
    ] {
        assert!(exception_check(&fixture, &entries, Target::Native).is_err());
    }
    let report = exception_check(&fixture, &[line, first, branch], Target::Native)
        .expect("line plus both arms passes");
    assert!(report
        .output
        .iter()
        .any(|row| row.starts_with("Excluded line: src/lib.rs:1")));
    let mut dropped = exception_fixture();
    dropped.lcov = fixture.lcov.replace("BRDA:1,0,0,0\n", "");
    dropped.raw = fixture.raw.clone();
    dropped.text = fixture.text.clone();
    let branch = branch_exclusion(&dropped);
    let mut line = branch_exclusion(&dropped);
    line.branch = None;
    line.evidence_sources = None;
    let mut first = branch_exclusion(&dropped);
    first.branch = Some(branch_table(0, toml::Value::Integer(0)));
    assert!(exception_check(&dropped, &[line, first, branch], Target::Native).is_err());
}

fn proof_lock(root: &Path, source: &str) -> String {
    let text =
        format!("[[package]]\nname = \"proof\"\nversion = \"0.0.0\"\nsource = \"{source}\"\n");
    fs::write(root.join("Cargo.lock"), &text).expect("fixture lock");
    text
}

fn proof_entry(fixture: &ExceptionFixture, source: &str) -> Exclusion {
    let mut packages = toml::map::Map::new();
    let mut identity = toml::map::Map::new();
    identity.insert(
        "version".to_owned(),
        toml::Value::String("0.0.0".to_owned()),
    );
    identity.insert("source".to_owned(), toml::Value::String(source.to_owned()));
    packages.insert("proof".to_owned(), toml::Value::Table(identity));
    let mut entry = branch_exclusion(fixture);
    entry.evidence_packages = Some(toml::Value::Table(packages));
    entry
}

#[test]
fn cgts_exact_proof_dependency_ignores_unrelated_packages() {
    let fixture = exception_fixture();
    let source = "git+https://forge.example/org/proof?branch=main#".to_owned() + &"a".repeat(40);
    let entry = proof_entry(&fixture, &source);
    let text = proof_lock(&fixture.root, &source);
    assert!(exception_check(&fixture, std::slice::from_ref(&entry), Target::Native).is_ok());
    fs::write(
        fixture.root.join("Cargo.lock"),
        text.clone() + "\n[[package]]\nname = \"other\"\nversion = \"2\"\n",
    )
    .expect("extend fixture lock");
    assert!(exception_check(&fixture, &[entry], Target::Native).is_ok());
    fs::write(
        fixture.root.join("Cargo.lock"),
        text.replace(&"a".repeat(40), &"b".repeat(40)),
    )
    .expect("rotate fixture lock");
    assert!(exception_check(&fixture, &[proof_entry(&fixture, &source)], Target::Native).is_err());
}

#[test]
fn cgts_proof_dependency_refuses_missing_duplicate_or_wrong_version() {
    let fixture = exception_fixture();
    let source = "git+https://forge.example/org/proof?branch=main#".to_owned() + &"a".repeat(40);
    let entry = proof_entry(&fixture, &source);
    let text = proof_lock(&fixture.root, &source);
    for changed in [
        "[[package]]\nname=\"other\"\n".to_owned(),
        text.clone() + &text,
        text.replace("0.0.0", "1.0.0"),
    ] {
        fs::write(fixture.root.join("Cargo.lock"), &changed).expect("rewrite fixture lock");
        assert!(
            exception_check(&fixture, std::slice::from_ref(&entry), Target::Native).is_err(),
            "lock {changed:?} must refuse"
        );
    }
}

#[test]
fn cgts_proof_dependency_refuses_weak_or_malformed_identity() {
    let fixture = exception_fixture();
    let source = "git+https://forge.example/org/proof?branch=main#".to_owned() + &"a".repeat(40);
    proof_lock(&fixture.root, &source);
    // A non-table inventory, an empty identity and an identity without both
    // exact fields refuse.
    let mut empty_identity = toml::map::Map::new();
    empty_identity.insert(
        "proof".to_owned(),
        toml::Value::Table(toml::map::Map::new()),
    );
    for value in [
        toml::Value::Array(vec![]),
        toml::Value::Table(empty_identity),
    ] {
        let mut variant = proof_entry(&fixture, &source);
        variant.evidence_packages = Some(value);
        assert!(exception_check(&fixture, &[variant], Target::Native).is_err());
    }
    for (version, identity_source) in [
        (
            toml::Value::String("0.0.0".to_owned()),
            toml::Value::String("branch=main".to_owned()),
        ),
        (
            toml::Value::Boolean(true),
            toml::Value::String("a".repeat(40)),
        ),
    ] {
        let mut table = toml::map::Map::new();
        let mut identity = toml::map::Map::new();
        identity.insert("version".to_owned(), version);
        identity.insert("source".to_owned(), identity_source);
        table.insert("proof".to_owned(), toml::Value::Table(identity));
        let mut variant = proof_entry(&fixture, &source);
        variant.evidence_packages = Some(toml::Value::Table(table));
        assert!(exception_check(&fixture, &[variant], Target::Native).is_err());
    }
}

// cbcn:.github/test-check-source-coverage.py (context exclusions, nine cases)

struct ContextFixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    lcov: String,
    raw: serde_json::Value,
    annotated: String,
}

fn context_fixture() -> ContextFixture {
    let directory = tempfile::tempdir().expect("fixture directory");
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("src")).expect("fixture src");
    fs::create_dir_all(root.join("docs")).expect("fixture docs");
    fs::write(root.join("src/lib.rs"), "first\ndefensive mapping\nthird\n")
        .expect("fixture source");
    let lcov = format!(
        "SF:{}/src/lib.rs\nDA:1,1\nDA:2,0\nLF:2\nLH:1\nBRF:0\nBRH:0\nend_of_record\n",
        root.display()
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", root.display()),
            "branches": [],
            "summary": {"lines": {"count": 2, "covered": 1}, "branches": {"count": 0, "covered": 0}},
        }]}],
    });
    let annotated = format!(
        "{}/src/lib.rs:\n1| 1| first\n2| 0| defensive mapping\n",
        root.display()
    );
    ContextFixture {
        _directory: directory,
        root,
        lcov,
        raw,
        annotated,
    }
}

fn context_exclusion() -> Exclusion {
    Exclusion {
        file: "src/lib.rs".to_owned(),
        line: 2,
        source: None,
        context: Some(vec![
            "first".to_owned(),
            "defensive mapping".to_owned(),
            "third".to_owned(),
        ]),
        reason: "Concrete infallible serialization".to_owned(),
        evidence: None,
        targets: vec!["native".to_owned()],
        branch: None,
        evidence_sources: None,
        evidence_packages: None,
        evidence_locked: None,
    }
}

#[test]
fn cbcn_exclusion_integrity_nine_cases() {
    for case in 0..9 {
        let fixture = context_fixture();
        let mut entries = vec![context_exclusion()];
        let mut lcov = fixture.lcov.clone();
        let mut raw = fixture.raw.clone();
        let mut annotated = fixture.annotated.clone();
        match case {
            1 => entries[0].context.as_mut().expect("context")[1] = "changed source".to_owned(),
            2 => entries[0].reason = String::new(),
            3 => entries.push(entries[0].clone()),
            4 => entries[0].line = 3,
            5 => {
                lcov = lcov.replace("DA:2,0", "DA:2,1").replace("LH:1", "LH:2");
                raw["data"][0]["files"][0]["summary"]["lines"]["covered"] = serde_json::json!(2);
                annotated = annotated.replace("2| 0|", "2| 1|");
            }
            6 => {
                lcov = lcov.replace("BRF:0\nBRH:0", "BRDA:2,0,0,1\nBRDA:2,0,1,1\nBRF:2\nBRH:2");
                raw["data"][0]["files"][0]["branches"] = serde_json::json!([[2, 1, 2, 2]]);
                raw["data"][0]["files"][0]["summary"]["branches"] =
                    serde_json::json!({"count": 2, "covered": 2});
            }
            7 => {
                lcov = lcov.replace("DA:2,0\n", "");
            }
            8 => entries.clear(),
            _ => {}
        }
        let result = gate(
            &lcov,
            &raw,
            &annotated,
            &fixture.root,
            &entries,
            Target::Native,
        );
        assert_eq!(result.is_ok(), case == 0, "context case {case}");
        if case == 0 {
            let report = result.expect("context case 0 passes");
            assert_eq!(
                report.output[0],
                "Excluded line: src/lib.rs:2 Concrete infallible serialization"
            );
            assert_eq!(report.output[1], "lines: 1/1; exclusions: 1");
            assert_eq!(report.output[2], "branches: 0/0");
        }
    }
}

// cnvl:.github/scripts/test-coverage.py

#[test]
fn cnvl_complete_source_coverage() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    assert!(bare(&lcov(), &raw(), &annotated).is_ok());
}

#[test]
fn cnvl_merged_generic_source_is_not_instantiation_coverage() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let mut raw = raw();
    let file = &mut raw["data"][0]["files"][0];
    let arm = file["branches"][0].clone();
    file["branches"]
        .as_array_mut()
        .expect("branches array")
        .push(arm);
    file["summary"]["lines"] = serde_json::json!({"count": 3, "covered": 2});
    file["summary"]["branches"] = serde_json::json!({"count": 4, "covered": 3});
    let report = lcov()
        .replace("LF:2", "LF:3")
        .replace("BRF:2", "BRF:4")
        .replace("BRH:2", "BRH:3");
    let outcome = bare(&report, &raw, &annotated);
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[test]
fn cnvl_no_instrumentable_branches() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let value: String = lcov()
        .split('\n')
        .filter(|row| !row.starts_with("BR"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut raw = raw();
    raw["data"][0]["files"][0]["summary"]["branches"] =
        serde_json::json!({"count": 0, "covered": 0});
    raw["data"][0]["files"][0]["branches"] = serde_json::json!([]);
    assert!(bare(&value, &raw, &annotated).is_ok());
}

#[test]
fn cnvl_refuses_missing_malformed_or_uncovered_records() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let base = lcov();
    let bad = [
        String::new(),
        base.replace("DA:2,1", "DA:2,0"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,0"),
        base.replace("BRDA:1,0,1,1\n", ""),
        base.replace("DA:2,1", "DA:2,0").replace("LH:2", "LH:1"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,0")
            .replace("BRH:2", "BRH:1"),
        base.replace("BRDA:1,0,1,1", "BRDA:1,0,1,-")
            .replace("BRH:2", "BRH:1"),
        base.replace("DA:1,3", "DA:1,-1"),
        base.replace("BRDA:1,0,0,2", "BRDA:1,0,0,-2"),
        base.replace("DA:1,3", "DA:1,3\nDA:1,3"),
        base.replace("BRDA:1,0,0,2", "BRDA:1,0,0,2\nBRDA:1,0,0,2"),
        base.replace("LF:2", "LF:3"),
        base.replace("BRH:2", "BRH:1"),
        base.replace("LF:2", "LF:2\nLF:2"),
        base.replace("end_of_record\n", ""),
        base.clone() + &base,
        base.replace("/src/lib.rs", "/tests/lib.rs"),
        base.replace("/src/lib.rs", "/../outside.rs"),
        base.replace("DA:1,3", "DA:0,3"),
        base.clone() + "DA:4,1\n",
        base.replace("LF:2\n", ""),
        base.replace("BRF:2\n", ""),
    ];
    for (index, report) in bad.iter().enumerate() {
        assert!(
            bare(report, &raw(), &annotated).is_err(),
            "case {index} must refuse"
        );
    }
}

#[test]
fn cnvl_companion_inventory_cannot_be_missing_or_truncated() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let mut raw = raw();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(serde_json::json!({
            "filename": format!("{ROOT}/src/missing.rs"),
            "branches": [],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 2, "covered": 2}},
        }));
    for report in [
        serde_json::json!({}),
        serde_json::json!({"type": "other", "data": []}),
        raw,
    ] {
        assert!(bare(&lcov(), &report, &annotated).is_err());
    }
}

#[test]
fn cnvl_duplicate_companion_inventory_is_rejected() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let mut raw = raw();
    let copy = raw["data"][0]["files"][0].clone();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(copy);
    assert!(bare(&lcov(), &raw, &annotated).is_err());
}

#[test]
fn cnvl_single_source_llvm_output_omits_its_heading() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let heading_free = annotated
        .split_once('\n')
        .expect("heading line")
        .1
        .to_owned();
    assert!(bare(&lcov(), &raw(), &heading_free).is_ok());
}

#[test]
fn cnvl_each_emitted_line_requires_an_independent_location_and_hit() {
    let annotated =
        format!("{ROOT}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n");
    let base = lcov();
    for (report, shown) in [
        (base.replace("DA:2,1\n", ""), annotated.clone()),
        (base.clone(), String::new()),
        (base.clone(), annotated.replace("2| 1|", "2| 0|")),
        (
            base.clone(),
            annotated.clone() + "    2| 1|duplicate source line\n",
        ),
    ] {
        assert!(bare(&report, &raw(), &shown).is_err());
    }
}

struct DocumentedFixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    lcov: String,
    raw: serde_json::Value,
    annotated: String,
}

fn documented_fixture() -> DocumentedFixture {
    let directory = tempfile::tempdir().expect("fixture directory");
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("src")).expect("fixture src");
    fs::write(
        root.join("src/lib.rs"),
        "first source line\nsecond source line\n",
    )
    .expect("fixture source");
    let lcov = format!(
        "SF:{}/src/lib.rs\nDA:1,3\nDA:2,0\nLF:2\nLH:1\n\
         BRDA:1,0,0,2\nBRDA:1,0,1,1\nBRF:2\nBRH:2\nend_of_record\n",
        root.display()
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", root.display()),
            "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
            "summary": {"lines": {"count": 2, "covered": 1}, "branches": {"count": 2, "covered": 2}},
        }]}],
    });
    let annotated = format!(
        "{}/src/lib.rs:\n    1| 3|first source line\n    2| 0|second source line\n",
        root.display()
    );
    DocumentedFixture {
        _directory: directory,
        root,
        lcov,
        raw,
        annotated,
    }
}

fn documented_exclusion(line: i64, source: &str) -> Exclusion {
    Exclusion {
        file: "src/lib.rs".to_owned(),
        line,
        source: Some(source.to_owned()),
        context: None,
        reason: "upstream bound".to_owned(),
        evidence: Some("fixture only".to_owned()),
        targets: vec!["native".to_owned(), "wasm".to_owned()],
        branch: None,
        evidence_sources: None,
        evidence_packages: None,
        evidence_locked: None,
    }
}

#[test]
fn cnvl_only_documented_uncovered_line_can_be_excluded() {
    let fixture = documented_fixture();
    let report = gate(
        &fixture.lcov,
        &fixture.raw,
        &fixture.annotated,
        &fixture.root,
        &[documented_exclusion(2, "second source line")],
        Target::Native,
    )
    .expect("documented line passes");
    assert_eq!(report.output[1], "lines: 1/1; exclusions: 1");
    // An exercised line, a missing line and a branch line all refuse.
    let full = lcov().replace(ROOT, &fixture.root.display().to_string());
    let full_raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", fixture.root.display()),
            "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 2, "covered": 2}},
        }]}],
    });
    let full_text = format!(
        "{}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n",
        fixture.root.display()
    );
    fs::write(
        fixture.root.join("src/lib.rs"),
        "first source line\nsecond source line\n",
    )
    .expect("fixture source");
    for entry in [
        documented_exclusion(2, "second source line"),
        documented_exclusion(3, "missing"),
        documented_exclusion(1, "first source line"),
    ] {
        assert!(
            gate(
                &full,
                &full_raw,
                &full_text,
                &fixture.root,
                &[entry],
                Target::Native
            )
            .is_err(),
            "undocumented exclusion must refuse"
        );
    }
}

// Decision-table rows and validation messages.

#[test]
fn decision_heading_free_report_needs_exactly_one_file() {
    let second = format!("{ROOT}/src/extra.rs");
    let two = lcov() + &lcov().replace("src/lib.rs", "src/extra.rs");
    let mut raw = raw();
    raw["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(serde_json::json!({
            "filename": second,
            "branches": [],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 0, "covered": 0}},
        }));
    let heading_free = " 1| 3|source\n 2| 1|source\n".to_owned();
    assert!(bare(&two, &raw, &heading_free).is_err());
}

#[test]
fn decision_exclusion_needs_exactly_one_of_source_or_context() {
    let fixture = documented_fixture();
    let mut neither = documented_exclusion(2, "second source line");
    neither.source = None;
    assert!(gate(
        &fixture.lcov,
        &fixture.raw,
        &fixture.annotated,
        &fixture.root,
        &[neither],
        Target::Native
    )
    .is_err());
    let mut both = documented_exclusion(2, "second source line");
    both.context = Some(vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]);
    assert!(gate(
        &fixture.lcov,
        &fixture.raw,
        &fixture.annotated,
        &fixture.root,
        &[both],
        Target::Native
    )
    .is_err());
}

#[test]
fn decision_context_shape_is_three_lines_from_line_two() {
    let fixture = context_fixture();
    let mut short = context_exclusion();
    short.context = Some(vec!["first".to_owned(), "defensive mapping".to_owned()]);
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[short],
            Target::Native
        )),
        "Invalid exclusion context"
    );
    let mut early = context_exclusion();
    early.line = 1;
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[early],
            Target::Native
        )),
        "Invalid excluded source line"
    );
}

#[test]
fn decision_targets_default_to_native_and_filter_runs() {
    let parsed: ManifestFile = toml::from_str(
        "[[coverage.exclusions]]\nfile = \"src/lib.rs\"\nline = 2\nsource = \"second source line\"\nreason = \"r\"\n",
    )
    .expect("manifest without targets parses");
    assert_eq!(
        parsed.coverage.expect("coverage table").exclusions[0].targets,
        ["native"]
    );
    // A wasm-only entry is validated but does not apply to a native run.
    let fixture = documented_fixture();
    let mut wasm = documented_exclusion(2, "second source line");
    wasm.targets = vec!["wasm".to_owned()];
    assert!(gate(
        &fixture.lcov,
        &fixture.raw,
        &fixture.annotated,
        &fixture.root,
        &[wasm],
        Target::Native
    )
    .is_err());
    // A wasm entry with a moved source refuses even on a native run.
    let mut bad_wasm = documented_exclusion(2, "moved source");
    bad_wasm.targets = vec!["wasm".to_owned()];
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[bad_wasm],
            Target::Native
        )),
        "Excluded source moved or changed; review it"
    );
    // An unknown target refuses.
    let mut unknown = documented_exclusion(2, "second source line");
    unknown.targets = vec!["macos".to_owned()];
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[unknown],
            Target::Native
        )),
        "Invalid exclusion target"
    );
}

#[test]
fn decision_verbatim_refusal_messages() {
    assert_eq!(
        refused(&bare("", &raw(), &text())),
        "Incomplete or empty source coverage inventory"
    );
    assert_eq!(
        refused(&bare(&lcov().replace("LF:2", "LF:3"), &raw(), &text())),
        "Inconsistent LF for src/lib.rs"
    );
    let mut inventory = raw();
    let copy = inventory["data"][0]["files"][0].clone();
    inventory["data"][0]["files"]
        .as_array_mut()
        .expect("files array")
        .push(copy);
    assert_eq!(
        refused(&bare(&lcov(), &inventory, &text())),
        "Duplicate raw source"
    );
    assert_eq!(
        refused(&bare(&lcov(), &raw(), "")),
        "Incomplete emitted line inventory"
    );
    let fixture = documented_fixture();
    fs::write(
        fixture.root.join("src/lib.rs"),
        "first source line\nsecond source line\nthird source line\n",
    )
    .expect("extend fixture source");
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[documented_exclusion(2, "moved source")],
            Target::Native
        )),
        "Excluded source moved or changed; review it"
    );
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[documented_exclusion(3, "third source line")],
            Target::Native
        )),
        "Exclusion absent from actual LLVM evidence"
    );
    let full = lcov().replace(ROOT, &fixture.root.display().to_string());
    let full_raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", fixture.root.display()),
            "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 2, "covered": 2}},
        }]}],
    });
    let full_text = format!(
        "{}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n",
        fixture.root.display()
    );
    assert_eq!(
        refused(&gate(
            &full,
            &full_raw,
            &full_text,
            &fixture.root,
            &[documented_exclusion(2, "second source line")],
            Target::Native
        )),
        "Excluded line exercised; remove its exception: src/lib.rs:2"
    );
}

#[test]
fn decision_branch_exercised_names_its_arm() {
    let fixture = exception_fixture();
    let mut exercised = branch_exclusion(&fixture);
    exercised.branch = Some(branch_table(0, toml::Value::Integer(0)));
    assert_eq!(
        refused(&exception_check(
            &fixture,
            std::slice::from_ref(&exercised),
            Target::Native
        )),
        "Excluded branch exercised; remove its exception: src/lib.rs:1:0:0"
    );
}

#[test]
fn decision_unknown_manifest_fields_refuse() {
    let table: std::result::Result<ManifestFile, _> = toml::from_str(
        "[[coverage.exclusions]]\nfile = \"src/lib.rs\"\nline = 1\nsource = \"x\"\nreason = \"y\"\nunknown = 1\n",
    );
    assert!(table.is_err(), "unknown exclusion fields refuse");
    let table: std::result::Result<ManifestFile, _> = toml::from_str("[coverage]\nunknown = 1\n");
    assert!(table.is_err(), "unknown coverage fields refuse");
}

#[test]
fn decision_production_source_guard() {
    let fixture = documented_fixture();
    let mut outside = documented_exclusion(2, "second source line");
    outside.file = "../outside.rs".to_owned();
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[outside],
            Target::Native
        )),
        "Exclusion must identify production Rust source"
    );
    let mut tests = documented_exclusion(2, "second source line");
    tests.file = "tests/lib.rs".to_owned();
    assert_eq!(
        refused(&gate(
            &fixture.lcov,
            &fixture.raw,
            &fixture.annotated,
            &fixture.root,
            &[tests],
            Target::Native
        )),
        "Exclusion must identify production Rust source"
    );
}

// Totals gate (ckmg plus cmbl --require-sources).

fn totals_raw() -> serde_json::Value {
    serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"totals": {
            "lines": {"count": 2, "covered": 2},
            "branches": {"count": 2, "covered": 2},
        }}],
    })
}

#[test]
fn totals_complete_counts_pass() {
    assert_eq!(
        totals(&totals_raw(), None, None).expect("complete totals"),
        ["lines: 2/2", "branches: 2/2"]
    );
}

#[test]
fn totals_uncovered_invalid_or_empty_refuse() {
    let mut uncovered = totals_raw();
    uncovered["data"][0]["totals"]["lines"]["covered"] = serde_json::json!(1);
    assert!(totals(&uncovered, None, None).is_err());
    let mut invalid = totals_raw();
    invalid["data"][0]["totals"]["lines"]["covered"] = serde_json::json!(3);
    assert_eq!(
        refused(&totals(&invalid, None, None).map(|lines| Report { output: lines })),
        "Invalid lines counts"
    );
    let mut empty = totals_raw();
    empty["data"][0]["totals"]["lines"] = serde_json::json!({"count": 0, "covered": 0});
    empty["data"][0]["totals"]["branches"] = serde_json::json!({"count": 0, "covered": 0});
    assert_eq!(
        refused(&totals(&empty, None, None).map(|lines| Report { output: lines })),
        "Empty line coverage cannot pass"
    );
    assert!(totals(&serde_json::json!({}), None, None).is_err());
}

#[test]
fn totals_require_sources_lists_missing_files() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let root = directory.path();
    fs::create_dir_all(root.join("src")).expect("fixture src");
    fs::write(root.join("src/lib.rs"), "fn main() {}\n").expect("fixture source");
    fs::write(root.join("src/missing.rs"), "fn other() {}\n").expect("fixture source");
    // The walk resolves against the temporary directory without leaving it.
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [
            {"totals": {"lines": {"count": 1, "covered": 1}, "branches": {"count": 0, "covered": 0}},
             "files": [{"filename": root.join("src/lib.rs").display().to_string()}]},
        ],
    });
    let error = totals(&raw, Some(root), None).expect_err("missing source must refuse");
    assert!(error.starts_with("Missing production sources: "), "{error}");
    assert!(error.contains("src/missing.rs"), "{error}");
}

#[test]
fn a_run_with_totals_alone_judges_the_sources_as_released() {
    // Every file counts, one without code too, a missing folder requires nothing, and the names
    // are absolute: for the command and for the run.
    let case = floor_lib_case(true, true, true);
    let mut raw = case.raw.clone();
    raw["data"][0]["totals"] = serde_json::json!({
        "lines": {"count": 2, "covered": 2},
        "branches": {"count": 2, "covered": 2},
    });
    fs::write(case.root.join("coverage.json"), raw.to_string()).expect("json");
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt");
    let run = |directory: &str, gates: &str| {
        let config = parse_config(&format!(
            "[coverage]\ngates = [{gates}]\nrequire_sources = \"{directory}\"\n"
        ));
        let gates = config.gate_order().expect("gates");
        assert_eq!(strict(&gates), gates != [Gate::Totals]);
        let root = &case.root;
        run_gates(root, root, &config, &gates, Target::Native, &env_map()).0
    };
    let source = case.root.join("src");
    assert_eq!(run("src", "\"totals\""), 0);
    assert_eq!(run("nope", "\"totals\""), 0);
    fs::write(source.join("types.rs"), "pub mod other;\n").expect("no code");
    assert_eq!(
        totals(&raw, Some(&source), None).expect_err("a file nobody measured"),
        format!("Missing production sources: {}/types.rs", source.display())
    );
    assert_eq!(run("src", "\"totals\""), 1);
    // Beside a new gate the run itself judges them, after both stages.
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t0\t0\n");
    assert_eq!(run("src", "\"totals\", \"floor\""), 0);
}

/// The let-else fixture (lines 2, 4 and 5 unexecuted, line 3 unrecorded) with
/// the unit totals its per-file summary adds up to.
fn totals_excluded_case() -> CplcCase {
    let mut case = let_else_case();
    case.raw["data"][0]["totals"] = serde_json::json!({
        "lines": {"count": 4, "covered": 1},
        "branches": {"count": 2, "covered": 2},
    });
    case
}

fn excluded_totals(
    case: &CplcCase,
    raw: &serde_json::Value,
    exclusions: &[Exclusion],
) -> std::result::Result<Vec<String>, String> {
    // The run's totals gate with exclusions; require_sources is judged
    // once by produce, so the missing-source check of the old helper is
    // spelled out where the test needs it.
    let declared = TotalsExclusions {
        lcov: &case.lcov,
        root: &case.root,
        exclusions,
        target: Target::Native,
    };
    totals_with(raw, Some(&declared))
}

#[test]
fn totals_account_for_exclusions_that_balance_real_gaps() {
    let case = totals_excluded_case();
    assert_eq!(
        excluded_totals(&case, &case.raw, &let_else_exclusions())
            .expect("every uncovered line is excluded"),
        ["lines: 1/4; excluded: 3", "branches: 2/2; excluded: 0"]
    );
    // Without exclusions, or with none for this target, the totals stay exact.
    assert_eq!(
        excluded_totals(&case, &case.raw, &[]).expect_err("exact totals"),
        "lines: 3 uncovered"
    );
    let wasm_only: Vec<Exclusion> = let_else_exclusions()
        .into_iter()
        .map(|entry| Exclusion {
            targets: vec!["wasm".to_owned()],
            ..entry
        })
        .collect();
    assert_eq!(
        excluded_totals(&case, &case.raw, &wasm_only).expect_err("exact totals"),
        "lines: 3 uncovered"
    );
}

#[test]
fn totals_exclusions_cannot_hide_a_file_or_another_line() {
    let case = totals_excluded_case();
    // A source file the report never reached still refuses: produce
    // judges require_sources once against the measured files.
    fs::write(case.root.join("src/missing.rs"), "fn other() {}\n").expect("missing source");
    let measured: BTreeSet<String> = ["src/lib.rs".to_owned()].into_iter().collect();
    let error = check_require_sources(&case.root, &case.root.join("src"), &measured, &[])
        .expect_err("a missing source refuses");
    assert!(
        error.starts_with("Missing production sources: ") && error.contains("src/missing.rs"),
        "{error}"
    );
    fs::remove_file(case.root.join("src/missing.rs")).expect("remove missing source");
    // An uncovered line no exclusion names stays a gap.
    let partial: Vec<Exclusion> = let_else_exclusions()
        .into_iter()
        .filter(|entry| entry.line != 5)
        .collect();
    assert_eq!(
        excluded_totals(&case, &case.raw, &partial).expect_err("line 5 is uncovered"),
        "lines: src/lib.rs: 3 uncovered, 2 excluded"
    );
    // An exclusion over a covered line cannot stand in for the uncovered one.
    let mut over_covered = partial.clone();
    over_covered.push(Exclusion {
        line: 1,
        source: Some(
            LET_ELSE_SOURCE
                .lines()
                .next()
                .expect("line 1")
                .trim()
                .to_owned(),
        ),
        ..cplc_exclusion()
    });
    assert_eq!(
        excluded_totals(&case, &case.raw, &over_covered).expect_err("line 1 is covered"),
        "Excluded line exercised; remove its exception: src/lib.rs:1"
    );
    // Nor can one over a line the execution does not record.
    let mut unrecorded = partial;
    unrecorded.push(Exclusion {
        line: 3,
        source: Some(
            LET_ELSE_SOURCE
                .lines()
                .nth(2)
                .expect("line 3")
                .trim()
                .to_owned(),
        ),
        ..cplc_exclusion()
    });
    assert_eq!(
        excluded_totals(&case, &case.raw, &unrecorded).expect_err("line 3 is unrecorded"),
        "Exclusion absent from actual LLVM evidence"
    );
    // The JSON summaries count a line once per function group that maps it
    // (here the async fn and its body closure both map line 2) and so exceed
    // the emitted inventory; the exclusions balance that inventory regardless.
    let mut grouped = case.raw.clone();
    let doubled = serde_json::json!({"count": 6, "covered": 2});
    grouped["data"][0]["files"][0]["summary"]["lines"] = doubled.clone();
    grouped["data"][0]["totals"]["lines"] = doubled;
    let grouped_lcov = case.lcov.replace("LF:4\nLH:1", "LF:6\nLH:2");
    let declared = TotalsExclusions {
        lcov: &grouped_lcov,
        root: &case.root,
        exclusions: &let_else_exclusions(),
        target: Target::Native,
    };
    assert_eq!(
        totals(&grouped, None, Some(&declared)).expect("the emitted inventory balances"),
        ["lines: 1/4; excluded: 3", "branches: 2/2; excluded: 0"]
    );
    // The reports are cross-checked as in the source gate: an LCOV summary
    // the raw JSON disagrees with refuses.
    let inconsistent = case.lcov.replace("LF:4", "LF:5");
    let declared = TotalsExclusions {
        lcov: &inconsistent,
        root: &case.root,
        exclusions: &let_else_exclusions(),
        target: Target::Native,
    };
    let file = "src/lib.rs";
    assert_eq!(
        totals(&case.raw, None, Some(&declared)).expect_err("LCOV disagrees"),
        format!("Inconsistent LF for {file}")
    );
}

// Converter shapes and the three committed fixtures.

#[test]
fn convert_file_shape_targets() {
    let legacy = serde_json::json!([
        {"file": "src/a.rs", "line": 1, "source": "x", "reason": "r", "evidence": "e", "target": "wasm"},
        {"file": "src/b.rs", "line": 2, "source": "y", "reason": "r", "targets": ["native", "browser"]},
        {"file": "src/c.rs", "line": 3, "source": "z", "reason": "r"},
    ]);
    let text = serde_json::to_string(&legacy).expect("legacy text");
    let document =
        convert_exclusions(&text, &[Target::Native, Target::Wasm]).expect("conversion passes");
    let parsed: ManifestFile = toml::from_str(&document).expect("output parses back");
    let entries = parsed.coverage.expect("coverage table").exclusions;
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].targets, ["wasm"]);
    assert_eq!(entries[1].targets, ["native", "browser"]);
    assert_eq!(entries[2].targets, ["native", "wasm"]);
    assert_eq!(entries[0].file, "src/a.rs");
}

#[test]
fn convert_path_shapes() {
    let legacy = serde_json::json!([
        {"path": "src/a.rs", "line": 2, "context": ["a", "b", "c"], "reason": "r"},
        {"path": "src/b.rs", "line": 1, "source": "x", "reason": "r"},
    ]);
    let text = serde_json::to_string(&legacy).expect("legacy text");
    let document = convert_exclusions(&text, &[Target::Native]).expect("conversion passes");
    let parsed: ManifestFile = toml::from_str(&document).expect("output parses back");
    let entries = parsed.coverage.expect("coverage table").exclusions;
    assert_eq!(entries[0].file, "src/a.rs");
    assert_eq!(
        entries[0]
            .context
            .as_ref()
            .expect("context shape")
            .as_slice(),
        ["a", "b", "c"]
    );
    assert!(entries[0].source.is_none());
    assert_eq!(
        entries[1].source.as_ref().expect("source shape").as_str(),
        "x"
    );
    assert!(entries[1].context.is_none());
}

#[test]
fn convert_unknown_shape_names_its_index() {
    let legacy = serde_json::json!([
        {"file": "src/a.rs", "line": 1, "source": "x", "reason": "r"},
        {"line": 2},
    ]);
    let text = serde_json::to_string(&legacy).expect("legacy text");
    let error =
        convert_exclusions(&text, &[Target::Native]).expect_err("unknown shape must refuse");
    assert!(error.contains("index 1"), "{error}");
}

#[test]
fn convert_committed_fixtures_round_trip() {
    let defaults = [Target::Native, Target::Wasm];
    let cases = [
        (
            "cgts",
            include_str!("fixtures/cgts-coverage-exclusions.json"),
            10,
        ),
        (
            "cplc",
            include_str!("fixtures/cplc-coverage-exclusions.json"),
            4,
        ),
        (
            "cnvl",
            include_str!("fixtures/cnvl-coverage-exclusions.json"),
            2,
        ),
    ];
    for (name, legacy, count) in cases {
        let document = convert_exclusions(legacy, &defaults).expect("{name} converts");
        let parsed: ManifestFile = toml::from_str(&document).expect("{name} parses back");
        let entries = parsed.coverage.expect("{name} coverage table").exclusions;
        assert_eq!(entries.len(), count, "{name} keeps every entry");
        // Field order follows the schema table: file, line, source/context,
        // reason, evidence, targets, branch, evidence_sources, evidence_packages.
        let file_at = document.find("file = ").expect("{name} has files");
        let line_at = document.find("line = ").expect("{name} has lines");
        assert!(file_at < line_at, "{name} keeps field order");
        // Entries without legacy targets take the caller defaults.
        for entry in &entries {
            assert!(!entry.targets.is_empty(), "{name} assigns targets");
        }
        // Every converted entry validates against stub sources once the
        // hash and pin evidence (which points at the real repositories) is
        // set aside; that evidence is compared verbatim below instead.
        let directory = tempfile::tempdir().expect("fixture directory");
        let root = directory.path();
        let mut stubs: std::collections::BTreeMap<&str, Vec<String>> =
            std::collections::BTreeMap::new();
        for entry in &entries {
            let width = (entry.line as usize).saturating_add(1);
            let rows = stubs.entry(entry.file.as_str()).or_default();
            rows.resize(width.max(rows.len()), String::new());
            if let Some(source) = &entry.source {
                rows[entry.line as usize - 1] = format!("  {source}  ");
            }
            if let Some(context) = &entry.context {
                for (offset, row) in context.iter().enumerate() {
                    rows[entry.line as usize - 2 + offset] = row.clone();
                }
            }
        }
        for (file, rows) in &stubs {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("stub parent");
            fs::write(&path, rows.join("\n")).expect("stub source");
        }
        for entry in &entries {
            let mut stub = Exclusion {
                file: entry.file.clone(),
                line: entry.line,
                source: entry.source.clone(),
                context: entry.context.clone(),
                reason: entry.reason.clone(),
                evidence: entry.evidence.clone(),
                targets: entry.targets.clone(),
                branch: entry.branch.clone(),
                evidence_sources: None,
                evidence_packages: None,
                evidence_locked: None,
            };
            if stub.branch.is_some() {
                let bytes = fs::read(root.join(&entry.file)).expect("stub bytes");
                let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
                let mut table = toml::map::Map::new();
                table.insert(entry.file.clone(), toml::Value::String(digest));
                stub.evidence_sources = Some(toml::Value::Table(table));
            }
            validate_exclusion(&stub, root)
                .unwrap_or_else(|error| panic!("{name} {} validates: {error}", entry.file));
        }
        // The converter preserves hash and pin evidence verbatim.
        let legacy_parsed: serde_json::Value =
            serde_json::from_str(legacy).expect("{name} legacy parses");
        for (legacy_entry, entry) in legacy_parsed
            .as_array()
            .expect("legacy array")
            .iter()
            .zip(entries.iter())
        {
            if let Some(sources) = legacy_entry.get("evidence_sources") {
                let kept = entry
                    .evidence_sources
                    .as_ref()
                    .expect("{name} keeps evidence_sources");
                for (path, digest) in sources.as_object().expect("sources object") {
                    assert_eq!(
                        kept[path].as_str().expect("digest string"),
                        digest.as_str().expect("legacy digest")
                    );
                }
            }
            if let Some(packages) = legacy_entry.get("evidence_packages") {
                assert!(
                    entry.evidence_packages.is_some(),
                    "{name} keeps evidence_packages"
                );
                assert!(packages
                    .as_object()
                    .is_some_and(|table| !table.is_empty() || entry.evidence_packages.is_some()));
            }
        }
    }
}

// Command layer: exit codes and manifest handling.

fn write_gate_tree(manifest: Option<&str>) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let directory = tempfile::tempdir().expect("command directory");
    let root = directory.path();
    fs::create_dir_all(root.join("src")).expect("command src");
    fs::create_dir_all(root.join(".ci")).expect("command manifest dir");
    fs::write(
        root.join("src/lib.rs"),
        "first source line\nsecond source line\n",
    )
    .expect("command source");
    let lcov = root.join("coverage.lcov");
    let json = root.join("coverage.json");
    let annotated = root.join("coverage.txt");
    fs::write(
        &lcov,
        format!(
            "SF:{}/src/lib.rs\nDA:1,3\nDA:2,1\nLF:2\nLH:2\n\
             BRDA:1,0,0,2\nBRDA:1,0,1,1\nBRF:2\nBRH:2\nend_of_record\n",
            root.display()
        ),
    )
    .expect("command lcov");
    fs::write(
        &json,
        serde_json::json!({
            "type": "llvm.coverage.json.export",
            "data": [{"files": [{
                "filename": format!("{}/src/lib.rs", root.display()),
                "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
                "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 2, "covered": 2}},
            }]}],
        })
        .to_string(),
    )
    .expect("command json");
    fs::write(
        &annotated,
        format!(
            "{}/src/lib.rs:\n    1| 3|first source line\n    2| 1|second source line\n",
            root.display()
        ),
    )
    .expect("command annotated");
    if let Some(manifest) = manifest {
        fs::write(root.join(".ci/ccid.toml"), manifest).expect("command manifest");
    }
    (directory, lcov, json, annotated)
}

fn gate_action(root: &Path, lcov: PathBuf, json: PathBuf, annotated: PathBuf) -> Action {
    Action::Gate {
        lcov,
        json,
        annotated,
        target: "native".to_owned(),
        repo: root.to_path_buf(),
        manifest: PathBuf::from(".ci/ccid.toml"),
    }
}

#[test]
fn command_gate_without_manifest_passes() {
    let (_directory, lcov, json, annotated) = write_gate_tree(None);
    let root = _directory.path();
    assert_eq!(
        run(gate_action(root, lcov, json, annotated)).expect("gate passes"),
        0
    );
}

#[test]
fn command_gate_refusal_is_exit_one() {
    let (_directory, lcov, json, annotated) = write_gate_tree(None);
    fs::write(_directory.path().join("coverage.lcov"), "SF:missing\n").expect("break lcov");
    let root = _directory.path();
    assert_eq!(
        run(gate_action(root, lcov, json, annotated)).expect("refusal returns"),
        1
    );
}

#[test]
fn command_unparseable_manifest_is_exit_two() {
    let (_directory, lcov, json, annotated) = write_gate_tree(Some("not = [valid toml\n"));
    let root = _directory.path();
    assert!(run(gate_action(root, lcov, json, annotated)).is_err());
}

#[test]
fn command_unknown_target_is_exit_one() {
    let (_directory, lcov, json, annotated) = write_gate_tree(None);
    let root = _directory.path().to_path_buf();
    assert_eq!(
        run(Action::Gate {
            lcov,
            json,
            annotated,
            target: "macos".to_owned(),
            repo: root,
            manifest: PathBuf::from(".ci/ccid.toml"),
        })
        .expect("unknown target returns"),
        1
    );
}

#[test]
fn command_totals_and_convert() {
    let directory = tempfile::tempdir().expect("command directory");
    let json = directory.path().join("coverage.json");
    fs::write(
        json.clone(),
        serde_json::to_string(&totals_raw()).expect("totals text"),
    )
    .expect("totals file");
    assert_eq!(
        run(Action::Totals {
            json,
            require_sources: None,
        })
        .expect("totals passes"),
        0
    );
    let legacy = directory.path().join("legacy.json");
    fs::write(
        legacy.clone(),
        serde_json::to_string(&serde_json::json!([
            {"path": "src/a.rs", "line": 2, "context": ["a", "b", "c"], "reason": "r"},
        ]))
        .expect("legacy text"),
    )
    .expect("legacy file");
    assert_eq!(
        run(Action::ConvertExclusions {
            from: legacy,
            default_targets: "native,wasm".to_owned(),
        })
        .expect("conversion passes"),
        0
    );
}

// `ccid coverage run`: configuration, commands and the private target.

fn parse_config(text: &str) -> Config {
    toml::from_str::<ManifestFile>(text)
        .expect("coverage table")
        .coverage
        .unwrap_or_default()
}

#[test]
fn run_config_defaults_are_the_clbs_arguments() {
    // clbs:.ci/verify.sh lines 32-34.
    let llvm_cov = "--workspace --all-features --branch --no-cfg-coverage \
                    --no-cfg-coverage-nightly --ignore-filename-regex /tests/";
    for config in [Config::default(), parse_config("[coverage]\n")] {
        assert_eq!(config.llvm_cov_arguments().join(" "), llvm_cov);
        assert_eq!(
            config.report_arguments().join(" "),
            "--branch --ignore-filename-regex /tests/"
        );
        assert!(config.text.is_empty());
        assert!(config.require_sources.is_none());
        assert!(!config.artifacts);
        assert_eq!(config.validate_run(), Ok(vec![Gate::Source]));
    }
}

#[test]
fn run_commands_are_the_clbs_invocations() {
    let shown: Vec<String> = report_commands(Path::new("/nightly/cargo"), &Config::default())
        .iter()
        .map(|command| {
            command
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert_eq!(
        shown,
        [
            "/nightly/cargo llvm-cov --locked --workspace --all-features --branch --no-cfg-coverage \
             --no-cfg-coverage-nightly --ignore-filename-regex /tests/ --json --output-path coverage.json",
            "/nightly/cargo llvm-cov report --locked --branch --ignore-filename-regex /tests/ \
             --lcov --output-path coverage.lcov",
            "/nightly/cargo llvm-cov report --locked --branch --ignore-filename-regex /tests/ \
             --text --output-path coverage.txt",
        ]
    );
}

#[test]
fn run_gates_are_an_ordered_nonempty_set_of_known_gates() {
    let gates = |list: &str| parse_config(&format!("[coverage]\ngates = {list}\n")).validate_run();
    assert_eq!(
        gates(r#"["totals", "source"]"#),
        Ok(vec![Gate::Totals, Gate::Source])
    );
    assert_eq!(
        gates(r#"["source", "totals"]"#),
        Ok(vec![Gate::Source, Gate::Totals])
    );
    assert!(gates("[]")
        .expect_err("empty")
        .contains("at least one gate"));
    assert!(gates(r#"["source", "source"]"#)
        .expect_err("duplicate")
        .contains("listed twice"));
    assert!(gates(r#"["lines"]"#)
        .expect_err("unknown")
        .contains("unknown gate"));
}

#[test]
fn run_require_sources_needs_the_totals_or_floor_gate_and_a_relative_path() {
    let config = |text: &str| parse_config(&format!("[coverage]\n{text}\n")).validate_run();
    assert_eq!(
        config("gates = [\"totals\"]\nrequire_sources = \"src\""),
        Ok(vec![Gate::Totals])
    );
    assert_eq!(
        config("gates = [\"floor\"]\nrequire_sources = \"src\""),
        Ok(vec![Gate::Floor])
    );
    assert_eq!(
        config("gates = [\"floor\", \"diff\"]\nrequire_sources = \"src\""),
        Ok(vec![Gate::Floor, Gate::Diff])
    );
    assert!(config("require_sources = \"src\"")
        .expect_err("no totals or floor gate")
        .contains("needs the totals, floor, paths or diff gate"));
    for path in ["/src", "../src", ""] {
        assert!(
            config(&format!(
                "gates = [\"totals\"]\nrequire_sources = \"{path}\""
            ))
            .is_err(),
            "{path}"
        );
    }
}

#[test]
fn run_refuses_arguments_it_sets_itself() {
    for (key, value) in [
        ("llvm_cov", r#"["--output-path", "elsewhere.json"]"#),
        ("llvm_cov", r#"["--locked"]"#),
        ("llvm_cov", r#"["--target-dir=inside"]"#),
        ("report", r#"["--json"]"#),
        ("text", r#"["--output-dir", "html"]"#),
    ] {
        let error = parse_config(&format!("[coverage]\n{key} = {value}\n"))
            .validate_run()
            .expect_err("owned argument");
        assert!(error.contains("set by ccid coverage run itself"), "{error}");
    }
}

#[test]
fn run_config_still_denies_unknown_keys() {
    assert!(toml::from_str::<ManifestFile>("[coverage]\nllvm-cov = []\n").is_err());
}

#[test]
fn run_private_target_parent_must_be_outside_the_repository() {
    let repo = tempfile::tempdir().expect("repository");
    let repo = repo.path().canonicalize().expect("canonical repository");
    fs::create_dir_all(repo.join("scratch")).expect("scratch");
    for inside in [repo.join("scratch"), repo.clone()] {
        let error = private_target_parent(&inside, &repo).expect_err("inside");
        assert!(
            error.to_string().contains("unsafe coverage target"),
            "{error}"
        );
    }
    assert!(private_target_parent(&repo.join("missing"), &repo).is_err());
    let outside = tempfile::tempdir().expect("outside");
    assert_eq!(
        private_target_parent(outside.path(), &repo).expect("outside passes"),
        outside.path().canonicalize().expect("canonical outside")
    );
    #[cfg(unix)]
    {
        let link = outside.path().join("link");
        std::os::unix::fs::symlink(repo.join("scratch"), &link).expect("link");
        assert!(private_target_parent(&link, &repo).is_err());
    }
}

// cplc (acceptance case 2): LLVM's per-file JSON branch list keeps branch
// regions whose counters are both folded to zero (here: an uninstantiated
// generic, recorded once per compilation of the crate, `functions[].branches`
// empty), while the per-function lists and LCOV drop them. Minimized from
// cplc src/policy.rs:263 (`while pending.len() < limit {`).

const CPLC_SOURCE: &str = "pub fn covered(flag: bool) -> u8 { if flag { 1 } else { 2 } }\n\
    pub fn other() -> u8 { 3 }\n\
    pub async fn upcoming(&self, limit: usize) -> Vec<u8> { while pending.len() < limit {} }\n";

struct CplcCase {
    _directory: tempfile::TempDir,
    root: PathBuf,
    raw: serde_json::Value,
    lcov: String,
    annotated: String,
}

fn cplc_case() -> CplcCase {
    let directory = tempfile::tempdir().expect("cplc fixture");
    let root = directory.path().canonicalize().expect("canonical root");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), CPLC_SOURCE).expect("source");
    let source = format!("{}/src/lib.rs", root.display());
    let executed = serde_json::json!([1, 38, 1, 42, 2, 1, 0, 0, 4]);
    let folded = serde_json::json!([3, 64, 3, 85, 0, 0, 0, 0, 4]);
    let uninstantiated = |crate_hash: &str| {
        serde_json::json!({
            "name": format!("_RNCNvMNtCs{crate_hash}_4cplc6policyINtB4_6PolicypppE8upcoming0B6_"),
            "count": 0,
            "filenames": [source],
            "regions": [[3, 64, 3, 85, 0, 0, 0, 0]],
            "branches": [],
            "mcdc_records": [],
        })
    };
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{
            "files": [{
                "filename": source,
                "branches": [executed, folded, folded],
                "summary": {
                    "lines": {"count": 3, "covered": 2},
                    "branches": {"count": 2, "covered": 2},
                },
            }],
            "functions": [
                {
                    "name": "covered",
                    "count": 3,
                    "filenames": [source],
                    "regions": [[1, 1, 1, 60, 3, 0, 0, 0]],
                    "branches": [executed],
                    "mcdc_records": [],
                },
                {
                    "name": "other",
                    "count": 1,
                    "filenames": [source],
                    "regions": [[2, 1, 2, 27, 1, 0, 0, 0]],
                    "branches": [],
                    "mcdc_records": [],
                },
                uninstantiated("bFxj2X9Ip2E"),
                uninstantiated("0a66LQETvWy"),
            ],
        }],
    });
    let lcov = format!(
        "SF:{source}\nDA:1,3\nDA:2,1\nDA:3,0\nLF:3\nLH:2\n\
         BRDA:1,0,0,2\nBRDA:1,0,1,1\nBRF:2\nBRH:2\nend_of_record\n"
    );
    let rows: Vec<&str> = CPLC_SOURCE.lines().collect();
    let annotated = format!(
        "{source}:\n    1| 3|{}\n    2| 1|{}\n    3| 0|{}\n",
        rows[0], rows[1], rows[2]
    );
    CplcCase {
        _directory: directory,
        root,
        raw,
        lcov,
        annotated,
    }
}

fn cplc_exclusion() -> Exclusion {
    Exclusion {
        file: "src/lib.rs".to_owned(),
        line: 3,
        source: Some(
            CPLC_SOURCE
                .lines()
                .nth(2)
                .expect("line 3")
                .trim()
                .to_owned(),
        ),
        context: None,
        reason: "uninstantiated generic".to_owned(),
        evidence: None,
        targets: vec!["native".to_owned()],
        branch: None,
        evidence_sources: None,
        evidence_packages: None,
        evidence_locked: None,
    }
}

#[test]
fn cplc_folded_branch_of_an_uninstantiated_generic_is_no_emitted_location() {
    let case = cplc_case();
    let report = gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[cplc_exclusion()],
        Target::Native,
    )
    .expect("the folded region is not an emitted branch");
    assert_eq!(
        report.output,
        [
            "Excluded line: src/lib.rs:3 uninstantiated generic",
            "lines: 2/2; exclusions: 1",
            "branches: 2/2",
        ]
    );
    // Without the exclusion the uninstantiated lines are a real gap, never a pass.
    let refusal = gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    );
    assert_eq!(
        refused(&refusal),
        "Uncovered source lines: [('src/lib.rs', 3)]; branches: []"
    );
}

#[test]
fn cplc_export_without_function_records_keeps_the_per_file_inventory() {
    let mut case = cplc_case();
    case.raw["data"][0]
        .as_object_mut()
        .expect("unit")
        .remove("functions");
    let refusal = gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[cplc_exclusion()],
        Target::Native,
    );
    assert_eq!(refused(&refusal), "Missing emitted branch locations");
}

#[test]
fn missing_emitted_branch_location_still_refuses() {
    let case = cplc_case();
    let check = |lcov: &str, raw: &serde_json::Value| {
        refused(&gate(
            lcov,
            raw,
            &case.annotated,
            &case.root,
            &[cplc_exclusion()],
            Target::Native,
        ))
    };
    // LCOV lost the arms of a branch the function records emit.
    let without_arms = case.lcov.replace("BRDA:1,0,0,2\nBRDA:1,0,1,1\n", "");
    assert_eq!(
        check(&without_arms, &case.raw),
        "Missing emitted branch locations"
    );
    // LCOV carries arms for the folded region the function records omit.
    let folded_arms = case
        .lcov
        .replace("BRF:2", "BRDA:3,0,0,-\nBRDA:3,0,1,-\nBRF:2");
    assert_eq!(
        check(&folded_arms, &case.raw),
        "Missing emitted branch locations"
    );
    // A per-file location the function records omit was executed: not folded.
    let mut executed = case.raw.clone();
    executed["data"][0]["files"][0]["branches"][1] =
        serde_json::json!([3, 64, 3, 85, 1, 0, 0, 0, 4]);
    assert_eq!(
        check(&case.lcov, &executed),
        "Missing emitted branch locations"
    );
    // A folded region on an executed line (a never-called closure beside
    // executed code): the line gate cannot see it, so it stays a missing branch.
    let mut beside_executed = case.raw.clone();
    for index in [1, 2] {
        beside_executed["data"][0]["files"][0]["branches"][index] =
            serde_json::json!([2, 10, 2, 20, 0, 0, 0, 0, 4]);
    }
    assert_eq!(
        check(&case.lcov, &beside_executed),
        "Missing emitted branch locations"
    );
    // A folded region on a line LCOV does not report at all, in an export
    // without per-file segments: nothing shows the line unexecuted.
    let mut unreported = case.raw.clone();
    for index in [1, 2] {
        unreported["data"][0]["files"][0]["branches"][index] =
            serde_json::json!([5, 1, 5, 9, 0, 0, 0, 0, 4]);
    }
    assert_eq!(
        check(&case.lcov, &unreported),
        "Missing emitted branch locations"
    );
    // A per-function location absent from the per-file list.
    let mut unlisted = case.raw.clone();
    unlisted["data"][0]["functions"][1]["branches"] =
        serde_json::json!([[2, 1, 2, 5, 1, 0, 0, 0, 4]]);
    assert_eq!(
        check(&case.lcov, &unlisted),
        "Missing emitted branch locations"
    );
    // A per-function branch naming no file of its record.
    let mut nameless = case.raw.clone();
    nameless["data"][0]["functions"][0]["branches"] =
        serde_json::json!([[1, 38, 1, 42, 2, 1, 5, 5, 4]]);
    assert_eq!(
        check(&case.lcov, &nameless),
        "Missing emitted branch locations"
    );
    // A function record without its branch list.
    let mut listless = case.raw.clone();
    listless["data"][0]["functions"][0]
        .as_object_mut()
        .expect("function")
        .remove("branches");
    assert_eq!(
        check(&case.lcov, &listless),
        "Missing emitted branch locations"
    );
}

// A let-else pattern alone on its line (`let Some(record) =`) inside an async
// fn that never ran: the folded branch region starts on that line, but no code
// region does, so LCOV records no line for it at all. Minimized from a
// downstream credential store's write path.

const LET_ELSE_SOURCE: &str = "pub fn covered(flag: bool) -> u8 { if flag { 1 } else { 2 } }\n\
    pub async fn write(&self) -> u8 { let store = self.store().await;\n\
    let Some(record) =\n\
    lookup(&store) else { return 0 };\n\
    record }\n";

fn let_else_case() -> CplcCase {
    let directory = tempfile::tempdir().expect("let-else fixture");
    let root = directory.path().canonicalize().expect("canonical root");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), LET_ELSE_SOURCE).expect("source");
    let source = format!("{}/src/lib.rs", root.display());
    let executed = serde_json::json!([1, 38, 1, 42, 2, 1, 0, 0, 4]);
    let folded = serde_json::json!([3, 5, 3, 17, 0, 0, 0, 0, 4]);
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{
            "files": [{
                "filename": source,
                "branches": [executed, folded, folded],
                // Line 2's last segment carries no count into line 3.
                "segments": [
                    [1, 1, 3, true, true, false],
                    [1, 63, 0, false, false, false],
                    [2, 33, 0, true, true, false],
                    [2, 66, 0, false, false, false],
                    [4, 1, 0, true, true, false],
                    [4, 34, 0, false, false, false],
                    [5, 1, 0, true, true, false],
                    [5, 9, 0, false, false, false],
                ],
                "summary": {
                    "lines": {"count": 4, "covered": 1},
                    "branches": {"count": 2, "covered": 2},
                },
            }],
            "functions": [
                {
                    "name": "covered",
                    "count": 3,
                    "filenames": [source],
                    "regions": [[1, 1, 1, 63, 3, 0, 0, 0]],
                    "branches": [executed],
                    "mcdc_records": [],
                },
                {
                    "name": "write",
                    "count": 0,
                    "filenames": [source],
                    "regions": [[2, 33, 5, 9, 0, 0, 0, 0]],
                    "branches": [],
                    "mcdc_records": [],
                },
            ],
        }],
    });
    let lcov = format!(
        "SF:{source}\nDA:1,3\nDA:2,0\nDA:4,0\nDA:5,0\nLF:4\nLH:1\n\
         BRDA:1,0,0,2\nBRDA:1,0,1,1\nBRF:2\nBRH:2\nend_of_record\n"
    );
    let rows: Vec<&str> = LET_ELSE_SOURCE.lines().collect();
    let annotated = format!(
        "{source}:\n    1| 3|{}\n    2| 0|{}\n    3|  |{}\n    4| 0|{}\n    5| 0|{}\n",
        rows[0], rows[1], rows[2], rows[3], rows[4]
    );
    CplcCase {
        _directory: directory,
        root,
        raw,
        lcov,
        annotated,
    }
}

fn let_else_exclusions() -> Vec<Exclusion> {
    [2, 4, 5]
        .into_iter()
        .map(|line| Exclusion {
            line,
            source: Some(
                LET_ELSE_SOURCE
                    .lines()
                    .nth(line as usize - 1)
                    .expect("source line")
                    .trim()
                    .to_owned(),
            ),
            reason: "never-run async fn".to_owned(),
            ..cplc_exclusion()
        })
        .collect()
}

#[test]
fn folded_branch_on_a_line_lcov_does_not_record_is_no_emitted_location() {
    let case = let_else_case();
    let check = |raw: &serde_json::Value, exclusions: &[Exclusion]| {
        gate(
            &case.lcov,
            raw,
            &case.annotated,
            &case.root,
            exclusions,
            Target::Native,
        )
    };
    let report = check(&case.raw, &let_else_exclusions())
        .expect("a folded region on an unrecorded, uncounted line is no emitted branch");
    assert_eq!(
        report.output,
        [
            "Excluded line: src/lib.rs:2 never-run async fn",
            "Excluded line: src/lib.rs:4 never-run async fn",
            "Excluded line: src/lib.rs:5 never-run async fn",
            "lines: 1/1; exclusions: 3",
            "branches: 2/2",
        ]
    );
    // Without the exclusions the never-run lines stay a real gap, never a pass.
    assert_eq!(
        refused(&check(&case.raw, &[])),
        "Uncovered source lines: [('src/lib.rs', 2), ('src/lib.rs', 4), ('src/lib.rs', 5)]; \
         branches: []"
    );
    let refuse = |raw: &serde_json::Value| refused(&check(raw, &let_else_exclusions()));
    let with_segment = |segment: serde_json::Value| {
        let mut raw = case.raw.clone();
        raw["data"][0]["files"][0]["segments"]
            .as_array_mut()
            .expect("segments")
            .push(segment);
        raw
    };
    // A segment on the unrecorded line counts: the folded region may hide
    // executed code, so it stays a missing branch.
    let counted = with_segment(serde_json::json!([3, 21, 1, true, true, false]));
    assert_eq!(refuse(&counted), "Missing emitted branch locations");
    // A segment count on that line that cannot be read counts as well.
    let unreadable = with_segment(serde_json::json!([3, 21, "1", true, true, false]));
    assert_eq!(refuse(&unreadable), "Missing emitted branch locations");
    // A segment whose line cannot be read leaves no line provably uncounted.
    let lineless = with_segment(serde_json::json!(["3", 21, 0, true, true, false]));
    assert_eq!(refuse(&lineless), "Missing emitted branch locations");
    // A zero-count segment on the line keeps the folded region out.
    let uncounted = with_segment(serde_json::json!([3, 21, 0, true, true, false]));
    check(&uncounted, &let_else_exclusions()).expect("a zero-count segment counts nothing");
    // Without per-file segments nothing shows the unrecorded line unexecuted.
    let mut segmentless = case.raw.clone();
    segmentless["data"][0]["files"][0]
        .as_object_mut()
        .expect("file")
        .remove("segments");
    assert_eq!(refuse(&segmentless), "Missing emitted branch locations");
    // A folded region on an executed line still refuses, segments or not.
    let mut beside_executed = case.raw.clone();
    for index in [1, 2] {
        beside_executed["data"][0]["files"][0]["branches"][index] =
            serde_json::json!([1, 10, 1, 20, 0, 0, 0, 0, 4]);
    }
    assert_eq!(refuse(&beside_executed), "Missing emitted branch locations");
    // A folded region with no valid start line refuses.
    let mut lineless_branch = case.raw.clone();
    for index in [1, 2] {
        lineless_branch["data"][0]["files"][0]["branches"][index] =
            serde_json::json!([0, 1, 0, 9, 0, 0, 0, 0, 4]);
    }
    assert_eq!(refuse(&lineless_branch), "Missing emitted branch locations");
}

fn locked_entry(fixture: &ExceptionFixture, version: &str, checksum: &str) -> Exclusion {
    let pin: toml::Value = toml::from_str(&format!(
        "[serde]\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{checksum}\"\n"
    ))
    .expect("pin");
    let mut entry = branch_exclusion(fixture);
    entry.evidence_locked = Some(pin);
    entry
}

fn third_party_lock(owned_revision: &str, serde_version: &str) -> String {
    format!(
        "[[package]]\nname = \"owned\"\nversion = \"0.0.0\"\nsource = \"git+https://forge.example/org/owned?branch=main#{owned_revision}\"\n\n\
         [[package]]\nname = \"serde\"\nversion = \"{serde_version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"abc\"\n"
    )
}

#[test]
fn locked_evidence_survives_an_owned_only_lock_refresh_but_not_a_third_party_change() {
    let fixture = exception_fixture();
    let entry = locked_entry(&fixture, "1.0.0", "abc");
    let lock = fixture.root.join("Cargo.lock");
    fs::write(&lock, third_party_lock(&"a".repeat(40), "1.0.0")).expect("lock");
    assert!(exception_check(&fixture, std::slice::from_ref(&entry), Target::Native).is_ok());
    // A nightly refresh moves only the owned crate.
    fs::write(&lock, third_party_lock(&"b".repeat(40), "1.0.0")).expect("refresh");
    assert!(exception_check(&fixture, std::slice::from_ref(&entry), Target::Native).is_ok());
    // A third-party version change invalidates it.
    fs::write(&lock, third_party_lock(&"b".repeat(40), "1.0.1")).expect("bump");
    assert!(exception_check(&fixture, &[entry], Target::Native).is_err());
}

#[test]
fn locked_evidence_refuses_an_owned_git_crate() {
    let fixture = exception_fixture();
    let git = "git+https://forge.example/org/owned?branch=main#".to_owned() + &"a".repeat(40);
    fs::write(
        fixture.root.join("Cargo.lock"),
        third_party_lock(&"a".repeat(40), "1.0.0"),
    )
    .expect("lock");
    let mut entry = locked_entry(&fixture, "0.0.0", "abc");
    entry.evidence_locked = Some(
        toml::from_str(&format!(
            "[owned]\nversion = \"0.0.0\"\nsource = \"{git}\"\n"
        ))
        .unwrap(),
    );
    assert!(exception_check(&fixture, &[entry], Target::Native).is_err());
}

// Floor and paths gates.

struct FloorCase {
    _directory: tempfile::TempDir,
    root: PathBuf,
    lcov: String,
    raw: serde_json::Value,
    annotated: String,
}

/// One production file `src/lib.rs` with lines 1 and 2 and two branch arms on
/// line 1. `covered_line` and `covered_arms` say which of them executed.
fn floor_lib_case(line2_covered: bool, arm1_covered: bool, arm2_covered: bool) -> FloorCase {
    let directory = tempfile::tempdir().expect("floor directory");
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "one\ntwo\n").expect("source");
    let shown = |covered: bool| {
        if covered {
            "1".to_owned()
        } else {
            "0".to_owned()
        }
    };
    let lcov = format!(
        "SF:{}/src/lib.rs\nDA:1,1\nDA:2,{}\nLF:2\nLH:{}\nBRDA:1,0,0,{}\nBRDA:1,0,1,{}\nBRF:2\nBRH:{}\nend_of_record\n",
        root.display(),
        if line2_covered { 1 } else { 0 },
        if line2_covered { 2 } else { 1 },
        if arm1_covered { 1 } else { 0 },
        if arm2_covered { 1 } else { 0 },
        u8::from(arm1_covered) + u8::from(arm2_covered),
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", root.display()),
            "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
            "summary": {
                "lines": {"count": 2, "covered": if line2_covered { 2 } else { 1 }},
                "branches": {"count": 2, "covered": u8::from(arm1_covered) + u8::from(arm2_covered)},
            },
        }]}],
    });
    let annotated = format!(
        "{}/src/lib.rs:\n 1| 1|one\n 2| {}|two\n",
        root.display(),
        shown(line2_covered)
    );
    FloorCase {
        _directory: directory,
        root,
        lcov,
        raw,
        annotated,
    }
}

fn write_floor_file(root: &Path, target: Target, rows: &str) {
    let path = root
        .join(".ci")
        .join(format!("coverage-floor.{}.tsv", target.as_str()));
    fs::create_dir_all(path.parent().expect("parent")).expect(".ci");
    fs::write(&path, rows).expect("floor file");
}

fn floor_text(root: &Path, target: Target) -> String {
    fs::read_to_string(
        root.join(".ci")
            .join(format!("coverage-floor.{}.tsv", target.as_str())),
    )
    .expect("floor text")
}

#[test]
fn floor_passes_at_or_below_the_floor_and_refuses_above_both_numbers() {
    // Gaps: line 2 uncovered, arm 1 uncovered -> 1 line, 1 arm.
    let case = floor_lib_case(false, false, true);
    for target in [Target::Native, Target::Wasm] {
        write_floor_file(&case.root, target, "# header\nsrc/lib.rs\t1\t1\n");
        let output = floor(
            &case.lcov,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            target,
            &ctx(),
        )
        .expect("at the floor passes");
        assert_eq!(
            output,
            ["floor: 1 rows, 1 uncovered lines, 1 uncovered branch arms"]
        );
        // Below the floor passes judged alone too.
        write_floor_file(&case.root, target, "# header\nsrc/lib.rs\t2\t2\n");
        assert!(floor(
            &case.lcov,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            target,
            &ctx(),
        )
        .is_ok());
        // Above the floor refuses, naming the file and both numbers.
        write_floor_file(&case.root, target, "# header\nsrc/lib.rs\t0\t0\n");
        let error = floor(
            &case.lcov,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            target,
            &ctx(),
        )
        .expect_err("above the floor refuses");
        assert_eq!(
            error,
            "src/lib.rs: 1 uncovered lines, 1 uncovered branch arms; floor is 0 lines, 0 branch arms"
        );
        // A file with no row is a 0/0 floor.
        write_floor_file(&case.root, target, "# header\n");
        let error = floor(
            &case.lcov,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            target,
            &ctx(),
        )
        .expect_err("no row means zero");
        assert!(
            error.contains("src/lib.rs")
                && error.contains("floor is 0 lines, 0 branch arms (no row)"),
            "{error}"
        );
    }
}

#[test]
fn floor_refuses_missing_malformed_duplicate_out_of_order_and_outside_rows() {
    let case = floor_lib_case(false, false, true);
    // No floor file.
    let error = floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("missing floor file");
    assert!(
        error.starts_with("No floor file ") && error.contains("coverage-floor.native.tsv"),
        "{error}"
    );
    for (rows, needle) in [
        ("src/lib.rs\t1\n", "does not parse"),
        ("src/lib.rs\tone\t1\n", "does not parse"),
        ("src/lib.rs\t-1\t1\n", "does not parse"),
        ("src/lib.rs\t1\t1\nsrc/lib.rs\t1\t1\n", "appears twice"),
        ("src/z.rs\t1\t1\nsrc/a.rs\t1\t1\n", "out of order"),
        ("../outside.rs\t1\t1\n", "outside the repository"),
        ("/abs/outside.rs\t1\t1\n", "outside the repository"),
    ] {
        write_floor_file(&case.root, Target::Native, &format!("# header\n{rows}"));
        let error = floor(
            &case.lcov,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            Target::Native,
            &ctx(),
        )
        .expect_err("bad floor row refuses");
        assert!(error.contains(needle), "{error} for {rows:?}");
    }
}

#[test]
fn floor_refuses_unmeasured_and_deleted_rows_but_removes_deleted_on_write() {
    let case = floor_lib_case(false, false, true);
    // A row for a file in the tree but not in the report.
    fs::write(case.root.join("src/other.rs"), "three\n").expect("other source");
    write_floor_file(
        &case.root,
        Target::Native,
        "# h\nsrc/lib.rs\t1\t1\nsrc/other.rs\t1\t0\n",
    );
    let error = floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("not measured refuses");
    assert!(
        error.contains("src/other.rs") && error.contains("not measured"),
        "{error}"
    );
    // A row for a file that no longer exists says which command removes it.
    write_floor_file(
        &case.root,
        Target::Native,
        "# h\nsrc/gone.rs\t1\t0\nsrc/lib.rs\t1\t1\n",
    );
    let error = floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("deleted refuses");
    assert!(
        error.contains("src/gone.rs")
            && error.contains("ccid coverage floor --write")
            && error.contains("(1 lines, 0 branch arms)"),
        "{error}"
    );
    // --write removes it without refusing.
    let written = floor_write(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("write removes the gone row");
    assert!(
        written
            .output
            .iter()
            .any(|line| line.contains("src/gone.rs") && line.contains("row removed")),
        "{:?}",
        written.output
    );
    assert_eq!(floor_text(&case.root, Target::Native), "# coverage floor: uncovered lines and branch arms per file; written by ccid coverage floor --write\nsrc/lib.rs\t1\t1\n");
}

fn lower_floor(
    gaps: &BTreeMap<String, (usize, usize)>,
    root: &Path,
    target: Target,
) -> std::result::Result<Vec<String>, String> {
    let plan = floor_lower_plan(gaps, root, target, &ctx())?;
    if plan
        .output
        .iter()
        .any(|line| line.contains("has to be committed"))
    {
        floor_paths::write_floor_rows(root, &plan.path, &plan.rows)?;
    }
    Ok(plan.output)
}

#[test]
fn floor_run_lowers_removes_and_never_raises_or_adds() {
    // Fully covered: the row reaches 0/0 and is removed by the run lowering.
    let covered = floor_lib_case(true, true, true);
    write_floor_file(&covered.root, Target::Native, "# h\nsrc/lib.rs\t1\t1\n");
    let gaps = source_gaps(
        &covered.lcov,
        &covered.raw,
        &covered.annotated,
        &covered.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    let output = lower_floor(&gaps.gaps, &covered.root, Target::Native).expect("lower to zero");
    assert_eq!(
        output,
        [
            "floor: src/lib.rs: 1 lines, 1 branch arms -> removed (fully covered)",
            &format!(
                "floor: {} has to be committed",
                covered.root.join(".ci/coverage-floor.native.tsv").display()
            )
        ]
    );
    assert_eq!(floor_text(&covered.root, Target::Native), "# coverage floor: uncovered lines and branch arms per file; written by ccid coverage floor --write\n");
    // Fewer gaps: the lower number is written.
    let case = floor_lib_case(false, false, true);
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t2\t2\n");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    let output = lower_floor(&gaps.gaps, &case.root, Target::Native).expect("lower");
    assert_eq!(
        output,
        [
            "floor: src/lib.rs: 2 lines, 2 branch arms -> 1 lines, 1 branch arms",
            &format!(
                "floor: {} has to be committed",
                case.root.join(".ci/coverage-floor.native.tsv").display()
            )
        ]
    );
    assert!(floor_text(&case.root, Target::Native).contains("src/lib.rs\t1\t1\n"));
    // More gaps than the row: the run refuses and writes nothing.
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t0\t0\n");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    assert!(lower_floor(&gaps.gaps, &case.root, Target::Native).is_err());
    assert_eq!(
        floor_text(&case.root, Target::Native),
        "# h\nsrc/lib.rs\t0\t0\n"
    );
    // No row: the run refuses and adds none.
    write_floor_file(&case.root, Target::Native, "# h\n");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    assert!(lower_floor(&gaps.gaps, &case.root, Target::Native).is_err());
    assert_eq!(floor_text(&case.root, Target::Native), "# h\n");
}

#[test]
fn floor_write_raises_adds_and_prints_every_rise_for_both_targets() {
    let case = floor_lib_case(false, false, false); // 1 line, 2 arms
    for target in [Target::Native, Target::Wasm] {
        write_floor_file(&case.root, target, "# h\nsrc/lib.rs\t0\t1\n");
        let written = floor_write(
            &case.lcov,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            target,
            &ctx(),
        )
        .expect("write raises");
        assert_eq!(
            written.output,
            ["floor: src/lib.rs: 1 lines, 2 branch arms (was 0 lines, 1 branch arms)"]
        );
        assert!(floor_text(&case.root, target).contains("src/lib.rs\t1\t2\n"));
        // A run with no floor file yet: --write creates it with a new row.
        let fresh = floor_lib_case(false, true, true); // 1 line, 0 arms
        let written = floor_write(
            &fresh.lcov,
            &fresh.raw,
            &fresh.annotated,
            &fresh.root,
            &[],
            target,
            &ctx(),
        )
        .expect("write creates");
        assert_eq!(
            written.output,
            ["floor: src/lib.rs: new row 1 lines, 0 branch arms"]
        );
    }
}

#[test]
fn floor_and_paths_refuse_a_broken_report_exactly_as_the_source_gate() {
    let case = floor_lib_case(false, false, true);
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t5\t5\n");
    let broken = case.lcov.replace("LH:1", "LH:2");
    let source_error = refused(&gate(
        &broken,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    ));
    assert_eq!(
        floor(
            &broken,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            Target::Native,
            &ctx(),
        )
        .expect_err("floor refuses"),
        source_error
    );
    assert_eq!(
        paths_gate(
            &broken,
            &case.raw,
            &case.annotated,
            &case.root,
            &[],
            Target::Native,
            &ctx_full(&["src/lib.rs"]),
        )
        .expect_err("paths refuses"),
        source_error
    );
}

#[test]
fn paths_requires_full_coverage_of_named_files_and_folders() {
    let covered = floor_lib_case(true, true, true);
    assert_eq!(
        paths_gate(
            &covered.lcov,
            &covered.raw,
            &covered.annotated,
            &covered.root,
            &[],
            Target::Native,
            &ctx_full(&["src", "src/lib.rs"]),
        )
        .expect("fully covered"),
        ["paths: 1 files fully covered"]
    );
    assert_eq!(
        paths_gate(
            &covered.lcov,
            &covered.raw,
            &covered.annotated,
            &covered.root,
            &[],
            Target::Wasm,
            &ctx_full(&["src/lib.rs"]),
        )
        .expect("wasm fully covered"),
        ["paths: 1 files fully covered"]
    );
    let case = floor_lib_case(false, false, true);
    let error = paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx_full(&["src/lib.rs"]),
    )
    .expect_err("gap refuses");
    assert_eq!(error, "src/lib.rs: 1 uncovered lines, 1 uncovered branch arms (required by full entry src/lib.rs)");
    let error = paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx_full(&["src"]),
    )
    .expect_err("folder gap refuses");
    assert!(error.contains("required by full entry src"), "{error}");
    let error = paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx_full(&["src/missing.rs"]),
    )
    .expect_err("no match refuses");
    assert_eq!(error, "full entry src/missing.rs matches no measured file");
    let error = paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx_full(&["../outside.rs"]),
    )
    .expect_err("outside refuses");
    assert!(
        error.contains("not a path inside the repository"),
        "{error}"
    );
}

#[test]
fn paths_gate_exclusions_still_apply() {
    // Excluding the uncovered line and arm leaves no gap for paths.
    let case = floor_lib_case(false, false, true);
    let line_exclusion = Exclusion {
        file: "src/lib.rs".to_owned(),
        line: 2,
        source: Some("two".to_owned()),
        context: None,
        reason: "unreachable here".to_owned(),
        evidence: None,
        targets: vec!["native".to_owned()],
        branch: None,
        evidence_sources: None,
        evidence_packages: None,
        evidence_locked: None,
    };
    let mut branch_exclusion = line_exclusion.clone();
    branch_exclusion.line = 1;
    branch_exclusion.source = Some("one".to_owned());
    branch_exclusion.branch = Some(toml::Value::Table(
        [
            ("block".to_owned(), toml::Value::Integer(0)),
            ("id".to_owned(), toml::Value::Integer(0)),
        ]
        .into_iter()
        .collect(),
    ));
    // The branch exclusion needs the source hash pin.
    use sha2::Digest;
    let digest = format!(
        "{:x}",
        sha2::Sha256::digest(fs::read(case.root.join("src/lib.rs")).expect("source bytes"))
    );
    let mut table = toml::map::Map::new();
    table.insert("src/lib.rs".to_owned(), toml::Value::String(digest));
    let sources = toml::Value::Table(table);
    branch_exclusion.evidence_sources = Some(sources);
    let exclusions = vec![line_exclusion, branch_exclusion];
    assert!(paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &exclusions,
        Target::Native,
        &ctx_full(&["src/lib.rs"]),
    )
    .is_ok());
    write_floor_file(&case.root, Target::Native, "# h\n");
    assert!(floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &exclusions,
        Target::Native,
        &ctx(),
    )
    .is_ok());
}

#[test]
fn floor_and_paths_manifest_combinations_and_source_refusal() {
    let gates = |text: &str| parse_config(&format!("[coverage]\n{text}\n")).validate_run();
    assert_eq!(gates("gates = [\"floor\"]"), Ok(vec![Gate::Floor]));
    assert_eq!(
        gates("gates = [\"paths\", \"floor\"]\nfull = [\"src/lib.rs\"]"),
        Ok(vec![Gate::Paths, Gate::Floor])
    );
    assert_eq!(
        gates("gates = [\"floor\", \"totals\"]"),
        Ok(vec![Gate::Floor, Gate::Totals])
    );
    assert_eq!(
        gates("gates = [\"paths\", \"totals\"]\nfull = [\"src/core\"]"),
        Ok(vec![Gate::Paths, Gate::Totals])
    );
    assert_eq!(
        gates("gates = [\"source\", \"totals\"]"),
        Ok(vec![Gate::Source, Gate::Totals])
    );
    let error = gates("gates = [\"source\", \"floor\"]").expect_err("source with floor refuses");
    assert_eq!(
        error,
        "[coverage] source and floor cannot run together: full coverage leaves no room for a floor"
    );
    let error = gates("gates = [\"floor\", \"source\"]").expect_err("floor with source refuses");
    assert!(
        error.contains("full coverage leaves no room for a floor"),
        "{error}"
    );
    let error = gates("full = [\"src/lib.rs\"]").expect_err("full without paths refuses");
    assert_eq!(error, "[coverage] full needs the paths gate in gates");
    let error = gates("gates = [\"paths\"]").expect_err("paths without full refuses");
    assert_eq!(error, "[coverage] the paths gate needs full");
    // The diff gate runs with every other gate except source.
    assert_eq!(
        gates("gates = [\"diff\", \"floor\"]"),
        Ok(vec![Gate::Diff, Gate::Floor])
    );
    assert_eq!(
        gates("gates = [\"diff\", \"totals\", \"paths\"]\nfull = [\"src\"]"),
        Ok(vec![Gate::Diff, Gate::Totals, Gate::Paths])
    );
    let error = gates("gates = [\"source\", \"diff\"]").expect_err("source with diff refuses");
    assert_eq!(
        error,
        "[coverage] source and diff cannot run together: full coverage leaves no room for a diff gate"
    );
    // A manifest without the new keys behaves exactly as before.
    let config = Config::default();
    assert!(config.full.is_none());
    assert_eq!(config.validate_run(), Ok(vec![Gate::Source]));
}

#[test]
fn command_floor_judges_and_writes_with_exit_codes() {
    let case = floor_lib_case(false, false, true);
    fs::copy(case.root.join("src/lib.rs"), case.root.join("src/lib.rs")).ok();
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov file");
    fs::write(
        case.root.join("coverage.json"),
        serde_json::to_string(&case.raw).expect("json"),
    )
    .expect("json file");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt file");
    let floor_action = |write: bool, target: &str| Action::Floor {
        lcov: PathBuf::from("coverage.lcov"),
        json: PathBuf::from("coverage.json"),
        annotated: PathBuf::from("coverage.txt"),
        target: target.to_owned(),
        write,
        repo: case.root.clone(),
        manifest: PathBuf::from(".ci/ccid.toml"),
        require_sources: None,
    };
    // Judging with no floor file refuses (exit 1) and writes nothing.
    assert_eq!(run(floor_action(false, "native")).expect("returns"), 1);
    assert!(!case.root.join(".ci/coverage-floor.native.tsv").exists());
    // --write creates it, both targets under their own names.
    assert_eq!(run(floor_action(true, "native")).expect("writes"), 0);
    assert!(floor_text(&case.root, Target::Native).contains("src/lib.rs\t1\t1\n"));
    assert_eq!(run(floor_action(true, "wasm")).expect("writes wasm"), 0);
    assert!(floor_text(&case.root, Target::Wasm).contains("src/lib.rs\t1\t1\n"));
    // Judging at the floor passes.
    assert_eq!(run(floor_action(false, "native")).expect("judges"), 0);
    // An unknown target refuses with exit 1.
    assert_eq!(
        run(floor_action(false, "macos")).expect("unknown target"),
        1
    );
}

#[test]
fn floor_write_reports_a_git_move_instead_of_a_rise() {
    let case = floor_lib_case(false, false, true);
    // The old path's row stands; git reports src/lib.rs as moved from src/old.rs.
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&case.root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.invalid"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(case.root.join("src/old.rs"), "one\ntwo\n").expect("old source");
    fs::remove_file(case.root.join("src/lib.rs")).expect("move source away");
    git(&["add", "-A"]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
    fs::remove_file(case.root.join("src/old.rs")).expect("remove old");
    fs::write(case.root.join("src/lib.rs"), "one\ntwo\n").expect("moved source");
    git(&["add", "-A"]);
    write_floor_file(&case.root, Target::Native, "# h\nsrc/old.rs\t1\t1\n");
    let written = floor_write(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("write after move");
    assert!(
        written
            .output
            .iter()
            .any(|line| line.contains("src/lib.rs") && line.contains("moved from src/old.rs")),
        "{:?}",
        written.output
    );
    assert!(floor_text(&case.root, Target::Native).contains("src/lib.rs\t1\t1\n"));
}

/// A small real git repository holding `src/lib.rs` (lines 1 and 2, two branch
/// arms on line 1), so the diff gate judges real git output.
struct DiffRepo {
    _directory: tempfile::TempDir,
    root: PathBuf,
    base: String,
}

fn diff_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn diff_repo() -> DiffRepo {
    let directory = tempfile::tempdir().expect("diff directory");
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "one\ntwo\n").expect("source");
    diff_git(&root, &["init", "-q"]);
    diff_git(&root, &["config", "user.email", "t@example.invalid"]);
    diff_git(&root, &["config", "user.name", "t"]);
    diff_git(&root, &["config", "commit.gpgsign", "false"]);
    diff_git(&root, &["add", "-A"]);
    diff_git(
        &root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "one"],
    );
    let base = diff_git(&root, &["rev-parse", "HEAD"]);
    DiffRepo {
        _directory: directory,
        root,
        base,
    }
}

/// Reports for `src/lib.rs` of `repo` with the given coverage of line 2 and
/// of the two arms on line 1.
fn diff_reports(
    repo: &Path,
    line2_covered: bool,
    arm1_covered: bool,
    arm2_covered: bool,
) -> (String, serde_json::Value, String) {
    let shown = |covered: bool| if covered { "1" } else { "0" };
    let lcov = format!(
        "SF:{}/src/lib.rs\nDA:1,1\nDA:2,{}\nLF:2\nLH:{}\nBRDA:1,0,0,{}\nBRDA:1,0,1,{}\nBRF:2\nBRH:{}\nend_of_record\n",
        repo.display(),
        if line2_covered { 1 } else { 0 },
        if line2_covered { 2 } else { 1 },
        if arm1_covered { 1 } else { 0 },
        if arm2_covered { 1 } else { 0 },
        u8::from(arm1_covered) + u8::from(arm2_covered),
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", repo.display()),
            "branches": [[1, 1, 1, 2, 2, 1, 0, 0, 4]],
            "summary": {
                "lines": {"count": 2, "covered": if line2_covered { 2 } else { 1 }},
                "branches": {"count": 2, "covered": u8::from(arm1_covered) + u8::from(arm2_covered)},
            },
        }]}],
    });
    let annotated = format!(
        "{}/src/lib.rs:\n 1| 1|one\n 2| {}|two\n",
        repo.display(),
        shown(line2_covered)
    );
    (lcov, raw, annotated)
}

fn env_map() -> Environment {
    Environment::new()
}

fn ctx() -> GateContext {
    GateContext {
        ignores: Vec::new(),
        base: None,
        full: Vec::new(),
        environment: Environment::new(),
        defer_unmeasured: false,
    }
}

fn ctx_full(full: &[&str]) -> GateContext {
    let mut c = ctx();
    c.full = full.iter().map(|s| s.to_string()).collect();
    c
}

fn ctx_req(_dir: &str) -> GateContext {
    ctx()
}

fn ctx_req_base(dir: &str, base: &str) -> GateContext {
    let mut c = ctx_req(dir);
    c.base = Some(base.to_owned());
    c
}

fn ctx_base(base: &str) -> GateContext {
    let mut c = ctx();
    c.base = Some(base.to_owned());
    c
}

fn ctx_env_of(env: &Environment) -> GateContext {
    let mut c = ctx();
    c.environment = env.clone();
    c
}

fn diff_judge(
    repo: &DiffRepo,
    reports: &(String, serde_json::Value, String),
) -> std::result::Result<Vec<String>, String> {
    diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
}

#[test]
fn diff_refuses_an_added_uncovered_line_and_judges_a_covered_one() {
    let repo = diff_repo();
    // Line 3 is added in the working tree; the reports measure it uncovered.
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    let (lcov3, raw3, annotated3) = diff_three_reports(&repo.root, true, false, true, true);
    let error = diff_gate(
        &lcov3,
        &raw3,
        &annotated3,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("added uncovered line refuses");
    assert_eq!(error, "src/lib.rs: uncovered changed lines 3");
    // Covered: the added line passes and is judged.
    let (lcov3, raw3, annotated3) = diff_three_reports(&repo.root, true, true, true, true);
    let output = diff_gate(
        &lcov3,
        &raw3,
        &annotated3,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect("covered added line passes");
    assert_eq!(output.len(), 1);
    assert!(
        output[0].contains(&format!("base {} ", &repo.base[..12])),
        "{output:?}"
    );
    assert!(output[0].contains("changed lines"), "{output:?}");
}

/// Reports for `src/lib.rs` with a third emitted line.
fn diff_three_reports(
    repo: &Path,
    line2_covered: bool,
    line3_covered: bool,
    arm1_covered: bool,
    arm2_covered: bool,
) -> (String, serde_json::Value, String) {
    let (mut lcov, mut raw, mut annotated) =
        diff_reports(repo, line2_covered, arm1_covered, arm2_covered);
    let covered = u8::from(line2_covered) + u8::from(line3_covered) + 1;
    lcov = lcov.replace(
        &format!(
            "DA:2,{}\nLF:2\nLH:{}",
            if line2_covered { 1 } else { 0 },
            u8::from(line2_covered) + 1
        ),
        &format!(
            "DA:2,{}\nDA:3,{}\nLF:3\nLH:{}",
            if line2_covered { 1 } else { 0 },
            if line3_covered { 1 } else { 0 },
            covered
        ),
    );
    raw["data"][0]["files"][0]["summary"]["lines"] =
        serde_json::json!({"count": 3, "covered": covered});
    annotated.push_str(&format!(
        " 3| {}|three\n",
        if line3_covered { 1 } else { 0 }
    ));
    (lcov, raw, annotated)
}

#[test]
fn diff_refuses_a_changed_uncovered_line_and_passes_an_unchanged_one() {
    let repo = diff_repo();
    // Change line 2 in the working tree; line 2 uncovered refuses.
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("changed line");
    let reports = diff_reports(&repo.root, false, true, true);
    let error = diff_judge(&repo, &reports).expect_err("changed uncovered line refuses");
    assert_eq!(error, "src/lib.rs: uncovered changed lines 2");
    // Restore the file: the tree is clean against a base that is HEAD, so
    // there is nothing to judge.
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\n").expect("restored line");
    let error = diff_judge(&repo, &reports).expect_err("clean tree against HEAD refuses");
    assert!(
        error.contains("nothing to judge: the base is HEAD itself"),
        "{error}"
    );
    // A covered changed line passes and is judged.
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("changed line");
    let covered = diff_reports(&repo.root, true, true, true);
    let output = diff_judge(&repo, &covered).expect("covered changed line passes");
    assert!(output[0].contains("1 changed lines"), "{output:?}");
}

#[test]
fn diff_refuses_an_uncovered_arm_on_a_changed_line_once() {
    let repo = diff_repo();
    // Line 1 changed; both of its arms uncovered, the line listed once.
    fs::write(repo.root.join("src/lib.rs"), "ONE\ntwo\n").expect("changed line");
    let reports = diff_reports(&repo.root, true, false, false);
    let error = diff_judge(&repo, &reports).expect_err("uncovered arms on a changed line refuse");
    assert_eq!(error, "src/lib.rs: uncovered changed lines 1");
    // The same arms on a clean tree against HEAD refuse as nothing to judge.
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\n").expect("restored");
    assert!(diff_judge(&repo, &reports)
        .expect_err("clean")
        .contains("nothing to judge"));
}

#[test]
fn diff_counts_a_renamed_file_only_with_its_changed_lines() {
    let repo = diff_repo();
    diff_git(&repo.root, &["mv", "src/lib.rs", "src/renamed.rs"]);
    // One line changed in the rename; line 1 stays as it was. The reports
    // measure the new path (renamed.rs) and line 2 is uncovered.
    fs::write(repo.root.join("src/renamed.rs"), "one\nTWO\n").expect("changed renamed line");
    let (mut lcov, mut raw, mut annotated) = diff_reports(&repo.root, false, true, true);
    lcov = lcov.replace("src/lib.rs", "src/renamed.rs");
    raw["data"][0]["files"][0]["filename"] =
        serde_json::json!(format!("{}/src/renamed.rs", repo.root.display()));
    annotated = annotated.replace("src/lib.rs", "src/renamed.rs");
    annotated = annotated.replace("|two", "|TWO");
    let error = diff_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("changed line of a renamed file refuses");
    assert_eq!(error, "src/renamed.rs: uncovered changed lines 2");
    // Without the change the rename alone judges nothing: line 1's arms are
    // covered and line 2 is unchanged, so the gate passes.
    fs::write(repo.root.join("src/renamed.rs"), "one\ntwo\n").expect("unchanged renamed");
    let (lcov, raw, annotated) = diff_reports(&repo.root, false, true, true);
    let lcov = lcov.replace("src/lib.rs", "src/renamed.rs");
    let mut raw = raw;
    raw["data"][0]["files"][0]["filename"] =
        serde_json::json!(format!("{}/src/renamed.rs", repo.root.display()));
    let annotated = annotated.replace("src/lib.rs", "src/renamed.rs");
    assert!(diff_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .is_ok());
}

#[test]
fn diff_counts_an_untracked_measured_source_whole() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/other.rs"), "a\nb\n").expect("untracked source");
    let lcov = format!(
        "SF:{}/src/other.rs\nDA:1,1\nDA:2,0\nLF:2\nLH:1\nBRF:0\nBRH:0\nend_of_record\n",
        repo.root.display()
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/other.rs", repo.root.display()),
            "branches": [],
            "summary": {
                "lines": {"count": 2, "covered": 1},
                "branches": {"count": 0, "covered": 0},
            },
        }]}],
    });
    let annotated = format!("{}/src/other.rs:\n 1| 1|a\n 2| 0|b\n", repo.root.display());
    let error = diff_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("untracked uncovered line refuses");
    assert_eq!(error, "src/other.rs: uncovered changed lines 2");
}

#[test]
fn diff_reads_every_path_and_line_git_can_write() {
    let directory = tempfile::tempdir().expect("diff directory");
    let top = directory.path();
    diff_git(top, &["init", "-q"]);
    diff_git(top, &["config", "user.email", "t@example.invalid"]);
    diff_git(top, &["config", "user.name", "t"]);
    // The repository's own configuration does not change the answer.
    diff_git(top, &["config", "diff.noprefix", "true"]);
    let root = top.join("part");
    fs::create_dir_all(root.join("src")).expect("src");
    for file in ["src/a b.rs", "src/ü.rs", "src/z.rs"] {
        fs::write(root.join(file), "one\n-- gone\ntwo").expect("source");
    }
    diff_git(top, &["add", "-A"]);
    diff_git(top, &["commit", "-qm", "one"]);
    let base = diff_git(top, &["rev-parse", "HEAD"]);
    // Changed lines that look like the headers of a diff, and a last line without its end.
    for file in ["src/a b.rs", "src/ü.rs", "src/z.rs"] {
        fs::write(root.join(file), "one\n++ /dev/null\ntwo\n@@ x").expect("change");
    }
    fs::write(root.join(".gitignore"), "made.rs\n").expect("ignore");
    fs::write(root.join("src/made.rs"), "a").expect("ignored source");
    let measured = ["src/a b.rs", "src/ü.rs", "src/z.rs", "src/made.rs"];
    let measured: BTreeSet<String> = measured.map(str::to_owned).into();
    let changed = diff::changed_lines(&root, &base, &measured, &ctx()).expect("changed lines");
    let all = |file: &str| changed[file].iter().copied().collect::<Vec<_>>();
    for file in ["src/a b.rs", "src/ü.rs", "src/z.rs"] {
        assert_eq!(all(file), [2, 3, 4], "{file}");
    }
    assert_eq!(all("src/made.rs"), [1]);
    // A path git has to quote is refused, not skipped.
    fs::write(root.join("src/q\"q.rs"), "one\n").expect("source");
    diff_git(top, &["add", "-A"]);
    let refused = diff::changed_lines(&root, &base, &measured, &ctx());
    assert_eq!(
        refused.expect_err("a quoted path"),
        "Diff gate: the git diff output does not parse"
    );
}

#[test]
fn diff_base_from_the_environment_and_the_flag_and_refusals() {
    let repo = diff_repo();
    // A second commit, so HEAD differs from the named base (the base is an
    // ancestor, not HEAD itself); the change is judged against it.
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    diff_git(&repo.root, &["add", "-A"]);
    diff_git(
        &repo.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "two"],
    );
    let reports = diff_reports(&repo.root, false, true, true);
    // The environment handed in names the base when no flag does.
    let mut env = Environment::new();
    env.insert("CCID_PUSH_BEFORE".into(), repo.base.clone().into());
    let outcome = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_env_of(&env),
    );
    let error = outcome.expect_err("environment base judges the change");
    assert!(error.contains("uncovered changed lines 2"), "{error}");
    // A base that is not a commit of this repository refuses.
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base("0123456789abcdef0123456789abcdef01234567"),
    )
    .expect_err("unknown base refuses");
    assert!(
        error.contains("is not a commit of this repository"),
        "{error}"
    );
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base("not-a-commit"),
    )
    .expect_err("unparseable base refuses");
    assert!(
        error.contains("is not a commit of this repository"),
        "{error}"
    );
}

/// Run `diff` with `CCID_PUSH_BEFORE` set to `value` (removed when `None`),
/// restoring whatever the process environment held before. The existing
/// environment test sets the variable the same way.
fn diff_gate_with_push_base(
    repo: &DiffRepo,
    reports: &(String, serde_json::Value, String),
    value: &str,
) -> std::result::Result<Vec<String>, String> {
    let mut env = Environment::new();
    env.insert("CCID_PUSH_BEFORE".into(), value.into());
    diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_env_of(&env),
    )
}

/// A second commit on top of the first, so `HEAD` differs from `repo.base`
/// and a change to it is judged against either. Returns the new `HEAD`.
fn diff_second_commit(repo: &DiffRepo) -> String {
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("second commit change");
    diff_git(&repo.root, &["add", "-A"]);
    diff_git(
        &repo.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "two"],
    );
    diff_git(&repo.root, &["rev-parse", "HEAD"])
}

#[test]
fn diff_push_base_names_its_source_and_a_head_base_refuses() {
    let repo = diff_repo();
    let head = diff_second_commit(&repo);
    // Line 2 was changed by the second commit and is clean in the tree: the
    // reports say it is uncovered, so the gate judges it against the base.
    let reports = diff_reports(&repo.root, false, true, true);
    // A base that is an ancestor decides, and the success line names where
    // the base came from.
    let covered = diff_reports(&repo.root, true, true, true);
    let output =
        diff_gate_with_push_base(&repo, &covered, &repo.base).expect("push-before base passes");
    assert!(
        output[0].contains("CCID_PUSH_BEFORE") && output[0].contains(&repo.base[..12]),
        "{output:?}"
    );
    // The same base judges the uncovered change.
    let error =
        diff_gate_with_push_base(&repo, &reports, &repo.base).expect_err("push-before base judges");
    assert!(error.contains("uncovered changed lines 2"), "{error}");
    // Naming HEAD itself refuses, never an empty diff.
    let error =
        diff_gate_with_push_base(&repo, &reports, &head).expect_err("base equal to HEAD refuses");
    assert!(
        error.contains("nothing to judge: the base is HEAD itself"),
        "{error}"
    );
}

#[test]
fn diff_push_base_empty_or_all_zeros_falls_back_to_the_merge_base() {
    let repo = diff_repo();
    let _head = diff_second_commit(&repo);
    // origin/main points at the first commit, so the merge base is `repo.base`.
    diff_git(
        &repo.root,
        &["update-ref", "refs/remotes/origin/main", &repo.base],
    );
    let reports = diff_reports(&repo.root, false, true, true);
    // A new branch (or an unset value) is as if the variable were not set:
    // the merge base decides, and the change since it is judged.
    for value in ["", "0000000000000000000000000000000000000000", "   "] {
        let error = diff_gate_with_push_base(&repo, &reports, value)
            .expect_err("empty or all-zero base falls back");
        assert!(
            error.contains("uncovered changed lines 2"),
            "{value:?}: {error}"
        );
    }
    let covered = diff_reports(&repo.root, true, true, true);
    let output = diff_gate_with_push_base(&repo, &covered, "").expect("falls back");
    assert!(output[0].contains("(merge base)"), "{output:?}");
}

#[test]
fn diff_push_base_that_is_no_ancestor_falls_back_to_the_merge_base() {
    let repo = diff_repo();
    // A side branch off the first commit, never merged: its tip is no
    // ancestor of HEAD (a forced push's previous tip).
    diff_git(&repo.root, &["checkout", "-qb", "side"]);
    fs::write(repo.root.join("src/lib.rs"), "one\nside\n").expect("side change");
    diff_git(&repo.root, &["add", "-A"]);
    diff_git(
        &repo.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "side"],
    );
    let side = diff_git(&repo.root, &["rev-parse", "HEAD"]);
    diff_git(&repo.root, &["checkout", "-q", "-"]);
    let _head = diff_second_commit(&repo);
    // origin/main names the merge base, the first commit.
    diff_git(
        &repo.root,
        &["update-ref", "refs/remotes/origin/main", &repo.base],
    );
    let reports = diff_reports(&repo.root, false, true, true);
    let error = diff_gate_with_push_base(&repo, &reports, &side)
        .expect_err("a non-ancestor base falls back to the merge base");
    assert!(error.contains("uncovered changed lines 2"), "{error}");
    let covered = diff_reports(&repo.root, true, true, true);
    let output = diff_gate_with_push_base(&repo, &covered, &side).expect("merge base passes");
    assert!(output[0].contains("(merge base)"), "{output:?}");
}

#[test]
fn diff_push_base_absent_in_a_shallow_clone_refuses_without_fetching() {
    let repo = diff_repo();
    let _head = diff_second_commit(&repo);
    // A shallow clone of the two-commit history holding only HEAD: the first
    // commit is its parent, there by `--depth=1` only as the boundary.
    let shallow_dir = tempfile::tempdir().expect("shallow directory");
    let cloned = Command::new("git")
        .args([
            "clone",
            "-q",
            "--no-local",
            "--depth",
            "1",
            &format!("file://{}", repo.root.display()),
        ])
        .current_dir(shallow_dir.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("clone");
    assert!(
        cloned.status.success(),
        "clone: {}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    let clone_root = shallow_dir
        .path()
        .join(repo.root.file_name().expect("name"));
    // The push-before variable names the first commit, which the shallow
    // clone does not hold: the gate fetches nothing, no merge base exists
    // in a depth-1 clone, and the gate refuses.
    let clone_repo = DiffRepo {
        _directory: shallow_dir,
        root: clone_root,
        base: repo.base.clone(),
    };
    let reports = diff_reports(&clone_repo.root, false, true, true);
    let error = diff_gate_with_push_base(&clone_repo, &reports, &repo.base)
        .expect_err("an absent push-before base in a shallow clone refuses");
    assert!(error.contains("not a commit"), "{error}");
}

#[test]
fn diff_refuses_when_no_base_can_be_told_in_a_shallow_clone() {
    let repo = diff_repo();
    // A shallow clone holding only HEAD: no merge base with any remote head.
    let shallow_dir = tempfile::tempdir().expect("shallow directory");
    let shallow = shallow_dir.path();
    let cloned = Command::new("git")
        .args([
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{}", repo.root.display()),
        ])
        .current_dir(shallow)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("clone");
    assert!(
        cloned.status.success(),
        "clone: {}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    // The clone's origin has the one commit; shallow still means no parent
    // to judge against when HEAD is its own merge base.
    let clone_root = shallow.join(repo.root.file_name().expect("name"));
    let reports = diff_reports(&clone_root, true, true, true);
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &clone_root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("no base in a shallow clone refuses");
    assert!(error.contains("no base"), "{error}");
}

#[test]
fn diff_judges_the_last_commit_when_head_is_its_own_merge_base() {
    let repo = diff_repo();
    // A second commit changes line 2; origin/main points at HEAD, so the
    // merge base is HEAD itself and the clean tree judges HEAD's parent.
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    diff_git(&repo.root, &["add", "-A"]);
    diff_git(
        &repo.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "two"],
    );
    let head = diff_git(&repo.root, &["rev-parse", "HEAD"]);
    diff_git(
        &repo.root,
        &["update-ref", "refs/remotes/origin/main", &head],
    );
    let reports = diff_reports(&repo.root, false, true, true);
    let output = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx(),
    );
    let error = output.expect_err("the last commit's change is judged");
    assert!(error.contains("uncovered changed lines 2"), "{error}");
}

#[test]
fn diff_refuses_a_broken_report_exactly_as_the_source_gate() {
    let repo = diff_repo();
    let (lcov, raw, annotated) = diff_reports(&repo.root, false, false, true);
    let broken = lcov.replace("LH:1", "LH:2");
    let source_error = refused(&gate(
        &broken,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
    ));
    assert_eq!(
        diff_gate(
            &broken,
            &raw,
            &annotated,
            &repo.root,
            &[],
            Target::Native,
            &ctx_base(&repo.base),
        )
        .expect_err("diff refuses"),
        source_error
    );
}

#[test]
fn diff_refuses_an_uncovered_arm_whose_line_is_covered() {
    let repo = diff_repo();
    // Line 1 changed and is executed, but one of its arms is not.
    fs::write(repo.root.join("src/lib.rs"), "ONE\ntwo\n").expect("changed line");
    let reports = diff_reports(&repo.root, true, false, true);
    let error =
        diff_judge(&repo, &reports).expect_err("uncovered arm on a covered changed line refuses");
    assert_eq!(error, "src/lib.rs: uncovered changed lines 1");
    // Both arms covered: the changed covered line passes and judges its arms.
    let covered = diff_reports(&repo.root, true, true, true);
    let output = diff_judge(&repo, &covered).expect("covered arms pass");
    assert!(output[0].contains("2 changed branch arms"), "{output:?}");
}

#[test]
fn floor_with_require_sources_refuses_an_unmeasured_source() {
    // Every `**/*.rs` below the directory must be measured, as with totals:
    // the run refuses before lowering writes anything.
    let case = floor_lib_case(false, false, true);
    fs::write(case.root.join("src/other.rs"), "three\n").expect("unmeasured source");
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t1\t1\n");
    let error = check_require_sources(
        &case.root,
        &case.root.join("src"),
        &BTreeSet::from(["src/lib.rs".to_owned()]),
        &[],
    )
    .expect_err("unmeasured source under require_sources refuses");
    assert!(
        error.starts_with("Missing production sources: ") && error.contains("src/other.rs"),
        "{error}"
    );
}

#[test]
fn command_diff_judges_with_exit_codes() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let (lcov, raw, annotated) = diff_reports(&repo.root, false, true, true);
    fs::write(repo.root.join("coverage.lcov"), &lcov).expect("lcov file");
    fs::write(
        repo.root.join("coverage.json"),
        serde_json::to_string(&raw).expect("json"),
    )
    .expect("json file");
    fs::write(repo.root.join("coverage.txt"), &annotated).expect("txt file");
    let action = |base: String| Action::Diff {
        lcov: PathBuf::from("coverage.lcov"),
        json: PathBuf::from("coverage.json"),
        annotated: PathBuf::from("coverage.txt"),
        target: "native".to_owned(),
        repo: repo.root.clone(),
        manifest: PathBuf::from(".ci/ccid.toml"),
        base: Some(base),
    };
    // An uncovered changed line refuses with exit 1.
    assert_eq!(run(action(repo.base.clone())).expect("refuses"), 1);
    // An unknown target refuses with exit 1.
    let mut unknown = action(repo.base.clone());
    if let Action::Diff { target, .. } = &mut unknown {
        *target = "macos".to_owned();
    }
    assert_eq!(run(unknown).expect("unknown target"), 1);
    // Covered changed line: exit 0.
    let (lcov, raw, annotated) = diff_reports(&repo.root, true, true, true);
    fs::write(repo.root.join("coverage.lcov"), &lcov).expect("lcov file");
    fs::write(
        repo.root.join("coverage.json"),
        serde_json::to_string(&raw).expect("json"),
    )
    .expect("json file");
    fs::write(repo.root.join("coverage.txt"), &annotated).expect("txt file");
    assert_eq!(run(action(repo.base.clone())).expect("passes"), 0);
}

#[test]
fn diff_config_base_and_exclusions() {
    // Exclusions apply as in the other gates: an excluded changed line is
    // not a gap.
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let reports = diff_reports(&repo.root, false, true, true);
    let exclusion = Exclusion {
        file: "src/lib.rs".to_owned(),
        line: 2,
        source: Some("TWO".to_owned()),
        context: None,
        reason: "unreachable here".to_owned(),
        evidence: None,
        targets: vec!["native".to_owned()],
        branch: None,
        evidence_sources: None,
        evidence_packages: None,
        evidence_locked: None,
    };
    assert!(diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[exclusion],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .is_ok());
}

// Regression tests for the floor, paths and diff findings.

fn git_repo_at(root: &Path) {
    diff_git(root, &["init", "-q"]);
    diff_git(root, &["config", "user.email", "t@example.invalid"]);
    diff_git(root, &["config", "user.name", "t"]);
    diff_git(root, &["config", "commit.gpgsign", "false"]);
}

fn two_file_reports(
    root: &Path,
    lib_covered: bool,
    other_covered: bool,
) -> (String, serde_json::Value, String) {
    let one = |covered: bool| if covered { 1 } else { 0 };
    let lcov = format!(
        "SF:{r}/src/lib.rs\nDA:1,1\nDA:2,{a}\nLF:2\nLH:{b}\nBRDA:1,0,0,1\nBRDA:1,0,1,1\nBRF:2\nBRH:2\nend_of_record\nSF:{r}/src/other.rs\nDA:1,{c}\nDA:2,1\nLF:2\nLH:{d}\nBRF:0\nBRH:0\nend_of_record\n",
        r = root.display(), a = one(lib_covered), b = 1 + u8::from(lib_covered), c = one(other_covered), d = 1 + u8::from(other_covered),
    );
    let raw = serde_json::json!({"type":"llvm.coverage.json.export","data":[{"files":[
        {"filename":format!("{r}/src/lib.rs",r=root.display()),"branches":[[1,1,1,2,2,1,0,0,4]],"summary":{"lines":{"count":2,"covered":1+u8::from(lib_covered)},"branches":{"count":2,"covered":2}}},
        {"filename":format!("{r}/src/other.rs",r=root.display()),"branches":[],"summary":{"lines":{"count":2,"covered":1+u8::from(other_covered)},"branches":{"count":0,"covered":0}}},
    ]}]});
    let annotated = format!(
        "{p}/src/lib.rs:\n 1| 1|one\n 2| {}|two\n{p}/src/other.rs:\n 1| {}|a\n 2| 1|b\n",
        one(lib_covered),
        one(other_covered),
        p = root.display()
    );
    (lcov, raw, annotated)
}

#[test]
fn flag_and_push_before_naming_head_refuse_on_a_clean_tree() {
    let repo = diff_repo();
    let head = diff_second_commit(&repo);
    let error = diff::resolved_base(&repo.root, Some(&head), None, &[]).expect_err("flag HEAD");
    assert!(
        error.contains("nothing to judge: the base is HEAD itself"),
        "{error}"
    );
    // The push-before value handed in, not the process environment.
    let error = diff::resolved_base(&repo.root, None, Some(&head), &[]).expect_err("env HEAD");
    assert!(
        error.contains("nothing to judge: the base is HEAD itself"),
        "{error}"
    );
    let (base, source) =
        diff::resolved_base(&repo.root, None, Some(&repo.base), &[]).expect("env ancestor");
    assert_eq!(base, repo.base);
    assert_eq!(source, diff::BaseSource::PushBefore);
}

#[test]
fn paths_folder_with_an_unmeasured_source_refuses_and_require_sources_may_run_with_each_new_gate() {
    let case = floor_lib_case(true, true, true);
    fs::write(case.root.join("src/other.rs"), "pub fn other() {}\n").expect("other");
    let error = paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx_full(&["src"]),
    )
    .expect_err("unmeasured in full folder");
    assert!(error.contains("src/other.rs"), "{error}");
    // require_sources is allowed with every new gate.
    for g in ["paths", "diff", "floor"] {
        let extra = if g == "paths" {
            "\nfull = [\"src\"]"
        } else {
            ""
        };
        assert!(
            parse_config(&format!(
                "[coverage]\ngates = [\"{g}\"]\nrequire_sources = \"src\"{extra}\n"
            ))
            .validate_run()
            .is_ok(),
            "{g}"
        );
    }
    // Empty full is invalid.
    assert!(parse_config("[coverage]\ngates = [\"paths\"]\nfull = []\n")
        .validate_run()
        .is_err());
    assert!(paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx()
    )
    .is_err());
}

#[test]
fn a_quoted_non_rust_path_is_skipped_and_a_quoted_rust_path_refuses() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let text = "diff --git a/data\"x.txt b/data\"x.txt\n--- a/data\"x.txt\n+++ b/data\"x.txt\n@@ -1,1 +1,1 @@\n-a\n+b\ndiff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,1 +2,1 @@\n-two\n+TWO\n";
    let parsed = diff::parse_changed(text).expect("quoted non-rust skipped");
    assert_eq!(
        parsed["src/lib.rs"].iter().copied().collect::<Vec<_>>(),
        [2]
    );
    let rust_text = text.replace("data\"x.txt", "src/q\"q.rs");
    assert!(diff::parse_changed(&rust_text).is_none());
}

#[test]
fn a_crlf_floor_file_is_read_and_a_missing_lcov_is_the_first_error() {
    let case = floor_lib_case(false, false, true);
    write_floor_file(&case.root, Target::Native, "# h\r\nsrc/lib.rs\t1\t1\r\n");
    assert!(floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx()
    )
    .is_ok());
    // Judged::read: a missing lcov is the first error, exit path returns Err text.
    let dir = tempfile::tempdir().expect("d");
    let l = PathBuf::from("no-lcov");
    let j = PathBuf::from("no-json");
    let x = PathBuf::from("no-txt");
    let judged = Judged::read(
        "native",
        dir.path(),
        [&l, &j, &x],
        Path::new(".ci/ccid.toml"),
    )
    .expect("outer");
    let error = match judged {
        Ok(_) => panic!("missing"),
        Err(e) => e,
    };
    assert!(error.contains("no-lcov"), "{error}");
}

#[test]
fn name_status_parses_renames_and_refuses_an_unknown_status() {
    let bytes = b"M\0Cargo.toml\0R100\0src/old.rs\0src/new.rs\0A\0README.md\0";
    let moves = diff::parse_name_status(bytes).expect("parse");
    assert_eq!(
        moves,
        [
            ("M".to_owned(), vec!["Cargo.toml".to_owned()]),
            (
                "R100".to_owned(),
                vec!["src/old.rs".to_owned(), "src/new.rs".to_owned()]
            ),
            ("A".to_owned(), vec!["README.md".to_owned()])
        ]
    );
    assert!(diff::parse_name_status(b"Z\0x\0").is_err());
}

#[test]
fn diff_configuration_from_the_repository_does_not_change_the_changed_lines() {
    let repo = diff_repo();
    diff_git(&repo.root, &["config", "diff.renames", "copies"]);
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let reports = diff_reports(&repo.root, true, true, true);
    assert!(reports.0.contains("src/lib.rs"));
    // Covered changed line passes; copies config must not turn the edit into a copy with no hunks judged differently. The parsed changed lines still contain line 2.
    let measured: BTreeSet<String> = ["src/lib.rs".to_owned()].into();
    let changed = diff::changed_lines(&repo.root, &repo.base, &measured, &ctx()).expect("changed");
    assert_eq!(
        changed["src/lib.rs"].iter().copied().collect::<Vec<_>>(),
        [2]
    );
}

#[test]
fn diff_refuses_a_changed_production_source_that_is_not_measured() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/new.rs"), "pub fn f() {}\n").expect("new source");
    let reports = diff_reports(&repo.root, true, true, true);
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("changed unmeasured production source refuses");
    assert!(
        error.contains("src/new.rs") && error.contains("not measured"),
        "{error}"
    );
    // A changed source whose syntax holds no code passes unmeasured.
    fs::write(repo.root.join("src/new.rs"), "pub type X = u8;\n").expect("types only");
    assert!(diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .is_ok());
    // A file that does not parse refuses, whatever it holds.
    fs::write(repo.root.join("src/new.rs"), "pub fn broken(\n").expect("broken");
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("unparseable unmeasured source refuses");
    assert!(error.contains("src/new.rs"), "{error}");
}

#[test]
fn diff_refuses_an_untracked_production_source_that_is_not_measured() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/extra.rs"), "pub fn g() {}\n").expect("extra");
    let reports = diff_reports(&repo.root, true, true, true);
    // An untracked production source the reports do not mention: the diff
    // gate cannot judge it, so it refuses by name unless declared.
    let measured: BTreeSet<String> = ["src/lib.rs".to_owned()].into();
    let changed = diff::changed_lines(&repo.root, &repo.base, &measured, &ctx());
    // git diff against base does not list untracked files; the gate's
    // refusal for untracked sources comes from require_sources instead.
    match &changed {
        Err(message) => assert!(message.contains("src/extra.rs"), "{message}"),
        Ok(_) => panic!("untracked source must refuse in changed_lines"),
    }
    // changed_lines already refused it above as an unmeasured untracked
    // source; the gate refuses the same way without require_sources, which
    // the run judges separately after both stages.
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("untracked source under require_sources refuses");
    assert!(error.contains("src/extra.rs"), "{error}");
}

#[test]
fn a_head_base_judges_a_real_change_and_run_reports_do_not_count_as_one() {
    let repo = diff_repo();
    let head = repo.base.clone();
    // Only the run's own reports differ: nothing to judge.
    fs::write(repo.root.join("coverage.json"), "{}\n").expect("report");
    fs::write(repo.root.join(".ci/coverage-floor.native.tsv"), "# h\n").ok();
    fs::create_dir_all(repo.root.join(".ci")).ok();
    fs::write(repo.root.join(".ci/coverage-floor.native.tsv"), "# h\n").expect("floor");
    let error =
        diff::resolved_base(&repo.root, Some(&head), None, &[]).expect_err("reports do not count");
    assert!(
        error.contains("nothing to judge: the base is HEAD itself"),
        "{error}"
    );
    // A real tracked change counts.
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let (base, _) = diff::resolved_base(&repo.root, Some(&head), None, &[])
        .expect("real change judges against HEAD");
    assert_eq!(base, head);
    // An untracked measured source counts: remove the change, add untracked.
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\n").expect("restore");
    fs::write(repo.root.join("src/new.rs"), "pub fn f() {}\n").expect("new");
    assert!(diff::resolved_base(&repo.root, Some(&head), None, &[]).is_ok());
}

#[test]
fn a_moved_file_is_judged_by_its_old_floor_row() {
    let case = floor_lib_case(false, false, true);
    git_repo_at(&case.root);
    fs::remove_file(case.root.join("src/lib.rs")).expect("remove lib before commit");
    fs::write(case.root.join("src/old.rs"), "one\ntwo\n").expect("old");
    diff_git(&case.root, &["add", "-A"]);
    diff_git(
        &case.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "one"],
    );
    diff_git(&case.root, &["mv", "src/old.rs", "src/lib.rs"]);
    // Reports measure src/lib.rs with 1 line + 1 arm gap; floor row is on old path.
    write_floor_file(&case.root, Target::Native, "# h\nsrc/old.rs\t1\t1\n");
    let output = floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("move keeps row");
    assert!(output[0].contains("1 rows"), "{output:?}");
    // Write path: moved only when numbers did not rise.
    let written = floor_write(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("write move");
    assert!(
        written
            .output
            .iter()
            .any(|l| l.contains("moved from src/old.rs")),
        "{:?}",
        written.output
    );
    // Over the old row: judged refusal.
    let case2 = floor_lib_case(false, false, false); // 1 line, 2 arms
    git_repo_at(&case2.root);
    fs::remove_file(case2.root.join("src/lib.rs")).expect("remove lib2 before commit");
    fs::write(case2.root.join("src/old.rs"), "one\ntwo\n").expect("old2");
    diff_git(&case2.root, &["add", "-A"]);
    diff_git(
        &case2.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "one"],
    );
    diff_git(&case2.root, &["mv", "src/old.rs", "src/lib.rs"]);
    write_floor_file(&case2.root, Target::Native, "# h\nsrc/old.rs\t1\t1\n");
    let error = floor(
        &case2.lcov,
        &case2.raw,
        &case2.annotated,
        &case2.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("over moved row refuses");
    assert!(error.contains("moved from src/old.rs"), "{error}");
    // floor --write with a rise past the old row does not print a plain move.
    let written = floor_write(
        &case2.lcov,
        &case2.raw,
        &case2.annotated,
        &case2.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("write rise");
    assert!(
        !written
            .output
            .iter()
            .any(|l| l.contains(": moved from src/old.rs (")),
        "{:?}",
        written.output
    );
}

#[test]
fn run_gates_hands_the_floor_plan_back_and_writes_nothing() {
    let case = floor_lib_case(true, true, true);
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t1\t1\n");
    let before = floor_text(&case.root, Target::Native);
    let config = parse_config("[coverage]\ngates = [\"floor\", \"diff\"]\n");
    fs::write(
        case.root.join("coverage.json"),
        serde_json::to_string(&case.raw).expect("json"),
    )
    .expect("json");
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt");
    // diff gate has no usable base here (no origin): it refuses, and the
    // floor lowering must not have been written.
    let (code, plan, _measured) = run_gates(
        &case.root,
        &case.root,
        &config,
        &[Gate::Floor, Gate::Diff],
        Target::Native,
        &env_map(),
    );
    assert!(plan.is_none());
    assert_eq!(code, 1);
    assert_eq!(floor_text(&case.root, Target::Native), before);
    // With only floor, the lowered file is written at the end.
    let config = parse_config("[coverage]\ngates = [\"floor\"]\n");
    let (code, plan, _measured) = run_gates(
        &case.root,
        &case.root,
        &config,
        &[Gate::Floor],
        Target::Native,
        &env_map(),
    );
    let plan = plan.expect("floor plan is handed back, not written");
    let code = if code == 0 {
        write_plans(vec![plan])
    } else {
        code
    };
    assert_eq!(code, 0);
    assert_ne!(floor_text(&case.root, Target::Native), before);
}

#[test]
fn require_sources_refuses_a_missing_or_empty_directory_and_paths_accepts_a_declared_source() {
    let case = floor_lib_case(true, true, true);
    let error = check_require_sources(
        &case.root,
        &case.root.join("nope"),
        &BTreeSet::from(["src/lib.rs".to_owned()]),
        &[],
    )
    .expect_err("missing dir");
    assert!(error.contains("does not exist"), "{error}");
    fs::create_dir_all(case.root.join("empty")).expect("empty dir");
    let error = check_require_sources(
        &case.root,
        &case.root.join("empty"),
        &BTreeSet::from(["src/lib.rs".to_owned()]),
        &[],
    )
    .expect_err("empty dir");
    assert!(error.contains("holds no source"), "{error}");
    // A file below a full folder whose syntax holds no code passes paths.
    fs::write(case.root.join("src/types.rs"), "pub type X = u8;\n").expect("types");
    let output = paths_gate(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &{
            let mut c = ctx();
            c.full = vec!["src".to_owned()];
            c
        },
    )
    .expect("declared passes");
    assert!(output[0].contains("1 files"), "{output:?}");
}

#[test]
fn standalone_floor_takes_require_sources_from_the_manifest() {
    let case = floor_lib_case(false, false, true);
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov");
    fs::write(
        case.root.join("coverage.json"),
        serde_json::to_string(&case.raw).expect("json"),
    )
    .expect("json");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt");
    fs::write(case.root.join("src/other.rs"), "pub fn h() {}\n").expect("other");
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t1\t1\n");
    fs::create_dir_all(case.root.join(".ci")).expect(".ci");
    fs::write(
        case.root.join(".ci/ccid.toml"),
        "[coverage]\nrequire_sources = \"src\"\n",
    )
    .expect("manifest");
    let action = Action::Floor {
        lcov: PathBuf::from("coverage.lcov"),
        json: PathBuf::from("coverage.json"),
        annotated: PathBuf::from("coverage.txt"),
        target: "native".to_owned(),
        write: false,
        repo: case.root.clone(),
        manifest: PathBuf::from(".ci/ccid.toml"),
        require_sources: None,
    };
    assert_eq!(run(action).expect("run"), 1);
}

#[test]
fn floor_without_a_base_says_no_base_was_found_for_a_move() {
    let case = floor_lib_case(false, false, true);
    write_floor_file(
        &case.root,
        Target::Native,
        "# h\nsrc/gone.rs\t1\t0\nsrc/lib.rs\t1\t1\n",
    );
    let error = floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("gone row without a base refuses");
    assert!(
        error.contains("no base was found to look for a move") && error.contains("no base"),
        "{error}"
    );
}

#[test]
fn lowered_floor_moves_the_row_when_the_numbers_are_equal() {
    let case = floor_lib_case(false, false, true);
    git_repo_at(&case.root);
    fs::remove_file(case.root.join("src/lib.rs")).expect("remove lib before commit");
    fs::write(case.root.join("src/old.rs"), "one\ntwo\n").expect("old");
    diff_git(&case.root, &["add", "-A"]);
    diff_git(
        &case.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "one"],
    );
    diff_git(&case.root, &["mv", "src/old.rs", "src/lib.rs"]);
    write_floor_file(&case.root, Target::Native, "# h\nsrc/old.rs\t1\t1\n");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    let output = lower_floor(&gaps.gaps, &case.root, Target::Native).expect("lower equal move");
    assert!(
        output
            .iter()
            .any(|line| line.contains("moved from src/old.rs")),
        "{output:?}"
    );
    assert!(
        output
            .iter()
            .any(|line| line.contains("has to be committed")),
        "{output:?}"
    );
    let text = floor_text(&case.root, Target::Native);
    assert!(
        text.contains("src/lib.rs\t1\t1\n") && !text.contains("src/old.rs"),
        "{text}"
    );
}

#[test]
fn a_moved_file_without_a_row_brings_no_allowance_along() {
    let case = floor_lib_case(false, false, true);
    git_repo_at(&case.root);
    fs::remove_file(case.root.join("src/lib.rs")).expect("remove lib before commit");
    fs::write(case.root.join("src/old.rs"), "one\ntwo\n").expect("old");
    diff_git(&case.root, &["add", "-A"]);
    diff_git(
        &case.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "one"],
    );
    diff_git(&case.root, &["mv", "src/old.rs", "src/lib.rs"]);
    write_floor_file(&case.root, Target::Native, "# h\n");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    let error =
        lower_floor(&gaps.gaps, &case.root, Target::Native).expect_err("gaps without a row");
    assert!(
        error.contains("src/lib.rs") && error.contains("no row"),
        "{error}"
    );
}

#[test]
fn require_sources_strict_compares_repository_relative_paths_exactly() {
    let case = floor_lib_case(true, true, true);
    fs::create_dir_all(case.root.join("a/src")).expect("a/src");
    fs::write(case.root.join("a/src/lib.rs"), "one\n").expect("nested source");
    // The report measures src/lib.rs, not a/src/lib.rs: measuring
    // src/lib.rs must not excuse a/src/lib.rs by suffix.
    let measured: BTreeSet<String> = ["src/lib.rs".to_owned()].into();
    let error = check_require_sources(&case.root, &case.root.join("a/src"), &measured, &[])
        .expect_err("suffix declaration does not excuse");
    assert!(error.contains("a/src/lib.rs"), "{error}");
}

#[test]
fn a_copy_is_not_a_move_and_the_original_row_is_still_judged() {
    let case = floor_lib_case(true, true, true);
    fs::write(case.root.join("src/other.rs"), "a\nb\n").expect("other source");
    let (lcov, raw, annotated) = two_file_reports(&case.root, true, false);
    git_repo_at(&case.root);
    diff_git(&case.root, &["config", "diff.renames", "copies"]);
    diff_git(&case.root, &["add", "-A"]);
    diff_git(
        &case.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "one"],
    );
    fs::copy(
        case.root.join("src/other.rs"),
        case.root.join("src/copy.rs"),
    )
    .expect("copy source");
    diff_git(&case.root, &["add", "-A"]);
    write_floor_file(
        &case.root,
        Target::Native,
        "# h\nsrc/lib.rs\t0\t0\nsrc/other.rs\t0\t0\n",
    );
    let error = floor(
        &lcov,
        &raw,
        &annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("the original file is judged by its own row");
    assert!(error.contains("src/other.rs: 1 uncovered lines"), "{error}");
}

#[test]
fn syntax_holding_no_code_excuses_an_unmeasured_source_on_every_target() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/types.rs"), "pub type N = u8;\n").expect("types");
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let reports = diff_reports(&repo.root, true, true, true);
    // No declaration is needed on any target: the syntax holds no code.
    for target in [Target::Native, Target::Wasm, Target::Browser] {
        assert!(
            diff_gate(
                &reports.0,
                &reports.1,
                &reports.2,
                &repo.root,
                &[],
                target,
                &ctx_base(&repo.base),
            )
            .is_ok(),
            "{target:?}"
        );
    }
    // Code under #[cfg(test)] alone holds no measurable code.
    fs::write(
        repo.root.join("src/types.rs"),
        "pub type N = u8;\n#[cfg(test)]\nfn helper() {}\n",
    )
    .expect("test only code");
    assert!(diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .is_ok());
    // #[cfg(windows)] excuses nothing.
    fs::write(
        repo.root.join("src/types.rs"),
        "#[cfg(windows)]\npub fn only_windows() {}\n",
    )
    .expect("windows code");
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("cfg windows code refuses");
    assert!(error.contains("src/types.rs"), "{error}");
    // A closure or a macro call is code.
    for source in [
        "pub fn make() -> impl Fn() { || {} }\n",
        "pub fn f() { println!(\"x\"); }\n",
    ] {
        fs::write(repo.root.join("src/types.rs"), source).expect("code source");
        assert!(
            diff_gate(
                &reports.0,
                &reports.1,
                &reports.2,
                &repo.root,
                &[],
                Target::Native,
                &ctx_base(&repo.base),
            )
            .is_err(),
            "{source}"
        );
    }
    // The manifest no longer accepts an unmeasured declaration.
    assert!(toml::from_str::<ManifestFile>(
        "[coverage]\n[[coverage.unmeasured]]\npath = \"src/x.rs\"\nreason = \"types\"\n"
    )
    .is_err());
}

#[test]
fn a_failed_wasm_stage_hands_back_no_floor_plan() {
    let case = floor_lib_case(true, true, true);
    write_floor_file(&case.root, Target::Native, "# h\nsrc/lib.rs\t1\t1\n");
    let before = floor_text(&case.root, Target::Native);
    let config = parse_config("[coverage]\ngates = [\"floor\"]\n");
    let mut child = Environment::new();
    if let Some(path) = std::env::var_os("PATH") {
        child.insert("PATH".into(), path);
    }
    let wasm = crate::coverage::Wasm {
        command: Some(vec!["sh".to_owned(), "-c".to_owned(), "exit 1".to_owned()]),
        ..Default::default()
    };
    let parent = case.root.parent().expect("parent").to_path_buf();
    let (code, plan, _measured) =
        wasm_stage(&case.root, &wasm, &config, &[Gate::Floor], &child, &parent)
            .expect("wasm stage runs");
    assert_eq!(code, 1);
    assert!(plan.is_none());
    assert_eq!(floor_text(&case.root, Target::Native), before);
}

#[test]
fn a_changed_tracked_source_no_report_mentions_refuses_by_name() {
    let repo = diff_repo();
    // Really staged and committed: a new tracked file with code, changed
    // after the base, that no report measures.
    fs::write(
        repo.root.join("src/committed.rs"),
        "pub fn committed() {}\n",
    )
    .expect("committed source");
    diff_git(&repo.root, &["add", "src/committed.rs"]);
    diff_git(
        &repo.root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "add committed",
        ],
    );
    diff_git(
        &repo.root,
        &["update-ref", "refs/remotes/origin/main", &repo.base],
    );
    fs::write(
        repo.root.join("src/committed.rs"),
        "pub fn committed() { let _x = 1; }\n",
    )
    .expect("changed committed");
    let reports = diff_reports(&repo.root, true, true, true);
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect_err("committed unmeasured source refuses");
    assert!(
        error.contains("src/committed.rs") && error.contains("not measured"),
        "{error}"
    );
}

#[test]
fn a_file_moved_from_a_nonproduction_path_counts_as_new() {
    let repo = diff_repo();
    fs::create_dir_all(repo.root.join("tests")).expect("tests dir");
    fs::write(repo.root.join("tests/helper.rs"), "pub fn helper() {}\n").expect("helper");
    diff_git(&repo.root, &["add", "-A"]);
    diff_git(
        &repo.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "helper"],
    );
    let helper_base = diff_git(&repo.root, &["rev-parse", "HEAD"]);
    diff_git(&repo.root, &["mv", "tests/helper.rs", "src/helper.rs"]);
    // Reports measure src/helper.rs with line 1 uncovered; the move from
    // tests/ counts whole, so line 1 is judged.
    let lcov = format!(
        "SF:{}/src/helper.rs\nDA:1,0\nLF:1\nLH:0\nBRF:0\nBRH:0\nend_of_record\n",
        repo.root.display()
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/helper.rs", repo.root.display()),
            "branches": [],
            "summary": {"lines": {"count": 1, "covered": 0}, "branches": {"count": 0, "covered": 0}},
        }]}],
    });
    let annotated = format!(
        "{}/src/helper.rs:\n 1| 0|pub fn helper() {{}}\n",
        repo.root.display()
    );
    let error = diff_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&helper_base),
    )
    .expect_err("moved-from-tests line is judged whole");
    assert_eq!(error, "src/helper.rs: uncovered changed lines 1");
}

#[test]
fn floor_command_refuses_malformed_json_without_panicking() {
    let case = floor_lib_case(true, true, true);
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov");
    fs::write(case.root.join("coverage.json"), "{not json").expect("bad json");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt");
    let action = Action::Floor {
        lcov: PathBuf::from("coverage.lcov"),
        json: PathBuf::from("coverage.json"),
        annotated: PathBuf::from("coverage.txt"),
        target: "native".to_owned(),
        write: false,
        repo: case.root.clone(),
        manifest: PathBuf::from(".ci/ccid.toml"),
        require_sources: None,
    };
    assert_eq!(run(action).expect("refusal is exit one"), 1);
}

#[test]
fn the_floor_file_is_only_written_when_it_changes() {
    let case = floor_lib_case(true, true, true);
    write_floor_file(&case.root, Target::Native, "# coverage floor: uncovered lines and branch arms per file; written by ccid coverage floor --write\n");
    let path = floor_paths::floor_file(&case.root, Target::Native);
    let before = fs::read_to_string(&path).expect("floor before");
    let written = floor_write(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("write unchanged");
    assert!(written.output.is_empty(), "{:?}", written.output);
    assert_eq!(fs::read_to_string(&path).expect("floor after"), before);
}

#[test]
fn relative_report_names_resolve_against_the_repository_not_the_working_folder() {
    let case = floor_lib_case(true, true, true);
    // Rewrite every report name relative to the repository root.
    let lcov = case
        .lcov
        .replace(&format!("{}/src/lib.rs", case.root.display()), "src/lib.rs");
    let mut raw = case.raw.clone();
    raw["data"][0]["files"][0]["filename"] = serde_json::json!("src/lib.rs");
    let annotated = case
        .annotated
        .replace(&format!("{}/src/lib.rs", case.root.display()), "src/lib.rs");
    let other = tempfile::tempdir().expect("other folder");
    let cwd = std::env::current_dir().expect("cwd");
    std::env::set_current_dir(other.path()).expect("enter other folder");
    let result = gate(&lcov, &raw, &annotated, &case.root, &[], Target::Native);
    std::env::set_current_dir(cwd).expect("restore cwd");
    assert!(result.is_ok(), "{result:?}");
}

fn no_data_case() -> FloorCase {
    let mut case = floor_lib_case(true, true, true);
    case.raw = serde_json::json!({"type": "llvm.coverage.json.export"});
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov");
    fs::write(
        case.root.join("coverage.json"),
        serde_json::to_string(&case.raw).expect("json"),
    )
    .expect("json");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt");
    fs::create_dir_all(case.root.join(".ci")).expect(".ci");
    fs::write(
        case.root.join(".ci/ccid.toml"),
        "[coverage]\nrequire_sources = \"src\"\n",
    )
    .expect("manifest");
    case
}

#[test]
fn floor_command_refuses_valid_json_without_data_without_panicking() {
    let case = no_data_case();
    let action = Action::Floor {
        lcov: PathBuf::from("coverage.lcov"),
        json: PathBuf::from("coverage.json"),
        annotated: PathBuf::from("coverage.txt"),
        target: "native".to_owned(),
        write: false,
        repo: case.root.clone(),
        manifest: PathBuf::from(".ci/ccid.toml"),
        require_sources: Some(PathBuf::from("src")),
    };
    assert_eq!(run(action).expect("refusal is exit one"), 1);
    let case = no_data_case();
    let action = Action::Floor {
        lcov: PathBuf::from("coverage.lcov"),
        json: PathBuf::from("coverage.json"),
        annotated: PathBuf::from("coverage.txt"),
        target: "native".to_owned(),
        write: false,
        repo: case.root.clone(),
        manifest: PathBuf::from(".ci/ccid.toml"),
        require_sources: None,
    };
    assert_eq!(run(action).expect("refusal is exit one"), 1);
}

#[test]
fn paths_with_require_sources_refuses_an_unmeasured_source_below_the_folder() {
    // paths_gate knows nothing of require_sources; the run judges it once
    // after both stages against the union. Over one stage's reports the
    // union check refuses the unmeasured source below the folder.
    let case = floor_lib_case(true, true, true);
    fs::write(case.root.join("src/other.rs"), "pub fn other() {}\n").expect("other");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    let error = check_require_sources(&case.root, &case.root.join("src"), &gaps.files, &[])
        .expect_err("an unmeasured source below the folder refuses with require_sources");
    assert!(error.contains("src/other.rs"), "{error}");
}

#[test]
fn an_unchanged_move_from_tests_counts_whole_in_diff() {
    let repo = diff_repo();
    fs::create_dir_all(repo.root.join("tests")).expect("tests dir");
    fs::write(repo.root.join("tests/helper.rs"), "pub fn helper() {}\n").expect("helper");
    diff_git(&repo.root, &["add", "-A"]);
    diff_git(
        &repo.root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "helper"],
    );
    let helper_base = diff_git(&repo.root, &["rev-parse", "HEAD"]);
    diff_git(&repo.root, &["mv", "tests/helper.rs", "src/helper.rs"]);
    // Reports do not mention src/helper.rs at all: the 100% move into a
    // production place counts as new and refuses by name.
    let reports = diff_reports(&repo.root, true, true, true);
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&helper_base),
    )
    .expect_err("an unchanged move from tests/ into src/ counts as new");
    assert!(error.contains("src/helper.rs"), "{error}");
}

#[test]
fn diff_refuses_when_the_rename_reading_fails_and_on_invalid_patterns() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let reports = diff_reports(&repo.root, true, true, true);
    // A base that is not a commit makes the rename reading fail (the diff
    // itself refuses on the same base first, which is the gate refusing).
    let error = diff::changed_lines(
        &repo.root,
        "0".repeat(40).as_str(),
        &BTreeSet::from(["src/lib.rs".to_owned()]),
        &ctx(),
    )
    .expect_err("a failed rename reading refuses");
    assert!(
        error.contains("renames") || error.contains("git diff"),
        "{error}"
    );
    // An invalid ignore pattern refuses instead of being read as no match.
    let mut bad = ctx();
    bad.ignores = vec!["[".to_owned()];
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &{
            let mut c = ctx_base(&repo.base);
            c.ignores = bad.ignores;
            c
        },
    )
    .expect_err("an invalid pattern refuses");
    assert!(error.contains("ignore-filename-regex"), "{error}");
    let _ = reports;
}

#[test]
fn derives_hold_no_code_but_other_attributes_and_async_do() {
    let directory = tempfile::tempdir().expect("holds directory");
    let root = directory.path().to_path_buf();
    fs::create_dir_all(root.join("src")).expect("src");
    for (name, text, holds) in [
        (
            "derive_only",
            "#[derive(Clone, Debug, PartialEq)]\npub struct S { pub x: u8 }\n",
            true,
        ),
        (
            "cfg_attr_derive",
            "#[cfg_attr(test, derive(Clone))]\npub struct S;\n",
            true,
        ),
        (
            "helper_default",
            "#[derive(Default)]\n#[serde(default)]\npub struct S { pub x: u8 }\n",
            true,
        ),
        (
            "documented",
            "//! File.\n/// A constant.\npub const N: u8 = 1;\n/// A module.\n#[cfg(windows)]\npub mod other;\n",
            true,
        ),
        (
            "built_in",
            "#[allow(dead_code)]\n#[must_use]\n#[repr(C)]\n#[rustfmt::skip]\npub struct S;\n",
            true,
        ),
        (
            "test_only_function",
            "pub struct S;\nimpl S {\n/// Text.\n#[cfg(test)]\nfn f() {}\n}\n",
            true,
        ),
        (
            "cfg_attr_built_in",
            "#[cfg_attr(windows, allow(dead_code), doc = \"derive\")]\npub struct S;\n",
            true,
        ),
        (
            "cfg_attr_macro",
            "#[cfg_attr(windows, my_macro)]\npub struct S;\n",
            false,
        ),
        (
            "cfg_attr_names_derive_only_in_text",
            "#[cfg_attr(windows, doc = \"derive\")]\n#[my_macro]\npub struct S;\n",
            false,
        ),
        ("proc_macro", "#[clap::Parser]\npub struct S;\n", false),
        ("custom_macro", "#[my_macro]\nstruct S;\n", false),
        (
            "multi_segment_helper",
            "#[derive(Default)]\n#[serde::default]\npub struct S;\n",
            false,
        ),
        (
            "async_block",
            "pub fn make() { let _f = async {}; }\n",
            false,
        ),
        ("const_fn", "pub const fn f() {}\n", false),
        ("method", "struct S;\nimpl S { fn f() {} }\n", false),
        (
            "trait_default",
            "pub trait T { fn f() { let _x = async {}; } }\n",
            false,
        ),
    ] {
        let rel = format!("src/{name}.rs");
        fs::write(root.join(&rel), text).expect("source");
        assert_eq!(holds_no_code(&root, &rel), holds, "{name}: {text}");
    }
}

#[test]
fn crlf_and_comment_only_floor_files_are_not_rewritten() {
    let case = floor_lib_case(false, false, true);
    // Header plus an extra comment and CRLF endings, rows unchanged.
    write_floor_file(
        &case.root,
        Target::Native,
        "# coverage floor: uncovered lines and branch arms per file; written by ccid coverage floor --write\r\n# a note\r\nsrc/lib.rs\t1\t1\r\n",
    );
    let path = floor_paths::floor_file(&case.root, Target::Native);
    let before = fs::read_to_string(&path).expect("floor before");
    let gaps = source_gaps(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
    )
    .expect("gaps");
    let plan = floor_lower_plan(&gaps.gaps, &case.root, Target::Native, &ctx()).expect("plan");
    assert!(
        !plan
            .output
            .iter()
            .any(|line| line.contains("has to be committed")),
        "{:?}",
        plan.output
    );
    floor_paths::write_floor_rows(&case.root, &plan.path, &plan.rows).expect("write plan");
    assert_eq!(fs::read_to_string(&path).expect("floor after"), before);
}

#[test]
fn standalone_totals_resolves_relative_names_against_the_working_folder() {
    // Tests run in the package's folder: its own sources are the files.
    let cwd = std::env::current_dir().expect("working folder");
    let directory = Path::new("src/coverage");
    let mut names = BTreeSet::new();
    collect_sources(&cwd, &cwd.join(directory), &mut names).expect("sources");
    let export = |names: &BTreeSet<String>| {
        let files: Vec<_> = names
            .iter()
            .map(|name| {
                let name = Path::new(name).strip_prefix(&cwd).expect("below");
                serde_json::json!({"filename": name})
            })
            .collect();
        serde_json::json!({
            "type": "llvm.coverage.json.export",
            "data": [{
                "files": files,
                "totals": {
                    "lines": {"count": 1, "covered": 1},
                    "branches": {"count": 0, "covered": 0},
                },
            }],
        })
    };
    assert!(totals(&export(&names), Some(directory), None).is_ok());
    let missing = names.pop_last().expect("a source");
    assert_eq!(
        totals(&export(&names), Some(directory), None).expect_err("one is missing"),
        format!("Missing production sources: {missing}")
    );
}

fn two_stage_reports(root: &Path) -> (String, serde_json::Value, String) {
    let lcov = format!(
        "SF:{}/src/lib.rs\nDA:1,1\nDA:2,1\nLF:2\nLH:2\nBRF:0\nBRH:0\nend_of_record\n",
        root.display()
    );
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"files": [{
            "filename": format!("{}/src/lib.rs", root.display()),
            "branches": [],
            "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 0, "covered": 0}},
        }]}],
    });
    let annotated = format!("{}/src/lib.rs:\n 1| 1|one\n 2| 1|two\n", root.display());
    (lcov, raw, annotated)
}

#[test]
fn two_stage_union_excuses_a_file_only_one_stage_compiles() {
    // The run judges require_sources once, after both stages, against the
    // union of the files both mention: a file only the wasm stage compiles
    // is not refused in the first stage, by the totals gate, by paths, or
    // by diff's require_sources rule. The union is what `produce` passes.
    let repo = diff_repo();
    fs::write(repo.root.join("src/wasm_only.rs"), "pub fn w() {}\n").expect("wasm only");
    fs::write(repo.root.join("src/lib.rs"), "one\nTWO\n").expect("change");
    let (lcov, raw, annotated) = two_stage_reports(&repo.root);
    let union: BTreeSet<String> = ["src/lib.rs".to_owned(), "src/wasm_only.rs".to_owned()]
        .into_iter()
        .collect();
    assert!(check_require_sources(&repo.root, Path::new("src"), &union, &[]).is_ok());
    // Stage one alone with diff and require_sources in the context: the
    // only refusal may name the wasm-only file as an unmeasured changed
    // source (diff's own rule), never as a missing required source.
    let error = diff_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        &ctx_req_base("src", &repo.base),
    );
    match error {
        Ok(_) => {}
        Err(message) => assert!(
            !message.contains("Missing production sources"),
            "require_sources must wait for the union: {message}"
        ),
    }
    // The union check above passes; the paths gate over the native
    // reports alone refuses its own unmeasured file below a full folder,
    // which is paths' own rule and not require_sources.
    let paths_ctx = ctx_full(&["src"]);
    let paths_error = paths_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        &paths_ctx,
    )
    .expect_err("paths refuses its own unmeasured file below a full folder");
    assert!(
        paths_error.contains("src/wasm_only.rs")
            && !paths_error.contains("Missing production sources"),
        "{paths_error}"
    );
}

fn diff_commit(root: &Path, message: &str) -> String {
    diff_git(root, &["add", "-A"]);
    diff_git(root, &["commit", "-qm", message]);
    diff_git(root, &["rev-parse", "HEAD"])
}

/// The diff gate over `src/lib.rs` with an uncovered line 3.
fn judge_uncovered_third(
    repo: &DiffRepo,
    context: &GateContext,
) -> std::result::Result<Vec<String>, String> {
    let (lcov, raw, annotated) = diff_three_reports(&repo.root, true, false, true, true);
    diff_gate(
        &lcov,
        &raw,
        &annotated,
        &repo.root,
        &[],
        Target::Native,
        context,
    )
}

const UNCOVERED_THIRD: &str = "src/lib.rs: uncovered changed lines 3";

#[test]
fn diff_judges_a_source_an_attribute_calls_binary() {
    let mut repo = diff_repo();
    fs::write(repo.root.join(".gitattributes"), "*.rs -diff\n").expect("attributes");
    repo.base = diff_commit(&repo.root, "attributes");
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    let error = judge_uncovered_third(&repo, &ctx_base(&repo.base)).expect_err("judged");
    assert_eq!(error, UNCOVERED_THIRD);
}

#[test]
fn diff_judges_a_source_with_a_nul_byte() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree // \0\n").expect("added line");
    let error = judge_uncovered_third(&repo, &ctx_base(&repo.base)).expect_err("judged");
    assert_eq!(error, UNCOVERED_THIRD);
}

fn before(value: &str) -> GateContext {
    let mut environment = Environment::new();
    environment.insert("CCID_PUSH_BEFORE".into(), value.into());
    ctx_env_of(&environment)
}

/// `repo` with a pushed commit adding line 3 and a second one beside it.
fn two_commits_pushed() -> DiffRepo {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    diff_commit(&repo.root, "uncovered");
    fs::write(repo.root.join("README"), "x\n").expect("readme");
    diff_commit(&repo.root, "readme");
    repo
}

fn default_branch(repo: &DiffRepo, commit: &str) {
    diff_git(
        &repo.root,
        &["update-ref", "refs/remotes/origin/main", commit],
    );
}

#[test]
fn diff_refuses_a_named_base_that_is_not_there() {
    let repo = two_commits_pushed();
    default_branch(&repo, "HEAD");
    let gone = "1".repeat(40);
    for context in [before(&gone), ctx_base(&gone)] {
        let error = judge_uncovered_third(&repo, &context).expect_err("absent base");
        assert!(
            error.contains(&gone) && error.contains("not a commit"),
            "{error}"
        );
    }
}

#[test]
fn diff_judges_a_forced_push_from_the_merge_base_of_the_named_commit() {
    let repo = diff_repo();
    diff_git(&repo.root, &["checkout", "-qb", "old"]);
    fs::write(repo.root.join("README"), "old\n").expect("readme");
    let old = diff_commit(&repo.root, "replaced");
    diff_git(&repo.root, &["checkout", "-qb", "new", &repo.base]);
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    diff_commit(&repo.root, "uncovered");
    fs::write(repo.root.join("other"), "x\n").expect("other");
    diff_commit(&repo.root, "other");
    default_branch(&repo, "HEAD");
    for context in [before(&old), ctx_base(&old)] {
        let error = judge_uncovered_third(&repo, &context).expect_err("judged");
        assert_eq!(error, UNCOVERED_THIRD);
    }
}

#[test]
fn diff_judges_a_new_branch_from_the_default_branch_only() {
    let repo = two_commits_pushed();
    let zeros = "0".repeat(40);
    let error = judge_uncovered_third(&repo, &before(&zeros)).expect_err("no default branch");
    assert!(error.contains("new branch"), "{error}");
    default_branch(&repo, &repo.base);
    let error = judge_uncovered_third(&repo, &before(&zeros)).expect_err("judged");
    assert_eq!(error, UNCOVERED_THIRD);
}

#[test]
fn diff_counts_every_line_of_the_first_commit_when_nothing_is_named() {
    let repo = diff_repo();
    let (lcov, raw, annotated) = diff_reports(&repo.root, false, true, true);
    for context in [ctx(), before(&"0".repeat(40))] {
        // With nothing named no default branch is needed; a new branch needs it.
        if !context.environment.is_empty() {
            default_branch(&repo, "HEAD");
        }
        let error = diff_gate(
            &lcov,
            &raw,
            &annotated,
            &repo.root,
            &[],
            Target::Native,
            &context,
        )
        .expect_err("every line is added");
        assert_eq!(error, "src/lib.rs: uncovered changed lines 2");
    }
}

#[test]
fn diff_takes_the_first_parent_when_nothing_is_named_and_there_is_no_default_branch() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    diff_commit(&repo.root, "uncovered");
    let error = judge_uncovered_third(&repo, &ctx()).expect_err("judged");
    assert_eq!(error, UNCOVERED_THIRD);
}

#[test]
fn an_attribute_macro_on_a_use_an_associated_item_or_the_file_is_code() {
    let directory = tempfile::tempdir().expect("directory");
    let judged = |text: &str| {
        fs::write(directory.path().join("x.rs"), text).expect("source");
        holds_no_code(directory.path(), "x.rs")
    };
    for text in [
        "#[generate]\nuse a::b;\n",
        "impl S {\n    #[generate]\n    const A: u8 = 1;\n}\n",
        "impl T for S {\n    #[generate]\n    type A = u8;\n}\n",
        "trait T {\n    #[generate]\n    const A: u8;\n}\n",
        "trait T {\n    #[generate]\n    type A;\n}\n",
        "#![generate]\npub struct S;\n",
    ] {
        assert!(!judged(text), "{text}");
    }
    for text in [
        "#![no_std]\n#![feature(x)]\n#![allow(dead_code)]\n//! Docs.\n#[macro_use]\nuse a::b;\n",
        "impl S {\n    /// A.\n    #[allow(dead_code)]\n    const A: u8 = 1;\n}\n",
        "impl S {\n    #[cfg(test)]\n    #[generate]\n    const A: u8 = 1;\n}\n",
    ] {
        assert!(judged(text), "{text}");
    }
}

#[test]
fn floor_write_keeps_the_row_of_an_existing_file_it_did_not_measure() {
    let case = floor_lib_case(true, true, true);
    fs::write(case.root.join("src/win.rs"), "pub fn f() {}\n").expect("source");
    write_floor_file(
        &case.root,
        Target::Native,
        "# h\nsrc/gone.rs\t1\t0\nsrc/win.rs\t3\t0\n",
    );
    let written = floor_write(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("writes");
    let text = floor_text(&case.root, Target::Native);
    assert!(
        text.contains("src/win.rs\t3\t0") && !text.contains("src/gone.rs"),
        "{text}"
    );
    assert!(
        written
            .output
            .iter()
            .any(|line| line == "floor: 1 rows of existing files this run did not measure kept"),
        "{:?}",
        written.output
    );
}

/// A repository and a stand-in nightly toolchain whose "cargo llvm-cov" hands
/// out prepared reports: `native` lists the files the native execution
/// measures, `wasm` those of the wasm execution.
#[cfg(unix)]
struct RunCase {
    directory: tempfile::TempDir,
    root: PathBuf,
    environment: Environment,
}

#[cfg(unix)]
impl RunCase {
    fn new(added: &[&str], native: &[&str], wasm: &[&str]) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("run directory");
        let root = directory.path().join("repo");
        fs::create_dir_all(root.join("src")).expect("src");
        fs::write(root.join("src/lib.rs"), "one\ntwo\n").expect("source");
        diff_git(&root, &["init", "-q"]);
        diff_git(&root, &["config", "user.email", "t@example.invalid"]);
        diff_git(&root, &["config", "user.name", "t"]);
        diff_git(&root, &["config", "commit.gpgsign", "false"]);
        let base = diff_commit(&root, "one");
        for file in added {
            fs::write(root.join(file), "pub fn f() {\n}\n").expect("added source");
        }
        for (target, files) in [("native", native), ("wasm", wasm)] {
            let reports = directory.path().join(target);
            fs::create_dir_all(&reports).expect("reports");
            let (mut lcov, mut text, mut listed) = (String::new(), String::new(), Vec::new());
            for file in files {
                let name = root.join(file).display().to_string();
                lcov += &format!("SF:{name}\nDA:1,1\nDA:2,1\nLF:2\nLH:2\nend_of_record\n");
                let source = fs::read_to_string(root.join(file)).expect("measured source");
                let mut lines = source.lines();
                text += &format!(
                    "{name}:\n 1| 1|{}\n 2| 1|{}\n\n",
                    lines.next().unwrap_or_default(),
                    lines.next().unwrap_or_default()
                );
                listed.push(serde_json::json!({
                    "filename": name,
                    "branches": [],
                    "summary": {"lines": {"count": 2, "covered": 2}, "branches": {"count": 0, "covered": 0}},
                }));
            }
            let raw = serde_json::json!({
                "type": "llvm.coverage.json.export",
                "data": [{"files": listed}],
            });
            fs::write(reports.join("coverage.json"), raw.to_string()).expect("json");
            fs::write(reports.join("coverage.lcov"), lcov).expect("lcov");
            fs::write(reports.join("coverage.txt"), text).expect("text");
        }
        let bin = directory.path().join("bin");
        fs::create_dir_all(&bin).expect("bin");
        let native = directory.path().join("native");
        for (tool, script) in [
            ("rustup", format!("#!/bin/sh\necho '{}'/\"$4\"\n", bin.display())),
            ("rustc", "#!/bin/sh\n".to_owned()),
            (
                "cargo",
                format!(
                    "#!/bin/sh\nfor last; do :; done\n[ \"$last\" = --version ] || cp '{}'/\"$last\" \"$last\"\n",
                    native.display()
                ),
            ),
        ] {
            fs::write(bin.join(tool), script).expect("tool");
            fs::set_permissions(bin.join(tool), fs::Permissions::from_mode(0o755)).expect("mode");
        }
        let temporary = directory.path().join("tmp");
        fs::create_dir_all(&temporary).expect("temporary");
        let mut environment = Environment::new();
        let mut path = bin.into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        environment.insert("PATH".into(), path);
        environment.insert("TMPDIR".into(), temporary.into_os_string());
        environment.insert("CCID_PUSH_BEFORE".into(), base.into());
        Self {
            directory,
            root,
            environment,
        }
    }

    fn run(&self, coverage: &str) -> u8 {
        let manifest = self.directory.path().join("ccid.toml");
        let text = format!(
            "[coverage]\n{coverage}\n[coverage.wasm]\ncommand = [\"sh\", \"-c\", \"cp '{}'/* \\\"$CCID_COVERAGE_OUT\\\"\"]\n",
            self.directory.path().join("wasm").display()
        );
        fs::write(&manifest, text).expect("manifest");
        run_coverage("native", &self.root, &manifest, &self.environment).expect("runs")
    }
}

#[cfg(unix)]
#[test]
fn a_run_judges_unmeasured_files_once_against_both_executions() {
    let both = ["src/native.rs", "src/web.rs"];
    let case = RunCase::new(
        &both,
        &["src/lib.rs", "src/native.rs"],
        &["src/lib.rs", "src/web.rs"],
    );
    assert_eq!(case.run("gates = [\"diff\"]"), 0);
    assert_eq!(
        case.run("gates = [\"paths\"]\nfull = [\"src/native.rs\", \"src/web.rs\"]"),
        0
    );
    assert_eq!(case.run("gates = [\"paths\"]\nfull = [\"src\"]"), 0);
    assert_eq!(
        case.run("gates = [\"paths\"]\nfull = [\"src/absent.rs\"]"),
        1
    );
}

#[cfg(unix)]
#[test]
fn a_run_refuses_what_neither_execution_measures() {
    let case = RunCase::new(&["src/nobody.rs"], &["src/lib.rs"], &["src/lib.rs"]);
    assert_eq!(case.run("gates = [\"diff\"]"), 1);
    assert_eq!(
        case.run("gates = [\"paths\"]\nfull = [\"src/nobody.rs\"]"),
        1
    );
    assert_eq!(case.run("gates = [\"paths\"]\nfull = [\"src\"]"), 1);
}

#[test]
fn diff_passes_a_rewind_and_says_nothing_new_came_in() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    let dropped = diff_commit(&repo.root, "dropped");
    diff_git(&repo.root, &["reset", "-q", "--hard", &repo.base]);
    let (lcov, raw, annotated) = diff_reports(&repo.root, false, true, true);
    for context in [before(&dropped), ctx_base(&dropped)] {
        let output = diff_gate(
            &lcov,
            &raw,
            &annotated,
            &repo.root,
            &[],
            Target::Native,
            &context,
        )
        .expect("a rewind brings nothing in");
        assert!(output[0].contains("nothing new came in"), "{output:?}");
    }
}

#[test]
fn diff_refuses_a_new_branch_at_the_default_tip_and_says_what_to_do() {
    let repo = two_commits_pushed();
    default_branch(&repo, "HEAD");
    let error = judge_uncovered_third(&repo, &before(&"0".repeat(40))).expect_err("refused");
    for words in [
        "new branch",
        "first push of the default branch",
        "push a commit",
        "--base",
    ] {
        assert!(error.contains(words), "{words}: {error}");
    }
}

#[test]
fn diff_judges_a_source_renamed_from_another_ending_whole() {
    let mut repo = diff_repo();
    diff_git(&repo.root, &["mv", "src/lib.rs", "src/lib.txt"]);
    fs::write(repo.root.join("src/lib.txt"), "one\ntwo\nthree\n").expect("text");
    repo.base = diff_commit(&repo.root, "text");
    diff_git(&repo.root, &["mv", "src/lib.txt", "src/lib.rs"]);
    let error = judge_uncovered_third(&repo, &ctx_base(&repo.base)).expect_err("judged");
    assert_eq!(error, UNCOVERED_THIRD);
}

#[test]
fn a_floor_row_of_a_file_that_became_type_only_is_dropped() {
    let case = floor_lib_case(true, true, true);
    fs::write(case.root.join("src/types.rs"), "pub struct S;\n").expect("source");
    let rows = "# h\nsrc/types.rs\t3\t0\n";
    write_floor_file(&case.root, Target::Native, rows);
    floor(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("no code, nothing to measure");
    let plan = floor_lower_plan(&BTreeMap::new(), &case.root, Target::Native, &ctx())
        .expect("the run does not refuse it");
    assert!(plan.rows.is_empty(), "{:?}", plan.output);
    floor_write(
        &case.lcov,
        &case.raw,
        &case.annotated,
        &case.root,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect("writes");
    let text = floor_text(&case.root, Target::Native);
    assert!(!text.contains("src/types.rs"), "{text}");
}

#[test]
fn examples_and_benches_are_no_production_source_for_the_new_gates() {
    let repo = diff_repo();
    for folder in ["examples", "benches", "src/benches"] {
        fs::create_dir_all(repo.root.join(folder)).expect("folder");
        fs::write(repo.root.join(folder).join("x.rs"), "fn main() {}\n").expect("source");
    }
    // Something to judge beside them.
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\n\n").expect("change");
    let reports = diff_reports(&repo.root, true, true, true);
    diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &repo.root,
        &[],
        Target::Native,
        &ctx_base(&repo.base),
    )
    .expect("the report leaves them out, so the gate does too");
    check_require_sources(
        &repo.root,
        Path::new("."),
        &BTreeSet::from(["src/lib.rs".to_owned()]),
        &[],
    )
    .expect("require_sources beside a new gate leaves them out");
    // totals alone judges as 0.1.3 did: every source below the folder.
    let error = totals(&reports.1, Some(&repo.root.join("examples")), None).expect_err("0.1.3");
    assert!(error.contains("examples/x.rs"), "{error}");
}

#[test]
fn macro_definitions_and_compiler_macros_in_constants_are_no_code() {
    let directory = tempfile::tempdir().expect("directory");
    let judged = |text: &str| {
        fs::write(directory.path().join("x.rs"), text).expect("source");
        holds_no_code(directory.path(), "x.rs")
    };
    for text in [
        "#[macro_export]\nmacro_rules! m {\n    () => { run() };\n}\n",
        "pub const V: &str = env!(\"A\");\npub static O: Option<&str> = option_env!(\"A\");\n",
        "const A: &str = concat!(\"a\", stringify!(b));\nconst B: &str = include_str!(\"b\");\n",
        "const C: &[u8] = include_bytes!(\"c\");\nconst D: (u32, u32, &str) = (line!(), column!(), file!());\n",
        "const E: &str = module_path!();\nconst F: bool = cfg!(unix);\nconst G: &str = core::env!(\"G\");\n",
        "impl S {\n    const V: &str = env!(\"A\");\n}\ntrait T {\n    const V: &str = concat!(\"a\");\n}\n",
    ] {
        assert!(judged(text), "{text}");
    }
    for text in [
        "m!();\n",
        "const A: u8 = make!();\n",
        "static A: u8 = my::env!();\n",
        "include!(\"generated.rs\");\n",
        "env!(\"A\");\n",
        "pub fn f() -> &'static str {\n    env!(\"A\")\n}\n",
        "const A: fn() = || println!();\n",
        "#[generate]\nmacro_rules! m {\n    () => {};\n}\n",
    ] {
        assert!(!judged(text), "{text}");
    }
}

#[test]
fn a_totals_only_report_without_file_names_passes_and_gate_refuses_it_as_before() {
    let case = floor_lib_case(true, true, true);
    let raw = serde_json::json!({
        "type": "llvm.coverage.json.export",
        "data": [{"totals": {
            "lines": {"count": 2, "covered": 2},
            "branches": {"count": 2, "covered": 2},
        }}],
    });
    fs::write(case.root.join("coverage.json"), raw.to_string()).expect("json");
    fs::write(case.root.join("coverage.lcov"), &case.lcov).expect("lcov");
    fs::write(case.root.join("coverage.txt"), &case.annotated).expect("txt");
    let config = parse_config("[coverage]\ngates = [\"totals\"]\n");
    let root = &case.root;
    let (code, _, _) = run_gates(
        root,
        root,
        &config,
        &[Gate::Totals],
        Target::Native,
        &env_map(),
    );
    assert_eq!(code, 0);
    let judged = Judged::read(
        "native",
        root,
        [
            &root.join("coverage.lcov"),
            &root.join("coverage.json"),
            &root.join("coverage.txt"),
        ],
        &root.join("absent.toml"),
    )
    .expect("manifest")
    .expect("the reports are the gate's to judge");
    let error = gate(
        &judged.lcov,
        &judged.raw,
        &judged.annotated,
        &judged.root,
        &[],
        Target::Native,
    )
    .expect_err("no file names");
    assert_eq!(error, "Missing companion raw LLVM JSON");
}

#[test]
fn diff_refuses_a_shallow_checkout_that_has_no_merge_base() {
    let repo = diff_repo();
    fs::write(repo.root.join("src/lib.rs"), "one\ntwo\nthree\n").expect("added line");
    diff_commit(&repo.root, "uncovered");
    fs::write(repo.root.join("README"), "x\n").expect("readme");
    diff_commit(&repo.root, "readme");
    let holder = tempfile::tempdir().expect("holder");
    let url = format!("file://{}", repo.root.display());
    diff_git(
        holder.path(),
        &["clone", "-q", "--depth", "2", &url, "clone"],
    );
    let clone = holder.path().join("clone");
    diff_git(&clone, &["remote", "remove", "origin"]);
    let reports = diff_reports(&clone, true, true, true);
    let error = diff_gate(
        &reports.0,
        &reports.1,
        &reports.2,
        &clone,
        &[],
        Target::Native,
        &ctx(),
    )
    .expect_err("the tip is not the push");
    assert!(
        error.contains("shallow") && error.contains("history = true") && error.contains("--base"),
        "{error}"
    );
}

#[test]
fn a_change_beside_the_production_sources_is_nothing_to_judge() {
    let repo = diff_repo();
    fs::create_dir_all(repo.root.join("tests")).expect("tests");
    for file in ["README.md", "Cargo.lock", "tests/t.rs"] {
        fs::write(repo.root.join(file), "a\n").expect("file");
    }
    let head = diff_commit(&repo.root, "beside");
    default_branch(&repo, "HEAD");
    for file in ["README.md", "Cargo.lock", "tests/t.rs"] {
        fs::write(repo.root.join(file), "b\n").expect("file");
    }
    let (lcov, raw, annotated) = diff_reports(&repo.root, true, true, true);
    for context in [before(&head), ctx_base(&head), before(&"0".repeat(40))] {
        let error = diff_gate(
            &lcov,
            &raw,
            &annotated,
            &repo.root,
            &[],
            Target::Native,
            &context,
        )
        .expect_err("nothing was looked at");
        assert!(error.contains("nothing to judge"), "{error}");
    }
}

#[test]
fn an_attribute_macro_on_an_extern_block_is_code() {
    let directory = tempfile::tempdir().expect("directory");
    let judged = |text: &str| {
        fs::write(directory.path().join("x.rs"), text).expect("source");
        holds_no_code(directory.path(), "x.rs")
    };
    assert!(!judged("#[generate]\nextern \"C\" {}\n"));
    assert!(!judged("extern \"C\" {\n    #[generate]\n    fn f();\n}\n"));
    assert!(judged(
        "#[link(name = \"c\")]\nextern \"C\" {\n    #[link_name = \"x\"]\n    fn f();\n}\n"
    ));
}
