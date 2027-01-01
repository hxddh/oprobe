//! Trace-driven what-if estimates: replay the recorded request and operation rows of a run
//! under a different client setting (tail-cut, a read cache) and predict the effect on
//! latency and request count. Findings use them as evidence; `oprobe prove` measures.
//!
//! These are *estimates*: the replay keeps everything else as measured (server behaviour,
//! network, the order of operations) and changes one thing. Findings quote them as such and
//! pair them with the `oprobe run …` command that measures the real effect.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::time::Duration;

use super::stats::{Rng, weighted_quantile_us_ms};
#[cfg(test)]
use crate::engine::stack::RetryParams;
use crate::engine::stack::{TailCutHistogram, TailCutParams};
use crate::model::{OpRow, ReqRow, Run};

/// The predicted effect of one setting change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Prediction {
    /// What was simulated: `tail_cut`, `uncapped_inflight`, `suffix_read`, `cache`,
    /// `concurrency`.
    pub kind: String,
    /// The setting, e.g. `tail_cut at 150 ms`.
    pub setting: String,
    /// The predicted metric, e.g. `p99_ms` of `read.range` operations.
    pub metric: String,
    pub current: f64,
    pub predicted: f64,
    /// Lower end of the prediction interval (same unit as `predicted`).
    pub predicted_lo: f64,
    /// Upper end of the prediction interval.
    pub predicted_hi: f64,
    /// Requests added (positive) or saved (negative) per 1 000 operations.
    pub requests_per_1k_ops_delta: f64,
    /// Operations / requests the estimate replayed.
    pub replayed_ops_count: u64,
    pub note: String,
}

impl Prediction {
    /// A replay's interval: between "no effect" (`current`) and the replayed value.
    fn bounded(mut self) -> Self {
        self.predicted_lo = self.predicted.min(self.current);
        self.predicted_hi = self.predicted.max(self.current);
        self
    }
}

/// The quantile `q` (ms) of `(latency µs, weight)` operations: each sampled row counts for the
/// operations it stands for ([`Run::op_weights`]), as the findings' own quantiles do.
fn op_quantile_ms(lat_us: impl Iterator<Item = (u64, f64)>, q: f64) -> f64 {
    let mut v: Vec<(u64, f64)> = lat_us.collect();
    weighted_quantile_us_ms(&mut v, q)
}

/// The requests of the measurement window by operation (the warm-up's are not the window's).
fn reqs_by_op(reqs: &[ReqRow]) -> HashMap<u64, Vec<&ReqRow>> {
    let mut m: HashMap<u64, Vec<&ReqRow>> = HashMap::new();
    for r in reqs.iter().filter(|r| r.op_id() != 0 && r.t_us() >= 0) {
        m.entry(r.op_id()).or_default().push(r);
    }
    m
}

/// How the measured client's `TailCutLayer` would behave on a run: the layer's parameters
/// (`engine::stack`, the same values the client is built with), the retry backoff a cut
/// request waits before it is re-issued.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TailCutSetup {
    pub params: TailCutParams,
    /// Mean wait before the re-issue (the retry layer's first backoff), µs.
    pub backoff_us: u64,
}

impl TailCutSetup {
    /// The layer on the run's operator (tail-cut switched on). `None` when retries are off: a
    /// cut request would fail instead of being re-issued.
    #[cfg(test)]
    pub(crate) fn of(r: &crate::model::Report) -> Option<Self> {
        let op = &r.spec.profile.operator;
        let retry = RetryParams::of(op.layers.retry.as_ref()?);
        let params = op
            .layers
            .tail_cut
            .clone()
            .unwrap_or_default()
            .params(op.call_timeout());
        Some(Self {
            params,
            backoff_us: retry.first_backoff_mean().as_micros() as u64,
        })
    }
}

/// A trace replayed through `TailCutLayer`'s rule for one API.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TailCutReplay {
    pub prediction: Prediction,
    /// The deadline the layer holds at the end of the replay (its steady state), µs; `None`
    /// when it never had enough samples.
    pub deadline_us: Option<u64>,
    /// Requests the layer cut and re-issued.
    pub cut_count: u64,
}

