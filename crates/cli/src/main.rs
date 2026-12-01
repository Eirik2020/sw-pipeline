mod report;

use pipeline::claude_files;
use pipeline::factory::Factory;
use pipeline::overhead::Overhead;
use pipeline::run::{run, Cfg};
use pipeline::telemetry::{self, now_ms, Telemetry};
use serde_json::json;
use pipeline::workspace::{self, Workspace};
use pipeline::{adr, analysis, chart, claims, map, signature, subsystem, validate, wiki, Pipeline};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::exit;

const USAGE: &str = "usage:
  issue2pr run [VALUE...] [--INPUT VALUE...]   run the pipeline (headless) with its inputs
  issue2pr signature                           print the pipeline's inputs and outputs
  issue2pr graph                               print the pipeline as a Mermaid flowchart
  issue2pr tidy                                move Claude Code's files of earlier runs into their run folders
  issue2pr validate                            check the pipeline file
  issue2pr report [--last N] [--json]          table of recorded runs (default: last 20)
  issue2pr harvest [--all]                     fetch the state of each run's PR with gh
  issue2pr analyze [--json] [--stdout]         analyse every run folder: writes <run>/analysis.json
                                               and runs/analysis.md (also done after each run)
  issue2pr wiki add                            keep the cited facts of a report on stdin in the wiki
  issue2pr wiki prune                          remove stale wiki entries whose commit is in HEAD,
                                               drop weak (one-word) fragments, merge duplicates
  issue2pr wiki query [TERM...] [--path PREFIX]... [--limit N]
                                               show the valid wiki entries that match, or an index
  issue2pr wiki check [--all] [--model M] [--jobs N] [--limit N]
                                               ask a small model (haiku) whether each unchecked
                                               entry's snippet supports its claim; keep the verdict
  issue2pr map units [--repo DIR] [--split N] [--stdout]
                                               cut the repository into units (whole files, or the
                                               symbols of a file above N tokens) and write units.tsv
                                               in its wiki folder
  issue2pr map coverage [--repo DIR] [--json]  the share of units.tsv that valid wiki entries cite,
                                               and the units none cites
  issue2pr map run [--repo DIR] [--since COMMIT] [--keep-comments] [--max-jobs N] [--plan]
                                               map the units of units.tsv into the wiki, one fresh
                                               agent per budgeted job, stopped before it would compact
  issue2pr adr gate                            pass a report on stdin on; with ADR drafts, save
                                               them and stop (exit 1)
  issue2pr adr approve <draft-file> [--note TEXT]
                                               approve a draft ADR, asked on the terminal
  issue2pr adr status <ADR-NNN> <status> [--by ADR-MMM]
                                               change an ADR's status, asked on the terminal
  issue2pr adr pending                         print every draft that waits for approval, in full
  issue2pr adr check                           list unapproved and oversized ADR files
  issue2pr adr query [TERM...] [--path P]... [--archive]
                                               show the approved ADRs that match, or an index
A pipeline is called like a function: each start block is an input, given by position or as
--NAME VALUE (or --NAME=VALUE), and each pass block is an output.
options:
  --pipeline <file>   pipeline file (default: ISSUE2PR_PIPELINE, else pipelines/issue2pr.toml in the
                      factory (SW_FACTORY, or sw-factory next to this checkout), else the shipped one)
  --repo <dir>        repository to work on (default: the current folder). Each run works in a
                      fresh git worktree of it, at the newest commit of origin's default branch
  --in-place          work in the --repo folder itself instead of a worktree
  --json              print the outputs as a JSON object";

fn die(msg: &str) -> ! {
    telemetry::log(msg);
    exit(1)
}

/// Where runs go: ISSUE2PR_OUT, else the factory's `runs/`, else `~/.issue2pr`.
fn out_root() -> PathBuf {
    if let Ok(dir) = env::var("ISSUE2PR_OUT") {
        return PathBuf::from(dir);
    }
    if let Some(f) = Factory::locate(&repo_root()) {
        return f.runs();
    }
    Path::new(&env::var("HOME").unwrap_or_else(|_| ".".into())).join(".issue2pr")
}

/// Moves Claude Code's files for a run's sessions into the run folder (see `claude_files`).
fn tidy(run: &Path) {
    let Some(config) = claude_files::config_dir() else { return };
    match claude_files::collect(run, &config) {
        Ok(moved) if !moved.is_empty() => telemetry::log(&format!("moved {} Claude Code file(s) into {}", moved.len(), run.join("claude").display())),
        Ok(_) => {}
        Err(e) => telemetry::log(&format!("could not move Claude Code's files into the run folder: {e}")),
    }
}

/// The default pipeline: the factory's `pipelines/issue2pr.toml` when there is one, else the
/// example that ships with the tool.
fn default_pipeline() -> PathBuf {
    Factory::locate(&repo_root())
        .map(|f| f.pipelines().join("issue2pr.toml"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| repo_root().join("pipelines/issue2pr.toml"))
}

/// `git -C dir args`, trimmed stdout, or None.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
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

/// The name that stands for the repository in `dir`: its wiki folder and settings table.
fn folder_name(dir: &Path) -> String {
    dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into())
}

/// The name of the git repository (its top-level folder) the current folder is in, or of the
/// current folder outside git.
fn current_repo_name() -> String {
    let dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let top = git(&dir, &["rev-parse", "--show-toplevel"]).map_or(dir, PathBuf::from);
    folder_name(&fs::canonicalize(&top).unwrap_or(top))
}

