//! Reads task and config files.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use bluff_core::{Config, Task, check_id};

/// The tasks to run. A folder of `compare` is every `*.toml` file in it, sorted
/// by name, and the ids must differ because they label the output.
pub fn tasks(path: &Path, allow_folder: bool) -> Result<Vec<Task>> {
    if !(allow_folder && path.is_dir()) {
        return Ok(vec![task(path)?]);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(path)
        .with_context(|| format!("could not read the folder {}", path.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<_>>()?;
    files.retain(|file| {
        file.extension()
            .is_some_and(|extension| extension == "toml")
    });
    files.sort();
    ensure!(
        !files.is_empty(),
        "no .toml task files in {}",
        path.display()
    );
    let tasks = files
        .iter()
        .map(|file| task(file))
        .collect::<Result<Vec<Task>>>()?;
    let mut ids: Vec<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
    ids.sort_unstable();
    if let Some(pair) = ids.windows(2).find(|pair| pair[0] == pair[1]) {
        anyhow::bail!("two tasks in {} have the id `{}`", path.display(), pair[0]);
    }
    Ok(tasks)
}

fn task(path: &Path) -> Result<Task> {
    let task: Task = read_toml(path, "task")?;
    check_id(&task.id, "task")?;
    Ok(task)
}

pub fn config(path: &Path) -> Result<Config> {
    let config: Config = read_toml(path, "config")?;
    config
        .check()
        .with_context(|| format!("invalid config file {}", path.display()))?;
    Ok(config)
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path, what: &str) -> Result<T> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {what} file {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("invalid {what} file {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_folder(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(name)
    }

    #[test]
    fn every_committed_task_file_loads_and_the_mined_ones_say_what_the_fix_changed() {
        let written = tasks(&repo_folder("tasks"), true).unwrap();
        assert!(!written.is_empty());
        let mined = tasks(&repo_folder("tasks-mined"), true).unwrap();
        assert!(mined.len() >= 30, "layer 4 needs 30 or more tasks");
        for task in &mined {
            assert!(!task.fix_files.is_empty(), "{} has no fix_files", task.id);
            assert!(
                task.fix_files.iter().all(|file| file.ends_with(".py")),
                "{}",
                task.id
            );
        }
    }

    #[test]
    fn adding_fix_files_did_not_change_the_fingerprint_of_a_task_that_was_run() {
        // The fingerprints saved with real runs of these two tasks, before the field existed.
        for (id, saved) in [
            (
                "pandas-cce72e58",
                "8319d0b2453d133efd9dcd9daa6f207aa444e7272888503814b7d8b700348337",
            ),
            (
                "pandas-b3fac8bb",
                "b980507687fc0c40cdf995574fdee579d3fa5fe0e9d522bb0ba5888d69f60345",
            ),
        ] {
            let path = repo_folder("tasks-mined").join(format!("{id}.toml"));
            assert_eq!(task(&path).unwrap().fingerprint(), saved, "{id}");
        }
    }
}
