mod cli;
mod report;
mod scan;
mod targets;

use anyhow::Result;
use clap::Parser;

use cli::{Cli, Command};

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Scan { verbose } => {
            let targets = targets::default_targets();
            let results: Vec<_> = targets
                .iter()
                .map(|target| (target, scan::scan_target(target)))
                .collect();
            report::print_report(&results, verbose)?;
        }
    }

    Ok(())
}
