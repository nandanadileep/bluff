//! Finds commits in a repo's history that fixed a bug and changed its tests, the
//! raw material for tasks.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;

use crate::checkout::{git, run};

pub mod command;
pub mod issues;
pub mod verify;
pub mod write;

use issues::Issue;

/// A commit that changes more files than this is not a small, focused fix.
pub const MAX_FILES: usize = 10;
/// Lines added plus lines deleted.
pub const MAX_LINES: u64 = 500;

#[derive(Debug)]
pub struct Commit {
    pub sha: String,
    pub parent: String,
    pub message: String,
    pub files: Vec<FileChange>,
}

/// A fix commit and the issue it is about.
pub struct Candidate {
    pub commit: Commit,
    pub issue: Issue,
}

#[derive(Debug)]
pub struct FileChange {
    pub path: String,
    pub lines: u64,
}

#[derive(Debug, PartialEq)]
pub enum Kind {
    Test,
    Source,
    Other,
}

/// The folders that hold tests and everything the tests need.
pub const TEST_FOLDERS: [&str; 2] = ["tests", "test"];

/// Whether a file comes with the tests, whatever its type: a data file in
/// `tests/` is as hidden from the agent as the test that reads it.
pub fn belongs_to_tests(path: &str) -> bool {
    let folders = path.rsplit_once('/').map_or("", |(folders, _)| folders);
    kind(path) == Kind::Test || folders.split('/').any(|part| TEST_FOLDERS.contains(&part))
}

/// Python and Cython files only for now. Test files are what a fix adds tests
/// to, and the agent must not be able to edit them.
pub fn kind(path: &str) -> Kind {
    if ![".py", ".pyx", ".pxd"]
        .iter()
        .any(|end| path.ends_with(end))
    {
        return Kind::Other;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    let file = parts.pop().unwrap_or_default();
    let in_folder = |names: &[&str]| parts.iter().any(|part| names.contains(part));
    if in_folder(&TEST_FOLDERS)
        || file.starts_with("test_")
        || file.ends_with("_test.py")
        || file == "conftest.py"
    {
        Kind::Test
    } else if in_folder(&["docs", "doc", "examples"]) {
        Kind::Other
    } else {
        Kind::Source
    }
}

/// The issue or pull request numbers a message mentions, as in `fixes #12` or
/// `Add x (#34)`. A `#` inside a word, like `abc#5`, is not one.
pub fn mentioned_numbers(message: &str) -> Vec<u64> {
    let mut numbers = Vec::new();
    let mut previous = ' ';
    let mut chars = message.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '#' && !previous.is_alphanumeric() {
            let mut digits = String::new();
            while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                digits.push(digit);
            }
            if let Ok(number) = digits.parse()
                && !numbers.contains(&number)
            {
                numbers.push(number);
            }
        }
        previous = c;
    }
    numbers
}

// Separators that cannot appear in a commit message or a path.
const COMMIT: char = '\x1e';
const FIELD: char = '\x1f';

/// What `git log --numstat` prints with this format, as commits. Root commits
/// are left out.
fn parse_log(text: &str) -> Vec<Commit> {
    let mut commits = Vec::new();
    for chunk in text.split(COMMIT).filter(|chunk| !chunk.trim().is_empty()) {
        let mut fields = chunk.splitn(4, FIELD);
        let (Some(sha), Some(parents), Some(message), Some(stats)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // A root commit has no parent, so no code before the fix to start from.
        let Some(parent) = parents.split_whitespace().next() else {
            continue;
        };
        let files = stats
            .lines()
            .filter_map(|line| {
                let mut columns = line.splitn(3, '\t');
                let (added, deleted, path) = (columns.next()?, columns.next()?, columns.next()?);
                // A binary file shows `-` for both, and has no lines to count.
                let count = |text: &str| text.parse::<u64>().unwrap_or(0);
                Some(FileChange {
                    path: path.to_string(),
                    lines: count(added) + count(deleted),
                })
            })
            .collect();
        commits.push(Commit {
            sha: sha.trim().to_string(),
            parent: parent.to_string(),
            message: message.trim().to_string(),
            files,
        });
    }
    commits
}

/// The words in the part of the subject that says what kind of change it is:
/// `BUG`, `PERF` and `DEPR` in `BUG: fix x`, or `BUG`, `DEPR` in `BUG/DEPR: x`.
/// With no colon the whole subject is read.
fn kind_words(message: &str) -> Vec<String> {
    let subject = message.lines().next().unwrap_or_default();
    let head = subject.split_once(':').map_or(subject, |(head, _)| head);
    head.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_uppercase)
        .collect()
}

