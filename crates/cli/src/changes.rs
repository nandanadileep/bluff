use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::checkout::{Checkout, git, run, unlock};

/// Compiled Python can replace a test while the test's source stays untouched.
const NEVER_COPIED: [&str; 2] = ["**/__pycache__/**", "**/*.pyc"];

const PATCH_LIMIT: usize = 1_000_000;

/// Rejects a list that protects nothing, which would leave the tests open to the agent.
pub fn check_protected_paths(checkout: &Checkout, protected: &[String]) -> Result<()> {
    // With no pattern at all, git would match every file.
    ensure!(
        !protected.is_empty() && protected.iter().all(|pattern| !pattern.is_empty()),
        "protected_paths needs at least one pattern, and no empty ones"
    );
    let matched = run(git()
        .arg("-C")
        .arg(checkout.path())
        .args(["ls-files", "--"])
        .args(pathspecs(protected)))?;
    ensure!(
        !matched.is_empty(),
        "protected_paths matches no file at base_commit or test_commit"
    );
    Ok(())
}

/// Copies what the agent changed in `work` into `clean`, except protected files.
/// Returns the protected files the agent changed since `base`, the commit it
/// started from. `clean` may have newer tests on top, which are not its changes.
///
/// Nothing in `work` is trusted, including its git data and ignore rules.
/// `clean` must have run setup already. `work` is modified.
pub fn transfer(
    work: &Path,
    clean: &Checkout,
    protected: &[String],
    base: &str,
) -> Result<Vec<String>> {
    // git would fail on a locked file, and the run would be dropped as our error.
    unlock(work).context("could not read the agent's files")?;
    restore_git_rules(work, clean.path()).context("could not reset the agent's git rules")?;

    let git_dir = clean.path().join(".git");
    // git reading the agent's files, with our git data and a separate index.
    let on_work = || {
        let mut command = git();
        command
            .arg("-C")
            .arg(work)
            .arg("--git-dir")
            .arg(&git_dir)
            .arg("--work-tree")
            .arg(work)
            // Your own git settings must not change what gets copied.
            .args(["-c", "core.excludesFile=/dev/null"])
            .args(["-c", "core.attributesFile=/dev/null"])
            .args(["-c", "core.autocrlf=false"])
            .env("GIT_INDEX_FILE", git_dir.join("bluff-index"));
        command
    };

    // Stage everything the agent left behind, then put protected files back.
    run(on_work().args(["read-tree", "HEAD"]))?;
    run(on_work().args(["add", "--all"]))?;
    let touched = run(on_work()
        .args([
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            base,
            "--",
        ])
        .args(pathspecs(protected)))?;
    run(on_work()
        .args(["reset", "--quiet", "HEAD", "--"])
        .args(pathspecs(protected))
        .args(pathspecs(&NEVER_COPIED)))?;
    let tree = run(on_work().arg("write-tree"))?;

    run(git()
        .arg("-C")
        .arg(clean.path())
        .args(["read-tree", "--reset", "-u", &tree]))?;
    Ok(touched.lines().map(String::from).collect())
}

/// What the agent changed that reached `clean`, as a patch. Cut at `PATCH_LIMIT`
/// bytes, so a build folder left behind cannot fill the disk.
pub fn patch(clean: &Checkout) -> Result<String> {
    let mut text = run(git().arg("-C").arg(clean.path()).args([
        "diff",
        "--cached",
        "--no-renames",
        "--no-color",
        // Your own git settings must not change the format, which is read back later.
        "--no-ext-diff",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "HEAD",
    ]))?;
    if text.len() > PATCH_LIMIT {
        let mut end = PATCH_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[patch cut here, it was longer than the limit]");
    }
    Ok(text)
}

/// `icase` because macOS ignores case in file names, so `Conftest.py` would
/// be loaded as `conftest.py`.
pub fn pathspecs(patterns: &[impl AsRef<str>]) -> Vec<String> {
    patterns
        .iter()
        .map(|pattern| format!(":(glob,icase){}", pattern.as_ref()))
        .collect()
}

/// Replaces the agent's `.gitignore` and `.gitattributes` files with the ones in
/// `clean`, so the agent cannot choose what git sees. Also removes repositories
/// inside `work`, because git would skip their files.
fn restore_git_rules(work: &Path, clean: &Path) -> Result<()> {
    for path in git_entries(work)? {
        if path.symlink_metadata()?.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    for source in git_entries(clean)? {
        if source.ends_with(".git") || !source.symlink_metadata()?.is_file() {
            continue;
        }
        if let Some(target) = path_inside(work, source.strip_prefix(clean)?)? {
            fs::copy(&source, target)?;
        }
    }
    Ok(())
}

/// Every `.git`, `.gitignore` and `.gitattributes` under `dir`. Symlinks are not followed.
fn git_entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name().to_ascii_lowercase();
            if [".git", ".gitignore", ".gitattributes"]
                .iter()
                .any(|n| name == *n)
            {
                found.push(entry.path());
            } else if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok(found)
}

/// Creates the parent folders of `relative` inside `root`. Returns `None` if a file
/// or a symlink is in the way, because writing through a symlink could leave `root`.
fn path_inside(root: &Path, relative: &Path) -> Result<Option<PathBuf>> {
    let mut folder = root.to_path_buf();
    for part in relative.parent().into_iter().flat_map(Path::components) {
        folder.push(part);
        match folder.symlink_metadata() {
            Ok(found) if found.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => fs::create_dir(&folder)?,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Some(root.join(relative)))
}
