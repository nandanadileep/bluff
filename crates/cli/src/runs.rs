//! Reads saved runs back from their folders: the trace, the kept patch and how
//! the run was graded. The commands that explain runs (`retrieval`, `why`) all
//! start here, so there is one place that knows what a run folder holds.

use std::path::Path;

use anyhow::{Context, Result};
use bluff_core::{Outcome, TrialResult};

use crate::trace::{self, TraceSummary};

/// One saved run.
pub struct SavedRun {
    /// The run folder's name, or the trace file's path when one file was given.
    pub name: String,
    /// How it was graded. `None` when there is no readable `result.json`.
    pub outcome: Option<Outcome>,
    pub trace: TraceSummary,
    /// The agent's kept changes. `None` for a run saved before bluff kept them.
    pub patch: Option<String>,
}

impl SavedRun {
    /// Whether the run passed. `None` when it was not graded: no result, or an
    /// infra error, which says nothing about the agent.
    pub fn passed(&self) -> Option<bool> {
        match self.outcome.as_ref()? {
            Outcome::Pass => Some(true),
            Outcome::InfraError { .. } => None,
            _ => Some(false),
        }
    }
}

/// The runs at `path`: a trace file, a run folder, or a batch folder of runs.
pub fn load(path: &Path) -> Result<Vec<SavedRun>> {
    trace::find(path)?
        .into_iter()
        .map(|(name, trace_path)| {
            let folder = trace_path.parent().context("a trace has a folder")?;
            let text = std::fs::read_to_string(&trace_path)
                .with_context(|| format!("could not read {}", trace_path.display()))?;
            let trace = trace::summarize(&text)
                .with_context(|| format!("{} is not a known trace format", trace_path.display()))?;
            Ok(SavedRun {
                name,
                outcome: saved_outcome(folder),
                trace,
                patch: saved_patch(folder),
            })
        })
        .collect()
}

/// The agent's kept changes. A graded run always saves its test output, so a
/// run with that file but no patch kept nothing. A run with neither was saved
/// before bluff kept evidence, and its patch is unknown.
fn saved_patch(folder: &Path) -> Option<String> {
    match std::fs::read_to_string(folder.join("patch.diff")) {
        Ok(patch) => Some(patch),
        Err(_) if folder.join("grade.log").is_file() => Some(String::new()),
        Err(_) => None,
    }
}

fn saved_outcome(folder: &Path) -> Option<Outcome> {
    let text = std::fs::read_to_string(folder.join("result.json")).ok()?;
    Some(TrialResult::from_json(&text).ok()?.outcome)
}

#[cfg(test)]
mod tests {
    use bluff_core::TestGroup;

    use super::*;

    #[test]
    fn a_missing_patch_is_empty_only_when_the_run_kept_its_evidence() {
        let folder = tempfile::TempDir::new().unwrap();
        // Saved before bluff kept evidence: neither file, so unknown.
        assert_eq!(saved_patch(folder.path()), None);
        // A graded run that changed nothing has the test output but no patch.
        std::fs::write(folder.path().join("grade.log"), "1 passed\n").unwrap();
        assert_eq!(saved_patch(folder.path()), Some(String::new()));
        std::fs::write(folder.path().join("patch.diff"), "diff --git a/x b/x\n").unwrap();
        assert_eq!(
            saved_patch(folder.path()).as_deref(),
            Some("diff --git a/x b/x\n")
        );
    }

    fn run_with(outcome: Option<Outcome>) -> SavedRun {
        SavedRun {
            name: "run-01".into(),
            outcome,
            trace: trace::summarize(r#"{"type":"result","subtype":"success"}"#).unwrap(),
            patch: None,
        }
    }

    #[test]
    fn only_a_graded_run_has_a_verdict() {
        assert_eq!(run_with(Some(Outcome::Pass)).passed(), Some(true));
        let failed = Outcome::Fail {
            group: TestGroup::FailToPass,
        };
        assert_eq!(run_with(Some(failed)).passed(), Some(false));
        assert_eq!(run_with(Some(Outcome::Timeout)).passed(), Some(false));
        let infra = Outcome::InfraError {
            reason: "git".into(),
        };
        assert_eq!(run_with(Some(infra)).passed(), None);
        assert_eq!(run_with(None).passed(), None);
    }
}
