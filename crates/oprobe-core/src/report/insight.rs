//! What a profile says beyond its totals (14.0): where the time of each interval and of each
//! latency band went, what more requests in flight and larger requests buy, what the connections
//! did, what each layer of the operator did, how much of the work was wasted and how much
//! headroom is left.
//!
//! One value ([`Insight`]), computed from the trace rows of a run or of a production trace, for
//! `show --detail`, the JSON and the app alike, over the whole window or one range of it. What
//! was not observed is absent, never 0.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{OpRow, ReqRow, Run};
use crate::util::IdMap;

/// The stages of an operation's time, in the order of a request's life.
pub const STAGES: [&str; 8] = [
    "queue", "cache", "connect", "upload", "server", "download", "retry", "client",
];

/// Fewer kept operations than this in a latency band, or requests at a level or in a size
/// bucket, say little: the point is marked.
pub const FEW_ROWS: u64 = 10;

/// The time of one stage of the mean operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StageTime {
    /// `queue`, `cache`, `connect`, `upload`, `server`, `download`, `retry`, `client`.
    pub stage: String,
    pub mean_ms: f64,
}

/// Where the operations of one latency band spent their time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LatencyBand {
    /// The band's quantiles: `[from, to)` of the operations ordered by latency.
    pub from_quantile: f64,
    pub to_quantile: f64,
    /// Operations of the window in the band.
    pub ops_count: u64,
    /// Trace rows it is read from.
    pub rows_count: u64,
    pub mean_ms: f64,
    /// The stages of the band's mean operation; they add up to `mean_ms`.
    pub stages: Vec<StageTime>,
}

impl LatencyBand {
    /// `p50–p90`.
    pub fn label(&self) -> String {
        let q = |v: f64| {
            let p = v * 100.0;
            if (p - p.round()).abs() < 1e-9 {
                format!("p{p:.0}")
            } else {
                format!("p{p:.1}")
            }
        };
        match (self.from_quantile, self.to_quantile) {
            (f, t) if f <= 0.0 => format!("≤ {}", q(t)),
            (f, t) if t >= 1.0 => format!("> {}", q(f)),
            (f, t) => format!("{}–{}", q(f), q(t)),
        }
    }

    pub fn weak(&self) -> bool {
        self.rows_count < FEW_ROWS
    }

    /// The stage that takes most of the band's time, and its share.
    pub fn top(&self) -> Option<(&str, f64)> {
        self.stages
            .iter()
            .max_by(|a, b| a.mean_ms.total_cmp(&b.mean_ms))
            .filter(|s| s.mean_ms > 0.0 && self.mean_ms > 0.0)
            .map(|s| (s.stage.as_str(), s.mean_ms / self.mean_ms))
    }
}

/// One interval of the stage timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StageInterval {
    pub t_s: f64,
    pub len_s: f64,
    /// Operations in each stage on average over the interval, in the order of [`STAGES`]; they
    /// add up to the operations in flight. An operation's stages are spread evenly over it.
    pub ops_in_stage: Vec<f64>,
}

/// What `level` requests in flight brought.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InflightPoint {
    pub inflight_count: u64,
    /// Requests answered per second while at the level.
    pub served_per_s: f64,
    /// The seconds the run held the level.
    pub held_s: f64,
    /// The median time to first byte of the requests sent at the level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttfb_p50_ms: Option<f64>,
}

/// What more requests in flight bought.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InflightCurve {
    pub points: Vec<InflightPoint>,
    /// The fewest requests in flight that served within 10 % of the most any level did, when the
    /// requests sent past it took that much longer; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knee_count: Option<u64>,
    /// Throughput still rose at the most in flight. Neither this nor a knee: the run cannot
    /// tell (it held too few levels, or its requests took too different times).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub still_rising: bool,
}

impl InflightCurve {
    /// What the curve says, in one line.
    pub fn sentence(&self) -> String {
        match (self.knee_count, self.still_rising) {
            (Some(k), _) => format!("nothing more is served past {k} in flight"),
            (None, true) => "throughput still rises at the most in flight".to_owned(),
            (None, false) => {
                "this run cannot tell where throughput stops rising: vary the load to see"
                    .to_owned()
            }
        }
    }
}

/// The successful requests of one direction and size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SizeBucket {
    /// `read` or `write`.
    pub direction: String,
    /// `[from, to)` body bytes.
    pub from_bytes: u64,
    pub to_bytes: u64,
    pub requests_count: u64,
    /// Median wait for the first byte (a write's: after its body was sent).
    pub wait_p50_ms: f64,
    /// Median time its body took.
    pub transfer_p50_ms: f64,
    /// Bytes over transfer time, of one stream (a write's over its whole request, as its body
    /// is still on its way while the answer is awaited: at least this fast); absent when the bodies arrived with the
    /// headers and the transfer took no time to measure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_mib_per_s: Option<f64>,
}

/// One connection over the window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConnLane {
    pub conn_id: u64,
    pub requests_count: u64,
    /// When it was dialed, in seconds from the window start; absent when it was open before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialed_at_s: Option<f64>,
    pub dial_ms: f64,
    /// Share of its time in the window, from its first request's start to the window's end, that
    /// a request was on it.
    pub busy_ratio: f64,
    /// The spans of its requests and of its dial, seconds from the window start (drawn, not
    /// serialized).
    #[serde(skip)]
    #[schemars(skip)]
    pub busy_s: Vec<(f64, f64)>,
    #[serde(skip)]
    #[schemars(skip)]
    pub dial_s: Vec<(f64, f64)>,
}

