// Function block `adr-gate`.
//
// The architect's report starts with `ADRs: N`. With N = 0 the report goes on to the
// planner unchanged. With N > 0 the run stops here and shows the draft ADRs in full,
// because only the user can accept an ADR: nothing is planned or built on a decision
// the user has not explicitly approved.

pub fn run(architecture: &str) -> Result<String, String> {
    let first = architecture.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let n: usize = first
        .strip_prefix("ADRs:")
        .and_then(|n| n.trim().parse().ok())
        .ok_or_else(|| format!("the architect's report must start with `ADRs: N`, found `{first}`"))?;
    if n == 0 {
        return Ok(architecture.to_string());
    }
    let drafts = match architecture.find("Draft ADRs") {
        Some(at) => &architecture[at..],
        None => architecture,
    };
    Err(format!(
        "ADR approval required: the architect drafted {n} ADR(s). Nothing was planned or built.\n\
         Read each one in full below. To accept one, add it to the repository's decisions with your approval and run again.\n\n{drafts}"
    ))
}
