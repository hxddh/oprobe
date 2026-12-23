//! What the charts of 11.0 draw beyond the series of [`super::view`] (v11 plan §4, C0–C7),
//! computed here so that the app and the terminal only draw: a quantile over merged intervals
//! when one interval has too few operations, a prove's forest of intervals, each finding's
//! evidence, the change points of a limit, the stage changes between two runs.
//!
//! Every type owns its data, and every value carries its unit in its name.

pub use crate::analysis::hypothesis::Direction;
use crate::analysis::hypothesis::{Hypothesis, HypothesisKind};
pub use crate::analysis::stats::Interval;
use crate::analysis::stats::rank_index;
use crate::model::{Report, Run};

use super::view::TimelineView;

/// One latency quantile over windows of whole intervals merged until it has enough operations
/// (C0): at ~950 operations a second, a one-second p99 is its slowest ten operations, and drew
/// as dots; `p99 per 2 s` is an estimate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MergedQuantile {
    /// The quantile, 0–1.
    pub q: f64,
    /// The length of a window: the first interval's length times the intervals merged.
    pub window_s: f64,
    /// Start of each window, seconds from the window start (windows without operations are
    /// left out).
    pub t_s: Vec<f64>,
    pub len_s: Vec<f64>,
    /// The quantile of the operations started in each window.
    pub latency_ms: Vec<f64>,
    pub ops_count: Vec<u64>,
    /// From every operation's latency (else the heatmap rows' upper bounds).
    pub exact: bool,
}

impl MergedQuantile {
    /// Per window: whether it still has too few operations ([`TimelineView::min_ops_for`]).
    pub fn weak(&self) -> Vec<bool> {
        let need = TimelineView::min_ops_for(self.q);
        self.ops_count.iter().map(|n| *n < need).collect()
    }
}

/// How many intervals a merged window may hold: whole, readable multiples.
const MERGES: [usize; 11] = [2, 3, 5, 10, 15, 20, 30, 60, 120, 300, 600];

/// Quantile `q` of the timeline `t` (of report `r`, its verb's when `t.verb` is set) over
/// windows of merged intervals, when single intervals have too few operations for it: the
/// fewest merged intervals that give at least three quarters of the non-empty windows enough
/// operations, with two windows at least. Exact from the trace rows when they hold every
/// operation (`run`), else at the heatmap rows' resolution. `None` when every interval
/// already has enough, or no merge leaves two windows that do.
pub fn merged_quantile(
    t: &TimelineView,
    r: &Report,
    run: Option<&Run>,
    q: f64,
) -> Option<MergedQuantile> {
    let n = t.len();
    if n < 2 || t.ops_count.len() != n || t.len_s.len() != n {
        return None;
    }
    let need = TimelineView::min_ops_for(q);
    if t.ops_count.iter().all(|c| *c == 0 || *c >= need) {
        return None;
    }
    let first = t.len_s[0].max(1e-3);
    let end = t.t_s[n - 1] + t.len_s[n - 1];
    // Intervals grouped by window: `(start, end, ops)`.
    let group = |w: f64| -> Vec<(f64, f64, u64)> {
        let mut out: Vec<(f64, f64, u64)> = Vec::new();
        for i in 0..n {
            let k = ((t.t_s[i] + 1e-9) / w).floor();
            let start = k * w;
            match out.last_mut() {
                Some(last) if (last.0 - start).abs() < 1e-9 => last.2 += t.ops_count[i],
                _ => out.push((start, (start + w).min(end), t.ops_count[i])),
            }
        }
        out
    };
    let windows = MERGES.iter().find_map(|k| {
        let w = first * *k as f64;
        let g = group(w);
        let nonempty = g.iter().filter(|x| x.2 > 0).count();
        let enough = g.iter().filter(|x| x.2 >= need).count();
        (enough >= 2 && enough * 4 >= nonempty * 3).then_some((w, g))
    })?;
    let (window_s, g) = windows;
    let verb = t.verb.as_deref();
    let s = &r.sampling;
    let complete = s.seen_ops_count == 0 || s.kept_ops_count >= s.seen_ops_count;
    let rows: Option<Vec<(i64, u64)>> =
        run.filter(|run| complete && !run.ops.is_empty())
            .map(|run| {
                let mut v: Vec<(i64, u64)> = run
                    .ops
                    .iter()
                    .filter(|o| o.t_us() >= 0 && verb.is_none_or(|v| o.verb() == v))
                    .map(|o| (o.t_us(), o.latency_us()))
                    .collect();
                v.sort_unstable();
                v
            });
    let bounds = crate::model::HEATMAP_LATENCY_BOUNDS_MS;
    let mut m = MergedQuantile {
        q,
        window_s,
        exact: rows.is_some(),
        ..Default::default()
    };
    for (start, stop, ops) in g.into_iter().filter(|x| x.2 > 0) {
        let latency_ms = match &rows {
            Some(rows) => {
                let (lo, hi) = ((start * 1e6).round() as i64, (stop * 1e6).round() as i64);
                let a = rows.partition_point(|x| x.0 < lo);
                let b = rows.partition_point(|x| x.0 < hi);
                let mut lat: Vec<u64> = rows[a..b].iter().map(|x| x.1).collect();
                if lat.is_empty() {
                    continue;
                }
                lat.sort_unstable();
                lat[rank_index(lat.len(), q)] as f64 / 1000.0
            }
            None => {
                let mut sum = vec![0u64; bounds.len()];
                for p in r
                    .timeline
                    .iter()
                    .filter(|p| p.t_s >= start - 1e-9 && p.t_s < stop)
                {
                    let counts = match verb {
                        Some(v) => p
                            .verbs
                            .iter()
                            .find(|x| x.verb == v)
                            .map(|x| x.latency_rows_count.as_slice())
                            .unwrap_or(&[]),
                        None => p.latency_rows_count.as_slice(),
                    };
                    for (i, c) in counts.iter().enumerate().take(sum.len()) {
                        sum[i] += c;
                    }
                }
                match crate::analysis::stats::bucket_index(&sum, q) {
                    Some(i) => bounds
                        .get(i + 1)
                        .copied()
                        .unwrap_or_else(|| bounds[i] * 2.0),
                    None => continue,
                }
            }
        };
        m.t_s.push(start);
        m.len_s.push(stop - start);
        m.latency_ms.push(latency_ms);
        m.ops_count.push(ops);
    }
    (m.t_s.len() >= 2).then_some(m)
}

