//! A small in-process Forgejo for the release tests: the release API ccid speaks (branches, releases,
//! assets, tags, commit statuses, workflow dispatches) over plain HTTP on the loopback address, with the
//! two behaviours that matter: a DRAFT's assets can be downloaded with the read credential only, and an
//! upload can be made to fail after storing a part of the file.

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

pub const JOB_TOKEN: &str = "job-token-1234";
pub const READ_TOKEN: &str = "read-token-1234";
pub const OWNER_REPO: &str = "o/r";

#[derive(Clone, Debug)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub id: u64,
    pub tag: String,
    pub target: String,
    pub draft: bool,
    /// Served as the forge's `prerelease` flag (`false` unless a test says otherwise).
    pub prerelease: bool,
    pub name: String,
    pub body: String,
    pub assets: Vec<Asset>,
}

/// One workflow run row of the fake forge's `actions/runs` list.
#[derive(Clone, Debug)]
pub struct Run {
    pub id: u64,
    pub workflow_id: String,
    pub head_sha: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub created_at: String,
    /// `(job name, status, conclusion)` of the run's jobs.
    pub jobs: Vec<(String, String, Option<String>)>,
    /// Serve the Gitea-shaped run and job objects (`head_sha`, `created_at`, `conclusion`, jobs under
    /// a `jobs` key) instead of the Forgejo shape this fake serves by default.
    pub gitea_shape: bool,
}

#[derive(Default, Debug)]
pub struct State {
    pub head: String,
    pub releases: Vec<Release>,
    pub tags: BTreeMap<String, String>,
    pub statuses: Vec<(String, String)>,
    pub runs: Vec<Run>,
    pub dispatched: Vec<String>,
    pub requests: Vec<String>,
    next: u64,
    /// The next upload stores this many bytes and then answers 500 (a connection that broke part-way).
    pub truncate_next_upload: Option<usize>,
    /// The next this-many GETs are closed without a reply (curl 52: a line that stalls).
    pub drop_gets: usize,
    /// The next this-many POSTs are closed without a reply (the request may or may not have been applied).
    pub drop_posts: usize,
}

pub struct Forge {
    pub url: String,
    pub state: Arc<Mutex<State>>,
}

