//! Analysis of recorded runs, computed only from what a run folder holds (`run.json`,
//! `events.jsonl`, the agents' `<agent>.jsonl` transcripts and the context files), so it can be
//! rerun over every old run whenever the analysis itself improves.
//!
//! Per run it answers: where the time and the tokens go per agent and per tool call (each call
//! classified as read, edit, build/test, vcs, github, scratch or other, and flagged as waste when
//! it was denied, failed, or repeated work); how context moves between agents (what each saw and
//! sent on, how much of the research the plan used); estimated against real starting context;
//! friction (denials and failures, by cause); and the plan against the outcome. Across runs it
//! lines the runs up, and compares runs whose configuration (prompts and tool sets) changed, or
//! stayed the same, which gives a first idea of the noise between identical runs.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Categories a tool call is put in, in report order.
pub const CATEGORIES: [&str; 8] = ["read", "edit", "build_test", "vcs", "github", "scratch", "subagent", "other"];

/// Milliseconds since the epoch from an RFC 3339 UTC time such as `2026-11-29T19:50:15.041Z`.
pub fn iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut ms = 0;
    if b.get(19) == Some(&b'.') {
        let frac: String = s[20..].chars().take_while(|c| c.is_ascii_digit()).collect();
        let f3: String = format!("{frac:0<3}").chars().take(3).collect();
        ms = f3.parse().ok()?;
    }
    // Howard Hinnant's days-from-civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86400 + hh * 3600 + mm * 60 + ss) * 1000) + ms)
}

/// FNV-1a, for short configuration tags that stay the same across builds.
fn fnv(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    format!("{:06x}", h & 0xff_ffff)
}

/// One tool call in a transcript.
#[derive(Debug, Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub input: Value,
    /// Index of the model request that issued it.
    pub req: usize,
    pub t0: Option<i64>,
    pub t1: Option<i64>,
    pub error: bool,
    pub denied: bool,
    pub text: String,
    /// Context tokens its result added to the next request (estimated, see `attribute`).
    pub ctx_added: f64,
    pub category: &'static str,
    pub waste: Option<&'static str>,
}

impl Call {
    pub fn ms(&self) -> i64 {
        match (self.t0, self.t1) {
            (Some(a), Some(b)) if b >= a => b - a,
            _ => 0,
        }
    }
    pub fn command(&self) -> String {
        let s = self.input["command"]
            .as_str()
            .or(self.input["file_path"].as_str())
            .or(self.input["pattern"].as_str())
            .unwrap_or("");
        s.to_string()
    }
}

/// One model request (several transcript lines share one message id).
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub ctx: u64,
    pub out: u64,
    pub t: Option<i64>,
}

#[derive(Debug, Default)]
pub struct Transcript {
    pub requests: Vec<Request>,
    pub calls: Vec<Call>,
    pub result: Value,
    pub tools: Vec<String>,
    /// The folder the agent worked in.
    pub cwd: String,
    pub start: Option<i64>,
    pub end: Option<i64>,
}

/// Reads a `claude -p --output-format stream-json` transcript.
pub fn parse_transcript(text: &str) -> Transcript {
    let mut t = Transcript::default();
    let mut req_of: HashMap<String, usize> = HashMap::new();
    let mut call_of: HashMap<String, usize> = HashMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let ts = v["timestamp"].as_str().and_then(iso_ms);
        if let Some(ts) = ts {
            t.start = Some(t.start.map_or(ts, |s| s.min(ts)));
            t.end = Some(t.end.map_or(ts, |e| e.max(ts)));
        }
        match v["type"].as_str() {
            Some("system") if v["subtype"] == "init" => {
                t.cwd = v["cwd"].as_str().unwrap_or("").to_string();
                t.tools = v["tools"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
            }
            Some("assistant") => {
                let id = v["message"]["id"].as_str().unwrap_or("").to_string();
                let u = &v["message"]["usage"];
                let ctx = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
                    .iter()
                    .filter_map(|k| u[*k].as_u64())
                    .sum::<u64>();
                let out = u["output_tokens"].as_u64().unwrap_or(0);
                let idx = *req_of.entry(id).or_insert_with(|| {
                    t.requests.push(Request { ctx, out, t: ts });
                    t.requests.len() - 1
                });
                let r = &mut t.requests[idx];
                r.ctx = r.ctx.max(ctx);
                r.out = r.out.max(out);
                for c in v["message"]["content"].as_array().into_iter().flatten() {
                    if c["type"] == "tool_use" {
                        let cid = c["id"].as_str().unwrap_or("").to_string();
                        call_of.insert(cid.clone(), t.calls.len());
                        t.calls.push(Call {
                            id: cid,
                            name: c["name"].as_str().unwrap_or("").to_string(),
                            input: c["input"].clone(),
                            req: idx,
                            t0: ts,
                            t1: None,
                            error: false,
                            denied: false,
                            text: String::new(),
                            ctx_added: 0.0,
                            category: "other",
                            waste: None,
                        });
                    }
                }
            }
            Some("user") => {
                for c in v["message"]["content"].as_array().into_iter().flatten() {
                    if c["type"] != "tool_result" {
                        continue;
                    }
                    let Some(&i) = c["tool_use_id"].as_str().and_then(|id| call_of.get(id)) else { continue };
                    let call = &mut t.calls[i];
                    call.t1 = ts;
                    call.error = c["is_error"].as_bool().unwrap_or(false);
                    call.text = match &c["content"] {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                }
                for m in v["tool_result_meta"].as_array().into_iter().flatten() {
                    if m["permission_decision"]["decision"] == "reject" {
                        if let Some(&i) = m["id"].as_str().and_then(|id| call_of.get(id)) {
                            t.calls[i].denied = true;
                        }
                    }
                }
            }
            Some("result") => t.result = v,
            _ => {}
        }
    }
    attribute(&mut t);
    t
}

/// Spreads each request's context growth (less the model's own output) over the tool results
/// that came back between it and the next request, in proportion to their length.
fn attribute(t: &mut Transcript) {
    for i in 0..t.requests.len().saturating_sub(1) {
        let added = t.requests[i + 1].ctx as i64 - t.requests[i].ctx as i64 - t.requests[i].out as i64;
        let added = added.max(0) as f64;
        let idx: Vec<usize> = (0..t.calls.len()).filter(|&c| t.calls[c].req == i).collect();
        let total: usize = idx.iter().map(|&c| t.calls[c].text.len().max(1)).sum();
        for c in idx {
            t.calls[c].ctx_added = added * t.calls[c].text.len().max(1) as f64 / total.max(1) as f64;
        }
    }
}

fn bash_kind(cmd: &str) -> &'static str {
    let w: Vec<&str> = cmd.split_whitespace().collect();
    let first = w.first().copied().unwrap_or("");
    let second = w.get(1).copied().unwrap_or("");
    match first {
        "cargo" if matches!(second, "test" | "build" | "check" | "clippy" | "run" | "fmt" | "nextest") => "build_test",
        "npm" | "pytest" | "make" | "go" => "build_test",
        "git" if matches!(second, "add" | "commit" | "push" | "checkout" | "switch" | "branch" | "reset" | "stash" | "rebase" | "merge" | "fetch" | "pull" | "restore" | "rm") => "vcs",
        "git" => "read",
        "gh" => "github",
        "cat" | "ls" | "head" | "tail" | "grep" | "rg" | "find" | "wc" | "tree" | "pwd" => "read",
        _ => "other",
    }
}

