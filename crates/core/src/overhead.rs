//! How many tokens Claude itself (its system prompt and tool definitions) takes up at the
//! start of an agent call, before any of the pipeline's text.
//!
//! It depends mostly on the tools the agent has, so it is kept per tool set. Earlier runs
//! measured it: each agent call records the real context of its first request, and that minus
//! the estimated size of the pipeline's text is the overhead. Without measurements a default
//! for the kind of tool set is used. `ISSUE2PR_OVERHEAD` overrides all of it with one number.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Read-only agents (Read, Grep, Glob) measured about 6.5k tokens in the first real runs.
pub const READ_ONLY_DEFAULT: usize = 7_000;
/// Agents with Edit, Write or Bash measured about 10k.
pub const WRITE_DEFAULT: usize = 11_000;
/// Measured overhead is raised by this many percent, so that the start check errs on the safe side.
const MARGIN_PCT: usize = 10;
/// Measurements from this many of the newest runs are used.
const RUNS: usize = 20;

const READ_ONLY: &[&str] = &["Read", "Grep", "Glob"];

/// The tool names without their patterns: `Bash(git:*)` is `Bash`. Sorted, without repeats.
pub fn tool_names(tools: &[String]) -> Vec<String> {
    let mut names: Vec<String> = tools
        .iter()
        .map(|t| t.split('(').next().unwrap_or(t).trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn key(tools: &[String]) -> String {
    tool_names(tools).join(",")
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// `ISSUE2PR_OVERHEAD` was set.
    Fixed,
    /// The median of this many measurements, plus the margin.
    Measured(usize),
    /// No measurements for this tool set yet.
    Default,
}

#[derive(Debug, Clone, Default)]
pub struct Overhead {
    fixed: Option<usize>,
    /// Measured overheads by tool set.
    measured: BTreeMap<String, Vec<usize>>,
}

impl Overhead {
    /// One number for every agent.
    pub fn fixed(tokens: usize) -> Self {
        Overhead { fixed: Some(tokens), measured: BTreeMap::new() }
    }

    /// Learns from the `events.jsonl` of the newest runs under `root` (the `ISSUE2PR_OUT` folder).
    pub fn learn(root: &Path) -> Self {
        let mut runs: Vec<(std::time::SystemTime, std::path::PathBuf)> = fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("events.jsonl"))
            .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
            .collect();
        runs.sort_by_key(|r| std::cmp::Reverse(r.0));
        let mut o = Overhead::default();
        for (_, events) in runs.into_iter().take(RUNS) {
            for line in fs::read_to_string(&events).unwrap_or_default().lines() {
                if let Ok(ev) = serde_json::from_str::<Value>(line) {
                    o.add(&ev);
                }
            }
        }
        o
    }

    /// Takes one measurement from an `agent_call` event: its real first-request context minus
    /// the estimated system prompt, prompt and input.
    pub fn add(&mut self, ev: &Value) {
        if ev["event"] != "agent_call" || ev["ok"] != true || ev["resumed"] == true {
            return;
        }
        let (Some(first), Some(tools)) = (ev["first_context"].as_u64(), ev["tools_allowed"].as_array()) else {
            return;
        };
        let est = &ev["est"];
        let text: u64 = ["system", "prompt", "input", "memory"].iter().filter_map(|k| est[*k].as_u64()).sum();
        let Some(real) = first.checked_sub(text).filter(|&r| r > 0) else { return };
        let tools: Vec<String> = tools.iter().filter_map(|t| t.as_str().map(String::from)).collect();
        self.measured.entry(key(&tools)).or_default().push(real as usize);
    }

    /// The overhead to assume for an agent with these tools, and where the number comes from.
    pub fn for_tools(&self, tools: &[String]) -> (usize, Source) {
        if let Some(n) = self.fixed {
            return (n, Source::Fixed);
        }
        if let Some(samples) = self.measured.get(&key(tools)).filter(|s| !s.is_empty()) {
            let mut s = samples.clone();
            s.sort_unstable();
            let median = s[s.len() / 2];
            return ((median * (100 + MARGIN_PCT)).div_ceil(100), Source::Measured(s.len()));
        }
        let read_only = tool_names(tools).iter().all(|t| READ_ONLY.contains(&t.as_str()));
        (if read_only { READ_ONLY_DEFAULT } else { WRITE_DEFAULT }, Source::Default)
    }
}

/// The tokens of the repository's own memory files, which Claude Code loads into every
/// agent's context: `CLAUDE.md`, `.claude/CLAUDE.md` and `CLAUDE.local.md` at the root, with
/// the files they import (`@path`, up to five levels deep). They differ from repository to
/// repository, so they are estimated apart from the overhead, which is learned across them.
pub fn memory_tokens(repo: &Path) -> usize {
    fn add(path: &Path, depth: usize, seen: &mut Vec<std::path::PathBuf>, total: &mut usize) {
        let Ok(path) = path.canonicalize() else { return };
        if depth > 5 || seen.contains(&path) {
            return;
        }
        let Ok(text) = fs::read_to_string(&path) else { return };
        seen.push(path.clone());
        *total += text.chars().count().div_ceil(4);
        let dir = path.parent().unwrap_or(Path::new("."));
        for word in text.split_whitespace() {
            let Some(target) = word.strip_prefix('@').filter(|t| !t.is_empty()) else { continue };
            let target = match target.strip_prefix("~/") {
                Some(rest) => match std::env::var_os("HOME") {
                    Some(home) => Path::new(&home).join(rest),
                    None => continue,
                },
                None => dir.join(target),
            };
            if target.is_file() {
                add(&target, depth + 1, seen, total);
            }
        }
    }
    let (mut seen, mut total) = (Vec::new(), 0);
    for name in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
        add(&repo.join(name), 0, &mut seen, &mut total);
    }
    total
}

impl Overhead {
    /// For `run.json`: the fixed number, or what each tool set gets and from how many measurements.
    pub fn describe(&self) -> Value {
        if let Some(n) = self.fixed {
            return serde_json::json!({ "fixed": n });
        }
        let measured: serde_json::Map<String, Value> = self
            .measured
            .iter()
            .map(|(k, s)| {
                let tools: Vec<String> = k.split(',').map(String::from).collect();
                (k.clone(), serde_json::json!({ "tokens": self.for_tools(&tools).0, "samples": s.len() }))
            })
            .collect();
        serde_json::json!({
            "measured": measured,
            "default_read_only": READ_ONLY_DEFAULT,
            "default_write": WRITE_DEFAULT,
        })
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Source::Fixed => write!(f, "from ISSUE2PR_OVERHEAD"),
            Source::Measured(n) => write!(f, "measured in {n} earlier call(s), +10%"),
            Source::Default => write!(f, "default, no measurements yet"),
        }
    }
}
