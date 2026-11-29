//! Claude Code writes files of its own outside the run folder: a transcript per session under
//! `~/.claude/projects/<cwd>/`, and per session `file-history/` and `session-env/` entries.
//! After a run they are moved into the run folder's `claude/`, so that everything a run leaves
//! is in one place. Scratch files are kept in the run folder from the start, because each agent
//! gets `TMPDIR=<run>/tmp`.
//!
//! The transcripts must stay where they are during the run, because a feedback round resumes
//! the producer's session from them.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Claude Code's own folder: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude"))
}

/// Every session id in the run's call transcripts (`*.jsonl`, also in subsystem folders).
pub fn session_ids(run: &Path) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let mut dirs = vec![run.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() {
                if !matches!(name.to_str(), Some("worktree" | "claude" | "tmp")) {
                    dirs.push(path);
                }
                continue;
            }
            if path.extension().is_some_and(|e| e == "jsonl") && name != "events.jsonl" {
                for line in fs::read_to_string(&path).unwrap_or_default().lines() {
                    if let Some(id) = serde_json::from_str::<serde_json::Value>(line)
                        .ok()
                        .and_then(|v| v["session_id"].as_str().map(String::from))
                    {
                        ids.insert(id);
                    }
                }
            }
        }
    }
    ids
}

fn move_path(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // Another file system: copy, then remove.
    let out = std::process::Command::new("cp").arg("-a").arg(from).arg(to).status();
    if !out.is_ok_and(|s| s.success()) {
        return Err(format!("cannot move {} to {}", from.display(), to.display()));
    }
    if from.is_dir() { fs::remove_dir_all(from) } else { fs::remove_file(from) }
        .map_err(|e| format!("{}: {e}", from.display()))
}

/// Moves Claude Code's files for the run's sessions from `config` into `<run>/claude/`, and
/// removes project folders that are left empty. Returns what was moved.
pub fn collect(run: &Path, config: &Path) -> Result<Vec<PathBuf>, String> {
    let ids = session_ids(run);
    let dest = run.join("claude");
    let mut moved = Vec::new();
    if ids.is_empty() {
        return Ok(moved);
    }
    for project in fs::read_dir(config.join("projects")).into_iter().flatten().flatten() {
        let dir = project.path();
        for id in &ids {
            for name in [format!("{id}.jsonl"), id.clone()] {
                let from = dir.join(&name);
                if from.exists() {
                    let to = dest.join("projects").join(project.file_name()).join(&name);
                    move_path(&from, &to)?;
                    moved.push(to);
                }
            }
        }
        if fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_none()) {
            let _ = fs::remove_dir(&dir);
        }
    }
    for kind in ["file-history", "session-env", "todos"] {
        for id in &ids {
            let from = config.join(kind).join(id);
            if from.exists() {
                let to = dest.join(kind).join(id);
                move_path(&from, &to)?;
                moved.push(to);
            }
        }
    }
    Ok(moved)
}
