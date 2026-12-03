use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};

const USAGE: &str = "usage: bluff run <task.toml> [--config config.toml] [--trials N] \
                     [--max-usd DOLLARS]\n       \
                     bluff summary <batch-folder>";

/// What the user asked `bluff` to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Args),
    /// Print the summary of the runs saved in this folder.
    Summary(PathBuf),
}

#[derive(Debug, PartialEq)]
pub struct Args {
    pub task: PathBuf,
    /// The agent's setup. The default one when not given.
    pub config: Option<PathBuf>,
    /// How many runs the batch holds in total, counting ones saved earlier.
    pub trials: usize,
    /// The most this command may spend before it stops starting runs.
    pub max_usd: Option<f64>,
}

pub fn parse(args: &[String]) -> Result<Command> {
    if args.first().map(String::as_str) == Some("summary") {
        ensure!(args.len() == 2 && !args[1].starts_with("--"), "{USAGE}");
        return Ok(Command::Summary(args[1].clone().into()));
    }
    parse_run(args).map(Command::Run)
}

fn parse_run(args: &[String]) -> Result<Args> {
    let mut args = args.iter();
    let (Some(command), Some(task)) = (args.next(), args.next()) else {
        bail!(USAGE);
    };
    ensure!(command == "run", "unknown command `{command}`, {USAGE}");
    ensure!(!task.starts_with("--"), "{USAGE}");

    let mut config = None;
    let mut trials = None;
    let mut max_usd = None;
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value, {USAGE}"))?;
        match flag.as_str() {
            "--config" => {
                ensure!(config.is_none(), "--config was given twice");
                config = Some(PathBuf::from(value));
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
            other => bail!("unknown option `{other}`, {USAGE}"),
        }
    }
    Ok(Args {
        task: task.into(),
        config,
        trials: trials.unwrap_or(1),
        max_usd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(line: &str) -> Result<Args> {
        match parse_line(line)? {
            Command::Run(args) => Ok(args),
            Command::Summary(_) => bail!("not a run"),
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
        let args = parse_words("run t.toml --config c.toml").unwrap();
        assert_eq!(args.config, Some("c.toml".into()));
        let summary = parse_line("summary results/batch").unwrap();
        assert_eq!(summary, Command::Summary("results/batch".into()));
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
            "summary",
            "summary a b",
            "summary --trials",
        ] {
            assert!(parse_line(line).is_err(), "{line:?}");
        }
    }
}
