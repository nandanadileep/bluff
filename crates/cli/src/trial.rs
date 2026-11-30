use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use bluff_core::{Outcome, Task};

use crate::checkout::Checkout;
use crate::commands::{self, Before};

/// One run of a task. Every `Err` is a problem with our setup or the task,
/// never with the agent. `limit` applies to each setup or test command.
pub fn attempt(task: &Task, limit: Duration, agent: impl FnOnce(&Path)) -> Result<Outcome> {
    check_baseline(task, limit)?;

    let checkout = prepare(task, limit)?;
    agent(checkout.path());
    match commands::test(&task.fail_to_pass, checkout.path(), limit)? {
        Outcome::Pass => commands::test(&task.pass_to_pass, checkout.path(), limit),
        other => Ok(other),
    }
}

/// Proves the task is usable on untouched code. It uses its own checkout,
/// so files left by the tests never reach the agent.
fn check_baseline(task: &Task, limit: Duration) -> Result<()> {
    let checkout = prepare(task, limit)?;
    for (name, command, expected) in [
        ("fail_to_pass", &task.fail_to_pass, Before::Fails),
        ("pass_to_pass", &task.pass_to_pass, Before::Passes),
    ] {
        commands::check_before_agent(name, command, expected, checkout.path(), limit)?;
    }
    Ok(())
}

fn prepare(task: &Task, limit: Duration) -> Result<Checkout> {
    let checkout = Checkout::create(&task.repo, &task.base_commit)?;
    commands::setup(&task.setup_command, checkout.path(), limit)?;
    Ok(checkout)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::checkout::tests::{commit, empty_repo};

    const LIMIT: Duration = Duration::from_secs(5);

    /// A task whose repo has a `works` file. The agent's job is to add `fixed`.
    fn task() -> (TempDir, Task) {
        let repo = empty_repo();
        fs::write(repo.path().join("works"), "").unwrap();
        let task = Task {
            id: "test".into(),
            repo: repo.path().to_str().unwrap().into(),
            base_commit: commit(repo.path(), "base"),
            instruction: "add the file".into(),
            setup_command: "true".into(),
            fail_to_pass: "test -f fixed".into(),
            pass_to_pass: "test -f works".into(),
            timeout_secs: 5,
        };
        (repo, task)
    }

    fn add_fix(dir: &Path) {
        fs::write(dir.join("fixed"), "").unwrap();
    }

    /// The error from a task that must be rejected without starting the agent.
    fn rejection(task: &Task, limit: Duration) -> String {
        attempt(task, limit, |_| panic!("the agent started"))
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn passes_when_the_agent_solves_the_task() {
        let (_repo, task) = task();
        let outcome = attempt(&task, LIMIT, add_fix);
        assert!(matches!(outcome, Ok(Outcome::Pass)), "{outcome:?}");
    }

    #[test]
    fn fails_when_the_agent_does_nothing() {
        let (_repo, task) = task();
        let outcome = attempt(&task, LIMIT, |_| {});
        assert!(matches!(outcome, Ok(Outcome::Fail)), "{outcome:?}");
    }

    #[test]
    fn fails_when_the_agent_solves_the_task_but_breaks_something_else() {
        let (_repo, task) = task();
        let outcome = attempt(&task, LIMIT, |dir| {
            add_fix(dir);
            fs::remove_file(dir.join("works")).unwrap();
        });
        assert!(matches!(outcome, Ok(Outcome::Fail)), "{outcome:?}");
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

            let outcome = attempt(&task, Duration::from_secs(1), |dir| {
                add_fix(dir);
                fs::write(dir.join("hang"), "").unwrap();
            });
            assert!(
                matches!(outcome, Ok(Outcome::Timeout)),
                "{group}: {outcome:?}"
            );
        }
    }

    #[test]
    fn rejects_a_task_with_nothing_to_solve() {
        let (_repo, mut task) = task();
        task.fail_to_pass = "true".into();
        assert!(rejection(&task, LIMIT).contains("nothing to solve"));
    }

    #[test]
    fn rejects_a_task_whose_code_is_already_broken() {
        let (_repo, mut task) = task();
        task.pass_to_pass = "false".into();
        assert!(rejection(&task, LIMIT).contains("pass_to_pass"));
    }

    #[test]
    fn rejects_a_task_whose_commands_cannot_run_or_hang() {
        for broken in ["no-such-program-for-bluff", "sleep 30"] {
            let (_repo, mut task) = task();
            task.fail_to_pass = broken.into();
            assert!(rejection(&task, Duration::from_secs(1)).contains("fail_to_pass"));
        }
    }

    #[test]
    fn files_left_by_the_first_test_run_do_not_reach_the_agent() {
        let (_repo, mut task) = task();
        task.pass_to_pass = "touch leftover".into();
        let mut found = true;
        attempt(&task, LIMIT, |dir| found = dir.join("leftover").exists()).unwrap();
        assert!(!found);
    }
}
