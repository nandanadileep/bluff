//! Statistics for repeated agent runs: numbers in, statistics out.

// A library returns values; only the cli prints.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod power;
pub use power::{detectable_effect, paired_power, pilot_sd, tasks_needed};

use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use statrs::distribution::{ContinuousCDF, Discrete, Hypergeometric, Normal};
use statrs::function::beta::beta_reg;

/// A measured number, its confidence interval and how that was computed.
#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    pub point: f64,
    /// The low and high ends of the interval.
    pub ci: (f64, f64),
    /// The confidence level, such as 0.95.
    pub level: f64,
    pub method: &'static str,
}

/// The pass rate with its Clopper-Pearson ("exact") interval, which covers the
/// true rate at least as often as `level` says, even when every run passed.
///
/// It assumes the runs are independent and share one true pass rate.
///
/// `None` if there are no trials, more passes than trials, or `level` is not
/// strictly between 0 and 1.
pub fn clopper_pearson(passes: u64, trials: u64, level: f64) -> Option<Estimate> {
    if trials == 0 || passes > trials || !(level > 0.0 && level < 1.0) {
        return None;
    }
    // The chance of missing the true rate is split evenly between the two ends.
    let tail = (1.0 - level) / 2.0;
    let passed = passes as f64;
    let failed = (trials - passes) as f64;
    // Each end is a quantile of a beta distribution. With no passes the low end
    // is exactly 0, and with no fails the high end is exactly 1.
    let low = if passes == 0 {
        0.0
    } else {
        beta_quantile(passed, failed + 1.0, tail)
    };
    let high = if passes == trials {
        1.0
    } else {
        beta_quantile(passed + 1.0, failed, 1.0 - tail)
    };
    Some(Estimate {
        point: passed / trials as f64,
        ci: (low, high),
        level,
        method: "Clopper-Pearson",
    })
}

/// Two pass rates compared.
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    /// The second pass rate minus the first, with its interval.
    pub difference: Estimate,
    /// How surprising a gap this big would be if both groups of runs shared one
    /// true pass rate (Fisher's exact test, two-sided). A small value says the
    /// rates probably differ. It does not say by how much, and a large one does
    /// not say they are equal: with few runs it says only that nothing shows yet.
    pub p_value: f64,
}

/// Compares the pass rates of two independent groups of runs, each given as
/// `(passes, trials)`. The interval on the difference is Newcombe's, built from
/// the two Wilson intervals; it keeps its coverage with few runs and with
/// rates near 0 or 1, where the textbook formula does not.
///
/// It assumes the runs are independent and each group shares one true rate.
/// Use it for two configs on the same task. It is not a paired test.
///
/// `None` if a group has no trials, more passes than trials, or `level` is not
/// strictly between 0 and 1.
pub fn compare_pass_rates(first: (u64, u64), second: (u64, u64), level: f64) -> Option<Comparison> {
    let ((passes_1, trials_1), (passes_2, trials_2)) = (first, second);
    if trials_1 == 0
        || trials_2 == 0
        || passes_1 > trials_1
        || passes_2 > trials_2
        || !(level > 0.0 && level < 1.0)
    {
        return None;
    }
    let z = Normal::new(0.0, 1.0)
        .ok()?
        .inverse_cdf(1.0 - (1.0 - level) / 2.0);
    let (rate_1, low_1, high_1) = wilson(passes_1, trials_1, z);
    let (rate_2, low_2, high_2) = wilson(passes_2, trials_2, z);
    // Newcombe's hybrid score interval: the two Wilson ends combined as the
    // sides of a right triangle.
    let difference = rate_2 - rate_1;
    let low = difference - ((rate_2 - low_2).powi(2) + (high_1 - rate_1).powi(2)).sqrt();
    let high = difference + ((high_2 - rate_2).powi(2) + (rate_1 - low_1).powi(2)).sqrt();
    Some(Comparison {
        difference: Estimate {
            point: difference,
            ci: (low.max(-1.0), high.min(1.0)),
            level,
            method: "Newcombe",
        },
        p_value: fisher_exact(first, second),
    })
}

