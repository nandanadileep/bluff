use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bluff_core::{AgentInfo, Config, Container, CustomAgent};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;

use crate::shell;

/// Stops a runaway agent from spending without limit.
pub const MAX_RUN_USD: f64 = 1.0;

/// Shell commands can write only inside the agent's folder and its temporary
/// folder, and have no network. If the sandbox cannot start, Claude Code exits.
const SETTINGS: &str = r#"{
    "autoMemoryEnabled": false,
    "sandbox": {
        "enabled": true,
        "failIfUnavailable": true,
        "autoAllowBashIfSandboxed": true,
        "allowUnsandboxedCommands": false,
        "network": { "allowedDomains": [], "strictAllowlist": true }
    }
}"#;

/// How Claude Code is started. Changing any of it can change results, so it is
/// part of every run's fingerprint.
fn arguments(config: &Config) -> Vec<String> {
    let budget = format!("{MAX_RUN_USD:.2}");
    let list = [
        "--print",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        &config.model,
        "--max-budget-usd",
        &budget,
        // Your own settings, memory and MCP servers stay out. The repo's stay in.
        "--setting-sources",
        "project",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--tools",
        "Bash,Read,Edit,Write",
        "--permission-mode",
        "acceptEdits",
        "--permission-prompts",
        "none",
        "--settings",
        SETTINGS,
    ];
    let mut arguments: Vec<String> = list.map(String::from).to_vec();
    if let Some(prompt) = &config.append_system_prompt {
        // One argument, so the text can never be read as an option.
        arguments.push(format!("--append-system-prompt={prompt}"));
    }
    arguments
}

/// Set for the agent, on top of the few variables it is allowed to see.
const ENVIRONMENT: &[(&str, &str)] = &[
    // The version must not change in the middle of an experiment.
    ("DISABLE_AUTOUPDATER", "1"),
    // Claude Code waits for background commands, which would turn a finished
    // run into a timeout.
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
];

/// Everything above as one text, for the runner fingerprint.
pub fn settings_text(config: &Config) -> String {
    if let Some(custom) = &config.custom_agent {
        return format!(
            "custom agent\n{}\n{}\n{:?}\ninfra {:?}\nmodel {}\ncontainer {:?}",
            custom.command.join("\0"),
            custom.version_command.join("\0"),
            custom.finished_exit_codes,
            custom.infra_exit_codes,
            config.model,
            custom.container
        );
    }
    let environment: Vec<String> = ENVIRONMENT
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    format!(
        "{}\n{}",
        arguments(config).join("\0"),
        environment.join("\0")
    )
}

/// Everything else in your environment is hidden from the agent.
const KEPT_VARIABLES: [&str; 16] = [
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "NODE_EXTRA_CA_CERTS",
];

/// How long Claude Code gets to stop its own commands before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// How the agent's turn ended.
#[derive(Debug)]
pub enum AgentEnd {
    /// It stopped by itself, so its work can be tested.
    Finished,
    TimedOut,
    Crashed {
        stderr: String,
    },
}

#[derive(Debug)]
pub struct AgentRun {
    pub info: AgentInfo,
    pub end: AgentEnd,
    /// Claude Code's own estimate.
    pub cost_usd: Option<f64>,
}

