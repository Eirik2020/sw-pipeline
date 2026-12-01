//! `issue2pr map run`: maps a repository into the wiki with agents that never compact.
//!
//! The units of `units.tsv` (written by `issue2pr map units`) are ordered leaves first and
//! packed into jobs whose input (the units' code, the wiki facts of their dependencies, the role
//! and the mapper skill) fits the runner's input budget. Each job gets one fresh `claude -p` in a
//! worktree of the repository with its prose files removed. The agent writes one report per unit
//! as it goes; the runner reads the agent's message stream, sends each report through the
//! wiki's `add` at once, and marks the unit in the ledger `map-jobs.tsv`. When the agent's
//! context reaches the stop limit, or Claude Code starts to compact, the agent is killed: the
//! units it did not report go back to the queue, and a unit that alone fills an agent is split.
//! The ledger makes the run resumable.

use crate::process::{self, Ended};
use crate::run::est_tokens;
use crate::telemetry::{self, Telemetry};
use crate::wiki;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const LEDGER: &str = "map-jobs.tsv";
const LEDGER_HEADER: &str = "unit\tstate\tjob\trun\tattempts\tnote";
/// The wiki's `block` column for entries the mapper adds.
pub const BLOCK: &str = "mapper";
/// The job role, the agent's prompt. Everything else is in the skill and on stdin.
pub const ROLE: &str = "Map each unit on stdin into cited wiki facts, one UNIT report at a time, as your mapper skill says.";
/// The read-only tools a mapping agent gets.
pub const TOOLS: &[&str] = &["Read", "Grep", "Glob"];
/// A unit is not split into parts shorter than this many lines.
const MIN_SPLIT_LINES: usize = 10;
/// The note that marks a unit whose last agent was stopped: it next runs alone.
const STOPPED: &str = "stopped";

fn log(msg: &str) {
    telemetry::log(&format!("map: {msg}"));
}

/// One unit of `units.tsv` (see `map::Unit`), or a part of one made by splitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub id: String,
    pub path: String,
    pub first: usize,
    pub last: usize,
    pub kind: String,
    pub tokens: usize,
    pub deps: Vec<String>,
}

impl From<crate::map::Unit> for Unit {
    fn from(u: crate::map::Unit) -> Unit {
        Unit { id: u.id, path: u.path, first: u.first_line, last: u.last_line, kind: u.kind, tokens: u.tokens, deps: u.deps }
    }
}

/// Where a unit is in the mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Waits for a job.
    Queued,
    /// Its job is running (or the run stopped while it was: it is queued again on resume).
    Running,
    /// Reported, with at least one entry in the wiki.
    Done,
    /// Reported as holding nothing worth a fact.
    Empty,
    /// Too big for one agent: replaced by its parts, which have their own rows.
    Split,
    /// Gave up after the most attempts, or too small to split further.
    Failed,
    /// Its file is not in the workspace (a prose file, or gone).
    Skipped,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Queued => "queued",
            State::Running => "running",
            State::Done => "done",
            State::Empty => "empty",
            State::Split => "split",
            State::Failed => "failed",
            State::Skipped => "skipped",
        }
    }

    fn parse(s: &str) -> Option<State> {
        [State::Queued, State::Running, State::Done, State::Empty, State::Split, State::Failed, State::Skipped]
            .into_iter()
            .find(|st| st.as_str() == s)
    }
}

/// One line of the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub unit: String,
    pub state: State,
    /// The last job the unit was in, or empty.
    pub job: String,
    /// The run of that job, or empty.
    pub run: String,
    pub attempts: u32,
    pub note: String,
}

/// `map-jobs.tsv`: the state of every unit, in order.
#[derive(Debug, Default)]
pub struct Ledger {
    pub rows: Vec<Row>,
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

impl Ledger {
    /// Reads the ledger. A missing file is an empty ledger.
    pub fn load(path: &Path) -> Result<Ledger, String> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Ledger::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut lines = text.lines().enumerate();
        match lines.next() {
            None => return Ok(Ledger::default()),
            Some((_, LEDGER_HEADER)) => {}
            Some(_) => return Err(format!("{}:1: the header is not `{}`", path.display(), LEDGER_HEADER.replace('\t', " "))),
        }
        let mut rows = Vec::new();
        for (i, line) in lines.filter(|(_, l)| !l.trim().is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let at = |what: &str| format!("{}:{}: {what}", path.display(), i + 1);
            if f.len() != 6 {
                return Err(at(&format!("{} fields, not 6", f.len())));
            }
            rows.push(Row {
                unit: f[0].into(),
                state: State::parse(f[1]).ok_or_else(|| at(&format!("unknown state `{}`", f[1])))?,
                job: f[2].into(),
                run: f[3].into(),
                attempts: f[4].parse().map_err(|_| at(&format!("attempts `{}` is not a number", f[4])))?,
                note: f[5].into(),
            });
        }
        Ok(Ledger { rows })
    }

