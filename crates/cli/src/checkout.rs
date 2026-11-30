use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use tempfile::TempDir;

/// A task's code at its base commit, in a temporary folder that is deleted on drop.
///
/// It holds the base commit and its ancestors only. Later commits may contain
/// the solution, so they are never downloaded.
pub struct Checkout {
    dir: TempDir,
}

impl Checkout {
    pub fn create(repo: &str, base_commit: &str) -> Result<Self> {
        // git also accepts branch names and short SHAs, which can change meaning later.
        ensure!(
            base_commit.len() == 40 && base_commit.bytes().all(|b| b.is_ascii_hexdigit()),
            "base_commit must be a full 40-character commit SHA, got `{base_commit}`"
        );

        let dir = TempDir::with_prefix("bluff-").context("could not create a temporary folder")?;
        let git_dir = dir.path().join(".git");

        run(git().args(["init", "--quiet"]).arg(dir.path()))?;
        // `--git-dir` instead of `-C`, so a relative `repo` path still resolves from here.
        // `--` stops a task file from passing options to git.
        run(git()
            .arg("--git-dir")
            .arg(&git_dir)
            .args(["fetch", "--quiet", "--no-tags", "--"])
            .arg(repo)
            .arg(base_commit))?;
        run(git().arg("-C").arg(dir.path()).args([
            "checkout",
            "--quiet",
            "--detach",
            base_commit,
        ]))?;
        // This file records where the code came from.
        std::fs::remove_file(git_dir.join("FETCH_HEAD")).context("could not remove FETCH_HEAD")?;

        Ok(Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        // A folder the agent locked could not be deleted.
        let _ = unlock(self.path());
    }
}

/// Gives you back the access to `dir` and everything in it that the agent removed.
pub fn unlock(dir: &Path) -> Result<()> {
    let mut paths = vec![dir.to_path_buf()];
    while let Some(path) = paths.pop() {
        let found = path.symlink_metadata()?;
        // Changing a symlink's permissions would change whatever it points to.
        if found.is_symlink() {
            continue;
        }
        let needed = if found.is_dir() { 0o700 } else { 0o400 };
        let mut permissions = found.permissions();
        if permissions.mode() & needed != needed {
            permissions.set_mode(permissions.mode() | needed);
            std::fs::set_permissions(&path, permissions)?;
        }
        if found.is_dir() {
            for entry in std::fs::read_dir(path)? {
                paths.push(entry?.path());
            }
        }
    }
    Ok(())
}

pub fn git() -> Command {
    let mut command = Command::new("git");
    // Fail instead of waiting forever for a password.
    command.env("GIT_TERMINAL_PROMPT", "0");
    command
}

pub fn run(command: &mut Command) -> Result<String> {
    let output = command.output().context("could not start git")?;
    if !output.status.success() {
        bail!(
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn empty_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        run(git().arg("init").arg("--quiet").arg(dir.path())).unwrap();
        dir
    }

    /// Writes `file.txt`, commits everything in the folder and returns the SHA.
    pub fn commit(repo: &Path, contents: &str) -> String {
        std::fs::write(repo.join("file.txt"), contents).unwrap();
        run(git().arg("-C").arg(repo).args(["add", "."])).unwrap();
        run(git()
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "commit", "--quiet", "-m"])
            .arg(contents))
        .unwrap();
        run(git().arg("-C").arg(repo).args(["rev-parse", "HEAD"])).unwrap()
    }

    /// A repo with three commits. Returns the folder and the SHAs, oldest first.
    fn source_repo() -> (TempDir, [String; 3]) {
        let dir = empty_repo();
        let shas = ["old", "base", "solution"].map(|contents| commit(dir.path(), contents));
        (dir, shas)
    }

    #[test]
    fn checks_out_the_base_commit_and_deletes_it_on_drop() {
        let (source, [_, base, _]) = source_repo();
        let checkout = Checkout::create(source.path().to_str().unwrap(), &base).unwrap();
        let path = checkout.path().to_path_buf();

        let contents = std::fs::read_to_string(path.join("file.txt")).unwrap();
        assert_eq!(contents, "base");

        drop(checkout);
        assert!(!path.exists());
    }

    #[test]
    fn contains_earlier_commits_but_not_later_ones() {
        let (source, [old, base, solution]) = source_repo();
        let checkout = Checkout::create(source.path().to_str().unwrap(), &base).unwrap();
        let has = |sha: &str| {
            run(git()
                .arg("-C")
                .arg(checkout.path())
                .args(["cat-file", "-e", sha]))
            .is_ok()
        };

        assert!(has(&old));
        assert!(has(&base));
        assert!(!has(&solution));
    }

    #[test]
    fn does_not_record_where_the_code_came_from() {
        let (source, [_, base, _]) = source_repo();
        let repo = source.path().to_str().unwrap();
        let checkout = Checkout::create(repo, &base).unwrap();

        let found = Command::new("grep")
            .args(["-r", "-F", "-q", repo])
            .arg(checkout.path())
            .status()
            .unwrap();
        assert_eq!(found.code(), Some(1), "source path found in the checkout");
    }

    #[test]
    fn rejects_anything_but_an_existing_full_sha() {
        let (source, [_, base, _]) = source_repo();
        let repo = source.path().to_str().unwrap();
        let missing = "0".repeat(40);

        for bad in [missing.as_str(), &base[..7], "HEAD"] {
            assert!(Checkout::create(repo, bad).is_err(), "accepted {bad}");
        }
    }
}
