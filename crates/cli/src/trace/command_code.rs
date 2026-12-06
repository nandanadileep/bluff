//! Command Code's `--output-format json` log: a `session:` line, then one
//! `{"type":"event","event":{..}}` object per line, then a `result` line.

use serde_json::Value;

use super::{End, Format, Tokens, Tool, TraceSummary, count};

/// What Command Code prints when it stops at its turn limit. The log has no
/// result line then, only this text.
const TURN_LIMIT_TEXT: &str = "maximum conversation turns";

pub fn summarize(text: &str) -> TraceSummary {
    let mut summary = TraceSummary::new(Format::CommandCode);
    let mut requests = Tokens::default();
    let mut result: Option<Value> = None;
    let mut turn_limit = false;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            if line.contains(TURN_LIMIT_TEXT) {
                turn_limit = true;
            } else if !line.starts_with("session:") {
                summary.unreadable_lines += 1;
            }
            continue;
        };
        if event["type"] == "result" {
            result = Some(event);
            continue;
        }
        let event = &event["event"];
        match event["type"].as_str() {
            Some("turn_start") => summary.turns += 1,
            Some("model_request_end") => requests.add(tokens(&event["usage"])),
            Some("tool_queued") => tool_call(&mut summary, event),
            _ => {}
        }
    }
    summary.tokens = requests;
    if let Some(result) = result {
        // The final line has the totals, which equal the sum of the requests.
        if result["usage"].is_object() {
            summary.tokens = tokens(&result["usage"]);
        }
        summary.agent_secs = result["durationMs"].as_f64().map(|ms| ms / 1000.0);
        if let Some(text) = result["finalText"].as_str() {
            summary.finish_text(text);
        }
        let subtype = result["subtype"].as_str().unwrap_or("unknown");
        summary.end = if subtype == "success" {
            End::Completed
        } else {
            End::Failed(subtype.to_string())
        };
    } else if turn_limit {
        summary.end = End::TurnLimit;
    }
    summary
}

fn tokens(usage: &Value) -> Tokens {
    Tokens {
        input: count(&usage["inputTokens"]),
        output: count(&usage["outputTokens"]),
        cache_read: count(&usage["cacheReadTokens"]),
        cache_write: count(&usage["cacheWriteTokens"]),
    }
}

fn tool_call(summary: &mut TraceSummary, event: &Value) {
    let input = &event["input"];
    let tool = match event["toolName"].as_str().unwrap_or_default() {
        "shell_command" => Tool::Command,
        "read_file" => Tool::Read,
        "edit_file" | "write_file" | "multi_edit" => Tool::Edit,
        "grep" | "glob" => Tool::Search,
        _ => Tool::Other,
    };
    summary.call(tool, input["file_path"].as_str(), input["command"].as_str());
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = r#"session: abc
{"type":"event","event":{"type":"run_start"}}
{"type":"event","event":{"type":"turn_start","turnNumber":1}}
{"type":"event","event":{"type":"tool_queued","toolName":"shell_command","input":{"command":"pytest -q"}}}
{"type":"event","event":{"type":"tool_queued","toolName":"read_file","input":{"file_path":"/T/bluff-Zz9/pkg/a.py"}}}
{"type":"event","event":{"type":"tool_queued","toolName":"edit_file","input":{"file_path":"/T/bluff-Zz9/pkg/a.py"}}}
{"type":"event","event":{"type":"tool_queued","toolName":"agent","input":{"prompt":"look"}}}
{"type":"event","event":{"type":"model_request_end","usage":{"inputTokens":100,"outputTokens":5,"cacheReadTokens":40,"cacheWriteTokens":0}}}
{"type":"event","event":{"type":"turn_start","turnNumber":2}}
{"type":"event","event":{"type":"model_request_end","usage":{"inputTokens":120,"outputTokens":7,"cacheReadTokens":60,"cacheWriteTokens":0}}}
{"type":"result","subtype":"success","durationMs":2500,"usage":{"inputTokens":220,"outputTokens":12,"cacheReadTokens":100,"cacheWriteTokens":0},"finalText":"All 1788 tests passed."}
"#;

    #[test]
    fn reads_a_finished_run() {
        let run = summarize(RUN);
        assert_eq!(
            (run.turns, run.total_tool_calls(), run.test_commands),
            (2, 4, 1)
        );
        assert_eq!(run.tool_calls[&Tool::Other], 1);
        assert_eq!(run.files_edited.iter().collect::<Vec<_>>(), ["pkg/a.py"]);
        assert_eq!(run.tokens.input, 220);
        assert_eq!(run.cost_usd, None, "Command Code reports no cost");
        assert_eq!(run.agent_secs, Some(2.5));
        assert_eq!(run.end, End::Completed);
        assert_eq!(
            run.unreadable_lines, 0,
            "the session header is not an error"
        );
    }

    #[test]
    fn without_a_result_line_the_requests_are_summed() {
        let cut: String = RUN
            .lines()
            .take(10)
            .map(|line| format!("{line}\n"))
            .collect();
        let run = summarize(&cut);
        assert_eq!(run.end, End::Unfinished);
        assert_eq!((run.tokens.input, run.tokens.output), (220, 12));
    }

    #[test]
    fn the_turn_limit_message_is_the_whole_log() {
        let run =
            summarize("session: abc\n\nWarning: Reached maximum conversation turns (50). Retry.\n");
        assert_eq!(run.end, End::TurnLimit);
        assert_eq!(run.unreadable_lines, 0);
    }

    use proptest::prelude::*;

    proptest! {
        /// Without a result line, the totals are the sum over the requests, and
        /// each `turn_start` is a turn.
        #[test]
        fn the_totals_are_the_sum_of_the_requests(
            requests in prop::collection::vec((0u64..10_000, 0u64..10_000, 0u64..10_000, 0u64..10_000), 0..20),
        ) {
            let log: String = requests
                .iter()
                .map(|(i, o, r, w)| {
                    format!(
                        "{{\"type\":\"event\",\"event\":{{\"type\":\"turn_start\"}}}}\n\
                         {{\"type\":\"event\",\"event\":{{\"type\":\"model_request_end\",\"usage\":\
                         {{\"inputTokens\":{i},\"outputTokens\":{o},\"cacheReadTokens\":{r},\"cacheWriteTokens\":{w}}}}}}}\n"
                    )
                })
                .collect();
            let run = summarize(&log);
            prop_assert_eq!(run.turns, requests.len() as u64);
            prop_assert_eq!(run.tokens.input, requests.iter().map(|r| r.0).sum::<u64>());
            prop_assert_eq!(run.tokens.output, requests.iter().map(|r| r.1).sum::<u64>());
            prop_assert_eq!(run.tokens.cache_read, requests.iter().map(|r| r.2).sum::<u64>());
            prop_assert_eq!(run.tokens.cache_write, requests.iter().map(|r| r.3).sum::<u64>());
            prop_assert_eq!(run.unreadable_lines, 0);
        }
    }
}
