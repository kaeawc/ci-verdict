//! Whether a required check always reports: on a pull request and on a merge queue entry, whatever
//! the jobs it needs did, and with every other job of the workflow feeding it. Pure: it takes the
//! text of a workflow and answers with one line per problem, or refuses text it cannot judge.
//!
//! The parser is saphyr's, with its defaults kept: aliases are resolved by cloning the anchored
//! node (past a budget of nodes, so a crafted workflow cannot expand without bound), and a mapping
//! with the same key twice is an error. What it leaves as a `BadValue` -- an alias to nothing, a
//! scalar that didn't parse under its tag -- is refused here wherever a judged field holds one.

use std::collections::BTreeSet;

use anyhow::bail;
use saphyr::{LoadableYamlNode, Scalar, Yaml};

/// The problem with an `--outside` entry naming a job `file` doesn't have.
pub(crate) fn outside_problem(file: &str, job: &str) -> String {
    format!("--outside {file}:{job} names a job that {file} doesn't have")
}

/// A job of a workflow, with the fields it was written with.
struct Job<'a> {
    id: String,
    /// The check it posts: its `name:` if set, else its id.
    check: String,
    fields: Vec<(&'a Yaml<'a>, &'a Yaml<'a>)>,
}

/// What a trigger is written with.
enum Event<'a> {
    /// The event, with nothing after it: `pull_request:`.
    Bare,
    /// The event's filters, as a mapping.
    Fields(Vec<(&'a Yaml<'a>, &'a Yaml<'a>)>),
    /// Anything else, which can't be read as filters.
    Other,
}

/// Every way a required check in `text` (the workflow `file`) could fail to report, or report green
/// when a job it needed failed. `required` names the checks and `outside` the jobs of this workflow
/// deliberately left out of a required job's `needs:`.
pub(crate) fn problems(file: &str, text: &str, required: &[String], outside: &[String]) -> anyhow::Result<Vec<String>> {
    let docs = Yaml::load_from_str(text).map_err(|e| anyhow::anyhow!("{file}: can't be read as YAML: {e}"))?;
    if docs.len() != 1 {
        bail!("{file}: can't be read as one workflow: it has {} YAML documents", docs.len());
    }
    let doc = &docs[0];
    if doc.is_badvalue() {
        bail!("{file}: can't be read as YAML: it is empty, or an alias to nothing");
    }
    let top = entries_of(file, doc, "the workflow")?;

    let mut jobs: Vec<Job<'_>> = Vec::new();
    if let Some(jobs_node) = field(&top, "jobs")
        && !is_null(jobs_node)
    {
        for (id_node, job_node) in entries_of(file, jobs_node, "jobs")? {
            let id = key_text(file, id_node, "a job id")?;
            if id.is_empty() {
                bail!("{file}: a job with an empty id can't be read");
            }
            if is_null(job_node) {
                bail!("{file}: job {id} has nothing under it, so it can't be read");
            }
            let fields = entries_of(file, job_node, &format!("job {id}"))?;
            let check = match field(&fields, "name") {
                None => id.clone(),
                Some(name) => match scalar_text(file, name, &format!("job {id}'s name"))? {
                    Some(name) if !name.is_empty() => name,
                    _ => id.clone(),
                },
            };
            jobs.push(Job { id, check, fields });
        }
    }
    let job_ids: BTreeSet<&str> = jobs.iter().map(|job| job.id.as_str()).collect();
    let outside_set: BTreeSet<&str> = outside.iter().map(String::as_str).collect();

    let mut required_names: Vec<&str> = Vec::new();
    for name in required {
        if !required_names.contains(&name.as_str()) {
            required_names.push(name);
        }
    }

    let mut found: Vec<String> = Vec::new();
    let mut posting: Option<&str> = None;
    for job in &jobs {
        if !required_names.contains(&job.check.as_str()) {
            continue;
        }
        posting.get_or_insert(job.check.as_str());
        found.extend(job_problems(file, job, &jobs, &job_ids, &outside_set)?);
    }

    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for job in outside {
        if seen.insert(job.as_str()) && !job_ids.contains(job.as_str()) {
            found.push(outside_problem(file, job));
        }
    }

    if let Some(check) = posting {
        found.extend(trigger_problems(file, &top, check)?);
    }
    Ok(found)
}