/// What the connections did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Connections {
    /// Connections that carried a request in the window.
    pub connections_count: u64,
    /// The mean of the connections' own busy shares.
    pub busy_ratio: f64,
    /// The connections in the order of their first request, at most [`MAX_LANES`].
    pub lanes: Vec<ConnLane>,
}

/// Connections drawn at most.
pub const MAX_LANES: usize = 32;

/// What `ConcurrentLimitLayer`'s HTTP limit did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConcurrentLimitEffect {
    pub limit_count: u64,
    /// Requests that waited for a permit.
    pub waited_requests_count: u64,
    pub waited_request_ratio: f64,
    /// The mean wait of those that did.
    pub wait_mean_ms: f64,
    /// Requests in flight on average, as a share of the limit.
    pub used_ratio: f64,
}

/// What `RetryLayer` did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RetryEffect {
    pub retries_count: u64,
    /// Operations that failed at first and succeeded on a retry.
    pub rescued_ops_count: u64,
    /// Operations that failed after their last retry.
    pub gave_up_ops_count: u64,
    /// The mean wait of an operation that was retried.
    pub wait_mean_ms: f64,
}

/// What a layer that cuts requests short did (`TailCutLayer`, `TimeoutLayer`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CutEffect {
    /// Requests it cut.
    pub cut_requests_count: u64,
    /// Operations with a cut request that then succeeded.
    pub rescued_ops_count: u64,
    pub failed_ops_count: u64,
}

/// What `CacheLayer` did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CacheEffect {
    pub hit_ratio: f64,
    /// Lookups answered without a request.
    pub requests_saved_count: u64,
    pub saved_bytes: u64,
}

/// What each layer of the operator did in the window. A layer the operator does not have is
/// absent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LayerEffects {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent_limit: Option<ConcurrentLimitEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_cut: Option<CutEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<CutEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheEffect>,
    /// Layers the operator has whose effect the profile does not see apart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_observed: Vec<String>,
}

impl LayerEffects {
    /// What layer `name` did, in one line (`None`: the operator does not have it).
    pub fn line(&self, name: &str) -> Option<String> {
        let pct = |x: f64| crate::util::percent(x, 1);
        let ms = crate::util::fmt_ms;
        let cut = |c: &CutEffect| {
            if c.cut_requests_count == 0 {
                "cut nothing".to_owned()
            } else {
                format!(
                    "cut {} requests · {} operations then succeeded · {} failed",
                    c.cut_requests_count, c.rescued_ops_count, c.failed_ops_count
                )
            }
        };
        match name {
            "concurrent_limit" => self.concurrent_limit.as_ref().map(|c| {
                format!(
                    "{} of requests waited for a permit, {} on average · {} of the limit in use",
                    pct(c.waited_request_ratio),
                    ms(c.wait_mean_ms),
                    pct(c.used_ratio)
                )
            }),
            "retry" => self.retry.as_ref().map(|r| {
                if r.retries_count == 0 {
                    "retried nothing".to_owned()
                } else {
                    format!(
                        "{} retries · {} operations rescued, {} given up · waited {} per retried operation",
                        r.retries_count,
                        r.rescued_ops_count,
                        r.gave_up_ops_count,
                        ms(r.wait_mean_ms)
                    )
                }
            }),
            "tail_cut" => self.tail_cut.as_ref().map(cut),
            "timeout" => self.timeout.as_ref().map(cut),
            "cache" => self.cache.as_ref().map(|c| {
                format!(
                    "{} of lookups hit · {} requests and {} saved",
                    pct(c.hit_ratio),
                    c.requests_saved_count,
                    crate::util::fmt_bytes(c.saved_bytes)
                )
            }),
            _ => None,
        }
        .or_else(|| {
            self.not_observed
                .iter()
                .any(|l| l == name)
                .then(|| "its effect is not observed on its own".to_owned())
        })
    }
}

/// How much of the work reached the application.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Efficiency {
    /// Operations that succeeded without a failed, retried or cut request; absent when the
    /// attempts of an operation were not linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_attempt_success_ratio: Option<f64>,
    /// Requests whose answer the application did not get (refused, failed or cut), of all.
    pub wasted_request_ratio: f64,
    /// The body bytes those moved, of all body bytes moved.
    pub wasted_bytes_ratio: f64,
    /// CPU time of the client per GiB the application read and wrote; absent for a range and
    /// when little was moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_s_per_gib: Option<f64>,
}

/// How far the run was from its limits, and what its tail is made of.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Headroom {
    /// Requests in flight on average.
    pub inflight_mean: f64,
    /// The same as a share of the fitted ceiling, when the run fitted one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_used_ratio: Option<f64>,
    /// Share of all operation time spent in the slowest 1 % of operations.
    pub slowest_time_ratio: f64,
    /// The stage the operations above the p99 spent most of their time in, and its share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_stage_ratio: Option<f64>,
}

/// See the module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Insight {
    /// Read from a sample of the operations, each weighted by those it stands for: counts are
    /// estimates.
    pub sampled: bool,
    pub bands: Vec<LatencyBand>,
    pub stage_timeline: Vec<StageInterval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inflight: Option<InflightCurve>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<SizeBucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connections: Option<Connections>,
    /// Absent for a production trace, which does not know the application's layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<LayerEffects>,
    /// Absent when the application labels no unit of its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_pace: Option<super::units::UnitPace>,
    pub efficiency: Efficiency,
    pub headroom: Headroom,
}

const BANDS: [(f64, f64); 5] = [
    (0.0, 0.5),
    (0.5, 0.9),
    (0.9, 0.99),
    (0.99, 0.999),
    (0.999, 1.0),
];

