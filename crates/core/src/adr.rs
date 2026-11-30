//! Architecture decision records (ADRs), kept in the `adr/` folder of the wiki folder.
//!
//! An ADR is one Markdown file, `ADR-NNN-YYYY-MM-DD-slug.md`:
//!
//! ```text
//! # ADR-012: One owner per UART (2026-11-29)
//!
//! ADR-012 - Status: accepted
//! Tags: uart, ownership
//! Paths: src/uart/, crates/core/src/run.rs
//! Supersedes: ADR-004
//!
//! ## Context
//! ## Decision
//! ## Rejected
//! ## Consequences
//! ```
//!
//! A draft is headed `# ADR-draft-N: ...` and has `Status: proposed`. Superseded and rejected
//! ADRs are moved to `adr/archive/`. A file counts as an ADR only if the last row for its id in
//! `approvals.tsv` has the file's sha256, so nothing enters the store without an approval.
//! Queries are logged to `queries.jsonl`, and the ADRs a run should have read but did not to
//! `misses.jsonl`.

use crate::telemetry;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// The largest size of one ADR file in bytes, unless `ISSUE2PR_ADR_BYTES` says otherwise.
pub const DEFAULT_BYTES: usize = 12000;
/// More active ADRs than this is a problem that `check` reports.
pub const MAX_ACTIVE: usize = 20;
const DIR: &str = "adr";
const ARCHIVE: &str = "archive";
const APPROVALS: &str = "approvals.tsv";
const QUERIES: &str = "queries.jsonl";
const MISSES: &str = "misses.jsonl";
const PENDING: &str = "pending.tsv";
const SECTIONS: [&str; 4] = ["Context", "Decision", "Rejected", "Consequences"];

/// The status of an ADR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// A draft that nobody has approved.
    Proposed,
    /// Approved and in force.
    Accepted,
    /// In force, and also written down elsewhere.
    Promoted,
    /// Replaced by a newer decision; archived.
    Superseded,
    /// Turned down; archived.
    Rejected,
}

impl Status {
    /// The word used in the file.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Proposed => "proposed",
            Status::Accepted => "accepted",
            Status::Promoted => "promoted",
            Status::Superseded => "superseded",
            Status::Rejected => "rejected",
        }
    }

    fn active(self) -> bool {
        matches!(self, Status::Accepted | Status::Promoted)
    }

    fn archived(self) -> bool {
        matches!(self, Status::Superseded | Status::Rejected)
    }
}

impl FromStr for Status {
    type Err = String;

    fn from_str(s: &str) -> Result<Status, String> {
        [Status::Proposed, Status::Accepted, Status::Promoted, Status::Superseded, Status::Rejected]
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| format!("unknown status `{s}`"))
    }
}

/// A parsed ADR or draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adr {
    /// `ADR-NNN`, or None for a draft.
    pub id: Option<String>,
    /// The number of a draft.
    pub draft: Option<u32>,
    /// The title, without the id and date.
    pub title: String,
    /// The date in the title, `YYYY-MM-DD`.
    pub date: String,
    /// The status line's status.
    pub status: Status,
    /// The `Tags` line.
    pub tags: Vec<String>,
    /// The `Paths` line; a path ending in `/` covers a folder.
    pub paths: Vec<String>,
    /// The ids of the ADRs this one replaces.
    pub supersedes: Vec<String>,
    /// The `Promoted to` line.
    pub promoted_to: Option<String>,
    /// The whole file.
    pub text: String,
}

/// The number of `ADR-NNN`.
fn number(id: &str) -> Option<u64> {
    let digits = id.strip_prefix("ADR-")?;
    digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().ok())?
}

fn list(value: &str) -> Vec<String> {
    value.split(',').map(str::trim).filter(|v| !v.is_empty()).map(String::from).collect()
}

fn is_date(date: &str) -> bool {
    date.len() == 10 && date.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
}

/// The id (or draft number), title and date of the first line.
fn parse_title(line: &str) -> Option<(Option<String>, Option<u32>, String, String)> {
    let (name, rest) = line.strip_prefix("# ")?.split_once(": ")?;
    let (id, draft) = match name.strip_prefix("ADR-draft-") {
        Some(n) => (None, Some(n.parse().ok()?)),
        None => {
            number(name)?;
            (Some(name.to_string()), None)
        }
    };
    let (title, date) = rest.strip_suffix(')')?.rsplit_once(" (")?;
    let title = title.trim();
    (!title.is_empty() && is_date(date)).then(|| (id, draft, title.to_string(), date.to_string()))
}

