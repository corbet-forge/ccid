//! The central release channel (channel.json) must name real releases: a malformed entry would stop every repository that follows the channel.

use serde_json::Value;

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn channel_json_names_full_commit_ids_and_sha256_digests() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut entries = vec![&channel["default"]];
    if let Some(classes) = channel["classes"].as_object() {
        entries.extend(classes.values());
    }
    assert!(!entries.is_empty());
    for entry in entries {
        let revision = entry["revision"].as_str().unwrap_or_default();
        let digest = entry["sha256"].as_str().unwrap_or_default();
        assert!(
            is_hex(revision, 40),
            "channel revision {revision:?} is not a full commit id"
        );
        assert!(
            is_hex(digest, 64),
            "channel digest {digest:?} is not a sha256"
        );
    }
}

/// ccid reads only the newest `MAX_PREVIOUS` entries of `previous` and passes over the rest without a word: a
/// repository rendered by one of those releases turns red when the channel lands. ccid's own CI refuses the list.
fn ignored_previous(channel: &Value) -> Option<String> {
    let max = ccidmain::render_previous::MAX_PREVIOUS;
    let list = channel["previous"].as_array()?;
    let ignored: Vec<&str> = list
        .iter()
        .skip(max)
        .map(|entry| entry["default"]["revision"].as_str().unwrap_or("?"))
        .collect();
    (!ignored.is_empty()).then(|| {
        format!(
            "channel.json lists {} `previous` releases and ccid reads {max}: ignored: {}",
            list.len(),
            ignored.join(", ")
        )
    })
}

#[test]
fn channel_json_lists_no_more_previous_releases_than_ccid_reads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    if let Some(refusal) = ignored_previous(&channel) {
        panic!("{refusal}");
    }
}

#[test]
fn a_previous_release_past_the_ones_ccid_reads_is_named() {
    let max = ccidmain::render_previous::MAX_PREVIOUS;
    let entry = |n: usize| serde_json::json!({"default": {"revision": format!("{n:040x}")}});
    let full: Vec<Value> = (0..max).map(entry).collect();
    assert_eq!(
        ignored_previous(&serde_json::json!({"previous": full})),
        None
    );
    let over: Vec<Value> = (0..=max).map(entry).collect();
    let refusal = ignored_previous(&serde_json::json!({"previous": over})).unwrap();
    assert!(
        refusal.ends_with(&format!("ignored: {max:040x}")),
        "{refusal}"
    );
}

/// Where the runner serves releases (`CCID_TOOL_URL`, the package base): every channel entry must exist there with exactly the digest the channel names. Runs when the
/// runner provides the base (CI on the heavy runner); a workstation without it only checks the format above.
#[test]
fn channel_json_entries_are_published_with_the_named_digest() {
    use sha2::{Digest, Sha256};
    let Some(base) = std::env::var("CCID_TOOL_URL")
        .ok()
        .filter(|value| !value.is_empty())
    else {
        eprintln!("CCID_TOOL_URL is not set: published-digest check skipped");
        let _ = std::fs::write(marker(), "skipped: CCID_TOOL_URL is not set\n");
        return;
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut entries = vec![("default", &channel["default"])];
    if let Some(classes) = channel["classes"].as_object() {
        entries.extend(classes.iter().map(|(class, entry)| (class.as_str(), entry)));
    }
    let mut checked = std::collections::BTreeSet::new();
    for (class, entry) in entries {
        let revision = entry["revision"].as_str().unwrap();
        let digest = entry["sha256"].as_str().unwrap();
        // The shim downloads `ccid-<triple>` of the runner (CCID_TOOL_TRIPLE): the `macos` class names the macOS binary, every other class the Linux one.
        let file = if class == "macos" {
            "ccid-x86_64-apple-darwin"
        } else {
            "ccid-x86_64-unknown-linux-gnu"
        };
        if !checked.insert((revision.to_owned(), digest.to_owned(), file)) {
            continue;
        }
        let url = format!("{base}/{revision}/{file}");
        // The helper's error names this URL (base, revision and file) and leads the
        // failure message, followed by the channel class: a forge outage must read as
        // "forge unreachable: ...", not as a missing release.
        let fetched = fetch_release(&url, FORGE_FETCH_ATTEMPTS, &FORGE_RETRY_DELAYS)
            .unwrap_or_else(|error| panic!("{error} (class {class})"));
        let actual = format!("{:x}", Sha256::digest(&fetched.bytes));
        assert_eq!(
            actual, digest,
            "release {revision} ({file}, class {class}): the registry's digest differs from the channel's"
        );
    }
    eprintln!(
        "channel.json: {} release(s) fetched and digest-checked",
        checked.len()
    );
}

/// The number of attempts the published-digest check makes at a forge that looks down before it calls the forge
/// unreachable (see `fetch_release`): about a minute of waiting between them.
const FORGE_FETCH_ATTEMPTS: usize = 6;

/// The backoff between forge-fetch attempts in `fetch_release`: 2, 4, 8, 16, 32 s (five pauses for six attempts,
/// 62 s in all) — a hint of outage is ridden out, a wrong channel is a plain 4xx and never waits.
const FORGE_RETRY_DELAYS: [std::time::Duration; 5] = [
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(4),
    std::time::Duration::from_secs(8),
    std::time::Duration::from_secs(16),
    std::time::Duration::from_secs(32),
];

/// A fetched release: its bytes and the number of attempts the fetch took (the tests below pin both).
struct Fetched {
    bytes: Vec<u8>,
    attempts: usize,
}

/// Fetch a release from the package registry at `url` with curl, telling a forge outage from a wrong channel: a
/// transport failure (curl exit 5, 6, 7, 28, 35, 52, 55 or 56) or an HTTP 5xx is retried — the pause before the
/// second attempt is `delays[0]`, before the third `delays[1]` and so on, with `attempts` the most tries made — and
/// once they are spent the error reads `forge unreachable: ...`. An HTTP 4xx is never retried: the release is not
/// there, and the error keeps the `cannot be fetched from the package registry` text. The code comes from
/// `--write-out '%{http_code}'`, appended to curl's stdout: on an HTTP error `--fail` leaves only that code there,
/// on success the body's own bytes precede it, and a transport failure reports `000`.
fn fetch_release(
    url: &str,
    attempts: usize,
    delays: &[std::time::Duration],
) -> Result<Fetched, String> {
    assert!(attempts >= 1, "fetch_release: at least one attempt");
    let mut last: Option<String> = None;
    for attempt in 1..=attempts {
        let output = std::process::Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-time",
                "300",
                "--write-out",
                "%{http_code}",
            ])
            .arg(url)
            .output()
            .expect("curl runs");
        // The code is the last three digits curl appended; the body of a successful fetch ends before them.
        let (code, body_bytes): (u32, &[u8]) = if output.stdout.len() >= 3 {
            let split = output.stdout.len() - 3;
            let code = std::str::from_utf8(&output.stdout[split..])
                .ok()
                .and_then(|text| text.parse().ok())
                .unwrap_or(0);
            (code, &output.stdout[..split])
        } else {
            (0, &output.stdout[..])
        };
        let exit = output.status.code();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if output.status.success() {
            return Ok(Fetched {
                bytes: body_bytes.to_vec(),
                attempts: attempt,
            });
        }
        if (400..500).contains(&code) {
            return Err(format!(
                "cannot be fetched from the package registry: {url} returned HTTP {code}: {stderr}"
            ));
        }
        let retryable = matches!(exit, Some(5 | 6 | 7 | 28 | 35 | 52 | 55 | 56))
            || (500..600).contains(&code)
            // `--fail` turns every HTTP error into exit 22; the code above, not the exit, decides those.
            || (code == 0 && exit.is_none());
        if !retryable {
            return Err(format!(
                "cannot be fetched from the package registry: {url}: curl exit {:?}: {stderr}",
                exit
            ));
        }
        let what = if (500..600).contains(&code) {
            format!("HTTP {code}")
        } else {
            format!("curl exit {}", exit.unwrap_or(-1))
        };
        last = Some(format!(
            "forge unreachable: {url}: {what} after {attempt} attempt(s): {stderr}"
        ));
        if attempt < attempts {
            let pause = delays
                .get(attempt - 1)
                .copied()
                .unwrap_or(std::time::Duration::ZERO);
            std::thread::sleep(pause);
        }
    }
    Err(last.expect("attempts >= 1 leaves a last failure"))
}

