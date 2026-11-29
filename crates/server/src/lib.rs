//! Headless HTTP backend for the pipeline editor. It knows nothing about any particular frontend:
//! the contract is the JSON API below plus the pipeline file format.
//!
//!   GET  /api/fs?dir=PATH         folders and pipeline files in a folder, plus the startup file
//!   GET  /api/pipeline?file=PATH  a pipeline file as JSON, plus validation errors
//!   PUT  /api/pipeline?file=PATH  save, creating the file if needed (always written, errors returned)
//!   GET  /api/info                the startup file, and whether system file dialogs are available
//!   POST /api/dialog              show a system Open or Save dialog: {"mode": "open"|"save", "dir", "name"}
//!   POST /api/validate?file=PATH  validate a pipeline without saving (PATH locates function code)
//!   GET  /api/subsystem?file=PATH&source=REL  a subsystem's inner pipeline: path, ports, problems
//!   POST /api/subsystem           {"action": "create", "file", "source"}: write a starting inner
//!                                 pipeline if the file is missing
//!   GET  /api/function?file=PATH&source=REL   a function block's code file: path, ports, problems
//!   POST /api/function            {"action": "create"|"edit", "file", "source", "id"}: write the
//!                                 starting template if the file is missing, or open it in VS Code
//!   GET  /api/chart?file=PATH     Mermaid flowchart of a saved pipeline
//!   GET  /api/skills              skill names available to agent blocks
//!   GET  /api/library             saved blocks: [{"name", "pipeline"}], each a fragment of blocks and lines
//!   PUT  /api/library/NAME?file=PATH   save a fragment under NAME (letters, digits, - and _), with
//!                                 the code of its function blocks, as a self-contained package
//!   POST /api/library/NAME/insert {"file", "taken"}: a copy for that pipeline, with fresh ids and
//!                                 its own code files written next to it
//!   DELETE /api/library/NAME      remove it
//!   POST /api/runs                start a run: {"inputs": {"issue": "7"}, "repo": "/path", "file": "PATH"},
//!                                 with a value for each input (start block) of the pipeline
//!
//! PATH is a `.toml` file anywhere on this machine: absolute, or relative to the folder of the
//! startup file. Without it, the startup file is used. The server only answers requests addressed
//! to localhost and sends no CORS headers, so other web pages cannot use it.

use axum::extract::{Path as UrlPath, Query, State};
use axum::extract::Request;
use axum::http::header::HOST;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::response::sse::{Event, Sse};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::stream::{self, Stream};
use pipeline::{chart, function, package, signature, subsystem, validate, Kind, Pipeline, Port};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tower_http::services::ServeDir;

struct Run {
    lines: Mutex<Vec<String>>,
    exit: Mutex<Option<i32>>,
}

/// What a system file dialog is asked for.
pub enum Pick {
    Open { dir: Option<PathBuf> },
    Save { dir: Option<PathBuf>, name: Option<String> },
}

/// Shows a system file dialog and resolves to the chosen path, or `None` if it was cancelled.
/// A desktop shell supplies this. The headless server has none, and frontends then draw their own.
pub type Picker = Arc<dyn Fn(Pick) -> Pin<Box<dyn Future<Output = Option<PathBuf>> + Send>> + Send + Sync>;

/// How to start the backend.
pub struct Options {
    /// The pipeline file opened at startup.
    pub pipeline: PathBuf,
    /// Folder of skills that agent blocks can load.
    pub skills: PathBuf,
    /// Folder of saved blocks that can be inserted into any pipeline.
    pub library: PathBuf,
    /// Folder of a built frontend to serve next to the API, if any.
    pub web: Option<PathBuf>,
    /// Port on 127.0.0.1. Zero picks a free one.
    pub port: u16,
    pub picker: Option<Picker>,
}

