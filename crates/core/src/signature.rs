//! A pipeline is a function: each start block is a named input, each pass block a named output,
//! and reaching a fail block is an error. Step commands and agent job roles can use the
//! pipeline's inputs as `{name}` placeholders.

use crate::model::{Kind, Pipeline};
use std::collections::HashMap;

/// The pipeline's inputs (start block ids) and outputs (pass block ids), in file order.
pub fn of(p: &Pipeline) -> (Vec<String>, Vec<String>) {
    let ids = |k: Kind| p.blocks.iter().filter(|b| b.kind == k).map(|b| b.id.clone()).collect();
    (ids(Kind::Start), ids(Kind::Pass))
}

/// The signature as one line, like `issue2pr(issue) -> pr`.
pub fn describe(name: &str, p: &Pipeline) -> String {
    let (ins, outs) = of(p);
    format!("{name}({}) -> {}", ins.join(", "), if outs.is_empty() { "()".into() } else { outs.join(", ") })
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

/// The `{name}` placeholders in a text. Braces around anything else (like `{}` or `{"a": 1}`)
/// are left alone.
pub fn placeholders(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        match after.find(|c: char| !is_name_char(c)) {
            Some(end) if end > 0 && after[end..].starts_with('}') => {
                found.push(&after[..end]);
                rest = &after[end + 1..];
            }
            _ => rest = after,
        }
    }
    found
}

/// Replaces each `{name}` placeholder with the input of that name.
pub fn fill(text: &str, inputs: &HashMap<String, String>) -> String {
    let mut out = text.to_string();
    for name in placeholders(text) {
        if let Some(v) = inputs.get(name) {
            out = out.replace(&format!("{{{name}}}"), v);
        }
    }
    out
}

/// Problems with placeholders that do not name an input of the pipeline.
pub fn check(p: &Pipeline) -> Vec<String> {
    let (ins, _) = of(p);
    let mut errs = Vec::new();
    for b in &p.blocks {
        let texts = b.command.iter().chain(std::iter::once(&b.role));
        for name in texts.flat_map(|t| placeholders(t)) {
            if !ins.iter().any(|i| i == name) {
                errs.push(format!(
                    "{} ({}): {{{name}}} is not an input of this pipeline; its inputs are the start blocks ({})",
                    b.id,
                    b.kind,
                    ins.join(", ")
                ));
            }
        }
    }
    errs.dedup();
    errs
}

/// Matches given values to the pipeline's inputs: `positional` in input order, then `named`.
/// Every input needs exactly one value.
pub fn bind(
    p: &Pipeline,
    positional: &[String],
    named: &[(String, String)],
) -> Result<HashMap<String, String>, String> {
    let (ins, _) = of(p);
    if positional.len() > ins.len() {
        return Err(format!("{} values given, but the pipeline takes {} inputs ({})", positional.len(), ins.len(), ins.join(", ")));
    }
    let mut bound: HashMap<String, String> = ins.iter().cloned().zip(positional.iter().cloned()).collect();
    for (k, v) in named {
        if !ins.contains(k) {
            return Err(format!("the pipeline has no input `{k}`; its inputs are {}", ins.join(", ")));
        }
        if bound.insert(k.clone(), v.clone()).is_some() {
            return Err(format!("input `{k}` is given twice"));
        }
    }
    let missing: Vec<&str> = ins.iter().filter(|i| !bound.contains_key(*i)).map(String::as_str).collect();
    if !missing.is_empty() {
        return Err(format!("missing input(s): {}", missing.join(", ")));
    }
    Ok(bound)
}
