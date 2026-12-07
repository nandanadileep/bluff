// A library returns values; only the cli prints.
#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The layout of `result.json`. Raise it when a field is added, removed or
/// changes meaning.
pub const SCHEMA_VERSION: u32 = 2;

/// The model used when no config file is given.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

/// A name that becomes part of a folder name.
pub fn check_id(id: &str, what: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || "-_".contains(c)),
        "{what} id may use only letters, digits, `-` and `_`"
    );
    Ok(())
}

/// How the agent is set up, as written in a `configs/*.toml` file. Two runs of
/// one task under different configs are what `bluff compare` measures.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub id: String,
    pub model: String,
    /// Extra instructions for the agent, added to Claude Code's own. Not part of
    /// the task, so the task stays the same.
    #[serde(default)]
    pub append_system_prompt: Option<String>,
    /// Runs another agent in place of Claude Code: directly on this machine, or in
    /// a Docker container when `container` is set.
    #[serde(default)]
    pub custom_agent: Option<CustomAgent>,
}

/// An agent other than Claude Code, started with a command.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomAgent {
    /// The program and its arguments. `{instruction}` in any of them is replaced
    /// by the task's instruction, and `{model}` by the config's `model`. Without
    /// `{instruction}`, the instruction goes in on stdin.
    pub command: Vec<String>,
    /// Prints the agent's version, on its last line. Results made by different
    /// versions are never pooled, so the version must be known. With a
    /// `container` it runs inside the image.
    pub version_command: Vec<String>,
    /// Exit codes that mean the agent stopped by itself and its work can be
    /// tested. Any other code is a crash.
    #[serde(default = "zero")]
    pub finished_exit_codes: Vec<i32>,
    /// Exit codes that mean the agent could not do its work for a reason outside
    /// it, such as a failed login, no credits or a service that is down. Such a
    /// run is an infra error and is never counted against the agent.
    #[serde(default)]
    pub infra_exit_codes: Vec<i32>,
    /// Runs the agent in a Docker container instead of on this machine.
    #[serde(default)]
    pub container: Option<Container>,
}

/// A Docker container for a custom agent. The agent sees the task's folder and
/// the variables listed here, and nothing else of this machine. It still has
/// the network, because it has to reach its model.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Container {
    /// An image that has the agent installed. `command` runs inside it.
    pub image: String,
    /// Names of variables to pass in from this machine, such as an API key.
    /// Nothing else of this machine's environment reaches the agent.
    #[serde(default)]
    pub env: Vec<String>,
}

fn zero() -> Vec<i32> {
    vec![0]
}

impl Default for Config {
    fn default() -> Config {
        Config {
            id: "default".into(),
            model: DEFAULT_MODEL.into(),
            append_system_prompt: None,
            custom_agent: None,
        }
    }
}

impl Config {
    /// Refuses what could be misread when it is passed to Claude Code.
    pub fn check(&self) -> Result<()> {
        check_id(&self.id, "config")?;
        // It is passed as a separate argument, so a leading `-` would be an option.
        ensure!(
            !self.model.is_empty()
                && !self.model.starts_with('-')
                && !self.model.contains(char::is_whitespace),
            "model must be a model name such as `{DEFAULT_MODEL}`"
        );
        if let Some(prompt) = &self.append_system_prompt {
            ensure!(
                !prompt.trim().is_empty(),
                "append_system_prompt is empty: leave it out instead"
            );
        }
        if let Some(custom) = &self.custom_agent {
            ensure!(
                self.append_system_prompt.is_none(),
                "append_system_prompt only works for Claude Code: put it in custom_agent.command instead"
            );
            for (name, words) in [
                ("command", &custom.command),
                ("version_command", &custom.version_command),
            ] {
                // The program is the first word, so a leading `-` would be an option to `env`-like wrappers.
                ensure!(
                    words
                        .first()
                        .is_some_and(|program| !program.is_empty() && !program.starts_with('-')),
                    "custom_agent.{name} must start with the program to run"
                );
            }
            ensure!(
                !custom.finished_exit_codes.is_empty(),
                "custom_agent.finished_exit_codes is empty: leave it out for the default of 0"
            );
            ensure!(
                !custom
                    .infra_exit_codes
                    .iter()
                    .any(|code| custom.finished_exit_codes.contains(code)),
                "an exit code cannot be in both finished_exit_codes and infra_exit_codes"
            );
            if let Some(container) = &custom.container {
                ensure!(
                    !container.image.is_empty()
                        && !container.image.starts_with('-')
                        && !container.image.contains(char::is_whitespace),
                    "custom_agent.container.image must be an image name such as `node:24`"
                );
                for name in &container.env {
                    ensure!(
                        !name.is_empty()
                            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                        "custom_agent.container.env has `{name}`: give a variable name, not a value"
                    );
                }
            }
        }
        Ok(())
    }
}

