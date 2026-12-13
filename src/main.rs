//! Decides which CI checks a change needs, and whether they all passed.

mod plan;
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
