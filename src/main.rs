use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};

const READ_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
const IMPL_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Edit",
    "Write",
    "Bash(git:*)",
    "Bash(gh pr create:*)",
    "Bash(cargo:*)",
];
const MAX_FEEDBACK: usize = 2;
const ISSUE: &str = "issue";

struct Stage {
    name: &'static str,
    role: &'static str,
    skills: &'static [&'static str],
    tools: &'static [&'static str],
    inputs: &'static [&'static str],
    output: &'static str,
}

const PIPELINE: &[Stage] = &[
    Stage {
        name: "research",
        role: "Research this repository for the issue in your input context.",
        skills: &["researcher"],
        tools: READ_TOOLS,
        inputs: &[ISSUE],
        output: "research",
    },
    Stage {
        name: "plan",
        role: "Make an implementation plan for the issue in your input context.",
        skills: &["planner"],
        tools: READ_TOOLS,
        inputs: &[ISSUE, "research"],
        output: "plan",
    },
    Stage {
        name: "implement",
        role: "Implement the plan in your input context on branch {branch}, \
               then open a pull request that closes #{n}.",
        skills: &["implementer"],
        tools: IMPL_TOOLS,
        inputs: &["plan"],
        output: "implement-log",
    },
];

fn producer(output: &str) -> Option<&'static Stage> {
    PIPELINE.iter().find(|p| p.output == output)
}

fn consumer(i: usize) -> Option<&'static Stage> {
    PIPELINE[i + 1..]
        .iter()
        .find(|s| s.inputs.contains(&PIPELINE[i].output))
}

fn validate() {
    let mut known = vec![ISSUE];
    for s in PIPELINE {
        for input in s.inputs {
            if !known.contains(input) {
                die(&format!(
                    "stage {} reads '{input}', which no earlier stage produces",
                    s.name
                ));
            }
        }
        if known.contains(&s.output) {
            die(&format!("output '{}' is produced twice", s.output));
        }
        known.push(s.output);
    }
}

struct Cfg {
    model: String,
    budget: usize,
    job_budget: usize,
    role_budget: usize,
    window: usize,
    compact_tries: usize,
    repo: PathBuf,
    out: PathBuf,
    skills: PathBuf,
    issue: u64,
    branch: String,
}

fn skill_path(cfg: &Cfg, skill: &str) -> PathBuf {
    cfg.skills.join(skill).join("SKILL.md")
}

fn env_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    match env::var(key) {
        Ok(v) => v.parse().unwrap_or_else(|_| die(&format!("{key}={v} is not valid"))),
        Err(_) => default,
    }
}

fn die(msg: &str) -> ! {
    eprintln!("issue2pr: {msg}");
    exit(1)
}

fn est_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

fn run(cmd: &mut Command) -> String {
    let out = cmd
        .output()
        .unwrap_or_else(|e| die(&format!("failed to start {cmd:?}: {e}")));
    if !out.status.success() {
        die(&format!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Out {
    text: String,
    session: String,
}

fn agent(
    cfg: &Cfg,
    name: &str,
    prompt: &str,
    input: &str,
    tools: &[&str],
    system: Option<&Path>,
    resume: Option<&str>,
) -> Out {
    eprintln!(
        "issue2pr: [{name}] {}, input ~{} tokens",
        if resume.is_some() { "resuming" } else { "starting" },
        est_tokens(input)
    );
    let mut cmd = Command::new("claude");
    cmd.current_dir(&cfg.repo)
        .args(["-p", prompt, "--output-format", "json", "--model", &cfg.model]);
    if let Some(system) = system {
        cmd.arg("--append-system-prompt-file").arg(system);
    }
    if let Some(session) = resume {
        cmd.args(["--resume", session]);
    }
    let mut child = cmd
        .arg("--allowedTools")
        .args(tools)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| die(&format!("failed to start claude: {e}")));
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap_or_else(|e| die(&format!("[{name}] stdin: {e}")));
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| die(&format!("[{name}] wait: {e}")));
    let raw = String::from_utf8_lossy(&out.stdout).into_owned();
    fs::write(cfg.out.join(format!("{name}.json")), &raw).ok();
    if !out.status.success() {
        die(&format!("[{name}] claude exited with {}", out.status));
    }
    let v: serde_json::Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| die(&format!("[{name}] output is not JSON: {e}")));
    if v["is_error"].as_bool().unwrap_or(false) {
        die(&format!("[{name}] agent reported an error: {}", v["result"]));
    }
    let text = v["result"]
        .as_str()
        .unwrap_or_else(|| die(&format!("[{name}] no result field")))
        .to_string();
    let session = v["session_id"]
        .as_str()
        .unwrap_or_else(|| die(&format!("[{name}] no session_id field")))
        .to_string();
    eprintln!(
        "issue2pr: [{name}] done, {} turns, output ~{} tokens",
        v["num_turns"],
        est_tokens(&text)
    );
    Out { text, session }
}

