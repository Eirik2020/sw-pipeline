//! The claim check behind `issue2pr wiki check`. A wiki entry's snippet matching the code proves
//! the code is there, not that the claim is true. Here a small model sees one claim and the
//! snippet it cites, nothing else, and says whether the snippet supports the claim. The verdict
//! goes on the entry in `entries.tsv`, and each call is logged to `checks.jsonl`.
//!
//! The model runs through `claude -p` on the subscription login: `ANTHROPIC_API_KEY` is removed
//! from its environment, so a call never draws on API credits. It has no tools, no MCP servers,
//! its own short system prompt, and an empty folder, so no CLAUDE.md is loaded either.

use crate::wiki::{self, SUPPORTED, UNSUPPORTED};
use crate::{process, telemetry};
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const LOG: &str = "checks.jsonl";
/// Verdicts found since the last save before the store is saved again, so a stop loses little.
const SAVE_EVERY: usize = 10;

const SYSTEM: &str = "You check one fact in a wiki about a code base. You get a claim and the \
code fragments it cites, all from one file. You see nothing else of the code base, and you judge \
from the fragments alone, not from what such code usually does.

SUPPORTED: the fragments show what the claim says.
UNSUPPORTED: the fragments contradict the claim, or do not show it.

Answer with exactly two lines. The first is SUPPORTED or UNSUPPORTED. The second is one short \
sentence that says why.";

/// How to check.
pub struct Options {
    /// The `claude` program.
    pub program: PathBuf,
    /// The model, `haiku` unless told otherwise.
    pub model: String,
    /// Check every entry, not only the unchecked ones.
    pub all: bool,
    /// At most this many claims, None for no limit.
    pub limit: Option<usize>,
    /// Calls at once.
    pub jobs: usize,
    /// How long one call may take.
    pub timeout: Duration,
}

/// What a check did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Claims sent to the model. Entries with the same claim and snippet share one call.
    pub checked: usize,
    pub supported: usize,
    pub unsupported: usize,
    /// Calls that failed or gave no verdict; their entries stay unchecked.
    pub failed: usize,
    /// Unchecked claims after the check, including those over the limit.
    pub unchecked: usize,
}

/// One claim to judge: the key that entries share.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Claim {
    claim: String,
    snippet: String,
}

/// What came back for a claim.
struct Judged {
    claim: Claim,
    /// The first entry with this claim, for the log and the progress line.
    path: String,
    line: usize,
    verdict: Result<(String, String), String>,
    record: serde_json::Value,
}

