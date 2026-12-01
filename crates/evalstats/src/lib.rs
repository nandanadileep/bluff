//! Statistics for repeated agent runs: numbers in, statistics out.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_few_values_give_no_number() {
        assert_eq!(mean(&[]), None);
        assert_eq!(standard_error(&[]), None);
        assert_eq!(standard_error(&[1.0]), None);
    }
}
