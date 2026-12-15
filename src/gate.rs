//! The one required check, without a plan: what the jobs that ran did, in the script's words. `src/result.rs` judges
//! against a plan, where a planned job that skipped is red; here a skipped job is fine, as it is for a dispatch that ran
//! a subset or a pull-request-only job on main.

use std::fmt::Write;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

/// One entry of GitHub's `toJSON(needs)`, as `result`'s `Job` is in the library: only its result matters here, and
/// this is the command's own copy, so the library's type need not grow a way to read it back.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct NeedsJob {
    #[serde(default)]
    pub(crate) result: String,
}

/// `needs` as a list, in the order the JSON gives them, as the script's `jq` listed them: the map that
/// `serde_json` would collect them into sorts the names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs(pub(crate) Vec<(String, NeedsJob)>);

impl<'de> Deserialize<'de> for Needs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NeedsVisitor;

        impl<'de> Visitor<'de> for NeedsVisitor {
            type Value = Needs;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("GitHub's toJSON(needs), an object of jobs")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Needs, A::Error> {
                let mut needs: Vec<(String, NeedsJob)> = Vec::new();
                while let Some((name, job)) = access.next_entry()? {
                    // A name repeated in the JSON is one job, with the last result, as in `jq`'s object.
                    match needs.iter_mut().find(|(seen, _)| seen == &name) {
                        Some((_, seen)) => *seen = job,
                        None => needs.push((name, job)),
                    }
                }
                Ok(Needs(needs))
            }
        }

        deserializer.deserialize_map(NeedsVisitor)
    }
}

/// The verdict of `gate`, and the head of its summary: the range on a push is added by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) green: bool,
    pub(crate) failed: Vec<String>,
    pub(crate) skipped: Vec<String>,
    /// A `*_dispatch` that ran no job: every entry skipped, or none at all.
    pub(crate) nothing_ran: bool,
    pub(crate) summary: String,
}

/// Red when a job failed or was cancelled, or when a dispatch ran nothing at all. A skipped job is fine, and so is any
/// other result, as the script's was: only `failure` and `cancelled` are red. Jobs are listed in the order `needs`
/// gives them, as the script's `jq` listed them.
pub(crate) fn verdict(needs: &Needs, event: &str, workflow: &str, sha: &str) -> Verdict {
    let needs = &needs.0;
    let failed: Vec<String> =
        needs.iter().filter(|(_, job)| matches!(job.result.as_str(), "failure" | "cancelled")).map(|(name, _)| name.clone()).collect();
    let skipped: Vec<String> = needs.iter().filter(|(_, job)| job.result == "skipped").map(|(name, _)| name.clone()).collect();
    let nothing_ran = event.ends_with("_dispatch") && needs.iter().all(|(_, job)| job.result == "skipped");
    let green = failed.is_empty() && !nothing_ran;
    let stem = workflow.strip_suffix(".yml").unwrap_or(workflow);
    let mut summary = format!("## {}: {} at {}\n", visible(stem), if green { "green" } else { "red" }, visible(&short(sha)));
    if !failed.is_empty() {
        let _ = write!(summary, "\nFailed: {}\n", failed.iter().map(|name| visible(name)).collect::<Vec<_>>().join(" "));
    }
    if !skipped.is_empty() {
        let _ = write!(summary, "\nSkipped: {}\n", skipped.iter().map(|name| visible(name)).collect::<Vec<_>>().join(" "));
    }
    Verdict { green, failed, skipped, nothing_ran, summary }
}

/// The first nine characters, as the script's `${SHA:0:9}` prints them.
pub(crate) fn short(sha: &str) -> String {
    sha.chars().take(9).collect()
}

/// Without characters that could start a line of their own in a summary or on stdout.
fn visible(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judge(needs: &str, event: &str) -> Verdict {
        let needs: Needs = serde_json::from_str(needs).expect("needs");
        verdict(&needs, event, "ci.yml", "1234567890abcdef")
    }

    #[test]
    fn failed_and_cancelled_are_red_and_skipped_is_fine() {
        for (needs, red) in [
            (r#"{"a":{"result":"failure"}}"#, true),
            (r#"{"a":{"result":"cancelled"},"b":{"result":"skipped"}}"#, true),
            (r#"{"a":{"result":"success"},"b":{"result":"skipped"}}"#, false),
            (r#"{"a":{"result":"skipped"}}"#, false),
            (r#"{"a":{"result":"odd"}}"#, false),
            (r"{}", false),
        ] {
            assert_eq!(judge(needs, "push").green, !red, "{needs}");
        }
    }

    #[test]
    fn a_name_twice_is_one_job_with_the_last_result() {
        let v = judge(r#"{"a":{"result":"failure"},"b":{"result":"success"},"a":{"result":"success"}}"#, "push");
        assert!(v.green && v.failed.is_empty(), "{v:?}");
    }

    #[test]
    fn a_dispatch_that_ran_nothing_is_red() {
        for event in ["workflow_dispatch", "repository_dispatch"] {
            assert!(!judge(r#"{"a":{"result":"skipped"}}"#, event).green, "{event}");
            assert!(!judge(r"{}", event).green, "{event}: no entries");
            assert!(judge(r#"{"a":{"result":"skipped"}}"#, event).nothing_ran, "{event}");
        }
        // Something ran, even if it failed: that is red for failing, not for running nothing.
        let ran = judge(r#"{"a":{"result":"failure"}}"#, "workflow_dispatch");
        assert!(!ran.green && !ran.nothing_ran, "{ran:?}");
        let ok = judge(r#"{"a":{"result":"success"},"b":{"result":"skipped"}}"#, "workflow_dispatch");
        assert!(ok.green && !ok.nothing_ran, "{ok:?}");
        // Off a dispatch, all skipped is the usual subset.
        assert!(judge(r#"{"a":{"result":"skipped"}}"#, "push").green);
        assert!(judge(r"{}", "pull_request").green);
    }

    #[test]
    fn the_summary_head_is_the_scripts() {
        let v = judge(r#"{"rust":{"result":"failure"},"deny":{"result":"skipped"},"lint":{"result":"success"}}"#, "push");
        assert_eq!(v.summary, "## ci: red at 123456789\n\nFailed: rust\n\nSkipped: deny\n");
        assert_eq!(judge(r#"{"rust":{"result":"success"}}"#, "push").summary, "## ci: green at 123456789\n");
        assert_eq!(judge(r#"{"rust":{"result":"skipped"}}"#, "push").summary, "## ci: green at 123456789\n\nSkipped: rust\n");
        // A dispatch that ran nothing is red in the head too, with what was skipped in the order given.
        assert_eq!(
            judge(r#"{"b":{"result":"skipped"},"a":{"result":"skipped"}}"#, "workflow_dispatch").summary,
            "## ci: red at 123456789\n\nSkipped: b a\n"
        );
    }

    #[test]
    fn only_a_yml_suffix_is_the_stem() {
        let needs: Needs = serde_json::from_str(r#"{"a":{"result":"success"}}"#).expect("needs");
        assert!(verdict(&needs, "push", "ci.yaml", "abc").summary.starts_with("## ci.yaml: green at abc\n"));
        assert!(verdict(&needs, "push", "ci.yml", "abc").summary.starts_with("## ci: green at abc\n"));
        assert!(verdict(&needs, "push", ".github/workflows/ci.yml", "abc").summary.starts_with("## .github/workflows/ci:"));
    }
}
