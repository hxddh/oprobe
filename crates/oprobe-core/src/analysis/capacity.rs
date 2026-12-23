//! Capacity model: where the service starts to throttle.
//!
//! [`estimate`] reconstructs the requests in flight over time from the request rows (start and
//! end times), then finds the in-flight level at which the service starts throttling: the
//! lowest level whose arrivals are throttled, bracketed by the highest level whose arrivals are
//! served cleanly ([`Ceiling`]). It also measures how many requests one operation keeps in
//! flight ([`OpShape`]: a parquet scan issues a HEAD, a footer read, then 4 parallel column
//! reads, so it peaks at 4, not at its 6.3 requests per op). The ceiling is never derived from
//! mean latency × rate.
//!
//! Findings report the fitted model as evidence only; sizing a change is `oprobe prove`'s job
//! (a single run varies no load).

use std::collections::{BTreeMap, HashMap};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::hypothesis::{Hypothesis, HypothesisKind};
pub(crate) use super::limits::FitInputs;
use crate::model::{OpRow, ReqRow};

/// Serialize a whole-number `f64` (an in-flight level) as an integer.
fn ser_whole<S: serde::Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u64(if v.is_finite() && *v > 0.0 {
        v.round() as u64
    } else {
        0
    })
}

/// Which rows [`estimate`] reads: requests that started in `[from_us, to_us)` (µs from the
/// measurement window start; warmup rows are negative).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from_us: i64,
    pub to_us: i64,
}

impl Window {
    /// The measurement window of a run (`report.run.window_s`).
    pub fn measured(window_s: f64) -> Self {
        Self {
            from_us: 0,
            to_us: (window_s.max(0.0) * 1e6).ceil() as i64,
        }
    }

    /// Every row, warmup included.
    #[cfg(test)]
    pub(crate) fn all() -> Self {
        Self {
            from_us: i64::MIN,
            to_us: i64::MAX,
        }
    }

    fn contains(&self, t_us: i64) -> bool {
        t_us >= self.from_us && t_us < self.to_us
    }
}

/// The in-flight level the service accepts before it throttles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ceiling {
    /// In-flight requests the service accepts: the in-flight hypothesis's ceiling (the
    /// likeliest split, moved past the clean levels just above it); `lo ≤ inflight_count < hi`.
    #[serde(rename = "inflight_count", serialize_with = "ser_whole")]
    #[schemars(with = "u64")]
    pub requests: f64,
    /// Lowest level the limit may lie at: the lowest split about as likely as the best, less
    /// one level of client-side measurement error.
    #[serde(rename = "lo_inflight_count", serialize_with = "ser_whole")]
    #[schemars(with = "u64")]
    pub lo: f64,
    /// First level clearly throttled above every plausible split, plus one level of
    /// measurement error (the limit is in `[lo, hi)`).
    #[serde(rename = "hi_inflight_count", serialize_with = "ser_whole")]
    #[schemars(with = "u64")]
    pub hi: f64,
}

/// Request concurrency of one operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OpShape {
    /// Backend requests per operation (mean, retries included).
    #[serde(rename = "requests_per_op_mean")]
    pub requests_per_op: f64,
    /// The most requests one operation had in flight at once (the maximum over operations:
    /// on a busy client the parallel reads of an op often fail to overlap, and a p95 then
    /// under-counts the burst the server sees).
    #[serde(rename = "peak_inflight_per_op_count", serialize_with = "ser_whole")]
    #[schemars(with = "u64")]
    pub peak_inflight_per_op: f64,
    /// Requests one operation keeps in flight on average over its lifetime.
    #[serde(rename = "inflight_per_op_mean")]
    pub mean_inflight_per_op: f64,
    /// Share of operation time with exactly one request in flight (1 = strictly sequential).
    #[serde(rename = "sequential_ratio")]
    pub sequential_fraction: f64,
    /// Operations the shape was measured over.
    pub ops_count: u64,
    /// Logical bytes per operation (mean).
    #[serde(default)]
    pub bytes_per_op_mean: f64,
}

/// Arrivals at one in-flight level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InflightLevel {
    /// Requests in flight when a request arrived (itself included).
    pub inflight_count: u64,
    pub requests_count: u64,
    pub throttled_count: u64,
}

/// What the rows showed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Observed {
    pub window_s: f64,
    pub requests_count: u64,
    /// Requests answered 429 / 503.
    pub throttled_requests_count: u64,
    pub peak_inflight_count: u64,
    /// Time-weighted mean of requests in flight.
    pub inflight_mean: f64,
    /// Highest level a request arrived at and was served cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_clean_inflight_count: Option<u64>,
    /// Lowest level a request arrived at and was throttled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_throttled_inflight_count: Option<u64>,
    /// Operations in flight on average (≈ the workers of a closed-loop run).
    pub ops_inflight_mean: f64,
    /// Operations in flight on average, retry backoff left out: the time operations were
    /// served, which throughput scales with (backoff is waiting, not work; A3).
    #[serde(default)]
    pub ops_service_inflight_mean: f64,
    /// Successful operations per second.
    pub ops_per_s: f64,
    /// Arrivals per in-flight level (the evidence of the ceiling).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<InflightLevel>,
}

/// How far to trust the estimate.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    #[default]
    Low,
    Medium,
    High,
}

/// How much load the target takes (design v4 §3); `report.capacity`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Capacity {
    /// In-flight requests the server accepts before it throttles (none: no throttling seen,
    /// or throttling unrelated to concurrency).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inflight_ceiling: Option<Ceiling>,
    /// The fitted rate limit (requests per second) when the selected hypothesis is a rate
    /// limit (the lowest rate of a time-varying one); never the observed throughput.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_ceiling_requests_per_s: Option<f64>,
    pub per_op: OpShape,
    pub observed: Observed,
    pub confidence: Confidence,
    /// Why the confidence is what it is.
    pub confidence_reason: String,
    /// Competing limit models, the selected one first (design v5 §4).
    #[serde(default)]
    pub hypotheses: Vec<super::hypothesis::Hypothesis>,
}

use super::limits::server_interval as interval;

/// Peak concurrency and time with exactly one in flight, over `iv` (sorted or not).
fn sweep(iv: &[(i64, i64)]) -> (u64, i64, i64) {
    let mut ev: Vec<(i64, i32)> = Vec::with_capacity(iv.len() * 2);
    for (s, e) in iv {
        ev.push((*s, 1));
        ev.push((*e, -1));
    }
    // Ends before starts at the same instant.
    ev.sort_unstable();
    let (mut cur, mut peak, mut single, mut busy) = (0i64, 0i64, 0i64, 0i64);
    let mut last = ev.first().map_or(0, |e| e.0);
    for (t, d) in ev {
        if cur == 1 {
            single += t - last;
        }
        if cur >= 1 {
            busy += t - last;
        }
        last = t;
        cur += i64::from(d);
        peak = peak.max(cur);
    }
    (peak.max(0) as u64, single, busy)
}

