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
        .env("SW_FACTORY", dir.join("no-factory"))
        // The stub repository is not a git repository, which `wiki add` needs.
        .env("ISSUE2PR_WIKI", "off")
        .env("STUB_LOG", &log)
        .env("ISSUE2PR_WINDOW", "10000")
        .env("ISSUE2PR_OVERHEAD", "2000")
        .env("ISSUE2PR_JOB_BUDGET", "1200");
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
    assert_eq!(tools_for("Research this repository"), "Read Grep Glob Bash(issue2pr wiki query:*)");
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

fn out_dir(name: &str) -> PathBuf {
    let out = std::env::temp_dir().join(format!("issue2pr-test-{name}-{}", std::process::id())).join("out");
    std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir() && !p.ends_with("functions"))
        .expect("a run folder")
}

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

#[test]
fn a_run_records_its_events_contexts_and_summary() {
    let r = run("telemetry", &[("STUB_SIZE", "small")]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let dir = out_dir("telemetry");
    for f in ["run.log", "events.jsonl", "run.json", "research.jsonl", "research.json", "research.context.md",
              "research.input.raw.md", "research.stdin.md", "research.out.md", "plan.context.md", "fetch-issue.issue.md"] {
        assert!(dir.join(f).exists(), "{f} is missing");
    }
    let log = std::fs::read_to_string(dir.join("run.log")).unwrap();
    assert!(log.contains("issue2pr: PASS") && log.contains("[research] done, 2 turns"), "{log}");
    assert!(log.contains("context 1"), "the log shows real context: {log}");
    let ctx = std::fs::read_to_string(dir.join("plan.context.md")).unwrap();
    assert!(ctx.contains("## Prompt") && ctx.contains("# research\nsmall output"), "{ctx}");

    let run = json(&dir.join("run.json"));
    assert_eq!(run["result"], "pass");
    assert_eq!(run["pr_url"], "https://github.com/x/y/pull/1");
    assert_eq!(run["summary"]["agent_calls"], 3);
    assert_eq!(run["summary"]["turns"], 6);
    assert_eq!(run["summary"]["permission_denials"], 3);
    assert_eq!(run["summary"]["agents"]["implement"]["turns"], 2);
    assert_eq!(run["est_vs_real"].as_array().unwrap().len(), 3);
    assert_eq!(run["summary"]["last_report"], serde_json::json!({ "status": "done", "deviations": 1, "block": "implement" }));
    assert!(log.contains("[implement] reports status done, 1 deviations from the plan"), "{log}");
    let blocks: Vec<&str> = run["blocks"].as_array().unwrap().iter().map(|b| b["block"].as_str().unwrap()).collect();
    assert_eq!(blocks, ["fetch-issue", "research", "wiki-research", "plan", "implement", "wiki-implement", "verify-pr"]);
    assert_eq!(run["blocks"][1]["outputs"]["research"]["to"], serde_json::json!(["wiki-research.report"]));
    assert_eq!(run["blocks"][2]["outputs"]["research"]["to"], serde_json::json!(["plan.research"]));
    // The wiki is off in these runs.
    assert!(run["summary"]["wiki"].is_null(), "{}", run["summary"]);

    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    // The first event lists the blocks that will run, in order.
    let first: serde_json::Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    assert_eq!(first["event"], "graph_start");
    let order: Vec<&str> = first["blocks"].as_array().unwrap().iter().map(|b| b["block"].as_str().unwrap()).collect();
    assert!(order.iter().position(|b| *b == "research") < order.iter().position(|b| *b == "plan"), "{order:?}");
    assert!(!order.contains(&"issue"), "start blocks do not run: {order:?}");
    let calls: Vec<serde_json::Value> = events
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e["event"] == "agent_call")
        .collect();
    assert_eq!(calls[0]["block"], "research");
    assert_eq!(calls[0]["tools"]["Read"], 1);
    assert_eq!(calls[0]["requests"], 2);
    assert!(calls[0]["first_context"].as_u64().unwrap() > 1000);
    assert!(calls[0]["denied"][0].as_str().unwrap().contains("rm -rf"));
    assert!(events.contains(r#""event":"step""#) && events.contains(r#""exit_code":0"#));

    let index = std::fs::read_to_string(dir.parent().unwrap().join("runs.jsonl")).unwrap();
    assert_eq!(index.lines().count(), 1);

    let report = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .arg("report")
        .env("ISSUE2PR_OUT", dir.parent().unwrap())
        .env("SW_FACTORY", dir.join("no-factory"))
        .env_remove("ISSUE2PR_WIKI")
        .output()
        .unwrap();
    let table = String::from_utf8_lossy(&report.stdout);
    assert!(table.contains("research 2, plan 2, implement 2") || table.contains("implement 2, plan 2, research 2"), "{table}");
    assert!(table.contains("#1") && table.contains("1 runs, 1 passed (100%)"), "{table}");
    assert!(table.contains("wiki q"), "{table}");
}

#[test]
fn compaction_keeps_the_context_before_and_after() {
    let r = run("compact-files", &[("STUB_COMPACT", "ok")]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let dir = out_dir("compact-files");
    let raw = std::fs::read_to_string(dir.join("plan.input.raw.md")).unwrap();
    assert!(raw.len() > 20000, "the raw input is the uncompacted one");
    assert_eq!(std::fs::read_to_string(dir.join("plan-compact1.out.md")).unwrap(), "compressed");
    let run = json(&dir.join("run.json"));
    assert!(run["summary"]["compactions"].as_u64().unwrap() >= 1);
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let c: serde_json::Value = events
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|e| e["event"] == "compaction")
        .unwrap();
    assert!(c["before_tokens"].as_u64().unwrap() > c["after_tokens"].as_u64().unwrap());
    assert_eq!(c["after"], "plan-compact1.out.md");
}

#[test]
fn feedback_keeps_every_version_of_the_package() {
    let r = run("feedback-files", &[]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let dir = out_dir("feedback-files");
    assert!(std::fs::read_to_string(dir.join("research.research.v0.md")).unwrap().len() >= 20000);
    assert_eq!(std::fs::read_to_string(dir.join("research.research.v1.md")).unwrap(), "short rewritten handoff");
    assert_eq!(std::fs::read_to_string(dir.join("research.research.md")).unwrap(), "short rewritten handoff");
    assert!(dir.join("plan.input.round1.raw.md").exists());
    assert_eq!(std::fs::read_to_string(dir.join("wiki-research.research.md")).unwrap(), "short rewritten handoff");
    let run = json(&dir.join("run.json"));
    assert!(run["summary"]["feedback_rounds"].as_u64().unwrap() >= 1);
}

#[test]
fn a_failed_run_is_recorded_too() {
    let r = run("fail-record", &[("STUB_SIZE", "small"), ("STUB_NO_PR", "1")]);
    assert_eq!(r.code, 1);
    let dir = out_dir("fail-record");
    let run = json(&dir.join("run.json"));
    assert_eq!(run["result"], "fail");
    assert!(run["error"].as_str().unwrap().starts_with("verify-pr -> fail"));
    assert!(dir.join("verify-pr.stderr.txt").exists());
}

#[test]
fn an_otel_endpoint_tags_every_agent_call() {
    let dir = std::env::temp_dir().join(format!("issue2pr-test-otel-{}", std::process::id()));
    let env_log = dir.join("env.log");
    let _ = std::fs::create_dir_all(&dir);
    let r = run(
        "otel",
        &[("STUB_SIZE", "small"), ("ISSUE2PR_OTEL_ENDPOINT", "http://127.0.0.1:4317"), ("STUB_ENV_LOG", env_log.to_str().unwrap())],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let seen = std::fs::read_to_string(&env_log).unwrap();
    let first = seen.lines().next().unwrap();
    assert!(first.contains("issue2pr.block=research,issue2pr.call=research"), "{first}");
    assert!(first.ends_with("|http://127.0.0.1:4317"), "{first}");
}

#[test]
fn agents_cannot_use_tools_outside_their_services() {
    let dir = std::env::temp_dir().join(format!("issue2pr-test-only-{}", std::process::id()));
    let args_log = dir.join("args.log");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::remove_file(&args_log);
    let r = run("only", &[("STUB_SIZE", "small"), ("STUB_ARGS_LOG", args_log.to_str().unwrap())]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let seen = std::fs::read_to_string(&args_log).unwrap();
    let research = seen.lines().find(|l| l.contains("Research this repository")).unwrap();
    assert!(research.contains("--tools Read,Grep,Glob,Bash --strict-mcp-config"), "{research}");
    let implement = seen.lines().find(|l| l.contains("Implement the plan")).unwrap();
    assert!(implement.contains("--tools Read,Grep,Glob,Edit,Write,Bash --strict-mcp-config"), "{implement}");
}

#[test]
fn task2code_takes_plain_text_and_needs_no_github() {
    let dir = std::env::temp_dir().join(format!("issue2pr-test-task2code-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let folder = dir.join("calculator");
    std::fs::create_dir_all(&folder).unwrap();
    let log = dir.join("calls.log");
    // Only the stub claude on the PATH: a gh call would fail the run.
    let path = format!("{}:{}", stubs().display(), std::env::var("PATH").unwrap());
    let pipeline = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pipelines/task2code.toml");
    let out = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .args(["--pipeline"])
        .arg(&pipeline)
        .args(["run", "--repo"])
        .arg(&folder)
        .arg("Make me a calculator")
        .env("PATH", path)
        .env("ISSUE2PR_OUT", dir.join("out"))
        .env("SW_FACTORY", dir.join("no-factory"))
        .env("ISSUE2PR_WIKI", "off")
        .env("STUB_LOG", &log)
        .env("STUB_SIZE", "small")
        .env("ISSUE2PR_WINDOW", "10000")
        .env("ISSUE2PR_OVERHEAD", "2000")
        .env("ISSUE2PR_JOB_BUDGET", "1200")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("issue2pr: PASS"), "{stderr}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 3, "research, plan, implement: {calls}");
    assert!(!calls.contains("gh "), "no GitHub tools: {calls}");
}
