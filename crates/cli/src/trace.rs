//! What an agent did, read from the trace a run saved: how many turns, which
//! tools, whether it ran the tests, what it cost and how it ended.
//!
//! Each agent writes its own log format, so each has one file here that turns it
//! into the same `TraceSummary`. Adding an agent means adding a file and one
//! line in `summarize`. Nothing here runs an agent or reads a results folder;
//! `command` does that, and these files may use nothing else from the crate
//! (`crates/cli/tests/architecture.rs` checks it).

mod claude;
mod command;
mod command_code;

use std::collections::{BTreeMap, BTreeSet};

pub use command::{find, show, text_of};
use serde_json::Value;

/// Longest final message kept, in characters.
const FINAL_TEXT_CHARS: usize = 500;

/// Longest shell command kept, in characters. A script written into a heredoc
/// can be far longer than the part that says which files it touches.
const COMMAND_CHARS: usize = 2000;

/// Which agent wrote the trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    ClaudeCode,
    CommandCode,
    /// Another agent's, or cut off before anything could be read.
    Unknown,
}

/// What a tool call did, whatever the agent calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tool {
    /// Ran a shell command.
    Command,
    Read,
    Edit,
    /// Looked for files or text.
    Search,
    /// Anything else, such as starting a sub-agent.
    Other,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Command => "command",
            Tool::Read => "read",
            Tool::Edit => "edit",
            Tool::Search => "search",
            Tool::Other => "other",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    fn add(&mut self, other: Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }
}

/// How the agent's run ended, as its own log says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Completed,
    /// It stopped because it used up its turns, with work possibly unfinished.
    TurnLimit,
    Failed(String),
    /// The log has no ending: the agent was stopped, or crashed.
    Unfinished,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceSummary {
    pub format: Format,
    pub turns: u64,
    pub tool_calls: BTreeMap<Tool, u64>,
    /// Shell commands that start a test runner, judged from the command's text.
    pub test_commands: u64,
    pub files_read: BTreeSet<String>,
    pub files_edited: BTreeSet<String>,
    /// Every shell command, cut to a fixed length. Agents that work only through
    /// the shell name the files they look at here, not in a read tool.
    pub commands: Vec<String>,
    pub tokens: Tokens,
    /// The agent's own estimate. Not every agent reports one.
    pub cost_usd: Option<f64>,
    pub agent_secs: Option<f64>,
    pub end: End,
    /// What the agent said last. It can claim things the grading did not find.
    pub final_text: Option<String>,
    /// Lines that were neither JSON nor a known header or footer.
    pub unreadable_lines: u64,
}

impl TraceSummary {
    /// For a trace in an unknown format: nothing is known about the run.
    pub fn unknown() -> Self {
        TraceSummary::new(Format::Unknown)
    }

    fn new(format: Format) -> Self {
        TraceSummary {
            format,
            turns: 0,
            tool_calls: BTreeMap::new(),
            test_commands: 0,
            files_read: BTreeSet::new(),
            files_edited: BTreeSet::new(),
            commands: Vec::new(),
            tokens: Tokens::default(),
            cost_usd: None,
            agent_secs: None,
            end: End::Unfinished,
            final_text: None,
            unreadable_lines: 0,
        }
    }

    pub fn total_tool_calls(&self) -> u64 {
        self.tool_calls.values().sum()
    }

    /// Records one tool call. `command` is the shell command, for a command tool.
    fn call(&mut self, tool: Tool, path: Option<&str>, command: Option<&str>) {
        *self.tool_calls.entry(tool).or_default() += 1;
        if let (Tool::Command, Some(command)) = (tool, command) {
            if starts_a_test_runner(command) {
                self.test_commands += 1;
            }
            self.commands
                .push(command.chars().take(COMMAND_CHARS).collect());
        }
        if let Some(path) = path.map(in_checkout) {
            match tool {
                Tool::Read => self.files_read.insert(path),
                Tool::Edit => self.files_edited.insert(path),
                _ => false,
            };
        }
    }

    fn finish_text(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.final_text = Some(text.chars().take(FINAL_TEXT_CHARS).collect());
        }
    }
}

/// Reads a saved trace. `None` if it is not in a format known here.
pub fn summarize(text: &str) -> Option<TraceSummary> {
    match sniff(text)? {
        Format::ClaudeCode => Some(claude::summarize(text)),
        Format::CommandCode => Some(command_code::summarize(text)),
        Format::Unknown => None,
    }
}

/// Which agent wrote the trace, from the first line that is a JSON object.
fn sniff(text: &str) -> Option<Format> {
    let Some(first) = text.lines().find_map(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .filter(Value::is_object)
    }) else {
        // Command Code at its turn limit writes a header and a warning, no JSON.
        return (text.starts_with("session:") || text.contains("maximum conversation turns"))
            .then_some(Format::CommandCode);
    };
    match first["type"].as_str()? {
        "event" => Some(Format::CommandCode),
        "system" | "assistant" | "user" | "result" | "rate_limit_event" => Some(Format::ClaudeCode),
        _ => None,
    }
}

/// A path as the agent saw it is inside a folder named `bluff-XXXX`, which
/// differs every run, or inside `/work` in a container. This is the path inside
/// it, so runs can be compared.
fn in_checkout(path: &str) -> String {
    if let Some(inside) = path.strip_prefix("/work/") {
        return inside.to_string();
    }
    if let Some(start) = path.find("/bluff-") {
        let rest = &path[start + 1..];
        if let Some(slash) = rest.find('/') {
            return rest[slash + 1..].to_string();
        }
    }
    path.to_string()
}

