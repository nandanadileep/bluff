mod agent;
mod args;
mod awake;
mod batch;
mod changes;
mod checkout;
mod commands;
mod mine;
mod results;
mod summary;
mod trial;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use bluff_core::{
    Config, Outcome, SCHEMA_VERSION, Task, TestGroup, TrialResult, check_can_pool, check_id,
    hash_hex,
};

use trial::Graded;

/// The limit for each setup or test command.
const COMMAND_LIMIT: Duration = Duration::from_secs(600);

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (task_path, configs, trials, max_usd, command_limit) = match args::parse(&args)? {
        args::Command::Summary(folder) => return show_summary(&folder),
        args::Command::Mine(args) => return mine_repo(&args),
        args::Command::Run(args) => {
            let mut config = match &args.config {
                Some(path) => load_config(path)?,
                None => Config::default(),
            };
            if let Some(model) = &args.model {
                config.model = model.clone();
                config.check().context("invalid --model")?;
            }
            let limit = args
                .command_limit_secs
                .map_or(COMMAND_LIMIT, Duration::from_secs);
            (args.task, vec![config], args.trials, args.max_usd, limit)
        }
        args::Command::Compare(args) => {
            let first = load_config(&args.first)?;
            let second = load_config(&args.second)?;
            // The id names each config's folder.
            ensure!(
                first.id != second.id,
                "the two configs must have different ids, both are `{}`",
                first.id
            );
            let limit = args
                .command_limit_secs
                .map_or(COMMAND_LIMIT, Duration::from_secs);
            (
                args.task,
                vec![first, second],
                args.trials,
                args.max_usd,
                limit,
            )
        }
    };
    let tasks = load_tasks(&task_path, configs.len() == 2)?;
    awake::keep_awake();
    commands::catch_interrupts()?;
    // Exit code 1 means `bluff` was called wrongly, 2 that the batch broke,
    // 3 that it stopped at the spending limit and 130 that Ctrl+C stopped it.
    Ok(
        match run_batches(&tasks, &configs, trials, max_usd, command_limit) {
            Ok(code) => code,
            Err(error) => {
                println!("{}: {error:#}", label(&tasks));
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

/// Looks through a repo's history for commits that could become tasks.
fn mine_repo(args: &args::MineArgs) -> Result<ExitCode> {
    awake::keep_awake();
    commands::catch_interrupts()?;
    let (commits, mut funnel) = mine::scan(&args.repo, args.scan, args.only.as_deref())?;
    let (candidates, github) = if commits.is_empty() {
        (Vec::new(), None)
    } else {
        let (owner, name) = mine::issues::github_of(&args.repo)?;
        let gh = mine::issues::Gh::new("gh", &owner, &name);
        // Answers are kept, so a run that stops starts again where it left off.
        let cache = Path::new("results/mine-cache").join(format!("{owner}-{name}.jsonl"));
        let gh = mine::issues::Cached::new(gh, &cache)?;
        (mine::issues::attach(commits, &gh)?, Some((owner, name)))
    };
    funnel.with_issue = candidates.len();
    let candidates: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| mine::issues::usable(&candidate.issue, args.max_issue_chars))
        .collect();
    funnel.usable_issue = candidates.len();
    let candidates = mine::issues::one_per_issue(candidates);
    funnel.one_per_issue = candidates.len();
    let Some(setup) = &args.setup else {
        mine::print(&candidates.iter().collect::<Vec<_>>(), &funnel);
        println!("add --setup \"<install command>\" to verify them by running their tests");
        return Ok(ExitCode::SUCCESS);
    };
    println!(
        "verifying {} commits: the repo's setup command and tests run on this machine, \
         not in a sandbox",
        candidates.len()
    );
    let runner = args.pytest.as_deref().unwrap_or(mine::verify::PYTEST);
    let source = mine::source_of(&args.repo);
    let out = args.out.as_deref().unwrap_or(Path::new("tasks-mined"));
    // Each task is written as soon as it passes, so a crash keeps what was found.
    let mut written = 0;
    let (verified, tried) = mine::verify::verify_all(
        &source,
        candidates,
        setup,
        runner,
        args.command_limit_secs
            .map_or(COMMAND_LIMIT, Duration::from_secs),
        args.max_tasks,
        |task| {
            let Some((owner, name)) = &github else {
                return Ok(());
            };
            let url = format!("https://github.com/{owner}/{name}");
            let files = mine::write::write_all(out, name, &url, setup, std::slice::from_ref(task))?;
            for file in &files {
                println!("  wrote {}", file.display());
            }
            written += files.len();
            Ok(())
        },
    )?;
    funnel.verified = Some(mine::Verification {
        passed: verified.len(),
        tried,
    });
    let kept: Vec<&mine::Candidate> = verified.iter().map(|task| &task.candidate).collect();
    mine::print(&kept, &funnel);
    if verified.is_empty() {
        println!("no task passed verification, so no file was written");
    } else {
        println!("wrote {written} new task files to {}", out.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints the summary of the runs saved in `folder`. It runs nothing.
fn show_summary(folder: &Path) -> Result<ExitCode> {
    let results = batch::load(folder)?;
    ensure!(
        !results.is_empty(),
        "no saved results in {}",
        folder.display()
    );
    check_can_pool(&results).context("the results in this folder do not belong together")?;
    print!("{}", summary::render(&results));
    Ok(ExitCode::SUCCESS)
}

/// Runs every task under each config until every pair has `trials` results. The
/// runs take turns, so that each round covers every task and config before any
/// of them gets another run.
fn run_batches(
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
    for config in configs
        .iter()
        .filter(|config| config.custom_agent.is_some())
    {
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
    // One folder for each task and config, in the order task by task. The run
    // number `index` below is `task * configs + config`.
    let mut folders = Vec::new();
    for (task, task_fingerprint) in tasks.iter().zip(&task_fingerprints) {
        for (index, (config, runner_fingerprint)) in
            configs.iter().zip(&runner_fingerprints).enumerate()
        {
            let key = hash_hex(&format!("{task_fingerprint}\n{runner_fingerprint}"));
            let name = format!("{}-{}", task.id, config.id);
            let folder = batch::folder_for(Path::new("results"), &name, &key, &versions[index]);
            println!("{}: batch in {}", task.id, folder.display());
            folders.push(folder);
        }
    }
    let id = label(tasks);
    if let Some(max_usd) = max_usd {
        println!(
            "{id}: spending limit ${max_usd} for this command, checked between runs, \
             so the last run can go over it by up to ${:.2}",
            agent::MAX_RUN_USD
        );
    }
    let limit = max_usd.map(|max_usd| batch::Limit {
        max_usd,
        unknown_run_usd: agent::MAX_RUN_USD,
    });

    let folder_paths: Vec<&Path> = folders.iter().map(PathBuf::as_path).collect();
    let report = batch::run_many(&folder_paths, trials, limit, |index, run| {
        let (task, config) = (index / configs.len(), index % configs.len());
        let result = one_run(
            &tasks[task],
            &configs[config],
            &task_fingerprints[task],
            &runner_fingerprints[config],
            command_limit,
            claude,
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

/// One run of the task, in `folder`. The caller saves the result. `None` means
/// Ctrl+C stopped it.
fn one_run(
    task: &Task,
    config: &Config,
    task_fingerprint: &str,
    runner_fingerprint: &str,
    command_limit: Duration,
    claude: &Path,
    folder: &Path,
) -> Result<Option<TrialResult>> {
    let trace = folder.join("trace.jsonl");
    let limit = Duration::from_secs(task.timeout_secs);
    let started = Instant::now();
    let mut agent = None;
    let mut cost_usd = None;
    let graded = trial::attempt(task, command_limit, |work| {
        let run = agent::run(claude, config, &task.instruction, work, &trace, limit)?;
        agent = Some(run.info);
        cost_usd = run.cost_usd;
        Ok(run.end)
    })
    .unwrap_or_else(|error| Graded {
        outcome: Outcome::InfraError {
            reason: format!("{error:#}"),
        },
        protected_changes: Vec::new(),
        patch: String::new(),
        test_output: String::new(),
    });
    // A run cut short by Ctrl+C says nothing about the agent.
    if commands::interrupted() {
        return Ok(None);
    }
    let result = TrialResult {
        schema_version: SCHEMA_VERSION,
        task_id: task.id.clone(),
        task_fingerprint: task_fingerprint.into(),
        runner_fingerprint: runner_fingerprint.into(),
        outcome: graded.outcome,
        agent,
        protected_changes: graded.protected_changes,
        duration_secs: started.elapsed().as_secs_f64(),
        cost_usd,
        trace_path: trace.exists().then_some(trace),
    };
    describe(&result);
    save_evidence(&result, &graded.patch, &graded.test_output, folder);
    Ok(Some(result))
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
    for (name, text) in [("patch.diff", patch), ("grade.log", tail)] {
        if text.is_empty() {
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

/// The tasks to run. A folder of `compare` is every `*.toml` file in it, sorted
/// by name, and the ids must differ because they label the output.
fn load_tasks(path: &Path, allow_folder: bool) -> Result<Vec<Task>> {
    if !(allow_folder && path.is_dir()) {
        return Ok(vec![load_task(path)?]);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(path)
        .with_context(|| format!("could not read the folder {}", path.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<_>>()?;
    files.retain(|file| {
        file.extension()
            .is_some_and(|extension| extension == "toml")
    });
    files.sort();
    ensure!(
        !files.is_empty(),
        "no .toml task files in {}",
        path.display()
    );
    let tasks = files
        .iter()
        .map(|file| load_task(file))
        .collect::<Result<Vec<Task>>>()?;
    let mut ids: Vec<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
    ids.sort_unstable();
    if let Some(pair) = ids.windows(2).find(|pair| pair[0] == pair[1]) {
        anyhow::bail!("two tasks in {} have the id `{}`", path.display(), pair[0]);
    }
    Ok(tasks)
}

fn load_task(path: &Path) -> Result<Task> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read task file {}", path.display()))?;
    let task: Task =
        toml::from_str(&text).with_context(|| format!("invalid task file {}", path.display()))?;
    check_id(&task.id, "task")?;
    Ok(task)
}

fn load_config(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read config file {}", path.display()))?;
    let config: Config =
        toml::from_str(&text).with_context(|| format!("invalid config file {}", path.display()))?;
    config
        .check()
        .with_context(|| format!("invalid config file {}", path.display()))?;
    Ok(config)
}
