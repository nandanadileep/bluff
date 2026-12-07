//! The text `bluff summary` prints for a batch of saved runs.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use bluff_core::{Outcome, TestGroup, TrialResult, check_can_pool};
use evalstats::{
    TaskBootstrap, clopper_pearson, compare_pass_rates, compare_tasks, intraclass_correlation,
    mean, pass_at_k, pass_hat_k, pilot_sd, standard_error, task_bootstrap,
};

use crate::batch;

/// How sure the interval says it is.
const LEVEL: f64 = 0.95;

/// A p-value above this is not enough to call a difference real.
const ALPHA: f64 = 0.05;

/// Prints the summary of the runs saved in `folder`. It runs nothing.
pub fn show(folder: &Path) -> Result<ExitCode> {
    let results = batch::load(folder)?;
    ensure!(
        !results.is_empty(),
        "no saved results in {}",
        folder.display()
    );
    check_can_pool(&results).context("the results in this folder do not belong together")?;
    print!("{}", render(&results));
    Ok(ExitCode::SUCCESS)
}

/// How the runs ended. An infra error says nothing about the agent, so it is
/// not part of the pass rate.
#[derive(Default)]
struct Counts {
    passes: u64,
    fail_to_pass: u64,
    pass_to_pass: u64,
    timeouts: u64,
    crashes: u64,
    infra_errors: u64,
}

impl Counts {
    fn of(results: &[TrialResult]) -> Counts {
        let mut counts = Counts::default();
        for result in results {
            match &result.outcome {
                Outcome::Pass => counts.passes += 1,
                Outcome::Fail {
                    group: TestGroup::FailToPass,
                } => counts.fail_to_pass += 1,
                Outcome::Fail {
                    group: TestGroup::PassToPass,
                } => counts.pass_to_pass += 1,
                Outcome::Timeout => counts.timeouts += 1,
                Outcome::AgentCrash { .. } => counts.crashes += 1,
                Outcome::InfraError { .. } => counts.infra_errors += 1,
            }
        }
        counts
    }

    fn failures(&self) -> u64 {
        self.fail_to_pass + self.pass_to_pass + self.timeouts + self.crashes
    }

    /// The runs that make up the pass rate.
    fn counted(&self) -> u64 {
        self.passes + self.failures()
    }
}

/// What the saved runs show. The caller has checked that they belong together.
pub fn render(results: &[TrialResult]) -> String {
    let counts = Counts::of(results);
    let Counts {
        passes,
        fail_to_pass,
        pass_to_pass,
        timeouts,
        crashes,
        infra_errors,
    } = counts;
    let (failures, counted) = (counts.failures(), counts.counted());

    let mut lines = Vec::new();
    if let Some(first) = results.first() {
        lines.push(format!("task: {}", first.task_id));
    }
    if let Some(agent) = results.iter().find_map(|result| result.agent.as_ref()) {
        lines.push(format!("agent: {}, version {}", agent.model, agent.version));
    }
    lines.push(format!("runs saved: {}", results.len()));
    // An infra error says nothing about the agent, so it is not in the rate.
    lines.push(format!(
        "infra errors: {infra_errors} (left out of everything below)"
    ));
    lines.push(format!("counted runs: {counted}"));
    if counted == 0 {
        lines.push("pass rate: none, no run counted".into());
        return lines.join("\n") + "\n";
    }

    lines.push(format!(
        "passed: {passes} of {counted} = {:.1}%",
        100.0 * passes as f64 / counted as f64
    ));
    if let Some(interval) = clopper_pearson(passes, counted, LEVEL) {
        lines.push(format!(
            "{:.0}% interval ({}): {:.1}% to {:.1}%",
            100.0 * interval.level,
            interval.method,
            100.0 * interval.ci.0,
            100.0 * interval.ci.1
        ));
    }
    lines.push(format!(
        "failed: {failures} (fail_to_pass {fail_to_pass}, pass_to_pass {pass_to_pass}, \
         timeout {timeouts}, agent crash {crashes})"
    ));

    let outcomes: Vec<f64> = std::iter::repeat_n(1.0, passes as usize)
        .chain(std::iter::repeat_n(0.0, failures as usize))
        .collect();
    lines.push(match standard_error(&outcomes) {
        None => "standard error: not available, it needs at least 2 counted runs".into(),
        // Every run agreeing is not the same as being certain.
        Some(0.0) => "standard error: 0, only because every run gave the same result; \
                      it does not mean the rate is certain, read the interval"
            .into(),
        Some(error) => format!("standard error: {:.1} percentage points", 100.0 * error),
    });
    lines.join("\n") + "\n"
}