/// The wiki folder of a `wiki` or `adr` command: the one a `run` on this repository would use.
/// It is not created here.
fn standalone_wiki() -> Option<PathBuf> {
    let factory = Factory::locate(&repo_root());
    let setting = env::var_os("ISSUE2PR_WIKI");
    wiki::folder(setting.as_deref(), factory.as_ref().map(|f| f.root.as_path()), &current_repo_name())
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
    let start_limit = (window as f64 * ratio) as usize;
    // Claude's own share of the context: one number from ISSUE2PR_OVERHEAD, or else measured
    // per tool set in earlier runs.
    let overhead = match env::var("ISSUE2PR_OVERHEAD") {
        Ok(_) => Overhead::fixed(env_or("ISSUE2PR_OVERHEAD", 0)),
        Err(_) => Overhead::learn(&out_root()),
    };
    let job_budget: usize = env_or("ISSUE2PR_JOB_BUDGET", 20_000);
    if job_budget >= start_limit {
        die("job budget must be smaller than the start limit");
    }
    let repo_name = folder_name(&repo);
    let stem = pipeline.file_stem().map_or("pipeline".into(), |s| s.to_string_lossy().into_owned());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let root = out_root();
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
    let factory = Factory::locate(&repo_root());
    // Compiled function blocks, kept between runs.
    let cache = factory.as_ref().map_or_else(|| out.join("../functions"), |f| f.root.join("cache/functions"));
    let setting = env::var_os("ISSUE2PR_WIKI");
    let wiki = wiki::folder(setting.as_deref(), factory.as_ref().map(|f| f.root.as_path()), &repo_name).map(|dir| {
        fs::create_dir_all(&dir)
            .and_then(|()| std::path::absolute(&dir))
            .unwrap_or_else(|e| die(&format!("wiki folder {}: {e}", dir.display())))
    });
    Cfg {
        wiki,
        model: env_or("ISSUE2PR_MODEL", "sonnet".to_string()),
        window,
        start_limit,
        role_budget: env_or("ISSUE2PR_ROLE_BUDGET", 150),
        job_budget,
        compact_tries: env_or("ISSUE2PR_COMPACT_TRIES", 2),
        repo,
        skills: env::var("ISSUE2PR_SKILLS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root().join("skills")),
        base: base_of(pipeline),
        cache,
        agent_timeout: std::time::Duration::from_secs(env_or("ISSUE2PR_AGENT_TIMEOUT", 1800)),
        step_timeout: std::time::Duration::from_secs(env_or("ISSUE2PR_STEP_TIMEOUT", 300)),
        inputs,
        overhead,
        tel: Telemetry::new(&out).unwrap_or_else(|e| die(&e)),
        root: out.clone(),
        scope: String::new(),
        // One tool per line (a list in settings.toml), since a pattern can hold spaces.
        repo_tools: env::var("ISSUE2PR_REPO_TOOLS")
            .map(|t| t.lines().map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect())
            .unwrap_or_default(),
        out,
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

struct Search {
    terms: Vec<String>,
    paths: Vec<String>,
    limit: usize,
}

/// Reads `wiki query`'s arguments: terms, `--path` (repeated) and `--limit`. After `--`,
/// everything is a term.
fn parse_query(args: &[String]) -> Search {
    let usage = |what: String| -> ! { die(&format!("{what}\n{USAGE}")) };
    let mut search = Search { terms: vec![], paths: vec![], limit: wiki::QUERY_LIMIT };
    let mut flags = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if flags && a == "--" {
            flags = false;
            continue;
        }
        let Some(flag) = a.strip_prefix("--").filter(|_| flags) else {
            if a.trim().is_empty() {
                usage("a term is blank".into());
            }
            search.terms.push(a.clone());
            continue;
        };
        let (name, inline) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (flag, None),
        };
        if name != "path" && name != "limit" {
            usage(format!("unknown option --{name}"));
        }
        let value = inline.or_else(|| it.next().cloned()).unwrap_or_else(|| usage(format!("--{name} needs a value")));
        if name == "limit" {
            search.limit = value.parse().unwrap_or_else(|_| usage(format!("--limit {value} is not a number")));
        } else if value.is_empty() {
            usage("--path is empty".into());
        } else {
            search.paths.push(value);
        }
    }
    search
}

/// `wiki add`, `wiki prune` and `wiki query`, on the repository in the current folder and its
/// wiki folder (see `standalone_wiki`).
fn wiki_cmd(args: &[String]) {
    let folder = standalone_wiki();
    let repo = || env::current_dir().unwrap_or_else(|e| die(&format!("current folder: {e}")));
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["add"] => {
            // The report passes through first, so that nothing that fails later can lose it.
            let mut report = Vec::new();
            std::io::stdin().read_to_end(&mut report).unwrap_or_else(|e| die(&format!("stdin: {e}")));
            let mut out = std::io::stdout();
            out.write_all(&report).and_then(|()| out.flush()).unwrap_or_else(|e| die(&format!("stdout: {e}")));
            let Some(folder) = folder else {
                telemetry::log("wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory), nothing added");
                return;
            };
            let var = |key| env::var(key).unwrap_or_default();
            let text = String::from_utf8_lossy(&report);
            // The wiki is a cache: a problem with it is a warning, and the report still goes on.
            let r = match wiki::add(&folder, &repo(), &text, &var("ISSUE2PR_BLOCK"), &var("ISSUE2PR_RUN")) {
                Ok(r) => r,
                Err(e) => return telemetry::log(&format!("WARNING: wiki: nothing added: {e}")),
            };
            telemetry::log(&format!(
                "wiki: {} entries found, {} added, {} replaced, {} rejected as stale",
                r.found, r.added, r.replaced, r.rejected
            ));
        }
        ["prune"] => match folder {
            Some(folder) => {
                let done = wiki::prune(&folder, &repo()).unwrap_or_else(|e| die(&e));
                println!("removed {} stale wiki entries, merged {}", done.removed, done.merged);
            }
            None => println!("wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory), nothing removed"),
        },
        ["query", ..] => {
            let search = parse_query(&args[1..]);
            let Some(folder) = folder else {
                println!("The wiki is off.");
                return;
            };
            let var = |key| env::var(key).ok().filter(|v| !v.is_empty());
            let q = wiki::Query { terms: &search.terms, paths: &search.paths, limit: search.limit };
            let (run, block) = (var("ISSUE2PR_RUN"), var("ISSUE2PR_BLOCK"));
            let r = wiki::query(&folder, &repo(), &q, run.as_deref(), block.as_deref()).unwrap_or_else(|e| die(&e));
            if let Some(w) = r.warning {
                eprintln!("issue2pr: {w}");
            }
            println!("{}", r.text);
        }
        ["check", ..] => {
            let opts = parse_check(&args[1..]);
            let Some(folder) = folder else {
                println!("The wiki is off.");
                return;
            };
            let print = |line: &str| println!("{line}");
            let r = claims::check(&folder, &opts, &print).unwrap_or_else(|e| die(&e));
            println!(
                "checked {} claims with {}: {} supported, {} unsupported, {} failed; {} unchecked left",
                r.checked, opts.model, r.supported, r.unsupported, r.failed, r.unchecked
            );
        }
        _ => die(USAGE),
    }
}

