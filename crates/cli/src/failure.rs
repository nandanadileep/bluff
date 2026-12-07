//! Why a run failed: one reason for each run, from how it was graded, how the
//! agent's own log says it ended, and whether it found the files the fix changed.
//!
//! The reasons are checked in a fixed order, so a run gets the first one that
//! fits. Nothing here reads a file; `command` does that, and this part may use
//! only the trace summary and the retrieval measure
//! (`crates/cli/tests/architecture.rs` checks it).

mod command;

pub use command::show;

use std::collections::BTreeMap;

use bluff_core::{Outcome, TestGroup};

use crate::retrieval::Retrieval;
use crate::trace::{End, TraceSummary};

/// What happened to one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    Passed,
    /// An infra error, or no verdict was saved. It says nothing about the agent.
    NotGraded,
    /// The agent, or the tests after it, ran past the time limit.
    TimedOut,
    /// The agent crashed before it finished.
    Crashed,
    /// It fixed the bug but broke a test that passed before.
    BrokeOtherTests,
    /// The agent used up its turns before it stopped by itself.
    RanOutOfTurns,
    /// It kept no change at all.
    ChangedNothing,
    /// It changed files, none of them the ones the fix changed, and never looked at those.
    NeverFoundTheFile,
    /// It changed only other files, and its log does not show what it looked at.
    ChangedOtherFiles,
    /// It looked at the fix's files but changed only other files.
    LookedButChangedOtherFiles,
    /// It changed the same files the fix did, and the bug is still there.
    ChangedTheRightFileStillFails,
    /// A failed run whose changes cannot be told apart: it was saved without a
    /// patch, and the trace shows no edit made through a file tool.
    CannotTell,
}

impl Why {
    /// The words `bluff why` prints.
    pub fn label(self) -> &'static str {
        match self {
            Why::Passed => "passed",
            Why::NotGraded => "not graded",
            Why::TimedOut => "ran past the time limit",
            Why::Crashed => "the agent crashed",
            Why::BrokeOtherTests => "fixed the bug but broke other tests",
            Why::RanOutOfTurns => "ran out of turns",
            Why::ChangedNothing => "kept no change",
            Why::NeverFoundTheFile => "never found the right file",
            Why::ChangedOtherFiles => {
                "changed other files, its log does not show what it looked at"
            }
            Why::LookedButChangedOtherFiles => "looked at the right file but changed others",
            Why::ChangedTheRightFileStillFails => "changed the right file, the bug is still there",
            Why::CannotTell => "failed, but its changes were not saved",
        }
    }
}

/// The first reason that fits. `outcome` is how the run was graded, or `None`
/// when no verdict was saved.
pub fn classify(outcome: Option<&Outcome>, trace: &TraceSummary, found: &Retrieval) -> Why {
    let failed_group = match outcome {
        None | Some(Outcome::InfraError { .. }) => return Why::NotGraded,
        Some(Outcome::Pass) => return Why::Passed,
        Some(Outcome::Timeout) => return Why::TimedOut,
        Some(Outcome::AgentCrash { .. }) => return Why::Crashed,
        Some(Outcome::Fail { group }) => group,
    };
    if *failed_group == TestGroup::PassToPass {
        return Why::BrokeOtherTests;
    }
    if trace.end == End::TurnLimit {
        return Why::RanOutOfTurns;
    }
    if !found.edited.is_empty() {
        return Why::ChangedTheRightFileStillFails;
    }
    if found.other_edits.is_empty() {
        // With a saved patch, no edit means nothing was kept. Without one the
        // trace shows only what file tools touched, so it cannot say.
        return if found.from_patch {
            Why::ChangedNothing
        } else {
            Why::CannotTell
        };
    }
    if !found.looked_at.is_empty() {
        Why::LookedButChangedOtherFiles
    } else if found.looks_known {
        Why::NeverFoundTheFile
    } else {
        Why::ChangedOtherFiles
    }
}

