use crate::function;
use crate::process;
use crate::signature;
use crate::subsystem;
use crate::telemetry::{self, now_ms, Telemetry};
use crate::model::{Block, Dir, Kind, Pipeline, PortType};
use crate::validate::{order, validate};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use serde_json::json;
use std::time::Duration;

const COMPACT_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
const MAX_FEEDBACK: usize = 2;

#[derive(Clone)]
pub struct Cfg {
    pub model: String,
    pub window: usize,
    /// The most of the window that may be filled at the start of a task (ratio × window).
    /// An agent's input budget is this minus Claude's overhead for its tools and its job section.
    pub start_limit: usize,
    pub role_budget: usize,
    pub job_budget: usize,
    pub compact_tries: usize,
    pub repo: PathBuf,
    /// The repo wiki's folder (absolute), or None when the wiki is off.
    pub wiki: Option<PathBuf>,
    pub out: PathBuf,
    pub skills: PathBuf,
    /// Folder of the pipeline file. Function blocks find their code relative to it.
    pub base: PathBuf,
    /// Where compiled function blocks are kept between runs.
    pub cache: PathBuf,
    /// How long one agent call (`claude -p`) may take before it is stopped and the run fails.
    pub agent_timeout: Duration,
    /// How long one step command or function block may take.
    pub step_timeout: Duration,
    /// The pipeline's inputs by name (start block id). They fill `{name}` placeholders.
    pub inputs: HashMap<String, String>,
    /// Tokens assumed for Claude's own system prompt and tools, for the context estimate.
    /// Claude's own share of the context at the start of a call, by tool set.
    pub overhead: crate::overhead::Overhead,
    /// Records the run's events.
    pub tel: Telemetry,
    /// The top-level artifact folder. `out` is below it inside a subsystem.
    pub root: PathBuf,
    /// The subsystem path of this level ("" at the top), as `scope` in events.
    pub scope: String,
    /// Tools added to every agent that can change files (has Edit or Write), from
    /// `ISSUE2PR_REPO_TOOLS`: the target repository's own check commands, such as
    /// `Bash(checks/run.sh:*)`, which the pipeline's services cannot know.
    pub repo_tools: Vec<String>,
}

pub fn est_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

fn log(msg: &str) {
    telemetry::log(msg);
}

impl Cfg {
    /// An agent's tools: its services' tools, plus the repository's tools for an agent that
    /// can change files.
    pub fn tools_of(&self, p: &Pipeline, agent: &Block) -> Vec<String> {
        let mut tools = p.tools_of(agent);
        if tools.iter().any(|t| t == "Edit" || t == "Write") {
            for t in &self.repo_tools {
                if !tools.contains(t) {
                    tools.push(t.clone());
                }
            }
        }
        tools
    }

    fn fill(&self, s: &str) -> String {
        signature::fill(s, &self.inputs)
    }

    fn skill_path(&self, skill: &str) -> PathBuf {
        self.skills.join(skill).join("SKILL.md")
    }

    /// What is left for an agent's input context: the start limit minus Claude's overhead for
    /// these tools and the agent's job section.
    fn input_budget(&self, tools: &[String], job: usize) -> Result<usize, String> {
        let (overhead, _) = self.overhead.for_tools(tools);
        let overhead = overhead + crate::overhead::memory_tokens(&self.repo);
        self.start_limit.checked_sub(overhead + job).filter(|&b| b > 0).ok_or_else(|| {
            format!("ERROR: Claude's overhead (~{overhead}) and the job section (~{job}) fill the start limit {}", self.start_limit)
        })
    }

    fn pct(&self, tokens: usize) -> f64 {
        tokens as f64 * 100.0 / self.window as f64
    }

    fn emit(&self, kind: &str, fields: serde_json::Value) {
        self.tel.emit(&self.scope, kind, fields);
    }

    fn file(&self, name: &str) -> PathBuf {
        self.out.join(name)
    }

    /// An artifact's path relative to the top-level run folder, for events.
    fn rel(&self, name: &str) -> String {
        telemetry::rel(&self.root, &self.file(name))
    }
}

struct Out {
    text: String,
    session: String,
}

/// What kind of agent call: the block's own task, a compaction of its input, or a rewrite
/// of an upstream agent's output after a failed handoff.
#[derive(Clone, Copy)]
enum Call {
    Task,
    Compact,
    Feedback,
}

