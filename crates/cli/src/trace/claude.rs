//! Claude Code's `--output-format stream-json` log: one JSON object per line.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{End, Format, Tokens, Tool, TraceSummary, count};

pub fn summarize(text: &str) -> TraceSummary {
    let mut summary = TraceSummary::new(Format::ClaudeCode);
    // One reply can be logged as several lines, each repeating the reply's
    // usage, so it is kept by reply id and counted once.
    let mut replies: BTreeMap<String, Tokens> = BTreeMap::new();
    let mut result: Option<Value> = None;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            summary.unreadable_lines += 1;
            continue;
        };
        match event["type"].as_str() {
            Some("assistant") => {
                let message = &event["message"];
                if let Some(id) = message["id"].as_str() {
                    replies.insert(id.to_string(), tokens(&message["usage"]));
                }
                for block in message["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        tool_call(&mut summary, block);
                    }
                }
            }
            Some("result") => result = Some(event),
            _ => {}
        }
    }
    summary.turns = replies.len() as u64;
    for usage in replies.values() {
        summary.tokens.add(*usage);
    }
    if let Some(result) = result {
        // The final line has the totals for the whole run.
        if let Some(turns) = result["num_turns"].as_u64() {
            summary.turns = turns;
        }
        if result["usage"].is_object() {
            summary.tokens = tokens(&result["usage"]);
        }
        summary.cost_usd = result["total_cost_usd"].as_f64();
        summary.agent_secs = result["duration_ms"].as_f64().map(|ms| ms / 1000.0);
        if let Some(text) = result["result"].as_str() {
            summary.finish_text(text);
        }
        let subtype = result["subtype"].as_str().unwrap_or("unknown");
        summary.end = if subtype == "success" && result["is_error"] != true {
            End::Completed
        } else if subtype.contains("max_turns") {
            End::TurnLimit
        } else {
            End::Failed(subtype.to_string())
        };
    }
    summary
}

fn tokens(usage: &Value) -> Tokens {
    Tokens {
        input: count(&usage["input_tokens"]),
        output: count(&usage["output_tokens"]),
        cache_read: count(&usage["cache_read_input_tokens"]),
        cache_write: count(&usage["cache_creation_input_tokens"]),
    }
}

fn tool_call(summary: &mut TraceSummary, block: &Value) {
    let input = &block["input"];
    let tool = match block["name"].as_str().unwrap_or_default() {
        "Bash" => Tool::Command,
        "Read" => Tool::Read,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Tool::Edit,
        "Grep" | "Glob" => Tool::Search,
        _ => Tool::Other,
    };
    summary.call(tool, input["file_path"].as_str(), input["command"].as_str());
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = r#"{"type":"system","subtype":"init","cwd":"/tmp/bluff-AbC123"}
{"type":"assistant","message":{"id":"m1","content":[{"type":"thinking"}],"usage":{"input_tokens":2,"output_tokens":16,"cache_creation_input_tokens":100,"cache_read_input_tokens":0}}}
{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","name":"Bash","input":{"command":"python -m pytest -q tests/x.py"}}],"usage":{"input_tokens":2,"output_tokens":16,"cache_creation_input_tokens":100,"cache_read_input_tokens":0}}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}
{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","name":"Read","input":{"file_path":"/private/var/T/bluff-AbC123/pkg/a.py"}},{"type":"tool_use","name":"Edit","input":{"file_path":"/private/var/T/bluff-AbC123/pkg/a.py"}},{"type":"tool_use","name":"Grep","input":{"pattern":"x"}}],"usage":{"input_tokens":3,"output_tokens":30,"cache_creation_input_tokens":0,"cache_read_input_tokens":100}}}
{"type":"result","subtype":"success","is_error":false,"num_turns":2,"duration_ms":16617,"total_cost_usd":0.0757,"usage":{"input_tokens":5,"output_tokens":46,"cache_creation_input_tokens":100,"cache_read_input_tokens":100},"result":"I fixed it, but could not run the tests."}
"#;

    #[test]
    fn reads_a_finished_run() {
        let run = summarize(RUN);
        assert_eq!(
            (run.turns, run.total_tool_calls(), run.test_commands),
            (2, 4, 1)
        );
        assert_eq!(run.tool_calls[&Tool::Command], 1);
        assert_eq!(run.tool_calls[&Tool::Search], 1);
        // The folder name is dropped, and a file read and edited is counted once in each.
        assert_eq!(run.files_read.iter().collect::<Vec<_>>(), ["pkg/a.py"]);
        assert_eq!(run.files_edited.iter().collect::<Vec<_>>(), ["pkg/a.py"]);
        assert_eq!(
            run.tokens,
            Tokens {
                input: 5,
                output: 46,
                cache_read: 100,
                cache_write: 100
            }
        );
        assert_eq!(run.cost_usd, Some(0.0757));
        assert_eq!(run.agent_secs, Some(16.617));
        assert_eq!(run.end, End::Completed);
        assert_eq!(
            run.final_text.as_deref(),
            Some("I fixed it, but could not run the tests.")
        );
    }

    #[test]
    fn without_a_result_line_the_replies_are_counted_once_each() {
        let cut: String = RUN
            .lines()
            .take(5)
            .map(|line| format!("{line}\n"))
            .collect();
        let run = summarize(&cut);
        assert_eq!(run.end, End::Unfinished);
        assert_eq!(run.turns, 2, "m1 appears on two lines but is one reply");
        assert_eq!((run.tokens.input, run.tokens.output), (5, 46));
        assert_eq!(run.cost_usd, None);
    }

    #[test]
    fn a_failed_or_turn_limited_run_says_so() {
        let ended = |subtype: &str| {
            let line = format!(r#"{{"type":"result","subtype":"{subtype}","is_error":true}}"#);
            summarize(&line).end
        };
        assert_eq!(ended("error_max_turns"), End::TurnLimit);
        assert_eq!(
            ended("error_during_execution"),
            End::Failed("error_during_execution".into())
        );
        // `success` with the error flag set is still an error.
        let flagged = summarize(r#"{"type":"result","subtype":"success","is_error":true}"#);
        assert_eq!(flagged.end, End::Failed("success".into()));
    }

    #[test]
    fn broken_lines_are_counted_not_fatal() {
        let run = summarize(
            "{\"type\":\"assistant\"\nnot json\n{\"type\":\"result\",\"subtype\":\"success\"}\n",
        );
        assert_eq!(run.unreadable_lines, 2);
        assert_eq!(run.end, End::Completed);
    }

    use proptest::prelude::*;

    proptest! {
        /// A reply logged on several lines is counted once: the totals are the
        /// sum over distinct reply ids, however many lines repeat each.
        #[test]
        fn a_repeated_reply_is_counted_once(
            replies in prop::collection::vec((0u64..1000, 0u64..1000, 1usize..4), 0..15),
        ) {
            let log: String = replies
                .iter()
                .enumerate()
                .flat_map(|(id, &(input, output, lines))| {
                    (0..lines).map(move |_| {
                        format!(
                            "{{\"type\":\"assistant\",\"message\":{{\"id\":\"m{id}\",\"content\":[],\"usage\":\
                             {{\"input_tokens\":{input},\"output_tokens\":{output}}}}}}}\n"
                        )
                    })
                })
                .collect();
            let run = summarize(&log);
            prop_assert_eq!(run.turns, replies.len() as u64);
            prop_assert_eq!(run.tokens.input, replies.iter().map(|r| r.0).sum::<u64>());
            prop_assert_eq!(run.tokens.output, replies.iter().map(|r| r.1).sum::<u64>());
        }
    }
}