    /// Writes the ledger as a whole, so a reader never sees half of it.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut text = String::from(LEDGER_HEADER);
        text.push('\n');
        for r in &self.rows {
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                clean(&r.unit),
                r.state.as_str(),
                clean(&r.job),
                clean(&r.run),
                r.attempts,
                clean(&r.note)
            ));
        }
        let tmp = path.with_extension("tsv.tmp");
        fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn get(&self, unit: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.unit == unit)
    }

    fn get_mut(&mut self, unit: &str) -> Option<&mut Row> {
        self.rows.iter_mut().find(|r| r.unit == unit)
    }

    fn set(&mut self, unit: &str, state: State, note: &str) {
        if let Some(r) = self.get_mut(unit) {
            r.state = state;
            r.note = note.to_string();
        }
    }

    /// Adds every unit without a row as queued, and queues again the units whose run ended
    /// while they were running.
    pub fn sync(&mut self, units: &[Unit]) {
        let known: HashSet<String> = self.rows.iter().map(|r| r.unit.clone()).collect();
        for u in units.iter().filter(|u| !known.contains(&u.id)) {
            self.rows.push(Row { unit: u.id.clone(), state: State::Queued, job: String::new(), run: String::new(), attempts: 0, note: String::new() });
        }
        for r in self.rows.iter_mut().filter(|r| r.state == State::Running) {
            r.state = State::Queued;
            r.note = "interrupted".into();
        }
    }

    /// Queues again, with fresh attempts, the units in `paths` (files changed since a commit).
    /// Parts made by splitting are dropped and their parents queued, so they split anew.
    pub fn requeue_paths(&mut self, units: &[Unit], paths: &HashSet<String>) -> usize {
        let changed: HashSet<&str> = units.iter().filter(|u| paths.contains(&u.path)).map(|u| u.id.as_str()).collect();
        let known: HashSet<&str> = units.iter().map(|u| u.id.as_str()).collect();
        self.rows.retain(|r| known.contains(r.unit.as_str()) || !chunk_path(&r.unit).is_some_and(|p| paths.contains(p)));
        let mut n = 0;
        for r in self.rows.iter_mut().filter(|r| changed.contains(r.unit.as_str())) {
            r.state = State::Queued;
            r.attempts = 0;
            r.note = "changed".into();
            n += 1;
        }
        n
    }

    /// The number the next job gets: one more than the highest `job-N` in the ledger.
    fn next_job(&self) -> usize {
        self.rows.iter().filter_map(|r| r.job.strip_prefix("job-")?.parse::<usize>().ok()).max().unwrap_or(0) + 1
    }

    pub fn counts(&self) -> Vec<(&'static str, usize)> {
        let mut c: Vec<(&'static str, usize)> = Vec::new();
        for r in &self.rows {
            match c.iter_mut().find(|(s, _)| *s == r.state.as_str()) {
                Some((_, n)) => *n += 1,
                None => c.push((r.state.as_str(), 1)),
            }
        }
        c
    }
}

/// The path of a line-chunk id `path#L<a>-<b>`.
fn chunk_path(id: &str) -> Option<&str> {
    chunk_range(id).map(|(p, _, _)| p)
}

fn chunk_range(id: &str) -> Option<(&str, usize, usize)> {
    let (path, range) = id.rsplit_once("#L")?;
    let (a, b) = range.split_once('-')?;
    Some((path, a.parse().ok()?, b.parse().ok()?))
}

/// The units of `units.tsv` plus the parts the ledger holds from earlier splits. A part takes
/// the dependencies of the unit it was cut from: the split unit with its path whose lines hold it.
fn universe(units: &[Unit], ledger: &Ledger) -> Vec<Unit> {
    let known: HashSet<&str> = units.iter().map(|u| u.id.as_str()).collect();
    let mut all = units.to_vec();
    for r in ledger.rows.iter().filter(|r| !known.contains(r.unit.as_str())) {
        let Some((path, first, last)) = chunk_range(&r.unit) else { continue };
        let parent = all
            .iter()
            .filter(|u| u.path == path && u.first <= first && u.last >= last && u.id != r.unit)
            .min_by_key(|u| u.last - u.first);
        let deps = parent.map(|p| p.deps.clone()).unwrap_or_default();
        let tokens = parent.map_or(0, |p| p.tokens * (last + 1 - first) / (p.last + 1 - p.first).max(1));
        all.push(Unit { id: r.unit.clone(), path: path.into(), first, last, kind: "chunk".into(), tokens, deps });
    }
    all
}

/// Indices of `units` with every unit after the units it depends on (dependencies outside
/// the list do not count). A cycle is broken at its first unit in list order.
pub fn leaves_first(units: &[Unit]) -> Vec<usize> {
    let index: HashMap<&str, usize> = units.iter().enumerate().map(|(i, u)| (u.id.as_str(), i)).collect();
    let mut waiting = vec![0usize; units.len()];
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); units.len()];
    for (i, u) in units.iter().enumerate() {
        let deps: BTreeSet<usize> = u.deps.iter().filter_map(|d| index.get(d.as_str()).copied()).filter(|&d| d != i).collect();
        waiting[i] = deps.len();
        for d in deps {
            users[d].push(i);
        }
    }
    let mut ready: BTreeSet<usize> = (0..units.len()).filter(|&i| waiting[i] == 0).collect();
    let mut left: BTreeSet<usize> = (0..units.len()).collect();
    let mut order = Vec::with_capacity(units.len());
    while let Some(&first) = left.iter().next() {
        let i = ready.pop_first().unwrap_or(first);
        if !left.remove(&i) {
            continue;
        }
        order.push(i);
        for &u in &users[i] {
            waiting[u] = waiting[u].saturating_sub(1);
            if waiting[u] == 0 && left.contains(&u) {
                ready.insert(u);
            }
        }
    }
    order
}

/// `u` cut into `parts` pieces of about equal lines, none shorter than the minimum. Empty
/// when it is too short to split.
pub fn split(u: &Unit, parts: usize) -> Vec<Unit> {
    let lines = u.last + 1 - u.first;
    let parts = parts.max(2).min(lines / MIN_SPLIT_LINES);
    if parts < 2 {
        return vec![];
    }
    let base = u.path.as_str();
    (0..parts)
        .map(|k| {
            let first = u.first + lines * k / parts;
            let last = u.first + lines * (k + 1) / parts - 1;
            Unit {
                id: format!("{base}#L{first}-{last}"),
                path: u.path.clone(),
                first,
                last,
                kind: "chunk".into(),
                tokens: u.tokens / parts,
                deps: u.deps.clone(),
            }
        })
        .collect()
}

/// A unit's code as the agent sees it: its lines, numbered like the Read tool numbers them.
/// None when the file is not in the workspace.
fn render(ws: &Path, u: &Unit) -> Option<String> {
    let text = fs::read(ws.join(&u.path)).ok()?;
    let text = String::from_utf8_lossy(&text);
    let mut out = format!("## UNIT {}\n{} `{}` lines {}-{}\n\n```\n", u.id, u.kind, u.path, u.first, u.last);
    for (n, line) in text.lines().enumerate().skip(u.first - 1).take(u.last + 1 - u.first) {
        out.push_str(&format!("{:>6}\t{line}\n", n + 1));
    }
    out.push_str("```\n");
    Some(out)
}

/// The wiki facts about a unit's code, as cited bullets.
fn facts(entries: &[wiki::Entry], u: &Unit) -> String {
    let mut out = String::new();
    for e in entries.iter().filter(|e| e.path == u.path && e.line >= u.first && e.line <= u.last) {
        let at = if e.lines > 1 { format!("{}-{}", e.line, e.line + e.lines - 1) } else { e.line.to_string() };
        out.push_str(&format!("- `{}:{at}`: {}\n", e.path, e.claim));
        for s in e.snippet.lines() {
            out.push_str(&format!("    `{s}`\n"));
        }
    }
    out
}

