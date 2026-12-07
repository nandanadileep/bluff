use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tempfile::TempDir;

/// A task's code at its base commit, in a temporary folder that is deleted on drop.
///
/// It holds the base commit and its ancestors only. Later commits may contain
/// the solution, so they are never downloaded.
pub struct Checkout {
    home: Home,
    /// Held while this checkout is in use, for one that lives at a fixed path.
    _lock: Option<Lock>,
}

/// Where a checkout lives.
enum Home {
    /// A new temporary folder, deleted on drop.
    Temp(TempDir),
    /// A folder at a fixed path, which the next user of the path replaces.
    Fixed(PathBuf),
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
        fill(dir.path(), repo, base_commit)?;
        Ok(Self {
            home: Home::Temp(dir),
            _lock: None,
        })
    }

    /// Like `create`, in the folder `path` that must not exist yet. The folder
    /// stays when the checkout is dropped.
    pub fn create_at(path: &Path, repo: &str, base_commit: &str, lock: Lock) -> Result<Self> {
        check_sha("base_commit", base_commit)?;
        std::fs::create_dir_all(path)
            .with_context(|| format!("could not create {}", path.display()))?;
        fill(path, repo, base_commit)?;
        Ok(Self::at(path, lock))
    }

    /// A checkout that is already in `path`, such as a copy of one made earlier.
    pub fn at(path: &Path, lock: Lock) -> Self {
        Self {
            home: Home::Fixed(path.to_path_buf()),
            _lock: Some(lock),
        }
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
        match &self.home {
            Home::Temp(dir) => dir.path(),
            Home::Fixed(path) => path,
        }
    }
}

/// Claims a path for as long as it lives. The claim is a file that holds the
/// pid of the program that made it, so a program that died without letting go
/// does not block the path for ever.
///
/// It is not a `flock`: a program started in another thread shares the locked
/// file with its parent until it begins to run, and that made a lock held
/// by one run look held by two.
#[derive(Debug)]
pub struct Lock {
    path: PathBuf,
}

impl Lock {
    pub fn acquire(path: &Path) -> Result<Lock> {
        // One try after removing a claim that nobody holds any more.
        for _ in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut file) => {
                    write!(file, "{}", std::process::id())?;
                    return Ok(Lock {
                        path: path.to_path_buf(),
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let text = std::fs::read_to_string(path).unwrap_or_default();
                    if text.trim().parse::<u32>().is_ok_and(is_running) {
                        bail!(
                            "another bluff is using the environment of this task ({}). \
                             Wait for it, or run the tasks one command at a time",
                            path.display()
                        );
                    }
                    // Not a pid, or a program that is gone: the claim is stale.
                    let _ = std::fs::remove_file(path);
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not create {}", path.display()));
                }
            }
        }
        bail!("could not claim {}", path.display())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn is_running(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// Fetches the base commit into the empty folder `dir` and checks it out.
fn fill(dir: &Path, repo: &str, base_commit: &str) -> Result<()> {
    let git_dir = dir.join(".git");
    run(git().args(["init", "--quiet"]).arg(dir))?;
    fetch(&git_dir, repo, base_commit)?;
    run(git()
        .arg("-C")
        .arg(dir)
        .args(["checkout", "--quiet", "--detach", base_commit]))?;
    // This file records where the code came from.
    std::fs::remove_file(git_dir.join("FETCH_HEAD")).context("could not remove FETCH_HEAD")?;
    Ok(())
}

/// Copies the folder `from` to `to`, which must not exist, keeping links,
/// permissions and times. Where the disk can share data between copies, it does,
/// so a copy of a big built repo takes seconds.
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    let copy = |flags: &[&str]| {
        Command::new("cp")
            .args(flags)
            .arg(from)
            .arg(to)
            .output()
            .context("could not start cp")
    };
    let flags: &[&str] = if cfg!(target_os = "macos") {
        &["-c", "-a"]
    } else {
        &["-a", "--reflink=auto"]
    };
    let mut output = copy(flags)?;
    if !output.status.success() && cfg!(target_os = "macos") {
        // Not a disk that can share data: a plain copy.
        let _ = std::fs::remove_dir_all(to);
        output = copy(&["-a"])?;
    }
    ensure!(
        output.status.success(),
        "could not copy {} to {}: {}",
        from.display(),
        to.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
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
