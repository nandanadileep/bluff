//! Compares our results with the ones numpy and scipy saved in `golden/`.

use evalstats::{
    bootstrap_mean, clopper_pearson, compare_pass_rates, mean, pass_at_k, pass_hat_k,
    standard_error,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    values: Vec<f64>,
    mean: f64,
    standard_error: f64,
}

/// Floating point sums differ in the last digits, so "equal" means within
/// one part in a billion.
fn assert_close(ours: f64, theirs: f64, what: &str) {
    assert!(
        (ours - theirs).abs() <= 1e-9 * theirs.abs(),
        "{what}: we got {ours}, expected {theirs}"
    );
}

#[test]
fn mean_and_standard_error_match_scipy() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("golden/mean_se.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = &case.name;
        assert_close(
            mean(&case.values).unwrap(),
            case.mean,
            &format!("{name} mean"),
        );
        assert_close(
            standard_error(&case.values).unwrap(),
            case.standard_error,
            &format!("{name} standard error"),
        );
    }
}

#[derive(Deserialize)]
struct IntervalCase {
    passes: u64,
    trials: u64,
    level: f64,
    low: f64,
    high: f64,
}

#[test]
fn clopper_pearson_matches_scipy() {
    let cases: Vec<IntervalCase> =
        serde_json::from_str(include_str!("golden/clopper_pearson.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = format!("{} of {} at {}", case.passes, case.trials, case.level);
        let estimate = clopper_pearson(case.passes, case.trials, case.level).unwrap();
        assert_close(estimate.ci.0, case.low, &format!("{name} low"));
        assert_close(estimate.ci.1, case.high, &format!("{name} high"));
        assert_close(
            estimate.point,
            case.passes as f64 / case.trials as f64,
            &format!("{name} point"),
        );
    }
}

#[derive(Deserialize)]
struct CompareCase {
    first_passes: u64,
    first_trials: u64,
    second_passes: u64,
    second_trials: u64,
    level: f64,
    p_value: f64,
    low: f64,
    high: f64,
}

/// The p-value matches an exact Fisher test (which scipy agrees with wherever
/// scipy is reliable) and the interval matches statsmodels' Newcombe interval.
#[test]
fn comparison_matches_scipy_and_statsmodels() {
    let cases: Vec<CompareCase> =
        serde_json::from_str(include_str!("golden/compare_pass_rates.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = format!(
            "{} of {} against {} of {} at {}",
            case.first_passes,
            case.first_trials,
            case.second_passes,
            case.second_trials,
            case.level
        );
        let ours = compare_pass_rates(
            (case.first_passes, case.first_trials),
            (case.second_passes, case.second_trials),
            case.level,
        )
        .unwrap();
        // Below 1e-300 a float is no longer exact to nine digits.
        assert!(
            (ours.p_value - case.p_value).abs() <= (1e-9 * case.p_value).max(1e-300),
            "{name} p-value: we got {}, expected {}",
            ours.p_value,
            case.p_value
        );
        // Ends at exactly 0 are compared with a small absolute margin.
        for (got, want, end) in [
            (ours.difference.ci.0, case.low, "low"),
            (ours.difference.ci.1, case.high, "high"),
        ] {
            assert!(
                (got - want).abs() <= 1e-9,
                "{name} {end}: we got {got}, expected {want}"
            );
        }
        assert_close(
            ours.difference.point,
            case.second_passes as f64 / case.second_trials as f64
                - case.first_passes as f64 / case.first_trials as f64,
            &format!("{name} difference"),
        );
    }
}

#[derive(Deserialize)]
struct PassAtKCase {
    trials: u64,
    passes: u64,
    k: u64,
    pass_at_k: f64,
    pass_hat_k: f64,
}

#[test]
fn pass_at_k_matches_exact_integer_arithmetic() {
    let cases: Vec<PassAtKCase> =
        serde_json::from_str(include_str!("golden/pass_at_k.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = format!("{} of {} with k = {}", case.passes, case.trials, case.k);
        let at_k = pass_at_k(case.passes, case.trials, case.k).unwrap();
        let hat_k = pass_hat_k(case.passes, case.trials, case.k).unwrap();
        assert_close(at_k, case.pass_at_k, &format!("{name} pass@k"));
        assert_close(hat_k, case.pass_hat_k, &format!("{name} pass^k"));
    }
}

#[derive(Deserialize)]
struct BootstrapCase {
    name: String,
    values: Vec<f64>,
    level: f64,
    low: f64,
    high: f64,
    standard_error: f64,
}

/// scipy draws different random numbers, so the ends cannot match exactly.
/// With 100,000 resamples on each side, chance moves an end by about 0.01
/// standard errors. We allow 0.05.
#[test]
fn bootstrap_interval_is_close_to_scipy() {
    let cases: Vec<BootstrapCase> =
        serde_json::from_str(include_str!("golden/bootstrap.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let estimate = bootstrap_mean(&case.values, 100_000, 1, case.level).unwrap();
        let allowed = 0.05 * case.standard_error;
        for (end, ours, theirs) in [
            ("low", estimate.ci.0, case.low),
            ("high", estimate.ci.1, case.high),
        ] {
            assert!(
                (ours - theirs).abs() <= allowed,
                "{} {end}: we got {ours}, expected {theirs} within {allowed}",
                case.name
            );
        }
        assert_close(
            estimate.point,
            mean(&case.values).unwrap(),
            &format!("{} point", case.name),
        );
    }
}
