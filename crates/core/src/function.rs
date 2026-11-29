//! Function blocks: a block whose behaviour is a function in a file next to the pipeline, in Rust
//! (`.rs`, described here) or Python (`.py`, see [`crate::python`]).
//!
//! The function's signature is the block's interface, like a MATLAB Function block in Simulink:
//!
//! ```ignore
//! pub struct Out {
//!     pub summary: String,
//!     pub verdict: String,
//! }
//!
//! pub fn run(issue: &str, research: &str) -> Result<Out, String> { ... }
//! ```
//!
//! - Every argument is a context input port of the same name. Arguments are `&str`.
//! - `Result<String, String>` gives one context output port named `out`.
//!   `Result<Out, String>` gives one output port per field of `struct Out`.
//! - `Err(message)` goes down the block's `fail` line.
//!
//! The file is compiled with `rustc` (standard library only) the first time it runs and again
//! whenever it changes.

use crate::model::{Block, Dir, Kind, Pipeline, Port, PortType};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct Signature {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// True when the function returns `struct Out`, false when it returns a plain `String`.
    pub named: bool,
}

/// Removes `//` and `/* */` comments so that commented-out code is not read as the signature.
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    loop {
        match (rest.find("//"), rest.find("/*")) {
            (Some(l), b) if b.is_none_or(|b| l < b) => {
                out.push_str(&rest[..l]);
                rest = rest[l..].find('\n').map_or("", |n| &rest[l + n..]);
            }
            (_, Some(b)) => {
                out.push_str(&rest[..b]);
                rest = rest[b..].find("*/").map_or("", |e| &rest[b + e + 2..]);
            }
            _ => {
                out.push_str(rest);
                return out;
            }
        }
    }
}

