//! What a run records about itself, so runs can be analysed afterwards.
//!
//! - `run.log`: every `issue2pr:` log line, as printed on stderr.
//! - `events.jsonl`: one JSON object per event, written as it happens, so a crashed or
//!   stopped run keeps everything up to that point.
//! - `<call>.jsonl`: every message of an agent call (`claude --output-format stream-json`).
//! - `run.json` and a line in `<ISSUE2PR_OUT>/runs.jsonl`: the summary, written by the CLI.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static RUN_LOG: OnceLock<Mutex<File>> = OnceLock::new();

/// Copies every later `log` line into `path` as well.
pub fn log_to(path: &Path) -> Result<(), String> {
    let f = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    RUN_LOG.set(Mutex::new(f)).map_err(|_| "the run log is already open".to_string())
}

/// One `issue2pr:` line on stderr, and in the run log when there is one.
pub fn log(msg: &str) {
    let line = format!("issue2pr: {msg}");
    eprintln!("{line}");
    if let Some(f) = RUN_LOG.get() {
        let _ = writeln!(f.lock().unwrap(), "{line}");
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The event recorder of one run. Clones share it, so subsystems write to the same file.
#[derive(Clone, Default)]
pub struct Telemetry {
    inner: Option<Arc<Mutex<Inner>>>,
}

struct Inner {
    file: File,
    events: Vec<Value>,
}

impl Telemetry {
    /// Records into `<dir>/events.jsonl`.
    pub fn new(dir: &Path) -> Result<Telemetry, String> {
        let path = dir.join("events.jsonl");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Telemetry { inner: Some(Arc::new(Mutex::new(Inner { file, events: Vec::new() }))) })
    }

    /// Records event `kind` with the fields of `fields` (an object), plus `t` and `scope`.
    /// `scope` is the subsystem path ("" at the top level).
    pub fn emit(&self, scope: &str, kind: &str, fields: Value) {
        let Some(inner) = &self.inner else { return };
        let mut m = Map::new();
        m.insert("t".into(), now_ms().into());
        m.insert("event".into(), kind.into());
        m.insert("scope".into(), scope.into());
        if let Value::Object(f) = fields {
            m.extend(f);
        }
        let v = Value::Object(m);
        let mut inner = inner.lock().unwrap();
        let _ = writeln!(inner.file, "{v}");
        inner.events.push(v);
    }

    /// Every event so far.
    pub fn events(&self) -> Vec<Value> {
        self.inner.as_ref().map(|i| i.lock().unwrap().events.clone()).unwrap_or_default()
    }
}

/// What an agent call's message stream says about it.
#[derive(Debug, Default)]
pub struct StreamStats {
    /// Context tokens of each model request, in order: input plus cache creation plus cache read.
    pub contexts: Vec<u64>,
    /// Tool calls by tool name.
    pub tools: BTreeMap<String, u64>,
    /// Tool results that came back as errors.
    pub tool_errors: u64,
    /// The tools and MCP servers the session started with (its `init` message).
    pub available: Vec<String>,
    pub mcp_servers: Vec<String>,
}

/// Reads `claude --output-format stream-json` output: the final `result` message and the
/// stats of the messages before it. A single JSON object (plain `json` output) also works.
pub fn parse_stream(raw: &str) -> Result<(Value, StreamStats), String> {
    let mut stats = StreamStats::default();
    let mut seen = HashSet::new();
    let mut result = None;
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        match v["type"].as_str() {
            Some("assistant") => {
                let msg = &v["message"];
                // One message arrives as several events (one per content block), all with the
                // same id and usage. Count its usage once.
                let id = msg["id"].as_str().unwrap_or_default().to_string();
                if seen.insert(id) {
                    let u = &msg["usage"];
                    let n = |k: &str| u[k].as_u64().unwrap_or(0);
                    if u.is_object() {
                        stats.contexts.push(
                            n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"),
                        );
                    }
                }
                for c in msg["content"].as_array().into_iter().flatten() {
                    if c["type"] == "tool_use" {
                        let name = c["name"].as_str().unwrap_or("?").to_string();
                        *stats.tools.entry(name).or_default() += 1;
                    }
                }
            }
            Some("user") => {
                for c in v["message"]["content"].as_array().into_iter().flatten() {
                    if c["type"] == "tool_result" && c["is_error"] == true {
                        stats.tool_errors += 1;
                    }
                }
            }
            Some("system") if v["subtype"] == "init" => {
                let names = |a: &Value, key: Option<&str>| -> Vec<String> {
                    a.as_array().into_iter().flatten()
                        .filter_map(|t| key.map_or(t.as_str(), |k| t[k].as_str()).map(String::from))
                        .collect()
                };
                stats.available = names(&v["tools"], None);
                stats.mcp_servers = names(&v["mcp_servers"], Some("name"));
            }
            Some("result") => result = Some(v),
            _ => {}
        }
    }
    result.map(|r| (r, stats)).ok_or_else(|| "no result message in the output".to_string())
}