/// Refuses a channel row whose revision has no release record, or whose sha256 differs from the record.
/// Reads cidr's `release-record.json` bytes (cidr `src/release/record.rs`: schema, program, commit, assets
/// with platform/name/size/sha256/url) and checks them against one channel entry. A pure function over the
/// record bytes, so the channel test fetches the record the release itself wrote (see the test below);
/// verify itself stays forge-independent.
fn recording_guard(data: &[u8], revision: &str, digest: &str) -> Result<(), String> {
    let record: Value = serde_json::from_slice(data)
        .map_err(|error| format!("release-record.json is not a release record: {error}"))?;
    if record["schema"] != 1 {
        return Err(format!(
            "release-record.json has schema {}, this guard reads 1",
            record["schema"]
        ));
    }
    if record["program"] != "ccid" {
        return Err(format!(
            "release-record.json names program {:?}, not ccid",
            record["program"]
        ));
    }
    if record["commit"] != revision {
        return Err(format!(
            "channel revision {revision} has no release record (the record names commit {})",
            record["commit"]
        ));
    }
    let asset = record["assets"]
        .as_array()
        .and_then(|assets| {
            assets.iter().find(|asset| {
                asset["platform"] == "linux-x86_64"
                    && asset["name"].as_str().is_some_and(|name| {
                        name.starts_with("ccid-v") && name.ends_with("-x86_64-unknown-linux-gnu")
                    })
            })
        })
        .ok_or_else(|| format!("release record for {revision} names no ccid linux-x86_64 asset"))?;
    if asset["sha256"] != digest {
        return Err(format!(
            "channel sha256 for {revision} differs from its release record ({} != {})",
            digest, asset["sha256"]
        ));
    }
    Ok(())
}

/// Channel rows released before ccid released through cidr: their releases carry no `release-record.json`,
/// because the release itself did not write one then. This list only ever shrinks (a row leaves it when the
/// channel moves past it); a new row is never added to it.
const GRANDFATHERED: [&str; 1] = ["d489e3b58030aedfb78defec256f2de48740b5f4"];

/// The scheme://host of `url` (its origin), for deriving the forge API from the package base.
fn forge_base(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://")?.1;
    let host = after_scheme.split('/').next()?;
    (!host.is_empty()).then(|| format!("{}://{host}", url.split_once("://").unwrap().0))
}

