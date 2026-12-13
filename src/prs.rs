//! How a merge passed on its pull request, from what `gh pr list` says. Pure: no git, no files.

use std::collections::BTreeMap;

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
    workflow_name: Option<String>,
    conclusion: Option<String>,
    started_at: Option<String>,
    details_url: Option<String>,
}

impl Check {
    /// `job` is a check's name, or the part before the matrix values: `test` for `test (linux)`.
    fn is(&self, job: &str) -> bool {
        self.name.as_deref().and_then(|name| name.strip_prefix(job)).is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
    }

    /// The id of its run, which grows: `https://github.com/o/r/actions/runs/ID/job/..`.
    fn run(&self) -> u64 {
        let id = self.details_url.as_deref().and_then(|url| url.split_once("/actions/runs/")?.1.split('/').next());
        id.and_then(|id| id.parse().ok()).unwrap_or(0)
    }

    fn result(&self) -> &str {
        self.conclusion.as_deref().unwrap_or_default()
    }

    fn started(&self) -> &str {
        self.started_at.as_deref().unwrap_or_default()
    }
}

/// What a job did in its last run on a pull request.
#[derive(Debug, PartialEq)]
pub(crate) enum Ran<'a> {
    /// Its conclusion, when that isn't a pass. Empty if it hadn't finished.
    Ended(&'a str),
    /// When it started.
    Passed(&'a str),
}

/// A commit on main, and when it was committed.
pub(crate) struct Landed {
    pub(crate) sha: String,
    pub(crate) time: String,
}

/// The pull request that `sha` is the merge of.
pub(crate) fn merged_as<'a>(prs: &'a [Pr], sha: &str) -> Option<&'a Pr> {
    prs.iter().find(|pr| pr.merge_commit.as_ref().is_some_and(|c| c.oid == sha))
}

/// Whether any pull request has a check for `job`.
pub(crate) fn knows(prs: &[Pr], job: &str) -> bool {
    prs.iter().flat_map(|pr| &pr.status_check_rollup).any(|c| c.is(job))
}

impl Pr {
    /// What `job` did, for each workflow that has a job of that name. Of a matrix, a part that didn't pass counts.
    pub(crate) fn ran(&self, job: &str) -> Vec<(&str, Ran<'_>)> {
        let mut workflows: BTreeMap<&str, Vec<&Check>> = BTreeMap::new();
        for check in self.status_check_rollup.iter().filter(|c| c.is(job)) {
            workflows.entry(check.workflow_name.as_deref().unwrap_or_default()).or_default().push(check);
        }
        for checks in workflows.values_mut() {
            let last = checks.iter().map(|c| c.run()).max();
            checks.retain(|c| Some(c.run()) == last);
            if checks.iter().any(|c| c.name.as_deref() == Some(job)) {
                checks.retain(|c| c.name.as_deref() == Some(job));
            }
            // A job that ran again is listed again. One that hasn't finished is the newest, and may have no start.
            checks.sort_by_key(|c| (&c.name, c.result().is_empty(), c.started()));
            checks.reverse();
            checks.dedup_by_key(|c| &c.name);
        }
        workflows.into_iter().map(|(workflow, checks)| (workflow, verdict(&checks))).collect()
    }
}

fn verdict<'a>(checks: &[&'a Check]) -> Ran<'a> {
    match checks.iter().map(|c| c.result()).find(|c| *c != "SUCCESS") {
        Some(other) => Ran::Ended(other),
        // The last to start can have had the newest main.
        None => Ran::Passed(checks.iter().map(|c| c.started()).max().unwrap_or_default()),
    }
}

/// `2026-12-11T00:26:59Z`, which compares as text.
pub(crate) fn is_time(s: &str) -> bool {
    let shape: String = s.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    let within = |at: usize, low: u8, high: u8| s[at..at + 2].parse().is_ok_and(|n: u8| (low..=high).contains(&n));
    shape == "0000-00-00T00:00:00Z"
        && s.starts_with("20")
        && within(5, 1, 12)
        && within(8, 1, 31)
        && within(11, 0, 23)
        && within(14, 0, 59)
        && within(17, 0, 60)
}

