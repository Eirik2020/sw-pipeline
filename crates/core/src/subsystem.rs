//! Subsystem blocks: a block that runs another pipeline file, like a subsystem in Simulink.
//!
//! The inner pipeline is an ordinary pipeline, so any pipeline can be used as a block:
//!
//! - each `start` block of the inner pipeline is an input port of the subsystem, named after the
//!   start block's id, and receives what arrives on that port
//! - each `pass` block is an output port, named after the pass block's id
//! - a failure inside goes down the subsystem's `fail` line
//!
//! `source` is the inner pipeline's file, relative to the outer pipeline's folder.

use crate::function;
use crate::model::{Block, Dir, Kind, Pipeline, Port, PortType};
use crate::validate::validate;
use std::fs;
use std::path::{Path, PathBuf};

/// Subsystems inside subsystems are fine, but not this deep: it is almost surely a loop.
pub const MAX_DEPTH: usize = 16;

/// The ports a subsystem block must have for its inner pipeline.
pub fn ports(inner: &Pipeline) -> Vec<Port> {
    let port = |name: &str, dir, ty| Port { name: name.to_string(), dir, ty };
    let mut ports: Vec<Port> = Vec::new();
    for b in inner.blocks.iter().filter(|b| b.kind == Kind::Start) {
        ports.push(port(&b.id, Dir::In, PortType::Context));
    }
    for b in inner.blocks.iter().filter(|b| b.kind == Kind::Pass) {
        ports.push(port(&b.id, Dir::Out, PortType::Context));
    }
    ports.push(port("fail", Dir::Out, PortType::Error));
    ports
}

/// The inner pipeline's file. `base` is the outer pipeline's folder.
pub fn path(base: &Path, b: &Block) -> PathBuf {
    base.join(&b.source)
}

/// The folder a pipeline file's relative paths start from.
pub fn base_of(file: &Path) -> PathBuf {
    match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

pub fn load(file: &Path) -> Result<Pipeline, String> {
    let text = fs::read_to_string(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    Pipeline::from_toml(&text).map_err(|e| format!("{}: {e}", file.display()))
}

/// A starting point for a new inner pipeline: one input passed straight to one output.
pub fn template() -> Pipeline {
    let block = |id: &str, kind, ports: Vec<Port>, x: f64, y: f64| Block {
        id: id.to_string(),
        kind,
        role: String::new(),
        skills: Vec::new(),
        command: Vec::new(),
        tools: Vec::new(),
        source: String::new(),
        ports,
        x,
        y,
    };
    let port = |name: &str, dir, ty| Port { name: name.to_string(), dir, ty };
    Pipeline {
        blocks: vec![
            block("input", Kind::Start, vec![port("run", Dir::Out, PortType::Context)], 0.0, 200.0),
            block("output", Kind::Pass, vec![port("in", Dir::In, PortType::Context)], 400.0, 200.0),
            block("fail", Kind::Fail, vec![port("in", Dir::In, PortType::Error)], 400.0, 320.0),
        ],
        lines: vec![crate::model::Line { from: "input.run".into(), to: "output.in".into() }],
    }
}

/// Every problem with the files a pipeline refers to: function code and inner pipelines, all the
/// way down. `base` is the pipeline file's folder, or `None` for a pipeline not saved yet.
pub fn check_files(p: &Pipeline, base: Option<&Path>) -> Vec<String> {
    check_at(p, base, &mut Vec::new())
}

fn check_at(p: &Pipeline, base: Option<&Path>, stack: &mut Vec<PathBuf>) -> Vec<String> {
    let mut errs = function::check(p, base);
    for b in p.blocks.iter().filter(|b| b.kind == Kind::Subsystem && !b.source.is_empty()) {
        let Some(base) = base else {
            errs.push(format!("{} (subsystem): save the pipeline so its inner pipeline can be found", b.id));
            continue;
        };
        let file = path(base, b);
        let key = file.canonicalize().unwrap_or_else(|_| file.clone());
        if stack.contains(&key) || stack.len() >= MAX_DEPTH {
            errs.push(format!("{} (subsystem): {} contains itself", b.id, b.source));
            continue;
        }
        let inner = match load(&file) {
            Ok(inner) => inner,
            Err(e) => {
                errs.push(format!("{} (subsystem): {e}", b.id));
                continue;
            }
        };
        let want = ports(&inner);
        let names = |ports: &mut dyn Iterator<Item = &Port>, dir: Dir| -> Vec<String> {
            ports.filter(|p| p.dir == dir && p.ty == PortType::Context).map(|p| p.name.clone()).collect()
        };
        let (have_in, have_out) = (names(&mut b.ports.iter(), Dir::In), names(&mut b.ports.iter(), Dir::Out));
        let (want_in, want_out) = (names(&mut want.iter(), Dir::In), names(&mut want.iter(), Dir::Out));
        if have_in != want_in || have_out != want_out {
            errs.push(format!(
                "{} (subsystem): ports do not match {}, which has inputs ({}) and outputs ({})",
                b.id,
                b.source,
                want_in.join(", "),
                want_out.join(", ")
            ));
        }
        stack.push(key);
        let mut inner_errs = validate(&inner);
        inner_errs.extend(check_at(&inner, Some(&base_of(&file)), stack));
        stack.pop();
        errs.extend(inner_errs.into_iter().map(|e| format!("{} (subsystem) > {e}", b.id)));
    }
    errs
}
