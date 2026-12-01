//! Statistics for repeated agent runs: numbers in, statistics out.

use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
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
    let mut means: Vec<f64> = (0..resamples)
        .map(|_| {
            let total: f64 = (0..n).map(|_| values[rng.random_range(0..n)]).sum();
            total / n as f64
        })
        .collect();
    means.sort_by(f64::total_cmp);
    let tail = (1.0 - level) / 2.0;
    Some(Estimate {
        point: mean(values)?,
        ci: (quantile(&means, tail), quantile(&means, 1.0 - tail)),
        level,
        method: "percentile bootstrap",
    })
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
    fn the_seed_decides_the_bootstrap_interval() {
        let values = [1.3, 2.9, 4.1, 8.7, 9.2, 15.0, 22.4];
        let first = bootstrap_mean(&values, 1000, 7, 0.95);
        assert_eq!(first, bootstrap_mean(&values, 1000, 7, 0.95));
        assert_ne!(first, bootstrap_mean(&values, 1000, 8, 0.95));
    }
}