/// Reads `wiki check`'s arguments.
fn parse_check(args: &[String]) -> claims::Options {
    let usage = |what: String| -> ! { die(&format!("{what}\n{USAGE}")) };
    let mut opts = claims::Options {
        program: PathBuf::from("claude"),
        model: "haiku".into(),
        all: false,
        limit: None,
        jobs: 4,
        timeout: std::time::Duration::from_secs(180),
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--all" {
            opts.all = true;
            continue;
        }
        let Some(flag) = arg.strip_prefix("--") else { usage(format!("unexpected argument `{arg}`")) };
        let (name, inline) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (flag, None),
        };
        if !matches!(name, "model" | "jobs" | "limit") {
            usage(format!("unknown option `{arg}`"));
        }
        let value = inline.or_else(|| it.next().cloned()).unwrap_or_else(|| usage(format!("--{name} needs a value")));
        let number = || value.parse::<usize>().ok().filter(|&n| n >= 1).unwrap_or_else(|| usage(format!("--{name} {value} is not a positive number")));
        match name {
            "model" if value.trim().is_empty() => usage("--model is empty".into()),
            "model" => opts.model = value.clone(),
            "jobs" => opts.jobs = number(),
            _ => opts.limit = Some(number()),
        }
    }
    opts
}

/// The repository a `map` command works on (`--repo`, else the current folder): its top-level
/// folder and the name its wiki folder and settings go by.
fn map_repo(args: &[String]) -> (PathBuf, String) {
    let dir = args
        .iter()
        .position(|a| a == "--repo")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--repo=").map(PathBuf::from)))
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let top = git(&dir, &["rev-parse", "--show-toplevel"]).map_or(dir, PathBuf::from);
    let top = fs::canonicalize(&top).unwrap_or(top);
    let name = folder_name(&top);
    (top, name)
}

