//! The `run` and `compare` commands: run tasks under one or two configs, save
//! each run, and print what happened.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use bluff_core::{Config, Outcome, SCHEMA_VERSION, Task, TestGroup, TrialResult, hash_hex};

use crate::args::{Args, CompareArgs};
use crate::checkout::Busy;
use crate::envcache::EnvCache;
use crate::trial::{Graded, Session, Timing};
use crate::{agent, awake, batch, load, shell, summary, trial};

/// `bluff run`: one task under one config.
pub fn run(args: &Args) -> Result<ExitCode> {
    let mut config = match &args.config {
        Some(path) => load::config(path)?,
        None => Config::default(),
    };
    if let Some(model) = &args.model {
        config.model = model.clone();
        config.check().context("invalid --model")?;
    }
    let limit = shell::command_limit(args.command_limit_secs);
    let tasks = load::tasks(&args.task, false)?;
    execute(&tasks, &[config], args.trials, args.max_usd, limit)
}

/// `bluff compare`: one task, or a folder of them, under two configs.
pub fn compare(args: &CompareArgs) -> Result<ExitCode> {
    let first = load::config(&args.first)?;
    let second = load::config(&args.second)?;
    // The id names each config's folder.
    ensure!(
        first.id != second.id,
        "the two configs must have different ids, both are `{}`",
        first.id
    );
    let limit = shell::command_limit(args.command_limit_secs);
    let tasks = select(load::tasks(&args.task, true)?, &args.only)
        .with_context(|| format!("in {}", args.task.display()))?;
    execute(&tasks, &[first, second], args.trials, args.max_usd, limit)
}

/// The tasks whose ids are in `only`, or every task when `only` is empty.
pub fn select(mut tasks: Vec<Task>, only: &[String]) -> Result<Vec<Task>> {
    if let Some(missing) = only
        .iter()
        .find(|id| !tasks.iter().any(|task| &task.id == *id))
    {
        bail!("the study names task `{missing}`, which is not there");
    }
    if !only.is_empty() {
        tasks.retain(|task| only.contains(&task.id));
    }
    Ok(tasks)
}

/// Starts the batches. Exit code 1 means `bluff` was called wrongly, 2 that the
/// batch broke, 3 that it stopped at the spending limit and 130 that Ctrl+C
/// stopped it.
fn execute(
    tasks: &[Task],
    configs: &[Config],
    trials: usize,
    max_usd: Option<f64>,
    command_limit: Duration,
) -> Result<ExitCode> {
    awake::keep_awake();
    shell::catch_interrupts()?;
    Ok(
        match batches(tasks, configs, trials, max_usd, command_limit) {
            Ok(code) => code,
            Err(error) => {
                println!("{}: {error:#}", label(tasks));
                ExitCode::from(2)
            }
        },
    )
}

/// What starts a line of output: the task's id, or `bluff` for several tasks.
fn label(tasks: &[Task]) -> &str {
    match tasks {
        [task] => &task.id,
        _ => "bluff",
    }
}

