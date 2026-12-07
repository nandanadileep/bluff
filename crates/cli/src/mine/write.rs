//! Turns verified candidates into task files that `bluff run` and `bluff
//! compare` read.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use bluff_core::{Task, check_id};

use super::verify::Verified;
use super::{Kind, TEST_FOLDERS, kind};

/// How long the agent gets for one run of a mined task.
const TIMEOUT_SECS: u64 = 900;

/// Test settings that pytest reads. The agent must not be able to change them,
/// unless the fix itself changed that file: it would then be taken from the fix.
const TEST_SETTINGS: [&str; 7] = [
    "pytest.ini",
    ".pytest.ini",
    "pytest.toml",
    ".pytest.toml",
    "tox.ini",
    "setup.cfg",
    "pyproject.toml",
];

/// `path` as a git glob that matches only that file.
fn literal_glob(path: &str) -> String {
    let mut glob = String::new();
    for c in path.chars() {
        if "\\*?[]".contains(c) {
            glob.push('\\');
        }
        glob.push(c);
    }
    glob
}

fn protected_paths(verified: &Verified) -> Vec<String> {
    let changed = |name: &str| {
        verified
            .candidate
            .commit
            .files
            .iter()
            .any(|file| file.path.rsplit('/').next() == Some(name))
    };
    let mut paths: Vec<String> = verified
        .checked
        .test_files
        .iter()
        .map(|path| literal_glob(path))
        .collect();
    paths.extend(["**/test_*.py", "**/*_test.py", "**/conftest.py"].map(String::from));
    // Helpers and data that the tests use.
    paths.extend(TEST_FOLDERS.map(|folder| format!("**/{folder}/**")));
    paths.extend(
        TEST_SETTINGS
            .iter()
            .filter(|name| !changed(name))
            .map(|name| format!("**/{name}")),
    );
    paths
}

/// What the tasks of one repo share.
pub struct Origin<'a> {
    /// The repo's name.
    pub name: &'a str,
    /// Where git fetches it from.
    pub url: &'a str,
    pub setup: &'a str,
    pub reuse_setup: bool,
}

fn task_for(origin: &Origin, verified: &Verified) -> Task {
    let commit = &verified.candidate.commit;
    // Ids may not contain a dot, and two fixes of one issue must not share an id.
    let id = format!(
        "{}-{}",
        origin.name.to_lowercase().replace('.', "-"),
        &commit.sha[..8]
    );
    Task {
        id,
        repo: origin.url.to_string(),
        base_commit: commit.parent.clone(),
        instruction: verified.candidate.issue.instruction(),
        setup_command: origin.setup.to_string(),
        reuse_setup: origin.reuse_setup,
        fail_to_pass: verified.checked.fail_to_pass.clone(),
        pass_to_pass: verified.checked.pass_to_pass.clone(),
        protected_paths: protected_paths(verified),
        test_commit: Some(commit.sha.clone()),
        fix_files: commit
            .files
            .iter()
            .filter(|file| kind(&file.path) == Kind::Source)
            .map(|file| file.path.clone())
            .collect(),
        timeout_secs: TIMEOUT_SECS,
    }
}

/// The file's text: where the task came from, then the task.
fn render(url: &str, verified: &Verified, task: &Task) -> Result<String> {
    let commit = &verified.candidate.commit;
    Ok(format!(
        "# Mined by bluff. The fix: {url}/commit/{}\n# The issue: {}\n# Review: {}\n{}",
        commit.sha,
        verified.candidate.issue.url,
        verified.checked.review.describe(),
        toml::to_string_pretty(task)?
    ))
}

