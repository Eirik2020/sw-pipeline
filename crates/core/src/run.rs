use crate::function;
use crate::signature;
use crate::subsystem;
use crate::model::{Block, Dir, Kind, Pipeline, PortType};
use crate::validate::{order, validate};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const COMPACT_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
const MAX_FEEDBACK: usize = 2;

#[derive(Clone)]
pub struct Cfg {
    pub model: String,
    pub window: usize,
    pub budget: usize,
    pub role_budget: usize,
    pub job_budget: usize,
    pub compact_tries: usize,
    pub repo: PathBuf,
    pub out: PathBuf,
    pub skills: PathBuf,
    /// Folder of the pipeline file. Function blocks find their code relative to it.
    pub base: PathBuf,
    /// Where compiled function blocks are kept between runs.
    pub cache: PathBuf,
    /// The pipeline's inputs by name (start block id). They fill `{name}` placeholders.
    pub inputs: HashMap<String, String>,
}

pub fn est_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

fn log(msg: &str) {
    eprintln!("issue2pr: {msg}");
}

impl Cfg {
    fn fill(&self, s: &str) -> String {
        signature::fill(s, &self.inputs)
    }

    fn skill_path(&self, skill: &str) -> PathBuf {
        self.skills.join(skill).join("SKILL.md")
    }

