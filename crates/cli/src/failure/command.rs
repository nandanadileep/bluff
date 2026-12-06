//! `bluff why <task.toml> <run-folder | batch-folder>`: why each failed run failed.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Result, bail};

use super::{Why, classify};
use crate::retrieval::measure;
use crate::{load, runs};

pub fn show(task: &Path, folder: &Path) -> Result<ExitCode> {
    let task = load::tasks(task, false)?.remove(0);
    if task.fix_files.is_empty() {
        bail!(
            "task {} has no fix_files: it was written before they were recorded, \
             and a task written by hand has to list them",
            task.id
        );
    }
    let mut reasons = Vec::new();
    for run in runs::load(folder)? {
        let found = measure(&task.fix_files, &run.trace, run.patch.as_deref());
        let why = classify(run.outcome.as_ref(), &run.trace, &found);
        println!("{}: {}", run.name, why.label());
        reasons.push(why);
    }
    if reasons.len() > 1 {
        print!("{}", totals(&reasons));
    }
    Ok(ExitCode::SUCCESS)
}

/// How many runs got each reason, most common first.
fn totals(reasons: &[Why]) -> String {
    let mut counts: BTreeMap<Why, usize> = BTreeMap::new();
    for why in reasons {
        *counts.entry(*why).or_default() += 1;
    }
    let mut counts: Vec<(Why, usize)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut text = format!("{} runs:\n", reasons.len());
    for (why, count) in counts {
        text += &format!("  {count} {}\n", why.label());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_totals_list_the_commonest_reason_first() {
        let reasons = [
            Why::Passed,
            Why::NeverFoundTheFile,
            Why::Passed,
            Why::RanOutOfTurns,
            Why::Passed,
            Why::NeverFoundTheFile,
        ];
        assert_eq!(
            totals(&reasons),
            "6 runs:\n  3 passed\n  2 never found the right file\n  1 ran out of turns\n"
        );
    }
}
