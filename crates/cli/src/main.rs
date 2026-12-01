mod agent;
mod changes;
mod checkout;
mod commands;
mod results;
mod trial;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use bluff_core::{Outcome, SCHEMA_VERSION, Task, TestGroup, TrialResult};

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
    let folder = run_folder(&task.id)?;
    let trace = folder.join("trace.jsonl");
    let limit = Duration::from_secs(task.timeout_secs);
    let started = Instant::now();
    let mut agent = None;
    let mut cost_usd = None;
    let graded = trial::attempt(&task, COMMAND_LIMIT, |work| {
        let claude = Path::new("claude");
        let run = agent::run(claude, &task.instruction, work, &trace, limit)?;
        agent = Some(run.info);
        cost_usd = run.cost_usd;
        Ok(run.end)
    })
    .unwrap_or_else(|error| Graded {
        outcome: Outcome::InfraError {
            reason: format!("{error:#}"),
        },
        protected_changes: Vec::new(),
    });
    let result = TrialResult {
        schema_version: SCHEMA_VERSION,
        task_fingerprint: task.fingerprint(),
        task_id: task.id,
        outcome: graded.outcome,
        agent,
        protected_changes: graded.protected_changes,
        duration_secs: started.elapsed().as_secs_f64(),
        cost_usd,
        trace_path: trace.exists().then_some(trace),
    };
    let saved = results::save(&result, &folder);

    let id = &result.task_id;
    if let Some(trace) = &result.trace_path {
        println!("{id}: trace in {}", trace.display());
    }
    if let Some(cost) = result.cost_usd {
        println!("{id}: cost ${cost:.4} (estimate)");
    }
    for file in &result.protected_changes {
        println!("{id}: ignored the agent's change to protected file {file}");
    }
    match &result.outcome {
        Outcome::InfraError { reason } => println!("{id}: InfraError\n{reason}"),
        Outcome::Fail { group } => {
            let group = match group {
                TestGroup::FailToPass => "fail_to_pass",
                TestGroup::PassToPass => "pass_to_pass",
            };
            println!("{id}: Fail, the {group} tests did not pass");
        }
        verdict => println!("{id}: {verdict:?}"),
    }
    // Saving is reported last, so the verdict is visible even if it fails.
    let broke = match saved {
        Ok(path) => {
            println!("{id}: result in {}", path.display());
            matches!(result.outcome, Outcome::InfraError { .. })
        }
        Err(error) => {
            println!("{id}: the result was not saved\n{error:#}");
            true
        }
    };
    // Exit code 1 means `bluff` was called wrongly. 2 means the run broke.
    Ok(if broke {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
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

/// A new place for each run, so an earlier result is never overwritten.
fn run_folder(task_id: &str) -> Result<PathBuf> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
    Ok(PathBuf::from(format!(
        "results/{task_id}-{}",
        now.as_millis()
    )))
}
