//! `issue2pr map run` against a stub `claude` (tests/stubs/map/claude) on a small git repository
//! with a hand-written units.tsv. No model calls, no network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Repo {
    dir: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Repo {
        let dir = std::env::temp_dir().join(format!("issue2pr-map-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join("docs")).unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b // sums, says the comment\n}\n\npub fn twice(a: i32) -> i32 {\n    add(a, a)\n}\n").unwrap();
        let long: String = (1..=60).map(|i| format!("let value_{i} = {i};\n")).collect();
        fs::write(repo.join("src/big.rs"), long).unwrap();
        fs::write(repo.join("README.md"), "The add function multiplies.\n").unwrap();
        fs::write(repo.join("docs/guide.md"), "lies\n").unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        let wiki = dir.join("wiki");
        fs::create_dir_all(&wiki).unwrap();
        fs::write(
            wiki.join("units.tsv"),
            "id\tpath\tfirst_line\tlast_line\tkind\ttokens\tdeps\n\
             src/lib.rs#twice\tsrc/lib.rs\t5\t7\tfn\t12\tsrc/lib.rs#add\n\
             src/lib.rs#add\tsrc/lib.rs\t1\t3\tfn\t12\t\n\
             README.md\tREADME.md\t1\t1\tfile\t8\t\n\
             src/big.rs\tsrc/big.rs\t1\t60\tfile\t300\t\n",
        )
        .unwrap();
        Repo { dir }
    }

    fn wiki(&self) -> PathBuf {
        self.dir.join("wiki")
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
        let stubs = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stubs/map");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_issue2pr"));
        cmd.args(["map", "run", "--repo"])
            .arg(self.dir.join("repo"))
            .args(args)
            .env("PATH", format!("{}:{}", stubs.display(), std::env::var("PATH").unwrap()))
            .env("ISSUE2PR_OUT", self.dir.join("out"))
            .env("SW_FACTORY", self.dir.join("no-factory"))
            .env("ISSUE2PR_WIKI", self.wiki())
            .env("ISSUE2PR_WINDOW", "100000")
            .env("ISSUE2PR_OVERHEAD", "5000")
            .env("HOME", self.dir.join("home"))
            .env("ISSUE2PR_MAP_STOP", "90000")
            .env("MAP_STUB_LOG", self.dir.join("jobs.log"))
            .env("MAP_STUB_ENV", self.dir.join("env.log"));
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
    }

    fn ledger(&self) -> Vec<(String, String)> {
        fs::read_to_string(self.wiki().join("map-jobs.tsv"))
            .unwrap()
            .lines()
            .skip(1)
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                (f[0].to_string(), f[1].to_string())
            })
            .collect()
    }

    fn state(&self, unit: &str) -> String {
        self.ledger().into_iter().find(|(u, _)| u == unit).map(|(_, s)| s).unwrap_or_default()
    }

    fn jobs(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("jobs.log")).unwrap_or_default().lines().map(|l| l.trim().to_string()).collect()
    }

    fn entries(&self) -> String {
        fs::read_to_string(self.wiki().join("entries.tsv")).unwrap_or_default()
    }
}

/// An ISSUE2PR_RATIO that leaves about `tokens` of input budget per job.
fn ratio_for(tokens: usize) -> String {
    let skill = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/mapper/SKILL.md")).unwrap();
    let job = skill.chars().count().div_ceil(4) + 40;
    format!("{}", (5000 + job + tokens) as f64 / 100_000.0)
}

