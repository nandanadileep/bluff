//! `bluff study <study.toml>`: reads the study file.

use std::path::Path;

use anyhow::{Context, Result};

use super::Study;
use crate::args::CompareArgs;

pub fn load(path: &Path) -> Result<CompareArgs> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read the study file {}", path.display()))?;
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let study = Study::parse(&text, folder)
        .with_context(|| format!("invalid study file {}", path.display()))?;
    Ok(study.into_compare())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_committed_study_loads_and_points_at_real_files() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studies");
        let mut checked = 0;
        for entry in std::fs::read_dir(folder).unwrap() {
            let file = entry.unwrap().path();
            let args = load(&file).unwrap();
            assert!(args.first.is_file() && args.second.is_file(), "{file:?}");
            let tasks = crate::load::tasks(&args.task, true).unwrap();
            for id in &args.only {
                assert!(tasks.iter().any(|task| &task.id == id), "{file:?}: {id}");
            }
            checked += 1;
        }
        assert!(checked >= 2);
    }
}
