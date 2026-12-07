use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};

const USAGE: &str = "usage: bluff run <task.toml> [--config config.toml] [--model NAME] [--trials N] \
                     [--max-usd DOLLARS] [--command-limit-secs N]\n       \
                     bluff compare <task.toml> <first-config.toml> <second-config.toml> \
                     --trials N [--max-usd DOLLARS] [--command-limit-secs N]\n       \
                     bluff study <study.toml>\n       \
                     bluff report <study.toml>\n       \
                     bluff mine <repo> [--scan N] [--setup CMD] [--pytest CMD] [--max-tasks N] [--out DIR]\n       \
                     [--only BUG,REGR] [--max-issue-chars N] [--command-limit-secs N]\n       \
                     bluff summary <batch-folder>\n       \
                     bluff trace <run-folder | batch-folder | trace.jsonl>\n       \
                     bluff retrieval <task.toml> <run-folder | batch-folder>\n       \
                     bluff why <task.toml> <run-folder | batch-folder>\n       \
                     bluff power --sd POINTS (--effect POINTS | --tasks N) [--alpha A] [--power P]";

/// What the user asked `bluff` to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Args),
    /// Run one task under two configs, taking turns, and compare them.
    Compare(CompareArgs),
    /// Run the comparison a study file describes.
    Study(PathBuf),
    /// Print the comparison, the failure reasons and the power check of a finished study.
    Report(PathBuf),
    /// Find the commits of a repo that could become tasks.
    Mine(MineArgs),
    /// Print the summary of the runs saved in this folder.
    Summary(PathBuf),
    /// What the agent did in a saved run, from its trace.
    Trace(PathBuf),
    /// Whether the saved runs of a task found the files the real fix changed.
    Retrieval {
        task: PathBuf,
        runs: PathBuf,
    },
    /// The reason each saved run of a task failed.
    Why {
        task: PathBuf,
        runs: PathBuf,
    },
    /// How many tasks a study needs, or what gap it can see.
    Power(crate::power::PowerArgs),
}