/// The problems with one job that posts a required check: its `if:`, its `continue-on-error:`, and
/// the jobs it does or doesn't need.
fn job_problems(
    file: &str,
    job: &Job<'_>,
    jobs: &[Job<'_>],
    job_ids: &BTreeSet<&str>,
    outside_set: &BTreeSet<&str>,
) -> anyhow::Result<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    let needs = match field(&job.fields, "needs") {
        None => Vec::new(),
        Some(node) => name_list(file, node, &format!("job {}'s needs", job.id), false)?,
    };
    let has_needs = !needs.is_empty();
    let if_node = field(&job.fields, "if");
    if has_needs {
        let cond = match if_node {
            None => None,
            Some(node) => scalar_text(file, node, &format!("job {}'s if", job.id))?,
        };
        match cond {
                Some(cond) if always(&cond) => {}
                Some(cond) => found.push(format!(
                    "{file}: job {} posts the required check {} and needs other jobs, but its if: is {cond}: a failed need would skip it, and a skipped check counts as passing. Make it `if: always()`",
                    job.id, job.check
                )),
                None => found.push(format!(
                    "{file}: job {} posts the required check {} and needs other jobs, but its if: is missing: a failed need would skip it, and a skipped check counts as passing. Make it `if: always()`",
                    job.id, job.check
                )),
            }
    } else if let Some(node) = if_node {
        let shown = scalar_text(file, node, &format!("job {}'s if", job.id))?.unwrap_or_default();
        found.push(format!(
            "{file}: job {} posts the required check {}, but its if: ({shown}) can skip it, and a skipped check counts as passing",
            job.id, job.check
        ));
    }
    if let Some(node) = field(&job.fields, "continue-on-error") {
        let is_false = match plain(node) {
            Yaml::Value(Scalar::Boolean(false)) => true,
            Yaml::Value(Scalar::String(s)) => s.trim() == "false",
            _ => false,
        };
        if !is_false {
            let shown = scalar_text(file, node, &format!("job {}'s continue-on-error", job.id))?.unwrap_or_else(|| "(empty)".to_owned());
            found.push(format!(
                "{file}: job {} posts the required check {} with continue-on-error: {shown}: its failure wouldn't fail the run",
                job.id, job.check
            ));
        }
    }
    for need in &needs {
        if need == &job.id {
            found.push(format!(
                "{file}: job {} posts the required check {} but needs itself, so the run never starts and the check never comes",
                job.id, job.check
            ));
        } else if !job_ids.contains(need.as_str()) {
            found.push(format!(
                    "{file}: job {} posts the required check {} but needs {need}, which isn't a job of this workflow, so the run never starts and the check never comes",
                    job.id, job.check
                ));
        }
    }
    for other in jobs {
        if other.id != job.id && !needs.contains(&other.id) && !outside_set.contains(other.id.as_str()) {
            found.push(format!(
                    "{file}: job {} posts the required check {} but doesn't need {}: its failure wouldn't turn the check red. Add it to needs:, or to --outside {file}:{} with a reason",
                    job.id, job.check, other.id, other.id
                ));
        }
    }
    Ok(found)
}