/// Picks, per release in one page of the forge's release-list API, the `browser_download_url` of its asset
/// named `release-record.json`; a release without that asset contributes nothing. A pure function over the
/// API JSON, so the paging and fetching around it stay testable (see the tests below).
fn record_urls(page: &[u8]) -> Result<Vec<String>, String> {
    let releases: Value = serde_json::from_slice(page)
        .map_err(|error| format!("the forge release list is not JSON: {error}"))?;
    let releases = releases
        .as_array()
        .ok_or_else(|| "the forge release list is not a JSON array".to_owned())?;
    Ok(releases
        .iter()
        .filter_map(|release| {
            release["assets"].as_array().and_then(|assets| {
                assets
                    .iter()
                    .find(|asset| asset["name"] == "release-record.json")
            })
        })
        .filter_map(|asset| asset["browser_download_url"].as_str().map(str::to_owned))
        .collect())
}

/// Every `release-record.json` the forge's published ccid releases carry, fetched and mapped by the record's
/// own commit. The release itself writes the record (cidr writes it into every release it promotes, covered
/// by `SHA256SUMS`), nobody stages it; ccid is a public repository, so the anonymous API suffices. Paging is
/// bounded and stops at the first empty page; a forge outage reads as `forge unreachable: ...` via
/// `fetch_release`, like the published-digest check.
fn fetch_release_records(
    forge: &str,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, String> {
    const PAGE_SIZE: usize = 50;
    const MAX_PAGES: usize = 20;
    let mut records = std::collections::BTreeMap::new();
    for page in 1..=MAX_PAGES {
        let url = format!(
            "{forge}/api/v1/repos/corbet-forge/ccid/releases?limit={PAGE_SIZE}&page={page}"
        );
        let listed = fetch_release(&url, FORGE_FETCH_ATTEMPTS, &FORGE_RETRY_DELAYS)?;
        let urls = record_urls(&listed.bytes)?;
        let empty_page = serde_json::from_slice::<Value>(&listed.bytes)
            .ok()
            .and_then(|page| page.as_array().cloned())
            .is_some_and(|releases| releases.is_empty());
        if empty_page {
            break;
        }
        for url in urls {
            let fetched = fetch_release(&url, FORGE_FETCH_ATTEMPTS, &FORGE_RETRY_DELAYS)?;
            let record: Value = serde_json::from_slice(&fetched.bytes)
                .map_err(|error| format!("release-record.json from {url} is not JSON: {error}"))?;
            let commit = record["commit"]
                .as_str()
                .ok_or_else(|| format!("release-record.json from {url} names no commit"))?
                .to_owned();
            records.insert(commit, fetched.bytes);
        }
    }
    Ok(records)
}

/// Checks one channel row against the records the forge's releases carry: a grandfathered row is skipped
/// with a line on stderr, a row with no record fails naming its revision, any other row must pass
/// `recording_guard` on its record.
fn check_row(
    records: &std::collections::BTreeMap<String, Vec<u8>>,
    revision: &str,
    digest: &str,
) -> Result<(), String> {
    match records.get(revision) {
        Some(data) => recording_guard(data, revision, digest),
        None if GRANDFATHERED.contains(&revision) => {
            eprintln!(
                "channel revision {revision}: no release record (grandfathered, released before ccid released through cidr): skipped"
            );
            Ok(())
        }
        None => Err(format!(
            "channel revision {revision} has no release record on the forge"
        )),
    }
}

/// Every ccid channel row (default and each class except `macos`; the `previous` entries and `tools` are not
/// ccid rows of today) must have a record the release itself wrote, whose commit is the row's revision and
/// whose linux asset sha256 is the row's. Gated exactly like the published-digest check: it runs when
/// `CCID_TOOL_URL` is set (CI with the forge), otherwise it writes the skip reason and returns. The forge's
/// base (scheme://host) is derived from `CCID_TOOL_URL`, and the public repository's releases are read
/// anonymously through its API.
#[test]
fn channel_rows_have_a_release_record_with_the_named_digest() {
    let Some(tool_url) = std::env::var("CCID_TOOL_URL")
        .ok()
        .filter(|value| !value.is_empty())
    else {
        eprintln!("CCID_TOOL_URL is not set: record guard skipped");
        let _ = std::fs::write(marker(), "skipped: CCID_TOOL_URL is not set\n");
        return;
    };
    let forge = forge_base(&tool_url).unwrap_or_else(|| {
        panic!("CCID_TOOL_URL {tool_url:?} has no scheme://host to derive the forge from")
    });
    let records = fetch_release_records(&forge).unwrap_or_else(|error| panic!("{error}"));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut entries = vec![("default", &channel["default"])];
    if let Some(classes) = channel["classes"].as_object() {
        entries.extend(
            classes
                .iter()
                .filter(|(class, _)| class.as_str() != "macos")
                .map(|(class, entry)| (class.as_str(), entry)),
        );
    }
    for (class, entry) in entries {
        let revision = entry["revision"].as_str().unwrap();
        let digest = entry["sha256"].as_str().unwrap();
        check_row(&records, revision, digest)
            .unwrap_or_else(|error| panic!("{error} (class {class})"));
    }
    eprintln!("channel.json: release records checked");
}

fn sample_record(commit: &str, sha256: &str) -> Vec<u8> {
    serde_json::json!({
        "schema": 1,
        "program": "ccid",
        "product": null,
        "repository": "corbet-forge/ccid",
        "version": "0.1.0",
        "class": "minor",
        "commit": commit,
        "tag": "v0.1.0",
        "release_url": "https://forge.corbet.ch/corbet-forge/ccid/releases/tag/v0.1.0",
        "assets": [{
            "name": "ccid-v0.1.0-x86_64-unknown-linux-gnu",
            "platform": "linux-x86_64",
            "size": 42,
            "sha256": sha256,
            "url": "https://forge.corbet.ch/corbet-forge/ccid/releases/download/v0.1.0/ccid-v0.1.0-x86_64-unknown-linux-gnu"
        }],
        "packages": []
    })
    .to_string()
    .into_bytes()
}

#[test]
fn the_record_guard_refuses_a_missing_or_mismatched_record() {
    let revision = "a".repeat(40);
    let digest = "b".repeat(64);
    let good = sample_record(&revision, &digest);
    assert!(recording_guard(&good, &revision, &digest).is_ok());
    // A record for another commit: the channel row has no release record.
    let other = sample_record(&"c".repeat(40), &digest);
    let error = recording_guard(&other, &revision, &digest).err().unwrap();
    assert!(error.contains("has no release record"), "{error}");
    // The right commit with another digest: the channel sha256 differs from the record.
    let wrong = sample_record(&revision, &"d".repeat(64));
    let error = recording_guard(&wrong, &revision, &digest).err().unwrap();
    assert!(error.contains("differs from its release record"), "{error}");
    // Not a record at all.
    assert!(recording_guard(b"{}", &revision, &digest).is_err());
    assert!(recording_guard(b"not json", &revision, &digest).is_err());
}

#[test]
fn record_urls_picks_each_releases_record_url_and_ignores_releases_without_one() {
    let page = serde_json::json!([
        {"tag_name": "v0.1.0", "assets": [
            {"name": "ccid-v0.1.0-x86_64-unknown-linux-gnu", "browser_download_url": "https://forge.example/ccid-v0.1.0-x86_64-unknown-linux-gnu"},
            {"name": "release-record.json", "browser_download_url": "https://forge.example/release-record-v0.1.0.json"}
        ]},
        {"tag_name": "ccid-old", "assets": [
            {"name": "ccid-linux.zip", "browser_download_url": "https://forge.example/ccid-linux.zip"}
        ]},
        {"tag_name": "v0.2.0", "assets": [
            {"name": "release-record.json", "browser_download_url": "https://forge.example/release-record-v0.2.0.json"}
        ]},
        {"tag_name": "no-assets", "assets": []}
    ])
    .to_string();
    assert_eq!(
        record_urls(page.as_bytes()).unwrap(),
        vec![
            "https://forge.example/release-record-v0.1.0.json",
            "https://forge.example/release-record-v0.2.0.json",
        ]
    );
    assert!(record_urls(b"[]").unwrap().is_empty());
    assert!(record_urls(b"not json").is_err());
}

#[test]
fn a_stubbed_forge_record_makes_a_matching_row_pass_and_a_wrong_digest_fail() {
    let revision = "a".repeat(40);
    let digest = "b".repeat(64);
    let record = sample_record(&revision, &digest);
    // The stub serves, in order, over its own listener (its port must be known before the list naming the
    // record can be built): page 1 (naming the record), the record, then page 2 (empty, ending the paging).
    let records = {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local port");
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let record_url =
            format!("{base}/corbet-forge/ccid/releases/download/v0.1.0/release-record.json");
        let page1 = serde_json::json!([{
            "tag_name": "v0.1.0",
            "assets": [{
                "name": "release-record.json",
                "browser_download_url": record_url
            }]
        }])
        .to_string();
        let script: Vec<(u16, Vec<u8>)> = vec![
            (200, page1.into_bytes()),
            (200, record.clone()),
            (200, b"[]".to_vec()),
        ];
        let counter = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let served = std::sync::Arc::clone(&counter);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = Vec::new();
                let mut chunk = [0u8; 8192];
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&chunk[..read]),
                    }
                }
                let index = {
                    let mut count = counter.lock().unwrap();
                    let index = *count;
                    *count += 1;
                    index
                };
                let (code, body) = &script[index.min(script.len() - 1)];
                let head = format!(
                    "HTTP/1.1 {code} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });
        let fetched = fetch_release_records(&base)
            .unwrap_or_else(|error| panic!("the stubbed forge serves its records: {error}"));
        assert_eq!(*served.lock().unwrap(), 3, "page, record, empty page");
        fetched
    };
    assert_eq!(records.len(), 1);
    // A matching row passes against the record the stubbed forge carries.
    check_row(&records, &revision, &digest).unwrap();
    // A row with another sha256 fails against that same record.
    let error = check_row(&records, &revision, &"d".repeat(64))
        .err()
        .unwrap();
    assert!(error.contains("differs from its release record"), "{error}");
    // A row with no record on the (stubbed) forge and not grandfathered fails naming its revision.
    let missing = "e".repeat(40);
    let error = check_row(&records, &missing, &digest).err().unwrap();
    assert!(error.contains(&missing), "{error}");
    assert!(error.contains("no release record"), "{error}");
}

