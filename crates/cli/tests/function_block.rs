//! End-to-end runs of a pipeline with function blocks. The functions are compiled with rustc.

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
source = "functions/split.rs"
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
to = "pass.in"
[[line]]
from = "split.fail"
to = "fail.in"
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

struct Res {
    code: i32,
    stdout: String,
    stderr: String,
}

fn setup(name: &str, join: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-fn-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("flow/functions")).unwrap();
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    std::fs::write(dir.join("flow/p.toml"), PIPELINE).unwrap();
    std::fs::write(dir.join("flow/functions/split.rs"), SPLIT).unwrap();
    std::fs::write(dir.join("flow/functions/join.rs"), join).unwrap();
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

#[test]
fn inputs_and_named_outputs_flow_through_function_blocks() {
    let dir = setup("flow", JOIN);
    let repo = dir.join("repo");
    let r = cli(&dir, &["run", "--repo", repo.to_str().unwrap(), "issue #7"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "#7 then ISSUE");
}

#[test]
fn an_err_from_the_function_goes_to_the_fail_block() {
    let dir = setup("err", JOIN);
    let repo = dir.join("repo");
    let r = cli(&dir, &["run", "--repo", repo.to_str().unwrap(), "issue #13"]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("FAIL at join -> fail: unlucky issue #13"), "{}", r.stderr);
}

#[test]
fn code_that_does_not_compile_fails_the_block_with_the_compiler_message() {
    let broken = JOIN.replace("first.to_uppercase()", "first.no_such_method()");
    let dir = setup("broken", &broken);
    let repo = dir.join("repo");
    let r = cli(&dir, &["run", "--repo", repo.to_str().unwrap(), "issue #7"]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("FAIL at join -> fail:"), "{}", r.stderr);
    assert!(r.stderr.contains("does not compile") && r.stderr.contains("no_such_method"), "{}", r.stderr);
}

#[test]
fn ports_that_do_not_match_the_code_fail_validation() {
    let renamed = JOIN.replace("rest: &str", "tail: &str").replace("rest", "tail");
    let dir = setup("ports", &renamed);
    let r = cli(&dir, &["validate"]);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("join (function): ports do not match the code, which has inputs (first, tail)"),
        "{}",
        r.stderr
    );
}