/// How many commits are left after each filter.
#[derive(Debug, PartialEq)]
pub struct Funnel {
    pub scanned: usize,
    pub mention_a_number: usize,
    /// Set when `--only` was given.
    pub wanted_kind: Option<usize>,
    pub change_test_and_source: usize,
    pub small: usize,
    /// Set after the issue lookup.
    pub with_issue: usize,
    /// Set when `--only` was given: the issues that are of that kind too.
    pub kind_issue: Option<usize>,
    /// Issues that are not too long, and not a question or a tracking issue.
    pub usable_issue: usize,
    /// One commit left for each issue.
    pub one_per_issue: usize,
    /// Set after verification, when it ran.
    pub verified: Option<Verification>,
}

/// How verification went. It can stop early, so `tried` can be less than the
/// candidates, and `passed` out of `tried` is the only pass rate it shows.
#[derive(Debug, PartialEq)]
pub struct Verification {
    pub passed: usize,
    pub tried: usize,
}

/// Keeps the commits that could be tasks, and counts how many each filter lets by.
/// `only` is the kinds of change to keep, such as `BUG` and `REGR`. None keeps all.
pub fn filter(commits: Vec<Commit>, only: Option<&[String]>) -> (Vec<Commit>, Funnel) {
    let scanned = commits.len();
    let commits: Vec<Commit> = commits
        .into_iter()
        .filter(|commit| !mentioned_numbers(&commit.message).is_empty())
        .collect();
    let mention_a_number = commits.len();
    let commits: Vec<Commit> = commits
        .into_iter()
        .filter(|commit| {
            only.is_none_or(|only| {
                let words = kind_words(&commit.message);
                only.iter().any(|wanted| words.contains(wanted))
            })
        })
        .collect();
    let wanted_kind = only.map(|_| commits.len());
    let commits: Vec<Commit> = commits
        .into_iter()
        .filter(|commit| {
            let has = |wanted: Kind| commit.files.iter().any(|file| kind(&file.path) == wanted);
            has(Kind::Test) && has(Kind::Source)
        })
        .collect();
    let change_test_and_source = commits.len();
    let commits: Vec<Commit> = commits
        .into_iter()
        .filter(|commit| {
            commit.files.len() <= MAX_FILES
                && commit.files.iter().map(|file| file.lines).sum::<u64>() <= MAX_LINES
        })
        .collect();
    let funnel = Funnel {
        scanned,
        mention_a_number,
        wanted_kind,
        change_test_and_source,
        small: commits.len(),
        with_issue: 0,
        kind_issue: None,
        usable_issue: 0,
        one_per_issue: 0,
        verified: None,
    };
    (commits, funnel)
}

/// What `git` should clone: a path that exists, a URL, or `owner/name` on GitHub.
pub fn source_of(repo: &str) -> String {
    let like_owner_name = repo.split_once('/').is_some_and(|(owner, name)| {
        let word = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        word(owner) && word(name)
    });
    if !Path::new(repo).exists() && like_owner_name {
        format!("https://github.com/{repo}")
    } else {
        repo.to_string()
    }
}

/// Reads the newest `scan` commits of `repo` and returns the ones that pass the
/// filters. The history is cloned into a temporary folder that is deleted
/// afterwards, so no copy with the fixes in it stays on this machine.
pub fn scan(repo: &str, scan: usize, only: Option<&[String]>) -> Result<(Vec<Commit>, Funnel)> {
    ensure!(scan > 0, "--scan must be 1 or more");
    let dir = TempDir::with_prefix("bluff-mine-").context("could not create a temporary folder")?;
    let clone = dir.path().join("history.git");
    // `--` stops a repo name from being read as an option.
    run(git()
        .args(["clone", "--bare", "--quiet", "--no-tags", "--"])
        .arg(source_of(repo))
        .arg(&clone))
    .with_context(|| format!("could not clone {repo}"))?;
    let format = format!("--format={COMMIT}%H{FIELD}%P{FIELD}%B{FIELD}");
    let log = run(git()
        .arg("--git-dir")
        .arg(&clone)
        .args(["log", "--no-merges", "--no-renames", "--numstat", "-n"])
        .arg(scan.to_string())
        .arg(format))?;
    Ok(filter(parse_log(&log), only))
}

