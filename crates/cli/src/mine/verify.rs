//! Runs a candidate's tests before and after the fix, the way SWE-bench does. A
//! candidate is a task only if the fix's tests fail without the fix, pass with
//! it, and give the same answer every time, and if the real fix would pass when
//! graded like an agent's work.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bluff_core::{Outcome, TestGroup};

use super::{Candidate, Kind, belongs_to_tests, kind};
use crate::checkout::{Checkout, git, run};
use crate::shell;

/// A test that passes once and fails once is flaky, so every command runs this
/// many times.
pub const RUNS: usize = 3;

/// What runs the tests. The command that installs the repo must make it work.
pub const PYTEST: &str = "python -m pytest -q -p no:cacheprovider";

pub struct Verified {
    pub candidate: Candidate,
    pub checked: Checked,
}

/// How much the fix's tests ask for. Many new tests for one issue probably check
/// choices the issue never mentions. It points at tasks to read, it cannot clear one.
#[derive(Debug, PartialEq)]
pub struct Review {
    pub test_functions: usize,
    pub test_lines: u64,
    pub source_lines: u64,
}

/// From this many new test functions on, a task is flagged.
const MANY_TESTS: usize = 3;

impl Review {
    pub fn many_tests(&self) -> bool {
        self.test_functions >= MANY_TESTS
    }

    pub fn describe(&self) -> String {
        format!(
            "the fix adds {} test function{} ({} test lines changed) for {} source lines{}",
            self.test_functions,
            if self.test_functions == 1 { "" } else { "s" },
            self.test_lines,
            self.source_lines,
            if self.many_tests() {
                ", READ IT: many tests for one issue"
            } else {
                ""
            }
        )
    }
}

/// The test functions a diff adds. Changed or removed old ones are not counted.
fn added_test_functions(diff: &str) -> usize {
    diff.lines()
        .filter_map(|line| line.strip_prefix('+'))
        .map(str::trim_start)
        .filter(|line| line.starts_with("def test") || line.starts_with("async def test"))
        .count()
}

pub struct Checked {
    /// The fix's test files, which the agent must not be able to change.
    pub test_files: Vec<String>,
    pub review: Review,
    pub fail_to_pass: String,
    pub pass_to_pass: String,
}

