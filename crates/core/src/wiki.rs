//! The wiki: facts about a repository, each tied to the code it cites, kept between runs.
//!
//! A report cites a fact as a bullet, `` - `path:line`: claim ``, followed by indented lines
//! whose backticked pieces are the code the claim rests on. The facts are kept in
//! `entries.tsv` in the wiki folder. A fact stays valid while all of its pieces are still in
//! the cited file, wherever they moved to and however the whitespace changed. A match proves
//! the code is there, not that the claim is true: `wiki check` (see `claims`) asks a small model
//! whether the cited lines support the claim, and keeps its verdict on the entry.

use crate::{process, telemetry};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const FILE: &str = "entries.tsv";
const QUERIES: &str = "queries.jsonl";
const HEADER: &str = "path\tline\tlines\tsnippet\tclaim\tcommit\tblock\trun\tadded\tverdict\toffset";
/// The header of a file without the `offset` column, which is still read.
const VERDICT_HEADER: &str = "path\tline\tlines\tsnippet\tclaim\tcommit\tblock\trun\tadded\tverdict";
/// The header of a file without the `verdict` column, which is still read.
const UNCHECKED_HEADER: &str = "path\tline\tlines\tsnippet\tclaim\tcommit\tblock\trun\tadded";
/// The header of a file without the `lines` and `verdict` columns, which is still read.
const OLD_HEADER: &str = "path\tline\tsnippet\tclaim\tcommit\tblock\trun\tadded";
const GIT_LIMIT: Duration = Duration::from_secs(120);

/// A cited bullet of a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cited {
    /// The cited file, relative to the repository root.
    pub path: String,
    /// The cited line, counted from 1 (the first one of a range).
    pub line: usize,
    /// How many lines the cited range covers, 1 for a single line.
    pub lines: usize,
    /// The code fragments the claim rests on, one per line.
    pub snippet: String,
    /// What the report says about the code.
    pub claim: String,
}

/// A fact kept in the wiki.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The cited file, relative to the repository root.
    pub path: String,
    /// The line of the longest fragment when the entry was added.
    pub line: usize,
    /// How many lines the cited range covers, 1 for a single line.
    pub lines: usize,
    /// The code fragments the claim rests on, one per line.
    pub snippet: String,
    /// What is said about the code, without the code it cites.
    pub claim: String,
    /// The commit that was checked out when the entry was added.
    pub commit: String,
    /// The pipeline block that reported it.
    pub block: String,
    /// The run that reported it.
    pub run: String,
    /// When it was added, in milliseconds since the Unix epoch.
    pub added: u64,
    /// What the claim check said, as `<supported|unsupported> v<checker> <hash of the code>`
    /// (see `verdict`), or empty when not checked yet. It is cleared when the claim or the snippet
    /// changes, and counts only while the checker and the cited code are the same.
    pub verdict: String,
    /// How many lines the cited range starts above `line`, so that the range moves with its code.
    pub offset: usize,
}

impl Entry {
    /// The first line of the cited range, when its longest fragment is at `line` now.
    pub fn start(&self, line: usize) -> usize {
        line.saturating_sub(self.offset).max(1)
    }
}

/// The version of the claim check. A verdict of another version counts as unchecked.
/// 1 judged the fragments alone; 2 judges the whole cited range.
pub const CHECKER: u32 = 2;

/// The stored verdict `word` (SUPPORTED or UNSUPPORTED) of this checker on `code`.
pub fn verdict(word: &str, code: &str) -> String {
    format!("{word} v{CHECKER} {:016x}", hash(code))
}

/// The verdict of the entry, when this checker made it on this `code` (the entry's cited lines
/// now); None when it is unchecked, from another checker, or on other code.
pub fn current_verdict<'a>(entry: &'a Entry, code: &str) -> Option<&'a str> {
    let mut parts = entry.verdict.split(' ');
    let (word, version, sum) = (parts.next()?, parts.next()?, parts.next()?);
    let current = parts.next().is_none()
        && matches!(word, SUPPORTED | UNSUPPORTED)
        && version == format!("v{CHECKER}")
        && sum == format!("{:016x}", hash(code));
    current.then_some(word)
}

/// Whether the entry is valid under `repo` and the claim check found its claim unsupported.
pub fn is_unsupported(repo: &Path, entry: &Entry) -> bool {
    cited(repo, entry).is_some_and(|c| current_verdict(entry, &c.code) == Some(UNSUPPORTED))
}

/// FNV-1a of the code with its whitespace collapsed, so a reformat keeps the verdict.
fn hash(code: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in collapse(code).bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The cited range of a valid entry, where it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitedCode {
    /// Where the longest fragment is.
    pub line: usize,
    /// The first and last line of the range, within the file.
    pub start: usize,
    pub end: usize,
    /// The lines of the range.
    pub code: String,
}

/// The verdict of a claim whose snippet supports it.
pub const SUPPORTED: &str = "supported";
/// The verdict of a claim whose snippet does not support it. A query hides such an entry.
pub const UNSUPPORTED: &str = "unsupported";

/// Whether an entry still matches the code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Every fragment is in the file; `line` is where the longest one is now.
    Valid { line: usize },
    /// The file or one of the fragments is gone.
    Stale,
}

/// What `add` did with a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddReport {
    /// Cited bullets in the report.
    pub found: usize,
    /// New entries.
    pub added: usize,
    /// Entries that replaced one with the same path and either the same snippet or the same
    /// current line.
    pub replaced: usize,
    /// Bullets that do not match the code, and were not kept.
    pub rejected: usize,
}

/// What `prune` did with the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneReport {
    /// Stale entries removed.
    pub removed: usize,
    /// Entries dropped because a newer one has the same path and either the same snippet or the
    /// same current line.
    pub merged: usize,
}

/// The wiki folder for the repository named `repo`. `setting` is `ISSUE2PR_WIKI`: a folder, or
/// `off` or empty for no wiki. Unset, it is `wiki/<repo>` in the factory, when there is one.
pub fn folder(setting: Option<&OsStr>, factory: Option<&Path>, repo: &str) -> Option<PathBuf> {
    match setting {
        Some(s) if s.is_empty() || s == "off" => None,
        Some(s) => Some(PathBuf::from(s)),
        None => factory.map(|root| root.join("wiki").join(repo)),
    }
}

/// The entries of the wiki folder `wiki`. A missing or empty file holds none.
pub fn read(wiki: &Path) -> Result<Vec<Entry>, String> {
    let file = wiki.join(FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    if text.is_empty() {
        return Ok(vec![]);
    }
    let mut lines = text.strip_suffix('\n').unwrap_or(&text).split('\n');
    let layout = match lines.next() {
        Some(HEADER) => Layout::Current,
        Some(VERDICT_HEADER) => Layout::Verdict,
        Some(UNCHECKED_HEADER) => Layout::Unchecked,
        Some(OLD_HEADER) => Layout::Old,
        _ => return Err(format!("{}:1: the header is not `{}`", file.display(), HEADER.replace('\t', " "))),
    };
    lines
        .enumerate()
        .map(|(i, line)| parse_row(line, layout).map_err(|e| format!("{}:{}: {e}", file.display(), i + 2)))
        .collect()
}

/// The number of entries, or None when the file cannot be read.
pub fn count(wiki: &Path) -> Option<usize> {
    read(wiki).ok().map(|entries| entries.len())
}

/// The `wiki` summary of a run: the entries at its start and now, the entries pruned at its
/// start, and the queries it made, in total and by block, from `queries.jsonl`.
pub fn summary(wiki: &Path, run: &str, entries_at_start: Option<usize>, pruned: Option<usize>) -> serde_json::Value {
    let log = std::fs::read_to_string(wiki.join(QUERIES)).unwrap_or_default();
    let (mut queries, mut shown) = (0u64, 0u64);
    // Queries and shown entries by block.
    let mut blocks: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for record in log.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()) {
        if record["run"].as_str() != Some(run) {
            continue;
        }
        let n = record["shown"].as_u64().unwrap_or(0);
        queries += 1;
        shown += n;
        if let Some(block) = record["block"].as_str() {
            let total = blocks.entry(block.to_string()).or_default();
            total.0 += 1;
            total.1 += n;
        }
    }
    let blocks: serde_json::Map<String, serde_json::Value> = blocks
        .into_iter()
        .map(|(block, (queries, shown))| (block, json!({ "queries": queries, "shown": shown })))
        .collect();
    json!({
        "entries_start": entries_at_start,
        "entries_end": count(wiki),
        "pruned": pruned,
        "queries": queries,
        "shown": shown,
        "blocks": blocks,
    })
}