/// Splits on commas that are not inside brackets.
fn split_top(s: &str) -> Vec<&str> {
    let (mut depth, mut start, mut parts) = (0i32, 0, Vec::new());
    for (i, c) in s.char_indices() {
        match c {
            '(' | '<' | '[' | '{' => depth += 1,
            ')' | '>' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts.into_iter().map(str::trim).filter(|p| !p.is_empty()).collect()
}

/// The text between an opening bracket at `open` and its matching closing bracket.
fn enclosed(s: &str, open: usize) -> Option<&str> {
    let mut depth = 0i32;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' | '{' => depth += 1,
            ')' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[open + 1..open + i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Reads the block interface from the source of a function file.
pub fn signature(src: &str) -> Result<Signature, String> {
    let src = strip_comments(src);
    let at = src
        .match_indices("fn run")
        .find(|(i, m)| src[i + m.len()..].trim_start().starts_with('('))
        .map(|(i, _)| i)
        .ok_or("no `pub fn run(...)` found")?;
    let open = at + src[at..].find('(').expect("checked above");
    let args = enclosed(&src, open).ok_or("unbalanced brackets in `fn run(`")?;

    let mut inputs = Vec::new();
    for arg in split_top(args) {
        let (name, ty) = arg
            .split_once(':')
            .ok_or(format!("argument `{arg}`: expected `name: &str`"))?;
        let name = name.trim();
        if squeeze(ty) != "&str" {
            return Err(format!("argument `{name}`: inputs must be `&str`, found `{}`", ty.trim()));
        }
        inputs.push(name.to_string());
    }

    let after = &src[open + args.len() + 2..];
    let body = after.find('{').ok_or("`fn run` has no body")?;
    let ret = squeeze(after[..body].trim_start().strip_prefix("->").unwrap_or(""));
    let (outputs, named) = match ret.as_str() {
        "Result<String,String>" => (vec!["out".to_string()], false),
        "Result<Out,String>" => {
            let at = src
                .match_indices("struct Out")
                .find(|(i, m)| src[i + m.len()..].trim_start().starts_with('{'))
                .map(|(i, _)| i)
                .ok_or("`fn run` returns `Out`, but there is no `pub struct Out { ... }`")?;
            let open = at + src[at..].find('{').expect("checked above");
            let fields = enclosed(&src, open).ok_or("unbalanced brackets in `struct Out`")?;
            let mut names = Vec::new();
            for field in split_top(fields) {
                let (name, _) = field
                    .split_once(':')
                    .ok_or(format!("field `{field}` of Out: expected `pub name: String`"))?;
                let name = name.trim();
                names.push(name.strip_prefix("pub").map_or(name, str::trim).to_string());
            }
            if names.is_empty() {
                return Err("`struct Out` has no fields, so the block would have no outputs".into());
            }
            (names, true)
        }
        other => {
            return Err(format!(
                "`fn run` must return `Result<String, String>` or `Result<Out, String>`, found `{other}`"
            ))
        }
    };
    Ok(Signature { inputs, outputs, named })
}

/// The languages a function block can be written in, chosen by the code file's extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Python,
}

impl Lang {
    /// `.rs` is Rust and `.py` is Python. Other extensions are not code files.
    pub fn of(file: &Path) -> Option<Lang> {
        match file.extension()?.to_str()? {
            "rs" => Some(Lang::Rust),
            "py" => Some(Lang::Python),
            _ => None,
        }
    }
}

/// Reads the block interface from a code file's source, in the language its extension names.
pub fn signature_of(file: &Path, src: &str) -> Result<Signature, String> {
    match Lang::of(file) {
        Some(Lang::Rust) => signature(src),
        Some(Lang::Python) => crate::python::signature(src),
        None => Err(format!("{} is not a code file: use .rs (Rust) or .py (Python)", file.display())),
    }
}

/// A starting point for a new code file in the language of `file`.
pub fn template_for(file: &Path, id: &str) -> String {
    match Lang::of(file) {
        Some(Lang::Python) => crate::python::template(id),
        _ => template(id),
    }
}

/// The ports a block must have for a signature: its inputs, its outputs, and `fail`.
pub fn ports(sig: &Signature) -> Vec<Port> {
    let port = |name: &str, dir, ty| Port { name: name.to_string(), dir, ty };
    let mut ports: Vec<Port> = Vec::new();
    ports.extend(sig.inputs.iter().map(|n| port(n, Dir::In, PortType::Context)));
    ports.extend(sig.outputs.iter().map(|n| port(n, Dir::Out, PortType::Context)));
    ports.push(port("fail", Dir::Out, PortType::Error));
    ports
}

/// Where a block's function file is: `source` is relative to the pipeline file's folder.
pub fn path(base: &Path, b: &Block) -> PathBuf {
    base.join(&b.source)
}

/// A starting point for a new function file.
pub fn template(id: &str) -> String {
    format!(
        "// Function block `{id}`.\n\
         //\n\
         // The signature of `run` is the block's interface:\n\
         // - each argument is a context input port of the same name (always `&str`)\n\
         // - `Result<String, String>` gives one output port named `out`\n\
         // - to get several named outputs, return `Result<Out, String>` and declare\n\
         //   `pub struct Out {{ pub first: String, pub second: String }}`\n\
         // - `Err(message)` goes down the block's `fail` line\n\
         //\n\
         // Only the standard library is available. After changing the signature, press\n\
         // \"Update ports from code\" in the editor.\n\
         \n\
         pub fn run(input: &str) -> Result<String, String> {{\n\
         \x20   Ok(input.to_string())\n\
         }}\n"
    )
}

/// Checks every function block against its file. `base` is the pipeline file's folder, or `None`
/// for a pipeline that has not been saved yet.
pub fn check(p: &Pipeline, base: Option<&Path>) -> Vec<String> {
    let mut errs = Vec::new();
    for b in p.blocks.iter().filter(|b| b.kind == Kind::Function && !b.source.is_empty()) {
        let Some(base) = base else {
            errs.push(format!("{} (function): save the pipeline so its code file can be found", b.id));
            continue;
        };
        let file = path(base, b);
        let sig = fs::read_to_string(&file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))
            .and_then(|src| signature_of(&file, &src).map_err(|e| format!("{}: {e}", b.source)));
        match sig {
            Err(e) => errs.push(format!("{} (function): {e}", b.id)),
            Ok(sig) => {
                let want = |dir| {
                    let names = if dir == Dir::In { &sig.inputs } else { &sig.outputs };
                    names.clone()
                };
                let have = |dir| -> Vec<String> {
                    b.ports_of(dir, PortType::Context).map(|p| p.name.clone()).collect()
                };
                if have(Dir::In) != want(Dir::In) || have(Dir::Out) != want(Dir::Out) {
                    errs.push(format!(
                        "{} (function): ports do not match the code, which has inputs ({}) and outputs ({})",
                        b.id,
                        sig.inputs.join(", "),
                        sig.outputs.join(", ")
                    ));
                }
            }
        }
    }
    errs
}

/// What a function run needs from its surroundings.
pub struct Env<'a> {
    /// Where compiled functions are kept between runs.
    pub cache: &'a Path,
    /// A folder for this run's input and output files.
    pub work: &'a Path,
    /// The folder the function runs in.
    pub cwd: &'a Path,
    /// Extra environment variables for the function.
    pub vars: &'a [(String, std::ffi::OsString)],
    /// How long the function may run before it is stopped.
    pub timeout: std::time::Duration,
}

fn harness(file: &Path, sig: &Signature) -> String {
    let mut s = format!("#[path = {:?}]\nmod user;\n\nfn main() {{\n", file.display().to_string());
    s.push_str("    let dir = std::env::args().nth(1).expect(\"work folder\");\n");
    s.push_str("    let read = |n: &str| std::fs::read_to_string(format!(\"{dir}/in.{n}\")).unwrap_or_default();\n");
    s.push_str("    let write = |n: &str, v: String| std::fs::write(format!(\"{dir}/out.{n}\"), v).expect(\"write output\");\n");
    for (i, name) in sig.inputs.iter().enumerate() {
        s.push_str(&format!("    let a{i} = read({name:?});\n"));
    }
    let args: Vec<String> = (0..sig.inputs.len()).map(|i| format!("&a{i}")).collect();
    s.push_str(&format!("    match user::run({}) {{\n        Ok(out) => {{\n", args.join(", ")));
    if sig.named {
        for name in &sig.outputs {
            s.push_str(&format!("            write({name:?}, out.{name}.to_string());\n"));
        }
    } else {
        s.push_str("            write(\"out\", out.to_string());\n");
    }
    s.push_str("        }\n        Err(e) => {\n            eprintln!(\"{e}\");\n            std::process::exit(1);\n        }\n    }\n}\n");
    s
}

fn tail(text: &str, max: usize) -> String {
    let text = text.trim();
    let skip = text.chars().count().saturating_sub(max);
    text.chars().skip(skip).collect()
}

/// Runs a function file, Rust or Python by its extension, and returns its outputs by port name.
pub fn run(env: &Env, file: &Path, inputs: &[(String, String)]) -> Result<Vec<(String, String)>, String> {
    match Lang::of(file) {
        Some(Lang::Python) => crate::python::run(env, file, inputs),
        _ => run_rust(env, file, inputs),
    }
}

/// Compiles a Rust function if its file changed, runs it, and returns its outputs by port name.
fn run_rust(env: &Env, file: &Path, inputs: &[(String, String)]) -> Result<Vec<(String, String)>, String> {
    let file = file
        .canonicalize()
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let src = fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let sig = signature(&src)?;
    let main = harness(&file, &sig);

    let mut hasher = DefaultHasher::new();
    (&src, &main).hash(&mut hasher);
    let key = format!("{:016x}", hasher.finish());
    fs::create_dir_all(env.cache).map_err(|e| format!("cache folder: {e}"))?;
    let binary = env.cache.join(&key);
    if !binary.is_file() {
        let main_file = env.cache.join(format!("{key}.rs"));
        fs::write(&main_file, &main).map_err(|e| format!("cache folder: {e}"))?;
        let out = Command::new("rustc")
            .args(["--edition", "2021", "--crate-name", "function_block", "--cap-lints", "allow", "-o"])
            .arg(&binary)
            .arg(&main_file)
            .output()
            .map_err(|e| format!("cannot start rustc: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{} does not compile:\n{}",
                file.display(),
                tail(&String::from_utf8_lossy(&out.stderr), 3000)
            ));
        }
    }

    fs::create_dir_all(env.work).map_err(|e| format!("work folder: {e}"))?;
    for (name, value) in inputs {
        fs::write(env.work.join(format!("in.{name}")), value).map_err(|e| format!("work folder: {e}"))?;
    }
    let mut cmd = Command::new(&binary);
    cmd.arg(env.work).current_dir(env.cwd);
    for (k, v) in env.vars {
        cmd.env(k, v);
    }
    let out = crate::process::run(&mut cmd, None, env.timeout, false, "the function")?;
    if !out.status.success() {
        let msg = tail(&String::from_utf8_lossy(&out.stderr), 3000);
        return Err(if msg.is_empty() { format!("the function exited with {}", out.status) } else { msg });
    }
    sig.outputs
        .iter()
        .map(|name| {
            fs::read_to_string(env.work.join(format!("out.{name}")))
                .map(|v| (name.clone(), v))
                .map_err(|e| format!("output `{name}` was not written: {e}"))
        })
        .collect()
}
