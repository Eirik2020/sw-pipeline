use crate::model::{Dir, Kind, Pipeline, PortType};
use std::collections::{HashMap, HashSet};

/// Checks a pipeline before anything runs. Returns every problem found, empty when valid.
pub fn validate(p: &Pipeline) -> Vec<String> {
    let mut errs = Vec::new();

    let mut ids = HashSet::new();
    for b in &p.blocks {
        if b.id.is_empty() || b.id.contains('.') {
            errs.push(format!("block id '{}' must be non-empty and contain no '.'", b.id));
        }
        if !ids.insert(b.id.as_str()) {
            errs.push(format!("block id '{}' is used twice", b.id));
        }
        let mut names = HashSet::new();
        for port in &b.ports {
            if !names.insert(port.name.as_str()) {
                errs.push(format!("{}: port '{}' is defined twice", b.id, port.name));
            }
        }
    }

    let count = |k: Kind| p.blocks.iter().filter(|b| b.kind == k).count();
    if count(Kind::Start) == 0 {
        errs.push("a pipeline needs a start block".into());
    }
    if count(Kind::Pass) == 0 {
        errs.push("a pipeline needs a pass block".into());
    }
    if count(Kind::Fail) == 0 {
        errs.push("a pipeline needs a fail block".into());
    }

    for b in &p.blocks {
        let has = |dir: Dir, ty: PortType| b.ports_of(dir, ty).count();
        let need = |errs: &mut Vec<String>, ok: bool, what: &str| {
            if !ok {
                errs.push(format!("{} ({}): {what}", b.id, b.kind));
            }
        };
        match b.kind {
            Kind::Start => {
                need(&mut errs, has(Dir::Out, PortType::Context) == 1, "needs one context output");
                need(&mut errs, b.ports.len() == 1, "takes no other ports");
            }
            Kind::Step => {
                need(&mut errs, !b.command.is_empty(), "needs a command");
                need(&mut errs, has(Dir::In, PortType::Context) >= 1, "needs a context input");
                need(&mut errs, has(Dir::Out, PortType::Context) == 1, "needs one context output");
                need(&mut errs, has(Dir::Out, PortType::Error) == 1, "needs one fail output");
            }
            Kind::Agent => {
                need(&mut errs, !b.role.trim().is_empty(), "needs a job role");
                need(&mut errs, !b.skills.is_empty(), "needs at least one skill");
                need(&mut errs, has(Dir::In, PortType::Context) >= 1, "needs a context input");
                need(&mut errs, has(Dir::Out, PortType::Context) == 1, "needs one context output");
                need(&mut errs, has(Dir::Out, PortType::Error) == 1, "needs one fail output");
            }
            Kind::Function => {
                need(&mut errs, !b.source.trim().is_empty(), "needs a code file");
                need(&mut errs, has(Dir::In, PortType::Context) >= 1, "needs a context input");
                need(&mut errs, has(Dir::Out, PortType::Context) >= 1, "needs a context output");
                need(&mut errs, has(Dir::Out, PortType::Error) == 1, "needs one fail output");
                need(
                    &mut errs,
                    has(Dir::In, PortType::Transaction) + has(Dir::Out, PortType::Transaction) == 0,
                    "takes no transaction ports",
                );
            }
            Kind::Subsystem => {
                need(&mut errs, !b.source.trim().is_empty(), "needs an inner pipeline file");
                need(&mut errs, has(Dir::In, PortType::Context) >= 1, "needs a context input");
                need(&mut errs, has(Dir::Out, PortType::Context) >= 1, "needs a context output");
                need(&mut errs, has(Dir::Out, PortType::Error) == 1, "needs one fail output");
                need(
                    &mut errs,
                    has(Dir::In, PortType::Transaction) + has(Dir::Out, PortType::Transaction) == 0,
                    "takes no transaction ports",
                );
            }
            Kind::Service => {
                need(&mut errs, !b.tools.is_empty(), "needs at least one tool");
                need(&mut errs, has(Dir::In, PortType::Transaction) == 1, "needs one transaction input");
                need(&mut errs, b.ports.len() == 1, "takes no other ports");
            }
            Kind::Pass => {
                need(&mut errs, has(Dir::In, PortType::Context) == 1, "needs one context input");
                need(&mut errs, b.ports.len() == 1, "takes no other ports");
            }
            Kind::Fail => {
                need(&mut errs, has(Dir::In, PortType::Error) == 1, "needs one error input");
                need(&mut errs, b.ports.len() == 1, "takes no other ports");
            }
        }
    }

    for l in &p.lines {
        let Some(((fb, fp), (tb, tp))) = l.ends() else {
            errs.push(format!("line {} -> {}: ends must look like block.port", l.from, l.to));
            continue;
        };
        let from = p.block(fb).and_then(|b| b.port(fp));
        let to = p.block(tb).and_then(|b| b.port(tp));
        match (from, to) {
            (Some(f), Some(t)) => {
                if f.dir != Dir::Out || t.dir != Dir::In {
                    errs.push(format!("line {} -> {}: must run from an output to an input", l.from, l.to));
                }
                if f.ty != t.ty {
                    errs.push(format!(
                        "line {} -> {}: type {} does not match {}",
                        l.from, l.to, f.ty, t.ty
                    ));
                }
            }
            _ => errs.push(format!("line {} -> {}: unknown block or port", l.from, l.to)),
        }
    }

    for b in &p.blocks {
        for port in &b.ports {
            let outs = p.lines_from(&b.id, &port.name).count();
            let ins = p.lines_into(&b.id, &port.name).count();
            let at = format!("{}.{}", b.id, port.name);
            match (port.dir, port.ty) {
                (Dir::Out, PortType::Transaction) if outs != 1 => {
                    errs.push(format!("{at}: a transaction goes to exactly one responder, found {outs}"))
                }
                // An input that is only used in `{name}` placeholders needs no line.
                (Dir::Out, PortType::Context) if b.kind == Kind::Start => {}
                (Dir::Out, _) if outs == 0 => errs.push(format!("{at}: output is not wired")),
                (Dir::In, PortType::Context) if ins != 1 => {
                    errs.push(format!("{at}: context input needs exactly one line, found {ins}"))
                }
                // A fail block with nothing wired to it is fine: nothing in the pipeline can fail.
                (Dir::In, PortType::Error) if b.kind == Kind::Fail => {}
                (Dir::In, _) if ins == 0 => errs.push(format!("{at}: input is not wired")),
                _ => {}
            }
        }
    }

    if errs.is_empty() {
        if let Err(e) = order(p) {
            errs.push(e);
        }
    }
    if errs.is_empty() {
        let reached = order(p).unwrap_or_default();
        for b in p.blocks.iter().filter(|b| matches!(b.kind, Kind::Pass)) {
            if !reached.contains(&b.id) {
                errs.push(format!("{}: pass is not reachable from start", b.id));
            }
        }
    }
    errs.extend(crate::signature::check(p));
    errs
}