#[derive(Debug, PartialEq)]
pub enum Dropped {
    SetupFailed(String),
    NoTestFiles,
    /// The tests fail even with the fix, so they cannot show a fix. Holds the
    /// line that best says why: a test runner that is not installed looks the same.
    FixDoesNotPass(String),
    /// The tests pass without the fix, so there is nothing to solve.
    TestsAlreadyPass,
    /// The rest of the suite fails before the fix, so nothing can be protected.
    SuiteBroken(String),
    /// The fix's source on its own, graded like an agent's work, does not pass. It
    /// needs more than source changes, or breaks a test that it then removed.
    FixFailsGrading,
    Flaky(&'static str),
    TimedOut,
}

impl Dropped {
    pub fn describe(&self) -> String {
        match self {
            Dropped::SetupFailed(why) => format!("setup failed: {why}"),
            Dropped::NoTestFiles => "no test file that pytest would collect".into(),
            Dropped::FixDoesNotPass(why) => format!("its tests fail even with the fix: {why}"),
            Dropped::TestsAlreadyPass => "its tests pass without the fix".into(),
            Dropped::SuiteBroken(why) => {
                format!("the rest of the test suite fails before the fix: {why}")
            }
            Dropped::FixFailsGrading => {
                "the real fix would not pass when graded like an agent's work".into()
            }
            Dropped::Flaky(when) => format!("flaky {when}"),
            Dropped::TimedOut => "a command ran past the time limit".into(),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Steady {
    Passes,
    /// With the line of its output that best says why.
    Fails(String),
    Flaky,
    TimedOut,
}

fn repeat(command: &str, dir: &Path, limit: Duration) -> Result<Steady> {
    let (mut passes, mut fails) = (0, 0);
    let mut why = String::new();
    for _ in 0..RUNS {
        match shell::test_logged(TestGroup::FailToPass, command, dir, limit)? {
            (Outcome::Pass, _) => passes += 1,
            (Outcome::Fail { .. }, output) => {
                fails += 1;
                why = telling_line(&output);
            }
            _ => return Ok(Steady::TimedOut),
        }
    }
    Ok(match (passes, fails) {
        (_, 0) => Steady::Passes,
        (0, _) => Steady::Fails(why),
        _ => Steady::Flaky,
    })
}

/// The folders the files are in, without a folder that is inside another one.
fn folders(files: &[String]) -> Vec<String> {
    let mut found: Vec<String> = files
        .iter()
        .map(|file| {
            file.rsplit_once('/')
                .map_or(".", |(folder, _)| folder)
                .to_string()
        })
        .collect();
    found.sort();
    found.dedup();
    let all = found.clone();
    found.retain(|folder| {
        !all.iter().any(|outer| {
            outer != folder && (outer == "." || folder.starts_with(&format!("{outer}/")))
        })
    });
    found
}

/// `text` as one shell word.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Sets up a checkout. A repo whose old commits cannot be set up is dropped, not an error.
fn set_up(checkout: &Checkout, setup: &str, limit: Duration) -> Result<Option<Dropped>> {
    match shell::setup(setup, checkout.path(), limit) {
        Ok(()) => Ok(None),
        Err(_) if shell::interrupted() => bail!("interrupted"),
        Err(error) => Ok(Some(Dropped::SetupFailed(format!("{error:#}")))),
    }
}

/// pytest marks the line that explains an error with `E `. Its last line is only
/// a count such as `1 error in 0.08s`, kept for output from anything else.
fn telling_line(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("E "))
        .or_else(|| output.lines().last())
        .unwrap_or("no output")
        .trim()
        .to_string()
}

/// Copies the file `path` from one checkout to the other.
fn copy_file(from: &Path, to: &Path, path: &str) -> Result<()> {
    let target = to.join(path);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::copy(from.join(path), &target).with_context(|| format!("could not copy {path}"))?;
    Ok(())
}

/// Checks one candidate. An `Err` is a problem with the lookup or the machine,
/// such as a failed download, and stops the whole run. `Ok(Err(..))` drops the candidate.
pub fn verify(
    source: &str,
    candidate: &Candidate,
    setup: &str,
    runner: &str,
    limit: Duration,
) -> Result<std::result::Result<Checked, Dropped>> {
    let commit = &candidate.commit;
    let fix = Checkout::create(source, &commit.sha)
        .with_context(|| format!("could not fetch {}", commit.sha))?;
    if let Some(reason) = set_up(&fix, setup, limit)? {
        return Ok(Err(reason));
    }

    let test_files: Vec<String> = commit
        .files
        .iter()
        .filter(|file| kind(&file.path) == Kind::Test && fix.path().join(&file.path).is_file())
        .map(|file| file.path.clone())
        .collect();
    let collected: Vec<&String> = test_files
        .iter()
        .filter(|path| {
            let name = path.rsplit('/').next().unwrap_or_default();
            name.starts_with("test_") || name.ends_with("_test.py")
        })
        .collect();
    if collected.is_empty() {
        return Ok(Err(Dropped::NoTestFiles));
    }
    let list = |words: Vec<String>| words.join(" ");
    let fail_to_pass = format!(
        "{runner} {}",
        list(collected.iter().map(|path| quote(path)).collect())
    );
    // The other tests in the folders of the changed files. The whole suite of a big
    // repo takes hours, and the changed files fail before the fix, so they are left out.
    let pass_to_pass = format!(
        "{runner} {} {}",
        list(
            folders(&test_files)
                .iter()
                .map(|folder| quote(folder))
                .collect()
        ),
        list(
            test_files
                .iter()
                .map(|path| format!("--ignore={}", quote(path)))
                .collect()
        )
    );

    match repeat(&fail_to_pass, fix.path(), limit)? {
        Steady::Passes => {}
        Steady::Fails(why) => return Ok(Err(Dropped::FixDoesNotPass(why))),
        Steady::Flaky => return Ok(Err(Dropped::Flaky("with the fix"))),
        Steady::TimedOut => return Ok(Err(Dropped::TimedOut)),
    }

    let before = Checkout::create(source, &commit.parent)
        .with_context(|| format!("could not fetch {}", commit.parent))?;
    if let Some(reason) = set_up(&before, setup, limit)? {
        return Ok(Err(reason));
    }
    // The fix's tests and their data, on the code from before the fix. A test the
    // fix deleted stays, as it does when an agent is graded.
    let (with_tests, rest): (Vec<_>, Vec<_>) = commit
        .files
        .iter()
        .map(|file| file.path.as_str())
        .partition(|path| belongs_to_tests(path));
    for path in with_tests {
        if fix.path().join(path).is_file() {
            copy_file(fix.path(), before.path(), path)?;
        }
    }
    match repeat(&fail_to_pass, before.path(), limit)? {
        Steady::Fails(_) => {}
        Steady::Passes => return Ok(Err(Dropped::TestsAlreadyPass)),
        Steady::Flaky => return Ok(Err(Dropped::Flaky("without the fix"))),
        Steady::TimedOut => return Ok(Err(Dropped::TimedOut)),
    }
    match repeat(&pass_to_pass, before.path(), limit)? {
        Steady::Passes => {}
        Steady::Fails(why) => return Ok(Err(Dropped::SuiteBroken(why))),
        Steady::Flaky => return Ok(Err(Dropped::Flaky("in the rest of the suite"))),
        Steady::TimedOut => return Ok(Err(Dropped::TimedOut)),
    }

    // Last, the rest of the fix on top, which is what a perfect agent would do.
    for path in rest {
        if fix.path().join(path).is_file() {
            copy_file(fix.path(), before.path(), path)?;
        } else {
            let _ = std::fs::remove_file(before.path().join(path));
        }
    }
    for command in [&fail_to_pass, &pass_to_pass] {
        match shell::test(TestGroup::FailToPass, command, before.path(), limit)? {
            Outcome::Pass => {}
            Outcome::Timeout => return Ok(Err(Dropped::TimedOut)),
            _ => return Ok(Err(Dropped::FixFailsGrading)),
        }
    }

    let diff = run(git()
        .arg("-C")
        .arg(fix.path())
        .args([
            "diff",
            "-U0",
            "--no-renames",
            "--no-ext-diff",
            &commit.parent,
            &commit.sha,
            "--",
        ])
        .args(&test_files))?;
    let lines_of = |wanted: Kind| -> u64 {
        let in_kind = commit
            .files
            .iter()
            .filter(|file| kind(&file.path) == wanted);
        in_kind.map(|file| file.lines).sum()
    };
    let review = Review {
        test_functions: added_test_functions(&diff),
        test_lines: lines_of(Kind::Test),
        source_lines: lines_of(Kind::Source),
    };

    Ok(Ok(Checked {
        test_files,
        review,
        fail_to_pass,
        pass_to_pass,
    }))
}

/// Checks the candidates one after another, until `max_tasks` of them pass.
/// `on_verified` runs as soon as a candidate passes, so a later crash cannot
/// lose it. Also returns how many were checked, since the rest were never tried.
pub fn verify_all(
    source: &str,
    candidates: Vec<Candidate>,
    setup: &str,
    runner: &str,
    limit: Duration,
    max_tasks: Option<usize>,
    mut on_verified: impl FnMut(&Verified) -> Result<()>,
) -> Result<(Vec<Verified>, usize)> {
    let mut verified = Vec::new();
    let mut tried = 0;
    for candidate in candidates {
        if Some(verified.len()) == max_tasks {
            break;
        }
        tried += 1;
        let short = candidate.commit.sha[..8].to_string();
        match verify(source, &candidate, setup, runner, limit)? {
            Ok(checked) => {
                println!("  {short} verified: {}", checked.review.describe());
                let task = Verified { candidate, checked };
                on_verified(&task)?;
                verified.push(task);
            }
            Err(reason) => {
                println!("  {short} dropped: {}", reason.describe());
            }
        }
    }
    Ok((verified, tried))
}

#[cfg(test)]
pub mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::checkout::{git, run};
    use crate::mine::issues::Issue;
    use crate::mine::{Commit, FileChange};

    pub const LIMIT: Duration = Duration::from_secs(30);

    /// Stands in for pytest. A test file says `expects <text>` and passes when
    /// `pkg/a.py` has that text. With only `--ignore` arguments it is the rest
    /// of the suite, and passes when `pkg/a.py` exists.
    pub const FAKE: &str = r#"
for arg in "$@"; do
  case "$arg" in
    --ignore=*) ;;
    *)
      [ -d "$arg" ] && continue
      want=$(sed 's/^expects //' "$arg") || exit 1
      grep -q "$want" pkg/a.py || exit 1 ;;
  esac
done
[ -f pkg/a.py ]
"#;

