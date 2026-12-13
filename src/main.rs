//! Decides which CI checks a change needs, and whether they all passed.

mod plan;
mod prs;
mod red;
mod result;

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, ensure};
use clap::{Parser, Subcommand};

use plan::{Config, Plan};

#[derive(Parser)]
#[command(name = "ci-verdict", version, about, after_help = "Exit codes: 0 planned or green, 1 red, 2 can't decide.")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the checks a change needs, each with the reason, as one line of JSON.
    Plan {
        /// The commit the change is compared with.
        #[arg(long, required_unless_present = "all", conflicts_with = "all")]
        base: Option<String>,
        /// Defaults to HEAD.
        #[arg(long, conflicts_with = "all")]
        head: Option<String>,
        /// Run every check, without looking at git.
        #[arg(long)]
        all: bool,
        #[arg(long, default_value = "ci-verdict.toml")]
        config: PathBuf,
        /// Print `NAME=true` or `NAME=false`, and append it to the file `$GITHUB_OUTPUT` names; the reason goes to stderr.
        #[arg(long, value_name = "NAME")]
        check: Option<String>,
    },
    /// Compare the plan with what the jobs did, and print a summary.
    Result {
        /// The output of `plan`, in a file.
        #[arg(long)]
        plan: PathBuf,
        /// GitHub's `toJSON(needs)`, in a file.
        #[arg(long)]
        needs: PathBuf,
    },
    /// From a red run on main, print the merges it covers and the command that reruns each failed test.
    Main {
        /// The last commit that was green.
        #[arg(long)]
        base: String,
        #[arg(long, default_value = "HEAD")]
        head: String,
        #[arg(long, default_value = "ci.yml")]
        workflow: String,
        /// The log of one failed job, as JOB=FILE. JOB is the workflow's `job` input.
        #[arg(long = "log", value_name = "JOB=FILE", required = true)]
        logs: Vec<String>,
        /// What `gh pr list --state merged --json number,mergeCommit,statusCheckRollup` printed, in a file: says how each
        /// merge passed on its pull request.
        #[arg(long, value_name = "FILE")]
        prs: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("ci-verdict: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(command: Cmd) -> anyhow::Result<ExitCode> {
    match command {
        Cmd::Plan { base, head, all, config, check } => {
            let path = config;
            let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
            let config = Config::parse(&text).with_context(|| format!("{}", path.display()))?;
            if check.is_some() {
                // A name becomes an output's name, and a quoted TOML key can hold a newline or `=`.
                if let Some(name) = config.names().find(|n| !output_name(n)) {
                    anyhow::bail!("check `{}` can't be an output name: use only letters, digits, `_` and `-`", escaped(name));
                }
            }
            let plan = if all {
                config.all("--all was given")
            } else {
                let base = base.context("give --base or --all")?;
                let head = head.as_deref().unwrap_or("HEAD");
                let changed = changed(&base, head, &[])?;
                let own = in_work_tree(&path)?;
                // A submodule or a linked directory changes under its own name, not the config's.
                let is_own = |p: &String| own.iter().any(|own| own.starts_with(p));
                if config.strict {
                    let uncovered = |paths: Vec<String>| paths.into_iter().filter(|p| !config.covers(p) && !is_own(p)).collect::<Vec<_>>();
                    // A change to the config can take the rule of a file that didn't change.
                    if changed.iter().any(is_own) {
                        all_covered(&uncovered(files(head)?))?;
                    } else if !uncovered(changed.clone()).is_empty() {
                        // A file that is gone needs no rule, so it only runs everything.
                        all_covered(&uncovered(self::changed(&base, head, &["--diff-filter=d"])?))?;
                    }
                }
                // A change that narrows the config must not be judged by the narrowed one.
                match changed.iter().find(|p| is_own(p)) {
                    Some(p) => config.all(&format!("{p} changed, and it decides the plan, so everything runs")),
                    None => config.plan(&changed),
                }
            };
            match check {
                None => println!("{}", serde_json::to_string(&plan)?),
                Some(name) => {
                    let Some(c) = plan.checks.get(&name) else {
                        let names: Vec<&str> = plan.checks.keys().map(String::as_str).collect();
                        anyhow::bail!("no check `{}` in the config; the checks are: {}", escaped(&name), names.join(", "));
                    };
                    let line = format!("{name}={}\n", c.run);
                    if let Some(file) = std::env::var_os("GITHUB_OUTPUT").filter(|f| !f.is_empty()) {
                        // What an earlier command left without a newline would swallow the answer.
                        let open_line = std::fs::read(&file).is_ok_and(|b| b.last().is_some_and(|last| *last != b'\n'));
                        let text = if open_line { format!("\n{line}") } else { line.clone() };
                        let out = std::fs::OpenOptions::new().append(true).create(true).open(&file);
                        out.and_then(|mut f| f.write_all(text.as_bytes()))
                            .with_context(|| format!("append to {}", Path::new(&file).display()))?;
                    }
                    print!("{line}");
                    eprintln!("ci-verdict: {name}: {}", escaped(&c.why));
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Result { plan, needs } => {
            let plan: Plan = read_json(&plan)?;
            let (green, summary) = result::judge(&plan, &read_json(&needs)?);
            print!("{summary}");
            Ok(if green { ExitCode::SUCCESS } else { ExitCode::from(1) })
        }
        Cmd::Main { base, head, workflow, logs, prs } => {
            let logs = logs.iter().map(|arg| read_log(arg)).collect::<anyhow::Result<Vec<_>>>()?;
            let (base, head) = (commit(&base)?, commit(&head)?);
            ensure!(is_ancestor(&base, &head)?, "{base} is not an ancestor of {head}");
            let mut merges = merges(&base, &head)?;
            let failed =
                logs.iter().flat_map(|log| red::failed_functions(&log.text)).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
            // Only a help: the report stands without it.
            let changes = changed_functions(&base, &head, &failed).unwrap_or_else(|e| {
                eprintln!("ci-verdict: can't tell which merge added a failed test: {e:#}");
                red::Changes::new()
            });
            for merge in &mut merges {
                let names = red::added(&changes, &failed, &merge.sha);
                if !names.is_empty() {
                    let what = if names.len() == 1 { "the name of a failed test" } else { "the names of failed tests" };
                    merge.notes.push(format!("adds {}, {what}", red::functions(&names)));
                }
            }
            if let Some(file) = prs {
                let prs: Vec<prs::Pr> = read_json(&file)?;
                how_they_passed(&prs, &mut merges, &head, &logs, &changes).with_context(|| format!("{}", file.display()))?;
            }
            print!("{}", red::report(&workflow, &base, &merges, &logs)?);
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Whether GitHub takes `name` as the name of a step's output.
fn output_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Text that can't give the GitHub runner a command: control characters are written out, so a path can't start a new
/// line (`::cmd::`), and so is the older `##[cmd]`, which counts anywhere in a line.
fn escaped(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect();
    text.replace("##[", "##\\[")
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file)).with_context(|| format!("{}", path.display()))
}

/// Paths that differ between the two commits. A rename counts as both its paths, and a submodule counts even if
/// `.gitmodules` says to ignore it.
fn changed(base: &str, head: &str, more: &[&str]) -> anyhow::Result<Vec<String>> {
    let out = Command::new("git")
        .args(["diff", "--name-only", "--no-renames", "--no-relative", "--ignore-submodules=none", "-z"])
        .args(more)
        .args(["--end-of-options", base, head, "--"])
        .output()
        .context("start git")?;
    ensure!(out.status.success(), "git diff: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(paths(&out.stdout))
}

/// Every file of a commit.
fn files(commit: &str) -> anyhow::Result<Vec<String>> {
    let out = git(&["ls-tree", "-r", "--full-tree", "--name-only", "-z", "--end-of-options", commit])?;
    ensure!(out.status.success(), "git ls-tree: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(paths(&out.stdout))
}

fn paths(nul_separated: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(nul_separated).split_terminator('\0').map(str::to_owned).collect()
}

/// An error that names the files a strict config has no rule for, if there are any.
fn all_covered(uncovered: &[String]) -> anyhow::Result<()> {
    const SHOWN: usize = 100;
    // The dash keeps a path from being the first thing on a line, where GitHub would look for a command.
    let mut list = String::new();
    for path in uncovered.iter().take(SHOWN) {
        list += &format!("\n- {}", escaped(path));
    }
    if uncovered.len() > SHOWN {
        list += &format!("\nand {} more", uncovered.len() - SHOWN);
    }
    let n = match uncovered.len() {
        0 => return Ok(()),
        1 => "1 file has".to_owned(),
        n => format!("{n} files have"),
    };
    anyhow::bail!("the config is strict and {n} no rule; add a pattern to a check's `paths`, `full` or `nothing`:{list}")
}

/// `file` as `changed` would name it: as given, with its directory resolved, and what it points to if it's a link. Empty
/// when it isn't in the work tree: elsewhere, a pipe, or a repository without one.
fn in_work_tree(file: &Path) -> anyhow::Result<Vec<PathBuf>> {
    if git(&["rev-parse", "--is-inside-work-tree"])?.stdout == b"false\n" {
        return Ok(Vec::new());
    }
    let out = git(&["rev-parse", "--show-toplevel"])?;
    ensure!(out.status.success(), "git rev-parse: {}", String::from_utf8_lossy(&out.stderr).trim());
    let root = Path::new(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n')).canonicalize().context("resolve the work tree")?;
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let resolved = dir.canonicalize().map(|dir| dir.join(file.file_name().unwrap_or_default()));
    // On Linux a pipe resolves to a path that doesn't exist.
    let names = [std::path::absolute(file), resolved, file.canonicalize()];
    Ok(names.into_iter().flatten().filter_map(|p| p.strip_prefix(&root).ok().map(Path::to_owned)).collect())
}

/// `JOB=FILE`, with the file read.
fn read_log(arg: &str) -> anyhow::Result<red::Log> {
    let (job, file) = arg
        .split_once('=')
        .filter(|(job, file)| !job.is_empty() && !file.is_empty())
        .with_context(|| format!("--log {arg}: expected JOB=FILE"))?;
    let text = std::fs::read_to_string(file).with_context(|| format!("read {file}"))?;
    Ok(red::Log { job: job.to_owned(), file: file.to_owned(), text })
}

fn git(args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new("git").args(args).output().context("start git")
}

/// The full id of a commit.
fn commit(rev: &str) -> anyhow::Result<String> {
    let out = git(&["rev-parse", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")])?;
    ensure!(out.status.success(), "unknown commit {rev}");
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn is_ancestor(base: &str, head: &str) -> anyhow::Result<bool> {
    let out = git(&["merge-base", "--is-ancestor", base, head])?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!("git merge-base: {}", String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// Notes on each merge what the failed jobs did on its pull request.
fn how_they_passed(
    prs: &[prs::Pr],
    merges: &mut [red::Commit],
    head: &str,
    logs: &[red::Log],
    changes: &red::Changes,
) -> anyhow::Result<()> {
    for log in logs {
        ensure!(prs::knows(prs, &log.job), "no pull request has a check named `{}`", escaped(&log.job));
    }
    ensure!(merges.iter().any(|m| prs::merged_as(prs, &m.sha).is_some()), "no pull request is in the range, so list more of them");
    let mut oldest: Option<&str> = None;
    for pr in merges.iter().filter_map(|m| prs::merged_as(prs, &m.sha)) {
        for (_, ran) in logs.iter().flat_map(|log| pr.ran(&log.job)) {
            if let prs::Ran::Passed(started) = ran {
                ensure!(prs::is_time(started), "pull request {}: a check that passed has no start time", pr.number);
                oldest = Some(oldest.map_or(started, |o| o.min(started)));
            }
        }
    }
    let main = oldest.map(|time| landed(head, time)).transpose()?.unwrap_or_default();
    let failed: Vec<Vec<String>> = logs.iter().map(|log| red::failed_functions(&log.text)).collect();
    let order: Vec<String> = merges.iter().map(|m| m.sha.clone()).collect();
    for (at, merge) in merges.iter_mut().enumerate() {
        let Some(pr) = prs::merged_as(prs, &merge.sha) else {
            merge.notes.push("not the merge of a pull request in the list".to_owned());
            continue;
        };
        for (log, failed) in logs.iter().zip(&failed) {
            let ran = pr.ran(&log.job);
            if ran.is_empty() {
                merge.notes.push(format!("pull request {} has no check named `{}`", pr.number, log.job));
            }
            let several = ran.len() > 1;
            for (workflow, ran) in ran {
                let job = if several { format!("`{}` of {}", log.job, escaped(workflow)) } else { format!("`{}`", log.job) };
                let what = match ran {
                    prs::Ran::Ended("") => "hadn't finished".to_owned(),
                    prs::Ran::Ended(how) => format!("didn't pass ({})", escaped(&how.to_lowercase())),
                    prs::Ran::Passed(started) => {
                        let missed = prs::missed(prs, &main, &merge.sha, started);
                        let mut what = format!("passed {}", prs::age(&missed));
                        // The merges that its run was too early for, newest first.
                        for sha in order[..at].iter().map(String::as_str).chain(missed) {
                            let names = red::added_only(changes, failed, sha);
                            if !names.is_empty() {
                                what += &format!(", before `{}` added {}", red::short(sha), red::functions(&names));
                            }
                        }
                        what
                    }
                };
                merge.notes.push(format!("on pull request {}, {job} {what}", pr.number));
            }
        }
    }
    Ok(())
}

/// How the merges after `base` up to `head` changed the functions in `names`.
fn changed_functions(base: &str, head: &str, names: &[String]) -> anyhow::Result<red::Changes> {
    if names.is_empty() {
        return Ok(red::Changes::new());
    }
    let out = Command::new("git")
        .args(["log", "--first-parent", "--diff-merges=first-parent", "--no-show-signature", "--format=commit %H"])
        .args(["--unified=0", "--no-ext-diff", "--no-textconv", "--no-color", "--no-relative", "-O/dev/null"])
        // Not the names: git refuses a pattern with a few thousand of them.
        .args(["--extended-regexp", "-Gfn +[A-Za-z0-9_]", "--end-of-options", &format!("{base}..{head}"), "--", ":(top)*.rs"])
        // In a partial clone, do without rather than use the network.
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .context("start git")?;
    ensure!(out.status.success(), "git log: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(red::changes(&String::from_utf8_lossy(&out.stdout), &names.iter().cloned().collect()))
}

/// The commits on main up to `head` that landed after `time`, newest first.
fn landed(head: &str, time: &str) -> anyhow::Result<Vec<prs::Landed>> {
    let out = Command::new("git")
        .args(["log", "--first-parent", "--no-show-signature", "--date=format-local:%Y-%m-%dT%H:%M:%SZ", "--format=%H %cd"])
        .args([&format!("--after={time}"), "--end-of-options", head])
        .env("TZ", "UTC")
        .output()
        .context("start git")?;
    ensure!(out.status.success(), "git log: {}", String::from_utf8_lossy(&out.stderr).trim());
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(sha, time)| prs::Landed { sha: sha.to_owned(), time: time.to_owned() })
        .collect())
}

/// The merges after `base` up to `head`, newest first.
fn merges(base: &str, head: &str) -> anyhow::Result<Vec<red::Commit>> {
    let out =
        git(&["log", "--first-parent", "--no-show-signature", "-z", "--format=%H%x1f%s", "--end-of-options", &format!("{base}..{head}")])?;
    ensure!(out.status.success(), "git log: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_terminator('\0')
        .filter_map(|entry| entry.split_once('\x1f'))
        .map(|(sha, subject)| red::Commit { sha: sha.to_owned(), subject: subject.to_owned(), notes: Vec::new() })
        .collect())
}
