//! One report for a finished study: the comparison, why runs failed, and what
//! the study could see, all in one place.
//!
//! This part turns numbers into text. `command` finds and reads the saved runs
//! (`crates/cli/tests/architecture.rs` checks it).

mod command;

pub use command::show;

use evalstats::{mean, pilot_sd};

use crate::failure::{Why, totals};
use crate::power::{PowerArgs, render as render_power};

/// The two-sided test level and the power a study is judged at.
const ALPHA: f64 = 0.05;
const POWER: f64 = 0.8;

/// What the report says, found by `command`.
pub struct Findings {
    pub first_name: String,
    pub second_name: String,
    /// The comparison text, as `bluff compare` prints it.
    pub comparison: String,
    /// Each config's name and the reason of each of its runs.
    pub reasons: [(String, Vec<Why>); 2],
    /// Things the report could not do, and why.
    pub notes: Vec<String>,
    /// From `both_counted`.
    pub first_counts: Vec<Counts>,
    pub second_counts: Vec<Counts>,
}

/// The (passed, counted) of a task under one config.
type Counts = (u64, u64);

/// The counts under each config, of the tasks with counted runs under both. A
/// task missing on one side is dropped from both, so entry `i` of the two lists
/// is always the same task.
pub fn both_counted(tasks: impl Iterator<Item = (Counts, Counts)>) -> (Vec<Counts>, Vec<Counts>) {
    tasks
        .filter(|(first, second)| first.1 > 0 && second.1 > 0)
        .unzip()
}

pub fn render(findings: &Findings) -> String {
    let mut text = format!(
        "study report: {} against {}\n\n== comparison ==\n{}\n== why the runs ended as they did ==\n",
        findings.first_name, findings.second_name, findings.comparison
    );
    for (name, reasons) in &findings.reasons {
        if reasons.is_empty() {
            text += &format!("{name}: no runs could be explained\n");
        } else {
            text += &format!("{name}, {}", totals(reasons));
        }
    }
    for note in &findings.notes {
        text += &format!("note: {note}\n");
    }
    text += "\n== what this study could see ==\n";
    text += &power_section(&findings.first_counts, &findings.second_counts);
    text
}

/// The second config's mean pass rate over tasks minus the first's, as a
/// fraction. The lists come from `both_counted`. `None` without any task.
fn observed_difference(first: &[(u64, u64)], second: &[(u64, u64)]) -> Option<f64> {
    let rate = |&(passed, counted): &(u64, u64)| passed as f64 / counted as f64;
    let differences: Vec<f64> = first
        .iter()
        .zip(second)
        .map(|(a, b)| rate(b) - rate(a))
        .collect();
    mean(&differences)
}

/// How many tasks the study had, the smallest gap it could find with them, and
/// how many tasks the gap it did see would have needed. The spread between
/// tasks comes from the study's own runs, so it is a pilot's estimate too.
fn power_section(first: &[(u64, u64)], second: &[(u64, u64)]) -> String {
    // A spread of 0 is every task changing by the same amount: there is
    // nothing to size a study from, and the formulas would print NaN.
    let (Some(sd), Some(difference)) = (
        pilot_sd(first, second).filter(|sd| *sd > 0.0),
        observed_difference(first, second),
    ) else {
        return "no estimate: it needs at least 2 tasks with counted runs under both configs, \
                and tasks that differ in how much they changed\n"
            .into();
    };
    let tasks = first.len() as u64;
    let mut text = render_power(&PowerArgs {
        sd,
        effect: None,
        tasks: Some(tasks),
        alpha: ALPHA,
        power: POWER,
    });
    let seen = difference.abs();
    // Adding up thirds leaves a rounding error where the gap is really 0.
    if seen < 1e-9 {
        text +=
            "the two configs did not differ on average, so there is no gap to size a study for\n";
    } else {
        text += &format!(
            "for the gap this study saw ({:.1} percentage points):\n",
            100.0 * difference
        );
        text += &render_power(&PowerArgs {
            sd,
            effect: Some(seen),
            tasks: None,
            alpha: ALPHA,
            power: POWER,
        });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_observed_difference_is_second_minus_first_over_tasks() {
        // Task rates 1.0 and 0.5 against 0.5 and 0.0: the mean falls by 0.5.
        let first = [(2, 2), (1, 2)];
        let second = [(1, 2), (0, 2)];
        assert_eq!(observed_difference(&first, &second), Some(-0.5));
    }

    #[test]
    fn a_task_missing_under_one_config_does_not_shift_the_others() {
        // Task 1 broke under the second config and task 3 under the first, so
        // each config has two tasks left, but only task 2 has both.
        let tasks = [((3, 3), (0, 0)), ((2, 3), (1, 3)), ((0, 0), (3, 3))];
        let counts = both_counted(tasks.into_iter());
        assert_eq!(counts, (vec![(2, 3)], vec![(1, 3)]));
    }

    #[test]
    fn the_power_section_sizes_the_study_from_its_own_spread() {
        // 12 tasks with per-task differences that vary: some better, some worse.
        let first: Vec<(u64, u64)> = (0..12).map(|i| (i % 5, 4)).collect();
        let second: Vec<(u64, u64)> = (0..12).map(|i| ((i * 3 + 1) % 5, 4)).collect();
        let text = power_section(&first, &second);
        assert!(text.contains("12 tasks find a difference of"), "{text}");
        assert!(text.contains("for the gap this study saw"), "{text}");
        // Two tasks that changed by the same amount have no spread to size from.
        let flat = power_section(&[(0, 2), (0, 2)], &[(1, 2), (1, 2)]);
        assert!(flat.starts_with("no estimate"), "{flat}");
    }

    #[test]
    fn no_gap_means_no_study_size() {
        // The same rates on other tasks: there is spread, but the means agree.
        // In thirds, whose sum is off by a rounding error.
        let same = [(1, 3), (2, 3), (3, 3), (0, 3), (1, 3)];
        let other = [(2, 3), (3, 3), (0, 3), (1, 3), (1, 3)];
        let text = power_section(&same, &other);
        assert!(text.contains("did not differ on average"), "{text}");
    }
}