/// How the triggers filter or miss the events a required check must report on.
fn trigger_problems<'a>(file: &str, top: &[(&'a Yaml<'a>, &'a Yaml<'a>)], check: &str) -> anyhow::Result<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    let events = events_of(file, top)?;
    for event in ["pull_request", "merge_group"] {
        let Some((_, config)) = events.iter().find(|(name, _)| name == event) else {
            found.push(format!("{file} posts the required check {check} but doesn't run on {event}: the check never comes"));
            continue;
        };
        let bare: Vec<(&Yaml<'_>, &Yaml<'_>)> = Vec::new();
        let fields: &[(&Yaml<'_>, &Yaml<'_>)] = match config {
            Event::Bare => &bare,
            Event::Fields(fields) => fields,
            Event::Other => bail!("{file}: the {event} trigger isn't a mapping, so it can't be read"),
        };
        for (key_node, value) in fields {
            let key = key_text(file, key_node, "a trigger filter")?;
            match key.as_str() {
                "paths" | "paths-ignore" => found.push(format!(
                    "{file} posts the required check {check} but filters {event} by {key}: on a change outside it the check never comes. Decide in a first step instead"
                )),
                "types" if event == "pull_request" => {
                    let types = name_list(file, value, &format!("{file}'s pull_request types"), true)?;
                    for want in ["opened", "synchronize", "reopened"] {
                        if !types.iter().any(|t| t == want) {
                            found.push(format!("{file} posts the required check {check} but its pull_request types leave out {want}"));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(found)
}

/// The triggers of a workflow: whether it runs on `event`, and written with what.
fn events_of<'a>(file: &str, top: &[(&'a Yaml<'a>, &'a Yaml<'a>)]) -> anyhow::Result<Vec<(String, Event<'a>)>> {
    // YAML 1.1 reads a plain `on:` as the boolean true, YAML 1.2 (saphyr) as the string "on".
    // Either key is the triggers; both at once can't be told apart.
    let mut triggers: Vec<&Yaml<'_>> = Vec::new();
    for (key, value) in top {
        let is_on = match plain(key) {
            Yaml::Value(Scalar::String(s)) => s.as_ref() == "on",
            Yaml::Value(Scalar::Boolean(true)) => true,
            _ => false,
        };
        if is_on {
            triggers.push(value);
        }
    }
    let triggers = match triggers.len() {
        0 => return Ok(Vec::new()),
        1 => triggers[0],
        _ => bail!("{file}: both `on:` and `true:` are its triggers, so it can't be read"),
    };
    let mut events = Vec::new();
    match plain(triggers) {
        Yaml::Value(Scalar::Null) => {}
        Yaml::Sequence(seq) => {
            for item in seq {
                events.push((name(file, item, "a trigger")?, Event::Bare));
            }
        }
        Yaml::Mapping(_) => {
            for (key, value) in entries_of(file, triggers, "on")? {
                let name = key_text(file, key, "a trigger")?;
                let config = match plain(value) {
                    Yaml::Value(Scalar::Null) => Event::Bare,
                    Yaml::Mapping(_) => Event::Fields(entries_of(file, value, &format!("the {name} trigger"))?),
                    Yaml::BadValue | Yaml::Alias(_) | Yaml::Representation(..) => {
                        bail!("{file}: the {name} trigger can't be read")
                    }
                    _ => Event::Other,
                };
                events.push((name, config));
            }
        }
        _ => {
            let name = name(file, triggers, "a trigger")?;
            events.push((name, Event::Bare));
        }
    }
    Ok(events)
}

/// `node` without its tag.
fn plain<'a>(node: &'a Yaml<'a>) -> &'a Yaml<'a> {
    match node {
        Yaml::Tagged(_, inner) => plain(inner),
        _ => node,
    }
}

fn is_null(node: &Yaml<'_>) -> bool {
    matches!(plain(node), Yaml::Value(Scalar::Null))
}

/// The entries of the mapping `node` is, with a merge key's entries brought in under the ones
/// written beside it. `what` names the mapping for a refusal.
fn entries_of<'a>(file: &str, node: &'a Yaml<'a>, what: &str) -> anyhow::Result<Vec<(&'a Yaml<'a>, &'a Yaml<'a>)>> {
    let mapping = match plain(node) {
        Yaml::Mapping(mapping) => mapping,
        Yaml::BadValue => bail!("{file}: {what} can't be read (an alias to nothing, or a value that didn't parse)"),
        Yaml::Alias(_) => bail!("{file}: {what} can't be read (an alias that wasn't resolved)"),
        _ => bail!("{file}: {what} isn't a mapping, so it can't be read"),
    };
    let mut out: Vec<(&Yaml<'_>, &Yaml<'_>)> = Vec::new();
    let mut merges: Vec<&Yaml<'_>> = Vec::new();
    for (key, value) in mapping {
        if matches!(plain(key), Yaml::Value(Scalar::String(s)) if s.as_ref() == "<<") {
            merges.push(value);
        } else {
            out.push((key, value));
        }
    }
    for merge in merges {
        let sources: Vec<&Yaml<'_>> = match plain(merge) {
            Yaml::Mapping(_) => vec![merge],
            Yaml::Sequence(seq) => seq.iter().collect(),
            _ => bail!("{file}: {what}'s merge key isn't a mapping, so it can't be read"),
        };
        for source in sources {
            for (key, value) in entries_of(file, source, what)? {
                if !out.iter().any(|(seen, _)| *seen == key) {
                    out.push((key, value));
                }
            }
        }
    }
    Ok(out)
}

/// The value written under `key` in `entries`, if it is written at all.
fn field<'a>(entries: &[(&'a Yaml<'a>, &'a Yaml<'a>)], key: &str) -> Option<&'a Yaml<'a>> {
    entries.iter().find_map(|(k, v)| if matches!(plain(k), Yaml::Value(Scalar::String(s)) if s.as_ref() == key) { Some(*v) } else { None })
}

