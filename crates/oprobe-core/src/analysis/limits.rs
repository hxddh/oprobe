//! Limit-model fitting (design v5 §4, fixes A1, A3, A5, A7, A8, A9): competing hypotheses
//! about what limits a run, fitted side by side to its request rows and selected by penalised
//! likelihood (BIC: `−2·LL + k·ln n`).
//!
//! **Throttle family** — a Bernoulli model of every request's throttled flag (429/503). Each
//! model predicts which arrivals the service rejects; the observed misclassification rates on
//! either side are its two free noise parameters:
//! - [`HypothesisKind::None`]: throttling at a constant rate, unrelated to load or time
//!   (random 503s);
//! - [`HypothesisKind::InflightLimit`]: arrivals above `ceiling` requests in flight;
//! - [`HypothesisKind::RateLimit`]: a token bucket (`rps`, `burst`) replayed over the arrival
//!   times — the throttle share then depends on the accepted rate per window, not on
//!   concurrency;
//! - [`HypothesisKind::KeyLimit`]: one token bucket per key (or per prefix);
//! - [`HypothesisKind::TimeVarying`]: a token bucket whose rate changes at a change point.
//!
//! **Latency family** — when nothing (significant) is throttled:
//! - [`HypothesisKind::Queueing`]: time to first byte grows with the requests in flight above
//!   `servers` (`W = s · (1 + max(0, L − c) / c)`), against a constant latency;
//! - [`HypothesisKind::BandwidthCap`]: each stream's body rate (response bodies, or request
//!   bodies on an upload-bound link) is the aggregate cap divided by
//!   the concurrent streams (`rate = C / n̄`), against a per-stream rate independent of `n̄`.
//!
//! [`HypothesisKind::ClientBound`] comes from the client's CPU: a saturated load generator
//! overrides the latency family (its throughput says nothing about the service).
//!
//! The selected hypothesis is listed first. Its confidence comes from the BIC gap to the best
//! alternative (≥ 10: high, ≥ 4: medium); no limit is asserted below medium confidence.

use std::collections::HashMap;

use super::capacity::Confidence;
use super::hypothesis::{Direction, Hypothesis, HypothesisKind, HypothesisParams};
use crate::model::{OpRow, ReqRow};

/// What the rows do not carry: the client's own CPU and scheduling lag.
///
/// A lag alone never makes the fit `ClientBound` (A1, 11.2): `findings::derive` judges the
/// timing it reads against the lag, and the lag spreads the bursts the fit reads
/// ([`Burst::for_lag`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FitInputs {
    /// Busy CPU of the load generator as a share of its cores (1 = every core busy,
    /// [`crate::engine::selfobs::cpu_busy_ratio`]).
    pub client_cpu_busy_ratio: Option<f64>,
    /// The client's scheduler lag, p99 (µs): how far one wave of requests spreads
    /// ([`Burst::for_lag`]).
    pub sched_lag_p99_us: Option<f64>,
}

impl FitInputs {
    /// What a report measured of its client (`report.self`): the inputs the report builder
    /// fits with, and every later fit of the same rows.
    pub(crate) fn of(s: &crate::model::SelfStats) -> Self {
        Self {
            client_cpu_busy_ratio: Some(s.cpu_busy_ratio()),
            sched_lag_p99_us: s.sched_lag_p99_ms.map(|ms| ms * 1e3),
        }
    }
}

/// BIC gap to the runner-up for high confidence.
const BIC_HIGH: f64 = 10.0;
/// BIC gap to the runner-up for medium confidence.
const BIC_MEDIUM: f64 = 4.0;
/// The smallest token-bucket burst tried, as a share of its rate (per second).
const MIN_BURST_FACTOR: f64 = 0.02;
/// The largest token-bucket burst tried, in seconds of its rate.
const MAX_BURST_FACTOR: f64 = 10.0;
/// The token-bucket bursts tried, in seconds of its rate.
const BURST_FACTORS: [f64; 7] = [MIN_BURST_FACTOR, 0.05, 0.1, 0.3, 1.0, 3.0, MAX_BURST_FACTOR];
/// Throttled requests below this count are never fitted (a handful of 503s is noise).
const MIN_THROTTLED: u64 = 5;
/// CPU busy share at which the client is the bottleneck.
pub(crate) const CLIENT_BOUND_RATIO: f64 = 0.85;

/// One request as the models see it.
#[derive(Clone, Copy, Debug, Default)]
struct Obs {
    /// Arrival at the server (µs).
    t: i64,
    /// Requests in flight at the arrival, itself included.
    level: u32,
    thr: bool,
    ok: bool,
    ttfb_us: u64,
    /// Index into the key table.
    key: u32,
    /// Index into the prefix table.
    prefix: u32,
    /// The request's API class (an index: equal for requests of one storage API).
    api: u32,
    body: (i64, i64),
    bytes_down: u64,
    /// From the start of the send until the first response byte (µs), and its bytes.
    upload: (i64, i64),
    bytes_up: u64,
    /// Service time as the server sees it: send + time to first byte (µs).
    svc_us: i64,
}

/// `[start, end)` of a request in flight, the one interval of the in-flight models (capacity
/// and limits): from the end of the client's queue and connection setup until its response
/// body has arrived. A server holds a request's slot until it has sent the body (the lab
/// does, `lab/mod.rs` `InflightBody`); 10.1 ended it at the first byte, so the client's
/// level trailed the server's by the bodies still streaming. Starting at the send and
/// ending at the last byte, it contains the server's interval: the client's level leads.
/// Rows without a time to first byte end with the request.
pub(crate) fn server_interval(q: &ReqRow) -> (i64, i64) {
    let start = q.t_us() + (q.queue_us() + q.connect_us()) as i64;
    let end = if q.ttfb_us() > 0 {
        start + (q.send_us() + q.ttfb_us() + q.body_us()) as i64
    } else {
        q.t_us() + q.total_us() as i64
    };
    (start, end.max(start + 1))
}

/// When starts are one burst ([`arrival_levels`]): chained within `gap_us` of each other,
/// over at most `span_us`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Burst {
    pub gap_us: i64,
    pub span_us: i64,
}

impl Burst {
    /// The requests of a wave (a window's first, retries after one backoff) start within
    /// tens of microseconds of each other on an idle client: 250 µs chains them, and no
    /// burst spans more than 1 ms, so a steady stream never chains into one. A client whose
    /// scheduler lags (p99 `sched_lag_p99_us`) spreads one wave over that lag: the windows
    /// grow with it (10.1 kept them fixed, and a loaded CI runner read one wave as several).
    pub(crate) fn for_lag(sched_lag_p99_us: Option<f64>) -> Self {
        let lag = sched_lag_p99_us
            .filter(|l| l.is_finite() && *l > 0.0)
            .map_or(0, |l| l.round() as i64);
        Self {
            gap_us: 250.max(lag),
            span_us: 1_000.max(4 * lag),
        }
    }
}

/// The requests in flight over time: one sweep gives each arrival's level, the peak and the
/// time-weighted mean, so no request arrives above the peak (11.0 D5: capacity swept the
/// stamps a second time for its peak and mean, and read a peak below an arrival's level).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Inflight {
    /// Requests in flight when each request arrived, itself included (in the order given).
    pub levels: Vec<u32>,
    /// The most requests in flight at once, carried ones included.
    pub peak: u64,
    /// The in-flight count integrated over time (request·µs) from `from_us` to `to_us`.
    pub area: f64,
    /// The first start and the last end of the sweep (µs).
    pub from_us: i64,
    pub to_us: i64,
}

impl Inflight {
    /// Time-weighted mean of requests in flight over the sweep.
    pub(crate) fn mean(&self) -> f64 {
        self.area / (self.to_us - self.from_us).max(1) as f64
    }
}

/// Requests in flight when each request of `reqs` arrived, itself included: the one level
/// kernel of capacity and limits. `iv` are their [`server_interval`]s; `carried` the
/// intervals of requests issued before them that still ran (in flight, not arrivals: 9.7 A1).
///
/// A burst reaches the server in an order its stamps do not show, and an in-flight limit
/// throttles whichever arrive last: its requests arrive together, the clean ones before the
/// throttled. Read in the client's order, a throttle stamped early in a burst sat far below
/// the limit (the 10.0 release: 9 and 12–15 on a lab limited at 24). So each start moves
/// back to its burst's first, which only counts more in flight. A burst holds only requests
/// in flight together: a clean request that ended since the burst's first start closes it
/// (fast sequential requests are no burst), and so does any ended request before a throttled
/// one (a refused request ending first is what a burst against a limit looks like).
pub(crate) fn arrival_levels(
    reqs: &[&ReqRow],
    iv: &[(i64, i64)],
    carried: &[(i64, i64)],
    burst: Burst,
) -> Inflight {
    let mut order: Vec<usize> = (0..iv.len()).collect();
    order.sort_unstable_by_key(|&i| iv[i].0);
    let mut key = vec![0i64; iv.len()];
    let mut ends_all: Vec<i64> = iv.iter().map(|x| x.1).collect();
    let mut ends_clean: Vec<i64> = iv
        .iter()
        .zip(reqs)
        .filter(|(_, q)| !q.is_throttle())
        .map(|(x, _)| x.1)
        .collect();
    ends_all.sort_unstable();
    ends_clean.sort_unstable();
    let ended_within = |ends: &[i64], from: i64, to: i64| {
        let i = ends.partition_point(|e| *e <= from);
        ends.get(i).is_some_and(|e| *e <= to)
    };
    let (mut first, mut prev) = (i64::MIN, i64::MIN);
    for i in order {
        let s = iv[i].0;
        if prev == i64::MIN
            || s - prev > burst.gap_us
            || s - first > burst.span_us
            || ended_within(&ends_clean, first, s)
            || (reqs[i].is_throttle() && ended_within(&ends_all, first, s))
        {
            first = s;
        }
        key[i] = first;
        prev = s;
    }
    let from = iv.iter().map(|x| x.0).min().unwrap_or(0);
    let mut ev: Vec<(i64, i32, usize)> = Vec::with_capacity(iv.len() * 2 + carried.len() * 2);
    for (i, (_, e)) in iv.iter().enumerate() {
        ev.push((key[i], 1, i));
        ev.push((*e, -1, i));
    }
    for (s, e) in carried {
        ev.push(((*s).max(from), 1, usize::MAX));
        ev.push((*e, -1, usize::MAX));
    }
    // At one instant: ends first, then what was carried, then the own arrivals, the clean
    // before the throttled, each in the order of its own start.
    ev.sort_unstable_by_key(|e| {
        let own = e.2 != usize::MAX;
        let (throttled, at) = if own {
            (reqs[e.2].is_throttle(), iv[e.2].0)
        } else {
            (false, e.0)
        };
        (e.0, e.1, own, throttled, at)
    });
    let mut out = Inflight {
        levels: vec![1u32; iv.len()],
        from_us: ev.first().map_or(0, |e| e.0),
        ..Default::default()
    };
    let (mut cur, mut last) = (0i64, out.from_us);
    for (t, d, i) in ev {
        out.area += cur as f64 * (t - last) as f64;
        last = t;
        cur += i64::from(d);
        out.peak = out.peak.max(cur.max(0) as u64);
        if d > 0 && i != usize::MAX {
            out.levels[i] = cur.max(1) as u32;
        }
    }
    out.to_us = last;
    out
}

/// Arrivals per in-flight level: `(level, clean, throttled)` for every level an arrival was
/// seen at, ascending; one pass over the arrivals (10.1 scanned them once per level).
pub(crate) fn level_table(arrivals: impl IntoIterator<Item = (u32, bool)>) -> Vec<(u64, u64, u64)> {
    let mut dense: Vec<(u64, u64)> = Vec::new();
    for (l, thr) in arrivals {
        let l = l as usize;
        if dense.len() <= l {
            dense.resize(l + 1, (0, 0));
        }
        dense[l].0 += 1;
        dense[l].1 += u64::from(thr);
    }
    dense
        .iter()
        .enumerate()
        .filter(|(_, (n, _))| *n > 0)
        .map(|(l, (n, t))| (l as u64, n - t, *t))
        .collect()
}

/// The split of `lv` (`(level, clean, throttled)`, ascending) at each of its levels: the
/// arrivals at or below it predicted clean, those above throttled.
pub(crate) fn level_splits(lv: &[(u64, u64, u64)]) -> impl Iterator<Item = (u64, Split)> + '_ {
    let n: u64 = lv.iter().map(|x| x.1 + x.2).sum();
    let k: u64 = lv.iter().map(|x| x.2).sum();
    let (mut n0, mut k0) = (0u64, 0u64);
    lv.iter().map(move |(l, c, t)| {
        n0 += c + t;
        k0 += t;
        let s = Split {
            n0,
            k0,
            n1: n - n0,
            k1: k - k0,
        };
        (*l, s)
    })
}

/// The in-flight ceiling of `lv` (`(level, clean, throttled)`, ascending), the one kernel of
/// the capacity chart and the in-flight hypothesis (11.0 D5: the chart read the likeliest
/// split, the hypothesis that split moved past the clean levels above it, and `reconcile`
/// widened the chart's bracket to hold both). Returns `(split, ceiling, the split at the
/// ceiling)`:
/// - `split`: the level `k` that best separates throttled arrivals (above it) from served
///   ones by likelihood, two throttle shares at their MLE ([`Split::ll`], which scores a
///   split whose throttled side is the cleaner as no split); the first of equally likely
///   ones, and 0 when no split beats none;
/// - `ceiling`: `k` moved up past the levels right above it that were served (almost)
///   cleanly ([`nudge_past_clean_levels`]): a level or two of client-side timing error
///   reads a few clean arrivals just above the limit.
///
/// `None` without a level above the first split (nothing predicted throttled).
pub(crate) fn inflight_ceiling(lv: &[(u64, u64, u64)]) -> Option<(u64, u64, Split)> {
    let k: u64 = lv.iter().map(|x| x.2).sum();
    let n: u64 = lv.iter().map(|x| x.1 + x.2).sum();
    let none = Split {
        n1: n,
        k1: k,
        ..Default::default()
    };
    let mut best: Option<(u64, Split)> = None;
    for (l, s) in std::iter::once((0, none)).chain(level_splits(lv)) {
        if s.n1 == 0 {
            break;
        }
        if best.as_ref().is_none_or(|b| s.ll() > b.1.ll()) {
            best = Some((l, s));
        }
    }
    let (split, s) = best?;
    let c = nudge_past_clean_levels(lv, split);
    let at = if c == split {
        s
    } else {
        level_splits(lv)
            .find(|(l, _)| *l == c)
            .map_or(s, |(_, s)| s)
    };
    Some((split, c, at))
}

/// Move the split `k` up past the levels right above it that were served (almost) cleanly:
/// ≥ 3 arrivals, at most 10 % throttled. `lv` is `(level, clean, throttled)` in level order.
pub(crate) fn nudge_past_clean_levels(lv: &[(u64, u64, u64)], mut k: u64) -> u64 {
    let start = k;
    for (l, c, t) in lv.iter().filter(|x| x.0 > start) {
        let n = c + t;
        if *l == k + 1 && n >= 3 && (*t as f64) <= 0.1 * n as f64 {
            k = *l;
        } else {
            break;
        }
    }
    k
}

fn prefix_of(key: &str) -> &str {
    key.rfind('/').map_or("", |i| &key[..i])
}

/// The rows as observations, in arrival order, with their in-flight levels.
/// `carried`: the server intervals of requests issued before the rows that ran while they
/// arrived; they are in flight then, not arrivals themselves (9.7 A1).
fn observations(
    reqs: &[&ReqRow],
    ops: &[&OpRow],
    carried: &[(i64, i64)],
    burst: Burst,
) -> (Vec<Obs>, Vec<String>, Vec<String>) {
    let key_of: HashMap<u64, &str> = ops.iter().map(|o| (o.op_id(), o.key())).collect();
    let mut keys: Vec<String> = Vec::new();
    let mut prefixes: Vec<String> = Vec::new();
    let mut kidx: HashMap<&str, u32> = HashMap::new();
    let mut pidx: HashMap<&str, u32> = HashMap::new();
    let mut aidx: HashMap<&str, u32> = HashMap::new();
    let iv: Vec<(i64, i64)> = reqs.iter().map(|q| server_interval(q)).collect();
    let level = arrival_levels(reqs, &iv, carried, burst).levels;
    let mut out: Vec<Obs> = reqs
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let key = key_of.get(&q.op_id()).copied().unwrap_or("");
            let n = kidx.len() as u32;
            let k = *kidx.entry(key).or_insert_with(|| {
                keys.push(key.to_owned());
                n
            });
            let pre = prefix_of(key);
            let n = pidx.len() as u32;
            let p = *pidx.entry(pre).or_insert_with(|| {
                prefixes.push(pre.to_owned());
                n
            });
            let n = aidx.len() as u32;
            let api = *aidx.entry(q.api().label()).or_insert(n);
            let send_start = q.t_us() + (q.queue_us() + q.connect_us()) as i64;
            let body_start = send_start + (q.send_us() + q.ttfb_us()) as i64;
            Obs {
                api,
                t: iv[i].0,
                level: level[i],
                thr: q.is_throttle(),
                ok: !q.is_error() || q.status() == 404,
                ttfb_us: q.ttfb_us(),
                key: k,
                prefix: p,
                body: (body_start, body_start + q.body_us() as i64),
                bytes_down: q.bytes_down(),
                // Until the first response byte: a send ends once the body is in the
                // socket buffer, and the server reads the rest during what the client
                // times as the first byte (`lab://uplink`: sends at 73–155 MiB/s, send and
                // first byte at its 32 MiB/s).
                upload: (send_start, body_start),
                bytes_up: q.bytes_up(),
                // Service time ends at the first byte: the body is the transfer's.
                svc_us: if q.ttfb_us() > 0 {
                    (q.send_us() + q.ttfb_us()).max(1) as i64
                } else {
                    iv[i].1 - iv[i].0
                },
            }
        })
        .collect();
    out.sort_by_key(|o| o.t);
    (out, keys, prefixes)
}

fn ln_clamped(p: f64) -> f64 {
    p.clamp(1e-9, 1.0 - 1e-9).ln()
}

/// Log-likelihood of `k` successes in `n` Bernoulli trials at the MLE rate `k/n`.
fn bern_ll(k: u64, n: u64) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let p = k as f64 / n as f64;
    k as f64 * ln_clamped(p) + (n - k) as f64 * ln_clamped(1.0 - p)
}

/// Counts of a two-class prediction: `(predicted clean, of which throttled, predicted
/// throttled, of which throttled)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Split {
    pub n0: u64,
    pub k0: u64,
    pub n1: u64,
    pub k1: u64,
}

impl Split {
    fn merge(self, o: Split) -> Split {
        Split {
            n0: self.n0 + o.n0,
            k0: self.k0 + o.k0,
            n1: self.n1 + o.n1,
            k1: self.k1 + o.k1,
        }
    }
    /// The log-likelihood with the two rates at their MLE. A model whose "throttled" side is
    /// cleaner than its clean side predicts backwards: it scores as no split.
    pub(crate) fn ll(&self) -> f64 {
        let r0 = self.k0 as f64 / self.n0.max(1) as f64;
        let r1 = self.k1 as f64 / self.n1.max(1) as f64;
        if self.n1 > 0 && r1 < r0 {
            return bern_ll(self.k0 + self.k1, self.n0 + self.n1);
        }
        bern_ll(self.k0, self.n0) + bern_ll(self.k1, self.n1)
    }
    /// Share of the throttled requests predicted throttled.
    fn recall(&self) -> f64 {
        self.k1 as f64 / (self.k0 + self.k1).max(1) as f64
    }
}

/// The threshold `c` on `value` that best separates throttled requests (predicted when
/// `value > c`) from served ones, by likelihood: `(c, split)`.
fn best_threshold(values: impl Iterator<Item = (u32, bool)>) -> Option<(u32, Split)> {
    let mut hist: Vec<(u64, u64)> = Vec::new();
    for (v, thr) in values {
        let v = v as usize;
        if hist.len() <= v {
            hist.resize(v + 1, (0, 0));
        }
        hist[v].0 += 1;
        hist[v].1 += u64::from(thr);
    }
    let n: u64 = hist.iter().map(|x| x.0).sum();
    let k: u64 = hist.iter().map(|x| x.1).sum();
    let mut below = (0u64, 0u64);
    let mut best: Option<(u32, Split)> = None;
    for (c, (nl, kl)) in hist.iter().enumerate() {
        below.0 += nl;
        below.1 += kl;
        let s = Split {
            n0: below.0,
            k0: below.1,
            n1: n - below.0,
            k1: k - below.1,
        };
        if s.n1 == 0 {
            break;
        }
        if best.as_ref().is_none_or(|b| s.ll() > b.1.ll()) {
            best = Some((c as u32, s));
        }
    }
    best
}

