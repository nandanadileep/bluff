//! Keeps the built environment of a task between runs.
//!
//! Building a repo can take longer than the agent's whole run, and every run
//! needs two fresh copies of it. For a task with `reuse_setup`, the first run
//! builds each copy once and saves it. Every later run gets a copy of the saved
//! one in seconds.
//!
//! A built repo cannot be moved: a virtual environment and an editable install
//! record absolute paths. So each copy has a fixed path, and a task has two:
//! one for the agent, which has no tests, and one for grading, which has them.
//! The folder is deleted when its run is done with it, so nothing the agent did
//! reaches the next run, and the agent never finds a grading folder with the
//! hidden tests next to its own. A lock held for the whole run refuses a second
//! `bluff` on the same task.
//!
//! The cache is outside the folder `bluff` runs in, so the task files and the
//! results of earlier runs are not a few folders up from the agent.
//!
//! What it does not do: it does not notice that the world changed. A cached
//! environment keeps the package versions it was built with, which is what a
//! study wants. Delete the folder to build again.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use bluff_core::{Task, hash_hex};

use crate::checkout::{Checkout, Lock, copy_tree, unlock};
use crate::shell;

/// The two copies of a task's environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// For the agent: the base commit, built, without the tests.
    Agent,
    /// For grading and the baseline check: built, tests added on top.
    Grade,
}

impl Slot {
    fn name(self) -> &'static str {
        match self {
            Slot::Agent => "agent",
            Slot::Grade => "grade",
        }
    }
}

#[derive(Clone, Debug)]
pub struct EnvCache {
    root: PathBuf,
}