/// Each operation's time by stage (µs, in the order of [`STAGES`]), adding up to its latency:
/// its breakdown, with its time on the network divided between the request stages in proportion
/// to what its requests spent in each.
fn op_stages(ops: &[(&OpRow, f64)], reqs: &[&ReqRow]) -> Vec<[f64; 8]> {
    let mut net: IdMap<[f64; 4]> = Default::default();
    for q in reqs {
        let e = net.entry(q.op_id()).or_default();
        for (sum, us) in e
            .iter_mut()
            .zip([q.connect_us(), q.send_us(), q.ttfb_us(), q.body_us()])
        {
            *sum += us as f64;
        }
    }
    ops.iter()
        .map(|(o, _)| {
            let b = o.breakdown();
            let n = net.get(&o.op_id()).copied().unwrap_or_default();
            let on_net: f64 = n.iter().sum();
            let backend = b.backend_us as f64;
            // No request row says where the backend's time went: it is the service's.
            let part = |i: usize| match on_net > 0.0 {
                true => backend * n[i] / on_net,
                false if i == 2 => backend,
                false => 0.0,
            };
            let mut s = [
                b.queue_us as f64,
                b.cache_us as f64,
                part(0),
                part(1),
                part(2),
                part(3),
                b.retry_us as f64,
                b.client_us as f64,
            ];
            // What the breakdown leaves of the latency is the client's.
            let rest = o.latency_us() as f64 - s.iter().sum::<f64>();
            s[7] = (s[7] + rest).max(0.0);
            s
        })
        .collect()
}

fn bands(ops: &[(&OpRow, f64)], stages: &[[f64; 8]]) -> Vec<LatencyBand> {
    let mut order: Vec<usize> = (0..ops.len()).collect();
    order.sort_unstable_by_key(|i| (ops[*i].0.latency_us(), ops[*i].0.op_id()));
    let total: f64 = ops.iter().map(|x| x.1).sum();
    let mut out = Vec::new();
    let mut at = 0;
    let mut seen = 0.0;
    for (from, to) in BANDS {
        let (mut w, mut rows, mut lat) = (0.0, 0u64, 0.0);
        let mut sum = [0.0; 8];
        while at < order.len() && (seen < to * total - 1e-9 || to >= 1.0) {
            let i = order[at];
            let k = ops[i].1;
            for (s, v) in sum.iter_mut().zip(stages[i]) {
                *s += k * v;
            }
            lat += k * ops[i].0.latency_us() as f64;
            w += k;
            seen += k;
            rows += 1;
            at += 1;
        }
        if rows == 0 {
            continue;
        }
        out.push(LatencyBand {
            from_quantile: from,
            to_quantile: to,
            ops_count: w.round() as u64,
            rows_count: rows,
            mean_ms: lat / w / 1000.0,
            stages: STAGES
                .iter()
                .zip(sum)
                .map(|(s, v)| StageTime {
                    stage: (*s).to_owned(),
                    mean_ms: v / w / 1000.0,
                })
                .collect(),
        });
    }
    out
}

/// Intervals of the stage timeline at most.
const MAX_INTERVALS: f64 = 120.0;

/// A readable step of at least a twentieth of a second for a `window` long timeline.
pub(crate) fn readable_step(window: f64) -> f64 {
    [0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 300.0]
        .into_iter()
        .find(|s| window / s <= MAX_INTERVALS)
        .unwrap_or(window / MAX_INTERVALS)
}

fn stage_timeline(
    ops: &[(&OpRow, f64)],
    stages: &[[f64; 8]],
    (since, until): (f64, f64),
) -> Vec<StageInterval> {
    let window = until - since;
    if window <= 0.0 || ops.is_empty() {
        return Vec::new();
    }
    let step = readable_step(window);
    // At least a dozen operations to an interval, or it draws noise.
    let step = step.max((window * 12.0 / ops.len() as f64).min(window / 4.0));
    let n = crate::model::normalize::columns(window, step);
    let mut sum = vec![[0.0f64; 8]; n];
    for ((o, w), st) in ops.iter().zip(stages) {
        let lat = o.latency_us() as f64;
        if lat <= 0.0 {
            continue;
        }
        let a = o.t_us() as f64 / 1e6 - since;
        let b = a + lat / 1e6;
        let first = ((a / step).floor().max(0.0)) as usize;
        for (i, acc) in sum.iter_mut().enumerate().skip(first) {
            let lo = i as f64 * step;
            // The last column runs to the end of the window.
            let hi = if i + 1 == n { window } else { lo + step };
            if lo >= b {
                break;
            }
            let part = (b.min(hi) - a.max(lo)).max(0.0) * w / lat;
            for (x, v) in acc.iter_mut().zip(st) {
                *x += part * v;
            }
        }
    }
    sum.into_iter()
        .enumerate()
        .map(|(i, s)| {
            let lo = i as f64 * step;
            let len = if i + 1 == n { window - lo } else { step };
            StageInterval {
                t_s: since + lo,
                len_s: len,
                ops_in_stage: s.iter().map(|v| v / len).collect(),
            }
        })
        .collect()
}

/// A level says something alone when the run held it this long.
const KNEE_HELD_S: f64 = 0.2;

