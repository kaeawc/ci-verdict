//! Whether the jobs did what the plan asked.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Deserialize;

use crate::Plan;

/// How a job ended: one entry of GitHub's `needs`, whose `outputs` don't matter here.
#[derive(Clone, Debug, Deserialize)]
pub struct Job {
    result: String,
}

impl Job {
    /// In GitHub's words: `success`, `skipped`, `failure` or `cancelled`. Any other is a failure.
    pub fn new(result: impl Into<String>) -> Self {
        Self { result: result.into() }
    }
}

/// Whether a change passed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Verdict {
    /// Every planned check succeeded, and nothing else failed.
    pub green: bool,
    /// What is missing, and what each check did, in Markdown.
    pub summary: String,
}

/// Compares what the jobs did with the plan. A job has the name of its check, and a planned check without one is red.
pub fn judge(plan: &Plan, needs: &BTreeMap<String, Job>) -> Verdict {
    let mut problems = Vec::new();
    let mut rows = String::new();
    for (name, check) in &plan.checks {
        let result = needs.get(name).map_or("missing", |j| j.result.as_str());
        let name = code(name);
        match (check.run, result) {
            (true, "success") | (false, "success" | "skipped") => {}
            (true, "skipped") => problems.push(format!("`{name}` was planned but skipped")),
            (_, "missing") => problems.push(format!("`{name}` is in the plan but not in `needs`")),
            (_, other) => problems.push(format!("`{name}`: {}", escaped(other))),
        }
        let planned = if check.run { "yes" } else { "no" };
        let _ = writeln!(rows, "| `{name}` | {planned} | {} | {} |", escaped(result), escaped(&check.why));
    }
    // Jobs the plan doesn't know, such as the one that made it, must not fail either.
    for (name, job) in needs.iter().filter(|(name, _)| !plan.checks.contains_key(*name)) {
        if job.result != "success" {
            problems.push(format!("`{}`: {}", code(name), escaped(&job.result)));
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
    Verdict { green: problems.is_empty(), summary: out }
}

/// Text that a stranger may have written, on one line and without markup.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in visible(text).chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '|' | '[' | ']' | '`' | '*' | '_' | '\\' | '~' => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    out
}

/// A name between backticks, in a table or not. Nothing but a backtick ends it there, and only `|` can be escaped.
fn code(name: &str) -> String {
    visible(name).replace('`', "'").replace('|', "\\|")
}

/// Without characters that end a line or make it read backwards.
fn visible(text: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().map(|c| if hidden(c) { c.escape_default().to_string() } else { c.to_string() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judge_json(needs: &str) -> (bool, String) {
        let judge = |plan: &Plan, needs: &BTreeMap<String, Job>| (judge(plan, needs).green, judge(plan, needs).summary);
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
        assert!(judge(&serde_json::from_str(nothing).unwrap(), &needs).green);
        assert!(!judge(&serde_json::from_str(r#"{"checks":{}}"#).unwrap(), &BTreeMap::new()).green);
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