/// Replay `api`'s requests (in start order) through `TailCutLayer`: each successful request
/// is recorded in the layer's histogram, and a request slower than the deadline in force when
/// it starts ([`TailCutParams::deadline`], the layer's rule) is cut at the deadline and
/// re-issued after the retry backoff; the re-issue takes a time drawn from the requests that
/// finished within the deadline. Each operation saves the largest saving of its cut requests
/// (conservative when an operation's requests overlap). The rows of the measurement window
/// only; sampled rows count for the operations they stand for. The effect is read at quantile
/// `quantile` of the operations.
pub(crate) fn tail_cut(
    run: &Run,
    api: crate::trace::Api,
    setup: &TailCutSetup,
    quantile: f64,
) -> Option<TailCutReplay> {
    let rows: Vec<&ReqRow> = run
        .reqs
        .iter()
        .filter(|r| r.api() == api && r.t_us() >= 0)
        .collect();
    let mut ok: Vec<u64> = rows
        .iter()
        .filter(|r| !r.is_error())
        .map(|r| r.total_us())
        .collect();
    if ok.len() < 50 {
        return None;
    }
    ok.sort_unstable();
    let by_op = reqs_by_op(&run.reqs);
    let affected: Vec<&OpRow> = run
        .ops
        .iter()
        .filter(|o| {
            o.t_us() >= 0
                && by_op
                    .get(&o.op_id())
                    .is_some_and(|v| v.iter().any(|r| r.api() == api))
        })
        .collect();
    if affected.len() < 20 {
        return None;
    }
    let w = run.op_weights();
    let weight = |id: u64| w.get(&id).copied().unwrap_or(1.0);
    // A fixed seed: the same trace always gives the same estimate.
    let mut rng = Rng::new(0x7a11_c075);
    let mut hist = TailCutHistogram::default();
    let mut saving: HashMap<u64, u64> = HashMap::new();
    let mut cut = 0.0f64;
    for q in &rows {
        let deadline = setup.params.deadline(&hist).map(|d| d.as_micros() as u64);
        match deadline {
            Some(d) if !q.is_error() && q.total_us() > d => {
                let fast = ok.partition_point(|t| *t <= d);
                if fast == 0 {
                    hist.record(Duration::from_micros(q.total_us()));
                    continue;
                }
                let redo = ok[rng.index(fast)];
                cut += weight(q.op_id());
                hist.record(Duration::from_micros(redo));
                let s = q.total_us().saturating_sub(d + setup.backoff_us + redo);
                let e = saving.entry(q.op_id()).or_default();
                *e = (*e).max(s);
            }
            _ if !q.is_error() => hist.record(Duration::from_micros(q.total_us())),
            _ => {}
        }
    }
    let deadline_us = setup.params.deadline(&hist).map(|d| d.as_micros() as u64);
    let before = op_quantile_ms(
        affected.iter().map(|o| (o.latency_us(), weight(o.op_id()))),
        quantile,
    );
    let after = op_quantile_ms(
        affected.iter().map(|o| {
            (
                o.latency_us()
                    .saturating_sub(saving.get(&o.op_id()).copied().unwrap_or(0)),
                weight(o.op_id()),
            )
        }),
        quantile,
    );
    let ops_w: f64 = affected.iter().map(|o| weight(o.op_id())).sum();
    let d_ms = deadline_us.map_or(0, |d| d / 1000);
    let api_label = api.label();
    Some(TailCutReplay {
        prediction: Prediction {
            kind: "tail_cut".into(),
            setting: format!("tail_cut (deadline {d_ms} ms)"),
            metric: format!(
                "p{}_ms of operations issuing {api_label}",
                (quantile * 1e5).round() / 1e3
            ),
            current: before,
            predicted: after,
            predicted_lo: after,
            predicted_hi: before.max(after),
            requests_per_1k_ops_delta: cut * 1000.0 / ops_w.max(1.0),
            replayed_ops_count: affected.len() as u64,
            note: format!(
                "estimate: replayed {} operations through TailCutLayer's rule (p{} of recent {api_label} latencies × {}, at least {} ms); a cut request is re-issued after the retry backoff and takes a time drawn from the requests that finished in time",
                affected.len(),
                setup.params.percentile,
                setup.params.safety_factor,
                setup.params.min_deadline.as_millis()
            ),
        },
        deadline_us,
        cut_count: cut.round() as u64,
    })
}