/// The columns of a file, by its header.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Current,
    /// No `offset`.
    Verdict,
    /// No `verdict`.
    Unchecked,
    /// No `lines` and no `verdict`.
    Old,
}

/// One line of `entries.tsv` after the header.
fn parse_row(line: &str, layout: Layout) -> Result<Entry, String> {
    let mut fields: Vec<&str> = line.split('\t').collect();
    let expected = match layout {
        Layout::Current => 11,
        Layout::Verdict => 10,
        Layout::Unchecked => 9,
        Layout::Old => 8,
    };
    let found = fields.len();
    let wrong = || format!("expected {expected} fields, found {found}");
    if found != expected {
        return Err(wrong());
    }
    if layout == Layout::Old {
        fields.insert(2, "1");
    }
    if matches!(layout, Layout::Unchecked | Layout::Old) {
        fields.push("");
    }
    if layout != Layout::Current {
        fields.push("0");
    }
    let [path, number, length, snippet, claim, commit, block, run, added, verdict, offset] = fields[..] else {
        return Err(wrong());
    };
    Ok(Entry {
        path: unescape(path)?,
        line: number.parse().map_err(|_| format!("line `{number}` is not a number"))?,
        lines: length
            .parse()
            .ok()
            .filter(|&n| n >= 1)
            .ok_or_else(|| format!("lines `{length}` is not a positive number"))?,
        snippet: unescape(snippet)?,
        claim: unescape(claim)?,
        commit: unescape(commit)?,
        block: unescape(block)?,
        run: unescape(run)?,
        added: added.parse().map_err(|_| format!("added `{added}` is not a number"))?,
        verdict: unescape(verdict)?,
        offset: offset.parse().map_err(|_| format!("offset `{offset}` is not a number"))?,
    })
}

/// Replaces `entries.tsv` as a whole, so a reader never sees half of it.
pub(crate) fn write(wiki: &Path, entries: &[Entry]) -> Result<(), String> {
    let mut text = format!("{HEADER}\n");
    for e in entries {
        let fields = [
            escape(&e.path),
            e.line.to_string(),
            e.lines.to_string(),
            escape(&e.snippet),
            escape(&e.claim),
            escape(&e.commit),
            escape(&e.block),
            escape(&e.run),
            e.added.to_string(),
            escape(&e.verdict),
            e.offset.to_string(),
        ];
        text.push_str(&fields.join("\t"));
        text.push('\n');
    }
    std::fs::create_dir_all(wiki).map_err(|e| format!("{}: {e}", wiki.display()))?;
    let file = wiki.join(FILE);
    let tmp = wiki.join(format!("{FILE}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))
}

/// A field as written in the file: backslash, tab and newline become `\\`, `\t` and `\n`.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some(other) => return Err(format!("unknown escape `\\{other}`")),
            None => return Err("a backslash ends the field".into()),
        }
    }
    Ok(out)
}

/// The cited bullets of a report that have at least one code fragment, each claim without the
/// code it cites.
pub fn parse(text: &str) -> Vec<Cited> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some((path, number, length, claim)) = citation(line) else { continue };
        let own = indent(line);
        let block: Vec<&str> = lines[i + 1..]
            .iter()
            .copied()
            .take_while(|l| !l.trim().is_empty() && indent(l) > own && citation(l).is_none())
            .collect();
        let mut fragments = if block.is_empty() {
            spans(claim)
        } else {
            block.iter().flat_map(|l| spans(l)).collect()
        };
        drop_weak(&mut fragments);
        if !fragments.is_empty() {
            let snippet = fragments.join("\n");
            let claim = strip_code(claim, &snippet);
            found.push(Cited { path: path.into(), line: number, lines: length, snippet, claim });
        }
    }
    found
}

fn indent(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// The path, line, length of the range and claim of a bullet like `` - `path:N-M`: claim ``.
/// A range that ends before it starts has length 1.
fn citation(line: &str) -> Option<(&str, usize, usize, &str)> {
    let bullet = line.trim_start().strip_prefix("- ")?;
    let ticks = backticks(bullet);
    if ticks == 0 {
        return None;
    }
    let close = closing(&bullet[ticks..], ticks)?;
    let cited = &bullet[ticks..ticks + close];
    let claim = bullet[ticks + close + ticks..].strip_prefix(':')?.trim();
    let (path, range) = cited.rsplit_once(':')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (first, last) = match range.split_once('-') {
        Some((first, last)) if digits(last) => (first, Some(last)),
        Some(_) => return None,
        None => (range, None),
    };
    if path.is_empty() || path.contains(char::is_whitespace) || !digits(first) || claim.is_empty() {
        return None;
    }
    let number: usize = first.parse().ok().filter(|&n| n >= 1)?;
    let length = match last {
        Some(last) => last.parse::<usize>().ok()?.saturating_sub(number) + 1,
        None => 1,
    };
    Some((path, number, length, claim))
}

/// How many backticks `s` starts with.
fn backticks(s: &str) -> usize {
    s.bytes().take_while(|&b| b == b'`').count()
}

/// Where the next run of exactly `ticks` backticks starts in `s`.
fn closing(s: &str, ticks: usize) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find('`') {
        let at = from + i;
        let run = backticks(&s[at..]);
        if run == ticks {
            return Some(at);
        }
        from = at + run;
    }
    None
}

/// The backticked pieces of a line.
fn spans(line: &str) -> Vec<&str> {
    located(line).into_iter().map(|(_, span)| span).collect()
}

/// The backticked pieces of a line, each with the range its span covers, backticks included.
fn located(line: &str) -> Vec<(Range<usize>, &str)> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        let ticks = backticks(&rest[open..]);
        let start = line.len() - rest.len() + open;
        rest = &rest[open + ticks..];
        let Some(close) = closing(rest, ticks) else { continue };
        let mut span = &rest[..close];
        if ticks > 1 {
            span = span.strip_prefix(' ').and_then(|s| s.strip_suffix(' ')).unwrap_or(span);
        }
        rest = &rest[close + ticks..];
        if !span.trim().is_empty() {
            found.push((start..line.len() - rest.len(), span));
        }
    }
    found
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `claim` without the code it cites: each backticked span that repeats a fragment of `snippet`,
/// whitespace aside, is removed. Weak fragments stay, as they are prose. A ` / `, `...` or `…`
/// between two removed spans goes with them, and the result is trimmed. The claim is kept as it
/// is when nothing is removed, or when only separators would be left.
fn strip_code(claim: &str, snippet: &str) -> String {
    let cited: HashSet<String> = snippet.split('\n').filter(|f| !is_weak(f)).map(collapse).collect();
    let mut removed: Vec<Range<usize>> = Vec::new();
    for (range, span) in located(claim) {
        if !cited.contains(&collapse(span)) {
            continue;
        }
        match removed.last_mut() {
            Some(last) if matches!(claim[last.end..range.start].trim(), "" | "/" | "..." | "…") => last.end = range.end,
            _ => removed.push(range),
        }
    }
    if removed.is_empty() {
        return claim.to_string();
    }
    let mut left = String::with_capacity(claim.len());
    let mut from = 0;
    for range in removed {
        left.push_str(&claim[from..range.start]);
        from = range.end;
    }
    left.push_str(&claim[from..]);
    if left.chars().all(|c| c.is_whitespace() || matches!(c, '/' | '.' | '…')) {
        return claim.to_string();
    }
    left.trim().to_string()
}

/// A single token with at most one punctuation character besides `_` and `:`.
fn is_weak(fragment: &str) -> bool {
    let f = fragment.trim();
    !f.contains(char::is_whitespace)
        && f.chars().filter(|&c| c.is_ascii_punctuation() && c != '_' && c != ':').count() <= 1
}

/// Drops the weak fragments, unless there are no others. Keeps the order.
fn drop_weak<S: AsRef<str>>(fragments: &mut Vec<S>) {
    if fragments.iter().any(|f| !is_weak(f.as_ref())) {
        fragments.retain(|f| !is_weak(f.as_ref()));
    }
}