/// `map units` and `map coverage`.
fn map_cmd(args: &[String]) {
    let usage = |what: String| -> ! { die(&format!("{what}\n{USAGE}")) };
    let Some(sub) = args.first().map(String::as_str) else { usage("map needs units or coverage".into()) };
    let (mut split, mut stdout, mut as_json) = (env_or("ISSUE2PR_MAP_SPLIT", map::DEFAULT_SPLIT), false, false);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned()).unwrap_or_else(|| usage(format!("{name} needs a value")));
        match (sub, name) {
            (_, "--repo") => {
                value();
            }
            ("units", "--split") => {
                let v = value();
                split = v.parse().ok().filter(|&n| n > 0).unwrap_or_else(|| usage(format!("--split {v} is not a positive number")));
            }
            ("units", "--stdout") => stdout = true,
            ("coverage", "--json") => as_json = true,
            _ => usage(format!("unknown option {a} for map {sub}")),
        }
    }
    let (repo, name) = map_repo(&args[1..]);
    let factory = Factory::locate(&repo_root());
    let folder = wiki::folder(env::var_os("ISSUE2PR_WIKI").as_deref(), factory.as_ref().map(|f| f.root.as_path()), &name);
    match sub {
        "units" => {
            let files = map::files(&repo).unwrap_or_else(|e| die(&e));
            let sk = map::skeleton(&repo, &files, split);
            let mut skipped: std::collections::BTreeMap<&str, usize> = Default::default();
            for (_, why) in &sk.skipped {
                *skipped.entry(why).or_default() += 1;
            }
            let skipped: Vec<String> = skipped.iter().map(|(why, n)| format!("{n} {why}")).collect();
            let tokens: usize = sk.units.iter().map(|u| u.tokens).sum();
            let cut = sk.units.iter().filter(|u| u.id.contains('#')).map(|u| &u.path).collect::<std::collections::BTreeSet<_>>().len();
            let summary = format!(
                "{} units (~{tokens} tokens) from {} files, {cut} of them cut at {split} tokens; left out: {}",
                sk.units.len(),
                files.len() - sk.skipped.len(),
                if skipped.is_empty() { "none".to_string() } else { skipped.join(", ") }
            );
            for id in &sk.oversized {
                eprintln!("issue2pr: WARNING: {id} is above {split} tokens and cannot be cut further");
            }
            if stdout {
                let _ = std::io::stdout().write_all(map::render(&sk.units).as_bytes());
                eprintln!("issue2pr: {summary}");
                return;
            }
            let Some(folder) = folder else { die("the wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory); use --stdout") };
            let file = map::write_units(&folder, &sk.units).unwrap_or_else(|e| die(&e));
            println!("{}: {summary}", file.display());
        }
        "coverage" => {
            let Some(folder) = folder else { die("the wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory)") };
            let c = map::coverage(&folder, &repo).unwrap_or_else(|e| die(&e));
            let pct = |a: usize, b: usize| if b == 0 { 0.0 } else { a as f64 * 100.0 / b as f64 };
            if as_json {
                let uncited: Vec<_> = c
                    .uncited
                    .iter()
                    .map(|u| json!({"id": u.id, "kind": u.kind, "tokens": u.tokens, "state": c.state(&u.id)}))
                    .collect();
                let out = json!({
                    "units": c.units, "cited": c.cited, "tokens": c.tokens, "cited_tokens": c.cited_tokens,
                    "entries": {"valid": c.valid_entries, "stale": c.stale_entries, "unsupported": c.unsupported_entries, "outside_units": c.outside_entries},
                    "mapped_uncited": c.ledger.as_ref().map(|_| c.mapped_uncited()),
                    "uncited": uncited,
                });
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                return;
            }
            let mut text = format!(
                "cited: {}/{} units ({:.1}%), ~{}/{} tokens ({:.1}%)\n",
                c.cited, c.units, pct(c.cited, c.units), c.cited_tokens, c.tokens, pct(c.cited_tokens, c.tokens)
            );
            text += &format!(
                "entries: {} valid ({} outside any unit), {} stale, {} unsupported\n",
                c.valid_entries, c.outside_entries, c.stale_entries, c.unsupported_entries
            );
            if c.ledger.is_some() {
                text += &format!("uncited but mapped (done or empty in {}): {}\n", map::JOBS, c.mapped_uncited());
            }
            if !c.uncited.is_empty() {
                text += &format!("uncited units (id, kind, tokens{}):\n", if c.ledger.is_some() { ", ledger state" } else { "" });
                for u in &c.uncited {
                    let state = c.state(&u.id).map(|s| format!("\t{s}")).unwrap_or_default();
                    text += &format!("  {}\t{}\t{}{state}\n", u.id, u.kind, u.tokens);
                }
            }
            // A closed pipe (`| head`) is not an error.
            let _ = std::io::stdout().write_all(text.as_bytes());
        }
        _ => usage(format!("unknown map command {sub}")),
    }
}

/// Reads `adr query`'s arguments: terms, `--path` (repeated) and `--archive`. After `--`,
/// everything is a term. Returns the terms, the paths and whether to search the archive.
fn parse_adr_query(args: &[String]) -> (Vec<String>, Vec<String>, bool) {
    let usage = |what: String| -> ! { die(&format!("{what}\n{USAGE}")) };
    let (mut terms, mut paths, mut archive) = (vec![], vec![], false);
    let mut flags = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if flags && a == "--" {
            flags = false;
            continue;
        }
        let Some(flag) = a.strip_prefix("--").filter(|_| flags) else {
            if a.trim().is_empty() {
                usage("a term is blank".into());
            }
            terms.push(a.clone());
            continue;
        };
        let (name, inline) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (flag, None),
        };
        match name {
            "archive" if inline.is_none() => archive = true,
            "path" => {
                let value = inline.or_else(|| it.next().cloned()).unwrap_or_else(|| usage("--path needs a value".into()));
                if value.is_empty() {
                    usage("--path is empty".into());
                }
                paths.push(value);
            }
            _ => usage(format!("unknown option --{flag}")),
        }
    }
    (terms, paths, archive)
}