fn inflight(run: &Run) -> Option<InflightCurve> {
    let served = super::view::served_by_inflight(run);
    let ttfb: BTreeMap<u64, f64> = crate::analysis::limits::ttfb_by_level(
        &run.reqs,
        (0, (run.report.run.window_s * 1e6) as i64),
        run.report.self_stats.sched_lag_p99_ms.map(|ms| ms * 1e3),
    )
    .into_iter()
    .map(|(l, _, ms)| (u64::from(l), ms))
    .collect();
    let points: Vec<InflightPoint> = served
        .into_iter()
        .map(|(level, per_s, held_s)| InflightPoint {
            inflight_count: level,
            served_per_s: per_s,
            held_s,
            ttfb_p50_ms: ttfb.get(&level).copied(),
        })
        .collect();
    if points.len() < 3 {
        return None;
    }
    let (_, slots) = super::view::slots_by_inflight(run);
    let knee_count = knee(&points).filter(|k| levels_off(&slots, *k));
    let refused = run.report.resilience.throttled_responses as f64
        > REFUSED_RATIO * run.report.connections.requests.max(1) as f64;
    let still_rising = knee_count.is_none() && !refused && rises(&slots, &points);
    Some(InflightCurve {
        points,
        knee_count,
        still_rising,
    })
}

/// The requests sent at the levels of one range: how many were in flight (mean), the slot time
/// one answer took (its logarithm) and how far off that can be.
struct Slots {
    level: f64,
    ln_us: f64,
    error: f64,
}

/// The fewest requests that say how long one takes at some levels.
const MIN_SLOTS: usize = 20;
/// Standard errors two ranges must be apart by (the requests of one moment are alike, so their
/// spread understates it).
const SLOTS_Z: f64 = 3.0;
/// The share of requests refused (429/503) from which the slots, freed at once by a refusal, do
/// not show a service with room.
const REFUSED_RATIO: f64 = 0.01;

type SentAt = BTreeMap<u64, Vec<(f64, bool)>>;

fn slots(at: &SentAt, levels: std::ops::RangeInclusive<u64>) -> Option<Slots> {
    let sent = || {
        at.range(levels.clone())
            .flat_map(|(l, v)| v.iter().map(move |x| (*l, x)))
    };
    let n = sent().count();
    let answered = sent().filter(|(_, x)| x.1).count() as f64;
    let us: f64 = sent().map(|(_, x)| x.0).sum();
    if n < MIN_SLOTS || answered < 1.0 || us <= 0.0 {
        return None;
    }
    let each = us / answered;
    let off: f64 = sent()
        .map(|(_, x)| (x.0 - if x.1 { each } else { 0.0 }).powi(2))
        .sum();
    Some(Slots {
        level: sent().map(|(l, _)| l as f64).sum::<f64>() / n as f64,
        ln_us: each.ln(),
        error: off.sqrt() / us,
    })
}

/// By how much longer an answer took between two ranges of levels, against how many more were
/// in flight (logarithms: 1 is "all of it was waiting", 0 "none was"), as `(low, high)`.
fn waiting(few: &Slots, many: &Slots) -> Option<(f64, f64)> {
    let more = (many.level / few.level).ln();
    let half = SLOTS_Z * few.error.hypot(many.error);
    let grew = many.ln_us - few.ln_us;
    (more > 0.2).then_some(((grew - half) / more, (grew + half) / more))
}

/// Past `knee` in flight an answer takes longer by at least half of what the added requests
/// would explain: the rates of the levels alone put a knee where a few hung requests fell
/// (18.2: "nothing more is served past 3" of a service with no limit).
fn levels_off(at: &SentAt, knee: u64) -> bool {
    let few = slots(at, knee.div_ceil(2)..=knee);
    let many = slots(at, (knee * 5).div_ceil(4).max(knee + 1)..=u64::MAX);
    let w = few.zip(many).and_then(|(few, many)| waiting(&few, &many));
    w.is_some_and(|(low, _)| low >= 0.5)
}

/// At the most in flight an answer takes about as long as at half of it or fewer.
fn rises(at: &SentAt, points: &[InflightPoint]) -> bool {
    let Some(top) = points.last().map(|p| p.inflight_count) else {
        return false;
    };
    let few = slots(at, 1..=top / 2);
    let many = slots(at, (top * 4).div_ceil(5)..=u64::MAX);
    let w = few.zip(many).and_then(|(few, many)| waiting(&few, &many));
    w.is_some_and(|(_, high)| high <= 0.5)
}

/// The level past which nothing more is served. The best of many noisy levels is above what
/// the service gives (an M/M/4 queue's 16 levels read 358 to 441 per second past four), so the
/// best is taken of each level's median with its neighbours. A level held too briefly to say
/// anything alone is read with those beside it: left out, the knee skipped it (macOS CI held 5
/// to 9 for 0.14 to 0.19 s each, and read 10).
fn knee(points: &[InflightPoint]) -> Option<u64> {
    let held_s = |p: &[InflightPoint]| p.iter().map(|p| p.held_s).sum::<f64>();
    // The most in flight the run held; the few moments above it say nothing.
    let n = (1..=points.len())
        .rev()
        .find(|&n| held_s(&points[n - 1..]) >= KNEE_HELD_S)?;
    let points = &points[..n];
    let rates: Vec<f64> = (0..n)
        .map(|i| {
            let near = (0..n)
                .map(|k| &points[i.saturating_sub(k)..(i + k + 1).min(n)])
                .find(|w| held_s(w) >= KNEE_HELD_S)
                .unwrap_or(points);
            near.iter().map(|p| p.served_per_s * p.held_s).sum::<f64>() / held_s(near)
        })
        .collect();
    let best = rates
        .windows(3)
        .map(|w| {
            let mut v = [w[0], w[1], w[2]];
            v.sort_by(f64::total_cmp);
            v[1]
        })
        .fold(0.0, f64::max);
    let top = points[n - 1].inflight_count;
    points
        .iter()
        .zip(&rates)
        .find(|(_, r)| best > 0.0 && **r >= 0.9 * best)
        .map(|(p, _)| p.inflight_count)
        // Close to the most held, nothing says it stops there.
        .filter(|k| k * 5 <= top * 4)
}

