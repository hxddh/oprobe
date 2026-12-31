//! Whether a run was the same from beginning to end (18.3).
//!
//! 18.2 said "No finding" of a run whose service took 600 ms for a second and a half, and of
//! one whose latency grew twentyfold: the percentiles of the whole window hide when. This reads
//! the operations slice by slice and says one sentence, never a cause: nothing here knows it.
//!
//! It has to stay quiet on a healthy run, however short, noisy or cold at its start. So a slice
//! is read by the median of the operations in progress in it (a few stragglers do not move
//! it), each against its own kind; the slow stretch has to last, to hold several operations,
//! and to be far outside what the client's own scheduling adds.

use std::collections::HashMap;

use crate::model::Run;

/// Slices of the window.
const SLICES: usize = 40;
/// The shortest slice, and the fewest operations in progress that make its median one.
const MIN_SLICE_S: f64 = 0.1;
const MIN_SLICE_OPS: usize = 5;
/// The fewest slow operations that begin in a slow stretch.
const MIN_SLOW_OPS: usize = 8;
/// The shortest window and the fewest operations that show a course over time.
const MIN_WINDOW_S: f64 = 3.0;
const MIN_OPS: usize = 200;
/// The start of the window that is still warming up: at most this share of it, and this long.
const WARMING_RATIO: f64 = 0.1;
const WARMING_S: f64 = 2.0;
/// How many times as long as in the rest of the run operations take in a slow stretch, by how
/// much more at least, and by how many times the client's scheduling lag (p99).
const SLOW_FACTOR: f64 = 2.5;
const SLOW_MS: f64 = 10.0;
const SLOW_LAG_FACTOR: f64 = 5.0;
/// How many times as long operations take in the last quarter of a run that got slower all
/// along as in its first, and how much longer in each quarter than in the one before.
const RISEN_FACTOR: f64 = 1.5;
const RISING_FACTOR: f64 = 1.1;
/// The shortest slow stretch: long, and a share of the window.
const SLOW_S: f64 = 0.5;
const SLOW_RATIO: f64 = 0.04;

/// A run whose operations took far longer in one part of it.
#[derive(
    Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct Unsteady {
    pub from_s: f64,
    pub to_s: f64,
    /// The median operation there.
    pub slow_ms: f64,
    /// The median operation in the rest of the run (of one that got slower all along, early on).
    pub rest_ms: f64,
    /// It rose over the run to its end, rather than for a while.
    pub rising: bool,
}

