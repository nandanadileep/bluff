//! Measures how often each interval for the mean pass rate over tasks contains
//! the true value, on made-up agents where the truth is known.
//!
//! Run from the repo root, in release mode because it makes billions of draws:
//!
//!     cargo run --release -p evalstats --example coverage [replications]
//!
//! Each replication builds a suite of `tasks` tasks, run `runs` times each. A
//! task's true pass rate is drawn from a Beta(a, b) distribution, so tasks differ
//! in difficulty, and each run passes with that rate. The true value is the mean
//! of that distribution, a / (a + b), which is what a suite of tasks is a sample
//! of. A 95% interval should contain it in about 95% of replications.
//!
//! A last table compares two configs that are really identical, and counts how
//! often `compare_tasks` would make them look different.

// A one-off experiment that may panic on bad input; it is not part of the library.
#![allow(clippy::expect_used)]

use evalstats::{TaskBootstrap, compare_tasks, task_bootstrap};
use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use statrs::distribution::{Beta, ContinuousCDF, StudentsT};

const LEVEL: f64 = 0.95;
const RESAMPLES: usize = 1000;

struct Scenario {
    name: &'static str,
    a: f64,
    b: f64,
}

/// What each interval did over all replications of one design.
#[derive(Default, Clone, Copy)]
struct Tally {
    covered: usize,
    given: usize,
}

impl Tally {
    fn record(&mut self, interval: Option<(f64, f64)>, truth: f64) {
        if let Some((low, high)) = interval {
            self.given += 1;
            self.covered += usize::from(low <= truth && truth <= high);
        }
    }

    fn show(&self, replications: usize) -> String {
        let coverage = 100.0 * self.covered as f64 / self.given.max(1) as f64;
        let none = 100.0 * (replications - self.given) as f64 / replications as f64;
        format!("{coverage:5.1}% ({none:4.1}% none)")
    }
}

fn main() {
    let replications: usize = std::env::args().nth(1).map_or(2000, |text| {
        text.parse().expect("replications must be a number")
    });
    let scenarios = [
        // Tasks are mostly very easy or very hard.
        Scenario {
            name: "tasks differ a lot (rate 50%, ICC 0.45)",
            a: 0.6,
            b: 0.6,
        },
        // Most tasks are easy.
        Scenario {
            name: "mostly easy tasks (rate 75%, ICC 0.20)",
            a: 3.0,
            b: 1.0,
        },
        // Tasks are almost alike, so runs are close to independent.
        Scenario {
            name: "tasks alike (rate 50%, ICC 0.02)",
            a: 20.0,
            b: 20.0,
        },
    ];
    println!("{replications} replications per row, {RESAMPLES} resamples, {LEVEL} intervals");
    println!("coverage of the true mean, and how often no interval could be given\n");
    for scenario in &scenarios {
        println!("{}", scenario.name);
        println!(
            "{:>5} {:>4}  {:>19} {:>19} {:>19} {:>19}",
            "tasks", "runs", "naive", "cluster", "two-stage", "t over tasks"
        );
        let truth = scenario.a / (scenario.a + scenario.b);
        let beta = Beta::new(scenario.a, scenario.b).expect("valid Beta");
        for tasks in [5, 10, 20, 40] {
            for runs in [3u64, 10] {
                let mut rng = ChaCha8Rng::seed_from_u64(1000 * tasks as u64 + runs);
                let mut tallies = [Tally::default(); 4];
                for replication in 0..replications {
                    let counts: Vec<(u64, u64)> = (0..tasks)
                        .map(|_| {
                            let rate = beta.inverse_cdf(rng.random_range(0.0..1.0));
                            run_task(&mut rng, rate, runs)
                        })
                        .collect();
                    let seed = replication as u64;
                    let bootstrap = |method| {
                        task_bootstrap(&counts, method, RESAMPLES, seed, LEVEL).map(|e| e.ci)
                    };
                    tallies[0].record(bootstrap(TaskBootstrap::Naive), truth);
                    tallies[1].record(bootstrap(TaskBootstrap::Cluster), truth);
                    tallies[2].record(bootstrap(TaskBootstrap::TwoStage), truth);
                    tallies[3].record(t_interval(&counts), truth);
                }
                println!(
                    "{tasks:>5} {runs:>4}  {} {} {} {}",
                    tallies[0].show(replications),
                    tallies[1].show(replications),
                    tallies[2].show(replications),
                    tallies[3].show(replications),
                );
            }
        }
        println!();
    }
    false_alarms(&scenarios, replications);
}

