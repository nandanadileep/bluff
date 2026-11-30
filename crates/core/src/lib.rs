use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One task, as written in a `tasks/*.toml` file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    /// A URL or a local path that git can fetch from.
    pub repo: String,
    /// Full 40-character commit SHA the agent starts from.
    pub base_commit: String,
    pub instruction: String,
    /// Prepares a fresh checkout. If it fails, the result is an infra error.
    /// It runs before the agent's changes arrive, so test commands must build what they test.
    pub setup_command: String,
    /// Tests the agent must fix: they fail before it and must pass after it.
    pub fail_to_pass: String,
    /// Tests the agent must not break: they pass before it and after it.
    pub pass_to_pass: String,
    /// Git glob patterns for the tests and their settings. The agent's changes
    /// to matching files are discarded before grading.
    pub protected_paths: Vec<String>,
    pub timeout_secs: u64,
}

/// The two sets of tests a task declares, named as in the task file.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TestGroup {
    FailToPass,
    PassToPass,
}

#[derive(Debug, Serialize)]
pub enum Outcome {
    Pass,
    /// `group` is the first one that failed. `PassToPass` means the agent solved
    /// the task but broke something else. After `FailToPass`, the other never ran.
    Fail {
        group: TestGroup,
    },
    Timeout,
    AgentCrash {
        stderr: String,
    },
    /// Our setup or the task broke. Never counted against the agent.
    InfraError {
        reason: String,
    },
}

/// The agent as it described itself when it started.
#[derive(Debug, Serialize)]
pub struct AgentInfo {
    pub model: String,
    pub version: String,
}

/// One run of one task, as saved in `result.json`.
#[derive(Debug, Serialize)]
pub struct TrialResult {
    pub task_id: String,
    pub outcome: Outcome,
    /// `None` only for an infra error, when the run broke before giving a verdict.
    pub agent: Option<AgentInfo>,
    /// Protected files the agent changed.
    pub protected_changes: Vec<String>,
    /// The whole run, including setup and tests.
    pub duration_secs: f64,
    /// `None` when the cost is unknown, which is different from zero.
    pub cost_usd: Option<f64>,
    /// `None` when the run broke before there was a trace file.
    pub trace_path: Option<PathBuf>,
}