    fn pct(&self, tokens: usize) -> f64 {
        tokens as f64 * 100.0 / self.window as f64
    }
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
    tools: &[String],
    system: Option<&Path>,
    resume: Option<&str>,
) -> Result<Out, String> {
    log(&format!(
        "[{name}] {}, input ~{} tokens",
        if resume.is_some() { "resuming" } else { "starting" },
        est_tokens(input)
    ));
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
        .map_err(|e| format!("[{name}] failed to start claude: {e}"))?;
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(input.as_bytes())
        .map_err(|e| format!("[{name}] stdin: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("[{name}] wait: {e}"))?;
    let raw = String::from_utf8_lossy(&out.stdout).into_owned();
    fs::write(cfg.out.join(format!("{name}.json")), &raw).ok();
    if !out.status.success() {
        return Err(format!("[{name}] claude exited with {}", out.status));
    }
    let v: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("[{name}] output is not JSON: {e}"))?;
    if v["is_error"].as_bool().unwrap_or(false) {
        return Err(format!("[{name}] agent reported an error: {}", v["result"]));
    }
    let text = v["result"]
        .as_str()
        .ok_or(format!("[{name}] no result field"))?
        .to_string();
    let session = v["session_id"]
        .as_str()
        .ok_or(format!("[{name}] no session_id field"))?
        .to_string();
    log(&format!(
        "[{name}] done, {} turns, output ~{} tokens",
        v["num_turns"],
        est_tokens(&text)
    ));
    Ok(Out { text, session })
}

/// The job section: skills (system prompt) and the job role (prompt). Checked against its budgets.
fn job_section(cfg: &Cfg, b: &Block) -> Result<(String, String), String> {
    let mut system = Vec::new();
    for k in &b.skills {
        system.push(
            fs::read_to_string(cfg.skill_path(k))
                .map_err(|e| format!("{}: skill {k}: {e}", b.id))?,
        );
    }
    let system = system.join("\n\n");
    let prompt = format!("Job role: {}\nYour input context is on stdin.", cfg.fill(&b.role));
    let role = est_tokens(&prompt);
    if role > cfg.role_budget {
        return Err(format!(
            "ERROR: {}'s job role (~{role} tokens) exceeds the role budget {}",
            b.id, cfg.role_budget
        ));
    }
    let total = est_tokens(&system) + role;
    if total > cfg.job_budget {
        return Err(format!(
            "ERROR: {}'s job role and skills (~{total} tokens) exceed the job budget {}",
            b.id, cfg.job_budget
        ));
    }
    Ok((system, prompt))
}

/// Checks every agent's job section before anything runs, and reports each node's split.
pub fn precheck(cfg: &Cfg, p: &Pipeline) -> Result<(), String> {
    for b in p.blocks.iter().filter(|b| b.kind == Kind::Agent) {
        let (system, prompt) = job_section(cfg, b)?;
        let job = est_tokens(&system) + est_tokens(&prompt);
        log(&format!(
            "{}: job section ~{job} tokens ({:.2}%), input budget {} ({:.2}%), tools: {}",
            b.id,
            cfg.pct(job),
            cfg.budget - job,
            cfg.pct(cfg.budget - job),
            p.tools_of(b).join(", ")
        ));
    }
    Ok(())
}

struct Overflow {
    tokens: usize,
    budget: usize,
}

struct Context {
    system: PathBuf,
    prompt: String,
    input: String,
}

fn system_path(cfg: &Cfg, b: &Block) -> PathBuf {
    cfg.out.join(format!("{}-system.md", b.id))
}

fn build_context(cfg: &Cfg, b: &Block, input: String) -> Result<Result<Context, Overflow>, String> {
    let (system_text, prompt) = job_section(cfg, b)?;
    let system = system_path(cfg, b);
    fs::write(&system, &system_text).map_err(|e| format!("system file: {e}"))?;
    let budget = cfg.budget - (est_tokens(&system_text) + est_tokens(&prompt));
    let mut input = input;
    let mut attempt = 0;
    loop {
        let tokens = est_tokens(&input);
        if tokens <= budget {
            return Ok(Ok(Context { system, prompt, input }));
        }
        if attempt == cfg.compact_tries {
            return Ok(Err(Overflow { tokens, budget }));
        }
        attempt += 1;
        log(&format!(
            "WARNING: context for {} is ~{tokens} tokens, budget {budget}; compaction attempt {attempt}/{}",
            b.id, cfg.compact_tries
        ));
        let prompt = format!(
            "Compress the text on stdin to at most {budget} tokens (about {} characters). \
             Keep every citation and every fact the next agent needs. \
             Output only the compressed text.",
            budget * 4
        );
        let tools: Vec<String> = COMPACT_TOOLS.iter().map(|s| s.to_string()).collect();
        input = agent(cfg, &format!("{}-compact{attempt}", b.id), &prompt, &input, &tools, None, None)?.text;
    }
}

fn context_inputs(b: &Block) -> impl Iterator<Item = &str> {
    b.ports_of(Dir::In, PortType::Context).map(|port| port.name.as_str())
}

/// Runs the pipeline with `cfg.inputs` as its inputs. Ok(what reached each pass block, by pass
/// block id) or Err(message delivered to the fail block).
pub fn run(cfg: &Cfg, p: &Pipeline) -> Result<Vec<(String, String)>, String> {
    let mut errs = validate(p);
    errs.extend(subsystem::check_files(p, Some(&cfg.base)));
    if !errs.is_empty() {
        return Err(format!("pipeline is not valid:\n  {}", errs.join("\n  ")));
    }
    let (ins, outs) = signature::of(p);
    if let Some(missing) = ins.iter().find(|i| !cfg.inputs.contains_key(*i)) {
        return Err(format!("missing input `{missing}`"));
    }
    let mut outputs = run_graph(cfg, p)?;
    outputs.sort_by_key(|(id, _)| outs.iter().position(|o| o == id));
    Ok(outputs)
}

/// Runs a validated pipeline. Each start block hands on `cfg.inputs` of its id.
/// Returns what reached each pass block, by pass block id, in pipeline order.
fn run_graph(cfg: &Cfg, p: &Pipeline) -> Result<Vec<(String, String)>, String> {
    precheck(cfg, p)?;
    let order = order(p)?;

    let mut values: HashMap<(String, String), String> = HashMap::new();
    let mut sessions: HashMap<String, String> = HashMap::new();
    let mut passed: Vec<(String, String)> = Vec::new();

    let input_of = |values: &HashMap<(String, String), String>, b: &Block, port: &str| -> String {
        let (src, sp) = p.source_of(&b.id, port).expect("validated");
        values
            .get(&(src.id.clone(), sp.to_string()))
            .cloned()
            .unwrap_or_default()
    };

    for id in &order {
        let b = p.block(id).expect("ordered blocks exist");
        let out_port = b
            .ports_of(Dir::Out, PortType::Context)
            .next()
            .map(|port| port.name.clone());
        let single = |text: String| out_port.clone().map(|port| (port, text)).into_iter().collect();
        let named_inputs = |values: &HashMap<(String, String), String>| -> Vec<(String, String)> {
            context_inputs(b)
                .map(|port| (port.to_string(), input_of(values, b, port)))
                .collect()
        };
        let result: Result<Vec<(String, String)>, String> = match b.kind {
            Kind::Start => Ok(single(cfg.inputs.get(&b.id).cloned().unwrap_or_default())),
            Kind::Pass => {
                let port = context_inputs(b).next().expect("validated");
                passed.push((b.id.clone(), input_of(&values, b, port)));
                continue;
            }
            Kind::Fail | Kind::Service => continue,
            Kind::Step => run_step(cfg, b).map(single),
            Kind::Agent => run_agent(cfg, p, b, &mut values, &mut sessions).map(single),
            Kind::Function => {
                log(&format!("[{}] running function {}", b.id, b.source));
                let vars = input_vars(cfg);
                let env = function::Env {
                    cache: &cfg.cache,
                    work: &cfg.out.join(format!("{}-io", b.id)),
                    cwd: &cfg.repo,
                    vars: &vars,
                };
                function::run(&env, &function::path(&cfg.base, b), &named_inputs(&values))
            }
            Kind::Subsystem => run_subsystem(cfg, b, named_inputs(&values)),
        };
        match result {
            Ok(outputs) => {
                for (port, text) in outputs {
                    fs::write(cfg.out.join(format!("{}.{port}.md", b.id)), &text).ok();
                    values.insert((b.id.clone(), port), text);
                }
            }
            Err(msg) => {
                let fail = b
                    .ports_of(Dir::Out, PortType::Error)
                    .flat_map(|port| p.lines_from(&b.id, &port.name))
                    .find_map(|l| l.ends().map(|(_, (t, _))| t.to_string()))
                    .unwrap_or_else(|| "fail".into());
                return Err(format!("{} -> {fail}: {msg}", b.id));
            }
        }
    }
    if passed.is_empty() {
        return Err("run ended without reaching a pass block".into());
    }
    Ok(passed)
}

/// Runs a subsystem's inner pipeline: its inputs feed the start blocks of the same name, and
/// its pass blocks become its outputs. Its artifacts go in a folder named after the block.
fn run_subsystem(cfg: &Cfg, b: &Block, inputs: Vec<(String, String)>) -> Result<Vec<(String, String)>, String> {
    let file = subsystem::path(&cfg.base, b);
    let inner = subsystem::load(&file)?;
    log(&format!("[{}] entering subsystem {}", b.id, b.source));
    let mut inner_cfg = cfg.clone();
    inner_cfg.base = subsystem::base_of(&file);
    inner_cfg.out = cfg.out.join(&b.id);
    inner_cfg.inputs = inputs.into_iter().collect();
    fs::create_dir_all(&inner_cfg.out).map_err(|e| format!("out dir: {e}"))?;
    let outputs = run_graph(&inner_cfg, &inner)?;
    log(&format!("[{}] leaving subsystem {}", b.id, b.source));
    Ok(outputs)
}

/// The pipeline's inputs as environment variables for function blocks: input `issue` is
/// `PIPELINE_INPUT_ISSUE`, and `-` in a name becomes `_`.
fn input_vars(cfg: &Cfg) -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = cfg
        .inputs
        .iter()
        .map(|(k, v)| (format!("PIPELINE_INPUT_{}", k.to_uppercase().replace('-', "_")), v.clone()))
        .collect();
    vars.sort();
    vars
}