/// The per-operation request concurrency of the rows.
fn op_shape(reqs: &[&ReqRow], ops: &[&OpRow]) -> OpShape {
    // Ordered: the float sums below come out the same on every run (U9).
    let mut by_op: BTreeMap<u64, Vec<(i64, i64)>> = BTreeMap::new();
    for q in reqs.iter().filter(|q| q.op_id() != 0) {
        by_op.entry(q.op_id()).or_default().push(interval(q));
    }
    if by_op.is_empty() {
        return OpShape::default();
    }
    let latency: HashMap<u64, u64> = ops.iter().map(|o| (o.op_id(), o.latency_us())).collect();
    let mut peaks = Vec::with_capacity(by_op.len());
    let (mut single_total, mut span_total, mut inflight_total) = (0f64, 0f64, 0f64);
    for (id, iv) in &by_op {
        let (peak, single, busy) = sweep(iv);
        peaks.push(peak as f64);
        let req_time: i64 = iv.iter().map(|(s, e)| e - s).sum();
        let span = latency
            .get(id)
            .map(|l| *l as f64)
            .filter(|l| *l > 0.0)
            .unwrap_or(busy as f64)
            .max(busy as f64)
            .max(1.0);
        single_total += single as f64;
        span_total += span;
        inflight_total += req_time as f64 / span;
    }
    let n = by_op.len() as f64;
    let requests_per_op = if ops.is_empty() {
        reqs.iter().filter(|q| q.op_id() != 0).count() as f64 / n
    } else {
        ops.iter().map(|o| o.requests() as f64).sum::<f64>() / ops.len() as f64
    };
    OpShape {
        requests_per_op,
        peak_inflight_per_op: peaks.iter().copied().fold(1.0, f64::max),
        mean_inflight_per_op: inflight_total / n,
        sequential_fraction: (single_total / span_total).clamp(0.0, 1.0),
        ops_count: by_op.len() as u64,
        bytes_per_op_mean: if ops.is_empty() {
            0.0
        } else {
            ops.iter().map(|o| o.bytes() as f64).sum::<f64>() / ops.len() as f64
        },
    }
}

/// Estimate the capacity from a run's rows (requests that started in `window`).
pub fn estimate(reqs: &[ReqRow], ops: &[OpRow], window: Window) -> Capacity {
    estimate_with(reqs, ops, window, &FitInputs::default())
}

/// The estimate of a run's rows, fitted with what its report measured of the client (its CPU,
/// whether it saturated, its scheduler lag): the report's own capacity, again.
pub fn estimate_of(run: &crate::model::Run) -> Capacity {
    estimate_with(
        &run.reqs,
        &run.ops,
        Window::measured(run.report.run.window_s),
        &FitInputs::of(&run.report.self_stats),
    )
}

/// The limit models fitted to the rows of `window` (design v5 §4), the selected one first.
pub(crate) fn fit(
    reqs: &[ReqRow],
    ops: &[OpRow],
    window: Window,
    inputs: &FitInputs,
) -> Vec<Hypothesis> {
    super::limits::fit(reqs, ops, (window.from_us, window.to_us), inputs)
}

/// [`estimate`] with what the rows do not carry (the client's CPU): the in-flight ceiling,
/// the per-op shape and the fitted limit models. The ceiling (and the rate) are kept only
/// when the selected hypothesis asserts them: a rate limit is never reported as an in-flight
/// ceiling (A1), and random throttling sets no rate (A5).
pub(crate) fn estimate_with(
    reqs: &[ReqRow],
    ops: &[OpRow],
    window: Window,
    inputs: &FitInputs,
) -> Capacity {
    let mut c = estimate_ceiling(reqs, ops, window, inputs);
    c.hypotheses = fit(reqs, ops, window, inputs);
    c.reconcile();
    c
}

