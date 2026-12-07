//! Properties of the sample-size and power functions.

use evalstats::{detectable_effect, paired_power, pilot_sd, tasks_needed};
use proptest::prelude::*;

const EPS: f64 = 1e-9;

fn effect() -> impl Strategy<Value = f64> {
    0.01f64..1.0
}
fn sd() -> impl Strategy<Value = f64> {
    0.05f64..1.0
}
fn alpha() -> impl Strategy<Value = f64> {
    0.001f64..0.2
}
fn power() -> impl Strategy<Value = f64> {
    0.5f64..0.99
}

#[test]
fn matches_the_textbook_example() {
    // Two-sided 5% test, 80% power, effect half a standard deviation: 32 tasks.
    assert_eq!(tasks_needed(0.5, 1.0, 0.05, 0.8), Some(32));
}

#[test]
fn pilot_sd_is_the_sample_spread_of_the_differences() {
    // Differences are 1 and 0, so the sample standard deviation is sqrt(1/2).
    let sd = pilot_sd(&[(0, 1), (0, 1)], &[(1, 1), (0, 1)]).unwrap();
    assert!((sd - 0.5f64.sqrt()).abs() < EPS);
}

#[test]
fn bad_inputs_give_none() {
    assert_eq!(paired_power(0, 0.1, 0.3, 0.05), None);
    assert_eq!(paired_power(10, 0.0, 0.3, 0.05), None);
    assert_eq!(paired_power(10, 0.1, 0.0, 0.05), None);
    assert_eq!(paired_power(10, f64::NAN, 0.3, 0.05), None);
    assert_eq!(paired_power(10, 0.1, 0.3, 1.0), None);
    assert_eq!(tasks_needed(0.1, 0.3, 0.05, 1.0), None);
    // A count far over what a u64 holds must not overflow.
    assert_eq!(tasks_needed(1e-17, 0.3, 0.05, 0.8), None);
    assert_eq!(
        tasks_needed(1e-9, 1.0, 0.05, 0.8),
        None,
        "over a million tasks"
    );
    assert_eq!(detectable_effect(0, 0.3, 0.05, 0.8), None);
    assert_eq!(
        pilot_sd(&[(1, 2)], &[(1, 2)]),
        None,
        "one task says nothing about spread"
    );
    assert_eq!(
        pilot_sd(&[(1, 2), (1, 2)], &[(1, 2)]),
        None,
        "lists differ in length"
    );
    assert_eq!(
        pilot_sd(&[(3, 2), (1, 2)], &[(1, 2), (1, 2)]),
        None,
        "more passes than trials"
    );
}

proptest! {
    #[test]
    fn power_is_a_probability_that_grows_with_tasks_and_effect(
        tasks in 1u64..500, e in effect(), s in sd(), a in alpha(),
    ) {
        let p = paired_power(tasks, e, s, a).unwrap();
        prop_assert!((0.0..=1.0).contains(&p));
        prop_assert!(paired_power(tasks + 1, e, s, a).unwrap() >= p - EPS);
        prop_assert!(paired_power(tasks, e * 1.1, s, a).unwrap() >= p - EPS);
        prop_assert!(paired_power(tasks, e, s * 1.1, a).unwrap() <= p + EPS);
    }

    #[test]
    fn tasks_needed_is_enough_and_one_fewer_is_not(
        e in 0.05f64..1.0, s in sd(), a in alpha(), target in power(),
    ) {
        let n = tasks_needed(e, s, a, target).unwrap();
        prop_assert!(paired_power(n, e, s, a).unwrap() >= target);
        if n > 1 {
            prop_assert!(paired_power(n - 1, e, s, a).unwrap() < target);
        }
    }

    #[test]
    fn the_detectable_effect_reaches_the_target_power(
        tasks in 1u64..500, s in sd(), a in alpha(), target in power(),
    ) {
        let e = detectable_effect(tasks, s, a, target).unwrap();
        prop_assert!((paired_power(tasks, e, s, a).unwrap() - target).abs() < 1e-6);
    }

    #[test]
    fn pilot_sd_ignores_which_config_is_first(
        pairs in prop::collection::vec((1u64..10).prop_flat_map(|t| (0..=t, 0..=t, Just(t))), 2..20),
    ) {
        let first: Vec<_> = pairs.iter().map(|&(p, _, t)| (p, t)).collect();
        let second: Vec<_> = pairs.iter().map(|&(_, q, t)| (q, t)).collect();
        let forward = pilot_sd(&first, &second).unwrap();
        let backward = pilot_sd(&second, &first).unwrap();
        prop_assert!(forward >= 0.0);
        prop_assert!((forward - backward).abs() < EPS);
    }
}