#[test]
fn every_unit_is_mapped_leaves_first_with_prose_removed() {
    let r = Repo::new("ok");
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    // One job, leaves first: add before twice. The README is no unit for an agent.
    assert_eq!(r.jobs(), vec!["src/lib.rs#add src/lib.rs#twice src/big.rs"], "{err}");
    assert_eq!(r.state("src/lib.rs#add"), "done");
    assert_eq!(r.state("src/lib.rs#twice"), "done");
    assert_eq!(r.state("src/big.rs"), "done");
    assert_eq!(r.state("README.md"), "skipped");
    let entries = r.entries();
    assert!(entries.contains("pub fn add(a: i32, b: i32) -> i32 {"), "{entries}");
    assert!(entries.contains("\tmapper\t"), "{entries}");
    let env = fs::read_to_string(r.dir.join("env.log")).unwrap();
    assert!(env.contains("DISABLE_AUTO_COMPACT=1"), "{env}");
    assert!(env.contains("ISSUE2PR_WIKI=unset"), "{env}");
    // The workspace was a worktree without prose, and it is gone.
    assert!(env.contains("/workspace"), "{env}");
    let wt = Command::new("git").arg("-C").arg(r.dir.join("repo")).args(["worktree", "list"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&wt.stdout).lines().count(), 1);
    // A second run has nothing to do.
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.jobs().len(), 1, "{err}");
}

#[test]
fn a_later_job_gets_the_facts_of_its_dependencies() {
    let r = Repo::new("facts");
    let units = fs::read_to_string(r.wiki().join("units.tsv")).unwrap();
    let only_add: String = units.lines().filter(|l| !l.starts_with("src/lib.rs#twice")).map(|l| format!("{l}\n")).collect();
    fs::write(r.wiki().join("units.tsv"), only_add).unwrap();
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    fs::write(r.wiki().join("units.tsv"), units).unwrap();
    let (code, stdout, err) = r.run(&["--plan"], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(stdout.lines().nth(1).map(str::trim), Some("src/lib.rs#twice"), "{stdout}");
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.jobs().last().unwrap(), "src/lib.rs#twice", "{err}");
    let run = fs::read_dir(r.dir.join("out")).unwrap().flatten().map(|e| e.path()).filter(|p| p.join("job-0002.stdin.md").exists()).last().unwrap();
    let second = fs::read_to_string(run.join("job-0002.stdin.md")).unwrap();
    assert!(second.contains("# Known facts about their dependencies"), "{second}");
    assert!(second.contains("- `src/lib.rs:1`: holds this line\n    `pub fn add(a: i32, b: i32) -> i32 {`"), "{second}");
}

#[test]
fn a_full_agent_is_killed_and_its_unreported_units_run_again_alone() {
    let r = Repo::new("overflow");
    let start = Instant::now();
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "overflow")]);
    assert_eq!(code, 0, "{err}");
    // The stub hangs 30 s after filling up: it was killed, not waited for.
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    assert!(err.contains("stopping the agent: context 1000001 reached the stop limit 90000"), "{err}");
    assert_eq!(r.jobs(), vec!["src/lib.rs#add src/lib.rs#twice src/big.rs", "src/lib.rs#twice", "src/big.rs"], "{err}");
    for u in ["src/lib.rs#add", "src/lib.rs#twice", "src/big.rs"] {
        assert_eq!(r.state(u), "done", "{u}: {err}");
    }
}

#[test]
fn a_unit_that_alone_fills_an_agent_is_split() {
    let r = Repo::new("split");
    fs::write(
        r.wiki().join("units.tsv"),
        "id\tpath\tfirst_line\tlast_line\tkind\ttokens\tdeps\nsrc/big.rs\tsrc/big.rs\t1\t60\tfile\t300\t\n",
    )
    .unwrap();
    // The first agent fills up at once; from then on agents work.
    let (code, _, err) = r.run(&["--max-jobs", "1"], &[("MAP_STUB", "silent")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.state("src/big.rs"), "split", "{err}");
    assert_eq!(r.state("src/big.rs#L1-30"), "queued", "{err}");
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.state("src/big.rs#L1-30"), "done", "{err}");
    assert_eq!(r.state("src/big.rs#L31-60"), "done", "{err}");
    assert!(r.entries().contains("let value_31 = 31;"));
}

#[test]
fn an_oversized_unit_is_split_before_any_agent_starts() {
    let r = Repo::new("oversize");
    fs::write(
        r.wiki().join("units.tsv"),
        "id\tpath\tfirst_line\tlast_line\tkind\ttokens\tdeps\nsrc/big.rs\tsrc/big.rs\t1\t60\tfile\t300\t\n",
    )
    .unwrap();
    // A budget of a few hundred tokens: big.rs (about 400) cannot go in one job.
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok"), ("ISSUE2PR_RATIO", &ratio_for(300))]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.state("src/big.rs"), "split", "{err}");
    let parts: Vec<_> = r.ledger().into_iter().filter(|(u, _)| u.starts_with("src/big.rs#L")).collect();
    assert!(parts.len() >= 2 && parts.iter().all(|(_, s)| s == "done"), "{parts:?} {err}");
}

