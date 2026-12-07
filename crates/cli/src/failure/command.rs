//! `bluff why <task.toml> <run-folder | batch-folder>`: why each failed run failed.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Result, bail};

use super::{classify, totals};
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
