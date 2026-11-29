//! The factory folder holds the default pipeline, the settings and the runs.

use std::path::PathBuf;
use std::process::Command;

const PIPELINE: &str = r#"
[[block]]
id = "name"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "greet"
kind = "step"
command = ["sh", "-c", "sleep 2; echo hello {name}"]
ports = [
  { name = "after", dir = "in", type = "context" },
  { name = "out", dir = "out", type = "context" },
  { name = "fail", dir = "out", type = "error" },
]

[[block]]
id = "greeting"
kind = "pass"
ports = [{ name = "in", dir = "in", type = "context" }]

[[block]]
id = "fail"
kind = "fail"
ports = [{ name = "in", dir = "in", type = "error" }]

[[line]]
from = "name.run"
to = "greet.after"
[[line]]
from = "greet.out"
to = "greeting.in"
[[line]]
from = "greet.fail"
to = "fail.in"
"#;

fn factory(name: &str, settings: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-factory-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("pipelines")).unwrap();
    std::fs::write(dir.join("pipelines/issue2pr.toml"), PIPELINE).unwrap();
    std::fs::write(dir.join("settings.toml"), settings).unwrap();
    dir
}

fn run(dir: &PathBuf, env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.args(["run", "--in-place", "Ada"])
        .current_dir(dir)
        .env("SW_FACTORY", dir)
        .env_remove("ISSUE2PR_OUT")
        .env_remove("ISSUE2PR_PIPELINE")
        .env_remove("ISSUE2PR_STEP_TIMEOUT")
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

/// `run.json` of the factory's only run.
fn run_json(dir: &std::path::Path) -> serde_json::Value {
    let run = std::fs::read_dir(dir.join("runs")).unwrap().map(|e| e.unwrap().path()).find(|p| p.is_dir()).unwrap();
    serde_json::from_str(&std::fs::read_to_string(run.join("run.json")).unwrap()).unwrap()
}

#[test]
fn the_factory_gives_the_default_pipeline_and_keeps_the_runs() {
    let dir = factory("runs", "");
    let (code, out, err) = run(&dir, &[]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), "hello Ada");
    assert_eq!(std::fs::read_to_string(dir.join("runs/runs.jsonl")).unwrap().lines().count(), 1);
    let wiki = PathBuf::from("wiki").join(dir.file_name().unwrap());
    assert!(dir.join(&wiki).is_dir());
    let recorded = run_json(&dir);
    assert!(PathBuf::from(recorded["wiki"].as_str().unwrap()).ends_with(dir.join(&wiki)), "{recorded}");
}

#[test]
fn the_wiki_can_be_turned_off() {
    let dir = factory("wiki-off", "");
    let (code, _, err) = run(&dir, &[("ISSUE2PR_WIKI", "off")]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("wiki: off"), "{err}");
    assert_eq!(run_json(&dir).get("wiki"), Some(&serde_json::Value::Null));
    assert!(!dir.join("wiki").exists());
}

#[test]
fn settings_apply_unless_the_environment_sets_them() {
    let dir = factory("settings", "ISSUE2PR_STEP_TIMEOUT = 1\n");
    let (code, _, err) = run(&dir, &[]);
    assert_eq!(code, 1);
    assert!(err.contains("settings.toml: ISSUE2PR_STEP_TIMEOUT"), "{err}");
    assert!(err.contains("did not finish within 1s"), "{err}");
    let (code, out, err) = run(&dir, &[("ISSUE2PR_STEP_TIMEOUT", "30")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), "hello Ada");
}

#[test]
fn an_unknown_setting_is_refused() {
    let dir = factory("unknown", "MODEL = \"opus\"\n");
    let (code, _, err) = run(&dir, &[]);
    assert_eq!(code, 1);
    assert!(err.contains("`MODEL` is not an ISSUE2PR_* or SW_PIPELINE_* setting"), "{err}");
}