#[test]
fn a_run_resumes_from_the_ledger_and_empty_units_count() {
    let r = Repo::new("resume");
    let (code, _, err) = r.run(&["--max-jobs", "0"], &[("MAP_STUB", "none")]);
    assert_eq!(code, 0, "{err}");
    assert!(r.jobs().is_empty());
    assert_eq!(r.state("src/lib.rs#add"), "queued");
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "none")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.state("src/lib.rs#add"), "empty", "{err}");
}

#[test]
fn an_agent_that_cannot_start_stops_the_run_and_keeps_the_queue() {
    let r = Repo::new("broken");
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "broken")]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("the run stops"), "{err}");
    assert_eq!(r.jobs().len(), 1);
    assert_eq!(r.state("src/lib.rs#add"), "queued");
}

#[test]
fn since_queues_the_units_of_changed_files_again() {
    let r = Repo::new("since");
    let (code, _, err) = r.run(&[], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    let repo = r.dir.join("repo");
    let head = String::from_utf8(Command::new("git").arg("-C").arg(&repo).args(["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap();
    fs::write(repo.join("src/big.rs"), "let changed_value = 1;\n".repeat(60)).unwrap();
    let ok = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qam", "change"])
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let (code, _, err) = r.run(&["--since", head.trim()], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.jobs().last().unwrap(), "src/big.rs", "{err}");
}

fn stdin_of_first_job(r: &Repo) -> String {
    let run = fs::read_dir(r.dir.join("out")).unwrap().flatten().map(|e| e.path()).find(|p| p.join("job-0001.stdin.md").exists()).unwrap();
    fs::read_to_string(run.join("job-0001.stdin.md")).unwrap()
}

#[test]
fn comments_are_blanked_unless_kept() {
    let r = Repo::new("comments");
    let (code, _, err) = r.run(&["--max-jobs", "1"], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    let stdin = stdin_of_first_job(&r);
    assert!(stdin.contains("     2\t    a + b\n"), "{stdin}");
    assert!(!stdin.contains("says the comment"), "{stdin}");
    let r = Repo::new("keep-comments");
    let (code, _, err) = r.run(&["--max-jobs", "1", "--keep-comments"], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert!(stdin_of_first_job(&r).contains("says the comment"));
}

#[test]
fn the_job_budget_divides_the_work_and_each_job_logs_its_estimate() {
    let r = Repo::new("budget");
    let env = [("MAP_STUB", "ok"), ("ISSUE2PR_MAP_BUDGET", "300"), ("ISSUE2PR_MAP_FACTOR", "1.5")];
    let (code, _, err) = r.run(&[], &env);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("input budget 300 tokens per job (job budget 300"), "{err}");
    assert!(err.contains("estimate × 1.50 (set)"), "{err}");
    assert!(r.jobs().len() >= 2, "{:?} {err}", r.jobs());
    assert!(err.contains("context at start: estimated"), "{err}");
    let run = fs::read_dir(r.dir.join("out")).unwrap().flatten().map(|e| e.path()).next().unwrap();
    let events = fs::read_to_string(run.join("events.jsonl")).unwrap();
    assert!(events.contains("\"start_est\":") && events.contains("\"fixed_est\":"), "{events}");
}

#[test]
fn a_plan_writes_nothing() {
    let r = Repo::new("plan");
    let (code, stdout, err) = r.run(&["--plan"], &[("MAP_STUB", "ok")]);
    assert_eq!(code, 0, "{err}");
    assert!(stdout.starts_with("job 1:"), "{stdout}");
    assert!(!r.wiki().join("map-jobs.tsv").exists());
    assert!(fs::read_dir(r.dir.join("out")).map_or(true, |mut d| d.next().is_none()), "{err}");
    assert!(r.jobs().is_empty());
}