/// The category of a call, from its tool and input.
pub fn classify(name: &str, input: &Value) -> &'static str {
    classify_in(name, input, "")
}

/// As `classify`, with the folder the agent worked in, so edits there count as edits.
pub fn classify_in(name: &str, input: &Value, cwd: &str) -> &'static str {
    match name {
        "Read" | "Grep" | "Glob" | "LS" => "read",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let p = input["file_path"].as_str().unwrap_or("");
            let in_repo = !p.starts_with('/') || p.contains("/worktree/") || (!cwd.is_empty() && p.starts_with(&format!("{}/", cwd.trim_end_matches('/'))));
            if p.ends_with(".pr-body.md") || !in_repo { "scratch" } else { "edit" }
        }
        "Bash" => bash_kind(input["command"].as_str().unwrap_or("")),
        "Task" | "Agent" => "subagent",
        _ => "other",
    }
}

/// A failure the skills expect, such as `gh pr view` finding no PR before one is opened.
fn expected_failure(c: &Call) -> bool {
    c.name == "Bash" && c.command().starts_with("gh pr view") && c.text.contains("no pull requests found")
}

/// Classifies every call, and flags waste: denied, failed (unless expected), a file read again
/// with the same range and no edit to it in between, or a command run again with no edit in
/// between after it succeeded.
pub fn classify_calls(calls: &mut [Call]) {
    classify_calls_in(calls, "")
}

/// As `classify_calls`, with the folder the agent worked in.
pub fn classify_calls_in(calls: &mut [Call], cwd: &str) {
    let mut edits = 0u32;
    let mut file_edits: HashMap<String, u32> = HashMap::new();
    let mut reads: HashMap<String, u32> = HashMap::new();
    let mut ran: HashMap<String, u32> = HashMap::new();
    for c in calls.iter_mut() {
        c.category = classify_in(&c.name, &c.input, cwd);
        let path = c.input["file_path"].as_str().unwrap_or("").to_string();
        c.waste = if c.denied {
            Some("denied")
        } else if c.error && !expected_failure(c) {
            Some("failed")
        } else if c.name == "Read" {
            let key = format!("{path}@{}:{}", c.input["offset"], c.input["limit"]);
            let edits_now = *file_edits.get(&path).unwrap_or(&0);
            let again = reads.get(&key) == Some(&edits_now);
            reads.insert(key, edits_now);
            again.then_some("re-read")
        } else if c.name == "Bash" {
            let key = c.command();
            let again = ran.get(&key) == Some(&edits);
            ran.insert(key, edits);
            (again && c.category != "github").then_some("repeat")
        } else {
            None
        };
        if c.category == "edit" && !c.error {
            edits += 1;
            *file_edits.entry(path).or_default() += 1;
        }
    }
}

/// Why a call was denied or failed, from its result text.
pub fn cause(c: &Call) -> String {
    let t = c.text.as_str();
    let s = if t.contains("multiple operations") {
        "compound command (&&, ;, |) needs approval"
    } else if t.contains("can't be checked before it runs") {
        "shell variable or substitution"
    } else if t.contains("Newline followed by #") || t.contains("quot") && c.denied {
        "quoting check"
    } else if t.contains("requires approval") {
        "command not allowlisted"
    } else if c.denied {
        "denied (other)"
    } else if t.contains("String to replace not found") || t.contains("has not been read") {
        "edit did not match"
    } else if t.starts_with("Exit code") {
        "command exited non-zero"
    } else {
        "tool error"
    };
    s.to_string()
}

fn short(s: &str, n: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        format!("{}…", one.chars().take(n).collect::<String>())
    }
}

/// Strips the worktree prefix from absolute paths, so commands read alike across runs.
fn tidy_path(s: &str) -> String {
    match s.find("/worktree/") {
        Some(i) => {
            let start = s[..i].rfind([' ', '"', '\'']).map_or(0, |j| j + 1);
            format!("{}{}", &s[..start], &s[i + "/worktree/".len()..])
        }
        None => s.to_string(),
    }
}

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-')
}

fn looks_like_file(p: &str) -> bool {
    let p = p.trim_matches(|c: char| c == '.' || c == '-');
    p.contains('.')
        && p.rsplit('.').next().is_some_and(|ext| (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphabetic()))
        && p.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '.' || c == '/')
}

/// `path:N` and `path:N-M` references in a text, as (file, first, last).
pub fn citations(text: &str) -> Vec<(String, u32, u32)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    for i in 0..chars.len() {
        if chars[i] != ':' || !chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let mut s = i;
        while s > 0 && is_path_char(chars[s - 1]) {
            s -= 1;
        }
        let file: String = chars[s..i].iter().collect();
        if !looks_like_file(&file) {
            continue;
        }
        let (a, rest) = digits(&chars, i + 1);
        let b = if chars.get(rest) == Some(&'-') { digits(&chars, rest + 1).0.unwrap_or(a.unwrap_or(0)) } else { a.unwrap_or(0) };
        if let Some(a) = a {
            out.push((file, a, b.max(a)));
        }
    }
    out
}

fn digits(chars: &[char], from: usize) -> (Option<u32>, usize) {
    let mut e = from;
    while e < chars.len() && chars[e].is_ascii_digit() {
        e += 1;
    }
    (chars[from..e].iter().collect::<String>().parse().ok(), e)
}

/// File paths a text names (in backticks, or as `path:N`).
pub fn files_named(text: &str) -> HashSet<String> {
    let mut out: HashSet<String> = citations(text).into_iter().map(|c| c.0).collect();
    for span in backticks(text) {
        let p = span.split(':').next().unwrap_or("");
        if looks_like_file(p) && !p.contains(' ') && (p.contains('/') || p.ends_with(".md") || p.ends_with(".toml")) {
            out.insert(p.to_string());
        }
    }
    out
}

