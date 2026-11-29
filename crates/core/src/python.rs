//! Function blocks written in Python. The interface follows the Rust form in [`crate::function`]:
//!
//! ```python
//! from dataclasses import dataclass
//!
//! @dataclass
//! class Out:
//!     summary: str
//!     verdict: str
//!
//! def run(issue: str, research: str) -> Out:
//!     ...
//! ```
//!
//! - Every argument of the top-level `def run` is a context input port of the same name.
//!   Arguments are `str` (an argument without an annotation is read as `str`).
//! - `-> str` (or no return annotation) gives one context output port named `out`.
//!   `-> Out` gives one output port per annotated field of `class Out`, which can be a
//!   dataclass, a `NamedTuple`, or a `TypedDict` (then `run` returns a dict).
//! - Raising an exception sends its message down the block's `fail` line.
//!
//! The ports are read from the source text, so checking a pipeline does not need Python.
//! Running the block needs `python3` on the `PATH`, or the interpreter in `SW_PIPELINE_PYTHON`.

use crate::function::{Env, Signature};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Removes `#` comments and the contents of string literals, keeping line breaks, so that
/// neither is read as code. Strings become `""`.
fn code_only(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' => {
                while chars.peek().is_some_and(|&n| n != '\n') {
                    chars.next();
                }
            }
            '"' | '\'' => {
                let triple = {
                    let mut ahead = chars.clone();
                    ahead.next() == Some(c) && ahead.next() == Some(c)
                };
                if triple {
                    chars.next();
                    chars.next();
                }
                let mut run = 0;
                while let Some(n) = chars.next() {
                    if n == '\n' {
                        out.push('\n');
                    }
                    if n == '\\' {
                        chars.next();
                        run = 0;
                        continue;
                    }
                    if n == c {
                        run += 1;
                        if !triple || run == 3 {
                            break;
                        }
                    } else {
                        run = 0;
                    }
                    if !triple && n == '\n' {
                        break;
                    }
                }
                out.push_str("\"\"");
            }
            _ => out.push(c),
        }
    }
    out
}

fn is_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_alphabetic() || c == '_') && cs.all(|c| c.is_alphanumeric() || c == '_')
}

