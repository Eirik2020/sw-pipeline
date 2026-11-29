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
/// The variables that were set from `settings.toml`, not by the environment, comma-separated.
pub const FROM_SETTINGS: &str = "SW_PIPELINE_FROM_SETTINGS";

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
    /// environment always wins. A `[repos.NAME]` table holds settings for runs on the repository
    /// in folder NAME only, and they win over the file's top-level ones. Returns the names it set.
    pub fn apply_settings(&self, repo: Option<&str>) -> Result<Vec<String>, String> {
        let path = self.settings();
        let Ok(text) = std::fs::read_to_string(&path) else { return Ok(vec![]) };
        let mut table: toml::Table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
        let repos = match table.remove("repos") {
            None => toml::Table::new(),
            Some(toml::Value::Table(t)) => t,
            Some(_) => return Err(format!("{}: `repos` must be a table of [repos.NAME] tables", path.display())),
        };
        let mut layers = Vec::new();
        for (name, value) in repos {
            let toml::Value::Table(t) = value else {
                return Err(format!("{}: `repos.{name}` must be a table", path.display()));
            };
            // Checked for every repository, so a typo shows on any run.
            check(&path, &format!("repos.{name}."), &t)?;
            if repo == Some(name.as_str()) {
                layers.push(t);
            }
        }
        check(&path, "", &table)?;
        layers.push(table);
        // A variable that a parent process (the server) took from this file is not the
        // environment's own, so a repository's table still wins over it.
        let inherited: Vec<String> = std::env::var(FROM_SETTINGS)
            .unwrap_or_default()
            .split(',')
            .filter(|k| !k.is_empty())
            .map(String::from)
            .collect();
        let mut set: Vec<String> = Vec::new();
        for layer in layers {
            for (key, value) in layer {
                let own = std::env::var_os(&key).is_some() && !inherited.contains(&key);
                if !own && !set.contains(&key) {
                    // Called once at startup, before any thread is started.
                    std::env::set_var(&key, value_text(&value).expect("checked"));
                    set.push(key);
                }
            }
        }
        let mut all = inherited;
        all.extend(set.iter().filter(|k| !all.contains(k)).cloned().collect::<Vec<_>>());
        std::env::set_var(FROM_SETTINGS, all.join(","));
        Ok(set)
    }
}

/// The names in a settings table are ISSUE2PR_* or SW_PIPELINE_* variables, and the values are
/// strings, numbers, booleans or lists of strings.
fn check(path: &Path, prefix: &str, table: &toml::Table) -> Result<(), String> {
    for (key, value) in table {
        if !(key.starts_with("ISSUE2PR_") || key.starts_with("SW_PIPELINE_")) {
            return Err(format!("{}: `{prefix}{key}` is not an ISSUE2PR_* or SW_PIPELINE_* setting", path.display()));
        }
        if value_text(value).is_none() {
            return Err(format!(
                "{}: `{prefix}{key}` must be a string, a number or a list of strings, found {value}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// A setting's value as its variable holds it. A list of strings is one item per line.
fn value_text(value: &toml::Value) -> Option<String> {
    Some(match value {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Array(items) => {
            let items: Option<Vec<&str>> = items.iter().map(toml::Value::as_str).collect();
            items?.join("\n")
        }
        _ => return None,
    })
}