/// Whether a shell command starts a test runner, from its text alone. It looks
/// at where each command in the line starts, so `grep pytest .` and a script
/// that merely contains the word do not count. It cannot tell a run that
/// worked from one that failed to start.
fn starts_a_test_runner(command: &str) -> bool {
    // Past a heredoc marker is a script, not commands.
    let command = command.split("<<").next().unwrap_or_default();
    command.split(['\n', ';', '&', '|']).any(|segment| {
        let mut words: Vec<&str> = segment
            .split_whitespace()
            .skip_while(|word| word.contains('='))
            .collect();
        // `uv run pytest`, `poetry run pytest`, `time pytest`.
        while matches!(words.first(), Some(&("uv" | "poetry" | "time" | "env")))
            || words.first() == Some(&"run")
        {
            words.remove(0);
        }
        let name = |word: &str| word.rsplit('/').next().unwrap_or_default().to_string();
        match words.as_slice() {
            [first, ..] if matches!(name(first).as_str(), "pytest" | "py.test") => true,
            [first, rest @ ..] if name(first).starts_with("python") => rest
                .windows(2)
                .any(|pair| pair[0] == "-m" && matches!(pair[1], "pytest" | "unittest")),
            [first, "test", ..] => matches!(
                name(first).as_str(),
                "cargo" | "npm" | "yarn" | "pnpm" | "go"
            ),
            _ => false,
        }
    })
}

/// A number from a JSON field that may be missing.
fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// The text `bluff trace` prints for one run.
pub fn render(summary: &TraceSummary) -> String {
    let mut lines = vec![format!(
        "agent: {}, ended: {}",
        match summary.format {
            Format::ClaudeCode => "Claude Code",
            Format::CommandCode => "Command Code",
            Format::Unknown => "unknown",
        },
        match &summary.end {
            End::Completed => "completed".to_string(),
            End::TurnLimit => "ran out of turns".to_string(),
            End::Failed(reason) => format!("failed ({reason})"),
            End::Unfinished => "unfinished, the log has no ending".to_string(),
        }
    )];
    let by_tool: Vec<String> = summary
        .tool_calls
        .iter()
        .map(|(tool, calls)| format!("{} {calls}", tool.name()))
        .collect();
    lines.push(format!("turns: {}", summary.turns));
    lines.push(format!(
        "tool calls: {} ({})",
        summary.total_tool_calls(),
        by_tool.join(", ")
    ));
    lines.push(format!(
        "test commands: {} (shell commands that start a test runner; they may have failed)",
        summary.test_commands
    ));
    lines.push(format!(
        "files read: {}, files edited: {} (through the agent's file tools; a shell command \
         that writes a file shows only in patch.diff)",
        summary.files_read.len(),
        summary.files_edited.len()
    ));
    for file in &summary.files_edited {
        lines.push(format!("  edited {file}"));
    }
    let tokens = summary.tokens;
    lines.push(format!(
        "tokens: input {}, output {}, cache read {}, cache write {}",
        tokens.input, tokens.output, tokens.cache_read, tokens.cache_write
    ));
    lines.push(match summary.cost_usd {
        Some(cost) => format!("cost: ${cost:.4} (the agent's own estimate)"),
        None => "cost: not reported by this agent".into(),
    });
    if let Some(secs) = summary.agent_secs {
        lines.push(format!("agent time: {secs:.1}s"));
    }
    if summary.unreadable_lines > 0 {
        lines.push(format!("unreadable lines: {}", summary.unreadable_lines));
    }
    if let Some(text) = &summary.final_text {
        lines.push(format!("final message: {}", text.replace('\n', " ")));
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_command_that_starts_a_test_runner_counts() {
        for yes in [
            "pytest -q tests/x.py",
            ".venv/bin/pytest tests",
            "python -m pytest -q",
            ".venv/bin/python3 -m pytest -p no:cacheprovider",
            "cd pkg && python -m unittest discover",
            "FOO=1 pytest",
            "uv run pytest -x",
            "cargo test --workspace",
            "npm test",
            "go test ./...",
            "make build; pytest",
            "pytest | tail -5",
        ] {
            assert!(starts_a_test_runner(yes), "{yes}");
        }
        for no in [
            "grep -rn pytest .",
            "echo pytest",
            "cat tests/test_x.py",
            "python - <<'E'\nimport pytest\npytest.main()\nE",
            "python script.py --pytest",
            "pip install pytest",
            "cargo build",
            "",
        ] {
            assert!(!starts_a_test_runner(no), "{no}");
        }
    }

    #[test]
    fn a_log_with_only_the_turn_limit_warning_is_command_code() {
        let warning = "\nWarning: Reached maximum conversation turns (50).\n";
        assert_eq!(sniff(warning), Some(Format::CommandCode));
        assert_eq!(sniff("session: abc\n"), Some(Format::CommandCode));
        assert_eq!(sniff("hello\n"), None);
        assert_eq!(sniff(r#"{"type":"mystery"}"#), None);
    }

    use proptest::prelude::*;

    proptest! {
        #[test]
        fn no_text_crashes_the_reader(text in "(?s).{0,400}") {
            let _ = summarize(&text);
        }

        #[test]
        fn broken_json_lines_never_crash_either_parser(
            lines in prop::collection::vec(
                prop::sample::select(vec![
                    "{", "}", "[]", "null", "{\"type\":\"assistant\"}", "{\"type\":\"result\"}",
                    "{\"type\":\"event\"}", "{\"type\":\"event\",\"event\":{\"type\":\"tool_queued\"}}",
                    "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\"}]}}",
                    "session: x", "",
                ]),
                0..12,
            ),
        ) {
            let text = lines.join("\n");
            let _ = claude::summarize(&text);
            let _ = command_code::summarize(&text);
        }
    }
}
