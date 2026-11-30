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

#[derive(Debug, Serialize)]
pub enum Outcome {
    Pass,
    Fail,
    Timeout,
    AgentCrash {
        stderr: String,
    },
    /// Our setup or the task broke. Never counted against the agent.
    InfraError {
        reason: String,
    },
}

#[derive(Debug, Serialize)]
pub struct TrialResult {
    pub task_id: String,
    pub outcome: Outcome,
    /// Protected files the agent changed.
    pub protected_changes: Vec<String>,
    pub duration_secs: f64,
    /// `None` when the cost is unknown, which is different from zero.
    pub cost_usd: Option<f64>,
    /// `None` when the agent never started, so there is no trace.
    pub trace_path: Option<PathBuf>,
}
