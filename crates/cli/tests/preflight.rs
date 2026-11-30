//! A run works in a fresh git worktree of the target repository, and hung commands are stopped.

use std::path::{Path, PathBuf};
use std::process::Command;

const PIPELINE: &str = r#"
[[block]]
id = "issue"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "work"
kind = "step"
command = ["sh", "-c", "COMMAND"]
ports = [
  { name = "after", dir = "in", type = "context" },
  { name = "out", dir = "out", type = "context" },
  { name = "fail", dir = "out", type = "error" },
]

[[block]]
id = "pass"
kind = "pass"
ports = [{ name = "in", dir = "in", type = "context" }]

[[block]]
id = "fail"
kind = "fail"
ports = [{ name = "in", dir = "in", type = "error" }]

[[line]]
from = "issue.run"
to = "work.after"
[[line]]
from = "work.out"
to = "pass.in"
[[line]]
from = "work.fail"
to = "fail.in"
"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A bare `origin` with two commits, and a checkout of it that is one commit behind and has
/// an uncommitted file.
fn setup(name: &str, command: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-pre-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("flow")).unwrap();
    std::fs::write(dir.join("flow/p.toml"), PIPELINE.replace("COMMAND", command)).unwrap();
    git(&dir, &["init", "-q", "--bare", "origin.git"]);
    git(&dir, &["clone", "-q", "origin.git", "mine"]);
    let mine = dir.join("mine");
    git(&mine, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&mine, &["push", "-q", "origin", "HEAD:main"]);
    git(&dir, &["clone", "-q", "origin.git", "other"]);
    git(&dir.join("other"), &["commit", "-q", "--allow-empty", "-m", "second"]);
    git(&dir.join("other"), &["push", "-q", "origin", "HEAD:main"]);
    std::fs::write(mine.join("draft.txt"), "work in progress").unwrap();
    dir
}

fn cli(dir: &Path, repo: &Path, env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.arg("--pipeline").arg(dir.join("flow/p.toml")).args(["run", "--repo"]).arg(repo).arg("7");
    cmd.env("ISSUE2PR_OUT", dir.join("out"))
        .env("SW_FACTORY", dir.join("no-factory"))
        .env_remove("ISSUE2PR_WIKI");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_run_works_in_a_fresh_worktree_at_the_newest_remote_commit() {
    let dir = setup("worktree", "touch made-by-run; git log -1 --format=%s; git status --porcelain; pwd");
    let mine = dir.join("mine");
    let (code, out, err) = cli(&dir, &mine, &[]);
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "second", "the worktree starts at origin's newest commit: {out}");
    assert_eq!(lines[1], "?? made-by-run", "the worktree is clean, without the checkout's draft: {out}");
    assert!(lines[2].contains("/out/") && lines[2].ends_with("/worktree"), "{out}");
    assert!(err.contains("working in a fresh worktree"), "{err}");
    assert!(!mine.join("made-by-run").exists(), "the run must not touch the person's checkout");
    assert!(mine.join("draft.txt").exists());
    assert_eq!(git(&mine, &["log", "-1", "--format=%s"]), "first", "the checkout is not moved");
    assert_eq!(git(&mine, &["worktree", "list"]).lines().count(), 1, "a passed run removes its worktree");
}

#[test]
fn a_failed_run_keeps_its_worktree_for_a_look() {
    let dir = setup("failed", "echo broken >&2; exit 3");
    let (code, _, err) = cli(&dir, &dir.join("mine"), &[]);
    assert_eq!(code, 1);
    assert!(err.contains("the worktree is kept for a look at"), "{err}");
    assert_eq!(git(&dir.join("mine"), &["worktree", "list"]).lines().count(), 2);
}

#[test]
fn a_hung_step_is_stopped_and_fails_the_run() {
    let dir = setup("hang", "sleep 30 & sleep 30");
    let start = std::time::Instant::now();
    let (code, _, err) = cli(&dir, &dir.join("mine"), &[("ISSUE2PR_STEP_TIMEOUT", "1")]);
    assert_eq!(code, 1);
    assert!(err.contains("FAIL at work -> fail: ERROR: sh did not finish within 1s and was stopped"), "{err}");
    assert!(start.elapsed().as_secs() < 20, "the run waited for the hung step and its children");
}

