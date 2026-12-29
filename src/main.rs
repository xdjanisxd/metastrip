use clap::Parser;
use metastrip::cli::{execute, Cli};
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = Cli::parse();
    execute(cli)
}