fn sizes(reqs: &[&ReqRow], weight: &dyn Fn(&ReqRow) -> f64) -> Vec<SizeBucket> {
    type Row = (f64, u64, u64, u64);
    let mut by: BTreeMap<(bool, u32), Vec<Row>> = BTreeMap::new();
    for q in reqs.iter().filter(|q| !q.is_error() && !q.is_throttle()) {
        let write = q.bytes_up() > q.bytes_down();
        let bytes = q.bytes_up().max(q.bytes_down());
        // Only bodies: a listing's page or a HEAD has a size nobody chose.
        if bytes == 0
            || !matches!(
                q.api(),
                crate::trace::Api::GetObject
                    | crate::trace::Api::PutObject
                    | crate::trace::Api::UploadPart
            )
        {
            continue;
        }
        let transfer = if write { q.send_us() } else { q.body_us() };
        // Buckets of four times: 1–4 KiB, 4–16 KiB, …
        by.entry((write, bytes.ilog2() / 2)).or_default().push((
            weight(q),
            bytes,
            q.ttfb_us(),
            transfer,
        ));
    }
    by.into_iter()
        .map(|((write, b), rows)| {
            let median = |f: fn(&Row) -> u64| {
                let mut v: Vec<(u64, f64)> = rows.iter().map(|r| (f(r), r.0)).collect();
                crate::analysis::stats::weighted_quantile_us_ms(&mut v, 0.5)
            };
            let bytes: f64 = rows.iter().map(|r| r.0 * r.1 as f64).sum();
            // A write's body is "sent" once the socket's buffer took it, long before the link
            // carried it (a 32 MiB/s link read 136): its rate counts the wait too.
            let us = |r: &Row| r.3 + if write { r.2 } else { 0 };
            let secs: f64 = rows.iter().map(|r| r.0 * us(r) as f64 / 1e6).sum();
            let transfer_p50_ms = median(|r| r.3);
            SizeBucket {
                direction: if write { "write" } else { "read" }.to_owned(),
                from_bytes: 1 << (2 * b),
                to_bytes: 1u64.checked_shl(2 * b + 2).unwrap_or(u64::MAX),
                requests_count: rows.iter().map(|r| r.0).sum::<f64>().round() as u64,
                wait_p50_ms: median(|r| r.2),
                transfer_p50_ms,
                stream_mib_per_s: (transfer_p50_ms >= 0.1 && secs > 0.0)
                    .then_some(bytes / secs / (1024.0 * 1024.0)),
            }
        })
        .collect()
}

fn connections(reqs: &[&ReqRow], (since, until): (f64, f64)) -> Option<Connections> {
    let mut by: BTreeMap<u64, Vec<&ReqRow>> = BTreeMap::new();
    for q in reqs.iter().filter(|q| q.conn_id() > 0) {
        by.entry(q.conn_id()).or_default().push(q);
    }
    if by.is_empty() || until <= since {
        return None;
    }
    // Requests closer than a pixel of a wide chart are one span.
    let gap = (until - since) / 2000.0;
    let mut lanes: Vec<(f64, ConnLane)> = by
        .into_iter()
        .map(|(id, mut qs)| {
            qs.sort_by_key(|q| q.t_us());
            let clip = |v: f64| v.clamp(since, until);
            let mut busy_s: Vec<(f64, f64)> = Vec::new();
            let mut dial_s = Vec::new();
            let mut dial_ms = 0.0;
            let mut busy = 0.0;
            let mut end = f64::MIN;
            for q in &qs {
                // The connection is the request's from the end of its wait on.
                let from = (q.t_us() + q.queue_us() as i64) as f64 / 1e6;
                let on = from + q.connect_us() as f64 / 1e6;
                let to = (q.t_us() + q.total_us() as i64) as f64 / 1e6;
                if q.connect_us() > 0 && !q.reused() {
                    dial_s.push((clip(from), clip(on)));
                    dial_ms += q.connect_us() as f64 / 1000.0;
                }
                let (a, b) = (clip(on), clip(to.max(on)));
                // Streams of one HTTP/2 connection overlap: time counts once.
                busy += (b - a.max(end)).max(0.0);
                end = end.max(b);
                match busy_s.last_mut() {
                    Some(last) if a - last.1 <= gap => last.1 = last.1.max(b),
                    _ => busy_s.push((a, b)),
                }
            }
            let first = dial_s
                .first()
                .map_or(busy_s[0].0, |d: &(f64, f64)| d.0.min(busy_s[0].0));
            (
                first,
                ConnLane {
                    conn_id: id,
                    requests_count: qs.len() as u64,
                    dialed_at_s: dial_s.first().map(|d| d.0),
                    dial_ms,
                    busy_ratio: (busy / (until - first).max(1e-9)).min(1.0),
                    busy_s,
                    dial_s,
                },
            )
        })
        .collect();
    lanes.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.conn_id.cmp(&b.1.conn_id)));
    let n = lanes.len();
    Some(Connections {
        connections_count: n as u64,
        busy_ratio: lanes.iter().map(|l| l.1.busy_ratio).sum::<f64>() / n as f64,
        lanes: lanes.into_iter().take(MAX_LANES).map(|l| l.1).collect(),
    })
}

/// A request waited when it did for longer than bookkeeping takes.
const WAITED_US: u64 = 100;

fn is_cut(q: &ReqRow) -> bool {
    q.detail.as_deref().is_some_and(|d| d.cut)
}

fn is_aborted(q: &ReqRow) -> bool {
    q.detail.as_deref().is_some_and(|d| d.aborted)
}

