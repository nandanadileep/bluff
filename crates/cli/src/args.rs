use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};

const USAGE: &str = "usage: bluff run <task.toml> [--trials N]";

#[derive(Debug, PartialEq)]
pub struct Args {
    pub task: PathBuf,
    /// How many runs the batch holds in total, counting ones saved earlier.
    pub trials: usize,
}

pub fn parse(args: &[String]) -> Result<Args> {
    let mut args = args.iter();
    let (Some(command), Some(task)) = (args.next(), args.next()) else {
        bail!(USAGE);
    };
    ensure!(command == "run", "unknown command `{command}`, {USAGE}");
    ensure!(!task.starts_with("--"), "{USAGE}");

    let mut trials = None;
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value, {USAGE}"))?;
        match flag.as_str() {
            "--trials" => {
                ensure!(trials.is_none(), "--trials was given twice");
                let count = value.parse::<usize>().ok().filter(|count| *count > 0);
                trials = Some(count.context("--trials must be a whole number, 1 or more")?);
            }
            other => bail!("unknown option `{other}`, {USAGE}"),
        }
    }
    Ok(Args {
        task: task.into(),
        trials: trials.unwrap_or(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(line: &str) -> Result<Args> {
        let words: Vec<String> = line.split_whitespace().map(String::from).collect();
        parse(&words)
    }

    #[test]
    fn reads_the_task_and_the_number_of_runs() {
        let args = parse_words("run t.toml").unwrap();
        assert_eq!((args.task, args.trials), ("t.toml".into(), 1));
        let args = parse_words("run t.toml --trials 10").unwrap();
        assert_eq!(args.trials, 10);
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
            "run t.toml --tirals 3",
        ] {
            assert!(parse_words(line).is_err(), "{line:?}");
        }
    }
}
