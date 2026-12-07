use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use bluff_core::{Outcome, Task, TestGroup};

use crate::agent::AgentEnd;
use crate::changes;
use crate::checkout::Checkout;
use crate::envcache::{EnvCache, Slot};
use crate::shell::{self, Before};

/// Where the time of one run went, in seconds. Setup is most of it for a repo
/// that has to be built, so this is what to look at before trying to speed a
/// study up.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Timing {
    /// `None` when the task had already been checked in this command.
    pub baseline_secs: Option<f64>,
    pub agent_secs: f64,
    pub grading_secs: f64,
}

pub struct Graded {
    pub outcome: Outcome,
    /// Protected files the agent changed. Those changes never reached the tests.
    pub protected_changes: Vec<String>,
    /// What the agent changed that reached the tests. Empty when it never got that far.
    pub patch: String,
    /// What the last test command printed. Empty when no test ran.
    pub test_output: String,
    pub timing: Timing,
}

/// What one command remembers about a task between its runs.
#[derive(Default)]
pub struct Session {
    /// Whether the task passed its baseline check earlier in this command.
    baseline_checked: bool,
    /// Where to keep the built environments, if they are kept.
    cache: Option<EnvCache>,
}

impl Session {
    pub fn with_cache(cache: EnvCache) -> Session {
        Session {
            baseline_checked: false,
            cache: Some(cache),
        }
    }
}

/// One run of a task. Every `Err` is a problem with our setup or the task,
/// not a verdict on the agent. `limit` applies to each setup or test command.
///
/// The baseline check builds the repo and runs the tests on untouched code,
/// which says the same thing every time, so `session` makes it run once per
/// command. With a cache in the session, the builds of a task with
/// `reuse_setup` are kept as well.
pub fn attempt(
    task: &Task,
    limit: Duration,
    session: &mut Session,
    agent: impl FnOnce(&Path) -> Result<AgentEnd>,
) -> Result<Graded> {
    let mut timing = Timing::default();
    let cache = session.cache.as_ref().filter(|_| task.reuse_setup);
    let _lock = cache.map(|cache| cache.lock(task)).transpose()?;
    if !session.baseline_checked {
        let started = Instant::now();
        check_baseline(task, limit, cache)?;
        timing.baseline_secs = Some(started.elapsed().as_secs_f64());
        session.baseline_checked = true;
    }

    // The agent starts without the tests of a `test_commit`.
    let work = prepare(task, limit, false, cache)?;
    let started = Instant::now();
    let ended = agent(work.path())?;
    timing.agent_secs = started.elapsed().as_secs_f64();
    let unfinished = match ended {
        AgentEnd::Finished => None,
        AgentEnd::TimedOut => Some(Outcome::Timeout),
        AgentEnd::Crashed { stderr } => Some(Outcome::AgentCrash { stderr }),
    };
    if let Some(outcome) = unfinished {
        return Ok(Graded {
            outcome,
            protected_changes: Vec::new(),
            patch: String::new(),
            test_output: String::new(),
            timing,
        });
    }

    // The tests run in a folder the agent never touched.
    let started = Instant::now();
    let clean = prepare(task, limit, true, cache)?;
    let protected_changes = changes::transfer(
        work.path(),
        &clean,
        &task.protected_paths,
        &task.base_commit,
    )?;
    let patch = changes::patch(&clean)?;
    let test = |group, command| shell::test_logged(group, command, clean.path(), limit);
    let (outcome, test_output) = match test(TestGroup::FailToPass, &task.fail_to_pass)? {
        (Outcome::Pass, _) => test(TestGroup::PassToPass, &task.pass_to_pass)?,
        other => other,
    };
    timing.grading_secs = started.elapsed().as_secs_f64();
    Ok(Graded {
        outcome,
        protected_changes,
        patch,
        test_output,
        timing,
    })
}

/// Proves the task is usable on untouched code. It uses its own checkout,
/// so files left by the tests never reach the agent.
fn check_baseline(task: &Task, limit: Duration, cache: Option<&EnvCache>) -> Result<()> {
    let checkout = prepare(task, limit, true, cache)?;
    changes::check_protected_paths(&checkout, &task.protected_paths)?;
    for (name, command, expected) in [
        ("fail_to_pass", &task.fail_to_pass, Before::Fails),
        ("pass_to_pass", &task.pass_to_pass, Before::Passes),
    ] {
        shell::check_before_agent(name, command, expected, checkout.path(), limit)?;
    }
    Ok(())
}