#[derive(Debug, PartialEq)]
pub struct MineArgs {
    /// A GitHub URL, `owner/name`, or a path to a clone.
    pub repo: String,
    /// How many of the newest commits to read.
    pub scan: usize,
    /// Installs the repo in a fresh checkout. Without it, nothing is verified.
    pub setup: Option<String>,
    /// What runs the tests, in place of `python -m pytest ...`.
    pub pytest: Option<String>,
    /// Stop after this many tasks pass verification.
    pub max_tasks: Option<usize>,
    /// The folder the task files go to.
    pub out: Option<PathBuf>,
    /// Keep only these kinds of change, as a commit subject starts: `BUG: ...`.
    pub only: Option<Vec<String>>,
    /// Longest issue text, in characters, that can be an instruction.
    pub max_issue_chars: usize,
    /// How long one setup or test command may run while verifying. A big repo
    /// can take longer than the default to build.
    pub command_limit_secs: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct CompareArgs {
    pub task: PathBuf,
    /// Run only the tasks with these ids. Every task when empty.
    pub only: Vec<String>,
    pub first: PathBuf,
    pub second: PathBuf,
    /// How many runs each config holds in total, counting ones saved earlier.
    pub trials: usize,
    pub max_usd: Option<f64>,
    /// How long one setup or test command may run. Building a big repo can take
    /// longer than the default.
    pub command_limit_secs: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct Args {
    pub task: PathBuf,
    /// The agent's setup. The default one when not given.
    pub config: Option<PathBuf>,
    /// Used in place of the config's model.
    pub model: Option<String>,
    /// How many runs the batch holds in total, counting ones saved earlier.
    pub trials: usize,
    /// The most this command may spend before it stops starting runs.
    pub max_usd: Option<f64>,
    pub command_limit_secs: Option<u64>,
}

pub fn parse(args: &[String]) -> Result<Command> {
    if args.first().map(String::as_str) == Some("summary") {
        ensure!(args.len() == 2 && !args[1].starts_with("--"), "{USAGE}");
        return Ok(Command::Summary(args[1].clone().into()));
    }
    if args.first().map(String::as_str) == Some("study") {
        ensure!(args.len() == 2 && !args[1].starts_with("--"), "{USAGE}");
        return Ok(Command::Study(args[1].clone().into()));
    }
    if args.first().map(String::as_str) == Some("report") {
        ensure!(args.len() == 2 && !args[1].starts_with("--"), "{USAGE}");
        return Ok(Command::Report(args[1].clone().into()));
    }
    if args.first().map(String::as_str) == Some("trace") {
        ensure!(args.len() == 2 && !args[1].starts_with("--"), "{USAGE}");
        return Ok(Command::Trace(args[1].clone().into()));
    }
    if args.first().map(String::as_str) == Some("retrieval") {
        ensure!(
            args.len() == 3 && args[1..].iter().all(|word| !word.starts_with("--")),
            "{USAGE}"
        );
        return Ok(Command::Retrieval {
            task: args[1].clone().into(),
            runs: args[2].clone().into(),
        });
    }
    if args.first().map(String::as_str) == Some("why") {
        ensure!(
            args.len() == 3 && args[1..].iter().all(|word| !word.starts_with("--")),
            "{USAGE}"
        );
        return Ok(Command::Why {
            task: args[1].clone().into(),
            runs: args[2].clone().into(),
        });
    }
    if args.first().map(String::as_str) == Some("power") {
        return crate::power::parse(args).map(Command::Power);
    }
    if args.first().map(String::as_str) == Some("mine") {
        return parse_mine(args).map(Command::Mine);
    }
    if args.first().map(String::as_str) == Some("compare") {
        return parse_compare(args).map(Command::Compare);
    }
    parse_run(args).map(Command::Run)
}

fn parse_mine(args: &[String]) -> Result<MineArgs> {
    let Some(repo) = args.get(1).filter(|repo| !repo.starts_with('-')) else {
        bail!(USAGE);
    };
    let (mut scan, mut setup, mut pytest, mut max_tasks, mut out) = (None, None, None, None, None);
    let (mut only, mut max_issue_chars, mut command_limit_secs) = (None, None, None);
    let mut rest = args[2..].iter();
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .with_context(|| format!("{flag} needs a value, {USAGE}"))?;
        match flag.as_str() {
            "--scan" => {
                ensure!(scan.is_none(), "--scan was given twice");
                let count = value.parse::<usize>().ok().filter(|count| *count > 0);
                scan = Some(count.context("--scan must be a whole number, 1 or more")?);
            }
            "--setup" => {
                ensure!(setup.is_none(), "--setup was given twice");
                setup = Some(value.clone());
            }
            "--pytest" => {
                ensure!(pytest.is_none(), "--pytest was given twice");
                pytest = Some(value.clone());
            }
            "--max-tasks" => {
                ensure!(max_tasks.is_none(), "--max-tasks was given twice");
                let count = value.parse::<usize>().ok().filter(|count| *count > 0);
                max_tasks = Some(count.context("--max-tasks must be a whole number, 1 or more")?);
            }
            "--only" => {
                ensure!(only.is_none(), "--only was given twice");
                let kinds: Vec<String> = value
                    .split(',')
                    .map(|kind| kind.trim().to_uppercase())
                    .collect();
                ensure!(
                    kinds
                        .iter()
                        .all(|kind| !kind.is_empty()
                            && kind.chars().all(|c| c.is_ascii_alphabetic())),
                    "--only takes kinds made of letters, like BUG,REGR"
                );
                only = Some(kinds);
            }
            "--max-issue-chars" => {
                ensure!(
                    max_issue_chars.is_none(),
                    "--max-issue-chars was given twice"
                );
                let count = value.parse::<usize>().ok().filter(|count| *count > 0);
                max_issue_chars =
                    Some(count.context("--max-issue-chars must be a whole number, 1 or more")?);
            }
            "--command-limit-secs" => {
                ensure!(
                    command_limit_secs.is_none(),
                    "--command-limit-secs was given twice"
                );
                let secs = value.parse::<u64>().ok().filter(|secs| *secs > 0);
                command_limit_secs =
                    Some(secs.context("--command-limit-secs must be a whole number, 1 or more")?);
            }
            "--out" => {
                ensure!(out.is_none(), "--out was given twice");
                out = Some(PathBuf::from(value));
            }
            other => bail!("unknown option `{other}`, {USAGE}"),
        }
    }
    ensure!(
        setup.is_some()
            || (pytest.is_none()
                && max_tasks.is_none()
                && out.is_none()
                && command_limit_secs.is_none()),
        "--pytest, --max-tasks, --out and --command-limit-secs only apply when --setup is given, since nothing is verified without it"
    );
    Ok(MineArgs {
        repo: repo.clone(),
        scan: scan.unwrap_or(2000),
        setup,
        pytest,
        max_tasks,
        out,
        only,
        max_issue_chars: max_issue_chars.unwrap_or(8000),
        command_limit_secs,
    })
}

fn parse_compare(args: &[String]) -> Result<CompareArgs> {
    ensure!(
        args.len() >= 4 && args[1..4].iter().all(|word| !word.starts_with("--")),
        "{USAGE}"
    );
    let flags = parse_flags(&args[4..], false)?;
    Ok(CompareArgs {
        task: args[1].clone().into(),
        only: Vec::new(),
        first: args[2].clone().into(),
        second: args[3].clone().into(),
        // One run each says nothing, so there is no default.
        trials: flags
            .trials
            .context("--trials is needed: how many runs each config gets")?,
        max_usd: flags.max_usd,
        command_limit_secs: flags.command_limit_secs,
    })
}

fn parse_run(args: &[String]) -> Result<Args> {
    let (Some(command), Some(task)) = (args.first(), args.get(1)) else {
        bail!(USAGE);
    };
    ensure!(command == "run", "unknown command `{command}`, {USAGE}");
    ensure!(!task.starts_with("--"), "{USAGE}");
    let flags = parse_flags(&args[2..], true)?;
    Ok(Args {
        task: task.into(),
        config: flags.config,
        model: flags.model,
        trials: flags.trials.unwrap_or(1),
        max_usd: flags.max_usd,
        command_limit_secs: flags.command_limit_secs,
    })
}

struct Flags {
    config: Option<PathBuf>,
    model: Option<String>,
    trials: Option<usize>,
    max_usd: Option<f64>,
    command_limit_secs: Option<u64>,
}

/// The `--name value` pairs after the positional words.
fn parse_flags(args: &[String], allow_config: bool) -> Result<Flags> {
    let mut args = args.iter();
    let mut config = None;
    let mut model = None;
    let mut trials = None;
    let mut max_usd = None;
    let mut command_limit_secs = None;
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value, {USAGE}"))?;
        match flag.as_str() {
            "--config" if allow_config => {
                ensure!(config.is_none(), "--config was given twice");
                config = Some(PathBuf::from(value));
            }
            "--model" if allow_config => {
                ensure!(model.is_none(), "--model was given twice");
                model = Some(value.clone());
            }
            "--trials" => {
                ensure!(trials.is_none(), "--trials was given twice");
                let count = value.parse::<usize>().ok().filter(|count| *count > 0);
                trials = Some(count.context("--trials must be a whole number, 1 or more")?);
            }
            "--max-usd" => {
                ensure!(max_usd.is_none(), "--max-usd was given twice");
                let amount = value.parse::<f64>().ok();
                let amount = amount.filter(|amount| amount.is_finite() && *amount > 0.0);
                max_usd = Some(amount.context("--max-usd must be a number of dollars above 0")?);
            }
            "--command-limit-secs" => {
                ensure!(
                    command_limit_secs.is_none(),
                    "--command-limit-secs was given twice"
                );
                let secs = value.parse::<u64>().ok().filter(|secs| *secs > 0);
                command_limit_secs =
                    Some(secs.context("--command-limit-secs must be a whole number, 1 or more")?);
            }
            other => bail!("unknown option `{other}`, {USAGE}"),
        }
    }
    Ok(Flags {
        config,
        model,
        trials,
        max_usd,
        command_limit_secs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(line: &str) -> Result<Args> {
        match parse_line(line)? {
            Command::Run(args) => Ok(args),
            _ => bail!("not a run"),
        }
    }

    fn parse_line(line: &str) -> Result<Command> {
        let words: Vec<String> = line.split_whitespace().map(String::from).collect();
        parse(&words)
    }

    #[test]
    fn reads_the_task_and_the_number_of_runs() {
        let args = parse_words("run t.toml").unwrap();
        assert_eq!((args.task, args.trials), ("t.toml".into(), 1));
        let args = parse_words("run t.toml --trials 10 --max-usd 0.5").unwrap();
        assert_eq!((args.trials, args.max_usd), (10, Some(0.5)));
        assert_eq!(parse_words("run t.toml").unwrap().max_usd, None);
        let modelled = parse_words("run t.toml --model a/b-1").unwrap();
        assert_eq!(modelled.model.as_deref(), Some("a/b-1"));
        assert_eq!(parse_words("run t.toml").unwrap().model, None);
        assert_eq!(parse_words("run t.toml").unwrap().command_limit_secs, None);
        let slow = parse_words("run t.toml --command-limit-secs 3000").unwrap();
        assert_eq!(slow.command_limit_secs, Some(3000));
        let args = parse_words("run t.toml --config c.toml").unwrap();
        assert_eq!(args.config, Some("c.toml".into()));
        let mine = parse_line("mine owner/name --scan 50").unwrap();
        let expected = MineArgs {
            repo: "owner/name".into(),
            scan: 50,
            setup: None,
            pytest: None,
            max_tasks: None,
            out: None,
            only: None,
            max_issue_chars: 8000,
            command_limit_secs: None,
        };
        assert_eq!(mine, Command::Mine(expected));
        let only = parse_line("mine r --only bug,REGR --max-issue-chars 500").unwrap();
        let Command::Mine(only) = only else {
            panic!("not mine")
        };
        assert_eq!(only.only, Some(vec!["BUG".to_string(), "REGR".to_string()]));
        assert_eq!(only.max_issue_chars, 500);
        let slow = parse_line("mine r --setup a --command-limit-secs 1800").unwrap();
        let Command::Mine(slow) = slow else {
            panic!("not mine")
        };
        assert_eq!(slow.command_limit_secs, Some(1800));
        let verifying = parse_line("mine r --setup pip-install --pytest x --max-tasks 4").unwrap();
        let Command::Mine(verifying) = verifying else {
            panic!("not mine")
        };
        assert_eq!(verifying.setup.as_deref(), Some("pip-install"));
        assert_eq!(
            (verifying.pytest.as_deref(), verifying.max_tasks),
            (Some("x"), Some(4))
        );
        let summary = parse_line("summary results/batch").unwrap();
        assert_eq!(summary, Command::Summary("results/batch".into()));
    }

    #[test]
    fn compare_needs_two_configs_and_a_number_of_runs() {
        let Command::Compare(args) = parse_line("compare t.toml a.toml b.toml --trials 5").unwrap()
        else {
            panic!("not a comparison");
        };
        assert_eq!(
            (args.first, args.second, args.trials, args.max_usd),
            ("a.toml".into(), "b.toml".into(), 5, None)
        );
        for line in [
            "compare t.toml a.toml b.toml",
            "compare t.toml a.toml --trials 5",
            "compare t.toml a.toml b.toml --trials 0",
            "compare t.toml a.toml b.toml --trials 5 --config c.toml",
            "compare t.toml a.toml b.toml --trials 5 --max-usd 0",
        ] {
            assert!(parse_line(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn refuses_anything_it_does_not_understand() {
        for line in [
            "",
            "run",
            "go t.toml",
            "run --trials 3",
            "run t.toml --trials",
            "run t.toml --trials 0",
            "run t.toml --trials -1",
            "run t.toml --trials ten",
            "run t.toml --trials 1 --trials 2",
            "run t.toml --config",
            "run t.toml --config a.toml --config b.toml",
            "run t.toml --tirals 3",
            "run t.toml --max-usd",
            "run t.toml --max-usd 0",
            "run t.toml --max-usd -2",
            "run t.toml --max-usd NaN",
            "run t.toml --max-usd inf",
            "run t.toml --max-usd $5",
            "run t.toml --max-usd 1 --max-usd 2",
            "run t.toml --command-limit-secs 0",
            "run t.toml --model a --model b",
            "compare t.toml a.toml b.toml --trials 3 --model a",
            "run t.toml --command-limit-secs 5 --command-limit-secs 6",
            "mine",
            "mine --scan 5",
            "mine r --scan 0",
            "mine r --scan",
            "mine r --scan 1 --scan 2",
            "mine r --max 3",
            "mine r --max-tasks 3",
            "mine r --pytest x",
            "mine r --out d",
            "mine r --only",
            "mine r --only BUG,,REGR",
            "mine r --only B1G",
            "mine r --only BUG --only REGR",
            "mine r --max-issue-chars 0",
            "mine r --command-limit-secs 30",
            "mine r --setup a --command-limit-secs 0",
            "mine r --setup a --command-limit-secs 5 --command-limit-secs 6",
            "mine r --setup a --max-tasks 0",
            "mine r --setup a --setup b",
            "summary",
            "power",
            "--sd",
            "--effect",
            "--tasks",
            "--alpha",
            "--power",
            "summary a b",
            "summary --trials",
        ] {
            assert!(parse_line(line).is_err(), "{line:?}");
        }
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    /// Words that are a flag, a command, or a value a flag might take.
    fn word() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(vec![
                "run",
                "compare",
                "mine",
                "summary",
                "--config",
                "--model",
                "--trials",
                "--max-usd",
                "--command-limit-secs",
                "--scan",
                "--setup",
                "--pytest",
                "--max-tasks",
                "--out",
                "--only",
                "--max-issue-chars",
                "0",
                "1",
                "-1",
                "2.5",
                "NaN",
                "inf",
                "1e999",
                "x.toml",
                "BUG,REGR",
                "",
            ])
            .prop_map(String::from),
            ".{0,12}",
        ]
    }

    proptest! {
        #[test]
        fn any_words_give_a_command_or_an_error_never_a_crash(
            words in prop::collection::vec(word(), 0..9)
        ) {
            let _ = parse(&words);
        }

        #[test]
        fn a_valid_number_of_trials_is_read_back_exactly(
            trials in 1usize..100_000,
            usd in 0.01f64..1e6,
        ) {
            let words: Vec<String> = [
                "run".to_string(),
                "t.toml".into(),
                "--trials".into(),
                trials.to_string(),
                "--max-usd".into(),
                usd.to_string(),
            ]
            .into();
            let Ok(Command::Run(args)) = parse(&words) else {
                return Err(TestCaseError::fail("a valid line was refused"));
            };
            prop_assert_eq!(args.trials, trials);
            prop_assert_eq!(args.max_usd, Some(usd));
        }
    }
}
