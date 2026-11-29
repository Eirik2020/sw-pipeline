use pipeline::run::{run, Cfg};
use pipeline::workspace::{self, Workspace};
use pipeline::{chart, signature, subsystem, validate, Pipeline};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::exit;

const USAGE: &str = "usage:
  issue2pr run [VALUE...] [--INPUT VALUE...]   run the pipeline (headless) with its inputs
  issue2pr signature                           print the pipeline's inputs and outputs
  issue2pr graph                               print the pipeline as a Mermaid flowchart
  issue2pr validate                            check the pipeline file
A pipeline is called like a function: each start block is an input, given by position or as
--NAME VALUE (or --NAME=VALUE), and each pass block is an output.
options:
  --pipeline <file>   pipeline file (default: ISSUE2PR_PIPELINE or pipelines/issue2pr.toml)
  --repo <dir>        repository to work on (default: the current folder). Each run works in a
                      fresh git worktree of it, at the newest commit of origin's default branch
  --in-place          work in the --repo folder itself instead of a worktree
  --json              print the outputs as a JSON object";

fn die(msg: &str) -> ! {
    eprintln!("issue2pr: {msg}");
    exit(1)
}

fn env_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    match env::var(key) {
        Ok(v) => v
            .parse()
            .unwrap_or_else(|_| die(&format!("{key}={v} is not valid"))),
        Err(_) => default,
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn load(path: &Path) -> Pipeline {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| die(&format!("cannot read {}: {e}", path.display())));
    Pipeline::from_toml(&text).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())))
}

fn base_of(pipeline: &Path) -> PathBuf {
    let dir = pipeline.parent().filter(|d| !d.as_os_str().is_empty());
    fs::canonicalize(dir.unwrap_or(Path::new("."))).unwrap_or_else(|e| die(&format!("pipeline folder: {e}")))
}

fn cfg(inputs: HashMap<String, String>, repo: &str, pipeline: &Path) -> Cfg {
    let repo = fs::canonicalize(repo).unwrap_or_else(|e| die(&format!("repo dir: {e}")));
    let window: usize = env_or("ISSUE2PR_WINDOW", 1_000_000);
    let ratio: f64 = env_or("ISSUE2PR_RATIO", 0.4);
    let overhead: usize = env_or("ISSUE2PR_OVERHEAD", 50_000);
    let budget = ((window as f64 * ratio) as usize)
        .checked_sub(overhead)
        .unwrap_or_else(|| die("overhead is larger than the start limit"));
    let job_budget: usize = env_or("ISSUE2PR_JOB_BUDGET", 20_000);
    if job_budget >= budget {
        die("job budget must be smaller than the context budget");
    }
    let repo_name = repo
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    let stem = pipeline.file_stem().map_or("pipeline".into(), |s| s.to_string_lossy().into_owned());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let root = env::var("ISSUE2PR_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(&home).join(".issue2pr"));
    fs::create_dir_all(&root).unwrap_or_else(|e| die(&format!("out dir: {e}")));
    // A new folder for every run: two runs never share or overwrite artifacts.
    let out = (1..)
        .map(|n| root.join(if n == 1 { format!("{repo_name}-{stem}-{stamp}") } else { format!("{repo_name}-{stem}-{stamp}-{n}") }))
        .find(|dir| match fs::create_dir(dir) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(e) => die(&format!("out dir {}: {e}", dir.display())),
        })
        .expect("an unused folder name");
    let cache = out.join("../functions");
    Cfg {
        model: env_or("ISSUE2PR_MODEL", "sonnet".to_string()),
        window,
        budget,
        role_budget: env_or("ISSUE2PR_ROLE_BUDGET", 150),
        job_budget,
        compact_tries: env_or("ISSUE2PR_COMPACT_TRIES", 2),
        repo,
        out,
        skills: env::var("ISSUE2PR_SKILLS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root().join("skills")),
        base: base_of(pipeline),
        cache,
        agent_timeout: std::time::Duration::from_secs(env_or("ISSUE2PR_AGENT_TIMEOUT", 1800)),
        step_timeout: std::time::Duration::from_secs(env_or("ISSUE2PR_STEP_TIMEOUT", 300)),
        inputs,
    }
}

fn stem_of(pipeline: &Path) -> String {
    pipeline.file_stem().map_or("pipeline".into(), |s| s.to_string_lossy().into_owned())
}

struct Call {
    positional: Vec<String>,
    named: Vec<(String, String)>,
    repo: String,
    json: bool,
    in_place: bool,
}

/// Reads `run`'s arguments: values by position, `--name value` or `--name=value`, and the options.
fn parse_run(args: &[String]) -> Call {
    let mut call = Call { positional: vec![], named: vec![], repo: ".".into(), json: false, in_place: false };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let Some(flag) = a.strip_prefix("--") else {
            call.positional.push(a.clone());
            continue;
        };
        let (name, inline) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (flag, None),
        };
        if name == "json" && inline.is_none() {
            call.json = true;
            continue;
        }
        if name == "in-place" && inline.is_none() {
            call.in_place = true;
            continue;
        }
        let value = inline
            .or_else(|| it.next().cloned())
            .unwrap_or_else(|| die(&format!("--{name} needs a value\n{USAGE}")));
        match name {
            "repo" => call.repo = value,
            _ => call.named.push((name.to_string(), value)),
        }
    }
    call
}