/// Reads an ADR or a draft. Every error starts with `line N: `.
pub fn parse(text: &str) -> Result<Adr, String> {
    // The owner reads the text on a terminal to approve it: nothing may hide part of it.
    if let Some((i, _)) = text.lines().enumerate().find(|(_, l)| l.chars().any(|c| c.is_control() && c != '\t')) {
        return Err(format!("line {}: contains a control character", i + 1));
    }
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let (id, draft, title, date) = lines.first().and_then(|l| parse_title(l)).ok_or(
        "line 1: missing title `# ADR-NNN: Title (YYYY-MM-DD)` or `# ADR-draft-N: Title (YYYY-MM-DD)`",
    )?;
    let body = lines.iter().position(|l| l.starts_with("## "));
    // The line where the header ended, which a missing field is reported at.
    let end = body.map_or(lines.len(), |i| i + 1);
    let (mut status, mut tags, mut paths, mut supersedes, mut promoted_to) = (None, None, None, None, None);
    for (i, line) in lines.iter().enumerate().take(body.unwrap_or(lines.len())).skip(1) {
        if line.is_empty() {
            continue;
        }
        let at = |what: String| format!("line {}: {what}", i + 1);
        let twice = || at(format!("`{line}` repeats a header line"));
        let stored = line.split_once(" - Status: ");
        if let Some(value) = line.strip_prefix("Status: ").or(stored.map(|(_, v)| v)) {
            let value = Status::from_str(value).map_err(at)?;
            match (&id, stored) {
                (None, None) if value == Status::Proposed => {}
                (None, _) => return Err(at("a draft's status line is `Status: proposed`".into())),
                (Some(id), Some((name, _))) if name == id && value != Status::Proposed => {}
                (Some(id), _) => {
                    return Err(at(format!("the status line is `{id} - Status: x`, with x one of accepted, promoted, superseded or rejected")))
                }
            }
            if status.replace(value).is_some() {
                return Err(twice());
            }
        } else if let Some(value) = line.strip_prefix("Tags:") {
            if tags.replace(list(value)).is_some() {
                return Err(twice());
            }
        } else if let Some(value) = line.strip_prefix("Paths:") {
            if paths.replace(list(value)).is_some() {
                return Err(twice());
            }
        } else if let Some(value) = line.strip_prefix("Supersedes:") {
            let ids = list(value);
            if ids.is_empty() || ids.iter().any(|id| number(id).is_none()) {
                return Err(at("`Supersedes:` takes ids like `ADR-004`, separated by commas".into()));
            }
            if supersedes.replace(ids).is_some() {
                return Err(twice());
            }
        } else if let Some(value) = line.strip_prefix("Promoted to:") {
            if promoted_to.replace(value.trim().to_string()).is_some() {
                return Err(twice());
            }
        } else {
            return Err(at(format!("`{line}` is not a header line")));
        }
    }
    let missing = |what: &str| format!("line {end}: missing {what}");
    let status = status.ok_or_else(|| missing("the status line"))?;
    let tags = tags.filter(|t| !t.is_empty()).ok_or_else(|| missing("`Tags:`"))?;
    let paths = paths.filter(|p| !p.is_empty()).ok_or_else(|| missing("`Paths:`"))?;
    let mut found = HashSet::new();
    let mut fenced = false;
    for (i, line) in lines.iter().enumerate().skip(body.unwrap_or(lines.len())) {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if let Some(name) = line.strip_prefix("## ").filter(|_| !fenced) {
            if !SECTIONS.contains(&name) {
                return Err(format!("line {}: unknown section `{line}`", i + 1));
            }
            found.insert(name);
        }
    }
    if let Some(name) = SECTIONS.iter().find(|s| !found.contains(*s)) {
        return Err(format!("line {}: missing section `## {name}`", lines.len()));
    }
    Ok(Adr {
        id,
        draft,
        title,
        date,
        status,
        tags,
        paths,
        supersedes: supersedes.unwrap_or_default(),
        promoted_to,
        text: text.to_string(),
    })
}

/// SHA-256 (FIPS 180-4) of `data`, in lowercase hex.
fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    // A one bit, zeros up to 8 bytes before a block's end, then the length in bits.
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut last] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let t1 = last.wrapping_add(s1).wrapping_add(choose).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            (last, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (total, v) in h.iter_mut().zip([a, b, c, d, e, f, g, last]) {
            *total = total.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

/// The file name part made from a title.
fn slug(title: &str) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut slug = words.join("-");
    slug.truncate(60);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "adr".into() } else { slug.into() }
}

/// The drafts in the `## Draft ADRs` section of a report, or None without that section.
fn drafts(report: &str) -> Option<Vec<String>> {
    let mut found = false;
    let mut fenced = false;
    let mut drafts: Vec<Vec<&str>> = Vec::new();
    let mut open = false;
    for line in report.lines() {
        let fence = line.trim_start().starts_with("```");
        if !fenced && !fence {
            if !found {
                found = line.trim_end() == "## Draft ADRs";
                continue;
            }
            if line.starts_with("# ADR-draft-") {
                drafts.push(Vec::new());
                open = true;
            } else if line.starts_with("# ") || line.strip_prefix("## ").is_some_and(|name| !SECTIONS.contains(&name.trim_end())) {
                open = false;
            }
        }
        fenced ^= fence;
        if let Some(draft) = drafts.last_mut().filter(|_| open) {
            draft.push(line);
        }
    }
    found.then(|| drafts.iter().map(|lines| format!("{}\n", lines.join("\n").trim_end())).collect())
}