/// A unit ready for packing.
#[derive(Debug, Clone)]
pub struct Planned {
    pub unit: Unit,
    pub code: String,
    /// Its last agent was stopped, so it runs alone.
    pub alone: bool,
}

/// A job: units whose input fits the budget.
#[derive(Debug, Default)]
pub struct Job {
    pub units: Vec<Planned>,
    /// The dependencies (outside the job) whose facts go along.
    pub deps: Vec<String>,
    pub facts: String,
    pub tokens: usize,
}

impl Job {
    /// The agent's stdin.
    pub fn input(&self) -> String {
        let ids: Vec<&str> = self.units.iter().map(|p| p.unit.id.as_str()).collect();
        let mut s = format!("# Units to map ({})\n\n{}\n\n", ids.len(), ids.iter().map(|i| format!("- {i}")).collect::<Vec<_>>().join("\n"));
        if !self.facts.is_empty() {
            s.push_str("# Known facts about their dependencies\n\nFrom the wiki, checked against the code. Lean on them; do not map those units again.\n\n");
            s.push_str(&self.facts);
            s.push('\n');
        }
        s.push_str("# Code\n\n");
        for p in &self.units {
            s.push_str(&p.code);
            s.push('\n');
        }
        s
    }
}

/// What packing gave: jobs in order, and units too big for any job on their own.
#[derive(Debug, Default)]
pub struct Packing {
    pub jobs: Vec<Job>,
    pub oversize: Vec<(Unit, usize)>,
}

/// Packs `units` (in order) into jobs of at most `budget` tokens of input: their code plus
/// the facts of the dependencies outside the job, which `facts_of` gives by unit id. Facts that
/// do not fit are left out; code never is. `fixed` is the input's own framing.
pub fn pack(units: Vec<Planned>, budget: usize, facts_of: &dyn Fn(&str) -> String) -> Packing {
    const FIXED: usize = 60;
    let mut out = Packing::default();
    let mut job = Job { tokens: FIXED, ..Job::default() };
    let close = |job: &mut Job, out: &mut Packing| {
        if !job.units.is_empty() {
            out.jobs.push(std::mem::replace(job, Job { tokens: FIXED, ..Job::default() }));
        }
    };
    for p in units {
        let code = est_tokens(&p.code) + est_tokens(&p.unit.id) + 2;
        if FIXED + code > budget {
            out.oversize.push((p.unit, FIXED + code));
            continue;
        }
        let fits = |job: &Job| -> Option<(usize, Vec<(String, String)>)> {
            let mut cost = code;
            let mut extra = Vec::new();
            for d in &p.unit.deps {
                if job.deps.contains(d) || job.units.iter().any(|q| &q.unit.id == d) || extra.iter().any(|(x, _)| x == d) {
                    continue;
                }
                let f = facts_of(d);
                if f.is_empty() {
                    continue;
                }
                extra.push((d.clone(), f));
            }
            if job.tokens + cost > budget {
                return None;
            }
            // Facts go in while they fit.
            extra.retain(|(_, f)| {
                let t = est_tokens(f);
                if job.tokens + cost + t <= budget {
                    cost += t;
                    true
                } else {
                    false
                }
            });
            Some((cost, extra))
        };
        if p.alone || job.units.first().is_some_and(|q| q.alone) {
            close(&mut job, &mut out);
        }
        let (cost, extra) = match fits(&job) {
            Some(f) => f,
            None => {
                close(&mut job, &mut out);
                fits(&job).expect("a unit within the budget fits an empty job")
            }
        };
        job.tokens += cost;
        for (d, f) in extra {
            job.deps.push(d);
            job.facts.push_str(&f);
        }
        job.units.push(p);
    }
    close(&mut job, &mut out);
    out
}

/// One report of a unit in the agent's text: `UNIT <id>` and the lines up to the next one.
#[derive(Debug, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub body: String,
}

fn unit_line(line: &str) -> Option<String> {
    let t = line.trim().trim_start_matches('#').trim().trim_matches('*').trim();
    let id = t.strip_prefix("UNIT ")?.trim().trim_matches('`').trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// The unit reports in a piece of the agent's text.
pub fn sections(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    for line in text.lines() {
        if let Some(id) = unit_line(line) {
            out.push(Section { id, body: String::new() });
        } else if let Some(s) = out.last_mut() {
            s.body.push_str(line);
            s.body.push('\n');
        }
    }
    out
}

/// Whether a report says the unit holds nothing worth a fact: a line `none` or `none: why`.
fn says_none(body: &str) -> Option<String> {
    body.lines().find_map(|l| {
        let t = l.trim().trim_start_matches("- ").trim();
        let rest = t.strip_prefix("none").or_else(|| t.strip_prefix("NONE")).or_else(|| t.strip_prefix("None"))?;
        (rest.is_empty() || rest.starts_with(':')).then(|| rest.trim_start_matches(':').trim().to_string())
    })
}

/// Why an agent was stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// Its context reached the stop limit.
    Context(u64),
    /// Claude Code began to compact.
    Compaction,
}

/// Reads an agent's `stream-json` messages as they arrive.
#[derive(Debug, Default)]
pub struct Watch {
    pub limit: u64,
    pub contexts: Vec<u64>,
    pub stop: Option<Stop>,
    pub result: Option<Value>,
    seen: HashSet<String>,
    texts: HashSet<String>,
}

impl Watch {
    pub fn new(limit: u64) -> Watch {
        Watch { limit, ..Watch::default() }
    }