/// The rate with its Wilson score interval, for the normal quantile `z`.
fn wilson(passes: u64, trials: u64, z: f64) -> (f64, f64, f64) {
    let n = trials as f64;
    let rate = passes as f64 / n;
    let z2 = z * z;
    let scale = 1.0 + z2 / n;
    let center = (rate + z2 / (2.0 * n)) / scale;
    let half = z * (rate * (1.0 - rate) / n + z2 / (4.0 * n * n)).sqrt() / scale;
    ((rate), (center - half).max(0.0), (center + half).min(1.0))
}

/// Fisher's exact test, two-sided. With the total passes fixed, the passes of
/// the first group follow a hypergeometric distribution, and the p-value adds
/// up the chance of every split that is no more likely than the one observed.
fn fisher_exact(first: (u64, u64), second: (u64, u64)) -> f64 {
    let total_passes = first.0 + second.0;
    let total_trials = first.1 + second.1;
    // The inputs are valid, so these cannot fail.
    let Ok(split) = Hypergeometric::new(total_trials, total_passes, first.1) else {
        return f64::NAN;
    };
    // In logs, because `pmf` itself returns NaN once the counts are large.
    let seen = split.ln_pmf(first.0);
    let fewest = total_passes.saturating_sub(second.1);
    let most = total_passes.min(first.1);
    // Everyone passed or everyone failed: only one split exists, so nothing
    // could look different.
    if fewest == most {
        return 1.0;
    }
    // Splits as likely as the observed one count too. They differ from it only
    // by rounding, so allow a margin far above that.
    let p: f64 = (fewest..=most)
        .map(|passes| split.ln_pmf(passes))
        .filter(|ln_chance| *ln_chance <= seen + 1e-9)
        .map(f64::exp)
        .sum();
    p.min(1.0)
}

/// The chance that at least one of `k` attempts passes (pass@k), estimated from
/// a task's `trials` runs of which `passes` passed. It is the probability that
/// `k` runs drawn without replacement include a pass, which is unbiased where
/// `1 - (1 - rate)^k` is not.
///
/// It measures what the agent can do given several tries. For a task that must
/// work every time, use `pass_hat_k`.
///
/// `None` if there are no trials, more passes than trials, or `k` is 0 or more
/// than `trials`. Average the values of many tasks with `mean`.
pub fn pass_at_k(passes: u64, trials: u64, k: u64) -> Option<f64> {
    if !valid_counts(passes, trials, k) {
        return None;
    }
    let fails = trials - passes;
    // Fewer fails than k: any k runs include a pass.
    if fails < k {
        return Some(1.0);
    }
    // 1 minus the chance that all k drawn runs are fails, as a product of
    // `1 - k / i` over `i` from fails + 1 to trials. In logs, so a rate near 0
    // keeps its digits.
    let log_all_fail: f64 = (fails + 1..=trials)
        .map(|i| (-(k as f64) / i as f64).ln_1p())
        .sum();
    Some(-log_all_fail.exp_m1())
}

/// The chance that all `k` attempts pass (pass^k), estimated like `pass_at_k`:
/// the probability that `k` runs drawn without replacement all passed. It
/// measures consistency, which is what a task that must work every time needs.
///
/// `None` in the same cases as `pass_at_k`.
pub fn pass_hat_k(passes: u64, trials: u64, k: u64) -> Option<f64> {
    if !valid_counts(passes, trials, k) {
        return None;
    }
    // (c / n) * ((c - 1) / (n - 1)) * ... for k factors. It reaches 0 when
    // there are fewer passes than k.
    let chance = (0..k).map(|i| {
        let left = passes.saturating_sub(i) as f64;
        left / (trials - i) as f64
    });
    Some(chance.product())
}

fn valid_counts(passes: u64, trials: u64, k: u64) -> bool {
    trials > 0 && passes <= trials && k >= 1 && k <= trials
}

/// The average. `None` if there are no values.
pub fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(values.iter().sum::<f64>() / values.len() as f64)
}

