//! `issue2pr wiki add` passes the report through unchanged and keeps its cited facts, and
//! `issue2pr wiki query` shows them.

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

/// `issue2pr wiki ...` in `dir`. `SW_FACTORY` points to a missing folder, which still counts as
/// a factory, and there is no pipeline file.
fn wiki_command(dir: &Path, args: &[&str], wiki: Option<&Path>) -> Command {
    let missing = dir.join("missing");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.arg("wiki")
        .args(args)
        .current_dir(dir)
        .env("SW_FACTORY", &missing)
        .env("ISSUE2PR_PIPELINE", missing.join("pipeline.toml"))
        .env_remove("ISSUE2PR_WIKI")
        .env_remove("ISSUE2PR_BLOCK")
        .env_remove("ISSUE2PR_RUN")
        .env_remove("SW_PIPELINE_FROM_SETTINGS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(wiki) = wiki {
        cmd.env("ISSUE2PR_WIKI", wiki);
    }
    cmd
}

/// Runs `wiki add` in `dir` with REPORT on stdin.
fn add(dir: &Path, wiki: Option<&Path>) -> Output {
    let mut child = wiki_command(dir, &["add"], wiki).spawn().unwrap();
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
    let out = add(&dir, Some(Path::new("off")));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(out.stdout, REPORT);
    assert!(err.contains("wiki is off (ISSUE2PR_WIKI is off or empty, or unset with no factory), nothing added"), "{err}");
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

#[test]
fn query_says_when_the_wiki_is_off() {
    let dir = folder("query-off");
    for wiki in ["off", ""] {
        let out = wiki_command(&dir, &["query", "a"], Some(Path::new(wiki))).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "The wiki is off.\n");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn query_of_a_new_wiki_says_it_is_empty() {
    let (dir, wiki) = (folder("query-empty-repo"), folder("query-empty-store"));
    let out = wiki_command(&dir, &["query"], Some(&wiki)).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "The wiki is empty.\n");
    assert_eq!(std::fs::read_to_string(wiki.join("queries.jsonl")).unwrap().lines().count(), 1);
}

#[test]
fn query_shows_what_was_added_and_logs_the_caller() {
    let (repo, wiki) = (folder("query-repo"), folder("query-store"));
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
    git(&repo, &["add", "a.rs"]);
    git(&repo, &["commit", "-q", "-m", "a"]);
    assert!(add(&repo, Some(&wiki)).status.success());
    let out = wiki_command(&repo, &["query", "exists", "--limit=5"], Some(&wiki))
        .env("ISSUE2PR_RUN", "run-7")
        .env("ISSUE2PR_BLOCK", "plan")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "## a.rs\nL1: a exists\n  `fn a()`\n");
    let log = std::fs::read_to_string(wiki.join("queries.jsonl")).unwrap();
    assert!(log.contains(r#""run":"run-7""#), "{log}");
    assert!(log.contains(r#""block":"plan""#), "{log}");
}

const SHOWN: &str = "## a.rs\nL1: a exists\n  `fn a()`\n";

/// `issue2pr wiki ...` in `dir`, with the factory `factory`.
fn in_factory(dir: &Path, factory: &Path, args: &[&str], wiki: Option<&Path>) -> Command {
    let mut cmd = wiki_command(dir, args, wiki);
    cmd.env("SW_FACTORY", factory);
    cmd
}

fn stdout_of(mut cmd: Command) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A git repository `my-repo` with a subfolder `sub`, and a factory whose wiki for it holds the
/// facts of REPORT, added without `ISSUE2PR_WIKI`.
fn populated_factory(name: &str) -> (PathBuf, PathBuf) {
    let dir = folder(name);
    let (repo, factory) = (dir.join("my-repo"), dir.join("factory"));
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
    git(&repo, &["add", "a.rs"]);
    git(&repo, &["commit", "-q", "-m", "a"]);
    let mut child = in_factory(&repo, &factory, &["add"], None).spawn().unwrap();
    child.stdin.take().unwrap().write_all(REPORT).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    (repo, factory)
}

#[test]
fn the_factory_wiki_is_used_without_the_variable() {
    let (repo, factory) = populated_factory("factory");
    assert!(factory.join("wiki/my-repo/entries.tsv").is_file());
    for dir in [repo.clone(), repo.join("sub")] {
        assert_eq!(stdout_of(in_factory(&dir, &factory, &["query", "exists"], None)), SHOWN);
    }
}

#[test]
fn the_variable_wins_over_the_factory() {
    let (repo, factory) = populated_factory("variable");
    let off = in_factory(&repo, &factory, &["query"], Some(Path::new("off")));
    assert_eq!(stdout_of(off), "The wiki is off.\n");
    let empty = repo.with_file_name("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let other = in_factory(&repo, &factory, &["query"], Some(&empty));
    assert_eq!(stdout_of(other), "The wiki is empty.\n");
}

#[test]
fn a_repository_setting_applies() {
    let (repo, factory) = populated_factory("setting");
    std::fs::write(factory.join("settings.toml"), "[repos.my-repo]\nISSUE2PR_WIKI = \"off\"\n").unwrap();
    // `--pipeline` comes before `wiki` here, which the helper cannot do.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
    cmd.args(["--pipeline", "x", "wiki", "query"])
        .current_dir(repo.join("sub"))
        .env("SW_FACTORY", &factory)
        .env_remove("ISSUE2PR_WIKI")
        .env_remove("ISSUE2PR_BLOCK")
        .env_remove("ISSUE2PR_RUN")
        .env_remove("SW_PIPELINE_FROM_SETTINGS");
    assert_eq!(stdout_of(cmd), "The wiki is off.\n");
}

#[test]
fn outside_git_the_current_folder_names_the_wiki() {
    let dir = folder("plain");
    let (plain, factory) = (dir.join("plain"), dir.join("factory"));
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(factory.join("wiki/plain")).unwrap();
    let mut cmd = in_factory(&plain, &factory, &["query"], None);
    // `TMPDIR` may itself be inside a git repository.
    cmd.env("GIT_CEILING_DIRECTORIES", &dir);
    assert_eq!(stdout_of(cmd), "The wiki is empty.\n");
    assert!(factory.join("wiki/plain/queries.jsonl").is_file());
}

#[test]
fn query_refuses_bad_arguments() {
    let dir = folder("query-usage");
    let bad: [&[&str]; 5] = [&["--all"], &["--limit", "many"], &["--path"], &["--path="], &[" "]];
    for args in bad {
        let out = wiki_command(&dir, &[&["query"], args].concat(), None).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}");
        assert!(err.contains("usage:"), "{args:?}: {err}");
    }
    let out = wiki_command(&dir, &["query", "--", "--all"], None).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// A stand-in for `claude` in `dir` that supports a claim with "exists" in it.
fn judge_stub(dir: &Path) -> String {
    let path = dir.join("claude");
    std::fs::write(
        &path,
        "#!/bin/bash\ncase \"$2\" in *exists*) r='shown\\nSUPPORTED' ;; *) r='not shown\\nUNSUPPORTED' ;; esac\nprintf '{\"type\":\"result\",\"is_error\":false,\"result\":\"%s\"}\\n' \"$r\"\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default())
}

#[test]
fn check_keeps_the_verdicts_and_query_hides_the_unsupported() {
    let (repo, wiki, bin) = (folder("check-repo"), folder("check-store"), folder("check-bin"));
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    git(&repo, &["add", "a.rs"]);
    git(&repo, &["commit", "-q", "-m", "a"]);
    let mut child = wiki_command(&repo, &["add"], Some(&wiki)).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"- `a.rs:1`: a exists\n  `fn a()`\n- `a.rs:2`: b returns a number\n  `fn b()`\n").unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    let path = judge_stub(&bin);
    let mut check = wiki_command(&repo, &["check", "--jobs", "2"], Some(&wiki));
    check.env("PATH", &path);
    let out = stdout_of(check);
    assert!(out.contains("unsupported a.rs:2-2: b returns a number (not shown)"), "{out}");
    assert!(out.ends_with("checked 2 claims with haiku: 1 supported, 1 unsupported, 0 failed; 0 unchecked left, 0 stale entries skipped\n"), "{out}");
    let tsv = std::fs::read_to_string(wiki.join("entries.tsv")).unwrap();
    assert!(tsv.lines().next().unwrap().ends_with("\tverdict\toffset"), "{tsv}");
    let query = stdout_of(wiki_command(&repo, &["query", "a.rs"], Some(&wiki)));
    assert_eq!(query, "## a.rs\nL1: a exists\n  `fn a()`\n1 entry hidden whose code does not support its claim.\n");
    // Nothing is left to check.
    let mut again = wiki_command(&repo, &["check"], Some(&wiki));
    again.env("PATH", &path);
    assert!(stdout_of(again).starts_with("checked 0 claims"));
}

#[test]
fn check_refuses_bad_arguments() {
    let dir = folder("check-usage");
    let bad: [&[&str]; 5] = [&["--jobs", "0"], &["--limit", "x"], &["--model"], &["--model="], &["extra"]];
    for args in bad {
        let out = wiki_command(&dir, &[&["check"], args].concat(), None).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}");
        assert!(err.contains("usage:"), "{args:?}: {err}");
    }
}