/// Per interval of `t`: the share of its requests that were throttled, and the share of its
/// operations that failed, each 0–1 (C0's strips). Without a requests series (a verb's
/// timeline) the throttled responses are a share of the operations started. An interval
/// without any is 0.
pub fn problem_shares(t: &TimelineView) -> (Vec<f64>, Vec<f64>) {
    let n = t.len();
    let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
    let share = |k: u64, of: f64| {
        if k == 0 {
            0.0
        } else {
            (k as f64 / of.max(k as f64)).min(1.0)
        }
    };
    let len = |i: usize| t.len_s.get(i).copied().unwrap_or(1.0);
    let has_requests = t.requests_per_s.len() == n;
    let throttled = (0..n)
        .map(|i| {
            let of = if has_requests {
                at(&t.requests_per_s, i)
            } else {
                at(&t.ops_per_s, i)
            } * len(i);
            share(t.throttled_count.get(i).copied().unwrap_or(0), of)
        })
        .collect();
    let failed = (0..n)
        .map(|i| {
            share(
                t.errors_count.get(i).copied().unwrap_or(0),
                at(&t.ops_per_s, i) * len(i),
            )
        })
        .collect();
    (throttled, failed)
}

/// One row of a prove's forest plot (C1): a metric's change with its 95 % interval.
#[derive(Clone, Debug, PartialEq)]
pub struct ForestRow {
    /// `goodput_ops_per_s`, `p99_ms`, `throttled_request_ratio`, ….
    pub metric: String,
    /// The objective, the only decisive row; the others are shown, never decisive.
    pub objective: bool,
    /// A difference of two shares (in percentage points); else a relative change.
    pub points: bool,
    /// The change (candidate against baseline) and its interval: the objective's
    /// `objective_delta`, a secondary metric's `interval` (its `change` in proves before
    /// 11.0).
    pub change: Interval,
}

/// A prove as a forest plot (C1): did it help, by how much, at what cost. One row per metric,
/// the objective first; the noise floor around no change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Forest {
    pub rows: Vec<ForestRow>,
    /// The A/A noise floor as a relative change either way, `(e^−floor − 1, e^floor − 1)`.
    pub noise_ratio: (f64, f64),
}

impl Forest {
    /// The forest of prove `p`; `None` when no pair was judged.
    pub fn of(p: &crate::app::prove::ProveOutput) -> Option<Self> {
        if p.pairs_count == 0 {
            return None;
        }
        let objective = match p.objective {
            crate::app::prove::ProveObjective::Goodput => "goodput_ops_per_s",
            crate::app::prove::ProveObjective::P99 => "p99_ms",
        };
        let mut rows = vec![ForestRow {
            metric: objective.to_owned(),
            objective: true,
            points: false,
            change: p.objective_delta,
        }];
        rows.extend(p.secondary.iter().map(|m| ForestRow {
            metric: m.metric.clone(),
            objective: false,
            points: m.metric.ends_with("_ratio"),
            change: m.change,
        }));
        let f = p.noise_floor_ratio.max(0.0);
        Some(Self {
            rows,
            noise_ratio: ((-f).exp() - 1.0, f.exp() - 1.0),
        })
    }

    /// The x range of the rows in points (`points`) or of the relative ones: every interval,
    /// no change and (relative) the noise floor, a little wider.
    pub fn axis(&self, points: bool) -> (f64, f64) {
        let (mut lo, mut hi) = if points { (0.0, 0.0) } else { self.noise_ratio };
        for r in self.rows.iter().filter(|r| r.points == points) {
            lo = lo.min(r.change.low).min(r.change.estimate);
            hi = hi.max(r.change.high).max(r.change.estimate);
        }
        let pad = ((hi - lo) * 0.05).max(1e-4);
        (lo - pad, hi + pad)
    }

