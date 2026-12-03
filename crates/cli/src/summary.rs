//! The text `bluff summary` prints for a batch of saved runs.

use bluff_core::{Outcome, TestGroup, TrialResult};
use evalstats::{clopper_pearson, compare_pass_rates, standard_error};

/// How sure the interval says it is.
const LEVEL: f64 = 0.95;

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
        lines.push(format!(
            "agent: {}, Claude Code {}",
            agent.model, agent.version
        ));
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
        "p-value (Fisher exact test, two-sided): {:.3}",
        comparison.p_value
    ));
    // The reading follows the interval, which says how big the gap may be.
    lines.push(if low > 0.0 || high < 0.0 {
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
    });
    lines.push("This is one task. It says nothing about other tasks.".into());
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