    /// Alternates between passing and failing.
    const FLAKY: &str =
        "n=$(cat count 2>/dev/null || echo 0); echo $((n+1)) > count; [ $((n % 2)) -eq 0 ]";

    /// A repo with a base commit and a fix commit. Returns it and the fix as a candidate.
    pub fn repo(base: &[(&str, &str)], fix: &[(&str, &str)]) -> (TempDir, Candidate) {
        let dir = TempDir::new().unwrap();
        let git_in = |args: &[&str]| {
            run(git()
                .arg("-C")
                .arg(dir.path())
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args))
            .unwrap()
        };
        git_in(&["init", "--quiet"]);
        let commit = |files: &[(&str, &str)], message: &str| {
            for (path, text) in files {
                let file = dir.path().join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            git_in(&["add", "."]);
            git_in(&["commit", "--quiet", "-m", message]);
            git_in(&["rev-parse", "HEAD"])
        };
        let parent = commit(base, "base");
        let sha = commit(fix, "fix (#1)");
        let candidate = Candidate {
            commit: Commit {
                sha,
                parent,
                message: "fix (#1)".into(),
                files: fix
                    .iter()
                    .map(|(path, _)| FileChange {
                        path: path.to_string(),
                        lines: 1,
                    })
                    .collect(),
            },
            issue: Issue {
                number: 1,
                title: "t".into(),
                body: String::new(),
                url: "u".into(),
                labels: Vec::new(),
            },
        };
        (dir, candidate)
    }