/// The answer never reached the application: refused, failed, cut or dropped.
fn is_wasted(q: &ReqRow) -> bool {
    // A 404 or a failed precondition is an answer.
    let answered = matches!(q.status(), 304 | 404 | 409 | 412 | 416);
    is_cut(q) || is_aborted(q) || q.is_throttle() || (q.is_error() && !answered)
}

struct Rows<'a> {
    run: &'a Run,
    ops: Vec<(&'a OpRow, f64)>,
    reqs: Vec<&'a ReqRow>,
    weights: IdMap<f64>,
    whole: bool,
    inflight_mean: f64,
}

impl Rows<'_> {
    fn weight(&self, q: &ReqRow) -> f64 {
        self.weights.get(&q.op_id()).copied().unwrap_or(1.0)
    }

    fn count(&self, f: impl Fn(&ReqRow) -> bool) -> f64 {
        self.reqs
            .iter()
            .filter(|q| f(q))
            .map(|q| self.weight(q))
            .sum()
    }

    fn cut_effect(&self, cut: fn(&ReqRow) -> bool) -> CutEffect {
        let ok: IdMap<(bool, f64)> = self
            .ops
            .iter()
            .map(|(o, w)| (o.op_id(), (o.ok(), *w)))
            .collect();
        let (mut n, mut seen) = (0.0, IdMap::<()>::default());
        let (mut rescued, mut failed) = (0.0, 0.0);
        for q in self.reqs.iter().filter(|q| cut(q)) {
            // A request of an operation the end of the window cut was not the layer's.
            let Some((ok, w)) = ok.get(&q.op_id()) else {
                continue;
            };
            n += w;
            if seen.insert(q.op_id(), ()).is_none() {
                *(if *ok { &mut rescued } else { &mut failed }) += w;
            }
        }
        CutEffect {
            cut_requests_count: n.round() as u64,
            rescued_ops_count: rescued.round() as u64,
            failed_ops_count: failed.round() as u64,
        }
    }

    fn layers(&self) -> Option<LayerEffects> {
        let r = &self.run.report;
        if r.is_trace() {
            return None;
        }
        let l = &r.spec.profile.operator.layers;
        let mut e = LayerEffects::default();
        if let Some(c) = &l.concurrent_limit {
            match c.http {
                // An adaptive rate limit waits at the same place.
                Some(limit) if limit > 0 && l.aimd.is_none() => {
                    let waited = |q: &ReqRow| {
                        let dial = q
                            .detail
                            .as_deref()
                            .and_then(|d| d.dial_wait_us)
                            .unwrap_or(0);
                        q.queue_us().saturating_sub(dial)
                    };
                    let n = self.count(|q| waited(q) > WAITED_US);
                    let us: f64 = self
                        .reqs
                        .iter()
                        .filter(|q| waited(q) > WAITED_US)
                        .map(|q| self.weight(q) * waited(q) as f64)
                        .sum();
                    e.concurrent_limit = Some(ConcurrentLimitEffect {
                        limit_count: limit as u64,
                        waited_requests_count: n.round() as u64,
                        waited_request_ratio: n / self.count(|_| true).max(1.0),
                        wait_mean_ms: if n > 0.0 { us / n / 1000.0 } else { 0.0 },
                        used_ratio: self.inflight_mean / limit as f64,
                    });
                }
                _ => e.not_observed.push("concurrent_limit".into()),
            }
        }
        if l.retry.is_some() {
            let mut x = RetryEffect {
                retries_count: 0,
                rescued_ops_count: 0,
                gave_up_ops_count: 0,
                wait_mean_ms: 0.0,
            };
            let (mut retries, mut rescued, mut gave_up, mut wait) = (0.0, 0.0, 0.0, 0.0);
            for (o, w) in self.ops.iter().filter(|(o, _)| o.attempts() > 1) {
                retries += w * f64::from(o.attempts() - 1);
                wait += w * o.breakdown().retry_us as f64 / 1000.0;
                *(if o.ok() { &mut rescued } else { &mut gave_up }) += w;
            }
            if rescued + gave_up > 0.0 {
                x = RetryEffect {
                    retries_count: retries.round() as u64,
                    rescued_ops_count: rescued.round() as u64,
                    gave_up_ops_count: gave_up.round() as u64,
                    wait_mean_ms: wait / (rescued + gave_up),
                };
            }
            e.retry = Some(x);
        }
        if l.tail_cut.is_some() {
            e.tail_cut = Some(self.cut_effect(is_cut));
        }
        if l.timeout.is_some() {
            e.timeout = Some(self.cut_effect(|q| is_aborted(q) && !is_cut(q)));
        }
        if l.cache.is_some() {
            match r.cache.lookups {
                n if n > 0 && self.whole => {
                    e.cache = Some(CacheEffect {
                        hit_ratio: r.cache.hit_ratio,
                        requests_saved_count: r.cache.hits,
                        saved_bytes: r.bytes.cache_hit_bytes,
                    })
                }
                _ => e.not_observed.push("cache".into()),
            }
        }
        for (name, on) in [
            ("aimd", l.aimd.is_some()),
            ("throttle", l.throttle.is_some()),
        ] {
            if on {
                e.not_observed.push(name.into());
            }
        }
        Some(e)
    }

    fn efficiency(&self) -> Efficiency {
        let r = &self.run.report;
        let linked = r.resilience.retry_linking != crate::trace::RetryLinking::Unlinked;
        let bad: IdMap<()> = self
            .reqs
            .iter()
            .filter(|q| is_wasted(q))
            .map(|q| (q.op_id(), ()))
            .collect();
        let ops: f64 = self.ops.iter().map(|x| x.1).sum();
        let clean: f64 = self
            .ops
            .iter()
            .filter(|(o, _)| o.ok() && o.attempts() <= 1 && !bad.contains_key(&o.op_id()))
            .map(|x| x.1)
            .sum();
        let bytes = |f: fn(&ReqRow) -> bool| -> f64 {
            self.reqs
                .iter()
                .filter(|q| f(q))
                .map(|q| self.weight(q) * (q.bytes_up() + q.bytes_down()) as f64)
                .sum()
        };
        let logical = (r.bytes.logical_read + r.bytes.logical_write) as f64;
        let p = &r.self_stats.process;
        Efficiency {
            first_attempt_success_ratio: (linked && ops > 0.0).then_some(clean / ops),
            wasted_request_ratio: self.count(is_wasted) / self.count(|_| true).max(1.0) + 0.0,
            wasted_bytes_ratio: bytes(is_wasted) / bytes(|_| true).max(1.0) + 0.0,
            cpu_s_per_gib: (self.whole && p.cpu_ratio > 0.0 && logical >= 1048576.0 * 64.0)
                .then_some(p.cpu_ratio * r.run.window_s / (logical / (1u64 << 30) as f64)),
        }
    }
}

