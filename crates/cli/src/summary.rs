//! The text `bluff summary` prints for a batch of saved runs.

use bluff_core::{Outcome, TestGroup, TrialResult};
use evalstats::{clopper_pearson, standard_error};

/// How sure the interval says it is.
const LEVEL: f64 = 0.95;

/// What the saved runs show. The caller has checked that they belong together.
pub fn render(results: &[TrialResult]) -> String {
    let (mut passes, mut fail_to_pass, mut pass_to_pass) = (0u64, 0u64, 0u64);
    let (mut timeouts, mut crashes, mut infra_errors) = (0u64, 0u64, 0u64);
    for result in results {
        match &result.outcome {
            Outcome::Pass => passes += 1,
            Outcome::Fail {
                group: TestGroup::FailToPass,
            } => fail_to_pass += 1,
            Outcome::Fail {
                group: TestGroup::PassToPass,
            } => pass_to_pass += 1,
            Outcome::Timeout => timeouts += 1,
            Outcome::AgentCrash { .. } => crashes += 1,
            Outcome::InfraError { .. } => infra_errors += 1,
        }
    }
    let failures = fail_to_pass + pass_to_pass + timeouts + crashes;
    let counted = passes + failures;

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
