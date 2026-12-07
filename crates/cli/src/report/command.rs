//! `bluff report <study.toml>`: reads the saved runs of a finished study.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bluff_core::{TrialResult, check_can_pool};

use super::{Findings, both_counted, render};
use crate::failure::{Why, classify};
use crate::retrieval::measure;
use crate::run::{Plan, select};
use crate::summary::{TaskRuns, pass_counts, render_suite_comparison};
use crate::{agent, batch, load, runs, shell, study};

pub fn show(study_file: &Path) -> Result<ExitCode> {
    let args = study::load(study_file)?;
    let (first, second) = (load::config(&args.first)?, load::config(&args.second)?);
    let tasks = select(load::tasks(&args.task, true)?, &args.only)
        .with_context(|| format!("in {}", args.task.display()))?;
    let configs = [first, second];
    let versions: Vec<String> = configs
        .iter()
        .map(|config| agent::version_for(Path::new("claude"), config))
        .collect::<Result<_>>()?;
    let limit: Duration = shell::command_limit(args.command_limit_secs);
    let plan = Plan::new(&tasks, &configs, limit, &versions);

    // Only a finished study is reported, for the same reason `compare` prints
    // only a finished comparison: stopping when the gap looks good would make
    // the intervals meaningless.
    let saved: Vec<Vec<TrialResult>> = plan
        .folders
        .iter()
        .map(|folder| {
            let results = batch::load(folder)?;
            check_can_pool(&results).with_context(|| {
                format!("the runs in {} do not belong together", folder.display())
            })?;
            Ok(results)
        })
        .collect::<Result<_>>()?;
    let short: Vec<String> = plan
        .folders
        .iter()
        .zip(&saved)
        .filter(|(_, results)| results.len() < args.trials)
        .map(|(folder, results)| {
            format!("{}: {} of {}", folder.display(), results.len(), args.trials)
        })
        .collect();
    if !short.is_empty() {
        bail!(
            "the study is not finished, or was run with another version of an agent (the version \
             is at the end of each folder's name). To continue it, run `bluff study` again, which \
             starts paid runs. Runs saved so far:\n  {}",
            short.join("\n  ")
        );
    }

    let task_runs: Vec<TaskRuns> = tasks
        .iter()
        .zip(saved.chunks(2))
        .map(|(task, pair)| TaskRuns {
            id: &task.id,
            first: &pair[0],
            second: &pair[1],
        })
        .collect();
    let comparison = render_suite_comparison(&configs[0].id, &configs[1].id, &task_runs);

    let mut reasons: [Vec<Why>; 2] = [Vec::new(), Vec::new()];
    let mut notes = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        if task.fix_files.is_empty() {
            notes.push(format!(
                "task {} has no fix_files, so its runs have no reasons",
                task.id
            ));
            continue;
        }
        for (config, reasons) in reasons.iter_mut().enumerate() {
            let folder = &plan.folders[index * 2 + config];
            match runs::load(folder) {
                Ok(found) => reasons.extend(found.iter().map(|run| {
                    let measured = measure(&task.fix_files, &run.trace, run.patch.as_deref());
                    classify(run.outcome.as_ref(), &run.trace, &measured)
                })),
                Err(error) => notes.push(format!(
                    "the runs of {} could not be explained: {error:#}",
                    folder.display()
                )),
            }
        }
    }
    let [first_reasons, second_reasons] = reasons;
    let (first_counts, second_counts) = both_counted(
        saved
            .chunks(2)
            .map(|pair| (pass_counts(&pair[0]), pass_counts(&pair[1]))),
    );
    let findings = Findings {
        first_name: configs[0].id.clone(),
        second_name: configs[1].id.clone(),
        comparison,
        reasons: [
            (configs[0].id.clone(), first_reasons),
            (configs[1].id.clone(), second_reasons),
        ],
        notes,
        first_counts,
        second_counts,
    };
    print!("{}", render(&findings));
    Ok(ExitCode::SUCCESS)
}
