use pipeline::claude_files::{collect, session_ids};
use std::fs;

#[test]
fn a_runs_claude_code_files_are_moved_into_the_run_folder() {
    let root = std::env::temp_dir().join(format!("claude-files-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (run, config) = (root.join("run"), root.join("dot-claude"));
    fs::create_dir_all(run.join("sub")).unwrap();
    fs::write(run.join("research.jsonl"), "{\"type\":\"system\",\"session_id\":\"s1\"}\n{\"type\":\"result\",\"session_id\":\"s1\"}\n").unwrap();
    fs::write(run.join("sub/plan.jsonl"), "{\"session_id\":\"s2\"}\n").unwrap();
    fs::write(run.join("events.jsonl"), "{\"session_id\":\"not-a-call\"}\n").unwrap();
    assert_eq!(session_ids(&run).into_iter().collect::<Vec<_>>(), vec!["s1", "s2"]);

    let ours = config.join("projects/-tmp-run-worktree");
    let theirs = config.join("projects/-home-me-code");
    fs::create_dir_all(ours.join("s1/subagents")).unwrap();
    fs::create_dir_all(&theirs).unwrap();
    fs::write(ours.join("s1.jsonl"), "t1").unwrap();
    fs::write(ours.join("s2.jsonl"), "t2").unwrap();
    fs::write(theirs.join("someone-else.jsonl"), "keep").unwrap();
    fs::create_dir_all(config.join("file-history/s1")).unwrap();
    fs::create_dir_all(config.join("session-env/s2")).unwrap();

    let moved = collect(&run, &config).unwrap();
    assert_eq!(moved.len(), 5, "{moved:?}");
    let dest = run.join("claude");
    assert_eq!(fs::read_to_string(dest.join("projects/-tmp-run-worktree/s1.jsonl")).unwrap(), "t1");
    assert!(dest.join("projects/-tmp-run-worktree/s1/subagents").is_dir());
    assert!(dest.join("file-history/s1").is_dir() && dest.join("session-env/s2").is_dir());
    assert!(!ours.exists(), "the emptied project folder is removed");
    assert!(theirs.join("someone-else.jsonl").exists(), "other sessions are left alone");
    assert!(collect(&run, &config).unwrap().is_empty(), "a second pass finds nothing");
}
