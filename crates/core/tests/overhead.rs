use pipeline::overhead::{Overhead, Source, READ_ONLY_DEFAULT, WRITE_DEFAULT};
use serde_json::json;

fn tools(t: &[&str]) -> Vec<String> {
    t.iter().map(|s| s.to_string()).collect()
}

fn call(tools: &[&str], first: u64, text: u64) -> serde_json::Value {
    json!({
        "event": "agent_call", "ok": true, "resumed": false, "tools_allowed": tools,
        "first_context": first, "est": { "overhead": 15000, "system": text, "prompt": 0, "input": 0 },
    })
}

#[test]
fn without_measurements_the_default_follows_the_tool_set() {
    let o = Overhead::default();
    assert_eq!(o.for_tools(&tools(&["Read", "Grep", "Glob"])), (READ_ONLY_DEFAULT, Source::Default));
    assert_eq!(o.for_tools(&tools(&["Read", "Edit", "Bash(git:*)"])), (WRITE_DEFAULT, Source::Default));
}

#[test]
fn measurements_give_the_median_plus_a_margin_per_tool_set() {
    let mut o = Overhead::default();
    for real in [6_000, 6_400, 9_000] {
        o.add(&call(&["Read", "Grep", "Glob"], real + 2_000, 2_000));
    }
    o.add(&call(&["Edit", "Bash(cargo:*)"], 12_000, 2_000));
    let mut resumed = call(&["Read", "Grep", "Glob"], 90_000, 0);
    resumed["resumed"] = true.into();
    o.add(&resumed);
    // The order and patterns of the tools do not matter, only the tool names.
    assert_eq!(o.for_tools(&tools(&["Glob", "Read", "Grep"])), (7_040, Source::Measured(3)));
    assert_eq!(o.for_tools(&tools(&["Bash(git:*)", "Edit"])), (11_000, Source::Measured(1)));
}

#[test]
fn a_fixed_overhead_wins() {
    let mut o = Overhead::fixed(8_000);
    o.add(&call(&["Read"], 20_000, 0));
    assert_eq!(o.for_tools(&tools(&["Read"])), (8_000, Source::Fixed));
}

#[test]
fn earlier_runs_are_read_from_their_event_files() {
    let root = std::env::temp_dir().join(format!("overhead-learn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("run-a")).unwrap();
    let lines = [call(&["Read"], 7_000, 1_000), json!({"event": "step"})];
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    std::fs::write(root.join("run-a/events.jsonl"), text.join("\n")).unwrap();
    assert_eq!(Overhead::learn(&root).for_tools(&tools(&["Read"])), (6_600, Source::Measured(1)));
}

#[test]
fn memory_counts_the_repository_claude_md_and_its_imports_once() {
    let dir = std::env::temp_dir().join(format!("issue2pr-memory-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    assert_eq!(pipeline::overhead::memory_tokens(&dir), 0);
    std::fs::write(dir.join("CLAUDE.md"), "@AGENTS.md @missing.md").unwrap(); // 22 chars: 6
    std::fs::write(dir.join("AGENTS.md"), format!("{} @docs/a.md @CLAUDE.md", "x".repeat(400))).unwrap(); // 423: 106
    std::fs::write(dir.join("docs/a.md"), "y".repeat(40)).unwrap(); // 10
    assert_eq!(pipeline::overhead::memory_tokens(&dir), 6 + 106 + 10);
}

#[test]
fn memory_is_not_counted_as_overhead() {
    let mut o = Overhead::default();
    let mut c = call(&["Read"], 10_000, 1_000);
    c["est"]["memory"] = 2_000.into();
    o.add(&c);
    assert_eq!(o.for_tools(&tools(&["Read"])).0, (7_000 * 110usize).div_ceil(100));
}
