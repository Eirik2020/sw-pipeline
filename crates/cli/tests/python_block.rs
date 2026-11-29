//! End-to-end runs of function blocks written in Python, next to one written in Rust.

use std::path::{Path, PathBuf};
use std::process::Command;

const PIPELINE: &str = r#"
[[block]]
id = "start"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "split"
kind = "function"
source = "functions/split.py"
ports = [
  { name = "text", dir = "in", type = "context" },
  { name = "first", dir = "out", type = "context" },
  { name = "rest", dir = "out", type = "context" },
  { name = "fail", dir = "out", type = "error" },
]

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
id = "shout"
kind = "function"
source = "functions/shout.py"
ports = [
  { name = "text", dir = "in", type = "context" },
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
from = "start.run"
to = "split.text"
[[line]]
from = "split.first"
to = "join.first"
[[line]]
from = "split.rest"
to = "join.rest"
[[line]]
from = "join.out"
to = "shout.text"
[[line]]
from = "shout.out"
to = "pass.in"
[[line]]
from = "split.fail"
to = "fail.in"
[[line]]
from = "join.fail"
to = "fail.in"
[[line]]
from = "shout.fail"
to = "fail.in"
"#;

const SPLIT: &str = r#"
import os
from dataclasses import dataclass


@dataclass
class Out:
    first: str
    rest: str  # the words after the first


def run(text: str) -> Out:
    """Splits `text` at the first space. def run(not: int) in a docstring is ignored."""
    first, _, rest = text.partition(" ")
    if not rest:
        raise Exception("nothing to split")
    return Out(first=first, rest=rest + " in " + os.environ["PIPELINE_INPUT_START"])
"#;

const JOIN: &str = r#"
pub fn run(first: &str, rest: &str) -> Result<String, String> {
    Ok(format!("{rest} then {first}"))
}
"#;

const SHOUT: &str = r##"
def run(text: str) -> str:
    if "#13" in text:
        raise ValueError("unlucky " + text)
    return text.upper()
"##;

struct Res {
    code: i32,
    stdout: String,
    stderr: String,
}

fn setup(name: &str, shout: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-py-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("flow/functions")).unwrap();
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    std::fs::write(dir.join("flow/p.toml"), PIPELINE).unwrap();
    std::fs::write(dir.join("flow/functions/split.py"), SPLIT).unwrap();
    std::fs::write(dir.join("flow/functions/join.rs"), JOIN).unwrap();
    std::fs::write(dir.join("flow/functions/shout.py"), shout).unwrap();
    dir
}

fn cli(dir: &Path, args: &[&str]) -> Res {
    let out = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .arg("--pipeline")
        .arg(dir.join("flow/p.toml"))
        .args(args)
        .env("ISSUE2PR_OUT", dir.join("out"))
        .env("SW_FACTORY", dir.join("no-factory"))
        .env_remove("ISSUE2PR_WIKI")
        .output()
        .unwrap();
    Res {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn run(dir: &Path, issue: &str) -> Res {
    let repo = dir.join("repo");
    cli(dir, &["run", "--repo", repo.to_str().unwrap(), &format!("issue #{issue}")])
}

#[test]
fn python_and_rust_blocks_pass_values_to_each_other() {
    let dir = setup("flow", SHOUT);
    let r = run(&dir, "7");
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "#7 IN ISSUE #7 THEN ISSUE");
    assert!(!dir.join("flow/functions/__pycache__").exists(), "running leaves no bytecode next to the code");
}

#[test]
fn an_exception_goes_to_the_fail_block() {
    let dir = setup("err", SHOUT);
    let r = run(&dir, "13");
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("FAIL at shout -> fail: ValueError: unlucky #13"), "{}", r.stderr);
    assert!(r.stderr.contains("(line 4)"), "{}", r.stderr);
}

#[test]
fn a_plain_exception_gives_just_its_message() {
    let dir = setup("plain", SHOUT);
    std::fs::write(dir.join("flow/functions/split.py"), SPLIT.replace("partition(\" \")", "partition(\"@\")")).unwrap();
    let r = run(&dir, "7");
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("FAIL at split -> fail: nothing to split"), "{}", r.stderr);
}

#[test]
fn ports_that_do_not_match_the_python_code_fail_validation() {
    let dir = setup("ports", &SHOUT.replace("text", "words"));
    let r = cli(&dir, &["validate"]);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("shout (function): ports do not match the code, which has inputs (words) and outputs (out)"),
        "{}",
        r.stderr
    );
}
