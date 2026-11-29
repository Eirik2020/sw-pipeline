use pipeline::{chart, validate, Pipeline};

fn shipped() -> Pipeline {
    let text = include_str!("../../../pipelines/issue2pr.toml");
    Pipeline::from_toml(text).expect("shipped pipeline parses")
}

fn has(errs: &[String], needle: &str) -> bool {
    errs.iter().any(|e| e.contains(needle))
}

#[test]
fn shipped_pipeline_is_valid() {
    assert_eq!(validate(&shipped()), Vec::<String>::new());
}

#[test]
fn toml_round_trip_keeps_the_pipeline() {
    let p = shipped();
    assert_eq!(Pipeline::from_toml(&p.to_toml()).unwrap(), p);
}

#[test]
fn json_round_trip_keeps_the_pipeline() {
    let p = shipped();
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<Pipeline>(&json).unwrap(), p);
}

#[test]
fn needs_start_pass_and_fail() {
    let mut p = shipped();
    p.blocks.retain(|b| !matches!(b.id.as_str(), "issue" | "pr" | "fail"));
    let errs = validate(&p);
    assert!(has(&errs, "needs a start block"));
    assert!(has(&errs, "needs a pass block"));
    assert!(has(&errs, "needs a fail block"));
}

#[test]
fn rejects_mismatched_port_types() {
    let mut p = shipped();
    p.lines.iter_mut().find(|l| l.from == "research.fail").unwrap().to = "plan.research".into();
    assert!(has(&validate(&p), "does not match"));
}

#[test]
fn transaction_has_exactly_one_responder() {
    let mut p = shipped();
    let extra = pipeline::Line {
        from: "research.repo".into(),
        to: "repo-write.requests".into(),
    };
    p.lines.push(extra);
    assert!(has(&validate(&p), "exactly one responder"));
}

#[test]
fn unwired_fail_port_is_rejected() {
    let mut p = shipped();
    p.lines.retain(|l| l.from != "plan.fail");
    assert!(has(&validate(&p), "plan.fail: output is not wired"));
}

#[test]
fn context_input_takes_one_line() {
    let mut p = shipped();
    p.lines.retain(|l| l.to != "plan.research");
    assert!(has(&validate(&p), "plan.research: context input needs exactly one line"));
}

#[test]
fn cycle_is_rejected() {
    let mut p = shipped();
    for b in p.blocks.iter_mut().filter(|b| b.id == "research") {
        b.ports.push(pipeline::Port {
            name: "back".into(),
            dir: pipeline::Dir::In,
            ty: pipeline::PortType::Context,
        });
    }
    p.blocks
        .iter_mut()
        .find(|b| b.id == "plan")
        .unwrap()
        .ports
        .push(pipeline::Port {
            name: "loop".into(),
            dir: pipeline::Dir::Out,
            ty: pipeline::PortType::Context,
        });
    p.lines.push(pipeline::Line {
        from: "plan.loop".into(),
        to: "research.back".into(),
    });
    let errs = validate(&p);
    assert!(has(&errs, "cycle") || has(&errs, "one context output"), "{errs:?}");
}

#[test]
fn tools_come_from_wired_services() {
    let p = shipped();
    let implement = p.block("implement").unwrap();
    let tools = p.tools_of(implement);
    for t in ["Read", "Edit", "Bash(gh pr create:*)"] {
        assert!(tools.contains(&t.to_string()), "{tools:?}");
    }
    let research = p.tools_of(p.block("research").unwrap());
    assert_eq!(research, vec!["Read", "Grep", "Glob", "Bash(issue2pr wiki query:*)"]);
}

#[test]
fn chart_draws_every_line() {
    let p = shipped();
    let g = chart::mermaid(&p);
    assert!(g.starts_with("flowchart LR"));
    assert!(g.contains("b_research -- research --> b_wiki_research"), "{g}");
    assert!(g.contains("b_wiki_research -- research --> b_plan"), "{g}");
    assert!(g.contains("b_implement <-.-> b_github_pr"));
    assert!(g.contains("b_plan -. fail .-> b_fail"));
}