/// Shows `text` and `question` on the terminal and reads the answer there, so that it cannot be
/// piped. Only `y` or `yes` agrees.
fn tty_confirm(text: &str, question: &str) -> Result<bool, String> {
    let no_terminal = |e: std::io::Error| format!("there is no terminal to ask on (/dev/tty: {e})");
    let mut tty = fs::OpenOptions::new().read(true).write(true).open("/dev/tty").map_err(no_terminal)?;
    write!(tty, "{text}\n{question} ").and_then(|()| tty.flush()).map_err(no_terminal)?;
    let mut answer = String::new();
    std::io::BufReader::new(tty).read_line(&mut answer).map_err(no_terminal)?;
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

/// Approval is the owner's: a step of a run has a terminal but runs in the background, where
/// reading it would hang.
fn refuse_in_a_run() {
    if env::var_os("ISSUE2PR_RUN").is_some() {
        die("ADRs are approved by the owner in a terminal, not in a run (ISSUE2PR_RUN is set)");
    }
}

/// `text` as one word of a shell command.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The `adr` commands, on the store in the wiki folder (see `standalone_wiki`).
fn adr_cmd(args: &[String]) {
    let folder = standalone_wiki();
    let store = || folder.clone().unwrap_or_else(|| die("the wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory), so there is no ADR store"));
    let max = || env_or("ISSUE2PR_ADR_BYTES", adr::DEFAULT_BYTES);
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["gate"] => {
            let mut report = Vec::new();
            std::io::stdin().read_to_end(&mut report).unwrap_or_else(|e| die(&format!("stdin: {e}")));
            let text = std::str::from_utf8(&report).unwrap_or_else(|e| die(&format!("stdin: {e}")));
            let run_dir = env::var_os("ISSUE2PR_RUN_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
            let drafts = adr::gate(text, run_dir.as_deref(), max()).unwrap_or_else(|e| die(&format!("adr: {e}")));
            if drafts.is_empty() {
                let mut out = std::io::stdout();
                out.write_all(&report).and_then(|()| out.flush()).unwrap_or_else(|e| die(&format!("stdout: {e}")));
                return;
            }
            let absolute = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).display().to_string();
            let prefix = folder
                .as_deref()
                .map_or_else(String::new, |w| format!("ISSUE2PR_WIKI={} ", shell_quoted(&absolute(w))));
            if let Some(w) = folder.as_deref() {
                let run = env::var("ISSUE2PR_RUN").unwrap_or_default();
                if let Err(e) = adr::add_pending(w, &drafts, &run) {
                    telemetry::log(&format!("WARNING: adr: the drafts are not on the pending list: {e}"));
                }
            }
            for (path, draft) in &drafts {
                eprintln!("{draft}\nTo approve it, run in your terminal:");
                eprintln!("  {prefix}issue2pr adr approve {}\n", shell_quoted(&absolute(path)));
            }
            if folder.is_none() {
                eprintln!("The wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory). Set ISSUE2PR_WIKI to the wiki folder before approving.");
            }
            die(&format!("adr: {} draft(s) wait for approval, so the run stops here", drafts.len()));
        }
        ["approve", ..] => {
            refuse_in_a_run();
            let (draft, note) = match args[1..].iter().map(String::as_str).collect::<Vec<_>>()[..] {
                [draft] => (draft, ""),
                [draft, "--note", note] | ["--note", note, draft] => (draft, note),
                _ => die(USAGE),
            };
            match adr::approve(&store(), Path::new(draft), note, max(), &mut tty_confirm) {
                Ok(Some((id, path))) => println!("approved {id}: {}", path.display()),
                Ok(None) => die("not approved"),
                Err(e) => die(&format!("adr: {e}")),
            }
        }
        ["status", ..] => {
            refuse_in_a_run();
            let (id, status, by) = match args[1..].iter().map(String::as_str).collect::<Vec<_>>()[..] {
                [id, status] => (id, status, None),
                [id, status, "--by", by] => (id, status, Some(by)),
                _ => die(USAGE),
            };
            let status = status.parse::<adr::Status>().unwrap_or_else(|e| die(&format!("adr: {e}")));
            match adr::set_status(&store(), id, status, by, &mut tty_confirm) {
                Ok(Some(path)) => println!("{id} is {}: {}", status.as_str(), path.display()),
                Ok(None) => die("not approved"),
                Err(e) => die(&format!("adr: {e}")),
            }
        }
        ["pending"] => {
            let drafts = adr::pending(&store()).unwrap_or_else(|e| die(&format!("adr: {e}")));
            let absolute = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).display().to_string();
            let wiki = shell_quoted(&absolute(&store()));
            for (path, draft) in &drafts {
                println!("{}\nTo approve it, run in your terminal:", draft.trim_end());
                println!("  ISSUE2PR_WIKI={wiki} issue2pr adr approve {}\n", shell_quoted(&absolute(path)));
            }
            println!("{} draft(s) wait for approval.", drafts.len());
        }
        ["check"] => {
            let problems = adr::check(&store(), max()).unwrap_or_else(|e| die(&format!("adr: {e}")));
            for problem in &problems {
                println!("{problem}");
            }
            if !problems.is_empty() {
                die(&format!("adr: {} problem(s)", problems.len()));
            }
        }
        ["query", ..] => {
            let (terms, paths, archive) = parse_adr_query(&args[1..]);
            let var = |key| env::var(key).ok().filter(|v| !v.is_empty());
            let q = adr::Query { terms: &terms, paths: &paths, archive };
            let (run, block) = (var("ISSUE2PR_RUN"), var("ISSUE2PR_BLOCK"));
            let r = adr::query(&store(), &q, run.as_deref(), block.as_deref()).unwrap_or_else(|e| die(&format!("adr: {e}")));
            if let Some(w) = r.warning {
                eprintln!("issue2pr: {w}");
            }
            println!("{}", r.text);
        }
        _ => die(USAGE),
    }
}