/// The text between the `(` at `open` and its matching `)`.
fn parens(s: &str, open: usize) -> Option<&str> {
    let mut depth = 0i32;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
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

/// Splits on commas that are not inside brackets.
fn split_top(s: &str) -> Vec<&str> {
    let (mut depth, mut start, mut parts) = (0i32, 0, Vec::new());
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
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

/// Byte offset of a top-level line (no indentation) that starts with `prefix` followed by `next`.
fn top_level(src: &str, prefix: &str, next: impl Fn(char) -> bool) -> Option<usize> {
    let mut at = 0;
    for line in src.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix(prefix) {
            if rest.trim_start().chars().next().is_some_and(&next) {
                return Some(at);
            }
        }
        at += line.len();
    }
    None
}

/// The annotated field names in the body of the top-level `class Out`.
fn out_fields(src: &str) -> Result<Vec<String>, String> {
    let at = top_level(src, "class Out", |c| c == ':' || c == '(')
        .ok_or("`run` returns `Out`, but there is no top-level `class Out`")?;
    let mut lines = src[at..].lines().skip(1);
    let mut indent = None;
    let mut names = Vec::new();
    for line in lines.by_ref() {
        if line.trim().is_empty() {
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        if depth == 0 {
            break;
        }
        let first = *indent.get_or_insert(depth);
        if depth != first {
            continue;
        }
        let text = line.trim();
        if let Some((name, _)) = text.split_once(':') {
            let name = name.trim();
            if is_name(name) && !matches!(name, "def" | "class") {
                names.push(name.to_string());
            }
        }
    }
    if names.is_empty() {
        return Err("`class Out` has no annotated fields (like `summary: str`), so the block would have no outputs".into());
    }
    Ok(names)
}

/// Reads the block interface from the source of a Python function file.
pub fn signature(src: &str) -> Result<Signature, String> {
    let src = code_only(src);
    let at = top_level(&src, "def run", |c| c == '(')
        .or_else(|| top_level(&src, "async def run", |c| c == '('))
        .ok_or("no top-level `def run(...)` found")?;
    let open = at + src[at..].find('(').expect("checked above");
    let args = parens(&src, open).ok_or("unbalanced brackets in `def run(`")?;

    let mut inputs = Vec::new();
    for arg in split_top(args) {
        if arg == "/" {
            continue;
        }
        if arg.starts_with('*') {
            return Err(format!("argument `{arg}`: `*args`, `**kwargs` and keyword-only markers are not supported"));
        }
        let arg = arg.split_once('=').map_or(arg, |(a, _)| a).trim();
        let (name, ty) = arg.split_once(':').map_or((arg, None), |(n, t)| (n.trim(), Some(t.trim())));
        if !is_name(name) {
            return Err(format!("argument `{arg}`: expected `name: str`"));
        }
        if let Some(ty) = ty.filter(|t| *t != "str") {
            return Err(format!("argument `{name}`: inputs must be `str`, found `{ty}`"));
        }
        inputs.push(name.to_string());
    }

    let after = &src[open + args.len() + 2..];
    let colon = after.find(':').ok_or("`def run(...)` has no `:`")?;
    let ret = after[..colon].trim().strip_prefix("->").map(str::trim).unwrap_or("str");
    let ret = ret.trim_matches(|c| c == '"' || c == '\'');
    let (outputs, named) = match ret {
        "str" => (vec!["out".to_string()], false),
        "Out" => (out_fields(&src)?, true),
        other => return Err(format!("`run` must return `str` or `Out`, found `{other}`")),
    };
    Ok(Signature { inputs, outputs, named })
}

/// A starting point for a new Python function file.
pub fn template(id: &str) -> String {
    format!(
        "# Function block `{id}`.\n\
         #\n\
         # The signature of `run` is the block's interface:\n\
         # - each argument is a context input port of the same name (always `str`)\n\
         # - `-> str` gives one output port named `out`\n\
         # - to get several named outputs, return `Out`, declared as\n\
         #       @dataclass\n\
         #       class Out:\n\
         #           first: str\n\
         #           second: str\n\
         # - raising an exception sends its message down the block's `fail` line\n\
         #\n\
         # After changing the signature, press \"Update ports from code\" in the editor.\n\
         \n\
         \n\
         def run(input: str) -> str:\n\
         \x20   return input\n"
    )
}

/// Loads the user's file, calls `run` with the inputs, and writes the outputs. Arguments: the
/// file, the work folder, `1` when `run` returns `Out`, the input names and the output names
/// (both comma separated).
const HARNESS: &str = r#"
import importlib.util, os, sys, traceback
file, work, named, ins, outs = sys.argv[1:6]
ins = [n for n in ins.split(",") if n]
outs = [n for n in outs.split(",") if n]
sys.path.insert(0, os.path.dirname(file))

def read(name):
    try:
        with open(os.path.join(work, "in." + name), encoding="utf-8") as f:
            return f.read()
    except FileNotFoundError:
        return ""

def fail(message):
    sys.stderr.write(message + "\n")
    sys.exit(1)

try:
    spec = importlib.util.spec_from_file_location("function_block", file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    result = module.run(*[read(n) for n in ins])
    if hasattr(result, "__await__"):
        import asyncio
        async def wait(r):
            return await r
        result = asyncio.run(wait(result))
except Exception as e:
    text = str(e)
    if type(e) is not Exception or not text:
        text = type(e).__name__ + (": " + text if text else "")
        frames = [f for f in traceback.extract_tb(e.__traceback__) if f.filename == file]
        if frames:
            text += " (line %d)" % frames[-1].lineno
    fail(text)

if result is None:
    fail("run returned None; return a str" + (" or an Out" if named == "1" else ""))
values = {}
for name in outs:
    if named != "1":
        values[name] = result
    elif isinstance(result, dict):
        if name not in result:
            fail("run returned no value for output `%s`" % name)
        values[name] = result[name]
    elif hasattr(result, name):
        values[name] = getattr(result, name)
    else:
        fail("run returned no value for output `%s`" % name)
for name, value in values.items():
    with open(os.path.join(work, "out." + name), "w", encoding="utf-8") as f:
        f.write(value if isinstance(value, str) else str(value))
"#;

fn tail(text: &str, max: usize) -> String {
    let text = text.trim();
    let skip = text.chars().count().saturating_sub(max);
    text.chars().skip(skip).collect()
}

/// Runs a Python function file and returns its outputs by port name.
pub fn run(env: &Env, file: &Path, inputs: &[(String, String)]) -> Result<Vec<(String, String)>, String> {
    let file = file
        .canonicalize()
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let src = fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let sig = signature(&src)?;

    fs::create_dir_all(env.work).map_err(|e| format!("work folder: {e}"))?;
    for (name, value) in inputs {
        fs::write(env.work.join(format!("in.{name}")), value).map_err(|e| format!("work folder: {e}"))?;
    }
    let python = std::env::var("SW_PIPELINE_PYTHON").unwrap_or_else(|_| "python3".into());
    let mut cmd = Command::new(&python);
    cmd.args(["-c", HARNESS])
        .arg(&file)
        .arg(env.work)
        .arg(if sig.named { "1" } else { "0" })
        .arg(sig.inputs.join(","))
        .arg(sig.outputs.join(","))
        .current_dir(env.cwd)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONIOENCODING", "utf-8");
    for (k, v) in env.vars {
        cmd.env(k, v);
    }
    let out = crate::process::run(&mut cmd, None, env.timeout, false, &python)?;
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
