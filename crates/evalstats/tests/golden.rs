//! Compares our results with the ones numpy and scipy saved in `golden/`.

use evalstats::{bootstrap_mean, clopper_pearson, mean, standard_error};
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