struct Op {
    from: f64,
    to: f64,
    ms: f64,
    /// Against the median of its kind.
    times: f64,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

/// When and how much `run` was slower than the rest of itself; `None` when it was steady, when
/// too little of it was recorded to tell, or when its load was meant to change.
pub fn unsteady(run: &Run) -> Option<Unsteady> {
    let r = &run.report;
    let window = r.run.window_s;
    // A client that stood still says so itself, and what it was told to vary, varies.
    if window < MIN_WINDOW_S
        || r.self_stats.stalled(window)
        || r.spec.profile.workload.shape.is_some()
    {
        return None;
    }
    let kind = |o: &crate::model::OpRow| (o.verb().to_owned(), o.bytes().max(1).ilog(4));
    let rows =
        || (run.ops.iter()).filter(|o| o.ok() && o.t_us() >= 0 && (o.t_us() as f64) < window * 1e6);
    let mut kinds: HashMap<(String, u32), Vec<f64>> = HashMap::new();
    for o in rows() {
        // Not its wait for a worker: an open loop's latency counts how late it started.
        let us = o.latency_us().saturating_sub(o.breakdown().queue_us);
        kinds.entry(kind(o)).or_default().push(us as f64 / 1000.0);
    }
    let typical: HashMap<(String, u32), f64> =
        (kinds.into_iter()).map(|(k, v)| (k, median(v))).collect();
    // A sample keeps the slow operations and few of the others: each stands for its own.
    if rows().any(|o| (o.weight() - 1.0).abs() > 1e-9) {
        return None;
    }
    let ops: Vec<Op> = rows()
        .map(|o| {
            let ms = o.latency_us().saturating_sub(o.breakdown().queue_us) as f64 / 1000.0;
            let from = (o.t_us() as f64 + o.breakdown().queue_us as f64) / 1e6;
            Op {
                from,
                to: from + ms / 1000.0,
                ms,
                times: ms / typical[&kind(o)].max(1e-6),
            }
        })
        .collect();
    if ops.len() < MIN_OPS {
        return None;
    }
    let step = (window / SLICES as f64).max(MIN_SLICE_S);
    let n = crate::model::normalize::columns(window, step);
    let mut slices: Vec<Vec<f64>> = vec![Vec::new(); n];
    for o in &ops {
        let first = ((o.from / step) as usize).min(n - 1);
        let last = ((o.to / step) as usize).min(n - 1);
        slices[first..=last]
            .iter_mut()
            .for_each(|s| s.push(o.times));
    }
    let levels: Vec<Option<f64>> = slices
        .into_iter()
        .map(|s| (s.len() >= MIN_SLICE_OPS).then(|| median(s)))
        .collect();
    let warm = ((window * WARMING_RATIO).min(WARMING_S) / step).ceil() as usize;
    let known: Vec<f64> = levels.iter().skip(warm).flatten().copied().collect();
    if known.len() * 2 < n {
        return None;
    }
    let lag = r.self_stats.sched_lag_p99_ms.unwrap_or(0.0);
    let said = |from: usize, to: usize, rising: bool| -> Option<Unsteady> {
        let (from_s, to_s) = (from as f64 * step, (to as f64 * step).min(window));
        let inside = |o: &Op| o.from < to_s && o.to > from_s;
        let of =
            |f: &dyn Fn(&Op) -> bool| median(ops.iter().filter(|o| f(o)).map(|o| o.ms).collect());
        // The slow ones of a slice it began or ended in are there beside fast ones.
        let slow = |o: &Op| inside(o) && o.times >= SLOW_FACTOR / 2.0;
        let (slow_ms, rest_ms) = if rising {
            (of(&inside), of(&|o: &Op| o.from < window / 4.0))
        } else {
            (of(&slow), of(&|o: &Op| !inside(o)))
        };
        // Nearly every operation that began there is slow: a few stragglers side by side fill
        // slice after slice of a run of few workers, and what begins beside them is fast.
        let began = |o: &&Op| o.from >= from_s && o.from < to_s;
        let there = ops.iter().filter(began).count();
        let slower = (ops.iter().filter(began))
            .filter(|o| o.times >= SLOW_FACTOR)
            .count();
        let least = if rising { RISEN_FACTOR } else { SLOW_FACTOR };
        let enough = rising || (slower >= MIN_SLOW_OPS && slower * 4 >= there * 3);
        let far = slow_ms - rest_ms >= SLOW_MS.max(SLOW_LAG_FACTOR * lag);
        (enough && far && rest_ms > 0.0 && slow_ms >= least * rest_ms).then_some(Unsteady {
            from_s,
            to_s,
            slow_ms,
            rest_ms,
            rising,
        })
    };
    // It rose all along: each quarter of the run above the one before it.
    let quarter = known.len() / 4;
    if quarter >= 2 {
        let at = |i: usize| median(known[i * quarter..(i + 1) * quarter].to_vec());
        let q = [at(0), at(1), at(2), at(3)];
        let rose = q.windows(2).all(|w| w[1] >= RISING_FACTOR * w[0]);
        if rose
            && q[3] >= RISEN_FACTOR * q[0]
            && let Some(u) = said(n - n / 4, n, true)
        {
            return Some(u);
        }
    }
    // A stretch of it, past the start.
    let usual = median(known);
    let slow = |i: usize| levels[i].is_some_and(|l| l >= SLOW_FACTOR * usual);
    let long = (SLOW_S.max(window * SLOW_RATIO) / step - 1e-9).ceil() as usize;
    let mut longest: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < n {
        let from = i;
        while i < n && slow(i) {
            i += 1;
        }
        if i - from >= long && from >= warm && longest.is_none_or(|(a, b)| i - from > b - a) {
            longest = Some((from, i));
        }
        i += 1;
    }
    longest.and_then(|(a, b)| said(a, b, false))
}

impl Unsteady {
    /// `from 6.0s to 7.5s operations took 60× as long (median 600ms, 10.0ms in the rest of it)`.
    pub fn sentence(&self) -> String {
        let ms = crate::util::fmt_ms;
        let times = self.slow_ms / self.rest_ms.max(1e-9);
        let times = if times < 10.0 {
            format!("{times:.1}×")
        } else {
            format!("{times:.0}×")
        };
        if self.rising {
            format!(
                "operations slowed down all along, to {times} as long at its end (median {} from {:.1}s on, {} early on)",
                ms(self.slow_ms),
                self.from_s,
                ms(self.rest_ms)
            )
        } else {
            format!(
                "from {:.1}s to {:.1}s operations took {times} as long (median {}, {} in the rest of it)",
                self.from_s,
                self.to_s,
                ms(self.slow_ms),
                ms(self.rest_ms)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small, repeatable source of noise.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        /// Lognormal around 1.
        fn around(&mut self, sigma: f64) -> f64 {
            let (u, v) = (self.next().max(1e-12), self.next());
            (sigma * (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()).exp()
        }
    }

    /// A closed loop of `workers` for `window` seconds whose operations take `ms(t, noise)`.
    fn closed(workers: u64, window: f64, seed: u64, ms: impl Fn(f64, &mut Noise) -> f64) -> Run {
        let mut run = crate::analysis::simulate::tests::straggler_run();
        run.report.run.window_s = window;
        run.ops.clear();
        run.reqs.clear();
        let mut noise = Noise(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut id = 0;
        for _ in 0..workers {
            let mut t = 0.0;
            while t < window {
                let took = ms(t, &mut noise);
                id += 1;
                run.ops.push(crate::analysis::simulate::tests::op(
                    id,
                    (t * 1e6) as i64,
                    (took * 1000.0) as u64,
                ));
                t += took / 1000.0;
            }
        }
        run.report.summary.ops = id;
        run
    }

    #[test]
    fn a_brown_out_and_a_ramp_are_told_with_when_and_how_much() {
        let brown = closed(8, 10.0, 1, |t, n| {
            let base = 10.0 * n.around(0.2);
            if (6.0..7.5).contains(&t) {
                base + 600.0
            } else {
                base
            }
        });
        let u = unsteady(&brown).expect("600 ms for 1.5 s");
        assert!(!u.rising && (5.7..6.3).contains(&u.from_s), "{u:?}");
        assert!((7.4..8.6).contains(&u.to_s), "{u:?}");
        assert!(u.slow_ms > 500.0 && u.rest_ms < 15.0, "{u:?}");
        assert!(
            u.sentence().contains("in the rest of it"),
            "{}",
            u.sentence()
        );
        let ramp = closed(8, 8.0, 2, |t, n| (10.0 + 25.0 * t) * n.around(0.2));
        let u = unsteady(&ramp).expect("10 ms to 210 ms");
        assert!(u.rising && u.slow_ms > 3.0 * u.rest_ms, "{u:?}");
        assert!(u.sentence().contains("all along"), "{}", u.sentence());
        // Already slow when the window opened.
        let late = closed(8, 8.0, 3, |t, n| (90.0 + 20.0 * t) * n.around(0.1));
        assert!(unsteady(&late).is_some_and(|u| u.rising));
    }

    /// 18.3 said it only when nothing else was found.
    #[test]
    fn beside_a_finding_it_is_said_after_it() {
        let mut run = closed(8, 10.0, 1, |t, _| {
            if (6.0..7.5).contains(&t) { 600.0 } else { 10.0 }
        });
        run.report.findings = vec![crate::model::Finding {
            code: "repeated_reads".into(),
            cause: "The same bytes are read again.".into(),
            ..Default::default()
        }];
        run.report.open_loop = None;
        run.report.run.partial = None;
        crate::model::build::finish(&mut run);
        let v = &run.report.verdict;
        assert_eq!(run.report.findings.len(), 1);
        assert!(v.unsteady.is_some());
        assert!(
            v.headline
                .starts_with("The same bytes are read again. The run was not steady: from 6."),
            "{}",
            v.headline
        );
    }

    /// Healthy runs, short and long, quiet and noisy, with a tail, cold at the start.
    #[test]
    fn a_healthy_run_is_steady_whatever_its_noise() {
        for seed in 1..=60 {
            for (workers, window) in [(1, 5.0), (4, 3.0), (8, 5.0), (16, 10.0), (32, 4.0)] {
                for sigma in [0.1, 0.5, 1.0] {
                    let tail = closed(workers, window, seed, |t, n| {
                        let warm = 1.0 + 8.0 * (-t / 0.15).exp();
                        let hit = if n.next() < 0.03 { 40.0 } else { 1.0 };
                        10.0 * n.around(sigma) * warm * hit
                    });
                    let u = unsteady(&tail);
                    assert!(
                        u.is_none(),
                        "seed {seed} -c {workers} {window} s σ {sigma}: {u:?}"
                    );
                }
            }
        }
    }

    /// A few operations stuck at one moment, a mix of kinds that alternates, and too short a run.
    #[test]
    fn what_is_not_the_run_getting_slower_is_not_told() {
        let one_hang = closed(8, 10.0, 3, |t, n| {
            if (4.0..4.02).contains(&t) && n.next() < 0.3 {
                2000.0
            } else {
                10.0
            }
        });
        assert_eq!(unsteady(&one_hang), None);
        let short = closed(8, 2.0, 4, |t, _| if t > 1.0 { 300.0 } else { 10.0 });
        assert_eq!(unsteady(&short), None);
        let mut mixed = closed(8, 10.0, 5, |t, _| {
            if (5.0..7.0).contains(&t) { 200.0 } else { 10.0 }
        });
        for o in &mut mixed.ops {
            if o.latency_us > 100_000 {
                (o.verb, o.bytes) = ("write".into(), 64 << 20);
            }
        }
        assert_eq!(unsteady(&mixed), None, "large writes take longer");
    }
}