/// Two batches of one task under two configs, side by side. Each is given with
/// its config's name, and the difference is the second minus the first.
pub fn render_comparison(first: (&str, &[TrialResult]), second: (&str, &[TrialResult])) -> String {
    let counts = [Counts::of(first.1), Counts::of(second.1)];
    let mut lines = Vec::new();
    if let Some(result) = first.1.first() {
        lines.push(format!("comparison on task {}", result.task_id));
    }
    let batches = [("first", first), ("second", second)];
    for ((label, (name, _)), counts) in batches.into_iter().zip(&counts) {
        let (passes, counted) = (counts.passes, counts.counted());
        let mut line = format!("{label} ({name}): ");
        match clopper_pearson(passes, counted, LEVEL) {
            Some(interval) => {
                line += &format!(
                    "{passes} of {counted} passed = {:.1}%, {:.0}% interval {:.1}% to {:.1}% ({})",
                    100.0 * interval.point,
                    100.0 * interval.level,
                    100.0 * interval.ci.0,
                    100.0 * interval.ci.1,
                    interval.method
                )
            }
            None => line += "no run counted",
        }
        if counts.infra_errors > 0 {
            line += &format!("; {} infra errors left out", counts.infra_errors);
        }
        lines.push(line);
    }

    let comparison = compare_pass_rates(
        (counts[0].passes, counts[0].counted()),
        (counts[1].passes, counts[1].counted()),
        LEVEL,
    );
    let Some(comparison) = comparison else {
        lines.push("no comparison: both configs need at least one counted run".into());
        return lines.join("\n") + "\n";
    };
    let difference = &comparison.difference;
    let (low, high) = (100.0 * difference.ci.0, 100.0 * difference.ci.1);
    lines.push(format!(
        "difference, second minus first: {:+.1} percentage points",
        100.0 * difference.point
    ));
    lines.push(format!(
        "{:.0}% interval ({}): {low:+.1} to {high:+.1} percentage points",
        100.0 * difference.level,
        difference.method
    ));
    lines.push(format!(
        "p-value (Fisher exact test, two-sided): {}",
        show_p_value(comparison.p_value)
    ));
    lines.push(reading(low, high, comparison.p_value));
    lines.push("This is one task. It says nothing about other tasks.".into());
    lines.join("\n") + "\n"
}

fn show_p_value(p_value: f64) -> String {
    if p_value < 0.001 {
        "under 0.001".into()
    } else {
        format!("{p_value:.3}")
    }
}

/// What an interval on the difference, in percentage points, and its p-value
/// mean together. Calling a difference real takes both: with few tasks the
/// bootstrap interval alone leaves out 0 too often when nothing differs (see
/// `crates/evalstats/examples/coverage-results.txt`).
fn reading(low: f64, high: f64, p_value: f64) -> String {
    if low > 0.0 || high < 0.0 {
        if p_value > ALPHA {
            return format!(
                "reading: unclear. The interval leaves out 0, but the p-value is above {ALPHA}, \
                 so luck could still explain the gap. Do not call this a real difference"
            );
        }
        format!(
            "reading: the interval leaves out 0, so the runs point to a real difference \
             of somewhere between {low:+.1} and {high:+.1} points"
        )
    } else {
        format!(
            "reading: the interval includes 0, so these runs cannot tell a real difference \
             from luck. Anything from {low:+.1} to {high:+.1} points fits them. \
             Seeing a smaller gap takes more runs"
        )
    }
}

/// How many bootstrap resamples and sign flips the suite comparison uses.
const RESAMPLES: usize = 10_000;

/// Fixed, so the same results always print the same numbers.
const SEED: u64 = 1;

/// With fewer tasks than this, the intervals cover the true value less often
/// than they promise (see `crates/evalstats/examples/coverage-results.txt`).
const FEWEST_TASKS: usize = 10;

/// How many of the runs passed, and how many count: an infra error says
/// nothing about the agent, so it is not counted.
pub fn pass_counts(results: &[TrialResult]) -> (u64, u64) {
    let counts = Counts::of(results);
    (counts.passes, counts.counted())
}

/// One task's runs under the two configs.
pub struct TaskRuns<'a> {
    pub id: &'a str,
    pub first: &'a [TrialResult],
    pub second: &'a [TrialResult],
}