/// Execution order: blocks reachable from start over context lines, each after all its inputs.
pub fn order(p: &Pipeline) -> Result<Vec<String>, String> {
    let mut indeg: HashMap<&str, usize> = HashMap::new();
    let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
    for l in &p.lines {
        let Some(((fb, fp), (tb, _))) = l.ends() else { continue };
        let ctx = p
            .block(fb)
            .and_then(|b| b.port(fp))
            .is_some_and(|port| port.ty == PortType::Context);
        if ctx {
            *indeg.entry(tb).or_default() += 1;
            next.entry(fb).or_default().push(tb);
        }
    }
    let mut ready: Vec<&str> = p
        .blocks
        .iter()
        .filter(|b| b.kind == Kind::Start)
        .map(|b| b.id.as_str())
        .collect();
    if ready.is_empty() {
        return Err("no start block".into());
    }
    let mut out = Vec::new();
    while let Some(b) = ready.pop() {
        out.push(b.to_string());
        for &n in next.get(b).map(Vec::as_slice).unwrap_or(&[]) {
            let d = indeg.get_mut(n).expect("counted above");
            *d -= 1;
            if *d == 0 {
                ready.push(n);
            }
        }
    }
    if indeg.values().any(|&d| d > 0) {
        return Err("context lines form a cycle, or a block waits on an input that is never produced".into());
    }
    Ok(out)
}