/// Evidence for operators: a passing test prints nothing in the CI log, so the outcome (checked or skipped) is also written below the target directory.
fn marker() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("channel-check.txt")
}

/// A tiny HTTP server on 127.0.0.1 (std only) answering `script` in order — the last entry repeats — one request per
/// connection. Returns the base URL and the number of requests served so far; the thread outlives the test.
fn serve_script(script: &[(u16, &[u8])]) -> (String, std::sync::Arc<std::sync::Mutex<usize>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let served = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let counter = std::sync::Arc::clone(&served);
    let script: Vec<(u16, Vec<u8>)> = script
        .iter()
        .map(|(code, body)| (*code, body.to_vec()))
        .collect();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut chunk = [0u8; 8192];
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let index = {
                let mut count = counter.lock().unwrap();
                let index = *count;
                *count += 1;
                index
            };
            let (code, body) = &script[index.min(script.len() - 1)];
            let reason = match code {
                200 => "OK",
                404 => "Not Found",
                503 => "Service Unavailable",
                _ => "Reply",
            };
            let head = format!(
                "HTTP/1.1 {code} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
    (base, served)
}

#[test]
fn a_closed_port_fails_as_forge_unreachable_after_the_given_attempts() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{port}/some/revision/ccid-x86_64-unknown-linux-gnu");
    let error = fetch_release(&url, 3, &[std::time::Duration::ZERO; 2])
        .err()
        .expect("a closed port cannot be fetched");
    assert!(
        error.starts_with("forge unreachable:"),
        "a forge outage must not read as a missing release: {error}"
    );
    assert!(error.contains(&url), "the base URL is named: {error}");
    assert!(
        error.contains("after 3 attempt(s)"),
        "the attempt count is named: {error}"
    );
    assert!(
        error.contains("curl exit 7"),
        "the exit code is named: {error}"
    );
    assert!(
        error.contains("Failed to connect"),
        "curl's stderr is named: {error}"
    );
}