/// The size of each object `reads` read. A `read.full` returned the whole object, so its bytes
/// are the size (12.0: the dataset's nominal size made a small existing object's whole read a
/// range of a larger one); an object read by ranges only has the nominal size, or its largest
/// read when that is larger.
fn object_sizes<'a>(reads: impl Iterator<Item = &'a OpRow>, nominal: u64) -> HashMap<&'a str, u64> {
    let mut sizes: HashMap<&str, (Option<u64>, u64)> = HashMap::new();
    for o in reads {
        let (whole, largest) = sizes.entry(o.key()).or_default();
        if o.ok() && o.verb() == "read.full" {
            *whole = (*whole).max(Some(o.bytes()));
        }
        *largest = (*largest).max(o.bytes());
    }
    sizes
        .into_iter()
        .map(|(k, (whole, largest))| (k, whole.unwrap_or(nominal).max(largest)))
        .collect()
}

/// The cache `layers.cache` would need for the reads of `run`, or why a whole-object cache does
/// not fit them ([`Cache::fit`], [`Cache::sized_for`]). The one rule the `repeated_reads`
/// finding and `prove` share: a finding never offers a proof `prove` would refuse.
pub(crate) fn sized_cache(run: &Run) -> Result<crate::operator::Cache, String> {
    let r = &run.report;
    let obj_bytes = r.workload.dataset.object_size_bytes;
    let reads = || {
        run.ops.iter().filter(|o| {
            o.t_us() >= 0 && (o.verb().starts_with("read") || o.verb().contains("parquet"))
        })
    };
    let sizes = object_sizes(reads(), obj_bytes);
    // Per object, what `CacheLayer` fetches of it: its largest read in whole chunks.
    let mut seen: HashMap<&str, u64> = HashMap::new();
    for o in reads() {
        let got = crate::operator::build::cache_fetch_bytes(sizes[o.key()], o.bytes());
        let e = seen.entry(o.key()).or_default();
        *e = (*e).max(got);
    }
    let mut set: u64 = seen.values().sum();
    if r.run.sampled && r.sampling.kept_ratio > 0.0 && r.sampling.kept_ratio < 1.0 {
        let kept = r.sampling.kept_ratio.max(0.05);
        // The rows are a sample of the reads; every object may still be among them.
        let scaled = (set as f64 / kept).round() as u64;
        let ds_cap = r
            .workload
            .dataset
            .objects_count
            .saturating_mul(obj_bytes.max(1));
        set = if ds_cap > 0 {
            scaled.min(ds_cap).max(set)
        } else {
            scaled
        };
    }
    let largest = seen.values().copied().max().unwrap_or(obj_bytes);
    crate::operator::Cache::sized_for(set, largest)
}