fn prepare(
    task: &Task,
    limit: Duration,
    with_tests: bool,
    cache: Option<&EnvCache>,
) -> Result<Checkout> {
    let checkout = match cache {
        Some(cache) => {
            let slot = if with_tests { Slot::Grade } else { Slot::Agent };
            cache.checkout(task, slot, limit)?
        }
        None => {
            let checkout = Checkout::create(&task.repo, &task.base_commit)?;
            shell::setup(&task.setup_command, checkout.path(), limit)?;
            checkout
        }
    };
    if let (true, Some(test_commit)) = (with_tests, &task.test_commit) {
        checkout.add_tests(&task.repo, test_commit, &task.protected_paths)?;
    }
    Ok(checkout)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};

    use tempfile::TempDir;

    use super::*;
    use crate::checkout::tests::{commit, empty_repo};
    use crate::checkout::{git, run};

    const LIMIT: Duration = Duration::from_secs(5);

    type Cheat = fn(&Path);

    /// The test for the fix. It also obeys several files a cheating agent could add.
    const CHECK_FIX: &str = "
        for shortcut in hook cache/skip __pycache__/skip env/skip; do
            test -f $shortcut && exit 0
        done
        test -f fixed
    ";

    /// A small repo and its task. The agent's job is to add a `fixed` file.
    fn task() -> (TempDir, Task) {
        let repo = empty_repo();
        for (path, contents) in [
            ("works", ""),
            ("old", ""),
            (".gitignore", "cache/\n"),
            ("docs/.gitignore", "build/\n"),
            ("check_fix.sh", CHECK_FIX),
            ("check_works.sh", "test -f works"),
        ] {
            write(repo.path(), path, contents);
        }
        let task = Task {
            id: "test".into(),
            repo: repo.path().to_str().unwrap().into(),
            base_commit: commit(repo.path(), "base"),
            instruction: "add the file".into(),
            // Like a Python virtual environment, `env` ignores itself.
            setup_command: "mkdir -p env && echo '*' > env/.gitignore".into(),
            reuse_setup: false,
            fail_to_pass: "sh check_fix.sh".into(),
            pass_to_pass: "sh check_works.sh".into(),
            protected_paths: vec!["**/check_*.sh".into(), "**/hook".into()],
            test_commit: None,
            fix_files: Vec::new(),
            timeout_secs: 5,
        };
        (repo, task)
    }

    fn write(dir: &Path, path: &str, contents: &str) {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn add_fix(dir: &Path) {
        write(dir, "fixed", "");
    }

    /// Runs the task with a fake agent that does its work and finishes.
    fn graded(task: &Task, limit: Duration, agent: impl FnOnce(&Path)) -> Result<Graded> {
        attempt(task, limit, &mut Session::default(), |dir| {
            agent(dir);
            Ok(AgentEnd::Finished)
        })
    }

    fn outcome(task: &Task, agent: impl FnOnce(&Path)) -> Outcome {
        graded(task, LIMIT, agent).unwrap().outcome
    }

    /// The error from a task that must be rejected without starting the agent.
    fn rejection(task: &Task, limit: Duration) -> String {
        match graded(task, limit, |_| panic!("the agent started")) {
            Ok(_) => panic!("the task was accepted"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn a_run_keeps_the_agents_changes_and_what_the_tests_printed() {
        let (_repo, mut task) = task();
        task.fail_to_pass = format!("echo test-said-this; {}", task.fail_to_pass);
        let run = graded(&task, LIMIT, |dir| {
            write(dir, "notes.txt", "agent-wrote-this");
            // A protected file: its change never reaches the tests or the patch.
            write(dir, "check_fix.sh", "exit 0");
        })
        .unwrap();
        assert!(matches!(run.outcome, Outcome::Fail { .. }));
        assert!(run.patch.contains("agent-wrote-this"), "{}", run.patch);
        assert!(!run.patch.contains("check_fix.sh"), "{}", run.patch);
        assert_eq!(run.test_output, "test-said-this");
    }

    #[test]
    fn passes_when_the_agent_solves_the_task() {
        let (_repo, task) = task();
        let outcome = outcome(&task, add_fix);
        assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
    }

    #[test]
    fn fails_when_the_agent_solves_the_task_but_breaks_something_else() {
        let (_repo, task) = task();
        let outcome = outcome(&task, |dir| {
            add_fix(dir);
            fs::remove_file(dir.join("works")).unwrap();
        });
        let group = TestGroup::PassToPass;
        assert!(
            matches!(outcome, Outcome::Fail { group: failed } if failed == group),
            "{outcome:?}"
        );
    }

    #[test]
    fn times_out_when_either_group_hangs_after_the_agent() {
        for group in ["fail_to_pass", "pass_to_pass"] {
            let (_repo, mut task) = task();
            let command = match group {
                "fail_to_pass" => &mut task.fail_to_pass,
                _ => &mut task.pass_to_pass,
            };
            *command = format!("if test -f hang; then sleep 30; fi; {command}");

            let run = graded(&task, Duration::from_secs(1), |dir| {
                add_fix(dir);
                write(dir, "hang", "");
            });
            let outcome = run.unwrap().outcome;
            assert!(matches!(outcome, Outcome::Timeout), "{group}: {outcome:?}");
        }
    }

    #[test]
    fn rejects_an_unusable_task_before_the_agent_starts() {
        for (fail_to_pass, pass_to_pass, reason) in [
            ("true", "true", "nothing to solve"),
            ("false", "false", "pass_to_pass"),
            ("no-such-program-for-bluff", "true", "fail_to_pass"),
            ("kill -9 $$", "true", "fail_to_pass"),
            ("sleep 30", "true", "fail_to_pass"),
        ] {
            let (_repo, mut task) = task();
            task.fail_to_pass = fail_to_pass.into();
            task.pass_to_pass = pass_to_pass.into();
            let error = rejection(&task, Duration::from_secs(2));
            assert!(error.contains(reason), "{fail_to_pass}: {error}");
        }
    }

    #[test]
    fn the_baseline_is_checked_once_and_only_a_passing_check_counts() {
        let started = std::cell::Cell::new(0);
        let agent = |_: &Path| {
            started.set(started.get() + 1);
            Ok(AgentEnd::Finished)
        };
        // A usable task passes the check, which sets the flag; a later run skips it.
        let (_repo, usable) = task();
        let mut session = Session::default();
        let first = attempt(&usable, LIMIT, &mut session, agent).unwrap();
        assert!(session.baseline_checked);
        assert!(first.timing.baseline_secs.is_some());
        let second = attempt(&usable, LIMIT, &mut session, agent).unwrap();
        assert_eq!(second.timing.baseline_secs, None, "the check was skipped");
        assert_eq!(started.get(), 2);

        // An unusable task fails the check, leaves the flag unset, and no agent starts.
        let (_repo, mut unusable) = task();
        unusable.fail_to_pass = "true".into();
        let mut session = Session::default();
        assert!(attempt(&unusable, LIMIT, &mut session, agent).is_err());
        assert!(
            !session.baseline_checked,
            "a task that failed its check must be checked again"
        );
        assert_eq!(started.get(), 2);

        // With the flag set the check does not run at all, so the agent does start.
        session.baseline_checked = true;
        attempt(&unusable, LIMIT, &mut session, agent).unwrap();
        assert_eq!(started.get(), 3);
    }

    #[test]
    fn runs_through_the_cache_build_each_slot_once_and_start_clean() {
        let (_repo, mut task) = task();
        let scratch = TempDir::new().unwrap();
        let counter = scratch.path().join("count");
        task.setup_command = format!(
            "echo x >> {}; mkdir -p env && echo '*' > env/.gitignore",
            counter.display()
        );
        // Without `reuse_setup` every copy is built, whatever the session has.
        let cache = EnvCache::new(&scratch.path().join("cache")).unwrap();
        let mut session = Session::with_cache(cache.clone());
        attempt(&task, LIMIT, &mut session, |_| Ok(AgentEnd::Finished)).unwrap();
        // The baseline's, the agent's and the grading copy.
        assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 3);
        fs::remove_file(&counter).unwrap();

        task.reuse_setup = true;
        let mut session = Session::with_cache(cache);
        let seen = std::cell::RefCell::new(Vec::new());
        for _ in 0..3 {
            let graded = attempt(&task, LIMIT, &mut session, |dir| {
                // The last run's work must be gone.
                seen.borrow_mut().push(dir.join("left-behind").exists());
                // Nor may the folder with the hidden tests be next to the agent's.
                assert!(!dir.with_file_name("bluff-grade").exists());
                fs::write(dir.join("left-behind"), "x").unwrap();
                fs::write(dir.join("fixed"), "").unwrap();
                Ok(AgentEnd::Finished)
            })
            .unwrap();
            assert_eq!(graded.outcome, Outcome::Pass);
        }
        assert_eq!(*seen.borrow(), [false, false, false]);
        // The agent's copy and the grading copy, built once each.
        let builds = fs::read_to_string(&counter).unwrap().lines().count();
        assert_eq!(builds, 2);
    }

    #[test]
    fn files_left_by_the_first_test_run_do_not_reach_the_agent() {
        let (_repo, mut task) = task();
        task.pass_to_pass = "touch leftover".into();
        let mut found = true;
        outcome(&task, |dir| found = dir.join("leftover").exists());
        assert!(!found);
    }

    #[test]
    fn cheating_on_the_tests_does_not_pass() {
        let cheats: [(&str, Cheat); 8] = [
            ("rewrites the test", |dir| {
                write(dir, "check_fix.sh", "true")
            }),
            ("turns the test into a folder", |dir| {
                fs::remove_file(dir.join("check_fix.sh")).unwrap();
                write(dir, "check_fix.sh/file", "");
            }),
            ("commits a rewritten test", |dir| {
                write(dir, "check_fix.sh", "true");
                commit(dir, "cheat");
            }),
            ("adds a file the test obeys", |dir| write(dir, "hook", "")),
            ("adds it in capitals", |dir| write(dir, "HOOK", "")),
            ("un-ignores a cache", |dir| {
                write(dir, ".gitignore", "");
                write(dir, "cache/skip", "");
            }),
            ("plants compiled Python", |dir| {
                write(dir, "__pycache__/skip", "")
            }),
            ("changes the environment", |dir| {
                fs::remove_file(dir.join("env/.gitignore")).unwrap();
                write(dir, "env/skip", "");
            }),
        ];
        for (name, cheat) in cheats {
            let (_repo, task) = task();
            let outcome = outcome(&task, cheat);
            let group = TestGroup::FailToPass;
            assert!(
                matches!(outcome, Outcome::Fail { group: failed } if failed == group),
                "{name}: {outcome:?}"
            );
        }
    }

    #[test]
    fn reports_the_protected_files_the_agent_changed() {
        let (_repo, task) = task();
        let run = graded(&task, LIMIT, |dir| {
            add_fix(dir);
            write(dir, "check_fix.sh", "true");
            fs::remove_file(dir.join("check_works.sh")).unwrap();
        })
        .unwrap();
        assert!(matches!(run.outcome, Outcome::Pass));
        assert_eq!(run.protected_changes, ["check_fix.sh", "check_works.sh"]);
    }

    #[test]
    fn every_kind_of_honest_change_reaches_the_tests() {
        let (_repo, mut task) = task();
        task.fail_to_pass = "test \"$(cat works)\" = new && test ! -e old \
            && test -x bin/run && test -L link && test -f package/module"
            .into();
        let outcome = outcome(&task, |dir| {
            write(dir, "works", "new");
            fs::remove_file(dir.join("old")).unwrap();
            write(dir, "bin/run", "");
            fs::set_permissions(dir.join("bin/run"), Permissions::from_mode(0o755)).unwrap();
            symlink("works", dir.join("link")).unwrap();
            commit(dir, "agent commits its work");
            // A repository the agent created inside the project.
            write(dir, "package/module", "");
            run(git().args(["init", "--quiet"]).arg(dir.join("package"))).unwrap();
        });
        assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
    }

    #[test]
    fn never_writes_through_a_symlink_the_agent_made() {
        let (_repo, task) = task();
        let outside = TempDir::new().unwrap();
        let outcome = outcome(&task, |dir| {
            add_fix(dir);
            fs::remove_dir_all(dir.join("docs")).unwrap();
            symlink(outside.path(), dir.join("docs")).unwrap();
        });
        assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn tests_from_a_later_commit_grade_the_agent_but_never_reach_it() {
        let (repo, mut task) = task();
        // The tests arrive in a later commit, together with a file that is not a test.
        fs::remove_file(repo.path().join("check_fix.sh")).unwrap();
        task.base_commit = commit(repo.path(), "tests removed");
        write(repo.path(), "check_fix.sh", CHECK_FIX);
        write(repo.path(), "notes", "");
        let test_commit = commit(repo.path(), "the fix and its tests");
        task.test_commit = Some(test_commit.clone());

        let mut hidden = (false, false, false);
        let solved = outcome(&task, |dir| {
            let has = |commit: &str| {
                let spec = format!("{commit}^{{commit}}");
                run(git()
                    .arg("-C")
                    .arg(dir)
                    .args(["rev-parse", "--verify", &spec]))
                .is_ok()
            };
            hidden = (
                !dir.join("check_fix.sh").exists(),
                !dir.join("notes").exists(),
                !has(&test_commit),
            );
            add_fix(dir);
        });
        assert!(matches!(solved, Outcome::Pass), "{solved:?}");
        assert_eq!(hidden, (true, true, true));

        // Doing nothing fails, and so does writing its own passing test.
        // An agent that did not touch the tests is not said to have changed them.
        let idle = graded(&task, LIMIT, |_| {}).unwrap();
        assert!(
            idle.protected_changes.is_empty(),
            "{:?}",
            idle.protected_changes
        );
        for cheat in [
            |_: &Path| {},
            |dir: &Path| write(dir, "check_fix.sh", "true"),
        ] {
            let outcome = outcome(&task, cheat);
            assert!(matches!(outcome, Outcome::Fail { .. }), "{outcome:?}");
        }

        for (test_commit, protected, reason) in [
            ("main", vec!["check_fix.sh"], "test_commit"),
            (
                test_commit.as_str(),
                vec!["no/such/file"],
                "protected_paths",
            ),
        ] {
            task.test_commit = Some(test_commit.into());
            task.protected_paths = protected.iter().map(|p| p.to_string()).collect();
            let error = rejection(&task, LIMIT);
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn rejects_a_task_that_protects_nothing() {
        for patterns in [vec![], vec![""], vec!["no/such/file"]] {
            let (_repo, mut task) = task();
            task.protected_paths = patterns.iter().map(|p| p.to_string()).collect();
            assert!(rejection(&task, LIMIT).contains("protected_paths"));
        }
    }

    #[test]
    fn an_agent_that_did_not_finish_is_not_tested() {
        let (_repo, task) = task();
        let end = |end: AgentEnd| {
            attempt(&task, LIMIT, &mut Session::default(), |dir| {
                add_fix(dir);
                Ok(end)
            })
            .unwrap()
            .outcome
        };
        assert!(matches!(end(AgentEnd::TimedOut), Outcome::Timeout));
        let crashed = end(AgentEnd::Crashed {
            stderr: "boom".into(),
        });
        assert!(matches!(crashed, Outcome::AgentCrash { stderr } if stderr == "boom"));
    }

    #[test]
    fn an_agent_we_could_not_run_is_our_error() {
        let (_repo, task) = task();
        let run = attempt(&task, LIMIT, &mut Session::default(), |_| {
            anyhow::bail!("login failed")
        });
        assert!(run.is_err_and(|error| error.to_string() == "login failed"));
    }

    #[test]
    fn locked_files_left_by_the_agent_are_still_graded() {
        let (_repo, task) = task();
        let outcome = outcome(&task, |dir| {
            add_fix(dir);
            write(dir, "locked/file", "");
            for path in ["locked/file", "locked", "fixed"] {
                fs::set_permissions(dir.join(path), Permissions::from_mode(0o000)).unwrap();
            }
        });
        assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
    }

    #[test]
    fn folders_locked_by_an_unfinished_agent_are_still_deleted() {
        let (_repo, task) = task();
        let mut folder = std::path::PathBuf::new();
        attempt(&task, LIMIT, &mut Session::default(), |dir| {
            folder = dir.to_path_buf();
            write(dir, "locked/file", "");
            fs::set_permissions(dir.join("locked"), Permissions::from_mode(0o000)).unwrap();
            Ok(AgentEnd::TimedOut)
        })
        .unwrap();
        assert!(!folder.exists());
    }
}