/// The standard error of the mean: how much the mean typically moves if the
/// whole set of runs is repeated. It divides by `n - 1`, as `scipy.stats.sem`
/// does. `None` for fewer than two values, which say nothing about spread.
///
/// It is 0 when all values are equal. That does not mean the mean is certain,
/// so never build a pass rate's interval from it.
pub fn standard_error(values: &[f64]) -> Option<f64> {
    let n = values.len();
    if n < 2 {
        return None;
    }
    let mean = mean(values)?;
    let squared_distances: f64 = values.iter().map(|value| (value - mean).powi(2)).sum();
    let variance = squared_distances / (n - 1) as f64;
    Some((variance / n as f64).sqrt())
}

/// The fewest resamples that give interval ends worth reading.
const MIN_RESAMPLES: usize = 1000;

/// The mean with its percentile bootstrap interval: redraw the values with
/// replacement `resamples` times, and take the middle `level` of the means.
/// The same input and seed give the same interval.
///
/// It assumes the values are independent draws from one source. With few
/// values the interval tends to be too narrow. For the pass rate of one task
/// use `clopper_pearson` instead.
///
/// `None` if the values are all equal (every redraw would be identical, giving
/// an interval of zero width) or fewer than two, if any is not a finite
/// number, if `resamples` is under 1000, or if `level` is not strictly between
/// 0 and 1.
pub fn bootstrap_mean(values: &[f64], resamples: usize, seed: u64, level: f64) -> Option<Estimate> {
    let all_finite = values.iter().all(|value| value.is_finite());
    let all_equal = values.windows(2).all(|pair| pair[0] == pair[1]);
    // `all_equal` is also true for zero or one value.
    if !all_finite || all_equal || resamples < MIN_RESAMPLES || !(level > 0.0 && level < 1.0) {
        return None;
    }
    let n = values.len();
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let means: Vec<f64> = (0..resamples)
        .map(|_| {
            let total: f64 = (0..n).map(|_| values[rng.random_range(0..n)]).sum();
            total / n as f64
        })
        .collect();
    Some(percentile_estimate(
        mean(values)?,
        means,
        level,
        "percentile bootstrap",
    ))
}

/// The intraclass correlation, ICC(1), of the runs of several tasks: the share
/// of the variation between runs that comes from the tasks differing, not from
/// one task's runs differing from each other. Each task is `(passes, trials)`,
/// and every task has the same number of trials.
///
/// Near 1, a task's runs agree and tasks differ: more tasks tell you more than
/// more runs. Near 0, the tasks look alike and the runs vary: more runs of the
/// same tasks help. It can fall a little below 0 by chance, and that is kept,
/// not rounded up to 0.
///
/// It is the usual ANOVA estimate, so it is rough for pass/fail data with few
/// runs. It describes a design: use it to choose between more tasks and more runs.
///
/// `None` if there are fewer than two tasks or two trials, a task has more passes
/// than trials, the tasks differ in their number of trials, or every run gave
/// the same result (there is no variation to share out).
pub fn intraclass_correlation(tasks: &[(u64, u64)]) -> Option<f64> {
    let (_, runs) = *tasks.first()?;
    let valid = tasks.len() >= 2
        && runs >= 2
        && tasks
            .iter()
            .all(|&(passes, trials)| trials == runs && passes <= trials);
    if !valid {
        return None;
    }
    let task_count = tasks.len() as f64;
    let k = runs as f64;
    let rates: Vec<f64> = tasks.iter().map(|&(passes, _)| passes as f64 / k).collect();
    let grand_mean = rates.iter().sum::<f64>() / task_count;
    // Sums of squares for 0/1 results: a task with c passes has c (k - c) / k
    // within it.
    let between: f64 = k * rates
        .iter()
        .map(|rate| (rate - grand_mean).powi(2))
        .sum::<f64>();
    let within: f64 = tasks
        .iter()
        .map(|&(passes, _)| passes as f64 * (runs - passes) as f64 / k)
        .sum();
    let mean_square_between = between / (task_count - 1.0);
    let mean_square_within = within / (task_count * (k - 1.0));
    let scale = mean_square_between + (k - 1.0) * mean_square_within;
    if scale == 0.0 {
        return None;
    }
    Some((mean_square_between - mean_square_within) / scale)
}