    /// The forest as text rows for a terminal (`label` names a metric): `label  +18.2 %
    /// [+12.0 %, +24.9 %]  ├──●──┤` on an axis `width` characters wide shared by the relative
    /// rows, with no change `┊` (`┼` across an interval) and the noise floor `░`; the shares (percentage points) on an
    /// axis of their own.
    pub fn text_rows(&self, label: impl Fn(&str) -> String, width: usize) -> Vec<String> {
        let width = width.max(9);
        let fmt = |r: &ForestRow, v: f64| {
            if r.points {
                format!("{:+.2} pp", v * 100.0)
            } else {
                format!("{:+.1} %", v * 100.0)
            }
        };
        let names: Vec<String> = self
            .rows
            .iter()
            .map(|r| {
                if r.objective {
                    format!("{} (objective)", label(&r.metric))
                } else {
                    label(&r.metric)
                }
            })
            .collect();
        let numbers: Vec<String> = self
            .rows
            .iter()
            .map(|r| {
                format!(
                    "{} [{}, {}]",
                    fmt(r, r.change.estimate),
                    fmt(r, r.change.low),
                    fmt(r, r.change.high)
                )
            })
            .collect();
        use super::style::{display_width, pad};
        let wn = names.iter().map(|n| display_width(n)).max().unwrap_or(0);
        let wv = numbers.iter().map(|n| display_width(n)).max().unwrap_or(0);
        self.rows
            .iter()
            .zip(names.iter().zip(&numbers))
            .map(|(r, (name, num))| {
                let (lo, hi) = self.axis(r.points);
                let col = |v: f64| {
                    (((v - lo) / (hi - lo)) * (width - 1) as f64)
                        .round()
                        .clamp(0.0, (width - 1) as f64) as usize
                };
                let mut bar = vec![' '; width];
                if !r.points {
                    let (a, b) = (col(self.noise_ratio.0), col(self.noise_ratio.1));
                    for c in &mut bar[a..=b] {
                        *c = '░';
                    }
                }
                let (a, e, b) = (
                    col(r.change.low),
                    col(r.change.estimate),
                    col(r.change.high),
                );
                for c in &mut bar[a..=b] {
                    *c = '─';
                }
                // No change: `┊` beside the interval, `┼` across it.
                let z = col(0.0);
                bar[z] = if z > a && z < b { '┼' } else { '┊' };
                if b > a {
                    bar[a] = '├';
                    bar[b] = '┤';
                }
                bar[e] = '●';
                format!(
                    "{}  {}  {}",
                    pad(name, wn),
                    pad(num, wv),
                    bar.into_iter().collect::<String>().trim_end()
                )
            })
            .collect()
    }
}

/// The hypothesis of `kind` a report fitted: the selected one, else the first.
fn hypothesis(r: &Report, kind: HypothesisKind) -> Option<&Hypothesis> {
    let hs = &r.capacity.hypotheses;
    hs.iter()
        .find(|h| h.kind == kind && h.selected)
        .or_else(|| hs.iter().find(|h| h.kind == kind))
}

/// The measurement window in µs.
fn window_us(r: &Report) -> (i64, i64) {
    (0, (r.run.window_s.max(0.0) * 1e6).ceil() as i64)
}

/// The interval of `t` that holds `t_s` (`None` outside the timeline).
fn interval_of(t: &TimelineView, t_s: f64) -> Option<usize> {
    let i = t.t_s.partition_point(|s| *s <= t_s).checked_sub(1)?;
    (t_s < t.t_s[i] + t.len_s.get(i).copied().unwrap_or(1.0)).then_some(i)
}

/// The evidence of queueing (C2): the typical time to first byte at each level of requests in
/// flight, and the fitted queue `s · (1 + max(0, L − c) / c)` over it. A `throttling` finding
/// from latency alone (nothing throttled) has no share-throttled chart; this is its evidence.
#[derive(Clone, Debug, PartialEq)]
pub struct QueueingView {
    /// `(in flight, requests, typical time to first byte ms)`, ascending.
    pub levels: Vec<(u64, u64, f64)>,
    pub service_ms: f64,
    pub servers_count: u64,
}

impl QueueingView {
    /// `None` without a fitted queue or request rows.
    pub fn of(run: &Run) -> Option<Self> {
        let h = hypothesis(&run.report, HypothesisKind::Queueing)?;
        let (service_ms, servers_count) = (h.params.service_ms?, h.params.servers_count?);
        let levels: Vec<(u64, u64, f64)> = crate::analysis::limits::ttfb_by_level(
            &run.reqs,
            window_us(&run.report),
            run.report.self_stats.sched_lag_p99_ms.map(|ms| ms * 1e3),
        )
        .into_iter()
        .map(|(l, n, ms)| (u64::from(l), n, ms))
        .collect();
        (!levels.is_empty()).then_some(Self {
            levels,
            service_ms,
            servers_count,
        })
    }