/// One task, as written in a `tasks/*.toml` file.
#[derive(Debug, Serialize, Deserialize)]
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
    /// Whether one build by `setup_command` may be kept and copied for later runs.
    /// Only right when setup changes nothing outside the task's folder: a package
    /// installed into a shared Python would keep pointing at another run's code.
    /// It does not change what is measured, so it is not part of the fingerprint.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reuse_setup: bool,
    /// Tests the agent must fix: they fail before it and must pass after it.
    pub fail_to_pass: String,
    /// Tests the agent must not break: they pass before it and after it.
    pub pass_to_pass: String,
    /// Git glob patterns for the tests and their settings. The agent's changes
    /// to matching files are discarded before grading.
    pub protected_paths: Vec<String>,
    /// Full commit SHA to take the files matching `protected_paths` from, when
    /// the tests are written in a later commit than `base_commit`, as a fix's
    /// tests are. The agent never sees them. Nothing else of that commit is fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_commit: Option<String>,
    /// The source files the real fix changed, for measuring whether the agent
    /// found the right place to work. Only the analysis reads it: it does not
    /// change what the agent is given or how a run is graded, so it is not part
    /// of the fingerprint, and adding it to a task keeps its saved runs usable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fix_files: Vec<String>,
    pub timeout_secs: u64,
}

impl Task {
    /// A SHA-256 over everything in the task that can change a result. Runs with
    /// different fingerprints measured different things.
    pub fn fingerprint(&self) -> String {
        // Every field is named, so a new one cannot be forgotten here.
        let Task {
            id: _,   // saved next to the fingerprint
            repo: _, // the commit identifies the code, wherever it is fetched from
            base_commit,
            instruction,
            setup_command,
            reuse_setup: _, // only saves time, see the field
            fail_to_pass,
            pass_to_pass,
            protected_paths,
            test_commit,
            fix_files: _, // only read by the analysis, see the field
            timeout_secs,
        } = self;
        // As JSON, so that no two different tasks produce the same text.
        let mut parts = vec![
            serde_json::json!(base_commit),
            serde_json::json!(instruction),
            serde_json::json!(setup_command),
            serde_json::json!(fail_to_pass),
            serde_json::json!(pass_to_pass),
            serde_json::json!(protected_paths),
            serde_json::json!(timeout_secs),
        ];
        // Only when set, so tasks written before this field keep their fingerprint
        // and the runs saved for them stay usable.
        if let Some(test_commit) = test_commit {
            parts.push(serde_json::json!(test_commit));
        }
        let text = serde_json::Value::Array(parts).to_string();
        hash_hex(&text)
    }
}

/// SHA-256 of `text`, as 64 lowercase hex digits.
pub fn hash_hex(text: &str) -> String {
    let hash = Sha256::digest(text.as_bytes());
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The two sets of tests a task declares, named as in the task file.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestGroup {
    FailToPass,
    PassToPass,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Pass,
    /// `group` is the first one that failed. `PassToPass` means the agent solved
    /// the task but broke something else. After `FailToPass`, the other never ran.
    Fail {
        group: TestGroup,
    },
    Timeout,
    AgentCrash {
        stderr: String,
    },
    /// Our setup or the task broke. Never counted against the agent.
    InfraError {
        reason: String,
    },
}

/// The agent as it described itself when it started.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub model: String,
    pub version: String,
}

/// One run of one task, as saved in `result.json`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrialResult {
    pub schema_version: u32,
    pub task_id: String,
    /// `Task::fingerprint` of the task as it was run.
    pub task_fingerprint: String,
    /// A fingerprint of how bluff started the agent and ran the tests: its
    /// arguments, environment and time limits.
    pub runner_fingerprint: String,
    pub outcome: Outcome,
    /// `None` only for an infra error, when the run broke before giving a verdict.
    pub agent: Option<AgentInfo>,
    /// Protected files the agent changed.
    pub protected_changes: Vec<String>,
    /// The whole run, including setup and tests.
    pub duration_secs: f64,
    /// `None` when the cost is unknown, which is different from zero.
    pub cost_usd: Option<f64>,
    /// `None` when the run broke before there was a trace file.
    pub trace_path: Option<PathBuf>,
}