struct Context {
    system: PathBuf,
    prompt: String,
    input: String,
}

struct Overflow {
    tokens: usize,
    budget: usize,
}

fn fill(cfg: &Cfg, template: &str) -> String {
    template
        .replace("{branch}", &cfg.branch)
        .replace("{n}", &cfg.issue.to_string())
}

fn system_path(cfg: &Cfg, s: &Stage) -> PathBuf {
    cfg.out.join(format!("{}-system.md", s.name))
}

fn job_section(cfg: &Cfg, s: &Stage) -> (String, String) {
    let system_text = s
        .skills
        .iter()
        .map(|k| {
            fs::read_to_string(skill_path(cfg, k))
                .unwrap_or_else(|e| die(&format!("skill {k}: {e}")))
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let prompt = format!(
        "Job role: {}\nYour input context is on stdin.",
        fill(cfg, s.role)
    );
    let role_tokens = est_tokens(&prompt);
    if role_tokens > cfg.role_budget {
        die(&format!(
            "ERROR: {}'s job role (~{role_tokens} tokens) exceeds the role budget {}",
            s.name, cfg.role_budget
        ));
    }
    let tokens = est_tokens(&system_text) + role_tokens;
    if tokens > cfg.job_budget {
        die(&format!(
            "ERROR: {}'s job role and skills (~{tokens} tokens) exceed the job budget {}",
            s.name, cfg.job_budget
        ));
    }
    (system_text, prompt)
}

fn job_tokens(cfg: &Cfg, s: &Stage) -> usize {
    let (system_text, prompt) = job_section(cfg, s);
    est_tokens(&system_text) + est_tokens(&prompt)
}

fn pct(cfg: &Cfg, tokens: usize) -> f64 {
    tokens as f64 * 100.0 / cfg.window as f64
}

fn build_context(cfg: &Cfg, s: &Stage, input: String) -> Result<Context, Overflow> {
    let (system_text, prompt) = job_section(cfg, s);
    let system = system_path(cfg, s);
    fs::write(&system, &system_text).unwrap_or_else(|e| die(&format!("system file: {e}")));
    let budget = cfg.budget - (est_tokens(&system_text) + est_tokens(&prompt));

    let mut input = input;
    let mut attempt = 0;
    loop {
        let tokens = est_tokens(&input);
        if tokens <= budget {
            return Ok(Context {
                system,
                prompt,
                input,
            });
        }
        if attempt == cfg.compact_tries {
            return Err(Overflow { tokens, budget });
        }
        attempt += 1;
        eprintln!(
            "issue2pr: WARNING: context for {} is ~{tokens} tokens, budget {budget}; \
             compaction attempt {attempt}/{}",
            s.name, cfg.compact_tries
        );
        let compact_prompt = format!(
            "Compress the text on stdin to at most {budget} tokens (about {} characters). \
             Keep every citation and every fact the next agent needs. \
             Output only the compressed text.",
            budget * 4
        );
        input = agent(
            cfg,
            &format!("{}-compact{attempt}", s.name),
            &compact_prompt,
            &input,
            READ_TOOLS,
            None,
            None,
        )
        .text;
    }
}

fn assemble(s: &Stage, files: &HashMap<&str, String>) -> String {
    s.inputs
        .iter()
        .map(|k| format!("# {k}\n{}", files[k]))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn save(cfg: &Cfg, file: &str, text: &str) {
    fs::write(cfg.out.join(file), text)
        .unwrap_or_else(|e| die(&format!("cannot write {file}: {e}")));
}

fn mermaid() -> String {
    let id = |s: &str| s.replace('-', "_");
    let node = |name: &str| format!("a_{}", id(name));
    let mut g = String::from("flowchart LR\n");
    g += "  classDef agent fill:#dbe7fb,stroke:#2f6fd6,color:#1b1f27\n";
    g += "  classDef stop fill:#fbe0dc,stroke:#c0392b,color:#1b1f27\n";
    g += "  start([Issue number]) --> fetch[\"gh issue view\"]\n";
    g += "  fail([Stop with error]):::stop\n";
    for s in PIPELINE {
        g += &format!(
            "  {}[\"<b>{}</b><br/><i>{}</i><br/>skills: {}<br/>tools: {}\"]:::agent\n",
            node(s.name),
            s.name,
            s.role,
            s.skills.join(", "),
            s.tools.join(", ")
        );
    }
    for (i, s) in PIPELINE.iter().enumerate() {
        let a = node(s.name);
        let mut from_agent = false;
        for input in s.inputs {
            match producer(input) {
                None => g += &format!("  fetch --> {a}\n"),
                Some(p) => {
                    from_agent = true;
                    g += &format!("  {} -- \"compact if over budget\" --> {a}\n", node(p.name));
                }
            }
        }
        if !from_agent {
            g += &format!("  fetch -. \"context for {} too big\" .-> fail\n", s.name);
        }
        if let Some(next) = consumer(i) {
            g += &format!("  {a} -. \"too big: feedback\" .-> {a}\n");
            g += &format!(
                "  {a} -. \"handoff to {} failed at compaction\" .-> fail\n",
                next.name
            );
        }
    }
    let last = PIPELINE.last().unwrap();
    g += &format!(
        "  {} --> verify{{\"gh pr view issue-N<br/>PR exists?\"}}\n",
        node(last.name)
    );
    g += "  verify -- yes --> url([PR URL: you review])\n  verify -- no --> fail\n";
    g
}

fn parse_args(args: &[String]) -> Cfg {
    if args.len() < 2 || args.len() > 3 {
        die("usage: issue2pr <issue-number> [repo-dir] | issue2pr --graph");
    }
    let issue: u64 = args[1]
        .parse()
        .unwrap_or_else(|_| die("issue number must be a positive integer"));
    let repo = fs::canonicalize(args.get(2).map(String::as_str).unwrap_or("."))
        .unwrap_or_else(|e| die(&format!("repo dir: {e}")));

    let window: usize = env_or("ISSUE2PR_WINDOW", 1_000_000);
    let ratio: f64 = env_or("ISSUE2PR_RATIO", 0.4);
    let overhead: usize = env_or("ISSUE2PR_OVERHEAD", 50_000);
    let start_limit = (window as f64 * ratio) as usize;
    let budget = start_limit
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

    let skills = env::var("ISSUE2PR_SKILLS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("skills"));

    let cfg = Cfg {
        model: env_or("ISSUE2PR_MODEL", "sonnet".to_string()),
        budget,
        job_budget,
        role_budget: env_or("ISSUE2PR_ROLE_BUDGET", 150),
        window,
        compact_tries: env_or("ISSUE2PR_COMPACT_TRIES", 2),
        repo,
        out,
        skills,
        issue,
        branch: format!("issue-{issue}"),
    };
    for s in PIPELINE {
        for k in s.skills {
            if !skill_path(&cfg, k).is_file() {
                die(&format!("missing skill file {}", skill_path(&cfg, k).display()));
            }
        }
        let job = job_tokens(&cfg, s);
        eprintln!(
            "issue2pr: {}: job section ~{job} tokens ({:.2}%), input budget {} ({:.2}%)",
            s.name,
            pct(&cfg, job),
            cfg.budget - job,
            pct(&cfg, cfg.budget - job)
        );
    }
    cfg
}

fn main() {
    validate();
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("--graph") {
        print!("{}", mermaid());
        return;
    }
    let cfg = parse_args(&args);
    eprintln!(
        "issue2pr: issue #{}, model {}, start budget {} tokens (job section max {}, role max {}), artifacts in {}",
        cfg.issue,
        cfg.model,
        cfg.budget,
        cfg.job_budget,
        cfg.role_budget,
        cfg.out.display()
    );

    let issue = run(Command::new("gh").current_dir(&cfg.repo).args([
        "issue",
        "view",
        &cfg.issue.to_string(),
        "--json",
        "number,title,body,url",
    ]));
    save(&cfg, "issue.json", &issue);

    let mut files: HashMap<&str, String> = HashMap::new();
    let mut sessions: HashMap<&str, String> = HashMap::new();
    files.insert(ISSUE, issue);

    for s in PIPELINE {
        let mut round = 0;
        let ctx = loop {
            let input = assemble(s, &files);
            let total = est_tokens(&input);
            let over = match build_context(&cfg, s, input) {
                Ok(ctx) => break ctx,
                Err(over) => over,
            };
            let Some(p) = s.inputs.iter().rev().find_map(|k| producer(k)) else {
                die(&format!(
                    "ERROR: input context for {} failed at compaction (~{} tokens, budget {})",
                    s.name, over.tokens, over.budget
                ));
            };
            let others = total - est_tokens(&files[p.output]);
            let target = over.budget.saturating_sub(others);
            if round == MAX_FEEDBACK || target == 0 {
                die(&format!(
                    "ERROR: {} handoff to {} failed at compaction (~{} tokens, budget {}, \
                     after {round} feedback rounds)",
                    p.name, s.name, over.tokens, over.budget
                ));
            }
            round += 1;
            eprintln!(
                "issue2pr: [{}->{}] compaction failed (~{} > {}), feeding back to {}",
                p.name, s.name, over.tokens, over.budget, p.name
            );
            let feedback = format!(
                "Your handoff to the {} agent failed at compaction: it does not fit even after \
                 compression. Rewrite your complete output to at most {target} tokens (about {} \
                 characters). Keep what the {} agent needs most and drop the rest. \
                 Output only the rewritten text.",
                s.name,
                target * 4,
                s.name
            );
            let out = agent(
                &cfg,
                &format!("{}-feedback{round}", p.name),
                &feedback,
                "",
                p.tools,
                Some(&system_path(&cfg, p)),
                Some(&sessions[p.output]),
            );
            save(&cfg, &format!("{}.md", p.output), &out.text);
            files.insert(p.output, out.text);
            sessions.insert(p.output, out.session);
        };
        let out = agent(
            &cfg,
            s.name,
            &ctx.prompt,
            &ctx.input,
            s.tools,
            Some(&ctx.system),
            None,
        );
        save(&cfg, &format!("{}.md", s.output), &out.text);
        files.insert(s.output, out.text);
        sessions.insert(s.output, out.session);
    }

    let url = run(Command::new("gh").current_dir(&cfg.repo).args([
        "pr", "view", &cfg.branch, "--json", "url", "-q", ".url",
    ]));
    let url = url.trim();
    if url.is_empty() {
        die(&format!("no PR found for branch {}", cfg.branch));
    }
    println!("{url}");
}
