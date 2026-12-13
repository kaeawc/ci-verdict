//! Decides which CI checks a change needs, and whether they all passed.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "ci-verdict", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
