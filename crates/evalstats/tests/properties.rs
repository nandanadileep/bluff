//! Properties that must hold for every input, not only the cases `golden.rs`
//! checks against scipy.

use evalstats::{bootstrap_mean, clopper_pearson, pass_at_k, pass_hat_k};
use proptest::prelude::*;

/// Float noise allowed when comparing values that are equal in exact arithmetic.
const EPS: f64 = 1e-9;

/// `(passes, trials)` with `passes <= trials`.
fn counts() -> impl Strategy<Value = (u64, u64)> {
    (1u64..200).prop_flat_map(|trials| (0..=trials, Just(trials)))
}

/// C(n, k) exactly, for the small sizes used below.
fn choose(n: u64, k: u64) -> u128 {
    if k > n {
        return 0;
    }
    (0..k).fold(1u128, |acc, i| acc * (n - i) as u128 / (i + 1) as u128)
}

proptest! {
    #[test]
    fn both_measures_match_the_exact_counting_formula(
        trials in 1u64..=60,
        passes_seed in any::<u64>(),
        k_seed in any::<u64>(),
    ) {
        let passes = passes_seed % (trials + 1);
        let k = 1 + k_seed % trials;
        // Of all the ways to draw k runs: those that are all passes, and those that are all fails.
        let all = choose(trials, k) as f64;
        let all_pass = choose(passes, k) as f64 / all;
        let all_fail = choose(trials - passes, k) as f64 / all;
        prop_assert!((pass_hat_k(passes, trials, k).unwrap() - all_pass).abs() < EPS);
        prop_assert!((pass_at_k(passes, trials, k).unwrap() - (1.0 - all_fail)).abs() < EPS);
    }

    #[test]
    fn the_interval_stays_in_0_to_1_and_holds_the_observed_rate(
        (passes, trials) in counts(),
        level in 0.5f64..0.999,
    ) {
        let estimate = clopper_pearson(passes, trials, level).unwrap();
        let rate = passes as f64 / trials as f64;
        prop_assert!(estimate.ci.0 >= 0.0 && estimate.ci.1 <= 1.0);
        prop_assert!(estimate.ci.0 <= rate + EPS && rate <= estimate.ci.1 + EPS);
    }

    #[test]
    fn asking_for_more_confidence_never_narrows_the_interval((passes, trials) in counts()) {
        let low = clopper_pearson(passes, trials, 0.80).unwrap().ci;
        let high = clopper_pearson(passes, trials, 0.99).unwrap().ci;
        prop_assert!(high.0 <= low.0 + EPS && low.1 <= high.1 + EPS);
    }

    #[test]
    fn the_same_seed_gives_the_same_bootstrap(
        values in prop::collection::vec(-1000.0f64..1000.0, 2..30),
        seed in any::<u64>(),
    ) {
        prop_assume!(values.windows(2).any(|pair| pair[0] != pair[1]));
        let first = bootstrap_mean(&values, 1000, seed, 0.95);
        let second = bootstrap_mean(&values, 1000, seed, 0.95);
        prop_assert!(first.is_some());
        prop_assert_eq!(first, second);
    }

    #[test]
    fn one_try_is_the_pass_rate_and_more_tries_move_the_two_measures_apart(
        (passes, trials) in counts(),
        k in 1u64..200,
    ) {
        let k = k.min(trials);
        let at = pass_at_k(passes, trials, k).unwrap();
        let hat = pass_hat_k(passes, trials, k).unwrap();
        prop_assert!((0.0..=1.0 + EPS).contains(&at) && (0.0..=1.0 + EPS).contains(&hat));
        // Passing every try is never likelier than passing at least one.
        prop_assert!(hat <= at + EPS);
        let rate = passes as f64 / trials as f64;
        prop_assert!((pass_at_k(passes, trials, 1).unwrap() - rate).abs() < EPS);
        prop_assert!((pass_hat_k(passes, trials, 1).unwrap() - rate).abs() < EPS);
        if k < trials {
            prop_assert!(pass_at_k(passes, trials, k + 1).unwrap() >= at - EPS);
            prop_assert!(pass_hat_k(passes, trials, k + 1).unwrap() <= hat + EPS);
        }
    }
}