impl Forge {
    pub fn start(head: &str) -> Forge {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(Mutex::new(State {
            head: head.to_owned(),
            next: 100,
            ..State::default()
        }));
        let shared = state.clone();
        let base = url.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                let base = base.clone();
                thread::spawn(move || {
                    let _ = serve(stream, &state, &base);
                });
            }
        });
        Forge { url, state }
    }

    pub fn release(&self, tag: &str) -> Option<Release> {
        self.state
            .lock()
            .unwrap()
            .releases
            .iter()
            .find(|r| r.tag == tag)
            .cloned()
    }

    pub fn asset(&self, tag: &str, name: &str) -> Option<Vec<u8>> {
        self.release(tag)?
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.bytes.clone())
    }

    pub fn names(&self, tag: &str) -> Vec<String> {
        self.release(tag)
            .map(|r| r.assets.iter().map(|a| a.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Record one finished `ci.yml` run of `sha` whose `verify` job ended `conclusion`, in the
    /// Forgejo shape (a bare terminal `status` on the run and its job, `commit_sha`, `created`).
    pub fn finished_verify(&self, sha: &str, id: u64, conclusion: &str) {
        self.finished_run(sha, id, "ci.yml", &[("verify", conclusion)]);
    }

    /// Record one finished run of `workflow` at `sha`, its jobs ended as `jobs` says (name, terminal
    /// state), in the Forgejo shape.
    pub fn finished_run(&self, sha: &str, id: u64, workflow: &str, jobs: &[(&str, &str)]) {
        // The run's bare status is the worst of its jobs' states that is not a success.
        let status = jobs
            .iter()
            .map(|(_, state)| *state)
            .find(|state| *state != "success")
            .unwrap_or("success")
            .to_owned();
        self.state.lock().unwrap().runs.push(Run {
            id,
            workflow_id: workflow.to_owned(),
            head_sha: sha.to_owned(),
            status,
            conclusion: None,
            created_at: format!("2026-12-19T00:00:{id:02}Z"),
            jobs: jobs
                .iter()
                .map(|(name, state)| (name.to_string(), state.to_string(), None))
                .collect(),
            gitea_shape: false,
        });
    }

    /// Record one finished `ci.yml` run of `sha` whose `verify` job ended `conclusion`, in the
    /// Gitea shape (`completed` with a `conclusion`, `head_sha`, `created_at`, jobs under `jobs`).
    pub fn finished_verify_gitea(&self, sha: &str, id: u64, conclusion: &str) {
        self.state.lock().unwrap().runs.push(Run {
            id,
            workflow_id: "ci.yml".to_owned(),
            head_sha: sha.to_owned(),
            status: "completed".to_owned(),
            conclusion: Some(conclusion.to_owned()),
            created_at: format!("2026-12-19T00:02:{id:02}Z"),
            jobs: vec![(
                "verify".to_owned(),
                "completed".to_owned(),
                Some(conclusion.to_owned()),
            )],
            gitea_shape: true,
        });
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    token: String,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut length = 0usize;
    let mut token = String::new();
    let mut expect = false;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let header = header.trim_end().to_owned();
        if header.is_empty() {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if lower.starts_with("expect:") {
            expect = true;
        }
        if lower.starts_with("authorization:") {
            token = header.split_whitespace().last().unwrap_or("").to_owned();
        }
    }
    if expect {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(Request {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        token,
        body,
    })
}

fn reply(stream: &mut TcpStream, status: u16, body: &[u8]) -> std::io::Result<()> {
    let text = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {text}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

fn release_json(release: &Release, base: &str) -> serde_json::Value {
    serde_json::json!({
        "id": release.id, "tag_name": release.tag, "target_commitish": release.target,
        "draft": release.draft, "prerelease": release.prerelease, "name": release.name, "body": release.body,
        "assets": release.assets.iter().map(|a| serde_json::json!({
            "id": a.id, "name": a.name, "size": a.bytes.len(),
            "browser_download_url": format!("{base}/{OWNER_REPO}/releases/download/{}/{}", release.tag, a.name)
        })).collect::<Vec<_>>()
    })
}

/// One run as its shape serves it: Forgejo's (`commit_sha`, `created`, a bare terminal `status`, no
/// conclusion, no `path`) by default, or the Gitea spelling this fake keeps for the other cases.
fn run_json(run: &Run) -> serde_json::Value {
    if run.gitea_shape {
        let mut value = serde_json::json!({
            "id": run.id, "workflow_id": run.workflow_id, "head_sha": run.head_sha,
            "status": run.status, "created_at": run.created_at,
            "name": run.workflow_id, "path": format!("{}/{}/.forgejo/workflows/{}", "o", "r", run.workflow_id)
        });
        if let Some(conclusion) = &run.conclusion {
            value["conclusion"] = serde_json::Value::String(conclusion.clone());
        }
        value
    } else {
        serde_json::json!({
            "id": run.id, "workflow_id": run.workflow_id, "commit_sha": run.head_sha,
            "status": run.status, "created": run.created_at,
        })
    }
}

/// One job of a run, in the run's shape.
fn job_json(run: &Run, job: &(String, String, Option<String>)) -> serde_json::Value {
    let (name, status, conclusion) = job;
    if run.gitea_shape {
        let mut value = serde_json::json!({ "id": run.id, "name": name, "status": status });
        if let Some(conclusion) = conclusion {
            value["conclusion"] = serde_json::Value::String(conclusion.clone());
        }
        value
    } else {
        serde_json::json!({ "name": name, "status": status })
    }
}

fn query_value(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

fn serve(mut stream: TcpStream, state: &Arc<Mutex<State>>, base: &str) -> std::io::Result<()> {
    let request = read_request(&mut stream)?;
    let mut state = state.lock().unwrap();
    state
        .requests
        .push(format!("{} {}", request.method, request.path));
    if request.method == "GET" && state.drop_gets > 0 {
        state.drop_gets -= 1;
        return Ok(());
    }
    if request.method == "POST" && state.drop_posts > 0 {
        state.drop_posts -= 1;
        return Ok(());
    }
    let writer = request.token == JOB_TOKEN || request.token == READ_TOKEN;
    // Downloads of release assets: a draft's only with the read credential.
    if let Some(rest) = request
        .path
        .strip_prefix(&format!("/{OWNER_REPO}/releases/download/"))
    {
        let (tag, name) = rest.split_once('/').unwrap_or((rest, ""));
        let found = state.releases.iter().find(|r| r.tag == tag);
        return match found {
            Some(r) if r.draft && request.token != READ_TOKEN => reply(&mut stream, 404, b"{}"),
            Some(r) => match r.assets.iter().find(|a| a.name == name) {
                Some(a) => reply(&mut stream, 200, &a.bytes),
                None => reply(&mut stream, 404, b"{}"),
            },
            None => reply(&mut stream, 404, b"{}"),
        };
    }
    let Some(path) = request
        .path
        .strip_prefix(&format!("/api/v1/repos/{OWNER_REPO}/"))
    else {
        return reply(&mut stream, 404, b"{}");
    };
    if !writer {
        return reply(&mut stream, 404, b"{}");
    }
    let json = |value: serde_json::Value| value.to_string().into_bytes();
    let segments: Vec<&str> = path.split('/').collect();
    match (request.method.as_str(), segments.as_slice()) {
        ("GET", ["branches", _]) => {
            let body = json(serde_json::json!({ "commit": { "id": state.head } }));
            reply(&mut stream, 200, &body)
        }
        ("GET", ["releases"]) => {
            let page: u32 = query_value(&request.query, "page")
                .and_then(|p| p.parse().ok())
                .unwrap_or(1);
            let list: Vec<_> = if page == 1 {
                state
                    .releases
                    .iter()
                    .map(|r| release_json(r, base))
                    .collect()
            } else {
                Vec::new()
            };
            reply(&mut stream, 200, &json(serde_json::Value::Array(list)))
        }
        ("POST", ["releases"]) => {
            let value: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            state.next += 1;
            let release = Release {
                id: state.next,
                tag: value["tag_name"].as_str().unwrap().to_owned(),
                target: value["target_commitish"].as_str().unwrap().to_owned(),
                draft: value["draft"].as_bool().unwrap(),
                prerelease: value["prerelease"].as_bool().unwrap_or(false),
                name: value["name"].as_str().unwrap().to_owned(),
                body: value["body"].as_str().unwrap().to_owned(),
                assets: Vec::new(),
            };
            let body = json(release_json(&release, base));
            state.releases.push(release);
            reply(&mut stream, 201, &body)
        }
        ("PATCH", ["releases", id]) => {
            let id: u64 = id.parse().unwrap();
            let value: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let Some(index) = state.releases.iter().position(|r| r.id == id) else {
                return reply(&mut stream, 404, b"{}");
            };
            let release = &mut state.releases[index];
            if let Some(tag) = value["tag_name"].as_str() {
                release.tag = tag.to_owned();
            }
            if let Some(name) = value["name"].as_str() {
                release.name = name.to_owned();
            }
            if let Some(draft) = value["draft"].as_bool() {
                release.draft = draft;
            }
            let (tag, target, draft) = (release.tag.clone(), release.target.clone(), release.draft);
            let body = json(release_json(release, base));
            if !draft {
                state.tags.insert(tag, target);
            }
            reply(&mut stream, 200, &body)
        }
        ("DELETE", ["releases", id]) => {
            let id: u64 = id.parse().unwrap();
            state.releases.retain(|r| r.id != id);
            reply(&mut stream, 204, b"")
        }
        ("POST", ["releases", id, "assets"]) => {
            let id: u64 = id.parse().unwrap();
            let name = query_value(&request.query, "name").unwrap();
            let truncate = state.truncate_next_upload.take();
            state.next += 1;
            let asset_id = state.next;
            let Some(release) = state.releases.iter_mut().find(|r| r.id == id) else {
                return reply(&mut stream, 404, b"{}");
            };
            if release.assets.iter().any(|a| a.name == name) {
                return reply(&mut stream, 409, b"{}");
            }
            let (bytes, status) = match truncate {
                Some(n) => (request.body[..n.min(request.body.len())].to_vec(), 500),
                None => (request.body.clone(), 201),
            };
            release.assets.push(Asset {
                id: asset_id,
                name,
                bytes,
            });
            reply(&mut stream, status, b"{}")
        }
        ("DELETE", ["releases", id, "assets", asset]) => {
            let (id, asset): (u64, u64) = (id.parse().unwrap(), asset.parse().unwrap());
            if let Some(release) = state.releases.iter_mut().find(|r| r.id == id) {
                release.assets.retain(|a| a.id != asset);
            }
            reply(&mut stream, 204, b"")
        }
        ("GET", ["tags", tag]) => match state.tags.get(*tag) {
            Some(commit) => reply(
                &mut stream,
                200,
                &json(serde_json::json!({ "commit": { "sha": commit } })),
            ),
            None => reply(&mut stream, 404, b"{}"),
        },
        ("GET", ["commits", _, "status"]) => {
            let statuses: Vec<_> = state
                .statuses
                .iter()
                .map(|(c, s)| serde_json::json!({ "context": c, "status": s }))
                .collect();
            reply(
                &mut stream,
                200,
                &json(serde_json::json!({ "state": "pending", "statuses": statuses })),
            )
        }
        ("GET", ["actions", "runs"]) => {
            // The server-side filter works like the real forge's: runs of this commit only.
            let head = query_value(&request.query, "head_sha").unwrap_or_default();
            let runs: Vec<_> = state
                .runs
                .iter()
                .filter(|run| run.head_sha == head)
                .map(run_json)
                .collect();
            reply(
                &mut stream,
                200,
                &json(serde_json::json!({ "workflow_runs": runs, "total_count": runs.len() })),
            )
        }
        ("GET", ["actions", "runs", id, "jobs"]) => {
            let id: u64 = id.parse().unwrap_or(0);
            let Some(run) = state.runs.iter().find(|run| run.id == id) else {
                return reply(&mut stream, 404, b"{}");
            };
            // Forgejo answers a bare array of jobs; the Gitea shape wraps them under `jobs`.
            let jobs: Vec<_> = run.jobs.iter().map(|job| job_json(run, job)).collect();
            let body = if run.gitea_shape {
                json(serde_json::json!({ "jobs": jobs, "total_count": jobs.len() }))
            } else {
                json(serde_json::Value::Array(jobs))
            };
            reply(&mut stream, 200, &body)
        }
        ("POST", ["actions", "workflows", workflow, "dispatches"]) => {
            state.dispatched.push((*workflow).to_owned());
            reply(&mut stream, 204, b"")
        }
        _ => reply(&mut stream, 404, b"{}"),
    }
}