/// Replay a token bucket of `rate` tokens/s and `burst` over `obs` (arrival order), spending
/// a token for every request the service actually served (so the replay cannot drift away from
/// the run), per key when `by` is given. Returns each request's score: how empty the bucket
/// was when it arrived (quarter tokens below full; higher = more likely throttled).
fn bucket_scores(
    obs: &[Obs],
    rate: f64,
    burst: f64,
    by: Option<&dyn Fn(&Obs) -> u32>,
    nkeys: usize,
) -> Vec<u32> {
    let burst = burst.max(1.0);
    let n = if by.is_some() { nkeys.max(1) } else { 1 };
    let mut tokens = vec![burst; n];
    let mut last = vec![i64::MIN; n];
    obs.iter()
        .map(|o| {
            let k = by.map_or(0, |f| f(o) as usize);
            if last[k] != i64::MIN {
                tokens[k] = (tokens[k] + (o.t - last[k]).max(0) as f64 * 1e-6 * rate).min(burst);
            }
            last[k] = o.t;
            let score = ((burst - tokens[k]) * 4.0).round().max(0.0) as u32;
            if !o.thr {
                tokens[k] = (tokens[k] - 1.0).max(0.0);
            }
            score
        })
        .collect()
}

/// A fitted model before it becomes a [`Hypothesis`].
#[derive(Clone, Debug)]
struct Fit {
    kind: HypothesisKind,
    params: HypothesisParams,
    ll: f64,
    k: f64,
    explains: f64,
    evidence: Vec<String>,
}

impl Fit {
    fn bic(&self, n: f64) -> f64 {
        -2.0 * self.ll + self.k * n.max(2.0).ln()
    }
}

/// `n` log-spaced values from `lo` to `hi`.
fn log_grid(lo: f64, hi: f64, n: usize) -> Vec<f64> {
    let (a, b) = (lo.ln(), hi.ln());
    (0..n)
        .map(|i| (a + (b - a) * i as f64 / (n - 1).max(1) as f64).exp())
        .collect()
}

/// Served requests per second over the 250 ms bins that saw throttling — overall, or the
/// median over the keys that were throttled, weighted by their throttled responses. Under a token bucket this is its rate: while the
/// bucket is empty the service serves exactly what refills.
fn served_rate(obs: &[Obs], by: Option<&dyn Fn(&Obs) -> u32>, nkeys: usize) -> f64 {
    const BIN_US: i64 = 250_000;
    let Some(t0) = obs.first().map(|o| o.t) else {
        return 0.0;
    };
    let t_end = obs.last().map_or(t0, |o| o.t);
    // The length of bin `b` covered by the observations (the first and last are partial).
    let cover = |b: i64| -> f64 {
        let (lo, hi) = (t0 + b * BIN_US, t0 + (b + 1) * BIN_US);
        (hi.min(t_end + 1) - lo).clamp(1, BIN_US) as f64 / 1e6
    };
    let n = if by.is_some() { nkeys.max(1) } else { 1 };
    // Per key: bin → (served, throttled).
    let mut per: Vec<HashMap<i64, (u64, u64)>> = vec![HashMap::new(); n];
    for o in obs {
        let k = by.map_or(0, |f| f(o) as usize);
        let e = per[k].entry((o.t - t0) / BIN_US).or_default();
        e.0 += u64::from(!o.thr);
        e.1 += u64::from(o.thr);
    }
    // (rate, throttled responses) per throttled key.
    let mut rates: Vec<(f64, u64)> = per
        .iter()
        .filter_map(|bins| {
            let mut hot: Vec<(&i64, &(u64, u64))> = bins.iter().filter(|b| b.1.1 > 0).collect();
            // In time order: the sum is the same on every run (U9).
            hot.sort_unstable_by_key(|b| *b.0);
            (!hot.is_empty()).then(|| {
                (
                    hot.iter().map(|b| b.1.0).sum::<u64>() as f64
                        / hot.iter().map(|b| cover(*b.0)).sum::<f64>(),
                    hot.iter().map(|b| b.1.1).sum::<u64>(),
                )
            })
        })
        .collect();
    weighted_median(&mut rates)
}

/// The median of `(value, weight)` pairs, each value counted `weight` times.
///
/// Per key, the weight is the key's throttled responses (B3, 9.4.1). Under Zipf traffic most
/// throttled keys are cold: a key throttled once, by a short burst, served a request or two in
/// that 250 ms bin, well under its bucket's rate. The plain median over keys was theirs, and
/// `lab://hotkey` (40/s per key) read as 21–43/s. A key that is throttled again and again sits
/// on an empty bucket, which serves exactly what refills, so the throttled responses say where
/// the rate was measured.
fn weighted_median(v: &mut [(f64, u64)]) -> f64 {
    v.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let total: u64 = v.iter().map(|x| x.1).sum();
    if total == 0 {
        return super::stats::median(&v.iter().map(|x| x.0).collect::<Vec<_>>());
    }
    let mut acc = 0u64;
    for (x, w) in v.iter() {
        acc += w;
        if 2 * acc >= total {
            return *x;
        }
    }
    v.last().map_or(0.0, |x| x.0)
}

/// Median served requests per second over the fully covered 250 ms bins of `obs` that saw
/// throttling. A segment of a time-varying limit starts at a change point placed on a coarse
/// grid, so it can begin with a few bins of the other rate: pooled (as in [`served_rate`])
/// they pull the estimate toward it — the lower limit of 150/s read as up to ≈200/s, and the
/// advised pace exceeded it — while the median keeps the segment's own rate.
fn served_rate_median(obs: &[Obs]) -> f64 {
    const BIN_US: i64 = 250_000;
    let (Some(t0), Some(t1)) = (obs.first().map(|o| o.t), obs.last().map(|o| o.t)) else {
        return 0.0;
    };
    let full = ((t1 - t0) / BIN_US).max(1);
    let mut bins: HashMap<i64, (u64, u64)> = HashMap::new();
    for o in obs {
        let e = bins.entry((o.t - t0) / BIN_US).or_default();
        e.0 += u64::from(!o.thr);
        e.1 += u64::from(o.thr);
    }
    let rates: Vec<f64> = bins
        .iter()
        .filter(|(b, (_, t))| *t > 0 && (**b < full || full == 1))
        .map(|(_, (served, _))| *served as f64 / (BIN_US as f64 / 1e6))
        .collect();
    if rates.is_empty() {
        return served_rate(obs, None, 0);
    }
    super::stats::median(&rates)
}

/// The log-likelihood ratio of `hot` throttled responses out of `k` on a key that carried a
/// `share` of the requests: binomial at their own share (a limit per key) against binomial at
/// the request share (a limit that ignores keys). 0 when the throttling follows the share;
/// it grows as `z²/2` when it concentrates. Only concentration counts: a key throttled less
/// than its share is no evidence for a limit per key.
fn concentration_ll(hot: u64, k: u64, share: f64) -> f64 {
    if k == 0 || !(share > 0.0 && share < 1.0) {
        return 0.0;
    }
    let (h, k) = (hot as f64, k as f64);
    let q = h / k;
    if q <= share {
        return 0.0;
    }
    let term = |x: f64, a: f64, b: f64| if x > 0.0 { x * (a / b).ln() } else { 0.0 };
    term(h, q, share) + term(k - h, 1.0 - q, 1.0 - share)
}

/// How much the throttling of prefix `prefix` concentrates on one of its keys
/// ([`concentration_ll`] within the prefix, less what choosing the key gives it).
fn key_within_prefix_ll(obs: &[Obs], prefix: u32, keys: usize) -> f64 {
    let mut per: Vec<(u64, u64)> = vec![(0, 0); keys];
    for o in obs.iter().filter(|o| o.prefix == prefix) {
        let e = &mut per[o.key as usize];
        e.0 += 1;
        e.1 += u64::from(o.thr);
    }
    let (n, k) = per.iter().fold((0, 0), |s, e| (s.0 + e.0, s.1 + e.1));
    let used = per.iter().filter(|e| e.0 > 0).count();
    per.iter().max_by_key(|e| e.1).map_or(0.0, |(nreq, nthr)| {
        let ll = concentration_ll(*nthr, k, *nreq as f64 / n.max(1) as f64);
        (ll - (used.max(1) as f64).ln()).max(0.0)
    })
}

/// The rate of the token bucket the likelihood fit chose at `fitted` requests/s: what the
/// service served while its bucket was empty ([`stretch_rate`]), else the fit's own rate
/// capped at what refilled between throttled responses, however little ([`stretch_rate_over`]: an
/// empty bucket at both ends, so it cannot read a wasted token as rate), or, when no two were
/// met without an idle stretch between them, at the rate served over the run
/// ([`sustained_rate`]), which a bucket bounds by its rate plus its burst over the run. 9.9 A1: the
/// uncapped fit read high on runs too short or bursty for a stretch (5/s as 5.6/s, 100/s as
/// 121–155/s).
/// Whether [`bucket_rate`] has nothing to cap the fitted rate with: no stretch of served
/// requests and nothing served at all. The rate is then the likelihood grid's, which reads high
/// (9.9 said "report low confidence" here and did not, 9.11 A5).
fn rate_uncapped(obs: &[Obs]) -> bool {
    stretch_rate(obs).is_none()
        && stretch_rate_over(obs, 0.0, 1).is_none()
        && sustained_rate(obs) <= 0.0
}

fn bucket_rate(obs: &[Obs], fitted: f64) -> f64 {
    stretch_rate(obs).unwrap_or_else(|| {
        let cap = stretch_rate_over(obs, 0.0, 1).unwrap_or_else(|| sustained_rate(obs));
        if cap > 0.0 { fitted.min(cap) } else { fitted }
    })
}

/// Served requests per second from the first arrival to the last.
fn sustained_rate(obs: &[Obs]) -> f64 {
    let (Some(a), Some(b)) = (obs.first(), obs.last()) else {
        return 0.0;
    };
    let span_s = (b.t - a.t) as f64 / 1e6;
    if span_s <= 0.0 {
        return 0.0;
    }
    obs.iter().filter(|o| !o.thr).count() as f64 / span_s
}

/// Requests per second the service served while its bucket was empty: between two throttled
/// responses the bucket is empty at both ends, so what it served in between is exactly what
/// refilled, `rate × gap`, unless it sat full on the way and wasted tokens. It sits full only
/// when nothing comes for it, so a gap with an idle stretch in it (no arrival for 20 median
/// inter-arrival times, and at least 50 ms) is left out. `None` when the rest adds up to under
/// 0.5 s or 10 served requests.
///
/// A3 (open since 9.3.3): the likelihood fit with a free threshold read `lab://ratelimit`
/// (100/s, burst 30) as ≈172/s. The fit assumes a full bucket at the window's start, while
/// the warm-up runs on into the window and leaves it partly drained, and a free threshold
/// trades the rate for an earlier cut-off. Widening its search did not move it (9.3.4); the
/// served rate does not depend on either. 9.4 counted the whole span from the first throttled
/// response to the last: traffic in bursts with idle lulls between them read low (9.6: 77/s for
/// a bucket of 300/s met in 200 ms bursts once a second).
fn stretch_rate(obs: &[Obs]) -> Option<f64> {
    stretch_rate_over(obs, 0.5, 10)
}

/// [`stretch_rate`] with its minimum span (s) and served requests.
fn stretch_rate_over(obs: &[Obs], min_span_s: f64, min_served: u64) -> Option<f64> {
    let mut gaps: Vec<i64> = obs.windows(2).map(|w| w[1].t - w[0].t).collect();
    if gaps.is_empty() {
        return None;
    }
    let mid = gaps.len() / 2;
    let median = *gaps.select_nth_unstable(mid).1;
    let idle = (20 * median).max(50_000);
    let (mut span_us, mut served) = (0i64, 0u64);
    // Runs of consecutive gaps between throttled responses with no idle stretch in them:
    // (served, µs) per gap.
    let mut runs: Vec<Vec<(u64, i64)>> = vec![Vec::new()];
    // Since the last throttled response: served arrivals, the longest wait between arrivals.
    let (mut since, mut longest, mut prev, mut last_t) = (0u64, 0i64, None::<i64>, None::<i64>);
    for o in obs {
        if let Some(t) = last_t {
            longest = longest.max(o.t - t);
        }
        last_t = Some(o.t);
        if !o.thr {
            since += 1;
            continue;
        }
        if let Some(p) = prev {
            if longest < idle {
                span_us += o.t - p;
                served += since;
                runs.last_mut().expect("one run").push((since, o.t - p));
            } else if runs.last().is_some_and(|r| !r.is_empty()) {
                runs.push(Vec::new());
            }
        }
        prev = Some(o.t);
        since = 0;
        longest = 0;
    }
    let span_s = span_us as f64 / 1e6;
    let pooled = (span_s > 0.0 && span_s >= min_span_s && served >= min_served.max(1))
        .then_some(served as f64 / span_s)?;
    let mut bounds: Vec<f64> = runs.iter().flat_map(|r| stretch_bounds(r)).collect();
    if bounds.is_empty() {
        return Some(pooled);
    }
    bounds.sort_by(f64::total_cmp);
    let q = bounds[((bounds.len() - 1) as f64 * STRETCH_QUANTILE).round() as usize];
    Some(pooled.max(q))
}

/// The shortest stretch [`stretch_bounds`] reads (s), and the fewest requests served in it.
const STRETCH_MIN_S: f64 = 0.25;
const STRETCH_MIN_SERVED: f64 = 20.0;
/// Which of the stretches' bounds is the rate: the upper quartile.
const STRETCH_QUANTILE: f64 = 0.75;

/// Lower bounds on a bucket's rate, one per stretch of `gaps` (served, µs) between throttled
/// responses, the stretches cut one after the other, none shorter than [`STRETCH_MIN_S`]: the
/// bucket holds under one token at both ends of a stretch, so serving `N` requests in `T`
/// takes a rate above `(N − 1)/T`, whatever it wasted on the way (a full bucket only serves
/// fewer). 9.7 A2: pooling every gap read low once light (not idle) traffic let the bucket
/// fill (≈89/s for 100/s); the stretches of heavy traffic hold the bound tight.
///
/// The stretches do not overlap, and the rate is their upper quartile, not their best: the
/// best of every stretch (9.7) is the one whose ends' timestamp noise shrank it most, and read
/// a 100/s bucket at 106/s with 3 ms of noise (113/s at 1 000 arrivals/s, up to 136/s), above
/// the service's limit, where `prove` sizes from it (9.8 A1). Simulated over 40 seeds, the
/// quartile reads 100.2/s and 101.1/s there (at most 104/s), and 96–99.6/s for the 9.7 case.
fn stretch_bounds(gaps: &[(u64, i64)]) -> Vec<f64> {
    let mut out = Vec::new();
    let (mut n, mut t) = (0.0f64, 0.0f64);
    for (served, us) in gaps {
        n += *served as f64;
        t += *us as f64 / 1e6;
        if t >= STRETCH_MIN_S && n >= STRETCH_MIN_SERVED {
            out.push((n - 1.0) / t);
            (n, t) = (0.0, 0.0);
        }
    }
    out
}

/// The best token bucket over `obs`: `(rate, burst, split)`.
fn best_rate(
    obs: &[Obs],
    by: Option<&dyn Fn(&Obs) -> u32>,
    nkeys: usize,
) -> Option<(f64, f64, Split)> {
    let base = served_rate(obs, by, nkeys);
    if obs.is_empty() || base <= 0.0 {
        return None;
    }
    let eval = |r: f64, b: f64| {
        let sc = bucket_scores(obs, r, b, by, nkeys);
        best_threshold(sc.iter().zip(obs).map(|(v, o)| (*v, o.thr))).map(|(_, s)| (r, b, s))
    };
    let better = |a: &Option<(f64, f64, Split)>, b: Option<(f64, f64, Split)>| match (a, b) {
        (Some(x), Some(y)) if y.2.ll() > x.2.ll() => Some(y),
        (None, y) => y,
        (x, _) => *x,
    };
    // The rate is pinned near what the service served while it throttled; the likelihood
    // picks the burst and the exact rate. A bucket that allows spikes (a burst of seconds of
    // its rate) refills during each lull and drains in the next throttled stretch, so what
    // the service served then runs above its rate: the grid reaches down to 0.7 of it, and
    // bursts up to [`MAX_BURST_FACTOR`] seconds of it. 9.3.2 tried bursts up to 0.3 s and
    // rates from 0.85 of what was served: a bucket of 50/s with a burst of 200 read as 64/s,
    // one of 200/s with a burst of 1 000 as 276/s. (Lower than 0.7, a short-burst bucket
    // trades its rate for a burst it does not have.)
    //
    // Per key the grid reaches up to 1.6 of it (B3, 9.4.1): a key's demand runs only a little
    // above its bucket's rate, so in a 250 ms bin with a throttled response the bucket was
    // not empty the whole bin long, and what the key was served there reads under its rate
    // (`lab://hotkey`, 40/s per key: 22–27/s served, and the fit capped at 1.15 of it read
    // 16–42/s over 15 runs; up to 1.6, 34–46/s; up to 2.0, 31–47/s).
    let top = if by.is_some() { 1.6 } else { 1.15 };
    let mut best = None;
    for r in log_grid(base * 0.7, base * top, 11) {
        for bf in BURST_FACTORS {
            best = better(&best, eval(r, (r * bf).max(1.0)));
        }
    }
    best
}

/// A cap of `c` in flight serves at most about `c` requests per service time `S`: over any
/// [`CAP_WINDOW_SERVICES`] service times, the requests a cap served stay below this multiple
/// of what it carries (the labs' caps peak at ≈ 1.3× with service-time noise); a token
/// bucket's burst after a lull runs well past it (≈ 2× and more).
const CAP_RATE_RATIO: f64 = 1.5;
/// The window of [`peak_served_ratio`], in mean service times.
const CAP_WINDOW_SERVICES: f64 = 8.0;

/// Request-rate evidence against an in-flight cap of `c` (design 6.3 A1): the most service the
/// requests served (by arrival) within any window of [`CAP_WINDOW_SERVICES`] mean service
/// times took, as a multiple of what `c` requests in flight hold in it (`c × window`, Little's
/// law with each request's own service time, up to twice the median), and the window (µs). A
/// cap never serves
/// much more than that, however blurred its client-side in-flight counts are (arrival times
/// stay exact); a token bucket that refilled during a lull serves its whole burst at once.
fn peak_served_ratio(obs: &[Obs], c: f64, service_s: f64) -> (f64, i64) {
    if c <= 0.0 || service_s <= 0.0 {
        return (0.0, 0);
    }
    let window_us = ((service_s * CAP_WINDOW_SERVICES * 1e6) as i64).max(1);
    // Little's law in each window, with the service times of the requests served there: a cap
    // of `c` holds at most `c × window` of service in it. The run's mean service time alone
    // refuted a cap when the service sped up (10.0, macOS CI: a runner stalled for the first
    // 1.3 s, then the same cap served 1.6× what 24 requests carry at the run's mean).
    // Each request's service counts up to twice the median served one's: a machine that stalls
    // reads its responses late, which lengthens the client's service times but not the
    // server's (11.0: a dozen 7 ms requests of a cap of 8, seen 45 ms late, summed to twice
    // what 8 carry). A bucket's burst is many requests of ordinary length, which the clip
    // leaves whole.
    let mut svc: Vec<i64> = obs
        .iter()
        .filter(|o| !o.thr)
        .map(|o| o.svc_us.max(0))
        .collect();
    if svc.is_empty() {
        return (0.0, window_us);
    }
    let mid = svc.len() / 2;
    let clip = 2 * *svc.select_nth_unstable(mid).1;
    let served: Vec<(i64, i64)> = obs
        .iter()
        .filter(|o| !o.thr)
        .map(|o| (o.t, o.svc_us.clamp(0, clip)))
        .collect();
    let (mut j, mut busy, mut peak) = (0usize, 0i64, 0i64);
    for i in 0..served.len() {
        busy += served[i].1;
        while served[i].0 - served[j].0 >= window_us {
            busy -= served[j].1;
            j += 1;
        }
        peak = peak.max(busy);
    }
    (peak as f64 / (c * window_us as f64), window_us)
}