/// The fields of an agent call event taken from its result message and stream stats.
pub fn call_fields(result: &Value, stats: &StreamStats) -> Value {
    let u = &result["usage"];
    json!({
        "turns": result["num_turns"],
        "duration_ms": result["duration_ms"],
        "duration_api_ms": result["duration_api_ms"],
        "is_error": result["is_error"],
        "subtype": result["subtype"],
        "session_id": result["session_id"],
        "usage": {
            "input_tokens": u["input_tokens"],
            "cache_creation_input_tokens": u["cache_creation_input_tokens"],
            "cache_read_input_tokens": u["cache_read_input_tokens"],
            "output_tokens": u["output_tokens"],
        },
        "models": result["modelUsage"].as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()),
        // A list-price figure. On a subscription login nothing is billed per token.
        "list_cost_usd": result["total_cost_usd"],
        "permission_denials": result["permission_denials"].as_array().map_or(0, |a| a.len()),
        "denied": result["permission_denials"].as_array().map(|a| a.iter().map(|d| {
            let input = &d["tool_input"];
            let what = input["command"].as_str().or(input["file_path"].as_str()).unwrap_or_default();
            format!("{}: {}", d["tool_name"].as_str().unwrap_or("?"), what.chars().take(200).collect::<String>())
        }).collect::<Vec<_>>()),
        "requests": stats.contexts.len(),
        "first_context": stats.contexts.first(),
        "peak_context": stats.contexts.iter().max(),
        "contexts": stats.contexts,
        "tools": stats.tools,
        "tool_errors": stats.tool_errors,
        "tools_available": stats.available,
        "mcp_servers": stats.mcp_servers,
    })
}

