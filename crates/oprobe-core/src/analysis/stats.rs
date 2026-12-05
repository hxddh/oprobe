//! Small, dependency-free statistics used by analysis: quantiles, the median, a deterministic
//! RNG and the confidence interval of reports.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The 0-based nearest-rank index of quantile `q` among `n > 0` sorted samples: the one
/// rank rule every quantile of oprobe uses (exact samples, weighted samples, histograms).
pub(crate) fn rank_index(n: usize, q: f64) -> usize {
    ((n as f64 * q.clamp(0.0, 1.0)).ceil() as usize).clamp(1, n) - 1
}

/// The index of the bucket of `counts` that holds quantile `q` (the first whose cumulative
/// count reaches the nearest rank); `None` without counts.
pub(crate) fn bucket_index(counts: &[u64], q: f64) -> Option<usize> {
    let total: u64 = counts.iter().sum();
    if total == 0 {
        return None;
    }
    let rank = ((total as f64 * q.clamp(0.0, 1.0)).ceil() as u64).max(1);
    let mut acc = 0u64;
    let i = counts.iter().position(|c| {
        acc += c;
        acc >= rank
    });
    Some(i.unwrap_or(counts.len() - 1))
}

/// The weighted nearest-rank value of `sorted` (ascending `(value, weight)`, `total` its
/// weight): the smallest value whose cumulative weight reaches `q` of the total. `None` for
/// no weight.
pub(crate) fn weighted_value(sorted: &[(u64, f64)], total: f64, q: f64) -> Option<u64> {
    if sorted.is_empty() || total <= 0.0 {
        return None;
    }
    let target = total * q.clamp(0.0, 1.0);
    let mut acc = 0.0;
    for (v, w) in sorted {
        acc += w.max(0.0);
        if acc + 1e-9 * total >= target && acc > 0.0 {
            return Some(*v);
        }
    }
    sorted.last().map(|x| x.0)
}

/// Nearest-rank quantile of integer samples (µs) in ms.
pub(crate) fn quantile_us_ms(v: &mut [u64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let (_, x, _) = v.select_nth_unstable(rank_index(v.len(), q));
    *x as f64 / 1000.0
}

/// Nearest-rank quantile of weighted integer samples `(µs, weight)` in ms (with every weight
/// 1, the same as [`quantile_us_ms`]). Sampled rows carry the number of operations they
/// stand for ([`crate::model::Run::op_weights`]). 0 for no weight. Reorders `v`.
pub(crate) fn weighted_quantile_us_ms(v: &mut [(u64, f64)], q: f64) -> f64 {
    let total: f64 = v.iter().map(|x| x.1.max(0.0)).sum();
    v.sort_unstable_by_key(|x| x.0);
    weighted_value(v, total, q).map_or(0.0, |us| us as f64 / 1000.0)
}

/// Nearest-rank quantile of `v`; 0 when empty. Reorders `v`.
pub(crate) fn quantile_f64(v: &mut [f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[rank_index(v.len(), q)]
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
    let at = |q: f64| us[rank_index(n, q)] as f64 / 1000.0;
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
    fn one_rank_rule_for_samples_buckets_and_weights() {
        // Nearest rank: q=0.5 of 4 samples is the 2nd, q=0.9 the 4th, q=0 the 1st.
        assert_eq!(rank_index(4, 0.5), 1);
        assert_eq!(rank_index(4, 0.9), 3);
        assert_eq!(rank_index(4, 0.0), 0);
        assert_eq!(rank_index(1, 2.0), 0);
        // The same rule over buckets of counts: empty leading buckets are skipped at q=0.
        assert_eq!(bucket_index(&[0, 2, 0, 2], 0.0), Some(1));
        assert_eq!(bucket_index(&[0, 2, 0, 2], 0.5), Some(1));
        assert_eq!(bucket_index(&[0, 2, 0, 2], 0.51), Some(3));
        assert_eq!(bucket_index(&[0, 0], 0.5), None);
        // And over weights: unit weights agree with the exact samples.
        let mut v = vec![40u64, 10, 30, 20];
        let mut w: Vec<(u64, f64)> = v.iter().map(|x| (*x, 1.0)).collect();
        for q in [0.0, 0.25, 0.5, 0.75, 0.9, 1.0] {
            assert_eq!(
                quantile_us_ms(&mut v, q),
                weighted_quantile_us_ms(&mut w, q),
                "q={q}"
            );
        }
        assert_eq!(weighted_value(&[], 0.0, 0.5), None);
        assert_eq!(quantile_f64(&mut [3.0, 1.0, 2.0], 0.5), 2.0);
    }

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