/// Where `fragment` is in `text`, overlaps included; with `whole`, only as a whole word.
fn occurrences<'a>(text: &'a str, fragment: &'a str, whole: bool) -> impl Iterator<Item = usize> + 'a {
    let step = fragment.chars().next().map_or(1, char::len_utf8);
    let word = |c: char| c.is_alphanumeric() || c == '_';
    std::iter::successors(text.find(fragment), move |&at| text[at + step..].find(fragment).map(|i| at + step + i))
        .filter(move |&at| {
            // A boundary is needed only where the fragment itself ends in a word character.
            !whole
                || (!(fragment.starts_with(word) && text[..at].ends_with(word))
                    && !(fragment.ends_with(word) && text[at + fragment.len()..].starts_with(word)))
        })
}

/// Checks an entry against the files on disk under `repo`, the repository root. Whitespace does
/// not count, and the fragments may be anywhere in the file, in any order. When all of them are
/// weak (single words), each must be there as a whole word.
pub fn check(repo: &Path, entry: &Entry) -> Status {
    match source(repo, entry) {
        Some(source) => locate(&source, entry),
        None => Status::Stale,
    }
}

/// The cited range of an entry, from the files on disk under `repo`: it starts `offset` lines
/// above where the longest fragment is now and is `lines` long, cut at the end of the file.
/// None when the entry is stale.
pub fn cited(repo: &Path, entry: &Entry) -> Option<CitedCode> {
    let source = source(repo, entry)?;
    let Status::Valid { line } = locate(&source, entry) else { return None };
    let all: Vec<&str> = source.strip_suffix('\n').unwrap_or(&source).split('\n').collect();
    let start = entry.start(line);
    let end = (start + entry.lines.max(1) - 1).min(all.len()).max(start);
    let code = all[start - 1..end].join("\n");
    Some(CitedCode { line, start, end, code })
}

/// The cited file, when its path stays inside `repo` and it can be read.
fn source(repo: &Path, entry: &Entry) -> Option<String> {
    let path = Path::new(&entry.path);
    if !path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
        return None;
    }
    let bytes = std::fs::read(repo.join(path)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `check` on the text of the cited file.
fn locate(source: &str, entry: &Entry) -> Status {
    // The file with its whitespace collapsed, and where each word starts in it, with its line.
    let mut text = String::new();
    let mut words: Vec<(usize, usize)> = Vec::new();
    for (n, line) in source.split('\n').enumerate() {
        for word in line.split_whitespace() {
            if !text.is_empty() {
                text.push(' ');
            }
            words.push((text.len(), n + 1));
            text.push_str(word);
        }
    }
    let fragments: Vec<String> = entry.snippet.split('\n').map(collapse).filter(|f| !f.is_empty()).collect();
    // The first of the longest ones.
    let Some(longest) = fragments.iter().min_by_key(|f| std::cmp::Reverse(f.chars().count())) else {
        return Status::Stale;
    };
    let whole = fragments.iter().all(|f| is_weak(f));
    if !fragments.iter().all(|f| occurrences(&text, f, whole).next().is_some()) {
        return Status::Stale;
    }
    // A fragment starts with a non-blank, so each occurrence starts inside a word.
    let line_at = |at: usize| words[words.partition_point(|&(start, _)| start <= at) - 1].1;
    match occurrences(&text, longest, whole).map(line_at).min_by_key(|line| line.abs_diff(entry.line)) {
        Some(line) => Status::Valid { line },
        None => Status::Stale,
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<process::Output, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    process::run(&mut cmd, None, GIT_LIMIT, false, "git")
}

/// The trimmed line git prints, or its stderr as the error.
fn git_line(dir: &Path, args: &[&str]) -> Result<String, String> {
    let o = git(dir, args)?;
    if !o.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim_end_matches(['\r', '\n']).to_string())
}

/// The root of the repository `dir` is in.
pub fn root(dir: &Path) -> Result<PathBuf, String> {
    Ok(PathBuf::from(git_line(dir, &["rev-parse", "--show-toplevel"])?))
}

/// The root of the repository `dir` is in, and its HEAD commit.
fn root_and_head(dir: &Path) -> Result<(PathBuf, String), String> {
    let root = PathBuf::from(git_line(dir, &["rev-parse", "--show-toplevel"])?);
    let head = git_line(&root, &["rev-parse", "HEAD"])?;
    Ok((root, head))
}

/// The locations already taken: by path and snippet, and by path and current line.
#[derive(Default)]
struct Taken {
    snippets: HashSet<(String, String)>,
    lines: HashSet<(String, usize)>,
}

impl Taken {
    /// Takes the location of `entry`, unless it is taken already. A stale entry has no `line`.
    fn take(&mut self, entry: &Entry, line: Option<usize>) -> bool {
        let snippet = (entry.path.clone(), entry.snippet.clone());
        let line = line.map(|line| (entry.path.clone(), line));
        if self.snippets.contains(&snippet) || line.as_ref().is_some_and(|l| self.lines.contains(l)) {
            return false;
        }
        self.snippets.insert(snippet);
        self.lines.extend(line);
        true
    }
}

/// Keeps the cited facts of `report` that match the code of the repository `repo` is in. A fact
/// replaces the entries with the same path and either the same snippet or the same current line,
/// and of several such facts in a report the last one wins.
pub fn add(wiki: &Path, repo: &Path, report: &str, block: &str, run: &str) -> Result<AddReport, String> {
    // Read first, so that a malformed file fails here and is never overwritten.
    let mut entries = read(wiki)?;
    let (root, head) = root_and_head(repo)?;
    let cited = parse(report);
    let mut done = AddReport { found: cited.len(), added: 0, replaced: 0, rejected: 0 };
    let mut valid = Vec::with_capacity(cited.len());
    for c in cited {
        let mut entry = Entry {
            path: c.path,
            line: c.line,
            lines: c.lines,
            snippet: c.snippet,
            claim: c.claim,
            commit: head.clone(),
            block: block.into(),
            run: run.into(),
            added: telemetry::now_ms(),
            verdict: String::new(),
            offset: 0,
        };
        let Status::Valid { line } = check(&root, &entry) else {
            done.rejected += 1;
            continue;
        };
        // The range keeps its place around the fragment, when the fragment is in it.
        if (c.line..c.line + c.lines).contains(&line) {
            entry.offset = line - c.line;
        }
        entry.line = line;
        valid.push(entry);
    }
    // Keep the last bullet of each location, in the order of the report.
    let mut taken = Taken::default();
    valid.reverse();
    valid.retain(|e| taken.take(e, Some(e.line)));
    valid.reverse();
    for mut entry in valid {
        // An older file may hold the location more than once: all of those go.
        let same = |e: &Entry| {
            e.path == entry.path
                && (e.snippet == entry.snippet || check(&root, e) == Status::Valid { line: entry.line })
        };
        let at = entries.iter().position(same);
        // The same claim on the same code keeps its verdict.
        let verdict = entries.iter().find(|e| same(e) && e.claim == entry.claim && e.snippet == entry.snippet && !e.verdict.is_empty());
        entry.verdict = verdict.map(|e| e.verdict.clone()).unwrap_or_default();
        entries.retain(|e| !same(e));
        match at {
            Some(at) => {
                entries.insert(at, entry);
                done.replaced += 1;
            }
            None => {
                entries.push(entry);
                done.added += 1;
            }
        }
    }
    if done.added + done.replaced > 0 {
        write(wiki, &entries)?;
    }
    Ok(done)
}

/// Cleans the store: drops the weak fragments that stand next to others, strips from each claim
/// the code it cites, merges the entries that share path and either snippet or current line (the
/// newest wins; a stale entry has no current line), and removes the stale entries whose commit is
/// in the HEAD of the repository `repo` is in. A stale entry from a commit HEAD does not contain,
/// such as an unmerged branch, is kept: its code may still arrive.
pub fn prune(wiki: &Path, repo: &Path) -> Result<PruneReport, String> {
    let mut entries = read(wiki)?;
    let (root, head) = root_and_head(repo)?;
    let mut rewritten = false;
    // Cleaned before the check, so that a vanished weak fragment does not make an entry stale.
    for entry in &mut entries {
        let mut fragments: Vec<&str> = entry.snippet.split('\n').collect();
        drop_weak(&mut fragments);
        let snippet = fragments.join("\n");
        let claim = strip_code(&entry.claim, &snippet);
        if snippet != entry.snippet || claim != entry.claim {
            // The verdict was on the old text.
            entry.snippet = snippet;
            entry.claim = claim;
            entry.verdict.clear();
            rewritten = true;
        }
    }
    let status: Vec<Status> = entries.iter().map(|e| check(&root, e)).collect();
    // The newest entry takes its location first; of two as new, the later row.
    let mut newest: Vec<usize> = (0..entries.len()).collect();
    newest.sort_by_key(|&i| std::cmp::Reverse((entries[i].added, i)));
    let mut taken = Taken::default();
    let mut wins = vec![false; entries.len()];
    for i in newest {
        let line = match status[i] {
            Status::Valid { line } => Some(line),
            Status::Stale => None,
        };
        wins[i] = taken.take(&entries[i], line);
    }
    let total = entries.len();
    let unique: Vec<(Entry, Status)> =
        entries.into_iter().zip(status).zip(wins).filter_map(|(pair, wins)| wins.then_some(pair)).collect();
    let before = unique.len();
    let merged = total - before;
    let mut kept = Vec::with_capacity(before);
    for (entry, status) in unique {
        let remove = status == Status::Stale
            && !entry.commit.is_empty()
            && !entry.commit.starts_with('-')
            && git(&root, &["merge-base", "--is-ancestor", &entry.commit, &head])?.status.success();
        if !remove {
            kept.push(entry);
        }
    }
    let removed = before - kept.len();
    if rewritten || merged > 0 || removed > 0 {
        write(wiki, &kept)?;
    }
    Ok(PruneReport { removed, merged })
}

/// How many entries a query shows unless told otherwise.
pub const QUERY_LIMIT: usize = 40;

/// What to look for. With no terms and no paths, the query lists the index.
pub struct Query<'a> {
    /// An entry matches when one of these is in its path, claim or snippet, ignoring case.
    pub terms: &'a [String],
    /// An entry also matches when its path starts with one of these.
    pub paths: &'a [String],
    /// The most entries to show.
    pub limit: usize,
}

