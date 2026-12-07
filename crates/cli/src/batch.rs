//! A batch is the folder of runs of one task, set up one way. Running the same
//! command again continues it.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use bluff_core::{Outcome, TrialResult, check_can_pool};

use crate::results;

/// A spending limit for one command. Costs are Claude Code's own estimates.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub max_usd: f64,
    /// Counted for a run that reported no cost, so unknown never means free.
    pub unknown_run_usd: f64,
}

/// Where the batch lives. `key` stands for the task and the runner settings,
/// and the Claude Code version is in the name, so a different one starts a new batch.
pub fn folder_for(root: &Path, task_id: &str, key: &str, version: &str) -> PathBuf {
    let short: String = key.chars().take(8).collect();
    root.join(format!("{task_id}-{short}-v{version}"))
}

/// What `run_many` did, with one entry per folder in the order they were given.
#[derive(Debug)]
pub struct ManyReport {
    pub results: Vec<Vec<TrialResult>>,
    pub already_saved: Vec<usize>,
    pub interrupted: bool,
    pub out_of_budget: bool,
    /// Stopped after `MAX_INFRA_ERRORS` in a row, with runs still to do.
    pub broken: bool,
    pub spent_usd: f64,
}

/// This many infra errors one after another mean that the setup is broken, such
/// as a failed login, and that every further run would end the same way.
pub const MAX_INFRA_ERRORS: usize = 3;

/// Runs the task until every folder holds `trials` results, saving each one.
/// `one` does a single run in the folder it is given, for the batch it names,
/// and returns `None` when Ctrl+C stopped it, so nothing from that run is kept.
///
/// Each new run goes to the batch with the fewest results (the first one when
/// tied), so batches take turns and a stop or a slow hour affects them equally.
///
/// With a `limit`, shared by all the batches, no new run starts once this
/// command has spent that much, so the last run can go over it. Runs saved by
/// earlier commands do not count.
pub fn run_many(
    folders: &[&Path],
    trials: usize,
    limit: Option<Limit>,
    mut one: impl FnMut(usize, &Path) -> Result<Option<TrialResult>>,
) -> Result<ManyReport> {
    let mut results = Vec::new();
    for folder in folders {
        let saved = load(folder)?;
        check_can_pool(&saved).with_context(|| {
            format!(
                "the runs already saved in {} do not belong together",
                folder.display()
            )
        })?;
        results.push(saved);
    }
    let already_saved: Vec<usize> = results.iter().map(Vec::len).collect();
    for (saved, folder) in already_saved.iter().zip(folders) {
        if *saved > 0 {
            println!(
                "{saved} of {trials} runs already saved in {}",
                folder.display()
            );
        }
    }
    let mut interrupted = false;
    let mut out_of_budget = false;
    let mut broken = false;
    let mut infra_errors = 0;
    let mut spent_usd = 0.0;
    loop {
        let next = (0..folders.len())
            .filter(|&index| results[index].len() < trials)
            .min_by_key(|&index| results[index].len());
        let Some(index) = next else { break };
        if infra_errors == MAX_INFRA_ERRORS {
            broken = true;
            break;
        }
        if limit.is_some_and(|limit| spent_usd >= limit.max_usd) {
            out_of_budget = true;
            break;
        }
        let number = results[index].len() + 1;
        match folders {
            [_] => println!("run {number} of {trials}"),
            _ => println!("{}: run {number} of {trials}", folders[index].display()),
        }
        let path = claim_next(folders[index])?;
        let result = one(index, &path).inspect_err(|_| {
            // Only removes it when the run left nothing in it.
            let _ = std::fs::remove_dir(&path);
        })?;
        match result {
            None => {
                // Only our own folder, made a moment ago.
                let _ = std::fs::remove_dir_all(&path);
                interrupted = true;
                break;
            }
            Some(result) => {
                let saved = results::save(&result, &path)?;
                println!("{}: result in {}", result.task_id, saved.display());
                if let Some(limit) = limit {
                    // Without a trace the agent never started, so it cost nothing.
                    let started = result.trace_path.is_some();
                    let unknown = if started { limit.unknown_run_usd } else { 0.0 };
                    spent_usd += result.cost_usd.unwrap_or(unknown);
                }
                infra_errors = match result.outcome {
                    Outcome::InfraError { .. } => infra_errors + 1,
                    _ => 0,
                };
                results[index].push(result);
                check_can_pool(&results[index]).with_context(|| {
                    format!(
                        "the last run is saved in {}, move it out to continue",
                        path.display()
                    )
                })?;
            }
        }
    }
    Ok(ManyReport {
        results,
        already_saved,
        interrupted,
        out_of_budget,
        broken,
        spent_usd,
    })
}

