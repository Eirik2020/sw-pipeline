//! The claim check behind `issue2pr wiki check`. A wiki entry's snippet matching the code proves
//! the code is there, not that the claim is true. Here a small model sees one claim and the
//! lines it cites (the whole cited range, read from the current file), nothing else, and says
//! whether those lines support the claim. The verdict goes on the entry in `entries.tsv`, tied
//! to the checker version and the code it judged, and each call is logged to `checks.jsonl`.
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
/// The most cited lines shown; a longer range is cut, and the log says so.
pub const MAX_LINES: usize = 200;

const SYSTEM: &str = "You check one fact in a wiki about a code base. You get a claim and the \
lines of code it cites, from one file. You see nothing else of the code base. Judge from what \
these lines do, not from names, comments, or what such code usually does.

The claim is SUPPORTED only when the lines shown establish every part of it. If any part rests \
on something the lines do not show (code elsewhere, what a called function does, how callers \
use it), or the lines contradict any part, the claim is UNSUPPORTED. When in doubt, it is \
UNSUPPORTED.

Answer in this form: first one or two short sentences that check each part of the claim against \
the lines. Then a last line that holds exactly one word, SUPPORTED or UNSUPPORTED, and nothing \
else.";

/// How to check.
pub struct Options {
    /// The `claude` program.
    pub program: PathBuf,
    /// The model, `haiku` unless told otherwise.
    pub model: String,
    /// Check every valid entry, not only those without a current verdict.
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
    /// Claims sent to the model. Entries with the same claim and cited code share one call.
    pub checked: usize,
    pub supported: usize,
    pub unsupported: usize,
    /// Calls that failed or gave no verdict in the required form; their entries stay unchecked.
    pub failed: usize,
    /// Claims without a current verdict after the check, including those over the limit.
    pub unchecked: usize,
    /// Stale entries, which are not checked: their code is gone.
    pub stale: usize,
}

/// One claim to judge: the key that entries share.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Claim {
    claim: String,
    code: String,
}

/// A claim to judge, with the first entry that makes it, for the log and the progress line.
struct Todo {
    claim: Claim,
    path: String,
    start: usize,
    end: usize,
}

/// What came back for a claim.
struct Judged {
    todo: Todo,
    verdict: Result<(String, String), String>,
    record: serde_json::Value,
}

/// The claims of `entries` that need a verdict (all valid ones with `all`), each once, and the
/// number of stale entries.
fn pending(root: &Path, entries: &[wiki::Entry], all: bool) -> (Vec<Todo>, usize) {
    let mut seen = HashSet::new();
    let (mut todo, mut stale) = (Vec::new(), 0);
    for e in entries {
        let Some(c) = wiki::cited(root, e) else {
            stale += 1;
            continue;
        };
        if !all && wiki::current_verdict(e, &c.code).is_some() {
            continue;
        }
        let claim = Claim { claim: e.claim.clone(), code: c.code };
        if seen.insert(claim.clone()) {
            todo.push(Todo { claim, path: e.path.clone(), start: c.start, end: c.end });
        }
    }
    (todo, stale)
}