impl Options {
    /// The factory's default pipeline and library (see `pipeline::factory`), or the
    /// repository's own without a factory, plus the skills and built frontend (if built).
    pub fn defaults() -> Options {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let built = root.join("web/dist");
        let factory = pipeline::factory::Factory::locate(&root);
        if let Some(Err(e)) = factory.as_ref().map(|f| f.apply_settings(None)) {
            eprintln!("sw-server: {e}");
        }
        let pipeline = factory
            .as_ref()
            .map(|f| f.pipelines().join("issue2pr.toml"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| root.join("pipelines/issue2pr.toml"));
        Options {
            pipeline,
            skills: root.join("skills"),
            library: factory.map_or_else(|| root.join("library"), |f| f.library()),
            web: built.join("index.html").is_file().then_some(built),
            port: 8787,
            picker: None,
        }
    }
}

struct App {
    pipeline: PathBuf,
    skills: PathBuf,
    library: PathBuf,
    picker: Option<Picker>,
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
    /// A value for each input of the pipeline, by start block id.
    #[serde(default)]
    inputs: std::collections::BTreeMap<String, String>,
    repo: String,
    file: Option<String>,
}

#[derive(Deserialize)]
struct FileQuery {
    file: Option<String>,
}

#[derive(Serialize)]
struct Listing {
    dir: String,
    parent: Option<String>,
    dirs: Vec<String>,
    files: Vec<String>,
    startup: String,
}

#[derive(Serialize)]
struct Info {
    startup: String,
    native_dialogs: bool,
}

#[derive(Deserialize)]
struct DialogRequest {
    mode: String,
    dir: Option<String>,
    name: Option<String>,
}

#[derive(Serialize)]
struct Picked {
    path: Option<String>,
}

#[derive(Deserialize)]
struct DirQuery {
    dir: Option<String>,
}

#[derive(Serialize)]
struct Started {
    id: u64,
}

fn bad(e: impl ToString) -> ApiError {
    (StatusCode::BAD_REQUEST, e.to_string())
}

fn folder(app: &App) -> PathBuf {
    match app.pipeline.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Resolves the file of a request: an absolute path, or one relative to the startup file's folder.
/// Only `.toml` files are accepted, so the API cannot be used to overwrite other kinds of file.
fn resolve(app: &App, file: &Option<String>) -> Result<PathBuf, ApiError> {
    let Some(name) = file else {
        return Ok(app.pipeline.clone());
    };
    let path = Path::new(name);
    let is_toml = path.extension().is_some_and(|e| e == "toml") && path.file_stem().is_some();
    if !is_toml {
        return Err(bad(format!("\"{name}\" is not a pipeline file: the name must end in .toml")));
    }
    Ok(if path.is_absolute() { path.to_path_buf() } else { folder(app).join(path) })
}

fn base_of(pipeline: &Path) -> PathBuf {
    match pipeline.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Every problem with a pipeline. `file` is where it is saved, which locates function code.
fn check(p: &Pipeline, file: Option<&Path>) -> Vec<String> {
    let mut errors = validate(p);
    errors.extend(subsystem::check_files(p, file.map(base_of).as_deref()));
    errors
}

fn load(path: &Path) -> Result<Pipeline, ApiError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("cannot read {}: {e}", path.display())))?;
    Pipeline::from_toml(&text).map_err(bad)
}

async fn list_dir(
    State(app): State<Shared>,
    Query(q): Query<DirQuery>,
) -> Result<Json<Listing>, ApiError> {
    let dir = q.dir.map(PathBuf::from).unwrap_or_else(|| folder(&app));
    let dir = dir
        .canonicalize()
        .map_err(|e| (StatusCode::NOT_FOUND, format!("cannot open {}: {e}", dir.display())))?;
    let entries = std::fs::read_dir(&dir)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("cannot open {}: {e}", dir.display())))?;
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            dirs.push(name);
        } else if path.is_file() && name.ends_with(".toml") {
            files.push(name);
        }
    }
    dirs.sort();
    files.sort();
    Ok(Json(Listing {
        parent: dir.parent().map(|p| p.display().to_string()),
        dir: dir.display().to_string(),
        dirs,
        files,
        startup: app.pipeline.display().to_string(),
    }))
}

async fn get_info(State(app): State<Shared>) -> Json<Info> {
    Json(Info {
        startup: app.pipeline.display().to_string(),
        native_dialogs: app.picker.is_some(),
    })
}

async fn post_dialog(
    State(app): State<Shared>,
    Json(req): Json<DialogRequest>,
) -> Result<Json<Picked>, ApiError> {
    let picker = app
        .picker
        .as_ref()
        .ok_or((StatusCode::NOT_FOUND, "this backend has no system file dialogs".to_string()))?;
    let dir = req.dir.map(PathBuf::from);
    let pick = match req.mode.as_str() {
        "open" => Pick::Open { dir },
        "save" => Pick::Save { dir, name: req.name },
        other => return Err(bad(format!("unknown dialog mode \"{other}\""))),
    };
    let path = picker(pick).await.map(|p| {
        // A save dialog lets the user type any name. Pipelines are always .toml files.
        if p.extension().is_some_and(|e| e == "toml") { p } else { p.with_extension("toml") }
    });
    Ok(Json(Picked { path: path.map(|p| p.display().to_string()) }))
}