impl Call {
    fn name(self) -> &'static str {
        match self {
            Call::Task => "task",
            Call::Compact => "compact",
            Call::Feedback => "feedback",
        }
    }
}

/// Runs `claude -p` once. Every message goes to `<name>.jsonl` as it arrives, the result
/// message to `<name>.json`, and the prompt, stdin and result text to `<name>.prompt.md`,
/// `<name>.stdin.md` and `<name>.out.md`. One `agent_call` event sums it up.
#[allow(clippy::too_many_arguments)]
fn agent(
    cfg: &Cfg,
    block: &str,
    call: Call,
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
    fs::write(cfg.file(&format!("{name}.prompt.md")), prompt).ok();
    fs::write(cfg.file(&format!("{name}.stdin.md")), input).ok();
    let system_text = system.and_then(|s| fs::read_to_string(s).ok()).unwrap_or_default();
    let (overhead, overhead_source) = cfg.overhead.for_tools(tools);
    // The repository's CLAUDE.md files, which Claude Code loads on its own.
    let memory = crate::overhead::memory_tokens(&cfg.repo);
    let estimate = overhead + memory + est_tokens(&system_text) + est_tokens(prompt) + est_tokens(input);
    let mut cmd = Command::new("claude");
    // The runner's own settings are not the agent's business, and leak into what it runs: a
    // target that is this tool would run its tests with the runner's skill folder or runs folder.
    for key in ["ISSUE2PR_SKILLS", "ISSUE2PR_OUT", "ISSUE2PR_PIPELINE"] {
        cmd.env_remove(key);
    }
    // Claude Code's scratch files (under $TMPDIR/claude-<uid>/) stay in the run folder.
    let tmp = cfg.root.join("tmp");
    fs::create_dir_all(&tmp).ok();
    cmd.env("TMPDIR", &tmp);
    // And its caches (~/.cache/claude-cli-nodejs/<cwd>, with MCP logs) too.
    cmd.env("XDG_CACHE_HOME", cfg.root.join("cache"));
    cmd.current_dir(&cfg.repo).args([
        "-p",
        prompt,
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        &cfg.model,
    ]);
    if let Some(system) = system {
        cmd.arg("--append-system-prompt-file").arg(system);
    }
    if let Some(session) = resume {
        cmd.args(["--resume", session]);
    }
    // `--allowedTools` only approves tools in advance. `--tools` is what makes the rest
    // unavailable, so an agent has exactly the tools its services grant: without it, a
    // read-only agent can still run read-only shell commands. No MCP servers either.
    cmd.args(["--tools", &base_tools(tools).join(","), "--strict-mcp-config"]);
    cmd.arg("--allowedTools").args(tools);
    otel_env(cfg, &mut cmd, block, name);
    cmd.envs(block_env(cfg, block));
    let start = now_ms();
    let stream = cfg.file(&format!("{name}.jsonl"));
    let base = json!({
        "block": block,
        "call": call.name(),
        "name": name,
        "resumed": resume.is_some(),
        "tools_allowed": tools,
        "est": {
            "overhead": overhead,
            "overhead_source": overhead_source.to_string(),
            "system": est_tokens(&system_text),
            "prompt": est_tokens(prompt),
            "input": est_tokens(input),
            "memory": memory,
            "total": estimate,
        },
        "stream": cfg.rel(&format!("{name}.jsonl")),
    });
    let fail = |msg: String, extra: serde_json::Value| {
        let mut v = base.clone();
        v["ok"] = false.into();
        v["error"] = msg.clone().into();
        v["wall_ms"] = (now_ms() - start).into();
        if let serde_json::Value::Object(m) = extra {
            v.as_object_mut().unwrap().extend(m);
        }
        cfg.emit("agent_call", v);
        msg
    };
    let out = process::run_tee(
        &mut cmd,
        Some(input.as_bytes()),
        cfg.agent_timeout,
        true,
        &format!("[{name}] claude"),
        Some(&stream),
    )
    .map_err(|e| fail(e, json!({})))?;
    let raw = String::from_utf8_lossy(&out.stdout).into_owned();
    let parsed = telemetry::parse_stream(&raw);
    if let Ok((result, _)) = &parsed {
        fs::write(cfg.file(&format!("{name}.json")), serde_json::to_string_pretty(result).unwrap_or_default()).ok();
    }
    let stats = parsed.as_ref().map(|(r, s)| telemetry::call_fields(r, s)).unwrap_or(json!({}));
    if !out.status.success() {
        return Err(fail(format!("[{name}] claude exited with {}", out.status), stats));
    }
    let (v, _) = parsed.map_err(|e| fail(format!("[{name}] {e}"), json!({})))?;
    if v["is_error"].as_bool().unwrap_or(false) {
        return Err(fail(format!("[{name}] agent reported an error: {}", v["result"]), stats));
    }
    let text = v["result"]
        .as_str()
        .ok_or_else(|| fail(format!("[{name}] no result field"), stats.clone()))?
        .to_string();
    let session = v["session_id"]
        .as_str()
        .ok_or_else(|| fail(format!("[{name}] no session_id field"), stats.clone()))?
        .to_string();
    fs::write(cfg.file(&format!("{name}.out.md")), &text).ok();
    let mut ev = base.clone();
    ev["ok"] = true.into();
    ev["wall_ms"] = (now_ms() - start).into();
    ev["output_est_tokens"] = est_tokens(&text).into();
    ev["report"] = telemetry::report_header(&text);
    if let serde_json::Value::Object(m) = stats {
        ev.as_object_mut().unwrap().extend(m);
    }
    let first = ev["first_context"].as_u64();
    if let Some(first) = first.filter(|_| resume.is_none()) {
        // Estimated versus real context at the first request: how good the start check is.
        ev["est_vs_real"] = ((estimate as f64 / first.max(1) as f64 * 100.0).round() / 100.0).into();
    }
    log(&format!(
        "[{name}] done, {} turns, output ~{} tokens{}{}",
        v["num_turns"],
        est_tokens(&text),
        match (first, ev["peak_context"].as_u64()) {
            (Some(f), Some(p)) => format!(", context {f} at start (estimated {estimate}), peak {p}"),
            _ => String::new(),
        },
        match ev["permission_denials"].as_u64() {
            Some(n) if n > 0 => format!(", {n} permission denials"),
            _ => String::new(),
        }
    ));
    if let Some(status) = ev["report"]["status"].as_str() {
        log(&format!("[{name}] reports status {status}, {} deviations from the plan", ev["report"]["deviations"]));
    }
    cfg.emit("agent_call", ev);
    Ok(Out { text, session })
}