impl Insight {
    /// The insight of `run` over `[since, until)` seconds of its window, or the whole of it;
    /// `None` when no trace row of an operation started then.
    pub fn of(run: &Run, range: Option<(f64, f64)>) -> Option<Self> {
        let r = &run.report;
        let window = range.unwrap_or((0.0, r.run.window_s));
        let (lo, hi) = (
            (window.0 * 1e6) as i64,
            range.map_or(i64::MAX, |x| (x.1 * 1e6) as i64),
        );
        let weights = run.op_weights();
        let ops: Vec<(&OpRow, f64)> = run
            .ops
            .iter()
            .filter(|o| o.t_us() >= lo && o.t_us() < hi)
            .map(|o| (o, weights.get(&o.op_id()).copied().unwrap_or(1.0)))
            .collect();
        if ops.is_empty() {
            return None;
        }
        // The stages of an operation of the range, whenever its requests ran.
        let ids: IdMap<()> = ops.iter().map(|(o, _)| (o.op_id(), ())).collect();
        let own: Vec<&ReqRow> = run
            .reqs
            .iter()
            .filter(|q| ids.contains_key(&q.op_id()))
            .collect();
        let stages = op_stages(&ops, &own);
        let bands = bands(&ops, &stages);
        let total: f64 = ops.iter().map(|(o, w)| w * o.latency_us() as f64).sum();
        let tail = || bands.iter().filter(|b| b.from_quantile >= 0.99);
        let tail_time: f64 = tail()
            .map(|b| b.mean_ms * 1000.0 * b.ops_count as f64)
            .sum();
        let mut by: BTreeMap<&str, f64> = BTreeMap::new();
        for b in tail() {
            for s in &b.stages {
                *by.entry(s.stage.as_str()).or_default() += s.mean_ms * b.ops_count as f64;
            }
        }
        let p99 = by
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .filter(|x| *x.1 > 0.0)
            .map(|(k, v)| ((*k).to_owned(), v / by.values().sum::<f64>()));
        let reqs: Vec<&ReqRow> = run
            .reqs
            .iter()
            .filter(|q| q.t_us() >= lo && q.t_us() < hi)
            .collect();
        let sampled = r.sampling.seen_ops_count > r.sampling.kept_ops_count;
        let weight = |q: &ReqRow| weights.get(&q.op_id()).copied().unwrap_or(1.0);
        let len = (window.1 - window.0).max(1e-9);
        // A run's own time-weighted mean; a range's from the time its requests held the service.
        let inflight_mean = match range {
            None if r.capacity.observed.inflight_mean > 0.0 => r.capacity.observed.inflight_mean,
            _ => {
                reqs.iter()
                    .map(|q| weight(q) * q.total_us().saturating_sub(q.queue_us()) as f64 / 1e6)
                    .sum::<f64>()
                    / len
            }
        };
        let sizes = sizes(&reqs, &weight);
        let connections = connections(&reqs, window);
        let stage_timeline = stage_timeline(&ops, &stages, window);
        let rows = Rows {
            run,
            ops,
            reqs,
            weights: weights.clone(),
            whole: range.is_none(),
            inflight_mean,
        };
        Some(Self {
            sampled,
            stage_timeline,
            // Levels need every request: a sample's are too low.
            inflight: (range.is_none() && !sampled)
                .then(|| inflight(run))
                .flatten(),
            sizes,
            connections,
            layers: rows.layers(),
            unit_pace: super::units::UnitPace::of(run, window),
            efficiency: rows.efficiency(),
            headroom: Headroom {
                inflight_mean,
                ceiling_used_ratio: r
                    .capacity
                    .inflight_ceiling
                    .filter(|c| c.requests > 0.0)
                    .map(|c| inflight_mean / c.requests),
                // An empty sum is −0.
                slowest_time_ratio: tail_time / total.max(1e-9) + 0.0,
                p99_stage: p99.as_ref().map(|x| x.0.clone()),
                p99_stage_ratio: p99.map(|x| x.1),
            },
            bands,
        })
    }
}

impl Efficiency {
    /// The efficiency on one line.
    pub fn line(&self) -> String {
        let pct = |x: f64| crate::util::percent(x, 1);
        let mut v = Vec::new();
        if let Some(f) = self.first_attempt_success_ratio {
            v.push(format!(
                "{} of operations succeeded at the first attempt",
                pct(f)
            ));
        }
        v.push(format!(
            "{} of requests and {} of bytes wasted",
            pct(self.wasted_request_ratio),
            pct(self.wasted_bytes_ratio)
        ));
        if let Some(c) = self.cpu_s_per_gib {
            v.push(format!("{c:.2} CPU s/GiB"));
        }
        v.join(" · ")
    }
}

