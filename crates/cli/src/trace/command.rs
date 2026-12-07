//! `bluff trace <path>`: prints what the agent did in one run, or in each run
//! of a batch folder.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use super::{End, TraceSummary, render, summarize};

pub fn show(path: &Path) -> Result<ExitCode> {
    let traces = find(path)?;
    if let [(_, only)] = traces.as_slice() {
        print!("{}", render(&read(only)?));
        return Ok(ExitCode::SUCCESS);
    }
    let mut summaries = Vec::new();
    for (name, trace) in &traces {
        let summary = read(trace)?;
        println!("{}", one_line(name, &summary));
        summaries.push(summary);
    }
    println!("{}", totals(&summaries));
    Ok(ExitCode::SUCCESS)
}

/// The traces at `path`: the file itself, a run folder's `trace.jsonl`, or the
/// `trace.jsonl` of each `run-NN` folder in a batch folder.
pub fn find(path: &Path) -> Result<Vec<(String, PathBuf)>> {
    if path.is_file() {
        return Ok(vec![(path.display().to_string(), path.to_path_buf())]);
    }
    let own = path.join("trace.jsonl");
    if own.is_file() {
        return Ok(vec![(path.display().to_string(), own)]);
    }
    let mut runs: Vec<(String, PathBuf)> = std::fs::read_dir(path)
        .with_context(|| format!("could not read {}", path.display()))?
        .filter_map(|entry| {
            let run = entry.ok()?.path();
            let trace = run.join("trace.jsonl");
            let name = run.file_name()?.to_string_lossy().into_owned();
            trace.is_file().then_some((name, trace))
        })
        .collect();
    runs.sort();
    if runs.is_empty() {
        bail!("no trace.jsonl in {} or in its run folders", path.display());
    }
    Ok(runs)
}

/// The trace's text. An agent that was killed can leave half a character.
pub fn text_of(trace: &Path) -> Result<String> {
    let bytes =
        std::fs::read(trace).with_context(|| format!("could not read {}", trace.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read(trace: &Path) -> Result<TraceSummary> {
    summarize(&text_of(trace)?).with_context(|| {
        format!(
            "{} is not a trace in a format bluff knows (Claude Code or Command Code)",
            trace.display()
        )
    })
}

fn one_line(name: &str, summary: &TraceSummary) -> String {
    let cost = summary
        .cost_usd
        .map_or("no cost".to_string(), |cost| format!("${cost:.4}"));
    format!(
        "{name}: {}, {} turns, {} tool calls, {} test commands, {cost}",
        ended(&summary.end),
        summary.turns,
        summary.total_tool_calls(),
        summary.test_commands
    )
}

fn ended(end: &End) -> &'static str {
    match end {
        End::Completed => "completed",
        End::TurnLimit => "ran out of turns",
        End::Failed(_) => "failed",
        End::Unfinished => "unfinished",
    }
}

fn totals(summaries: &[TraceSummary]) -> String {
    let runs = summaries.len();
    let completed = summaries
        .iter()
        .filter(|summary| summary.end == End::Completed)
        .count();
    let ran_tests = summaries
        .iter()
        .filter(|summary| summary.test_commands > 0)
        .count();
    let costs: Vec<f64> = summaries
        .iter()
        .filter_map(|summary| summary.cost_usd)
        .collect();
    let cost = if costs.is_empty() {
        "no cost reported".to_string()
    } else {
        format!(
            "${:.4} from the {} runs that report one",
            costs.iter().sum::<f64>(),
            costs.len()
        )
    };
    format!("{runs} runs: {completed} completed, {ran_tests} ran a test command, {cost}")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    const CLAUDE: &str = r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","name":"Bash","input":{"command":"pytest"}}],"usage":{}}}
{"type":"result","subtype":"success","num_turns":1,"total_cost_usd":0.5}
"#;

    fn run(batch: &Path, name: &str, trace: &str) {
        let folder = batch.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("trace.jsonl"), trace).unwrap();
    }

    #[test]
    fn finds_a_file_a_run_folder_or_every_run_of_a_batch() {
        let batch = TempDir::new().unwrap();
        run(batch.path(), "run-02", CLAUDE);
        run(batch.path(), "run-01", CLAUDE);
        std::fs::create_dir(batch.path().join("notes")).unwrap();
        let names: Vec<String> = find(batch.path())
            .unwrap()
            .into_iter()
            .map(|t| t.0)
            .collect();
        assert_eq!(names, ["run-01", "run-02"]);
        assert_eq!(find(&batch.path().join("run-01")).unwrap().len(), 1);
        assert_eq!(
            find(&batch.path().join("run-01/trace.jsonl"))
                .unwrap()
                .len(),
            1
        );
        assert!(find(&batch.path().join("notes")).is_err());
    }

    #[test]
    fn a_batch_gets_a_line_per_run_and_totals() {
        let summary = summarize(CLAUDE).unwrap();
        assert_eq!(
            one_line("run-01", &summary),
            "run-01: completed, 1 turns, 1 tool calls, 1 test commands, $0.5000"
        );
        let both = [summary.clone(), summary];
        assert_eq!(
            totals(&both),
            "2 runs: 2 completed, 2 ran a test command, $1.0000 from the 2 runs that report one"
        );
    }

    #[test]
    fn a_file_in_an_unknown_format_is_named_in_the_error() {
        let batch = TempDir::new().unwrap();
        run(batch.path(), "run-01", "hello\n");
        let error = read(&batch.path().join("run-01/trace.jsonl")).unwrap_err();
        assert!(format!("{error:#}").contains("not a trace in a format bluff knows"));
    }
}
