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