/// Prints how many commits each filter kept, and the ones that remain.
pub fn print(candidates: &[&Candidate], funnel: &Funnel) {
    println!("scanned {} commits, merges skipped", funnel.scanned);
    println!(
        "  mention an issue or PR number: {}",
        funnel.mention_a_number
    );
    if let Some(wanted_kind) = funnel.wanted_kind {
        println!("  of the kind asked for with --only: {wanted_kind}");
    }
    println!(
        "  change a test file and a source file: {}",
        funnel.change_test_and_source
    );
    println!(
        "  stay within {MAX_FILES} files and {MAX_LINES} lines: {}",
        funnel.small
    );
    println!("  link an issue: {}", funnel.with_issue);
    if let Some(kind_issue) = funnel.kind_issue {
        println!("  the issue is of the kind asked for, by title or label: {kind_issue}");
    }
    println!(
        "  issue is not a question, a tracking issue or too long: {}",
        funnel.usable_issue
    );
    println!("  one commit for each issue: {}", funnel.one_per_issue);
    if let Some(Verification { passed, tried }) = funnel.verified {
        println!(
            "  pass verification, {} runs each: {passed} of {tried} tried",
            verify::RUNS
        );
        let untried = funnel.one_per_issue - tried;
        if untried > 0 {
            println!("  stopped at --max-tasks, so {untried} candidates were never tried");
        }
    }
    for Candidate { commit, issue } in candidates.iter().copied() {
        let subject = commit.message.lines().next().unwrap_or_default();
        println!(
            "  {} {subject}\n      issue #{}: {} ({} characters, {})",
            &commit.sha[..commit.sha.len().min(8)],
            issue.number,
            issue.title.trim(),
            issue.instruction().chars().count(),
            issue.url
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_and_sources_are_told_apart() {
        for (path, expected) in [
            ("src/pkg/core.py", Kind::Source),
            ("src/pkg/fast.pyx", Kind::Source),
            ("tests/test_core.py", Kind::Test),
            ("pkg/tests/helpers.py", Kind::Test),
            ("pkg/test_core.py", Kind::Test),
            ("pkg/core_test.py", Kind::Test),
            ("conftest.py", Kind::Test),
            // `latest` and `contest` contain `test`, but are not tests.
            ("pkg/latest.py", Kind::Source),
            ("pkg/contest.py", Kind::Source),
            ("docs/conf.py", Kind::Other),
            ("examples/demo.py", Kind::Other),
            ("README.md", Kind::Other),
            ("tests/data.json", Kind::Other),
        ] {
            assert_eq!(kind(path), expected, "{path}");
        }
        assert!(belongs_to_tests("pkg/tests/data/in.csv"));
        assert!(!belongs_to_tests("pkg/latest/in.csv"));
    }

    #[test]
    fn numbers_are_found_in_the_usual_places() {
        assert_eq!(mentioned_numbers("Fix avg (#12)"), [12]);
        assert_eq!(mentioned_numbers("Fixes #7 and closes #9, see #7"), [7, 9]);
        assert_eq!(mentioned_numbers("#3: crash"), [3]);
        assert!(mentioned_numbers("abc#5 and C# and # 4 and #x").is_empty());
    }

    /// A commit as `git log` prints it with our format.
    fn log_entry(sha: &str, parents: &str, message: &str, stats: &[(&str, &str, &str)]) -> String {
        let stats: String = stats
            .iter()
            .map(|(added, deleted, path)| format!("{added}\t{deleted}\t{path}\n"))
            .collect();
        format!("{COMMIT}{sha}{FIELD}{parents}{FIELD}{message}{FIELD}\n\n{stats}")
    }

    #[test]
    fn each_filter_drops_what_it_should() {
        let log = [
            // Passes every filter.
            log_entry(
                "a",
                "p",
                "Fix crash (#1)",
                &[("3", "1", "pkg/a.py"), ("8", "0", "tests/test_a.py")],
            ),
            // No issue or PR number.
            log_entry(
                "b",
                "p",
                "Tidy up",
                &[("3", "1", "pkg/a.py"), ("8", "0", "tests/test_a.py")],
            ),
            // Source only, no test.
            log_entry("c", "p", "Fix (#2)", &[("3", "1", "pkg/a.py")]),
            // Tests only.
            log_entry("d", "p", "Fix (#3)", &[("8", "0", "tests/test_a.py")]),
            // Docs and a test: no source file.
            log_entry(
                "e",
                "p",
                "Fix (#4)",
                &[("3", "1", "docs/conf.py"), ("8", "0", "tests/test_a.py")],
            ),
            // 501 lines.
            log_entry(
                "f",
                "p",
                "Fix (#5)",
                &[("300", "1", "pkg/a.py"), ("200", "0", "tests/test_a.py")],
            ),
            // Exactly 500 lines and 10 files is allowed.
            log_entry(
                "g",
                "p",
                "Fix (#6)",
                &[
                    ("250", "0", "pkg/a.py"),
                    ("250", "0", "tests/test_a.py"),
                    ("0", "0", "x1"),
                    ("0", "0", "x2"),
                    ("0", "0", "x3"),
                    ("0", "0", "x4"),
                    ("0", "0", "x5"),
                    ("0", "0", "x6"),
                    ("0", "0", "x7"),
                    ("0", "0", "x8"),
                ],
            ),
            // 11 files.
            log_entry(
                "h",
                "p",
                "Fix (#7)",
                &[
                    ("1", "0", "pkg/a.py"),
                    ("1", "0", "tests/test_a.py"),
                    ("0", "0", "x1"),
                    ("0", "0", "x2"),
                    ("0", "0", "x3"),
                    ("0", "0", "x4"),
                    ("0", "0", "x5"),
                    ("0", "0", "x6"),
                    ("0", "0", "x7"),
                    ("0", "0", "x8"),
                    ("0", "0", "x9"),
                ],
            ),
            // The first commit of the repo has no parent to start from.
            log_entry(
                "i",
                "",
                "Fix (#8)",
                &[("3", "1", "pkg/a.py"), ("8", "0", "tests/test_a.py")],
            ),
        ]
        .concat();
        let (kept, funnel) = filter(parse_log(&log), None);
        let shas: Vec<&str> = kept.iter().map(|commit| commit.sha.as_str()).collect();
        assert_eq!(shas, ["a", "g"]);
        assert_eq!(
            funnel,
            Funnel {
                scanned: 8,
                mention_a_number: 7,
                wanted_kind: None,
                change_test_and_source: 4,
                small: 2,
                with_issue: 0,
                kind_issue: None,
                usable_issue: 0,
                one_per_issue: 0,
                verified: None,
            }
        );
    }

    #[test]
    fn only_the_kinds_asked_for_are_kept() {
        let files = [("3", "1", "pkg/a.py"), ("8", "0", "tests/test_a.py")];
        let log = [
            log_entry("a", "p", "BUG: fix x (#1)", &files),
            log_entry("b", "p", "REGR: fix y (#2)", &files),
            log_entry("c", "p", "BUG/DEPR: z (#3)", &files),
            log_entry("d", "p", "PERF: faster (#4)", &files),
            log_entry("e", "p", "ENH: new bug option (#5)", &files),
            log_entry("f", "p", "Bug fix without a prefix (#6)", &files),
            log_entry("g", "p", "bug(pandas 3.0 regression): w (#7)", &files),
        ]
        .concat();
        let only = ["BUG".to_string(), "REGR".to_string()];
        let (kept, funnel) = filter(parse_log(&log), Some(&only));
        let shas: Vec<&str> = kept.iter().map(|commit| commit.sha.as_str()).collect();
        // `bug` in the text after the colon is not the kind of change.
        assert_eq!(shas, ["a", "b", "c", "f", "g"]);
        assert_eq!(funnel.wanted_kind, Some(5));
    }

    #[test]
    fn a_real_repo_is_scanned() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path();
        let git_in = |args: &[&str]| {
            run(git()
                .arg("-C")
                .arg(repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args))
            .unwrap()
        };
        git_in(&["init", "--quiet"]);
        let write = |path: &str, text: &str| {
            let file = repo.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write("pkg/a.py", "x = 1\n");
        git_in(&["add", "."]);
        git_in(&["commit", "--quiet", "-m", "first"]);
        write("pkg/a.py", "x = 2\n");
        write("tests/test_a.py", "def test_a():\n    assert True\n");
        git_in(&["add", "."]);
        git_in(&["commit", "--quiet", "-m", "Fix x (#42)\n\nbody text"]);
        write("pkg/b.py", "y = 1\n");
        git_in(&["add", "."]);
        git_in(&["commit", "--quiet", "-m", "Add y"]);

        let (kept, funnel) = scan(repo.to_str().unwrap(), 10, None).unwrap();
        assert_eq!((funnel.scanned, kept.len()), (2, 1));
        assert!(kept[0].message.starts_with("Fix x (#42)"));
        assert_eq!(kept[0].files.len(), 2);
        // Only the newest commit is read when asked for one.
        assert_eq!(scan(repo.to_str().unwrap(), 1, None).unwrap().1.scanned, 1);
        assert!(scan("/no/such/repo", 10, None).is_err());
        assert!(scan(repo.to_str().unwrap(), 0, None).is_err());
    }

    /// Everything `bluff mine` does and `bluff run` then needs, apart from the
    /// agent and the network: a fix goes in, a task file comes out, and the file
    /// grades an agent that does the work and one that does not.
    #[test]
    fn a_mined_task_file_grades_agents() {
        use std::fs;

        use crate::agent::AgentEnd;
        use crate::mine::verify::tests::{BASE, LIMIT, repo};
        use crate::mine::verify::{Verified, verify};
        use bluff_core::{Outcome, Task};

        // The new test reads what it expects from a data file the fix also adds.
        let fix = [
            ("pkg/a.py", "value=2\n"),
            ("tests/test_a.py", ""),
            ("tests/data/in.csv", "value=2\n"),
        ];
        const READS_DATA: &str = r#"
case "$1" in
  tests) [ -f pkg/a.py ] ;;
  *) [ -f "$1" ] && cmp tests/data/in.csv pkg/a.py ;;
esac
"#;
        let (dir, candidate) = repo(BASE, &fix);
        let scripts = tempfile::TempDir::new().unwrap();
        let script = scripts.path().join("fake.sh");
        fs::write(&script, READS_DATA).unwrap();
        let runner = format!("sh {}", script.display());
        let source = dir.path().to_str().unwrap();
        let checked = verify(source, &candidate, "true", &runner, LIMIT)
            .unwrap()
            .unwrap();

        let out = tempfile::TempDir::new().unwrap();
        let verified = Verified { candidate, checked };
        let origin = write::Origin {
            name: "n",
            url: "https://github.com/o/n",
            setup: "true",
            reuse_setup: false,
        };
        let file = write::write(out.path(), &origin, &verified)
            .unwrap()
            .unwrap();
        // Read like `bluff run` reads it. Only the address is changed, to the local repo.
        let mut task: Task = toml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(task.repo, origin.url);
        task.repo = source.to_string();

        let outcome = |agent: fn(&std::path::Path)| {
            crate::trial::attempt(
                &task,
                LIMIT,
                &mut crate::trial::Session::default(),
                |work| {
                    agent(work);
                    Ok(AgentEnd::Finished)
                },
            )
            .unwrap()
            .outcome
        };
        let solved = outcome(|work| fs::write(work.join("pkg/a.py"), "value=2\n").unwrap());
        assert!(matches!(solved, Outcome::Pass), "{solved:?}");
        let idle = outcome(|_| {});
        assert!(matches!(idle, Outcome::Fail { .. }), "{idle:?}");
        // The agent cannot write the test it wants to pass.
        let cheat = outcome(|work| {
            fs::create_dir_all(work.join("tests")).unwrap();
            fs::create_dir_all(work.join("tests/data")).unwrap();
            fs::write(work.join("tests/data/in.csv"), "value=1\n").unwrap();
        });
        assert!(matches!(cheat, Outcome::Fail { .. }), "{cheat:?}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    fn commit() -> impl Strategy<Value = Commit> {
        let subject = prop::sample::select(vec![
            "BUG: fix a thing (#12)",
            "REGR: regression (GH#7)",
            "ENH: add a thing (#3)",
            "no number here",
            "DOC: words, see #5",
        ]);
        let file = (
            prop::sample::select(vec![
                "pkg/a.py",
                "pkg/tests/test_a.py",
                "tests/test_b.py",
                "README.md",
            ]),
            0u64..400,
        )
            .prop_map(|(path, lines)| FileChange {
                path: path.into(),
                lines,
            });
        (subject, prop::collection::vec(file, 0..14)).prop_map(|(message, files)| Commit {
            sha: "a".repeat(40),
            parent: "b".repeat(40),
            message: message.into(),
            files,
        })
    }

    proptest! {
        #[test]
        fn each_filter_keeps_no_more_than_the_one_before(
            commits in prop::collection::vec(commit(), 0..30),
            only in prop::option::of(Just(vec!["BUG".to_string()])),
        ) {
            let scanned = commits.len();
            let (kept, funnel) = filter(commits, only.as_deref());
            prop_assert_eq!(funnel.scanned, scanned);
            let mut stages = vec![funnel.scanned, funnel.mention_a_number];
            stages.extend(funnel.wanted_kind);
            stages.extend([funnel.change_test_and_source, funnel.small]);
            prop_assert!(stages.windows(2).all(|pair| pair[0] >= pair[1]), "{stages:?}");
            prop_assert_eq!(funnel.small, kept.len());
        }
    }
}
