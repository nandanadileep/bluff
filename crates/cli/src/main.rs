mod changes;
mod checkout;
mod commands;
mod trial;

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bluff_core::{Outcome, Task};

use trial::Graded;

/// The limit for each setup or test command.
const COMMAND_LIMIT: Duration = Duration::from_secs(600);

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [command, path] = args.as_slice() else {
        bail!("usage: bluff run <task.toml>");
    };
    if command != "run" {
        bail!("unknown command `{command}`, usage: bluff run <task.toml>");
    }

    let task = load_task(Path::new(path))?;
    commands::catch_interrupts()?;
    // There is no agent yet, so nothing changes the code.
    let graded = trial::attempt(&task, COMMAND_LIMIT, |_| {}).unwrap_or_else(|error| Graded {
        outcome: Outcome::InfraError {
            reason: format!("{error:#}"),
        },
        protected_changes: Vec::new(),
    });
    for file in &graded.protected_changes {
        println!(
            "{}: ignored the agent's change to protected file {file}",
            task.id
        );
    }
    Ok(match graded.outcome {
        Outcome::InfraError { reason } => {
            println!("{}: InfraError\n{reason}", task.id);
            // Exit code 1 means `bluff` was called wrongly. 2 means the run broke.
            ExitCode::from(2)
        }
        verdict => {
            println!("{}: {verdict:?}", task.id);
            ExitCode::SUCCESS
        }
    })
}

fn load_task(path: &Path) -> Result<Task> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read task file {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("invalid task file {}", path.display()))
}
