//! Small, dependency-free statistics used by analysis: quantiles, the median, a deterministic
//! RNG and the confidence interval of reports.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Nearest-rank quantile of integer samples (µs) in ms.
pub(crate) fn quantile_us_ms(v: &mut [u64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let i = ((v.len() as f64 * q.clamp(0.0, 1.0)).ceil() as usize).clamp(1, v.len()) - 1;
    let (_, x, _) = v.select_nth_unstable(i);
    *x as f64 / 1000.0
}

/// Nearest-rank quantile of weighted integer samples `(µs, weight)` in ms: the smallest value
/// whose cumulative weight reaches `q` of the total (with every weight 1, the same as
/// [`quantile_us_ms`]). Sampled rows carry the number of operations they stand for
/// ([`crate::model::Run::op_weights`]). 0 for no weight. Reorders `v`.
pub(crate) fn weighted_quantile_us_ms(v: &mut [(u64, f64)], q: f64) -> f64 {
    let total: f64 = v.iter().map(|x| x.1.max(0.0)).sum();
    if v.is_empty() || total <= 0.0 {
        return 0.0;
    }
    v.sort_unstable_by_key(|x| x.0);
    let target = total * q.clamp(0.0, 1.0);
    let mut acc = 0.0;
    for (us, w) in v.iter() {
        acc += w.max(0.0);
        if acc + 1e-9 * total >= target && acc > 0.0 {
            return *us as f64 / 1000.0;
        }
    }
    v.last().map_or(0.0, |x| x.0 as f64 / 1000.0)
}

/// The latency distribution of `us` (µs samples) with the one percentile estimator of
/// reports, findings and compare (design v4 §4): nearest rank over the exact samples. `None`
/// for no samples. Reorders `us`.
pub(crate) fn exact_quantiles(us: &mut [u64]) -> Option<crate::trace::Quantiles> {
    if us.is_empty() {
        return None;
    }
    us.sort_unstable();
    let n = us.len();
    let at = |q: f64| {
        let i = ((n as f64 * q).ceil() as usize).clamp(1, n) - 1;
        us[i] as f64 / 1000.0
    };
    Some(crate::trace::Quantiles {
        count: n as u64,
        mean: us.iter().map(|v| *v as f64).sum::<f64>() / n as f64 / 1000.0,
        p50: at(0.50),
        p90: at(0.90),
        p99: at(0.99),
        p999: at(0.999),
        max: us[n - 1] as f64 / 1000.0,
    })
}

pub(crate) fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// SplitMix64: tiny, fast, deterministic.
#[derive(Clone, Debug)]
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform index in `0..n` (`n > 0`).
    pub(crate) fn index(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

/// An estimate with a confidence interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Interval {
    pub estimate: f64,
    pub low: f64,
    pub high: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_quantiles_match_nearest_rank_and_follow_the_weights() {
        let mut us: Vec<u64> = (1..=100).map(|i| i * 1000).collect();
        let mut w: Vec<(u64, f64)> = us.iter().map(|v| (*v, 1.0)).collect();
        for q in [0.0, 0.1, 0.5, 0.9, 0.99, 1.0] {
            assert_eq!(
                weighted_quantile_us_ms(&mut w, q),
                quantile_us_ms(&mut us, q),
                "q {q}"
            );
        }
        // 99 fast rows that each stand for 10 operations and one slow row for itself: the
        // slow row is 0.1 % of the operations, not 1 % of the rows.
        let mut w: Vec<(u64, f64)> = (0..99).map(|_| (10_000, 10.0)).collect();
        w.push((900_000, 1.0));
        assert_eq!(weighted_quantile_us_ms(&mut w, 0.99), 10.0);
        assert_eq!(weighted_quantile_us_ms(&mut w, 0.9995), 900.0);
        assert_eq!(weighted_quantile_us_ms(&mut [], 0.5), 0.0);
    }

    #[test]
    fn quantiles_and_summaries() {
        assert_eq!(median(&[3.0, 1.0, 2.0, 4.0]), 2.5);
        let mut us = vec![1000, 2000, 3000];
        assert_eq!(quantile_us_ms(&mut us, 0.5), 2.0);
    }

    #[test]
    fn exact_quantiles_agree_with_the_nearest_rank_estimator() {
        let mut us: Vec<u64> = (1..=1000).rev().map(|i| i * 1000).collect();
        let q = exact_quantiles(&mut us.clone()).unwrap();
        assert_eq!(q.count, 1000);
        assert_eq!(q.p50, quantile_us_ms(&mut us, 0.5));
        assert_eq!(q.p99, quantile_us_ms(&mut us, 0.99));
        assert_eq!(q.p99, 990.0);
        assert_eq!(q.p999, 999.0);
        assert_eq!(q.max, 1000.0);
        assert!((q.mean - 500.5).abs() < 1e-9);
        assert!(exact_quantiles(&mut []).is_none());
    }
}