/// The results saved in `folder`, oldest first. A run that never finished left
/// no result, and does not count. A result that cannot be read stops everything:
/// skipping it would quietly change the pass rate.
pub fn load(folder: &Path) -> Result<Vec<TrialResult>> {
    let mut results = Vec::new();
    for number in run_numbers(folder)? {
        let path = run_folder(folder, number).join("result.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        let result = TrialResult::from_json(&text)
            .with_context(|| format!("could not use {}", path.display()))?;
        results.push(result);
    }
    Ok(results)
}

fn run_folder(folder: &Path, number: u32) -> PathBuf {
    folder.join(format!("run-{number:02}"))
}

/// The numbers of the `run-N` folders, finished or not, in order.
fn run_numbers(folder: &Path) -> Result<Vec<u32>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", folder.display()));
        }
    };
    let mut numbers = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let number = name.to_str().and_then(|name| name.strip_prefix("run-"));
        numbers.extend(number.and_then(|number| number.parse::<u32>().ok()));
    }
    numbers.sort_unstable();
    Ok(numbers)
}

/// Makes the folder for the next run. Numbers are never reused, so an
/// unfinished run's files stay where they are.
fn claim_next(folder: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(folder)
        .with_context(|| format!("could not create {}", folder.display()))?;
    let mut number = run_numbers(folder)?.last().map_or(1, |last| last + 1);
    loop {
        let path = run_folder(folder, number);
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            // Another bluff took this number a moment ago.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
            Err(error) => {
                return Err(error).with_context(|| format!("could not create {}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bluff_core::{AgentInfo, SCHEMA_VERSION};
    use tempfile::TempDir;

    use super::*;

    #[derive(Debug)]
    struct Report {
        /// Every result in the folder. The ones saved by earlier commands come first.
        results: Vec<TrialResult>,
        already_saved: usize,
        interrupted: bool,
        /// The limit was reached before all the runs were done.
        out_of_budget: bool,
        /// What the runs of this command cost, counting `unknown_run_usd` where needed.
        spent_usd: f64,
    }

    /// One batch: `run_many` with a single folder.
    fn run(
        folder: &Path,
        trials: usize,
        limit: Option<Limit>,
        mut one: impl FnMut(&Path) -> Result<Option<TrialResult>>,
    ) -> Result<Report> {
        let mut many = run_many(&[folder], trials, limit, |_, path| one(path))?;
        Ok(Report {
            results: many.results.remove(0),
            already_saved: many.already_saved[0],
            interrupted: many.interrupted,
            out_of_budget: many.out_of_budget,
            spent_usd: many.spent_usd,
        })
    }

    fn result(version: &str) -> TrialResult {
        costing(version, None)
    }

    fn costing(version: &str, cost_usd: Option<f64>) -> TrialResult {
        TrialResult {
            schema_version: SCHEMA_VERSION,
            task_id: "task".into(),
            task_fingerprint: "task".into(),
            runner_fingerprint: "runner".into(),
            outcome: Outcome::Pass,
            agent: Some(AgentInfo {
                model: "model".into(),
                version: version.into(),
            }),
            protected_changes: Vec::new(),
            duration_secs: 1.0,
            cost_usd,
            trace_path: Some("trace.jsonl".into()),
        }
    }

    fn finished(version: &str) -> Result<Option<TrialResult>> {
        Ok(Some(result(version)))
    }

    #[test]
    fn a_stopped_batch_continues_where_it_stopped() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("batch");

        // Two runs finish, and the third is stopped by Ctrl+C.
        let mut script = vec![finished("1"), finished("1"), Ok(None)].into_iter();
        let report = run(&folder, 4, None, |_| script.next().unwrap()).unwrap();
        assert!(report.interrupted);
        assert_eq!(report.results.len(), 2);
        assert_eq!(run_numbers(&folder).unwrap(), [1, 2]);

        // A crash left a folder without a result. It is not counted and not reused.
        std::fs::create_dir(folder.join("run-03")).unwrap();
        let mut started = Vec::new();
        let report = run(&folder, 4, None, |path| {
            started.push(path.file_name().unwrap().to_string_lossy().into_owned());
            finished("1")
        })
        .unwrap();
        assert_eq!(started, ["run-04", "run-05"]);
        assert_eq!((report.already_saved, report.results.len()), (2, 4));
        assert!(!report.interrupted);
    }

    #[test]
    fn no_new_run_starts_once_the_limit_is_spent() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("batch");
        let limit = Limit {
            max_usd: 0.5,
            unknown_run_usd: 1.0,
        };
        let costly = |cost| move |_: &Path| Ok(Some(costing("1", cost)));

        // 0.3 and then 0.6 spent: the second run starts, the third does not.
        let report = run(&folder, 9, Some(limit), costly(Some(0.3))).unwrap();
        assert_eq!(report.results.len(), 2);
        assert!(report.out_of_budget);
        assert!((report.spent_usd - 0.6).abs() < 1e-9);

        // Runs saved by an earlier command are not spent again.
        let report = run(&folder, 9, Some(limit), costly(Some(0.3))).unwrap();
        assert_eq!(report.results.len(), 4);

        // A run that reported no cost counts as the most one run can cost.
        let report = run(&folder, 9, Some(limit), costly(None)).unwrap();
        assert_eq!(report.results.len(), 5);
        assert_eq!(report.spent_usd, 1.0);

        // Without a limit, nothing stops it.
        let report = run(&folder, 9, None, costly(Some(5.0))).unwrap();
        assert_eq!(report.results.len(), 9);
        assert!(!report.out_of_budget);
    }

    #[test]
    fn a_broken_setup_stops_the_batch_and_costs_nothing() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("batch");
        let limit = Limit {
            max_usd: 1.0,
            unknown_run_usd: 1.0,
        };
        let infra = || {
            let mut result = result("1");
            result.outcome = Outcome::InfraError {
                reason: "not logged in".into(),
            };
            result.trace_path = None;
            Ok(Some(result))
        };
        // A good run in between starts the count again.
        let mut script = vec![infra(), infra(), finished("1")].into_iter();
        let report = run_many(&[&folder], 3, None, |_, _| script.next().unwrap()).unwrap();
        assert!(!report.broken);
        let report = run_many(&[&folder], 99, Some(limit), |_, _| infra()).unwrap();
        assert!(report.broken && !report.out_of_budget);
        assert_eq!(report.results[0].len(), 3 + MAX_INFRA_ERRORS);
        assert_eq!(report.spent_usd, 0.0);

        // A command that cannot go on leaves no empty run behind.
        let before = run_numbers(&folder).unwrap();
        run_many(&[&folder], 99, None, |_, _| anyhow::bail!("busy")).unwrap_err();
        assert_eq!(run_numbers(&folder).unwrap(), before);
    }

    #[test]
    fn a_run_that_differs_from_the_batch_is_refused() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("batch");
        run(&folder, 1, None, |_| finished("1")).unwrap();

        // Claude Code updated between the first run and the second.
        let mut started = 0;
        let error = run(&folder, 3, None, |_| {
            started += 1;
            finished("2")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("agent versions"), "{error:#}");
        assert_eq!(started, 1, "the batch went on after the mismatch");

        // The odd run is saved, so the folder now refuses to start at all.
        let error = run(&folder, 3, None, |_| panic!("a run started")).unwrap_err();
        assert!(format!("{error:#}").contains("do not belong"), "{error:#}");
    }

    #[test]
    fn batches_take_turns_and_share_the_limit() {
        let dir = TempDir::new().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let mut order = Vec::new();
        let report = run_many(&[&a, &b], 3, None, |index, _| {
            order.push(index);
            finished("1")
        })
        .unwrap();
        assert_eq!(order, [0, 1, 0, 1, 0, 1]);
        assert_eq!(report.already_saved, [0, 0]);

        // One batch is behind, so it catches up before the other goes on.
        std::fs::remove_dir_all(b.join("run-03")).unwrap();
        std::fs::remove_dir_all(b.join("run-02")).unwrap();
        let mut order = Vec::new();
        run_many(&[&a, &b], 3, None, |index, _| {
            order.push(index);
            finished("1")
        })
        .unwrap();
        assert_eq!(order, [1, 1]);

        // The limit is spent by both together: 0.3 each time, 0.5 allowed.
        let (c, d) = (dir.path().join("c"), dir.path().join("d"));
        let limit = Limit {
            max_usd: 0.5,
            unknown_run_usd: 1.0,
        };
        let report = run_many(&[&c, &d], 9, Some(limit), |_, _| {
            Ok(Some(costing("1", Some(0.3))))
        })
        .unwrap();
        assert!(report.out_of_budget);
        assert_eq!(
            report.results.iter().map(Vec::len).collect::<Vec<_>>(),
            [1, 1]
        );
    }

    #[test]
    fn a_saved_result_that_cannot_be_read_stops_the_batch() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("batch");
        std::fs::create_dir_all(folder.join("run-01")).unwrap();
        std::fs::write(folder.join("run-01/result.json"), "{}").unwrap();
        let error = run(&folder, 3, None, |_| panic!("a run started")).unwrap_err();
        assert!(format!("{error:#}").contains("run-01"), "{error:#}");
    }
}