/// What the run left in the repository: commits and diff since `base`, and test counts when
/// `tests` is set: from `test`, the command and its arguments, or else `cargo test` when the
/// repository is a Cargo project.
pub fn outcome(dir: &Path, base: Option<&str>, tests: bool, test: Option<&[String]>, limit: std::time::Duration, out: &Path) -> Value {
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let mut v = json!({
        "head": git(&["rev-parse", "HEAD"]),
        "branch": git(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
        "dirty_files": git(&["status", "--porcelain"]).map(|s| s.lines().count()),
    });
    if let Some(base) = base {
        let range = format!("{base}..HEAD");
        v["commits"] = git(&["rev-list", "--count", &range]).and_then(|s| s.parse::<u64>().ok()).into();
        if let Some(num) = git(&["diff", "--numstat", base, "HEAD"]) {
            let (mut files, mut add, mut del) = (0u64, 0u64, 0u64);
            for l in num.lines() {
                let mut f = l.split_whitespace();
                files += 1;
                add += f.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                del += f.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            }
            v["diff"] = json!({ "files": files, "additions": add, "deletions": del });
            v["changed"] = git(&["diff", "--name-only", base, "HEAD"])
                .map(|s| s.lines().map(String::from).collect::<Vec<_>>())
                .into();
        }
    }
    let cargo = ["cargo".to_string(), "test".to_string()];
    match test.filter(|t| !t.is_empty()) {
        Some(command) if tests => v["tests"] = run_tests(dir, command, limit, out),
        None if tests && dir.join("Cargo.toml").exists() => v["tests"] = run_tests(dir, &cargo, limit, out),
        _ => {}
    }
    v
}

/// Runs the test command in `dir` and counts passed and failed tests across all test binaries,
/// from cargo's `test result:` lines. `ran` is false when there was none: the tests did not
/// build or start, so the counts say nothing.
fn run_tests(dir: &Path, command: &[String], limit: std::time::Duration, out: &Path) -> Value {
    let shown = command.join(" ");
    log(&format!("[outcome] running {shown} in the result"));
    let start = now_ms();
    let mut cmd = std::process::Command::new(&command[0]);
    // Measure the result as anyone would build it, not with the runner's own settings.
    for (key, _) in std::env::vars().filter(|(k, _)| k.starts_with("ISSUE2PR_")) {
        cmd.env_remove(key);
    }
    cmd.args(&command[1..]).current_dir(dir).env("CARGO_TERM_COLOR", "never");
    match crate::process::run(&mut cmd, None, limit, false, &shown) {
        Ok(o) => {
            let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            fs::write(out.join("outcome-tests.log"), &text).ok();
            let (mut passed, mut failed, mut ignored, mut ran) = (0u64, 0u64, 0u64, false);
            for l in text.lines().filter_map(|l| l.trim().strip_prefix("test result: ")) {
                ran = true;
                for part in l.split(';') {
                    let mut w = part.split_whitespace().rev();
                    let (Some(what), Some(n)) = (w.next(), w.next()) else { continue };
                    let n: u64 = n.parse().unwrap_or(0);
                    match what {
                        "passed" => passed += n,
                        "failed" => failed += n,
                        "ignored" => ignored += n,
                        _ => {}
                    }
                }
            }
            if !ran {
                log(&format!("[outcome] {shown} ran no tests: see outcome-tests.log (ISSUE2PR_OUTCOME_TEST sets the command)"));
            }
            json!({ "ok": o.status.success(), "ran": ran, "passed": passed, "failed": failed, "ignored": ignored,
                    "command": shown, "duration_ms": now_ms() - start, "log": "outcome-tests.log" })
        }
        Err(e) => json!({ "ok": false, "ran": false, "command": shown, "error": e }),
    }
}

/// The `Status:` and `Deviations:` header lines an agent's final report starts with, if any.
pub fn report_header(text: &str) -> Value {
    let field = |key: &str| {
        text.lines().take(10).find_map(|l| {
            let l = l.trim().trim_start_matches(['*', '#', ' ']);
            let (k, v) = l.split_once(':')?;
            (k.trim().trim_end_matches('*').eq_ignore_ascii_case(key)).then(|| v.trim().trim_matches('*').trim().to_string())
        })
    };
    let status = field("status").map(|s| s.to_lowercase());
    let deviations = field("deviations").and_then(|d| d.split_whitespace().next()?.parse::<u64>().ok());
    if status.is_none() && deviations.is_none() {
        return Value::Null;
    }
    json!({ "status": status, "deviations": deviations })
}

/// The first GitHub pull request URL in `text`.
pub fn pr_url(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|w| w.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).trim_end_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|w| w.starts_with("https://github.com/") && w.contains("/pull/"))
        .map(String::from)
}