/// Checks the claims of the wiki folder `wiki` against the code of the repository `repo` is in.
/// `progress` gets one line per claim judged.
pub fn check(wiki: &Path, repo: &Path, opts: &Options, progress: &(dyn Fn(&str) + Sync)) -> Result<Report, String> {
    let entries = wiki::read(wiki)?;
    let mut report = Report::default();
    if entries.is_empty() {
        return Ok(report);
    }
    let root = wiki::root(repo)?;
    let (mut todo, stale) = pending(&root, &entries, opts.all);
    report.stale = stale;
    if let Some(limit) = opts.limit {
        todo.truncate(limit);
    }
    if !todo.is_empty() {
        let scratch = std::env::temp_dir().join(format!("issue2pr-check-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let result = judge_all(wiki, &root, opts, &scratch, todo.into(), progress, &mut report);
        let _ = std::fs::remove_dir_all(&scratch);
        result?;
    }
    report.unchecked = pending(&root, &wiki::read(wiki)?, false).0.len();
    Ok(report)
}

/// Runs the calls, `opts.jobs` at once, and saves the verdicts as they come.
fn judge_all(
    wiki: &Path,
    root: &Path,
    opts: &Options,
    scratch: &Path,
    todo: VecDeque<Todo>,
    progress: &(dyn Fn(&str) + Sync),
    report: &mut Report,
) -> Result<(), String> {
    let queue = Arc::new(Mutex::new(todo));
    let (send, receive) = mpsc::channel::<Judged>();
    std::thread::scope(|s| {
        for _ in 0..opts.jobs.max(1) {
            let (queue, send) = (Arc::clone(&queue), send.clone());
            s.spawn(move || loop {
                let Some(todo) = queue.lock().unwrap().pop_front() else { break };
                let (verdict, record) = judge(opts, scratch, &todo.claim);
                if send.send(Judged { todo, verdict, record }).is_err() {
                    break;
                }
            });
        }
        drop(send);
        let mut found: HashMap<Claim, String> = HashMap::new();
        let mut saved = Ok(());
        for judged in receive {
            report.checked += 1;
            let todo = judged.todo;
            let mut record = judged.record;
            record["path"] = todo.path.clone().into();
            record["start"] = todo.start.into();
            record["end"] = todo.end.into();
            record["claim"] = todo.claim.claim.clone().into();
            record["code"] = todo.claim.code.clone().into();
            record["checker"] = wiki::CHECKER.into();
            let at = format!("{}:{}-{}", todo.path, todo.start, todo.end);
            match judged.verdict {
                Ok((verdict, reason)) => {
                    if verdict == SUPPORTED {
                        report.supported += 1;
                    } else {
                        report.unsupported += 1;
                    }
                    progress(&format!("{verdict:<11} {at}: {} ({reason})", one_line(&todo.claim.claim)));
                    found.insert(todo.claim, verdict);
                }
                Err(e) => {
                    report.failed += 1;
                    progress(&format!("{:<11} {at}: {e}", "failed"));
                }
            }
            if let Err(e) = telemetry::append_line(&wiki.join(LOG), &record) {
                progress(&format!("warning: {e}"));
            }
            if found.len() >= SAVE_EVERY {
                saved = saved.and(save(wiki, root, &mut found));
            }
        }
        saved.and(save(wiki, root, &mut found))
    })
}

/// Puts the verdicts on every entry with that claim and cited code. The store is read again
/// first, so entries added during the check are kept.
fn save(wiki: &Path, root: &Path, found: &mut HashMap<Claim, String>) -> Result<(), String> {
    if found.is_empty() {
        return Ok(());
    }
    let mut entries = wiki::read(wiki)?;
    let mut changed = false;
    for e in &mut entries {
        let Some(c) = wiki::cited(root, e) else { continue };
        let key = Claim { claim: e.claim.clone(), code: c.code };
        if let Some(word) = found.get(&key) {
            let verdict = wiki::verdict(word, &key.code);
            if e.verdict != verdict {
                e.verdict = verdict;
                changed = true;
            }
        }
    }
    found.clear();
    if changed {
        wiki::write(wiki, &entries)?;
    }
    Ok(())
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The question for one claim: the claim, and its cited lines (at most MAX_LINES) in a fence no
/// line can close.
pub fn prompt(claim: &str, code: &str) -> String {
    let shown: Vec<&str> = code.split('\n').take(MAX_LINES).collect();
    let code = shown.join("\n");
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("Claim:\n{}\n\nThe lines it cites:\n{fence}\n{code}\n{fence}\n\nDo these lines support every part of the claim?", claim.trim())
}

/// The verdict and reason of a reply in the required form: the last line is exactly SUPPORTED
/// or UNSUPPORTED, alone, and the lines above it are the reason. Anything else is no verdict.
pub fn parse_reply(text: &str) -> Option<(String, String)> {
    let lines: Vec<&str> = text.trim().lines().collect();
    let (last, above) = lines.split_last()?;
    let verdict = match last.trim() {
        "SUPPORTED" => SUPPORTED,
        "UNSUPPORTED" => UNSUPPORTED,
        _ => return None,
    };
    let reason = above.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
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
        &prompt(&claim.claim, &claim.code),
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
    if claim.code.split('\n').count() > MAX_LINES {
        record["cut_at"] = MAX_LINES.into();
    }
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
    fn reads_only_a_verdict_in_the_required_form() {
        let v = |t: &str| parse_reply(t);
        assert_eq!(v("The loop counts lines.\nSUPPORTED"), Some((SUPPORTED.into(), "The loop counts lines.".into())));
        assert_eq!(v("Not shown.\n\nUNSUPPORTED\n"), Some((UNSUPPORTED.into(), "Not shown.".into())));
        assert_eq!(v("  UNSUPPORTED  "), Some((UNSUPPORTED.into(), String::new())));
        // The replies the old parser misread in the trial, and other near misses.
        for bad in [
            "SUPPORTED: no, UNSUPPORTED because the call is not shown.",
            "SUPPORTED? No.",
            "SUPPORTED/UNSUPPORTED: UNSUPPORTED",
            "UNSUPPORTED\nThe second line is a reason.",
            "Reason.\n**UNSUPPORTED**",
            "Reason.\nSupported",
            "Reason.\nUNSUPPORTED.",
            "",
        ] {
            assert_eq!(v(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_fence_outlasts_the_code_and_long_ranges_are_cut() {
        let p = prompt(" counts ", "let t = '```';");
        assert!(p.starts_with("Claim:\ncounts\n"), "{p}");
        assert!(p.contains("\n````\nlet t = '```';\n````\n"), "{p}");
        assert!(prompt("c", "x").contains("\n```\nx\n```\n"));
        let long: Vec<String> = (1..=MAX_LINES + 5).map(|n| format!("line{n}")).collect();
        let p = prompt("c", &long.join("\n"));
        assert!(p.contains(&format!("line{MAX_LINES}\n```")) && !p.contains(&format!("line{}", MAX_LINES + 1)), "{p}");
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
  *true*) r='It shows it.\nSUPPORTED' ;;
  *) r='It does not.\nUNSUPPORTED' ;;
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

    fn entry(path: &str, line: usize, lines: usize, claim: &str, snippet: &str) -> Entry {
        Entry {
            path: path.into(),
            line,
            lines,
            snippet: snippet.into(),
            claim: claim.into(),
            commit: "abc".into(),
            block: "map".into(),
            run: "run-1".into(),
            added: 5,
            verdict: String::new(),
            offset: 0,
        }
    }

    fn options(program: PathBuf, all: bool) -> Options {
        Options { program, model: "haiku".into(), all, limit: None, jobs: 3, timeout: Duration::from_secs(20) }
    }

    /// A git repository with `files`, a wiki holding `entries`, and a folder with the stub.
    fn setup(name: &str, files: &[(&str, &str)], entries: &[Entry]) -> (PathBuf, PathBuf, PathBuf) {
        let (repo, wiki, bin) = (folder(&format!("{name}-repo")), folder(&format!("{name}-wiki")), folder(&format!("{name}-bin")));
        let ok = Command::new("git").arg("-C").arg(&repo).args(["init", "-q"]).status().unwrap().success();
        assert!(ok);
        for (file, text) in files {
            fs::write(repo.join(file), text).unwrap();
        }
        wiki::write(&wiki, entries).unwrap();
        let program = stub(&bin);
        (repo, wiki, program)
    }

    fn logged_args(program: &Path) -> Vec<String> {
        fs::read_dir(program.parent().unwrap())
            .unwrap()
            .filter_map(|f| f.ok())
            .filter(|f| f.file_name().to_string_lossy().starts_with("args."))
            .map(|f| fs::read_to_string(f.path()).unwrap())
            .collect()
    }

    const CODE: &str = "fn a() {\n    one();\n    two();\n}\nfn b() {}\nfn c() {}\nfn d() {}\n";

    #[test]
    fn judges_the_whole_cited_range_and_keeps_the_verdicts() {
        // `two();` is the longest fragment, on line 3; the range starts at line 1.
        let ranged = Entry { line: 3, offset: 2, ..entry("a.rs", 3, 4, "true: a calls one then two", "two();") };
        let entries = [
            ranged,
            entry("a.rs", 5, 1, "wrong claim", "fn b()"),
            entry("a.rs", 6, 1, "will fail", "fn c()"),
            entry("a.rs", 7, 1, "true but judged", "fn d()"),
            entry("gone.rs", 1, 1, "stale", "x"),
        ];
        let (repo, wiki, program) = setup("range", &[("a.rs", CODE)], &entries);
        // A current verdict is not asked again.
        let mut stored = wiki::read(&wiki).unwrap();
        stored[3].verdict = wiki::verdict(UNSUPPORTED, "fn d() {}");
        wiki::write(&wiki, &stored).unwrap();
        let lines = Mutex::new(Vec::new());
        let print = |l: &str| lines.lock().unwrap().push(l.to_string());
        let report = check(&wiki, &repo, &options(program.clone(), false), &print).unwrap();
        assert_eq!(report, Report { checked: 3, supported: 1, unsupported: 1, failed: 1, unchecked: 1, stale: 1 });
        let words: Vec<Option<String>> = wiki::read(&wiki)
            .unwrap()
            .iter()
            .map(|e| wiki::cited(&repo, e).and_then(|c| wiki::current_verdict(e, &c.code).map(str::to_string)))
            .collect();
        let some = |w: &str| Some(w.to_string());
        assert_eq!(words, [some(SUPPORTED), some(UNSUPPORTED), None, some(UNSUPPORTED), None]);
        assert!(lines.lock().unwrap().iter().any(|l| l.starts_with("supported   a.rs:1-4: true: a calls one then two")), "{lines:?}");

        // The model saw the whole range, and nothing else: no path, no tools.
        let args = logged_args(&program);
        let first = args.iter().find(|a| a.contains("a calls one")).unwrap();
        assert!(first.contains("fn a() {\n    one();\n    two();\n}\n```"), "{first}");
        assert!(!first.contains("a.rs") && !first.contains("fn b()"), "{first}");
        assert!(first.contains("--model\nhaiku\n") && first.contains("--tools\n\n--strict-mcp-config\n"), "{first}");
        let log = fs::read_to_string(wiki.join(LOG)).unwrap();
        assert_eq!(log.lines().count(), 3);
        assert!(log.contains(r#""reason":"It does not.""#) && log.contains(r#""checker":2"#), "{log}");

        // Changed code, a verdict from the old checker, and an API key in the environment.
        fs::write(repo.join("a.rs"), CODE.replace("fn b() {}", "fn b() { three(); }")).unwrap();
        let mut stored = wiki::read(&wiki).unwrap();
        stored[0].verdict = SUPPORTED.into();
        wiki::write(&wiki, &stored).unwrap();
        std::env::set_var("ANTHROPIC_API_KEY", "sk-test");
        let again = check(&wiki, &repo, &options(program, false), &|_| {}).unwrap();
        std::env::remove_var("ANTHROPIC_API_KEY");
        assert_eq!(again, Report { checked: 3, supported: 1, unsupported: 1, failed: 1, unchecked: 1, stale: 1 });
    }

    #[test]
    fn the_limit_caps_the_calls() {
        let entries = [entry("a.rs", 5, 1, "true one", "fn b()"), entry("a.rs", 6, 1, "true two", "fn c()")];
        let (repo, wiki, program) = setup("limit", &[("a.rs", CODE)], &entries);
        let opts = Options { limit: Some(1), ..options(program, false) };
        let report = check(&wiki, &repo, &opts, &|_| {}).unwrap();
        assert_eq!(report, Report { checked: 1, supported: 1, unchecked: 1, ..Report::default() });
        assert_eq!(fs::read_to_string(wiki.join(LOG)).unwrap().lines().count(), 1);
    }

    #[test]
    fn nothing_to_check_calls_nothing() {
        let wiki = folder("empty-wiki");
        let opts = options(PathBuf::from("/nonexistent/claude"), false);
        assert_eq!(check(&wiki, &wiki, &opts, &|_| {}).unwrap(), Report::default());
        assert!(!wiki.join(LOG).exists());
    }
}
