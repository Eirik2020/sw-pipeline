//! End-to-end runs of the CLI against stub `claude` and `gh` scripts. No model calls, no network.

use std::path::{Path, PathBuf};
use std::process::Command;

fn stubs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stubs")
}

struct Res {
    code: i32,
    stdout: String,
    stderr: String,
    log: String,
}

fn run(name: &str, env: &[(&str, &str)]) -> Res {
    let dir = std::env::temp_dir().join(format!("issue2pr-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let log = dir.join("calls.log");
    let path = format!("{}:{}", stubs().display(), std::env::var("PATH").unwrap());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.args(["run", "--issue", "7", "--repo"])
        .arg(&repo)
        .env("PATH", path)
        .env("ISSUE2PR_OUT", dir.join("out"))
        .env("STUB_LOG", &log)
        .env("ISSUE2PR_WINDOW", "10000")
        .env("ISSUE2PR_OVERHEAD", "2000")
        .env("ISSUE2PR_JOB_BUDGET", "600");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    Res {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        log: std::fs::read_to_string(&log).unwrap_or_default(),
    }
}

#[test]
fn small_outputs_pass_without_warnings() {
    let r = run("small", &[("STUB_SIZE", "small")]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "https://github.com/x/y/pull/1");
    assert!(!r.stderr.contains("WARNING"), "{}", r.stderr);
    assert!(r.stderr.contains("issue2pr: PASS"));
}

#[test]
fn agents_get_only_the_tools_their_lines_reach() {
    let r = run("tools", &[("STUB_SIZE", "small")]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let tools_for = |role: &str| {
        r.log
            .lines()
            .find(|l| l.contains(role))
            .and_then(|l| l.split_once('|'))
            .map(|(_, t)| t.to_string())
            .unwrap_or_default()
    };
    assert_eq!(tools_for("Research this repository"), "Read Grep Glob");
    let implement = tools_for("Implement the plan");
    assert!(implement.contains("Bash(gh pr create:*)"), "{implement}");
    assert!(implement.contains("Edit"), "{implement}");
    assert!(r.log.contains("on branch issue-7, then open a pull request that closes #7"));
}

#[test]
fn compaction_warns_then_passes() {
    let r = run("compact", &[("STUB_COMPACT", "ok")]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("WARNING: context for plan is"), "{}", r.stderr);
    assert!(r.stderr.contains("compaction attempt 1/2"));
}

#[test]
fn feedback_rescues_a_failed_compaction() {
    let r = run("feedback", &[]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("compaction attempt 2/2"));
    assert!(r.stderr.contains("[research->plan] compaction failed"));
    assert!(r.stderr.contains("[research-feedback1] resuming"));
}

#[test]
fn handoff_error_reaches_the_fail_block() {
    let r = run("error", &[("STUB_MODE", "fail")]);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains(
            "FAIL at plan -> fail: ERROR: research handoff to plan failed at compaction"
        ),
        "{}",
        r.stderr
    );
}

#[test]
fn missing_pr_fails_at_verify() {
    let r = run("nopr", &[("STUB_SIZE", "small"), ("STUB_NO_PR", "1")]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("FAIL at verify-pr -> fail"), "{}", r.stderr);
}

#[test]
fn oversized_role_fails_before_any_agent_runs() {
    let r = run("role", &[("ISSUE2PR_ROLE_BUDGET", "10")]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("exceeds the role budget 10"), "{}", r.stderr);
    assert!(r.log.is_empty(), "an agent ran: {}", r.log);
}

#[test]
fn a_hung_agent_is_stopped_and_fails_the_run() {
    let started = std::time::Instant::now();
    let r = run("hang", &[("STUB_HANG", "1"), ("ISSUE2PR_AGENT_TIMEOUT", "1")]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("ERROR: [research] claude did not finish within 1s and was stopped"), "{}", r.stderr);
    assert!(started.elapsed().as_secs() < 20, "the run waited for the hung agent");
}