/// `map run`: maps the units of the repository's `units.tsv` into its wiki (see `maprun`).
fn map_run_cmd(args: &[String]) {
    let mut repo = env::current_dir().unwrap_or_else(|e| die(&format!("current folder: {e}")));
    let (mut since, mut blank, mut plan, mut max_jobs) = (None, true, false, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().unwrap_or_else(|| die(&format!("{name} needs a value\n{USAGE}")));
        match a.as_str() {
            "--repo" => repo = PathBuf::from(value("--repo")),
            "--since" => since = Some(value("--since")),
            "--max-jobs" => max_jobs = Some(value("--max-jobs").parse().unwrap_or_else(|_| die("--max-jobs needs a number"))),
            "--keep-comments" => blank = false,
            "--plan" => plan = true,
            other => die(&format!("unknown argument {other}\n{USAGE}")),
        }
    }
    let repo = fs::canonicalize(&repo).unwrap_or_else(|e| die(&format!("repo dir {}: {e}", repo.display())));
    let top = git(&repo, &["rev-parse", "--show-toplevel"]).map_or(repo.clone(), PathBuf::from);
    let name = folder_name(&fs::canonicalize(&top).unwrap_or(top));
    let factory = Factory::locate(&repo_root());
    let setting = env::var_os("ISSUE2PR_WIKI");
    let wiki = wiki::folder(setting.as_deref(), factory.as_ref().map(|f| f.root.as_path()), &name)
        .unwrap_or_else(|| die("the wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory): map run has nowhere to write"));
    let wiki = std::path::absolute(&wiki).unwrap_or(wiki);
    let window: usize = env_or("ISSUE2PR_WINDOW", 1_000_000);
    let ratio: f64 = env_or("ISSUE2PR_RATIO", 0.4);
    let start_limit = (window as f64 * ratio) as usize;
    let tools: Vec<String> = pipeline::maprun::TOOLS.iter().map(|t| t.to_string()).collect();
    let overhead = match env::var("ISSUE2PR_OVERHEAD") {
        Ok(_) => env_or("ISSUE2PR_OVERHEAD", 0),
        Err(_) => Overhead::learn(&out_root()).for_tools(&tools).0,
    };
    let stop: usize = env_or("ISSUE2PR_MAP_STOP", (window as f64 * 0.85) as usize);
    let model = env::var("ISSUE2PR_MAP_MODEL").or_else(|_| env::var("ISSUE2PR_MODEL")).unwrap_or_else(|_| "sonnet".into());
    let skills = env::var("ISSUE2PR_SKILLS").map(PathBuf::from).unwrap_or_else(|_| repo_root().join("skills"));
    let root = out_root();
    let stamp = now_ms();
    // A plan writes nothing to the runs folder: its workspace goes in a temporary folder.
    let out = if plan {
        env::temp_dir().join(format!("issue2pr-{name}-map-plan-{stamp}-{}", std::process::id()))
    } else {
        root.join(format!("{name}-map-{stamp}"))
    };
    fs::create_dir_all(&out).unwrap_or_else(|e| die(&format!("out dir {}: {e}", out.display())));
    if !plan {
        telemetry::log_to(&out.join("run.log")).unwrap_or_else(|e| die(&e));
    }
    telemetry::log(&format!("map {} on {} with {model}, wiki {}{}", if plan { "plan" } else { "run" }, repo.display(), wiki.display(), if plan { String::new() } else { format!(", run folder {}", out.display()) }));
    let opts = pipeline::maprun::Opts {
        repo,
        wiki,
        out: out.clone(),
        runs: root,
        model,
        skill: skills.join("mapper").join("SKILL.md"),
        start_limit,
        overhead,
        job_budget: env_or("ISSUE2PR_MAP_BUDGET", 60_000),
        factor: env::var("ISSUE2PR_MAP_FACTOR").ok().map(|_| env_or("ISSUE2PR_MAP_FACTOR", pipeline::maprun::DEFAULT_FACTOR)),
        stop,
        agent_timeout: std::time::Duration::from_secs(env_or("ISSUE2PR_AGENT_TIMEOUT", 1800)),
        attempts: env_or("ISSUE2PR_MAP_ATTEMPTS", 3),
        max_jobs,
        since,
        blank_comments: blank,
        plan_only: plan,
    };
    let result = pipeline::maprun::run(&opts);
    if plan {
        let _ = fs::remove_dir_all(&out);
    }
    match result {
        Ok(s) => {
            let states: Vec<String> = s.states.iter().map(|(k, n)| format!("{n} {k}")).collect();
            telemetry::log(&format!("map run: {} jobs ({} stopped at the limit); units: {}", s.jobs, s.stopped, states.join(", ")));
        }
        Err(e) => die(&e),
    }
}

/// The repository name that picks the `[repos.NAME]` settings: of the `--repo` folder for
/// `run`, of the current folder's repository for `wiki` and `adr`.
fn settings_repo_name(args: &[String]) -> Option<String> {
    if args.first().map(String::as_str) == Some("run") {
        let dir = fs::canonicalize(parse_run(&args[1..]).repo).ok()?;
        return Some(dir.file_name()?.to_string_lossy().into_owned());
    }
    let mut args = args.to_vec();
    if let Some(i) = args.iter().position(|a| a == "--pipeline") {
        args.drain(i..args.len().min(i + 2));
    }
    if args.first().map(String::as_str) == Some("map") {
        return Some(map_repo(&args[1..]).1);
    }
    matches!(args.first().map(String::as_str), Some("wiki" | "adr")).then(current_repo_name)
}