/// The `(passes, runs)` of a task whose true pass rate is `rate`.
fn run_task(rng: &mut ChaCha8Rng, rate: f64, runs: u64) -> (u64, u64) {
    let passes = (0..runs)
        .filter(|_| rng.random_range(0.0..1.0) < rate)
        .count() as u64;
    (passes, runs)
}

/// How often two configs with the same true rate on every task look different:
/// by the interval leaving out 0, by the p-value, and by both at once, which is
/// what the cli asks for before it calls a difference real.
fn false_alarms(scenarios: &[Scenario], replications: usize) {
    println!("two identical configs: how often they look different (5% or less is right)\n");
    for scenario in scenarios {
        println!("{}", scenario.name);
        println!(
            "{:>5} {:>4}  {:>21} {:>10} {:>6}",
            "tasks", "runs", "interval leaves out 0", "p <= 0.05", "both"
        );
        let beta = Beta::new(scenario.a, scenario.b).expect("valid Beta");
        for tasks in [5, 10, 20, 40] {
            for runs in [3u64, 10] {
                let mut rng = ChaCha8Rng::seed_from_u64(1000 * tasks as u64 + runs);
                let (mut by_interval, mut by_p_value, mut by_both) = (0, 0, 0);
                for replication in 0..replications {
                    let (first, second): (Vec<_>, Vec<_>) = (0..tasks)
                        .map(|_| {
                            let rate = beta.inverse_cdf(rng.random_range(0.0..1.0));
                            (
                                run_task(&mut rng, rate, runs),
                                run_task(&mut rng, rate, runs),
                            )
                        })
                        .unzip();
                    let seed = replication as u64;
                    // No comparison means no claim, so it is not a false alarm.
                    let Some(result) = compare_tasks(&first, &second, RESAMPLES, seed, LEVEL)
                    else {
                        continue;
                    };
                    let (low, high) = result.difference.ci;
                    let interval = low > 0.0 || high < 0.0;
                    let p_value = result.p_value <= 1.0 - LEVEL;
                    by_interval += usize::from(interval);
                    by_p_value += usize::from(p_value);
                    by_both += usize::from(interval && p_value);
                }
                let share = |count: usize| 100.0 * count as f64 / replications as f64;
                println!(
                    "{tasks:>5} {runs:>4}  {:>20.1}% {:>9.1}% {:>5.1}%",
                    share(by_interval),
                    share(by_p_value),
                    share(by_both)
                );
            }
        }
        println!();
    }
}

/// The classical interval: the mean of the task pass rates plus or minus a
/// Student t multiple of its standard error. `None` if the rates are all equal.
fn t_interval(counts: &[(u64, u64)]) -> Option<(f64, f64)> {
    let rates: Vec<f64> = counts
        .iter()
        .map(|&(passes, runs)| passes as f64 / runs as f64)
        .collect();
    let mean = evalstats::mean(&rates)?;
    let error = evalstats::standard_error(&rates)?;
    if error == 0.0 {
        return None;
    }
    let t = StudentsT::new(0.0, 1.0, (rates.len() - 1) as f64)
        .ok()?
        .inverse_cdf(1.0 - (1.0 - LEVEL) / 2.0);
    Some((mean - t * error, mean + t * error))
}