fn run_step(cfg: &Cfg, b: &Block) -> Result<String, String> {
    let argv: Vec<String> = b.command.iter().map(|a| cfg.fill(a)).collect();
    log(&format!("[{}] running {}", b.id, argv.join(" ")));
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&cfg.repo)
        .output()
        .map_err(|e| format!("cannot start {}: {e}", argv[0]))?;
    if !out.status.success() {
        return Err(format!(
            "{} exited with {}: {}",
            argv.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run_agent(
    cfg: &Cfg,
    p: &Pipeline,
    b: &Block,
    values: &mut HashMap<(String, String), String>,
    sessions: &mut HashMap<String, String>,
) -> Result<String, String> {
    let ports: Vec<&str> = context_inputs(b).collect();
    let mut round = 0;
    let ctx = loop {
        let parts: Vec<(String, String)> = ports
            .iter()
            .map(|port| {
                let (src, sp) = p.source_of(&b.id, port).expect("validated");
                let v = values
                    .get(&(src.id.clone(), sp.to_string()))
                    .cloned()
                    .unwrap_or_default();
                (port.to_string(), v)
            })
            .collect();
        let input = parts
            .iter()
            .map(|(k, v)| format!("# {k}\n{v}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let total = est_tokens(&input);
        let over = match build_context(cfg, b, input)? {
            Ok(ctx) => break ctx,
            Err(over) => over,
        };
        let producer = ports.iter().rev().find_map(|port| {
            let (src, sp) = p.source_of(&b.id, port)?;
            (src.kind == Kind::Agent && sessions.contains_key(&src.id)).then_some((src, sp))
        });
        let Some((src, sp)) = producer else {
            return Err(format!(
                "ERROR: input context for {} failed at compaction (~{} tokens, budget {})",
                b.id, over.tokens, over.budget
            ));
        };
        let key = (src.id.clone(), sp.to_string());
        let others = total - est_tokens(values.get(&key).map(String::as_str).unwrap_or(""));
        let target = over.budget.saturating_sub(others);
        if round == MAX_FEEDBACK || target == 0 {
            return Err(format!(
                "ERROR: {} handoff to {} failed at compaction (~{} tokens, budget {}, after {round} feedback rounds)",
                src.id, b.id, over.tokens, over.budget
            ));
        }
        round += 1;
        log(&format!(
            "[{}->{}] compaction failed (~{} > {}), feeding back to {}",
            src.id, b.id, over.tokens, over.budget, src.id
        ));
        let feedback = format!(
            "Your handoff to the {} agent failed at compaction: it does not fit even after \
             compression. Rewrite your complete output to at most {target} tokens (about {} \
             characters). Keep what the {} agent needs most and drop the rest. \
             Output only the rewritten text.",
            b.id,
            target * 4,
            b.id
        );
        let out = agent(
            cfg,
            &format!("{}-feedback{round}", src.id),
            &feedback,
            "",
            &p.tools_of(src),
            Some(&system_path(cfg, src)),
            Some(&sessions[&src.id]),
        )?;
        fs::write(cfg.out.join(format!("{}.{sp}.md", src.id)), &out.text).ok();
        values.insert(key, out.text);
        sessions.insert(src.id.clone(), out.session);
    };
    let out = agent(
        cfg,
        &b.id,
        &ctx.prompt,
        &ctx.input,
        &p.tools_of(b),
        Some(&ctx.system),
        None,
    )?;
    sessions.insert(b.id.clone(), out.session);
    Ok(out.text)
}