/// Runs every task under each config until every pair has `trials` results. The
/// runs take turns, so that each round covers every task and config before any
/// of them gets another run.
fn batches(
    tasks: &[Task],
    configs: &[Config],
    trials: usize,
    max_usd: Option<f64>,
    command_limit: Duration,
) -> Result<ExitCode> {
    let claude = Path::new("claude");
    // Each config can be a different agent, with its own version.
    let versions: Vec<String> = configs
        .iter()
        .map(|config| agent::version_for(claude, config))
        .collect::<Result<_>>()?;
    for config in configs.iter().filter(|config| {
        config
            .custom_agent
            .as_ref()
            .is_some_and(|custom| custom.container.is_none())
    }) {
        println!(
            "{}: NOT SANDBOXED. `{}` is a custom agent: it runs directly on this machine, \
             with your files, your environment and the network.",
            config.id,
            config
                .custom_agent
                .as_ref()
                .map_or("", |custom| &custom.command[0]),
        );
    }
    let plan = Plan::new(tasks, configs, command_limit, &versions);
    for (index, folder) in plan.folders.iter().enumerate() {
        println!(
            "{}: batch in {}",
            tasks[index / configs.len()].id,
            folder.display()
        );
    }
    let Plan {
        task_fingerprints,
        runner_fingerprints,
        folders,
    } = plan;
    let id = label(tasks);
    if let Some(max_usd) = max_usd {
        println!(
            "{id}: spending limit ${max_usd} for this command, checked between runs. One Claude \
             Code run stops itself at ${:.2}",
            agent::MAX_RUN_USD
        );
        if configs.iter().any(|config| config.custom_agent.is_some()) {
            println!(
                "{id}: bluff cannot see what a custom agent spends or stop it, so each of its \
                 runs counts as ${:.2}, whatever it really costs",
                agent::MAX_RUN_USD
            );
        }
    }
    let limit = max_usd.map(|max_usd| batch::Limit {
        max_usd,
        unknown_run_usd: agent::MAX_RUN_USD,
    });

    let folder_paths: Vec<&Path> = folders.iter().map(PathBuf::as_path).collect();
    // Each task's baseline check runs once in this command, not once per run,
    // and its built environments are kept for the runs after the first.
    let cache = EnvCache::in_home()?;
    let mut sessions: Vec<Session> = tasks
        .iter()
        .map(|_| Session::with_cache(cache.clone()))
        .collect();
    let report = batch::run_many(&folder_paths, trials, limit, |index, run| {
        let (task, config) = (index / configs.len(), index % configs.len());
        let result = one_run(
            &tasks[task],
            &configs[config],
            Fingerprints {
                task: &task_fingerprints[task],
                runner: &runner_fingerprints[config],
            },
            command_limit,
            claude,
            &mut sessions[task],
            run,
        )?;
        // The folder is named after the agent's version. A run that says otherwise
        // started after an update, and must not be counted in this folder.
        if let Some(agent) = result.as_ref().and_then(|result| result.agent.as_ref()) {
            let expected = agent::reported_version(&configs[config], &versions[config]);
            ensure!(
                agent.version == expected,
                "the agent reported version {} but the version command said {expected}",
                agent.version
            );
        }
        Ok(result)
    })?;

    for (folder, results) in folders.iter().zip(&report.results) {
        println!(
            "{id}: {} of {trials} runs saved in {}",
            results.len(),
            folder.display()
        );
    }
    if let Some(max_usd) = max_usd {
        println!(
            "{id}: spent about ${:.4} of ${max_usd} (estimates, and a run of unknown cost \
             counts as ${:.2})",
            report.spent_usd,
            agent::MAX_RUN_USD
        );
    }
    if report.interrupted {
        println!("{id}: interrupted, run the same command to continue");
        return Ok(ExitCode::from(130));
    }
    if report.broken {
        println!(
            "{id}: stopped after {} infra errors in a row: the setup is broken, not the agent. \
             These runs count as done, so after fixing the problem delete their run folders \
             and run the command again",
            batch::MAX_INFRA_ERRORS
        );
        return Ok(ExitCode::from(2));
    }
    if report.out_of_budget {
        println!("{id}: stopped at the spending limit, run the command again to continue");
        return Ok(ExitCode::from(3));
    }
    // Only a finished comparison is printed: looking at half-done batches and
    // stopping when the gap looks good would make the p-value meaningless.
    if let [first, second] = configs {
        println!();
        if let [_] = tasks {
            print!(
                "{}",
                summary::render_comparison(
                    (&first.id, &report.results[0]),
                    (&second.id, &report.results[1])
                )
            );
        } else {
            let runs: Vec<summary::TaskRuns> = tasks
                .iter()
                .zip(report.results.chunks(2))
                .map(|(task, pair)| summary::TaskRuns {
                    id: &task.id,
                    first: &pair[0],
                    second: &pair[1],
                })
                .collect();
            print!(
                "{}",
                summary::render_suite_comparison(&first.id, &second.id, &runs)
            );
        }
    }
    let broke = report
        .results
        .iter()
        .zip(&report.already_saved)
        .any(|(results, saved)| {
            results[*saved..]
                .iter()
                .any(|result| matches!(result.outcome, Outcome::InfraError { .. }))
        });
    Ok(if broke {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

/// What a study's runs are saved under: the fingerprints of each task and of
/// each config's setup, and one folder for each task and config in the order
/// task by task, so the run number `index` is `task * configs + config`.
pub struct Plan {
    pub task_fingerprints: Vec<String>,
    pub runner_fingerprints: Vec<String>,
    pub folders: Vec<PathBuf>,
}

impl Plan {
    /// `versions` is the version of each config's agent.
    pub fn new(
        tasks: &[Task],
        configs: &[Config],
        command_limit: Duration,
        versions: &[String],
    ) -> Plan {
        let task_fingerprints: Vec<String> = tasks.iter().map(Task::fingerprint).collect();
        let runner_fingerprints: Vec<String> = configs
            .iter()
            .map(|config| {
                hash_hex(&format!(
                    "{}\ncommand limit {}s",
                    agent::settings_text(config),
                    command_limit.as_secs()
                ))
            })
            .collect();
        let mut folders = Vec::new();
        for (task, task_fingerprint) in tasks.iter().zip(&task_fingerprints) {
            for (index, (config, runner_fingerprint)) in
                configs.iter().zip(&runner_fingerprints).enumerate()
            {
                let key = hash_hex(&format!("{task_fingerprint}\n{runner_fingerprint}"));
                let name = format!("{}-{}", task.id, config.id);
                folders.push(batch::folder_for(
                    Path::new("results"),
                    &name,
                    &key,
                    &versions[index],
                ));
            }
        }
        Plan {
            task_fingerprints,
            runner_fingerprints,
            folders,
        }
    }
}

/// What a saved result records about the task and the setup it ran under.
#[derive(Clone, Copy)]
struct Fingerprints<'a> {
    task: &'a str,
    runner: &'a str,
}

/// One run of the task, in `folder`. The caller saves the result. `None` means
/// Ctrl+C stopped it.
fn one_run(
    task: &Task,
    config: &Config,
    fingerprints: Fingerprints,
    command_limit: Duration,
    claude: &Path,
    session: &mut Session,
    folder: &Path,
) -> Result<Option<TrialResult>> {
    let trace = folder.join("trace.jsonl");
    let limit = Duration::from_secs(task.timeout_secs);
    let started = Instant::now();
    let mut agent = None;
    let mut cost_usd = None;
    let attempted = trial::attempt(task, command_limit, session, |work| {
        let run = agent::run(claude, config, &task.instruction, work, &trace, limit)?;
        agent = Some(run.info);
        cost_usd = run.cost_usd;
        Ok(run.end)
    });
    let graded = match attempted {
        Ok(graded) => graded,
        Err(error) if error.is::<Busy>() => return Err(error),
        Err(error) => Graded {
            outcome: Outcome::InfraError {
                reason: format!("{error:#}"),
            },
            protected_changes: Vec::new(),
            patch: String::new(),
            test_output: String::new(),
            timing: Timing::default(),
        },
    };
    // A run cut short by Ctrl+C says nothing about the agent.
    if shell::interrupted() {
        return Ok(None);
    }
    let result = TrialResult {
        schema_version: SCHEMA_VERSION,
        task_id: task.id.clone(),
        task_fingerprint: fingerprints.task.into(),
        runner_fingerprint: fingerprints.runner.into(),
        outcome: graded.outcome,
        agent,
        protected_changes: graded.protected_changes,
        duration_secs: started.elapsed().as_secs_f64(),
        cost_usd,
        trace_path: trace.exists().then_some(trace),
    };
    describe(&result);
    if !matches!(result.outcome, Outcome::InfraError { .. }) {
        println!("{}: {}", result.task_id, describe_timing(&graded.timing));
    }
    save_evidence(&result, &graded.patch, &graded.test_output, folder);
    Ok(Some(result))
}

/// Where the run's time went, in words.
fn describe_timing(timing: &Timing) -> String {
    let baseline = timing.baseline_secs.map_or(
        "baseline check skipped, done earlier in this command".to_string(),
        |secs| format!("baseline check {secs:.0}s"),
    );
    format!(
        "time: {baseline}, agent {:.0}s, grading {:.0}s",
        timing.agent_secs, timing.grading_secs
    )
}

/// Keeps what explains a verdict next to `result.json`: the agent's changes,
/// and the end of what the tests printed. A failure to write them does not
/// change the verdict.
fn save_evidence(result: &TrialResult, patch: &str, test_output: &str, folder: &Path) {
    /// Test output is long and the failures are at the end.
    const OUTPUT_TAIL: usize = 30_000;
    let tail = match test_output.char_indices().rev().nth(OUTPUT_TAIL) {
        Some((start, _)) => &test_output[start..],
        None => test_output,
    };
    // Tests that printed nothing still ran, and the file says so.
    let tested = matches!(result.outcome, Outcome::Pass | Outcome::Fail { .. });
    for (name, text, keep) in [
        ("patch.diff", patch, !patch.is_empty()),
        ("grade.log", tail, tested || !tail.is_empty()),
    ] {
        if !keep {
            continue;
        }
        match std::fs::write(folder.join(name), format!("{text}\n")) {
            Ok(()) => println!("{}: {name} in {}", result.task_id, folder.display()),
            Err(error) => println!("{}: could not write {name}: {error}", result.task_id),
        }
    }
}

/// Prints what happened in one run. Saving is reported after this, so the
/// verdict is visible even if saving fails.
fn describe(result: &TrialResult) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tasks(ids: &[&str]) -> Vec<Task> {
        ids.iter()
            .map(|id| Task {
                id: id.to_string(),
                repo: String::new(),
                base_commit: String::new(),
                instruction: String::new(),
                setup_command: String::new(),
                reuse_setup: false,
                fail_to_pass: String::new(),
                pass_to_pass: String::new(),
                protected_paths: Vec::new(),
                test_commit: None,
                fix_files: Vec::new(),
                timeout_secs: 1,
            })
            .collect()
    }

    fn ids(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|task| task.id.as_str()).collect()
    }

    #[test]
    fn a_study_runs_the_tasks_it_names_and_refuses_one_that_is_not_there() {
        let all = ["a", "b", "c"];
        let only =
            |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
        let kept = select(tasks(&all), &only(&["c", "a"])).unwrap();
        // The folder's order stays, so the output order does not depend on the study.
        assert_eq!(ids(&kept), ["a", "c"]);
        assert_eq!(ids(&select(tasks(&all), &[]).unwrap()), all);
        assert!(select(tasks(&all), &only(&["a", "zzz"])).is_err());
    }
}
