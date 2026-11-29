//! Each run works in its own git worktree of the target repository, so that the agents never
//! touch the checkout the person is working in, and a rerun starts from a clean tree.

use crate::process;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const GIT_LIMIT: Duration = Duration::from_secs(120);

/// Where a run works.
pub enum Workspace {
    /// A fresh worktree at `path`, made from the repository at `repo`.
    Worktree { repo: PathBuf, path: PathBuf, base: String },
    /// The folder itself, because it is not a git repository or has no commits yet.
    InPlace { path: PathBuf, why: String },
}

impl Workspace {
    pub fn path(&self) -> &Path {
        match self {
            Workspace::Worktree { path, .. } | Workspace::InPlace { path, .. } => path,
        }
    }

    /// One line for the run log.
    pub fn describe(&self) -> String {
        match self {
            Workspace::Worktree { path, base, .. } => format!("working in a fresh worktree at {} (from {base})", path.display()),
            Workspace::InPlace { path, why } => format!("working in {} itself: {why}", path.display()),
        }
    }

    /// Removes the worktree. Its branches and commits stay in the repository.
    pub fn remove(&self) -> Result<(), String> {
        if let Workspace::Worktree { repo, path, .. } = self {
            git(repo, &["worktree", "remove", "--force"], Some(path))?;
        }
        Ok(())
    }
}

fn git(dir: &Path, args: &[&str], extra: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    if let Some(p) = extra {
        cmd.arg(p);
    }
    let what = format!("git {}", args.join(" "));
    let out = process::run(&mut cmd, None, GIT_LIMIT, false, &what)?;
    if !out.status.success() {
        return Err(format!("{what}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Makes a worktree for a run at `at`, detached at the newest commit of the remote's default
/// branch (after a fetch), or at `HEAD` when there is no remote. Falls back to working in `repo`
/// itself when it is not a git repository or has no commits.
pub fn prepare(repo: &Path, at: &Path) -> Result<Workspace, String> {
    let in_place = |why: &str| Ok(Workspace::InPlace { path: repo.to_path_buf(), why: why.to_string() });
    let Ok(top) = git(repo, &["rev-parse", "--show-toplevel"], None) else {
        return in_place("it is not a git repository");
    };
    if git(repo, &["rev-parse", "--verify", "--quiet", "HEAD"], None).is_err() {
        return in_place("the repository has no commits yet, so there is nothing to branch from");
    }
    let top = PathBuf::from(top);
    let has_origin = git(&top, &["remote"], None).is_ok_and(|r| r.lines().any(|l| l == "origin"));
    let base = if has_origin {
        git(&top, &["fetch", "--quiet", "origin"], None)?;
        // The remote's default branch, as the clone recorded it, else the remote's HEAD.
        git(&top, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"], None)
            .or_else(|_| git(&top, &["ls-remote", "--symref", "origin", "HEAD"], None).and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("ref: refs/heads/")?.split_whitespace().next().map(|b| format!("origin/{b}")))
                    .ok_or_else(|| "the remote has no default branch".to_string())
            }))
            .unwrap_or_else(|_| "HEAD".into())
    } else {
        "HEAD".into()
    };
    // Inside the repository, the worktree keeps the folder's position relative to the top.
    let rel = repo.strip_prefix(&top).unwrap_or(Path::new("")).to_path_buf();
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&top).args(["worktree", "add", "--detach", "--quiet"]).arg(at).arg(&base);
    let out = process::run(&mut cmd, None, GIT_LIMIT, false, "git worktree add")?;
    if !out.status.success() {
        return Err(format!("git worktree add: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(Workspace::Worktree { repo: top, path: at.join(rel), base })
}
