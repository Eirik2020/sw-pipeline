//! Headless HTTP backend for the pipeline editor. It knows nothing about any particular frontend:
//! the contract is the JSON API below plus the pipeline file format.
//!
//!   GET  /api/pipelines           pipeline files in the pipeline folder, and the default one
//!   GET  /api/pipeline?file=NAME  a pipeline file as JSON, plus validation errors
//!   PUT  /api/pipeline?file=NAME  save, creating the file if needed (always written, errors returned)
//!   POST /api/validate            validate a pipeline without saving
//!   GET  /api/chart?file=NAME     Mermaid flowchart of a saved pipeline
//!   GET  /api/skills              skill names available to agent blocks
//!   POST /api/runs                start a run: {"issue": 7, "repo": "/path", "file": "NAME"}
//!
//! NAME is a plain file name inside the pipeline folder (the folder of --pipeline). Without it,
//! the --pipeline file is used.
//!   GET  /api/runs/{id}/events    server-sent events: one per log line, then "exit"

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::stream::{self, Stream};
use pipeline::{chart, validate, Pipeline};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

struct Run {
    lines: Mutex<Vec<String>>,
    exit: Mutex<Option<i32>>,
}

struct App {
    pipeline: PathBuf,
    skills: PathBuf,
    runs: Mutex<HashMap<u64, Arc<Run>>>,
    next: Mutex<u64>,
}

type Shared = Arc<App>;
type ApiError = (StatusCode, String);

#[derive(Serialize)]
struct Loaded {
    pipeline: Pipeline,
    errors: Vec<String>,
}

#[derive(Serialize)]
struct Checked {
    errors: Vec<String>,
}

#[derive(Deserialize)]
struct RunRequest {
    issue: u64,
    repo: String,
    file: Option<String>,
}

#[derive(Deserialize)]
struct FileQuery {
    file: Option<String>,
}

#[derive(Serialize)]
struct Listing {
    files: Vec<String>,
    default: String,
}

#[derive(Serialize)]
struct Started {
    id: u64,
}

fn bad(e: impl ToString) -> ApiError {
    (StatusCode::BAD_REQUEST, e.to_string())
}

fn default_name(app: &App) -> String {
    app.pipeline
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn folder(app: &App) -> PathBuf {
    match app.pipeline.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Resolves a file name from a request to a path inside the pipeline folder. Only plain
/// `name.toml` names are accepted, so a request cannot reach outside that folder.
fn resolve(app: &App, file: &Option<String>) -> Result<PathBuf, ApiError> {
    let Some(name) = file else {
        return Ok(app.pipeline.clone());
    };
    let plain = !name.starts_with('.')
        && name.ends_with(".toml")
        && name.len() > ".toml".len()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        return Err(bad(format!(
            "\"{name}\" is not a valid pipeline file name: use letters, digits, - and _, ending in .toml"
        )));
    }
    Ok(folder(app).join(name))
}

fn load(path: &Path) -> Result<Pipeline, ApiError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("cannot read {}: {e}", path.display())))?;
    Pipeline::from_toml(&text).map_err(bad)
}

async fn list_pipelines(State(app): State<Shared>) -> Json<Listing> {
    let mut files: Vec<String> = std::fs::read_dir(folder(&app))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".toml") && !n.starts_with('.'))
        .collect();
    files.sort();
    Json(Listing { files, default: default_name(&app) })
}

async fn get_pipeline(
    State(app): State<Shared>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Loaded>, ApiError> {
    let pipeline = load(&resolve(&app, &q.file)?)?;
    let errors = validate(&pipeline);
    Ok(Json(Loaded { pipeline, errors }))
}

async fn put_pipeline(
    State(app): State<Shared>,
    Query(q): Query<FileQuery>,
    Json(p): Json<Pipeline>,
) -> Result<Json<Checked>, ApiError> {
    std::fs::write(resolve(&app, &q.file)?, p.to_toml()).map_err(bad)?;
    Ok(Json(Checked { errors: validate(&p) }))
}

async fn post_validate(Json(p): Json<Pipeline>) -> Json<Checked> {
    Json(Checked { errors: validate(&p) })
}

async fn get_chart(
    State(app): State<Shared>,
    Query(q): Query<FileQuery>,
) -> Result<String, ApiError> {
    Ok(chart::mermaid(&load(&resolve(&app, &q.file)?)?))
}

async fn get_skills(State(app): State<Shared>) -> Json<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(&app.skills)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("SKILL.md").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Json(names)
}

