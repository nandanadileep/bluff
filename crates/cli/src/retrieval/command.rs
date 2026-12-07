//! `bluff retrieval <task.toml> <run-folder | batch-folder>`: for each saved
//! run of the task, did the agent find the files the real fix changed?

use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;

use super::{Retrieval, measure};
use crate::{load, runs};

pub fn show(task: &Path, runs: &Path) -> Result<ExitCode> {
    let task = load::task_with_fix_files(task)?;
    let mut measured = Vec::new();
    for run in runs::load(runs)? {
        let found = measure(&task.fix_files, &run.trace, run.patch.as_deref());
        println!("{}", one_line(&run.name, run.passed(), &found));
        for file in &found.missed {
            println!("  missed {file}");
        }
        measured.push((run.passed(), found));
    }
    if let [_, _, ..] = measured.as_slice() {
        println!("{}", totals(&measured));
    }
    Ok(ExitCode::SUCCESS)
}

fn one_line(name: &str, passed: Option<bool>, found: &Retrieval) -> String {
    let graded = match passed {
        Some(true) => "passed",
        Some(false) => "failed",
        None => "not graded",
    };
    let fix = found.fix_files();
    let mut line = format!(
        "{name} ({graded}): looked at {} of {fix} fix files, edited {} of {fix}{}",
        found.looked_at.len(),
        found.edited.len(),
        if found.from_patch {
            ""
        } else {
            " (from the trace, no patch was saved)"
        },
    );
    if !found.other_edits.is_empty() {
        line += &format!(", also edited {} other files", found.other_edits.len());
    }
    if !found.looks_known {
        line += ", its log shows no tool calls, so what it looked at is unknown";
    }
    line
}

fn totals(measured: &[(Option<bool>, Retrieval)]) -> String {
    let mean = |group: Option<bool>| {
        let recalls: Vec<f64> = measured
            .iter()
            .filter(|(passed, found)| *passed == group && found.looks_known)
            .map(|(_, found)| found.recall())
            .collect();
        if recalls.is_empty() {
            return "no runs".to_string();
        }
        let average = recalls.iter().sum::<f64>() / recalls.len() as f64;
        format!("{:.0}% over {} runs", 100.0 * average, recalls.len())
    };
    format!(
        "files looked at, averaged per run: passed runs {}, failed runs {}",
        mean(Some(true)),
        mean(Some(false))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(looked: usize, missed: usize, edited: usize, other: usize) -> Retrieval {
        let names =
            |count: usize, prefix: &str| (0..count).map(|i| format!("{prefix}{i}")).collect();
        Retrieval {
            looked_at: names(looked, "l"),
            missed: names(missed, "m"),
            edited: names(edited, "e"),
            other_edits: names(other, "o"),
            from_patch: true,
            looks_known: true,
        }
    }

    #[test]
    fn a_run_gets_one_line() {
        assert_eq!(
            one_line("run-01", Some(false), &found(1, 1, 1, 2)),
            "run-01 (failed): looked at 1 of 2 fix files, edited 1 of 2, also edited 2 other files"
        );
        assert_eq!(
            one_line("run-02", None, &found(2, 0, 0, 0)),
            "run-02 (not graded): looked at 2 of 2 fix files, edited 0 of 2"
        );
    }

    #[test]
    fn totals_split_passed_from_failed_runs() {
        // Nothing is known about what it looked at, which is not the same as 0%.
        let mut unknown = found(0, 2, 0, 0);
        unknown.looks_known = false;
        let runs = [
            (Some(false), unknown),
            (Some(true), found(2, 0, 2, 0)),
            (Some(false), found(0, 2, 0, 0)),
            (Some(false), found(1, 1, 1, 0)),
            (None, found(0, 2, 0, 0)),
        ];
        assert_eq!(
            totals(&runs),
            "files looked at, averaged per run: passed runs 100% over 1 runs, failed runs 25% over 2 runs"
        );
    }
}