/// A clean in-flight step: `(ceiling, log-likelihood, share throttled at or below, above)`.
type Step = (u32, f64, f64, f64);

/// Mean service time (s) of the served requests in `obs`.
fn served_service_s(obs: &[Obs]) -> f64 {
    let (sum, n) = obs
        .iter()
        .filter(|o| !o.thr)
        .fold((0i64, 0u64), |a, o| (a.0 + o.svc_us.max(0), a.1 + 1));
    if n == 0 {
        0.0
    } else {
        sum as f64 / n as f64 / 1e6
    }
}

/// Little's law under an in-flight cap: `rate × service` is at most `c` (with 35 % of slack
/// for the estimates). The bound is one-sided. Only a client that keeps the cap full admits
/// `c / S`; one that backs off after a 503 (OpenDAL's default retry sleeps a second) leaves it
/// mostly empty and admits a fraction of that, so a rate under `c / S` says nothing against
/// the cap. 9.3 asked for ±35 % and so never recognised a bucket that restated a cap met in
/// bursts: on `lab://parquet` over its limit of 24 (≈ 10 ms of service, 2 350 requests/s at
/// the cap) the buckets fitted 550 to 1 700 requests/s, and one with a change point
/// out-fitted the clean step on a slow CI machine. A rate above `c / S` is still what tells a
/// bucket from a cap, here and in [`peak_served_ratio`].
///
/// The fitted burst is no evidence either way and is not consulted: the grid ties it to the
/// rate (2 to 30 % of it), so "a burst of at most twice the step" was a test of the rate under
/// another name (the same lab on macOS CI: 54 against a step of 24, and the cap was refused).
fn little_matches(rate: f64, service_s: f64, c: f64) -> bool {
    let l = rate * service_s;
    c > 0.0 && l > 0.0 && l / c <= 1.35
}

/// Whether `seg` throttled (almost) nothing at or below `c` requests in flight: at most 3 % of
/// its (≥ 20) arrivals there, as for the whole run's step. A cap throttles only what exceeds
/// it, before a change point and after it, whatever the client's back-off does to its rate. A
/// rate limit that drops throttles the arrivals that come at low concurrency after the drop
/// (9.6: on `lab://timevarying`, 600/s then 150/s, a step at 4 of 16 workers took the drop's
/// likelihood and was selected, 1 run in 20, and 5 in 20 once the drop was fitted better). A
/// segment with too few arrivals at or below `c` tells nothing either way.
fn clean_below(seg: &[Obs], c: u32) -> bool {
    let (n, k) = seg
        .iter()
        .filter(|o| o.level <= c)
        .fold((0u64, 0u64), |x, o| (x.0 + 1, x.1 + u64::from(o.thr)));
    n < 20 || (k as f64) <= 0.03 * n as f64
}

/// Whether a cap carried the same load `rate × service` (requests in flight, Little's law) on
/// both sides of a change point: within 2×. A cap admits ≈ `c / S` a second whatever the time,
/// so its rate changes only as its service time does (a stalled start: slower requests, fewer
/// of them, the same cap). A rate that dropped at an unchanged service time carries a fraction
/// of the load after the drop (11.0 CI, `lab://timevarying`: 600/s then 150/s at ≈ 8 ms, 4.6
/// in flight then 1.2), which no cap restates: below its ceiling a cap throttles nothing.
fn same_load(a: f64, b: f64) -> bool {
    a > 0.0 && b > 0.0 && a.max(b) <= 2.0 * a.min(b)
}

/// How far ahead (BIC) an in-flight step may be of a change point that refutes it. A drop early
/// in the window left the step 7 ahead (11.1), and in 13 more runs of `lab://timevarying` 17 to
/// 121 behind; on a starved client's run of a cap it was 19 ahead. Beyond 10 is what BIC calls
/// very strong evidence.
const STEP_AHEAD_BIC: f64 = 10.0;

/// The change point of a time-varying fit that explains the throttling better than the step at
/// `c` (higher likelihood), when the step does not hold on both sides of it: one side throttled
/// more than [`clean_below`] allows at or below `c`. A cap throttles only what exceeds it, before
/// and after; a rate that dropped throttles low-concurrency arrivals after the drop. Returns
/// `(change point s, throttled share at or below c before, after)`.
///
/// A client that starves for CPU counts too few requests in flight for a while, and a cap's own
/// throttling then reads as below it, on that side of any change point (macOS CI and 2 of 442
/// runs of `lab://parquet` on overloaded CPUs, told as a rate that changed). Two things tell it
/// from a rate: a bucket is emptied where its rate is the lower, so the side that is not clean
/// has to be that one; and the change has to be worth its parameters, or nearly
/// ([`STEP_AHEAD_BIC`]).
fn drifts_across_change(
    obs: &[Obs],
    fits: &[Fit],
    c: u32,
    step_ll: f64,
) -> Option<(f64, f64, f64)> {
    let tv = fits
        .iter()
        .find(|f| f.kind == HypothesisKind::TimeVarying && f.ll > step_ll)?;
    let cp = tv.params.change_points_s.first().copied()?;
    let t0 = obs.first().map_or(0, |o| o.t);
    let cut = t0 + (cp * 1e6) as i64;
    let (a, b): (Vec<Obs>, Vec<Obs>) = obs.iter().partition(|o| o.t < cut);
    let slower = match tv.params.segment_requests_per_s[..] {
        [before, after] if before < after => &a,
        _ => &b,
    };
    if clean_below(slower, c) {
        return None;
    }
    let n = obs.len() as f64;
    let step = fits
        .iter()
        .find(|f| f.kind == HypothesisKind::InflightLimit)?;
    if tv.bic(n) - step.bic(n) > STEP_AHEAD_BIC {
        return None;
    }
    let share = |seg: &[Obs]| {
        let (n, k) = seg
            .iter()
            .filter(|o| o.level <= c)
            .fold((0u64, 0u64), |x, o| (x.0 + 1, x.1 + u64::from(o.thr)));
        k as f64 / n.max(1) as f64
    };
    Some((cp, share(&a), share(&b)))
}

/// Design v5 §4: in a saturated closed loop an in-flight cap `c` with service time `S` admits
/// requests exactly as slots free — ≈ c/S per second, in bursts of ≈ c — which is what a token
/// bucket of that rate and burst replays. A bucket that only restates the in-flight step adds
/// no mechanism; it often fits a little better because arrival times are measured more
/// precisely than the client's in-flight counts (coarse scheduling on Windows blurs the end of
/// a request, so the step softens while arrivals stay sharp). Such a rate fit (`RateLimit`, or
/// `TimeVarying` whose every segment obeys Little's law with its own service time) is evidence
/// for the in-flight limit: the in-flight hypothesis takes its likelihood and, with fewer
/// parameters, is selected. Returns the best such fit's log-likelihood and recall. A genuine
/// bucket keeps its lead: throttling happens well below the step, its rate is more than the
/// cap carries, or the service served bursts at a request rate no cap of `c` carries
/// ([`peak_served_ratio`]: with OpenDAL's default retry the workers sleep 1 s after a 503 and
/// wake in step, so a bucket of rate `r` throttles only above ≈ r·S in flight and its fitted
/// burst sits on the grid's floor — the request rate is what tells it from a cap).
fn rate_restatement(obs: &[Obs], fits: &mut [Fit], step: Step) -> Option<(f64, f64)> {
    let (c, step_ll, lo_share, hi_share) = step;
    let cf = f64::from(c);
    // A clean step: (almost) no throttling at or below the ceiling, much more above it.
    if c < 2 || lo_share > 0.03 || hi_share < 5.0 * lo_share.max(0.002) {
        return None;
    }
    let s_all = served_service_s(obs);
    let t0 = obs.first().map_or(0, |o| o.t);
    let mut best: Option<(f64, f64)> = None;
    for f in fits.iter_mut() {
        let equivalent = match f.kind {
            HypothesisKind::RateLimit => f
                .params
                .requests_per_s
                .is_some_and(|r| little_matches(r, s_all, cf)),
            HypothesisKind::TimeVarying => {
                let cp = f.params.change_points_s.first().copied().unwrap_or(0.0);
                let cut = t0 + (cp * 1e6) as i64;
                let (a, b): (Vec<Obs>, Vec<Obs>) = obs.iter().partition(|o| o.t < cut);
                let segs = &f.params.segment_requests_per_s;
                let (sa, sb) = (served_service_s(&a), served_service_s(&b));
                segs.len() == 2
                    && little_matches(segs[0], sa, cf)
                    && little_matches(segs[1], sb, cf)
                    && same_load(segs[0] * sa, segs[1] * sb)
                    && clean_below(&a, c)
                    && clean_below(&b, c)
            }
            _ => false,
        };
        if equivalent && f.ll > step_ll {
            if best.is_none_or(|b| f.ll > b.0) {
                best = Some((f.ll, f.explains));
            }
            f.evidence.push(format!(
                "indistinguishable from the in-flight limit of {c}: holding {c} requests in flight at ≈{:.1} ms of service admits up to ≈{:.0} requests/s in bursts of ≈{c}, and this bucket asks for no more",
                s_all * 1e3,
                cf / s_all.max(1e-9)
            ));
        }
    }
    best
}

/// Whether the throttling has a cap's own signature, which a loaded client does not blur: a
/// client reads its responses late, so the levels it counts are the service's or higher, and
/// a cap rejects nothing well below its ceiling. A bucket, of the service or of a key,
/// rejects what comes while it is empty, at any level. So: at or below half of the ceiling
/// `c`, where throttling that ignores the level would reject at least 5 arrivals, a tenth of
/// that or less was, and 0.5 % or less in each half of (at least 50) arrivals there.
fn throttles_only_above(obs: &[Obs], c: u32) -> bool {
    let thr = obs.iter().filter(|o| o.thr).count();
    let low: Vec<bool> = obs
        .iter()
        .filter(|o| o.level <= c / 2)
        .map(|o| o.thr)
        .collect();
    let rejected = |half: &[bool]| half.iter().filter(|t| **t).count();
    let expected = thr as f64 * low.len() as f64 / obs.len().max(1) as f64;
    let (a, b) = low.split_at(low.len() / 2);
    a.len() >= 50
        && expected >= 5.0
        && rejected(&low) as f64 <= 0.1 * expected
        && [a, b]
            .iter()
            .all(|h| rejected(h) as f64 <= 0.005 * h.len() as f64)
}

/// A model that fits better than a step with a cap's signature ([`throttles_only_above`]) does
/// so on its freedom (a rate for each side of a change point, a bucket for each key) and on
/// what the client's delay blurred above the ceiling (issue #68: 80.8 % throttled above 25 in
/// flight and none of the arrivals below, told as a rate that changed, with high confidence).
/// The in-flight limit takes the best one's likelihood, and the evidence names what it beat:
/// the run cannot tell them apart. Returns the confidence left: medium beside a rate, whose
/// remedy is the same, low beside a limit per key, whose remedy is not.
fn ambiguous_with_a_cap(obs: &[Obs], fits: &mut [Fit], step: Step) -> Option<Confidence> {
    let (c, step_ll, ..) = step;
    if !throttles_only_above(obs, c) {
        return None;
    }
    // A burst that waits for a wave of retries looks like a ceiling too, a little blurred: a
    // rate gives way only to a step as clean up to `c` itself.
    let (thr, below) = obs.iter().filter(|o| o.thr).fold((0u64, 0u64), |x, o| {
        (x.0 + 1, x.1 + u64::from(o.level <= c))
    });
    let sharp = below as f64 <= 0.02 * thr as f64;
    let rival = fits
        .iter()
        .filter(|f| {
            f.ll > step_ll
                && match f.kind {
                    HypothesisKind::RateLimit | HypothesisKind::TimeVarying => sharp,
                    HypothesisKind::KeyLimit => true,
                    _ => false,
                }
        })
        .max_by(|a, b| a.ll.total_cmp(&b.ll))?;
    let (kind, ll) = (rival.kind, rival.ll);
    let cap = fits
        .iter_mut()
        .find(|f| f.kind == HypothesisKind::InflightLimit)?;
    if cap.ll < ll {
        cap.ll = ll;
        cap.evidence.push(format!(
            "a {} fits these arrivals as well, but (almost) nothing was throttled at or below {} in flight, as only a cap leaves it; a run that never has more than that in flight tells them apart: a cap throttles nothing there",
            kind.label(),
            c / 2
        ));
    }
    Some(if kind == HypothesisKind::KeyLimit {
        Confidence::Low
    } else {
        Confidence::Medium
    })
}

/// The throttle-family fits, and the confidence cap of a selected in-flight limit that
/// absorbed an equivalent rate fit.
fn throttle_family(
    obs: &[Obs],
    keys: &[String],
    prefixes: &[String],
) -> (Vec<Fit>, Option<Confidence>) {
    let mut step: Option<Step> = None;
    let n = obs.len() as u64;
    let k: u64 = obs.iter().filter(|o| o.thr).count() as u64;
    let mut fits = Vec::new();
    // None: a constant throttle rate.
    fits.push(Fit {
        kind: HypothesisKind::None,
        params: HypothesisParams::default(),
        ll: bern_ll(k, n),
        k: 1.0,
        explains: 0.0,
        evidence: vec![format!(
            "throttling at a constant {:.2}% of requests explains the data as well as any limit: it does not follow load, rate or keys",
            k as f64 / n.max(1) as f64 * 100.0
        )],
    });
    // In-flight: a step at `c`, tolerant of ±1 level of client-side measurement error.
    let lv = level_table(obs.iter().map(|o| (o.level, o.thr)));
    if let Some((_, c, s)) = inflight_ceiling(&lv) {
        let c = c as u32;
        let lo_share = s.k0 as f64 / s.n0.max(1) as f64;
        let hi_share = s.k1 as f64 / s.n1.max(1) as f64;
        step = Some((c, s.ll(), lo_share, hi_share));
        fits.push(Fit {
            kind: HypothesisKind::InflightLimit,
            params: HypothesisParams {
                ceiling_inflight_count: Some(u64::from(c)),
                ..Default::default()
            },
            ll: s.ll(),
            k: 3.0,
            explains: s.recall(),
            evidence: vec![format!(
                "{:.1}% of arrivals above {c} requests in flight were throttled, {:.1}% at or below",
                hi_share * 100.0,
                lo_share * 100.0
            )],
        });
    }
    // Rate: a sliding-window limiter over all requests. The likelihood picks the model and
    // the burst; the rate it reports is what the service served while its bucket was empty
    // (A3, 9.6), the fit's own rate when that is too short to tell.
    let global = best_rate(obs, None, 0).map(|(r, b, s)| (bucket_rate(obs, r), b, s));
    if let Some((r, b, s)) = &global {
        fits.push(Fit {
            kind: HypothesisKind::RateLimit,
            params: HypothesisParams {
                requests_per_s: Some(*r),
                burst_count: Some(b.round() as u64),
                ..Default::default()
            },
            ll: s.ll(),
            k: 5.0,
            explains: s.recall(),
            evidence: vec![format!(
                "a token bucket of ≈{r:.0} requests/s (burst {b:.0}) replayed over the arrivals predicts {:.0}% of the throttled responses",
                s.recall() * 100.0
            )],
        });
    }
    // Key / prefix: one limiter per key.
    for (by_prefix, names) in [(false, keys), (true, prefixes)] {
        if names.len() < 2 {
            continue;
        }
        let pick = move |o: &Obs| if by_prefix { o.prefix } else { o.key };
        let Some((r, b, s)) = best_rate(obs, Some(&pick), names.len()) else {
            continue;
        };
        let mut per: Vec<(u64, u64)> = vec![(0, 0); names.len()];
        for o in obs {
            let e = &mut per[pick(o) as usize];
            e.0 += 1;
            e.1 += u64::from(o.thr);
        }
        let hottest = (0..per.len()).max_by_key(|i| per[*i].1);
        let hot = hottest.map(|i| (names[i].clone(), per[i].0, per[i].1));
        let what = if by_prefix { "prefix" } else { "key" };
        let mut evidence = vec![format!(
            "one token bucket of ≈{r:.1} requests/s per {what} (burst {b:.0}) predicts {:.0}% of the throttled responses",
            s.recall() * 100.0
        )];
        let throttled_keys = per.iter().filter(|(_, t)| *t > 0).count();
        if let Some((name, nreq, nthr)) = &hot {
            evidence.push(format!(
                "the hottest {what} `{name}` took {:.1}% of requests and {:.1}% of the throttled responses; {throttled_keys} of {} {what}s were throttled",
                *nreq as f64 / n.max(1) as f64 * 100.0,
                *nthr as f64 / k.max(1) as f64 * 100.0,
                names.len(),
            ));
        }
        // What only a limit per key explains: the throttling concentrates on the hot key
        // beyond its share of the requests. Every other model throttles a request whatever
        // its key, so the hot key's throttled responses are binomial in its request share;
        // a limit per key has them at their observed share. The log-likelihood ratio of the
        // two is this fit's due (9.4: without it a global bucket tied with the per-key one,
        // and won on its fewer parameters, on about one `lab://hotkey` run in four).
        let concentration = hot.as_ref().map_or(0.0, |(_, nreq, nthr)| {
            let ll = concentration_ll(*nthr, k, *nreq as f64 / n.max(1) as f64);
            // The hot key is the most throttled of them all, so its excess is partly the
            // choice: `ln` of the keys chosen from is what chance alone gives it.
            (ll - (names.len() as f64).ln()).max(0.0)
        });
        // A limit per prefix throttles the prefix's keys alike. Where one key has more of its
        // hottest prefix's throttled responses than of its requests, that much speaks against
        // it (a limit per key summed the rates of a prefix's hot keys, about one
        // `lab://hotkey` run in 36).
        let within = match hottest {
            Some(h) if by_prefix => key_within_prefix_ll(obs, h as u32, keys.len()),
            _ => 0.0,
        };
        let fit = Fit {
            kind: HypothesisKind::KeyLimit,
            params: HypothesisParams {
                requests_per_s: Some(r),
                burst_count: Some(b.round() as u64),
                key_share_ratio: hot.as_ref().map(|h| h.1 as f64 / n.max(1) as f64),
                key: hot.map(|h| h.0),
                ..Default::default()
            },
            ll: s.ll() + concentration - within,
            k: 6.0,
            explains: s.recall(),
            evidence,
        };
        match fits.iter().position(|f| f.kind == HypothesisKind::KeyLimit) {
            Some(i) if fits[i].ll >= fit.ll => {}
            Some(i) => fits[i] = fit,
            None => fits.push(fit),
        }
    }
    // Time-varying: the bucket's rate changes once (its own rate on each side of a change
    // point, the same burst).
    if let Some((r_all, b_all, _)) = global
        && obs.len() >= 40
    {
        let seg_fit = |seg: &[Obs]| -> Option<(f64, Split)> {
            let base = served_rate_median(seg).max(r_all * 0.05);
            log_grid(base * 0.85, base * 1.15, 9)
                .into_iter()
                .filter_map(|r| {
                    let sc = bucket_scores(seg, r, b_all, None, 0);
                    best_threshold(sc.iter().zip(seg).map(|(v, o)| (*v, o.thr)))
                        .map(|(_, s)| (r, s))
                })
                // The first (lowest) rate of equally likely ones: `max_by` keeps the last, so a
                // flat likelihood put the lower limit at the top of the grid (+15 %), and the
                // pacing advice derived from it at the limit itself.
                .fold(None::<(f64, Split)>, |best, x| match best {
                    Some(b) if b.1.ll() >= x.1.ll() => Some(b),
                    _ => Some(x),
                })
        };
        let mut best: Option<(usize, f64, f64, Split)> = None;
        for q in (2..=18).map(|i| i as f64 / 20.0) {
            let cut = ((obs.len() as f64) * q) as usize;
            if cut < 20 || obs.len() - cut < 20 {
                continue;
            }
            let (Some((r1, s1)), Some((r2, s2))) = (seg_fit(&obs[..cut]), seg_fit(&obs[cut..]))
            else {
                continue;
            };
            // Both sides must show the limit: enough throttling and at least half a second.
            let side_ok = |seg: &[Obs], sp: &Split| {
                sp.k0 + sp.k1 >= 10
                    && seg.last().map_or(0, |o| o.t) - seg.first().map_or(0, |o| o.t) >= 500_000
            };
            if !side_ok(&obs[..cut], &s1) || !side_ok(&obs[cut..], &s2) {
                continue;
            }
            let s = s1.merge(s2);
            if best.as_ref().is_none_or(|x| s.ll() > x.3.ll()) {
                best = Some((cut, r1, r2, s));
            }
        }
        if let Some((cut, r1, r2, s)) = best {
            // Each side's rate as the global fit's is read (9.9 A1): what refilled between
            // throttled answers, not the top of its likelihood grid, which a burst smaller than
            // the service's buys rate for (9.10 A1: 150/s read up to 214/s).
            let (r1, r2) = (bucket_rate(&obs[..cut], r1), bucket_rate(&obs[cut..], r2));
            let at_s = (obs[cut].t - obs[0].t) as f64 / 1e6;
            // A change smaller than 25 % is the same limit.
            if r1.max(r2) / r1.min(r2).max(1e-9) >= 1.25 {
                fits.push(Fit {
                    kind: HypothesisKind::TimeVarying,
                    params: HypothesisParams {
                        requests_per_s: Some(r1.min(r2)),
                        burst_count: Some(b_all.round() as u64),
                        change_points_s: vec![at_s],
                        segment_requests_per_s: vec![r1, r2],
                        ..Default::default()
                    },
                    ll: s.ll(),
                    k: 8.0,
                    explains: s.recall(),
                    evidence: vec![format!(
                        "the limit changed from ≈{r1:.0} to ≈{r2:.0} requests/s {at_s:.1} s into the window (change point)"
                    )],
                });
            }
        }
    }
    // Request-rate evidence (design 6.3 A1): bursts of served requests no cap of `c` carries
    // refute the in-flight limit, whatever its step fits: it explains no more than constant
    // throttling, and no bucket restates it.
    let refuted = step.and_then(|(c, ..)| {
        let s = served_service_s(obs);
        let (peak, window_us) = peak_served_ratio(obs, f64::from(c), s);
        (peak >= CAP_RATE_RATIO).then_some((c, peak, window_us, s))
    });
    if let Some((c, peak, window_us, s)) = refuted {
        let why = format!(
            "within {:.0} ms the service served {peak:.1}× the requests {c} in flight carry at ≈{:.1} ms each",
            window_us as f64 / 1e3,
            s * 1e3
        );
        for f in fits.iter_mut() {
            match f.kind {
                HypothesisKind::InflightLimit => {
                    f.ll = bern_ll(k, n);
                    f.explains = 0.0;
                    f.evidence.push(format!(
                        "refuted by the request rate: {why}; a cap never does"
                    ));
                }
                HypothesisKind::RateLimit | HypothesisKind::TimeVarying => f.evidence.push(
                    format!("not an in-flight limit of {c}: {why} (a bucket's burst)"),
                ),
                _ => {}
            }
        }
    }
    // Stationarity (11.1): the step must hold on both sides of a change point that explains the
    // throttling better. Applied when the step would win on its own (fewer parameters), not only
    // when it absorbs a rate fit: on `lab://timevarying` with the drop early in the window, a step
    // that throttled 2.8 % at or below its ceiling over the whole run won by 7 BIC while the side
    // after the drop was not clean below it.
    let drifted = step
        .filter(|_| refuted.is_none())
        .and_then(|(c, step_ll, ..)| drifts_across_change(obs, &fits, c, step_ll).map(|d| (c, d)));
    if let Some((c, (cp, before, after))) = drifted
        && let Some(f) = fits
            .iter_mut()
            .find(|f| f.kind == HypothesisKind::InflightLimit)
    {
        f.ll = bern_ll(k, n);
        f.explains = 0.0;
        f.evidence.push(format!(
            "refuted by the change point: {:.1}% of arrivals at or below {c} in flight were throttled before {cp:.1} s and {:.1}% after; a cap throttles nothing below its ceiling, before and after",
            before * 100.0,
            after * 100.0
        ));
    }
    let restated = step
        .filter(|_| refuted.is_none() && drifted.is_none())
        .and_then(|st| rate_restatement(obs, &mut fits, st));
    if let Some((ll, explains)) = restated
        && let Some(f) = fits
            .iter_mut()
            .find(|f| f.kind == HypothesisKind::InflightLimit)
    {
        f.ll = f.ll.max(ll);
        f.explains = f.explains.max(explains);
    }
    let ambiguous = step
        .filter(|_| refuted.is_none() && drifted.is_none())
        .and_then(|st| ambiguous_with_a_cap(obs, &mut fits, st));
    let cap = match (ambiguous, restated) {
        (Some(c), _) => Some(c),
        (None, Some(_)) => Some(Confidence::Medium),
        (None, None) => None,
    };
    (fits, cap)
}

