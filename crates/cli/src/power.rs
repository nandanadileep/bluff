//! `bluff power`: how many tasks a study needs, or how small a gap it can see,
//! given the spread between tasks that a pilot showed.
//!
//! Every number on the command line is in percentage points, as `bluff compare`
//! prints them, so `--sd 30` is a spread of 30 points.

use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use evalstats::{detectable_effect, paired_power, tasks_needed};

pub const USAGE: &str = "bluff power --sd POINTS (--effect POINTS | --tasks N | both) \
                         [--alpha 0.05] [--power 0.8]";

/// Below this many tasks the intervals cover the truth less often than they
/// promise, whatever the power says.
const FEWEST_TASKS: u64 = 10;

#[derive(Debug, PartialEq)]
pub struct PowerArgs {
    /// The spread of per-task differences, as a fraction (0.3 is 30 points).
    pub sd: f64,
    /// The difference to find, as a fraction.
    pub effect: Option<f64>,
    pub tasks: Option<u64>,
    pub alpha: f64,
    pub power: f64,
}

pub fn parse(args: &[String]) -> Result<PowerArgs> {
    let (mut sd, mut effect, mut tasks) = (None, None, None);
    let (mut alpha, mut power) = (None, None);
    let mut rest = args.iter().skip(1);
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .with_context(|| format!("{flag} needs a value, {USAGE}"))?;
        let slot = match flag.as_str() {
            "--sd" => &mut sd,
            "--effect" => &mut effect,
            "--alpha" => &mut alpha,
            "--power" => &mut power,
            "--tasks" => {
                ensure!(tasks.is_none(), "--tasks was given twice");
                let count = value.parse::<u64>().ok().filter(|count| *count > 0);
                tasks = Some(count.context("--tasks must be a whole number, 1 or more")?);
                continue;
            }
            _ => bail!("unknown option {flag}, {USAGE}"),
        };
        ensure!(slot.is_none(), "{flag} was given twice");
        let number = value
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n > 0.0);
        *slot = Some(number.with_context(|| format!("{flag} must be a number above 0"))?);
    }
    let sd = sd.with_context(|| format!("--sd is needed, {USAGE}"))?;
    ensure!(
        effect.is_some() || tasks.is_some(),
        "give --effect, --tasks or both, {USAGE}"
    );
    let (alpha, power) = (alpha.unwrap_or(0.05), power.unwrap_or(0.8));
    ensure!(
        effect.is_none_or(|points| points <= 100.0),
        "--effect is in percentage points, so it cannot be over 100"
    );
    ensure!(alpha < 1.0, "--alpha must be between 0 and 1, like 0.05");
    ensure!(power < 1.0, "--power must be between 0 and 1, like 0.8");
    Ok(PowerArgs {
        sd: sd / 100.0,
        effect: effect.map(|points| points / 100.0),
        tasks,
        alpha,
        power,
    })
}

pub fn run(args: &PowerArgs) -> Result<ExitCode> {
    print!("{}", render(args));
    Ok(ExitCode::SUCCESS)
}

pub fn render(args: &PowerArgs) -> String {
    let PowerArgs {
        sd,
        effect,
        tasks,
        alpha,
        power,
    } = *args;
    let points = |fraction: f64| format!("{:.1} percentage points", 100.0 * fraction);
    let mut lines = vec![format!(
        "spread of per-task differences {}, two-sided test at {alpha}",
        points(sd)
    )];
    match (effect, tasks) {
        (Some(effect), Some(tasks)) => {
            let reached = paired_power(tasks, effect, sd, alpha).unwrap_or(f64::NAN);
            lines.push(format!(
                "{tasks} tasks find a difference of {} with probability {:.0}%",
                points(effect),
                100.0 * reached
            ));
        }
        (Some(effect), None) => match tasks_needed(effect, sd, alpha, power) {
            Some(needed) => {
                lines.push(format!(
                    "to find a difference of {} with probability {:.0}%: {needed} task{}",
                    points(effect),
                    100.0 * power,
                    if needed == 1 { "" } else { "s" }
                ));
                if needed < FEWEST_TASKS {
                    lines.push(format!(
                        "under {FEWEST_TASKS} tasks the intervals cover the truth less often \
                         than they promise, so plan for more"
                    ));
                }
            }
            None => lines.push(format!(
                "a difference of {} needs over a million tasks: too small to plan for",
                points(effect)
            )),
        },
        (None, Some(tasks)) => {
            let smallest = detectable_effect(tasks, sd, alpha, power).unwrap_or(f64::NAN);
            lines.push(if smallest > 1.0 {
                format!(
                    "{tasks} tasks are too few to find any difference with probability {:.0}%: \
                     even a gap of 100 points would be missed more often",
                    100.0 * power
                )
            } else {
                format!(
                    "{tasks} tasks find a difference of {} or more with probability {:.0}%",
                    points(smallest),
                    100.0 * power
                )
            });
        }
        (None, None) => unreachable!("parse needs --effect or --tasks"),
    }
    lines.push(
        "normal approximation: a little optimistic under about 30 tasks, and only as good as \
         the pilot's spread"
            .into(),
    );
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Result<PowerArgs> {
        let words: Vec<String> = line.split_whitespace().map(String::from).collect();
        parse(&words)
    }

    #[test]
    fn needs_a_spread_and_something_to_solve_for() {
        assert!(args("power --effect 10").is_err());
        assert!(args("power --sd 30").is_err());
        assert!(args("power --sd 30 --effect 10 --effect 20").is_err());
        assert!(args("power --sd 30 --effect 10 --bogus 1").is_err());
        assert!(args("power --sd 0 --effect 10").is_err());
        assert!(args("power --sd 30 --effect 10 --alpha 1").is_err());
        assert!(args("power --sd 30 --tasks 0").is_err());
        assert!(args("power --sd 30 --effect 101").is_err());
    }

    #[test]
    fn prints_the_three_answers_in_percentage_points() {
        let needed = render(&args("power --sd 100 --effect 50").unwrap());
        assert!(needed.contains(": 32 tasks"), "{needed}");
        let smallest = render(&args("power --sd 100 --tasks 32").unwrap());
        assert!(
            smallest.contains("or more with probability 80%"),
            "{smallest}"
        );
        // No two pass rates are more than 100 points apart.
        let hopeless = render(&args("power --sd 60 --tasks 2").unwrap());
        assert!(hopeless.contains("too few to find any"), "{hopeless}");
        let reached = render(&args("power --sd 100 --effect 50 --tasks 32").unwrap());
        assert!(reached.contains("with probability 8"), "{reached}");
    }
}
