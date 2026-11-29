use pipeline::signature::{bind, fill, placeholders};
use std::collections::HashMap;

#[test]
fn placeholders_are_names_in_braces_only() {
    assert_eq!(placeholders("gh pr view issue-{issue} -q '{url: .url}' {} {a_b-c}"), vec!["issue", "a_b-c"]);
    let inputs: HashMap<String, String> = [("issue".to_string(), "7".to_string())].into();
    assert_eq!(fill("closes #{issue} {other} {}", &inputs), "closes #7 {other} {}");
}

#[test]
fn the_shipped_pipeline_takes_an_issue_and_gives_a_pr() {
    let p = pipeline::Pipeline::from_toml(include_str!("../../../pipelines/issue2pr.toml")).unwrap();
    assert_eq!(pipeline::signature::describe("issue2pr", &p), "issue2pr(issue) -> pr");
    assert_eq!(bind(&p, &["7".into()], &[]).unwrap()["issue"], "7");
    assert!(bind(&p, &[], &[]).unwrap_err().contains("missing input(s): issue"));
}