/// Reads an architect's report. When it holds no drafts the result is empty, and the report can
/// pass through. Otherwise the drafts are written to `<run_dir>/adr/`, and the result is each
/// file's path and full text.
pub fn gate(report: &str, run_dir: Option<&Path>, max: usize) -> Result<Vec<(PathBuf, String)>, String> {
    let mut fenced = false;
    let count = report.lines().find_map(|line| {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        line.strip_prefix("ADRs:").filter(|_| !fenced)
    });
    let Some(count) = count else { return Ok(vec![]) };
    let count: usize = count.trim().parse().map_err(|_| format!("`ADRs:{count}` does not give a number of drafts"))?;
    if count == 0 {
        return Ok(vec![]);
    }
    let drafts = drafts(report).ok_or_else(|| format!("the report says `ADRs: {count}` but has no `## Draft ADRs` section"))?;
    if drafts.len() != count {
        return Err(format!("the report says `ADRs: {count}` but has {} draft(s)", drafts.len()));
    }
    let mut names: HashSet<String> = HashSet::new();
    let mut files = Vec::new();
    for (i, text) in drafts.into_iter().enumerate() {
        let k = i + 1;
        if text.len() > max {
            return Err(format!("draft {k}: {} bytes, over the limit of {max} (ISSUE2PR_ADR_BYTES)", text.len()));
        }
        let adr = parse(&text).map_err(|e| format!("draft {k}: {e}"))?;
        if adr.draft.is_none() {
            return Err(format!("draft {k}: not headed `# ADR-draft-N:`"));
        }
        let base = slug(&adr.title);
        let mut name = base.clone();
        let mut n = 1;
        while !names.insert(name.clone()) {
            n += 1;
            name = format!("{base}-{n}");
        }
        files.push((name, text));
    }
    let dir = run_dir.ok_or("ISSUE2PR_RUN_DIR is not set, so the drafts cannot be written")?.join(DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    files
        .into_iter()
        .map(|(name, text)| {
            let path = dir.join(format!("draft-{name}.md"));
            std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((path, text))
        })
        .collect()
}

/// The gate's record of a stop, in the run folder.
const STOP: &str = "gate-stop.json";

/// Records that the gate in `block` stopped the run with `drafts` drafts in `<run_dir>/adr/`.
pub fn record_stop(run_dir: &Path, block: &str, drafts: usize) -> Result<(), String> {
    let file = run_dir.join(STOP);
    let dir = run_dir.join(DIR);
    let dir = std::path::absolute(&dir).map_err(|e| format!("{}: {e}", file.display()))?;
    let record = json!({"block": block, "drafts": drafts, "drafts_dir": dir});
    std::fs::write(&file, record.to_string()).map_err(|e| format!("{}: {e}", file.display()))
}

/// The stop record, when the gate is what ended the run: the first failed `block_end`
/// in `events` is the record's block.
pub fn gate_stop(run_dir: &Path, events: &[Value]) -> Option<Value> {
    let text = std::fs::read_to_string(run_dir.join(STOP)).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    let failed = events.iter().find(|e| e["event"] == "block_end" && e["ok"] == false)?;
    (failed["block"] == record["block"] && record["drafts"].as_u64() > Some(0)).then_some(record)
}

/// An approved ADR in the store.
struct Stored {
    id: String,
    adr: Adr,
    path: PathBuf,
    archived: bool,
}

/// The files of one folder of the store: the approved ADRs, and the others with the reason.
#[derive(Default)]
struct Folder {
    approved: Vec<Stored>,
    problems: Vec<(PathBuf, String)>,
}

/// The sha256 in the last approval row of each id.
fn approvals(wiki: &Path) -> Result<HashMap<String, String>, String> {
    let file = wiki.join(DIR).join(APPROVALS);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    text.lines()
        .enumerate()
        .map(|(i, line)| match line.split('\t').collect::<Vec<_>>()[..] {
            [id, hash, _, time, _] if time.parse::<u64>().is_ok() => Ok((id.to_string(), hash.to_string())),
            _ => Err(format!("{}:{}: not a row of `id sha256 status time note`", file.display(), i + 1)),
        })
        .collect()
}

fn append_approval(wiki: &Path, id: &str, text: &str, status: Status, note: &str) -> Result<(), String> {
    let dir = wiki.join(DIR);
    let file = dir.join(APPROVALS);
    let note = note.replace(['\t', '\r', '\n'], " ");
    let row = format!("{id}\t{}\t{}\t{}\t{note}\n", sha256(text.as_bytes()), status.as_str(), telemetry::now_ms());
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::OpenOptions::new().create(true).append(true).open(&file))
        .and_then(|mut f| f.write_all(row.as_bytes()))
        .map_err(|e| format!("{}: {e}", file.display()))
}

fn folder_of(wiki: &Path, archived: bool) -> PathBuf {
    let dir = wiki.join(DIR);
    if archived { dir.join(ARCHIVE) } else { dir }
}

/// The paths of the regular files in a folder, sorted; a missing folder has none.
fn files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let error = |e: std::io::Error| format!("{}: {e}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(error(e)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(error)?.path();
        if path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Reads `adr/`, or `adr/archive/`.
fn load(wiki: &Path, archived: bool) -> Result<Folder, String> {
    let rows = approvals(wiki)?;
    let mut folder = Folder::default();
    for path in files(&folder_of(wiki, archived))? {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if [APPROVALS, QUERIES, MISSES].contains(&name.as_str()) {
            continue;
        }
        let checked = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| {
            let adr = parse(&text)?;
            let id = adr.id.clone().ok_or("a draft, not an approved ADR")?;
            if !name.starts_with(&format!("{id}-")) {
                return Err(format!("the file name does not start with `{id}-`"));
            }
            match rows.get(&id) {
                None => Err(format!("no approval row for {id}")),
                Some(hash) if *hash != sha256(text.as_bytes()) => Err("changed after its approval".into()),
                Some(_) => Ok((id, adr)),
            }
        });
        match checked {
            Ok((id, adr)) => folder.approved.push(Stored { id, adr, path, archived }),
            Err(reason) => folder.problems.push((path, reason)),
        }
    }
    Ok(folder)
}

/// The approved ADRs in force.
fn active(wiki: &Path) -> Result<Vec<Stored>, String> {
    let mut found = load(wiki, false)?.approved;
    found.retain(|s| s.adr.status.active());
    Ok(found)
}

/// `text` with its header's status line replaced by `new`, and nothing else changed.
fn with_status(text: &str, new: &str) -> String {
    let mut done = false;
    text.split_inclusive('\n')
        .enumerate()
        .map(|(i, line)| {
            let content = line.trim_end_matches(['\n', '\r']);
            let status = content.starts_with("Status: ") || (content.starts_with("ADR-") && content.contains(" - Status: "));
            if i > 0 && !done && status {
                done = true;
                format!("{new}{}", &line[content.len()..])
            } else {
                line.to_string()
            }
        })
        .collect()
}

