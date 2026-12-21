//! The one quantile rule of oprobe: the nearest rank. Every quantile — of the recorder's
//! histograms, of a [`crate::snapshot::LatencyHistogram`], and in oprobe itself of the exact
//! trace rows, of weighted rows and of the app's distributions — is the smallest value whose
//! cumulative count (or weight) reaches `q` of the total, so the app's marks and the
//! report's table read one rank (11.0 D5: hdrhistogram's `value_at_quantile`, the snapshot's
//! bins and the report's samples each rounded `q·n` themselves, and the weighted copies
//! tolerated float error the others did not: 0.07 of 100 samples was the 7th by weight and
//! the 8th by count, `0.07 × 100 = 7.000000000000001`).
//!
//! Hidden: shared with oprobe under `__internal`, not part of the published API.

use hdrhistogram::Histogram;

/// Relative tolerance on a cumulative weight: a sum of float weights or a product `q·n`
/// within one part in 10⁹ of the target reaches it.
const TOLERANCE: f64 = 1e-9;

/// Whether the cumulative weight `acc` of `total` reaches quantile `q` (0–1, clamped): the
/// rule itself, `acc ≥ q·total` up to float error. Nothing reaches a quantile without
/// weight.
pub fn reaches(acc: f64, total: f64, q: f64) -> bool {
    acc > 0.0 && acc + TOLERANCE * total >= total * q.clamp(0.0, 1.0)
}

/// The nearest rank (1-based) of quantile `q` among `n` values: the smallest `r ≥ 1` that
/// [`reaches`] it, at most `n` (1 for `n = 0`).
pub fn rank(n: u64, q: f64) -> u64 {
    let total = n as f64;
    let target = total * q.clamp(0.0, 1.0) - TOLERANCE * total;
    let mut r = (target.ceil().max(1.0) as u64).clamp(1, n.max(1));
    // The closed form and `reaches` can differ in the last bit of a float: `reaches` decides.
    while r > 1 && reaches((r - 1) as f64, total, q) {
        r -= 1;
    }
    while r < n && !reaches(r as f64, total, q) {
        r += 1;
    }
    r
}

/// The index of the first of `counts` whose cumulative count reaches quantile `q`; `None`
/// without counts.
pub fn bucket<'a>(counts: impl IntoIterator<Item = &'a u64> + Clone, q: f64) -> Option<usize> {
    // Saturating: counts read from a file can add up past `u64::MAX`.
    let total = counts
        .clone()
        .into_iter()
        .fold(0u64, |t, c| t.saturating_add(*c));
    if total == 0 {
        return None;
    }
    let r = rank(total, q);
    let mut acc = 0u64;
    let mut last = 0;
    for (i, c) in counts.into_iter().enumerate() {
        acc = acc.saturating_add(*c);
        last = i;
        if *c > 0 && acc >= r {
            return Some(i);
        }
    }
    Some(last)
}

/// The value at quantile `q` of a recorder histogram: the highest value equivalent to the
/// recorded one at the nearest rank (hdrhistogram's resolution), never above the largest
/// recorded. 0 when empty.
pub fn of_histogram<T: hdrhistogram::Counter>(h: &Histogram<T>, q: f64) -> u64 {
    if h.is_empty() {
        return 0;
    }
    let r = rank(h.len(), q);
    let mut acc = 0u64;
    for v in h.iter_recorded() {
        acc = acc.saturating_add(v.count_at_value().as_u64());
        if acc >= r {
            return v.value_iterated_to().min(h.max());
        }
    }
    h.max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_rank_for_counts_weights_and_histograms() {
        // Nearest rank: q=0.5 of 4 is the 2nd, q=0.9 the 4th, q=0 the 1st.
        assert_eq!(rank(4, 0.5), 2);
        assert_eq!(rank(4, 0.9), 4);
        assert_eq!(rank(4, 0.0), 1);
        assert_eq!(rank(1, 2.0), 1);
        assert_eq!(rank(0, 0.5), 1);
        // 0.07 × 100 is 7.000000000000001 in floating point: still the 7th.
        assert_eq!(rank(100, 0.07), 7);
        assert!(reaches(7.0, 100.0, 0.07));
        assert!(!reaches(6.0, 100.0, 0.07));
        assert!(!reaches(0.0, 0.0, 0.0));
        // The closed form is `reaches` for every rank of the report's quantiles and more.
        for n in 1..=2_000u64 {
            for q in [0.0, 0.07, 0.14, 0.28, 0.5, 0.9, 0.95, 0.99, 0.999, 1.0] {
                let r = rank(n, q);
                assert!(r == n || reaches(r as f64, n as f64, q), "n {n} q {q}");
                assert!(r == 1 || !reaches((r - 1) as f64, n as f64, q), "n {n} q {q}");
            }
        }
        // Over buckets: empty leading buckets are skipped at q=0.
        assert_eq!(bucket(&[0, 2, 0, 2], 0.0), Some(1));
        assert_eq!(bucket(&[0, 2, 0, 2], 0.5), Some(1));
        assert_eq!(bucket(&[0, 2, 0, 2], 0.51), Some(3));
        assert_eq!(bucket(&[0, 0], 0.5), None);
        // And over a histogram: values below 2 048 µs are exact at three significant digits.
        let mut h = Histogram::<u64>::new_with_bounds(1, 3_600_000_000, 3).unwrap();
        for v in 1..=100u64 {
            h.record(v * 10).unwrap();
        }
        assert_eq!(of_histogram(&h, 0.07), 70);
        assert_eq!(of_histogram(&h, 0.5), 500);
        assert_eq!(of_histogram(&h, 1.0), 1000);
        assert_eq!(of_histogram(&Histogram::<u64>::new(3).unwrap(), 0.5), 0);
    }
}