/// Refuses requests that were not addressed to this machine by a local name, which stops another
/// site from reaching the API through a DNS name that points at 127.0.0.1.
async fn local_only(req: Request, next: Next) -> Result<Response, ApiError> {
    let host = req.headers().get(HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) { name } else { host }
    });
    if matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
        Ok(next.run(req).await)
    } else {
        Err((StatusCode::FORBIDDEN, format!("host \"{host}\" is not local")))
    }
}

async fn get_pipeline(
    State(app): State<Shared>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Loaded>, ApiError> {
    let file = resolve(&app, &q.file)?;
    let pipeline = load(&file)?;
    let errors = check(&pipeline, Some(&file));
    Ok(Json(Loaded { pipeline, errors }))
}

async fn put_pipeline(
    State(app): State<Shared>,
    Query(q): Query<FileQuery>,
    Json(p): Json<Pipeline>,
) -> Result<Json<Checked>, ApiError> {
    let file = resolve(&app, &q.file)?;
    std::fs::write(&file, p.to_toml()).map_err(bad)?;
    Ok(Json(Checked { errors: check(&p, Some(&file)) }))
}

async fn post_validate(
    State(app): State<Shared>,
    Query(q): Query<FileQuery>,
    Json(p): Json<Pipeline>,
) -> Result<Json<Checked>, ApiError> {
    let file = match &q.file {
        Some(_) => Some(resolve(&app, &q.file)?),
        None => None,
    };
    Ok(Json(Checked { errors: check(&p, file.as_deref()) }))
}

#[derive(Deserialize)]
struct FunctionQuery {
    file: Option<String>,
    source: String,
}

#[derive(Deserialize)]
struct FunctionRequest {
    action: String,
    file: Option<String>,
    source: String,
    id: Option<String>,
}

#[derive(Serialize)]
struct FunctionInfo {
    path: String,
    exists: bool,
    /// The ports the code asks for. Empty when the file is missing or cannot be read as a function.
    ports: Vec<Port>,
    problem: Option<String>,
}

/// The code file of a function block: a relative `.rs` or `.py` path below the pipeline file's folder.
fn function_file(app: &App, file: &Option<String>, source: &str) -> Result<PathBuf, ApiError> {
    let rel = Path::new(source);
    let inside = rel.components().all(|c| matches!(c, std::path::Component::Normal(_)));
    if !inside || function::Lang::of(rel).is_none() {
        return Err(bad(format!(
            "\"{source}\" is not a valid code file: use a relative path ending in .rs (Rust) or .py (Python)"
        )));
    }
    let pipeline = resolve(app, file)?;
    Ok(base_of(&pipeline).join(rel))
}

fn describe(path: &Path) -> FunctionInfo {
    let read = std::fs::read_to_string(path);
    let sig = match &read {
        Ok(src) => function::signature_of(path, src),
        Err(_) => Err("the code file does not exist yet".to_string()),
    };
    FunctionInfo {
        path: path.display().to_string(),
        exists: read.is_ok(),
        ports: sig.as_ref().map(function::ports).unwrap_or_default(),
        problem: sig.err(),
    }
}

#[derive(Serialize)]
struct SubsystemInfo {
    path: String,
    exists: bool,
    /// The ports the inner pipeline asks for. Empty when it is missing or cannot be read.
    ports: Vec<Port>,
    problem: Option<String>,
}

/// The inner pipeline of a subsystem block: a `.toml` path relative to the outer pipeline's folder.
fn subsystem_file(app: &App, file: &Option<String>, source: &str) -> Result<PathBuf, ApiError> {
    if Path::new(source).extension().is_none_or(|e| e != "toml") {
        return Err(bad(format!("\"{source}\" is not a pipeline file: the name must end in .toml")));
    }
    Ok(base_of(&resolve(app, file)?).join(source))
}

fn describe_subsystem(path: &Path) -> SubsystemInfo {
    let inner = subsystem::load(path);
    SubsystemInfo {
        path: path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).display().to_string(),
        exists: path.is_file(),
        ports: inner.as_ref().map(subsystem::ports).unwrap_or_default(),
        problem: inner.err(),
    }
}