/// Writes a file that must not exist yet.
fn create(path: &Path, text: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .and_then(|()| std::fs::OpenOptions::new().write(true).create_new(true).open(path))
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Moves an approved ADR to `to` with a new status line, and records the approval.
fn restate(wiki: &Path, stored: &Stored, status: Status, note: &str) -> Result<PathBuf, String> {
    let text = with_status(&stored.adr.text, &format!("{} - Status: {}", stored.id, status.as_str()));
    let name = stored.path.file_name().unwrap_or_default();
    let to = folder_of(wiki, status.archived()).join(name);
    if to == stored.path {
        std::fs::write(&to, &text).map_err(|e| format!("{}: {e}", to.display()))?;
    } else {
        create(&to, &text)?;
        std::fs::remove_file(&stored.path).map_err(|e| format!("{}: {e}", stored.path.display()))?;
    }
    append_approval(wiki, &stored.id, &text, status, note)?;
    Ok(to)
}

/// Asks the owner: gets the full text and the question, and answers whether to go on.
pub type Confirm<'a> = dyn FnMut(&str, &str) -> Result<bool, String> + 'a;

/// Adds a draft to the store, when `confirm` agrees: it gets the next id, and the ADRs it
/// supersedes are archived. Returns the id and file, or None when declined.
/// Records drafts that wait for the owner's approval in `adr/pending.tsv` (draft path, title,
/// run, time), so they can be listed without reading run logs.
pub fn add_pending(wiki: &Path, drafts: &[(PathBuf, String)], run: &str) -> Result<(), String> {
    let dir = wiki.join(DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut rows = std::fs::read_to_string(dir.join(PENDING)).unwrap_or_default();
    for (path, text) in drafts {
        let title = parse(text).map(|a| a.title).unwrap_or_default();
        let clean = |s: &str| s.replace(['\t', '\n'], " ");
        rows.push_str(&format!("{}\t{}\t{}\t{}\n", clean(&path.display().to_string()), clean(&title), clean(run), telemetry::now_ms()));
    }
    let file = dir.join(PENDING);
    std::fs::write(&file, rows).map_err(|e| format!("{}: {e}", file.display()))
}

/// The drafts that wait for approval, with their full text, oldest first. A draft whose file is
/// gone is dropped from the list, so deleting a draft file discards it.
pub fn pending(wiki: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let file = wiki.join(DIR).join(PENDING);
    let Ok(rows) = std::fs::read_to_string(&file) else { return Ok(vec![]) };
    let mut kept = String::new();
    let mut found = Vec::new();
    for row in rows.lines() {
        let path = PathBuf::from(row.split('\t').next().unwrap_or_default());
        if let Ok(text) = std::fs::read_to_string(&path) {
            if !found.iter().any(|(p, _): &(PathBuf, String)| *p == path) {
                kept.push_str(row);
                kept.push('\n');
                found.push((path, text));
            }
        }
    }
    if kept != rows {
        std::fs::write(&file, kept).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    Ok(found)
}

/// Takes an approved draft off the pending list.
fn remove_pending(wiki: &Path, draft: &Path) -> Result<(), String> {
    let file = wiki.join(DIR).join(PENDING);
    let Ok(rows) = std::fs::read_to_string(&file) else { return Ok(()) };
    let same = |row: &str| {
        let p = Path::new(row.split('\t').next().unwrap_or_default());
        p == draft || (p.canonicalize().ok().is_some() && p.canonicalize().ok() == draft.canonicalize().ok())
    };
    let kept: String = rows.lines().filter(|r| !same(r)).map(|r| format!("{r}\n")).collect();
    std::fs::write(&file, kept).map_err(|e| format!("{}: {e}", file.display()))
}

pub fn approve(wiki: &Path, draft: &Path, note: &str, max: usize, confirm: &mut Confirm) -> Result<Option<(String, PathBuf)>, String> {
    let at = |e: String| format!("{}: {e}", draft.display());
    // Read once, so that what is shown is what is stored.
    let text = std::fs::read_to_string(draft).map_err(|e| at(e.to_string()))?;
    let adr = parse(&text).map_err(at)?;
    if adr.draft.is_none() {
        return Err(at("not a draft (`# ADR-draft-N:`)".into()));
    }
    let mut in_force = load(wiki, false)?.approved;
    let mut superseded = Vec::new();
    for id in adr.supersedes.iter().collect::<BTreeSet<_>>() {
        let i = in_force
            .iter()
            .position(|s| s.id == *id)
            .ok_or_else(|| at(format!("it supersedes {id}, which is not an approved ADR in the store")))?;
        superseded.push(in_force.swap_remove(i));
    }
    let mut highest = 0;
    for archived in [false, true] {
        for path in files(&folder_of(wiki, archived))? {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let digits: String = name.strip_prefix("ADR-").unwrap_or_default().chars().take_while(char::is_ascii_digit).collect();
            highest = highest.max(digits.parse::<u64>().unwrap_or(0));
        }
    }
    let id = format!("ADR-{:03}", highest + 1);
    let (title_line, rest) = text.split_at(text.find('\n').unwrap_or(text.len()));
    let after_name = title_line.find(':').map_or("", |i| &title_line[i..]);
    let new = with_status(&format!("# {id}{after_name}{rest}"), &format!("{id} - Status: accepted"));
    if new.len() > max {
        return Err(at(format!("{} bytes, over the limit of {max} (ISSUE2PR_ADR_BYTES)", new.len())));
    }
    let mut question = format!("Approve ADR \"{}\"? [y/N]", adr.title);
    if !superseded.is_empty() {
        let ids: Vec<&str> = superseded.iter().map(|s| s.id.as_str()).collect();
        question = format!("This supersedes {}, which will be archived.\n{question}", ids.join(", "));
    }
    if !confirm(&text, &question)? {
        return Ok(None);
    }
    let path = folder_of(wiki, false).join(format!("{id}-{}-{}.md", adr.date, slug(&adr.title)));
    create(&path, &new)?;
    append_approval(wiki, &id, &new, Status::Accepted, note)?;
    for old in &superseded {
        restate(wiki, old, Status::Superseded, &format!("by {id}"))?;
    }
    remove_pending(wiki, draft)?;
    Ok(Some((id, path)))
}

/// Changes the status of an approved ADR, when `confirm` agrees; superseded and rejected ADRs
/// go to the archive. Returns the file, or None when declined.
pub fn set_status(wiki: &Path, id: &str, status: Status, by: Option<&str>, confirm: &mut Confirm) -> Result<Option<PathBuf>, String> {
    if status == Status::Proposed {
        return Err("an approved ADR cannot be set back to proposed".into());
    }
    let mut all = load(wiki, false)?.approved;
    all.extend(load(wiki, true)?.approved);
    let stored = all
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| format!("{id} is not an approved ADR (see `issue2pr adr check`)"))?;
    if stored.adr.status == status {
        return Err(format!("{id} is already {}", status.as_str()));
    }
    if let Some(by) = by {
        if status != Status::Superseded {
            return Err("--by goes with the status `superseded` only".into());
        }
        if by == id || !all.iter().any(|s| s.id == by) {
            return Err(format!("--by {by} does not name another approved ADR"));
        }
    }
    let question = format!(
        "Change {id} \"{}\" from {} to {}? [y/N]",
        stored.adr.title,
        stored.adr.status.as_str(),
        status.as_str()
    );
    if !confirm(&stored.adr.text, &question)? {
        return Ok(None);
    }
    let note = by.map_or_else(String::new, |by| format!("by {by}"));
    restate(wiki, stored, status, &note).map(Some)
}

/// What is wrong with the store: files that are not approved ADRs, files over `max` bytes, and
/// too many active ADRs. One line each.
pub fn check(wiki: &Path, max: usize) -> Result<Vec<String>, String> {
    let mut problems = Vec::new();
    let mut in_force = 0;
    for archived in [false, true] {
        let folder = load(wiki, archived)?;
        for (path, reason) in &folder.problems {
            problems.push(format!("{}: {reason}", path.display()));
        }
        let approved = folder.approved.iter().map(|s| &s.path);
        for path in approved.chain(folder.problems.iter().map(|(path, _)| path)) {
            let bytes = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
            if bytes > max as u64 {
                problems.push(format!("{}: {bytes} bytes, over the limit of {max}", path.display()));
            }
        }
        if !archived {
            in_force = folder.approved.iter().filter(|s| s.adr.status.active()).count();
        }
    }
    if in_force > MAX_ACTIVE {
        problems.push(format!("{in_force} active ADRs, more than {MAX_ACTIVE}"));
    }
    Ok(problems)
}

/// What to look for. With no terms and no paths, the query lists the index.
pub struct Query<'a> {
    /// An ADR matches when one of these is in its title, tags or body, ignoring case.
    pub terms: &'a [String],
    /// An ADR also matches when one of its paths overlaps one of these.
    pub paths: &'a [String],
    /// Also search the archived ADRs.
    pub archive: bool,
}

/// The answer to a query.
pub struct QueryReport {
    /// What to print, without a final newline.
    pub text: String,
    /// Why the query could not be logged.
    pub warning: Option<String>,
}

/// Whether one of the two paths is a prefix of the other.
fn overlap(a: &str, b: &str) -> bool {
    let [a, b] = [a, b].map(|p| p.strip_prefix("./").unwrap_or(p));
    // `src/uart` covers `src/uart/x.rs` but not `src/uart2.rs`.
    let covers = |dir: &str, path: &str| {
        path.starts_with(dir) && (dir.ends_with('/') || path.len() == dir.len() || path[dir.len()..].starts_with('/'))
    };
    !a.is_empty() && !b.is_empty() && (covers(a, b) || covers(b, a))
}

/// Whether one of the lowercased `terms` is in the ADR, or one of `paths` overlaps its paths.
fn matches(adr: &Adr, terms: &[String], paths: &[String]) -> bool {
    let body: Vec<&str> = adr.text.lines().skip_while(|l| !l.starts_with("## ")).collect();
    let mut texts = vec![adr.title.to_lowercase(), body.join("\n").to_lowercase()];
    texts.extend(adr.tags.iter().map(|t| t.to_lowercase()));
    terms.iter().any(|term| texts.iter().any(|t| t.contains(term.as_str())))
        || paths.iter().any(|p| adr.paths.iter().any(|own| overlap(own, p)))
}

/// Answers a query with the approved ADRs that match, and logs it to `queries.jsonl`, when the
/// store exists.
pub fn query(wiki: &Path, q: &Query, run: Option<&str>, block: Option<&str>) -> Result<QueryReport, String> {
    let mut found = active(wiki)?;
    if q.archive {
        found.extend(load(wiki, true)?.approved);
    }
    found.sort_by_key(|s| number(&s.id));
    let index = q.terms.is_empty() && q.paths.is_empty();
    if !index {
        let terms: Vec<String> = q.terms.iter().map(|t| t.to_lowercase()).collect();
        found.retain(|s| matches(&s.adr, &terms, q.paths));
    }
    let shown: Vec<String> = found
        .iter()
        .map(|s| {
            let a = &s.adr;
            if index {
                let mark = if s.archived { "  [archived]" } else { "" };
                format!("{}  {}  | tags: {} | paths: {}{mark}", s.id, a.title, a.tags.join(", "), a.paths.join(", "))
            } else if s.archived {
                format!("[archived: {}]\n{}", a.status.as_str(), a.text.trim_end())
            } else {
                a.text.trim_end().to_string()
            }
        })
        .collect();
    let text = if shown.is_empty() { "No ADRs.".into() } else { shown.join(if index { "\n" } else { "\n\n" }) };
    let dir = wiki.join(DIR);
    // A query by hand must not create the folder.
    let warning = if dir.is_dir() {
        // Only ADRs shown in full count as seen; an index line is only a title.
        let ids: Vec<&str> = found.iter().map(|s| s.id.as_str()).collect();
        let (full, listed) = if index { (vec![], ids) } else { (ids, vec![]) };
        let record = json!({"time": telemetry::now_ms(), "run": run, "block": block,
            "terms": q.terms, "paths": q.paths, "archive": q.archive, "ids": full, "listed": listed});
        telemetry::append_line(&dir.join(QUERIES), &record).err()
    } else {
        None
    };
    Ok(QueryReport { text, warning })
}

/// Logs to `misses.jsonl` each active ADR that covers one of the files a run changed but that
/// none of its queries showed. Returns the run's `adr` summary, or None without a store.
pub fn finish_run(wiki: &Path, run: &str, changed: &[String]) -> Result<Option<Value>, String> {
    let dir = wiki.join(DIR);
    if !dir.is_dir() {
        return Ok(None);
    }
    let log = std::fs::read_to_string(dir.join(QUERIES)).unwrap_or_default();
    let mut queries = 0u64;
    let mut shown = BTreeSet::new();
    let mut terms: Vec<String> = Vec::new();
    for record in log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        if record["run"].as_str() != Some(run) {
            continue;
        }
        queries += 1;
        let strings = |key: &str| record[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>();
        shown.extend(strings("ids"));
        for term in strings("terms") {
            if !terms.contains(&term) {
                terms.push(term);
            }
        }
    }
    let mut missed = Vec::new();
    let mut in_force = active(wiki)?;
    in_force.sort_by_key(|s| number(&s.id));
    for s in in_force.iter().filter(|s| !shown.contains(&s.id)) {
        let files: Vec<&String> = changed.iter().filter(|f| s.adr.paths.iter().any(|p| overlap(p, f))).collect();
        if files.is_empty() {
            continue;
        }
        let record = json!({"time": telemetry::now_ms(), "run": run, "id": s.id, "files": files, "terms": terms});
        telemetry::append_line(&dir.join(MISSES), &record)?;
        missed.push(s.id.clone());
    }
    Ok(Some(json!({ "queries": queries, "ids": shown, "misses": missed })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("issue2pr-adr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn draft(title: &str, paths: &str, extra: &str) -> String {
        format!(
            "# ADR-draft-1: {title} (2026-11-29)\n\nStatus: proposed\nTags: uart, Ownership\nPaths: {paths}\n{extra}\n\
             ## Context\nTwo tasks share a port.\n\n```\n## not a section\n```\n## Decision\nOne Owner.\n## Rejected\nA lock.\n## Consequences\nNone.\n"
        )
    }

    /// Approves a draft with `text`, and returns the id and file.
    fn add(wiki: &Path, text: &str) -> (String, PathBuf) {
        let file = wiki.join("draft.md");
        fs::write(&file, text).unwrap();
        approve(wiki, &file, "ok", DEFAULT_BYTES, &mut |_, _| Ok(true)).unwrap().unwrap()
    }

    fn ask(wiki: &Path, terms: &[&str], paths: &[&str], archive: bool) -> String {
        let terms: Vec<String> = terms.iter().map(|t| t.to_string()).collect();
        let paths: Vec<String> = paths.iter().map(|t| t.to_string()).collect();
        query(wiki, &Query { terms: &terms, paths: &paths, archive }, Some("run-1"), Some("architect")).unwrap().text
    }

    fn rows(wiki: &Path) -> Vec<String> {
        fs::read_to_string(wiki.join("adr/approvals.tsv")).unwrap_or_default().lines().map(String::from).collect()
    }

    #[test]
    fn a_stop_counts_only_when_the_gate_ended_the_run() {
        let run = folder("stop");
        record_stop(&run, "gate", 2).unwrap();
        let end = |block: &str, ok: bool| json!({"event": "block_end", "block": block, "ok": ok});
        let events = [end("work", true), end("gate", false), end("outer", false)];
        let stop = gate_stop(&run, &events).unwrap();
        assert_eq!(stop, json!({"block": "gate", "drafts": 2, "drafts_dir": run.join("adr")}));
        assert!(gate_stop(&run, &[end("work", false), end("gate", false)]).is_none());
        assert!(gate_stop(&run, &[end("gate", true)]).is_none());
        assert!(gate_stop(&folder("no-stop"), &events).is_none());
    }

    #[test]
    fn drafts_stay_pending_until_approved_or_deleted() {
        let wiki = folder("pending");
        let run = folder("pending-run");
        let (a, b) = (run.join("draft-a.md"), run.join("draft-b.md"));
        let text = draft("A thing", "src/", "");
        fs::write(&a, &text).unwrap();
        fs::write(&b, &text).unwrap();
        add_pending(&wiki, &[(a.clone(), text.clone()), (b.clone(), text.clone())], "run-1").unwrap();
        assert_eq!(pending(&wiki).unwrap().iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(), [a.clone(), b.clone()]);
        fs::remove_file(&b).unwrap();
        assert_eq!(pending(&wiki).unwrap().len(), 1);
        approve(&wiki, &a, "", DEFAULT_BYTES, &mut |_, _| Ok(true)).unwrap().unwrap();
        assert!(pending(&wiki).unwrap().is_empty());
    }

    #[test]
    fn paths_overlap_by_component() {
        assert!(overlap("src/uart", "src/uart/tx.rs"));
        assert!(overlap("src/uart/", "src/uart/tx.rs"));
        assert!(overlap("src/uart/tx.rs", "src/uart"));
        assert!(!overlap("src/uart", "src/uart2.rs"));
    }

    #[test]
    fn control_characters_are_refused() {
        assert!(parse("# ADR-001: T (2026-11-29)\n\x1b[8mhidden").unwrap_err().contains("control character"));
    }

    #[test]
    fn sha256_matches_the_published_vectors() {
        assert_eq!(sha256(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    const STORED: &str = "# ADR-012: One owner per UART (2026-11-29)\n\nADR-012 - Status: accepted\nTags: uart, ownership\n\
        Paths: src/uart/, crates/core/src/run.rs\nSupersedes: ADR-004\n\n## Context\nc\n## Decision\nd\n## Rejected\nr\n## Consequences\nq\n";

    #[test]
    fn a_stored_adr_and_a_draft_parse() {
        let adr = parse(STORED).unwrap();
        assert_eq!(adr.id.as_deref(), Some("ADR-012"));
        assert_eq!((adr.title.as_str(), adr.date.as_str()), ("One owner per UART", "2026-11-29"));
        assert_eq!(adr.status, Status::Accepted);
        assert_eq!(adr.tags, ["uart", "ownership"]);
        assert_eq!(adr.paths, ["src/uart/", "crates/core/src/run.rs"]);
        assert_eq!(adr.supersedes, ["ADR-004"]);
        let adr = parse(&draft("A", "src/", "Promoted to: docs/a.md\n")).unwrap();
        assert_eq!((adr.id, adr.draft, adr.status), (None, Some(1), Status::Proposed));
        assert_eq!(adr.promoted_to.as_deref(), Some("docs/a.md"));
    }

    #[test]
    fn each_missing_part_is_named_with_its_line() {
        for (removed, line, what) in [
            ("# ADR-012: One owner per UART (2026-11-29)\n", 1, "title"),
            ("ADR-012 - Status: accepted\n", 7, "status line"),
            ("Tags: uart, ownership\n", 7, "Tags"),
            ("Paths: src/uart/, crates/core/src/run.rs\n", 7, "Paths"),
            ("## Context\n", 14, "## Context"),
            ("## Decision\n", 14, "## Decision"),
            ("## Rejected\n", 14, "## Rejected"),
            ("## Consequences\n", 14, "## Consequences"),
        ] {
            let mut text = STORED.replace(removed, "");
            // Without the first section heading, its text would be a stray header line.
            if removed == "## Context\n" {
                text = text.replace("\nc\n", "\n");
                text.push_str("c\n");
            }
            let error = parse(&text).unwrap_err();
            assert!(error.starts_with(&format!("line {line}: ")) && error.contains(what), "{removed:?}: {error}");
        }
        assert!(parse(&STORED.replace("ADR-012 - Status", "ADR-011 - Status")).unwrap_err().starts_with("line 3: "));
        assert!(parse(&STORED.replace("accepted", "proposed")).unwrap_err().starts_with("line 3: "));
        assert!(parse(&format!("{STORED}## Extra\n")).unwrap_err().contains("## Extra"));
    }

    #[test]
    fn the_gate_passes_a_report_without_drafts() {
        let run = folder("gate-none");
        for report in ["ADRs: 0\n\n## Plan\n", "## Plan\n", "```\nADRs: 3\n```\n"] {
            assert_eq!(gate(report, Some(&run), DEFAULT_BYTES).unwrap(), vec![]);
        }
        assert_eq!(fs::read_dir(&run).unwrap().count(), 0);
        assert!(gate("ADRs: some\n", Some(&run), DEFAULT_BYTES).is_err());
    }

    #[test]
    fn the_gate_writes_each_draft() {
        let run = folder("gate-two");
        let (a, b) = (draft("One owner", "src/", ""), draft("One owner", "docs/", "").replace("draft-1", "draft-2"));
        let report = format!("Preamble\nADRs: 2\n\n## Draft ADRs\n\n{a}\n{b}\n## Wiki\n- x\n");
        let written = gate(&report, Some(&run), DEFAULT_BYTES).unwrap();
        assert_eq!(written, [(run.join("adr/draft-one-owner.md"), a.clone()), (run.join("adr/draft-one-owner-2.md"), b.clone())]);
        assert_eq!(fs::read_to_string(&written[1].0).unwrap(), b);
    }

    #[test]
    fn the_gate_writes_nothing_when_a_draft_is_wrong() {
        let run = folder("gate-bad");
        let good = draft("Good", "src/", "");
        let bad = draft("Bad", "src/", "").replace("## Rejected\n", "");
        let report = |n: usize, body: &str| format!("ADRs: {n}\n## Draft ADRs\n{body}");
        let error = |report: String, max| gate(&report, Some(&run), max).unwrap_err();
        assert!(error(report(2, &good), DEFAULT_BYTES).contains("has 1 draft"));
        assert!(error(report(1, &good), 50).contains("over the limit"));
        assert!(error(report(2, &format!("{good}{bad}")), DEFAULT_BYTES).starts_with("draft 2: line "));
        assert!(error("ADRs: 1\n".into(), DEFAULT_BYTES).contains("## Draft ADRs"));
        assert!(gate(&report(1, &good), None, DEFAULT_BYTES).unwrap_err().contains("ISSUE2PR_RUN_DIR"));
        assert_eq!(fs::read_dir(&run).unwrap().count(), 0);
    }

    #[test]
    fn approval_adds_a_row_and_an_edited_file_is_refused() {
        let wiki = folder("approve");
        let text = draft("One owner", "src/uart/", "");
        let file = wiki.join("draft.md");
        fs::write(&file, &text).unwrap();
        let mut asked = Vec::new();
        let declined = approve(&wiki, &file, "", DEFAULT_BYTES, &mut |full, question| {
            asked.push((full.to_string(), question.to_string()));
            Ok(false)
        });
        assert_eq!(declined.unwrap(), None);
        assert_eq!(asked, [(text.clone(), "Approve ADR \"One owner\"? [y/N]".to_string())]);
        assert!(!wiki.join("adr").exists());

        let (id, path) = add(&wiki, &text);
        assert_eq!(id, "ADR-001");
        assert_eq!(path, wiki.join("adr/ADR-001-2026-11-29-one-owner.md"));
        let stored = fs::read_to_string(&path).unwrap();
        assert_eq!(stored, text.replace("ADR-draft-1", "ADR-001").replace("Status: proposed", "ADR-001 - Status: accepted"));
        let row = rows(&wiki);
        assert_eq!(row.len(), 1);
        assert!(row[0].starts_with(&format!("ADR-001\t{}\taccepted\t", sha256(stored.as_bytes()))) && row[0].ends_with("\tok"));
        assert_eq!(check(&wiki, DEFAULT_BYTES).unwrap(), Vec::<String>::new());
        assert!(check(&wiki, 10).unwrap()[0].contains("over the limit"));

        fs::write(&path, stored.replace("One Owner.", "Two owners.")).unwrap();
        assert_eq!(ask(&wiki, &["uart"], &[], false), "No ADRs.");
        let problems = check(&wiki, DEFAULT_BYTES).unwrap();
        assert!(problems.len() == 1 && problems[0].contains("changed after its approval"), "{problems:?}");
        let refused = set_status(&wiki, "ADR-001", Status::Rejected, None, &mut |_, _| Ok(true));
        assert!(refused.unwrap_err().contains("not an approved ADR"));

        fs::write(wiki.join("adr/ADR-002-by-hand.md"), STORED.replace("ADR-012", "ADR-002")).unwrap();
        assert!(check(&wiki, DEFAULT_BYTES).unwrap().iter().any(|p| p.contains("no approval row")));
        assert_eq!(ask(&wiki, &[], &[], true), "No ADRs.");
    }

    #[test]
    fn superseding_archives_the_old_adr() {
        let wiki = folder("supersede");
        let file = wiki.join("draft.md");
        fs::write(&file, draft("New", "src/", "Supersedes: ADR-001\n")).unwrap();
        let missing = approve(&wiki, &file, "", DEFAULT_BYTES, &mut |_, _| panic!("asked"));
        assert!(missing.unwrap_err().contains("ADR-001"));

        let (_, old) = add(&wiki, &draft("Old", "src/", ""));
        let before = fs::read_to_string(&old).unwrap();
        let (id, _) = add(&wiki, &draft("New", "src/", "Supersedes: ADR-001\n"));
        assert_eq!(id, "ADR-002");
        assert!(!old.exists());
        let archived = wiki.join("adr/archive").join(old.file_name().unwrap());
        assert_eq!(fs::read_to_string(archived).unwrap(), before.replace("Status: accepted", "Status: superseded"));
        let rows = rows(&wiki);
        assert_eq!(rows.len(), 3);
        assert!(rows[2].starts_with("ADR-001\t") && rows[2].contains("\tsuperseded\t") && rows[2].ends_with("\tby ADR-002"));
        assert_eq!(check(&wiki, DEFAULT_BYTES).unwrap(), Vec::<String>::new());
        assert_eq!(add(&wiki, &draft("Third", "src/", "")).0, "ADR-003");
    }

    #[test]
    fn a_status_change_moves_the_file() {
        let wiki = folder("status");
        let (_, path) = add(&wiki, &draft("One", "src/", ""));
        let yes = &mut |_: &str, _: &str| Ok(true);
        assert!(set_status(&wiki, "ADR-001", Status::Proposed, None, yes).is_err());
        assert!(set_status(&wiki, "ADR-001", Status::Accepted, None, yes).is_err());
        assert!(set_status(&wiki, "ADR-001", Status::Superseded, Some("ADR-001"), yes).is_err());
        assert_eq!(set_status(&wiki, "ADR-001", Status::Rejected, None, &mut |_, _| Ok(false)).unwrap(), None);
        assert!(path.exists());
        let moved = set_status(&wiki, "ADR-001", Status::Rejected, None, yes).unwrap().unwrap();
        assert!(!path.exists() && moved.starts_with(wiki.join("adr/archive")));
        assert!(fs::read_to_string(&moved).unwrap().contains("ADR-001 - Status: rejected"));
        assert_eq!(set_status(&wiki, "ADR-001", Status::Promoted, None, yes).unwrap(), Some(path.clone()));
        assert!(path.exists() && !moved.exists());
        assert_eq!(rows(&wiki).len(), 3);
    }

    #[test]
    fn queries_show_the_matching_adrs_and_are_logged() {
        let wiki = folder("query");
        assert_eq!(ask(&wiki, &[], &[], false), "No ADRs.");
        assert!(!wiki.join("adr").exists());
        add(&wiki, &draft("Serial", "src/uart/", ""));
        add(&wiki, &draft("Timer", "src/timer.rs", "").replace("uart, Ownership", "clock"));
        set_status(&wiki, "ADR-001", Status::Rejected, None, &mut |_, _| Ok(true)).unwrap();
        add(&wiki, &draft("Buffers", "src/buf/", "").replace("uart, Ownership", "memory"));

        assert_eq!(
            ask(&wiki, &[], &[], false),
            "ADR-002  Timer  | tags: clock | paths: src/timer.rs\nADR-003  Buffers  | tags: memory | paths: src/buf/"
        );
        assert!(ask(&wiki, &[], &[], true).starts_with("ADR-001  Serial  | tags: uart, Ownership | paths: src/uart/  [archived]\n"));
        let timer = ask(&wiki, &["CLOCK"], &[], false);
        assert!(timer.starts_with("# ADR-002: Timer") && !timer.contains("ADR-003"));
        assert!(ask(&wiki, &["one owner"], &[], false).contains("ADR-003"));
        // A path matches when either one covers the other, by whole path components.
        assert!(ask(&wiki, &[], &["./src/buf/ring.rs"], false).starts_with("# ADR-003"));
        assert!(ask(&wiki, &[], &["src/timer.rs"], false).starts_with("# ADR-002"));
        assert_eq!(ask(&wiki, &[], &["src/tim"], false), "No ADRs.");
        assert_eq!(ask(&wiki, &["serial"], &["src/uart/"], false), "No ADRs.");
        assert!(ask(&wiki, &["serial"], &[], true).starts_with("[archived: rejected]\n# ADR-001"));

        let log = fs::read_to_string(wiki.join("adr/queries.jsonl")).unwrap();
        let mut last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert!(last.as_object_mut().unwrap().remove("time").unwrap().as_u64().unwrap() > 0);
        assert_eq!(
            last,
            json!({"run": "run-1", "block": "architect", "terms": ["serial"], "paths": [], "archive": true, "ids": ["ADR-001"], "listed": []})
        );
        assert_eq!(check(&wiki, DEFAULT_BYTES).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn check_reports_too_many_active_adrs() {
        let wiki = folder("many");
        for i in 0..=MAX_ACTIVE {
            add(&wiki, &draft(&format!("Number {i}"), "src/", ""));
        }
        assert_eq!(check(&wiki, DEFAULT_BYTES).unwrap(), ["21 active ADRs, more than 20"]);
    }

    #[test]
    fn a_relevant_adr_that_was_never_shown_is_a_miss() {
        let wiki = folder("miss");
        assert_eq!(finish_run(&wiki, "run-1", &[]).unwrap(), None);
        add(&wiki, &draft("Serial", "src/uart/", ""));
        add(&wiki, &draft("Timer", "src/timer.rs", "").replace("uart, Ownership", "clock"));
        add(&wiki, &draft("Buffers", "src/buf/", ""));
        ask(&wiki, &["clock"], &[], false);
        let changed = ["src/uart/tx.rs".to_string(), "src/timer.rs".to_string(), "README.md".to_string()];
        assert_eq!(
            finish_run(&wiki, "run-1", &changed).unwrap(),
            Some(json!({"queries": 1, "ids": ["ADR-002"], "misses": ["ADR-001"]}))
        );
        let log = fs::read_to_string(wiki.join("adr/misses.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 1);
        let mut miss: Value = serde_json::from_str(log.trim()).unwrap();
        miss.as_object_mut().unwrap().remove("time");
        assert_eq!(miss, json!({"run": "run-1", "id": "ADR-001", "files": ["src/uart/tx.rs"], "terms": ["clock"]}));
    }
}