#[test]
fn a_404_fails_at_once_as_cannot_be_fetched() {
    let (base, served) = serve_script(&[(404, b"no such release")]);
    let url = format!("{base}/some/revision/ccid-x86_64-unknown-linux-gnu");
    let error = fetch_release(&url, 6, &[std::time::Duration::ZERO; 5])
        .err()
        .expect("a 404 cannot be fetched");
    assert!(
        error.contains("cannot be fetched from the package registry"),
        "a wrong channel keeps the existing text: {error}"
    );
    assert!(
        error.contains("HTTP 404"),
        "the HTTP code is named: {error}"
    );
    assert_eq!(
        *served.lock().unwrap(),
        1,
        "a 4xx is never retried, however many attempts remain"
    );
}

#[test]
fn a_503_twice_then_200_succeeds_on_the_third_attempt() {
    let body: &[u8] = b"known bytes\x00\xff202";
    let (base, served) = serve_script(&[(503, b""), (503, b""), (200, body)]);
    let url = format!("{base}/some/revision/ccid-x86_64-unknown-linux-gnu");
    let fetched = fetch_release(&url, 6, &[std::time::Duration::ZERO; 5])
        .unwrap_or_else(|error| panic!("the third attempt brings the release: {error}"));
    assert_eq!(fetched.bytes, body, "the body is the server's bytes");
    assert_eq!(fetched.attempts, 3, "two 503s, then success");
    assert_eq!(*served.lock().unwrap(), 3);
}

/// The channel also carries the fleet data (`fleet`), which must be valid: every `fleet = true` check of every repository reads it.
#[test]
fn channel_json_carries_valid_fleet_data() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let bytes = std::fs::read(path).unwrap();
    let fleet = ccid::fleet::from_channel(&bytes).unwrap();
    assert_eq!(fleet.schema, ccid::fleet::SCHEMA);
    assert_eq!(fleet.digest().unwrap().len(), 64);
    // The release selection the shim reads sits beside it, unchanged in shape.
    let channel: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(channel["default"]["revision"].is_string());
    assert!(channel["classes"].is_object());
}

/// The tools of the pipeline (`cidr`, `cidd`) are members of the channel, `tools.<name>`, with the shape of the channel's own
/// release selection: a `default` and per-class overrides, each a full commit id and a sha256. The member of a tool is added
/// when its first release is published and its digest verified; any member that is there must be well formed, because the
/// release and delivery jobs of every repository that renders them run the binary it names.
#[test]
fn channel_json_tool_members_name_full_commit_ids_and_sha256_digests() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let Some(tools) = channel.get("tools") else {
        return;
    };
    for (name, member) in tools.as_object().expect("tools is an object") {
        assert!(
            ["cidr", "cidd"].contains(&name.as_str()),
            "the channel names a tool no pipeline step fetches: {name}"
        );
        let mut entries = vec![&member["default"]];
        if let Some(classes) = member["classes"].as_object() {
            entries.extend(classes.values());
        }
        for entry in entries {
            let revision = entry["revision"].as_str().unwrap_or_default();
            let digest = entry["sha256"].as_str().unwrap_or_default();
            assert!(is_hex(revision, 40), "{name}: revision {revision:?}");
            assert!(is_hex(digest, 64), "{name}: digest {digest:?}");
        }
    }
}

/// `verdict_sources.toml`: the files that decide a verdict, and the stated exceptions.
struct VerdictSources {
    ccid: Vec<String>,
    cmnp: Vec<String>,
    unchanged: Vec<Unchanged>,
}

struct Unchanged {
    commit: String,
    file: String,
    why: String,
}

impl VerdictSources {
    fn read(text: &str) -> Self {
        let table: toml::Table = toml::from_str(text).expect("verdict_sources.toml is TOML");
        let strings = |key: &str| -> Vec<String> {
            table[key]
                .as_array()
                .unwrap_or_else(|| panic!("verdict_sources.toml: {key} is a list"))
                .iter()
                .map(|value| value.as_str().expect("a path").to_owned())
                .collect()
        };
        let field = |entry: &toml::Value, key: &str| -> String {
            entry
                .get(key)
                .and_then(toml::Value::as_str)
                .unwrap_or_else(|| panic!("verdict_sources.toml: unchanged needs {key}"))
                .to_owned()
        };
        let unchanged = table
            .get("unchanged")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .map(|entry| Unchanged {
                commit: field(entry, "commit"),
                file: field(entry, "file"),
                why: field(entry, "why"),
            })
            .collect();
        VerdictSources {
            ccid: strings("ccid"),
            cmnp: strings("cmnp"),
            unchanged,
        }
    }
}

