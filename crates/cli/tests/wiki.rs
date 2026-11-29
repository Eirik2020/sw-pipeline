//! `issue2pr wiki add` passes the report through unchanged and keeps its cited facts.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const REPORT: &[u8] = b"- `a.rs:1`: a exists\n  `fn a()`\nnot UTF-8: \xff\n";

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("issue2pr-wiki-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `wiki add` in `dir` with REPORT on stdin. There is no factory and no pipeline file.
fn add(dir: &Path, wiki: Option<&Path>) -> Output {
    let missing = dir.join("missing");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.args(["wiki", "add"])
        .current_dir(dir)
        .env("SW_FACTORY", &missing)
        .env("ISSUE2PR_PIPELINE", missing.join("pipeline.toml"))
        .env_remove("ISSUE2PR_WIKI")
        .env_remove("ISSUE2PR_BLOCK")
        .env_remove("ISSUE2PR_RUN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(wiki) = wiki {
        cmd.env("ISSUE2PR_WIKI", wiki);
    }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(REPORT).unwrap();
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
fn add_without_a_wiki_only_passes_the_report_on() {
    let dir = folder("off");
    let out = add(&dir, None);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(out.stdout, REPORT);
    assert!(err.contains("wiki is off (ISSUE2PR_WIKI), nothing added"), "{err}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn add_keeps_the_facts() {
    let (repo, wiki) = (folder("repo"), folder("store"));
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
    git(&repo, &["add", "a.rs"]);
    git(&repo, &["commit", "-q", "-m", "a"]);
    let out = add(&repo, Some(&wiki));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(out.stdout, REPORT);
    assert!(err.contains("wiki: 1 entries found, 1 added, 0 replaced, 0 rejected as stale"), "{err}");
    assert!(wiki.join("entries.tsv").is_file());
}