impl Headroom {
    /// The headroom on one line.
    pub fn line(&self) -> String {
        let pct = |x: f64| crate::util::percent(x, 0);
        let mut v = vec![format!(
            "{:.1} requests in flight on average",
            self.inflight_mean
        )];
        if let Some(u) = self.ceiling_used_ratio {
            v[0] += &format!(", {} of the fitted ceiling", pct(u));
        }
        v.push(format!(
            "the slowest 1 % of operations take {} of the time",
            pct(self.slowest_time_ratio)
        ));
        if let (Some(s), Some(x)) = (&self.p99_stage, self.p99_stage_ratio) {
            v.push(format!("{} of theirs is {s}", pct(x)));
        }
        v.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(rows: &[(u64, f64, f64)]) -> Vec<InflightPoint> {
        rows.iter()
            .map(|&(inflight_count, held_s, served_per_s)| InflightPoint {
                inflight_count,
                served_per_s,
                held_s,
                ttfb_p50_ms: None,
            })
            .collect()
    }

    #[test]
    fn the_knee_reads_briefly_held_levels_together() {
        // Four servers behind a queue, as macOS CI measured them: 5 to 9 held under 0.2 s each.
        let queueing = points(&[
            (1, 0.440, 85.5),
            (2, 0.077, 195.6),
            (3, 0.145, 237.5),
            (4, 0.233, 289.1),
            (5, 0.193, 388.6),
            (6, 0.191, 401.0),
            (7, 0.175, 465.0),
            (8, 0.143, 354.7),
            (9, 0.149, 371.3),
            (10, 0.264, 382.4),
            (11, 0.169, 384.6),
            (12, 0.126, 403.8),
            (13, 0.129, 388.9),
            (14, 0.155, 391.7),
            (15, 0.227, 394.9),
            (16, 0.675, 407.4),
        ]);
        let k = knee(&queueing).unwrap();
        assert!((5..=6).contains(&k), "{k}");

        // Levels held long enough each stand alone.
        let long: Vec<_> = [100.0, 200.0, 300.0, 400.0, 400.0, 400.0, 400.0, 400.0]
            .iter()
            .zip(1..)
            .map(|(&r, l)| (l, 1.0, r))
            .collect();
        assert_eq!(knee(&points(&long)), Some(4));

        // A rate that still rises at the most in flight has no knee.
        let rising: Vec<_> = (1..=8).map(|l| (l, 0.15, 100.0 * l as f64)).collect();
        assert_eq!(knee(&points(&rising)), None);
        // Nor do a few moments above it make one.
        let mut moments: Vec<_> = (1..=8).map(|l| (l, 1.0, 100.0 * l as f64)).collect();
        moments.extend((9..=20).map(|l| (l, 0.01, 800.0)));
        assert_eq!(knee(&points(&moments)), None);
    }

    /// A run whose requests `(sent ms, took ms)` are all answered.
    fn sent(reqs: impl IntoIterator<Item = (f64, f64)>) -> Run {
        let mut run = crate::analysis::simulate::tests::straggler_run();
        run.ops.clear();
        run.reqs = (reqs.into_iter())
            .map(|(t, ms)| {
                crate::analysis::outliers::test_req((t * 1000.0) as i64, (ms * 1000.0) as u64)
            })
            .collect();
        run.report.connections.requests = run.reqs.len() as u64;
        run
    }

    /// One second at each of 1 to 16 in flight, each request taking `ms(level)`.
    fn stairs(ms: impl Fn(u64) -> f64) -> Vec<(f64, f64)> {
        let mut v = Vec::new();
        for level in 1..=16u64 {
            let (from, took) = ((level - 1) as f64 * 1000.0, ms(level));
            for worker in 0..level {
                let mut t = from + took * worker as f64 / level as f64;
                while t + took <= from + 1000.0 {
                    v.push((t, took));
                    t += took;
                }
            }
        }
        v
    }

    /// 18.3 H: a knee, still rising, or that the run cannot tell. 18.2 said "nothing more is
    /// served past 3" of a service with no limit whose requests hung now and then, and "still
    /// rises" of what it could not know.
    #[test]
    fn the_inflight_curve_says_when_it_cannot_tell() {
        let curve = |reqs| inflight(&sent(reqs)).expect("sixteen levels");
        // No limit: a request takes as long however many are beside it.
        let c = curve(stairs(|_| 10.0));
        assert_eq!((c.knee_count, c.still_rising), (None, true), "{c:?}");
        // Four servers: past four in flight, a request waits its turn.
        let c = curve(stairs(|n| 10.0 * (n as f64 / 4.0).max(1.0)));
        assert!(c.knee_count.is_some_and(|k| (4..=5).contains(&k)), "{c:?}");
        assert!(!c.still_rising);
        // Eight workers of 10 ms, and one request in fifty hangs for 400 ms whatever is
        // beside it.
        let mut hangs = Vec::new();
        for worker in 0..8u64 {
            let (mut t, mut n) = (worker as f64, worker * 7);
            while t < 8000.0 {
                n += 1;
                let took = if n % 50 == 0 { 400.0 } else { 10.0 };
                hangs.push((t, took));
                // The worker is at something else for a while.
                t += took + (n * 7919 % 30) as f64;
            }
        }
        let c = curve(hangs);
        assert_eq!(c.knee_count, None, "{c:?}");
        if !c.still_rising {
            assert!(c.sentence().contains("cannot tell"), "{c:?}");
        }
    }
}