    /// Takes one line of the stream. Returns the new text it carries, and sets `stop` when the
    /// agent must be stopped.
    pub fn line(&mut self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return vec![] };
        let mut texts = Vec::new();
        match v["type"].as_str() {
            Some("assistant") => {
                let msg = &v["message"];
                for c in msg["content"].as_array().into_iter().flatten() {
                    if c["type"] == "text" {
                        if let Some(t) = c["text"].as_str().filter(|t| self.texts.insert(t.to_string())) {
                            texts.push(t.to_string());
                        }
                    }
                }
                let id = msg["id"].as_str().unwrap_or_default().to_string();
                let u = &msg["usage"];
                if u.is_object() && self.seen.insert(id) {
                    let n = |k: &str| u[k].as_u64().unwrap_or(0);
                    let ctx = n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens") + n("output_tokens");
                    self.contexts.push(ctx);
                    if ctx >= self.limit {
                        self.stop.get_or_insert(Stop::Context(ctx));
                    }
                }
            }
            Some("system") => {
                let sub = v["subtype"].as_str().unwrap_or_default();
                if sub.contains("compact") || v["status"].as_str().is_some_and(|s| s.contains("compact")) {
                    self.stop.get_or_insert(Stop::Compaction);
                }
            }
            Some("result") => {
                // Its text repeats the last message: only what is new counts.
                if let Some(t) = v["result"].as_str().filter(|t| self.texts.insert(t.to_string())) {
                    texts.push(t.to_string());
                }
                self.result = Some(v);
            }
            _ => {}
        }
        texts
    }
}

/// Removes the files mapping agents must not read (`map::is_prose`: prose, docs, licences).
/// Returns how many files and folders.
pub fn scrub(ws: &Path) -> Result<usize, String> {
    let mut n = 0;
    let mut dirs = vec![ws.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_lowercase();
            if path.is_dir() {
                if name == ".git" {
                    continue;
                }
                if matches!(name.as_str(), "docs" | "doc") {
                    fs::remove_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                    n += 1;
                } else {
                    dirs.push(path);
                }
            } else if path.strip_prefix(ws).is_ok_and(|rel| crate::map::is_prose(&rel.to_string_lossy())) {
                fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                n += 1;
            }
        }
    }
    Ok(n)
}

/// Blanks the whole-line comments of the code files under `ws`, keeping every line in its
/// place, so the agent maps what the code does and not what its comments claim.
pub fn blank_comments(ws: &Path) -> Result<usize, String> {
    let mut n = 0;
    let mut dirs = vec![ws.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
            let path = e.path();
            if path.is_dir() {
                if e.file_name() != ".git" {
                    dirs.push(path);
                }
                continue;
            }
            let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            let style = match ext.as_str() {
                "rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "cxx" | "js" | "jsx" | "ts" | "tsx" | "go" | "java" | "kt" | "swift" | "cs" | "scala" | "zig" => Style::Slash,
                "py" | "sh" | "bash" | "toml" | "yaml" | "yml" | "rb" | "pl" | "cmake" | "r" => Style::Hash,
                _ => continue,
            };
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let blanked = blank(&text, style);
            if blanked != text {
                fs::write(&path, blanked).map_err(|e| format!("{}: {e}", path.display()))?;
                n += 1;
            }
        }
    }
    Ok(n)
}

#[derive(Clone, Copy)]
enum Style {
    Slash,
    Hash,
}

fn blank(text: &str, style: Style) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_block = false;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let body = line.trim_end_matches(['\n', '\r']);
        let end = &line[body.len()..];
        let t = body.trim_start();
        let comment = match style {
            Style::Slash => {
                if in_block {
                    in_block = !t.contains("*/");
                    // A line that ends the block and then has code stays.
                    !t.split_once("*/").is_some_and(|(_, rest)| !rest.trim().is_empty())
                } else if t.starts_with("//") {
                    true
                } else if let Some(open) = t.strip_prefix("/*") {
                    match open.split_once("*/") {
                        Some((_, rest)) => rest.trim().is_empty(),
                        None => {
                            in_block = true;
                            true
                        }
                    }
                } else {
                    false
                }
            }
            Style::Hash => t.starts_with('#') && !(i == 0 && t.starts_with("#!")),
        };
        if !comment && !in_block {
            out.push_str(without_trailing_comment(body, style));
        } else if !comment {
            out.push_str(body);
        }
        out.push_str(end);
    }
    out
}

/// `line` without a comment that follows code on it (`code // note`, `code # note`). The marker
/// must follow whitespace and stand outside string quotes (`"` and `` ` `` for `//`, `"` and
/// `'` for `#`), so `"http://x"` and `"#fff"` stay.
fn without_trailing_comment(line: &str, style: Style) -> &str {
    let (marker, quotes): (&str, &[char]) = match style {
        Style::Slash => ("//", &['"', '`']),
        Style::Hash => ("#", &['"', '\'']),
    };
    let mut open: Option<char> = None;
    let mut escaped = false;
    for (at, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match open {
            Some(q) => {
                if c == '\\' {
                    escaped = true;
                } else if c == q {
                    open = None;
                }
            }
            None if quotes.contains(&c) => open = Some(c),
            None if line[at..].starts_with(marker) && line[..at].ends_with([' ', '\t']) && !line[..at].trim().is_empty() => {
                return line[..at].trim_end();
            }
            None => {}
        }
    }
    line
}

