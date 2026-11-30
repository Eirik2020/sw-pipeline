//! `issue2pr map units` writes units.tsv in the wiki folder, and `issue2pr map coverage` tells
//! which units the wiki's entries cite.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-map-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn issue2pr(dir: &Path, args: &[&str], wiki: &Path, stdin: &[u8]) -> Output {
    let missing = dir.join("missing");
    let mut child = Command::new(env!("CARGO_BIN_EXE_issue2pr"))
        .args(args)
        .current_dir(dir)
        .env("SW_FACTORY", &missing)
        .env("ISSUE2PR_PIPELINE", missing.join("pipeline.toml"))
        .env("ISSUE2PR_WIKI", wiki)
        .env_remove("ISSUE2PR_MAP_SPLIT")
        .env_remove("SW_PIPELINE_FROM_SETTINGS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn units_then_coverage() {
    let (repo, wiki) = (folder("repo"), folder("wiki"));
    git(&repo, &["init", "-q"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"t\"\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub mod a;\npub fn top() -> u32 {\n    a::one()\n}\n").unwrap();
    std::fs::write(repo.join("src/a.rs"), "pub fn one() -> u32 {\n    1\n}\n").unwrap();
    std::fs::write(repo.join("README.md"), "# not mapped\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "a"]);

    let out = issue2pr(&repo, &["map", "units"], &wiki, b"");
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("3 units") && stdout.contains("left out: 1 prose"), "{stdout}");
    let units = std::fs::read_to_string(wiki.join("units.tsv")).unwrap();
    assert_eq!(
        units,
        "id\tpath\tfirst_line\tlast_line\tkind\ttokens\tdeps\n\
         Cargo.toml\tCargo.toml\t1\t2\tmanifest\t5\t\n\
         src/a.rs\tsrc/a.rs\t1\t3\tmodule\t8\t\n\
         src/lib.rs\tsrc/lib.rs\t1\t4\tmodule\t12\tsrc/a.rs\n"
    );

    let out = issue2pr(&repo, &["map", "units", "--split", "5", "--stdout"], &wiki, b"");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("src/lib.rs#top\tsrc/lib.rs\t2\t4\tfn\t"), "{stdout}");
    assert!(stdout.contains("\tsrc/a.rs#one\n"), "{stdout}");

    let report = b"- `src/a.rs:1`: one returns 1\n  `pub fn one() -> u32 {`\n";
    assert!(issue2pr(&repo, &["wiki", "add"], &wiki, report).status.success());
    let out = issue2pr(&repo, &["map", "coverage"], &wiki, b"");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.starts_with("cited: 1/3 units (33.3%)"), "{stdout}");
    assert!(stdout.contains("entries: 1 valid (0 outside any unit), 0 stale, 0 unsupported"), "{stdout}");
    assert!(stdout.contains("  src/lib.rs\tmodule\t12\n") && !stdout.contains("  src/a.rs"), "{stdout}");

    let out = issue2pr(&repo, &["map", "coverage", "--json"], &wiki, b"");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((v["units"].as_u64(), v["cited"].as_u64()), (Some(3), Some(1)));
}

#[test]
fn coverage_without_units_says_what_to_run() {
    let (repo, wiki) = (folder("nounits"), folder("nounits-wiki"));
    git(&repo, &["init", "-q"]);
    let out = issue2pr(&repo, &["map", "coverage"], &wiki, b"");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("run `issue2pr map units` first"));
}