/// The answer to a query.
pub struct QueryReport {
    /// What to print, without a final newline.
    pub text: String,
    /// Why the query could not be logged.
    pub warning: Option<String>,
}

/// Answers a query with the entries that are valid for the repository `repo` is in, and logs it
/// to `queries.jsonl` in the wiki folder, when that folder exists.
pub fn query(wiki: &Path, repo: &Path, q: &Query, run: Option<&str>, block: Option<&str>) -> Result<QueryReport, String> {
    let entries = read(wiki)?;
    let (mut matched, mut shown, mut stale, mut unsupported) = (0, 0, 0, 0);
    let mut lines = Vec::new();
    if entries.is_empty() {
        lines.push("The wiki is empty.".to_string());
    } else {
        let root = PathBuf::from(git_line(repo, &["rev-parse", "--show-toplevel"])?);
        let cited: Vec<(CitedCode, &Entry)> = entries.iter().filter_map(|e| cited(&root, e).map(|c| (c, e))).collect();
        stale = entries.len() - cited.len();
        let before = cited.len();
        let mut valid: Vec<(usize, &Entry)> = cited
            .into_iter()
            .filter(|(c, e)| current_verdict(e, &c.code) != Some(UNSUPPORTED))
            .map(|(c, e)| (c.start, e))
            .collect();
        unsupported = before - valid.len();
        if q.terms.is_empty() && q.paths.is_empty() {
            let mut files = BTreeMap::new();
            for (_, e) in &valid {
                *files.entry(e.path.as_str()).or_insert(0) += 1;
            }
            lines.extend(files.iter().map(|(path, count)| format!("{path}: {count}")));
            matched = valid.len();
            lines.push(format!("Total: {matched}"));
        } else {
            let terms: Vec<String> = q.terms.iter().map(|t| collapse(t).to_lowercase()).collect();
            valid.retain(|(_, e)| matches(e, &terms, q.paths));
            valid.sort_by_key(|&(line, e)| (e.path.as_str(), line));
            matched = valid.len();
            valid.truncate(q.limit);
            shown = valid.len();
            let mut group = None;
            for (line, e) in valid {
                if group != Some(e.path.as_str()) {
                    if group.is_some() {
                        lines.push(String::new());
                    }
                    lines.push(format!("## {}", e.path));
                    group = Some(e.path.as_str());
                }
                let range = match e.lines {
                    1 => format!("L{line}"),
                    n => format!("L{line}-{}", line.saturating_add(n - 1)),
                };
                lines.push(format!("{range}: {}", collapse(&e.claim)));
                let fragments = e.snippet.split('\n').map(collapse).filter(|f| !f.is_empty());
                lines.extend(fragments.map(|f| format!("  {}", code(&f))));
            }
            if matched == 0 {
                lines.push("No entries match.".to_string());
            }
            if matched > shown {
                lines.push(format!("{} more matched; narrow the terms.", matched - shown));
            }
        }
        match stale {
            0 => {}
            1 => lines.push("1 stale entry hidden.".to_string()),
            n => lines.push(format!("{n} stale entries hidden.")),
        }
        match unsupported {
            0 => {}
            1 => lines.push("1 entry hidden whose code does not support its claim.".to_string()),
            n => lines.push(format!("{n} entries hidden whose code does not support their claims.")),
        }
    }
    // A query by hand must not create the folder.
    let warning = if wiki.is_dir() {
        let record = json!({"time": telemetry::now_ms(), "run": run, "block": block,
            "terms": q.terms, "paths": q.paths, "matched": matched, "shown": shown, "stale": stale, "unsupported": unsupported});
        telemetry::append_line(&wiki.join(QUERIES), &record).err()
    } else {
        None
    };
    Ok(QueryReport { text: lines.join("\n"), warning })
}

/// Whether one of the lowercased, collapsed `terms` is in the entry, or its path starts with one
/// of `paths`.
fn matches(entry: &Entry, terms: &[String], paths: &[String]) -> bool {
    let texts = [entry.path.clone(), collapse(&entry.claim), collapse(&entry.snippet)].map(|t| t.to_lowercase());
    terms.iter().any(|term| texts.iter().any(|t| t.contains(term.as_str())))
        || paths.iter().any(|p| entry.path.starts_with(p.strip_prefix("./").unwrap_or(p)))
}

