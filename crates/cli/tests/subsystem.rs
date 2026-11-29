//! End-to-end runs of pipelines that use another pipeline as a subsystem block.

use std::path::{Path, PathBuf};
use std::process::Command;

const OUTER: &str = r#"
[[block]]
id = "start"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "split"
kind = "function"
source = "functions/split.rs"
ports = [
  { name = "text", dir = "in", type = "context" },
  { name = "first", dir = "out", type = "context" },
  { name = "rest", dir = "out", type = "context" },
  { name = "fail", dir = "out", type = "error" },
]

[[block]]
id = "joiner"
kind = "subsystem"
source = "inner/inner.toml"
ports = [
  { name = "first", dir = "in", type = "context" },
  { name = "rest", dir = "in", type = "context" },
  { name = "joined", dir = "out", type = "context" },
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
from = "start.run"
to = "split.text"
[[line]]
from = "split.first"
to = "joiner.first"
[[line]]
from = "split.rest"
to = "joiner.rest"
[[line]]
from = "joiner.joined"
to = "pass.in"
[[line]]
from = "split.fail"
to = "fail.in"
[[line]]
from = "joiner.fail"
to = "fail.in"
"#;

const INNER: &str = r#"
[[block]]
id = "first"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "rest"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "join"
kind = "function"
source = "functions/join.rs"
ports = [
  { name = "first", dir = "in", type = "context" },
  { name = "rest", dir = "in", type = "context" },
  { name = "out", dir = "out", type = "context" },
  { name = "fail", dir = "out", type = "error" },
]

[[block]]
id = "joined"
kind = "pass"
ports = [{ name = "in", dir = "in", type = "context" }]

[[block]]
id = "fail"
kind = "fail"
ports = [{ name = "in", dir = "in", type = "error" }]

[[line]]
from = "first.run"
to = "join.first"
[[line]]
from = "rest.run"
to = "join.rest"
[[line]]
from = "join.out"
to = "joined.in"
[[line]]
from = "join.fail"
to = "fail.in"
"#;

const SPLIT: &str = r#"
pub struct Out {
    pub first: String,
    pub rest: String,
}

pub fn run(text: &str) -> Result<Out, String> {
    let (first, rest) = text.split_once(' ').ok_or("nothing to split")?;
    Ok(Out { first: first.to_string(), rest: rest.to_string() })
}
"#;

const JOIN: &str = r##"
pub fn run(first: &str, rest: &str) -> Result<String, String> {
    if rest.contains("#13") {
        return Err(format!("unlucky issue {rest}"));
    }
    Ok(format!("{rest} then {}", first.to_uppercase()))
}
"##;

fn setup(name: &str, inner: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-sub-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for d in ["flow/functions", "flow/inner/functions", "repo"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    std::fs::write(dir.join("flow/outer.toml"), OUTER).unwrap();
    std::fs::write(dir.join("flow/functions/split.rs"), SPLIT).unwrap();
    std::fs::write(dir.join("flow/inner/inner.toml"), inner).unwrap();
    std::fs::write(dir.join("flow/inner/functions/join.rs"), JOIN).unwrap();
    dir
}

fn cli(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .arg("--pipeline")
        .arg(dir.join("flow/outer.toml"))
        .args(args)
        .env("ISSUE2PR_OUT", dir.join("out"))
        .env("SW_FACTORY", dir.join("no-factory"))
        .env_remove("ISSUE2PR_WIKI")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_pipeline_runs_as_a_block_with_its_starts_as_inputs_and_passes_as_outputs() {
    let dir = setup("flow", INNER);
    let repo = dir.join("repo");
    let (code, stdout, stderr) = cli(&dir, &["run", "--repo", repo.to_str().unwrap(), "issue #7"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout.trim(), "#7 then ISSUE");
    assert!(stderr.contains("[joiner] entering subsystem inner/inner.toml"), "{stderr}");
}

#[test]
fn a_failure_inside_goes_down_the_subsystems_fail_line() {
    let dir = setup("err", INNER);
    let repo = dir.join("repo");
    let (code, _, stderr) = cli(&dir, &["run", "--repo", repo.to_str().unwrap(), "issue #13"]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("FAIL at joiner -> fail: join -> fail: unlucky issue #13"),
        "{stderr}"
    );
}

#[test]
fn ports_must_match_the_inner_pipeline() {
    let renamed = INNER.replace("id = \"joined\"", "id = \"result\"").replace("joined.in", "result.in");
    let dir = setup("ports", &renamed);
    let (code, _, stderr) = cli(&dir, &["validate"]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("joiner (subsystem): ports do not match inner/inner.toml, which has inputs (first, rest) and outputs (result)"),
        "{stderr}"
    );
}

#[test]
fn problems_inside_are_reported_through_the_subsystem() {
    let broken = INNER.replace("from = \"join.fail\"\nto = \"fail.in\"", "");
    let broken = broken.replace("[[line]]\n\n", "");
    let dir = setup("inner", &broken);
    let (code, _, stderr) = cli(&dir, &["validate"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("joiner (subsystem) > join.fail: output is not wired"), "{stderr}");
}

#[test]
fn a_subsystem_cannot_contain_itself() {
    let looped = OUTER.replace("source = \"inner/inner.toml\"", "source = \"outer.toml\"");
    let dir = setup("loop", INNER);
    std::fs::write(dir.join("flow/outer.toml"), looped).unwrap();
    let (code, _, stderr) = cli(&dir, &["validate"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("contains itself"), "{stderr}");
}