/// Sums the agent calls and blocks among `events` into a summary.
pub fn summarize(events: &[Value]) -> Value {
    let calls: Vec<&Value> = events.iter().filter(|e| e["event"] == "agent_call").collect();
    let sum = |f: &dyn Fn(&Value) -> Option<u64>| calls.iter().filter_map(|c| f(c)).sum::<u64>();
    let mut by_block: BTreeMap<String, Value> = BTreeMap::new();
    for c in &calls {
        let key = format!("{}{}", c["scope"].as_str().filter(|s| !s.is_empty()).map(|s| format!("{s}/")).unwrap_or_default(), c["block"].as_str().unwrap_or("?"));
        let e = by_block.entry(key).or_insert_with(|| json!({ "calls": 0, "turns": 0, "duration_ms": 0, "peak_context": 0, "permission_denials": 0, "output_tokens": 0 }));
        let add = |e: &mut Value, k: &str, n: u64| e[k] = (e[k].as_u64().unwrap_or(0) + n).into();
        add(e, "calls", 1);
        add(e, "turns", c["turns"].as_u64().unwrap_or(0));
        add(e, "duration_ms", c["wall_ms"].as_u64().unwrap_or(0));
        add(e, "permission_denials", c["permission_denials"].as_u64().unwrap_or(0));
        add(e, "output_tokens", c["usage"]["output_tokens"].as_u64().unwrap_or(0));
        let peak = c["peak_context"].as_u64().unwrap_or(0).max(e["peak_context"].as_u64().unwrap_or(0));
        e["peak_context"] = peak.into();
    }
    let cost: f64 = calls.iter().filter_map(|c| c["list_cost_usd"].as_f64()).sum();
    json!({
        "agent_calls": calls.len(),
        "turns": sum(&|c| c["turns"].as_u64()),
        "agent_ms": sum(&|c| c["wall_ms"].as_u64()),
        "output_tokens": sum(&|c| c["usage"]["output_tokens"].as_u64()),
        "peak_context": calls.iter().filter_map(|c| c["peak_context"].as_u64()).max(),
        // Final-report headers of task calls, by block: status and deviation count.
        "reports": calls.iter().filter(|c| c["call"] == "task" && !c["report"].is_null())
            .map(|c| (c["block"].as_str().unwrap_or("?").to_string(), c["report"].clone()))
            .collect::<Map<String, Value>>(),
        // The report of the last agent that gave one: normally the implementer's.
        "last_report": calls.iter().rev().find(|c| c["call"] == "task" && !c["report"].is_null()).map(|c| {
            let mut r = c["report"].clone();
            r["block"] = c["block"].clone();
            r
        }),
        "permission_denials": sum(&|c| c["permission_denials"].as_u64()),
        "compactions": events.iter().filter(|e| e["event"] == "compaction").count(),
        "feedback_rounds": events.iter().filter(|e| e["event"] == "feedback").count(),
        "list_cost_usd": (cost * 10000.0).round() / 10000.0,
        "agents": by_block,
    })
}

/// Appends `v` as one line to `path`.
pub fn append_line(path: &Path, v: &Value) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{v}").map_err(|e| format!("{}: {e}", path.display()))
}

/// `path` relative to `root`, for artifact references in events.
pub fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_counts_each_message_once_and_finds_the_result() {
        let raw = r#"{"type":"system","subtype":"init","tools":["Read","Bash"],"mcp_servers":[{"name":"x"}]}
{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":3,"cache_creation_input_tokens":100,"cache_read_input_tokens":900},"content":[{"type":"text"}]}}
{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":3,"cache_creation_input_tokens":100,"cache_read_input_tokens":900},"content":[{"type":"tool_use","name":"Read"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","is_error":true}]}}
{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":1,"cache_creation_input_tokens":50,"cache_read_input_tokens":1000},"content":[{"type":"tool_use","name":"Bash"},{"type":"tool_use","name":"Read"}]}}
{"type":"result","result":"done","num_turns":2,"session_id":"s"}"#;
        let (r, s) = parse_stream(raw).unwrap();
        assert_eq!(r["result"], "done");
        assert_eq!(s.contexts, vec![1003, 1051]);
        assert_eq!(s.tools["Read"], 2);
        assert_eq!(s.tools["Bash"], 1);
        assert_eq!(s.tool_errors, 1);
        assert_eq!(s.available, vec!["Read", "Bash"]);
        assert_eq!(s.mcp_servers, vec!["x"]);
    }

    #[test]
    fn plain_json_output_is_a_result() {
        let (r, s) = parse_stream(r#"{"type":"result","result":"x"}"#).unwrap();
        assert_eq!(r["result"], "x");
        assert!(s.contexts.is_empty());
        assert!(parse_stream("not json").is_err());
    }

    #[test]
    fn reads_a_report_header() {
        let r = report_header("Status: Partial\nDeviations: 2\n\n1. **PR**: ...");
        assert_eq!(r, json!({ "status": "partial", "deviations": 2 }));
        let r = report_header("**Status:** done\n**Deviations:** 0");
        assert_eq!(r, json!({ "status": "done", "deviations": 0 }));
        assert_eq!(report_header("I opened the PR."), Value::Null);
    }

    #[test]
    fn finds_a_pr_url() {
        assert_eq!(pr_url("opened https://github.com/a/b/pull/2."), Some("https://github.com/a/b/pull/2".into()));
        assert_eq!(pr_url("https://github.com/a/b/issues/2"), None);
    }
}