#[test]
fn a_repository_without_commits_is_worked_on_in_place() {
    let dir = setup("empty", "pwd");
    let empty = dir.join("empty");
    git(&dir, &["init", "-q", "empty"]);
    let (code, out, err) = cli(&dir, &empty, &[]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("has no commits yet"), "{err}");
    assert_eq!(out.trim(), std::fs::canonicalize(&empty).unwrap().to_str().unwrap());
}

/// The record of the only run in `dir/out`.
fn only_run(dir: &Path) -> serde_json::Value {
    let index = std::fs::read_to_string(dir.join("out/runs.jsonl")).unwrap();
    assert_eq!(index.lines().count(), 1, "{index}");
    serde_json::from_str(index.trim()).unwrap()
}

#[test]
fn a_run_prunes_stale_wiki_entries_at_its_start() {
    let dir = setup("prune", "true");
    let other = dir.join("other");
    let commit = |file: &str, text: &str| {
        std::fs::write(other.join(file), text).unwrap();
        git(&other, &["add", file]);
        git(&other, &["commit", "-q", "-m", file]);
        git(&other, &["rev-parse", "HEAD"])
    };
    // `old_a` is in main's history but no longer in its code; `side_b` is only on a branch.
    let merged = commit("a.rs", "fn old_a() {}\n");
    commit("a.rs", "fn new_a() {}\n");
    git(&other, &["push", "-q", "origin", "HEAD:main"]);
    git(&other, &["checkout", "-q", "-b", "side"]);
    let unmerged = commit("b.rs", "fn side_b() {}\n");
    git(&other, &["push", "-q", "origin", "side"]);
    let wiki = dir.join("wiki");
    std::fs::create_dir_all(&wiki).unwrap();
    let entries = format!(
        "path\tline\tlines\tsnippet\tclaim\tcommit\tblock\trun\tadded\n\
         a.rs\t1\t1\tfn old_a()\told a\t{merged}\t\t\t1\n\
         b.rs\t1\t1\tfn side_b()\tside b\t{unmerged}\t\t\t2\n"
    );
    std::fs::write(wiki.join("entries.tsv"), entries).unwrap();

    let (code, _, err) = cli(&dir, &dir.join("mine"), &[("ISSUE2PR_WIKI", wiki.to_str().unwrap())]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("wiki: pruned 1 stale entries, merged 0"), "{err}");
    let left = std::fs::read_to_string(wiki.join("entries.tsv")).unwrap();
    assert!(!left.contains("old_a") && left.contains("side_b"), "{left}");
    let run = only_run(&dir);
    assert_eq!(run["summary"]["wiki"]["pruned"], 1, "{run}");
    assert_eq!(run["summary"]["wiki"]["entries_start"], 2, "{run}");
}

#[test]
fn a_malformed_wiki_only_warns() {
    let dir = setup("prune-bad", "true");
    let wiki = dir.join("wiki");
    std::fs::create_dir_all(&wiki).unwrap();
    std::fs::write(wiki.join("entries.tsv"), "not a header\n").unwrap();
    let (code, _, err) = cli(&dir, &dir.join("mine"), &[("ISSUE2PR_WIKI", wiki.to_str().unwrap())]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("WARNING: wiki: nothing pruned:") && err.contains("PASS"), "{err}");
    assert_eq!(std::fs::read_to_string(wiki.join("entries.tsv")).unwrap(), "not a header\n");
    let run = only_run(&dir);
    assert!(run["summary"]["wiki"]["pruned"].is_null(), "{run}");
}

#[test]
fn a_run_records_its_use_of_the_adrs() {
    let dir = setup("adr", "true");
    let wiki = dir.join("wiki");
    std::fs::create_dir_all(wiki.join("adr")).unwrap();
    let (code, _, err) = cli(&dir, &dir.join("mine"), &[("ISSUE2PR_WIKI", wiki.to_str().unwrap())]);
    assert_eq!(code, 0, "{err}");
    let run = only_run(&dir);
    assert_eq!(run["summary"]["adr"], serde_json::json!({"queries": 0, "ids": [], "misses": []}), "{run}");
}