/// Line references in a plan, as (file, first, last): `path:N` and "line(s) N-M" after the
/// last file the text named.
pub fn plan_refs(text: &str) -> Vec<(String, u32, u32)> {
    let mut out = citations(text);
    for line in text.lines() {
        let mut current: Option<String> = None;
        let words: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',').collect();
        for (i, w) in words.iter().enumerate() {
            let bare = w.trim_matches(|c: char| c == '`' || c == '*' || c == ':' || c == ',');
            if looks_like_file(bare) && (bare.contains('/') || bare.ends_with(".md")) {
                current = Some(bare.to_string());
            }
            if (*w == "line" || *w == "lines") && current.is_some() {
                if let Some(n) = words.get(i + 1) {
                    let n = n.trim_end_matches(|c: char| !c.is_ascii_digit());
                    let mut parts = n.split('-');
                    if let Some(a) = parts.next().and_then(|a| a.parse::<u32>().ok()) {
                        let b = parts.next().and_then(|b| b.parse::<u32>().ok()).unwrap_or(a);
                        out.push((current.clone().unwrap(), a, b.max(a)));
                    }
                }
            }
        }
    }
    out
}

/// Text inside single backticks.
pub fn backticks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut parts = text.split('`');
    parts.next();
    while let (Some(inside), Some(_)) = (parts.next(), parts.next()) {
        if !inside.is_empty() && !inside.contains('\n') {
            out.push(inside.to_string());
        }
    }
    out
}

/// The lines of a markdown section whose heading contains `name`, up to the next heading of
/// the same or a higher level.
pub fn section<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut level = None;
    for line in text.lines() {
        let hashes = line.chars().take_while(|&c| c == '#').count();
        if hashes > 0 && line[hashes..].starts_with(' ') {
            if let Some(l) = level {
                if hashes <= l {
                    break;
                }
            } else if line.to_lowercase().contains(&name.to_lowercase()) {
                level = Some(hashes);
                continue;
            }
        }
        if level.is_some() {
            out.push(line);
        }
    }
    out
}

fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn overlaps(a: &(String, u32, u32), b: &(String, u32, u32)) -> bool {
    let same = a.0 == b.0 || a.0.ends_with(&format!("/{}", b.0)) || b.0.ends_with(&format!("/{}", a.0));
    same && a.1 <= b.2 + 2 && b.1 <= a.2 + 2
}

/// How much of the research the plan used.
fn research_use(research: &str, plan: &str) -> Value {
    let cites = citations(research);
    let refs = plan_refs(plan);
    let used = cites.iter().filter(|c| refs.iter().any(|r| overlaps(c, r))).count();
    let cited_files: HashSet<String> = cites.iter().map(|c| c.0.clone()).collect();
    let plan_files = files_named(plan);
    let files_used = cited_files.iter().filter(|f| plan_files.iter().any(|p| p == *f || p.ends_with(&format!("/{f}")))).count();
    let spans: HashSet<String> = backticks(research).into_iter().filter(|s| s.len() >= 3).collect();
    let spans_used = spans.iter().filter(|s| plan.contains(s.as_str())).count();
    let plan_spans: HashSet<String> = backticks(plan).into_iter().filter(|s| s.len() >= 3).collect();
    let plan_new = plan_spans.iter().filter(|s| !research.contains(s.as_str())).count();
    json!({
        "research_citations": cites.len(),
        "citations_referenced_by_plan": used,
        "cited_files": cited_files.len(),
        "cited_files_in_plan": files_used,
        "research_code_spans": spans.len(),
        "code_spans_in_plan": spans_used,
        "plan_code_spans": plan_spans.len(),
        "plan_code_spans_not_in_research": plan_new,
    })
}