fn main() {
    if let Some(f) = Factory::locate(&repo_root()) {
        let raw: Vec<String> = env::args().skip(1).collect();
        let repo = settings_repo_name(&raw);
        match f.apply_settings(repo.as_deref()) {
            Ok(set) if !set.is_empty() => eprintln!("issue2pr: settings from {}: {}", f.settings().display(), set.join(", ")),
            Ok(_) => {}
            Err(e) => die(&e),
        }
    }
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut pipeline_path = env::var("ISSUE2PR_PIPELINE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_pipeline());
    if let Some(i) = args.iter().position(|a| a == "--pipeline") {
        let Some(path) = args.get(i + 1) else { die(USAGE) };
        pipeline_path = PathBuf::from(path);
        args.drain(i..=i + 1);
    }
    // The wiki and the ADRs need the settings but no pipeline.
    match args.first().map(String::as_str) {
        Some("map") if args.get(1).map(String::as_str) == Some("run") => return map_run_cmd(&args[2..]),
        Some("wiki") => return wiki_cmd(&args[1..]),
        Some("adr") => return adr_cmd(&args[1..]),
        Some("map") => return map_cmd(&args[1..]),
        _ => {}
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
            telemetry::log_to(&cfg.out.join("run.log")).unwrap_or_else(|e| die(&e));
            let started = now_ms();
            let origin_repo = cfg.repo.clone();
            let ws = if call.in_place {
                Workspace::InPlace { path: cfg.repo.clone(), why: "--in-place was given".into() }
            } else {
                workspace::prepare(&cfg.repo, &cfg.out.join("worktree")).unwrap_or_else(|e| die(&e))
            };
            telemetry::log(&ws.describe());
            telemetry::log(&format!("wiki: {}", cfg.wiki.as_ref().map_or("off".into(), |w| w.display().to_string())));
            cfg.repo = ws.path().to_path_buf();
            let wiki_start = cfg.wiki.as_deref().and_then(wiki::count);
            // The wiki is a cache: a problem with it is a warning, and the run goes on.
            let wiki_pruned = cfg.wiki.as_deref().and_then(|dir| match wiki::prune(dir, &cfg.repo) {
                Ok(done) => {
                    telemetry::log(&format!("wiki: pruned {} stale entries, merged {}", done.removed, done.merged));
                    Some(done.removed)
                }
                Err(e) => {
                    telemetry::log(&format!("WARNING: wiki: nothing pruned: {e}"));
                    None
                }
            });
            let base_commit = git(&cfg.repo, &["rev-parse", "HEAD"]);
            let mut shown: Vec<String> = cfg.inputs.iter().map(|(k, v)| format!("{k}={v:?}")).collect();
            shown.sort();
            telemetry::log(&format!(
                "{} with {}, model {}, start limit {} tokens (job section max {}, role max {}), artifacts in {}",
                pipeline_path.display(),
                if shown.is_empty() { "no inputs".into() } else { shown.join(", ") },
                cfg.model,
                cfg.start_limit,
                cfg.job_budget,
                cfg.role_budget,
                cfg.out.display()
            ));
            let result = run(&cfg, &p);
            let rec = Record { cfg: &cfg, pipeline: &pipeline_path, origin: &origin_repo, ws: &ws, base: base_commit, started, wiki_start, wiki_pruned };
            tidy(&cfg.root);
            match result {
                Ok(outputs) => {
                    rec.write(Ok(&outputs));
                    if let Err(e) = ws.remove() {
                        telemetry::log(&format!("could not remove the worktree: {e}"));
                    }
                    telemetry::log("PASS");
                    print_outputs(&outputs, call.json);
                }
                Err(msg) => {
                    rec.write(Err(&msg));
                    if let Workspace::Worktree { path, .. } = &ws {
                        telemetry::log(&format!("the worktree is kept for a look at {}", path.display()));
                    }
                    die(&format!("FAIL at {msg}"))
                }
            }
        }
        Some("tidy") => {
            // For runs made before runs collected Claude Code's files themselves.
            for entry in fs::read_dir(out_root()).into_iter().flatten().flatten() {
                if entry.path().join("events.jsonl").is_file() {
                    tidy(&entry.path());
                }
            }
        }
        Some("report") => {
            let mut last = 20;
            let mut as_json = false;
            let mut it = args[1..].iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--last" => last = it.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| die("--last needs a number")),
                    "--json" => as_json = true,
                    _ => die(USAGE),
                }
            }
            print!("{}", report::report(&out_root(), last, as_json));
        }
        Some("analyze") => {
            let root = out_root();
            let (runs, skipped) = analysis::analyze_all(&root);
            let md = analysis::report(&runs, &skipped);
            let path = root.join("analysis.md");
            fs::write(&path, &md).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
            if args[1..].iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&runs).unwrap_or_default());
            } else if args[1..].iter().any(|a| a == "--stdout") {
                print!("{md}");
            } else {
                println!("analysed {} run(s), {} skipped: {}", runs.len(), skipped.len(), path.display());
            }
        }
        Some("harvest") => {
            let all = args[1..].iter().any(|a| a == "--all");
            print!("{}", report::harvest(&out_root(), all).unwrap_or_else(|e| die(&e)));
        }
        _ => die(USAGE),
    }
}

/// What `run.json` and the `runs.jsonl` line are made from.
struct Record<'a> {
    cfg: &'a Cfg,
    pipeline: &'a Path,
    origin: &'a Path,
    ws: &'a Workspace,
    base: Option<String>,
    started: u64,
    /// Entries in the wiki when the run started.
    wiki_start: Option<usize>,
    /// Stale entries pruned at the start; None when the wiki is off or the prune failed.
    wiki_pruned: Option<usize>,
}