/// Gaussian log-likelihood at the MLE variance of residuals with sum of squares `sse`.
fn gauss_ll(sse: f64, n: f64) -> f64 {
    if n < 1.0 {
        return 0.0;
    }
    let var = (sse / n).max(1e-12);
    -0.5 * n * ((2.0 * std::f64::consts::PI * var).ln() + 1.0)
}

/// The requests in flight must at least double between the quietest and the busiest
/// well-populated level for one run to assert queueing: a closed loop that keeps its workers
/// busy varies no load, and a curve over 14 to 16 requests in flight is not a limit (N2).
const QUEUEING_LOAD_SPAN: u32 = 2;

/// A level of requests in flight is populated from this many answered requests.
const POPULATED: f64 = 10.0;

/// The time a queue of `servers` adds at `level` requests in flight, as a multiple of the
/// service time: `1 + max(0, level − servers) / servers`.
fn queue_factor(level: u32, servers: u32) -> f64 {
    1.0 + level.saturating_sub(servers) as f64 / servers.max(1) as f64
}

/// Sufficient statistics of `ln(ttfb ms)` in one cell: count, sum, sum of squares.
type LnStats = (f64, f64, f64);

/// Queueing vs constant latency over the time to first byte by in-flight level, and whether
/// the run varied its load enough to assert it ([`QUEUEING_LOAD_SPAN`]).
///
/// Every storage API has its own service time (K2-7): the queue is one — the level counts
/// every request in flight — but a HEAD answers faster than a ranged GET at any level. 9.2
/// fitted one service time to all of them, so a workload whose quick requests run at a low
/// level and whose slow ones at a high level (a parquet scan: a HEAD, a footer, then the
/// column ranges side by side) read as latency that grows with load. Both models now carry
/// one intercept per API, and the growth is what is left within an API.
fn queueing_fits(obs: &[Obs]) -> Option<(Fit, Fit, bool)> {
    // Per (API, level) sufficient statistics of ln(ttfb ms).
    let mut cells: HashMap<(u32, u32), LnStats> = HashMap::new();
    for o in obs.iter().filter(|o| o.ok && !o.thr && o.ttfb_us > 0) {
        let y = (o.ttfb_us as f64 / 1000.0).ln();
        let e = cells.entry((o.api, o.level)).or_default();
        e.0 += 1.0;
        e.1 += y;
        e.2 += y * y;
    }
    // In a fixed order: the sums are the same on every run (U9).
    let mut cells: Vec<((u32, u32), LnStats)> = cells.into_iter().collect();
    cells.sort_by_key(|x| x.0);
    let mut apis: Vec<u32> = cells.iter().map(|x| x.0.0).collect();
    apis.dedup();
    let n: f64 = cells.iter().map(|(_, s)| s.0).sum();
    // Per level over every API: how many requests, and their mean distance (in ln) from
    // their own API's mean — the growth that is not a difference between APIs.
    let api_mean: HashMap<u32, f64> = apis
        .iter()
        .map(|a| {
            let (cnt, sum) = cells
                .iter()
                .filter(|x| x.0.0 == *a)
                .fold((0.0, 0.0), |acc, (_, s)| (acc.0 + s.0, acc.1 + s.1));
            (*a, sum / cnt)
        })
        .collect();
    let mut levels: Vec<(u32, f64, f64)> = Vec::new();
    for ((a, l), s) in &cells {
        let dev = s.1 - s.0 * api_mean[a];
        match levels.iter_mut().find(|x| x.0 == *l) {
            Some(x) => {
                x.1 += s.0;
                x.2 += dev;
            }
            None => levels.push((*l, s.0, dev)),
        }
    }
    levels.sort_by_key(|x| x.0);
    let populated = levels.iter().filter(|x| x.1 >= POPULATED).count();
    if populated < 3 || n < 50.0 {
        return None;
    }
    let sy: f64 = cells.iter().map(|(_, s)| s.1).sum();
    let typical_ms = (sy / n).exp();
    let null_sse: f64 = cells
        .iter()
        .map(|((a, _), s)| {
            let m = api_mean[a];
            s.2 - 2.0 * m * s.1 + s.0 * m * m
        })
        .sum();
    let intercepts = apis.len() as f64;
    let null = Fit {
        kind: HypothesisKind::None,
        params: HypothesisParams {
            service_ms: Some(typical_ms),
            ..Default::default()
        },
        ll: gauss_ll(null_sse, n),
        k: intercepts + 1.0,
        explains: 0.0,
        evidence: vec![format!(
            "time to first byte stays ≈{typical_ms:.1} ms whatever the requests in flight"
        )],
    };
    let max_level = levels.last().map_or(1, |x| x.0);
    // (servers, ln of the typical service time, sum of squares)
    let mut best: Option<(u32, f64, f64)> = None;
    for c in 1..max_level {
        let g = |l: u32| queue_factor(l, c).ln();
        let (mut sse, mut shifts) = (0.0, 0.0);
        for a in &apis {
            let of_api = || cells.iter().filter(|x| x.0.0 == *a);
            let cnt: f64 = of_api().map(|(_, s)| s.0).sum();
            // Best ln s of this API: mean of y − g(L).
            let shift: f64 = of_api().map(|((_, l), s)| s.1 - s.0 * g(*l)).sum::<f64>() / cnt;
            sse += of_api()
                .map(|((_, l), s)| {
                    let m = shift + g(*l);
                    s.2 - 2.0 * m * s.1 + s.0 * m * m
                })
                .sum::<f64>();
            shifts += shift * cnt;
        }
        if best.as_ref().is_none_or(|b| sse < b.2) {
            best = Some((c, shifts / n, sse));
        }
    }
    let (c, ln_s, sse) = best?;
    let s_ms = ln_s.exp();
    // Effect size: at the busiest well-populated level latency must be ≥ 25 % above service.
    let busiest = levels
        .iter()
        .rev()
        .find(|x| x.1 >= POPULATED)
        .map_or(c, |x| x.0);
    let factor = queue_factor(busiest, c);
    // The typical request's time to first byte at a level.
    let mean_at = |l: u32| {
        levels
            .iter()
            .find(|x| x.0 == l)
            .map_or(0.0, |x| typical_ms * (x.2 / x.1).exp())
    };
    let lowest = levels.iter().find(|x| x.1 >= POPULATED).map_or(c, |x| x.0);
    let observed_growth = mean_at(busiest) / mean_at(lowest).max(1e-9);
    let mut q = Fit {
        kind: HypothesisKind::Queueing,
        params: HypothesisParams {
            service_ms: Some(s_ms),
            servers_count: Some(u64::from(c)),
            ..Default::default()
        },
        ll: gauss_ll(sse, n),
        k: intercepts + 2.0,
        explains: ((factor - 1.0) / factor).clamp(0.0, 1.0),
        evidence: vec![format!(
            "time to first byte grows with the requests in flight: {:.1} ms at {lowest}, {:.1} ms at {busiest} (≈{s_ms:.1} ms of service with {c} served at once)",
            mean_at(lowest),
            mean_at(busiest),
        )],
    };
    if factor < 1.25 || observed_growth < 1.2 {
        // Too small to matter: the queueing fit cannot win.
        q.ll = null.ll - 1.0;
    }
    let varied = busiest >= QUEUEING_LOAD_SPAN * lowest;
    if !varied {
        q.evidence.push(format!(
            "the requests in flight stayed between {lowest} and {busiest}: one run that varies no load cannot assert it (vary it with `--set shape=ramp:FROM..TO/D`)"
        ));
    }
    Some((q, null, varied))
}

/// What a fitted queue of `servers` costs the requests of a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QueueWait {
    /// The busiest populated level of requests in flight.
    pub busiest_inflight_count: u32,
    /// The mean wait in the queue of a request that arrived at that level (ms).
    pub busiest_wait_ms: f64,
    /// The wait in the queue of every answered request together (µs).
    pub wait_us: f64,
}

/// The observations of the requests that started in `[from_us, to_us)`, read as the fit reads
/// them ([`fit`]): the requests in flight from before the window count in its levels
/// ([`carried_intervals`]), and a client that lagged (p99 `sched_lag_p99_us`) spreads its
/// bursts ([`Burst::for_lag`]). 11.1 rebuilt the levels of the queue's readers without
/// either, so the wait, the growth and the chart read other levels than the fit.
fn window_observations(
    reqs: &[ReqRow],
    window: (i64, i64),
    sched_lag_p99_us: Option<f64>,
) -> Vec<Obs> {
    let inw = |t: i64| t >= window.0 && t < window.1;
    let rows: Vec<&ReqRow> = reqs.iter().filter(|q| inw(q.t_us())).collect();
    let carried = carried_intervals(reqs, &rows, inw);
    observations(&rows, &[], &carried, Burst::for_lag(sched_lag_p99_us)).0
}

/// The wait the queueing model of `servers` attributes to the requests that started in
/// `[from_us, to_us)`: of a request that arrived at `L` in flight, the share `1 − 1/factor(L)`
/// of its own time to first byte. It is the model's wait, request by request: unlike "time
/// to first byte beyond the service time", noise around the service time adds nothing to it.
pub(crate) fn queue_wait(
    reqs: &[ReqRow],
    window: (i64, i64),
    servers: u64,
    sched_lag_p99_us: Option<f64>,
) -> Option<QueueWait> {
    let servers = u32::try_from(servers).ok().filter(|s| *s > 0)?;
    let obs = window_observations(reqs, window, sched_lag_p99_us);
    let answered = || obs.iter().filter(|o| o.ok && !o.thr && o.ttfb_us > 0);
    let wait = |o: &Obs| o.ttfb_us as f64 * (1.0 - 1.0 / queue_factor(o.level, servers));
    let mut per_level: HashMap<u32, (f64, f64)> = HashMap::new();
    for o in answered() {
        let e = per_level.entry(o.level).or_default();
        e.0 += 1.0;
        e.1 += wait(o);
    }
    let (busiest, (count, sum)) = per_level
        .into_iter()
        .filter(|(_, s)| s.0 >= POPULATED)
        .max_by_key(|(l, _)| *l)?;
    Some(QueueWait {
        busiest_inflight_count: busiest,
        busiest_wait_ms: sum / count / 1000.0,
        wait_us: answered().map(wait).sum(),
    })
}

/// How the time to first byte moved as the requests in flight rose, over the requests of a
/// window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TtfbGrowth {
    /// Slope of `ln ttfb` on `ln level`, within each API: 0 for a service that answers as
    /// fast whatever is in flight, 1 for one where every further request only waits.
    pub elasticity: f64,
    /// Standard error of the slope.
    pub stderr: f64,
    /// The busiest populated level, and the typical time to first byte there (ms).
    pub busy_inflight_count: u32,
    pub busy_ttfb_ms: f64,
    /// The typical time to first byte at half that level or less (ms).
    pub quiet_ttfb_ms: f64,
}

impl TtfbGrowth {
    /// The time to first byte stayed put as the requests in flight at least doubled, beyond
    /// doubt (less than a quarter of proportional growth, two standard errors included): the
    /// service had room for all of them.
    pub(crate) fn flat(&self) -> bool {
        self.elasticity + 2.0 * self.stderr < 0.25
    }
}

/// [`TtfbGrowth`] of the requests that started in `[from_us, to_us)`; `None` when the run
/// did not send enough of them at half its busiest level or less.
///
/// "Enough" is twice the busiest level. Requests the rows do not show (cut by sampling, or
/// issued before the warm-up's rows) make a window's first requests seem to arrive at few in
/// flight — at most one per level below the busiest. They carry the busy level's time to
/// first byte and would make any service look as if it had room; among twice as many real
/// ones they cannot. The requests in flight from before the window count, as in the fit
/// ([`window_observations`]).
pub(crate) fn ttfb_growth(
    reqs: &[ReqRow],
    window: (i64, i64),
    sched_lag_p99_us: Option<f64>,
) -> Option<TtfbGrowth> {
    let obs = window_observations(reqs, window, sched_lag_p99_us);
    // (API, level, ln level, ln ttfb ms)
    let pts: Vec<(u32, u32, f64, f64)> = obs
        .iter()
        .filter(|o| o.ok && !o.thr && o.ttfb_us > 0)
        .map(|o| {
            (
                o.api,
                o.level,
                f64::from(o.level).ln(),
                (o.ttfb_us as f64 / 1000.0).ln(),
            )
        })
        .collect();
    let mut per_level: HashMap<u32, f64> = HashMap::new();
    for p in &pts {
        *per_level.entry(p.1).or_default() += 1.0;
    }
    let busy = per_level
        .iter()
        .filter(|(_, n)| **n >= POPULATED)
        .map(|(l, _)| *l)
        .max()?;
    let geo_mean = |keep: &dyn Fn(u32) -> bool, at_least: usize| {
        let v: Vec<f64> = pts.iter().filter(|p| keep(p.1)).map(|p| p.3).collect();
        (v.len() >= at_least).then(|| (v.iter().sum::<f64>() / v.len() as f64).exp())
    };
    let quiet_ttfb_ms = geo_mean(&|l| l * 2 <= busy, 2 * busy as usize)?;
    let busy_ttfb_ms = geo_mean(&|l| l == busy, 1)?;
    // Within-API least squares: both axes centred on their API's mean.
    let mut means: HashMap<u32, (f64, f64, f64)> = HashMap::new();
    for p in &pts {
        let e = means.entry(p.0).or_default();
        e.0 += 1.0;
        e.1 += p.2;
        e.2 += p.3;
    }
    let (mut sxx, mut sxy, mut syy) = (0.0, 0.0, 0.0);
    for p in &pts {
        let m = means[&p.0];
        let (x, y) = (p.2 - m.1 / m.0, p.3 - m.2 / m.0);
        sxx += x * x;
        sxy += x * y;
        syy += y * y;
    }
    let dof = pts.len() as f64 - means.len() as f64 - 1.0;
    if sxx <= 0.0 || dof < 30.0 {
        return None;
    }
    let elasticity = sxy / sxx;
    let residual = (syy - elasticity * sxy).max(0.0);
    Some(TtfbGrowth {
        elasticity,
        stderr: (residual / dof / sxx).sqrt(),
        busy_inflight_count: busy,
        busy_ttfb_ms,
        quiet_ttfb_ms,
    })
}

/// The typical time to first byte at each level of requests in flight, over the requests that
/// started in `[from_us, to_us)` and the levels the queueing fit reads (`observations`), so a
/// chart of it shows what the fit saw: `(level, requests, ms)`, ascending. Typical is the
/// geometric mean with the mix of APIs taken out, as the fit does (each request's distance in
/// `ln` from its API's mean, around the mean of all). Answered, unthrottled requests only.
pub(crate) fn ttfb_by_level(
    reqs: &[ReqRow],
    window: (i64, i64),
    sched_lag_p99_us: Option<f64>,
) -> Vec<(u32, u64, f64)> {
    let obs = window_observations(reqs, window, sched_lag_p99_us);
    let pts: Vec<(u32, u32, f64)> = obs
        .iter()
        .filter(|o| o.ok && !o.thr && o.ttfb_us > 0)
        .map(|o| (o.api, o.level, (o.ttfb_us as f64 / 1000.0).ln()))
        .collect();
    if pts.is_empty() {
        return Vec::new();
    }
    let mut api: HashMap<u32, (f64, f64)> = HashMap::new();
    for p in &pts {
        let e = api.entry(p.0).or_default();
        e.0 += 1.0;
        e.1 += p.2;
    }
    let all = pts.iter().map(|p| p.2).sum::<f64>() / pts.len() as f64;
    let mut levels: std::collections::BTreeMap<u32, (u64, f64)> = Default::default();
    for p in &pts {
        let (n, sum) = api[&p.0];
        let e = levels.entry(p.1).or_default();
        e.0 += 1;
        e.1 += p.2 - sum / n;
    }
    levels
        .into_iter()
        .map(|(l, (n, dev))| (l, n, (all + dev / n as f64).exp()))
        .collect()
}