impl EnvCache {
    /// The cache in your home folder: `$XDG_CACHE_HOME/bluff` or `~/.cache/bluff`.
    pub fn in_home() -> Result<EnvCache> {
        let folder = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let root = folder("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(folder("HOME")?).join(".cache")))
            .context("HOME is not set, so there is no place to keep built environments")?;
        EnvCache::new(&root.join("bluff"))
    }

    /// The cache kept in the folder `root`, which is made when needed.
    pub fn new(root: &Path) -> Result<EnvCache> {
        // The agent sees absolute paths, and so must the saved environment.
        let root = std::path::absolute(root)
            .with_context(|| format!("could not find the path of {}", root.display()))?;
        Ok(EnvCache { root })
    }

    /// The folder of the task's environment, made when needed.
    fn folder(&self, task: &Task) -> Result<PathBuf> {
        // The environment depends on exactly these. Change one and it is built again.
        let key = hash_hex(&format!(
            "{}\n{}\n{}",
            task.repo, task.base_commit, task.setup_command
        ));
        let folder = self.root.join(&key[..16]);
        fs::create_dir_all(&folder)
            .with_context(|| format!("could not create {}", folder.display()))?;
        Ok(folder)
    }

    /// Claims the task's environment. Taken before a run starts and held until it
    /// is graded, so a conflict can never throw away an agent's paid work.
    pub fn lock(&self, task: &Task) -> Result<Lock> {
        Lock::acquire(&self.folder(task)?.join("lock"))
    }

    /// A built checkout of the task for `slot`, from the cache when it has one.
    /// The caller holds the `lock`.
    pub fn checkout(&self, task: &Task, slot: Slot, limit: Duration) -> Result<Checkout> {
        let folder = self.folder(task)?;
        // `bluff-` in the name lets a trace's paths be compared between runs.
        let live = folder.join(format!("bluff-{}", slot.name()));
        let saved = folder.join(format!("{}-built", slot.name()));
        if live.exists() {
            unlock(&live)?;
            fs::remove_dir_all(&live)
                .with_context(|| format!("could not remove {}", live.display()))?;
        }
        if saved.exists() {
            copy_tree(&saved, &live)?;
            return Ok(Checkout::at(&live));
        }

        let checkout = Checkout::create_at(&live, &task.repo, &task.base_commit)?;
        shell::setup(&task.setup_command, checkout.path(), limit)?;
        // Saved under another name and then renamed, so a stop halfway
        // never leaves a copy that looks complete.
        let partial = folder.join(format!("{}-partial", slot.name()));
        if partial.exists() {
            fs::remove_dir_all(&partial)?;
        }
        copy_tree(checkout.path(), &partial)?;
        fs::rename(&partial, &saved)
            .with_context(|| format!("could not save {}", saved.display()))?;
        Ok(checkout)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::checkout::tests::{commit, empty_repo};

    const LIMIT: Duration = Duration::from_secs(20);

    /// A task whose setup counts its runs in `counter` and records the folder it ran in.
    fn task(repo: &TempDir, counter: &Path) -> Task {
        fs::write(repo.path().join("code.txt"), "base\n").unwrap();
        Task {
            id: "t".into(),
            repo: repo.path().to_str().unwrap().into(),
            base_commit: commit(repo.path(), "base"),
            instruction: String::new(),
            setup_command: format!("echo x >> {}; pwd > built_at", counter.display()),
            reuse_setup: true,
            fail_to_pass: "true".into(),
            pass_to_pass: "true".into(),
            protected_paths: Vec::new(),
            test_commit: None,
            fix_files: Vec::new(),
            timeout_secs: 5,
        }
    }

    fn setups(counter: &Path) -> usize {
        fs::read_to_string(counter).map_or(0, |text| text.lines().count())
    }

    #[test]
    fn a_task_is_built_once_per_slot_and_every_copy_starts_clean_at_the_same_path() {
        let repo = empty_repo();
        let scratch = TempDir::new().unwrap();
        let counter = scratch.path().join("count");
        let task = task(&repo, &counter);
        let cache = EnvCache::new(&scratch.path().join("cache")).unwrap();

        let first = cache.checkout(&task, Slot::Agent, LIMIT).unwrap();
        let path = first.path().to_path_buf();
        assert_eq!(setups(&counter), 1);
        // The agent's work, which the next run must not see.
        fs::write(path.join("junk"), "left by the agent").unwrap();
        fs::write(path.join("code.txt"), "changed\n").unwrap();
        drop(first);
        assert!(!path.exists(), "nothing is left for another run to find");

        let second = cache.checkout(&task, Slot::Agent, LIMIT).unwrap();
        assert_eq!(setups(&counter), 1, "the saved copy was used");
        assert_eq!(second.path(), path, "a built repo cannot move");
        assert!(!path.join("junk").exists());
        assert_eq!(fs::read_to_string(path.join("code.txt")).unwrap(), "base\n");
        // What setup recorded about where it ran is still true.
        let built_at = fs::read_to_string(path.join("built_at")).unwrap();
        assert_eq!(Path::new(built_at.trim()), path.canonicalize().unwrap());
        drop(second);

        // The grading copy is another slot, built once as well.
        let grade = cache.checkout(&task, Slot::Grade, LIMIT).unwrap();
        assert_ne!(grade.path(), path);
        assert_eq!(setups(&counter), 2);
        drop(grade);
        cache.checkout(&task, Slot::Grade, LIMIT).unwrap();
        assert_eq!(setups(&counter), 2);
    }

    #[test]
    fn a_different_setup_or_commit_is_built_again() {
        let repo = empty_repo();
        let scratch = TempDir::new().unwrap();
        let counter = scratch.path().join("count");
        let mut task = task(&repo, &counter);
        let cache = EnvCache::new(&scratch.path().join("cache")).unwrap();
        cache.checkout(&task, Slot::Agent, LIMIT).unwrap();
        task.setup_command.push_str("; true");
        cache.checkout(&task, Slot::Agent, LIMIT).unwrap();
        assert_eq!(setups(&counter), 2);
    }

    #[test]
    fn a_second_user_of_the_same_task_is_refused() {
        let repo = empty_repo();
        let scratch = TempDir::new().unwrap();
        let task = task(&repo, &scratch.path().join("count"));
        let cache = EnvCache::new(&scratch.path().join("cache")).unwrap();
        let held = cache.lock(&task).unwrap();
        let refused = cache.lock(&task).unwrap_err();
        // The runner tells this apart from a broken task.
        assert!(refused.is::<crate::checkout::Busy>(), "{refused:#}");
        drop(held);
        drop(cache.lock(&task).unwrap());

        // A claim left by a program that died without letting go is taken over,
        // and so is one that holds no pid at all.
        let file = cache.folder(&task).unwrap().join("lock");
        for stale in ["4000000", ""] {
            fs::write(&file, stale).unwrap();
            drop(cache.lock(&task).unwrap());
        }
    }

    #[test]
    fn a_setup_that_fails_leaves_nothing_saved() {
        let repo = empty_repo();
        let scratch = TempDir::new().unwrap();
        let counter = scratch.path().join("count");
        let mut task = task(&repo, &counter);
        // The same command fails the first time and works the second.
        let flag = scratch.path().join("flag");
        task.setup_command = format!(
            "echo x >> {}; test -f {flag} || {{ touch {flag}; exit 1; }}",
            counter.display(),
            flag = flag.display()
        );
        let cache = EnvCache::new(&scratch.path().join("cache")).unwrap();
        assert!(cache.checkout(&task, Slot::Agent, LIMIT).is_err());
        // Nothing was saved, so the next run builds again instead of trusting it.
        let built = cache.checkout(&task, Slot::Agent, LIMIT);
        assert!(built.is_ok(), "{:#}", built.err().unwrap());
        assert_eq!(setups(&counter), 2);
    }
}
