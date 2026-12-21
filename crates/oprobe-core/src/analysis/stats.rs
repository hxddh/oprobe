//! Small, dependency-free statistics used by analysis: quantiles, the median, a deterministic
//! RNG and the confidence interval of reports.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The 0-based nearest-rank index of quantile `q` among `n > 0` sorted samples: the one
/// rank rule every quantile of oprobe uses (exact samples, weighted samples, histograms, the
/// recorder's), [`crate::trace::quantile::rank`].
pub(crate) fn rank_index(n: usize, q: f64) -> usize {
    crate::trace::quantile::rank(n as u64, q) as usize - 1
}

/// The index of the bucket of `counts` that holds quantile `q` (the first whose cumulative
/// count reaches the nearest rank); `None` without counts.
pub(crate) fn bucket_index(counts: &[u64], q: f64) -> Option<usize> {
    crate::trace::quantile::bucket(counts, q)
}

/// The weighted nearest-rank value of `sorted` (ascending `(value, weight)`, `total` its
/// weight): the smallest value whose cumulative weight reaches `q` of the total. `None` for
/// no weight.
pub(crate) fn weighted_value(sorted: &[(u64, f64)], total: f64, q: f64) -> Option<u64> {
    if sorted.is_empty() || total <= 0.0 {
        return None;
    }
    let mut acc = 0.0;
    for (v, w) in sorted {
        acc += w.max(0.0);
        if crate::trace::quantile::reaches(acc, total, q) {
            return Some(*v);
        }
    }
    sorted.last().map(|x| x.0)
}

/// Nearest-rank quantile of integer samples (µs) in ms.
#[cfg(test)]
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
    }

    /// 11.0 D5: one rank whatever the path. `0.07 × 100` is `7.000000000000001` in floating
    /// point: the weighted paths (and the app's distributions) read the 7th of 100 samples,
    /// the exact samples and the histograms the 8th.
    #[test]
    fn every_quantile_path_reads_one_rank() {
        let us: Vec<u64> = (1..=100).map(|i| i * 1000).collect();
        let lat_ms = |v: &[u64]| v.iter().map(|x| *x as f64 / 1000.0).collect::<Vec<_>>();
        let hist = crate::trace::LatencyHistogram::from_counts(us.iter().map(|v| (*v, 1)));
        for q in [0.07, 0.14, 0.28, 0.5, 0.9, 0.99, 0.999, 1.0] {
            let exact = quantile_us_ms(&mut us.clone(), q);
            let mut w: Vec<(u64, f64)> = us.iter().map(|v| (*v, 1.0)).collect();
            assert_eq!(weighted_quantile_us_ms(&mut w, q), exact, "weighted, q {q}");
            assert_eq!(
                crate::report::range::Weighted::new(w).quantile_ms(q),
                exact,
                "range, q {q}"
            );
            let all = exact_quantiles(&mut us.clone()).unwrap();
            let n = us.len();
            assert_eq!(us[rank_index(n, q)] as f64 / 1000.0, exact, "rank, q {q}");
            let ms = lat_ms(&us);
            let pts = crate::report::view::LatencyCdf::thin(ms.iter().map(|m| (*m, 1.0)), n as f64);
            let cdf = crate::report::view::LatencyCdf { pts, exact: true };
            assert_eq!(cdf.quantile(q), Some(exact), "cdf, q {q}");
            let unit = vec![1u64; n];
            assert_eq!(
                bucket_index(&unit, q).map(|i| ms[i]),
                Some(exact),
                "buckets, q {q}"
            );
            // The histogram reads its bin: the one holding the same sample.
            let at = hist.quantile_ms(q).unwrap();
            let bin = hist.upper_ms.iter().position(|u| *u >= at).unwrap();
            assert!(
                hist.lower_ms[bin] <= exact && exact <= hist.upper_ms[bin],
                "histogram, q {q}: {at} for {exact}"
            );
            for (at, table) in [
                (0.5, all.p50),
                (0.9, all.p90),
                (0.99, all.p99),
                (0.999, all.p999),
            ] {
                if at == q {
                    assert_eq!(table, exact, "table, q {q}");
                }
            }
        }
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