/// The version `claude --version` reports, such as `2.1.334`.
pub fn installed_version(program: &Path) -> Result<String> {
    let output = Command::new(program)
        .arg("--version")
        .output()
        .with_context(|| format!("could not start {}", program.display()))?;
    if !output.status.success() {
        bail!("{} --version failed", program.display());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // It becomes part of a folder name.
    let version = text
        .split_whitespace()
        .next()
        .filter(|v| {
            v.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
        })
        .context("could not read the version from `claude --version`")?;
    Ok(version.to_string())
}

/// The version a config's agent has, as safe text for a folder name.
pub fn version_for(program: &Path, config: &Config) -> Result<String> {
    match &config.custom_agent {
        Some(custom) => custom_version(custom),
        None => installed_version(program),
    }
}

/// What the results of a run say the version is. For a custom agent, it says
/// whether there was a sandbox, so such results are never taken for Claude Code's.
pub fn reported_version(config: &Config, version: &str) -> String {
    match &config.custom_agent {
        Some(CustomAgent {
            container: Some(container),
            ..
        }) => format!("{version} (docker {})", container.image),
        Some(_) => format!("{version} (no sandbox)"),
        None => version.to_string(),
    }
}

/// The id of a Docker image, which changes whenever the image is rebuilt, while
/// a name such as `agent:latest` stays. It fails when the image is not on this
/// machine, so that a download never uses up the agent's time.
fn image_id(image: &str) -> Result<String> {
    let output = Command::new("docker")
        .args(["image", "inspect", "--format", "{{.Id}}", image])
        .output()
        .context("could not start docker")?;
    if !output.status.success() {
        bail!(
            "docker cannot use the image {image}. Is Docker running, and is the image pulled \
             or built? {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let id = String::from_utf8_lossy(&output.stdout);
    Ok(id
        .trim()
        .trim_start_matches("sha256:")
        .chars()
        .take(12)
        .collect())
}

/// The last line `version_command` prints. An agent may print a notice first, such as
/// that it updated itself. In a container, the image's id is added.
fn custom_version(custom: &CustomAgent) -> Result<String> {
    let mut words = Vec::new();
    let mut image = None;
    if let Some(container) = &custom.container {
        image = Some(image_id(&container.image)?);
        words.extend(["docker", "run", "--rm", "--env=HOME=/tmp", &container.image]);
    }
    words.extend(custom.version_command.iter().map(String::as_str));
    let output = Command::new(words[0])
        .args(&words[1..])
        .output()
        .with_context(|| format!("could not start {}", words[0]))?;
    if !output.status.success() {
        bail!("{} failed", words.join(" "));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty());
    // It becomes part of a folder name.
    let version: String = line
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".+".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let version = version.trim_matches('-').to_string();
    if version.is_empty() {
        bail!("{} printed no version", words.join(" "));
    }
    Ok(match image {
        Some(id) => format!("{version}-{id}"),
        None => version,
    })
}

/// Creates `trace` and the folder it is in. It fails if the file exists, so a
/// saved trace is never overwritten.
fn create_trace(trace: &Path) -> Result<File> {
    if let Some(folder) = trace.parent() {
        std::fs::create_dir_all(folder).context("could not create the results folder")?;
    }
    File::create_new(trace).with_context(|| format!("could not create {}", trace.display()))
}

/// The instruction as a file to read from, ready at its start.
fn instruction_file(instruction: &str) -> Result<File> {
    let mut input = tempfile::tempfile().context("could not create the instruction file")?;
    input.write_all(instruction.as_bytes())?;
    input.rewind()?;
    Ok(input)
}

/// The `docker run` arguments that run `arguments` in the container. Only the
/// task's folder and the listed variables go in. `owner` is the folder's user
/// and group, so the files the agent writes stay yours.
fn docker_arguments(
    container: &Container,
    name: &str,
    work: &Path,
    owner: (u32, u32),
    keeps_stdin: bool,
    arguments: &[String],
) -> Vec<String> {
    let mut words: Vec<String> = ["run", "--rm", "--init", "--name", name]
        .map(String::from)
        .into();
    if keeps_stdin {
        words.push("--interactive".into());
    }
    words.extend(
        [
            "--cap-drop=ALL".into(),
            "--security-opt=no-new-privileges".into(),
            format!("--user={}:{}", owner.0, owner.1),
            format!("--volume={}:/work", work.display()),
            "--workdir=/work".into(),
            // The user above has no home folder in the image.
            "--env=HOME=/tmp".into(),
        ]
        .into_iter()
        .chain(
            container
                .env
                .iter()
                .map(|variable| format!("--env={variable}")),
        ),
    );
    words.push(container.image.clone());
    words.extend(arguments.iter().cloned());
    words
}

/// A name no other container of this command, or of another bluff, has.
fn container_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    format!(
        "bluff-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Stops the container named `name`. Killing the `docker run` program does not.
fn kill_container(name: &str) {
    let _ = Command::new("docker")
        .args(["kill", name])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Runs another agent on `instruction` inside `work`. Without a container it
/// runs on your machine like any program, with your environment and network,
/// so nothing is hidden from it. Everything it prints goes to `trace`.
fn run_custom(
    custom: &CustomAgent,
    config: &Config,
    instruction: &str,
    work: &Path,
    trace: &Path,
    limit: Duration,
) -> Result<AgentRun> {
    let version = reported_version(config, &custom_version(custom)?);
    let output = create_trace(trace)?;

    // A word is replaced as a whole argument, so the text is never read as an option
    // by us. Whether the agent reads it as one is up to the agent.
    let in_arguments = custom.command.iter().any(|word| word.contains(INSTRUCTION));
    let arguments: Vec<String> = custom
        .command
        .iter()
        .map(|word| {
            word.replace(MODEL, &config.model)
                .replace(INSTRUCTION, instruction)
        })
        .collect();
    let container_name = container_name();
    let mut command = match &custom.container {
        Some(container) => {
            let meta = std::fs::metadata(work)?;
            let words = docker_arguments(
                container,
                &container_name,
                work,
                (meta.uid(), meta.gid()),
                !in_arguments,
                &arguments,
            );
            let mut command = Command::new("docker");
            command.args(words);
            command
        }
        None => {
            let mut command = Command::new(&arguments[0]);
            command.args(&arguments[1..]);
            command
        }
    };
    command
        .current_dir(work)
        .stdout(output.try_clone()?)
        .stderr(output)
        .process_group(0);
    if in_arguments {
        command.stdin(std::process::Stdio::null());
    } else {
        command.stdin(instruction_file(instruction)?);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("could not start {}", command.get_program().display()))?;

    let (finished, groups) = wait(&mut child, limit);
    if custom.container.is_some() {
        kill_container(&container_name);
    }
    stop(&mut child, groups)?;
    if shell::interrupted() {
        bail!("interrupted");
    }
    let is_in =
        |status: ExitStatus, codes: &[i32]| status.code().is_some_and(|code| codes.contains(&code));
    let end = match finished? {
        None => AgentEnd::TimedOut,
        Some(status) if is_in(status, &custom.finished_exit_codes) => AgentEnd::Finished,
        Some(status) => {
            let printed = std::fs::read(trace)?;
            let printed = String::from_utf8_lossy(&printed);
            let tail: String = printed
                .chars()
                .rev()
                .take(2000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let stderr = format!("{status}\n{}", tail.trim());
            if is_in(status, &custom.infra_exit_codes) {
                bail!(
                    "the agent could not work, and its exit code says it is not its fault: {stderr}"
                );
            }
            if custom.container.is_some() && is_in(status, &[DOCKER_FAILED]) {
                bail!("docker could not run the container: {stderr}");
            }
            AgentEnd::Crashed { stderr }
        }
    };
    Ok(AgentRun {
        info: AgentInfo {
            model: config.model.clone(),
            version,
        },
        end,
        cost_usd: None,
    })
}

/// What `docker run` exits with when docker itself failed, not the program in it.
const DOCKER_FAILED: i32 = 125;

/// Where the instruction goes in a custom agent's command.
const INSTRUCTION: &str = "{instruction}";
/// Where the config's model goes.
const MODEL: &str = "{model}";

/// Runs Claude Code on `instruction` inside `work`, and writes everything it
/// does to `trace`. An `Err` is a problem on our side, such as a failed login.
pub fn run(
    program: &Path,
    config: &Config,
    instruction: &str,
    work: &Path,
    trace: &Path,
    limit: Duration,
) -> Result<AgentRun> {
    if let Some(custom) = &config.custom_agent {
        return run_custom(custom, config, instruction, work, trace, limit);
    }
    let output = create_trace(trace)?;
    let mut errors = tempfile::tempfile().context("could not create a log file")?;
    // The instruction goes in on stdin, so it can never be read as an option.
    let input = instruction_file(instruction)?;

    let mut child = Command::new(program)
        .args(arguments(config))
        .current_dir(work)
        .env_clear()
        .envs(KEPT_VARIABLES.iter().filter_map(|name| {
            let value = std::env::var_os(name)?;
            Some((name, value))
        }))
        .envs(ENVIRONMENT.iter().copied())
        .stdin(input)
        .stdout(output)
        .stderr(errors.try_clone()?)
        .process_group(0)
        .spawn()
        .with_context(|| format!("could not start {}", program.display()))?;

    let (finished, groups) = wait(&mut child, limit);
    stop(&mut child, groups)?;
    if shell::interrupted() {
        bail!("interrupted");
    }

    let events = read_events(trace)?;
    let mut stderr = Vec::new();
    errors.rewind()?;
    errors.read_to_end(&mut stderr)?;
    let stderr = String::from_utf8_lossy(&stderr).trim().to_string();

    let result = events.iter().rev().find(|event| event["type"] == "result");
    let cost_usd = result.and_then(|event| event["total_cost_usd"].as_f64());
    let timed_out = finished?.is_none();
    let info = agent_info(&events, timed_out, &stderr)?;
    let end = if timed_out {
        if waiting_on_api(&events) {
            bail!("time ran out while Claude Code was waiting for the Claude API");
        }
        AgentEnd::TimedOut
    } else {
        how_it_ended(result, stderr)?
    };
    Ok(AgentRun {
        info,
        end,
        cost_usd,
    })
}

/// Claude Code reports `init` once it is up. Without it, the agent never started.
/// A run that does not say what ran cannot be compared with others.
fn agent_info(events: &[Value], timed_out: bool, stderr: &str) -> Result<AgentInfo> {
    let init = events
        .iter()
        .find(|event| event["subtype"] == "init")
        .with_context(|| match timed_out {
            true => format!("Claude Code did not start within the time limit. {stderr}"),
            false => format!("Claude Code did not start: {stderr}"),
        })?;
    let field = |name: &str| {
        let value = init[name].as_str().map(String::from);
        value.with_context(|| format!("Claude Code did not report its `{name}`"))
    };
    Ok(AgentInfo {
        model: field("model")?,
        version: field("claude_code_version")?,
    })
}

/// Whether the agent had nothing to work with: it never got a reply, or it has
/// been retrying since the last one. Running out of time then is not its fault.
fn waiting_on_api(events: &[Value]) -> bool {
    let last_reply = events
        .iter()
        .rposition(|event| event["type"] == "assistant");
    let last_retry = events
        .iter()
        .rposition(|event| event["subtype"] == "api_retry");
    last_reply.is_none() || last_retry > last_reply
}

fn how_it_ended(result: Option<&Value>, stderr: String) -> Result<AgentEnd> {
    let Some(result) = result else {
        return Ok(AgentEnd::Crashed { stderr });
    };
    let message = result["result"].as_str().unwrap_or_default();
    if result["terminal_reason"] == "api_error" {
        // No status means the API was never reached. The listed ones are about
        // your login, model name, limits or the service, not the agent's work.
        let status = result["api_error_status"].as_u64();
        if matches!(status, None | Some(401 | 403 | 404 | 408 | 429 | 500..)) {
            bail!("the Claude API failed: {message}");
        }
    }
    // Running out of budget or turns still leaves work to test.
    let out_of_allowance = matches!(
        result["subtype"].as_str(),
        Some("error_max_budget_usd" | "error_max_turns")
    );
    if result["is_error"] == true && !out_of_allowance {
        return Ok(AgentEnd::Crashed {
            stderr: format!("{message}\n{stderr}").trim().to_string(),
        });
    }
    Ok(AgentEnd::Finished)
}

/// The trace has one JSON object per line. A killed agent can leave half a line.
fn read_events(trace: &Path) -> Result<Vec<Value>> {
    let bytes = std::fs::read(trace).context("could not read the trace")?;
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// How often to look at what the agent has started.
const WATCH_EVERY: Duration = Duration::from_millis(200);

/// Waits like `shell::wait`, and also returns the process groups of the commands
/// the agent started. They are collected while it runs, because once it exits
/// nothing links a command it left in the background to it. One started in the
/// last moment before it exits can still be missed.
fn wait(child: &mut Child, limit: Duration) -> (Result<Option<ExitStatus>>, Vec<Pid>) {
    let deadline = Instant::now() + limit;
    let mut groups = Vec::new();
    loop {
        groups = descendant_groups(child.id(), &groups);
        let left = deadline.saturating_duration_since(Instant::now());
        let finished = shell::wait(child, left.min(WATCH_EVERY));
        if !matches!(finished, Ok(None)) || shell::interrupted() || Instant::now() >= deadline {
            return (finished, groups);
        }
    }
}

/// Stops the agent and the commands it started, whose process groups are
/// `known`. Claude Code gives each command its own process group, so killing the
/// agent's group alone would leave them.
fn stop(child: &mut Child, known: Vec<Pid>) -> Result<()> {
    let own = Pid::from_child(child);
    let running = child.try_wait()?.is_none();
    let mut groups = vec![own];
    groups.extend(descendant_groups(child.id(), &known));
    if running {
        let _ = kill_process_group(own, Signal::TERM);
        let deadline = Instant::now() + STOP_GRACE;
        while child.try_wait()?.is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
    for group in groups {
        // Fails harmlessly when nothing is left in the group.
        let _ = kill_process_group(group, Signal::KILL);
    }
    child.wait()?;
    Ok(())
}

/// The process groups of everything started by `root` or by a group in `known`,
/// directly or indirectly. A known group with nothing left in it is dropped, so
/// that a group number the system gives to another program later is never killed.
fn descendant_groups(root: u32, known: &[Pid]) -> Vec<Pid> {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid="])
        .output()
    else {
        return Vec::new();
    };
    let table: Vec<[i32; 3]> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut numbers = line.split_whitespace().map(|n| n.parse().ok());
            Some([numbers.next()??, numbers.next()??, numbers.next()??])
        })
        .collect();

    let mut family = vec![root as i32];
    let mut groups = Vec::new();
    for &[pid, _, pgid] in &table {
        if let Some(group) = Pid::from_raw(pgid).filter(|group| known.contains(group)) {
            family.push(pid);
            groups.push(group);
        }
    }
    let mut next = 0;
    while let Some(&parent) = family.get(next) {
        for &[pid, ppid, pgid] in &table {
            if ppid == parent && !family.contains(&pid) {
                family.push(pid);
                groups.extend(Pid::from_raw(pgid));
            }
        }
        next += 1;
    }
    groups.sort_unstable_by_key(|group| group.as_raw_nonzero());
    groups.dedup();
    groups
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use rustix::process::test_kill_process;
    use tempfile::TempDir;

    use super::*;

    const INIT: &str =
        r#"{"type":"system","subtype":"init","model":"m","claude_code_version":"1.2"}"#;
    const REPLY: &str = r#"{"type":"assistant"}"#;
    const RETRY: &str = r#"{"type":"system","subtype":"api_retry"}"#;

    /// A stand-in for `claude` that runs `script`, so tests cost nothing.
    fn fake(script: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let program = dir.path().join("claude");
        // bash, not sh: on Linux `sh` is dash, where `set -m` does not give a
        // background command its own process group.
        let script = format!("#!/bin/bash\n[ \"$1\" = warm-up ] && exit\n{script}\n");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        // The first run of a new program can take seconds on macOS, which would
        // use up a test's time limit before the fake does anything.
        assert!(
            Command::new(&program)
                .arg("warm-up")
                .status()
                .unwrap()
                .success()
        );
        (dir, program)
    }

    fn run_fake(script: &str, limit: Duration) -> (TempDir, Result<AgentRun>) {
        let (dir, program) = fake(script);
        let trace = dir.path().join("results/trace.jsonl");
        let run = run(
            &program,
            &Config::default(),
            "do the task",
            dir.path(),
            &trace,
            limit,
        );
        (dir, run)
    }

    /// A fake that starts up and then reports `result`.
    fn reporting(result: &str) -> Result<AgentRun> {
        let script = format!("echo '{INIT}'\necho '{{\"type\":\"result\",{result}}}'");
        run_fake(&script, Duration::from_secs(10)).1
    }

    #[test]
    fn every_config_setting_is_in_the_fingerprint_text() {
        let base = Config::default();
        let other_model = Config {
            model: "other-model".into(),
            ..base.clone()
        };
        let with_prompt = Config {
            append_system_prompt: Some("Be brief.".into()),
            ..base.clone()
        };
        let other_prompt = Config {
            append_system_prompt: Some("Be thorough.".into()),
            ..base.clone()
        };
        // The id is only a name, so it is not part of what was measured.
        let renamed = Config {
            id: "renamed".into(),
            ..base.clone()
        };
        let texts = [&base, &other_model, &with_prompt, &other_prompt].map(settings_text);
        for (i, first) in texts.iter().enumerate() {
            for second in &texts[i + 1..] {
                assert_ne!(first, second);
            }
        }
        assert_eq!(settings_text(&base), settings_text(&renamed));
        assert!(arguments(&with_prompt).contains(&"--append-system-prompt=Be brief.".to_string()));
        assert!(!arguments(&base).iter().any(|a| a.contains("append")));
    }

    #[test]
    fn the_installed_version_is_the_first_word() {
        let (_dir, program) = fake("echo '2.1.334 (Claude Code)'");
        assert_eq!(installed_version(&program).unwrap(), "2.1.334");
        let (_dir, program) = fake("echo '../evil (Claude Code)'");
        assert!(installed_version(&program).is_err());
    }

    #[test]
    fn a_normal_run_is_finished_traced_and_priced() {
        let script = format!(
            "cat > instruction; env > environment; echo '{INIT}'
             echo '{{\"type\":\"result\",\"subtype\":\"success\",\"total_cost_usd\":0.25}}'"
        );
        let (dir, run) = run_fake(&script, Duration::from_secs(10));
        let run = run.unwrap();

        assert!(matches!(run.end, AgentEnd::Finished), "{:?}", run.end);
        assert_eq!(run.cost_usd, Some(0.25));
        assert_eq!((&*run.info.model, &*run.info.version), ("m", "1.2"));
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("instruction"), "do the task");
        assert!(read("results/trace.jsonl").starts_with(INIT));
        // Cargo sets this for tests. It stands for anything private in your shell.
        assert!(!read("environment").contains("CARGO_PKG_NAME"));
        assert!(read("environment").contains("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1"));
    }

    #[test]
    fn api_problems_on_our_side_are_not_blamed_on_the_agent() {
        for status in ["null", "401", "403", "404", "429", "500", "529"] {
            let run = reporting(&format!(
                r#""is_error":true,"terminal_reason":"api_error","api_error_status":{status}"#
            ));
            assert!(run.is_err(), "{status}: {run:?}");
        }
    }

    #[test]
    fn other_errors_are_a_crash() {
        for result in [
            r#""is_error":true,"terminal_reason":"api_error","api_error_status":400"#,
            r#""is_error":true,"subtype":"error_during_execution""#,
        ] {
            let end = reporting(result).unwrap().end;
            assert!(matches!(end, AgentEnd::Crashed { .. }), "{result}: {end:?}");
        }
    }

    #[test]
    fn running_out_of_allowance_still_gets_tested() {
        for subtype in ["error_max_budget_usd", "error_max_turns"] {
            let run = reporting(&format!(r#""is_error":true,"subtype":"{subtype}""#));
            let end = run.unwrap().end;
            assert!(matches!(end, AgentEnd::Finished), "{subtype}: {end:?}");
        }
    }

    #[test]
    fn dying_without_a_result_is_a_crash_that_keeps_stderr() {
        let script = format!("echo '{INIT}'; echo boom >&2; exit 1");
        let end = run_fake(&script, Duration::from_secs(10)).1.unwrap().end;
        assert!(matches!(end, AgentEnd::Crashed { stderr } if stderr == "boom"));
    }

    #[test]
    fn never_starting_is_our_error() {
        let (_dir, run) = run_fake("echo 'unknown option' >&2; exit 1", Duration::from_secs(10));
        assert!(run.unwrap_err().to_string().contains("unknown option"));

        // Hanging before `init` is not the agent's timeout.
        assert!(run_fake("sleep 30", STARTUP).1.is_err());
        // Nor can a run be used if it does not say what ran.
        let unnamed = r#"echo '{"type":"system","subtype":"init","model":"m"}'"#;
        let (_dir, run) = run_fake(unnamed, Duration::from_secs(10));
        assert!(run.unwrap_err().to_string().contains("claude_code_version"));

        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("no-claude");
        let trace = dir.path().join("trace.jsonl");
        assert!(run_never(&missing, &trace).is_err());
    }

    fn run_never(program: &Path, trace: &Path) -> Result<AgentRun> {
        run(
            program,
            &Config::default(),
            "x",
            Path::new("."),
            trace,
            Duration::from_secs(1),
        )
    }

    /// Long enough for a fake to start on a busy machine.
    const STARTUP: Duration = Duration::from_secs(3);

    #[test]
    fn a_timeout_asks_the_agent_to_stop_first() {
        // A retry that was followed by a reply is over, so this is a real timeout.
        let script = format!(
            "trap 'touch asked; exit' TERM; echo '{INIT}'; echo '{RETRY}'; echo '{REPLY}'
             sleep 30 & wait"
        );
        let (dir, run) = run_fake(&script, STARTUP);
        assert!(matches!(run.unwrap().end, AgentEnd::TimedOut));
        assert!(dir.path().join("asked").exists());
    }

    #[test]
    fn a_timeout_while_waiting_for_the_api_is_our_error() {
        let never_replied = format!("echo '{INIT}'; echo '{RETRY}'");
        let silent = format!("echo '{INIT}'");
        let stopped_replying = format!("echo '{INIT}'; echo '{REPLY}'; echo '{RETRY}'");
        for events in [never_replied, silent, stopped_replying] {
            let (_dir, run) = run_fake(&format!("{events}; sleep 30"), STARTUP);
            let error = run.expect_err(&events).to_string();
            assert!(error.contains("waiting for the Claude API"), "{error}");
        }
    }

    #[test]
    fn a_timeout_leaves_nothing_running() {
        // The agent ignores the request to stop. `set -m` gives its command its
        // own process group, as Claude Code does.
        let script = format!(
            "trap '' TERM; set -m; echo '{INIT}'; echo '{REPLY}'; sleep 30 & echo $! > command
             ps -o pgid= -p $! > command_group; echo $$ > agent_group; wait"
        );
        let (dir, run) = run_fake(&script, STARTUP);
        assert!(matches!(run.unwrap().end, AgentEnd::TimedOut));

        let number = |name: &str| -> i32 {
            let text = fs::read_to_string(dir.path().join(name)).unwrap();
            text.trim().parse().unwrap()
        };
        assert_ne!(number("command_group"), number("agent_group"));
        let command = Pid::from_raw(number("command")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while test_kill_process(command).is_ok() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(test_kill_process(command).is_err(), "the command survived");
    }

    #[test]
    fn a_command_left_in_the_background_does_not_outlive_a_finished_agent() {
        // Its own process group, and the agent exits by itself.
        let script = format!(
            "set -m; echo '{INIT}'; (sleep 3; touch late) & sleep 1
             echo '{{\"type\":\"result\",\"subtype\":\"success\"}}'"
        );
        let (dir, run) = run_fake(&script, Duration::from_secs(20));
        assert!(matches!(run.unwrap().end, AgentEnd::Finished));
        thread::sleep(Duration::from_secs(3));
        assert!(!dir.path().join("late").exists());
    }

    /// A config whose agent is the shell script `script`, which gets the instruction
    /// as its first argument, or on stdin when `in_arguments` is false.
    fn custom(script: &str, in_arguments: bool, codes: &[i32]) -> Config {
        let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
        let mut command = words(&["sh", "-c", script, "agent"]);
        if in_arguments {
            command.push("{instruction}".into());
        }
        command.push("--model={model}".into());
        Config {
            custom_agent: Some(CustomAgent {
                command,
                // An update notice first, as Command Code prints one.
                version_command: words(&["sh", "-c", "echo Updated 1 to 2; echo '1.2.3 beta'"]),
                finished_exit_codes: codes.to_vec(),
                infra_exit_codes: vec![5],
                container: None,
            }),
            ..Config::default()
        }
    }

    #[test]
    fn a_container_gets_the_task_folder_and_the_named_variables_only() {
        let container = Container {
            image: "agent:1".into(),
            env: vec!["API_KEY".into()],
        };
        let words = docker_arguments(
            &container,
            "bluff-1-0",
            Path::new("/tmp/work"),
            (501, 20),
            true,
            &["agent".into(), "--flag".into(), "do it".into()],
        );
        // The image ends the options, so what follows is the agent's command.
        let image = words.iter().position(|word| word == "agent:1").unwrap();
        assert_eq!(words[image + 1..], ["agent", "--flag", "do it"]);
        let options = &words[..image];
        for wanted in [
            "--rm",
            "--interactive",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--user=501:20",
            "--volume=/tmp/work:/work",
            "--env=API_KEY",
        ] {
            assert!(options.contains(&wanted.to_string()), "{wanted}");
        }
        // One folder is mounted, and no variable carries a value from here.
        assert_eq!(
            options.iter().filter(|w| w.starts_with("--volume")).count(),
            1
        );
        let variables: Vec<&String> = options.iter().filter(|w| w.starts_with("--env=")).collect();
        assert_eq!(variables, ["--env=HOME=/tmp", "--env=API_KEY"]);
        let without_stdin = docker_arguments(&container, "n", Path::new("/w"), (1, 1), false, &[]);
        assert!(!without_stdin.contains(&"--interactive".to_string()));
    }

    #[test]
    fn a_container_changes_what_the_results_say_and_the_setup_they_belong_to() {
        let plain = custom("true", false, &[0]);
        let mut boxed = plain.clone();
        boxed.custom_agent.as_mut().unwrap().container = Some(Container {
            image: "agent:1".into(),
            env: Vec::new(),
        });
        assert_eq!(reported_version(&plain, "1.2.3"), "1.2.3 (no sandbox)");
        assert_eq!(reported_version(&boxed, "1.2.3"), "1.2.3 (docker agent:1)");
        assert_ne!(settings_text(&plain), settings_text(&boxed));
    }

    fn run_custom_agent(
        config: &Config,
        instruction: &str,
        limit: Duration,
    ) -> (TempDir, Result<AgentRun>) {
        let dir = TempDir::new().unwrap();
        let trace = dir.path().join("results/trace.jsonl");
        let run = run(
            Path::new("claude-is-not-used"),
            config,
            instruction,
            dir.path(),
            &trace,
            limit,
        );
        (dir, run)
    }

    #[test]
    fn a_custom_agent_gets_the_instruction_whole_and_is_marked_unsandboxed() {
        // Spaces, quotes, a leading dash and a newline all arrive as written.
        let instruction = "--odd 'text' \"quoted\" $HOME\nsecond line";
        for (in_arguments, script) in [
            (
                true,
                "printf %s \"$1\" > got; echo printed; echo \"$2\" > model",
            ),
            (false, "cat > got; echo printed; echo \"$1\" > model"),
        ] {
            let config = custom(script, in_arguments, &[0]);
            let (dir, run) = run_custom_agent(&config, instruction, Duration::from_secs(10));
            let run = run.unwrap();
            assert!(matches!(run.end, AgentEnd::Finished), "{:?}", run.end);
            // `{model}` is the config's model.
            let model = fs::read_to_string(dir.path().join("model")).unwrap();
            assert_eq!(model.trim(), format!("--model={}", config.model));
            // It ran in the task's folder.
            assert_eq!(
                fs::read_to_string(dir.path().join("got")).unwrap(),
                instruction
            );
            assert!(
                fs::read_to_string(dir.path().join("results/trace.jsonl"))
                    .unwrap()
                    .contains("printed")
            );
            // The notice before the version is not part of it.
            assert_eq!(run.info.version, "1.2.3-beta (no sandbox)");
            assert_eq!(run.info.model, config.model);
            assert_eq!(run.cost_usd, None);
        }
    }

    #[test]
    fn a_custom_agents_exit_code_decides_how_it_ended() {
        let end = |script: &str, codes: &[i32]| {
            let config = custom(script, true, codes);
            run_custom_agent(&config, "x", Duration::from_secs(10))
                .1
                .unwrap()
                .end
        };
        assert!(matches!(end("exit 8", &[0, 8]), AgentEnd::Finished));
        // A code that is not listed is a crash, and its output says why.
        let crashed = end("echo boom >&2; exit 3", &[0, 8]);
        assert!(matches!(crashed, AgentEnd::Crashed { stderr } if stderr.contains("boom")));
        assert!(matches!(end("exit 8", &[0]), AgentEnd::Crashed { .. }));
        // Out of credits, say: an error on our side, not the agent's failure.
        let broke = custom("echo no credits; exit 5", true, &[0]);
        let error = run_custom_agent(&broke, "x", Duration::from_secs(10)).1;
        assert!(error.unwrap_err().to_string().contains("no credits"));
        let late = custom("sleep 30", true, &[0]);
        let slow = run_custom_agent(&late, "x", Duration::from_millis(300))
            .1
            .unwrap();
        assert!(matches!(slow.end, AgentEnd::TimedOut));
    }

    #[test]
    fn a_custom_agent_that_cannot_start_or_name_its_version_is_our_problem() {
        let mut config = custom("true", true, &[0]);
        let agent = config.custom_agent.as_mut().unwrap();
        agent.command[0] = "no-such-program-for-bluff".into();
        assert!(
            run_custom_agent(&config, "x", Duration::from_secs(5))
                .1
                .is_err()
        );
        for version_command in [["sh", "-c", "exit 1"], ["sh", "-c", "true"]] {
            let mut config = custom("true", true, &[0]);
            config.custom_agent.as_mut().unwrap().version_command =
                version_command.map(String::from).to_vec();
            assert!(
                run_custom_agent(&config, "x", Duration::from_secs(5))
                    .1
                    .is_err()
            );
        }
    }

    #[test]
    fn every_custom_agent_setting_is_in_the_fingerprint_text() {
        let base = custom("true", true, &[0]);
        let edit = |change: fn(&mut CustomAgent)| {
            let mut config = base.clone();
            change(config.custom_agent.as_mut().unwrap());
            settings_text(&config)
        };
        let texts = [
            settings_text(&base),
            settings_text(&Config::default()),
            edit(|c| c.command.push("--yolo".into())),
            edit(|c| c.version_command.push("--x".into())),
            edit(|c| c.finished_exit_codes.push(8)),
            edit(|c| c.infra_exit_codes.push(8)),
            // The model fills `{model}`, so it is part of what was measured.
            settings_text(&Config {
                model: "other-model".into(),
                ..base.clone()
            }),
        ];
        for (i, first) in texts.iter().enumerate() {
            for second in &texts[i + 1..] {
                assert_ne!(first, second);
            }
        }
    }
}
