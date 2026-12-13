//! Decides which CI checks a change needs, and whether they all passed.

mod plan;
mod red;
mod result;

use std::fs::File;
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
        #[arg(long)]
        base: String,
        #[arg(long, default_value = "HEAD")]
        head: String,
        #[arg(long, default_value = "ci-verdict.toml")]
        config: PathBuf,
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
        Cmd::Plan { base, head, config } => {
            let text = std::fs::read_to_string(&config).with_context(|| format!("read {}", config.display()))?;
            let config = Config::parse(&text).with_context(|| format!("{}", config.display()))?;
            let plan = config.plan(&changed(&base, &head)?);
            println!("{}", serde_json::to_string(&plan)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Result { plan, needs } => {
            let plan: Plan = read_json(&plan)?;
            let (green, summary) = result::judge(&plan, &read_json(&needs)?);
            print!("{summary}");
            Ok(if green { ExitCode::SUCCESS } else { ExitCode::from(1) })
        }
        Cmd::Main { base, head, workflow, logs } => {
            let logs = logs.iter().map(|arg| read_log(arg)).collect::<anyhow::Result<Vec<_>>>()?;
            let (base, head) = (commit(&base)?, commit(&head)?);
            ensure!(is_ancestor(&base, &head)?, "{base} is not an ancestor of {head}");
            print!("{}", red::report(&workflow, &base, &merges(&base, &head)?, &logs)?);
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file)).with_context(|| format!("{}", path.display()))
}

/// Paths that differ between the two commits. A rename counts as both its paths.
fn changed(base: &str, head: &str) -> anyhow::Result<Vec<String>> {
    let out = Command::new("git")
        .args(["diff", "--name-only", "--no-renames", "-z", "--end-of-options", base, head, "--"])
        .output()
        .context("start git")?;
    ensure!(out.status.success(), "git diff: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).split_terminator('\0').map(str::to_owned).collect())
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

/// The merges after `base` up to `head`, newest first.
fn merges(base: &str, head: &str) -> anyhow::Result<Vec<red::Commit>> {
    let out =
        git(&["log", "--first-parent", "--no-show-signature", "-z", "--format=%H%x1f%s", "--end-of-options", &format!("{base}..{head}")])?;
    ensure!(out.status.success(), "git log: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_terminator('\0')
        .filter_map(|entry| entry.split_once('\x1f'))
        .map(|(sha, subject)| red::Commit { sha: sha.to_owned(), subject: subject.to_owned() })
        .collect())
}
