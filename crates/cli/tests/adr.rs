//! `issue2pr adr`: the gate in a pipeline, and approval that a run cannot give.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const DRAFT: &str = "# ADR-draft-1: One owner (2026-11-29)\n\nStatus: proposed\nTags: uart\nPaths: src/uart/\n\n\
    ## Context\nc\n## Decision\nd\n## Rejected\nr\n## Consequences\nq\n";

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-adr-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `issue2pr adr ...` in `dir`, without `ISSUE2PR_WIKI`. `SW_FACTORY` points to a missing
/// folder and there is no pipeline file.
fn command(dir: &Path, args: &[&str]) -> Command {
    let missing = dir.join("missing");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.arg("adr").args(args).current_dir(dir);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ISSUE2PR_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("SW_FACTORY", &missing)
        .env("ISSUE2PR_PIPELINE", missing.join("pipeline.toml"))
        .env_remove("SW_PIPELINE_FROM_SETTINGS");
    cmd
}

/// Runs `issue2pr adr ...` in `dir` with the wiki `dir/wiki`.
fn adr(dir: &Path, args: &[&str], env: &[(&str, &Path)], stdin: &str) -> Output {
    let mut cmd = command(dir, args);
    cmd.env("ISSUE2PR_WIKI", dir.join("wiki")).envs(env.iter().copied());
    run(cmd, stdin)
}

fn run(mut cmd: Command, stdin: &str) -> Output {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    // A command that refuses may exit before it reads its input.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn the_gate_passes_a_report_without_drafts_on_unchanged() {
    let dir = folder("pass");
    let report = "ADRs: 0\n\n## Plan\nstep  \n\n";
    let out = adr(&dir, &["gate"], &[], report);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.stdout, report.as_bytes());
}

#[test]
fn the_gate_saves_drafts_and_stops() {
    let dir = folder("drafts");
    let run = dir.join("run");
    let second = DRAFT.replace("draft-1: One owner", "draft-2: Two clocks");
    let report = format!("ADRs: 2\n\n## Draft ADRs\n\n{DRAFT}\n{second}");
    let out = adr(&dir, &["gate"], &[("ISSUE2PR_RUN_DIR", &run)], &report);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(out.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(run.join("adr/draft-one-owner.md")).unwrap(), DRAFT);
    assert!(run.join("adr/draft-two-clocks.md").is_file());
    assert!(err.contains(DRAFT) && err.contains("adr approve '") && err.contains("ISSUE2PR_WIKI='"), "{err}");
}

#[test]
fn a_run_cannot_approve() {
    let dir = folder("refuse");
    std::fs::write(dir.join("draft.md"), DRAFT).unwrap();
    for args in [&["approve", "draft.md"][..], &["status", "ADR-001", "rejected"]] {
        let out = adr(&dir, args, &[("ISSUE2PR_RUN", Path::new("run-1"))], "y\n");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains("ISSUE2PR_RUN is set"), "{err}");
    }
    assert!(!dir.join("wiki").exists());
}

/// A git repository `my-repo` with a subfolder `sub`, and a factory with an ADR store for it.
fn repo_and_factory(name: &str) -> (PathBuf, PathBuf) {
    let dir = folder(name);
    let (repo, factory) = (dir.join("my-repo"), dir.join("factory"));
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    std::fs::create_dir_all(factory.join("wiki/my-repo/adr")).unwrap();
    let status = Command::new("git").arg("-C").arg(&repo).args(["init", "-q"]).status().unwrap();
    assert!(status.success());
    (repo, factory)
}

#[test]
fn the_factory_store_is_used_without_the_variable() {
    let (repo, factory) = repo_and_factory("factory");
    let sub = repo.join("sub");
    let in_factory = |dir: &Path, args: &[&str]| {
        let mut cmd = command(dir, args);
        cmd.env("SW_FACTORY", &factory);
        cmd
    };
    let wiki = factory.join("wiki/my-repo");
    for dir in [&repo, &sub] {
        let out = run(in_factory(dir, &["query"]), "");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "No ADRs.\n");
    }
    assert!(wiki.join("adr/queries.jsonl").is_file());

    let mut gate = in_factory(&sub, &["gate"]);
    gate.env("ISSUE2PR_RUN_DIR", repo.with_file_name("run"));
    let out = run(gate, &format!("ADRs: 1\n\n## Draft ADRs\n\n{DRAFT}"));
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    let prefix = format!("ISSUE2PR_WIKI='{}' ", wiki.display());
    assert!(err.contains(&prefix), "{err}");

    let out = run(in_factory(&repo, &["pending"]), "");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains(&prefix) && text.contains("1 draft(s) wait for approval."), "{text}");
}

#[test]
fn off_turns_the_factory_store_off() {
    let (repo, factory) = repo_and_factory("factory-off");
    let mut cmd = command(&repo, &["query"]);
    cmd.env("SW_FACTORY", &factory).env("ISSUE2PR_WIKI", "off");
    let out = run(cmd, "");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("the wiki is off"), "{err}");
}

#[test]
fn check_fails_on_an_unapproved_file() {
    let dir = folder("check");
    assert!(adr(&dir, &["check"], &[], "").status.success());
    std::fs::create_dir_all(dir.join("wiki/adr")).unwrap();
    std::fs::write(dir.join("wiki/adr/ADR-001-by-hand.md"), DRAFT).unwrap();
    let out = adr(&dir, &["check"], &[], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("ADR-001-by-hand.md"));
    let out = adr(&dir, &["query"], &[], "");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "No ADRs.\n");
}