/// `fragment` as inline code, with a delimiter longer than any run of backticks in it.
fn code(fragment: &str) -> String {
    let longest = fragment.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    let pad = if fragment.starts_with('`') || fragment.ends_with('`') { " " } else { "" };
    format!("{ticks}{pad}{fragment}{pad}{ticks}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SAMPLE: &str = r#"## Findings

- `src/lib.rs:7`: `Counts` holds the three totals.
  `pub struct Counts { pub lines: usize, pub words: usize, pub bytes: usize }`
- `src/lib.rs:16-30`: `count` walks the bytes once.
  - Starts from `let mut c = Counts { lines: 0, words: 0, bytes: data.len() };`
  - Loops with `for &b in data {`
  - A line ends where `if b == b'\n' {`, so a last line without `\n` is not counted.
  - Words are split by `if b.is_ascii_whitespace() {`

- `src/lib.rs:120`: `format_row` builds one output row.
    `pub fn format_row(c: &Counts, name: &str) -> String`
"#;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("issue2pr-wiki-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let mut all = vec!["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false"];
        all.extend_from_slice(args);
        git_line(dir, &all).unwrap()
    }

    fn commit(repo: &Path, file: &str, text: &str) -> String {
        fs::write(repo.join(file), text).unwrap();
        run_git(repo, &["add", file]);
        run_git(repo, &["commit", "-q", "-m", file]);
        run_git(repo, &["rev-parse", "HEAD"])
    }

    fn entry(path: &str, line: usize, snippet: &str) -> Entry {
        Entry {
            path: path.into(),
            line,
            lines: 1,
            snippet: snippet.into(),
            claim: "claim".into(),
            commit: "abc".into(),
            block: "research".into(),
            run: "run-1".into(),
            added: 5,
            verdict: String::new(),
            offset: 0,
        }
    }

    #[test]
    fn chooses_the_wiki_folder() {
        let pick = |setting: Option<&str>, factory: Option<&str>| {
            super::folder(setting.map(OsStr::new), factory.map(Path::new), "repo")
        };
        assert_eq!(pick(Some("/w"), Some("/f")), Some(PathBuf::from("/w")));
        assert_eq!(pick(Some("off"), Some("/f")), None);
        assert_eq!(pick(Some(""), Some("/f")), None);
        assert_eq!(pick(None, Some("/f")), Some(PathBuf::from("/f/wiki/repo")));
        assert_eq!(pick(None, None), None);
    }

    #[test]
    fn parses_a_report() {
        let found = parse(SAMPLE);
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|c| c.path == "src/lib.rs"));
        assert_eq!(found.iter().map(|c| c.line).collect::<Vec<_>>(), [7, 16, 120]);
        assert_eq!(found.iter().map(|c| c.lines).collect::<Vec<_>>(), [1, 15, 1]);
        assert_eq!(
            found.iter().map(|c| c.claim.as_str()).collect::<Vec<_>>(),
            ["`Counts` holds the three totals.", "`count` walks the bytes once.", "`format_row` builds one output row."]
        );
        assert_eq!(found[0].snippet, "pub struct Counts { pub lines: usize, pub words: usize, pub bytes: usize }");
        assert_eq!(
            found[1].snippet.split('\n').collect::<Vec<_>>(),
            [
                "let mut c = Counts { lines: 0, words: 0, bytes: data.len() };",
                "for &b in data {",
                r"if b == b'\n' {",
                "if b.is_ascii_whitespace() {",
            ]
        );
        assert_eq!(found[2].snippet, "pub fn format_row(c: &Counts, name: &str) -> String");
    }

    #[test]
    fn parses_edge_cases() {
        assert!(parse("- `a.rs:1`: no code anywhere\n  more prose\n").is_empty());
        for bad in ["- `a.rs:0`: `x`", "- `a.rs`: `x`", "- `a.rs:1` `x`", "- `a b.rs:1`: `x`", "- `a.rs:1-`: `x`", "- `a.rs:1`:"] {
            assert!(parse(bad).is_empty(), "{bad}");
        }
        assert_eq!(parse("- `a.rs:1`: uses `x`")[0].snippet, "x");
        let range = |cited: &str| {
            let c = &parse(&format!("- `{cited}`: uses `x`"))[0];
            (c.line, c.lines)
        };
        assert_eq!(range("a.rs:10-14"), (10, 5));
        assert_eq!(range("a.rs:30-16"), (30, 1));
        assert_eq!(parse("- `a.rs:1`: c\n  `` a `b` c `` and `unmatched")[0].snippet, "a `b` c");
        let nested = parse("- `a.rs:1`: parent\n  `one`\n  - `b.rs:2`: child\n    `two`\n");
        assert_eq!(nested.len(), 2);
        assert_eq!((nested[0].snippet.as_str(), nested[1].snippet.as_str()), ("one", "two"));
    }

    #[test]
    fn fields_survive_the_file() {
        let wiki = folder("escape");
        let mut odd = entry("a\tb.rs", 3, "one\ntwo\t\\three \\t four\\");
        odd.claim = "line\nbreak \\n\r".into();
        odd.lines = 4;
        let entries = vec![odd, entry("b.rs", 1, "x")];
        write(&wiki, &entries).unwrap();
        assert_eq!(read(&wiki).unwrap(), entries);
        assert_eq!(fs::read_to_string(wiki.join(FILE)).unwrap().matches('\n').count(), 3);
        assert!(unescape("a\\x").is_err());
        assert!(unescape("a\\").is_err());
    }

    #[test]
    fn a_malformed_file_names_the_line() {
        let wiki = folder("malformed");
        assert!(read(&wiki).unwrap().is_empty());
        let text = format!("{HEADER}\na\t1\t1\tx\tc\th\tb\tr\t2\t\t0\na\t1\t1\tx\tc\th\tb\tr\t2\t\n");
        fs::write(wiki.join(FILE), &text).unwrap();
        let error = read(&wiki).unwrap_err();
        assert!(error.contains("entries.tsv:3"), "{error}");
        assert!(add(&wiki, &wiki, "", "", "").is_err());
        assert_eq!(fs::read_to_string(wiki.join(FILE)).unwrap(), text);
    }

    #[test]
    fn checks_against_the_code() {
        let repo = folder("check");
        let code = "pub struct Counts {\n    pub lines: usize,\n}\n";
        fs::write(repo.join("lib.rs"), code).unwrap();
        let e = entry("lib.rs", 1, "pub struct Counts { pub lines: usize, }");
        assert_eq!(check(&repo, &e), Status::Valid { line: 1 });
        fs::write(repo.join("lib.rs"), format!("// a\n// b\n{code}")).unwrap();
        assert_eq!(check(&repo, &e), Status::Valid { line: 3 });
        fs::write(repo.join("twice.rs"), "x();\n\n\n\nx();\n").unwrap();
        assert_eq!(check(&repo, &entry("twice.rs", 4, "x();")), Status::Valid { line: 5 });
        assert_eq!(check(&repo, &entry("lib.rs", 1, "pub words: usize")), Status::Stale);
        assert_eq!(check(&repo, &entry("lib.rs", 1, "")), Status::Stale);
        assert_eq!(check(&repo, &entry("gone.rs", 1, "x")), Status::Stale);
        let name = repo.file_name().unwrap().to_string_lossy();
        assert_eq!(check(&repo, &entry(&format!("../{name}/lib.rs"), 1, "pub")), Status::Stale);
        assert_eq!(check(&repo, &entry(&repo.join("lib.rs").to_string_lossy(), 1, "pub")), Status::Stale);
    }

    #[test]
    fn adding_twice_replaces() {
        let (repo, wiki) = (folder("add-repo"), folder("add-wiki"));
        run_git(&repo, &["init", "-q"]);
        let head = commit(&repo, "a.rs", "// top\nfn a() {}\n");
        fs::create_dir(repo.join("sub")).unwrap();
        let report = "- `a.rs:9`: a exists\n  `fn a()`\n- `a.rs:9`: a exists\n  `fn a()`\n- `a.rs:1`: b exists\n  `fn b()`\n";
        let first = add(&wiki, &repo.join("sub"), report, "research", "run-1").unwrap();
        assert_eq!(first, AddReport { found: 3, added: 1, replaced: 0, rejected: 1 });
        let second = add(&wiki, &repo, report, "plan", "run-2").unwrap();
        assert_eq!(second, AddReport { found: 3, added: 0, replaced: 1, rejected: 1 });
        let entries = read(&wiki).unwrap();
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!((e.commit.as_str(), e.line, e.block.as_str(), e.run.as_str()), (head.as_str(), 2, "plan", "run-2"));
    }

    #[test]
    fn the_newest_claim_of_a_location_wins() {
        let (repo, wiki) = (folder("newest-repo"), folder("newest-wiki"));
        run_git(&repo, &["init", "-q"]);
        commit(&repo, "a.rs", "fn a() {}\n");
        // Two entries for one location, as an older version kept them.
        write(&wiki, &[claimed("a.rs", 1, "fn a()", "one"), claimed("a.rs", 1, "fn a()", "two")]).unwrap();
        let report = "- `a.rs:1`: three\n  `fn a()`\n- `a.rs:1`: four\n  `fn a()`\n";
        let done = add(&wiki, &repo, report, "research", "run-2").unwrap();
        assert_eq!(done, AddReport { found: 2, added: 0, replaced: 1, rejected: 0 });
        let entries = read(&wiki).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].claim, "four");
    }

    #[test]
    fn one_entry_per_line() {
        let (repo, wiki) = (folder("line-repo"), folder("line-wiki"));
        run_git(&repo, &["init", "-q"]);
        commit(&repo, "a.rs", "fn a() { one(); }\n");
        let report = "- `a.rs:1`: first\n  `fn a()`\n- `a.rs:1`: second\n  `one();`\n";
        let done = add(&wiki, &repo, report, "research", "run-1").unwrap();
        assert_eq!(done, AddReport { found: 2, added: 1, replaced: 0, rejected: 0 });
        let stored = || read(&wiki).unwrap().into_iter().map(|e| (e.claim, e.snippet)).collect::<Vec<_>>();
        assert_eq!(stored(), [("second".to_string(), "one();".to_string())]);
        // A stored entry is replaced by its line, whatever code it cites.
        let done = add(&wiki, &repo, "- `a.rs:1`: third\n  `a() { one()`\n", "research", "run-2").unwrap();
        assert_eq!(done, AddReport { found: 1, added: 0, replaced: 1, rejected: 0 });
        assert_eq!(stored(), [("third".to_string(), "a() { one()".to_string())]);
    }

    #[test]
    fn claims_lose_the_code_they_cite() {
        let claim = |bullet: &str| parse(bullet)[0].claim.clone();
        let usage = "- `README.md:29`: the usage text describes prune. `issue2pr wiki prune remove stale wiki entries whose commit is in HEAD`";
        assert_eq!(claim(usage), "the usage text describes prune.");
        assert_eq!(claim("- `a.rs:1`: `a()` / `b()`"), "`a()` / `b()`");
        for separator in [" ", " / ", " ... ", " … "] {
            assert_eq!(claim(&format!("- `a.rs:1`: calls `a()`{separator}`b()`")), "calls", "{separator}");
        }
        // A weak span stays, and so does the separator next to it.
        assert_eq!(claim("- `a.rs:1`: `a()` / `prune` calls"), "/ `prune` calls");
        // Whitespace does not count, and code the snippet lacks stays.
        assert_eq!(claim("- `a.rs:1`: runs `fn  a()` before `b()`\n  `fn a()`"), "runs  before `b()`");
    }

    #[test]
    fn prune_merges_one_line_and_strips_claims() {
        let (repo, wiki) = (folder("one-line-repo"), folder("one-line-wiki"));
        run_git(&repo, &["init", "-q"]);
        commit(&repo, "a.rs", "fn a() { one(); }\n");
        let older = claimed("a.rs", 1, "fn a()", "older");
        let newer = Entry { added: 9, ..claimed("a.rs", 7, "one();", "calls one. `one();`") };
        // The newer one is first, so the order of the rows does not decide.
        write(&wiki, &[newer.clone(), older]).unwrap();
        assert_eq!(prune(&wiki, &repo).unwrap(), PruneReport { removed: 0, merged: 1 });
        assert_eq!(read(&wiki).unwrap(), [Entry { claim: "calls one.".into(), ..newer }]);
        assert_eq!(prune(&wiki, &repo).unwrap(), PruneReport { removed: 0, merged: 0 });
    }

    #[test]
    fn a_range_survives_a_move() {
        let (repo, wiki) = (folder("range-repo"), folder("range-wiki"));
        run_git(&repo, &["init", "-q"]);
        let code = "fn a() {\n    one();\n    two();\n    three();\n}\n";
        commit(&repo, "a.rs", code);
        add(&wiki, &repo, "- `a.rs:1-5`: a calls three\n  `fn a()`\n", "research", "run-1").unwrap();
        assert_eq!(read(&wiki).unwrap()[0].lines, 5);
        fs::write(repo.join("a.rs"), format!("// a\n// b\n{code}")).unwrap();
        assert_eq!(ask(&wiki, &repo, &["three"], &[], QUERY_LIMIT), "## a.rs\nL3-7: a calls three\n  `fn a()`");
        assert_eq!(read(&wiki).unwrap()[0].lines, 5);
    }

    #[test]
    fn an_old_file_is_read_and_rewritten() {
        let (repo, wiki) = (folder("old-repo"), folder("old-wiki"));
        run_git(&repo, &["init", "-q"]);
        commit(&repo, "a.rs", "fn a() {}\nfn b() {}\n");
        fs::write(wiki.join(FILE), format!("{OLD_HEADER}\na.rs\t1\tfn a()\tc\th\tb\tr\t2\n")).unwrap();
        let old = read(&wiki).unwrap();
        assert_eq!((old.len(), old[0].lines), (1, 1));
        add(&wiki, &repo, "- `a.rs:2`: b\n  `fn b()`\n", "research", "run-1").unwrap();
        let text = fs::read_to_string(wiki.join(FILE)).unwrap();
        assert_eq!(text.lines().next(), Some(HEADER));
        assert!(text.lines().all(|l| l.split('\t').count() == 11), "{text}");
        let snippets: Vec<String> = read(&wiki).unwrap().into_iter().map(|e| e.snippet).collect();
        assert_eq!(snippets, ["fn a()", "fn b()"]);
    }

    #[test]
    fn prunes_only_what_head_contains() {
        let (repo, wiki) = (folder("prune-repo"), folder("prune-wiki"));
        run_git(&repo, &["init", "-q"]);
        let base = commit(&repo, "a.rs", "fn a() {}\n");
        run_git(&repo, &["checkout", "-q", "-b", "side"]);
        let side = commit(&repo, "b.rs", "fn b() {}\n");
        run_git(&repo, &["checkout", "-q", "main"]);
        let with = |snippet: &str, commit: &str| Entry { commit: commit.into(), ..entry("a.rs", 1, snippet) };
        let kept = vec![with("fn a()", &base), with("fn side()", &side), with("fn x()", "0123456789"), with("fn y()", "")];
        let mut entries = kept.clone();
        entries.push(with("fn gone()", &base));
        write(&wiki, &entries).unwrap();
        assert_eq!(prune(&wiki, &repo).unwrap(), PruneReport { removed: 1, merged: 0 });
        assert_eq!(read(&wiki).unwrap(), kept);
        assert_eq!(prune(&wiki, &repo).unwrap(), PruneReport { removed: 0, merged: 0 });
    }

    #[test]
    fn prune_drops_weak_fragments_and_merges() {
        let (repo, wiki) = (folder("merge-repo"), folder("merge-wiki"));
        run_git(&repo, &["init", "-q"]);
        let head = commit(&repo, "a.rs", "fn a() {}\n");
        let older = claimed("a.rs", 1, "prune\nfn a()", "older");
        let newer = Entry { added: 9, commit: head, ..claimed("a.rs", 1, "fn a()\nErr", "newer") };
        write(&wiki, &[older.clone(), newer.clone()]).unwrap();
        assert_eq!(prune(&wiki, &repo).unwrap(), PruneReport { removed: 0, merged: 1 });
        assert_eq!(read(&wiki).unwrap(), [Entry { snippet: "fn a()".into(), ..newer }]);

        // A rewrite alone is saved too.
        write(&wiki, std::slice::from_ref(&older)).unwrap();
        assert_eq!(prune(&wiki, &repo).unwrap(), PruneReport { removed: 0, merged: 0 });
        assert_eq!(read(&wiki).unwrap(), [Entry { snippet: "fn a()".into(), ..older }]);
    }

    #[test]
    fn one_word_fragments_are_dropped() {
        const PRUNE: &str = "pub fn prune(wiki: &Path, repo: &Path) -> Result<usize, String> {";
        const MERGE_BASE: &str = r#"&& git(&root, &["merge-base", "--is-ancestor", &entry.commit, &head])?.status.success()"#;
        const ROOT: &str = r#"let root = PathBuf::from(git_line(dir, &["rev-parse", "--show-toplevel"])?);"#;
        const READ: &str = "let entries = read(wiki)?;";
        const HEAD: &str = "let (root, head) = root_and_head(repo)?;";
        let bullets: [&[&str]; 4] = [
            &["prune", PRUNE, MERGE_BASE],
            &["prune", ROOT],
            &["prune", "Err", READ, HEAD],
            &["prune", "String", PRUNE, HEAD],
        ];
        let snippet = |fragments: &[&str]| {
            let block: String = fragments.iter().map(|f| format!("  `{f}`\n")).collect();
            parse(&format!("- `crates/core/src/wiki.rs:459`: prunes\n{block}"))[0].snippet.clone()
        };
        let expected = [vec![PRUNE, MERGE_BASE], vec![ROOT], vec![READ, HEAD], vec![PRUNE, HEAD]];
        for (fragments, expected) in bullets.into_iter().zip(expected) {
            assert_eq!(snippet(fragments), expected.join("\n"));
        }
        assert_eq!(snippet(&["prune", READ, "Err"]), snippet(&["wiki::add", READ, "String"]));
    }

    #[test]
    fn a_bullet_with_only_weak_fragments_needs_whole_words() {
        let cited = &parse("- `a.rs:1`: `prune` removes entries")[0];
        assert_eq!(cited.snippet, "prune");
        let repo = folder("whole-word");
        let status = |code: &str, snippet: &str| {
            fs::write(repo.join("a.rs"), code).unwrap();
            check(&repo, &entry("a.rs", 1, snippet))
        };
        assert_eq!(status("fn pruned() {}\n", &cited.snippet), Status::Stale);
        assert_eq!(status("fn re_prune() {}\n", &cited.snippet), Status::Stale);
        assert_eq!(status("pruned\nprune();\n", &cited.snippet), Status::Valid { line: 2 });
        assert_eq!(status("prune();\nErrors\n", "prune\nErr"), Status::Stale);
    }

    #[test]
    fn verdicts_are_kept_until_the_claim_changes() {
        let (repo, wiki) = (folder("verdict-repo"), folder("verdict-wiki"));
        run_git(&repo, &["init", "-q"]);
        commit(&repo, "a.rs", "fn a() {}\nfn b() {}\n");
        // A file without the verdict column is read as unchecked.
        fs::write(wiki.join(FILE), format!("{UNCHECKED_HEADER}\na.rs\t1\t1\tfn a()\ta\th\tb\tr\t2\n")).unwrap();
        assert_eq!(read(&wiki).unwrap()[0].verdict, "");
        let judged = |claim: &str, snippet: &str| Entry { verdict: SUPPORTED.into(), ..claimed("a.rs", 1, snippet, claim) };
        write(&wiki, &[judged("a", "fn a()"), judged("b", "fn b()")]).unwrap();
        // The same claim again keeps its verdict; a new claim on the same code has none.
        add(&wiki, &repo, "- `a.rs:1`: a\n  `fn a()`\n- `a.rs:2`: b is new\n  `fn b()`\n", "research", "run-2").unwrap();
        let verdicts = || read(&wiki).unwrap().into_iter().map(|e| (e.claim, e.verdict)).collect::<Vec<_>>();
        assert_eq!(verdicts(), [("a".into(), SUPPORTED.to_string()), ("b is new".into(), String::new())]);
        // A claim that prune rewrites loses its verdict.
        write(&wiki, &[judged("calls `fn a()`", "fn a()"), judged("b", "fn b()")]).unwrap();
        prune(&wiki, &repo).unwrap();
        assert_eq!(verdicts(), [("calls".into(), String::new()), ("b".into(), SUPPORTED.to_string())]);
    }

    #[test]
    fn the_cited_range_moves_with_its_code() {
        let (repo, wiki) = (folder("offset-repo"), folder("offset-wiki"));
        run_git(&repo, &["init", "-q"]);
        let code = "fn a() {\n    one();\n    let longest_line = two();\n}\nfn b() {}\n";
        commit(&repo, "a.rs", code);
        add(&wiki, &repo, "- `a.rs:1-4`: a calls one and two\n  `let longest_line = two();`\n  `one();`\n", "map", "run-1").unwrap();
        // The fragment outside the range, or no range: the range starts at the fragment.
        add(&wiki, &repo, "- `a.rs:9-10`: b\n  `fn b() {}`\n", "map", "run-1").unwrap();
        let e = read(&wiki).unwrap();
        assert_eq!((e[0].line, e[0].offset, e[1].line, e[1].offset), (3, 2, 5, 0));
        fs::write(repo.join("a.rs"), format!("// x\n{code}")).unwrap();
        let c = cited(&repo, &e[0]).unwrap();
        assert_eq!((c.line, c.start, c.end), (4, 2, 5));
        assert_eq!(c.code, "fn a() {\n    one();\n    let longest_line = two();\n}");
        // Cut at the end of the file.
        assert_eq!(cited(&repo, &e[1]).map(|c| (c.start, c.end, c.code)), Some((6, 6, "fn b() {}".to_string())));
        assert_eq!(ask(&wiki, &repo, &["two"], &[], QUERY_LIMIT), "## a.rs\nL2-5: a calls one and two\n  `let longest_line = two();`\n  `one();`");
        // A file of the previous layout reads with no offset.
        let text = fs::read_to_string(wiki.join(FILE)).unwrap().replace("\tverdict\toffset\n", "\tverdict\n").replace("\t2\n", "\n").replace("\t0\n", "\n");
        fs::write(wiki.join(FILE), text).unwrap();
        assert!(read(&wiki).unwrap().iter().all(|e| e.offset == 0));
    }

    #[test]
    fn a_query_hides_unsupported_claims() {
        let wrong = Entry { verdict: verdict(UNSUPPORTED, "two"), ..claimed("a.rs", 2, "two", "wrong") };
        let right = Entry { verdict: verdict(SUPPORTED, "one"), ..claimed("a.rs", 1, "one", "right") };
        // A verdict of the old checker, or on other code, counts as unchecked and is shown.
        let old = Entry { verdict: UNSUPPORTED.into(), ..claimed("b.rs", 1, "three", "old") };
        let moved = Entry { verdict: verdict(UNSUPPORTED, "four"), ..claimed("b.rs", 2, "four", "changed") };
        let files = [("a.rs", "one\ntwo\n"), ("b.rs", "three\nfour  ();\n")];
        let (repo, wiki) = stocked("unsupported", &files, &[right, wrong, old, moved]);
        assert_eq!(
            ask(&wiki, &repo, &["b.rs"], &[], QUERY_LIMIT),
            "## b.rs\nL1: old\n  `three`\nL2: changed\n  `four`\n1 entry hidden whose code does not support its claim."
        );
        write(&wiki, &read(&wiki).unwrap()[..2]).unwrap();
        fs::remove_file(wiki.join(QUERIES)).unwrap();
        assert_eq!(
            ask(&wiki, &repo, &["r"], &[], QUERY_LIMIT),
            "## a.rs\nL1: right\n  `one`\n1 entry hidden whose code does not support its claim."
        );
        assert_eq!(ask(&wiki, &repo, &[], &[], QUERY_LIMIT), "a.rs: 1\nTotal: 1\n1 entry hidden whose code does not support its claim.");
        let log = fs::read_to_string(wiki.join(QUERIES)).unwrap();
        assert!(log.lines().all(|l| l.contains(r#""unsupported":1"#)), "{log}");
    }

    #[test]
    fn the_line_is_the_longest_fragments() {
        let repo = folder("longest");
        fs::write(repo.join("a.rs"), "fn a()\n\nlet longer = 1;\n").unwrap();
        let e = entry("a.rs", 1, "fn a()\nlet longer = 1;");
        assert_eq!(check(&repo, &e), Status::Valid { line: 3 });
    }

    /// A repository with `files`, and a wiki folder holding `entries`.
    fn stocked(name: &str, files: &[(&str, &str)], entries: &[Entry]) -> (PathBuf, PathBuf) {
        let (repo, wiki) = (folder(&format!("{name}-repo")), folder(&format!("{name}-wiki")));
        run_git(&repo, &["init", "-q"]);
        for (file, text) in files {
            let path = repo.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        write(&wiki, entries).unwrap();
        (repo, wiki)
    }

    fn claimed(path: &str, line: usize, snippet: &str, claim: &str) -> Entry {
        Entry { claim: claim.into(), ..entry(path, line, snippet) }
    }

    fn ask(wiki: &Path, repo: &Path, terms: &[&str], paths: &[&str], limit: usize) -> String {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (terms, paths) = (owned(terms), owned(paths));
        let report = query(wiki, repo, &Query { terms: &terms, paths: &paths, limit }, None, None).unwrap();
        assert_eq!(report.warning, None);
        report.text
    }

    /// Two files with one entry each, to match against.
    fn two_files(name: &str) -> (PathBuf, PathBuf) {
        stocked(
            name,
            &[("src/Alpha.rs", "fn one() {}\n"), ("docs/beta.md", "two words\n")],
            &[
                claimed("src/Alpha.rs", 1, "fn one()", "The Parser starts here."),
                claimed("docs/beta.md", 1, "two words", "A note."),
            ],
        )
    }

    #[test]
    fn a_term_matches_claim_path_or_snippet_ignoring_case() {
        let (repo, wiki) = two_files("term");
        let found = |terms: &[&str]| {
            let text = ask(&wiki, &repo, terms, &[], QUERY_LIMIT);
            (text.contains("## src/Alpha.rs"), text.contains("## docs/beta.md"))
        };
        assert_eq!(found(&["pARSER"]), (true, false));
        assert_eq!(found(&["alpha"]), (true, false));
        assert_eq!(found(&["TWO   Words"]), (false, true));
        assert_eq!(found(&["parser", "note"]), (true, true));
        assert_eq!(ask(&wiki, &repo, &["absent"], &[], QUERY_LIMIT), "No entries match.");
    }

    #[test]
    fn a_path_prefix_matches_with_its_case_and_adds_to_the_terms() {
        let (repo, wiki) = two_files("path");
        let found = |terms: &[&str], paths: &[&str]| {
            let text = ask(&wiki, &repo, terms, paths, QUERY_LIMIT);
            (text.contains("## src/Alpha.rs"), text.contains("## docs/beta.md"))
        };
        assert_eq!(found(&[], &["src/"]), (true, false));
        assert_eq!(found(&[], &["./src/Al"]), (true, false));
        assert_eq!(found(&[], &["src/alpha"]), (false, false));
        assert_eq!(found(&[], &["Alpha"]), (false, false));
        assert_eq!(found(&["note"], &["src"]), (true, true));
    }

    #[test]
    fn matches_are_grouped_by_file_at_their_current_lines() {
        let (repo, wiki) = stocked(
            "group",
            &[("b.rs", "// moved\n// down\nfn b() {}\n"), ("a.rs", "fn a() {}\nlet t = '`';\nstruct S;\n")],
            &[
                claimed("b.rs", 1, "fn b()", "b   is\nhere."),
                claimed("a.rs", 3, "struct S;", "S exists."),
                claimed("a.rs", 1, "fn  a()\nlet t = '`';\n`", "a and a tick."),
            ],
        );
        assert_eq!(
            ask(&wiki, &repo, &["rs"], &[], QUERY_LIMIT),
            "## a.rs\nL2: a and a tick.\n  `fn a()`\n  ``let t = '`';``\n  `` ` ``\nL3: S exists.\n  `struct S;`\n\n## b.rs\nL3: b is here.\n  `fn b()`"
        );
    }

    #[test]
    fn a_range_is_shown_from_its_current_line() {
        let ranged = Entry { lines: 5, ..entry("a.rs", 2, "ten") };
        let code = format!("{}ten\n", "x\n".repeat(9));
        let (repo, wiki) = stocked("shown-range", &[("a.rs", &code)], &[ranged]);
        assert_eq!(ask(&wiki, &repo, &["claim"], &[], QUERY_LIMIT), "## a.rs\nL10-14: claim\n  `ten`");
    }

    #[test]
    fn matches_past_the_limit_are_counted() {
        let entries = [entry("a.rs", 3, "three"), entry("a.rs", 1, "one"), entry("a.rs", 2, "two")];
        let (repo, wiki) = stocked("limit", &[("a.rs", "one\ntwo\nthree\n")], &entries);
        assert_eq!(
            ask(&wiki, &repo, &["claim"], &[], 1),
            "## a.rs\nL1: claim\n  `one`\n2 more matched; narrow the terms."
        );
        assert_eq!(ask(&wiki, &repo, &["claim"], &[], 0), "3 more matched; narrow the terms.");
    }

    #[test]
    fn stale_entries_are_hidden_and_counted() {
        let entries = [entry("a.rs", 1, "one"), entry("a.rs", 1, "gone"), entry("no.rs", 1, "one")];
        let (repo, wiki) = stocked("stale", &[("a.rs", "one\n")], &entries[..2]);
        assert_eq!(ask(&wiki, &repo, &["claim"], &[], QUERY_LIMIT), "## a.rs\nL1: claim\n  `one`\n1 stale entry hidden.");
        write(&wiki, &entries).unwrap();
        assert_eq!(ask(&wiki, &repo, &["gone"], &[], QUERY_LIMIT), "No entries match.\n2 stale entries hidden.");
    }

    #[test]
    fn a_query_for_nothing_lists_the_files() {
        let entries = [entry("b.rs", 1, "one"), entry("a.rs", 1, "one"), entry("b.rs", 2, "two"), entry("a.rs", 1, "gone")];
        let (repo, wiki) = stocked("index", &[("a.rs", "one\n"), ("b.rs", "one\ntwo\n")], &entries);
        assert_eq!(ask(&wiki, &repo, &[], &[], 1), "a.rs: 1\nb.rs: 2\nTotal: 3\n1 stale entry hidden.");
    }

    #[test]
    fn a_wiki_without_entries_is_empty() {
        // Not a repository: an empty wiki needs no git.
        let wiki = folder("empty");
        assert_eq!(ask(&wiki, &wiki, &[], &[], QUERY_LIMIT), "The wiki is empty.");
        write(&wiki, &[]).unwrap();
        assert_eq!(ask(&wiki, &wiki, &["x"], &[], QUERY_LIMIT), "The wiki is empty.");
        let missing = wiki.join("missing");
        assert_eq!(ask(&missing, &wiki, &[], &[], QUERY_LIMIT), "The wiki is empty.");
        assert!(!missing.exists());
    }

    #[test]
    fn summarizes_the_wiki_use_of_a_run() {
        let wiki = folder("summary");
        write(&wiki, &[entry("a.rs", 1, "one"), entry("a.rs", 2, "two")]).unwrap();
        let log = [
            r#"{"run":"run-1","block":"research","shown":3}"#,
            r#"{"run":"run-1","block":"research","shown":4}"#,
            r#"{"run":"run-1","block":"plan","shown":0}"#,
            r#"{"run":"run-2","block":"plan","shown":9}"#,
            r#"{"run":null,"block":null,"shown":5}"#,
            "not json",
        ];
        fs::write(wiki.join(QUERIES), log.join("\n")).unwrap();
        assert_eq!(
            summary(&wiki, "run-1", Some(1), Some(2)),
            json!({"entries_start": 1, "entries_end": 2, "pruned": 2, "queries": 3, "shown": 7,
                "blocks": {"research": {"queries": 2, "shown": 7}, "plan": {"queries": 1, "shown": 0}}})
        );
        assert_eq!(
            summary(&wiki.join("missing"), "run-1", Some(0), None),
            json!({"entries_start": 0, "entries_end": 0, "pruned": null, "queries": 0, "shown": 0, "blocks": {}})
        );
        fs::write(wiki.join(FILE), "not the header\n").unwrap();
        assert_eq!(count(&wiki), None);
        assert!(summary(&wiki, "run-1", None, None)["entries_end"].is_null());
    }

    #[test]
    fn every_query_is_logged() {
        let entries = [entry("a.rs", 1, "one"), entry("a.rs", 2, "two"), entry("a.rs", 1, "gone")];
        let (repo, wiki) = stocked("log", &[("a.rs", "one\ntwo\n")], &entries);
        let (terms, paths) = (vec!["Claim".to_string()], vec!["./a".to_string()]);
        let q = Query { terms: &terms, paths: &paths, limit: 1 };
        query(&wiki, &repo, &q, Some("run-7"), Some("plan")).unwrap();
        query(&wiki, &repo, &Query { terms: &[], paths: &[], limit: 1 }, None, None).unwrap();
        let log = fs::read_to_string(wiki.join(QUERIES)).unwrap();
        let mut records: Vec<serde_json::Value> = log.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(records.len(), 2);
        for record in &mut records {
            let time = record.as_object_mut().unwrap().remove("time").unwrap();
            assert!(time.as_u64().unwrap() > 0);
        }
        assert_eq!(
            records[0],
            json!({"run": "run-7", "block": "plan", "terms": ["Claim"], "paths": ["./a"], "matched": 2, "shown": 1, "stale": 1, "unsupported": 0})
        );
        assert_eq!(
            records[1],
            json!({"run": null, "block": null, "terms": [], "paths": [], "matched": 2, "shown": 0, "stale": 1, "unsupported": 0})
        );
    }
}