fn estimate_ceiling(all: &[ReqRow], ops: &[OpRow], window: Window, inputs: &FitInputs) -> Capacity {
    let reqs: Vec<&ReqRow> = all.iter().filter(|q| window.contains(q.t_us())).collect();
    let ops: Vec<&OpRow> = ops.iter().filter(|o| window.contains(o.t_us())).collect();
    let mut cap = Capacity {
        per_op: op_shape(&reqs, &ops),
        ..Default::default()
    };
    if reqs.is_empty() {
        cap.confidence_reason = "no request rows in the window".into();
        return cap;
    }
    // Arrival levels: requests in flight when each request arrived (itself included), those
    // that started before the window and still ran in it included (9.7 A1: they were cut
    // with the rows, so a window that starts mid-run read levels 1, 2, 3… at its start, and
    // a cap's throttles there read as throttles far below it). They are in flight; they are
    // not arrivals of the window.
    let iv: Vec<(i64, i64)> = reqs.iter().map(|q| interval(q)).collect();
    // Counted from the window's first arrival (9.8 A3: issued before the window, reaching the
    // server after it opened, a request was dropped).
    let carried = super::limits::carried_intervals(all, &reqs, |t| window.contains(t));
    // The one kernel of capacity and limits (its bursts read in the server's order): each
    // arrival's level, and the in-flight count over time (peak, mean) from the same sweep,
    // carried requests included from the window's first arrival.
    let inflight = super::limits::arrival_levels(
        &reqs,
        &iv,
        &carried,
        super::limits::Burst::for_lag(inputs.sched_lag_p99_us),
    );
    let (first, end_t) = (inflight.from_us, inflight.to_us);
    let level = &inflight.levels;
    let mut levels: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    for (i, l) in level.iter().enumerate() {
        let e = levels.entry(u64::from(*l)).or_default();
        e.0 += 1;
        if reqs[i].is_throttle() {
            e.1 += 1;
        }
    }
    let span_us = match (window.from_us, window.to_us) {
        (i64::MIN, _) | (_, i64::MAX) => (end_t - first).max(1),
        (a, b) => (b - a).max(1),
    };
    let window_s = span_us as f64 / 1e6;
    let throttled: u64 = levels.values().map(|v| v.1).sum();
    let ok_ops = ops.iter().filter(|o| o.ok()).count() as f64;
    let ops_busy: f64 = ops.iter().map(|o| o.latency_us() as f64).sum();
    let ops_service: f64 = ops
        .iter()
        .map(|o| o.latency_us().saturating_sub(o.breakdown().retry_us) as f64)
        .sum();
    cap.observed = Observed {
        window_s,
        requests_count: reqs.len() as u64,
        throttled_requests_count: throttled,
        peak_inflight_count: inflight.peak,
        inflight_mean: inflight.mean(),
        max_clean_inflight_count: levels
            .iter()
            .rev()
            .find(|(_, v)| v.0 > v.1)
            .map(|(l, _)| *l),
        min_throttled_inflight_count: levels.iter().find(|(_, v)| v.1 > 0).map(|(l, _)| *l),
        ops_inflight_mean: ops_busy / span_us as f64,
        ops_service_inflight_mean: ops_service / span_us as f64,
        ops_per_s: ok_ops / window_s,
        levels: levels
            .iter()
            .map(|(l, (n, t))| InflightLevel {
                inflight_count: *l,
                requests_count: *n,
                throttled_count: *t,
            })
            .collect(),
    };
    if throttled == 0 {
        cap.confidence = if reqs.len() >= 1000 {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        cap.confidence_reason = format!(
            "no throttling up to {} requests in flight: the ceiling is above that",
            cap.observed.peak_inflight_count
        );
        return cap;
    }
    let waves = throttle_waves(&reqs, &iv);
    let (ceiling, errors) = match find_ceiling(&levels, waves) {
        Some(c) => c,
        None => {
            cap.confidence = Confidence::Low;
            cap.confidence_reason = format!(
                "{throttled} throttled responses at every in-flight level: throttling does not follow concurrency (a rate limit?)"
            );
            return cap;
        }
    };
    let near = |l: u64| (l as f64) >= ceiling.lo - 2.0 && (l as f64) <= ceiling.hi + 2.0;
    let near_clean: u64 = levels
        .iter()
        .filter(|(l, _)| near(**l))
        .map(|(_, v)| v.0 - v.1)
        .sum();
    let near_thr: u64 = levels
        .iter()
        .filter(|(l, _)| near(**l))
        .map(|(_, v)| v.1)
        .sum();
    let misclass = errors as f64 / reqs.len() as f64;
    let width = ceiling.hi - ceiling.lo;
    // The bracket carries one level of measurement error on each side (`find_ceiling`).
    cap.confidence = if near_thr >= 20 && near_clean >= 20 && misclass <= 0.05 && width <= 4.0 {
        Confidence::High
    } else if throttled >= 5 && misclass <= 0.15 && width <= (0.2 * ceiling.lo).max(4.0) + 2.0 {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    cap.confidence_reason = format!(
        "throttling starts between {:.0} and {:.0} requests in flight ({near_clean} clean and {near_thr} throttled arrivals near the boundary; {:.1}% of arrivals on the wrong side)",
        ceiling.lo,
        ceiling.hi,
        misclass * 100.0
    );
    cap.inflight_ceiling = Some(ceiling);
    cap
}

/// The threshold level `k` that best separates clean arrivals (at `≤ k`) from throttled ones
/// (at `> k`), and how many arrivals fall on the wrong side. Client-side timing blurs the
/// boundary by a level or two, so the bracket is read from the per-level throttle share around
/// `k`: `lo` is the highest level at or below `k` where at most 10 % of (≥ 3) arrivals were
/// throttled, `hi` the lowest level above `lo` where at least half of them were. `None` when no
/// throttled arrival lies above the best threshold.
/// The highest class-balanced error a ceiling split may have (1.0 = no better than no split).
const MAX_SPLIT_COST: f64 = 0.75;

/// Log-likelihood within which a split is as plausible as the best (≈ a 95 % interval).
const PLAUSIBLE_SPLIT_LL: f64 = 2.0;

/// The plausible splits of `lv` (`(level, clean, throttled)`, in level order) around the
/// ceiling kernel's ([`super::limits::inflight_ceiling`]): `(lowest, highest)` of the levels
/// whose split is within [`PLAUSIBLE_SPLIT_LL`] of the likeliest (`best`) by the same
/// likelihood.
///
/// `waves` is how many times the service throttled ([`throttle_waves`]). The throttles of one
/// wave are one event, seen in an order that need not be the server's: they do not count as
/// many (issue #68: two macOS runs whose throttles all came from a wave or two of 48 requests,
/// spread over a client that was held up, bracketed a limit of 24 at 13–21 and 15–19).
fn plausible_splits(lv: &[(u64, u64, u64)], best: u64, waves: u64) -> (u64, u64) {
    let lls: Vec<(u64, f64)> = super::limits::level_splits(lv)
        .map(|(l, s)| (l, s.ll()))
        .collect();
    let throttled: u64 = lv.iter().map(|x| x.2).sum();
    let per_wave = (throttled as f64 / waves.max(1) as f64).max(1.0);
    let Some(top) = lls.iter().find(|(l, _)| *l == best).map(|x| x.1) else {
        return (best, best);
    };
    let plausible = lls
        .iter()
        .filter(|(_, ll)| *ll >= top - PLAUSIBLE_SPLIT_LL * per_wave)
        .map(|(l, _)| *l);
    let low = plausible.clone().min().unwrap_or(best);
    let high = plausible.max().unwrap_or(best);
    (low, high)
}

/// How many times the service throttled: the throttled requests in flight together with the
/// first of them are one wave (never a chain of them: steady throttling is many).
fn throttle_waves(reqs: &[&ReqRow], iv: &[(i64, i64)]) -> u64 {
    let mut t: Vec<(i64, i64)> = reqs
        .iter()
        .zip(iv)
        .filter(|(q, _)| q.is_throttle())
        .map(|(_, x)| *x)
        .collect();
    t.sort_unstable();
    let (mut n, mut end) = (0, i64::MIN);
    for (s, e) in t {
        if s > end {
            (n, end) = (n + 1, e);
        }
    }
    n
}

fn find_ceiling(levels: &BTreeMap<u64, (u64, u64)>, waves: u64) -> Option<(Ceiling, u64)> {
    let lv: Vec<(u64, u64, u64)> = levels.iter().map(|(l, (n, t))| (*l, n - t, *t)).collect();
    let total_clean: u64 = lv.iter().map(|x| x.1).sum();
    let total_thr: u64 = lv.iter().map(|x| x.2).sum();
    // The split minimises the class-balanced error: throttled responses are usually a small
    // minority (11 of ~2000 requests on a parquet lab), and client-side in-flight levels read a
    // little high, so with equal weights "no split" wins and throttling looks unrelated to load.
    // Each class weighs 1/its size, so a throttled response below the split costs as much as
    // the clean requests above it in proportion.
    let (wt, wc) = (
        1.0 / total_thr.max(1) as f64,
        1.0 / total_clean.max(1) as f64,
    );
    // k = 0 (everything throttled-side) first, then each observed level.
    let mut best = (1.0f64, 0u64, total_clean);
    let (mut thr_below, mut clean_below) = (0u64, 0u64);
    for (l, c, t) in &lv {
        thr_below += t;
        clean_below += c;
        let clean_above = total_clean - clean_below;
        let cost = thr_below as f64 * wt + clean_above as f64 * wc;
        if cost < best.0 - 1e-12 {
            best = (cost, *l, thr_below + clean_above);
        }
    }
    let (cost, _, errors) = best;
    // No split (cost 1.0) explains throttling unrelated to load just as well; a ceiling needs a
    // split that clearly separates the classes (balanced accuracy above 62.5 %).
    if cost > MAX_SPLIT_COST {
        return None;
    }
    // Where the split lies is a question of rates, not of counts: the level at which the
    // throttled share jumps (a two-rate Bernoulli likelihood). The balanced cost above decides
    // only whether there is a ceiling at all. With a dozen throttled responses each weighs as
    // much as hundreds of clean requests there, so on a loaded machine — where the client's
    // in-flight count also reads a level or more low now and then — five stray throttles at
    // 18–23 (≈ 0.7 % of those levels, against 25–60 % from 24 on) pulled the split down to
    // 17 on a lab limited at 24.
    // One kernel with the in-flight hypothesis (11.0 D5): its split `k` and its ceiling, `k`
    // moved past the clean levels just above it.
    let (k, ceiling, _) = super::limits::inflight_ceiling(&lv)?;
    let (k_low, k_high) = plausible_splits(&lv, k, waves);
    // The client's in-flight count is a level or so off the server's now and then (coarse
    // scheduling on Windows and macOS, a loaded machine), both ways: a few throttles land below
    // the limit, a few clean arrivals above it. Near the limit, levels have few arrivals, so
    // the best split can err either way by a level or two (17–22 and 25 on a lab limited at 24).
    // The bracket therefore spans every split about as likely as the best (profile likelihood
    // within 2: ≈ 95 %): `lo` is the lowest of them, `hi` the first clearly throttled level
    // above the highest — and above the levels just past the best split that still served
    // ≥ 90 % of their (≥ 3) arrivals cleanly.
    let k_hi = ceiling.max(k_high);
    // A throttled arrival must exist above the split, or throttling does not follow load.
    lv.iter().find(|(l, _, t)| *l > k && *t > 0)?;
    let share = |c: u64, t: u64| t as f64 / (c + t).max(1) as f64;
    let above = k_hi.max(k_low);
    // `hi` is where throttling is the rule: a level above the split with ≥ 3 arrivals, at least
    // half of them throttled. Near the top the levels hold an arrival or two each, so sparse
    // levels are pooled upward until they hold 3: a single arrival (or a lone stray throttle)
    // never decides where throttling starts. When no level or pool above the split is mostly
    // throttled, the run never showed where throttling becomes the rule: the bracket reaches
    // the highest level observed (wide, so the confidence says so).
    let pooled = || {
        let (mut c0, mut t0) = (0u64, 0u64);
        lv.iter().filter(|x| x.0 > above).find_map(|(l, c, t)| {
            c0 += c;
            t0 += t;
            if c0 + t0 < 3 {
                return None;
            }
            let clear = share(c0, t0) >= 0.5;
            (c0, t0) = (0, 0);
            clear.then_some(*l)
        })
    };
    let hi = lv
        .iter()
        .find(|(l, c, t)| *l > above && c + t >= 3 && share(*c, *t) >= 0.5)
        .map(|x| x.0)
        .or_else(pooled)
        .unwrap_or_else(|| lv.last().map_or(above, |x| x.0).max(above));
    // The client's count is a level off the server's now and then, either way, and near the
    // limit the levels hold a handful of arrivals each: whether 24 or 25 was the last clean
    // level is within that error (CI: a clean 23, 24 and 25 on a lab limited at 24, a loaded
    // machine's lone throttles at 21–23). The bracket includes one level of it on each side;
    // the estimate stays the ceiling kernel's.
    // A level with fewer than 3 arrivals is no evidence that it was clean (the same rule as
    // above): the bracket starts from the highest level at or below `k_low` that has 3 (macOS
    // CI: 2 clean arrivals each at 25 and 26 put `lo` at 25 on a lab limited at 24).
    let supported = lv
        .iter()
        .filter(|(l, c, t)| *l <= k_low && c + t >= 3)
        .map(|(l, _, _)| *l)
        .max()
        .unwrap_or(k_low);
    let lo = supported.saturating_sub(1);
    let hi = hi + 1;
    Some((
        Ceiling {
            requests: (ceiling as f64).clamp(lo as f64, (hi - 1) as f64),
            lo: lo as f64,
            hi: hi as f64,
        },
        errors,
    ))
}

impl Capacity {
    /// The selected limit model.
    pub(crate) fn selected(&self) -> Option<&Hypothesis> {
        super::hypothesis::selected(&self.hypotheses)
    }

    /// The selected limit model when its confidence is medium or high.
    pub(crate) fn asserted(&self) -> Option<&Hypothesis> {
        super::hypothesis::asserted(&self.hypotheses)
    }

    /// Make the 4.x fields agree with the selected hypothesis.
    fn reconcile(&mut self) {
        let Some(sel) = self.selected().cloned() else {
            return;
        };
        match sel.kind {
            HypothesisKind::InflightLimit => {
                self.rate_ceiling_requests_per_s = None;
                // One ceiling: the hypothesis's. The chart's is the same number from the same
                // kernel (`limits::inflight_ceiling`, 11.0 D5), and its bracket holds it, so
                // nothing is widened (9.7 A4 to 10.1: the chart read the likeliest split, the
                // hypothesis that split moved past the clean levels above it, and the bracket
                // was stretched to hold both). The confidence is the lower of the two.
                if let (Some(ceil), Some(c)) = (
                    self.inflight_ceiling.as_mut(),
                    sel.params.ceiling_inflight_count,
                ) {
                    ceil.requests = c as f64;
                    if sel.confidence < self.confidence {
                        self.confidence = sel.confidence;
                        self.confidence_reason = sel.evidence.join("; ");
                    } else if self.confidence < sel.confidence {
                        // And the finding's: it reads the hypothesis (9.8 A2: a High finding
                        // sat beside a Low chart).
                        let low = self.confidence;
                        if let Some(h) = self.hypotheses.iter_mut().find(|h| h.selected) {
                            h.confidence = low;
                        }
                    }
                } else if let Some(c) = sel.params.ceiling_inflight_count {
                    self.inflight_ceiling = Some(Ceiling {
                        requests: c as f64,
                        lo: c as f64,
                        hi: c as f64 + 1.0,
                    });
                    self.confidence = sel.confidence;
                    self.confidence_reason = sel.evidence.join("; ");
                }
            }
            HypothesisKind::RateLimit | HypothesisKind::TimeVarying => {
                self.inflight_ceiling = None;
                self.rate_ceiling_requests_per_s = sel.params.requests_per_s;
                self.confidence = sel.confidence;
                self.confidence_reason = sel.evidence.join("; ");
            }
            HypothesisKind::KeyLimit | HypothesisKind::ClientBound => {
                self.inflight_ceiling = None;
                self.rate_ceiling_requests_per_s = None;
                self.confidence = sel.confidence;
                self.confidence_reason = sel.evidence.join("; ");
            }
            HypothesisKind::Queueing | HypothesisKind::BandwidthCap | HypothesisKind::None => {
                self.rate_ceiling_requests_per_s = None;
                if self.hypotheses.iter().any(|h| {
                    matches!(
                        h.kind,
                        HypothesisKind::InflightLimit | HypothesisKind::RateLimit
                    )
                }) {
                    // The throttle family was fitted and throttling follows no limit (random
                    // 503s): no ceiling either.
                    self.inflight_ceiling = None;
                    self.confidence = sel.confidence;
                    self.confidence_reason = sel.evidence.join("; ");
                } else if sel.kind != HypothesisKind::None {
                    self.confidence_reason = sel.evidence.join("; ");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::outliers::test_req;

    /// 9.7 A4: the chart's ceiling is the finding's. The selected hypothesis moved past a
    /// level served cleanly (25) while the estimate kept the split (24), and its confidence
    /// was the estimate's own.
    #[test]
    fn the_chart_and_the_finding_read_one_ceiling() {
        use crate::analysis::hypothesis::HypothesisParams;
        let mut c = Capacity {
            inflight_ceiling: Some(Ceiling {
                requests: 24.0,
                lo: 23.0,
                hi: 26.0,
            }),
            confidence: Confidence::High,
            hypotheses: vec![Hypothesis {
                kind: HypothesisKind::InflightLimit,
                params: HypothesisParams {
                    ceiling_inflight_count: Some(25),
                    ..Default::default()
                },
                confidence: Confidence::Medium,
                selected: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        c.reconcile();
        let ceil = c.inflight_ceiling.unwrap();
        assert_eq!((ceil.requests, ceil.lo, ceil.hi), (25.0, 23.0, 26.0));
        assert_eq!(c.confidence, Confidence::Medium);
        // 9.8 A2: and the other way, the finding (which reads the hypothesis) as well.
        c.confidence = Confidence::Low;
        c.reconcile();
        assert_eq!(c.selected().unwrap().confidence, Confidence::Low);
    }

    /// 11.0 D5: the chart's ceiling (the estimate, before `reconcile`) and the hypothesis's
    /// are one number from one kernel, and the bracket holds it: nothing is left to widen.
    #[test]
    fn the_estimate_and_the_fit_read_one_ceiling_by_construction() {
        // The 9.7 A4 shape: the likeliest split is 20, and level 21 above it was served
        // cleanly but for one throttle in ten; the hypothesis moves past it to 21, the chart
        // kept 20 and `reconcile` had to overwrite it.
        let mut slots = vec![(20, false); 30];
        slots.extend([(21, false); 3]);
        slots.extend([(21, true), (22, true), (22, false)]);
        slots.extend([(23, true); 4]);
        let reqs = staircases(&slots);
        let inputs = FitInputs::default();
        let est = estimate_ceiling(&reqs, &[], Window::all(), &inputs);
        let hyps = fit(&reqs, &[], Window::all(), &inputs);
        let c = hyps
            .iter()
            .find(|h| h.kind == HypothesisKind::InflightLimit)
            .and_then(|h| h.params.ceiling_inflight_count)
            .expect("an in-flight hypothesis");
        let ce = est.inflight_ceiling.expect("a ceiling");
        assert_eq!(c, 21, "{:?}", est.observed.levels);
        assert_eq!(ce.requests, c as f64, "{ce:?} vs {c}");
        assert!(ce.lo <= ce.requests && ce.requests < ce.hi, "{ce:?}");
        let mut seen = 0;
        for (workers, limit, shape) in [
            (30usize, 24usize, &[1usize][..]),
            (8, 24, &[1, 1, 4][..]),
            (40, 24, &[1, 2][..]),
            (20, 12, &[1][..]),
            (16, 20, &[2, 1][..]),
            (60, 32, &[1][..]),
        ] {
            for (ms, ops_per_worker) in [(5u64, 60usize), (3, 40), (7, 25)] {
                let (reqs, ops) = synthetic(workers, limit, shape, ms, ops_per_worker);
                let inputs = FitInputs::default();
                let est = estimate_ceiling(&reqs, &ops, Window::all(), &inputs);
                let hyps = fit(&reqs, &ops, Window::all(), &inputs);
                let Some(c) = hyps
                    .iter()
                    .find(|h| h.kind == HypothesisKind::InflightLimit)
                    .and_then(|h| h.params.ceiling_inflight_count)
                else {
                    continue;
                };
                let Some(ce) = est.inflight_ceiling else {
                    continue;
                };
                seen += 1;
                let case = format!("{workers} workers, limit {limit}, {shape:?}, {ms} ms");
                assert_eq!(ce.requests, c as f64, "{case}: {ce:?} vs {c}");
                assert!(
                    ce.lo <= ce.requests && ce.requests < ce.hi,
                    "{case}: {ce:?}"
                );
            }
        }
        assert!(seen >= 6, "{seen}");
    }

    /// Requests that arrive at known levels: each slot `(top, throttled)` starts `top`
    /// requests 300 µs apart (each its own burst), the first `top − 1` served for 50 ms, so the
    /// j-th arrives at level j; the last is throttled (answered in 30 µs) or served.
    fn staircases(slots: &[(usize, bool)]) -> Vec<ReqRow> {
        let mut out = Vec::new();
        for (s, (top, thr)) in slots.iter().enumerate() {
            let t0 = s as i64 * 100_000;
            for j in 0..*top {
                let mut q = test_req(t0 + j as i64 * 300, 50_000 - j as u64 * 300);
                q.op_id = out.len() as u64 + 1;
                if *thr && j + 1 == *top {
                    q.status = 503;
                    q.ttfb_us = 20;
                    q.total_us = 30;
                }
                out.push(q);
            }
        }
        out
    }

    /// 11.0 D5: the in-flight count over time and the arrival levels are one sweep: no
    /// request arrives at a level above the peak. A clean request stamped in the burst of
    /// a throttled one that has already been answered arrives with it at the server, at
    /// level 2; a separate sweep over the stamps read a peak of 1.
    #[test]
    fn no_arrival_is_above_the_peak() {
        let mut thr = test_req(1_000, 30);
        thr.status = 503;
        thr.ttfb_us = 20;
        thr.op_id = 1;
        let mut clean = test_req(1_100, 5_000);
        clean.op_id = 2;
        let c = estimate(&[thr, clean], &[], Window::all());
        let top = c.observed.levels.iter().map(|l| l.inflight_count).max();
        assert_eq!(top, Some(2), "{:?}", c.observed.levels);
        assert!(
            c.observed.peak_inflight_count >= 2,
            "peak {} below an arrival at 2",
            c.observed.peak_inflight_count
        );
    }

    /// A closed-loop run against a server that throttles above `limit` in flight: `workers`
    /// workers, each op issuing `shape` (sequential groups of parallel requests) of `ms` each;
    /// a throttled request is answered in 0.2 ms. Simulated in time order.
    pub(crate) fn synthetic(
        workers: usize,
        limit: usize,
        shape: &[usize],
        ms: u64,
        ops_per_worker: usize,
    ) -> (Vec<ReqRow>, Vec<OpRow>) {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        struct W {
            op_id: u64,
            op_start: i64,
            group: usize,
            requests: u32,
            throttled: bool,
            done: usize,
        }
        let mut reqs = Vec::new();
        let mut ops = Vec::new();
        let mut inflight: Vec<i64> = Vec::new();
        let mut next_id = 1u64;
        let mut ws: Vec<W> = Vec::new();
        let mut heap = BinaryHeap::new();
        for w in 0..workers {
            let t = w as i64 * 37;
            ws.push(W {
                op_id: next_id,
                op_start: t,
                group: 0,
                requests: 0,
                throttled: false,
                done: 0,
            });
            next_id += 1;
            heap.push(Reverse((t, w)));
        }
        while let Some(Reverse((t, w))) = heap.pop() {
            let st = &mut ws[w];
            if st.group == shape.len() {
                let mut o = crate::analysis::simulate::tests::op(
                    st.op_id,
                    st.op_start,
                    (t - st.op_start) as u64,
                );
                o.requests = st.requests;
                o.throttled = st.throttled;
                ops.push(o);
                st.done += 1;
                if st.done == ops_per_worker {
                    continue;
                }
                st.op_id = next_id;
                next_id += 1;
                st.op_start = t + 50;
                st.group = 0;
                st.requests = 0;
                st.throttled = false;
                heap.push(Reverse((t + 50, w)));
                continue;
            }
            let mut group_end = t;
            for _ in 0..shape[st.group] {
                inflight.retain(|e| *e > t);
                let thr = inflight.len() + 1 > limit;
                let dur = if thr { 200 } else { ms as i64 * 1000 };
                let mut q = test_req(t, dur as u64);
                q.op_id = st.op_id;
                if thr {
                    q.status = 503;
                    st.throttled = true;
                }
                inflight.push(t + dur);
                reqs.push(q);
                st.requests += 1;
                group_end = group_end.max(t + dur);
            }
            st.group += 1;
            heap.push(Reverse((group_end, w)));
        }
        reqs.sort_by_key(|q| q.t_us);
        (reqs, ops)
    }

    /// 9.7 A1: a window that starts while requests are in flight counts them. Rows were cut
    /// to the window before the in-flight sweep, so its first arrivals read levels 1, 2, 3…,
    /// and the cap's throttles there landed "below the ceiling".
    #[test]
    fn a_window_that_starts_mid_run_counts_what_is_already_in_flight() {
        let (reqs, ops) = synthetic(30, 24, &[1], 5, 60);
        let mid = reqs[reqs.len() / 2].t_us;
        let c = estimate(
            &reqs,
            &ops,
            Window {
                from_us: mid,
                to_us: i64::MAX,
            },
        );
        assert!(c.observed.throttled_requests_count > 0);
        let lowest = c.observed.min_throttled_inflight_count.unwrap();
        assert!(
            lowest > 24,
            "a throttle at {lowest} in flight, the cap is 24"
        );
        let ce = c.inflight_ceiling.expect("ceiling");
        assert!(ce.lo <= 24.0 && 24.0 < ce.hi, "{ce:?}");
    }

    /// 10.0 release: a burst started within one millisecond (the first wave of a window, a
    /// wave of retries after one backoff) reaches the server in an order the client's stamps
    /// do not show, and the in-flight limit throttles whichever arrive last. Read in the
    /// client's order, a throttle stamped early in the burst sat at a level far below the
    /// limit (9 and 12–15 on a lab limited at 24), and the bracket closed below it.
    #[test]
    fn a_burst_within_a_millisecond_reads_its_throttles_last() {
        // 30 requests stamped 20 µs apart, 6 of them throttled: the limit of 24 admitted the
        // first 24 the server saw, but the client stamped the 6 it refused first.
        let reqs: Vec<ReqRow> = (0..30)
            .map(|i| {
                let mut q = test_req(1_000 + i * 20, 8_000);
                q.op_id = i as u64 + 1;
                if i < 6 {
                    q.status = 503;
                    q.ttfb_us = 200;
                    q.total_us = 210;
                }
                q
            })
            .collect();
        let c = estimate(&reqs, &[], Window::all());
        let lowest = c.observed.min_throttled_inflight_count.unwrap();
        assert!(
            lowest > 24,
            "a throttle at {lowest} in flight, the cap is 24: {:?}",
            c.observed.levels
        );
    }

    /// A burst holds only requests that were in flight together: fast sequential requests
    /// (one every 200 µs, each done in 100 µs) never had two in flight, and chaining their
    /// starts into one burst read levels 1–6.
    #[test]
    fn requests_done_before_the_next_started_are_no_burst() {
        let reqs: Vec<ReqRow> = (0..6)
            .map(|i| {
                let mut q = test_req(1_000 + i * 200, 100);
                q.ttfb_us = 90;
                q
            })
            .collect();
        let c = estimate(&reqs, &[], Window::all());
        let levels: Vec<u64> = c.observed.levels.iter().map(|l| l.inflight_count).collect();
        assert_eq!(levels, vec![1], "{:?}", c.observed.levels);
        assert_eq!(c.observed.max_clean_inflight_count, Some(1));
    }

    #[test]
    fn brackets_the_inflight_limit_of_sequential_ops() {
        let (reqs, ops) = synthetic(30, 24, &[1], 5, 60);
        let c = estimate(&reqs, &ops, Window::all());
        let ce = c.inflight_ceiling.expect("ceiling");
        assert!(
            ce.lo <= 24.0 && 24.0 < ce.hi,
            "{ce:?} {}",
            c.confidence_reason
        );
        // The estimate is the likeliest split (24 here), inside the bracket.
        assert!(ce.lo <= ce.requests && ce.requests < ce.hi, "{ce:?}");
        assert_eq!(ce.requests, 24.0, "{ce:?}");
        assert!(
            (c.per_op.peak_inflight_per_op - 1.0).abs() < 1e-9,
            "{:?}",
            c.per_op
        );
        assert!(c.per_op.sequential_fraction > 0.99, "{:?}", c.per_op);
        assert!(c.observed.throttled_requests_count > 0);
        assert!(c.observed.min_throttled_inflight_count.unwrap() > 24);
        assert!(c.confidence >= Confidence::Medium, "{c:#?}");
    }

    /// Issue #68: the level tables two macOS CI runs printed (`(level, throttled, arrivals)`),
    /// on a lab limited at 24. Above the levels the workload reaches by itself, each holds an
    /// arrival or a few: the evidence is a wave or two of 48 requests, whose throttles the
    /// client saw at any level from 10 on. Counted as independent, they read as a ceiling at
    /// 13–21 and at 15–19.
    #[test]
    fn a_wave_of_throttles_is_one_event() {
        let first: &[(u64, u64)] = &[
            (0, 68),
            (0, 118),
            (0, 102),
            (0, 140),
            (0, 151),
            (0, 96),
            (0, 112),
            (0, 127),
            (0, 111),
            (1, 123),
            (2, 134),
            (1, 74),
            (1, 69),
            (1, 77),
            (1, 12),
            (1, 6),
            (1, 5),
            (1, 4),
            (1, 3),
            (2, 3),
            (1, 2),
            (1, 2),
            (1, 2),
            (1, 2),
            (2, 2),
            (2, 3),
            (1, 3),
            (1, 2),
            (1, 2),
            (1, 2),
            (1, 2),
            (1, 2),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (1, 2),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
        ];
        let second: &[(u64, u64)] = &[
            (0, 160),
            (0, 189),
            (0, 87),
            (0, 90),
            (0, 68),
            (0, 63),
            (0, 71),
            (1, 73),
            (0, 19),
            (0, 23),
            (0, 17),
            (0, 18),
            (0, 20),
            (0, 14),
            (0, 16),
            (0, 18),
            (2, 9),
            (4, 7),
            (2, 7),
            (3, 12),
            (2, 10),
            (1, 11),
            (0, 9),
            (1, 9),
            (2, 6),
            (4, 8),
            (1, 5),
            (2, 5),
            (2, 5),
            (2, 4),
            (2, 4),
            (3, 5),
            (3, 4),
            (1, 2),
            (2, 2),
            (2, 2),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
            (1, 1),
        ];
        for (table, waves) in [(first, 2), (second, 3)] {
            let levels: BTreeMap<u64, (u64, u64)> =
                (1..).zip(table).map(|(l, (t, n))| (l, (*n, *t))).collect();
            let (independent, _) = find_ceiling(&levels, u64::MAX).unwrap();
            assert!(independent.hi <= 24.0, "as CI read it: {independent:?}");
            let (c, _) = find_ceiling(&levels, waves).unwrap();
            assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
        }
    }

    #[test]
    fn parquet_shape_peaks_at_its_parallel_reads() {
        // HEAD, footer, then 4 parallel column reads: 6 requests per op, peak 4.
        let (reqs, ops) = synthetic(8, 24, &[1, 1, 4], 5, 40);
        let c = estimate(&reqs, &ops, Window::all());
        let s = c.per_op;
        assert!((s.requests_per_op - 6.0).abs() < 0.01, "{s:?}");
        assert_eq!(s.peak_inflight_per_op, 4.0, "{s:?}");
        assert!(
            s.sequential_fraction > 0.5 && s.sequential_fraction < 0.8,
            "{s:?}"
        );
        assert!(
            s.mean_inflight_per_op > 1.5 && s.mean_inflight_per_op < 2.5,
            "{s:?}"
        );
        let ce = c
            .inflight_ceiling
            .expect("8 workers × 4 = 32 > 24 throttles");
        assert!(ce.lo <= 24.0 && 24.0 < ce.hi, "{ce:?}");
    }

    #[test]
    fn no_throttling_means_no_ceiling() {
        let (reqs, ops) = synthetic(8, 1000, &[1], 5, 20);
        let c = estimate(&reqs, &ops, Window::all());
        assert!(c.inflight_ceiling.is_none());
        assert_eq!(c.observed.peak_inflight_count, 8);
        assert!(
            c.confidence_reason.contains("no throttling"),
            "{}",
            c.confidence_reason
        );
        assert!(estimate(&[], &[], Window::all()).inflight_ceiling.is_none());
    }

    #[test]
    fn a_few_throttled_responses_above_the_limit_still_bracket_it() {
        // A parquet lab on a slow CI machine: 11 throttled responses, all above 24 in flight,
        // and clean requests up to 28 (client-side levels read a little high). With equal
        // weights "no split" (11 errors) beat the right split (80 clean above 24).
        let mut levels = BTreeMap::new();
        for l in 1..=23u64 {
            levels.insert(l, (100, 0));
        }
        levels.insert(24, (60, 0));
        for l in 25..=28u64 {
            levels.insert(l, (20 + 3, 3));
        }
        levels.insert(29, (2, 2));
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
    }

    /// macOS CI, parquet lab (limit 24): 2 clean arrivals each at 25 and 26 (the client's count
    /// reading high) are no evidence that those levels were clean, so the bracket still
    /// holds 24.
    #[test]
    fn a_couple_of_clean_arrivals_above_the_limit_do_not_lift_the_bracket() {
        let mut levels = BTreeMap::new();
        let clean = [
            7u64, 17, 48, 91, 194, 220, 174, 229, 241, 194, 225, 179, 190, 148, 109, 133, 76, 73,
            56, 34, 40, 14, 13, 14,
        ];
        for (i, c) in clean.iter().enumerate() {
            levels.insert(i as u64 + 1, (*c, 0));
        }
        levels.insert(25, (2, 0));
        levels.insert(26, (2, 0));
        for (l, n) in [
            (27u64, 4u64),
            (28, 2),
            (29, 2),
            (30, 2),
            (33, 5),
            (34, 6),
            (35, 7),
        ] {
            // (arrivals, throttled): all but two of level 27 were throttled.
            let thr = if l == 27 { 2 } else { n };
            levels.insert(l, (n, thr));
        }
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
    }

    /// Windows CI, parquet lab (limit 24): one throttled arrival at level 24 (the client's
    /// in-flight count a level off the server's) must not pull the ceiling below 24.
    #[test]
    fn a_lone_throttle_one_level_low_does_not_lower_the_ceiling() {
        let ci = [
            (23u64, 89u64, 0u64),
            (24, 37, 1),
            (25, 36, 8),
            (26, 18, 6),
            (27, 11, 3),
            (28, 4, 1),
        ];
        let exactly: BTreeMap<u64, (u64, u64)> =
            ci.iter().map(|(l, n, t)| (*l, (*n, *t))).collect();
        // The same levels behind a run's many clean arrivals at lower levels: the
        // class-balanced split alone then prefers 23.
        let mut with_low = exactly.clone();
        for l in 1..=22u64 {
            with_low.insert(l, (200, 0));
        }
        for levels in [exactly, with_low] {
            let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
            assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
        }
    }

    /// Windows CI, parquet lab (limit 24): a clean level 25 (1 throttled of 13, the client's
    /// count a level high) must not lift the ceiling above 24 either.
    /// A parquet lab (limit 24) on a loaded 4-core machine: stray throttles one per level at
    /// 18–23 (the client's in-flight count reads low when it is descheduled) must not pull the
    /// ceiling down to 17.
    #[test]
    fn stray_throttles_below_the_limit_do_not_lower_the_ceiling() {
        let mut levels: BTreeMap<u64, (u64, u64)> = (1..=9u64).map(|l| (l, (200, 0))).collect();
        for (l, n, t) in [
            (10u64, 211u64, 0u64),
            (11, 293, 0),
            (12, 210, 0),
            (13, 256, 0),
            (14, 370, 0),
            (15, 217, 0),
            (16, 238, 0),
            (17, 279, 0),
            (18, 146, 1),
            (19, 145, 1),
            (20, 153, 1),
            (21, 75, 1),
            (22, 65, 0),
            (23, 57, 1),
            (24, 13, 1),
            (25, 15, 5),
            (26, 8, 1),
            (27, 5, 3),
            (28, 3, 1),
            (29, 2, 1),
        ] {
            levels.insert(l, (n, t));
        }
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
        // 24 × 0.85 / 4 parquet requests per op → 4 or 5 workers, not 3.
        assert!(c.lo >= 22.0, "{c:?}");
    }

    /// macOS CI, parquet lab (limit 24): throttles at 23 and 24 and a clean 25 (0 of 5). The
    /// best split is 25; the bracket must still reach down to the limit.
    #[test]
    fn a_small_clean_level_above_the_limit_does_not_lift_the_bracket() {
        let mut levels: BTreeMap<u64, (u64, u64)> = (1..=21u64).map(|l| (l, (100, 0))).collect();
        for (l, n, t) in [
            (22u64, 28u64, 0u64),
            (23, 27, 1),
            (24, 8, 1),
            (25, 5, 0),
            (26, 5, 2),
            (27, 3, 2),
            (28, 2, 2),
            (29, 2, 2),
        ] {
            levels.insert(l, (n, t));
        }
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
        assert!(c.lo >= 19.0, "{c:?}");
    }

    #[test]
    fn a_clean_level_one_above_the_limit_does_not_raise_the_ceiling() {
        let win: [(u64, u64, u64); 29] = [
            (1, 4, 0),
            (2, 5, 0),
            (3, 5, 0),
            (4, 9, 0),
            (5, 33, 0),
            (6, 103, 0),
            (7, 140, 0),
            (8, 163, 0),
            (9, 136, 0),
            (10, 168, 0),
            (11, 179, 0),
            (12, 137, 0),
            (13, 145, 1),
            (14, 164, 0),
            (15, 137, 1),
            (16, 173, 0),
            (17, 187, 0),
            (18, 131, 0),
            (19, 126, 0),
            (20, 158, 0),
            (21, 61, 0),
            (22, 44, 0),
            (23, 37, 0),
            (24, 17, 0),
            (25, 13, 1),
            (26, 8, 1),
            (27, 5, 2),
            (28, 4, 2),
            (29, 1, 0),
        ];
        let levels: BTreeMap<u64, (u64, u64)> =
            win.iter().map(|(l, n, t)| (*l, (*n, *t))).collect();
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
    }

    #[test]
    fn sparse_two_arrival_throttles_below_the_limit_do_not_clamp_hi() {
        // Real CI traces on a loaded 2-core runner against a lab limited at 24: 1 of 2 arrivals
        // throttled at levels 21–23, followed by clean 24–26 and ≥ 50 % throttled at 28+.
        let ubu: &[(u64, u64, u64)] = &[
            (4, 147, 0),
            (8, 248, 0),
            (12, 111, 0),
            (16, 45, 0),
            (17, 53, 0),
            (18, 17, 1),
            (19, 16, 1),
            (20, 17, 1),
            (21, 2, 1),
            (22, 2, 1),
            (23, 2, 1),
            (24, 2, 0),
            (25, 2, 0),
            (26, 2, 0),
            (27, 3, 1),
            (28, 3, 2),
            (29, 3, 2),
        ];
        let mac: &[(u64, u64, u64)] = &[
            (4, 151, 0),
            (8, 173, 0),
            (12, 96, 0),
            (13, 83, 1),
            (14, 76, 0),
            (15, 73, 1),
            (16, 47, 0),
            (17, 42, 2),
            (18, 38, 2),
            (19, 31, 2),
            (20, 31, 1),
            (21, 33, 1),
            (22, 26, 1),
            (23, 17, 2),
            (24, 18, 3),
            (25, 8, 2),
            (26, 5, 2),
            (27, 5, 1),
            (28, 5, 2),
            (29, 6, 1),
            (30, 3, 1),
            (36, 1, 1),
            (37, 1, 1),
        ];
        for sample in [ubu, mac] {
            let levels: BTreeMap<u64, (u64, u64)> =
                sample.iter().map(|(l, n, t)| (*l, (*n, *t))).collect();
            let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
            assert!(c.lo <= 24.0 && 24.0 < c.hi, "{c:?}");
        }
    }

    /// Above the split, a single throttled arrival does not decide where throttling starts:
    /// one stray throttle at 25 followed by clean arrivals at 26–28 is no ceiling at 25 (9.0
    /// accepted any lone level ≥ 50 % throttled, so the bracket ended at 26 on a limit of 28).
    #[test]
    fn a_single_throttled_arrival_does_not_end_the_bracket() {
        let mut sample: Vec<(u64, u64, u64)> = (1..=24).map(|l| (l, 40, 0)).collect();
        sample.extend([
            (25, 1, 1),
            (26, 1, 0),
            (27, 1, 0),
            (28, 1, 0),
            (29, 1, 1),
            (30, 1, 1),
            (31, 1, 1),
        ]);
        let levels: BTreeMap<u64, (u64, u64)> =
            sample.iter().map(|(l, n, t)| (*l, (*n, *t))).collect();
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert!(c.lo <= 28.0 && 28.0 < c.hi, "{c:?}");
        // Sparse levels pool until they hold three arrivals: 28–30 (2 of 3 throttled).
        assert_eq!(c.hi, 31.0, "{c:?}");
        // A run that never shows throttling as the rule reaches the highest level observed.
        let mut sample: Vec<(u64, u64, u64)> = (1..=24).map(|l| (l, 40, 0)).collect();
        sample.extend([(25, 10, 3), (26, 10, 3), (27, 1, 1)]);
        let levels: BTreeMap<u64, (u64, u64)> =
            sample.iter().map(|(l, n, t)| (*l, (*n, *t))).collect();
        let (c, _) = find_ceiling(&levels, u64::MAX).expect("a ceiling");
        assert_eq!(c.hi, 28.0, "{c:?}");
    }

    #[test]
    fn throttling_unrelated_to_concurrency_is_no_inflight_ceiling() {
        let (mut reqs, ops) = synthetic(8, 1000, &[1], 5, 50);
        for (i, q) in reqs.iter_mut().enumerate() {
            if i % 10 == 0 {
                q.status = 503;
            }
        }
        let c = estimate(&reqs, &ops, Window::all());
        assert!(c.inflight_ceiling.is_none(), "{c:#?}");
        // Every 10th request, whatever the load or rate: no limit, and no rate to pace at
        // (design v5 §4, A5: the accepted rate is not a rate limit).
        let s = c.selected().unwrap();
        assert_eq!(s.kind, HypothesisKind::None, "{:#?}", c.hypotheses);
        assert!(c.rate_ceiling_requests_per_s.is_none());
    }

    #[test]
    fn window_filters_rows() {
        let (reqs, ops) = synthetic(30, 24, &[1], 5, 60);
        let w = Window {
            from_us: 0,
            to_us: 10_000,
        };
        let c = estimate(&reqs, &ops, w);
        assert!(c.observed.requests_count < reqs.len() as u64);
        assert!((c.observed.window_s - 0.01).abs() < 1e-9);
        assert_eq!(Window::measured(2.0).to_us, 2_000_000);
    }

    #[test]
    fn serializes_levels_as_integers_and_round_trips() {
        let (reqs, ops) = synthetic(30, 24, &[1], 5, 30);
        let c = estimate(&reqs, &ops, Window::all());
        let v = serde_json::to_value(&c).unwrap();
        assert!(v["inflight_ceiling"]["lo_inflight_count"].is_u64(), "{v}");
        assert!(v["per_op"]["peak_inflight_per_op_count"].is_u64(), "{v}");
        let back: Capacity = serde_json::from_value(v).unwrap();
        assert_eq!(back.inflight_ceiling, c.inflight_ceiling);
    }
}