/// The merges before `sha` that landed after `started`, so a run that started then can't have had them. `main` is newest
/// first. Only the merge of a pull request in `prs` counts: a rebase merge also leaves commits of its own.
pub(crate) fn missed<'a>(prs: &[Pr], main: &'a [Landed], sha: &str, started: &str) -> Vec<&'a str> {
    let before = main.iter().skip_while(|c| c.sha != sha).skip(1);
    before.filter(|c| c.time.as_str() > started && merged_as(prs, &c.sha).is_some()).map(|c| c.sha.as_str()).collect()
}

/// How old the main was that a passed run used. GitHub tells when the run started, and a rerun keeps the main of the first
/// run, so it can be older than that.
pub(crate) fn age(missed: &[&str]) -> String {
    if missed.is_empty() {
        return "on the main just before this merge, or an older one".to_owned();
    }
    let mut names: Vec<String> = missed.iter().take(5).map(|sha| format!("`{}`", &sha[..7.min(sha.len())])).collect();
    if missed.len() > names.len() {
        names.push(format!("{} more", missed.len() - names.len()));
    }
    let merges = if missed.len() == 1 { "merge" } else { "merges" };
    format!("on a main at least {} {merges} older, without {}", missed.len(), names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prs(checks: &[String]) -> Vec<Pr> {
        let checks = checks.join(",");
        let json = format!(
            r#"[{{"number":6,"mergeCommit":null,"statusCheckRollup":[]}},
                {{"number":7,"mergeCommit":{{"oid":"abc"}},"statusCheckRollup":[{checks}]}}]"#
        );
        serde_json::from_str(&json).expect("gh's form")
    }

    fn check(workflow: &str, name: &str, conclusion: &str, hour: u8) -> String {
        format!(
            r#"{{"__typename":"CheckRun","name":"{name}","conclusion":"{conclusion}","startedAt":"2026-01-01T{hour:02}:00:00Z","workflowName":"{workflow}"}}"#
        )
    }

    fn at(hour: u8) -> String {
        format!("2026-01-01T{hour:02}:00:00Z")
    }

    #[test]
    fn a_merge_is_found_by_its_commit() {
        let all = prs(&[]);
        assert_eq!(merged_as(&all, "abc").map(|pr| pr.number), Some(7));
        assert!(merged_as(&all, "ab").is_none());
        assert!(serde_json::from_str::<Vec<Pr>>(r#"[{"number":7,"mergeCommit":null}]"#).is_err(), "without the checks nothing can be said");
    }

    #[test]
    fn a_job_is_its_check_or_all_of_its_matrix() {
        let status = r#"{"__typename":"StatusContext","context":"test","state":"SUCCESS"}"#.to_owned();
        let all = prs(&[status, check("CI", "testing", "SUCCESS", 1), check("CI", "my / test", "SUCCESS", 1)]);
        assert!(all[1].ran("test").is_empty() && !knows(&all, "test") && knows(&all, "testing"));
        let of = |checks: &[String]| format!("{:?}", prs(checks)[1].ran("test"));
        assert_eq!(of(&[check("CI", "test", "SKIPPED", 1)]), r#"[("CI", Ended("SKIPPED"))]"#);
        assert_eq!(of(&[check("CI", "test", "", 1)]), r#"[("CI", Ended(""))]"#);
        // The main of the last one to start was the newest.
        let (a, b) = (check("CI", "test (a)", "SUCCESS", 2), check("CI", "test (b)", "SUCCESS", 1));
        assert_eq!(of(&[a.clone(), b]), format!(r#"[("CI", Passed("{}"))]"#, at(2)));
        assert_eq!(of(&[a, check("CI", "test (b)", "CANCELLED", 1)]), r#"[("CI", Ended("CANCELLED"))]"#);
    }

    #[test]
    fn the_last_run_counts_and_each_workflow_answers_for_itself() {
        let of = |checks: &[String]| format!("{:?}", prs(checks)[1].ran("web"));
        let (old, new) = (check("CI", "web", "CANCELLED", 1), check("CI", "web", "SUCCESS", 2));
        let passed = format!(r#"("CI", Passed("{}"))"#, at(2));
        assert_eq!(of(&[old.clone(), new.clone()]), format!("[{passed}]"));
        assert_eq!(of(&[new.clone(), old]), format!("[{passed}]"));
        assert_eq!(of(&[new, check("Release", "web", "SKIPPED", 3)]), format!(r#"[{passed}, ("Release", Ended("SKIPPED"))]"#));
    }

    #[test]
    fn a_run_is_judged_whole() {
        let of = |checks: &[String]| format!("{:?}", prs(checks)[1].ran("rust"));
        let in_run = |run: u8, check: String| {
            check.replacen('{', &format!(r#"{{"detailsUrl":"https://github.com/o/r/actions/runs/{run}/job/5","#), 1)
        };
        let passed = format!(r#"[("CI", Passed("{}"))]"#, at(2));
        // The matrix had another name when it was skipped.
        let skipped = in_run(1, check("CI", "rust (${{ matrix.x }})", "SKIPPED", 1));
        let parts = [in_run(2, check("CI", "rust (a)", "SUCCESS", 2)), in_run(2, check("CI", "rust (b)", "SUCCESS", 2))];
        assert_eq!(of(&[skipped, parts[0].clone(), parts[1].clone()]), passed);
        // The job itself, not one that is only named like a part of it.
        assert_eq!(of(&[check("CI", "rust", "SUCCESS", 2), check("CI", "rust (nightly)", "FAILURE", 2)]), passed);
        // Started again, or not yet: nothing is known.
        for start in ["null", r#""""#, r#""0001-01-01T00:00:00Z""#] {
            let queued = format!(r#"{{"name":"rust","workflowName":"CI","conclusion":"","startedAt":{start}}}"#);
            for queued in [queued.clone(), in_run(3, queued)] {
                assert_eq!(of(&[in_run(0, check("CI", "rust", "SUCCESS", 2)), queued]), r#"[("CI", Ended(""))]"#);
            }
        }
    }

    #[test]
    fn only_a_real_time_counts() {
        assert!(is_time("2026-12-11T00:26:59Z"));
        for s in [
            "",
            "0001-01-01T00:00:00Z",
            "yesterday",
            "2026-12-11",
            "2026-12-11T00:26:59Z --all",
            "2026-99-99T99:99:99Z",
            "2026-12-00T00:00:00Z",
        ] {
            assert!(!is_time(s), "{s}");
        }
    }

    #[test]
    fn only_other_merges_after_the_start_were_missed() {
        let pr = |sha: &str| format!(r#"{{"number":1,"mergeCommit":{{"oid":"{sha}"}},"statusCheckRollup":[]}}"#);
        let all: Vec<Pr> = serde_json::from_str(&format!("[{},{},{},{}]", pr("e"), pr("d"), pr("b"), pr("a"))).expect("json");
        // `c` is a commit that a rebase merge left before `d`.
        let main: Vec<Landed> = [("e", 5), ("d", 4), ("c", 4), ("b", 3), ("a", 1)]
            .iter()
            .map(|(sha, h)| Landed { sha: (*sha).to_owned(), time: at(*h) })
            .collect();
        assert_eq!(missed(&all, &main, "e", &at(2)), ["d", "b"]);
        assert_eq!(missed(&all, &main, "d", &at(2)), ["b"], "not its own commits, nor what came after");
        assert_eq!(missed(&all, &main, "b", &at(1)), [""; 0]);
    }

    #[test]
    fn an_age_names_the_merges_and_never_claims_the_newest_main() {
        let shas: Vec<String> = (0..7).map(|i| format!("{i}").repeat(40)).collect();
        let shas: Vec<&str> = shas.iter().map(String::as_str).collect();
        assert!(age(&[]).ends_with("or an older one"));
        assert_eq!(age(&shas[..1]), "on a main at least 1 merge older, without `0000000`");
        assert_eq!(age(&shas), "on a main at least 7 merges older, without `0000000`, `1111111`, `2222222`, `3333333`, `4444444`, 2 more");
    }
}