fn cli_binary() -> PathBuf {
    let exe = std::env::current_exe().expect("own path");
    exe.with_file_name(format!("issue2pr{}", std::env::consts::EXE_SUFFIX))
}

async fn start_run(
    State(app): State<Shared>,
    Json(req): Json<RunRequest>,
) -> Result<Json<Started>, ApiError> {
    let file = resolve(&app, &req.file)?;
    let errors = validate(&load(&file)?);
    if !errors.is_empty() {
        return Err(bad(format!("pipeline is not valid: {}", errors.join("; "))));
    }
    let mut child = Command::new(cli_binary())
        .arg("--pipeline")
        .arg(&file)
        .args(["run", &req.issue.to_string(), &req.repo])
        .env("ISSUE2PR_SKILLS", &app.skills)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| bad(format!("cannot start issue2pr: {e}")))?;

    let run = Arc::new(Run {
        lines: Mutex::new(Vec::new()),
        exit: Mutex::new(None),
    });
    let id = {
        let mut next = app.next.lock().unwrap();
        *next += 1;
        *next
    };
    app.runs.lock().unwrap().insert(id, run.clone());

    let pipe = |reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>, run: Arc<Run>| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                run.lines.lock().unwrap().push(line);
            }
        })
    };
    let out = pipe(Box::new(child.stdout.take().unwrap()), run.clone());
    let err = pipe(Box::new(child.stderr.take().unwrap()), run.clone());
    tokio::spawn(async move {
        let status = child.wait().await;
        let _ = (out.await, err.await);
        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        *run.exit.lock().unwrap() = Some(code);
    });
    Ok(Json(Started { id }))
}

async fn run_events(
    State(app): State<Shared>,
    UrlPath(id): UrlPath<u64>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let run = app
        .runs
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or((StatusCode::NOT_FOUND, format!("no run {id}")))?;
    let events = stream::unfold((run, 0usize, false), |(run, idx, ended)| async move {
        if ended {
            return None;
        }
        loop {
            let line = run.lines.lock().unwrap().get(idx).cloned();
            if let Some(line) = line {
                return Some((Ok(Event::default().event("log").data(line)), (run, idx + 1, false)));
            }
            let exit = *run.exit.lock().unwrap();
            if let Some(code) = exit {
                let all = run.lines.lock().unwrap().len();
                if idx >= all {
                    let ev = Event::default().event("exit").data(code.to_string());
                    return Some((Ok(ev), (run, idx, true)));
                }
                continue;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    });
    Ok(Sse::new(events))
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pipeline = arg(&args, "--pipeline")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("pipelines/issue2pr.toml"));
    let skills = arg(&args, "--skills")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("skills"));
    let port: u16 = arg(&args, "--port").and_then(|p| p.parse().ok()).unwrap_or(8787);
    let web = arg(&args, "--web").map(PathBuf::from);

    let app = Arc::new(App {
        pipeline: pipeline.clone(),
        skills,
        runs: Mutex::new(HashMap::new()),
        next: Mutex::new(0),
    });
    let mut router = Router::new()
        .route("/api/pipelines", get(list_pipelines))
        .route("/api/pipeline", get(get_pipeline).put(put_pipeline))
        .route("/api/validate", post(post_validate))
        .route("/api/chart", get(get_chart))
        .route("/api/skills", get(get_skills))
        .route("/api/runs", post(start_run))
        .route("/api/runs/:id/events", get(run_events))
        .layer(CorsLayer::permissive())
        .with_state(app);
    if let Some(web) = &web {
        router = router.fallback_service(ServeDir::new(web));
    }
    let addr = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("cannot bind {addr}: {e}"));
    eprintln!(
        "sw-server: http://{addr}  pipeline {}{}",
        pipeline.display(),
        web.map(|w| format!("  web {}", w.display())).unwrap_or_default()
    );
    axum::serve(listener, router).await.expect("server runs");
}