impl Record<'_> {
    /// Measures what the run left in the repository, then writes `run.json` in the run folder
    /// and appends a summary line to `<ISSUE2PR_OUT>/runs.jsonl`.
    fn write(&self, result: Result<&[(String, String)], &String>) {
        let cfg = self.cfg;
        let tests: bool = env_or("ISSUE2PR_OUTCOME_TESTS", 1u8) == 1;
        let limit = std::time::Duration::from_secs(env_or("ISSUE2PR_OUTCOME_TIMEOUT", 900));
        // A repository whose tests need more than `cargo test` (a cross-compiled crate needs a
        // host target and features) names its command, split at whitespace.
        let test: Option<Vec<String>> =
            env::var("ISSUE2PR_OUTCOME_TEST").ok().map(|c| c.split_whitespace().map(String::from).collect());
        let outcome = telemetry::outcome(&cfg.repo, self.base.as_deref(), tests, test.as_deref(), limit, &cfg.out);
        let events = cfg.tel.events();
        let mut summary = telemetry::summarize(&events);
        // The folder's name is the run's name in the query log (ISSUE2PR_RUN).
        let wiki_run = cfg.root.file_name().unwrap_or_default().to_string_lossy();
        summary["wiki"] = json!(cfg.wiki.as_deref().map(|w| wiki::summary(w, &wiki_run, self.wiki_start, self.wiki_pruned)));
        let changed: Vec<String> = outcome["changed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(String::from))
            .collect();
        // Like the wiki, the miss log never fails a run.
        summary["adr"] = json!(cfg.wiki.as_deref().and_then(|w| adr::finish_run(w, &wiki_run, &changed).unwrap_or_else(|e| {
            telemetry::log(&format!("WARNING: adr: {e}"));
            None
        })));
        let ended = now_ms();
        let outputs: serde_json::Map<String, serde_json::Value> = match result {
            Ok(o) => o.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect(),
            Err(_) => Default::default(),
        };
        let pr_url = outputs.values().filter_map(|v| v.as_str()).find_map(telemetry::pr_url);
        let est_vs_real: Vec<_> = events
            .iter()
            .filter(|e| e["event"] == "agent_call" && e["call"] == "task")
            .filter_map(|e| e["est_vs_real"].as_f64())
            .collect();
        let tool_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let run_name = cfg.out.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let repo_name = self.origin.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let (kind, base_ref) = match self.ws {
            Workspace::Worktree { base, .. } => ("worktree", Some(base.clone())),
            Workspace::InPlace { .. } => ("in-place", None),
        };
        let blocks: Vec<_> = events.iter().filter(|e| e["event"] == "block_end").cloned().collect();
        let common = json!({
            "run": run_name,
            "dir": cfg.out,
            "started": self.started,
            "ended": ended,
            "duration_ms": ended - self.started,
            "result": if result.is_ok() { "pass" } else { "fail" },
            "error": result.err(),
            "repo": repo_name,
            "pipeline": self.pipeline.file_stem().map(|s| s.to_string_lossy().into_owned()),
            "inputs": cfg.inputs,
            "model": cfg.model,
            "pr_url": pr_url,
            "est_vs_real": est_vs_real,
            "summary": summary,
            "outcome": outcome,
        });
        let mut full = common.clone();
        full["pipeline_file"] = json!(self.pipeline);
        full["wiki"] = json!(cfg.wiki);
        full["pipeline_blob"] = json!(git(&tool_dir, &["hash-object", &self.pipeline.to_string_lossy()]));
        full["sw_pipeline"] = json!({
            "commit": git(&tool_dir, &["rev-parse", "HEAD"]),
            // Changes to tracked files only: an untracked file (say a pipeline being drafted)
            // does not change what ran, so it is listed apart.
            "dirty": git(&tool_dir, &["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.is_empty()),
            "untracked": git(&tool_dir, &["ls-files", "--others", "--exclude-standard"])
                .map(|s| s.lines().map(String::from).collect::<Vec<_>>()),
        });
        full["target"] = json!({
            "path": self.origin,
            "remote": git(self.origin, &["remote", "get-url", "origin"]),
            "workspace": kind,
            "base_ref": base_ref,
            "base_commit": self.base,
        });
        full["settings"] = json!({
            "window": cfg.window,
            "overhead": cfg.overhead.describe(),
            "start_limit": cfg.start_limit,
            "role_budget": cfg.role_budget,
            "job_budget": cfg.job_budget,
            "compact_tries": cfg.compact_tries,
            "agent_timeout_s": cfg.agent_timeout.as_secs(),
            "step_timeout_s": cfg.step_timeout.as_secs(),
        });
        full["outputs"] = outputs.into();
        full["blocks"] = blocks.into();
        full["files"] = json!({ "events": "events.jsonl", "log": "run.log" });
        if let Err(e) = fs::write(cfg.out.join("run.json"), serde_json::to_string_pretty(&full).unwrap_or_default()) {
            telemetry::log(&format!("could not write run.json: {e}"));
        }
        let mut line = common;
        // The index keeps the per-request context lists out; run.json has them.
        if let Some(agents) = line["summary"]["agents"].as_object_mut() {
            for v in agents.values_mut() {
                v.as_object_mut().map(|m| m.remove("contexts"));
            }
        }
        if let Err(e) = telemetry::append_line(&cfg.root.parent().unwrap_or(Path::new(".")).join("runs.jsonl"), &line) {
            telemetry::log(&format!("could not append to runs.jsonl: {e}"));
        }
        // Keep the analysis current without anyone having to run it.
        let root = cfg.root.parent().unwrap_or(Path::new("."));
        let (runs, skipped) = analysis::analyze_all(root);
        if let Err(e) = fs::write(root.join("analysis.md"), analysis::report(&runs, &skipped)) {
            telemetry::log(&format!("could not write analysis.md: {e}"));
        }
        telemetry::log(&format!(
            "recorded: {} agent calls, {} turns, peak context {}, {} permission denials, run.json in {}",
            summary["agent_calls"], summary["turns"], summary["peak_context"], summary["permission_denials"], cfg.out.display()
        ));
    }
}