    /// The fitted time to first byte at `level` requests in flight.
    pub fn fitted_ms(&self, level: f64) -> f64 {
        let c = self.servers_count.max(1) as f64;
        self.service_ms * (1.0 + (level - c).max(0.0) / c)
    }
}

/// The evidence of cold connections (C2): connections dialed per second, and the p99 of the
/// dials (DNS, TCP, proxy, TLS) of the requests that started in each interval.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColdConnectionsView {
    pub t_s: Vec<f64>,
    pub len_s: Vec<f64>,
    pub new_per_s: Vec<f64>,
    /// 0 where no request dialed.
    pub connect_p99_ms: Vec<f64>,
}

impl ColdConnectionsView {
    /// `None` when no connection was dialed in the window.
    pub fn of(t: &TimelineView, run: &Run) -> Option<Self> {
        let n = t.len();
        if n == 0 || t.new_connections_count.len() != n {
            return None;
        }
        let mut dials: Vec<Vec<u64>> = vec![Vec::new(); n];
        for q in run
            .reqs
            .iter()
            .filter(|q| !q.reused() && q.connect_us() > 0)
        {
            if let Some(i) = interval_of(t, q.t_us() as f64 / 1e6) {
                dials[i].push(q.connect_us());
            }
        }
        if t.new_connections_count.iter().all(|c| *c == 0) && dials.iter().all(Vec::is_empty) {
            return None;
        }
        Some(Self {
            t_s: t.t_s.clone(),
            len_s: t.len_s.clone(),
            new_per_s: (0..n)
                .map(|i| t.new_connections_count[i] as f64 / t.len_s[i].max(1e-3))
                .collect(),
            connect_p99_ms: dials
                .into_iter()
                .map(|mut d| {
                    if d.is_empty() {
                        return 0.0;
                    }
                    d.sort_unstable();
                    d[rank_index(d.len(), 0.99)] as f64 / 1000.0
                })
                .collect(),
        })
    }
}

/// When a limit moved (C2, C5): the change points of a time-varying limit and the rate of each
/// segment between them.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitSegments {
    /// Seconds into the window.
    pub change_points_s: Vec<f64>,
    /// `(from s, to s, requests per second)`.
    pub segments: Vec<(f64, f64, f64)>,
}

impl LimitSegments {
    /// `None` without a time-varying limit.
    pub fn of(r: &Report) -> Option<Self> {
        let h = hypothesis(r, HypothesisKind::TimeVarying)?;
        let (cps, rates) = (&h.params.change_points_s, &h.params.segment_requests_per_s);
        if cps.is_empty() || rates.len() != cps.len() + 1 {
            return None;
        }
        let mut bounds = vec![0.0];
        bounds.extend(cps.iter().copied());
        bounds.push(r.run.window_s.max(cps.last().copied().unwrap_or(0.0)));
        Some(Self {
            change_points_s: cps.clone(),
            segments: bounds
                .windows(2)
                .zip(rates)
                .map(|(w, r)| (w[0], w[1], *r))
                .collect(),
        })
    }
}

/// The evidence of a bandwidth cap (C2): the bodies of the capped direction moved per second,
/// and the fitted cap.
#[derive(Clone, Debug, PartialEq)]
pub struct BandwidthView {
    pub direction: Direction,
    pub cap_mib_per_s: Option<f64>,
    pub t_s: Vec<f64>,
    pub len_s: Vec<f64>,
    /// MiB per second of that direction's bodies, each request's bytes spread over its time.
    pub mib_per_s: Vec<f64>,
}

impl BandwidthView {
    /// `None` without a fitted cap or request rows.
    pub fn of(t: &TimelineView, run: &Run) -> Option<Self> {
        let h = hypothesis(&run.report, HypothesisKind::BandwidthCap)?;
        let direction = h.params.direction.unwrap_or(Direction::Download);
        let n = t.len();
        if n == 0 || run.reqs.is_empty() {
            return None;
        }
        let mut bytes = vec![0.0f64; n];
        for q in &run.reqs {
            let b = match direction {
                Direction::Download => q.bytes_down(),
                Direction::Upload => q.bytes_up(),
            } as f64;
            if b <= 0.0 {
                continue;
            }
            let (a, z) = (
                q.t_us() as f64 / 1e6,
                (q.t_us() + q.total_us() as i64) as f64 / 1e6,
            );
            if z - a <= 1e-6 {
                if let Some(i) = interval_of(t, a) {
                    bytes[i] += b;
                }
                continue;
            }
            // The intervals it overlaps, each its share of the bytes.
            let first = t.t_s.partition_point(|s| *s <= a).saturating_sub(1);
            for ((slot, s), len) in bytes[first..]
                .iter_mut()
                .zip(&t.t_s[first..])
                .zip(&t.len_s[first..])
            {
                if *s >= z {
                    break;
                }
                *slot += b * (z.min(s + len) - a.max(*s)).max(0.0) / (z - a);
            }
        }
        Some(Self {
            direction,
            cap_mib_per_s: h.params.bytes_per_s.map(|b| b / (1024.0 * 1024.0)),
            t_s: t.t_s.clone(),
            len_s: t.len_s.clone(),
            mib_per_s: (0..n)
                .map(|i| bytes[i] / (1024.0 * 1024.0) / t.len_s[i].max(1e-3))
                .collect(),
        })
    }
}