/// `node` as the text of a scalar: a string as written, a boolean or number as it reads, and
/// nothing for a null. A mapping or a sequence where one value was expected can't be read.
fn scalar_text(file: &str, node: &Yaml<'_>, what: &str) -> anyhow::Result<Option<String>> {
    match plain(node) {
        Yaml::Value(Scalar::Null) => Ok(None),
        Yaml::Value(Scalar::String(s)) => Ok(Some(s.clone().into_owned())),
        Yaml::Value(Scalar::Boolean(b)) => Ok(Some(b.to_string())),
        Yaml::Value(Scalar::Integer(i)) => Ok(Some(i.to_string())),
        Yaml::Value(Scalar::FloatingPoint(f)) => Ok(Some(f.to_string())),
        Yaml::BadValue | Yaml::Alias(_) | Yaml::Representation(..) => {
            bail!("{file}: {what} can't be read (an alias to nothing, or a value that didn't parse)")
        }
        _ => bail!("{file}: {what} isn't a single value, so it can't be read"),
    }
}

/// The text of a mapping key, which a workflow writes as a name.
fn key_text(file: &str, node: &Yaml<'_>, what: &str) -> anyhow::Result<String> {
    scalar_text(file, node, what)?.ok_or_else(|| anyhow::anyhow!("{file}: {what} is empty, so it can't be read"))
}

/// One name: the scalar `node` itself.
fn name(file: &str, node: &Yaml<'_>, what: &str) -> anyhow::Result<String> {
    match scalar_text(file, node, what)? {
        Some(name) if !name.is_empty() => Ok(name),
        _ => bail!("{file}: {what} is empty, so it can't be read"),
    }
}

/// The names `node` holds: one scalar, or a list of them. An empty `node` is refused unless
/// `empty_ok`, where it reads as no names at all.
fn name_list(file: &str, node: &Yaml<'_>, what: &str, empty_ok: bool) -> anyhow::Result<Vec<String>> {
    match plain(node) {
        Yaml::Value(Scalar::Null) => {
            if empty_ok {
                Ok(Vec::new())
            } else {
                bail!("{file}: {what} is empty, so it can't be read")
            }
        }
        Yaml::Sequence(seq) => {
            let mut names = Vec::new();
            for item in seq {
                names.push(name(file, item, what)?);
            }
            Ok(names)
        }
        _ => Ok(vec![name(file, node, what)?]),
    }
}

/// Whether `cond` is `always()` or `!cancelled()`, with or without the `${{ }}` around it.
fn always(cond: &str) -> bool {
    let cond = cond.trim();
    let cond = cond.strip_prefix("${{").and_then(|cond| cond.strip_suffix("}}")).map_or(cond, str::trim);
    matches!(cond, "always()" | "!cancelled()")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str) -> Vec<String> {
        problems("w.yml", text, &["ci".to_owned()], &[]).expect("a workflow that can be read")
    }

    fn check_outside(text: &str, outside: &[&str]) -> Vec<String> {
        let outside: Vec<String> = outside.iter().map(|s| (*s).to_owned()).collect();
        problems("w.yml", text, &["ci".to_owned()], &outside).expect("a workflow that can be read")
    }

    fn check_required(text: &str, required: &[&str]) -> Vec<String> {
        let required: Vec<String> = required.iter().map(|s| (*s).to_owned()).collect();
        problems("w.yml", text, &required, &[]).expect("a workflow that can be read")
    }

    fn has(found: &[String], part: &str) {
        assert!(found.iter().any(|p| p.contains(part)), "no {part:?} in: {found:?}");
    }

    const GOOD: &str = "\
on:
  pull_request:
  merge_group:
