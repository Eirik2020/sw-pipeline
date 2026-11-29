use pipeline::run::{run, Cfg};
use pipeline::{chart, subsystem, validate, Pipeline};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::exit;

const USAGE: &str = "usage:
  issue2pr run <issue-number> [repo-dir]   run the pipeline (headless)
  issue2pr graph                           print the pipeline as a Mermaid flowchart
  issue2pr validate                        check the pipeline file
options:
  --pipeline <file>                        pipeline file (default: ISSUE2PR_PIPELINE or pipelines/issue2pr.toml)";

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

fn cfg(issue: u64, repo: &str, pipeline: &Path) -> Cfg {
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
    let out = env::var("ISSUE2PR_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(&home).join(".issue2pr"))
        .join(format!("{repo_name}-{issue}"));
    fs::create_dir_all(&out).unwrap_or_else(|e| die(&format!("out dir: {e}")));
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
        issue,
        branch: format!("issue-{issue}"),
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
        Some("run") if (2..=3).contains(&args.len()) => {
            let issue: u64 = args[1]
                .parse()
                .unwrap_or_else(|_| die("issue number must be a positive integer"));
            let cfg = cfg(issue, args.get(2).map(String::as_str).unwrap_or("."), &pipeline_path);
            eprintln!(
                "issue2pr: issue #{issue}, model {}, pipeline {}, start budget {} tokens (job section max {}, role max {}), artifacts in {}",
                cfg.model,
                pipeline_path.display(),
                cfg.budget,
                cfg.job_budget,
                cfg.role_budget,
                cfg.out.display()
            );
            match run(&cfg, &p) {
                Ok(out) => {
                    eprintln!("issue2pr: PASS");
                    println!("{out}");
                }
                Err(msg) => die(&format!("FAIL at {msg}")),
            }
        }
        _ => die(USAGE),
    }
}