/// Replay the window's read operations through an LRU cache of `capacity_bytes`, keyed by
/// object and range; a hit costs no backend request. A read of the whole object hits once the
/// object is cached whole. The rows carry no offsets, so a range read hits with the share of
/// its object the reads before it cached (each caches the chunks it touched,
/// [`crate::operator::build::cache_fetch_bytes`]): 11.1 keyed hits by object, and a range at
/// another offset of a large object counted as one. Sampled rows count for the operations
/// they stand for.
pub(crate) fn cache(run: &Run, capacity_bytes: u64) -> Option<Prediction> {
    let mut reads: Vec<&OpRow> = run
        .ops
        .iter()
        .filter(|o| o.t_us() >= 0 && o.ok() && o.verb().starts_with("read") && o.bytes() > 0)
        .collect();
    if reads.len() < 50 {
        return None;
    }
    reads.sort_by_key(|o| o.t_us());
    let w = run.op_weights();
    let weight = |id: u64| w.get(&id).copied().unwrap_or(1.0);
    let size = object_sizes(
        reads.iter().copied(),
        run.report.workload.dataset.object_size_bytes,
    );
    // A fixed seed: the same trace always gives the same estimate.
    let mut rng = Rng::new(0xcac4_e5ed);
    const SCALE: usize = 1 << 20;
    let mut lru: VecDeque<(&str, u64)> = VecDeque::new();
    let mut cached: HashMap<&str, u64> = HashMap::new();
    let mut used = 0u64;
    let (mut hits, mut saved_reqs, mut all) = (0.0f64, 0.0f64, 0.0f64);
    let mut lat_before = Vec::with_capacity(reads.len());
    let mut lat_after = Vec::with_capacity(reads.len());
    for o in &reads {
        let key = o.key();
        let wt = weight(o.op_id());
        all += wt;
        lat_before.push((o.latency_us(), wt));
        let sz = size[key];
        let have = cached.get(key).copied().unwrap_or(0);
        let hit = if o.bytes() >= sz {
            have >= sz
        } else {
            have > 0 && (rng.index(SCALE) as f64) < have as f64 / sz as f64 * SCALE as f64
        };
        if let Some(i) = lru.iter().position(|(k, _)| *k == key) {
            let e = lru.remove(i).expect("present");
            used -= e.1;
        }
        if hit {
            hits += wt;
            saved_reqs += o.requests() as f64 * wt;
            lru.push_back((key, have));
            used += have;
            lat_after.push((o.breakdown().client_us + o.breakdown().cache_us, wt));
            continue;
        }
        lat_after.push((o.latency_us(), wt));
        let want = sz.min(have + crate::operator::build::cache_fetch_bytes(sz, o.bytes()));
        if want > capacity_bytes {
            cached.remove(key);
            continue;
        }
        while used + want > capacity_bytes {
            let Some((k, b)) = lru.pop_front() else { break };
            cached.remove(k);
            used -= b;
        }
        lru.push_back((key, want));
        cached.insert(key, want);
        used += want;
    }
    if hits <= 0.0 {
        return None;
    }
    Some(Prediction {
        kind: "cache".into(),
        setting: format!("read cache of {}", crate::util::ByteSize(capacity_bytes)),
        metric: "p50_ms of read operations".into(),
        current: weighted_quantile_us_ms(&mut lat_before, 0.5),
        predicted: weighted_quantile_us_ms(&mut lat_after, 0.5),
        predicted_lo: 0.0,
        predicted_hi: 0.0,
        requests_per_1k_ops_delta: -saved_reqs * 1000.0 / all.max(1.0),
        replayed_ops_count: reads.len() as u64,
        note: format!(
            "estimate: replayed {} reads through an LRU; {} would hit (by object and range; CacheLayer caches the 1 MiB chunks a read touches)",
            reads.len(),
            crate::util::percent(hits / all.max(1.0), 0)
        ),
    }
    .bounded())
}

/// What a cache would save of the reads of a run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Reread {
    /// Requests saved per 1 000 successful reads.
    pub saved_per_1k: f64,
    /// The share of the bytes read that had been read before; `None` where the offsets are not
    /// known and the saving is an estimate ([`cache`]).
    pub bytes_ratio: Option<f64>,
}

/// What an in-memory cache of `capacity` bytes would save of the reads of `run`. An
/// application's reads are judged by the bytes each asked for, which its recording holds (and a
/// replay repeats): only a read whose every byte was read before is one the cache answers.
/// Their offsets are no draw, so the estimate for oprobe's own random ranges does not hold for
/// them (18.4 said "the same bytes are read again and again" of a backup that read each byte of
/// its packs once).
pub(crate) fn reread(run: &Run, capacity: u64) -> Option<Reread> {
    let r = &run.report;
    let replayed = (r.spec.profile.workload.replay.as_ref()).and_then(|x| x.plan());
    let recorded = (r.recorded_workload.as_ref()).and_then(|w| w.log.as_deref());
    let reads = if let Some(p) = replayed {
        p.reads()
    } else if let Some(log) = recorded {
        crate::replay::reads_of(log)
    } else if r.is_trace() {
        // No offsets: only an object read whole is known to have been read before.
        whole_reads(run)
    } else {
        return cache(run, capacity).map(|p| Reread {
            saved_per_1k: -p.requests_per_1k_ops_delta,
            bytes_ratio: None,
        });
    };
    reread_of(&reads, capacity)
}

