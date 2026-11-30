mod agent;
mod changes;
mod checkout;
mod commands;
mod trial;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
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
    let trace = trace_path(&task.id)?;
    let limit = Duration::from_secs(task.timeout_secs);
    let mut cost_usd = None;
    let graded = trial::attempt(&task, COMMAND_LIMIT, |work| {
        let claude = Path::new("claude");
        let run = agent::run(claude, &task.instruction, work, &trace, limit)?;
        cost_usd = run.cost_usd;
        Ok(run.end)
    })
    .unwrap_or_else(|error| Graded {
        outcome: Outcome::InfraError {
            reason: format!("{error:#}"),
        },
        protected_changes: Vec::new(),
    });
    if trace.exists() {
        println!("{}: trace in {}", task.id, trace.display());
    }
    if let Some(cost) = cost_usd {
        println!("{}: cost ${cost:.4} (estimate)", task.id);
    }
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
    let task: Task =
        toml::from_str(&text).with_context(|| format!("invalid task file {}", path.display()))?;
    // The id becomes part of a folder name.
    ensure!(
        !task.id.is_empty()
            && task
                .id
                .chars()
                .all(|c| c.is_alphanumeric() || "-_".contains(c)),
        "task id may use only letters, digits, `-` and `_`"
    );
    Ok(task)
}

/// A new place for each run, so an earlier trace is never overwritten.
fn trace_path(task_id: &str) -> Result<PathBuf> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
    Ok(PathBuf::from(format!(
        "results/{task_id}-{}/trace.jsonl",
        now.as_millis()
    )))
}
