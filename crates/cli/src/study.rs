//! A study file: everything that decides what a study measures, in one file
//! that is committed before the first run. `bluff study study.toml` is then
//! `bluff compare` with those choices, so nobody picks the settings after
//! seeing results.
//!
//! This part only reads the text. `command` reads the file
//! (`crates/cli/tests/architecture.rs` checks it).

mod command;

pub use command::load;

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde::Deserialize;

use crate::args::CompareArgs;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Study {
    /// One task file, or a folder of them.
    pub tasks: PathBuf,
    /// Run only the tasks with these ids. All of them when left out.
    #[serde(default)]
    pub only: Vec<String>,
    pub first: PathBuf,
    pub second: PathBuf,
    /// How many runs each config holds in total, per task.
    pub trials: usize,
    pub max_usd: Option<f64>,
    pub command_limit_secs: Option<u64>,
}

impl Study {
    /// Reads the study. A path in it is taken from the folder the study file is in.
    pub fn parse(text: &str, folder: &Path) -> Result<Study> {
        let mut study: Study = toml::from_str(text)?;
        ensure!(
            study.trials >= 2,
            "trials is {}: one run each says nothing, use 2 or more",
            study.trials
        );
        if let Some(max_usd) = study.max_usd {
            ensure!(
                max_usd.is_finite() && max_usd > 0.0,
                "max_usd must be a number of dollars above 0"
            );
        }
        ensure!(
            study.command_limit_secs != Some(0),
            "command_limit_secs must be 1 or more"
        );
        let mut sorted = study.only.clone();
        sorted.sort_unstable();
        ensure!(
            sorted.windows(2).all(|pair| pair[0] != pair[1]),
            "`only` lists a task twice"
        );
        ensure!(
            study.only.iter().all(|id| !id.is_empty()),
            "`only` has an empty task id"
        );
        for path in [&mut study.tasks, &mut study.first, &mut study.second] {
            *path = folder.join(&*path);
        }
        Ok(study)
    }

    pub fn into_compare(self) -> CompareArgs {
        CompareArgs {
            task: self.tasks,
            only: self.only,
            first: self.first,
            second: self.second,
            trials: self.trials,
            max_usd: self.max_usd,
            command_limit_secs: self.command_limit_secs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
        tasks = "tasks-mined"
        only = ["pandas-aaaa", "pandas-bbbb"]
        first = "configs/default.toml"
        second = "configs/command-code.toml"
        trials = 5
        max_usd = 40.0
        command_limit_secs = 1800
    "#;

    #[test]
    fn a_study_becomes_a_comparison_with_paths_from_its_own_folder() {
        let args = Study::parse(FULL, Path::new("studies/one"))
            .unwrap()
            .into_compare();
        assert_eq!(args.task, Path::new("studies/one/tasks-mined"));
        assert_eq!(args.first, Path::new("studies/one/configs/default.toml"));
        assert_eq!(args.only, ["pandas-aaaa", "pandas-bbbb"]);
        assert_eq!(
            (args.trials, args.max_usd, args.command_limit_secs),
            (5, Some(40.0), Some(1800))
        );
    }

    #[test]
    fn a_study_that_could_be_misread_is_refused() {
        let with = |trials: &str, extra: &str| {
            format!("tasks = \"t\"\nfirst = \"a\"\nsecond = \"b\"\n{trials}\n{extra}")
        };
        assert!(Study::parse(&with("trials = 3", ""), Path::new(".")).is_ok());
        for text in [
            with("trials = 1", ""),
            with("trials = 3", "max_usd = 0"),
            with("trials = 3", "max_usd = -3"),
            with("trials = 3", "command_limit_secs = 0"),
            with("trials = 3", "only = [\"a\", \"a\"]"),
            with("trials = 3", "only = [\"\"]"),
            with("trials = 3", "budget = 5"),
            // There is no default number of runs.
            with("", ""),
        ] {
            assert!(Study::parse(&text, Path::new(".")).is_err(), "{text}");
        }
    }
}