fn whole_reads(run: &Run) -> Vec<crate::replay::Asked> {
    let mut ops: Vec<&OpRow> = (run.ops.iter())
        .filter(|o| o.t_us() >= 0 && o.ok() && o.verb().starts_with("read") && o.bytes() > 0)
        .collect();
    ops.sort_by_key(|o| o.t_us());
    let mut objects: HashMap<&str, usize> = HashMap::new();
    ops.iter()
        .map(|o| {
            let n = objects.len();
            crate::replay::Asked {
                object: *objects.entry(o.key()).or_insert(n),
                ranges: if o.verb() == "read.full" {
                    crate::replay::whole()
                } else {
                    Vec::new()
                },
                bytes: o.bytes(),
                requests: u64::from(o.requests()),
            }
        })
        .collect()
}

/// The part of `r` that `held` (sorted, apart) does not cover, in bytes; `held` then covers it.
fn take(held: &mut Vec<Range<u64>>, r: &Range<u64>) -> u64 {
    let from = held.partition_point(|h| h.end < r.start);
    let to = held.partition_point(|h| h.start <= r.end);
    let (mut all, mut covered) = (r.clone(), 0);
    for h in &held[from..to] {
        covered += h.end.min(r.end) - h.start.max(r.start);
        all = all.start.min(h.start)..all.end.max(h.end);
    }
    held.splice(from..to, [all]);
    (r.end - r.start) - covered
}