/// Plan against the outcome: files, steps, tests, deviations.
fn plan_vs_outcome(dir: &Path, run: &Value, plan: &str, report: &str) -> Value {
    let all_changed: Vec<String> = run["outcome"]["changed"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    // Generated files (chip glue, bindings) are reported apart, so they don't drown the files
    // an agent wrote by hand.
    let patterns = generated_patterns(dir, run);
    let repo = repo_of(dir, run);
    let head = run["outcome"]["head"].as_str();
    let (generated, changed): (Vec<String>, Vec<String>) = all_changed.into_iter().partition(|f| {
        patterns.iter().any(|p| glob(p, f)) || repo.as_deref().zip(head).is_some_and(|(r, h)| has_generated_header(r, h, f))
    });
    // Files the plan sets out to change: those named on the numbered step lines and on the
    // headings of its test section (other mentions are often "no change to ...").
    let lines: Vec<&str> = [section(plan, "Steps"), section(plan, "Tests")].concat().into_iter().filter(|l| !negated(l)).collect();
    let planned_text = lines.join("\n");
    let planned: HashSet<String> = files_named(&planned_text);
    // Folders and globs the plan names (`src/chips/gen/*.rs`, `tools/glue-gen/`) plan every
    // file under them, so "regenerate with glue-gen" plans its output without naming each file.
    let areas = planned_areas(&planned_text);
    let is_planned = |f: &String| planned.iter().any(|p| p == f) || areas.iter().any(|a| covers(a, f));
    let planned_changed: Vec<&String> = changed.iter().filter(|f| is_planned(f)).collect();
    let unplanned: Vec<&String> = changed.iter().filter(|f| !is_planned(f)).collect();
    // A planned file that was not changed counts only if it is a file of the repository: plans
    // also name placeholders (`<part>.json`), run artifacts and files that live elsewhere.
    let in_repo = |f: &str| match (repo.as_deref(), head) {
        (Some(r), Some(h)) => std::process::Command::new("git").arg("-C").arg(r).args(["cat-file", "-e", &format!("{h}:{f}")]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()),
        _ => !f.contains('*') && !f.contains('<'),
    };
    let mut unchanged: Vec<&String> = planned.iter().filter(|p| !changed.contains(p) && !generated.contains(p) && in_repo(p)).collect();
    unchanged.sort();
    let steps = section(plan, "Steps")
        .iter()
        .filter(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit()) && l.contains(". "))
        .count();
    let mut step_status: BTreeMap<String, u32> = BTreeMap::new();
    let mut in_steps = false;
    for line in report.lines() {
        let low = line.to_lowercase();
        if low.contains("plan steps") {
            in_steps = true;
            continue;
        }
        if in_steps && (low.contains("**deviations") || low.contains("**verification") || low.starts_with("3.")) {
            break;
        }
        if in_steps {
            for s in ["done", "changed", "skipped"] {
                if low.contains(&format!(": {s}")) || low.contains(&format!(" {s},")) || low.contains(&format!("`{s}`")) {
                    *step_status.entry(s.into()).or_default() += 1;
                    break;
                }
            }
        }
    }
    let planned_tests: Vec<String> = section(plan, "Tests")
        .iter()
        .filter_map(|l| {
            let t = l.trim_start().strip_prefix("- `")?;
            let name = t.split('`').next()?;
            (name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') && name.contains('_')).then(|| name.to_string())
        })
        .collect();
    let diff = diff_text(dir, run);
    let tests_found: Option<Vec<&String>> = diff.as_ref().map(|d| planned_tests.iter().filter(|t| d.contains(&format!("fn {t}"))).collect());
    let mut generated_dirs: BTreeMap<String, u32> = BTreeMap::new();
    for f in &generated {
        *generated_dirs.entry(f.rsplit_once('/').map_or(".", |(a, _)| a).to_string()).or_default() += 1;
    }
    let header = crate::telemetry::report_header(report);
    let mut planned_sorted: Vec<String> = planned.iter().cloned().collect();
    planned_sorted.sort();
    json!({
        "changed_files": changed,
        "planned_files": planned_sorted,
        "planned_and_changed": planned_changed,
        "changed_not_planned": unplanned,
        "generated_files": generated.len(),
        "generated_dirs": generated_dirs,
        "planned_not_changed": unchanged,
        "plan_steps": steps,
        "reported_step_status": step_status,
        "reported_status": header["status"],
        "reported_deviations": header["deviations"],
        "planned_tests": planned_tests,
        "planned_tests_in_diff": tests_found,
        "diff_checked": diff.is_some(),
        "tests_passed": run["outcome"]["tests"]["passed"],
        "tests_failed": run["outcome"]["tests"]["failed"],
        "diff": run["outcome"]["diff"],
    })
}

/// The added lines of the run's diff, from the target repository, when it still has the commits.
/// A plan line that says a file stays as it is ("no change to `src/main.rs`").
fn negated(line: &str) -> bool {
    let l = line.to_lowercase();
    ["no change", "unchanged", "stays as", "stay as", "do not change", "don't change", "do not touch", "don't touch", "leave ", "out of scope"].iter().any(|m| l.contains(m))
}

/// Folders (a path ending in `/`, or with no extension in its last part) and globs named in
/// backticks.
pub fn planned_areas(text: &str) -> Vec<String> {
    backticks(text)
        .into_iter()
        .filter(|s| s.contains('/') && !s.contains(' ') && !s.contains('<') && !s.starts_with('-'))
        .filter(|s| {
            let last = s.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            s.contains('*') || s.ends_with('/') || !last.contains('.')
        })
        .map(|s| s.trim_start_matches("./").to_string())
        .collect()
}

/// Whether a planned folder or glob covers `file`.
pub fn covers(area: &str, file: &str) -> bool {
    if area.contains('*') {
        glob(area, file)
    } else {
        file.starts_with(&format!("{}/", area.trim_end_matches('/')))
    }
}

/// The run's target repository, or the factory's `repos/` copy if it has moved there since.
fn repo_of(dir: &Path, run: &Value) -> Option<PathBuf> {
    let repo = PathBuf::from(run["target"]["path"].as_str()?);
    if repo.is_dir() {
        return Some(repo);
    }
    let moved = dir.parent()?.parent()?.join("repos").join(run["repo"].as_str()?);
    moved.is_dir().then_some(moved)
}

/// `ISSUE2PR_GENERATED`: path patterns of generated files (`*` within a folder, `**` across
/// folders), from the environment, else the run's `[repos.NAME]` table or the top level of the
/// factory's `settings.toml`. Lists may be TOML arrays or space- or comma-separated strings.
pub fn generated_patterns(dir: &Path, run: &Value) -> Vec<String> {
    let split = |s: &str| s.split(|c: char| c.is_whitespace() || c == ',').filter(|p| !p.is_empty()).map(String::from).collect::<Vec<_>>();
    let from = |v: &toml::Value| match v {
        toml::Value::String(s) => split(s),
        toml::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    };
    if let Ok(s) = std::env::var("ISSUE2PR_GENERATED") {
        return split(&s);
    }
    let Some(text) = dir.parent().and_then(|r| r.parent()).and_then(|f| fs::read_to_string(f.join("settings.toml")).ok()) else { return Vec::new() };
    let Ok(t) = text.parse::<toml::Table>() else { return Vec::new() };
    let repo = run["repo"].as_str().unwrap_or("");
    t.get("repos").and_then(|r| r.get(repo)).and_then(|r| r.get("ISSUE2PR_GENERATED")).or(t.get("ISSUE2PR_GENERATED")).map(from).unwrap_or_default()
}

/// Whether `path` matches `pattern`: `*` matches within one folder, `**` any number of folders.
pub fn glob(pattern: &str, path: &str) -> bool {
    fn seg(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => seg(&p[1..], s) || (!s.is_empty() && s[0] != b'/' && seg(p, &s[1..])),
            (Some(a), Some(b)) if a == b => seg(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn parts(p: &[&str], s: &[&str]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some(&"**") => parts(&p[1..], s) || (!s.is_empty() && parts(p, &s[1..])),
            Some(x) => !s.is_empty() && seg(x.as_bytes(), s[0].as_bytes()) && parts(&p[1..], &s[1..]),
        }
    }
    let p: Vec<&str> = pattern.trim_start_matches("./").split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    parts(&p, &s)
}

/// Whether the file's first lines at `head` say it is generated ("@generated", "do not edit",
/// "generated by", "auto-generated", "code generated").
fn has_generated_header(repo: &Path, head: &str, path: &str) -> bool {
    let Ok(o) = std::process::Command::new("git").arg("-C").arg(repo).args(["show", &format!("{head}:{path}")]).output() else { return false };
    let text = String::from_utf8_lossy(&o.stdout[..o.stdout.len().min(2000)]).to_lowercase();
    let top: String = text.lines().take(10).collect::<Vec<_>>().join("\n");
    ["@generated", "do not edit", "generated by", "auto-generated", "autogenerated", "code generated"].iter().any(|m| top.contains(m))
}

fn diff_text(dir: &Path, run: &Value) -> Option<String> {
    let repo = repo_of(dir, run)?;
    let base = run["target"]["base_commit"].as_str()?;
    let head = run["outcome"]["head"].as_str()?;
    let o = std::process::Command::new("git").arg("-C").arg(&repo).args(["diff", base, head]).output().ok()?;
    o.status.success().then(|| {
        String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with('+')).collect::<Vec<_>>().join("\n")
    })
}

/// The agents of a run, in pipeline order.
fn agents_of(run: &Value) -> Vec<String> {
    run["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["kind"] == "agent")
        .filter_map(|b| b["block"].as_str().map(String::from))
        .collect()
}

/// Analyses one run folder. `None` when it has no `run.json` (runs from before telemetry).
pub fn analyze_run(dir: &Path) -> Option<Value> {
    let run: Value = serde_json::from_str(&fs::read_to_string(dir.join("run.json")).ok()?).ok()?;
    let events: Vec<Value> = read(dir, "events.jsonl").lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let mut agents = serde_json::Map::new();
    let mut friction = Vec::new();
    let mut tags = serde_json::Map::new();
    let mut reads_by_file: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    for name in agents_of(&run) {
        let call_ev = events.iter().find(|e| e["event"] == "agent_call" && e["name"] == name.as_str() && e["call"] == "task").cloned().unwrap_or(Value::Null);
        let ctx_ev = events.iter().find(|e| e["event"] == "context" && e["block"] == name.as_str()).cloned().unwrap_or(Value::Null);
        let tr = parse_transcript(&read(dir, &format!("{name}.jsonl")));
        let mut calls = tr.calls.clone();
        classify_calls_in(&mut calls, &tr.cwd);
        let wall = run["summary"]["agents"][&name]["duration_ms"].as_i64().or_else(|| Some(tr.end? - tr.start?)).unwrap_or(0);
        let tool_ms: i64 = calls.iter().map(Call::ms).sum();
        // A tool result stays in the context of every later request, so its cost is its size
        // times the requests that follow it: the "carried" tokens, re-read from the cache each time.
        let n_req = tr.requests.len();
        let later = |c: &Call| n_req.saturating_sub(c.req + 1) as f64;
        let carried = |c: &Call| c.ctx_added * later(c);
        for c in &calls {
            let file = match c.name.as_str() {
                "Read" => Some(tidy_path(&c.command())),
                "Bash" if c.command().starts_with("cat ") => Some(tidy_path(c.command().trim_start_matches("cat ").trim())),
                _ => None,
            };
            if let Some(f) = file {
                *reads_by_file.entry(f).or_default().entry(name.clone()).or_default() += c.ctx_added;
            }
        }
        let mut top: Vec<&Call> = calls.iter().collect();
        top.sort_by(|a, b| carried(b).total_cmp(&carried(a)));
        let mut cats = serde_json::Map::new();
        for cat in CATEGORIES {
            let cs: Vec<&Call> = calls.iter().filter(|c| c.category == cat).collect();
            if cs.is_empty() {
                continue;
            }
            cats.insert(cat.into(), json!({
                "calls": cs.len(),
                "ms": cs.iter().map(|c| c.ms()).sum::<i64>(),
                "ctx_tokens": cs.iter().map(|c| c.ctx_added).sum::<f64>().round(),
                "carried_tokens": cs.iter().map(|c| carried(c)).sum::<f64>().round(),
            }));
        }
        let wasted: Vec<&Call> = calls.iter().filter(|c| c.waste.is_some()).collect();
        let mut waste_by: BTreeMap<&str, u32> = BTreeMap::new();
        for c in &wasted {
            *waste_by.entry(c.waste.unwrap()).or_default() += 1;
        }
        for c in &wasted {
            if matches!(c.waste, Some("denied" | "failed")) {
                friction.push(json!({
                    "agent": name,
                    "kind": c.waste,
                    "tool": c.name,
                    "cause": cause(c),
                    "command": short(&tidy_path(&c.command()), 110),
                    "message": short(&tidy_path(&c.text), 140),
                }));
            }
        }
        // What the agent re-read that an earlier agent had already read for it.
        let whole_reads = calls.iter().filter(|c| c.name == "Read" && c.input["offset"].is_null() && c.input["limit"].is_null()).count();
        let ctxs: Vec<u64> = tr.requests.iter().map(|r| r.ctx).collect();
        let first = ctxs.first().copied().or(call_ev["first_context"].as_u64()).unwrap_or(0);
        let peak = ctxs.iter().copied().max().unwrap_or(first);
        let sys = read(dir, &format!("{name}-system.md"));
        let prompt = read(dir, &format!("{name}.prompt.md"));
        let mut tools = tr.tools.clone();
        tools.sort();
        let tag = fnv(&format!("{sys}\n{prompt}\n{}", tools.join(",")));
        tags.insert(name.clone(), json!(tag));
        let parts = json!({ "skill": fnv(&sys), "prompt": fnv(&prompt), "tools": fnv(&tools.join(",")) });
        let input_tokens = ctx_ev["final_tokens"].as_u64().unwrap_or(0);
        let sent: u64 = run["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["block"] == name.as_str())
            .flat_map(|b| b["outputs"].as_object().into_iter().flatten().filter_map(|(_, o)| o["tokens"].as_u64()))
            .sum();
        agents.insert(name.clone(), json!({
            "config": tag,
            "config_parts": parts,
            "tools": tools,
            "wall_ms": wall,
            "api_ms": tr.result["duration_api_ms"].as_i64().or(call_ev["duration_api_ms"].as_i64()),
            "tool_ms": tool_ms,
            "turns": tr.result["num_turns"].as_u64().or(run["summary"]["agents"][&name]["turns"].as_u64()),
            "requests": tr.requests.len(),
            "calls": calls.len(),
            "output_tokens": tr.result["usage"]["output_tokens"].as_u64(),
            "cache_read_tokens": tr.result["usage"]["cache_read_input_tokens"].as_u64(),
            "cost_usd": tr.result["total_cost_usd"].as_f64().or(call_ev["list_cost_usd"].as_f64()),
            "context": {
                "input_tokens": input_tokens,
                "input_parts": ctx_ev["parts"],
                "compacted": ctx_ev["compacted"],
                "first": first,
                "peak": peak,
                "growth": peak.saturating_sub(first),
                "estimated_first": call_ev["est"]["total"],
                "estimate": call_ev["est"],
                "est_vs_real": call_ev["est_vs_real"],
                "sent_on_tokens": sent,
            },
            "categories": cats,
            "waste": {
                "calls": wasted.len(),
                "ms": wasted.iter().map(|c| c.ms()).sum::<i64>(),
                "ctx_tokens": wasted.iter().map(|c| c.ctx_added).sum::<f64>().round(),
                "by_kind": waste_by,
            },
            "whole_file_reads": whole_reads,
            "carried_tokens": calls.iter().map(carried).sum::<f64>().round(),
            "top_carried": top.iter().take(5).map(|c| json!({
                "tool": c.name,
                "command": short(&tidy_path(&c.command()), 80),
                "ctx_tokens": c.ctx_added.round(),
                "later_requests": later(c),
                "carried_tokens": carried(c).round(),
            })).collect::<Vec<_>>(),
            "report": call_ev["report"],
            "timeline": calls.iter().map(|c| json!({
                "req": c.req,
                "tool": c.name,
                "category": c.category,
                "waste": c.waste,
                "ms": c.ms(),
                "ctx_tokens": c.ctx_added.round(),
                "carried_tokens": carried(c).round(),
                "command": short(&tidy_path(&c.command()), 110),
            })).collect::<Vec<_>>(),
        }));
    }
    let research = read(dir, "research.research.md");
    let plan = read(dir, "plan.plan.md");
    let report = read(dir, "implement.out.md");
    // Files the planner opened although the research cites them (its skill says not to).
    let plan_reads: Vec<String> = parse_transcript(&read(dir, "plan.jsonl"))
        .calls
        .iter()
        .filter(|c| c.category_hint() == "read")
        .map(|c| tidy_path(&c.command()))
        .collect();
    let cited: HashSet<String> = citations(&research).into_iter().map(|c| c.0).collect();
    let plan_rereads = plan_reads.iter().filter(|p| cited.iter().any(|f| p.ends_with(f.as_str()))).count();
    let mut flow = research_use(&research, &plan);
    flow["planner_reads"] = json!(plan_reads.len());
    flow["planner_reads_of_cited_files"] = json!(plan_rereads);
    Some(json!({
        "run": run["run"],
        "started": run["started"],
        "result": run["result"],
        "error": run["error"],
        "inputs": run["inputs"],
        "issue_title": serde_json::from_str::<Value>(&read(dir, "fetch-issue.issue.md")).ok().map(|v| v["title"].clone()),
        "duration_ms": run["duration_ms"],
        "cost_usd": run["summary"]["list_cost_usd"],
        "sw_pipeline_commit": run["sw_pipeline"]["commit"],
        "config": tags,
        "agent_order": agents_of(&run),
        "agents": agents,
        "research_use": flow,
        "plan_vs_outcome": plan_vs_outcome(dir, &run, &plan, &report),
        "friction": friction,
        "shared_reads": reads_by_file
            .iter()
            .filter(|(_, by)| by.len() > 1)
            .map(|(f, by)| json!({ "file": f, "agents": by.iter().map(|(k, v)| (k.clone(), json!(v.round()))).collect::<serde_json::Map<_, _>>() }))
            .collect::<Vec<_>>(),
    }))
}

impl Call {
    fn category_hint(&self) -> &'static str {
        classify(&self.name, &self.input)
    }
}

/// Analyses every run folder under `root`, writes `<run>/analysis.json` for each, and returns
/// the analyses (oldest first) and the folders that could not be analysed.
pub fn analyze_all(root: &Path) -> (Vec<Value>, Vec<String>) {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut done = Vec::new();
    let mut skipped = Vec::new();
    for d in dirs {
        match analyze_run(&d) {
            Some(a) => {
                let _ = fs::write(d.join("analysis.json"), serde_json::to_string_pretty(&a).unwrap_or_default());
                done.push(a);
            }
            None => skipped.push(d.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
        }
    }
    done.sort_by_key(|a| a["started"].as_u64().unwrap_or(0));
    (done, skipped)
}

fn secs(ms: Option<i64>) -> String {
    ms.map_or("-".into(), |ms| format!("{:.0}s", ms as f64 / 1000.0))
}

fn kt(n: Option<f64>) -> String {
    n.map_or("-".into(), |n| if n.abs() < 50.0 { "0".into() } else { format!("{:.1}k", n / 1000.0) })
}

fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut s = format!("| {} |\n|{}|\n", header.join(" | "), header.iter().map(|_| "---").collect::<Vec<_>>().join("|"));
    for r in rows {
        s.push_str(&format!("| {} |\n", r.join(" | ")));
    }
    s
}

/// The short name of a run: its issue and the last digits of its id.
fn label(a: &Value) -> String {
    let id = a["run"].as_str().unwrap_or("");
    let tail = &id[id.len().saturating_sub(4)..];
    let inputs = a["inputs"].as_object().map(|m| m.values().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(",")).unwrap_or_default();
    format!("#{inputs}·{tail}")
}

fn ag<'a>(a: &'a Value, name: &str) -> &'a Value {
    &a["agents"][name]
}

