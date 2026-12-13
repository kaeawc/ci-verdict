//! How a merge passed on its pull request, from what `gh pr list` says. Pure: no git, no files.

use serde::Deserialize;

/// One of `gh pr list --json number,mergeCommit,statusCheckRollup`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Pr {
    pub(crate) number: u64,
    merge_commit: Option<Oid>,
    status_check_rollup: Vec<Check>,
}

#[derive(Deserialize)]
struct Oid {
    oid: String,
}

/// A commit status is in the list too, without a name.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    name: Option<String>,
    conclusion: Option<String>,
    started_at: Option<String>,
}

/// What a job did in the last run on a pull request.
#[derive(Debug, PartialEq)]
pub(crate) enum Ran<'a> {
    No,
    /// Its conclusion, when that isn't a pass. Empty if it hadn't finished.
    Ended(&'a str),
    /// When it started.
    Passed(&'a str),
}

/// The pull request that `sha` is the merge of.
pub(crate) fn merged_as<'a>(prs: &'a [Pr], sha: &str) -> Option<&'a Pr> {
    prs.iter().find(|pr| pr.merge_commit.as_ref().is_some_and(|c| c.oid == sha))
}

impl Pr {
    /// `job` is a check's name, or the part before the matrix values: `test` for `test (linux)`. Of several checks, one
    /// that didn't pass counts, or else the one that started first.
    pub(crate) fn ran(&self, job: &str) -> Ran<'_> {
        let named = |c: &&Check, exact: bool| {
            let name = c.name.as_deref().unwrap_or_default();
            if exact { name == job } else { name.strip_prefix(job).is_some_and(|rest| rest.starts_with(" (")) }
        };
        let mut checks: Vec<&Check> = self.status_check_rollup.iter().filter(|c| named(c, true)).collect();
        if checks.is_empty() {
            checks = self.status_check_rollup.iter().filter(|c| named(c, false)).collect();
        }
        if let Some(other) = checks.iter().map(|c| c.conclusion.as_deref().unwrap_or_default()).find(|c| *c != "SUCCESS") {
            return Ran::Ended(other);
        }
        checks.iter().map(|c| c.started_at.as_deref().unwrap_or_default()).min().map_or(Ran::No, Ran::Passed)
    }
}

/// `2026-12-11T00:26:59Z`. git takes any other text for a time too, and reads one it doesn't know as now.
pub(crate) fn is_time(s: &str) -> bool {
    let shape: String = s.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    shape == "0000-00-00T00:00:00Z" && s.starts_with("20")
}

/// `missed` are the merges main got after the job started, newest first: the run can't have had them.
pub(crate) fn passed(job: &str, number: u64, missed: &[String]) -> String {
    if missed.is_empty() {
        return format!("`{job}` passed on pull request {number}, and no merge came between that run and this one");
    }
    let mut names: Vec<String> = missed.iter().take(5).map(|sha| format!("`{}`", &sha[..7.min(sha.len())])).collect();
    if missed.len() > names.len() {
        names.push(format!("{} more", missed.len() - names.len()));
    }
    let merges = if missed.len() == 1 { "merge" } else { "merges" };
    format!("`{job}` passed on pull request {number}, on a main at least {} {merges} older, without {}", missed.len(), names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prs(checks: &str) -> Vec<Pr> {
        let json = format!(
            r#"[{{"number":6,"mergeCommit":null,"statusCheckRollup":[]}},{{"number":7,"mergeCommit":{{"oid":"abc"}},"statusCheckRollup":[{checks}]}}]"#
        );
        serde_json::from_str(&json).expect("gh's form")
    }

    fn check(name: &str, conclusion: &str, time: &str) -> String {
        format!(r#"{{"__typename":"CheckRun","name":"{name}","conclusion":"{conclusion}","startedAt":"{time}","workflowName":"CI"}}"#)
    }

    #[test]
    fn a_merge_is_found_by_its_commit() {
        let all = prs("");
        assert_eq!(merged_as(&all, "abc").map(|pr| pr.number), Some(7));
        assert!(merged_as(&all, "ab").is_none());
        assert!(serde_json::from_str::<Vec<Pr>>(r#"[{"number":7,"mergeCommit":null}]"#).is_err(), "without the checks nothing can be said");
    }

    #[test]
    fn a_job_is_its_check_or_all_of_its_matrix() {
        let status = r#"{"__typename":"StatusContext","context":"test","state":"SUCCESS"}"#;
        let of = |checks: &[&str]| prs(&checks.join(",")).pop().expect("a pull request");
        let (one, two) = (check("test (a)", "SUCCESS", "2026-01-02T00:00:00Z"), check("test (b)", "SUCCESS", "2026-01-01T00:00:00Z"));
        assert_eq!(of(&[status, &check("testing", "SUCCESS", "x")]).ran("test"), Ran::No);
        assert_eq!(of(&[&check("test", "SKIPPED", "x")]).ran("test"), Ran::Ended("SKIPPED"));
        assert_eq!(of(&[&one, &two]).ran("test"), Ran::Passed("2026-01-01T00:00:00Z"));
        assert_eq!(of(&[&one, &check("test (b)", "CANCELLED", "x")]).ran("test"), Ran::Ended("CANCELLED"));
        assert_eq!(of(&[&check("test", "SUCCESS", "x"), &check("test (b)", "FAILURE", "x")]).ran("test"), Ran::Passed("x"));
    }

    #[test]
    fn only_a_full_time_counts() {
        assert!(is_time("2026-12-11T00:26:59Z"));
        for s in ["", "0001-01-01T00:00:00Z", "yesterday", "2026-12-11", "2026-12-11T00:26:59Z --all"] {
            assert!(!is_time(s), "{s}");
        }
    }

    #[test]
    fn the_merges_a_run_missed_are_named() {
        let missed = |n: usize| (0..n).map(|i| format!("{i:040x}")).map(|s| s.chars().rev().collect()).collect::<Vec<String>>();
        assert!(passed("test", 7, &[]).contains("no merge came between"));
        assert!(passed("test", 7, &missed(1)).ends_with("on a main at least 1 merge older, without `0000000`"));
        assert!(
            passed("test", 7, &missed(7))
                .ends_with("at least 7 merges older, without `0000000`, `1000000`, `2000000`, `3000000`, `4000000`, 2 more")
        );
    }
}