/// Writes the task's file into `dir` and returns its path. A file that is already
/// there is kept, so a task that was measured keeps meaning the same thing, and
/// the answer is `None`.
pub fn write(dir: &Path, origin: &Origin, verified: &Verified) -> Result<Option<PathBuf>> {
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let task = task_for(origin, verified);
    check_id(&task.id, "task")?;
    let path = dir.join(format!("{}.toml", task.id));
    if path.exists() {
        println!("  {} already exists, kept", path.display());
        return Ok(None);
    }
    fs::write(&path, render(origin.url, verified, &task)?)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::checkout::{git, run};
    use crate::mine::issues::Issue;
    use crate::mine::verify::{Checked, Review};
    use crate::mine::{Candidate, Commit, FileChange};

    fn verified(changed: &[&str]) -> Verified {
        Verified {
            candidate: Candidate {
                commit: Commit {
                    sha: "a".repeat(40),
                    parent: "b".repeat(40),
                    message: "Fix (#1)".into(),
                    files: changed
                        .iter()
                        .map(|path| FileChange {
                            path: path.to_string(),
                            lines: 1,
                        })
                        .collect(),
                },
                issue: Issue {
                    number: 1,
                    title: "avg crashes".into(),
                    body: "with \"quotes\"\nand lines".into(),
                    url: "https://github.com/o/n/issues/1".into(),
                    labels: Vec::new(),
                },
            },
            checked: Checked {
                review: Review {
                    test_functions: 4,
                    test_lines: 40,
                    source_lines: 3,
                },
                test_files: vec!["tests/test_[1].py".into()],
                fail_to_pass: "python -m pytest 'tests/test_[1].py'".into(),
                pass_to_pass: "python -m pytest".into(),
            },
        }
    }

    #[test]
    fn a_written_task_reads_back_as_the_same_task() {
        let one = verified(&["pkg/a.py", "tests/test_[1].py", "pyproject.toml"]);
        let origin = Origin {
            name: "My.Repo",
            url: "https://github.com/o/My.Repo",
            setup: "pip install -e .",
            reuse_setup: true,
        };
        let task = task_for(&origin, &one);
        let text = render("https://github.com/o/My.Repo", &one, &task).unwrap();
        let back: Task = toml::from_str(&text).unwrap();
        assert_eq!(back.fingerprint(), task.fingerprint());
        assert!(back.reuse_setup);
        assert_eq!(
            back.instruction,
            "avg crashes\n\nwith \"quotes\"\nand lines"
        );
        assert_eq!(back.test_commit, Some("a".repeat(40)));
        // Source files only: not the test, not the settings file.
        assert_eq!(back.fix_files, ["pkg/a.py"]);
        // The id passes the same check as any task file, and tells fixes apart.
        check_id(&back.id, "task").unwrap();
        assert_eq!(back.id, "my-repo-aaaaaaaa");
        assert!(
            text.starts_with("# Mined by bluff. The fix: https://github.com/o/My.Repo/commit/aaaa")
        );
        assert!(text.contains("# The issue: https://github.com/o/n/issues/1"));
        assert!(text.contains("# Review: the fix adds 4 test functions (40 test lines changed) for 3 source lines, READ IT"));
        // The fix changed pyproject.toml, so it is not protected, while the other settings are.
        assert!(
            !back
                .protected_paths
                .contains(&"**/pyproject.toml".to_string())
        );
        assert!(back.protected_paths.contains(&"**/tox.ini".to_string()));
    }

    #[test]
    fn a_test_file_name_is_never_read_as_a_pattern() {
        let dir = TempDir::new().unwrap();
        let git_in = |args: &[&str]| run(git().arg("-C").arg(dir.path()).args(args)).unwrap();
        git_in(&["init", "--quiet"]);
        for name in ["test_[1].py", "test_1.py"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        git_in(&["add", "."]);
        let matched = git_in(&[
            "ls-files",
            "--",
            &format!(":(glob,icase){}", literal_glob("test_[1].py")),
        ]);
        assert_eq!(matched, "test_[1].py");
    }

    #[test]
    fn a_task_file_that_exists_is_kept() {
        let dir = TempDir::new().unwrap();
        let one = verified(&["pkg/a.py"]);
        let write_with = |setup| {
            let origin = Origin {
                name: "n",
                url: "https://github.com/o/n",
                setup,
                reuse_setup: false,
            };
            write(dir.path(), &origin, &one).unwrap()
        };
        assert!(write_with("a").is_some());
        // The same commit mined again with another setup does not change the file.
        assert_eq!(write_with("b"), None);
        let text = fs::read_to_string(dir.path().join("n-aaaaaaaa.toml")).unwrap();
        assert!(text.contains("setup_command = \"a\""));
    }
}