/// The cross-run report, in Markdown.
pub fn report(runs: &[Value], skipped: &[String]) -> String {
    let mut out = String::from("# Run analysis\n\n");
    out.push_str(&format!(
        "{} analysed run(s){}. Generated by `issue2pr analyze` from the run folders; rerun it after changing the analysis. \
         With this few runs, every comparison below is anecdotal: identical runs already differ by 2-3x in turns.\n\n",
        runs.len(),
        if skipped.is_empty() { String::new() } else { format!(", {} skipped without run.json ({})", skipped.len(), skipped.join(", ")) }
    ));
    let names: Vec<String> = {
        let mut seen = Vec::new();
        for a in runs {
            for k in a["agent_order"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(String::from)) {
                if !seen.contains(&k) {
                    seen.push(k);
                }
            }
        }
        seen
    };

    out.push_str("## Runs\n\n");
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|a| {
            vec![
                label(a),
                a["issue_title"].as_str().map(|t| short(t, 40)).unwrap_or_default(),
                a["result"].as_str().unwrap_or("?").into(),
                secs(a["duration_ms"].as_i64()),
                names.iter().map(|n| ag(a, n)["turns"].to_string()).collect::<Vec<_>>().join("/"),
                a["cost_usd"].as_f64().map_or("-".into(), |c| format!("${c:.2}")),
                names.iter().map(|n| ag(a, n)["config"].as_str().unwrap_or("-").to_string()).collect::<Vec<_>>().join(" "),
            ]
        })
        .collect();
    out.push_str(&table(&["run", "issue", "result", "time", &format!("turns ({})", names.join("/")), "list cost", "config per agent"], &rows));

    out.push_str("\n## Where time and tokens go\n\nPer agent: wall time, of it in tool calls, and model requests. Context tokens are what tool results added to the next request.\n\n");
    let mut rows = Vec::new();
    for a in runs {
        for n in &names {
            let g = ag(a, n);
            if g.is_null() {
                continue;
            }
            rows.push(vec![
                label(a),
                n.clone(),
                secs(g["wall_ms"].as_i64()),
                secs(g["tool_ms"].as_i64()),
                g["requests"].to_string(),
                g["calls"].to_string(),
                kt(g["context"]["first"].as_f64()),
                kt(g["context"]["peak"].as_f64()),
                kt(g["output_tokens"].as_f64()),
                g["cost_usd"].as_f64().map_or("-".into(), |c| format!("${c:.3}")),
            ]);
        }
    }
    out.push_str(&table(&["run", "agent", "wall", "in tools", "requests", "tool calls", "ctx start", "ctx peak", "output", "cost"], &rows));

    for n in &names {
        let has_calls = runs.iter().any(|a| ag(a, n)["calls"].as_u64().unwrap_or(0) > 0);
        if !has_calls {
            continue;
        }
        out.push_str(&format!("\n### {n}: tool calls by kind (calls / seconds / context tokens added)\n\n"));
        let cats: Vec<&str> = CATEGORIES.iter().copied().filter(|c| runs.iter().any(|a| !ag(a, n)["categories"][*c].is_null())).collect();
        let rows: Vec<Vec<String>> = runs
            .iter()
            .filter(|a| !ag(a, n).is_null())
            .map(|a| {
                let g = ag(a, n);
                let mut r = vec![label(a)];
                for c in &cats {
                    let v = &g["categories"][*c];
                    r.push(if v.is_null() { "-".into() } else { format!("{} / {} / {}", v["calls"], secs(v["ms"].as_i64()), kt(v["ctx_tokens"].as_f64())) });
                }
                let w = &g["waste"];
                let kinds = w["by_kind"].as_object().map(|m| m.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                r.push(format!("{} / {} / {}{}", w["calls"], secs(w["ms"].as_i64()), kt(w["ctx_tokens"].as_f64()), if kinds.is_empty() { String::new() } else { format!(" ({kinds})") }));
                r
            })
            .collect();
        let mut header: Vec<&str> = vec!["run"];
        header.extend(cats.iter());
        header.push("waste");
        out.push_str(&table(&header, &rows));
    }

    out.push_str("\n## Context between agents\n\nWhat each agent was given, started at, and sent on (tokens).\n\n");
    let mut rows = Vec::new();
    for a in runs {
        for n in &names {
            let c = &ag(a, n)["context"];
            if c.is_null() {
                continue;
            }
            let parts = c["input_parts"].as_array().map(|p| p.iter().map(|x| format!("{} {}", x["from"].as_str().unwrap_or("?"), x["tokens"])).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            rows.push(vec![
                label(a),
                n.clone(),
                parts,
                kt(c["first"].as_f64()),
                kt(c["growth"].as_f64()),
                c["sent_on_tokens"].to_string(),
                c["estimated_first"].to_string(),
                c["est_vs_real"].as_f64().map_or("-".into(), |r| format!("{r:.2}")),
            ]);
        }
    }
    out.push_str(&table(&["run", "agent", "input (from tokens)", "ctx start", "growth", "sent on", "estimated start", "est/real"], &rows));
    out.push_str("\nHow much of the research the plan used (citations are `path:line` in the research whose lines the plan refers to; code spans are backticked text found again in the plan):\n\n");
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|a| {
            let f = &a["research_use"];
            vec![
                label(a),
                format!("{}/{}", f["citations_referenced_by_plan"], f["research_citations"]),
                format!("{}/{}", f["cited_files_in_plan"], f["cited_files"]),
                format!("{}/{}", f["code_spans_in_plan"], f["research_code_spans"]),
                format!("{}/{}", f["plan_code_spans_not_in_research"], f["plan_code_spans"]),
                format!("{} ({} of cited files)", f["planner_reads"], f["planner_reads_of_cited_files"]),
            ]
        })
        .collect();
    out.push_str(&table(&["run", "citations used", "cited files in plan", "research spans in plan", "plan spans new", "planner reads"], &rows));

    out.push_str("\n## Context carried\n\nA tool result is re-read from the cache by every later request, so what it costs is its size times the requests after it (carried tokens). This is where skill changes save the most: reading less, later, or in ranges.\n\n");
    let mut rows = Vec::new();
    for a in runs {
        for n in &names {
            let g = ag(a, n);
            if g.is_null() || g["calls"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            let total = g["carried_tokens"].as_f64().unwrap_or(0.0);
            let reads = g["categories"]["read"]["carried_tokens"].as_f64().unwrap_or(0.0);
            let t = &g["top_carried"][0];
            rows.push(vec![
                label(a),
                n.clone(),
                kt(g["cache_read_tokens"].as_f64()),
                kt(Some(total)),
                if total > 0.0 { format!("{:.0}%", reads * 100.0 / total) } else { "-".into() },
                g["whole_file_reads"].to_string(),
                format!("{} `{}` ({} × {})", kt(t["carried_tokens"].as_f64()), t["command"].as_str().unwrap_or("").replace('`', "'"), kt(t["ctx_tokens"].as_f64()), t["later_requests"]),
            ]);
        }
    }
    out.push_str(&table(&["run", "agent", "cache read", "carried", "of it reads", "whole-file reads", "largest (size × later requests)"], &rows));
    out.push_str("\nFiles read by more than one agent (each agent pays for its own read):\n\n");
    let rows: Vec<Vec<String>> = runs
        .iter()
        .filter_map(|a| {
            let s = a["shared_reads"].as_array()?;
            if s.is_empty() {
                return None;
            }
            let three = s.iter().filter(|x| x["agents"].as_object().map_or(0, |m| m.len()) >= 3).count();
            let toks: f64 = s.iter().flat_map(|x| x["agents"].as_object().into_iter().flatten().filter_map(|(_, v)| v.as_f64())).sum();
            Some(vec![label(a), s.len().to_string(), three.to_string(), kt(Some(toks))])
        })
        .collect();
    out.push_str(&table(&["run", "files read by 2+ agents", "by 3 agents", "tokens of those reads"], &rows));

    out.push_str("\n## Friction\n\n");
    let mut by_cause: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for a in runs {
        for f in a["friction"].as_array().into_iter().flatten() {
            by_cause.entry(format!("{} ({})", f["cause"].as_str().unwrap_or("?"), f["kind"].as_str().unwrap_or("?"))).or_default().push(format!(
                "{} {}: `{}`",
                label(a),
                f["agent"].as_str().unwrap_or("?"),
                f["command"].as_str().unwrap_or("").replace('`', "'")
            ));
        }
    }
    if by_cause.is_empty() {
        out.push_str("No denied or failed tool calls.\n");
    }
    for (cause, items) in &by_cause {
        out.push_str(&format!("- **{cause}**: {}\n", items.len()));
        for i in items {
            out.push_str(&format!("  - {i}\n"));
        }
    }

    out.push_str("\n## Plan against outcome\n\n");
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|a| {
            let p = &a["plan_vs_outcome"];
            let list = |v: &Value| v.as_array().map(|x| x.iter().filter_map(|s| s.as_str()).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty()).unwrap_or_else(|| "-".into());
            let steps = p["reported_step_status"].as_object().map(|m| m.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            let tests = match p["planned_tests_in_diff"].as_array() {
                Some(found) => format!("{}/{}", found.len(), p["planned_tests"].as_array().map_or(0, |t| t.len())),
                None => format!("?/{} (diff not available)", p["planned_tests"].as_array().map_or(0, |t| t.len())),
            };
            vec![
                label(a),
                format!("{} {}", p["reported_status"].as_str().unwrap_or("-"), p["reported_deviations"]),
                format!("{} ({})", p["plan_steps"], if steps.is_empty() { "-".into() } else { steps }),
                {
                    let l = list(&p["changed_not_planned"]);
                    match p["generated_files"].as_u64() {
                        Some(n) if n > 0 => format!("{l} (+{n} generated)"),
                        _ => l,
                    }
                },
                list(&p["planned_not_changed"]),
                tests,
                format!("{}/{}", p["tests_passed"], p["tests_passed"].as_u64().unwrap_or(0) + p["tests_failed"].as_u64().unwrap_or(0)),
                format!("+{} -{}", p["diff"]["additions"], p["diff"]["deletions"]),
            ]
        })
        .collect();
    out.push_str(&table(&["run", "status, deviations", "plan steps (reported)", "changed, not planned", "planned, not changed", "planned tests in diff", "tests", "diff"], &rows));

    out.push_str("\n## Before and after\n\nConsecutive runs where an agent's configuration (skill, prompt and tools) changed, and repeats where nothing changed (the noise).\n\n");
    let mut rows = Vec::new();
    for w in runs.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        for n in &names {
            let (x, y) = (ag(a, n), ag(b, n));
            if x.is_null() || y.is_null() || x["config"] == y["config"] {
                continue;
            }
            let what: Vec<&str> = ["skill", "prompt", "tools"].into_iter().filter(|k| x["config_parts"][*k] != y["config_parts"][*k]).collect();
            rows.push(vec![
                format!("{} → {}", label(a), label(b)),
                format!("{n} ({})", what.join(", ")),
                format!("{} → {}", x["turns"], y["turns"]),
                format!("{} → {}", secs(x["wall_ms"].as_i64()), secs(y["wall_ms"].as_i64())),
                format!("{} → {}", kt(x["context"]["first"].as_f64()), kt(y["context"]["first"].as_f64())),
                format!("{} → {}", x["waste"]["calls"], y["waste"]["calls"]),
            ]);
        }
    }
    if rows.is_empty() {
        out.push_str("No configuration changes between consecutive runs.\n");
    } else {
        out.push_str(&table(&["runs", "agent changed", "turns", "wall", "ctx start", "waste calls"], &rows));
    }
    let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for a in runs {
        groups.entry(format!("{}|{}", a["inputs"], a["config"])).or_default().push(a);
    }
    let repeats: Vec<_> = groups.values().filter(|g| g.len() > 1).collect();
    out.push_str("\nRepeats (same inputs, same configuration):\n\n");
    if repeats.is_empty() {
        out.push_str("None yet. Run the same issue again without changes to measure the noise.\n");
    }
    for g in repeats {
        let turns = |n: &str| g.iter().map(|a| ag(a, n)["turns"].to_string()).collect::<Vec<_>>().join(", ");
        out.push_str(&format!(
            "- {}: {}, time {}\n",
            g.iter().map(|a| label(a)).collect::<Vec<_>>().join(", "),
            names.iter().map(|n| format!("{n} turns {}", turns(n))).collect::<Vec<_>>().join("; "),
            g.iter().map(|a| secs(a["duration_ms"].as_i64())).collect::<Vec<_>>().join(", "),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_globs_plan_their_files() {
        let areas = planned_areas("8. **`tools/glue-gen`.** Regenerate `src/chips/gen/*.rs`; see `docs/CHIPS.md` and `src/crc/`.");
        assert!(areas.iter().any(|a| covers(a, "tools/glue-gen/src/emit.rs")));
        assert!(areas.iter().any(|a| covers(a, "src/chips/gen/stm32f401re.rs")));
        assert!(areas.iter().any(|a| covers(a, "src/crc/mod.rs")));
        assert!(!areas.iter().any(|a| covers(a, "docs/CHIPS.md")));
        assert!(negated("No change to `src/main.rs`: it already uses `select`."));
    }

    #[test]
    fn globs_match_folders() {
        assert!(glob("src/chips/gen/*", "src/chips/gen/stm32f429ai.rs"));
        assert!(!glob("src/chips/gen/*", "src/chips/gen/sub/x.rs"));
        assert!(glob("**/gen/**", "src/chips/gen/sub/x.rs"));
        assert!(glob("*.lock", "Cargo.lock"));
        assert!(!glob("src/*.rs", "src/crc/mod.rs"));
    }

    #[test]
    fn parses_times() {
        assert_eq!(iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(iso_ms("2026-11-29T18:58:01.043Z"), Some(1_795_978_681_043));
    }

    #[test]
    fn finds_citations() {
        let c = citations("see `src/lib.rs:7-12` and README.md:4, not 10:30 or http://x:80");
        assert_eq!(c, vec![("src/lib.rs".into(), 7, 12), ("README.md".into(), 4, 4)]);
    }

    #[test]
    fn plan_lines_follow_the_last_file() {
        let r = plan_refs("1. **`src/lib.rs`, `Counts` (lines 7-47)**\n- Update the literal at line 157");
        assert!(r.contains(&("src/lib.rs".into(), 7, 47)));
    }

    #[test]
    fn classifies_and_flags_waste() {
        let mk = |name: &str, input: Value, error: bool, denied: bool, text: &str| Call {
            id: String::new(),
            name: name.into(),
            input,
            req: 0,
            t0: None,
            t1: None,
            error,
            denied,
            text: text.into(),
            ctx_added: 0.0,
            category: "other",
            waste: None,
        };
        let mut calls = vec![
            mk("Read", json!({"file_path": "/r/worktree/src/a.rs"}), false, false, ""),
            mk("Read", json!({"file_path": "/r/worktree/src/a.rs"}), false, false, ""),
            mk("Edit", json!({"file_path": "/r/worktree/src/a.rs"}), false, false, ""),
            mk("Read", json!({"file_path": "/r/worktree/src/a.rs"}), false, false, ""),
            mk("Bash", json!({"command": "cargo test && echo ok"}), true, true, "This Bash command contains multiple operations"),
            mk("Bash", json!({"command": "gh pr view issue-1"}), true, false, "Exit code 1\nno pull requests found for branch"),
            mk("Write", json!({"file_path": "/r/worktree/.pr-body.md"}), false, false, ""),
        ];
        classify_calls(&mut calls);
        let w: Vec<_> = calls.iter().map(|c| c.waste).collect();
        assert_eq!(w, vec![None, Some("re-read"), None, None, Some("denied"), None, None]);
        assert_eq!(calls[4].category, "build_test");
        assert_eq!(calls[6].category, "scratch");
        assert_eq!(cause(&calls[4]), "compound command (&&, ;, |) needs approval");
    }
}