/// Two configs compared over several tasks, each run under both. The difference
/// is the second minus the first, averaged over tasks, so a task with many
/// runs does not count for more than one with few.
pub fn render_suite_comparison(first_name: &str, second_name: &str, tasks: &[TaskRuns]) -> String {
    // (id, (passes, counted) under the first config, the same under the second)
    let mut rows = Vec::new();
    let mut left_out = Vec::new();
    for task in tasks {
        let (first, second) = (Counts::of(task.first), Counts::of(task.second));
        if first.counted() == 0 || second.counted() == 0 {
            left_out.push(task.id);
        } else {
            rows.push((
                task.id,
                (first.passes, first.counted()),
                (second.passes, second.counted()),
            ));
        }
    }
    let mut lines = vec![format!("comparison over {} tasks", rows.len())];
    if !left_out.is_empty() {
        lines.push(format!(
            "left out, no counted run under one of the configs: {}",
            left_out.join(", ")
        ));
    }
    if rows.len() < 2 {
        lines.push("no comparison: it needs at least 2 tasks with counted runs under both".into());
        return lines.join("\n") + "\n";
    }
    let width = rows.iter().map(|row| row.0.len()).max().unwrap_or(0);
    for (id, first, second) in &rows {
        lines.push(format!(
            "  {id:<width$}  first {} of {}, second {} of {}",
            first.0, first.1, second.0, second.1
        ));
    }

    let first: Vec<(u64, u64)> = rows.iter().map(|row| row.1).collect();
    let second: Vec<(u64, u64)> = rows.iter().map(|row| row.2).collect();
    // The intervals and the ICC need the same number of counted runs everywhere.
    let runs = first[0].1;
    let same_runs = first
        .iter()
        .chain(&second)
        .all(|&(_, counted)| counted == runs);
    for (label, name, counts) in [
        ("first", first_name, &first),
        ("second", second_name, &second),
    ] {
        let rates: Vec<f64> = counts.iter().map(|&(p, n)| p as f64 / n as f64).collect();
        let rate = 100.0 * mean(&rates).unwrap_or(0.0);
        let interval = same_runs
            .then(|| task_bootstrap(counts, TaskBootstrap::TwoStage, RESAMPLES, SEED, LEVEL))
            .flatten();
        lines.push(match interval {
            Some(interval) => format!(
                "{label} ({name}): mean pass rate over tasks {rate:.1}%, {:.0}% interval \
                 {:.1}% to {:.1}% ({})",
                100.0 * interval.level,
                100.0 * interval.ci.0,
                100.0 * interval.ci.1,
                interval.method
            ),
            None if same_runs => format!(
                "{label} ({name}): mean pass rate over tasks {rate:.1}%, no interval: \
                 every run gave the same result, which an interval cannot describe"
            ),
            None => format!("{label} ({name}): mean pass rate over tasks {rate:.1}%, no interval"),
        });
    }
    if !same_runs {
        lines.push(
            "no per-config intervals, ICC or pass@k: the tasks have different numbers of \
             counted runs. That comes from infra errors, or from an earlier command with \
             a different --trials. To redo an infra error, delete its run folder and run \
             the command again"
                .into(),
        );
    }

    match compare_tasks(&first, &second, RESAMPLES, SEED, LEVEL) {
        Some(comparison) => {
            let difference = &comparison.difference;
            let (low, high) = (100.0 * difference.ci.0, 100.0 * difference.ci.1);
            lines.push(format!(
                "difference, second minus first, averaged over tasks: {:+.1} percentage points",
                100.0 * difference.point
            ));
            lines.push(format!(
                "{:.0}% interval ({}): {low:+.1} to {high:+.1} percentage points",
                100.0 * difference.level,
                difference.method
            ));
            lines.push(format!(
                "p-value (sign-flip permutation test over tasks): {}",
                show_p_value(comparison.p_value)
            ));
            lines.push(reading(low, high, comparison.p_value));
        }
        None => lines.push(
            "no paired comparison: every task changed by the same amount, so there is \
             no spread between tasks to measure"
                .into(),
        ),
    }

    if let Some(sd) = pilot_sd(&first, &second) {
        lines.push(format!(
            "spread of per-task differences: {:.1} percentage points (use it with `bluff power`)",
            100.0 * sd
        ));
    }

    if same_runs && runs >= 2 {
        let iccs = [&first, &second].map(|counts| intraclass_correlation(counts));
        let show = |icc: Option<f64>| icc.map_or("n/a".to_string(), |icc| format!("{icc:.2}"));
        lines.push(format!(
            "ICC (how much of the run-to-run variation is tasks differing): first {}, second {}",
            show(iccs[0]),
            show(iccs[1])
        ));
        let known: Vec<f64> = iccs.into_iter().flatten().collect();
        if let Some(icc) = mean(&known) {
            lines.push(
                if icc >= 0.3 {
                    "ICC reading: much of the variation is tasks differing, so more tasks help \
                     more than more runs of the same tasks"
                } else if icc < 0.1 {
                    "ICC reading: little of the variation is tasks differing, so more runs of \
                     the same tasks help about as much as more tasks"
                } else {
                    "ICC reading: both matter, so add both tasks and runs"
                }
                .into(),
            );
        }
        let at_k = |counts: &[(u64, u64)], per_task: fn(u64, u64, u64) -> Option<f64>| {
            let values: Vec<f64> = counts
                .iter()
                .filter_map(|&(p, n)| per_task(p, n, runs))
                .collect();
            100.0 * mean(&values).unwrap_or(0.0)
        };
        lines.push(format!(
            "with {runs} runs per task: at least one passes (pass@{runs}) first {:.1}%, \
             second {:.1}%; all pass (pass^{runs}) first {:.1}%, second {:.1}%",
            at_k(&first, pass_at_k),
            at_k(&second, pass_at_k),
            at_k(&first, pass_hat_k),
            at_k(&second, pass_hat_k),
        ));
    }

    // Each changed task's sign can be flipped, and at best only the real
    // arrangement and its mirror image are as extreme. A task that did not
    // change looks the same flipped, so it adds no evidence.
    let changed = first
        .iter()
        .zip(&second)
        .filter(|(a, b)| a.0 * b.1 != b.0 * a.1)
        .count();
    let smallest_p_value = 2.0 / 2f64.powi(changed as i32);
    if changed > 0 && smallest_p_value > ALPHA {
        lines.push(format!(
            "with {changed} of {} tasks changed, the smallest p-value this test can give is \
             {smallest_p_value:.3}",
            rows.len()
        ));
    }
    if rows.len() < FEWEST_TASKS {
        lines.push(format!(
            "caution: with fewer than {FEWEST_TASKS} tasks, intervals like these cover the true \
             value less often than the {:.0}% promised in simulations, so read them as optimistic",
            100.0 * LEVEL
        ));
    }
    lines.push(
        "The intervals treat these tasks as a sample of tasks like them, and say nothing \
         about tasks of a different kind."
            .into(),
    );
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use bluff_core::{AgentInfo, SCHEMA_VERSION};

    use super::*;

    fn result(outcome: Outcome) -> TrialResult {
        TrialResult {
            schema_version: SCHEMA_VERSION,
            task_id: "task".into(),
            task_fingerprint: "a".into(),
            runner_fingerprint: "b".into(),
            outcome,
            agent: Some(AgentInfo {
                model: "model".into(),
                version: "1.0".into(),
            }),
            protected_changes: Vec::new(),
            duration_secs: 1.0,
            cost_usd: None,
            trace_path: None,
        }
    }

    fn many(count: usize, outcome: fn() -> Outcome) -> Vec<TrialResult> {
        (0..count).map(|_| result(outcome())).collect()
    }

    #[test]
    fn an_infra_error_is_not_counted_as_a_failure() {
        let mut results = many(8, || Outcome::Pass);
        results.extend(many(1, || Outcome::Timeout));
        results.extend(many(2, || Outcome::InfraError { reason: "x".into() }));
        let text = render(&results);
        assert!(text.contains("counted runs: 9"), "{text}");
        assert!(text.contains("passed: 8 of 9 = 88.9%"), "{text}");
        assert!(text.contains("infra errors: 2"), "{text}");
        assert!(text.contains("timeout 1"), "{text}");
        assert!(text.contains("Clopper-Pearson"), "{text}");
    }

    #[test]
    fn the_difference_is_second_minus_first_and_the_wording_follows_the_interval() {
        let batch = |passes: usize, fails: usize| {
            let mut results = many(passes, || Outcome::Pass);
            results.extend(many(fails, || Outcome::Timeout));
            results
        };
        let text = render_comparison(("a", &batch(8, 2)), ("b", &batch(6, 4)));
        assert!(text.contains("second minus first: -20.0"), "{text}");
        assert!(text.contains("the interval includes 0"), "{text}");
        assert!(text.contains("second (b): 6 of 10"), "{text}");

        let text = render_comparison(("a", &batch(0, 10)), ("b", &batch(10, 0)));
        assert!(text.contains("second minus first: +100.0"), "{text}");
        assert!(text.contains("the interval leaves out 0"), "{text}");
    }

    #[test]
    fn a_suite_comparison_averages_tasks_and_names_the_direction() {
        let batch = |passes: usize, fails: usize| {
            let mut results = many(passes, || Outcome::Pass);
            results.extend(many(fails, || Outcome::Timeout));
            results
        };
        // The second config does worse on every task, by different amounts.
        let (a1, a2, a3, a4) = (batch(5, 0), batch(4, 1), batch(3, 2), batch(5, 0));
        let (b1, b2, b3, b4) = (batch(4, 1), batch(3, 2), batch(1, 4), batch(4, 1));
        let tasks = [
            TaskRuns {
                id: "t1",
                first: &a1,
                second: &b1,
            },
            TaskRuns {
                id: "t2",
                first: &a2,
                second: &b2,
            },
            TaskRuns {
                id: "t3",
                first: &a3,
                second: &b3,
            },
            TaskRuns {
                id: "t4",
                first: &a4,
                second: &b4,
            },
        ];
        let text = render_suite_comparison("a", "b", &tasks);
        // (-0.2 - 0.2 - 0.4 - 0.2) / 4 = -25 points.
        assert!(text.contains("averaged over tasks: -25.0"), "{text}");
        assert!(text.contains("t3 "), "{text}");
        assert!(text.contains("caution: with fewer than 10 tasks"), "{text}");
        assert!(
            text.contains("smallest p-value this test can give is 0.125"),
            "{text}"
        );
        // Every task got worse, so the interval leaves out 0, but 4 tasks are
        // too few to rule out luck.
        assert!(text.contains("reading: unclear"), "{text}");
        assert!(text.contains("ICC"), "{text}");

        // A task with no counted run under one config is named and left out,
        // not counted as a zero.
        let broken = many(5, || Outcome::InfraError { reason: "x".into() });
        let mut with_broken = Vec::from(tasks);
        with_broken.push(TaskRuns {
            id: "t5",
            first: &a1,
            second: &broken,
        });
        let text = render_suite_comparison("a", "b", &with_broken);
        assert!(
            text.contains("left out, no counted run under one of the configs: t5"),
            "{text}"
        );
        assert!(text.contains("comparison over 4 tasks"), "{text}");
    }

    #[test]
    fn unequal_counted_runs_skip_what_needs_equal_runs() {
        let batch = |passes: usize, fails: usize| {
            let mut results = many(passes, || Outcome::Pass);
            results.extend(many(fails, || Outcome::Timeout));
            results
        };
        // One run of t2's second batch was an infra error, so counts differ.
        let (a1, a2, a3) = (batch(5, 0), batch(4, 1), batch(3, 2));
        let (b1, mut b2, b3) = (batch(4, 1), batch(3, 1), batch(1, 4));
        b2.extend(many(1, || Outcome::InfraError { reason: "x".into() }));
        let tasks = [
            TaskRuns {
                id: "t1",
                first: &a1,
                second: &b1,
            },
            TaskRuns {
                id: "t2",
                first: &a2,
                second: &b2,
            },
            TaskRuns {
                id: "t3",
                first: &a3,
                second: &b3,
            },
        ];
        let text = render_suite_comparison("a", "b", &tasks);
        assert!(text.contains("different numbers of counted runs"), "{text}");
        assert!(!text.contains("ICC ("), "{text}");
        assert!(!text.contains("runs per task:"), "{text}");
        // The paired comparison does not need equal counts.
        assert!(text.contains("difference, second minus first"), "{text}");
    }

    #[test]
    fn a_comparison_needs_counted_runs_on_both_sides() {
        let broken = many(3, || Outcome::InfraError { reason: "x".into() });
        let text = render_comparison(("a", &broken), ("b", &many(5, || Outcome::Pass)));
        assert!(text.contains("no comparison"), "{text}");
        assert!(text.contains("3 infra errors left out"), "{text}");
        assert!(!text.contains("p-value"), "{text}");
    }

    #[test]
    fn no_counted_run_gives_no_pass_rate() {
        let text = render(&many(2, || Outcome::InfraError { reason: "x".into() }));
        assert!(text.contains("pass rate: none"), "{text}");
        assert!(!text.contains('%'), "{text}");
    }

    #[test]
    fn a_standard_error_of_zero_is_not_presented_as_certainty() {
        let text = render(&many(10, || Outcome::Pass));
        assert!(
            text.contains("it does not mean the rate is certain"),
            "{text}"
        );
        // 10 of 10 still leaves room for a pass rate well under 100%.
        assert!(text.contains("69.2% to 100.0%"), "{text}");
    }
}