/// The built-in tool names of permission rules: `Bash(git:*)` is tool `Bash`.
fn base_tools(tools: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for t in tools {
        let name = t.split('(').next().unwrap_or(t).trim().to_string();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// With `ISSUE2PR_OTEL_ENDPOINT` set, turns on Claude Code's OpenTelemetry export to that
/// OTLP endpoint. When telemetry is on (that way or by `CLAUDE_CODE_ENABLE_TELEMETRY`), every
/// metric and event is tagged with the run, block and call.
fn otel_env(cfg: &Cfg, cmd: &mut Command, block: &str, name: &str) {
    let endpoint = std::env::var("ISSUE2PR_OTEL_ENDPOINT").ok().filter(|e| !e.is_empty());
    if let Some(endpoint) = &endpoint {
        let protocol = std::env::var("ISSUE2PR_OTEL_PROTOCOL").unwrap_or_else(|_| "grpc".into());
        cmd.env("CLAUDE_CODE_ENABLE_TELEMETRY", "1")
            .env("OTEL_METRICS_EXPORTER", "otlp")
            .env("OTEL_LOGS_EXPORTER", "otlp")
            .env("OTEL_EXPORTER_OTLP_PROTOCOL", protocol)
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint);
    }
    let on = endpoint.is_some() || std::env::var("CLAUDE_CODE_ENABLE_TELEMETRY").is_ok_and(|v| v == "1");
    if on {
        let run = cfg.root.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let mut attrs = std::env::var("OTEL_RESOURCE_ATTRIBUTES").unwrap_or_default();
        if !attrs.is_empty() {
            attrs.push(',');
        }
        attrs.push_str(&format!("issue2pr.run={run},issue2pr.block={block},issue2pr.call={name}"));
        if !cfg.scope.is_empty() {
            attrs.push_str(&format!(",issue2pr.scope={}", cfg.scope));
        }
        cmd.env("OTEL_RESOURCE_ATTRIBUTES", attrs);
    }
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

/// A warning for a tool pattern that can never match what it seems to allow: Claude Code's `:*`
/// matches whole words, so `Bash(python3 -I tools/:*)` allows `python3 -I tools/ x` but not
/// `python3 -I tools/check.py`. `Bash(python3 -I tools/*)` is the pattern meant.
pub fn pattern_warning(tool: &str) -> Option<String> {
    let inner = tool.strip_prefix("Bash(")?.strip_suffix(")")?;
    let prefix = inner.strip_suffix(":*")?;
    prefix.ends_with('/').then(|| {
        format!("warning: tool `{tool}` matches only `{prefix}` followed by a space (`:*` is whole words); `Bash({prefix}*)` allows any path under it")
    })
}

/// Checks every agent's job section before anything runs, and reports each node's split.
pub fn precheck(cfg: &Cfg, p: &Pipeline) -> Result<(), String> {
    for b in p.blocks.iter().filter(|b| b.kind == Kind::Agent) {
        for w in cfg.tools_of(p, b).iter().filter_map(|t| pattern_warning(t)) {
            log(&format!("{}: {w}", b.id));
        }
        let (system, prompt) = job_section(cfg, b)?;
        let job = est_tokens(&system) + est_tokens(&prompt);
        let tools = cfg.tools_of(p, b);
        let (overhead, source) = cfg.overhead.for_tools(&tools);
        let input = cfg.input_budget(&tools, job)?;
        log(&format!(
            "{}: Claude ~{overhead} tokens ({source}), job section ~{job} ({:.2}%), input budget {input} ({:.2}%), tools: {}",
            b.id,
            cfg.pct(job),
            cfg.pct(input),
            tools.join(", ")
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

/// Builds an agent's context from `input`, compacting it until it fits. `round` counts the
/// feedback rounds before this attempt. The input before compaction is kept as
/// `<block>.input.raw.md` (`.round<N>` after feedback), and each compaction's result as the
/// `out.md` of its call.
fn build_context(cfg: &Cfg, b: &Block, tools: &[String], input: String, round: usize) -> Result<Result<Context, Overflow>, String> {
    let (system_text, prompt) = job_section(cfg, b)?;
    let system = system_path(cfg, b);
    fs::write(&system, &system_text).map_err(|e| format!("system file: {e}"))?;
    let budget = cfg.input_budget(tools, est_tokens(&system_text) + est_tokens(&prompt))?;
    let tag = if round == 0 { String::new() } else { format!(".round{round}") };
    fs::write(cfg.file(&format!("{}.input{tag}.raw.md", b.id)), &input).ok();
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
        let name = format!("{}{tag}-compact{attempt}", b.id);
        input = agent(cfg, &b.id, Call::Compact, &name, &prompt, &input, &tools, None, None)?.text;
        cfg.emit(
            "compaction",
            json!({
                "block": b.id, "round": round, "attempt": attempt, "budget": budget,
                "before_tokens": tokens, "after_tokens": est_tokens(&input),
                "fits": est_tokens(&input) <= budget,
                "before": cfg.rel(&format!("{name}.stdin.md")), "after": cfg.rel(&format!("{name}.out.md")),
            }),
        );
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
    // The blocks that will run, in order, so a viewer can show the whole pipeline up front.
    let runnable: Vec<serde_json::Value> = order
        .iter()
        .filter_map(|id| p.block(id))
        .filter(|b| !matches!(b.kind, Kind::Start | Kind::Pass | Kind::Fail | Kind::Service))
        .map(|b| json!({ "block": b.id, "kind": b.kind }))
        .collect();
    cfg.emit("graph_start", json!({ "blocks": runnable }));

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
        let started = now_ms();
        if !matches!(b.kind, Kind::Start | Kind::Pass | Kind::Fail | Kind::Service) {
            cfg.emit("block_start", json!({ "block": b.id, "kind": b.kind }));
        }
        let result: Result<Vec<(String, String)>, String> = match b.kind {
            Kind::Start => Ok(single(cfg.inputs.get(&b.id).cloned().unwrap_or_default())),
            Kind::Pass => {
                let port = context_inputs(b).next().expect("validated");
                let text = input_of(&values, b, port);
                cfg.emit("pass", json!({ "block": b.id, "tokens": est_tokens(&text) }));
                passed.push((b.id.clone(), text));
                continue;
            }
            Kind::Fail | Kind::Service => continue,
            Kind::Step => run_step(cfg, b, &named_inputs(&values)).map(single),
            Kind::Agent => run_agent(cfg, p, b, &mut values, &mut sessions).map(single),
            Kind::Function => {
                log(&format!("[{}] running function {}", b.id, b.source));
                let mut vars: Vec<(String, OsString)> =
                    input_vars(cfg).into_iter().map(|(k, v)| (k, v.into())).collect();
                vars.extend(block_env(cfg, &b.id));
                let env = function::Env {
                    cache: &cfg.cache,
                    work: &cfg.out.join(format!("{}-io", b.id)),
                    cwd: &cfg.repo,
                    vars: &vars,
                    timeout: cfg.step_timeout,
                };
                function::run(&env, &function::path(&cfg.base, b), &named_inputs(&values))
            }
            Kind::Subsystem => run_subsystem(cfg, b, named_inputs(&values)),
        };
        let ended = |ok: bool, outputs: serde_json::Value, error: Option<&str>| {
            if b.kind != Kind::Start {
                cfg.emit(
                    "block_end",
                    json!({ "block": b.id, "kind": b.kind, "ok": ok, "ms": now_ms() - started,
                            "outputs": outputs, "error": error }),
                );
            }
        };
        match result {
            Ok(outputs) => {
                let mut sent = serde_json::Map::new();
                for (port, text) in outputs {
                    let file = format!("{}.{port}.md", b.id);
                    fs::write(cfg.file(&file), &text).ok();
                    // Where the package goes downstream.
                    let to: Vec<String> = p
                        .lines_from(&b.id, &port)
                        .filter_map(|l| l.ends().map(|(_, (t, tp))| format!("{t}.{tp}")))
                        .collect();
                    sent.insert(
                        port.clone(),
                        json!({ "tokens": est_tokens(&text), "chars": text.chars().count(), "file": cfg.rel(&file), "to": to }),
                    );
                    values.insert((b.id.clone(), port), text);
                }
                ended(true, sent.into(), None);
            }
            Err(msg) => {
                ended(false, json!({}), Some(&msg));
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
    inner_cfg.scope = if cfg.scope.is_empty() { b.id.clone() } else { format!("{}/{}", cfg.scope, b.id) };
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

/// The variables every block's process gets. PATH starts with the running executable's folder,
/// so that `issue2pr` in a block is the same build as the runner.
fn block_env(cfg: &Cfg, block: &str) -> Vec<(String, OsString)> {
    let wiki = cfg.wiki.as_ref().map_or_else(|| "off".into(), |w| w.clone().into_os_string());
    let run = cfg.root.file_name().unwrap_or_default().to_os_string();
    let mut vars: Vec<(String, OsString)> = vec![
        ("ISSUE2PR_WIKI".into(), wiki),
        ("ISSUE2PR_RUN".into(), run),
        (
            "ISSUE2PR_RUN_DIR".into(),
            std::path::absolute(&cfg.root).unwrap_or_else(|_| cfg.root.clone()).into_os_string(),
        ),
        ("ISSUE2PR_BLOCK".into(), block.into()),
    ];
    // The repository's tools and variables (`ISSUE2PR_BLOCK_ENV`), such as a checker's path.
    let (path_dirs, extra) = extra_env(&std::env::var("ISSUE2PR_BLOCK_ENV").unwrap_or_default());
    let exe = std::env::current_exe().ok();
    let mut first: Vec<PathBuf> = exe.as_deref().and_then(Path::parent).map(Path::to_path_buf).into_iter().collect();
    first.extend(path_dirs);
    if !first.is_empty() {
        let old = std::env::var_os("PATH").filter(|p| !p.is_empty());
        // An empty entry would mean the current folder, so an empty PATH is not split.
        let rest = old.iter().flat_map(std::env::split_paths);
        if let Ok(path) = std::env::join_paths(first.into_iter().chain(rest)) {
            vars.push(("PATH".into(), path));
        }
    }
    vars.extend(extra.into_iter().map(|(k, v)| (k, v.into())));
    vars
}

/// Reads `ISSUE2PR_BLOCK_ENV`: one `NAME=value` per line. `PATH=dir` puts `dir` in front of
/// the PATH instead of replacing it. Returns the PATH folders and the other variables.
pub fn extra_env(text: &str) -> (Vec<PathBuf>, Vec<(String, String)>) {
    let (mut path, mut vars) = (Vec::new(), Vec::new());
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((name, value)) = line.split_once('=') else {
            log(&format!("warning: ISSUE2PR_BLOCK_ENV line `{line}` is not NAME=value, ignored"));
            continue;
        };
        match name.trim() {
            "PATH" => path.extend(std::env::split_paths(value.trim())),
            n => vars.push((n.to_string(), value.trim().to_string())),
        }
    }
    (path, vars)
}

/// `# <port>\n<value>` sections joined by a blank line.
fn sections<'a>(parts: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    parts.map(|(port, value)| format!("# {port}\n{value}")).collect::<Vec<_>>().join("\n\n")
}

/// What a step reads on stdin: nothing, its single input as it is, or one section per input.
fn step_input(inputs: &[(String, String)]) -> Option<String> {
    match inputs {
        [] => None,
        [(_, only)] => Some(only.clone()),
        many => Some(sections(many.iter().map(|(k, v)| (k.as_str(), v.as_str())))),
    }
}

fn run_step(cfg: &Cfg, b: &Block, inputs: &[(String, String)]) -> Result<String, String> {
    let argv: Vec<String> = b.command.iter().map(|a| cfg.fill(a)).collect();
    log(&format!("[{}] running {}", b.id, argv.join(" ")));
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(&cfg.repo);
    cmd.envs(block_env(cfg, &b.id));
    let start = now_ms();
    let input = step_input(inputs);
    let res = process::run(&mut cmd, input.as_deref().map(str::as_bytes), cfg.step_timeout, false, &argv[0]);
    let mut ev = json!({ "block": b.id, "argv": argv, "ms": now_ms() - start });
    let out = match res {
        Ok(out) => out,
        Err(e) => {
            ev["error"] = e.clone().into();
            cfg.emit("step", ev);
            return Err(e);
        }
    };
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !stderr.is_empty() {
        fs::write(cfg.file(&format!("{}.stderr.txt", b.id)), &stderr).ok();
    }
    ev["exit_code"] = out.status.code().into();
    ev["stdout_chars"] = out.stdout.len().into();
    ev["stderr_chars"] = stderr.len().into();
    cfg.emit("step", ev);
    if !out.status.success() {
        return Err(format!("{} exited with {}: {stderr}", argv.join(" "), out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A step that sends its one context input on unchanged.
fn passes_through(b: &Block) -> bool {
    b.kind == Kind::Step
        && (b.command == ["issue2pr", "wiki", "add"] || b.command == ["issue2pr", "adr", "gate"])
        && context_inputs(b).count() == 1
}

/// The block and port whose text reaches `block.port`, followed back through pass-through
/// steps, and the (block, port) outputs of those steps.
#[allow(clippy::type_complexity)]
fn origin_of<'a>(p: &'a Pipeline, block: &str, port: &str) -> Option<(&'a Block, &'a str, Vec<(String, String)>)> {
    let (mut src, mut sp) = p.source_of(block, port)?;
    let mut passed = Vec::new();
    while passes_through(src) {
        passed.push((src.id.clone(), sp.to_string()));
        let input = context_inputs(src).next()?;
        (src, sp) = p.source_of(&src.id, input)?;
    }
    Some((src, sp, passed))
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
        let parts: Vec<(String, String, String)> = ports
            .iter()
            .map(|port| {
                let (src, sp) = p.source_of(&b.id, port).expect("validated");
                let v = values
                    .get(&(src.id.clone(), sp.to_string()))
                    .cloned()
                    .unwrap_or_default();
                (port.to_string(), format!("{}.{sp}", src.id), v)
            })
            .collect();
        let input = sections(parts.iter().map(|(k, _, v)| (k.as_str(), v.as_str())));
        let total = est_tokens(&input);
        let parts_ev: Vec<_> = parts
            .iter()
            .map(|(k, from, v)| json!({ "port": k, "from": from, "tokens": est_tokens(v) }))
            .collect();
        let over = match build_context(cfg, b, &cfg.tools_of(p, b), input, round)? {
            Ok(ctx) => {
                cfg.emit(
                    "context",
                    json!({
                        "block": b.id, "round": round, "parts": parts_ev,
                        "raw_tokens": total, "final_tokens": est_tokens(&ctx.input),
                        "compacted": est_tokens(&ctx.input) != total,
                        "file": cfg.rel(&format!("{}.context.md", b.id)),
                    }),
                );
                break ctx;
            }
            Err(over) => over,
        };
        let producer = ports.iter().rev().find_map(|port| {
            let (src, sp, passed) = origin_of(p, &b.id, port)?;
            (src.kind == Kind::Agent && sessions.contains_key(&src.id)).then_some((src, sp, passed))
        });
        let Some((src, sp, passed)) = producer else {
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
        let before = values.get(&key).cloned().unwrap_or_default();
        // Keep the version the feedback replaces: `<block>.<port>.v<N>.md`, from v0.
        let v0 = cfg.file(&format!("{}.{sp}.v0.md", src.id));
        if !v0.exists() {
            fs::write(&v0, &before).ok();
        }
        let name = format!("{}-feedback{round}", src.id);
        let out = agent(
            cfg,
            &src.id,
            Call::Feedback,
            &name,
            &feedback,
            "",
            &cfg.tools_of(p, src),
            Some(&system_path(cfg, src)),
            Some(&sessions[&src.id]),
        )?;
        fs::write(cfg.file(&format!("{}.{sp}.v{round}.md", src.id)), &out.text).ok();
        fs::write(cfg.file(&format!("{}.{sp}.md", src.id)), &out.text).ok();
        cfg.emit(
            "feedback",
            json!({
                "from": src.id, "port": sp, "to": b.id, "round": round, "target": target,
                "before_tokens": est_tokens(&before), "after_tokens": est_tokens(&out.text),
                "before": cfg.rel(&format!("{}.{sp}.v{}.md", src.id, round - 1)),
                "after": cfg.rel(&format!("{}.{sp}.v{round}.md", src.id)),
            }),
        );
        // The steps in between are not run again: they would send the same text on, trimmed
        // as every step's output is.
        for (block, port) in passed {
            let text = out.text.trim().to_string();
            fs::write(cfg.file(&format!("{block}.{port}.md")), &text).ok();
            values.insert((block, port), text);
        }
        values.insert(key, out.text);
        sessions.insert(src.id.clone(), out.session);
    };
    // Exactly what the agent sees, in one file to read.
    let system_text = fs::read_to_string(&ctx.system).unwrap_or_default();
    fs::write(
        cfg.file(&format!("{}.context.md", b.id)),
        format!(
            "<!-- {} context: ~{} tokens system, ~{} prompt, ~{} input, plus ~{} for Claude itself -->\n\n\
             ## System prompt (appended skills)\n\n{system_text}\n\n## Prompt\n\n{}\n\n## Input (stdin)\n\n{}\n",
            b.id,
            est_tokens(&system_text),
            est_tokens(&ctx.prompt),
            est_tokens(&ctx.input),
            cfg.overhead.for_tools(&cfg.tools_of(p, b)).0,
            ctx.prompt,
            ctx.input
        ),
    )
    .ok();
    let out = agent(
        cfg,
        &b.id,
        Call::Task,
        &b.id,
        &ctx.prompt,
        &ctx.input,
        &cfg.tools_of(p, b),
        Some(&ctx.system),
        None,
    )?;
    sessions.insert(b.id.clone(), out.session);
    Ok(out.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration whose repository and run folder are one new temp folder.
    fn cfg(name: &str) -> Cfg {
        let dir = std::env::temp_dir().join(format!("issue2pr-run-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Cfg {
            model: "sonnet".into(),
            window: 10_000,
            start_limit: 4_000,
            role_budget: 150,
            job_budget: 1_000,
            compact_tries: 1,
            repo: dir.clone(),
            wiki: None,
            out: dir.clone(),
            skills: dir.clone(),
            base: dir.clone(),
            cache: dir.clone(),
            agent_timeout: Duration::from_secs(10),
            step_timeout: Duration::from_secs(10),
            inputs: HashMap::new(),
            overhead: crate::overhead::Overhead::fixed(0),
            tel: Telemetry::new(&dir).unwrap(),
            root: dir,
            scope: String::new(),
            repo_tools: Vec::new(),
        }
    }

    /// Runs `command`, a TOML array, as the step `say`.
    fn step(cfg: &Cfg, command: &str, inputs: &[(&str, &str)]) -> String {
        let toml = format!("[[block]]\nid = \"say\"\nkind = \"step\"\ncommand = {command}\n");
        let p = Pipeline::from_toml(&toml).unwrap();
        let inputs: Vec<(String, String)> = inputs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        run_step(cfg, p.block("say").unwrap(), &inputs).unwrap()
    }

    #[test]
    fn a_step_without_inputs_gets_no_stdin() {
        assert_eq!(step_input(&[]), None);
        assert_eq!(step(&cfg("none"), r#"["cat"]"#, &[]), "");
    }

    #[test]
    fn a_step_gets_a_single_input_as_it_is() {
        assert_eq!(step(&cfg("one"), r#"["cat"]"#, &[("a", "first\nline")]), "first\nline");
    }

    #[test]
    fn a_step_gets_several_inputs_in_sections() {
        let out = step(&cfg("two"), r#"["cat"]"#, &[("a", "first"), ("b", "second")]);
        assert_eq!(out, "# a\nfirst\n\n# b\nsecond");
    }

    #[test]
    fn a_step_gets_the_block_environment() {
        let mut cfg = cfg("env");
        let command = r#"["sh", "-c", 'echo "$ISSUE2PR_WIKI"; echo "$ISSUE2PR_RUN"; echo "$ISSUE2PR_RUN_DIR"; echo "$ISSUE2PR_BLOCK"; echo "${PATH%%:*}"']"#;
        let exe = std::env::current_exe().unwrap();
        let run = cfg.root.file_name().unwrap().to_string_lossy().into_owned();
        // The temp folder is absolute, so the run folder is given as it is.
        let dir = cfg.root.clone();
        assert!(dir.is_absolute() && dir.ends_with(&run));
        let expected = |wiki: &str| format!("{wiki}\n{run}\n{}\nsay\n{}", dir.display(), exe.parent().unwrap().display());
        assert_eq!(step(&cfg, command, &[]), expected("off"));
        cfg.wiki = Some(cfg.root.join("wiki"));
        // The run is named after the top-level folder, also inside a subsystem.
        cfg.out = cfg.root.join("inner");
        assert_eq!(step(&cfg, command, &[]), expected(&cfg.root.join("wiki").display().to_string()));
    }

    #[test]
    fn repository_tools_go_to_agents_that_can_change_files_only() {
        let toml = r#"
[[block]]
id = "reader"
kind = "agent"
ports = [{ name = "repo", dir = "out", type = "transaction" }]
[[block]]
id = "writer"
kind = "agent"
ports = [{ name = "repo", dir = "out", type = "transaction" }]
[[block]]
id = "read"
kind = "service"
tools = ["Read"]
ports = [{ name = "requests", dir = "in", type = "transaction" }]
[[block]]
id = "write"
kind = "service"
tools = ["Edit", "Bash(cargo:*)"]
ports = [{ name = "requests", dir = "in", type = "transaction" }]
[[line]]
from = "reader.repo"
to = "read.requests"
[[line]]
from = "writer.repo"
to = "write.requests"
"#;
        let p = Pipeline::from_toml(toml).unwrap();
        let mut cfg = cfg("repo-tools");
        cfg.repo_tools = vec!["Bash(checks/run.sh:*)".into(), "Bash(cargo:*)".into()];
        assert_eq!(cfg.tools_of(&p, p.block("reader").unwrap()), vec!["Read"]);
        assert_eq!(cfg.tools_of(&p, p.block("writer").unwrap()), vec!["Edit", "Bash(cargo:*)", "Bash(checks/run.sh:*)"]);
    }

    #[test]
    fn a_word_pattern_ending_in_a_slash_is_warned_about() {
        assert!(pattern_warning("Bash(python3 -I tools/:*)").unwrap().contains("Bash(python3 -I tools/*)"));
        assert_eq!(pattern_warning("Bash(python3 -I tools/*)"), None);
        assert_eq!(pattern_warning("Bash(cargo:*)"), None);
        assert_eq!(pattern_warning("Read"), None);
    }

    #[test]
    fn block_env_lines_set_variables_and_put_folders_in_front_of_the_path() {
        let (path, vars) = extra_env("REQTOOL=/opt/reqtool/bin/reqtool\n\nPATH=/opt/reqtool/bin\nnonsense\n");
        assert_eq!(path, vec![PathBuf::from("/opt/reqtool/bin")]);
        assert_eq!(vars, vec![("REQTOOL".to_string(), "/opt/reqtool/bin/reqtool".to_string())]);
    }
}