async fn get_subsystem(
    State(app): State<Shared>,
    Query(q): Query<FunctionQuery>,
) -> Result<Json<SubsystemInfo>, ApiError> {
    Ok(Json(describe_subsystem(&subsystem_file(&app, &q.file, &q.source)?)))
}

/// Creates the inner pipeline from the starting template if it does not exist yet.
async fn post_subsystem(
    State(app): State<Shared>,
    Json(req): Json<FunctionRequest>,
) -> Result<Json<SubsystemInfo>, ApiError> {
    if req.action != "create" {
        return Err(bad(format!("unknown action \"{}\"", req.action)));
    }
    let path = subsystem_file(&app, &req.file, &req.source)?;
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(bad)?;
        }
        std::fs::write(&path, subsystem::template().to_toml()).map_err(bad)?;
    }
    Ok(Json(describe_subsystem(&path)))
}

async fn get_function(
    State(app): State<Shared>,
    Query(q): Query<FunctionQuery>,
) -> Result<Json<FunctionInfo>, ApiError> {
    Ok(Json(describe(&function_file(&app, &q.file, &q.source)?)))
}

async fn post_function(
    State(app): State<Shared>,
    Json(req): Json<FunctionRequest>,
) -> Result<Json<FunctionInfo>, ApiError> {
    let path = function_file(&app, &req.file, &req.source)?;
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(bad)?;
        }
        let id = req.id.as_deref().unwrap_or("function");
        std::fs::write(&path, function::template_for(&path, id)).map_err(bad)?;
    }
    match req.action.as_str() {
        "create" => {}
        "edit" => {
            let editor = std::env::var("SW_PIPELINE_EDITOR").unwrap_or_else(|_| "code".into());
            let started = std::process::Command::new(&editor)
                .arg(&path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if let Err(e) = started {
                return Err(bad(format!(
                    "cannot start \"{editor}\": {e}. The file is {}",
                    path.display()
                )));
            }
        }
        other => return Err(bad(format!("unknown action \"{other}\""))),
    }
    Ok(Json(describe(&path)))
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

#[derive(Serialize)]
struct Saved {
    name: String,
    pipeline: Pipeline,
}

#[derive(Deserialize)]
struct InsertRequest {
    /// The pipeline file the copy goes into. Function code is written next to it.
    file: Option<String>,
    /// Block ids already used in that pipeline.
    #[serde(default)]
    taken: Vec<String>,
}

const ENTRY: &str = "block.toml";

/// The folder of a library entry. Names are plain, so an entry cannot land outside the library.
fn library_dir(app: &App, name: &str) -> Result<PathBuf, ApiError> {
    let plain = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if !plain {
        return Err(bad(format!("\"{name}\" is not a valid name: use letters, digits, - and _")));
    }
    Ok(app.library.join(name))
}

fn read_entry(dir: &Path) -> Result<Pipeline, ApiError> {
    load(&dir.join(ENTRY))
}

async fn get_library(State(app): State<Shared>) -> Json<Vec<Saved>> {
    let mut saved: Vec<Saved> = std::fs::read_dir(&app.library)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let pipeline = read_entry(&e.path()).ok()?;
            Some(Saved { name, pipeline })
        })
        .collect();
    saved.sort_by(|a, b| a.name.cmp(&b.name));
    Json(saved)
}