jobs:
  test:
    if: github.event_name == 'pull_request'
    runs-on: x
  ci:
    if: always()
    needs: [test]
    runs-on: x
";

    #[test]
    fn a_required_check_that_always_reports_passes() {
        for text in [
            GOOD,
            // No needs: no `if:` at all.
            "on: [pull_request, merge_group]\njobs:\n  ci:\n    runs-on: x\n",
            // A scalar trigger, and `${{ always() }}`.
            "on: pull_request\njobs:\n  ci:\n    runs-on: x\n",
            // Types kept, with one more; merge_group's types are not judged.
            "on:\n  pull_request:\n    types: [opened, synchronize, reopened, labeled]\n  merge_group:\n    types: [checks_requested]\njobs:\n  x:\n    runs-on: x\n  ci:\n    if: ${{ always() }}\n    needs: x\n    runs-on: x\n",
            // `!cancelled()`, written both ways.
            "on: [pull_request, merge_group]\njobs:\n  test:\n    runs-on: x\n  ci:\n    if: '!cancelled()'\n    needs: test\n    runs-on: x\n",
            "on: [pull_request, merge_group]\njobs:\n  test:\n    runs-on: x\n  ci:\n    if: ${{ !cancelled() }}\n    needs: [test]\n    runs-on: x\n",
            // A workflow that posts no required check is left alone, filtered or not.
            "on:\n  pull_request:\n    paths: [docs/**]\njobs:\n  docs:\n    runs-on: x\n",
        ] {
            // The scalar-trigger case has no merge_group, so it is judged below instead.
            if text.contains("on: pull_request\n") {
                continue;
            }
            assert_eq!(check(text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn triggers_that_filter_or_are_missing_are_named() {
        for (text, part) in [
            ("on:\n  pull_request:\njobs:\n  ci:\n    runs-on: x\n", "doesn't run on merge_group"),
            ("on: pull_request\njobs:\n  ci:\n    runs-on: x\n", "doesn't run on merge_group"),
            ("on:\n  merge_group:\njobs:\n  ci:\n    runs-on: x\n", "doesn't run on pull_request"),
            (
                "on:\n  pull_request:\n    paths:\n      - src/**\n  merge_group:\njobs:\n  ci:\n    runs-on: x\n",
                "filters pull_request by paths",
            ),
            (
                "on:\n  pull_request:\n  merge_group:\n    paths-ignore: [docs/**]\njobs:\n  ci:\n    runs-on: x\n",
                "filters merge_group by paths-ignore",
            ),
            (
                "on:\n  pull_request:\n    types: [opened, reopened]\n  merge_group:\njobs:\n  ci:\n    runs-on: x\n",
                "types leave out synchronize",
            ),
            // A block list of types is read, not taken for none.
            (
                "on:\n  pull_request:\n    types:\n      - opened\n      - synchronize\n  merge_group:\njobs:\n  ci:\n    runs-on: x\n",
                "types leave out reopened",
            ),
            // A job posts the check by its `name:`, not only by its id.
            ("on:\n  pull_request:\njobs:\n  verdict:\n    name: ci\n    runs-on: x\n", "doesn't run on merge_group"),
        ] {
            has(&check(text), part);
        }
        // Types written as a block list, all kept, pass.
        let text = "on:\n  pull_request:\n    types:\n      - opened\n      - synchronize\n      - reopened\n  merge_group:\njobs:\n  ci:\n    runs-on: x\n";
        assert_eq!(check(text), Vec::<String>::new(), "{text}");
    }

    #[test]
    fn an_if_that_can_skip_a_required_job_is_named() {
        for (text, part) in [
            // Needs jobs, and no `if:` at all.
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n    runs-on: x\n  ci:\n    needs: test\n    runs-on: x\n",
                "a failed need would skip it",
            ),
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n    runs-on: x\n  ci:\n    needs: test\n    runs-on: x\n",
                "its if: is missing",
            ),
            // `always()` narrowed by something else.
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  a:\n    runs-on: x\n  ci:\n    if: always() && github.event_name == 'push'\n    needs: [a]\n    runs-on: x\n",
                "its if: is always() && github.event_name == 'push'",
            ),
            // No needs, but an `if:`.
            ("on:\n  pull_request:\n  merge_group:\njobs:\n  ci:\n    if: github.event_name == 'push'\n    runs-on: x\n", "can skip it"),
            // Job keys at a deeper indentation are read.
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n      runs-on: x\n  ci:\n      if: success()\n      needs: [test]\n      runs-on: x\n",
                "its if: is success()",
            ),
            // A job written as a flow mapping is read.
            ("on:\n  pull_request:\n  merge_group:\njobs:\n  ci: {runs-on: x, if: \"github.event_name == 'push'\"}\n", "can skip it"),
            // A boolean `if:` is not `always()`.
            (
                "on: [pull_request, merge_group]\njobs:\n  test:\n    runs-on: x\n  ci:\n    if: true\n    needs: [test]\n    runs-on: x\n",
                "its if: is true",
            ),
        ] {
            has(&check(text), part);
        }
    }

    #[test]
    fn continue_on_error_is_named_unless_it_is_false() {
        for (text, part) in [
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  ci:\n    continue-on-error: true\n    runs-on: x\n",
                "continue-on-error: true",
            ),
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  ci:\n    continue-on-error: 'true'\n    runs-on: x\n",
                "continue-on-error: true",
            ),
            (
                "on:\n  pull_request:\n  merge_group:\njobs:\n  ci:\n    continue-on-error: ${{ github.event_name == 'push' }}\n    runs-on: x\n",
                "continue-on-error:",
            ),
        ] {
            has(&check(text), part);
        }
        // `false` arrives as a boolean, and quoted it arrives as the string "false": both pass.
        for value in ["false", "'false'", "\"false\""] {
            let text = format!("on: [pull_request, merge_group]\njobs:\n  ci:\n    continue-on-error: {value}\n    runs-on: x\n");
            assert_eq!(check(&text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn a_required_job_needs_every_other_job() {
        let missing = "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n    runs-on: x\n  lint:\n    runs-on: x\n  ci:\n    if: always()\n    needs: [test]\n    runs-on: x\n";
        has(&check(missing), "doesn't need lint");
        // Left out, with its `--outside`, it passes.
        assert_eq!(check_outside(missing, &["lint"]), Vec::<String>::new());
        // An `--outside` naming a job there isn't one is itself a problem.
        has(&check_outside(missing, &["ghost"]), "doesn't have");
        has(&check_outside(missing, &["lint", "ghost"]), "--outside w.yml:ghost");
        // Naming a job in `needs:` that there isn't is a problem too.
        let ghost = "on: [pull_request, merge_group]\njobs:\n  ci:\n    if: always()\n    needs: [ghost]\n    runs-on: x\n";
        has(&check(ghost), "needs ghost");
        has(&check(ghost), "isn't a job");
        // A job needing itself reports nothing.
        let selfish = "on: [pull_request, merge_group]\njobs:\n  ci:\n    if: always()\n    needs: [ci]\n    runs-on: x\n";
        has(&check(selfish), "needs itself");
    }

    #[test]
    fn needs_is_read_as_a_scalar_a_flow_list_and_a_block_list() {
        for needs in ["needs: test", "needs: [test]", "needs:\n      - test"] {
            let text = format!(
                "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n    runs-on: x\n  ci:\n    if: always()\n    {needs}\n    runs-on: x\n"
            );
            assert_eq!(check(&text), Vec::<String>::new(), "{text}");
        }
        // A block list that leaves a job out is judged, not taken for unreadable.
        let text = "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n    runs-on: x\n  lint:\n    runs-on: x\n  ci:\n    if: always()\n    needs:\n      - test\n    runs-on: x\n";
        has(&check(text), "doesn't need lint");
    }

    #[test]
    fn quoted_keys_anchors_and_merges_are_read() {
        // Quoted keys, at every level judged.
        let quoted = "\"on\":\n  pull_request:\n  merge_group:\n\"jobs\":\n  \"test\":\n    runs-on: x\n  \"ci\":\n    \"if\": always()\n    \"needs\": [\"test\"]\n    runs-on: x\n";
        assert_eq!(check(quoted), Vec::<String>::new(), "{quoted}");
        // An anchor on the very `if:` the required job uses, aliased from another job.
        let anchored = "on:\n  pull_request:\n  merge_group:\njobs:\n  test:\n    if: &cond success()\n    runs-on: x\n  ci:\n    if: *cond\n    needs: [test]\n    runs-on: x\n";
        has(&check(anchored), "its if: is success()");
        let anchored_ok = anchored.replace("success()", "always()");
        assert_eq!(check(&anchored_ok), Vec::<String>::new(), "{anchored_ok}");
        // A merge key brings the merged job's `if:` and `needs:` with it.
        let merged = "on: [pull_request, merge_group]\njobs:\n  test:\n    runs-on: x\n  ci:\n    <<: &base\n      if: success()\n      needs: [test]\n    runs-on: x\n";
        has(&check(merged), "its if: is success()");
        let merged_ok = merged.replace("success()", "always()");
        assert_eq!(check(&merged_ok), Vec::<String>::new(), "{merged_ok}");
    }

    #[test]
    fn the_triggers_key_may_be_a_boolean_true() {
        // YAML 1.1 reads a plain `on:` as the boolean true; saphyr is YAML 1.2 and reads it as
        // the string "on". Both spellings of the key are the triggers.
        let text = "true:\n  pull_request:\n  merge_group:\njobs:\n  ci:\n    runs-on: x\n";
        assert_eq!(check(text), Vec::<String>::new(), "{text}");
        let text = "true:\n  pull_request:\njobs:\n  ci:\n    runs-on: x\n";
        has(&check(text), "doesn't run on merge_group");
    }

    #[test]
    fn a_workflow_like_this_repositories_ci_reports_no_problem() {
        // This repository's own `ci` shape, with a merge_group trigger added: `ci` needs every
        // other job, under `if: always()`.
        let text = "\
on:
  push:
    branches: [main]
  pull_request:
  merge_group:
jobs:
  scope:
    runs-on: x
  rust:
    needs: scope
    runs-on: x
  policy:
    needs: scope
    runs-on: x
  ci:
    if: always()
    needs: [scope, rust, policy]
    runs-on: x
";
        assert_eq!(check(text), Vec::<String>::new(), "{text}");
        has(&check(&text.replace(", policy]", "]")), "doesn't need policy");
    }

    #[test]
    fn the_required_names_are_the_checks_to_judge() {
        let text = "on:\n  pull_request:\njobs:\n  gate:\n    runs-on: x\n";
        // By default `gate` posts no required check here.
        assert_eq!(check(text), Vec::<String>::new(), "{text}");
        has(&check_required(text, &["ci", "gate"]), "doesn't run on merge_group");
        has(&check_required(text, &["gate"]), "the required check gate");
        // A name given twice judges the job once.
        let found = check_required(text, &["gate", "gate"]);
        assert_eq!(found.iter().filter(|p| p.contains("doesn't run on")).count(), 1, "{found:?}");
    }

    #[test]
    fn what_cannot_be_read_is_refused() {
        for text in [
            // Not YAML at all, in two ways.
            "on: [pull_request\njobs:\n  ci:\n    runs-on: x\n",
            "on:\n\tpull_request:\njobs:\n  ci:\n    runs-on: x\n",
            // Nothing, and two documents.
            "",
            "on: [pull_request]\n---\non: [merge_group]\n",
            // A document that is not a workflow's mapping.
            "just words\n",
            "on: [pull_request, merge_group]\njobs: nope\n",
            // A job that is not a mapping.
            "on: [pull_request, merge_group]\njobs:\n  ci: nope\n",
            // A `needs:` entry that is not a name.
            "on: [pull_request, merge_group]\njobs:\n  ci:\n    if: always()\n    needs: [{x: y}]\n    runs-on: x\n",
            // An empty `needs:`.
            "on: [pull_request, merge_group]\njobs:\n  ci:\n    if: always()\n    needs:\n    runs-on: x\n",
            // An alias to nothing, in a judged field.
            "on: [pull_request, merge_group]\njobs:\n  test:\n    runs-on: x\n  ci:\n    if: *nope\n    needs: [test]\n    runs-on: x\n",
            // The same key twice.
            "on:\n  pull_request:\n  pull_request:\njobs:\n  ci:\n    runs-on: x\n",
        ] {
            assert!(problems("w.yml", text, &["ci".to_owned()], &[]).is_err(), "read as fine: {text:?}");
        }
    }
}
