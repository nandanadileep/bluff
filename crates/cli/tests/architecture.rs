//! The dependency rules that keep the crates separable. They read the real
//! manifests through `cargo metadata`, so breaking one fails `cargo test`.
//!
//! Adding a dependency to `core` or `evalstats` is an architecture change:
//! edit the allowed list below in the same commit, so a reviewer sees it.

// This file is all test code; a panic here is the failure message.
#![allow(clippy::expect_used)]

use std::process::Command;

use serde_json::Value;

/// The normal (non-dev) dependencies a crate may have.
const ALLOWED: &[(&str, &[&str])] = &[
    // The data types and hashing every other crate shares.
    ("bluff-core", &["anyhow", "serde", "serde_json", "sha2"]),
    // Pure statistics: numbers in, numbers out. Nothing from the workspace,
    // nothing that reads files, runs commands or reads the clock.
    ("evalstats", &["rand", "rand_chacha", "statrs"]),
];

fn packages() -> Vec<Value> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .expect("cargo runs");
    assert!(output.status.success(), "cargo metadata failed");
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("metadata is json");
    metadata["packages"].as_array().expect("packages").clone()
}

fn normal_dependencies(package: &Value) -> Vec<String> {
    let mut names: Vec<String> = package["dependencies"]
        .as_array()
        .expect("dependencies")
        .iter()
        .filter(|dependency| dependency["kind"].is_null())
        .map(|dependency| dependency["name"].as_str().expect("name").to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn library_crates_depend_only_on_what_is_allowed() {
    let packages = packages();
    for (crate_name, allowed) in ALLOWED {
        let package = packages
            .iter()
            .find(|package| package["name"] == *crate_name)
            .unwrap_or_else(|| panic!("no crate named {crate_name}"));
        let mut allowed: Vec<String> = allowed.iter().map(|name| name.to_string()).collect();
        allowed.sort();
        assert_eq!(
            normal_dependencies(package),
            allowed,
            "{crate_name} dependencies changed; if that is intended, update ALLOWED in crates/cli/tests/architecture.rs"
        );
    }
}

#[test]
fn every_crate_uses_the_workspace_lints() {
    for package in packages() {
        let manifest = std::fs::read_to_string(package["manifest_path"].as_str().expect("path"))
            .expect("manifest is readable");
        let table: toml::Table = manifest.parse().expect("manifest is toml");
        assert_eq!(
            table["lints"]["workspace"].as_bool(),
            Some(true),
            "{} must set `[lints] workspace = true`",
            package["name"]
        );
    }
}

#[test]
fn evalstats_cannot_draw_unseeded_random_numbers() {
    let packages = packages();
    let evalstats = packages
        .iter()
        .find(|package| package["name"] == "evalstats")
        .expect("evalstats is in the workspace");
    for dependency in evalstats["dependencies"].as_array().expect("dependencies") {
        if dependency["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("rand"))
        {
            assert_eq!(
                dependency["uses_default_features"], false,
                "{} must keep default-features = false: its defaults add OS and thread generators",
                dependency["name"]
            );
        }
    }
}

/// The source files of one feature module (`<name>.rs` and `<name>/*.rs`),
/// each with the part before its unit tests.
fn module_code(name: &str) -> Vec<(String, String)> {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![src.join(format!("{name}.rs"))];
    for entry in std::fs::read_dir(src.join(name)).expect("the module folder exists") {
        files.push(entry.expect("entry").path());
    }
    files
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(&file).expect("readable");
            // Unit tests may build temporary folders and use anything.
            let code = text
                .split("#[cfg(test)]")
                .next()
                .expect("a part")
                .to_string();
            let name = file
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned();
            (name, code)
        })
        .collect()
}

/// The modules of this crate that `code` names, as in `crate::trace::Format`
/// or `crate::{load, trace}`.
fn crate_modules(code: &str) -> Vec<String> {
    let first_word = |text: &str| -> String {
        text.trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    };
    let mut modules = Vec::new();
    for (at, found) in code.match_indices("crate::") {
        let after = &code[at + found.len()..];
        match after.strip_prefix('{') {
            Some(group) => {
                let group = group.split('}').next().unwrap_or_default();
                modules.extend(
                    group
                        .split(',')
                        .map(first_word)
                        .filter(|word| !word.is_empty()),
                );
            }
            None => modules.push(first_word(after)),
        }
    }
    modules
}

/// A feature module does one thing and reaches only what it is allowed to.
/// Every file but `command.rs` turns values into values: no files, processes,
/// environment or network. `command.rs` is where a module meets the disk.
fn assert_feature_is_isolated(module: &str, may_use: &[&str]) {
    assert_isolated_but_for_its_command(module, may_use, &[]);
}

/// Like `assert_feature_is_isolated`, and `command.rs` may also reach into
/// `command_may_use`, because it gathers what the rest of the feature needs.
fn assert_isolated_but_for_its_command(module: &str, may_use: &[&str], command_may_use: &[&str]) {
    for (name, code) in module_code(module) {
        for used in crate_modules(&code) {
            let allowed = may_use.contains(&used.as_str())
                || (name == "command.rs"
                    && (["load", "runs"].contains(&used.as_str())
                        || command_may_use.contains(&used.as_str())));
            assert!(allowed, "{module}/{name} reaches into crate::{used}");
        }
        if name != "command.rs" {
            for banned in [
                "std::fs",
                "std::process",
                "std::env",
                "std::net",
                "Command::new",
            ] {
                assert!(
                    !code.contains(banned),
                    "{module}/{name} must stay pure but uses {banned}"
                );
            }
        }
    }
}

/// The trace parsers turn text into a summary and do nothing else, so a new
/// agent's parser cannot start running commands, touching files or reaching
/// into the runner.
#[test]
fn trace_parsers_stay_pure() {
    assert!(module_code("trace").len() >= 4);
    assert_feature_is_isolated("trace", &[]);
}

/// Measuring a run against the fix needs the trace summary and nothing else.
#[test]
fn retrieval_measures_from_the_trace_summary_only() {
    assert!(module_code("retrieval").len() >= 2);
    assert_feature_is_isolated("retrieval", &["trace"]);
}

/// Sorting a failed run into a reason uses the trace summary and the retrieval
/// measure, and nothing else.
#[test]
fn failure_reasons_come_from_the_summary_and_the_measure_only() {
    assert!(module_code("failure").len() >= 2);
    assert_feature_is_isolated("failure", &["trace", "retrieval"]);
}

/// A study file is read into the comparison's arguments and does nothing else.
#[test]
fn a_study_file_only_becomes_comparison_arguments() {
    assert!(module_code("study").len() >= 2);
    assert_feature_is_isolated("study", &["args"]);
}

/// The report turns numbers into text from the failure reasons and the power
/// code. Only the part that reads saved runs may reach further.
#[test]
fn the_report_text_comes_from_failure_and_power_only() {
    assert!(module_code("report").len() >= 2);
    assert_isolated_but_for_its_command(
        "report",
        &["failure", "power"],
        &[
            "agent",
            "batch",
            "retrieval",
            "run",
            "shell",
            "study",
            "summary",
        ],
    );
}