/// Two configs compared over the same tasks.
#[derive(Debug, Clone, PartialEq)]
pub struct PairedComparison {
    /// The mean over tasks of (second pass rate minus first), with its interval.
    pub difference: Estimate,
    /// How surprising a gap this far from 0 would be if the two configs did not
    /// differ, so that each task's difference was as likely to go either way
    /// (a sign-flip permutation test). A large value says only that nothing
    /// shows yet; it does not say the configs are equal.
    pub p_value: f64,
}

/// Up to this many tasks, every sign flip is tried. Above it, random ones are.
const EXACT_SIGN_FLIPS_MAX_TASKS: usize = 20;

/// Compares two configs run on the same tasks. `first[i]` and `second[i]` are
/// the `(passes, trials)` of task `i` under each config, so the tasks are the
/// pairs. Tasks may have a different number of trials under the two configs.
///
/// Each task counts once whatever its number of runs, and the interval redraws
/// whole tasks, so it allows for tasks differing in difficulty. That is why
/// this compares configs better than `compare_pass_rates`, which treats every
/// run as independent, once there is more than one task.
///
/// `resamples` sets the bootstrap and, above 20 tasks, the number of random
/// sign flips. The same input and seed give the same result.
///
/// `None` if there are fewer than two tasks, the two lists differ in length, a
/// task has no trials or more passes than trials, `resamples` is under 1000,
/// `level` is not strictly between 0 and 1, or every task has the same
/// difference (every redraw would be the same, so the interval would have no
/// width).
pub fn compare_tasks(
    first: &[(u64, u64)],
    second: &[(u64, u64)],
    resamples: usize,
    seed: u64,
    level: f64,
) -> Option<PairedComparison> {
    let possible = |&(passes, trials): &(u64, u64)| trials > 0 && passes <= trials;
    if first.len() != second.len() || !first.iter().chain(second).all(possible) {
        return None;
    }
    let differences: Vec<f64> = first
        .iter()
        .zip(second)
        .map(|(a, b)| b.0 as f64 / b.1 as f64 - a.0 as f64 / a.1 as f64)
        .collect();
    // Dividing rounds, so equal differences can differ in the last digits, and
    // would pass for an interval of tiny but nonzero width.
    let (lowest, highest) = differences
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), d| {
            (low.min(*d), high.max(*d))
        });
    if highest - lowest < 1e-12 {
        return None;
    }
    let interval = bootstrap_mean(&differences, resamples, seed, level)?;
    Some(PairedComparison {
        difference: Estimate {
            method: "paired bootstrap over tasks",
            ..interval
        },
        p_value: sign_flip_p_value(&differences, resamples, seed),
    })
}

/// The share of ways to flip the signs of `differences` whose sum is at least as
/// far from 0 as the real one. All of them for few tasks, `resamples` random
/// ones otherwise.
fn sign_flip_p_value(differences: &[f64], resamples: usize, seed: u64) -> f64 {
    // Sums within this of each other are the same size, which keeps two ways
    // that tie exactly from being split by rounding.
    const SLACK: f64 = 1e-9;
    let observed = differences.iter().sum::<f64>().abs();
    let at_least_as_far = |sum: f64| sum.abs() >= observed - SLACK;
    let tasks = differences.len();
    if tasks <= EXACT_SIGN_FLIPS_MAX_TASKS {
        let all = 1u64 << tasks;
        let count = (0..all)
            .filter(|flips| {
                let sum: f64 = differences
                    .iter()
                    .enumerate()
                    .map(|(task, difference)| {
                        if flips >> task & 1 == 1 {
                            -difference
                        } else {
                            *difference
                        }
                    })
                    .sum();
                at_least_as_far(sum)
            })
            .count();
        return count as f64 / all as f64;
    }
    // The real arrangement counts as one of the draws, so the answer is never 0.
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let count = (0..resamples)
        .filter(|_| {
            let sum: f64 = differences
                .iter()
                .map(|difference| {
                    if rng.random_range(0..2) == 1 {
                        -difference
                    } else {
                        *difference
                    }
                })
                .sum();
            at_least_as_far(sum)
        })
        .count();
    (count + 1) as f64 / (resamples + 1) as f64
}