/// The settings of a mapping run.
pub struct Opts {
    /// The repository to map (any folder in it).
    pub repo: PathBuf,
    /// The wiki folder: `units.tsv`, `entries.tsv` and the ledger.
    pub wiki: PathBuf,
    /// This run's folder (exists).
    pub out: PathBuf,
    /// The runs folder, whose earlier map runs calibrate the estimate.
    pub runs: PathBuf,
    pub model: String,
    /// The mapper skill file.
    pub skill: PathBuf,
    /// Start limit (ratio × window) and Claude's overhead for the read-only tools: the input
    /// budget is what is left after them, the repository's memory files, the role and skill.
    pub start_limit: usize,
    pub overhead: usize,
    /// The most input (estimated tokens, calibrated) one job gets, so the work is divided even
    /// when the window would hold much more (`ISSUE2PR_MAP_BUDGET`).
    pub job_budget: usize,
    /// Measured tokens per estimated token of a job's input. None: learn it from earlier map
    /// runs next to `out`, else use `DEFAULT_FACTOR`.
    pub factor: Option<f64>,
    /// The context at which an agent is stopped.
    pub stop: usize,
    pub agent_timeout: Duration,
    /// Attempts per unit before it fails.
    pub attempts: u32,
    pub max_jobs: Option<usize>,
    /// Queue again the units whose files changed since this commit.
    pub since: Option<String>,
    /// Blank whole-line comments in the workspace (the default; `--keep-comments` turns it off).
    pub blank_comments: bool,
    /// Print the jobs, run none, and write nothing: no ledger changes, no records.
    pub plan_only: bool,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    let what = format!("git {}", args.join(" "));
    let out = process::run(&mut cmd, None, Duration::from_secs(120), false, &what)?;
    if !out.status.success() {
        return Err(format!("{what}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A worktree of the repository at its HEAD, removed when dropped.
struct Worktree {
    repo: PathBuf,
    path: PathBuf,
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let _ = git(&self.repo, &["worktree", "remove", "--force", &self.path.to_string_lossy()]);
    }
}

/// What a run did.
#[derive(Debug, Default)]
pub struct Summary {
    pub jobs: usize,
    pub stopped: usize,
    pub states: Vec<(&'static str, usize)>,
}

/// Measured tokens per estimated (chars / 4) token of a job's input, when nothing was measured
/// yet. Line-numbered code tokenizes denser than prose: the first trial measured 1.75.
pub const DEFAULT_FACTOR: f64 = 1.7;
/// The newest this many measured jobs calibrate the estimate.
const FACTOR_JOBS: usize = 30;

/// The factor learned from the `map_job` events of earlier map runs under `root`: the median of
/// (measured first context − fixed part) / estimated input, over jobs with at least 1,000
/// tokens of input. `fixed` stands in for runs that did not record their fixed part. None when
/// nothing was measured.
pub fn learn_factor(root: &Path, fixed: usize) -> Option<(f64, usize)> {
    let mut jobs: Vec<(u64, f64)> = Vec::new();
    for dir in fs::read_dir(root).into_iter().flatten().flatten() {
        if !dir.file_name().to_string_lossy().contains("-map-") {
            continue;
        }
        for line in fs::read_to_string(dir.path().join("events.jsonl")).unwrap_or_default().lines() {
            let Ok(ev) = serde_json::from_str::<Value>(line) else { continue };
            if ev["event"] != "map_job" {
                continue;
            }
            let (Some(input), Some(first)) = (ev["input_est"].as_u64(), ev["first_context"].as_u64()) else { continue };
            let fixed = ev["fixed_est"].as_u64().unwrap_or(fixed as u64);
            if input >= 1000 && first > fixed {
                jobs.push((ev["t"].as_u64().unwrap_or(0), (first - fixed) as f64 / input as f64));
            }
        }
    }
    if jobs.is_empty() {
        return None;
    }
    jobs.sort_by_key(|j| std::cmp::Reverse(j.0));
    let mut f: Vec<f64> = jobs.into_iter().take(FACTOR_JOBS).map(|j| j.1).collect();
    f.sort_by(|a, b| a.total_cmp(b));
    Some((f[f.len() / 2], f.len()))
}

/// Maps the queued units of the repository, one job at a time.
pub fn run(o: &Opts) -> Result<Summary, String> {
    let top = PathBuf::from(git(&o.repo, &["rev-parse", "--show-toplevel"]).map_err(|e| format!("map run needs a git repository: {e}"))?);
    let head = git(&top, &["rev-parse", "HEAD"])?;
    let units: Vec<Unit> = crate::map::read_units(&o.wiki)?.into_iter().map(Unit::from).collect();
    let ledger_path = o.wiki.join(LEDGER);
    let mut ledger = Ledger::load(&ledger_path)?;
    ledger.sync(&units);
    if let Some(since) = &o.since {
        let changed: HashSet<String> = git(&top, &["diff", "--name-only", since, "HEAD"])?.lines().map(String::from).collect();
        let n = ledger.requeue_paths(&units, &changed);
        log(&format!("{} files changed since {since}: {n} units queued again", changed.len()));
    }
    let save = |l: &Ledger| if o.plan_only { Ok(()) } else { l.save(&ledger_path) };
    save(&ledger)?;
    let run_id = o.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ws_path = o.out.join("workspace");
    git(&top, &["worktree", "add", "--detach", "--quiet", &ws_path.to_string_lossy(), "HEAD"])?;
    let ws = Worktree { repo: top.clone(), path: ws_path };
    let removed = scrub(&ws.path)?;
    let blanked = if o.blank_comments { blank_comments(&ws.path)? } else { 0 };
    log(&format!(
        "workspace {} at {}: {removed} prose files or folders removed{}",
        ws.path.display(),
        &head[..head.len().min(12)],
        if o.blank_comments { format!(", comments blanked in {blanked} files") } else { String::new() }
    ));
    let skill = fs::read_to_string(&o.skill).map_err(|e| format!("mapper skill {}: {e}", o.skill.display()))?;
    let memory = crate::overhead::memory_tokens(&ws.path);
    let job_section = est_tokens(&skill) + est_tokens(ROLE);
    let fixed = o.overhead + memory + job_section;
    let room = o
        .start_limit
        .checked_sub(fixed)
        .filter(|&b| b > 0)
        .ok_or_else(|| format!("ERROR: overhead ~{} + memory ~{memory} + role and skill ~{job_section} fill the start limit {}", o.overhead, o.start_limit))?;
    let budget = room.min(o.job_budget);
    let (factor, source) = match o.factor {
        Some(f) => (f, "set".to_string()),
        None => match learn_factor(&o.runs, fixed) {
            Some((f, n)) => (f, format!("median of {n} measured jobs")),
            None => (DEFAULT_FACTOR, "default, nothing measured yet".into()),
        },
    };
    // Packing counts chars / 4; the budget is in real tokens.
    let raw_budget = ((budget as f64 / factor) as usize).max(1);
    log(&format!(
        "input budget {budget} tokens per job (job budget {}, room in the start limit {room}); estimate × {factor:.2} ({source}); fixed part ~{fixed}; agents stopped at {} tokens of context",
        o.job_budget, o.stop
    ));
    if o.stop <= o.start_limit {
        log(&format!("WARNING: the stop limit {} is not above the start limit {}: agents have no room to work", o.stop, o.start_limit));
    }
    let tel = if o.plan_only { Telemetry::default() } else { Telemetry::new(&o.out)? };
    let est = Est { fixed, factor };
    let mut code: HashMap<String, Option<String>> = HashMap::new();
    let mut sum = Summary::default();
    loop {
        let all = universe(&units, &ledger);
        let order = leaves_first(&all);
        let entries = wiki::read(&o.wiki)?;
        let by_id: HashMap<&str, &Unit> = all.iter().map(|u| (u.id.as_str(), u)).collect();
        let mut queued = Vec::new();
        let mut changed = false;
        for i in order {
            let u = &all[i];
            let Some(row) = ledger.get(&u.id) else { continue };
            if row.state != State::Queued {
                continue;
            }
            let alone = row.note.starts_with(STOPPED);
            match code.entry(u.id.clone()).or_insert_with(|| render(&ws.path, u)) {
                Some(c) => queued.push(Planned { unit: u.clone(), code: c.clone(), alone }),
                None => {
                    ledger.set(&u.id, State::Skipped, "not in the workspace (prose, or gone)");
                    changed = true;
                }
            }
        }
        let facts_of = |id: &str| by_id.get(id).map(|u| facts(&entries, u)).unwrap_or_default();
        let packing = pack(queued, raw_budget, &facts_of);
        for (u, need) in &packing.oversize {
            let parts = split(u, need.div_ceil(raw_budget * 9 / 10) + 1);
            let need = (*need as f64 * factor) as usize;
            split_into(&mut ledger, u, parts, &format!("needs ~{need} tokens, budget {budget}"));
            changed = true;
        }
        if changed {
            save(&ledger)?;
        }
        if !packing.oversize.is_empty() {
            continue;
        }
        if o.plan_only {
            for (k, job) in packing.jobs.iter().enumerate() {
                println!("job {}: {} units, ~{} tokens of input", k + 1, job.units.len(), (job.tokens as f64 * factor) as usize);
                for p in &job.units {
                    println!("  {}", p.unit.id);
                }
            }
            break;
        }
        let Some(job) = packing.jobs.into_iter().next() else { break };
        if o.max_jobs.is_some_and(|m| sum.jobs >= m) {
            log(&format!("stopping after {} jobs (--max-jobs)", sum.jobs));
            break;
        }
        let name = format!("job-{:04}", ledger.next_job());
        let stopped = run_job(o, &ws.path, &name, &run_id, &job, &mut ledger, &ledger_path, &tel, &est)?;
        sum.jobs += 1;
        sum.stopped += stopped as usize;
    }
    save(&ledger)?;
    sum.states = ledger.counts();
    drop(ws);
    if o.plan_only {
        return Ok(sum);
    }
    if let Some(config) = crate::claude_files::config_dir() {
        if let Err(e) = crate::claude_files::collect(&o.out, &config) {
            log(&format!("could not move Claude Code's files into the run folder: {e}"));
        }
    }
    Ok(sum)
}

/// The context estimate at an agent's start: the fixed part (Claude's overhead, memory files,
/// role and skill) plus the job's input (chars / 4) times the calibrated factor.
struct Est {
    fixed: usize,
    factor: f64,
}

impl Est {
    fn input(&self, raw: usize) -> usize {
        (raw as f64 * self.factor) as usize
    }

    fn start(&self, raw: usize) -> usize {
        self.fixed + self.input(raw)
    }
}

/// Replaces `u` by `parts` in the ledger, or fails it when it cannot be split.
fn split_into(ledger: &mut Ledger, u: &Unit, parts: Vec<Unit>, why: &str) {
    if parts.is_empty() {
        log(&format!("{} is too big ({why}) and too short to split: failed", u.id));
        ledger.set(&u.id, State::Failed, &format!("too big and too short to split: {why}"));
        return;
    }
    log(&format!("{} split into {} parts: {why}", u.id, parts.len()));
    ledger.set(&u.id, State::Split, why);
    let at = ledger.rows.iter().position(|r| r.unit == u.id).map_or(ledger.rows.len(), |i| i + 1);
    for (k, p) in parts.into_iter().enumerate() {
        ledger.rows.retain(|r| r.unit != p.id);
        let row = Row { unit: p.id, state: State::Queued, job: String::new(), run: String::new(), attempts: 0, note: format!("from {}", u.id) };
        ledger.rows.insert((at + k).min(ledger.rows.len()), row);
    }
}

/// Runs one job's agent and keeps what it reports. Returns whether the agent was stopped.
#[allow(clippy::too_many_arguments)]
fn run_job(o: &Opts, ws: &Path, name: &str, run_id: &str, job: &Job, ledger: &mut Ledger, ledger_path: &Path, tel: &Telemetry, est: &Est) -> Result<bool, String> {
    let ids: Vec<String> = job.units.iter().map(|p| p.unit.id.clone()).collect();
    for id in &ids {
        if let Some(r) = ledger.get_mut(id) {
            r.state = State::Running;
            r.job = name.into();
            r.run = run_id.into();
            r.attempts += 1;
            r.note.clear();
        }
    }
    ledger.save(ledger_path)?;
    let input = job.input();
    fs::write(o.out.join(format!("{name}.stdin.md")), &input).ok();
    let input_est = est_tokens(&input);
    let start_est = est.start(input_est);
    log(&format!("[{name}] {} units, input ~{} tokens, context at start ~{start_est}: {}", ids.len(), est.input(input_est), ids.join(", ")));
    let mut cmd = Command::new("claude");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ISSUE2PR_") {
            cmd.env_remove(key);
        }
    }
    let tmp = o.out.join("tmp");
    fs::create_dir_all(&tmp).ok();
    cmd.current_dir(ws)
        .env("TMPDIR", &tmp)
        .env("XDG_CACHE_HOME", o.out.join("cache"))
        // The runner stops the agent before it is full; Claude Code must never compact it.
        .env("DISABLE_AUTO_COMPACT", "1")
        .env("DISABLE_COMPACT", "1")
        .args(["-p", ROLE, "--output-format", "stream-json", "--verbose", "--model", &o.model])
        .arg("--append-system-prompt-file")
        .arg(&o.skill)
        .args(["--tools", &TOOLS.join(","), "--strict-mcp-config", "--allowedTools"])
        .args(TOOLS);
    let mut watch = Watch::new(o.stop as u64);
    let (mut reported, mut entries, mut errors) = (0usize, 0usize, Vec::new());
    let started = telemetry::now_ms();
    let ended = process::run_lines(&mut cmd, input.as_bytes(), o.agent_timeout, &format!("[{name}] claude"), Some(&o.out.join(format!("{name}.jsonl"))), |line| {
        for text in watch.line(line) {
            for s in sections(&text) {
                let in_job = ids.contains(&s.id);
                if !in_job {
                    log(&format!("[{name}] reported {}, which is not in this job; its facts are kept", s.id));
                }
                let r = match wiki::add(&o.wiki, ws, &s.body, BLOCK, run_id) {
                    Ok(r) => r,
                    Err(e) => {
                        errors.push(e.clone());
                        log(&format!("[{name}] WARNING: wiki: {}: {e}", s.id));
                        continue;
                    }
                };
                entries += r.added + r.replaced;
                let state = if r.added + r.replaced > 0 {
                    Some((State::Done, format!("{} entries", r.added + r.replaced)))
                } else {
                    says_none(&s.body).map(|why| (State::Empty, why))
                };
                log(&format!(
                    "[{name}] {}: {} bullets, {} added, {} replaced, {} rejected{}",
                    s.id,
                    r.found,
                    r.added,
                    r.replaced,
                    r.rejected,
                    if state.as_ref().is_some_and(|(st, _)| *st == State::Empty) { ", nothing to map" } else { "" }
                ));
                if in_job && ledger.get(&s.id).is_some_and(|r| r.state == State::Running) {
                    match state {
                        Some((st, note)) => {
                            ledger.set(&s.id, st, &note);
                            reported += 1;
                        }
                        None => ledger.set(&s.id, State::Running, &format!("{} bullets rejected", r.rejected)),
                    }
                    if let Err(e) = ledger.save(ledger_path) {
                        log(&format!("WARNING: {e}"));
                    }
                }
            }
        }
        if let Some(stop) = &watch.stop {
            log(&format!("[{name}] stopping the agent: {}", match stop {
                Stop::Context(c) => format!("context {c} reached the stop limit {}", o.stop),
                Stop::Compaction => "Claude Code began to compact".into(),
            }));
            return false;
        }
        true
    })?;
    let failed_call = match &ended {
        Ended::Exited(s) if !s.success() => Some(format!("claude exited with {s}")),
        Ended::Exited(_) if watch.result.as_ref().is_some_and(|r| r["is_error"] == true) => {
            Some(format!("agent reported an error: {}", watch.result.as_ref().map(|r| r["result"].to_string()).unwrap_or_default()))
        }
        Ended::Exited(_) if watch.result.is_none() => Some("no result message".into()),
        Ended::TimedOut => Some(format!("did not finish within {}s", o.agent_timeout.as_secs())),
        _ => None,
    };
    let stopped = matches!(ended, Ended::Stopped);
    let why = match (&watch.stop, &failed_call) {
        (Some(Stop::Context(c)), _) => format!("{STOPPED} at context {c}"),
        (Some(Stop::Compaction), _) => format!("{STOPPED} at compaction"),
        (None, Some(e)) => e.clone(),
        (None, None) => "not reported".into(),
    };
    // A job whose agent never got going is the setup's fault, not the units': stop the run.
    if failed_call.is_some() && watch.contexts.is_empty() && reported == 0 {
        for id in &ids {
            if let Some(r) = ledger.get_mut(id) {
                r.state = State::Queued;
                r.attempts = r.attempts.saturating_sub(1);
            }
        }
        ledger.save(ledger_path)?;
        return Err(format!("ERROR: [{name}] {why}; the run stops (see {})", o.out.join(format!("{name}.jsonl")).display()));
    }
    let mut requeued = Vec::new();
    for p in &job.units {
        let Some(row) = ledger.get(&p.unit.id) else { continue };
        if row.state != State::Running {
            continue;
        }
        let attempts = row.attempts;
        if stopped && reported == 0 && job.units.len() == 1 {
            let parts = split(&p.unit, 2);
            split_into(ledger, &p.unit, parts, &format!("an agent with it alone was {why}"));
        } else if attempts >= o.attempts {
            ledger.set(&p.unit.id, State::Failed, &format!("{why} after {attempts} attempts"));
        } else {
            ledger.set(&p.unit.id, State::Queued, &why);
            requeued.push(p.unit.id.clone());
        }
    }
    ledger.save(ledger_path)?;
    let peak = watch.contexts.iter().max().copied();
    if let Some(first) = watch.contexts.first() {
        log(&format!(
            "[{name}] context at start: estimated {start_est}, measured {first} ({:.2}×)",
            *first as f64 / start_est.max(1) as f64
        ));
    }
    log(&format!(
        "[{name}] {}: {reported} of {} units reported, {entries} entries, peak context {}{}",
        if stopped { "stopped" } else if failed_call.is_some() { "failed" } else { "done" },
        ids.len(),
        peak.map_or("?".into(), |p| p.to_string()),
        if requeued.is_empty() { String::new() } else { format!(", queued again: {}", requeued.join(", ")) }
    ));
    tel.emit("", "map_job", json!({
        "job": name,
        "units": ids,
        "input_est": input_est,
        "fixed_est": est.fixed,
        "factor": est.factor,
        "start_est": start_est,
        "first_context": watch.contexts.first(),
        "peak_context": peak,
        "requests": watch.contexts.len(),
        "stop_limit": o.stop,
        "stopped": stopped,
        "stop": watch.stop.as_ref().map(|s| format!("{s:?}")),
        "error": failed_call,
        "reported": reported,
        "entries": entries,
        "requeued": requeued,
        "wiki_errors": errors,
        "wall_ms": telemetry::now_ms() - started,
        "session_id": watch.result.as_ref().map(|r| r["session_id"].clone()),
    }));
    Ok(stopped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(id: &str, deps: &[&str]) -> Unit {
        Unit { id: id.into(), path: "a.rs".into(), first: 1, last: 100, kind: "fn".into(), tokens: 10, deps: deps.iter().map(|d| d.to_string()).collect() }
    }

    #[test]
    fn leaves_come_first_and_cycles_do_not_hang() {
        let u = vec![unit("top", &["mid"]), unit("mid", &["leaf", "outside"]), unit("leaf", &[])];
        let order: Vec<&str> = leaves_first(&u).into_iter().map(|i| u[i].id.as_str()).collect();
        assert_eq!(order, ["leaf", "mid", "top"]);
        let c = vec![unit("a", &["b"]), unit("b", &["a"]), unit("c", &["a"])];
        let order: Vec<&str> = leaves_first(&c).into_iter().map(|i| c[i].id.as_str()).collect();
        assert_eq!(order, ["a", "b", "c"]);
    }

    fn planned(id: &str, tokens: usize, deps: &[&str]) -> Planned {
        Planned { unit: unit(id, deps), code: "x".repeat(tokens * 4), alone: false }
    }

    #[test]
    fn packing_respects_the_budget_and_counts_dep_facts_once() {
        let facts = |id: &str| if id == "lib" { "f".repeat(400) } else { String::new() };
        let p = pack(vec![planned("a", 300, &["lib"]), planned("b", 300, &["lib"]), planned("c", 300, &[])], 1000, &facts);
        assert!(p.oversize.is_empty());
        let ids: Vec<Vec<&str>> = p.jobs.iter().map(|j| j.units.iter().map(|q| q.unit.id.as_str()).collect()).collect();
        // a and b share lib's 100 tokens of facts; c no longer fits.
        assert_eq!(ids, vec![vec!["a", "b"], vec!["c"]]);
        assert_eq!(p.jobs[0].deps, vec!["lib"]);
        assert!(p.jobs.iter().all(|j| j.tokens <= 1000));
        let big = pack(vec![planned("huge", 5000, &[])], 1000, &facts);
        assert_eq!(big.oversize.len(), 1);
    }

    #[test]
    fn a_stopped_unit_runs_alone() {
        let mut s = planned("s", 10, &[]);
        s.alone = true;
        let p = pack(vec![planned("a", 10, &[]), s, planned("b", 10, &[])], 1000, &|_| String::new());
        assert_eq!(p.jobs.len(), 3);
    }

    #[test]
    fn splitting_keeps_every_line_once() {
        let u = Unit { id: "f.c".into(), path: "f.c".into(), first: 5, last: 104, kind: "file".into(), tokens: 900, deps: vec![] };
        let parts = split(&u, 3);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].first, 5);
        assert_eq!(parts[2].last, 104);
        assert!(parts.windows(2).all(|w| w[1].first == w[0].last + 1));
        assert_eq!(parts[1].id, format!("f.c#L{}-{}", parts[1].first, parts[1].last));
        assert!(split(&Unit { last: 14, ..u }, 2).is_empty());
    }

    #[test]
    fn sections_and_none() {
        let t = "Some preamble\nUNIT src/a.rs#f\n- `src/a.rs:3`: does a\n    `fn f()`\n**UNIT `src/b.rs`**\nnone: only re-exports\n";
        let s = sections(t);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].id, "src/a.rs#f");
        assert!(s[0].body.contains("does a"));
        assert_eq!(s[1].id, "src/b.rs");
        assert_eq!(says_none(&s[1].body).as_deref(), Some("only re-exports"));
        assert_eq!(says_none(&s[0].body), None);
    }

    #[test]
    fn the_watch_stops_at_the_limit_and_at_compaction() {
        let mut w = Watch::new(1000);
        let msg = |id: &str, ctx: u64, text: &str| {
            json!({"type": "assistant", "message": {"id": id, "usage": {"input_tokens": 1, "cache_read_input_tokens": ctx, "output_tokens": 0}, "content": [{"type": "text", "text": text}]}}).to_string()
        };
        assert_eq!(w.line(&msg("m1", 500, "UNIT a")), vec!["UNIT a"]);
        assert!(w.stop.is_none());
        // The same message again (another content block) is not new.
        assert!(w.line(&msg("m1", 500, "UNIT a")).is_empty());
        w.line(&msg("m2", 1200, "x"));
        assert_eq!(w.stop, Some(Stop::Context(1201)));
        let mut w = Watch::new(1000);
        w.line(r#"{"type":"system","subtype":"compact_boundary"}"#);
        assert_eq!(w.stop, Some(Stop::Compaction));
    }

    #[test]
    fn comments_are_blanked_in_place() {
        let src = "// head\nfn a() {} // tail goes\n/* one\n two */\nlet x = 1;\n/** doc */\n";
        assert_eq!(blank(src, Style::Slash), "\nfn a() {}\n\n\nlet x = 1;\n\n");
        assert_eq!(blank("let u = \"http://x\"; // why\nlet s = \"a // b\";\n", Style::Slash), "let u = \"http://x\";\nlet s = \"a // b\";\n");
        assert_eq!(blank("c = \"#fff\"  # colour\nx = 'a # b'\n", Style::Hash), "c = \"#fff\"\nx = 'a # b'\n");
        assert_eq!(blank("#!/bin/sh\n# c\necho # not\n", Style::Hash), "#!/bin/sh\n\necho\n");
    }

    #[test]
    fn the_factor_is_the_median_of_measured_jobs() {
        let root = std::env::temp_dir().join(format!("maprun-factor-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        assert_eq!(learn_factor(&root, 1000), None);
        let run = root.join("repo-map-1");
        fs::create_dir_all(&run).unwrap();
        let ev = |t: u64, input: u64, first: u64, fixed: Option<u64>| {
            let mut v = json!({"t": t, "event": "map_job", "input_est": input, "first_context": first});
            if let Some(f) = fixed {
                v["fixed_est"] = f.into();
            }
            v.to_string()
        };
        let lines = [ev(1, 10_000, 21_000, Some(1000)), ev(2, 10_000, 16_000, None), ev(3, 10_000, 19_000, Some(1000)), ev(4, 10, 9_999, Some(0))];
        fs::write(run.join("events.jsonl"), lines.join("\n")).unwrap();
        fs::create_dir_all(root.join("repo-pipeline-2")).unwrap();
        fs::write(root.join("repo-pipeline-2/events.jsonl"), ev(5, 10_000, 90_000, Some(0))).unwrap();
        // 2.0, 1.5 (fixed 1000 assumed) and 1.8; the tiny job and the non-map run do not count.
        assert_eq!(learn_factor(&root, 1000), Some((1.8, 3)));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_ledger_round_trips_and_resumes() {
        let dir = std::env::temp_dir().join(format!("maprun-ledger-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LEDGER);
        let mut l = Ledger::default();
        l.sync(&[unit("a", &[]), unit("b", &[])]);
        l.set("a", State::Running, "");
        l.save(&path).unwrap();
        let mut back = Ledger::load(&path).unwrap();
        assert_eq!(back.rows, l.rows);
        back.sync(&[unit("a", &[]), unit("b", &[]), unit("c", &[])]);
        assert_eq!(back.get("a").unwrap().state, State::Queued);
        assert_eq!(back.rows.len(), 3);
        fs::remove_dir_all(&dir).ok();
    }
}