/// When `o` moved its body in direction `dir` (µs), and how many bytes.
fn stream(dir: Direction, o: &Obs) -> ((i64, i64), u64) {
    match dir {
        Direction::Download => (o.body, o.bytes_down),
        Direction::Upload => (o.upload, o.bytes_up),
    }
}

/// The smallest body whose rate says something of the bandwidth.
pub(crate) const RATED_BYTES: u64 = 128 * 1024;
/// A shared cap is told from the streams' durations: typical ones this many times what the
/// client's own scheduling adds (its lag p99, at least 1 ms). Shorter ones stretch as more run
/// because the client gets to them later, not because the service sends them slower.
const RATED_LAG_FACTOR: f64 = 2.0;

/// The logs of the streams beside each transfer and of its rate, and the durations (µs).
type RatesOnStreams = (Vec<f64>, Vec<f64>, Vec<f64>);

/// For each successful transfer of at least [`RATED_BYTES`] that lasted 1 ms, the log of the
/// streams that ran beside it (its time-averaged count, itself included), the log of its rate
/// and its duration. `None` with fewer than 30 transfers or 60 stream events.
fn rates_on_streams(streams: &[(bool, (i64, i64), u64)]) -> Option<RatesOnStreams> {
    // Concurrent bodies over time.
    let mut ev: Vec<(i64, i32)> = streams
        .iter()
        .filter(|(_, span, bytes)| *bytes > 0 && span.1 > span.0)
        .flat_map(|(_, span, _)| [(span.0, 1), (span.1, -1)])
        .collect();
    if ev.len() < 60 {
        return None;
    }
    ev.sort_unstable();
    // Cumulative area at each event time.
    let mut times = Vec::with_capacity(ev.len());
    let mut area = Vec::with_capacity(ev.len());
    let mut counts = Vec::with_capacity(ev.len());
    let (mut cur, mut a, mut last) = (0i64, 0f64, ev[0].0);
    for (t, d) in &ev {
        a += cur as f64 * (t - last) as f64;
        last = *t;
        cur += i64::from(*d);
        times.push(*t);
        area.push(a);
        counts.push(cur);
    }
    let area_at = |t: i64| -> f64 {
        let i = times.partition_point(|x| *x <= t);
        if i == 0 {
            return 0.0;
        }
        area[i - 1] + counts[i - 1] as f64 * (t - times[i - 1]) as f64
    };
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut took = Vec::new();
    for (_, span, bytes) in streams
        .iter()
        .filter(|(ok, span, bytes)| *ok && *bytes >= RATED_BYTES && span.1 - span.0 >= 1000)
    {
        let d = (span.1 - span.0) as f64;
        let nbar = ((area_at(span.1) - area_at(span.0)) / d).max(1.0);
        xs.push(nbar.ln());
        ys.push((*bytes as f64 / (d / 1e6)).ln());
        took.push(d);
    }
    (xs.len() >= 30).then_some((xs, ys, took))
}

/// The slope of ln rate on ln streams over the response bodies of successful `reqs`: 0 when
/// each stream keeps its rate however many run, −1 when they share one cap. `None` when too
/// few bodies were large enough or the streams beside them never varied.
pub(crate) fn download_stream_slope(reqs: &[&ReqRow]) -> Option<f64> {
    let streams: Vec<(bool, (i64, i64), u64)> = reqs
        .iter()
        .map(|q| {
            let start =
                q.t_us() + (q.queue_us() + q.connect_us() + q.send_us() + q.ttfb_us()) as i64;
            (
                !q.is_error(),
                (start, start + q.body_us() as i64),
                q.bytes_down(),
            )
        })
        .collect();
    let (xs, ys, _) = rates_on_streams(&streams)?;
    let n = xs.len() as f64;
    let mx = xs.iter().sum::<f64>() / n;
    let my = ys.iter().sum::<f64>() / n;
    let sxx: f64 = xs.iter().map(|x| (x - mx) * (x - mx)).sum();
    if (sxx / n).sqrt() < 0.02 {
        return None;
    }
    Some(
        xs.iter()
            .zip(&ys)
            .map(|(x, y)| (x - mx) * (y - my))
            .sum::<f64>()
            / sxx,
    )
}

/// Aggregate vs per-stream bandwidth over the body rates of large transfers in one
/// direction: responses, or — by the same standards — request bodies (a saturated uplink
/// slows uploads as a shared cap slows downloads). With them, the median duration of the
/// transfers fitted (µs).
fn bandwidth_fits(obs: &[Obs], dir: Direction) -> Option<(Fit, Fit, f64)> {
    let streams: Vec<(bool, (i64, i64), u64)> = obs
        .iter()
        .map(|o| {
            let (span, bytes) = stream(dir, o);
            (o.ok, span, bytes)
        })
        .collect();
    let (xs, ys, took) = rates_on_streams(&streams)?;
    let n = xs.len() as f64;
    let mx = xs.iter().sum::<f64>() / n;
    let my = ys.iter().sum::<f64>() / n;
    let sxx: f64 = xs.iter().map(|x| (x - mx) * (x - mx)).sum();
    if (sxx / n).sqrt() < 0.02 {
        // The streams never varied: per-stream and aggregate caps look the same.
        return None;
    }
    let sxy: f64 = xs.iter().zip(&ys).map(|(x, y)| (x - mx) * (y - my)).sum();
    let slope = sxy / sxx;
    let per_sse: f64 = ys.iter().map(|y| (y - my) * (y - my)).sum();
    let agg_mean = my + mx;
    let agg_sse: f64 = xs
        .iter()
        .zip(&ys)
        .map(|(x, y)| (y + x - agg_mean).powi(2))
        .sum();
    let mib = |v: f64| v / (1024.0 * 1024.0);
    let per = Fit {
        kind: HypothesisKind::None,
        params: HypothesisParams {
            bytes_per_s: Some(my.exp()),
            ..Default::default()
        },
        ll: gauss_ll(per_sse, n),
        k: 2.0,
        explains: 0.0,
        evidence: vec![format!(
            "each {}stream moves ≈{:.1} MiB/s however many run at once (slope {slope:+.2} of ln rate on ln streams): more streams add throughput",
            if dir == Direction::Upload {
                "upload "
            } else {
                ""
            },
            mib(my.exp())
        )],
    };
    let agg = Fit {
        kind: HypothesisKind::BandwidthCap,
        params: HypothesisParams {
            bytes_per_s: Some(agg_mean.exp()),
            direction: Some(dir),
            ..Default::default()
        },
        ll: gauss_ll(agg_sse, n),
        k: 2.0,
        explains: (-slope).clamp(0.0, 1.0),
        evidence: vec![format!(
            "{} ≈{:.1} MiB/s: a stream's rate falls as 1/n with the streams running beside it (slope {slope:+.2} of ln rate on ln streams, −1 = a shared cap)",
            match dir {
                Direction::Download => "the streams share",
                Direction::Upload => "the upload streams share",
            },
            mib(agg_mean.exp())
        )],
    };
    Some((agg, per, super::stats::median(&took)))
}

fn confidence_of(gap: f64, enough: bool) -> Confidence {
    if gap >= BIC_HIGH && enough {
        Confidence::High
    } else if gap >= BIC_MEDIUM {
        Confidence::Medium
    } else {
        Confidence::Low
    }
}

fn to_hypothesis(f: Fit, n: f64, selected: bool, confidence: Confidence) -> Hypothesis {
    // T8: "high" only when the model explains most of the effect.
    let confidence = if f.kind != HypothesisKind::None
        && f.explains < crate::analysis::findings::HIGH_EXPLAINS_RATIO
    {
        confidence.min(Confidence::Medium)
    } else {
        confidence
    };
    Hypothesis {
        kind: f.kind,
        bic: Some(f.bic(n)),
        params: f.params,
        log_likelihood: Some(f.ll),
        evidence: f.evidence,
        confidence,
        explains_ratio: f.explains.clamp(0.0, 1.0),
        selected,
    }
}

/// Rank `fits` by BIC; the best is selected with the confidence of its gap to the next.
fn rank(mut fits: Vec<Fit>, n: f64, enough: bool) -> Vec<Hypothesis> {
    fits.sort_by(|a, b| a.bic(n).total_cmp(&b.bic(n)));
    let gap = match (fits.first(), fits.get(1)) {
        (Some(a), Some(b)) => b.bic(n) - a.bic(n),
        _ => 0.0,
    };
    let best_bic = fits.first().map_or(0.0, |f| f.bic(n));
    fits.into_iter()
        .enumerate()
        .map(|(i, f)| {
            let c = if i == 0 {
                confidence_of(gap, enough)
            } else {
                // An alternative is as likely as the gap allows.
                confidence_of(-(f.bic(n) - best_bic), enough)
            };
            to_hypothesis(f, n, i == 0, c)
        })
        .collect()
}

/// Fit the limit models to the rows that started in `[from_us, to_us)`; the selected
/// hypothesis first.
pub(crate) fn fit(
    reqs: &[ReqRow],
    ops: &[OpRow],
    window: (i64, i64),
    inputs: &FitInputs,
) -> Vec<Hypothesis> {
    let inw = |t: i64| t >= window.0 && t < window.1;
    let all = reqs;
    let reqs: Vec<&ReqRow> = all.iter().filter(|q| inw(q.t_us())).collect();
    // The operations of the window's requests, whenever they started (9.7 A5: one that started
    // in the warm-up lost its key, and its requests pooled into a pseudo-key `""` that could
    // fit a limit per key on a single-object workload).
    let ids: std::collections::HashSet<u64> = reqs.iter().map(|q| q.op_id()).collect();
    let ops: Vec<&OpRow> = ops.iter().filter(|o| ids.contains(&o.op_id())).collect();
    let carried = carried_intervals(all, &reqs, inw);
    fit_rows(&reqs, &ops, inputs, &carried)
}

/// The server intervals of the requests outside the window (`inw`: whether a row's issue
/// time is in it) that ran while the window's requests arrived: in flight then, not arrivals
/// of the window (9.7 A1). Rows are chosen by issue time and the levels counted on the
/// server's, so one issued just before the window can reach the server after its first
/// arrival (a cold connect, a queue wait): it counts from then (9.8 A3: it was dropped).
pub(crate) fn carried_intervals(
    all: &[ReqRow],
    window: &[&ReqRow],
    inw: impl Fn(i64) -> bool,
) -> Vec<(i64, i64)> {
    let iv = window.iter().map(|q| server_interval(q).0);
    let (Some(from), Some(to)) = (iv.clone().min(), iv.max()) else {
        return Vec::new();
    };
    all.iter()
        .filter(|q| !inw(q.t_us()))
        .map(server_interval)
        .filter(|(s, e)| *e > from && *s < to)
        .collect()
}

fn none_hypothesis(evidence: String, confidence: Confidence) -> Hypothesis {
    Hypothesis {
        kind: HypothesisKind::None,
        evidence: vec![evidence],
        confidence,
        selected: true,
        ..Default::default()
    }
}

