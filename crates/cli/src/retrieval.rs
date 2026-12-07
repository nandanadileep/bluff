//! Did the agent find the place the real fix changed?
//!
//! A task lists the source files its fix touched (`fix_files`). This compares
//! them with what one run did, so a failed run can be told apart: it never went
//! near the right file, or it went there and still got it wrong.
//!
//! Nothing here reads a file or runs anything. `command` finds the runs and
//! reads their folders, and this part may use only the trace summary
//! (`crates/cli/tests/architecture.rs` checks it).

mod command;

use std::collections::BTreeSet;

pub use command::show;

use crate::trace::TraceSummary;

/// One run measured against the fix.
#[derive(Debug, Clone, PartialEq)]
pub struct Retrieval {
    /// Fix files the agent opened, named in a command, edited, or changed in its patch.
    pub looked_at: Vec<String>,
    pub missed: Vec<String>,
    /// Fix files the agent changed.
    pub edited: Vec<String>,
    /// Files the agent changed that the fix did not. Empty when the patch is
    /// unknown, since the trace also lists the test edits that were discarded.
    pub other_edits: Vec<String>,
    /// Whether `edited` comes from the saved patch. If not, it is what the
    /// agent's edit tools touched, which misses edits made through the shell.
    pub from_patch: bool,
    /// Whether the trace shows any tool call. Without one, a file in `missed` may
    /// have been looked at all the same.
    pub looks_known: bool,
}

impl Retrieval {
    pub fn fix_files(&self) -> usize {
        self.looked_at.len() + self.missed.len()
    }

    /// The share of the fix's files the agent looked at, from 0 to 1.
    pub fn recall(&self) -> f64 {
        self.looked_at.len() as f64 / self.fix_files() as f64
    }
}

/// Compares a run with the files the fix changed. `patch` is the agent's
/// `patch.diff`, which has its changes to source files and none to tests, or
/// `None` for a run saved before patches were kept.
///
/// Looking at a file is judged from the trace: a read or edit tool opened it,
/// or a shell command names it. A file that only turned up in a search result
/// does not count, so recall is a lower bound. An agent that never names its
/// files, such as one that runs a script over a whole folder, scores low.
pub fn measure(fix_files: &[String], trace: &TraceSummary, patch: Option<&str>) -> Retrieval {
    let changed = patch.map(patch_files).unwrap_or_default();
    let (mut looked_at, mut missed, mut edited) = (Vec::new(), Vec::new(), Vec::new());
    for file in fix_files {
        let in_patch = changed.contains(file);
        let by_tool = trace.files_edited.contains(file);
        let seen = in_patch
            || by_tool
            || trace.files_read.contains(file)
            || trace.commands.iter().any(|command| command.contains(file));
        if seen { &mut looked_at } else { &mut missed }.push(file.clone());
        if in_patch || (patch.is_none() && by_tool) {
            edited.push(file.clone());
        }
    }
    let other_edits = changed
        .into_iter()
        .filter(|file| !fix_files.contains(file))
        .collect();
    Retrieval {
        looked_at,
        missed,
        edited,
        other_edits,
        from_patch: patch.is_some(),
        looks_known: trace.total_tool_calls() > 0,
    }
}

/// The files a unified diff changes, from its `diff --git a/x b/x` lines.
pub fn patch_files(patch: &str) -> BTreeSet<String> {
    patch
        .lines()
        .filter_map(|line| line.strip_prefix("diff --git a/"))
        .filter_map(|rest| rest.split_once(" b/").map(|(old, _)| old.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::summarize;

    fn trace(lines: &[&str]) -> TraceSummary {
        summarize(&lines.join("\n")).unwrap()
    }

    const PATCH: &str = "diff --git a/pkg/a.py b/pkg/a.py\n--- a/pkg/a.py\n+++ b/pkg/a.py\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/pkg/extra.py b/pkg/extra.py\n";

    #[test]
    fn files_come_out_of_a_diff() {
        let files: Vec<String> = patch_files(PATCH).into_iter().collect();
        assert_eq!(files, ["pkg/a.py", "pkg/extra.py"]);
        assert!(patch_files("").is_empty());
        assert!(patch_files("not a diff\n+diff --git a/x b/x").is_empty());
    }

    #[test]
    fn a_file_is_looked_at_when_read_named_or_changed() {
        let fix: Vec<String> = [
            "pkg/read.py",
            "pkg/named.py",
            "pkg/patched.py",
            "pkg/never.py",
        ]
        .map(String::from)
        .to_vec();
        let run = trace(&[
            r#"{"type":"assistant","message":{"id":"1","content":[{"type":"tool_use","name":"Read","input":{"file_path":"/work/pkg/read.py"}},{"type":"tool_use","name":"Bash","input":{"command":"grep -n foo pkg/named.py"}}],"usage":{}}}"#,
        ]);
        let patch = "diff --git a/pkg/patched.py b/pkg/patched.py\n";
        let found = measure(&fix, &run, Some(patch));
        assert_eq!(
            found.looked_at,
            ["pkg/read.py", "pkg/named.py", "pkg/patched.py"]
        );
        assert_eq!(found.missed, ["pkg/never.py"]);
        assert_eq!(found.edited, ["pkg/patched.py"]);
        assert_eq!(found.recall(), 0.75);
    }

    #[test]
    fn a_file_the_fix_did_not_change_is_another_edit() {
        let run = trace(&[r#"{"type":"result","subtype":"success"}"#]);
        let found = measure(&["pkg/a.py".to_string()], &run, Some(PATCH));
        assert_eq!(found.edited, ["pkg/a.py"]);
        assert_eq!(found.other_edits, ["pkg/extra.py"]);
        assert_eq!(found.recall(), 1.0);
    }

    #[test]
    fn a_search_result_alone_is_not_looking() {
        // The command names a folder, not the file, so the file stays missed.
        let run = trace(&[
            r#"{"type":"assistant","message":{"id":"1","content":[{"type":"tool_use","name":"Bash","input":{"command":"grep -rn foo pkg/"}}],"usage":{}}}"#,
        ]);
        let found = measure(&["pkg/a.py".to_string()], &run, Some(""));
        assert_eq!(found.missed, ["pkg/a.py"]);
        assert_eq!(found.recall(), 0.0);
    }

    #[test]
    fn without_a_saved_patch_the_edits_come_from_the_trace() {
        let run = trace(&[
            r#"{"type":"assistant","message":{"id":"1","content":[{"type":"tool_use","name":"Edit","input":{"file_path":"/T/bluff-X/pkg/a.py"}},{"type":"tool_use","name":"Edit","input":{"file_path":"/T/bluff-X/tests/test_a.py"}}],"usage":{}}}"#,
        ]);
        let fix = ["pkg/a.py".to_string()];
        let unknown = measure(&fix, &run, None);
        assert_eq!(unknown.edited, ["pkg/a.py"]);
        // The test edit was discarded by the grader; the trace cannot tell, so say nothing.
        assert!(unknown.other_edits.is_empty());
        assert!(!unknown.from_patch);
        // A saved patch that is empty says the agent kept no change at all.
        let none_kept = measure(&fix, &run, Some(""));
        assert!(none_kept.edited.is_empty() && none_kept.from_patch);
        assert_eq!(
            none_kept.looked_at,
            ["pkg/a.py"],
            "it still opened the file"
        );
    }
}