/// Where the slowest requests of one API spent their time (C3, and the evidence of
/// `metadata_cost` and `slow_multipart`).
#[derive(Clone, Debug, PartialEq)]
pub struct ApiStages {
    pub api: String,
    pub requests_count: u64,
    pub p99_ms: f64,
    /// The mean of each stage over its requests at or above its p99 (`queue`, `connect`,
    /// `send`, `ttfb`, `body`, `stall`, `client`): they add up to those requests' mean
    /// latency, so the stages stack honestly.
    pub tail_ms: Vec<(&'static str, f64)>,
}

/// [`ApiStages`] of the busiest APIs (at most `n`), from the request rows of the window.
pub fn stages_by_api(run: &Run, n: usize) -> Vec<ApiStages> {
    let (lo, hi) = window_us(&run.report);
    let mut by: std::collections::BTreeMap<&str, Vec<&crate::model::ReqRow>> = Default::default();
    for q in run.reqs.iter().filter(|q| q.t_us() >= lo && q.t_us() < hi) {
        by.entry(q.api_name()).or_default().push(q);
    }
    let mut out: Vec<ApiStages> = by
        .into_iter()
        .map(|(api, mut qs)| {
            qs.sort_by_key(|q| q.total_us());
            let p = rank_index(qs.len(), 0.99);
            let tail = &qs[p..];
            let k = tail.len() as f64;
            let mean = |f: &dyn Fn(&crate::model::ReqRow) -> u64| {
                tail.iter().map(|q| f(q) as f64).sum::<f64>() / k / 1000.0
            };
            let parts: [(&'static str, f64); 6] = [
                ("queue", mean(&|q| q.queue_us())),
                ("connect", mean(&|q| q.connect_us())),
                ("send", mean(&|q| q.send_us())),
                ("ttfb", mean(&|q| q.ttfb_us())),
                ("body", mean(&|q| q.body_us())),
                ("stall", mean(&|q| q.stall_us())),
            ];
            let total = mean(&|q| q.total_us());
            let named: f64 = parts.iter().map(|x| x.1).sum();
            let mut tail_ms: Vec<(&'static str, f64)> =
                parts.into_iter().filter(|x| x.1 > 0.0).collect();
            if total > named + 1e-9 {
                tail_ms.push(("client", total - named));
            }
            ApiStages {
                api: api.to_owned(),
                requests_count: qs.len() as u64,
                p99_ms: qs[p].total_us() as f64 / 1000.0,
                tail_ms,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.requests_count
            .cmp(&a.requests_count)
            .then(a.api.cmp(&b.api))
    });
    out.truncate(n);
    out
}

/// A stage's time per operation in two runs (C6): the share of the time it took times the mean
/// operation, so stages of runs at different speeds compare in milliseconds, not in shares.
#[derive(Clone, Debug, PartialEq)]
pub struct StageChange {
    /// `queue`, `cache`, `connect`, `upload`, `server`, `download`, `retry`, `client`.
    pub key: String,
    pub base_ms: f64,
    pub ms: f64,
}

impl StageChange {
    /// Milliseconds per operation more (positive) or fewer than the first run.
    pub fn change_ms(&self) -> f64 {
        self.ms - self.base_ms
    }
}

/// Each stage's mean time per operation (`key`, ms): its share of the run's time times the
/// mean operation of the run's rows (weighted by their sampling); empty without rows.
pub fn stage_ms_per_op(r: &Report, run: Option<&Run>) -> Vec<(String, f64)> {
    let Some(run) = run.filter(|run| !run.ops.is_empty()) else {
        return Vec::new();
    };
    let (w, sum) = run.ops.iter().fold((0.0, 0.0), |(w, s), o| {
        let k = if o.weight() > 0.0 { o.weight() } else { 1.0 };
        (w + k, s + k * o.latency_us() as f64 / 1000.0)
    });
    if w <= 0.0 {
        return Vec::new();
    }
    let mean = sum / w;
    let sh = &r.stages.shares;
    [
        ("queue", sh.queue_ratio),
        ("cache", sh.cache_ratio),
        ("connect", sh.connect_ratio),
        ("upload", sh.upload_ratio),
        ("server", sh.server_ratio),
        ("download", sh.download_ratio),
        ("retry", sh.retry_ratio),
        ("client", sh.client_ratio),
    ]
    .into_iter()
    .map(|(k, x)| (k.to_owned(), x * mean))
    .collect()
}

/// The stages of `run` against `base` (both from [`stage_ms_per_op`]), those that took time in
/// either, largest change first; empty when either has none.
pub fn stage_changes(base: &[(String, f64)], run: &[(String, f64)]) -> Vec<StageChange> {
    if base.is_empty() || run.is_empty() {
        return Vec::new();
    }
    let mut v: Vec<StageChange> = base
        .iter()
        .map(|(k, b)| StageChange {
            key: k.clone(),
            base_ms: *b,
            ms: run.iter().find(|x| &x.0 == k).map_or(0.0, |x| x.1),
        })
        .filter(|c| c.base_ms > 0.0 || c.ms > 0.0)
        .collect();
    v.sort_by(|a, b| b.change_ms().abs().total_cmp(&a.change_ms().abs()));
    v
}

/// What a run observed against what its prove promised (C6): did it get what prove promised?
#[derive(Clone, Debug, PartialEq)]
pub struct Promise {
    pub objective: crate::app::prove::ProveObjective,
    /// The prove's proven change of the objective (its `objective_delta`).
    pub expected: Interval,
    /// The verifying run (`verified`) and the production trace (`production`), as recorded.
    pub observed: Vec<PromiseMark>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PromiseMark {
    /// `verified` (a run of the saved operator) or `production` (a trace taken after it was
    /// deployed: one run, no interval).
    pub by: &'static str,
    /// The objective against the prove's baseline run: 0.1 is 10 % higher.
    pub observed_ratio: f64,
    /// Inside the expected interval.
    pub within: bool,
}

impl Promise {
    /// The promise of `case` when it was verified or observed, `expected` being its prove's
    /// interval.
    pub fn of(case: &crate::app::Case, expected: Interval) -> Option<Self> {
        let rec = &case.record;
        let within = |r: f64| r >= expected.low && r <= expected.high;
        let mut observed = Vec::new();
        if let Some(v) = &rec.verified {
            observed.push(PromiseMark {
                by: "verified",
                observed_ratio: v.observed_ratio,
                within: within(v.observed_ratio),
            });
        }
        if let Some(o) = &rec.observed {
            observed.push(PromiseMark {
                by: "production",
                observed_ratio: o.observed_ratio,
                within: within(o.observed_ratio),
            });
        }
        if observed.is_empty() {
            return None;
        }
        let objective = rec
            .observed
            .as_ref()
            .map(|o| o.objective)
            .or(case.objective)?;
        Some(Self {
            objective,
            expected,
            observed,
        })
    }

    /// The axis: no change, the interval and every observation, with a little room.
    pub fn axis(&self) -> (f64, f64) {
        let vals = self.observed.iter().map(|m| m.observed_ratio).chain([
            0.0,
            self.expected.low,
            self.expected.high,
        ]);
        let (lo, hi) = vals.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
            (a.min(v), b.max(v))
        });
        let pad = ((hi - lo) * 0.08).max(0.005);
        (lo - pad, hi + pad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stage_change_reads_in_milliseconds_per_operation() {
        // The fixture: 48.15 ms and 900 ms operations, server 61 %, queue 20 %, download 19 %.
        let run = crate::report::fixture::run();
        let base = stage_ms_per_op(&run.report, Some(&run));
        let mean = (48.15 + 900.0) / 2.0;
        let at = |v: &[(String, f64)], k: &str| v.iter().find(|x| x.0 == k).unwrap().1;
        assert!((at(&base, "server") - 0.61 * mean).abs() < 1e-6, "{base:?}");
        let mut b = run.clone();
        b.report.stages.shares.server_ratio = 0.41;
        b.report.stages.shares.connect_ratio = 0.1;
        let other = stage_ms_per_op(&b.report, Some(&b));
        let c = stage_changes(&base, &other);
        // Largest change first; stages that took no time in either are left out.
        assert_eq!(c[0].key, "server");
        assert!((c[0].change_ms() + 0.2 * mean).abs() < 1e-6, "{c:?}");
        assert_eq!(c[1].key, "connect");
        assert!(c.iter().all(|x| x.key != "cache"));
        assert!(stage_changes(&base, &[]).is_empty());
        assert!(stage_ms_per_op(&run.report, None).is_empty());
    }

    #[test]
    fn a_promise_sets_what_was_observed_against_the_proven_interval() {
        use crate::store::runs::{CaseObserved, CaseVerified};
        let mut case = crate::app::Case {
            run_id: "a".into(),
            state: crate::app::CaseState::Proved,
            prove_id: Some("p".into()),
            verdict: None,
            objective: Some(crate::app::ProveObjective::Goodput),
            record: Default::default(),
        };
        let expected = Interval {
            estimate: 0.18,
            low: 0.12,
            high: 0.25,
        };
        assert!(Promise::of(&case, expected).is_none());
        case.record.verified = Some(CaseVerified {
            run_id: "b".into(),
            prove_id: "p".into(),
            held: crate::app::Held::Within,
            observed_ratio: 0.15,
        });
        case.record.observed = Some(CaseObserved {
            file: "prod.oprobe".into(),
            verdict: None,
            objective: crate::app::ProveObjective::Goodput,
            observed_ratio: 0.04,
        });
        let p = Promise::of(&case, expected).unwrap();
        let by: Vec<(&str, bool)> = p.observed.iter().map(|m| (m.by, m.within)).collect();
        assert_eq!(by, [("verified", true), ("production", false)]);
        let (lo, hi) = p.axis();
        assert!(lo < 0.0 && hi > 0.25, "{lo} {hi}");
    }

    /// A timeline of `n` one-second intervals at `ops` operations each.
    fn steady(n: usize, ops: u64) -> TimelineView {
        TimelineView {
            t_s: (0..n).map(|i| i as f64).collect(),
            len_s: vec![1.0; n],
            ops_count: vec![ops; n],
            ..Default::default()
        }
    }

    #[test]
    fn a_p99_merges_intervals_until_it_has_a_thousand_operations() {
        // ~950 operations a second: no one-second p99 holds, two seconds do.
        let t = steady(10, 950);
        let mut r = crate::report::fixture::run().report;
        r.sampling = Default::default();
        r.timeline = (0..10)
            .map(|i| {
                let mut rows = vec![0u64; crate::model::HEATMAP_LATENCY_BOUNDS_MS.len()];
                // 940 at 5–10 ms, 10 at 50–100 ms each second.
                rows[6] = 940;
                rows[9] = 10;
                crate::trace::TimelinePoint {
                    t_s: i as f64,
                    len_s: 1.0,
                    ops_count: 950,
                    latency_rows_count: rows,
                    ..Default::default()
                }
            })
            .collect();
        let m = merged_quantile(&t, &r, None, 0.99).unwrap();
        assert_eq!(m.window_s, 2.0);
        assert_eq!(m.t_s, vec![0.0, 2.0, 4.0, 6.0, 8.0]);
        assert_eq!(m.ops_count, vec![1900; 5]);
        assert!(m.weak().iter().all(|w| !w));
        assert!(!m.exact);
        // 20 of 1 900 above 50 ms: the p99 (rank 1 881) is in the 50–100 ms row.
        assert_eq!(m.latency_ms[0], 100.0);
        // Enough every second: nothing to merge.
        assert!(merged_quantile(&steady(10, 2000), &r, None, 0.99).is_none());
        // p99.9 needs 10 000: five-second windows of 4 750 are not enough, ten seconds give
        // one window only.
        assert!(merged_quantile(&t, &r, None, 0.999).is_none());
    }

    fn row(metric: &str, objective: bool, est: f64, low: f64, high: f64) -> ForestRow {
        ForestRow {
            metric: metric.into(),
            objective,
            points: metric.ends_with("_ratio"),
            change: Interval {
                estimate: est,
                low,
                high,
            },
        }
    }

    #[test]
    fn a_forest_row_draws_its_interval_beside_no_change_and_the_noise() {
        let f = Forest {
            rows: vec![
                row("goodput_ops_per_s", true, 0.18, 0.12, 0.25),
                row("p99_ms", false, -0.03, -0.08, 0.02),
                row("throttled_request_ratio", false, -0.012, -0.015, -0.009),
            ],
            noise_ratio: (-0.02, 0.02),
        };
        let rows = f.text_rows(|m| m.split('_').next().unwrap_or(m).to_owned(), 41);
        assert_eq!(rows.len(), 3);
        assert!(
            rows[0].starts_with("goodput (objective)  +18.0 % [+12.0 %, +25.0 %]"),
            "{rows:?}"
        );
        assert!(
            rows[2].contains("-1.20 pp [-1.50 pp, -0.90 pp]"),
            "{rows:?}"
        );
        let bar = |r: &str| r.split("]  ").nth(1).unwrap_or("").to_owned();
        let at = |r: &str, c: char| bar(r).chars().position(|x| x == c);
        // The objective's interval excludes no change: `┊` lies left of it, in the noise.
        let g = bar(&rows[0]);
        assert!(at(&rows[0], '┊') < at(&rows[0], '├'), "{g}");
        assert!(
            g.contains('░') && g.contains('●') && g.ends_with('┤'),
            "{g}"
        );
        // The p99's holds no change; on the same axis as the goodput's.
        let (lo, e, hi) = (at(&rows[1], '├'), at(&rows[1], '●'), at(&rows[1], '┤'));
        assert!(lo < e && e < hi, "{}", rows[1]);
        let zero = bar(&rows[1]).chars().position(|x| x == '┼' || x == '●');
        assert!(lo < zero && zero <= hi, "{}", rows[1]);
        // Shares on their own axis: wholly below no change.
        assert!(at(&rows[2], '┤') < at(&rows[2], '┊'), "{}", rows[2]);
        assert!(!bar(&rows[2]).contains('░'));
    }

    fn hyp(
        kind: HypothesisKind,
        params: crate::analysis::hypothesis::HypothesisParams,
    ) -> Hypothesis {
        Hypothesis {
            kind,
            params,
            selected: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_time_varying_limit_reads_as_segments_between_its_change_points() {
        let mut r = crate::report::fixture::run().report;
        r.run.window_s = 30.0;
        assert!(LimitSegments::of(&r).is_none());
        r.capacity.hypotheses = vec![hyp(
            HypothesisKind::TimeVarying,
            crate::analysis::hypothesis::HypothesisParams {
                change_points_s: vec![12.0],
                segment_requests_per_s: vec![200.0, 80.0],
                ..Default::default()
            },
        )];
        let s = LimitSegments::of(&r).unwrap();
        assert_eq!(s.change_points_s, vec![12.0]);
        assert_eq!(s.segments, vec![(0.0, 12.0, 200.0), (12.0, 30.0, 80.0)]);
    }

    #[test]
    fn the_queueing_evidence_draws_the_fitted_queue_over_the_levels() {
        let (reqs, ops) = crate::analysis::limits::tests::queueing_bursts(|_| 8);
        let mut run = crate::report::fixture::run();
        run.report.run.window_s = 120.0;
        (run.reqs, run.ops) = (reqs, ops);
        assert!(QueueingView::of(&run).is_none(), "no fitted queue");
        run.report.capacity.hypotheses = vec![hyp(
            HypothesisKind::Queueing,
            crate::analysis::hypothesis::HypothesisParams {
                service_ms: Some(10.0),
                servers_count: Some(4),
                ..Default::default()
            },
        )];
        let q = QueueingView::of(&run).unwrap();
        assert_eq!(q.levels.first().map(|l| l.0), Some(1));
        assert_eq!((q.fitted_ms(2.0), q.fitted_ms(8.0)), (10.0, 20.0));
        let at8 = q.levels.iter().find(|l| l.0 == 8).unwrap().2;
        assert!((at8 - 20.0).abs() < 3.0, "{q:?}");
    }

    #[test]
    fn cold_connections_read_dials_per_second_and_their_p99() {
        let mut run = crate::report::fixture::run();
        // The fixture's first request dialed: keep the reused ones.
        run.reqs.retain(|q| q.reused);
        let t = TimelineView {
            t_s: vec![0.0, 1.0],
            len_s: vec![1.0, 1.0],
            new_connections_count: vec![0, 0],
            ..Default::default()
        };
        assert!(
            ColdConnectionsView::of(&t, &run).is_none(),
            "every request reused"
        );
        let mut cold = crate::analysis::outliers::test_req(1_200_000, 40_000);
        cold.reused = false;
        (cold.dns_us, cold.tcp_us, cold.tls_us) = (2_000, 3_000, 15_000);
        run.reqs.push(cold);
        let t = TimelineView {
            new_connections_count: vec![0, 4],
            ..t
        };
        let c = ColdConnectionsView::of(&t, &run).unwrap();
        assert_eq!(c.new_per_s, vec![0.0, 4.0]);
        assert_eq!(c.connect_p99_ms, vec![0.0, 20.0]);
    }

    #[test]
    fn the_stages_of_an_apis_slowest_requests_add_up_to_their_mean() {
        let mut run = crate::report::fixture::run();
        run.report.run.window_s = 10.0;
        run.reqs = (0..200)
            .map(|i| {
                let mut q =
                    crate::analysis::outliers::test_req(i * 10_000, 10_000 + i as u64 * 100);
                // A millisecond of the request's time queued, the rest as it was.
                q.queue_us = 1_000;
                q.ttfb_us -= 1_000;
                q
            })
            .collect();
        let s = stages_by_api(&run, 6);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].requests_count, 200);
        // The p99 is rank 198 (29.7 ms); the tail is 29.7, 29.8 and 29.9 ms.
        assert!((s[0].p99_ms - 29.7).abs() < 1e-9, "{s:?}");
        let sum: f64 = s[0].tail_ms.iter().map(|x| x.1).sum();
        assert!((sum - 29.8).abs() < 1e-6, "{s:?}");
        assert_eq!(s[0].tail_ms[0], ("queue", 1.0));
    }

    #[test]
    fn the_strips_read_the_share_of_each_interval_throttled_and_failed() {
        let t = TimelineView {
            t_s: vec![0.0, 1.0, 2.0],
            len_s: vec![1.0; 3],
            ops_per_s: vec![100.0; 3],
            requests_per_s: vec![200.0; 3],
            throttled_count: vec![0, 20, 200],
            errors_count: vec![0, 0, 50],
            ..Default::default()
        };
        let (thr, failed) = problem_shares(&t);
        assert_eq!(thr, vec![0.0, 0.1, 1.0]);
        assert_eq!(failed, vec![0.0, 0.0, 0.5]);
        // A verb's timeline has no requests: of its operations then.
        let verb = TimelineView {
            requests_per_s: Vec::new(),
            ..t
        };
        assert_eq!(problem_shares(&verb).0, vec![0.0, 0.2, 1.0]);
    }
}