fn reread_of(reads: &[crate::replay::Asked], capacity: u64) -> Option<Reread> {
    if reads.len() < 50 {
        return None;
    }
    #[derive(Default)]
    struct Held {
        ranges: Vec<Range<u64>>,
        bytes: u64,
        used_at: usize,
    }
    let mut held: HashMap<usize, Held> = HashMap::new();
    // By when each object was last read: the first is the next to go.
    let mut order: BTreeMap<usize, usize> = BTreeMap::new();
    let (mut used, mut saved, mut again, mut all) = (0u64, 0u64, 0u64, 0u64);
    for (i, r) in reads.iter().enumerate() {
        all += r.bytes;
        if r.ranges.is_empty() {
            continue;
        }
        let h = held.entry(r.object).or_default();
        let asked: u64 = r
            .ranges
            .iter()
            .map(|x| x.end - x.start)
            .fold(0, u64::saturating_add);
        let new = (r.ranges.iter())
            .map(|x| take(&mut h.ranges, x))
            .fold(0, u64::saturating_add);
        // A range that is open at its end (a whole object) is as long as what it returned.
        let new = if asked > r.bytes && new > 0 {
            r.bytes
        } else {
            new
        };
        if new == 0 {
            saved += r.requests;
        }
        again += r.bytes.saturating_sub(new);
        order.remove(&h.used_at);
        h.used_at = i + 1;
        order.insert(i + 1, r.object);
        h.bytes += new;
        used += new;
        while used > capacity {
            let Some((_, k)) = order.pop_first() else {
                break;
            };
            used -= held.remove(&k).map_or(0, |h| h.bytes);
        }
    }
    Some(Reread {
        saved_per_1k: saved as f64 * 1000.0 / reads.len() as f64,
        bytes_ratio: Some(again as f64 / all.max(1) as f64),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::analysis::outliers::test_req;
    use std::borrow::Cow;
    use std::collections::HashSet;

    pub(crate) fn op(op_id: u64, t_us: i64, latency_us: u64) -> OpRow {
        OpRow {
            op_id,
            verb: Cow::Borrowed("read.range"),
            key: format!("k{}", op_id % 10),
            t_us,
            latency_us,
            bytes: 1024,
            ok: true,
            error_code: None,
            error: None,
            throttled: false,
            attempts: 1,
            breakdown: crate::model::OpBreakdownUs {
                backend_us: latency_us,
                ..Default::default()
            },
            requests: 1,
            await_tree: None,
            weight: 1.0,
            label: None,
        }
    }

    /// 1 000 single-request reads at ~10 ms, 2.5 % stragglers at 830 ms.
    pub(crate) fn straggler_run() -> Run {
        let mut ops = Vec::new();
        let mut reqs = Vec::new();
        for i in 0..1000u64 {
            let slow = i % 40 == 7;
            let lat = if slow { 840_000 } else { 9_000 + (i % 5) * 500 };
            ops.push(op(i + 1, i as i64 * 5000, lat));
            let mut r = test_req(i as i64 * 5000, lat);
            r.op_id = i + 1;
            reqs.push(r);
        }
        let mut report: crate::model::Report =
            serde_json::from_value(crate::analysis::findings::tests::empty_report_json()).unwrap();
        report.summary.ops = 1000;
        report.summary.ops_per_s = 200.0;
        report.spec.profile.workload.concurrency = 2;
        report.spec.profile.operator.layers.retry = Some(crate::operator::Retry {
            min_delay: crate::util::HumanDuration(std::time::Duration::from_millis(50)),
            jitter: true,
            ..Default::default()
        });
        Run {
            report,
            ops,
            reqs,
            units: Vec::new(),
        }
    }

    #[test]
    fn tail_cut_replay_follows_the_layer() {
        let run = straggler_run();
        let setup = TailCutSetup::of(&run.report).unwrap();
        // 2.5 % stragglers: the deadline sits at the 50 ms floor, from the layer's first 32
        // samples (OpenDAL 0.59's layer ignored its first 10 s, and cut nothing in this 5 s run).
        let t = tail_cut(&run, crate::trace::Api::GetObject, &setup, 0.99).unwrap();
        assert_eq!(t.deadline_us, Some(50_000));
        let p = &t.prediction;
        assert!(p.current > 800.0, "{p:?}");
        // Cut at 50 ms, re-issued after a 75 ms backoff: ~135 ms instead of 840 ms.
        assert!(p.predicted < 200.0, "{p:?}");
        assert!(p.predicted_lo <= p.predicted && p.predicted <= p.predicted_hi);
        assert!((20.0..30.0).contains(&p.requests_per_1k_ops_delta), "{p:?}");
        assert!(t.cut_count >= 20, "{t:?}");
        // Without retries a cut request would fail: no estimate.
        let mut r = run.report.clone();
        r.spec.profile.operator.layers.retry = None;
        assert!(TailCutSetup::of(&r).is_none());
    }

    #[test]
    fn tail_cut_cannot_cut_stragglers_that_set_the_p95() {
        let mut run = straggler_run();
        for (i, q) in run.reqs.iter_mut().enumerate() {
            if i % 10 == 3 {
                q.total_us = 840_000;
                q.ttfb_us = 839_990;
            }
        }
        let setup = TailCutSetup::of(&run.report).unwrap();
        let t = tail_cut(&run, crate::trace::Api::GetObject, &setup, 0.99).unwrap();
        assert!(t.deadline_us.unwrap() > 840_000, "{t:?}");
        assert!(t.cut_count < 10, "{t:?}");
    }

    /// 11.2: the warm-up's rows are not the window's: neither replay reads them.
    #[test]
    fn the_replays_leave_out_the_warm_up() {
        let mut run = straggler_run();
        for o in &mut run.ops {
            o.t_us -= 10_000_000;
        }
        for q in &mut run.reqs {
            q.t_us -= 10_000_000;
        }
        let setup = TailCutSetup::of(&run.report).unwrap();
        assert_eq!(
            tail_cut(&run, crate::trace::Api::GetObject, &setup, 0.99),
            None
        );
        assert_eq!(cache(&run, 1 << 20), None);
    }

    /// 11.2: the p99 a tail cut is replayed against counts each sampled row for the
    /// operations it stands for, as the finding's own p99 does.
    #[test]
    fn the_tail_cut_replay_weighs_sampled_rows() {
        let mut run = straggler_run();
        // Five stragglers in 1 000 operations: the p99 is a fast operation's.
        let slow = |id: u64| (id - 1) % 200 == 7;
        for o in &mut run.ops {
            if !slow(o.op_id) {
                o.latency_us = o.latency_us.min(20_000);
            }
        }
        for q in &mut run.reqs {
            if !slow(q.op_id) {
                q.total_us = q.total_us.min(20_000);
                q.ttfb_us = q.total_us - 10;
            }
        }
        // A sample that kept every straggler and one fast operation in ten.
        run.ops.retain(|o| slow(o.op_id) || o.op_id % 10 == 0);
        for o in &mut run.ops {
            if !slow(o.op_id) {
                o.weight = 10.0;
            }
        }
        let ids: HashSet<u64> = run.ops.iter().map(|o| o.op_id).collect();
        run.reqs.retain(|q| ids.contains(&q.op_id));
        let setup = TailCutSetup::of(&run.report).unwrap();
        let t = tail_cut(&run, crate::trace::Api::GetObject, &setup, 0.99).unwrap();
        assert!(t.prediction.current < 50.0, "{t:?}");
    }

    /// 11.2: a range read of a large object hits only what the reads before it cached of
    /// that object, not the whole object (the rows carry no offsets: the replay hits a range
    /// with the share of its object already cached).
    #[test]
    fn ranged_reads_at_other_offsets_are_not_hits() {
        let mut run = straggler_run();
        run.report.workload.dataset.object_size_bytes = 1 << 30;
        for o in &mut run.ops {
            o.bytes = 64 << 10;
        }
        // Ten objects of 1 GiB, 1 000 reads of 64 KiB: each caches the 2 MiB it touched, so
        // after 100 reads an object is a fifth cached (11.2: 990 of 1 000 were hits).
        let c = cache(&run, 1 << 30);
        assert!(
            c.as_ref()
                .is_none_or(|c| c.requests_per_1k_ops_delta > -150.0),
            "{c:?}"
        );
        // The whole object read again and again hits.
        run.report.workload.dataset.object_size_bytes = 64 << 10;
        let c = cache(&run, 1 << 30).unwrap();
        assert!(c.requests_per_1k_ops_delta < -900.0, "{c:?}");
    }

    /// 18.4: a restore that read each byte of its packs once was told that "the same bytes are
    /// read again and again".
    #[test]
    fn only_bytes_read_before_are_read_again() {
        let ask = |object, range: Range<u64>| crate::replay::Asked {
            object,
            bytes: (range.end - range.start).min(1000),
            ranges: std::iter::once(range).collect(),
            requests: 1,
        };
        // Ten objects, each read from its start to its end in ranges, out of order.
        let once: Vec<_> = (0..100u64)
            .map(|i| {
                let at = (i * 7 % 10) * 100;
                ask((i / 10) as usize, at..at + 100)
            })
            .collect();
        let r = reread_of(&once, 1 << 20).unwrap();
        assert_eq!((r.saved_per_1k, r.bytes_ratio), (0.0, Some(0.0)));
        // Read once more, in other cuts: every byte was read before.
        let mut twice = once.clone();
        twice.extend((0..20u64).map(|i| ask((i / 2) as usize, i % 2 * 500..i % 2 * 500 + 500)));
        let r = reread_of(&twice, 1 << 20).unwrap();
        assert!(
            (r.saved_per_1k - 20.0 * 1000.0 / 120.0).abs() < 1e-9,
            "{r:?}"
        );
        assert_eq!(r.bytes_ratio, Some(0.5));
        // … unless the cache is too small to hold them until then.
        assert_eq!(reread_of(&twice, 3000).unwrap().saved_per_1k, 0.0);
        // A whole object again, and a range partly new.
        let mut whole: Vec<_> = (0..60).map(|i| ask(i % 2, 0..u64::MAX)).collect();
        assert!(reread_of(&whole, 1 << 20).unwrap().saved_per_1k > 950.0);
        whole.truncate(50);
        whole.push(ask(7, 0..100));
        whole.push(ask(7, 50..150));
        let r = reread_of(&whole, 1 << 20).unwrap();
        assert!(
            (r.saved_per_1k - 48.0 * 1000.0 / 52.0).abs() < 1e-9,
            "{r:?}"
        );
    }

    #[test]
    fn cache_estimates() {
        let run = straggler_run();
        // Ten keys of 1 KiB: everything after the first touch hits.
        let c = cache(&run, 1 << 20).unwrap();
        assert!(c.requests_per_1k_ops_delta < -900.0, "{c:?}");
    }
}