/// Saves blocks as a self-contained package: `NAME/block.toml` plus the code of every function
/// block under `NAME/functions/`. The entry does not refer to any pipeline afterwards.
async fn put_library(
    State(app): State<Shared>,
    UrlPath(name): UrlPath<String>,
    Query(q): Query<FileQuery>,
    Json(mut p): Json<Pipeline>,
) -> Result<StatusCode, ApiError> {
    let dir = library_dir(&app, &name)?;
    if p.blocks.is_empty() {
        return Err(bad("nothing to save: the selection has no blocks"));
    }
    let refers = p.blocks.iter().any(|b| matches!(b.kind, Kind::Function | Kind::Subsystem));
    let from = match &q.file {
        Some(_) => base_of(&resolve(&app, &q.file)?),
        None if refers => {
            return Err(bad("save the pipeline first, so the files its blocks refer to can be found"))
        }
        None => PathBuf::from("."),
    };

    std::fs::create_dir_all(&app.library).map_err(bad)?;
    let staging = app.library.join(format!(".{name}.saving"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(bad)?;
    let packed = package::copy_files(&mut p, &from, &staging)
        .and_then(|_| std::fs::write(staging.join(ENTRY), p.to_toml()).map_err(|e| e.to_string()));
    if let Err(e) = packed {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(bad(e));
    }
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(bad)?;
    }
    std::fs::rename(&staging, &dir).map_err(bad)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Makes a copy of a library entry for a pipeline: fresh block ids, and for each function block
/// a new code file of its own next to that pipeline. Returns the blocks and lines to add.
async fn insert_library(
    State(app): State<Shared>,
    UrlPath(name): UrlPath<String>,
    Json(req): Json<InsertRequest>,
) -> Result<Json<Pipeline>, ApiError> {
    let dir = library_dir(&app, &name)?;
    let entry = read_entry(&dir)?;
    let mut taken: std::collections::HashSet<String> = req.taken.into_iter().collect();
    let mut ids: HashMap<String, String> = HashMap::new();
    for b in &entry.blocks {
        let mut id = b.id.clone();
        let mut i = 2;
        while taken.contains(&id) {
            id = format!("{}-{i}", b.id);
            i += 1;
        }
        taken.insert(id.clone());
        ids.insert(b.id.clone(), id);
    }

    let mut out = entry.clone();
    let refers = out.blocks.iter().any(|b| matches!(b.kind, Kind::Function | Kind::Subsystem));
    if refers {
        let Some(_) = &req.file else {
            return Err(bad("save the pipeline first: the block's files need a folder to go in"));
        };
        for b in out.blocks.iter_mut() {
            b.id = ids[&b.id].clone();
        }
        let base = base_of(&resolve(&app, &req.file)?);
        package::copy_files(&mut out, &dir, &base).map_err(bad)?;
    } else {
        for b in out.blocks.iter_mut() {
            b.id = ids[&b.id].clone();
        }
    }
    let rename = |end: &str| -> String {
        match end.split_once('.') {
            Some((b, port)) => format!("{}.{port}", ids.get(b).map_or(b, String::as_str)),
            None => end.to_string(),
        }
    };
    for l in out.lines.iter_mut() {
        l.from = rename(&l.from);
        l.to = rename(&l.to);
    }
    Ok(Json(out))
}

async fn delete_library(
    State(app): State<Shared>,
    UrlPath(name): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    std::fs::remove_dir_all(library_dir(&app, &name)?)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("cannot remove \"{name}\": {e}")))?;
    Ok(StatusCode::NO_CONTENT)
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
    let p = load(&file)?;
    let errors = check(&p, Some(&file));
    if !errors.is_empty() {
        return Err(bad(format!("pipeline is not valid: {}", errors.join("; "))));
    }
    let named: Vec<(String, String)> = req.inputs.clone().into_iter().collect();
    signature::bind(&p, &[], &named).map_err(bad)?;
    let mut child = Command::new(cli_binary())
        .arg("--pipeline")
        .arg(&file)
        .args(["run", "--repo", &req.repo])
        .args(named.iter().map(|(k, v)| format!("--{k}={v}")))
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

/// Starts the backend and returns its address plus the task that serves it.
pub async fn start(opts: Options) -> std::io::Result<(SocketAddr, JoinHandle<()>)> {
    let pipeline = opts.pipeline.canonicalize()?;
    let app = Arc::new(App {
        pipeline,
        skills: opts.skills,
        library: opts.library,
        picker: opts.picker,
        runs: Mutex::new(HashMap::new()),
        next: Mutex::new(0),
    });
    let mut router = Router::new()
        .route("/api/info", get(get_info))
        .route("/api/dialog", post(post_dialog))
        .route("/api/fs", get(list_dir))
        .route("/api/pipeline", get(get_pipeline).put(put_pipeline))
        .route("/api/validate", post(post_validate))
        .route("/api/function", get(get_function).post(post_function))
        .route("/api/subsystem", get(get_subsystem).post(post_subsystem))
        .route("/api/chart", get(get_chart))
        .route("/api/skills", get(get_skills))
        .route("/api/library", get(get_library))
        .route("/api/library/:name", put(put_library).delete(delete_library))
        .route("/api/library/:name/insert", post(insert_library))
        .route("/api/runs", post(start_run))
        .route("/api/runs/:id/events", get(run_events))
        .layer(middleware::from_fn(local_only))
        .with_state(app);
    if let Some(web) = &opts.web {
        router = router.fallback_service(ServeDir::new(web));
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", opts.port)).await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("server runs");
    });
    Ok((addr, task))
}
