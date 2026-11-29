//! A pipeline is called like a function: start blocks are inputs, pass blocks are outputs.

use std::path::PathBuf;
use std::process::Command;

const PIPELINE: &str = r#"
[[block]]
id = "greeting"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "name"
kind = "start"
ports = [{ name = "run", dir = "out", type = "context" }]

[[block]]
id = "say"
kind = "step"
command = ["echo", "{greeting}, {name}!"]
ports = [
  { name = "after", dir = "in", type = "context" },
  { name = "out", dir = "out", type = "context" },
  { name = "fail", dir = "out", type = "error" },
]

[[block]]
id = "message"
kind = "pass"
ports = [{ name = "in", dir = "in", type = "context" }]

[[block]]
id = "who"
kind = "pass"
ports = [{ name = "in", dir = "in", type = "context" }]

[[block]]
id = "fail"
kind = "fail"
ports = [{ name = "in", dir = "in", type = "error" }]

[[line]]
from = "greeting.run"
to = "say.after"
[[line]]
from = "say.out"
to = "message.in"
[[line]]
from = "name.run"
to = "who.in"
[[line]]
from = "say.fail"
to = "fail.in"
"#;

fn setup(name: &str, pipeline: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-sig-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.toml"), pipeline).unwrap();
    dir
}

fn cli(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .arg("--pipeline")
        .arg(dir.join("hello.toml"))
        .args(args)
        .env("ISSUE2PR_OUT", dir.join("out"))
        .env("SW_FACTORY", dir.join("no-factory"))
        .env_remove("ISSUE2PR_WIKI")
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_signature_lists_inputs_and_outputs() {
    let dir = setup("sig", PIPELINE);
    let (code, out, _) = cli(&dir, &["signature"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), "hello(greeting, name) -> message, who");
}

#[test]
fn inputs_by_position_and_by_name_fill_placeholders_and_reach_the_outputs() {
    let dir = setup("call", PIPELINE);
    let (code, out, err) = cli(&dir, &["run", "Hello", "--name=Ada"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), "## message\nHello, Ada!\n\n## who\nAda");
    let (code, out, err) = cli(&dir, &["run", "--json", "--name", "Ada", "--greeting", "Hi"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), r#"{"message":"Hi, Ada!","who":"Ada"}"#);
}

#[test]
fn a_missing_or_unknown_input_is_refused_with_the_signature() {
    let dir = setup("missing", PIPELINE);
    let (code, _, err) = cli(&dir, &["run", "Hello"]);
    assert_eq!(code, 1);
    assert!(err.contains("missing input(s): name") && err.contains("hello(greeting, name) -> message, who"), "{err}");
    let (code, _, err) = cli(&dir, &["run", "Hello", "--name", "Ada", "--age", "3"]);
    assert_eq!(code, 1);
    assert!(err.contains("no input `age`"), "{err}");
}

#[test]
fn a_placeholder_that_is_not_an_input_fails_validation() {
    let dir = setup("placeholder", &PIPELINE.replace("{name}!", "{nmae}!"));
    let (code, _, err) = cli(&dir, &["validate"]);
    assert_eq!(code, 1);
    assert!(err.contains("say (step): {nmae} is not an input of this pipeline"), "{err}");
}