const DRAFT: &str = "# ADR-draft-1: One owner (2026-11-29)\n\nStatus: proposed\nTags: uart\nPaths: src/uart/\n\n\
    ## Context\nc\n## Decision\nd\n## Rejected\nr\n## Consequences\nq\n";

fn two_drafts() -> String {
    format!("ADRs: 2\n\n## Draft ADRs\n\n{DRAFT}\n{}", DRAFT.replace("One owner", "Two owners"))
}

/// Runs a step that pipes `report` through the ADR gate.
fn run_gate(name: &str, report: &str, env: &[(&str, &str)]) -> (PathBuf, i32, String) {
    let dir = setup(name, "issue2pr adr gate < $REPORT");
    let file = dir.join("report.md");
    std::fs::write(&file, report).unwrap();
    let mut env = env.to_vec();
    env.push(("REPORT", file.to_str().unwrap()));
    let (code, _, err) = cli(&dir, &dir.join("mine"), &env);
    (dir, code, err)
}

#[test]
fn a_stop_at_the_adr_gate_is_recorded_as_waiting_for_approval() {
    let (dir, code, err) = run_gate("gate-stop", &two_drafts(), &[("ISSUE2PR_WIKI", "off")]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("FAIL at work -> fail"), "{err}");
    let run = only_run(&dir);
    assert_eq!(run["result"], "waiting_for_approval", "{run}\n{err}");
    assert!(run["error"].is_string(), "{run}");
    let folder = Path::new(run["dir"].as_str().unwrap());
    let adr = serde_json::json!({"drafts": 2, "drafts_dir": folder.join("adr")});
    assert_eq!(run["summary"]["adr"], adr, "{run}");
    let full: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(folder.join("run.json")).unwrap()).unwrap();
    assert_eq!(full["result"], "waiting_for_approval", "{full}");
    assert_eq!(full["summary"]["adr"], adr, "{full}");

    let out = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .arg("report")
        .env("ISSUE2PR_OUT", dir.join("out"))
        .env("SW_FACTORY", dir.join("no-factory"))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(out.contains("waiting_for_approval (2)"), "{out}");
    assert!(out.contains("1 runs, 0 passed, 1 waiting for approval (2 drafts)"), "{out}");
}

#[test]
fn a_gate_stop_with_a_wiki_keeps_the_adr_use() {
    let wiki = std::env::temp_dir().join(format!("issue2pr-pre-gate-wiki-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&wiki);
    std::fs::create_dir_all(&wiki).unwrap();
    let (dir, code, err) = run_gate("gate-wiki", &two_drafts(), &[("ISSUE2PR_WIKI", wiki.to_str().unwrap())]);
    assert_eq!(code, 1, "{err}");
    let run = only_run(&dir);
    assert_eq!(run["result"], "waiting_for_approval", "{run}\n{err}");
    let drafts_dir = Path::new(run["dir"].as_str().unwrap()).join("adr");
    let adr = serde_json::json!({"queries": 0, "ids": [], "misses": [], "drafts": 2, "drafts_dir": drafts_dir});
    assert_eq!(run["summary"]["adr"], adr, "{run}");
}

#[test]
fn a_gate_error_is_a_failure() {
    let (dir, code, err) = run_gate("gate-error", "ADRs: 2\n", &[("ISSUE2PR_WIKI", "off")]);
    assert_eq!(code, 1, "{err}");
    let run = only_run(&dir);
    assert_eq!(run["result"], "fail", "{run}\n{err}");
    assert!(run["summary"]["adr"].is_null(), "{run}");
    assert!(!Path::new(run["dir"].as_str().unwrap()).join("gate-stop.json").exists());
}

#[test]
fn every_run_gets_its_own_artifact_folder() {
    let dir = setup("folders", "true");
    for _ in 0..3 {
        assert_eq!(cli(&dir, &dir.join("mine"), &[]).0, 0);
    }
    let runs = std::fs::read_dir(dir.join("out")).unwrap().filter(|e| e.as_ref().unwrap().path().is_dir() && e.as_ref().unwrap().file_name() != "functions");
    assert_eq!(runs.count(), 3);
    let index = std::fs::read_to_string(dir.join("out/runs.jsonl")).unwrap();
    assert_eq!(index.lines().count(), 3, "one runs.jsonl line per run");
}