fn fit_rows(
    reqs: &[&ReqRow],
    ops: &[&OpRow],
    inputs: &FitInputs,
    carried: &[(i64, i64)],
) -> Vec<Hypothesis> {
    if reqs.is_empty() {
        return vec![none_hypothesis(
            "no request rows in the window".into(),
            Confidence::Low,
        )];
    }
    let (obs, keys, prefixes) =
        observations(reqs, ops, carried, Burst::for_lag(inputs.sched_lag_p99_us));
    let n = obs.len() as f64;
    let thr = obs.iter().filter(|o| o.thr).count() as u64;
    let thr_ratio = thr as f64 / n;
    let cpu = inputs.client_cpu_busy_ratio.unwrap_or(0.0);
    // Only a busy CPU: a lag alone is judged against the timing it could distort, finding by
    // finding (A1, 11.2: it selected `ClientBound` here, and the queueing and bandwidth
    // findings it should have been weighed against never ran).
    let client_bound = cpu >= CLIENT_BOUND_RATIO;
    let client = || Hypothesis {
        kind: HypothesisKind::ClientBound,
        params: HypothesisParams::default(),
        log_likelihood: None,
        bic: None,
        evidence: vec![format!(
            "the load generator kept {:.0}% of its CPU busy: it, not the service, set the pace",
            cpu * 100.0
        )],
        confidence: if cpu >= 0.95 {
            Confidence::High
        } else {
            Confidence::Medium
        },
        explains_ratio: 1.0,
        selected: true,
    };
    if thr >= MIN_THROTTLED {
        let (fits, cap) = throttle_family(&obs, &keys, &prefixes);
        let mut hs = rank(fits, n, thr >= 20);
        if let Some(h) = hs.first_mut()
            && h.kind == HypothesisKind::RateLimit
            && rate_uncapped(&obs)
        {
            h.confidence = h.confidence.min(Confidence::Low);
            h.evidence.push(
                "nothing was served to check the fitted rate against: it can read high".into(),
            );
        }
        if let (Some(cap), Some(h)) = (cap, hs.first_mut())
            && h.kind == HypothesisKind::InflightLimit
        {
            h.confidence = h.confidence.min(cap);
            h.evidence.push(
                "a token bucket restating this limit fits about as well (one closed-loop run cannot tell them apart; `oprobe prove` varies the limit)"
                    .into(),
            );
        }
        return hs;
    }
    // Latency family.
    let mut out: Vec<Hypothesis> = Vec::new();
    let q = queueing_fits(&obs);
    let gain = |a: &Fit, b: &Fit| b.bic(n) - a.bic(n);
    // The direction whose bodies a shared cap explains better (9.1 fitted downloads only, so
    // a saturated uplink was left to read as hung requests).
    let bw = [Direction::Download, Direction::Upload]
        .into_iter()
        .filter_map(|d| bandwidth_fits(&obs, d))
        .max_by(|x, y| gain(&x.0, &x.1).total_cmp(&gain(&y.0, &y.1)));
    let q_gain = q
        .as_ref()
        .map_or(f64::NEG_INFINITY, |(q, nl, _)| gain(q, nl));
    let lag_us = inputs.sched_lag_p99_us.unwrap_or(0.0).max(1000.0);
    let bw_gain = bw
        .as_ref()
        .filter(|(_, _, typical_us)| *typical_us > RATED_LAG_FACTOR * lag_us)
        .map_or(f64::NEG_INFINITY, |(a, p, _)| gain(a, p));
    let mut pick: Option<Vec<Hypothesis>> = None;
    if bw_gain > 0.0 && bw_gain >= q_gain {
        let (a, p, _) = bw.clone().expect("gain implies a fit");
        pick = Some(rank(vec![a, p], n, true));
    } else if q_gain > 0.0 {
        let (qf, nl, varied) = q.clone().expect("gain implies a fit");
        let mut hs = rank(vec![qf, nl], n, true);
        if !varied {
            hs[0].confidence = Confidence::Low;
        }
        pick = Some(hs);
    }
    match pick {
        Some(mut hs) => {
            // The other family's fit as an unselected alternative.
            if hs[0].kind == HypothesisKind::BandwidthCap
                && let Some((qf, _, _)) = q
            {
                hs.push(to_hypothesis(qf, n, false, Confidence::Low));
            } else if hs[0].kind == HypothesisKind::Queueing
                && let Some((a, _, _)) = bw
            {
                hs.push(to_hypothesis(a, n, false, Confidence::Low));
            }
            out = hs;
        }
        None => {
            let mut evidence = if thr > 0 {
                format!(
                    "{thr} throttled responses ({:.2}% of requests): too few to fit a limit",
                    thr_ratio * 100.0
                )
            } else {
                "no request was throttled and latency did not grow with load: no limit was reached"
                    .into()
            };
            if let Some((_, p, _)) = &bw {
                evidence = format!("{evidence}; {}", p.evidence[0]);
            }
            out.push(none_hypothesis(
                evidence,
                if reqs.len() >= 1000 {
                    Confidence::Medium
                } else {
                    Confidence::Low
                },
            ));
            for (alt, _, _) in q.into_iter() {
                out.push(to_hypothesis(alt, n, false, Confidence::Low));
            }
            for (alt, _, _) in bw.into_iter() {
                out.push(to_hypothesis(alt, n, false, Confidence::Low));
            }
        }
    }
    if client_bound {
        for h in &mut out {
            h.selected = false;
        }
        out.insert(0, client());
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The concentration term is 0 when the throttling follows the hot key's share of the
    /// requests, grows with how far above it the throttling lies, and never rewards a key
    /// throttled less than its share.
    #[test]
    fn throttling_concentrated_on_a_key_counts_for_a_limit_per_key() {
        assert_eq!(concentration_ll(15, 35, 15.0 / 35.0), 0.0);
        assert_eq!(concentration_ll(5, 35, 0.44), 0.0);
        assert_eq!(concentration_ll(0, 0, 0.5), 0.0);
        // `lab://hotkey` as release CI saw it: 78 % of the throttled responses on 44 % of the
        // requests, where the global bucket won by a likelihood difference of 0.1.
        let hot = concentration_ll(27, 35, 0.436);
        assert!(hot > 6.0 && hot < 12.0, "{hot}");
        assert!(concentration_ll(30, 35, 0.436) > hot);
    }

    fn req(t_ms: f64, ttfb_ms: f64, status: u16, op_id: u64) -> ReqRow {
        let mut r = crate::analysis::outliers::test_req(
            (t_ms * 1000.0) as i64,
            (ttfb_ms * 1000.0) as u64 + 10,
        );
        r.op_id = op_id;
        r.status = status;
        r
    }

    /// C2: the queueing chart reads the levels the fit reads: time to first byte rising past
    /// four served at once.
    #[test]
    fn the_ttfb_by_level_is_what_the_queueing_fit_reads() {
        let (reqs, _) = queueing_bursts(|_| 8);
        let levels = ttfb_by_level(&reqs, (i64::MIN, i64::MAX), None);
        assert!(levels.len() >= 6, "{levels:?}");
        assert!(levels.windows(2).all(|w| w[0].0 < w[1].0));
        let at = |l: u32| levels.iter().find(|x| x.0 == l).map_or(0.0, |x| x.2);
        assert!((at(1) - 10.0).abs() < 1.5, "{levels:?}");
        assert!(at(8) > at(4) * 1.5, "{levels:?}");
        assert_eq!(levels.iter().map(|x| x.1).sum::<u64>(), 300 * 8);
    }

    /// 11.2: the queueing chart, the queue wait and the growth of the time to first byte
    /// read the levels the fit reads: the requests in flight from before the window count, and
    /// a lagging client's bursts are spread as the fit spreads them.
    #[test]
    fn the_queue_readers_count_requests_carried_into_the_window() {
        let mut reqs: Vec<ReqRow> = (0..4).map(|i| req(-1.0, 1000.0, 200, 100 + i)).collect();
        reqs.extend((0..40).map(|i| req(f64::from(i) * 20.0, 10.0, 200, i as u64 + 1)));
        let levels = ttfb_by_level(&reqs, (0, i64::MAX), None);
        assert_eq!(
            levels.iter().map(|l| l.0).collect::<Vec<_>>(),
            [5],
            "{levels:?}"
        );
        let w = queue_wait(&reqs, (0, i64::MAX), 4, None).expect("a populated level");
        assert_eq!(w.busiest_inflight_count, 5);
    }

    /// 9.8 A3: a request issued before the window that reached the server after the window's
    /// first arrival (it queued) is in flight from then on: the arrivals after it count it.
    #[test]
    fn a_request_issued_before_the_window_counts_from_its_server_start() {
        let mut early = req(0.9, 50.0, 200, 1);
        early.queue_us = 300; // at the server from 1.2 ms, after the window opens at 1.0 ms
        let first = req(1.0, 50.0, 200, 2);
        let later = req(2.0, 1.0, 200, 3);
        let all = vec![early, first, later];
        let inw = |t: i64| t >= 1_000;
        let window: Vec<&ReqRow> = all.iter().filter(|q| inw(q.t_us)).collect();
        let carried = carried_intervals(&all, &window, inw);
        let ops: Vec<OpRow> = (1..=3).map(|i| op(i, "k", 0.0)).collect();
        let ops: Vec<&OpRow> = ops.iter().collect();
        let (obs, ..) = observations(&window, &ops, &carried, Burst::for_lag(None));
        assert_eq!(obs.iter().map(|o| o.level).collect::<Vec<_>>(), [1, 3]);
    }

    /// The flake root cause (11.0 M1): a request is in flight until its body has arrived, as
    /// the server holds it; 10.1 ended it at the first byte, so a large GET streaming its body
    /// was gone from the client's level while the server still counted it.
    #[test]
    fn a_request_is_in_flight_until_its_body_has_arrived() {
        let mut big = req(0.0, 5.0, 200, 1);
        big.body_us = 40_000;
        let next = req(20.0, 5.0, 200, 2);
        let (s, e) = server_interval(&big);
        assert_eq!(e - s, (big.send_us + big.ttfb_us + 40_000) as i64);
        let rows = [&big, &next];
        let iv: Vec<_> = rows.iter().map(|q| server_interval(q)).collect();
        assert_eq!(
            arrival_levels(&rows, &iv, &[], Burst::for_lag(None)).levels,
            [1, 2],
            "the second arrives while the first's body streams"
        );
        // Its service time still ends at the first byte.
        let ops: Vec<OpRow> = (1..=2).map(|i| op(i, "k", 0.0)).collect();
        let ops: Vec<&OpRow> = ops.iter().collect();
        let (obs, ..) = observations(&rows, &ops, &[], Burst::for_lag(None));
        assert_eq!(obs[0].svc_us, (big.send_us + big.ttfb_us) as i64);
    }

    /// A loaded client spreads one wave of requests over its scheduler lag: the burst windows
    /// grow with it, never below the idle client's.
    #[test]
    fn the_burst_windows_grow_with_the_scheduler_lag() {
        assert_eq!(
            Burst::for_lag(None),
            Burst {
                gap_us: 250,
                span_us: 1_000
            }
        );
        assert_eq!(Burst::for_lag(Some(100.0)), Burst::for_lag(None));
        assert_eq!(
            Burst::for_lag(Some(3_000.0)),
            Burst {
                gap_us: 3_000,
                span_us: 12_000
            }
        );
        assert_eq!(Burst::for_lag(Some(f64::NAN)), Burst::for_lag(None));
        // A wave spread 600 µs apart by a lagging scheduler, its throttled request stamped
        // first: one burst only when the lag says so, and then the throttle is its last
        // arrival, at the level the limit refused.
        let mut rows: Vec<ReqRow> = (0..4)
            .map(|i| req(i as f64 * 0.6, 50.0, 200, i + 1))
            .collect();
        rows[0].status = 503;
        let refs: Vec<&ReqRow> = rows.iter().collect();
        let iv: Vec<_> = refs.iter().map(|q| server_interval(q)).collect();
        let idle = arrival_levels(&refs, &iv, &[], Burst::for_lag(None)).levels;
        let lagged = arrival_levels(&refs, &iv, &[], Burst::for_lag(Some(1_000.0))).levels;
        assert_eq!(idle, [1, 2, 3, 4]);
        assert_eq!(lagged, [4, 1, 2, 3]);
    }

    fn op(id: u64, key: &str, t_ms: f64) -> OpRow {
        let mut o = crate::analysis::simulate::tests::op(id, (t_ms * 1000.0) as i64, 1000);
        o.key = key.into();
        o
    }

    /// Arrivals every `gap_ms` for `dur_ms`, judged by `throttle(t_ms, level, key)`.
    fn synth(
        gap_ms: f64,
        dur_ms: f64,
        lat_ms: impl Fn(usize) -> f64,
        keys: usize,
        mut throttle: impl FnMut(f64, usize, usize) -> bool,
    ) -> (Vec<ReqRow>, Vec<OpRow>) {
        let mut reqs = Vec::new();
        let mut ops = Vec::new();
        let mut i = 0usize;
        let mut t = 0.0;
        while t < dur_ms {
            let key = if keys > 1 {
                // A skewed key choice: key 0 every third request.
                if i.is_multiple_of(3) {
                    0
                } else {
                    1 + i % (keys - 1)
                }
            } else {
                0
            };
            let level = 1 + i % 16;
            let thr = throttle(t, level, key);
            let lat = if thr { 0.2 } else { lat_ms(level) };
            reqs.push(req(t, lat, if thr { 503 } else { 200 }, i as u64 + 1));
            ops.push(op(i as u64 + 1, &format!("k{key}"), t));
            i += 1;
            t += gap_ms;
        }
        (reqs, ops)
    }

    fn selected(hs: &[Hypothesis]) -> &Hypothesis {
        hs.iter().find(|h| h.selected).expect("one selected")
    }

    /// 9.7 A5: the window's requests of an operation that started in the warm-up keep its key.
    /// They pooled into a pseudo-key `""`, which could take a limit per key of its own.
    #[test]
    fn requests_of_an_operation_started_in_the_warm_up_keep_its_key() {
        let mut tokens = 10.0f64;
        let mut last = 0.0;
        let (reqs, mut ops) = synth(
            1.0,
            4000.0,
            |_| 5.0,
            1,
            |t, _, _| {
                tokens = (tokens + (t - last) / 1000.0 * 300.0).min(10.0);
                last = t;
                if tokens >= 1.0 {
                    tokens -= 1.0;
                    false
                } else {
                    true
                }
            },
        );
        // Every other operation started before the window.
        for o in ops.iter_mut().step_by(2) {
            o.t_us = -1_000;
        }
        let hs = fit(&reqs, &ops, (0, i64::MAX), &FitInputs::default());
        assert!(
            hs.iter().all(|h| h.params.key.as_deref() != Some("")),
            "{hs:#?}"
        );
        assert_eq!(selected(&hs).kind, HypothesisKind::RateLimit, "{hs:#?}");
    }

    #[test]
    fn a_token_bucket_is_a_rate_limit() {
        // 1000 arrivals/s against a bucket of 300/s.
        let mut tokens = 10.0f64;
        let mut last = 0.0;
        let (reqs, ops) = synth(
            1.0,
            4000.0,
            |_| 5.0,
            1,
            |t, _, _| {
                tokens = (tokens + (t - last) / 1000.0 * 300.0).min(10.0);
                last = t;
                if tokens >= 1.0 {
                    tokens -= 1.0;
                    false
                } else {
                    true
                }
            },
        );
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::RateLimit, "{hs:#?}");
        let rps = s.params.requests_per_s.unwrap();
        assert!((rps - 300.0).abs() < 30.0, "{rps}");
        assert!(s.confidence >= Confidence::Medium);
        assert!(s.explains_ratio > 0.6, "{}", s.explains_ratio);
    }

    /// 9.6: a bucket met in bursts with idle lulls between them reads at its rate. Its bucket
    /// refills to full in each lull and serves nothing then: the requests served from the
    /// first throttled response to the last, over that whole span, read low.
    #[test]
    fn a_bucket_met_in_bursts_reads_at_its_rate() {
        let mut tokens = 10.0f64;
        let mut last = 0.0;
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut i = 0u64;
        let mut t = 0.0f64;
        while t < 6000.0 {
            // 200 ms of 1 000 arrivals/s once a second.
            if t % 1000.0 < 200.0 {
                tokens = (tokens + (t - last) / 1000.0 * 300.0).min(10.0);
                last = t;
                let thr = if tokens >= 1.0 {
                    tokens -= 1.0;
                    false
                } else {
                    true
                };
                i += 1;
                reqs.push(req(
                    t,
                    if thr { 0.2 } else { 5.0 },
                    if thr { 503 } else { 200 },
                    i,
                ));
                ops.push(op(i, "k0", t));
            }
            t += 1.0;
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::RateLimit, "{hs:#?}");
        let rps = s.params.requests_per_s.unwrap();
        assert!((rps - 300.0).abs() < 45.0, "{rps}");
    }

    /// 9.7 A2: a bucket met by heavy traffic alternating with light (not idle) traffic reads at
    /// its rate. In the light half the bucket fills and wastes tokens with arrivals still
    /// coming, so no gap is left out as idle, and the requests served over the whole span
    /// read low (≈85/s for 100/s).
    #[test]
    fn a_bucket_under_light_traffic_between_heavy_reads_at_its_rate() {
        let mut tokens = 10.0f64;
        let mut last = 0.0;
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut i = 0u64;
        let mut t = 0.0f64;
        while t < 8000.0 {
            tokens = (tokens + (t - last) / 1000.0 * 100.0).min(10.0);
            last = t;
            let thr = if tokens >= 1.0 {
                tokens -= 1.0;
                false
            } else {
                true
            };
            i += 1;
            reqs.push(req(
                t,
                if thr { 0.2 } else { 5.0 },
                if thr { 503 } else { 200 },
                i,
            ));
            ops.push(op(i, "k0", t));
            // 1 000 arrivals/s for half a second, then 60/s for half a second.
            t += if t % 1000.0 < 500.0 {
                1.0
            } else {
                1000.0 / 60.0
            };
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::RateLimit, "{hs:#?}");
        let rps = s.params.requests_per_s.unwrap();
        assert!((rps - 100.0).abs() < 8.0, "{rps}");
    }

    /// 9.8 A1: a bucket's rate is not read above it when the arrival times carry a few
    /// milliseconds of noise (a loaded client, a remote one). The best of every stretch read
    /// 100/s at 113/s on average here, the most 136/s.
    #[test]
    fn a_bucket_is_not_read_above_its_rate_through_timestamp_noise() {
        // A deterministic generator: Poisson arrivals at 1 000/s, Gaussian noise of 3 ms.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut u = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 11) as f64) / ((1u64 << 53) as f64)
        };
        let mut reads = Vec::new();
        for _ in 0..20 {
            let (mut tokens, mut last, mut t) = (30.0f64, 0.0f64, 0.0f64);
            let mut obs = Vec::new();
            while t < 2.0 {
                tokens = (tokens + (t - last) * 100.0).min(30.0);
                last = t;
                let thr = tokens < 1.0;
                if !thr {
                    tokens -= 1.0;
                }
                let noise = (-2.0 * (1.0 - u()).ln()).sqrt() * (std::f64::consts::TAU * u()).cos();
                let at = (t * 1e6 + noise * 3_000.0) as i64;
                obs.push(Obs {
                    t: at,
                    level: 1,
                    thr,
                    ok: !thr,
                    ttfb_us: 0,
                    key: 0,
                    prefix: 0,
                    api: 0,
                    body: (at, at),
                    bytes_down: 0,
                    upload: (at, at),
                    bytes_up: 0,
                    svc_us: 1_000,
                });
                t += -(1.0 - u()).ln() / 1_000.0;
            }
            obs.sort_by_key(|o| o.t);
            reads.push(stretch_rate(&obs).unwrap());
        }
        let mean = reads.iter().sum::<f64>() / reads.len() as f64;
        let most = reads.iter().copied().fold(0.0, f64::max);
        assert!(
            mean < 103.0 && most < 108.0,
            "mean {mean:.1}, most {most:.1}: {reads:.1?}"
        );
    }

    /// A token bucket of `rate`/s and `burst`, met by arrivals at `arrive(t)` per second (0:
    /// none) for `secs`: the observations as the server saw them.
    fn bucket_obs(rate: f64, burst: f64, secs: f64, arrive: impl Fn(f64) -> f64) -> Vec<Obs> {
        let (mut tokens, mut last, mut t) = (burst, 0.0f64, 0.0f64);
        let mut obs = Vec::new();
        while t < secs {
            let per_s = arrive(t);
            if per_s <= 0.0 {
                t += 0.001;
                continue;
            }
            tokens = (tokens + (t - last) * rate).min(burst);
            last = t;
            let thr = tokens < 1.0;
            if !thr {
                tokens -= 1.0;
            }
            let at = (t * 1e6) as i64;
            obs.push(Obs {
                t: at,
                level: 1,
                thr,
                ok: !thr,
                ttfb_us: 0,
                key: 0,
                prefix: 0,
                api: 0,
                body: (at, at),
                bytes_down: 0,
                upload: (at, at),
                bytes_up: 0,
                svc_us: 1_000,
            });
            t += 1.0 / per_s;
        }
        obs
    }

    /// 9.9 A1: a run too short or too bursty for a stretch of 20 served requests fell back to
    /// the likelihood grid's rate, which reads high (5/s read 5.6/s; 100/s read 121–155/s),
    /// and `prove` sized the pace from it. The fallback is now capped at what was served while
    /// the bucket throttled.
    #[test]
    fn a_short_or_bursty_run_does_not_read_a_bucket_above_its_rate() {
        let cases: Vec<(&str, f64, Vec<Obs>)> = vec![
            ("5/s for 1.5 s", 5.0, bucket_obs(5.0, 5.0, 1.5, |_| 50.0)),
            (
                "100/s in a 0.4 s burst",
                100.0,
                bucket_obs(100.0, 30.0, 0.4, |_| 1000.0),
            ),
            (
                "100/s in 0.15 s bursts",
                100.0,
                bucket_obs(
                    100.0,
                    30.0,
                    4.0,
                    |t| if t.fract() < 0.15 { 300.0 } else { 0.0 },
                ),
            ),
        ];
        for (name, truth, obs) in cases {
            let (fitted, _, _) = best_rate(&obs, None, 0).expect(name);
            let r = bucket_rate(&obs, fitted);
            assert!(r <= truth * 1.05, "{name}: read {r:.1}/s (fit {fitted:.1})");
        }
    }

    #[test]
    fn crossing_a_concurrency_is_an_inflight_limit() {
        // Synthetic levels come from overlapping intervals: build them explicitly.
        let mut reqs = Vec::new();
        let mut ops = Vec::new();
        let mut id = 0;
        for burst in 0..200 {
            let t0 = burst as f64 * 50.0;
            let width = 4 + burst % 28;
            for j in 0..width {
                id += 1;
                let thr = j >= 24;
                reqs.push(req(
                    t0 + j as f64 * 0.01,
                    if thr { 0.3 } else { 10.0 },
                    if thr { 503 } else { 200 },
                    id,
                ));
                ops.push(op(id, "k", t0));
            }
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::InflightLimit, "{hs:#?}");
        let c = s.params.ceiling_inflight_count.unwrap();
        assert!((23..=25).contains(&c), "{c}");
    }

    /// A closed loop of `workers` against a server whose `admit(arrival_ms, in_flight)` decides
    /// between serving (≈ `svc_ms`) and a fast 503 (retried after ≈ `backoff_ms`). The client
    /// sees each response up to `late_ms` late (coarse scheduling on Windows) and only then
    /// sends its next request, so its in-flight count at an arrival includes requests the
    /// server already finished: the in-flight step softens while arrival times stay exact.
    fn closed_loop(
        workers: usize,
        svc_ms: f64,
        late_ms: f64,
        backoff_ms: f64,
        dur_ms: f64,
        admit: impl FnMut(f64, usize) -> bool,
    ) -> (Vec<ReqRow>, Vec<OpRow>) {
        closed_loop_over(workers, |_| svc_ms, late_ms, backoff_ms, dur_ms, admit)
    }

    /// [`closed_loop`] with a service time that depends on the arrival (ms).
    fn closed_loop_over(
        workers: usize,
        svc_ms: impl Fn(f64) -> f64,
        late_ms: f64,
        backoff_ms: f64,
        dur_ms: f64,
        mut admit: impl FnMut(f64, usize) -> bool,
    ) -> (Vec<ReqRow>, Vec<OpRow>) {
        let mut x = 0x9e3779b97f4a7c15u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut next: Vec<f64> = (0..workers).map(|w| w as f64 * 0.05).collect();
        let mut busy: Vec<f64> = Vec::new();
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0u64;
        loop {
            let (w, a) = next
                .iter()
                .copied()
                .enumerate()
                .min_by(|p, q| p.1.total_cmp(&q.1))
                .unwrap();
            if a >= dur_ms {
                break;
            }
            busy.retain(|e| *e > a);
            let thr = !admit(a, busy.len());
            let end = if thr {
                a + 0.3
            } else {
                let e = a + svc_ms(a) * (0.6 + 0.8 * rnd());
                busy.push(e);
                e
            };
            let seen = end + rnd() * late_ms;
            id += 1;
            reqs.push(req(a, seen - a, if thr { 503 } else { 200 }, id));
            let key = (rnd() * 500.0) as u64;
            ops.push(op(id, &format!("p{}/k{key}", key % 5), a));
            let backoff = if thr { backoff_ms * (0.5 + rnd()) } else { 0.0 };
            next[w] = seen + 0.05 + rnd() * 0.2 + backoff;
        }
        (reqs, ops)
    }

    /// Windows CI (lab://demo, limit 24): the client's in-flight counts blur while arrivals stay
    /// sharp, and a token bucket of ≈ c/S per second with a burst of ≈ c fitted better than the
    /// step. The bucket restates the in-flight cap (Little's law), so the cap is selected.
    #[test]
    fn a_bucket_that_restates_an_inflight_cap_selects_the_cap() {
        for (late, backoff) in [(3.0, 40.0), (3.0, 100.0), (2.0, 100.0)] {
            let (reqs, ops) = closed_loop(32, 5.0, late, backoff, 3000.0, |_, n| n < 24);
            let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
            let s = selected(&hs);
            assert_eq!(
                s.kind,
                HypothesisKind::InflightLimit,
                "late {late}: {hs:#?}"
            );
            // Client-side levels read high: the step lies at or a few levels above 24.
            let c = s.params.ceiling_inflight_count.unwrap();
            assert!((22..=32).contains(&c), "late {late}: {c}");
            assert!(s.confidence >= Confidence::Medium, "late {late}: {s:#?}");
            let rate = hs
                .iter()
                .find(|h| h.kind == HypothesisKind::RateLimit)
                .expect("the bucket stays listed");
            assert!(
                rate.evidence
                    .iter()
                    .any(|e| e.contains("indistinguishable")),
                "{rate:#?}"
            );
        }
    }

    /// The fits of a release-CI run of `lab://parquet` with 24 workers over the lab's limit of
    /// 24 in flight: a clean step (nothing throttled at or below 24), and a bucket whose rate
    /// "changed" from 1 131 to 595 requests/s that fitted the bursts better. Both rates are far
    /// under the 2 400 requests/s the cap carries at 10 ms of service, because the workers
    /// sleep a second after a 503: the bucket restates the cap.
    #[test]
    fn a_bucket_slower_than_an_unsaturated_cap_restates_it() {
        let (reqs, ops) = closed_loop(48, 10.0, 1.0, 1000.0, 2300.0, |_, n| n < 24);
        let (r, o): (Vec<&ReqRow>, Vec<&OpRow>) = (reqs.iter().collect(), ops.iter().collect());
        let (obs, _, _) = observations(&r, &o, &[], Burst::for_lag(None));
        let bucket = |segs: Vec<f64>, burst: u64| Fit {
            kind: HypothesisKind::TimeVarying,
            params: HypothesisParams {
                requests_per_s: segs.iter().copied().reduce(f64::min),
                burst_count: Some(burst),
                change_points_s: vec![0.93],
                segment_requests_per_s: segs,
                ..Default::default()
            },
            ll: -53.7,
            k: 8.0,
            explains: 1.0,
            evidence: Vec::new(),
        };
        let step: Step = (24, -83.3, 0.0, 0.777);
        let mut fits = vec![bucket(vec![1131.0, 595.0], 48)];
        assert_eq!(rate_restatement(&obs, &mut fits, step), Some((-53.7, 1.0)));
        assert!(fits[0].evidence[0].contains("indistinguishable"));
        // macOS CI, the same lab: a burst of 54, more than twice the step.
        let mut fits = vec![bucket(vec![829.8, 1062.6], 54)];
        assert!(rate_restatement(&obs, &mut fits, step).is_some());
        // A rate no cap of 24 carries at this service time is a bucket's own.
        let mut fits = vec![bucket(vec![4000.0, 3600.0], 48)];
        assert_eq!(rate_restatement(&obs, &mut fits, step), None);
    }

    /// macOS CI (10.0, `lab://parquet`, 12 scans of 4 ranges against a cap of 24): the runner
    /// stalled for the first 1.3 s, every request took several times longer there, and the
    /// fit read a limit that "changed from ≈256 to ≈1357 requests/s". A cap carries fewer
    /// requests a second when each takes longer: the same cap on both sides.
    #[test]
    fn a_cap_through_a_stalled_start_is_still_the_cap() {
        for slow in [3.0, 6.0] {
            let (reqs, ops) = closed_loop_over(
                48,
                |a| if a < 1300.0 { 10.0 * slow } else { 10.0 },
                1.0,
                1000.0,
                2500.0,
                |_, n| n < 24,
            );
            let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
            let s = selected(&hs);
            assert_eq!(
                s.kind,
                HypothesisKind::InflightLimit,
                "slow ×{slow}: {hs:#?}"
            );
            let c = s.params.ceiling_inflight_count.unwrap();
            assert!((22..=32).contains(&c), "slow ×{slow}: {c}");
        }
    }

    /// A starved client counts too few requests in flight for a while, and a cap's throttling
    /// reads as below it on that side of a change point (two overloaded runs of `lab://parquet`,
    /// told as a rate that changed). That is a rate only where the rate is the lower, and when
    /// the change is worth its parameters.
    #[test]
    fn a_starved_clients_levels_do_not_refute_a_cap() {
        // 100 arrivals/s; at or below 25 in flight, `early` of a hundred throttled in the first
        // second and `late` after it.
        let obs = |early: i64, late: i64| -> Vec<Obs> {
            (0..400)
                .map(|i| {
                    let thr = i % 100 < if i < 200 { early } else { late };
                    Obs {
                        t: i * 5_000,
                        level: 20,
                        thr,
                        ok: !thr,
                        ttfb_us: 0,
                        key: 0,
                        prefix: 0,
                        api: 0,
                        body: (0, 0),
                        bytes_down: 0,
                        upload: (0, 0),
                        bytes_up: 0,
                        svc_us: 0,
                    }
                })
                .collect()
        };
        let fit = |kind, ll, k, rates: Vec<f64>| Fit {
            kind,
            params: HypothesisParams {
                change_points_s: vec![1.0],
                segment_requests_per_s: rates,
                ..Default::default()
            },
            ll,
            k,
            explains: 0.0,
            evidence: Vec::new(),
        };
        let drifts = |obs: &[Obs], cap: f64, tv: f64, rates: [f64; 2]| {
            let fits = [
                fit(HypothesisKind::InflightLimit, cap, 3.0, Vec::new()),
                fit(HypothesisKind::TimeVarying, tv, 8.0, rates.to_vec()),
            ];
            drifts_across_change(obs, &fits, 25, cap).is_some()
        };
        // A drop: what comes after it is throttled at any level.
        assert!(drifts(&obs(0, 6), -113.0, -75.0, [600.0, 150.0]));
        // Throttled below the ceiling where the rate is the higher: no rate does that.
        assert!(!drifts(&obs(6, 0), -59.0, -45.0, [331.0, 211.0]));
        // Where it is the lower, but the step is far the better account of the run.
        assert!(!drifts(&obs(5, 0), -110.0, -102.0, [192.0, 535.0]));
        assert!(drifts(&obs(5, 0), -140.0, -102.0, [192.0, 535.0]));
    }

    /// 9.6: a cap throttles nothing at or below its ceiling on either side of a change point;
    /// a rate limit that drops throttles low-concurrency arrivals after the drop.
    #[test]
    fn a_cap_is_clean_below_its_ceiling_and_a_drop_is_not() {
        let obs = |level: u32, thr: bool| Obs {
            t: 0,
            level,
            thr,
            ok: !thr,
            ttfb_us: 0,
            key: 0,
            prefix: 0,
            api: 0,
            body: (0, 0),
            bytes_down: 0,
            upload: (0, 0),
            bytes_up: 0,
            svc_us: 0,
        };
        let cap: Vec<Obs> = (0..100).map(|i| obs(1 + i % 8, i % 8 >= 4)).collect();
        assert!(clean_below(&cap, 4));
        let drop: Vec<Obs> = (0..100).map(|i| obs(1 + i % 8, i % 3 == 0)).collect();
        assert!(!clean_below(&drop, 4));
        // Too few arrivals at or below the ceiling to tell.
        assert!(clean_below(&drop[..10], 4));
    }

    /// The same blurred client against a genuine bucket (300/s, burst 15): still a rate limit.
    #[test]
    fn a_genuine_bucket_under_the_same_blur_stays_a_rate_limit() {
        let (mut tokens, mut last) = (15.0f64, 0.0f64);
        let (reqs, ops) = closed_loop(16, 5.0, 3.0, 40.0, 3000.0, |t, _| {
            tokens = (tokens + (t - last) / 1000.0 * 300.0).min(15.0);
            last = t;
            if tokens >= 1.0 {
                tokens -= 1.0;
                true
            } else {
                false
            }
        });
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::RateLimit, "{hs:#?}");
        let rps = s.params.requests_per_s.unwrap();
        assert!((rps - 300.0).abs() < 45.0, "{rps}");
    }

    /// A genuine bucket of a low rate and a large burst (50/s, burst 200: a quota that allows
    /// four seconds' spike) is a rate limit of its own rate, under a quick-retrying client and
    /// under OpenDAL's default one-second retry alike. 9.3.2 searched bursts up to 0.3 s of
    /// the rate and rates from 0.85 of what was served: the bucket that could not hold the
    /// burst took a higher rate instead, 64/s and 66/s here (over 64 buckets of 20 to 200/s
    /// with bursts of 2.5 to 5 s, 8 to 64 workers: a median error of 11.6 %, 23 within 10 %
    /// and one not found; now 4.5 %, 54 within 10 %, all found).
    #[test]
    fn a_low_rate_large_burst_bucket_is_a_rate_limit_of_its_rate() {
        for (late, backoff) in [(0.3, 40.0), (1.0, 1000.0)] {
            let (mut tokens, mut last) = (200.0f64, 0.0f64);
            let (reqs, ops) = closed_loop(16, 5.0, late, backoff, 8000.0, |t, _| {
                tokens = (tokens + (t - last) / 1000.0 * 50.0).min(200.0);
                last = t;
                if tokens >= 1.0 {
                    tokens -= 1.0;
                    true
                } else {
                    false
                }
            });
            let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
            let s = selected(&hs);
            assert!(
                matches!(
                    s.kind,
                    HypothesisKind::RateLimit | HypothesisKind::TimeVarying
                ),
                "late {late}, backoff {backoff}: {hs:#?}"
            );
            let rps = s.params.requests_per_s.unwrap();
            assert!((rps - 50.0).abs() < 7.5, "late {late}: {rps}");
        }
    }

    /// Request-rate evidence: a cap never serves much more than `c / S`, however blurred the
    /// client's in-flight counts; a bucket that refilled during a lull serves its burst at once.
    #[test]
    fn served_bursts_tell_a_bucket_from_a_cap() {
        let peak = |reqs: &[ReqRow], ops: &[OpRow], c: f64| {
            let r: Vec<&ReqRow> = reqs.iter().collect();
            let o: Vec<&OpRow> = ops.iter().collect();
            let (obs, _, _) = observations(&r, &o, &[], Burst::for_lag(None));
            peak_served_ratio(&obs, c, served_service_s(&obs)).0
        };
        for (c, late) in [(24usize, 3.0), (24, 0.3), (8, 1.0), (2, 0.3)] {
            let (reqs, ops) = closed_loop(32, 5.0, late, 100.0, 3000.0, |_, n| n < c);
            let p = peak(&reqs, &ops, c as f64);
            assert!(p < CAP_RATE_RATIO, "cap {c}, late {late}: {p}");
        }
        // Two requests in flight for 1 s (5 ms each), then a refilled burst of 20 at once.
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0u64;
        let mut push = |t: f64| {
            id += 1;
            reqs.push(req(t, 5.0, 200, id));
            ops.push(op(id, "k", t));
        };
        for i in 0..400 {
            push(f64::from(i) * 2.5);
        }
        for i in 0..20 {
            push(1000.0 + f64::from(i) * 0.05);
        }
        let p = peak(&reqs, &ops, 2.0);
        assert!(p >= 2.0, "{p}");
    }

    /// A machine that stalls makes a cap's requests look long: the client reads their responses
    /// late, their arrivals stay exact. Twelve requests of a cap of 8 (7 ms each) seen 45 ms
    /// late summed to twice what 8 in flight carry, and refuted the cap (11.0, macOS CI: 4 of
    /// 10 `lab://throttle` runs on a loaded Linux read a rate limit).
    #[test]
    fn a_stall_does_not_refute_a_cap() {
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        for i in 0..4000u64 {
            let ttfb = if (2000..2012).contains(&i) { 45.0 } else { 7.0 };
            reqs.push(req(i as f64 * 0.875, ttfb, 200, i + 1));
            ops.push(op(i + 1, "k", i as f64 * 0.875));
        }
        let r: Vec<&ReqRow> = reqs.iter().collect();
        let o: Vec<&OpRow> = ops.iter().collect();
        let (obs, _, _) = observations(&r, &o, &[], Burst::for_lag(None));
        let p = peak_served_ratio(&obs, 8.0, served_service_s(&obs)).0;
        assert!(p < CAP_RATE_RATIO, "{p}");
    }

    /// `lab://ratelimit` with OpenDAL's default retry (1 s backoff, no jitter): 16 workers
    /// against a bucket of 300/s (burst 20) spend most of their time asleep, wake in step and
    /// throttle only above a couple of requests in flight, where a cap of ≈ r·S (Little's
    /// law) would also throttle; the bursts the bucket serves after a lull rule the cap out.
    #[test]
    fn a_bucket_under_default_retry_is_a_rate_limit() {
        for (late, seed_shift) in [(0.3, 0.0), (1.0, 0.01), (3.0, 0.02)] {
            let (mut tokens, mut last) = (20.0f64, 0.0f64);
            let (reqs, ops) = closed_loop(16, 5.0 + seed_shift, late, 1000.0, 3000.0, |t, _| {
                tokens = (tokens + (t - last) / 1000.0 * 300.0).min(20.0);
                last = t;
                if tokens >= 1.0 {
                    tokens -= 1.0;
                    true
                } else {
                    false
                }
            });
            let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
            let s = selected(&hs);
            assert!(
                matches!(
                    s.kind,
                    HypothesisKind::RateLimit | HypothesisKind::TimeVarying
                ),
                "late {late}: {hs:#?}"
            );
        }
    }

    /// The default-retry client against a genuine cap of 2 in flight stays an in-flight
    /// limit: a cap serves no bursts.
    #[test]
    fn a_small_cap_under_default_retry_is_an_inflight_limit() {
        for late in [0.3, 3.0] {
            let (reqs, ops) = closed_loop(16, 5.0, late, 1000.0, 3000.0, |_, n| n < 2);
            let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
            let s = selected(&hs);
            assert_eq!(
                s.kind,
                HypothesisKind::InflightLimit,
                "late {late}: {hs:#?}"
            );
        }
    }

    #[test]
    fn random_throttling_is_no_limit() {
        let mut x = 7u64;
        let (reqs, ops) = synth(
            1.0,
            4000.0,
            |_| 5.0,
            1,
            |_, _, _| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33).is_multiple_of(20)
            },
        );
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        assert_eq!(selected(&hs).kind, HypothesisKind::None, "{hs:#?}");
    }

    #[test]
    fn the_rate_per_key_is_read_where_the_throttling_is() {
        // A hot key on an empty bucket (40/s, throttled 30 times) and five cold keys a burst
        // throttled once each: the rate is the hot key's.
        let mut v = vec![
            (40.0, 30),
            (8.0, 1),
            (4.0, 1),
            (12.0, 1),
            (4.0, 1),
            (8.0, 1),
        ];
        assert_eq!(weighted_median(&mut v), 40.0);
        let mut even = vec![(10.0, 1), (20.0, 1), (30.0, 1)];
        assert_eq!(weighted_median(&mut even), 20.0);
    }

    #[test]
    fn a_hot_key_is_a_key_limit() {
        let mut buckets = [(4.0f64, 0.0f64); 8];
        let (reqs, ops) = synth(
            1.0,
            4000.0,
            |_| 5.0,
            8,
            |t, _, k| {
                let (tok, last) = &mut buckets[k];
                *tok = (*tok + (t - *last) / 1000.0 * 100.0).min(4.0);
                *last = t;
                if *tok >= 1.0 {
                    *tok -= 1.0;
                    false
                } else {
                    true
                }
            },
        );
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::KeyLimit, "{hs:#?}");
        assert_eq!(s.params.key.as_deref(), Some("k0"));
    }

    /// 16 closed-loop workers for 2 s, zipf(1.2) over 64 keys in 8 prefixes, as `lab://hotkey`:
    /// a bucket of `rate`/s (burst 4) per key, or per prefix. A throttled request is sent again
    /// after about a second. Returns the selected limit's name (a key's or a prefix's).
    fn hot_run(seed: u64, by_prefix: bool, rate: f64) -> Option<String> {
        use rand::{RngExt, SeedableRng};
        let mut rng = rand::rngs::SmallRng::seed_from_u64(seed);
        let cum: Vec<f64> = (1..=64)
            .scan(0.0, |sum, i| {
                *sum += f64::from(i).powf(-1.2);
                Some(*sum)
            })
            .collect();
        let draw = |rng: &mut rand::rngs::SmallRng| {
            let x = rng.random::<f64>() * cum[63];
            cum.iter().position(|c| *c >= x).unwrap()
        };
        let mut buckets = [(4.0f64, 0.0f64); 64];
        let mut due: Vec<(f64, usize)> =
            (0..16).map(|w| (w as f64 * 0.01, draw(&mut rng))).collect();
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        loop {
            let w = (0..16)
                .min_by(|a, b| due[*a].0.total_cmp(&due[*b].0))
                .unwrap();
            let (t, key) = due[w];
            if t >= 2000.0 {
                break;
            }
            let (tok, last) = &mut buckets[if by_prefix { key % 8 } else { key }];
            *tok = (*tok + (t - *last) / 1000.0 * rate).min(4.0);
            *last = t;
            let thr = *tok < 1.0;
            let id = reqs.len() as u64 + 1;
            let lat = if thr { 0.3 } else { 5.0 + rng.random::<f64>() };
            reqs.push(req(t, lat, if thr { 503 } else { 200 }, id));
            ops.push(op(id, &format!("part={}/k{key}", key % 8), t));
            due[w] = if thr {
                (t + 1000.0 * (1.0 + rng.random::<f64>()), key)
            } else {
                *tok -= 1.0;
                (t + lat + 0.2, draw(&mut rng))
            };
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        (s.kind == HypothesisKind::KeyLimit).then(|| s.params.key.clone().unwrap())
    }

    /// A limit per key is not read as one of the key's prefix, nor the reverse.
    #[test]
    fn a_hot_key_is_told_from_its_prefix() {
        let count = |by_prefix: bool| {
            let runs: Vec<String> = (0..200)
                .filter_map(|seed| hot_run(seed, by_prefix, 40.0))
                .collect();
            let keys = runs.iter().filter(|n| n.contains('/')).count();
            (keys, runs.len() - keys)
        };
        assert_eq!(count(false), (200, 0));
        assert_eq!(count(true), (0, 200));
        // Within a prefix: one of its keys throttled beyond its share, or all of them alike.
        let within = |thr: &dyn Fn(usize) -> bool| {
            let rows = |i: usize| {
                let key = if i.is_multiple_of(2) { 0 } else { 1 + i % 4 };
                let status = if thr(i) { 503 } else { 200 };
                let t = i as f64;
                let (r, o) = (i as u64 + 1, format!("part=0/k{key}"));
                (req(t, 5.0, status, r), op(r, &o, t))
            };
            let (reqs, ops): (Vec<_>, Vec<_>) = (0..200).map(rows).unzip();
            let (reqs, ops): (Vec<_>, Vec<_>) = (reqs.iter().collect(), ops.iter().collect());
            let (obs, keys, _) = observations(&reqs, &ops, &[], Burst::for_lag(None));
            key_within_prefix_ll(&obs, 0, keys.len())
        };
        assert!(within(&|i| i.is_multiple_of(4)) > 10.0);
        assert_eq!(within(&|i| (i / 4).is_multiple_of(4)), 0.0);
    }

    #[test]
    fn a_rate_that_drops_is_time_varying() {
        let mut tokens = 10.0f64;
        let mut last = 0.0;
        let (reqs, ops) = synth(
            1.0,
            4000.0,
            |_| 5.0,
            1,
            |t, _, _| {
                let rate = if t < 2000.0 { 600.0 } else { 150.0 };
                tokens = (tokens + (t - last) / 1000.0 * rate).min(10.0);
                last = t;
                if tokens >= 1.0 {
                    tokens -= 1.0;
                    false
                } else {
                    true
                }
            },
        );
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::TimeVarying, "{hs:#?}");
        let at = s.params.change_points_s[0];
        assert!((at - 2.0).abs() < 0.3, "{at}");
        assert!((s.params.requests_per_s.unwrap() - 150.0).abs() < 30.0);
    }

    /// `lab://timevarying` as a closed loop: 16 workers of ≈5 ms requests against a bucket of
    /// 600/s that drops to 150/s at `drop_ms` (burst 20), OpenDAL's default retry (≈1 s after
    /// a 503, no jitter: the throttled workers wake in step), each response seen up to
    /// `late_ms` late (a loaded runner).
    fn dropping_bucket(seed: u64, drop_ms: f64, late_ms: f64) -> (Vec<ReqRow>, Vec<OpRow>) {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut tokens, mut last) = (20.0f64, 0.0f64);
        let mut next: Vec<f64> = (0..16).map(|w| f64::from(w) * 0.05).collect();
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0u64;
        loop {
            let (w, a) = next
                .iter()
                .copied()
                .enumerate()
                .min_by(|p, q| p.1.total_cmp(&q.1))
                .unwrap();
            if a >= 3000.0 {
                break;
            }
            let rate = if a < drop_ms { 600.0 } else { 150.0 };
            tokens = (tokens + (a - last) / 1000.0 * rate).min(20.0);
            last = a;
            let thr = tokens < 1.0;
            if !thr {
                tokens -= 1.0;
            }
            let end = if thr {
                a + 0.3
            } else {
                a + 5.0 * (0.6 + 0.8 * rnd())
            };
            let seen = end + rnd() * late_ms;
            id += 1;
            reqs.push(req(a, seen - a, if thr { 503 } else { 200 }, id));
            let key = (rnd() * 64.0) as u64;
            ops.push(op(id, &format!("p{}/k{key}", key % 4), a));
            next[w] = seen + 0.05 + rnd() * 0.2 + if thr { 1000.0 + rnd() * 5.0 } else { 0.0 };
        }
        (reqs, ops)
    }

    /// 11.0 CI (Ubuntu PR, Windows nightly): `lab://timevarying` read as an in-flight limit of 4.
    /// The drop came 0.5 s into the window, so the 600/s side held one or two retry waves, and
    /// a step at 4 of 16 workers was selected in two ways:
    /// - outright, by BIC (229 against the change's 236, k 3 against 8), throttling 2.8 % at or
    ///   below 4 over the whole run while the side after the drop was not clean below it;
    /// - by restatement: the change "obeyed Little's law" on each side, but the side after the
    ///   drop carried a quarter of what the side before did at the same service time, and a
    ///   cap carries the same `c / S` throughout.
    ///
    /// A cap holds on both sides of a change point; a rate that dropped does not. The drop is
    /// placed 0.5 s or more from the window's edges (the lab now drops in the middle of the
    /// window): closer, one side holds too few throttled responses to fit a change at all, and
    /// a 600/s bucket under default retry alone is what a cap of 4 at ≈ 6 ms also admits.
    #[test]
    fn a_rate_that_drops_early_is_not_an_inflight_limit() {
        let mut misread = Vec::new();
        for drop_ms in [545.0, 700.0, 900.0, 1200.0, 1500.0] {
            for late in [0.3, 1.0, 3.0, 6.0] {
                for seed in 1..11 {
                    let (reqs, ops) = dropping_bucket(seed, drop_ms, late);
                    let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
                    let s = selected(&hs);
                    if !matches!(
                        s.kind,
                        HypothesisKind::RateLimit | HypothesisKind::TimeVarying
                    ) {
                        misread.push(format!(
                            "drop {drop_ms} ms, late {late}, seed {seed}: {:?}",
                            s.kind
                        ));
                    }
                }
            }
        }
        assert!(misread.is_empty(), "{misread:#?}");
    }

    /// A cap of 24 under a client whose load falls in the window: 12 scans of `HEAD`, footer
    /// and four chunks at once, whose throttled chunks sleep OpenDAL's 1 s, so that fewer and
    /// fewer scans are awake. `late_ms`: how late the client reads a response at most.
    fn capped_scans(seed: u64, late_ms: f64, service_ms: f64) -> (Vec<ReqRow>, Vec<OpRow>) {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        let us = |ms: f64| (ms * 1000.0) as i64;
        // (time, kind 0 = the lab is done with a request, 1 = one arrives, scan)
        let mut heap: BinaryHeap<Reverse<(i64, u8, usize)>> = BinaryHeap::new();
        let (mut stage, mut left) = ([0u8; 12], [1u8; 12]);
        for w in 0..12 {
            heap.push(Reverse((us(rnd()), 1, w)));
        }
        let (mut held, mut id) = (0u32, 0u64);
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        while let Some(Reverse((t, kind, w))) = heap.pop() {
            match kind {
                0 => held -= 1,
                1 => {
                    if t >= 3_000_000 {
                        continue;
                    }
                    let thr = held >= 24;
                    let lat = if thr {
                        0.3
                    } else {
                        service_ms * (0.7 + 0.6 * rnd())
                    };
                    if !thr {
                        held += 1;
                        heap.push(Reverse((t + us(lat), 0, w)));
                    }
                    let seen = us(lat + rnd() * late_ms);
                    id += 1;
                    let ms = t as f64 / 1000.0;
                    reqs.push(req(
                        ms,
                        seen as f64 / 1000.0,
                        if thr { 503 } else { 200 },
                        id,
                    ));
                    ops.push(op(id, &format!("k{}", id % 8), ms));
                    heap.push(Reverse(if thr {
                        (t + seen + 1_000_000, 1, w)
                    } else {
                        (t + seen, 2, w)
                    }));
                }
                _ => {
                    left[w] -= 1;
                    if left[w] == 0 {
                        stage[w] = (stage[w] + 1) % 3;
                        left[w] = if stage[w] == 2 { 4 } else { 1 };
                        for _ in 0..left[w] {
                            heap.push(Reverse((t + us(0.05 + rnd() * 0.1), 1, w)));
                        }
                    }
                }
            }
        }
        (reqs, ops)
    }

    /// A cap seen by a client that reads its responses 3 to 12 ms late is never another
    /// mechanism with high confidence. Before 12.0, 11 of 40 runs at 6 ms were a limit per key
    /// with high confidence: the lateness blurs what is above the ceiling, and a bucket for
    /// each key has the freedom to fit the blur.
    #[test]
    fn a_late_client_never_turns_a_cap_into_a_sure_other_limit() {
        let mut wrong = Vec::new();
        for (service, late) in [(5.0, 3.0), (5.0, 6.0), (5.0, 12.0), (8.0, 6.0), (8.0, 12.0)] {
            for seed in 1..11 {
                let (reqs, ops) = capped_scans(seed, late, service);
                let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
                let s = selected(&hs);
                if s.kind != HypothesisKind::InflightLimit && s.confidence == Confidence::High {
                    wrong.push(format!(
                        "{service} ms, late {late}, seed {seed}: {:?}",
                        s.kind
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Issue #68 (macOS CI, `lab://parquet`), from the numbers its log printed: of 1410
    /// requests 139 were throttled, none at or below 25 in flight and 80.8 % above, and a rate
    /// that fell from 1090 to 416/s fitted better (log-likelihood -42.4 against the step's
    /// -71.4). It was reported as that rate, with high confidence, on a lab that caps at 24.
    #[test]
    fn a_step_with_a_caps_signature_beats_a_rate_that_fits_better() {
        let obs: Vec<Obs> = (0..1410u32)
            .map(|i| {
                let above = i % 8 == 7 && i / 8 < 172;
                Obs {
                    t: i64::from(i) * 2000,
                    level: if above { 30 } else { 1 + i % 25 },
                    thr: above && i / 8 % 5 != 4,
                    ..Obs::default()
                }
            })
            .collect();
        let model = |kind, ll, k| Fit {
            kind,
            params: HypothesisParams::default(),
            ll,
            k,
            explains: 1.0,
            evidence: Vec::new(),
        };
        let mut fits = vec![
            model(HypothesisKind::InflightLimit, -71.364, 3.0),
            model(HypothesisKind::TimeVarying, -42.366, 8.0),
        ];
        let before = rank(fits.clone(), 1410.0, true);
        assert_eq!(selected(&before).kind, HypothesisKind::TimeVarying);
        assert_eq!(selected(&before).confidence, Confidence::High);
        let cap = ambiguous_with_a_cap(&obs, &mut fits, (25, -71.364, 0.0, 0.808));
        assert_eq!(cap, Some(Confidence::Medium));
        let after = rank(fits.clone(), 1410.0, true);
        assert_eq!(selected(&after).kind, HypothesisKind::InflightLimit);
        // A bucket that is empty after a drop rejects at any level: no signature, no change.
        let mut dropped = obs;
        for o in dropped.iter_mut().skip(700).step_by(9) {
            o.thr = true;
        }
        assert_eq!(
            ambiguous_with_a_cap(&dropped, &mut fits, (25, -71.364, 0.0, 0.808)),
            None
        );
    }

    /// A rate with nothing served to cap it is the grid's, which reads high: its confidence
    /// says so (9.11 A5).
    #[test]
    fn a_rate_nothing_capped_is_low_confidence() {
        let served = bucket_obs(100.0, 10.0, 2.0, |_| 300.0);
        assert!(!rate_uncapped(&served));
        let mut none_served = served.clone();
        for o in &mut none_served {
            o.thr = true;
            o.ok = false;
        }
        assert!(rate_uncapped(&none_served));
    }

    /// Each side of a change point reads its own rate, not the top of its likelihood grid:
    /// with a burst of 20, 9.9 read the 150/s after the drop at up to 186/s (1.15 × the
    /// served median), and `prove` gated and sized from it (9.10 A1).
    #[test]
    fn each_side_of_a_change_reads_its_own_rate() {
        for burst in [10.0f64, 20.0] {
            let mut tokens = burst;
            let mut last = 0.0;
            let (reqs, ops) = synth(
                1.0,
                4000.0,
                |_| 5.0,
                1,
                |t, _, _| {
                    let rate = if t < 2000.0 { 600.0 } else { 150.0 };
                    tokens = (tokens + (t - last) / 1000.0 * rate).min(burst);
                    last = t;
                    if tokens >= 1.0 {
                        tokens -= 1.0;
                        false
                    } else {
                        true
                    }
                },
            );
            let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
            let s = selected(&hs);
            assert_eq!(s.kind, HypothesisKind::TimeVarying, "{hs:#?}");
            let seg = &s.params.segment_requests_per_s;
            assert!(
                (seg[1] / 150.0 - 1.0).abs() < 0.05,
                "burst {burst}: {seg:?}"
            );
            assert!(
                (seg[0] / 600.0 - 1.0).abs() < 0.10,
                "burst {burst}: {seg:?}"
            );
        }
        // The lab's shape: 16 closed-loop workers of 5 ms requests, each waiting 1 s after a
        // throttled answer (OpenDAL's backoff), against a burst of 20.
        let (mut tokens, mut last) = (20.0f64, 0.0f64);
        let mut next = [0.0f64; 16];
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0u64;
        loop {
            let (w, &t) = next
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            if t >= 6000.0 {
                break;
            }
            let rate = if t < 3000.0 { 600.0 } else { 150.0 };
            tokens = (tokens + (t - last) / 1000.0 * rate).min(20.0);
            last = t;
            let thr = tokens < 1.0;
            if !thr {
                tokens -= 1.0;
            }
            id += 1;
            let lat = if thr { 0.2 } else { 5.0 };
            reqs.push(req(t, lat, if thr { 503 } else { 200 }, id));
            ops.push(op(id, "k0", t));
            next[w] = t + lat + if thr { 1000.0 } else { 0.0 };
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        if let Some(s) = hs.iter().find(|h| h.kind == HypothesisKind::TimeVarying) {
            let seg = &s.params.segment_requests_per_s;
            assert!(seg[1] <= 150.0 * 1.05, "{seg:?}");
        }
    }

    #[test]
    fn latency_that_grows_with_load_is_queueing() {
        let mut reqs = Vec::new();
        let mut ops = Vec::new();
        let mut id = 0;
        let mut x = 3u64;
        for burst in 0..300 {
            let t0 = burst as f64 * 200.0;
            let width = 2 + burst % 14;
            for j in 0..width {
                id += 1;
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = 1.0 + ((x >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.2;
                let lat = 10.0 * (1.0 + ((j as u64 + 1).saturating_sub(4)) as f64 / 4.0) * noise;
                reqs.push(req(t0 + j as f64 * 0.01, lat, 200, id));
                ops.push(op(id, "k", t0));
            }
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::Queueing, "{hs:#?}");
        let c = s.params.servers_count.unwrap();
        assert!((3..=5).contains(&c), "{c}");
    }

    /// Bursts of 1 to 8 transfers of 1 MiB over a link that carries 8 MiB/s in all: each
    /// stream gets the cap divided by the streams beside it. `upload` puts the bytes in the
    /// request body (the send stage), else in the response body.
    pub(crate) fn capped_link(upload: bool) -> (Vec<ReqRow>, Vec<OpRow>) {
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let (mib, cap) = (1u64 << 20, 8.0 * (1u64 << 20) as f64);
        let mut id = 0;
        let mut t0 = 0i64;
        for burst in 0..60 {
            let streams = 1 + burst % 8;
            let move_us = (mib as f64 / (cap / streams as f64) * 1e6) as u64;
            for j in 0..streams {
                id += 1;
                let mut r = crate::analysis::outliers::test_req(t0 + j as i64, 0);
                r.op_id = id;
                (r.send_us, r.ttfb_us) = (10, 5_000);
                if upload {
                    r.api = crate::trace::Api::PutObject;
                    r.method = std::borrow::Cow::Borrowed("PUT");
                    (r.send_us, r.bytes_up, r.bytes_down) = (move_us, mib, 0);
                } else {
                    (r.body_us, r.bytes_down) = (move_us, mib);
                }
                r.total_us = r.send_us + r.ttfb_us + r.body_us;
                reqs.push(r);
                ops.push(op(id, "k", t0 as f64 / 1000.0));
            }
            t0 += move_us as i64 + 50_000;
        }
        (reqs, ops)
    }

    /// 11.0 (`lab://uplink` on a loaded CI runner read `bandwidth_cap`): a PUT's send ends
    /// once its body is in the socket buffer, and the server reads the rest during what the
    /// client times as the first byte. Each stream here moves 1 MiB at its own 8 MiB/s, but
    /// the share that is buffered grows as fewer streams run, so the send alone reads as a
    /// shared cap. An upload lasts until the first response byte: a per-stream rate.
    #[test]
    fn a_buffered_upload_is_read_until_its_first_response_byte() {
        let (mut reqs, ops) = capped_link(true);
        let per_stream_us = 125_000u64;
        let mut i = 0;
        for burst in 0..60 {
            let streams = 1 + burst % 8;
            for _ in 0..streams {
                let q = &mut reqs[i];
                q.send_us = per_stream_us * streams as u64 / 8;
                q.ttfb_us = per_stream_us - q.send_us + 2_000;
                q.total_us = q.send_us + q.ttfb_us;
                i += 1;
            }
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        assert_ne!(selected(&hs).kind, HypothesisKind::BandwidthCap, "{hs:#?}");
    }

    /// 9.1 fitted the cap on response bodies only: a saturated uplink had no limit model.
    #[test]
    fn a_saturated_uplink_is_a_bandwidth_cap_on_the_uploads() {
        let (reqs, ops) = capped_link(true);
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::BandwidthCap, "{hs:#?}");
        assert_eq!(s.params.direction, Some(Direction::Upload), "{s:#?}");
        assert!(s.confidence >= Confidence::Medium, "{s:#?}");
        let mib_s = s.params.bytes_per_s.unwrap() / (1u64 << 20) as f64;
        assert!((7.0..9.0).contains(&mib_s), "{mib_s}");
        assert!(s.explains_ratio > 0.9, "{s:#?}");
        // The same link on the way down is the cap it always was, and says so.
        let (reqs, ops) = capped_link(false);
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::BandwidthCap, "{hs:#?}");
        assert_eq!(s.params.direction, Some(Direction::Download), "{s:#?}");
        assert!(
            s.evidence[0].starts_with("the streams share"),
            "{:?}",
            s.evidence
        );
        // Uploads that each keep their rate whatever runs beside them are no cap.
        let (mut reqs, ops) = capped_link(true);
        for r in &mut reqs {
            r.send_us = 125_000;
            r.total_us = r.send_us + r.ttfb_us;
        }
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        assert_ne!(selected(&hs).kind, HypothesisKind::BandwidthCap, "{hs:#?}");
    }

    /// 18.0: a replayed engine's bodies took 1 to 2 ms, longer as more ran because the client
    /// (which woke 2 ms late) got to them later: "capped at 1.4 GiB/s, high confidence", on a
    /// service without a cap.
    #[test]
    fn transfers_as_short_as_the_clients_lag_are_no_cap() {
        let (mut reqs, ops) = capped_link(false);
        // The same shape on a link 80 times faster: 1.6 ms for a stream alone, 12.5 for eight.
        for r in &mut reqs {
            r.body_us /= 80;
            r.total_us = r.send_us + r.ttfb_us + r.body_us;
        }
        let at = |lag_ms: f64| FitInputs {
            sched_lag_p99_us: Some(lag_ms * 1e3),
            ..Default::default()
        };
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &at(6.0));
        assert_ne!(selected(&hs).kind, HypothesisKind::BandwidthCap, "{hs:#?}");
        // A client on time saw the link's own doing.
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &at(0.5));
        assert_eq!(selected(&hs).kind, HypothesisKind::BandwidthCap, "{hs:#?}");
    }

    /// Bursts of `widths(burst)` requests, each waiting ≈10 ms of service behind 4 servers:
    /// the time to first byte grows with the requests already in flight.
    pub(crate) fn queueing_bursts(widths: impl Fn(usize) -> usize) -> (Vec<ReqRow>, Vec<OpRow>) {
        queueing_bursts_of(10.0, widths)
    }

    /// [`queueing_bursts`] with a service time of `service_ms`.
    pub(crate) fn queueing_bursts_of(
        service_ms: f64,
        widths: impl Fn(usize) -> usize,
    ) -> (Vec<ReqRow>, Vec<OpRow>) {
        let mut reqs = Vec::new();
        let mut ops = Vec::new();
        let mut id = 0;
        let mut x = 3u64;
        for burst in 0..300 {
            let t0 = burst as f64 * 200.0;
            for j in 0..widths(burst) {
                id += 1;
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = 1.0 + ((x >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.2;
                let lat =
                    service_ms * (1.0 + ((j as u64 + 1).saturating_sub(4)) as f64 / 4.0) * noise;
                reqs.push(req(t0 + j as f64 * 0.01, lat, 200, id));
                ops.push(op(id, "k", t0));
            }
        }
        (reqs, ops)
    }

    /// The same service under closed loops of `phases` workers, 3 s each: every worker sends
    /// its next request when the last one ends, so the requests in flight stay at the workers.
    pub(crate) fn queueing_closed_loops(phases: &[usize]) -> (Vec<ReqRow>, Vec<OpRow>) {
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0;
        let mut x = 7u64;
        for (phase, workers) in phases.iter().enumerate() {
            let t0 = phase as f64 * 3100.0;
            let mut next: Vec<f64> = (0..*workers).map(|w| t0 + w as f64 * 0.01).collect();
            loop {
                let (w, at) = next
                    .iter()
                    .copied()
                    .enumerate()
                    .min_by(|p, q| p.1.total_cmp(&q.1))
                    .unwrap();
                if at >= t0 + 3000.0 {
                    break;
                }
                id += 1;
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = 1.0 + ((x >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.2;
                let lat = 10.0 * (1.0 + (*workers as f64 - 4.0).max(0.0) / 4.0) * noise;
                reqs.push(req(at, lat, 200, id));
                ops.push(op(id, "k", at));
                next[w] = at + lat + 0.02;
            }
        }
        (reqs, ops)
    }

    /// N2: a run that keeps 12 to 19 requests in flight has not varied its load by a factor
    /// of two. Its curve fits queueing best, but one such run asserts nothing (low confidence,
    /// and it says why).
    #[test]
    fn queueing_is_asserted_only_when_the_load_varied() {
        let (reqs, ops) = queueing_bursts(|burst| 2 + burst % 14);
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::Queueing, "{hs:#?}");
        assert!(s.confidence >= Confidence::Medium, "{s:#?}");
        assert_eq!(s.evidence.len(), 1, "{:?}", s.evidence);
        // The same service seen only between 12 and 19 in flight.
        let (reqs, ops) = queueing_closed_loops(&[12, 14, 16, 19]);
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::Queueing, "{hs:#?}");
        assert_eq!(s.confidence, Confidence::Low, "{s:#?}");
        assert!(
            s.evidence.iter().any(|e| e.contains("varies no load")),
            "{s:#?}"
        );
        assert!(crate::analysis::hypothesis::asserted(&hs).is_none());
        // Twice the load between the quietest and the busiest phase is a varied load.
        let (reqs, ops) = queueing_closed_loops(&[8, 12, 16]);
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::Queueing, "{hs:#?}");
        assert!(s.confidence >= Confidence::Medium, "{s:#?}");
    }

    #[test]
    fn a_busy_client_is_client_bound() {
        let (reqs, ops) = synth(1.0, 1000.0, |_| 5.0, 1, |_, _, _| false);
        let hs = fit(
            &reqs,
            &ops,
            (i64::MIN, i64::MAX),
            &FitInputs {
                client_cpu_busy_ratio: Some(0.97),
                sched_lag_p99_us: None,
            },
        );
        assert_eq!(selected(&hs).kind, HypothesisKind::ClientBound);
    }

    /// A scan-like workload: per burst two HEADs (2 ms each) and then six ranged GETs (20 ms
    /// each) side by side, so the HEADs arrive at 1–2 requests in flight and the GETs at 3–8.
    /// `get_ms(level)` is a GET's time to first byte.
    fn heads_then_gets(get_ms: impl Fn(usize) -> f64) -> (Vec<ReqRow>, Vec<OpRow>) {
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0;
        let mut x = 5u64;
        for burst in 0..300 {
            let t0 = burst as f64 * 100.0;
            for j in 0..8usize {
                id += 1;
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = 1.0 + ((x >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.2;
                let head = j < 2;
                let lat = if head { 2.0 } else { get_ms(j + 1) } * noise;
                let mut r = req(t0 + j as f64 * 0.01, lat, 200, id);
                if head {
                    r.api = crate::trace::Api::HeadObject;
                    r.method = std::borrow::Cow::Borrowed("HEAD");
                }
                reqs.push(r);
                ops.push(op(id, "k", t0));
            }
        }
        (reqs, ops)
    }

    /// K2-7: 9.2 fitted one service time to every API, so quick HEADs at a low level and
    /// slower GETs at a high one read as a time to first byte that grows with the requests in
    /// flight ("2 ms at 1, 20 ms at 8"). Each API has its own service time: nothing grew.
    #[test]
    fn apis_that_differ_in_service_time_are_not_queueing() {
        let (reqs, ops) = heads_then_gets(|_| 20.0);
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::None, "{hs:#?}");
        assert!(
            crate::analysis::hypothesis::asserted(&hs)
                .is_some_and(|h| h.kind == HypothesisKind::None)
        );
        // A queue behind the same mix is still found, within the GETs: four served at once.
        let (reqs, ops) = heads_then_gets(|level| 20.0 * (level as f64 / 4.0).max(1.0));
        let hs = fit(&reqs, &ops, (i64::MIN, i64::MAX), &FitInputs::default());
        let s = selected(&hs);
        assert_eq!(s.kind, HypothesisKind::Queueing, "{hs:#?}");
        assert!(s.confidence >= Confidence::Medium, "{s:#?}");
        let c = s.params.servers_count.unwrap();
        assert!((3..=5).contains(&c), "{c}");
    }
}