/// How a bootstrap redraws the runs of a set of tasks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaskBootstrap {
    /// Redraws single runs and ignores which task they belong to. It treats
    /// runs of one task as independent evidence, so it is too narrow whenever
    /// tasks differ in difficulty. It is here to be measured against.
    Naive,
    /// Redraws whole tasks, keeping each one's runs as they were.
    Cluster,
    /// Redraws tasks, then redraws the runs inside each chosen task.
    TwoStage,
}

/// The mean pass rate over tasks, with a percentile bootstrap interval that
/// redraws the data as `method` says. Each task is `(passes, trials)`, and every
/// task has the same number of trials. The same input and seed give the same
/// interval.
///
/// Tasks differ in difficulty and runs of one task share that difficulty, so
/// the runs are not independent. `Cluster` and `TwoStage` keep that structure
/// in the redraw; `Naive` does not.
///
/// `None` if there are fewer than two tasks, a task has no trials, more passes
/// than trials, or a different number of trials from the first, if `resamples`
/// is under 1000, if `level` is not strictly between 0 and 1, or if every redraw
/// would be the same: all runs agree (`Naive`, `TwoStage`) or all tasks have the
/// same count (`Cluster`).
pub fn task_bootstrap(
    tasks: &[(u64, u64)],
    method: TaskBootstrap,
    resamples: usize,
    seed: u64,
    level: f64,
) -> Option<Estimate> {
    let (_, runs) = *tasks.first()?;
    let task_count = tasks.len();
    let valid = task_count >= 2
        && runs > 0
        && tasks
            .iter()
            .all(|&(passes, trials)| trials == runs && passes <= trials)
        && resamples >= MIN_RESAMPLES
        && level > 0.0
        && level < 1.0;
    if !valid {
        return None;
    }
    let passes: Vec<u64> = tasks.iter().map(|&(passes, _)| passes).collect();
    let total: u64 = passes.iter().sum();
    let all_runs = task_count as u64 * runs;
    let every_redraw_alike = match method {
        TaskBootstrap::Cluster => passes.iter().all(|&count| count == passes[0]),
        TaskBootstrap::Naive | TaskBootstrap::TwoStage => total == 0 || total == all_runs,
    };
    if every_redraw_alike {
        return None;
    }

    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let means: Vec<f64> = (0..resamples)
        .map(|_| {
            let passed: u64 = match method {
                TaskBootstrap::Naive => (0..all_runs)
                    .filter(|_| rng.random_range(0..all_runs) < total)
                    .count() as u64,
                TaskBootstrap::Cluster => (0..task_count)
                    .map(|_| passes[rng.random_range(0..task_count)])
                    .sum(),
                TaskBootstrap::TwoStage => (0..task_count)
                    .map(|_| {
                        let task_passes = passes[rng.random_range(0..task_count)];
                        // A run drawn from a task that passed `task_passes` of
                        // `runs` times passes with that probability.
                        (0..runs)
                            .filter(|_| rng.random_range(0..runs) < task_passes)
                            .count() as u64
                    })
                    .sum(),
            };
            passed as f64 / all_runs as f64
        })
        .collect();
    let name = match method {
        TaskBootstrap::Naive => "naive bootstrap over runs",
        TaskBootstrap::Cluster => "cluster bootstrap over tasks",
        TaskBootstrap::TwoStage => "two-stage bootstrap over tasks and runs",
    };
    Some(percentile_estimate(
        total as f64 / all_runs as f64,
        means,
        level,
        name,
    ))
}

/// The middle `level` of the redrawn means, around `point`.
fn percentile_estimate(
    point: f64,
    mut means: Vec<f64>,
    level: f64,
    method: &'static str,
) -> Estimate {
    means.sort_by(f64::total_cmp);
    let tail = (1.0 - level) / 2.0;
    Estimate {
        point,
        ci: (quantile(&means, tail), quantile(&means, 1.0 - tail)),
        level,
        method,
    }
}

/// The value a fraction `q` of the way through a sorted, non-empty list,
/// interpolating between neighbours as numpy does by default.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    let position = q * (sorted.len() - 1) as f64;
    let below = sorted[position.floor() as usize];
    let above = sorted[position.ceil() as usize];
    below + (above - below) * position.fract()
}