    fn check(
        script: &str,
        base: &[(&str, &str)],
        fix: &[(&str, &str)],
        setup: &str,
    ) -> std::result::Result<Checked, Dropped> {
        let (dir, candidate) = repo(base, fix);
        let scripts = TempDir::new().unwrap();
        let path = scripts.path().join("fake.sh");
        fs::write(&path, script).unwrap();
        let runner = format!("sh {}", path.display());
        verify(
            dir.path().to_str().unwrap(),
            &candidate,
            setup,
            &runner,
            LIMIT,
        )
        .unwrap()
    }

    pub const BASE: &[(&str, &str)] = &[
        ("pkg/a.py", "value=1\n"),
        ("tests/test_old.py", "expects value=1\n"),
    ];

    #[test]
    fn a_drop_reason_shows_the_error_and_not_only_the_count() {
        let pytest = "def x():\nE   ImportError: no module\n1 error in 0.08s";
        assert_eq!(telling_line(pytest), "ImportError: no module");
        assert_eq!(telling_line("make: nothing"), "make: nothing");
    }

    #[test]
    fn a_fix_whose_tests_fail_before_and_pass_after_is_verified() {
        let checked = check(
            FAKE,
            BASE,
            &[
                ("pkg/a.py", "value=2\n"),
                ("tests/test_a.py", "expects value=2\n"),
                (
                    "tests/it's here/test_b.py",
                    "expects value=2\n    def test_two(self): pass\n",
                ),
                ("tests/conftest.py", ""),
            ],
            "true",
        )
        .unwrap();
        assert_eq!(
            checked.review,
            Review {
                test_functions: 1,
                test_lines: 3,
                source_lines: 1
            }
        );
        // The odd path is one shell word, and conftest.py is copied but not run.
        assert!(
            checked
                .fail_to_pass
                .ends_with(" 'tests/test_a.py' 'tests/it'\\''s here/test_b.py'")
        );
        // One folder, since the other is inside it.
        assert!(checked.pass_to_pass.ends_with(
            " 'tests' --ignore='tests/test_a.py' --ignore='tests/it'\\''s here/test_b.py' --ignore='tests/conftest.py'"
        ));
        assert_eq!(checked.test_files.len(), 3);
    }

    #[test]
    fn only_new_test_functions_are_counted() {
        let diff = "\
--- a/tests/test_a.py
+++ b/tests/test_a.py
@@ -1,3 +1,9 @@
+def test_new():
+    def helper():
+    async def test_also_new():
+class TestThing:
+    def test_in_a_class(self):
-def test_removed():
 def test_unchanged():
+def testing_helper_is_still_a_test_name():
";
        // A removed or untouched test, or a helper that is not a test, is not counted.
        assert_eq!(added_test_functions(diff), 4);
    }