/// Why the list cannot be derived on this machine (a shallow checkout, no cmnp clone): the test is then skipped.
struct Undecidable(String);

fn git(repo: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn has_commit(repo: &std::path::Path, revision: &str) -> bool {
    git(repo, &["cat-file", "-e", &format!("{revision}^{{commit}}")]).is_some()
}

/// `VERDICT_EPOCH` as the tree at `revision` declares it.
fn verdict_epoch(repo: &std::path::Path, revision: &str) -> Option<String> {
    let found = git(
        repo,
        &[
            "grep",
            "-h",
            "-E",
            "^pub const VERDICT_EPOCH: u32 = [0-9]+;",
            revision,
            "--",
            "*.rs",
        ],
    )?;
    let mut lines = found.lines();
    let line = lines.next()?;
    lines.next().is_none().then(|| line.trim().to_owned())
}

/// The cmnp revision the root manifest pins at `revision`.
fn cmnp_pin(repo: &std::path::Path, revision: &str) -> Option<String> {
    let manifest = git(repo, &["show", &format!("{revision}:Cargo.toml")])?;
    let line = manifest
        .lines()
        .find(|line| line.trim_start().starts_with("cmnp "))?;
    let pin = line.split("rev = \"").nth(1)?.get(..40)?;
    is_hex(pin, 40).then(|| pin.to_owned())
}

/// Whether a commit in `from..to` touches one of `paths` without a stated exception.
fn changed(
    repo: &std::path::Path,
    from: &str,
    to: &str,
    paths: &[String],
    unchanged: &[Unchanged],
) -> bool {
    if from == to {
        return false;
    }
    if git(repo, &["merge-base", "--is-ancestor", from, to]).is_none() {
        return true;
    }
    let mut args = vec![
        "log".to_owned(),
        "--format=commit %H".to_owned(),
        "--name-only".to_owned(),
        format!("{from}..{to}"),
        "--".to_owned(),
    ];
    args.extend(paths.iter().cloned());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some(log) = git(repo, &args) else {
        return true;
    };
    let mut commit = "";
    for line in log.lines() {
        if let Some(hash) = line.strip_prefix("commit ") {
            commit = hash;
        } else if !line.is_empty()
            && !unchanged
                .iter()
                .any(|entry| entry.commit == commit && entry.file == line)
        {
            return true;
        }
    }
    false
}

/// The earlier releases the `default` release keeps trusting, in the order the channel file names them.
fn derived_trust(
    repo: &std::path::Path,
    channel: &Value,
    sources: &VerdictSources,
    cmnp: Option<&std::path::Path>,
) -> Result<Vec<(String, String)>, Undecidable> {
    let current = channel["default"]["revision"].as_str().unwrap().to_owned();
    let mut candidates: Vec<(String, String)> = Vec::new();
    for earlier in channel["previous"].as_array().into_iter().flatten() {
        let mut entries = vec![&earlier["default"]];
        if let Some(classes) = earlier["classes"].as_object() {
            entries.extend(classes.values());
        }
        for entry in entries {
            let pair = (
                entry["revision"].as_str().unwrap_or_default().to_owned(),
                entry["sha256"].as_str().unwrap_or_default().to_owned(),
            );
            if pair.0 != current && is_hex(&pair.0, 40) && !candidates.contains(&pair) {
                candidates.push(pair);
            }
        }
    }
    for revision in std::iter::once(&current).chain(candidates.iter().map(|(revision, _)| revision))
    {
        if !has_commit(repo, revision) {
            return Err(Undecidable(format!(
                "{revision} is not in this checkout (shallow?)"
            )));
        }
    }
    let epoch = verdict_epoch(repo, &current);
    let pin = cmnp_pin(repo, &current);
    let mut trusted = Vec::new();
    for (revision, sha256) in candidates {
        if epoch.is_none() || verdict_epoch(repo, &revision) != epoch {
            continue;
        }
        if changed(repo, &revision, &current, &sources.ccid, &sources.unchanged) {
            continue;
        }
        let earlier_pin = cmnp_pin(repo, &revision);
        if earlier_pin.is_none() || pin.is_none() {
            continue;
        }
        if earlier_pin != pin {
            let (from, to) = (earlier_pin.unwrap(), pin.clone().unwrap());
            let cmnp = cmnp.ok_or_else(|| {
                Undecidable(format!(
                    "the cmnp pin moved ({from} to {to}): set CCID_CMNP_REPO"
                ))
            })?;
            for commit in [&from, &to] {
                if !has_commit(cmnp, commit) {
                    return Err(Undecidable(format!(
                        "cmnp {commit} is not in {}",
                        cmnp.display()
                    )));
                }
            }
            if changed(cmnp, &from, &to, &sources.cmnp, &sources.unchanged) {
                continue;
            }
        }
        trusted.push((revision, sha256));
    }
    Ok(trusted)
}

/// Whether `file` is a verdict source: listed itself, or under a listed directory (an entry ending in `/`).
fn is_source(sources: &[String], file: &str) -> bool {
    sources.iter().any(|source| {
        source == file || (source.ends_with('/') && file.starts_with(source.as_str()))
    })
}

/// The `"trusted"` member as the channel file writes it (two-space indent, one object per release), led by
/// `"trusted_for"`, the `default` revision it was derived for, when it names any release.
fn trusted_text(trusted: &[(String, String)], derived_for: &str) -> String {
    if trusted.is_empty() {
        return "  \"trusted\": []".to_owned();
    }
    let entries: Vec<String> = trusted
        .iter()
        .map(|(revision, sha256)| {
            format!("    {{\n      \"revision\": \"{revision}\",\n      \"sha256\": \"{sha256}\"\n    }}")
        })
        .collect();
    format!(
        "  \"trusted_for\": \"{derived_for}\",\n  \"trusted\": [\n{}\n  ]",
        entries.join(",\n")
    )
}

/// Replace the `"trusted"` member (with its `"trusted_for"`) of the channel text, or put it before `"previous"`.
fn with_trusted(text: &str, member: &str) -> String {
    if let Some(start) = text
        .find("\n  \"trusted_for\": ")
        .or_else(|| text.find("\n  \"trusted\": ["))
    {
        let rest = &text[start + 1..];
        let list = rest
            .find("  \"trusted\": [")
            .expect("trusted_for leads the trusted list");
        let end = if rest[list..].starts_with("  \"trusted\": []") {
            list + "  \"trusted\": []".len()
        } else {
            rest.find("\n  ]").expect("the trusted list closes") + "\n  ]".len()
        };
        format!("{}\n{member}{}", &text[..start], &rest[end..])
    } else {
        let at = text
            .find("\n  \"previous\": [")
            .expect("the channel has a previous list");
        format!("{}\n{member},{}", &text[..at], &text[at..])
    }
}

/// `trusted` is derived from `verdict_sources.toml`, never typed: recomputed from the history of this checkout. A shallow
/// checkout (CI) cannot decide it and skips; `CCID_BLESS_CHANNEL_TRUST=1` writes the derived list into channel.json.
#[test]
fn channel_json_trusted_is_derived_from_the_verdict_sources() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = repo.join("channel.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let channel: Value = serde_json::from_str(&text).unwrap();
    let sources =
        VerdictSources::read(&std::fs::read_to_string(repo.join("verdict_sources.toml")).unwrap());
    for entry in &sources.unchanged {
        assert!(
            is_hex(&entry.commit, 40),
            "unchanged: commit {:?}",
            entry.commit
        );
        assert!(
            is_source(&sources.ccid, &entry.file) || is_source(&sources.cmnp, &entry.file),
            "unchanged: {} is not a verdict source",
            entry.file
        );
        assert!(
            !entry.why.trim().is_empty(),
            "unchanged: {} {} says no why",
            entry.commit,
            entry.file
        );
    }
    for file in &sources.ccid {
        let path = repo.join(file);
        let exists = if file.ends_with('/') {
            path.is_dir()
        } else {
            path.is_file()
        };
        assert!(exists, "verdict source {file} does not exist");
    }
    // A list applies only to the default it was derived for; this holds without history, so a shallow checkout checks it
    // too (the binary refuses a stale list anyway).
    if channel["trusted"]
        .as_array()
        .is_some_and(|list| !list.is_empty())
    {
        assert_eq!(
            channel["trusted_for"], channel["default"]["revision"],
            "channel.json `trusted` was derived for another default: rerun with CCID_BLESS_CHANNEL_TRUST=1"
        );
    }
    let cmnp = std::env::var_os("CCID_CMNP_REPO").map(std::path::PathBuf::from);
    let trusted = match derived_trust(repo, &channel, &sources, cmnp.as_deref()) {
        Ok(trusted) => trusted,
        Err(Undecidable(why)) => {
            assert!(
                std::env::var_os("CCID_BLESS_CHANNEL_TRUST").is_none(),
                "cannot bless the trusted list: {why}"
            );
            eprintln!("trusted list not recomputed: {why}");
            return;
        }
    };
    if std::env::var_os("CCID_BLESS_CHANNEL_TRUST").is_some() {
        let current = channel["default"]["revision"].as_str().unwrap();
        let written = with_trusted(&text, &trusted_text(&trusted, current));
        serde_json::from_str::<Value>(&written).expect("the written channel file is JSON");
        std::fs::write(&path, written).unwrap();
        return;
    }
    let listed: Vec<(String, String)> = channel["trusted"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            (
                entry["revision"].as_str().unwrap_or_default().to_owned(),
                entry["sha256"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        listed, trusted,
        "channel.json `trusted` is not the list verdict_sources.toml derives: rerun with CCID_BLESS_CHANNEL_TRUST=1"
    );
}

#[test]
fn the_trusted_member_is_replaced_in_place_or_put_before_previous() {
    let bare = "{\n  \"default\": {},\n  \"previous\": [\n  ]\n}\n";
    let one = with_trusted(
        bare,
        &trusted_text(&[("a".repeat(40), "b".repeat(64))], &"1".repeat(40)),
    );
    let value: Value = serde_json::from_str(&one).unwrap();
    assert_eq!(value["trusted"][0]["revision"], "a".repeat(40));
    assert_eq!(value["trusted_for"], "1".repeat(40));
    let none = with_trusted(&one, &trusted_text(&[], &"1".repeat(40)));
    let none_value = serde_json::from_str::<Value>(&none).unwrap();
    assert_eq!(none_value["trusted"], serde_json::json!([]));
    assert!(none_value.get("trusted_for").is_none(), "{none}");
    assert_eq!(
        with_trusted(&none, &trusted_text(&[], &"1".repeat(40))),
        none
    );
    let again = with_trusted(
        &none,
        &trusted_text(&[("a".repeat(40), "b".repeat(64))], &"1".repeat(40)),
    );
    assert_eq!(again, one);
}

/// The derivation on a small history: an unchanged source keeps a release trusted; a changed source, a moved epoch or a
/// commit that is not an ancestor drops it; a stated exception for exactly that commit and file keeps it.
#[test]
fn trust_follows_the_history_of_the_verdict_sources() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run = |args: &[&str]| {
        let status = crate::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    let write = |path: &str, text: &str| {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let commit = |message: &str| {
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", message]);
        git(repo, &["rev-parse", "HEAD"]).unwrap().trim().to_owned()
    };
    run(&["init", "-q", "-b", "main"]);
    let pin = "1".repeat(40);
    write(
        "Cargo.toml",
        &format!("[dependencies]\ncmnp = {{ git = \"x\", rev = \"{pin}\" }}\n"),
    );
    write("src/key.rs", "pub const VERDICT_EPOCH: u32 = 2;\n");
    write("src/other.rs", "a\n");
    let first = commit("first");
    write("src/other.rs", "b\n");
    let second = commit("an unrelated change");
    write(
        "src/key.rs",
        "pub const VERDICT_EPOCH: u32 = 2;\n// keyed differently\n",
    );
    let third = commit("a source change");
    write("src/other.rs", "c\n");
    let fourth = commit("after");
    let sources = |unchanged: Vec<Unchanged>| VerdictSources {
        ccid: vec!["src/key.rs".to_owned()],
        cmnp: vec![],
        unchanged,
    };
    let channel = |current: &str, earlier: &[&str]| -> Value {
        let previous: Vec<Value> = earlier
            .iter()
            .map(|revision| serde_json::json!({"default": {"revision": revision, "sha256": "a".repeat(64)}}))
            .collect();
        serde_json::json!({"default": {"revision": current, "sha256": "b".repeat(64)}, "previous": previous})
    };
    let revisions = |list: Vec<(String, String)>| {
        list.into_iter()
            .map(|(revision, _)| revision)
            .collect::<Vec<_>>()
    };
    let derive = |current: &str, earlier: &[&str], unchanged: Vec<Unchanged>| {
        revisions(
            derived_trust(repo, &channel(current, earlier), &sources(unchanged), None)
                .unwrap_or_else(|_| panic!("decidable")),
        )
    };
    // Only an unrelated file changed: trusted.
    assert_eq!(
        derive(&second, &[&first], vec![]),
        std::slice::from_ref(&first)
    );
    // The source changed between them: not trusted, also for the release just before the change.
    assert_eq!(
        derive(&fourth, &[&second, &first], vec![]),
        Vec::<String>::new()
    );
    assert_eq!(
        derive(&fourth, &[&third], vec![]),
        std::slice::from_ref(&third)
    );
    // A stated exception for exactly that commit and file keeps the earlier releases trusted.
    let stated = || {
        vec![Unchanged {
            commit: third.clone(),
            file: "src/key.rs".to_owned(),
            why: "a comment".to_owned(),
        }]
    };
    assert_eq!(
        derive(&fourth, &[&second, &first], stated()),
        [second.clone(), first.clone()]
    );
    // A later release is not an ancestor of an earlier one: never trusted backwards.
    assert_eq!(derive(&first, &[&second], vec![]), Vec::<String>::new());
    // A listed directory counts with every file under it, a file added later included.
    write("src/keys/new.rs", "a\n");
    let added = commit("a new submodule");
    let in_directory = VerdictSources {
        ccid: vec!["src/keys/".to_owned()],
        cmnp: vec![],
        unchanged: vec![],
    };
    let derived = derived_trust(repo, &channel(&added, &[&fourth]), &in_directory, None)
        .unwrap_or_else(|_| panic!("decidable"));
    assert!(derived.is_empty(), "{derived:?}");
    let derived = derived_trust(repo, &channel(&added, &[&fourth]), &sources(vec![]), None)
        .unwrap_or_else(|_| panic!("decidable"));
    assert_eq!(revisions(derived), std::slice::from_ref(&fourth));
    // A moved epoch drops every earlier release, whatever is stated.
    write("src/key.rs", "pub const VERDICT_EPOCH: u32 = 3;\n");
    let fifth = commit("epoch");
    let stated_epoch = vec![Unchanged {
        commit: fifth.clone(),
        file: "src/key.rs".to_owned(),
        why: "x".to_owned(),
    }];
    assert_eq!(
        derive(&fifth, &[&fourth], stated_epoch),
        Vec::<String>::new()
    );
    // A moved cmnp pin with no cmnp clone cannot be decided.
    write(
        "Cargo.toml",
        &format!(
            "[dependencies]\ncmnp = {{ git = \"x\", rev = \"{}\" }}\n",
            "2".repeat(40)
        ),
    );
    let sixth = commit("pin");
    let fifth_trusted = derived_trust(repo, &channel(&sixth, &[&fifth]), &sources(vec![]), None);
    assert!(matches!(fifth_trusted, Err(Undecidable(why)) if why.contains("CCID_CMNP_REPO")));
    // A revision this checkout lacks cannot be decided either.
    assert!(derived_trust(
        repo,
        &channel(&sixth, &[&"9".repeat(40)]),
        &sources(vec![]),
        None
    )
    .is_err());
}
