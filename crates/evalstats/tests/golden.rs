//! Compares our results with the ones numpy and scipy saved in `golden/`.

use evalstats::{mean, standard_error};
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