/// The point below which a Beta(a, b) distribution holds `probability`.
///
/// It halves the range until no number is left between the two ends. `statrs`
/// has a faster inverse, but it is wrong in the 9th digit for large batches.
fn beta_quantile(a: f64, b: f64, probability: f64) -> f64 {
    let (mut low, mut high) = (0.0, 1.0);
    loop {
        let middle = (low + high) / 2.0;
        if middle <= low || middle >= high {
            return middle;
        }
        if beta_reg(a, b, middle) < probability {
            low = middle;
        } else {
            high = middle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_few_values_give_no_number() {
        assert_eq!(mean(&[]), None);
        assert_eq!(standard_error(&[]), None);
        assert_eq!(standard_error(&[1.0]), None);
    }

    #[test]
    fn impossible_counts_give_no_interval() {
        assert_eq!(clopper_pearson(0, 0, 0.95), None);
        assert_eq!(clopper_pearson(11, 10, 0.95), None);
        // 95 instead of 0.95 is the likely mistake.
        for level in [0.0, 1.0, 95.0, f64::NAN] {
            assert_eq!(clopper_pearson(8, 10, level), None);
        }
    }

    #[test]
    fn impossible_comparisons_give_nothing() {
        assert_eq!(compare_pass_rates((0, 0), (5, 10), 0.95), None);
        assert_eq!(compare_pass_rates((5, 10), (0, 0), 0.95), None);
        assert_eq!(compare_pass_rates((11, 10), (5, 10), 0.95), None);
        assert_eq!(compare_pass_rates((5, 10), (11, 10), 0.95), None);
        for level in [0.0, 1.0, 95.0, f64::NAN] {
            assert_eq!(compare_pass_rates((5, 10), (6, 10), level), None);
        }
    }

    #[test]
    fn impossible_pass_at_k_gives_nothing() {
        for (passes, trials, k) in [(0, 0, 1), (11, 10, 1), (5, 10, 0), (5, 10, 11)] {
            assert_eq!(pass_at_k(passes, trials, k), None);
            assert_eq!(pass_hat_k(passes, trials, k), None);
        }
    }

    #[test]
    fn a_bootstrap_that_cannot_be_trusted_gives_no_interval() {
        let values = [1.0, 2.0, 4.0];
        // All passed: the redraws cannot differ, so the width would be zero.
        assert_eq!(bootstrap_mean(&[1.0; 10], 1000, 0, 0.95), None);
        assert_eq!(bootstrap_mean(&[], 1000, 0, 0.95), None);
        assert_eq!(bootstrap_mean(&[1.0], 1000, 0, 0.95), None);
        assert_eq!(bootstrap_mean(&[1.0, f64::NAN], 1000, 0, 0.95), None);
        assert_eq!(bootstrap_mean(&values, 999, 0, 0.95), None);
        assert_eq!(bootstrap_mean(&values, 1000, 0, 95.0), None);
    }

    #[test]
    fn a_task_bootstrap_that_cannot_be_trusted_gives_no_interval() {
        let tasks = [(10, 10), (7, 10), (0, 10)];
        let run = |tasks: &[(u64, u64)], method| task_bootstrap(tasks, method, 1000, 0, 0.95);
        for method in [
            TaskBootstrap::Naive,
            TaskBootstrap::Cluster,
            TaskBootstrap::TwoStage,
        ] {
            assert!(run(&tasks, method).is_some());
            // One task cannot show how tasks differ.
            assert_eq!(run(&tasks[..1], method), None);
            assert_eq!(run(&[], method), None);
            // Tasks must have the same number of runs, and possible counts.
            assert_eq!(run(&[(5, 10), (5, 8)], method), None);
            assert_eq!(run(&[(11, 10), (5, 10)], method), None);
            assert_eq!(run(&[(0, 0), (0, 0)], method), None);
            assert_eq!(task_bootstrap(&tasks, method, 999, 0, 0.95), None);
            assert_eq!(task_bootstrap(&tasks, method, 1000, 0, 95.0), None);
        }
        // Everything passed or everything failed: every redraw is the same.
        assert_eq!(run(&[(10, 10), (10, 10)], TaskBootstrap::Naive), None);
        assert_eq!(run(&[(10, 10), (10, 10)], TaskBootstrap::TwoStage), None);
        // Tasks that all scored the same make every cluster redraw the same,
        // though their runs still differ.
        assert_eq!(run(&[(5, 10), (5, 10)], TaskBootstrap::Cluster), None);
        assert!(run(&[(5, 10), (5, 10)], TaskBootstrap::TwoStage).is_some());
        // Unseeded randomness would make a result impossible to repeat.
        let many = [
            (9, 10),
            (7, 10),
            (8, 10),
            (3, 10),
            (10, 10),
            (6, 10),
            (5, 10),
            (9, 10),
        ];
        let draw = |seed| task_bootstrap(&many, TaskBootstrap::TwoStage, 1000, seed, 0.95);
        assert_eq!(draw(7), draw(7));
        assert_ne!(draw(7), draw(8));
    }

    #[test]
    fn a_paired_comparison_that_cannot_be_trusted_gives_nothing() {
        let first = [(5, 10), (2, 10), (9, 10)];
        let second = [(6, 10), (4, 10), (9, 10)];
        let run = |a: &[(u64, u64)], b: &[(u64, u64)]| compare_tasks(a, b, 1000, 0, 0.95);
        assert!(run(&first, &second).is_some());
        // Different numbers of tasks cannot be paired, and one task has no spread.
        assert_eq!(run(&first, &second[..2]), None);
        assert_eq!(run(&first[..1], &second[..1]), None);
        assert_eq!(run(&[(1, 0), (2, 3)], &second[..2]), None);
        assert_eq!(run(&[(11, 10), (2, 10)], &second[..2]), None);
        assert_eq!(compare_tasks(&first, &second, 999, 0, 0.95), None);
        assert_eq!(compare_tasks(&first, &second, 1000, 0, 95.0), None);
        // Every task changed by the same amount: no spread to measure.
        assert_eq!(run(&first, &first), None);
        assert_eq!(run(&[(3, 10), (5, 10)], &[(4, 10), (6, 10)]), None);
    }

    #[test]
    fn an_icc_that_cannot_be_worked_out_gives_nothing() {
        assert!(intraclass_correlation(&[(3, 5), (1, 5)]).is_some());
        assert_eq!(intraclass_correlation(&[]), None);
        // One task, or one run per task, has nothing to compare.
        assert_eq!(intraclass_correlation(&[(3, 5)]), None);
        assert_eq!(intraclass_correlation(&[(1, 1), (0, 1)]), None);
        assert_eq!(intraclass_correlation(&[(3, 5), (6, 5)]), None);
        assert_eq!(intraclass_correlation(&[(3, 5), (3, 4)]), None);
        // Every run the same: no variation to share out.
        assert_eq!(intraclass_correlation(&[(5, 5), (5, 5)]), None);
        assert_eq!(intraclass_correlation(&[(0, 5), (0, 5)]), None);
        // Tasks that are all or nothing: the tasks explain everything.
        assert_eq!(intraclass_correlation(&[(5, 5), (0, 5)]), Some(1.0));
    }

    #[test]
    fn a_random_p_value_is_never_exactly_zero() {
        // 22 tasks that all improved: too many to try every sign flip, and no
        // random flip comes close to the real result.
        let first = [(0, 10); 22];
        let mut second = [(10, 10); 22];
        second[0] = (9, 10);
        let result = compare_tasks(&first, &second, 1000, 0, 0.95).unwrap();
        // Only the real arrangement is as extreme: 1 of 1001.
        assert_eq!(result.p_value, 1.0 / 1001.0);
    }

    #[test]
    fn the_seed_decides_the_bootstrap_interval() {
        let values = [1.3, 2.9, 4.1, 8.7, 9.2, 15.0, 22.4];
        let first = bootstrap_mean(&values, 1000, 7, 0.95);
        assert_eq!(first, bootstrap_mean(&values, 1000, 7, 0.95));
        assert_ne!(first, bootstrap_mean(&values, 1000, 8, 0.95));
    }
}
