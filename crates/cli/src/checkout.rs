use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tempfile::TempDir;

/// A task's code at its base commit, in a temporary folder that is deleted on drop.
///
/// It holds the base commit and its ancestors only. Later commits may contain
/// the solution, so they are never downloaded.
pub struct Checkout {
    dir: TempDir,
}

/// git also accepts branch names and short SHAs, which can change meaning later.
fn check_sha(name: &str, sha: &str) -> Result<()> {
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "{name} must be a full 40-character commit SHA, got `{sha}`"
    );
    Ok(())
}

/// How long to wait before each new try of a fetch that failed on the network.
const FETCH_RETRY_WAITS: [Duration; 3] = [
    Duration::from_secs(3),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

/// Whether a git error looks like a dropped connection that may work next time.
/// A wrong SHA or a missing repo is not one, and retrying it would only wait.
fn is_network_error(message: &str) -> bool {
    [
        "RPC failed",
        "early EOF",
        "unexpected disconnect",
        "Connection reset",
        "Connection timed out",
        "Could not resolve host",
        "Failed to connect",
        "remote end hung up",
        "HTTP/2 stream",
        "SSL_ERROR",
        "TLS",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// Fetches one commit, trying again after a dropped connection.
fn fetch(git_dir: &Path, repo: &str, commit: &str) -> Result<()> {
    let mut waits = FETCH_RETRY_WAITS.iter();
    loop {
        // `--git-dir` instead of `-C`, so a relative `repo` path still resolves from here.
        // `--` stops a task file from passing options to git.
        let result = run(git()
            .arg("--git-dir")
            .arg(git_dir)
            .args(["fetch", "--quiet", "--no-tags", "--"])
            .arg(repo)
            .arg(commit));
        match (result, waits.next()) {
            (Ok(_), _) => return Ok(()),
            (Err(error), Some(wait)) if is_network_error(&format!("{error:#}")) => {
                eprintln!(
                    "  fetch of {commit:.8} failed, trying again in {}s",
                    wait.as_secs()
                );
                std::thread::sleep(*wait);
            }
            (Err(error), _) => return Err(error),
        }
    }
}

impl Checkout {
    pub fn create(repo: &str, base_commit: &str) -> Result<Self> {
        check_sha("base_commit", base_commit)?;

        let dir = TempDir::with_prefix("bluff-").context("could not create a temporary folder")?;
        let git_dir = dir.path().join(".git");

        run(git().args(["init", "--quiet"]).arg(dir.path()))?;
        fetch(&git_dir, repo, base_commit)?;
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

    /// Adds the files of `test_commit` that match `patterns` on top of the base
    /// commit, as one new commit made here.
    ///
    /// The files go through a separate temporary repo, so the rest of
    /// `test_commit`, which holds the fix, is never in this checkout's git data.
    pub fn add_tests(&self, repo: &str, test_commit: &str, patterns: &[String]) -> Result<()> {
        check_sha("test_commit", test_commit)?;
        let staging =
            TempDir::with_prefix("bluff-tests-").context("could not create a temporary folder")?;
        let git_dir = staging.path().join(".git");
        run(git().args(["init", "--quiet"]).arg(staging.path()))?;
        run(git()
            .arg("--git-dir")
            .arg(&git_dir)
            .args(["fetch", "--quiet", "--no-tags", "--"])
            .arg(repo)
            .arg(test_commit))?;
        let staging_git = || {
            let mut command = git();
            command.arg("--git-dir").arg(&git_dir);
            command
        };
        run(staging_git().args(["read-tree", test_commit]))?;
        // A pattern that matches nothing here is fine: it may match files at the base commit.
        let listed = run(staging_git()
            .args(["ls-files", "-z", "--"])
            .args(crate::changes::pathspecs(patterns)))?;
        let files: Vec<&str> = listed.split('\0').filter(|file| !file.is_empty()).collect();
        ensure!(
            !files.is_empty(),
            "test_commit has no file matching protected_paths"
        );
        run(staging_git()
            .arg("--work-tree")
            .arg(self.path())
            .args(["checkout-index", "--force", "--"])
            .args(&files))?;
        for file in files {
            // `:(literal)` so that a file name is never read as a pattern.
            run(git()
                .arg("-C")
                .arg(self.path())
                .args(["add", "--force", "--"])
                .arg(format!(":(literal){file}")))?;
        }
        run(git()
            .arg("-C")
            .arg(self.path())
            .args([
                "-c",
                "user.name=bluff",
                "-c",
                "user.email=bluff@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--no-verify",
            ])
            .args(["-m", "add the tests"]))?;
        Ok(())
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

    #[test]
    fn only_a_dropped_connection_is_tried_again() {
        let reset = "git failed: error: RPC failed; curl 56 Recv failure: Connection reset by peer";
        assert!(is_network_error(reset));
        let missing = "git failed: fatal: remote error: upload-pack: not our ref";
        assert!(!is_network_error(missing));
    }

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
    fn checks_out_the_base_commit_without_later_ones() {
        let (source, [old, base, solution]) = source_repo();
        let checkout = Checkout::create(source.path().to_str().unwrap(), &base).unwrap();
        let has = |sha: &str| {
            run(git()
                .arg("-C")
                .arg(checkout.path())
                .args(["cat-file", "-e", sha]))
            .is_ok()
        };

        let contents = std::fs::read_to_string(checkout.path().join("file.txt")).unwrap();
        assert_eq!(contents, "base");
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
