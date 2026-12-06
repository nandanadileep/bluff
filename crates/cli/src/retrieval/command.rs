//! `bluff retrieval <task.toml> <run-folder | batch-folder>`: for each saved
//! run of the task, did the agent find the files the real fix changed?

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use bluff_core::{Outcome, TestGroup, TrialResult};

use super::{Retrieval, measure};
use crate::{load, trace};

pub fn show(task: &Path, runs: &Path) -> Result<ExitCode> {
    let task = load::tasks(task, false)?.remove(0);
    if task.fix_files.is_empty() {
        bail!(
            "task {} has no fix_files: it was written before they were recorded, \
             and a task written by hand has to list them",
            task.id
        );
    }
    let mut measured = Vec::new();
    for (name, trace_path) in trace::find(runs)? {
        let folder = trace_path.parent().context("a trace has a folder")?;
        let text = std::fs::read_to_string(&trace_path)
            .with_context(|| format!("could not read {}", trace_path.display()))?;
        let summary = trace::summarize(&text)
            .with_context(|| format!("{} is not a known trace format", trace_path.display()))?;
        let patch = saved_patch(folder);
        let passed = passed(folder);
        let found = measure(&task.fix_files, &summary, patch.as_deref());
        println!("{}", one_line(&name, passed, &found));
        for file in &found.missed {
            println!("  missed {file}");
        }
        measured.push((passed, found));
    }
    if let [_, _, ..] = measured.as_slice() {
        println!("{}", totals(&measured));
    }
    Ok(ExitCode::SUCCESS)
}

/// The agent's kept changes. A graded run always saves its test output, so a
/// run with that file but no patch kept nothing. A run with neither was saved
/// before bluff kept evidence, and its patch is unknown.
fn saved_patch(folder: &Path) -> Option<String> {
    match std::fs::read_to_string(folder.join("patch.diff")) {
        Ok(patch) => Some(patch),
        Err(_) if folder.join("grade.log").is_file() => Some(String::new()),
        Err(_) => None,
    }
}

/// How a run was graded, if its `result.json` is next to the trace. An infra
/// error says nothing about the agent, so it counts as not known.
fn passed(folder: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(folder.join("result.json")).ok()?;
    match TrialResult::from_json(&text).ok()?.outcome {
        Outcome::Pass => Some(true),
        Outcome::InfraError { .. } => None,
        Outcome::Fail {
            group: TestGroup::FailToPass | TestGroup::PassToPass,
        }
        | Outcome::Timeout
        | Outcome::AgentCrash { .. } => Some(false),
    }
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
    line
}

fn totals(measured: &[(Option<bool>, Retrieval)]) -> String {
    let mean = |group: Option<bool>| {
        let recalls: Vec<f64> = measured
            .iter()
            .filter(|(passed, _)| *passed == group)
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
        }
    }

    #[test]
    fn a_missing_patch_is_empty_only_when_the_run_kept_its_evidence() {
        let folder = tempfile::TempDir::new().unwrap();
        // Saved before bluff kept evidence: neither file, so unknown.
        assert_eq!(saved_patch(folder.path()), None);
        // A graded run that changed nothing has the test output but no patch.
        std::fs::write(folder.path().join("grade.log"), "1 passed\n").unwrap();
        assert_eq!(saved_patch(folder.path()), Some(String::new()));
        std::fs::write(folder.path().join("patch.diff"), "diff --git a/x b/x\n").unwrap();
        assert_eq!(
            saved_patch(folder.path()).as_deref(),
            Some("diff --git a/x b/x\n")
        );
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
        let runs = [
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
