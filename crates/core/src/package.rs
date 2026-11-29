//! Copies a pipeline fragment together with every file it refers to: the code of function blocks
//! and inner pipelines of subsystems, all the way down. Used to make block library entries
//! self-contained, and to give each inserted copy files of its own.

use crate::model::{Kind, Pipeline};
use crate::subsystem::{self, MAX_DEPTH};
use std::fs;
use std::path::Path;

/// A relative path under `base` that is not taken yet: `stem.ext`, then `stem-2.ext`, ...
fn free(base: &Path, dir: &str, stem: &str, ext: &str) -> String {
    let name = |n: usize| {
        let suffix = if n == 1 { String::new() } else { format!("-{n}") };
        if ext.is_empty() {
            format!("{dir}/{stem}{suffix}")
        } else {
            format!("{dir}/{stem}{suffix}.{ext}")
        }
    };
    (1..).map(name).find(|rel| !base.join(rel).exists()).expect("some name is free")
}

/// Copies the files that the blocks of `p` refer to from `from` (the folder their paths start
/// at now) into `to`, under new names that do not overwrite anything, and points the blocks at
/// the copies. Returns the files and folders it created, so a caller can undo them.
pub fn copy_files(p: &mut Pipeline, from: &Path, to: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut made = Vec::new();
    match copy_at(p, from, to, 0, &mut made) {
        Ok(()) => Ok(made),
        Err(e) => {
            for path in made.iter().rev() {
                let _ = fs::remove_file(path).or_else(|_| fs::remove_dir_all(path));
            }
            Err(e)
        }
    }
}

fn copy_at(
    p: &mut Pipeline,
    from: &Path,
    to: &Path,
    depth: usize,
    made: &mut Vec<std::path::PathBuf>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("subsystems are nested too deep; a subsystem probably contains itself".into());
    }
    for b in p.blocks.iter_mut() {
        match b.kind {
            Kind::Function => {
                let src = from.join(&b.source);
                let code = fs::read_to_string(&src)
                    .map_err(|e| format!("{}: cannot read its code {}: {e}", b.id, src.display()))?;
                let ext = Path::new(&b.source).extension().and_then(|e| e.to_str()).unwrap_or("rs");
                let rel = free(to, "functions", &b.id, ext);
                let dest = to.join(&rel);
                fs::create_dir_all(dest.parent().expect("has a folder")).map_err(|e| e.to_string())?;
                fs::write(&dest, code).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
                made.push(dest);
                b.source = rel;
            }
            Kind::Subsystem => {
                let src = from.join(&b.source);
                let mut inner = subsystem::load(&src).map_err(|e| format!("{}: {e}", b.id))?;
                let dir_rel = free(to, "subsystems", &b.id, "");
                let dir = to.join(&dir_rel);
                fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                made.push(dir.clone());
                copy_at(&mut inner, &subsystem::base_of(&src), &dir, depth + 1, made)?;
                let name = src.file_name().map(|n| n.to_string_lossy().into_owned());
                let name = name.unwrap_or_else(|| "pipeline.toml".into());
                fs::write(dir.join(&name), inner.to_toml())
                    .map_err(|e| format!("cannot write {}: {e}", dir.display()))?;
                b.source = format!("{dir_rel}/{name}");
            }
            _ => {}
        }
    }
    Ok(())
}
