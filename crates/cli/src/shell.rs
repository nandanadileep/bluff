use std::io::{Read, Seek};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bluff_core::{Outcome, TestGroup};
use rustix::process::{Pid, Signal, kill_process_group};

/// The limit for each setup or test command, unless `--command-limit-secs` says otherwise.
const DEFAULT_LIMIT: Duration = Duration::from_secs(600);

pub fn command_limit(secs: Option<u64>) -> Duration {
    secs.map_or(DEFAULT_LIMIT, Duration::from_secs)
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Without this, Ctrl+C would end `bluff` and leave commands and folders behind.
pub fn catch_interrupts() -> Result<()> {
    ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::SeqCst))
        .context("could not set the Ctrl+C handler")
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Waits until `child` exits, `limit` passes or you press Ctrl+C.
/// `None` means it is still running.
pub fn wait(child: &mut Child, limit: Duration) -> Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if interrupted() || Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Runs before the agent, so any failure means the environment is broken.
pub fn setup(command: &str, dir: &Path, limit: Duration) -> Result<()> {
    match shell(command, dir, limit)? {
        Run::Exited { status, .. } if status.success() => Ok(()),
        run => bail!(run.describe("setup_command")),
    }
}

/// What a test command must do on untouched code.
#[derive(Clone, Copy)]
pub enum Before {
    Fails,
    Passes,
}

/// An `Err` means the task is not usable, so the agent should not start.
pub fn check_before_agent(
    name: &str,
    command: &str,
    expected: Before,
    dir: &Path,
    limit: Duration,
) -> Result<()> {
    let run = shell(command, dir, limit)?;
    let passed = match &run {
        // 126 and 127 are the shell saying it cannot run the command.
        // No code at all means a signal killed it.
        Run::Exited { status, .. } if !matches!(status.code(), Some(126 | 127) | None) => {
            status.success()
        }
        _ => bail!(run.describe(&format!("{name}, before the agent,"))),
    };
    match (expected, passed) {
        (Before::Fails, true) => {
            bail!("{name} already passes before the agent, so there is nothing to solve")
        }
        (Before::Passes, false) => bail!(run.describe(&format!("{name}, before the agent,"))),
        _ => Ok(()),
    }
}

/// Runs after the agent. The command worked before it, so any failure now counts.
pub fn test(group: TestGroup, command: &str, dir: &Path, limit: Duration) -> Result<Outcome> {
    Ok(test_logged(group, command, dir, limit)?.0)
}

/// Like `test`, and also gives what the command printed, to show why it failed.
pub fn test_logged(
    group: TestGroup,
    command: &str,
    dir: &Path,
    limit: Duration,
) -> Result<(Outcome, String)> {
    Ok(match shell(command, dir, limit)? {
        Run::Exited { status, output } if status.success() => (Outcome::Pass, output),
        Run::Exited { output, .. } => (Outcome::Fail { group }, output),
        Run::TimedOut => (Outcome::Timeout, "ran past its time limit".into()),
    })
}

enum Run {
    Exited { status: ExitStatus, output: String },
    TimedOut,
}

impl Run {
    fn describe(&self, name: &str) -> String {
        match self {
            Run::Exited { status, output } => format!("{name} failed ({status}): {output}"),
            Run::TimedOut => format!("{name} ran past its time limit"),
        }
    }
}

/// Runs `command` in its own process group, and kills the whole group afterwards.
fn shell(command: &str, dir: &Path, limit: Duration) -> Result<Run> {
    // A file rather than a pipe: a full pipe would block the command.
    let mut log = tempfile::tempfile().context("could not create a log file")?;
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .process_group(0)
        .spawn()
        .context("could not start the shell")?;

    let finished = wait(&mut child, limit)?;

    // Fails harmlessly when nothing is left in the group.
    let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
    child.wait()?;

    if interrupted() {
        bail!("interrupted");
    }
    let Some(status) = finished else {
        return Ok(Run::TimedOut);
    };

    let mut bytes = Vec::new();
    log.rewind()?;
    log.read_to_end(&mut bytes)?;
    Ok(Run::Exited {
        status,
        output: String::from_utf8_lossy(&bytes).trim().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);
    const SHORT: Duration = Duration::from_millis(200);

    fn here() -> &'static Path {
        Path::new(".")
    }

    #[test]
    fn exit_status_decides_the_verdict() {
        let test = |command| test(TestGroup::FailToPass, command, here(), LONG);
        assert!(matches!(test("exit 0"), Ok(Outcome::Pass)));
        for command in ["exit 1", "exit 101", "exit 127", "kill -9 $$"] {
            let verdict = test(command);
            assert!(matches!(verdict, Ok(Outcome::Fail { .. })), "{command}");
        }
    }

    #[test]
    fn setup_fails_with_the_command_output_unless_it_exits_zero_in_time() {
        assert!(setup("exit 0", here(), LONG).is_ok());
        assert!(setup("sleep 30", here(), SHORT).is_err());

        let failed = setup("echo to-stdout; echo to-stderr >&2; exit 1", here(), LONG);
        let error = failed.unwrap_err().to_string();
        assert!(error.contains("to-stdout") && error.contains("to-stderr"));
    }

    #[test]
    fn nothing_started_by_a_command_outlives_it() {
        // One command times out and one exits while its child is still running.
        for (command, limit) in [
            ("(sleep 1; touch late) & wait", SHORT),
            ("(sleep 1; touch late) & exit 0", LONG),
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            test(TestGroup::PassToPass, command, dir.path(), limit).unwrap();
            thread::sleep(Duration::from_millis(1500));
            assert!(!dir.path().join("late").exists(), "{command}");
        }
    }
}
