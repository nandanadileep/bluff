//! How many tasks a paired comparison needs, and how small a gap it can see.
//!
//! All three functions share one model: each task gives one number, the
//! difference between two configs' pass rates on it, and the study tests
//! whether the mean of those differences is 0. The tasks are the sample, so
//! trials per task do not appear here; they only make each difference less
//! noisy, which shows up in the `sd` measured from a pilot.

use statrs::distribution::{ContinuousCDF, Normal};

/// Plans asking for more tasks than this are not plans, so they give `None`.
const MAX_TASKS: u64 = 1_000_000;

/// The standard deviation of the per-task differences in a pilot. `first[i]`
/// and `second[i]` are the `(passes, trials)` of task `i` under each config.
///
/// `None` if the lists differ in length, there are fewer than two tasks, or a
/// task has no trials or more passes than trials.
pub fn pilot_sd(first: &[(u64, u64)], second: &[(u64, u64)]) -> Option<f64> {
    if first.len() != second.len() || first.len() < 2 {
        return None;
    }
    let rate = |(passes, trials): &(u64, u64)| {
        (*trials > 0 && passes <= trials).then(|| *passes as f64 / *trials as f64)
    };
    let differences: Option<Vec<f64>> = first
        .iter()
        .zip(second)
        .map(|(a, b)| Some(rate(b)? - rate(a)?))
        .collect();
    let differences = differences?;
    // `standard_error` is the spread divided by sqrt(n); undo that.
    Some(crate::standard_error(&differences)? * (differences.len() as f64).sqrt())
}

/// The chance a two-sided test at level `alpha` finds a real mean difference
/// of `effect` across `tasks` tasks whose differences have spread `sd`.
///
/// This is the normal approximation, which is a little optimistic for under
/// about 30 tasks, so treat a result near the target as short of it.
///
/// `None` if `tasks` is 0, `effect` or `sd` is not a positive finite number,
/// or `alpha` is not strictly between 0 and 1.
pub fn paired_power(tasks: u64, effect: f64, sd: f64, alpha: f64) -> Option<f64> {
    if tasks == 0 || !valid(effect, sd, alpha) {
        return None;
    }
    let shift = effect * (tasks as f64).sqrt() / sd;
    Some(standard_normal().cdf(shift - z(1.0 - alpha / 2.0)))
}

/// The fewest tasks for a two-sided test at level `alpha` to find a real mean
/// difference of `effect` with chance `power`. Same approximation and same
/// `None` cases as `paired_power`, with `power` also strictly between 0 and 1,
/// and `None` if the answer is over a million tasks.
pub fn tasks_needed(effect: f64, sd: f64, alpha: f64, power: f64) -> Option<u64> {
    if !valid(effect, sd, alpha) || !open_unit(power) {
        return None;
    }
    let tasks = ((z(1.0 - alpha / 2.0) + z(power)) * sd / effect)
        .powi(2)
        .ceil();
    // Checked before the cast and the loop: a huge count would overflow there.
    if tasks > MAX_TASKS as f64 {
        return None;
    }
    // The float formula and `paired_power` can disagree in the last bit, so
    // step up until the power really is reached.
    let mut tasks = (tasks as u64).max(1);
    while paired_power(tasks, effect, sd, alpha)? < power {
        tasks += 1;
    }
    (tasks <= MAX_TASKS).then_some(tasks)
}

/// The smallest mean difference that `tasks` tasks can find with chance
/// `power` at level `alpha`: the answer to "is my task count enough?".
/// Same `None` cases as `paired_power`, with `power` also strictly between 0
/// and 1.
pub fn detectable_effect(tasks: u64, sd: f64, alpha: f64, power: f64) -> Option<f64> {
    if tasks == 0 || !valid(1.0, sd, alpha) || !open_unit(power) {
        return None;
    }
    Some((z(1.0 - alpha / 2.0) + z(power)) * sd / (tasks as f64).sqrt())
}

fn valid(effect: f64, sd: f64, alpha: f64) -> bool {
    effect.is_finite() && effect > 0.0 && sd.is_finite() && sd > 0.0 && open_unit(alpha)
}

fn open_unit(value: f64) -> bool {
    value > 0.0 && value < 1.0
}

fn standard_normal() -> Normal {
    Normal::default()
}

fn z(probability: f64) -> f64 {
    standard_normal().inverse_cdf(probability)
}