/// Checks the claims of the wiki folder `wiki`. `progress` gets one line per claim judged.
pub fn check(wiki: &Path, opts: &Options, progress: &(dyn Fn(&str) + Sync)) -> Result<Report, String> {
    let entries = wiki::read(wiki)?;
    let mut seen = HashSet::new();
    let mut todo: VecDeque<(Claim, String, usize)> = VecDeque::new();
    for e in &entries {
        if !opts.all && !e.verdict.is_empty() {
            continue;
        }
        let claim = Claim { claim: e.claim.clone(), snippet: e.snippet.clone() };
        if seen.insert(claim.clone()) {
            todo.push_back((claim, e.path.clone(), e.line));
        }
    }
    if let Some(limit) = opts.limit {
        todo.truncate(limit);
    }
    let mut report = Report::default();
    if !todo.is_empty() {
        let scratch = std::env::temp_dir().join(format!("issue2pr-check-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let result = judge_all(wiki, opts, &scratch, todo, progress, &mut report);
        let _ = std::fs::remove_dir_all(&scratch);
        result?;
    }
    report.unchecked = wiki::read(wiki)?
        .iter()
        .filter(|e| e.verdict.is_empty())
        .map(|e| (&e.claim, &e.snippet))
        .collect::<HashSet<_>>()
        .len();
    Ok(report)
}

/// Runs the calls, `opts.jobs` at once, and saves the verdicts as they come.
fn judge_all(
    wiki: &Path,
    opts: &Options,
    scratch: &Path,
    todo: VecDeque<(Claim, String, usize)>,
    progress: &(dyn Fn(&str) + Sync),
    report: &mut Report,
) -> Result<(), String> {
    let queue = Arc::new(Mutex::new(todo));
    let (send, receive) = mpsc::channel::<Judged>();
    std::thread::scope(|s| {
        for _ in 0..opts.jobs.max(1) {
            let (queue, send) = (Arc::clone(&queue), send.clone());
            s.spawn(move || loop {
                let Some((claim, path, line)) = queue.lock().unwrap().pop_front() else { break };
                let (verdict, record) = judge(opts, scratch, &claim);
                if send.send(Judged { claim, path, line, verdict, record }).is_err() {
                    break;
                }
            });
        }
        drop(send);
        let mut pending: HashMap<Claim, String> = HashMap::new();
        let mut saved = Ok(());
        for judged in receive {
            report.checked += 1;
            let mut record = judged.record;
            record["path"] = judged.path.clone().into();
            record["line"] = judged.line.into();
            record["claim"] = judged.claim.claim.clone().into();
            record["snippet"] = judged.claim.snippet.clone().into();
            let at = format!("{}:{}", judged.path, judged.line);
            match judged.verdict {
                Ok((verdict, reason)) => {
                    if verdict == SUPPORTED {
                        report.supported += 1;
                    } else {
                        report.unsupported += 1;
                    }
                    progress(&format!("{verdict:<11} {at}: {} ({reason})", one_line(&judged.claim.claim)));
                    pending.insert(judged.claim, verdict);
                }
                Err(e) => {
                    report.failed += 1;
                    progress(&format!("{:<11} {at}: {e}", "failed"));
                }
            }
            if let Err(e) = telemetry::append_line(&wiki.join(LOG), &record) {
                progress(&format!("warning: {e}"));
            }
            if pending.len() >= SAVE_EVERY {
                saved = saved.and(save(wiki, &mut pending));
            }
        }
        saved.and(save(wiki, &mut pending))
    })
}

/// Puts the verdicts on every entry with that claim and snippet. The store is read again first,
/// so entries added during the check are kept.
fn save(wiki: &Path, pending: &mut HashMap<Claim, String>) -> Result<(), String> {
    if pending.is_empty() {
        return Ok(());
    }
    let mut entries = wiki::read(wiki)?;
    let mut changed = false;
    for e in &mut entries {
        let key = Claim { claim: e.claim.clone(), snippet: e.snippet.clone() };
        if let Some(verdict) = pending.get(&key) {
            if &e.verdict != verdict {
                e.verdict = verdict.clone();
                changed = true;
            }
        }
    }
    pending.clear();
    if changed {
        wiki::write(wiki, &entries)?;
    }
    Ok(())
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The question for one claim: the claim, and its fragments in a fence no fragment can close.
pub fn prompt(claim: &str, snippet: &str) -> String {
    let longest = snippet.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("Claim:\n{}\n\nThe code it cites:\n{fence}\n{snippet}\n{fence}\n\nDoes the code support the claim?", claim.trim())
}

/// The verdict and reason in a reply: the first word of the first line, SUPPORTED or
/// UNSUPPORTED in any case and with any markup around it, and the rest as the reason.
pub fn parse_reply(text: &str) -> Option<(String, String)> {
    let mut lines = text.trim().lines();
    let first = lines.next()?;
    let word: String = first
        .split_whitespace()
        .next()?
        .chars()
        .filter(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase();
    let verdict = match word.as_str() {
        "supported" => SUPPORTED,
        "unsupported" => UNSUPPORTED,
        _ => return None,
    };
    let rest_of_first = first.trim().split_once(char::is_whitespace).map_or("", |(_, rest)| rest).trim_start_matches(['*', ':', '-', ' ', '.']);
    let reason = std::iter::once(rest_of_first).chain(lines).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    Some((verdict.to_string(), reason))
}

/// One call: the verdict and reason, or why there is none, and the log record.
fn judge(opts: &Options, scratch: &Path, claim: &Claim) -> (Result<(String, String), String>, serde_json::Value) {
    let start = telemetry::now_ms();
    let mut cmd = Command::new(&opts.program);
    // The subscription login only, never API credits.
    cmd.env_remove("ANTHROPIC_API_KEY");
    cmd.current_dir(scratch).env("TMPDIR", scratch).args([
        "-p",
        &prompt(&claim.claim, &claim.snippet),
        "--model",
        &opts.model,
        "--output-format",
        "json",
        "--system-prompt",
        SYSTEM,
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
    ]);
    let mut record = json!({ "time": start, "model": opts.model });
    let result = call(&mut cmd, opts.timeout, &mut record);
    record["wall_ms"] = (telemetry::now_ms() - start).into();
    match &result {
        Ok((verdict, reason)) => {
            record["verdict"] = verdict.clone().into();
            record["reason"] = reason.clone().into();
        }
        Err(e) => {
            record["verdict"] = serde_json::Value::Null;
            record["error"] = e.clone().into();
        }
    }
    (result, record)
}

fn call(cmd: &mut Command, timeout: Duration, record: &mut serde_json::Value) -> Result<(String, String), String> {
    let out = process::run(cmd, None, timeout, false, "claude")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The result is the last JSON line.
    let result: Option<serde_json::Value> = stdout.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok());
    if let Some(r) = &result {
        record["cost_usd"] = r["total_cost_usd"].clone();
        record["usage"] = r["usage"].clone();
        record["session"] = r["session_id"].clone();
    }
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let said = result.as_ref().and_then(|r| r["result"].as_str()).unwrap_or(err.trim());
        return Err(format!("claude exited with {}: {}", out.status, one_line(said)));
    }
    let r = result.ok_or("claude printed no JSON result")?;
    let text = r["result"].as_str().ok_or("the result has no text")?;
    if r["is_error"].as_bool().unwrap_or(false) {
        return Err(format!("claude reported an error: {}", one_line(text)));
    }
    record["reply"] = text.into();
    parse_reply(text).ok_or_else(|| format!("no verdict in the reply: {}", one_line(text)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiki::Entry;
    use std::fs;

    #[test]
    fn reads_the_verdict() {
        let v = |t: &str| parse_reply(t);
        assert_eq!(v("SUPPORTED\nThe loop counts lines."), Some((SUPPORTED.into(), "The loop counts lines.".into())));
        assert_eq!(v("**Unsupported**: the field is u8.\n"), Some((UNSUPPORTED.into(), "the field is u8.".into())));
        assert_eq!(v("  supported.  "), Some((SUPPORTED.into(), String::new())));
        assert_eq!(v("Partly supported\nmaybe"), None);
        assert_eq!(v(""), None);
    }

    #[test]
    fn the_fence_outlasts_the_snippet() {
        let p = prompt(" counts ", "let t = '```';");
        assert!(p.starts_with("Claim:\ncounts\n"), "{p}");
        assert!(p.contains("\n````\nlet t = '```';\n````\n"), "{p}");
        assert!(prompt("c", "x").contains("\n```\nx\n```\n"));
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("issue2pr-claims-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A stand-in for `claude` that supports a claim with "true" in it, fails one with "fail"
    /// in it, and logs its arguments.
    fn stub(dir: &Path) -> PathBuf {
        let path = dir.join("claude");
        let script = r#"#!/bin/bash
printf '%s\n' "$@" > "$(dirname "$0")/args.$$"
[ -n "$ANTHROPIC_API_KEY" ] && { echo key >&2; exit 3; }
case "$2" in
  *fail*) echo '{"type":"result","is_error":true,"result":"overloaded"}'; exit 1 ;;
  *true*) r='SUPPORTED\nIt shows it.' ;;
  *) r='UNSUPPORTED\nIt does not.' ;;
esac
printf '{"type":"result","is_error":false,"total_cost_usd":0.001,"result":"%s"}\n' "$r"
"#;
        fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    fn entry(path: &str, claim: &str, snippet: &str, verdict: &str) -> Entry {
        Entry {
            path: path.into(),
            line: 1,
            lines: 1,
            snippet: snippet.into(),
            claim: claim.into(),
            commit: "abc".into(),
            block: "map".into(),
            run: "run-1".into(),
            added: 5,
            verdict: verdict.into(),
        }
    }

    fn options(program: PathBuf, all: bool) -> Options {
        Options { program, model: "haiku".into(), all, limit: None, jobs: 3, timeout: Duration::from_secs(20) }
    }

    #[test]
    fn checks_the_unchecked_claims_and_keeps_the_verdicts() {
        let (bin, wiki) = (folder("bin"), folder("wiki"));
        let program = stub(&bin);
        let entries = [
            entry("a.rs", "true claim", "fn a()", ""),
            entry("b.rs", "true claim", "fn a()", ""),
            entry("a.rs", "wrong claim", "fn b()", ""),
            entry("a.rs", "will fail", "fn c()", ""),
            entry("a.rs", "already judged", "fn d()", UNSUPPORTED),
        ];
        wiki::write(&wiki, &entries).unwrap();
        let lines = Mutex::new(Vec::new());
        let report = check(&wiki, &options(program.clone(), false), &|l| lines.lock().unwrap().push(l.to_string())).unwrap();
        assert_eq!(report, Report { checked: 3, supported: 1, unsupported: 1, failed: 1, unchecked: 1 });
        let verdicts: Vec<String> = wiki::read(&wiki).unwrap().into_iter().map(|e| e.verdict).collect();
        assert_eq!(verdicts, [SUPPORTED, SUPPORTED, UNSUPPORTED, "", UNSUPPORTED]);
        assert_eq!(lines.lock().unwrap().len(), 3);
        let log = fs::read_to_string(wiki.join(LOG)).unwrap();
        assert_eq!(log.lines().count(), 3);
        assert!(log.contains(r#""reason":"It does not.""#), "{log}");
        assert!(log.contains(r#""error":"claude exited with"#), "{log}");

        // The model sees only the claim and its snippet, with no tools.
        let args: Vec<String> = fs::read_dir(&bin)
            .unwrap()
            .filter_map(|f| f.ok())
            .filter(|f| f.file_name().to_string_lossy().starts_with("args."))
            .map(|f| fs::read_to_string(f.path()).unwrap())
            .collect();
        assert_eq!(args.len(), 3);
        let wrong = args.iter().find(|a| a.contains("wrong claim")).unwrap();
        assert!(wrong.contains("--model\nhaiku\n"), "{wrong}");
        assert!(wrong.contains("--tools\n\n--strict-mcp-config\n"), "{wrong}");
        assert!(!wrong.contains("fn a()") && !wrong.contains("a.rs"), "{wrong}");

        // Again: only the failed one is asked, and an API key never reaches the model.
        let again = check(&wiki, &options(program.clone(), false), &|_| {}).unwrap();
        assert_eq!(again, Report { checked: 1, failed: 1, unchecked: 1, ..Report::default() });
        std::env::set_var("ANTHROPIC_API_KEY", "sk-test");
        let all = check(&wiki, &options(program, true), &|_| {}).unwrap();
        std::env::remove_var("ANTHROPIC_API_KEY");
        assert_eq!(all, Report { checked: 4, supported: 1, unsupported: 2, failed: 1, unchecked: 1 });
        assert_eq!(wiki::read(&wiki).unwrap()[4].verdict, UNSUPPORTED);
    }

    #[test]
    fn the_limit_caps_the_calls() {
        let (bin, wiki) = (folder("limit-bin"), folder("limit-wiki"));
        let program = stub(&bin);
        wiki::write(&wiki, &[entry("a.rs", "true one", "x", ""), entry("a.rs", "true two", "y", "")]).unwrap();
        let opts = Options { limit: Some(1), ..options(program, false) };
        let report = check(&wiki, &opts, &|_| {}).unwrap();
        assert_eq!(report, Report { checked: 1, supported: 1, unchecked: 1, ..Report::default() });
        assert_eq!(fs::read_to_string(wiki.join(LOG)).unwrap().lines().count(), 1);
    }

    #[test]
    fn nothing_to_check_calls_nothing() {
        let wiki = folder("empty-wiki");
        let opts = options(PathBuf::from("/nonexistent/claude"), false);
        assert_eq!(check(&wiki, &opts, &|_| {}).unwrap(), Report::default());
        assert!(!wiki.join(LOG).exists());
    }
}
