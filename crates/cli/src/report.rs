//! `issue2pr report` and `issue2pr harvest`: looking across runs.

use serde_json::{json, Value};
use std::fs;
use std::path::Path;

/// Every line of `runs.jsonl`, oldest first, each with its `pr.json` (from `harvest`) as `pr`.
fn runs(root: &Path) -> Vec<Value> {
    let text = fs::read_to_string(root.join("runs.jsonl")).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|mut r| {
            // Run folders may have moved (from ~/.issue2pr into the factory): prefer the one here.
            if let Some(name) = r["run"].as_str() {
                let here = root.join(name);
                if here.is_dir() {
                    r["dir"] = Value::String(here.to_string_lossy().into_owned());
                }
            }
            if let Some(dir) = r["dir"].as_str() {
                if let Some(pr) = fs::read_to_string(Path::new(dir).join("pr.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                {
                    r["pr"] = pr;
                }
            }
            r
        })
        .collect()
}

/// UTC "YYYY-MM-DD HH:MM" from milliseconds since the epoch.
pub fn utc(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

fn secs(ms: Option<u64>) -> String {
    ms.map_or("-".into(), |ms| format!("{:.0}s", ms as f64 / 1000.0))
}

fn k(n: Option<u64>) -> String {
    n.map_or("-".into(), |n| format!("{:.1}k", n as f64 / 1000.0))
}

/// The `wiki q` cell: the queries, and the entries pruned at the start when there were any.
fn wiki_cell(wiki: &Value) -> String {
    let Some(queries) = wiki["queries"].as_u64() else { return "-".into() };
    match wiki["pruned"].as_u64() {
        Some(n) if n > 0 => format!("{queries} (-{n})"),
        _ => queries.to_string(),
    }
}

const WAITING: &str = "waiting_for_approval";

/// The `result` cell: a run waiting at the ADR gate also shows its number of drafts.
fn result_cell(run: &Value) -> String {
    let result = run["result"].as_str().unwrap_or("?");
    match run["summary"]["adr"]["drafts"].as_u64() {
        Some(n) if result == WAITING => format!("{result} ({n})"),
        _ => result.to_string(),
    }
}

/// The footer's pass count. Runs waiting for approval are counted apart, and are not in
/// the pass percentage.
fn pass_summary(runs: &[&Value]) -> String {
    let passed = runs.iter().filter(|r| r["result"] == "pass").count();
    let stops: Vec<&&Value> = runs.iter().filter(|r| r["result"] == WAITING).collect();
    let waiting = stops.len();
    let drafts: u64 = stops.iter().filter_map(|r| r["summary"]["adr"]["drafts"].as_u64()).sum();
    let others = runs.len() - waiting;
    let percent = |of: usize| format!("{:.0}%", passed as f64 * 100.0 / of as f64);
    if waiting == 0 {
        format!("{passed} passed ({})", percent(runs.len()))
    } else if others == 0 {
        format!("0 passed, {waiting} waiting for approval ({drafts} drafts)")
    } else {
        format!("{passed} passed ({} of {others} not waiting), {waiting} waiting for approval ({drafts} drafts)", percent(others))
    }
}

/// The run table, and averages under it.
pub fn report(root: &Path, last: usize, as_json: bool) -> String {
    let all = runs(root);
    let shown: Vec<&Value> = all.iter().rev().take(last).rev().collect();
    if as_json {
        return serde_json::to_string_pretty(&shown).unwrap_or_default();
    }
    if shown.is_empty() {
        return format!("no runs recorded in {}", root.join("runs.jsonl").display());
    }
    let header = ["started (UTC)", "repo", "inputs", "result", "time", "turns by agent", "peak ctx", "est/real", "denials", "compact", "wiki q", "status", "dev", "diff", "tests", "PR"];
    let mut rows: Vec<Vec<String>> = vec![header.iter().map(|s| s.to_string()).collect()];
    for r in &shown {
        let s = &r["summary"];
        let agents = s["agents"].as_object();
        let turns = agents
            .map(|a| a.iter().map(|(name, v)| format!("{name} {}", v["turns"])).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let ratios: Vec<f64> = r["est_vs_real"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
        let ratio = if ratios.is_empty() {
            "-".into()
        } else {
            format!("{:.2}", ratios.iter().sum::<f64>() / ratios.len() as f64)
        };
        let o = &r["outcome"];
        let diff = if o["diff"].is_object() {
            format!("+{} -{} ({}f)", o["diff"]["additions"], o["diff"]["deletions"], o["diff"]["files"])
        } else {
            "-".into()
        };
        // `ran` is false when no test binary reported: the tests did not build (older runs
        // have no `ran`, and counted such a run as 0/0).
        let tests = if o["tests"]["ran"] == false || (o["tests"]["ok"] == false && o["tests"]["passed"] == 0 && o["tests"]["failed"] == 0) {
            "no run".to_string()
        } else if o["tests"]["passed"].is_u64() {
            format!("{}/{}", o["tests"]["passed"], o["tests"]["passed"].as_u64().unwrap_or(0) + o["tests"]["failed"].as_u64().unwrap_or(0))
        } else {
            "-".into()
        };
        let pr = match (&r["pr_url"], &r["pr"]) {
            (Value::String(url), pr) => {
                let num = url.rsplit('/').next().unwrap_or("?");
                match pr["state"].as_str() {
                    Some(state) => format!("#{num} {}", state.to_lowercase()),
                    None => format!("#{num}"),
                }
            }
            _ => "-".into(),
        };
        let inputs = r["inputs"]
            .as_object()
            .map(|m| m.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        rows.push(vec![
            r["started"].as_u64().map(utc).unwrap_or_default(),
            r["repo"].as_str().unwrap_or("").to_string(),
            inputs,
            result_cell(r),
            secs(r["duration_ms"].as_u64()),
            turns,
            k(s["peak_context"].as_u64()),
            ratio,
            s["permission_denials"].to_string(),
            format!("{}/{}", s["compactions"], s["feedback_rounds"]),
            wiki_cell(&s["wiki"]),
            s["last_report"]["status"].as_str().unwrap_or("-").to_string(),
            s["last_report"]["deviations"].as_u64().map_or("-".into(), |d| d.to_string()),
            diff,
            tests,
            pr,
        ]);
    }
    let widths: Vec<usize> = (0..header.len())
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let line: Vec<String> = row.iter().zip(&widths).map(|(cell, w)| format!("{cell:<w$}")).collect();
        out.push_str(line.join("  ").trim_end());
        out.push('\n');
        if i == 0 {
            out.push_str(&widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
            out.push('\n');
        }
    }
    let n = shown.len();
    let avg = |f: &dyn Fn(&Value) -> Option<u64>| {
        let v: Vec<u64> = shown.iter().filter_map(|r| f(r)).collect();
        if v.is_empty() { None } else { Some(v.iter().sum::<u64>() / v.len() as u64) }
    };
    let merged = shown.iter().filter(|r| r["pr"]["state"] == "MERGED").count();
    out.push_str(&format!(
        "\n{n} runs, {}, {merged} PRs merged. Average: {}, {} turns, peak context {}, {} permission denials.\n",
        pass_summary(&shown),
        secs(avg(&|r| r["duration_ms"].as_u64())),
        avg(&|r| r["summary"]["turns"].as_u64()).map_or("-".into(), |t| t.to_string()),
        k(avg(&|r| r["summary"]["peak_context"].as_u64())),
        avg(&|r| r["summary"]["permission_denials"].as_u64()).map_or("-".into(), |t| t.to_string()),
    ));
    out
}

/// Fetches the current state of every recorded run's PR with `gh` into `<run>/pr.json`.
/// PRs already merged or closed are skipped unless `all`.
pub fn harvest(root: &Path, all: bool) -> Result<String, String> {
    let mut out = String::new();
    for r in runs(root) {
        let (Some(url), Some(dir)) = (r["pr_url"].as_str(), r["dir"].as_str()) else { continue };
        let done = matches!(r["pr"]["state"].as_str(), Some("MERGED" | "CLOSED"));
        if done && !all {
            continue;
        }
        let o = std::process::Command::new("gh")
            .args([
                "pr", "view", url, "--json",
                "state,createdAt,mergedAt,closedAt,reviewDecision,reviews,comments,commits,additions,deletions,changedFiles,statusCheckRollup",
            ])
            .output()
            .map_err(|e| format!("cannot run gh: {e}"))?;
        if !o.status.success() {
            out.push_str(&format!("{url}: {}\n", String::from_utf8_lossy(&o.stderr).trim()));
            continue;
        }
        let v: Value = serde_json::from_slice(&o.stdout).map_err(|e| format!("{url}: {e}"))?;
        let checks = v["statusCheckRollup"].as_array().map(|a| {
            let state = |c: &Value| c["conclusion"].as_str().or(c["state"].as_str()).unwrap_or("").to_uppercase();
            json!({
                "total": a.len(),
                "success": a.iter().filter(|c| state(c) == "SUCCESS").count(),
                "failure": a.iter().filter(|c| matches!(state(c).as_str(), "FAILURE" | "ERROR" | "TIMED_OUT")).count(),
            })
        });
        let record = json!({
            "url": url,
            "harvested": pipeline::telemetry::now_ms(),
            "state": v["state"],
            "created": v["createdAt"],
            "merged": v["mergedAt"],
            "closed": v["closedAt"],
            "review_decision": v["reviewDecision"],
            "reviews": v["reviews"].as_array().map_or(0, |a| a.len()),
            "comments": v["comments"].as_array().map_or(0, |a| a.len()),
            "commits": v["commits"].as_array().map_or(0, |a| a.len()),
            "additions": v["additions"],
            "deletions": v["deletions"],
            "changed_files": v["changedFiles"],
            "checks": checks,
        });
        fs::write(Path::new(dir).join("pr.json"), serde_json::to_string_pretty(&record).unwrap_or_default())
            .map_err(|e| format!("{dir}: {e}"))?;
        out.push_str(&format!(
            "{url}: {}, {} reviews, {} comments\n",
            v["state"].as_str().unwrap_or("?").to_lowercase(),
            record["reviews"],
            record["comments"]
        ));
    }
    if out.is_empty() {
        out = "no open PRs to harvest\n".into();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn wiki_cell_shows_pruned_entries() {
        assert_eq!(super::wiki_cell(&json!({"queries": 3, "pruned": 2})), "3 (-2)");
        assert_eq!(super::wiki_cell(&json!({"queries": 3, "pruned": 0})), "3");
        assert_eq!(super::wiki_cell(&json!({"queries": 3, "pruned": null})), "3");
        assert_eq!(super::wiki_cell(&json!({"queries": 3})), "3");
        assert_eq!(super::wiki_cell(&json!(null)), "-");
    }

    #[test]
    fn a_gate_stop_is_shown_apart() {
        let pass = json!({"result": "pass"});
        let fail = json!({"result": "fail"});
        let two = json!({"result": "waiting_for_approval", "summary": {"adr": {"drafts": 2}}});
        let three = json!({"result": "waiting_for_approval", "summary": {"adr": {"drafts": 3}}});
        assert_eq!(super::result_cell(&two), "waiting_for_approval (2)");
        assert_eq!(super::result_cell(&pass), "pass");
        assert_eq!(super::result_cell(&fail), "fail");
        assert_eq!(super::pass_summary(&[&pass, &fail]), "1 passed (50%)");
        assert_eq!(super::pass_summary(&[&pass, &fail, &three]), "1 passed (50% of 2 not waiting), 1 waiting for approval (3 drafts)");
        assert_eq!(super::pass_summary(&[&two, &three]), "0 passed, 2 waiting for approval (5 drafts)");
    }

    #[test]
    fn utc_formats_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00");
        assert_eq!(super::utc(1_795_978_681_043), "2026-11-29 18:58");
    }
}
