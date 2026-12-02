use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use bluff_core::TrialResult;

/// Writes `result.json` into `folder`. The file appears complete or not at all,
/// and an existing one is never replaced.
pub fn save(result: &TrialResult, folder: &Path) -> Result<PathBuf> {
    // A run that broke early has no folder yet.
    std::fs::create_dir_all(folder).context("could not create the results folder")?;
    let path = folder.join("result.json");
    let mut file = tempfile::NamedTempFile::new_in(folder).context("could not write the result")?;
    serde_json::to_writer_pretty(&mut file, result)?;
    writeln!(file)?;
    file.persist_noclobber(&path)
        .map_err(|failed| failed.error)
        .with_context(|| format!("could not save {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use bluff_core::{AgentInfo, Outcome, SCHEMA_VERSION, TestGroup};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn saves_the_whole_result_once() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("results/run");
        let mut result = TrialResult {
            schema_version: SCHEMA_VERSION,
            task_id: "task".into(),
            task_fingerprint: "abc".into(),
            runner_fingerprint: "def".into(),
            outcome: Outcome::Fail {
                group: TestGroup::PassToPass,
            },
            agent: Some(AgentInfo {
                model: "m".into(),
                version: "1.2".into(),
            }),
            protected_changes: vec!["test.py".into()],
            duration_secs: 1.5,
            cost_usd: None,
            trace_path: Some("trace.jsonl".into()),
        };
        let path = save(&result, &folder).unwrap();

        result.outcome = Outcome::Pass;
        assert!(save(&result, &folder).is_err());

        let text = std::fs::read_to_string(path).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            saved,
            json!({
                "schema_version": SCHEMA_VERSION,
                "task_id": "task",
                "task_fingerprint": "abc",
                "runner_fingerprint": "def",
                "outcome": { "Fail": { "group": "pass_to_pass" } },
                "agent": { "model": "m", "version": "1.2" },
                "protected_changes": ["test.py"],
                "duration_secs": 1.5,
                "cost_usd": null,
                "trace_path": "trace.jsonl",
            })
        );
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
    }
}
