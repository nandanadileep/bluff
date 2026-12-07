//! `bluff why <task.toml> <run-folder | batch-folder>`: why each failed run failed.

use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;

use super::{classify, totals};
use crate::retrieval::measure;
use crate::{load, runs};

pub fn show(task: &Path, folder: &Path) -> Result<ExitCode> {
    let task = load::task_with_fix_files(task)?;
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
