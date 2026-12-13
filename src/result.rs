//! Whether the jobs did what the plan asked.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Deserialize;

use crate::plan::Plan;

/// One entry of GitHub's `needs`; its `outputs` don't matter here.
#[derive(Deserialize)]
pub(crate) struct Job {
    result: String,
}

/// Green only if every planned check succeeded and nothing else failed. Returns the Markdown
/// summary too.
pub(crate) fn judge(plan: &Plan, needs: &BTreeMap<String, Job>) -> (bool, String) {
    let mut problems = Vec::new();
    let mut rows = String::new();
    for (name, check) in &plan.checks {
        let result = needs.get(name).map_or("missing", |j| j.result.as_str());
        match (check.run, result) {
            (true, "success") | (false, "success" | "skipped") => {}
            (true, "skipped") => problems.push(format!("`{name}` was planned but skipped")),
            (_, "missing") => problems.push(format!("`{name}` is in the plan but not in `needs`")),
            (_, other) => problems.push(format!("`{name}`: {other}")),
        }
        let planned = if check.run { "yes" } else { "no" };
        let _ = writeln!(rows, "| `{name}` | {planned} | {result} | {} |", check.why.replace('|', "\\|"));
    }
    // Jobs the plan doesn't know, such as the one that made it, must not fail either.
    for (name, job) in needs.iter().filter(|(name, _)| !plan.checks.contains_key(*name)) {
        if job.result != "success" {
            problems.push(format!("`{name}`: {}", job.result));
        }
    }
    if plan.checks.is_empty() {
        problems.push("the plan has no checks".into());
    }
    let mut out = format!("## {}\n\n", if problems.is_empty() { "Green" } else { "Red" });
    for p in &problems {
        let _ = writeln!(out, "- {p}");
    }
    if !problems.is_empty() {
        out.push('\n');
    }
    let _ = write!(out, "| Check | Planned | Result | Why |\n| --- | --- | --- | --- |\n{rows}");
    (problems.is_empty(), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judge_json(needs: &str) -> (bool, String) {
        let plan = r#"{"checks":{"deny":{"run":false,"why":"no"},"rust":{"run":true,"why":"a|b changed"}}}"#;
        judge(&serde_json::from_str(plan).unwrap(), &serde_json::from_str(needs).unwrap())
    }

    #[test]
    fn green_needs_every_planned_check() {
        let (green, summary) =
            judge_json(r#"{"rust":{"result":"success","outputs":{}},"deny":{"result":"skipped"},"plan":{"result":"success"}}"#);
        assert!(green, "{summary}");
        assert!(summary.contains("| `rust` | yes | success | a\\|b changed |"), "{summary}");
    }

    #[test]
    fn a_plan_that_needs_nothing_is_green_but_an_empty_one_is_not() {
        let nothing = r#"{"checks":{"rust":{"run":false,"why":"docs only"}}}"#;
        let needs = serde_json::from_str(r#"{"rust":{"result":"skipped"}}"#).unwrap();
        assert!(judge(&serde_json::from_str(nothing).unwrap(), &needs).0);
        assert!(!judge(&serde_json::from_str(r#"{"checks":{}}"#).unwrap(), &BTreeMap::new()).0);
    }

    #[test]
    fn anything_else_is_red_and_says_why() {
        for (needs, says) in [
            (r#"{"rust":{"result":"failure"},"deny":{"result":"skipped"}}"#, "`rust`: failure"),
            (r#"{"rust":{"result":"cancelled"},"deny":{"result":"skipped"}}"#, "`rust`: cancelled"),
            (r#"{"rust":{"result":"skipped"},"deny":{"result":"success"}}"#, "`rust` was planned but skipped"),
            (r#"{"deny":{"result":"success"}}"#, "`rust` is in the plan but not in `needs`"),
            (r#"{"rust":{"result":"success"}}"#, "`deny` is in the plan but not in `needs`"),
            (r#"{"rust":{"result":"success"},"deny":{"result":"failure"}}"#, "`deny`: failure"),
            (r#"{"rust":{"result":"success"},"deny":{"result":"skipped"},"plan":{"result":"failure"}}"#, "`plan`: failure"),
        ] {
            let (green, summary) = judge_json(needs);
            assert!(!green && summary.contains(says), "{needs}: {summary}");
        }
    }
}
