//! The factory: one folder, kept apart from the sw-pipeline tool, that holds what the tool works
//! with and produces.
//!
//! ```text
//! sw-factory/
//!   settings.toml   default values for the ISSUE2PR_* and SW_PIPELINE_* variables
//!   pipelines/      pipeline files; pipelines/issue2pr.toml is the default pipeline
//!   library/        saved blocks
//!   runs/           one folder per run (with the run's git worktree), and runs.jsonl
//!   cache/          compiled function blocks
//!   editor/         the desktop editor's web view data
//!   repos/          suggested place for clones of target repositories
//! ```
//!
//! It is `SW_FACTORY`, or else a folder named `sw-factory` next to the sw-pipeline checkout.
//! Without one, the tool falls back to its own `pipelines/` and `library/` and `~/.issue2pr`.

use std::path::{Path, PathBuf};

pub const SETTINGS: &str = "settings.toml";

#[derive(Debug, Clone)]
pub struct Factory {
    pub root: PathBuf,
}

impl Factory {
    /// Finds the factory. `tool` is the sw-pipeline checkout.
    pub fn locate(tool: &Path) -> Option<Factory> {
        if let Some(dir) = std::env::var_os("SW_FACTORY").filter(|d| !d.is_empty()) {
            return Some(Factory { root: PathBuf::from(dir) });
        }
        let sibling = tool.canonicalize().ok()?.parent()?.join("sw-factory");
        sibling.is_dir().then_some(Factory { root: sibling })
    }

    pub fn runs(&self) -> PathBuf {
        self.root.join("runs")
    }

    pub fn pipelines(&self) -> PathBuf {
        self.root.join("pipelines")
    }

    pub fn library(&self) -> PathBuf {
        self.root.join("library")
    }

    pub fn settings(&self) -> PathBuf {
        self.root.join(SETTINGS)
    }

    /// Sets each variable in `settings.toml` that the environment does not already set, so the
    /// environment always wins. Returns the names it set.
    pub fn apply_settings(&self) -> Result<Vec<String>, String> {
        let path = self.settings();
        let Ok(text) = std::fs::read_to_string(&path) else { return Ok(vec![]) };
        let table: toml::Table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
        let mut set = Vec::new();
        for (key, value) in table {
            if !(key.starts_with("ISSUE2PR_") || key.starts_with("SW_PIPELINE_")) {
                return Err(format!("{}: `{key}` is not an ISSUE2PR_* or SW_PIPELINE_* setting", path.display()));
            }
            let value = match value {
                toml::Value::String(s) => s,
                toml::Value::Integer(n) => n.to_string(),
                toml::Value::Float(f) => f.to_string(),
                toml::Value::Boolean(b) => b.to_string(),
                other => return Err(format!("{}: `{key}` must be a string or a number, found {other}", path.display())),
            };
            if std::env::var_os(&key).is_none() {
                // Called once at startup, before any thread is started.
                std::env::set_var(&key, value);
                set.push(key);
            }
        }
        Ok(set)
    }
}