/// One output prints as it is, so the pipeline works like a command in a shell. Several print
/// under `## name` headings, or as one JSON object with --json.
fn print_outputs(outputs: &[(String, String)], json: bool) {
    if json {
        let map: serde_json::Map<String, serde_json::Value> =
            outputs.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
        println!("{}", serde_json::Value::Object(map));
    } else if let [(_, only)] = outputs {
        println!("{only}");
    } else {
        for (name, value) in outputs {
            println!("## {name}\n{value}\n");
        }
    }
}

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut pipeline_path = env::var("ISSUE2PR_PIPELINE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| repo_root().join("pipelines/issue2pr.toml"));
    if let Some(i) = args.iter().position(|a| a == "--pipeline") {
        let Some(path) = args.get(i + 1) else { die(USAGE) };
        pipeline_path = PathBuf::from(path);
        args.drain(i..=i + 1);
    }
    let p = load(&pipeline_path);

    match args.first().map(String::as_str) {
        Some("graph") => print!("{}", chart::mermaid(&p)),
        Some("validate") => {
            let mut errs = validate(&p);
            errs.extend(subsystem::check_files(&p, Some(&base_of(&pipeline_path))));
            if errs.is_empty() {
                println!("{} is valid", pipeline_path.display());
            } else {
                for e in &errs {
                    eprintln!("  {e}");
                }
                die(&format!("{} has {} problem(s)", pipeline_path.display(), errs.len()));
            }
        }
        Some("signature") => println!("{}", signature::describe(&stem_of(&pipeline_path), &p)),
        Some("run") => {
            let call = parse_run(&args[1..]);
            let inputs = signature::bind(&p, &call.positional, &call.named).unwrap_or_else(|e| {
                die(&format!("{e}\n  {}", signature::describe(&stem_of(&pipeline_path), &p)))
            });
            let mut cfg = cfg(inputs, &call.repo, &pipeline_path);
            let ws = if call.in_place {
                Workspace::InPlace { path: cfg.repo.clone(), why: "--in-place was given".into() }
            } else {
                workspace::prepare(&cfg.repo, &cfg.out.join("worktree")).unwrap_or_else(|e| die(&e))
            };
            eprintln!("issue2pr: {}", ws.describe());
            cfg.repo = ws.path().to_path_buf();
            let mut shown: Vec<String> = cfg.inputs.iter().map(|(k, v)| format!("{k}={v:?}")).collect();
            shown.sort();
            eprintln!(
                "issue2pr: {} with {}, model {}, start budget {} tokens (job section max {}, role max {}), artifacts in {}",
                pipeline_path.display(),
                if shown.is_empty() { "no inputs".into() } else { shown.join(", ") },
                cfg.model,
                cfg.budget,
                cfg.job_budget,
                cfg.role_budget,
                cfg.out.display()
            );
            match run(&cfg, &p) {
                Ok(outputs) => {
                    if let Err(e) = ws.remove() {
                        eprintln!("issue2pr: could not remove the worktree: {e}");
                    }
                    eprintln!("issue2pr: PASS");
                    print_outputs(&outputs, call.json);
                }
                Err(msg) => {
                    if let Workspace::Worktree { path, .. } = &ws {
                        eprintln!("issue2pr: the worktree is kept for a look at {}", path.display());
                    }
                    die(&format!("FAIL at {msg}"))
                }
            }
        }
        _ => die(USAGE),
    }
}