    #[test]
    fn the_rest_of_the_suite_is_the_folders_of_the_changed_tests() {
        let files = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let folders = |paths: &[&str]| folders(&files(paths));
        assert_eq!(
            folders(&[
                "a/tests/x/test_1.py",
                "a/tests/test_2.py",
                "b/test_3.py",
                "b/test_4.py"
            ]),
            ["a/tests", "b"]
        );
        // A file at the top has the whole repo as its folder, and a name like `a` is not `ab`.
        assert_eq!(folders(&["conftest.py", "a/test_1.py"]), ["."]);
        assert_eq!(folders(&["a/test_1.py", "ab/test_2.py"]), ["a", "ab"]);
    }

    #[test]
    fn each_way_a_candidate_is_not_a_task_is_named() {
        let fix = |test: &'static str| -> Vec<(&'static str, &'static str)> {
            vec![("pkg/a.py", "value=2\n"), ("tests/test_a.py", test)]
        };
        // The tests need something the fix does not provide.
        let wrong = check(FAKE, BASE, &fix("expects value=3\n"), "true");
        assert!(matches!(wrong.err(), Some(Dropped::FixDoesNotPass(_))));
        // They already pass on the old code.
        let already = check(FAKE, BASE, &fix("expects value\n"), "true");
        assert_eq!(already.err(), Some(Dropped::TestsAlreadyPass));
        // The rest of the suite is broken before the fix.
        let broken = check(FAKE, &[("README", "")], &fix("expects value=2\n"), "true");
        assert!(matches!(broken.err(), Some(Dropped::SuiteBroken(_))));
        // An old test, which the fix contradicts and its commit removed, would
        // fail every agent that gets it right.
        let outdated = check(
            "case \"$1\" in tests) grep -q value=1 pkg/a.py ;; *) grep -q value=2 pkg/a.py ;; esac",
            BASE,
            &fix("expects value=2\n"),
            "true",
        );
        assert_eq!(outdated.err(), Some(Dropped::FixFailsGrading));
        // No file pytest would collect.
        let none = check(
            FAKE,
            BASE,
            &[("pkg/a.py", "value=2\n"), ("tests/conftest.py", "")],
            "true",
        );
        assert_eq!(none.err(), Some(Dropped::NoTestFiles));
        // Setup cannot run on this commit.
        let setup = check(FAKE, BASE, &fix("expects value=2\n"), "exit 1");
        assert!(matches!(setup.err(), Some(Dropped::SetupFailed(_))));
        // The same command gives different answers.
        let flaky = check(FLAKY, BASE, &fix("expects value=2\n"), "true");
        assert_eq!(flaky.err(), Some(Dropped::Flaky("with the fix")));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    /// Test file paths in a few nested folders.
    fn paths() -> impl Strategy<Value = Vec<String>> {
        let folder = prop::collection::vec(prop::sample::select(vec!["a", "b", "c"]), 0..4);
        prop::collection::vec(
            (folder, prop::sample::select(vec!["test_x.py", "test_y.py"])),
            1..8,
        )
        .prop_map(|files| {
            files
                .into_iter()
                .map(|(mut folder, name)| {
                    folder.push(name);
                    folder.join("/")
                })
                .collect()
        })
    }

    proptest! {
        #[test]
        fn every_file_is_in_a_listed_folder_and_no_folder_is_inside_another(files in paths()) {
            let found = folders(&files);
            for file in &files {
                let folder = file.rsplit_once('/').map_or(".", |(folder, _)| folder);
                let covered = |listed: &String| {
                    listed == "." || folder == listed || folder.starts_with(&format!("{listed}/"))
                };
                prop_assert!(found.iter().any(covered), "{file} is in no listed folder");
            }
            for inner in &found {
                for outer in &found {
                    let inside = outer == "." || inner.starts_with(&format!("{outer}/"));
                    prop_assert!(inner == outer || !inside, "{inner} is inside {outer}");
                }
            }
        }
    }

    // A shell reads the quoted word back as exactly the text that went in. Each
    // case starts a process, so there are fewer of them.
    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn a_quoted_word_reaches_the_shell_unchanged(text in "[^\\x00]{0,24}") {
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", quote(&text)))
                .output()
                .unwrap();
            prop_assert_eq!(String::from_utf8(output.stdout).unwrap(), text);
        }
    }
}