/// How many runs got each reason, most common first.
pub fn totals(reasons: &[Why]) -> String {
    let mut counts: BTreeMap<Why, usize> = BTreeMap::new();
    for why in reasons {
        *counts.entry(*why).or_default() += 1;
    }
    let mut counts: Vec<(Why, usize)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut text = format!("{} runs:\n", reasons.len());
    for (why, count) in counts {
        text += &format!("  {count} {}\n", why.label());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::summarize;

    fn trace(end_line: &str) -> TraceSummary {
        summarize(end_line).unwrap()
    }

    fn done() -> TraceSummary {
        trace(r#"{"type":"result","subtype":"success"}"#)
    }

    fn found(looked: usize, edited: usize, other: usize, from_patch: bool) -> Retrieval {
        let names =
            |count: usize, prefix: &str| (0..count).map(|i| format!("{prefix}{i}")).collect();
        Retrieval {
            looked_at: names(looked, "l"),
            missed: Vec::new(),
            edited: names(edited, "e"),
            other_edits: names(other, "o"),
            from_patch,
            looks_known: true,
        }
    }

    fn fail(group: TestGroup) -> Outcome {
        Outcome::Fail { group }
    }

    #[test]
    fn the_verdict_decides_before_anything_else() {
        let nothing = found(0, 0, 0, true);
        let why = |outcome| classify(Some(&outcome), &done(), &nothing);
        assert_eq!(why(Outcome::Pass), Why::Passed);
        assert_eq!(why(Outcome::Timeout), Why::TimedOut);
        assert_eq!(
            why(Outcome::AgentCrash {
                stderr: String::new()
            }),
            Why::Crashed
        );
        assert_eq!(
            why(Outcome::InfraError {
                reason: "git".into()
            }),
            Why::NotGraded
        );
        assert_eq!(classify(None, &done(), &nothing), Why::NotGraded);
        // The tests that failed second means the target tests passed.
        assert_eq!(why(fail(TestGroup::PassToPass)), Why::BrokeOtherTests);
    }

    #[test]
    fn a_failed_run_gets_the_first_reason_that_fits() {
        let target = fail(TestGroup::FailToPass);
        let why = |trace: &TraceSummary, found: &Retrieval| classify(Some(&target), trace, found);
        let out_of_turns = trace("\nWarning: Reached maximum conversation turns (50).\n");
        // Running out of turns comes before whatever it had changed by then.
        assert_eq!(
            why(&out_of_turns, &found(1, 1, 0, true)),
            Why::RanOutOfTurns
        );
        assert_eq!(
            why(&done(), &found(1, 1, 0, true)),
            Why::ChangedTheRightFileStillFails
        );
        assert_eq!(why(&done(), &found(1, 0, 0, true)), Why::ChangedNothing);
        assert_eq!(why(&done(), &found(0, 0, 2, true)), Why::NeverFoundTheFile);
        let mut unknown = found(0, 0, 2, true);
        unknown.looks_known = false;
        assert_eq!(why(&done(), &unknown), Why::ChangedOtherFiles);
        assert_eq!(
            why(&done(), &found(1, 0, 2, true)),
            Why::LookedButChangedOtherFiles
        );
    }

    #[test]
    fn without_a_saved_patch_a_run_with_no_visible_edit_cannot_be_told() {
        let target = fail(TestGroup::FailToPass);
        // The shell may have edited files the trace never named.
        assert_eq!(
            classify(Some(&target), &done(), &found(1, 0, 0, false)),
            Why::CannotTell
        );
        // An edit the trace did see in a fix file still counts.
        assert_eq!(
            classify(Some(&target), &done(), &found(1, 1, 0, false)),
            Why::ChangedTheRightFileStillFails
        );
    }

    #[test]
    fn the_totals_list_the_commonest_reason_first() {
        let reasons = [
            Why::Passed,
            Why::NeverFoundTheFile,
            Why::Passed,
            Why::RanOutOfTurns,
            Why::Passed,
            Why::NeverFoundTheFile,
        ];
        assert_eq!(
            totals(&reasons),
            "6 runs:\n  3 passed\n  2 never found the right file\n  1 ran out of turns\n"
        );
    }
}