impl TrialResult {
    /// Reads a saved `result.json`. A file in another layout is refused rather
    /// than half understood.
    pub fn from_json(text: &str) -> Result<TrialResult> {
        /// Read first, so an old file gets a clear reason.
        #[derive(Deserialize)]
        struct Header {
            schema_version: Option<u32>,
        }
        let header: Header = serde_json::from_str(text).context("not a result file")?;
        let version = header
            .schema_version
            .context("no schema_version: saved by an older bluff")?;
        ensure!(
            version == SCHEMA_VERSION,
            "schema_version {version}, but this bluff reads {SCHEMA_VERSION}"
        );
        let result: TrialResult = serde_json::from_str(text).context("not a result file")?;
        ensure!(
            result.agent.is_some() || matches!(result.outcome, Outcome::InfraError { .. }),
            "a verdict without the agent that earned it"
        );
        Ok(result)
    }
}

/// Refuses results that must not be counted together: they have to share one
/// task, task fingerprint, runner settings, model and agent version.
pub fn check_can_pool(results: &[TrialResult]) -> Result<()> {
    let same = |what: &str, mut values: Vec<&str>| {
        values.sort_unstable();
        values.dedup();
        ensure!(
            values.len() <= 1,
            "cannot combine results with different {what}: {}",
            values.join(", ")
        );
        Ok(())
    };
    // An infra error may have broken before the agent described itself.
    let agents = || results.iter().filter_map(|result| result.agent.as_ref());
    same(
        "tasks",
        results.iter().map(|r| r.task_id.as_str()).collect(),
    )?;
    same(
        "task fingerprints",
        results
            .iter()
            .map(|r| r.task_fingerprint.as_str())
            .collect(),
    )?;
    same(
        "runner settings",
        results
            .iter()
            .map(|r| r.runner_fingerprint.as_str())
            .collect(),
    )?;
    same("models", agents().map(|a| a.model.as_str()).collect())?;
    same(
        "agent versions",
        agents().map(|a| a.version.as_str()).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    type Edit<T> = fn(&mut T);

    fn task() -> Task {
        Task {
            id: "id".into(),
            repo: "repo".into(),
            base_commit: "commit".into(),
            instruction: "instruction".into(),
            setup_command: "setup".into(),
            reuse_setup: false,
            fail_to_pass: "fail".into(),
            pass_to_pass: "pass".into(),
            protected_paths: vec!["test.py".into()],
            test_commit: None,
            fix_files: Vec::new(),
            timeout_secs: 300,
        }
    }

    #[test]
    fn a_config_that_could_be_misread_is_refused() {
        assert!(Config::default().check().is_ok());
        let custom = |command: &[&str], version: &[&str]| CustomAgent {
            command: command.iter().map(|word| word.to_string()).collect(),
            version_command: version.iter().map(|word| word.to_string()).collect(),
            finished_exit_codes: vec![0],
            infra_exit_codes: Vec::new(),
            container: None,
        };
        let fine = Config {
            custom_agent: Some(custom(&["agent", "{instruction}"], &["agent", "--version"])),
            ..Config::default()
        };
        assert!(fine.check().is_ok());
        for broken in [
            custom(&[], &["agent", "--version"]),
            custom(&["agent"], &[]),
            custom(&["--agent"], &["agent", "--version"]),
            custom(&["agent"], &[""]),
        ] {
            let config = Config {
                custom_agent: Some(broken),
                ..Config::default()
            };
            assert!(config.check().is_err(), "{config:?}");
        }
        for (image, env, fine_container) in [
            ("node:24", vec!["API_KEY"], true),
            ("", vec![], false),
            ("--privileged", vec![], false),
            ("node 24", vec![], false),
            ("node:24", vec!["KEY=secret"], false),
            ("node:24", vec![""], false),
        ] {
            let mut config = fine.clone();
            config.custom_agent.as_mut().unwrap().container = Some(Container {
                image: image.into(),
                env: env.iter().map(|name| name.to_string()).collect(),
            });
            assert_eq!(config.check().is_ok(), fine_container, "{image} {env:?}");
        }
        let mut with_prompt = fine.clone();
        with_prompt.append_system_prompt = Some("Be brief.".into());
        assert!(with_prompt.check().is_err());
        let mut no_codes = fine.clone();
        no_codes
            .custom_agent
            .as_mut()
            .unwrap()
            .finished_exit_codes
            .clear();
        assert!(no_codes.check().is_err());
        let mut both = fine.clone();
        both.custom_agent.as_mut().unwrap().infra_exit_codes = vec![0];
        assert!(both.check().is_err());

        let change: [Edit<Config>; 7] = [
            |c| c.id = "".into(),
            |c| c.id = "a/b".into(),
            |c| c.model = "".into(),
            |c| c.model = "--dangerous".into(),
            |c| c.model = "two words".into(),
            |c| c.append_system_prompt = Some("  ".into()),
            |c| c.append_system_prompt = Some("".into()),
        ];
        for edit in change {
            let mut config = Config::default();
            edit(&mut config);
            assert!(config.check().is_err(), "{config:?}");
        }
        // A misspelled setting must not be quietly ignored: the run would
        // measure something other than what was meant.
        let typo = r#"{"id":"x","model":"m","append_system_promt":"Be brief."}"#;
        assert!(serde_json::from_str::<Config>(typo).is_err());
    }

    fn result() -> TrialResult {
        TrialResult {
            schema_version: SCHEMA_VERSION,
            task_id: "id".into(),
            task_fingerprint: task().fingerprint(),
            runner_fingerprint: "runner".into(),
            outcome: Outcome::Pass,
            agent: Some(AgentInfo {
                model: "model".into(),
                version: "1.0".into(),
            }),
            protected_changes: Vec::new(),
            duration_secs: 1.0,
            cost_usd: None,
            trace_path: None,
        }
    }

    #[test]
    fn the_fingerprint_follows_what_can_change_a_result() {
        let original = task().fingerprint();
        // Fingerprints of tasks from before `test_commit` existed must not change.
        assert_eq!(
            original,
            "928af925cea6da3f3f4278f7ae90e9bd3f3867a6714e1598ac5b40dfb2c3daff"
        );
        let changes: [Edit<Task>; 8] = [
            |t| t.base_commit.push('2'),
            |t| t.instruction.push('2'),
            |t| t.setup_command.push('2'),
            |t| t.fail_to_pass.push('2'),
            |t| t.pass_to_pass.push('2'),
            |t| t.protected_paths.push("more".into()),
            |t| t.test_commit = Some("abc".into()),
            |t| t.timeout_secs = 5,
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut changed = task();
            change(&mut changed);
            assert_ne!(changed.fingerprint(), original, "change {index}");
        }
        let mut moved = task();
        moved.id = "other".into();
        moved.repo = "elsewhere".into();
        // Neither does the list of files the fix changed: it only feeds the analysis.
        moved.fix_files = vec!["pkg/a.py".into()];
        moved.reuse_setup = true;
        assert_eq!(moved.fingerprint(), original);
    }

    #[test]
    fn refuses_to_read_a_result_it_cannot_trust() {
        let good = serde_json::to_value(result()).unwrap();
        assert_eq!(TrialResult::from_json(&good.to_string()).unwrap(), result());

        for (field, value, reason) in [
            ("schema_version", None, "older bluff"),
            (
                "schema_version",
                Some(serde_json::json!(3)),
                "schema_version 3",
            ),
            ("task_fingerprint", None, "not a result file"),
            ("surprise", Some(serde_json::json!(1)), "not a result file"),
            ("agent", Some(serde_json::json!(null)), "without the agent"),
        ] {
            let mut bad = good.clone();
            match value {
                Some(value) => bad[field] = value,
                None => drop(bad.as_object_mut().unwrap().remove(field)),
            }
            let error = TrialResult::from_json(&bad.to_string()).unwrap_err();
            assert!(error.to_string().contains(reason), "{field}: {error}");
        }
    }

    #[test]
    fn pools_only_runs_of_the_same_experiment() {
        let mut broke_early = result();
        broke_early.outcome = Outcome::InfraError { reason: "r".into() };
        broke_early.agent = None;
        let mut failed = result();
        failed.outcome = Outcome::Timeout;
        assert!(check_can_pool(&[broke_early, result(), failed]).is_ok());

        let changes: [(&str, Edit<TrialResult>); 5] = [
            ("tasks", |r| r.task_id = "other".into()),
            ("task fingerprints", |r| r.task_fingerprint = "other".into()),
            ("runner settings", |r| r.runner_fingerprint = "other".into()),
            ("models", |r| {
                r.agent.as_mut().unwrap().model = "other".into()
            }),
            ("agent versions", |r| {
                r.agent.as_mut().unwrap().version = "1.1".into()
            }),
        ];
        for (what, change) in changes {
            let mut other = result();
            change(&mut other);
            let error = check_can_pool(&[result(), other]).unwrap_err();
            assert!(error.to_string().contains(what), "{what}: {error}");
        }
    }
}
