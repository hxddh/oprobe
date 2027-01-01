//! Findings (design v6 §3 "Explain", §8 "Findings → remedies"): each names a cause, shows the
//! evidence (the requests themselves) and names **one** OpenDAL remedy as an `OperatorSpec`
//! path. A finding carries no sizing number: one run varies no load, so it cannot size a
//! change (T1, T2); `oprobe prove RUN CODE` sizes and tests the remedy.
//!
//! | code | remedy path |
//! |---|---|
//! | `throttling` | `layers.concurrent_limit.http` (sized) + `layers.retry.jitter`: the service rejects (429/503) above a number of requests in flight. When it queues them without a rejection, the cap is advice, not a layer to prove |
//! | `rate_limit` | `layers.concurrent_limit.http` (sized from rate × latency) |
//! | `key_limit` | the workload's key layout (advice, not a layer) |
//! | `bandwidth_cap` | `layers.throttle.bandwidth` on a capped uplink (writes); on a capped downlink not a layer, whatever else the workload does |
//! | `tail_stragglers` | `layers.tail_cut` |
//! | `hung_requests` | `layers.timeout.io` |
//! | `small_ranges` | `read.gap` / `read.concurrent` |
//! | `slow_multipart` | `write.concurrent` (with `write.chunk`) |
//! | `repeated_reads` | `layers.cache` |
//! | `serial_reads` | the application's own code: send the reads that need not wait at once (not a layer) |
//! | `metadata_cost` | `list.limit`; a stat before each read is the application's (not a layer) |
//! | `cold_connections` | `http.keep_alive` / `http.version` |
//! | `client_bound` | none (reported) |
//!
//! Plus `errors` (failures that are not throttling: `layers.retry.min_delay` (sized) +
//! `layers.retry.jitter` when retries recovered the failures; `layers.throttle.burst`, named
//! as a setting to correct, for writes the client's own ThrottleLayer refused; else not a
//! layer) and `invalid_run` (the run cannot be judged). One finding per code, most severe
//! first.

use std::collections::{BTreeMap, HashMap};

use super::capacity::{self, Confidence};
use super::diagnosis::Severity;
use super::hypothesis::{Direction, Hypothesis, HypothesisKind};
use super::limits::TtfbGrowth;
use super::outliers::Stage;
use super::simulate::{self, TailCutSetup};
use super::stats::weighted_quantile_us_ms;
use crate::model::{Evidence, Finding, Remedy, Report, ReqRow, Run, TimeWindow};
use crate::util::fmt_ms;

/// Every finding code (canonical, `snake_case`); [`super::catalog`] documents exactly these.
pub const CODES: &[&str] = &[
    "throttling",
    "rate_limit",
    "key_limit",
    "bandwidth_cap",
    "tail_stragglers",
    "hung_requests",
    "small_ranges",
    "slow_multipart",
    "metadata_cost",
    "repeated_reads",
    "serial_reads",
    "cold_connections",
    "client_bound",
    "errors",
    "invalid_run",
];

/// Codes that still hold on a run that cannot be judged on performance: failures and the
/// service's limits (T10: throttle-driven failures are throttling, never hidden).
const VALID_ON_BROKEN_RUNS: &[&str] = &[
    "throttling",
    "rate_limit",
    "key_limit",
    "client_bound",
    // Raised here by the requests a timeout cut: failures, not timing.
    "hung_requests",
    "errors",
    "invalid_run",
];

/// The share of the effect a limit model must explain for `high` confidence (T8).
pub(crate) const HIGH_EXPLAINS_RATIO: f64 = 0.7;

/// What the remedy at `path` costs besides what it fixes, when it costs something (9.4): its
/// key (`cache`, `tail_cut` or `concurrent_chunks`, the app's `tradeoff.*` catalog entries)
/// and the note in words. `prove` measures the cost: requests per operation and bytes moved
/// per byte read.
pub(crate) fn trade_off(path: &str) -> Option<(&'static str, &'static str)> {
    if path.starts_with("layers.cache") {
        Some((
            "cache",
            "CacheLayer caches the aligned chunks a read touches: a small range read fetches its whole chunk once, and a change written by another process is seen only after the cached metadata expires (a minute)",
        ))
    } else if path.starts_with("layers.tail_cut") {
        Some((
            "tail_cut",
            "each cut request is sent again: more requests per operation, and more bytes when the cut one had started its body",
        ))
    } else if path == "read.concurrent" {
        Some((
            "concurrent_chunks",
            "each read becomes several range requests: more requests per operation",
        ))
    } else {
        None
    }
}

/// How [`remedy`] appends a trade-off note to the remedy's sentence.
pub(crate) fn with_trade_off(text: &str, note: &str) -> String {
    format!("{text}; trade-off: {note}")
}

/// The remedy of `code` (`variant` picks between the two paths of `small_ranges` and
/// `cold_connections`): the path, the OpenDAL API, whether prove sizes it, and the sentence,
/// with the remedy's trade-off when it has one (9.7: the JSON did not carry it).
pub(crate) fn remedy(code: &str, variant: Option<&str>) -> Remedy {
    let r = |path: Option<&str>, with: &[&str], opendal: &str, sized: bool, text: &str| Remedy {
        path: path.map(str::to_owned),
        with: with.iter().map(|s| (*s).to_owned()).collect(),
        opendal: opendal.to_owned(),
        sized,
        text: match path.and_then(trade_off) {
            Some((_, note)) => with_trade_off(text, note),
            None => text.to_owned(),
        },
        next: None,
    };
    match (code, variant) {
        ("throttling", Some("queueing")) => r(
            None,
            &[],
            "",
            false,
            "cap the HTTP requests in flight at what the service serves at once (`layers.concurrent_limit.http`): the requests beyond it only wait in its queue. This is advice, not a change to prove: the cap moves the wait from the service's queue to the client's and shortens no operation",
        ),
        ("throttling", _) => r(
            Some("layers.concurrent_limit.http"),
            &["layers.retry.jitter"],
            "ConcurrentLimitLayer::with_http_concurrent_limit + RetryLayer::with_jitter",
            true,
            "cap the HTTP requests in flight below the service's limit and retry with jitter",
        ),
        ("rate_limit", _) => r(
            Some("layers.concurrent_limit.http"),
            &["layers.retry.jitter"],
            "ConcurrentLimitLayer::with_http_concurrent_limit + RetryLayer::with_jitter",
            true,
            "cap the HTTP requests in flight so that requests in flight ÷ latency stays under the service's rate",
        ),
        ("key_limit", _) => r(
            None,
            &[],
            "",
            false,
            "spread the hot keys over more keys or prefixes (salting, replicas); this is the workload's key layout, not a layer",
        ),
        ("bandwidth_cap", Some("reads")) => r(
            None,
            &[],
            "",
            false,
            "no layer lifts the cap: OpenDAL's ThrottleLayer only spreads the same bytes over time. Keep the streams to what the cap carries, or raise the cap itself (a wider link, another endpoint)",
        ),
        ("bandwidth_cap", _) => r(
            Some("layers.throttle.bandwidth"),
            &[],
            "ThrottleLayer::new",
            true,
            "shape the bandwidth on the client below the shared cap instead of adding streams",
        ),
        ("tail_stragglers", Some("keys")) => r(
            None,
            &[],
            "",
            false,
            "look at what the slow objects have in common (their size, their storage class, the partition or cache they are on): a request for one of them is slow again when it is sent again, so cutting it only adds load; not a layer",
        ),
        ("tail_stragglers", _) => r(
            Some("layers.tail_cut"),
            &["layers.retry.min_delay"],
            "TailCutLayer + RetryLayer::with_min_delay",
            false,
            "re-issue requests far slower than their peers, after a short retry backoff",
        ),
        ("hung_requests", _) => r(
            Some("layers.timeout.io"),
            &["layers.retry.min_delay"],
            "TimeoutLayer::with_io_timeout + RetryLayer::with_min_delay",
            true,
            "bound every I/O call with TimeoutLayer so a hung request is retried at once instead of waited on",
        ),
        // C10 (11.1): ranges fetched one after another are the same ranges fetched at once;
        // nothing is split, so no chunk size and no trade-off of more requests.
        ("small_ranges", Some("sequential")) => Remedy {
            text: "fetch each read's ranges concurrently instead of one after another".into(),
            ..r(
                Some("read.concurrent"),
                &[],
                "read_with().concurrent()",
                true,
                "",
            )
        },
        ("small_ranges", Some("concurrent")) => r(
            Some("read.concurrent"),
            &["read.chunk"],
            "read_with().chunk().concurrent()",
            true,
            "split each large read into concurrent chunked range requests",
        ),
        ("small_ranges", _) => r(
            Some("read.gap"),
            &[],
            "reader_with().gap()",
            true,
            "coalesce nearby small ranges into fewer range requests",
        ),
        ("metadata_cost", Some("stat")) => r(
            None,
            &[],
            "",
            false,
            "skip the stat: read with a suffix range (`bytes=-N`) or a length the application already knows, one request fewer per read; this is the application's, not a layer",
        ),
        ("metadata_cost", _) => r(
            Some("list.limit"),
            &[],
            "lister_with().limit()",
            false,
            "list with the service's own page size: every page is a request",
        ),
        ("slow_multipart", Some("single_put")) => r(
            Some("write.chunk"),
            &["write.concurrent"],
            "writer_with().chunk().concurrent()",
            true,
            "split each large write into parts uploaded at once",
        ),
        ("slow_multipart", _) => r(
            Some("write.concurrent"),
            &["write.chunk"],
            "writer_with().chunk().concurrent()",
            true,
            "upload multipart parts concurrently",
        ),
        ("repeated_reads", Some("no_cache")) => r(
            None,
            &[],
            "",
            false,
            "cache these reads outside OpenDAL (on disk, or in the application): one object read is larger than the in-memory CacheLayer oprobe sizes, so this is advice, not a layer to prove",
        ),
        ("repeated_reads", Some("no_layer")) => r(
            None,
            &[],
            "",
            false,
            "cache these reads in the application, or move it to OpenDAL 0.60: CacheLayer came with it, and the OpenDAL this application is built with has none (to see what it would bring, prove a replay with `--with layers.cache.memory=SIZE`)",
        ),
        ("repeated_reads", _) => r(
            Some("layers.cache"),
            &[],
            "CacheLayer (in-memory foyer)",
            false,
            "serve re-read bytes from CacheLayer over an in-memory foyer cache",
        ),
        ("serial_reads", _) => r(
            None,
            &[],
            "",
            false,
            "where a read does not need what the one before it returned, send them at once (`reader_with().concurrent()` and `fetch` for ranges of one object, joined futures for several); this is the application's code, not a layer. Compare a trace saved before the change with one saved after it",
        ),
        ("cold_connections", Some("keep_alive")) => r(
            Some("http.keep_alive"),
            &[],
            "the HttpFetch client (keep-alive)",
            false,
            "turn keep-alive on so requests reuse their connections",
        ),
        ("cold_connections", Some("server_close")) => r(
            None,
            &[],
            "",
            false,
            "keep connections alive on the service's side: the service or a proxy in front of it closes them after each response, which no client setting holds open, so this is not a layer",
        ),
        ("cold_connections", _) => r(
            Some("http.version"),
            &[],
            "the HttpFetch client (HTTP/2)",
            false,
            "multiplex requests over fewer connections with HTTP/2",
        ),
        ("client_bound", Some("workers")) => r(
            None,
            &[],
            "",
            false,
            "none in storage: the workers, not the client's CPU, are the bound; raise the workers (`-c`) or lower `--rate`",
        ),
        ("client_bound", Some("undecided")) => r(
            None,
            &[],
            "",
            false,
            "none in storage yet: vary the load to tell the two apart (`--set shape=ramp:FROM..TO/D`), or lower `--rate` to what the run carried",
        ),
        // C8 (11.1): a lag with the CPU idle is not the client's work: 11.0 said "more cores"
        // beside "its CPU had room".
        ("client_bound", Some("lag")) => r(
            None,
            &[],
            "",
            false,
            "none in storage: something beside the run held the client's threads (another process, or a blocking call on its runtime); rerun on a quieter machine before reading the timing",
        ),
        ("client_bound", _) => r(
            None,
            &[],
            "",
            false,
            "none in storage: the client process is the limit (more cores, less per-operation work)",
        ),
        ("errors", Some("retried")) => r(
            Some("layers.retry.min_delay"),
            &["layers.retry.jitter"],
            "RetryLayer::with_min_delay + RetryLayer::with_jitter",
            true,
            "retry transient failures after a short first backoff, with jitter: they do not follow the load, so a long backoff only adds latency",
        ),
        // An outage outlasts a short backoff: the attempts are spent before it ends.
        ("errors", Some("outage")) => r(
            None,
            &[],
            "",
            false,
            "keep a retry backoff that outlasts the outages: these failures came together in time, and a shorter first backoff would spend its attempts before the service is back, so operations that now succeed would fail (advice, not a change to prove)",
        ),
        ("errors", Some("unlinked")) => r(
            None,
            &[],
            "",
            false,
            "link the retries, then record the trace again: add `.with_notify(handle.retry_notify())` to the application's RetryLayer",
        ),
        ("errors", Some("not_found")) => r(
            None,
            &[],
            "",
            false,
            "check the keys the application asks for and what writes and deletes them: the service answered that the objects do not exist, which no layer changes",
        ),
        ("errors", Some("timeout_io")) => r(
            Some("layers.timeout.io"),
            &[],
            "TimeoutLayer::with_io_timeout",
            true,
            "raise the I/O timeout above what the service takes to answer: a request cut at the timeout fails or is sent again instead of finishing",
        ),
        ("errors", Some("timeout_op")) => r(
            Some("layers.timeout.op"),
            &[],
            "TimeoutLayer::with_timeout",
            true,
            "raise the operation timeout above what an operation takes: one cut at the timeout fails instead of finishing",
        ),
        ("errors", Some("no_retry")) => r(
            Some("layers.retry"),
            &[],
            "RetryLayer",
            false,
            "retry transient failures with OpenDAL's RetryLayer: a server error or a lost connection usually succeeds when sent again",
        ),
        ("errors", Some("exhausted")) => r(
            Some("layers.retry.max_times"),
            &[],
            "RetryLayer::with_max_times",
            true,
            "allow more retry attempts: these transient failures ran out of them",
        ),
        ("errors", Some("burst")) => r(
            None,
            &[],
            "",
            false,
            "raise `layers.throttle.burst` to at least the largest write: OpenDAL's ThrottleLayer refuses a larger one before it sends a byte (a setting to correct, not a change to prove)",
        ),
        ("errors", _) => r(
            None,
            &[],
            "",
            false,
            "fix the failing requests (credentials, permissions, endpoint, service health)",
        ),
        _ => r(
            None,
            &[],
            "",
            false,
            "fix what makes the run invalid, then profile again",
        ),
    }
}

/// Evidence values; every key carries its unit like a report field.
fn values(kv: &[(&str, f64)]) -> BTreeMap<String, f64> {
    for (k, v) in kv {
        debug_assert!(
            crate::model::has_unit(k),
            "evidence value `{k}` has no unit suffix"
        );
        debug_assert!(
            !k.ends_with("_count") || v.fract() == 0.0,
            "evidence count `{k}` = {v} is not a whole number"
        );
    }
    kv.iter()
        .filter(|(_, v)| v.is_finite())
        .map(|(k, v)| ((*k).to_owned(), *v))
        .collect()
}

/// Up to 3 time windows (merged seconds) where `pred` holds for a request.
fn windows_where(reqs: &[ReqRow], pred: impl Fn(&ReqRow) -> bool) -> Vec<TimeWindow> {
    let mut secs: Vec<i64> = reqs
        .iter()
        .filter(|q| q.t_us() >= 0 && pred(q))
        .map(|q| q.t_us() / 1_000_000)
        .collect();
    secs.sort_unstable();
    secs.dedup();
    let mut out: Vec<TimeWindow> = Vec::new();
    for s in secs {
        match out.last_mut() {
            Some(w) if w.to_s as i64 == s => w.to_s = (s + 1) as f64,
            _ => out.push(TimeWindow {
                from_s: s as f64,
                to_s: (s + 1) as f64,
            }),
        }
    }
    out.sort_by(|a, b| (b.to_s - b.from_s).total_cmp(&(a.to_s - a.from_s)));
    out.truncate(3);
    out.sort_by(|a, b| a.from_s.total_cmp(&b.from_s));
    out
}

/// The slowest of `ids` (at most 5, slowest first).
fn slowest_ops(run: &Run, ids: impl IntoIterator<Item = u64>) -> Vec<u64> {
    let lat: HashMap<u64, u64> = run
        .ops
        .iter()
        .map(|o| (o.op_id(), o.latency_us()))
        .collect();
    let mut v: Vec<(u64, u64)> = ids
        .into_iter()
        .filter(|id| *id != 0)
        .map(|id| (id, lat.get(&id).copied().unwrap_or(0)))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.dedup_by_key(|x| x.0);
    v.into_iter().take(5).map(|x| x.0).collect()
}

/// Where the time of the slowest operations went (T4): the real split of the slowest 1 % of
/// operations (at least 5), as `(stage, share 0–1)` sorted by share. Stages: `queue`,
/// `connect`, `send`, `ttfb`, `body`, `backoff`, `client`.
///
/// It is the split of each operation's own wall time, as the run's stage shares are: the
/// operation's breakdown gives its queue time (waiting for a permit, a connection or an
/// open-loop slot), its retry backoff and its client time, and its time on the network is
/// divided between the request stages in proportion to what its requests spent in each. 9.2
/// summed the request rows instead, which have no row for an operation that waited before its
/// first request: a run whose time was 97 % queue printed "slowest 1 %: server 99 %".
pub(crate) fn tail_split(run: &Run) -> Vec<(&'static str, f64)> {
    tail_split_of(run, run.ops.iter().filter(|o| o.t_us() >= 0).collect())
}

/// [`tail_split`] of `ops`, operations of `run` (a time range's, 9.9 O1).
pub(crate) fn tail_split_of(
    run: &Run,
    mut ops: Vec<&crate::model::OpRow>,
) -> Vec<(&'static str, f64)> {
    if ops.is_empty() {
        return Vec::new();
    }
    // The slowest 1 % (at least 5): selected, not sorted (a big run's sort was most of this).
    let n = (ops.len() / 100).max(5).min(ops.len());
    let slowest = |o: &&crate::model::OpRow| (std::cmp::Reverse(o.latency_us()), o.op_id());
    if n < ops.len() {
        ops.select_nth_unstable_by_key(n - 1, slowest);
    }
    let slow: crate::util::IdMap<&crate::model::OpRow> =
        ops[..n].iter().map(|o| (o.op_id(), *o)).collect();
    // The stages a request is on the network in (the wait before it and the consumer's stall
    // after it are the operation's queue and client time).
    const NETWORK: [Stage; 4] = [Stage::Connect, Stage::Send, Stage::Ttfb, Stage::Body];
    let mut network: crate::util::IdMap<[f64; 4]> = Default::default();
    for q in run.reqs.iter().filter(|q| slow.contains_key(&q.op_id())) {
        let e = network.entry(q.op_id()).or_default();
        for (sum, stage) in e.iter_mut().zip(NETWORK) {
            *sum += stage.us(q) as f64;
        }
    }
    let mut t: BTreeMap<&'static str, f64> = NETWORK.iter().map(|s| (s.name(), 0.0)).collect();
    for o in slow.values() {
        let b = o.breakdown();
        *t.entry(Stage::Queue.name()).or_default() += b.queue_us as f64;
        *t.entry("backoff").or_default() += b.retry_us as f64;
        *t.entry("client").or_default() += (b.client_us + b.cache_us) as f64;
        let stages = network.get(&o.op_id()).copied().unwrap_or_default();
        let on_network: f64 = stages.iter().sum();
        if on_network > 0.0 {
            for (sum, stage) in stages.iter().zip(NETWORK) {
                *t.entry(stage.name()).or_default() += b.backend_us as f64 * sum / on_network;
            }
        } else {
            // No request row says where the backend time went: it is the service's.
            *t.entry(Stage::Ttfb.name()).or_default() += b.backend_us as f64;
        }
    }
    let total: f64 = t.values().sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let mut v: Vec<(&'static str, f64)> = t.into_iter().map(|(k, x)| (k, x / total)).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    v
}

struct Ctx<'a> {
    run: &'a Run,
    r: &'a Report,
    network: bool,
}

impl Ctx<'_> {
    fn spec(&self) -> &crate::operator::OperatorSpec {
        &self.r.spec.profile.operator
    }

    /// Requests in the measurement window.
    fn reqs(&self) -> impl Iterator<Item = &ReqRow> {
        self.run.reqs.iter().filter(|q| q.t_us() >= 0)
    }

    /// What `excess_us` of each request costs, as a share (0–1) of the operations' time
    /// ([`COST_KEY`]): the requests share it with the retry backoff between them.
    fn cost(&self, excess_us: impl Fn(&ReqRow) -> f64) -> f64 {
        let w = self.run.op_weights();
        let (mut cost, mut total) = (0.0, 0.0);
        for q in self.reqs() {
            let weight = w.get(&q.op_id()).copied().unwrap_or(1.0);
            total += weight * q.total_us() as f64;
            cost += weight * excess_us(q).clamp(0.0, q.total_us() as f64);
        }
        let sent = 1.0 - self.r.stages.shares.retry_ratio.clamp(0.0, 1.0);
        if total > 0.0 {
            cost / total * sent
        } else {
            0.0
        }
    }

    fn reads(&self) -> bool {
        self.r
            .workload
            .mix
            .iter()
            .any(|m| m.weight > 0 && (m.op.contains("read") || m.op.contains("parquet")))
    }
}

/// The confidence of a limit model (T8): `high` only when it explains most of the effect
/// (≥ [`HIGH_EXPLAINS_RATIO`]) and the same model is selected on both halves of the window;
/// otherwise at most `medium` (or `low` when it explains less than half).
fn limit_confidence(c: &Ctx, h: &Hypothesis) -> Confidence {
    let mut conf = h.confidence;
    // Compared as printed (whole percent): a ratio a rounding error away from a threshold
    // never flips the confidence between runs of the same rows (U9).
    let explains = (h.explains_ratio * 100.0).round() / 100.0;
    if explains < 0.5 {
        conf = conf.min(Confidence::Low);
    } else if explains < HIGH_EXPLAINS_RATIO {
        conf = conf.min(Confidence::Medium);
    }
    if conf == Confidence::High && !halves_agree(c, h.kind) {
        conf = Confidence::Medium;
    }
    conf
}

/// The limit model selected on each half of the window is `kind` (repeats within one run).
fn halves_agree(c: &Ctx, kind: HypothesisKind) -> bool {
    let w = c.r.run.window_s;
    if w <= 0.0 {
        return false;
    }
    let half = (w * 0.5 * 1e6) as i64;
    let end = (w * 1e6).ceil() as i64;
    let inputs = capacity::FitInputs::of(&c.r.self_stats);
    [(0, half), (half, end)].iter().all(|(a, b)| {
        let hs = capacity::fit(
            &c.run.reqs,
            &c.run.ops,
            capacity::Window {
                from_us: *a,
                to_us: *b,
            },
            &inputs,
        );
        super::hypothesis::selected(&hs).is_some_and(|s| same_finding(s.kind, kind))
    })
}

/// Whether two limit models raise the same finding: a rate that changes once (`TimeVarying`)
/// lies in one half of the window, where the other half sees one rate (`RateLimit`), and both
/// are `rate_limit` (9.10 A2: such a limit could never be High).
fn same_finding(a: HypothesisKind, b: HypothesisKind) -> bool {
    use HypothesisKind::{RateLimit, TimeVarying};
    a == b || matches!((a, b), (RateLimit, TimeVarying) | (TimeVarying, RateLimit))
}

/// Client CPU busy share of its cores ([`crate::engine::selfobs::cpu_busy_ratio`]).
pub(crate) fn client_busy_ratio(r: &Report) -> f64 {
    r.self_stats.cpu_busy_ratio()
}

/// Operations that failed as `rate_limited` in a run where the service throttled nothing.
/// No 429/503 came back, so the refusal was the client's own: OpenDAL's `ThrottleLayer`
/// fails a write larger than `layers.throttle.burst` with that kind before it sends a byte.
/// These are failures like any other, not throttling (9.2 dropped them from both, and a run
/// in which every write failed had no finding at all).
pub(crate) fn refused_by_client(r: &Report) -> u64 {
    if r.resilience.throttled_responses > 0 {
        return 0;
    }
    rate_limited_failures(r)
}

fn rate_limited_failures(r: &Report) -> u64 {
    r.resilience
        .error_classes
        .get("rate_limited")
        .copied()
        .unwrap_or(0)
}

/// Operations that failed when their retries ran out against the service's throttling.
pub(crate) fn throttled_out_of_retries(r: &Report) -> u64 {
    // Whether a retry followed is not known: none is known to have run out.
    if unsettled(r) > 0 {
        return 0;
    }
    rate_limited_failures(r) - refused_by_client(r)
}

/// Failed operations that may be attempts a retry recovered
/// ([`super::diagnosis::unsettled`]).
pub(crate) fn unsettled(r: &Report) -> u64 {
    super::diagnosis::unsettled(&r.resilience, &r.spec.profile.operator)
}

/// The share of operation time (0–1) in the retry backoff that followed a throttled response
/// (429/503). The retries are split by the status of the attempt they followed: a throttled
/// response was retried unless its operation then failed out of retries. 9.3.3 charged the
/// throttling with all the backoff, the backoff after 5xx included: `lab://noisy` reported 7
/// throttled responses as 87% of operation time, the same 87% its `errors` finding claimed
/// for 16 server errors.
fn throttle_backoff_ratio(r: &Report) -> f64 {
    let retries = r.resilience.retries;
    if retries == 0 {
        return 0.0;
    }
    let after_throttle = r
        .resilience
        .throttled_responses
        .saturating_sub(throttled_out_of_retries(r))
        .min(retries);
    r.stages.shares.retry_ratio * after_throttle as f64 / retries as f64
}

/// The share of the operation time spent inside a label, of an application that labels its
/// work; `None` when nothing was done.
pub(crate) fn labelled_time_ratio(run: &Run) -> Option<f64> {
    let spent = |in_label: bool| -> f64 {
        (run.ops.iter())
            .filter(|o| o.t_us() >= 0 && (!in_label || o.label().is_some()))
            .map(|o| o.weight() * o.latency_us() as f64)
            .sum()
    };
    let all = spent(false);
    (all > 0.0).then(|| spent(true) / all)
}

/// Failed operations by error class, most common first, without those the service's
/// throttling failed, nor those a retry may have recovered.
fn failure_classes(r: &Report) -> Vec<(&str, u64)> {
    let throttling = throttled_out_of_retries(r) > 0;
    let open = unsettled(r) > 0;
    let mut v: Vec<(&str, u64)> = r
        .resilience
        .error_classes
        .iter()
        .filter(|(k, n)| !(throttling && k.as_str() == "rate_limited") && **n > 0)
        .filter(|(k, _)| !(open && super::diagnosis::may_be_retried(k, &r.resilience)))
        .map(|(k, n)| (k.as_str(), *n))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    v
}

/// Operations that failed for a reason other than the service's throttling (T10), without
/// those a retry may have recovered.
pub(crate) fn non_throttle_failures(r: &Report) -> u64 {
    r.summary
        .failed_ops
        .saturating_sub(throttled_out_of_retries(r))
        .saturating_sub(unsettled(r))
}

/// Fewer than this many failures (or under [`MIN_ERROR_SHARE`] of their population) raise no
/// `errors` finding: one 404 is not a finding.
const MIN_ERRORS: u64 = 3;
/// The smallest share of requests (or, in a production trace, of operations) whose failures
/// raise an `errors` finding.
const MIN_ERROR_SHARE: f64 = 0.001;

/// `n` failures of `of` are too few to report.
fn too_few_errors(n: u64, of: u64) -> bool {
    n < MIN_ERRORS || (n as f64) < of.max(1) as f64 * MIN_ERROR_SHARE
}

/// The requests the client's own TimeoutLayer cut, and what that says (18.2).
struct Cuts {
    /// The variant of [`remedy`]'s `errors`, its name and its length.
    variant: &'static str,
    which: &'static str,
    limit: crate::util::HumanDuration,
    /// The requests cut, whether a retry then answered or the operation failed.
    requests: u64,
    /// The timeout is far beyond what a request takes here ([`HUNG_FACTOR`] times the median
    /// of those that ended by themselves): what it cut had hung (`hung_requests`), and a
    /// longer one would only wait longer. Else the service was still answering, and the
    /// timeout is too short (`errors`).
    hung: bool,
}

/// How far from a timeout a request it cut can end: the clock starts with the call, before
/// the request does, and the cut runs when the client's thread gets to it.
const CUT_EARLY_RATIO: f64 = 0.8;
const CUT_EARLY_US: u64 = 2_000;
const CUT_LATE_RATIO: f64 = 1.5;
const CUT_LATE_US: u64 = 20_000;

/// 18.1 read the failed operations alone, so a cut request that a retry recovered had "lost
/// its connection", and one that hung for 1 s where the others take 2 ms was "still being
/// answered".
fn client_cuts(c: &Ctx) -> Option<Cuts> {
    let failed = c.r.resilience.error_classes.get("timeout").copied();
    // An application that did not declare its layers: what it dropped lasted as long as its
    // timeout.
    let assumed = || {
        failed.filter(|n| *n > 0)?;
        let mut dropped: Vec<(u64, f64)> = c
            .reqs()
            .filter(|q| q.detail().is_some_and(|d| d.aborted && !d.cut))
            .map(|q| (q.total_us(), 1.0))
            .collect();
        let ms = weighted_quantile_us_ms(&mut dropped, 0.5).round() as u64;
        let at = crate::util::HumanDuration(std::time::Duration::from_millis(ms));
        (ms > 0).then_some((at, at))
    };
    let declared = c.spec().layers.timeout.as_ref().map(|t| (t.io, t.op));
    let (io_limit, op_limit) = declared.or_else(assumed)?;
    let cut_at = |limit: std::time::Duration, q: &ReqRow| {
        let (at, took) = (limit.as_micros() as u64, q.total_us());
        took >= ((at as f64 * CUT_EARLY_RATIO) as u64).min(at.saturating_sub(CUT_EARLY_US))
            && took <= ((at as f64 * CUT_LATE_RATIO) as u64).max(at + CUT_LATE_US)
    };
    let (io, op) = (io_limit.get(), op_limit.get());
    let w = c.run.op_weights();
    let (mut by_io, mut by_op) = (0.0, 0.0);
    let mut ended: Vec<(u64, f64)> = Vec::new();
    for q in c.reqs() {
        let weight = w.get(&q.op_id()).copied().unwrap_or(1.0);
        // Given up by the client: a lost connection or an error answer is not a cut.
        if !q.detail().is_some_and(|d| d.aborted && !d.cut) {
            ended.push((q.total_us(), weight));
        } else if cut_at(io, q) {
            by_io += weight;
        } else if cut_at(op, q) {
            by_op += weight;
        }
    }
    let requests = ((by_io + by_op).round() as u64).max(failed.unwrap_or(0));
    if requests == 0 {
        return None;
    }
    let (variant, which, limit) = if by_io > by_op || (by_io == by_op && io <= op) {
        ("timeout_io", "I/O", io_limit)
    } else {
        ("timeout_op", "operation", op_limit)
    };
    let median_ms = weighted_quantile_us_ms(&mut ended, 0.5);
    Some(Cuts {
        variant,
        which,
        limit,
        requests,
        hung: ended.len() >= MIN_ENDED
            && limit.get().as_secs_f64() * 1000.0 >= median_ms * HUNG_FACTOR,
    })
}

/// The fewest requests whose median says what a request takes.
const MIN_ENDED: usize = 20;

/// The failures of a trace that did not link its retries which a retry may have recovered
/// ([`unsettled`]).
struct Unlinked {
    count: u64,
    /// `server_error ×12, network ×3`.
    classes: String,
}

/// Without the throttled ones, unless their throttling is reported as errors (`random`), and
/// the timeouts of requests that `hung`: each is another finding's.
fn unlinked_attempts(r: &Report, random: bool, hung: bool) -> Unlinked {
    let mut classes: Vec<(&str, u64)> = (r.resilience.error_classes.iter())
        .filter(|(k, n)| {
            **n > 0
                && unsettled(r) > 0
                && super::diagnosis::may_be_retried(k, &r.resilience)
                && !(k.as_str() == "rate_limited" && !random)
                && !(k.as_str() == "timeout" && hung)
        })
        .map(|(k, n)| (k.as_str(), *n))
        .collect();
    classes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    Unlinked {
        count: classes.iter().map(|c| c.1).sum(),
        classes: (classes.iter())
            .map(|(k, n)| format!("{k} ×{n}"))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// `errors` of a trace that shows failed attempts and not what became of them.
fn unlinked_errors(c: &Ctx, open: &Unlinked) -> Finding {
    let ops = c.r.summary.ops;
    let ratio = open.count as f64 / ops.max(1) as f64;
    Finding {
        code: "errors".into(),
        severity: Severity::Warning,
        confidence: Confidence::Medium,
        cause: format!(
            "{:.2}% of attempts failed, and this trace cannot tell whether a retry recovered them: its retries are not linked.",
            ratio * 100.0
        ),
        evidence: Evidence {
            text: format!(
                "{} of {ops} attempts failed ({}); each attempt of a retried call is recorded as an operation of its own",
                open.count, open.classes
            ),
            values: values(&[
                ("failed_attempts_count", open.count as f64),
                ("failed_attempt_ratio", ratio),
                (
                    COST_KEY,
                    c.cost(|q| {
                        if q.is_error() && q.status() != 404 {
                            q.total_us() as f64
                        } else {
                            0.0
                        }
                    }),
                ),
            ]),
            op_ids: slowest_ops(
                c.run,
                c.run.ops.iter().filter(|o| !o.ok()).map(|o| o.op_id()),
            ),
            windows: windows_where(&c.run.reqs, |q| q.is_error() && q.status() != 404),
        },
        remedy: remedy("errors", Some("unlinked")),
    }
}

/// How much likelier than any other request the one after a failure is to fail, for the
/// failures to have come together: at least half the time, and this far above their share.
const TOGETHER_RATIO: f64 = 0.5;
const TOGETHER_ABOVE: f64 = 0.4;
/// The fewest failures that say so.
const MIN_TOGETHER: usize = 5;

/// Whether the requests that `failed` came together in time (the service was away for a
/// while), not one here and one there. Read off the order the requests were sent in: of a
/// failure's successor, a request of another operation, on another connection or sent after the
/// failure (one connection that breaks fails what is on it at one instant).
fn came_together(c: &Ctx, failed: impl Fn(&ReqRow) -> bool) -> bool {
    let mut reqs: Vec<&ReqRow> = c.reqs().collect();
    reqs.sort_unstable_by_key(|q| q.t_us());
    let total = reqs.iter().filter(|q| failed(q)).count();
    let (mut followed, mut by_failure) = (0usize, 0usize);
    for (i, q) in reqs.iter().enumerate().filter(|(_, q)| failed(q)) {
        let end = q.t_us() + q.total_us() as i64;
        let next = reqs[i + 1..]
            .iter()
            .find(|n| n.op_id() != q.op_id() && (n.conn_id() != q.conn_id() || n.t_us() >= end));
        if let Some(n) = next {
            followed += 1;
            by_failure += usize::from(failed(n));
        }
    }
    let share = total as f64 / reqs.len().max(1) as f64;
    let together = by_failure as f64 / followed.max(1) as f64;
    followed >= MIN_TOGETHER && together >= TOGETHER_RATIO && together >= share + TOGETHER_ABOVE
}

fn errors(c: &Ctx, random_throttle: bool, cuts: Option<&Cuts>) -> Option<Finding> {
    let r = c.r;
    // What a hang cost is `hung_requests`'.
    let hung = cuts.filter(|x| x.hung);
    let hung_failed = hung.map_or(0, |_| {
        r.resilience
            .error_classes
            .get("timeout")
            .copied()
            .unwrap_or(0)
    });
    let failed = non_throttle_failures(r).saturating_sub(hung_failed);
    let refused = refused_by_client(r);
    let server = r.resilience.server_errors;
    // Requests that got no response (connection resets, refused or dropped connections).
    let network = r
        .resilience
        .network_errors
        .saturating_sub(hung.map_or(0, |x| x.requests));
    // Of those, the requests a timeout too short for the service cut.
    let cut = cuts.filter(|x| !x.hung);
    let cut_requests = cut.map_or(0, |x| x.requests);
    let requests = r.connections.requests.max(1);
    let thr = r.resilience.throttled_responses;
    // Random 503s count as service errors (A5): no limit to cap.
    let random = if random_throttle { thr } else { 0 };
    let retried = server + network + random;
    // A production trace's failed operations meet the same minimum share as a run's retried
    // requests (K14): an application that stats a missing key fails one operation.
    let trace = r.run.source == crate::model::RunSource::Trace;
    let failed_counts = failed > 0 && !(trace && too_few_errors(failed, r.summary.ops));
    // Attempts that failed and may have been sent again: not known to be failures.
    let open = unlinked_attempts(r, random_throttle, hung.is_some());
    if open.count > 0 && !failed_counts {
        return (!too_few_errors(open.count, r.summary.ops)).then(|| unlinked_errors(c, &open));
    }
    if !failed_counts && too_few_errors(retried, requests) {
        return None;
    }
    let mut classes = failure_classes(r);
    classes.retain(|(k, _)| hung.is_none() || *k != "timeout");
    let by_class: Vec<String> = classes.iter().map(|(k, n)| format!("{k} ×{n}")).collect();
    // The failed operations are the transient failures the retries recovered everywhere else
    // (a 5xx, a lost connection): a few ran out of attempts. They are the same finding with
    // the same remedy; 9.2 switched to "fix credentials, permissions" for one such operation.
    let attempts = c.spec().layers.retry.as_ref().map_or(0, |x| x.max_times) as u64 + 1;
    let transient = |class: &str| match class {
        "server_error" => server + random > 0,
        "network" | "connect" => network > 0,
        "rate_limited" => random > 0,
        _ => false,
    };
    let recovered = failed == 0
        || (retried > failed.saturating_mul(attempts)
            && !classes.is_empty()
            && classes.iter().all(|(k, _)| transient(k)));
    // Most of the failures are writes the client's own ThrottleLayer refused.
    let burst = refused > 0 && refused * 2 >= failed;
    // Most of the failures are the client's own TimeoutLayer cutting requests the service was
    // still answering: the timeout is set below what the service takes (9.x said "fix
    // credentials, permissions" of a 4 ms I/O timeout against a 5 ms service), whether the
    // operations failed or sent the request again.
    let timeouts = classes
        .iter()
        .find(|(k, _)| *k == "timeout")
        .map_or(0, |(_, n)| *n);
    let cut_by = cut.filter(|_| {
        !burst
            && if failed > 0 {
                timeouts * 2 >= failed
            } else {
                cut_requests * 2 >= retried
            }
    });
    // Most failed operations are transient failures (a 5xx, a lost connection) that no retry
    // recovered: the operator has no RetryLayer, or its attempts ran out (10.0 said "fix
    // credentials, permissions" of 6 % failures behind `max_times = 0`). A reset the retries
    // gave up on is marked permanent by OpenDAL and classed `unexpected`: as many of those as
    // there were lost connections count as transient.
    let class_count = |k: &str| classes.iter().find(|(c, _)| *c == k).map_or(0, |(_, n)| *n);
    let transient_failed = class_count("server_error")
        + class_count("network")
        + class_count("connect")
        + if random > 0 {
            class_count("rate_limited")
        } else {
            0
        }
        + class_count("unexpected").min(network);
    let retry = c.spec().layers.retry.as_ref();
    // Independent failures at the requests' failure rate leave about `ops × rate^attempts`
    // operations out of attempts; many more than that keep failing however often they are sent
    // (a key the service cannot serve), and more attempts would not help them.
    let rate = retried as f64 / requests as f64;
    let expected_out = r.summary.ops as f64 * rate.powi(attempts.min(64) as i32);
    let independent = failed as f64 <= 4.0 * expected_out + MIN_ERRORS as f64;
    let exhausted = !burst
        && cut_by.is_none()
        && !recovered
        && failed > 0
        && transient_failed * 2 >= failed
        && independent;
    let mut text = if failed > 0 {
        format!("{failed} of {} operations failed", r.summary.ops)
    } else {
        "every operation succeeded after retries".to_owned()
    };
    if !by_class.is_empty() {
        text += &format!(" ({})", by_class.join(", "));
    }
    if refused > 0 {
        text += &format!(
            "; {refused} were refused as rate-limited though the service throttled nothing (no 429/503 in {requests} requests)"
        );
    }
    if server + random > 0 {
        text += &format!(
            "; {} of {requests} requests answered 5xx{}",
            server + random,
            if random_throttle {
                " — 503s that follow neither the load, the rate nor the keys"
            } else {
                ""
            }
        );
    }
    let cut_network = cut_requests.min(network);
    if let Some(x) = cut.filter(|_| cut_network > 0) {
        text += &format!(
            "; {cut_network} of {requests} requests were cut by the {} timeout ({}) before the response ended",
            x.which, x.limit
        );
    }
    if network > cut_network {
        text += &format!(
            "; {} of {requests} requests lost their connection before a response",
            network - cut_network
        );
    }
    if recovered && retried > 0 {
        // The backoff after the throttled responses is the throttling finding's, unless the
        // throttling is random and reported here.
        let own = if random_throttle {
            r.stages.shares.retry_ratio
        } else {
            r.stages.shares.retry_ratio - throttle_backoff_ratio(r)
        };
        text += &format!(
            "; {} of operation time in retry backoff",
            crate::util::percent(own, 0)
        );
    }
    if open.count > 0 {
        text += &format!(
            "; {} more attempts failed ({}), and whether a retry recovered them is not known: the trace does not link its retries",
            open.count, open.classes
        );
    }
    let missing = classes
        .iter()
        .find(|(k, _)| crate::model::normalize::is_not_found(k));
    // Most of the failures asked for objects that are not there: the service answered.
    let absent = missing.filter(|(_, n)| !burst && !exhausted && !recovered && *n * 2 >= failed);
    let is_failure =
        |q: &ReqRow| q.is_error() && q.status() != 404 && (random_throttle || !q.is_throttle());
    // The remedy of failures the retries absorb is a shorter backoff, unless they came as an
    // outage: 18.2 shortened it there, and the operations it would have outlasted failed.
    let outage = recovered && cut_by.is_none() && came_together(c, is_failure);
    if outage {
        text += "; they came together in time, not one here and one there: the service was away for a while";
    }
    let error_ratio = failed as f64 / r.summary.ops.max(1) as f64;
    let retried_ratio = retried as f64 / requests as f64;
    let cause = if burst {
        format!(
            "{:.2}% of operations failed: OpenDAL's ThrottleLayer refused {refused} writes larger than `layers.throttle.burst` (it sends none of them; the service throttled nothing).",
            error_ratio * 100.0
        )
    } else if let Some(x) = cut_by.filter(|_| failed == 0) {
        format!(
            "{:.2}% of requests were cut by the {} timeout ({}) while the service was still answering, and sent again: the time goes to the wait and the retry backoff.",
            cut_requests as f64 / requests as f64 * 100.0,
            x.which,
            x.limit
        )
    } else if failed == 0 {
        format!(
            "{:.2}% of requests failed with a server error or a lost connection and were retried: the time goes to the retry backoff.",
            retried_ratio * 100.0
        )
    } else if exhausted {
        format!(
            "{:.2}% of operations failed on transient failures (server errors, lost connections) {}.",
            error_ratio * 100.0,
            match retry {
                None => "that no RetryLayer sent again".to_owned(),
                Some(x) => format!(
                    "that ran out of the operator's {} {}",
                    x.max_times,
                    if x.max_times == 1 { "retry" } else { "retries" }
                ),
            }
        )
    } else if let Some(x) = cut_by {
        format!(
            "{:.2}% of operations failed: the {} timeout ({}) cut requests the service was still answering.",
            error_ratio * 100.0,
            x.which,
            x.limit
        )
    } else if let Some((_, n)) = absent {
        format!(
            "{:.2}% of operations failed: {n} asked for objects that do not exist.",
            error_ratio * 100.0
        )
    } else if recovered {
        format!(
            "{:.2}% of requests failed with a server error or a lost connection and were retried: the time goes to the retry backoff, and {failed} {} out of retries.",
            retried_ratio * 100.0,
            if failed == 1 {
                "operation ran"
            } else {
                "operations ran"
            }
        )
    } else {
        format!(
            "{:.2}% of operations failed for reasons other than throttling.",
            error_ratio * 100.0
        )
    };
    // Failures the retries recover are transient, and what they cost is the retry backoff
    // (OpenDAL waits 1 s first): the remedy is a shorter first backoff, with jitter, sized by
    // prove (K1). A write the client's own ThrottleLayer refuses is fixed in the operator.
    let variant = if burst {
        Some("burst")
    } else if let Some(x) = cut_by {
        Some(x.variant)
    } else if exhausted {
        Some(if retry.is_none() {
            "no_retry"
        } else {
            "exhausted"
        })
    } else if absent.is_some() {
        Some("not_found")
    } else if outage {
        Some("outage")
    } else {
        recovered.then_some("retried")
    };
    // What the failures took: their requests, and the backoff that is theirs.
    let backoff = if random_throttle {
        r.stages.shares.retry_ratio
    } else {
        r.stages.shares.retry_ratio - throttle_backoff_ratio(r)
    };
    let cost = backoff.max(0.0)
        + c.cost(|q| {
            if is_failure(q) {
                q.total_us() as f64
            } else {
                0.0
            }
        });
    Some(Finding {
        code: "errors".into(),
        severity: if error_ratio > crate::analysis::diagnosis::MAX_ERROR_RATIO {
            Severity::Critical
        } else {
            Severity::Warning
        },
        confidence: Confidence::High,
        cause,
        evidence: Evidence {
            text,
            values: values(&[
                ("failed_ops_count", failed as f64),
                ("error_ratio", error_ratio),
                ("server_errors_count", (server + random) as f64),
                ("network_errors_count", network as f64),
                (COST_KEY, cost.min(1.0)),
            ]),
            op_ids: slowest_ops(
                c.run,
                c.run.ops.iter().filter(|o| !o.ok()).map(|o| o.op_id()),
            ),
            windows: windows_where(&c.run.reqs, is_failure),
        },
        remedy: remedy("errors", variant),
    })
}

/// `throttling`, `rate_limit` or `key_limit`, by the selected limit model. `None` (and
/// `true`) when the throttling is random: reported as errors.
fn throttle_family(c: &Ctx) -> (Option<Finding>, bool) {
    let r = c.r;
    let thr = r.resilience.throttled_responses;
    if thr == 0 {
        return (None, false);
    }
    let requests = c.r.connections.requests.max(1);
    let req_ratio = thr as f64 / requests as f64;
    let sel = r.capacity.selected().cloned();
    let kind = sel.as_ref().map(|h| h.kind);
    // "Random" is a claim of its own and needs its own evidence: constant throttling
    // selected with high confidence, which takes at least 20 throttled responses. With fewer,
    // constant throttling wins on its smaller parameter count alone (macOS CI: a 1 s run
    // whose six 503s all came in its first burst was reported as `errors`, with no
    // `throttling` at all), and the 429/503 stay what they are: throttling, at low confidence.
    if kind == Some(HypothesisKind::None)
        && sel
            .as_ref()
            .is_some_and(|h| h.confidence == Confidence::High)
    {
        return (None, true);
    }
    let (code, what) = match kind {
        Some(HypothesisKind::RateLimit | HypothesisKind::TimeVarying) => (
            "rate_limit",
            "the rejections follow the request rate, not the requests in flight",
        ),
        Some(HypothesisKind::KeyLimit) => (
            "key_limit",
            "the rejections follow a few hot keys; the other keys are served",
        ),
        Some(HypothesisKind::InflightLimit) => (
            "throttling",
            "the rejections start above a number of requests in flight",
        ),
        _ => (
            "throttling",
            "no limit model explains the rejections with confidence",
        ),
    };
    let mut confidence = sel
        .as_ref()
        .map_or(Confidence::Low, |h| limit_confidence(c, h));
    if matches!(
        kind,
        None | Some(HypothesisKind::None | HypothesisKind::ClientBound)
    ) {
        confidence = Confidence::Low;
    }
    let out_of_retries = throttled_out_of_retries(r);
    let backoff_ratio = throttle_backoff_ratio(r);
    let mut text = format!(
        "{thr} throttled responses (429/503) in {requests} requests ({}); {} of operation time in retry backoff after them",
        crate::util::percent(req_ratio, 2),
        crate::util::percent(backoff_ratio, 0),
    );
    if out_of_retries > 0 {
        text += &format!("; {out_of_retries} operations failed when their retries ran out");
    }
    text += &format!("; {what}");
    if let Some(h) = sel.as_ref().filter(|h| {
        h.explains_ratio > 0.0
            && matches!(
                h.kind,
                HypothesisKind::InflightLimit
                    | HypothesisKind::RateLimit
                    | HypothesisKind::TimeVarying
                    | HypothesisKind::KeyLimit
            )
    }) {
        text += &format!(
            " (the {} explains {} of the throttled requests)",
            h.kind.label(),
            crate::util::percent(h.explains_ratio, 0)
        );
    }
    let backoff_share = backoff_ratio;
    let failed_ratio = out_of_retries as f64 / r.summary.ops.max(1) as f64;
    let mut vals = vec![
        ("throttled_responses_count", thr as f64),
        ("throttled_request_ratio", req_ratio),
        ("retry_ratio", backoff_ratio),
        ("rate_limited_failures_count", out_of_retries as f64),
        (COST_KEY, backoff_share),
    ];
    // The fitted limit is evidence (JSON), not advice: prove sizes the remedy.
    if let Some(h) = &sel {
        vals.push(("explains_ratio", h.explains_ratio));
        if let Some(n) = h.params.ceiling_inflight_count {
            vals.push(("fitted_inflight_count", n as f64));
        }
        if let Some(rps) = h.params.requests_per_s {
            vals.push(("fitted_requests_per_s", rps));
        }
        if let Some(s) = h.params.key_share_ratio {
            vals.push(("hot_key_share_ratio", s));
        }
    }
    // The cause leads with what the throttling costs (U4): time in retry backoff, then
    // operations that failed; the share of throttled requests alone understates it.
    let what = match code {
        "rate_limit" => format!(
            "the service limits the request rate and throttled {:.1}% of requests",
            req_ratio * 100.0
        ),
        "key_limit" => format!(
            "hot keys exceed a per-key limit ({:.1}% of requests throttled)",
            req_ratio * 100.0
        ),
        _ => format!(
            "the service throttled {:.1}% of requests",
            req_ratio * 100.0
        ),
    };
    let failed = match out_of_retries {
        0 => String::new(),
        1 => "; 1 operation failed when its retries ran out".to_owned(),
        n => format!("; {n} operations failed when their retries ran out"),
    };
    let open = unsettled(r) > 0;
    let cause = if open {
        let mut s = what;
        if let Some(c) = s.get_mut(..1) {
            c.make_ascii_uppercase();
        }
        format!(
            "{s} (429/503). What they cost is not known: the trace does not link its retries (add `.with_notify(handle.retry_notify())` to the RetryLayer)."
        )
    } else if backoff_ratio >= 0.005 {
        format!(
            "{} of operation time is spent in retry backoff after 429/503: {what}{failed}.",
            crate::util::percent(backoff_ratio, 0)
        )
    } else {
        let mut s = what;
        if let Some(c) = s.get_mut(..1) {
            c.make_ascii_uppercase();
        }
        if failed.is_empty() {
            format!("{s} (429/503); retries absorbed them at under 1% of operation time.")
        } else {
            format!("{s} (429/503){failed}.")
        }
    };
    let ids = c
        .run
        .ops
        .iter()
        .filter(|o| o.throttled())
        .map(|o| o.op_id());
    (
        Some(Finding {
            code: code.into(),
            severity: throttle_severity(
                failed_ratio,
                backoff_share,
                crate::analysis::diagnosis::MAX_ERROR_RATIO,
            )
            .max(if open {
                Severity::Warning
            } else {
                Severity::Info
            }),
            confidence,
            cause,
            evidence: Evidence {
                text,
                values: values(&vals),
                op_ids: slowest_ops(c.run, ids),
                windows: windows_where(&c.run.reqs, ReqRow::is_throttle),
            },
            remedy: remedy(code, None),
        }),
        false,
    )
}

/// Evidence value of the share of operation time a finding costs (retry backoff for the
/// throttle family, the stragglers' wait beyond a typical request for `tail_stragglers`): it
/// orders findings of one severity. Every finding but `client_bound` and `invalid_run`, which
/// say what the numbers are worth, has one (18.3: `errors` and the ranges had none, and came
/// last or first by chance).
pub(crate) const COST_KEY: &str = "time_cost_ratio";

/// Backoff share of operation time from which throttling is critical.
const CRITICAL_BACKOFF_RATIO: f64 = 0.5;
/// Backoff share of operation time from which throttling is worth a warning.
const WARNING_BACKOFF_RATIO: f64 = 0.05;

/// The severity of throttling by its cost, not its presence (6.3): critical when more
/// operations failed out of retries than the run allows, or when half the operation time is
/// retry backoff; a warning when some operations failed or the backoff is a noticeable share;
/// otherwise informational (a few 429/503 that retries absorbed at no cost).
pub(crate) fn throttle_severity(
    failed_ratio: f64,
    backoff_share: f64,
    max_error_ratio: f64,
) -> Severity {
    if failed_ratio > max_error_ratio || backoff_share >= CRITICAL_BACKOFF_RATIO {
        Severity::Critical
    } else if failed_ratio > 0.0 || backoff_share >= WARNING_BACKOFF_RATIO {
        Severity::Warning
    } else {
        Severity::Info
    }
}

/// The share of operation time `f` costs ([`COST_KEY`]; 0 when not estimated).
fn cost_ratio(f: &Finding) -> f64 {
    f.evidence
        .values
        .get(COST_KEY)
        .copied()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

/// Most severe first; within one severity, a client whose CPU set the pace first (it makes
/// the others' timing unreliable), then the costliest (a stable sort: findings that estimate
/// no cost keep their order). A scheduler that lagged while the CPU had room is a caveat on
/// the others' timing, not their lead (U4, 11.1): it comes last.
pub(crate) fn rank(findings: &mut [Finding]) {
    let busy = |f: &Finding| client_variant(f) == Some(None);
    let caveat = |f: &Finding| client_variant(f) == Some(Some("lag"));
    findings.sort_by(|a, b| {
        caveat(a)
            .cmp(&caveat(b))
            .then(b.severity.cmp(&a.severity))
            .then(busy(b).cmp(&busy(a)))
            .then(cost_ratio(b).total_cmp(&cost_ratio(a)))
    });
}

/// Which form of `client_bound` finding `f` is, by its remedy (`None` for other codes):
/// `Some(None)` a busy client, `Some(Some("lag"))` a lagging scheduler, `workers` or
/// `undecided` an open loop that fell behind.
fn client_variant(f: &Finding) -> Option<Option<&'static str>> {
    if f.code != "client_bound" {
        return None;
    }
    [Some("lag"), Some("workers"), Some("undecided")]
        .into_iter()
        .find(|v| remedy("client_bound", *v).text == f.remedy.text)
        .or(Some(None))
}

/// How many times the client's scheduling lag (p99) the wait in the service's queue at the
/// busiest level must be for the queueing form of `throttling`: a p99 bounds what the client's
/// own scheduling adds to nearly every request, and the wait is a mean, so twice clears it.
const QUEUE_LAG_FACTOR: f64 = 2.0;

/// `throttling` with no rejection: the selected limit model is queueing, asserted with medium
/// confidence or more — the service serves a number of requests at once and the rest wait
/// for their first byte.
///
/// It is the timing of the requests alone, so it holds only while that timing is the
/// service's:
/// - not on a client-bound run ([`derive`] asks for it only then);
/// - the wait the model puts at the busiest populated level stands clear of the client's own
///   scheduling lag (`self.sched_lag_p99_ms`), which also grows with the requests in flight.
///   Windows CI: 0.5 ms at 1 in flight and 1.1 ms at 15 on `lab://clean` fitted "7 served at
///   once" under a lag of the same size. 9.2 asked for a mean wait of 1 ms over all requests
///   instead: a positive part of noise that any service of 8 ms or more passes, and that a
///   fast store with a real queue fails.
///
/// The remedy is advice, like `key_limit`'s (K3-8): a cap on the requests in flight moves
/// the wait from the service's queue to the client's. It frees nothing the service would
/// serve, so no objective `prove` measures (goodput, p99, requests per second) can improve by
/// it, and a `next` that proves it could only come back inconclusive.
fn queueing(c: &Ctx) -> Option<Finding> {
    let h = c.r.capacity.asserted()?;
    if h.kind != HypothesisKind::Queueing || c.r.resilience.throttled_responses > 0 {
        return None;
    }
    // No rejection backs this limit: it is a finding only while the model explains at least
    // half of the wait at the busiest level.
    let confidence = limit_confidence(c, h);
    if confidence < Confidence::Medium {
        return None;
    }
    let servers = h.params.servers_count?;
    let service_ms = h.params.service_ms?;
    let window = (0, (c.r.run.window_s * 1e6).ceil() as i64);
    let q = super::limits::queue_wait(
        &c.run.reqs,
        window,
        servers,
        c.r.self_stats.sched_lag_p99_ms.map(|ms| ms * 1e3),
    )?;
    let lag_ms = c.r.self_stats.sched_lag_p99_ms.unwrap_or(0.0);
    if q.busiest_wait_ms <= QUEUE_LAG_FACTOR * lag_ms {
        return None;
    }
    // What the queue costs: the model's wait, as a share of all request time.
    let total: f64 = c.reqs().map(|q| q.total_us() as f64).sum::<f64>().max(1.0);
    let cost = (q.wait_us / total).clamp(0.0, 1.0);
    let mut text = h.evidence.first().cloned().unwrap_or_default();
    text += &format!(
        "; at {} in flight a request waits {} in the queue, against a client scheduling lag (p99) of {}; no request was rejected (429/503)",
        q.busiest_inflight_count,
        fmt_ms(q.busiest_wait_ms),
        fmt_ms(lag_ms)
    );
    let slow = (service_ms * 2000.0) as u64;
    Some(Finding {
        code: "throttling".into(),
        severity: Severity::Warning,
        confidence,
        cause: format!(
            "The service serves about {servers} requests at once and queues the rest: {} of request time waits in its queue (no request was rejected).",
            crate::util::percent(cost, 0)
        ),
        evidence: Evidence {
            text,
            values: values(&[
                ("fitted_inflight_count", servers as f64),
                ("typical_ttfb_ms", service_ms),
                (
                    "busiest_inflight_count",
                    f64::from(q.busiest_inflight_count),
                ),
                ("busiest_queue_wait_ms", q.busiest_wait_ms),
                ("sched_lag_p99_ms", lag_ms),
                ("explains_ratio", h.explains_ratio),
                (COST_KEY, cost),
            ]),
            op_ids: slowest_ops(
                c.run,
                c.reqs()
                    .filter(|q| !q.is_error() && q.ttfb_us() > slow)
                    .map(|q| q.op_id()),
            ),
            windows: Vec::new(),
        },
        remedy: remedy("throttling", Some("queueing")),
    })
}

/// `bandwidth_cap`, and the direction of the bodies that share the cap.
fn bandwidth_cap(c: &Ctx) -> Option<(Finding, Direction)> {
    let h = c.r.capacity.asserted()?;
    if h.kind != HypothesisKind::BandwidthCap {
        return None;
    }
    let bps = h.params.bytes_per_s.unwrap_or(0.0);
    // Fitted on the request bodies, the uplink is what is shared.
    let direction = h.params.direction.unwrap_or(Direction::Download);
    let upload = direction == Direction::Upload;
    // ThrottleLayer is the remedy of a capped uplink alone (K16). It paces reads too since
    // OpenDAL 0.60, by the bytes asked for, but the service sends a response as fast as the
    // cap lets it either way. On a capped downlink the cap is not a layer, whether or not the workload
    // also writes: 9.3.2 offered the throttle whenever the mix held a write, and shaping the
    // uploads does nothing for the response bodies that share the cap.
    let moving: f64 = c
        .reqs()
        .map(|q| if upload { upload_us(q) } else { q.body_us() } as f64)
        .sum();
    let total: f64 = c.reqs().map(|q| q.total_us() as f64).sum::<f64>().max(1.0);
    // A cap the requests barely wait on limits nothing: a memory copy's speed fits one too
    // (a replay beside its server: 3 % of the time was the body, "capped" at 3.6 GiB/s).
    if moving / total < 0.1 {
        return None;
    }
    // What one transfer under the cap takes: the time a saturated client's scheduling lag
    // would have to explain for the cap to be its own doing ([`basis`]).
    // Of the bodies the cap was fitted on: many small ones beside them say nothing of it.
    let transfers: Vec<f64> = c
        .reqs()
        .filter(|q| {
            let bytes = if upload { q.bytes_up() } else { q.bytes_down() };
            bytes >= super::limits::RATED_BYTES
        })
        .map(|q| if upload { upload_us(q) } else { q.body_us() } as f64)
        .filter(|us| *us > 0.0)
        .collect();
    let typical_transfer_ms = if transfers.is_empty() {
        0.0
    } else {
        super::stats::median(&transfers) / 1000.0
    };
    // The cap is the fit's (C9, 11.1): 11.0 printed the run's logical read + write rate for
    // downloads, which a mixed workload or partial reads move away from the response bytes
    // the cap limits. Without a fitted rate, the bytes moved that way over the window.
    let cap_bps = if bps > 0.0 {
        bps
    } else {
        let bytes: u64 = c
            .reqs()
            .map(|q| if upload { q.bytes_up() } else { q.bytes_down() })
            .sum();
        bytes as f64 / c.r.run.window_s.max(1e-3)
    };
    let (cause, stage, key) = if upload {
        (
            "Every upload stream shares one bandwidth cap: more streams only split it.",
            "sending the request body",
            "upload_time_ratio",
        )
    } else {
        (
            "Every response stream shares one bandwidth cap: more streams only split it.",
            "the response body",
            "body_time_ratio",
        )
    };
    let finding = Finding {
        code: "bandwidth_cap".into(),
        severity: Severity::Warning,
        confidence: limit_confidence(c, h),
        cause: cause.into(),
        evidence: Evidence {
            text: format!(
                "{} of request time is {stage}; a stream's rate falls as more run beside it, the aggregate stays flat at {:.1} MiB/s",
                crate::util::percent(moving / total, 0),
                cap_bps / (1024.0 * 1024.0)
            ),
            values: values(&[
                (key, moving / total),
                ("fitted_bytes_per_s", bps),
                ("explains_ratio", h.explains_ratio),
                ("typical_transfer_ms", typical_transfer_ms),
                (
                    COST_KEY,
                    c.cost(|q| if upload { upload_us(q) } else { q.body_us() } as f64),
                ),
            ]),
            op_ids: slowest_ops(c.run, c.reqs().map(|q| q.op_id())),
            windows: Vec::new(),
        },
        remedy: remedy("bandwidth_cap", (!upload).then_some("reads")),
    };
    Some((finding, direction))
}

/// A tail-cut setup with the re-issue backoff the remedy uses (a short retry delay), so the
/// detection does not depend on the current retry backoff (OpenDAL's default waits 1 s).
fn remedy_setup(r: &Report) -> TailCutSetup {
    let op = &r.spec.profile.operator;
    let params = op
        .layers
        .tail_cut
        .clone()
        .unwrap_or_default()
        .params(op.call_timeout());
    TailCutSetup {
        params,
        backoff_us: TAIL_CUT_REISSUE_US,
    }
}

/// The retry backoff prove pairs with `layers.tail_cut` (µs): a cut request is re-issued at
/// once, not after OpenDAL's default 1 s.
pub(crate) const TAIL_CUT_REISSUE_US: u64 = 20_000;

/// Whether request `q` spent most of its time waiting for its first byte from the server.
/// Through a transport the layer only wraps (`keep_http_transport`), connecting and sending
/// the body are part of the time to first byte: an upload there is not known to wait on the
/// server, and is neither a straggler nor a hang.
fn waits_for_first_byte(q: &ReqRow) -> bool {
    Stage::dominant(q) == Stage::Ttfb && !(q.connection_unobserved() && q.bytes_up() > 0)
}

/// The recorder counts the client's stalls from this length on (`oprobe_trace`'s `MIN_STALL`).
const UNCOUNTED_STALL_MS: f64 = 100.0;

/// The percentile that still finds the typical request when up to a quarter are stragglers.
const FREQUENT_STRAGGLERS_PERCENTILE: u8 = 75;

/// The fewest units of work whose p99 is not just the slowest of them.
const MIN_UNITS_OF_A_P99: u64 = 100;

fn tail_stragglers(c: &Ctx) -> Option<Finding> {
    let run = c.run;
    // The window's requests: the warm-up's are not the run's (11.2).
    if c.reqs().count() < 50 {
        return None;
    }
    // A configured layer is judged on what it let through (9.9 dropped the finding whenever
    // the layer was configured, V2).
    let configured = c.spec().layers.tail_cut.is_some();
    // Sampled rows over-weigh the tail (the slowest, failed and throttled operations are
    // always kept): the run's exact distribution, else the rows weighted by what they stand
    // for.
    let w = run.op_weights();
    let weight = |id: u64| w.get(&id).copied().unwrap_or(1.0);
    let s = &c.r.summary.latency;
    let (p50, p99) = if s.count > 0 && s.p50 > 0.0 {
        (s.p50, s.p99)
    } else {
        let mut lat: Vec<(u64, f64)> = run
            .ops
            .iter()
            .filter(|o| o.t_us() >= 0)
            .map(|o| (o.latency_us(), weight(o.op_id())))
            .collect();
        (
            weighted_quantile_us_ms(&mut lat, 0.5),
            weighted_quantile_us_ms(&mut lat, 0.99),
        )
    };
    // Work of many operations meets a slow one more often than an operation is one: with five in
    // a page, the slowest 0.2 % of them make the page's p99 (18.0 saw nothing at 0.3 %, and the
    // pages' p99 was 17 times their p50).
    let by_unit = (c.r.units.iter())
        .filter(|u| u.units_count >= MIN_UNITS_OF_A_P99 && u.p50_ms > 0.0)
        .filter(|u| u.p99_ms >= 3.0 * u.p50_ms && u.ops_per_unit > 1.0)
        .max_by(|a, b| (a.p99_ms / a.p50_ms).total_cmp(&(b.p99_ms / b.p50_ms)));
    let of_ops = p99 >= 3.0 * p50;
    if p50 <= 0.0 || (!of_ops && by_unit.is_none()) {
        return None;
    }
    let q = match by_unit {
        Some(u) if !of_ops => 1.0 - 0.01 / u.ops_per_unit,
        _ => 0.99,
    };
    // T4: the requests themselves must wait for the first byte; a tail of retry backoff or
    // queueing has no stragglers to cut (the replay below only counts TTFB-bound requests).
    // Every API with stragglers the tail cut would remove (largest gain first).
    let affected_with = |setup: &simulate::TailCutSetup| {
        let mut apis: Vec<crate::trace::Api> = c.reqs().map(|q| q.api()).collect();
        apis.sort_by_key(|a| a.label());
        apis.dedup();
        let mut affected: Vec<(
            f64,
            crate::trace::Api,
            Vec<&ReqRow>,
            simulate::TailCutReplay,
        )> = Vec::new();
        for api in apis {
            let Some(replay) = simulate::tail_cut(run, api, setup, q) else {
                continue;
            };
            let Some(deadline) = replay.deadline_us else {
                continue;
            };
            let over: Vec<&ReqRow> = c
                .reqs()
                .filter(|q| q.api() == api && !q.is_error() && q.total_us() > deadline)
                .collect();
            // Only those that wait for the first byte are stragglers: one stuck in its body is
            // `hung_requests`' (macOS CI: 13 of them made 26 of 13, at a typical wait).
            let slow = over.len();
            let over: Vec<&ReqRow> = over
                .into_iter()
                .filter(|q| waits_for_first_byte(q))
                .collect();
            if over.len() < 3 || over.len() * 2 < slow {
                continue;
            }
            let p = &replay.prediction;
            let gain = p.current - p.predicted;
            if p.current <= 0.0 || gain < p.current / 3.0 {
                continue;
            }
            affected.push((gain, api, over, replay));
        }
        affected
    };
    let mut setup = remedy_setup(c.r);
    let mut affected = affected_with(&setup);
    // A configured deadline above the stragglers cuts none of them: the layer's defaults show
    // what a tighter one would (9.11 A2: the configured one was replayed, and nothing found).
    let mut too_loose = false;
    if configured && affected.is_empty() {
        setup.params = crate::operator::TailCut::default().params(c.spec().call_timeout());
        affected = affected_with(&setup);
        too_loose = !affected.is_empty();
    }
    // More stragglers than the percentile leaves out are the percentile (17.0: the more there
    // were, the less was found).
    if affected.is_empty() {
        setup.params.percentile = FREQUENT_STRAGGLERS_PERCENTILE;
        affected = affected_with(&setup);
        too_loose = configured && !affected.is_empty();
    }
    if affected.is_empty() {
        return None;
    }
    affected.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.label().cmp(b.1.label())));
    // Per API: (api, stragglers, share %, straggler TTFB p50, typical TTFB p50), weighted.
    let per_api: Vec<(&str, usize, f64, f64, f64)> = affected
        .iter()
        .map(|(_, api, over, _)| {
            let ok: Vec<&ReqRow> = c
                .reqs()
                .filter(|q| q.api() == *api && !q.is_error())
                .collect();
            let all_w: f64 = ok.iter().map(|q| weight(q.op_id())).sum();
            let over_w: f64 = over.iter().map(|q| weight(q.op_id())).sum();
            let mut ttfb: Vec<(u64, f64)> = over
                .iter()
                .map(|q| (q.ttfb_us(), weight(q.op_id())))
                .collect();
            let mut typical: Vec<(u64, f64)> = ok
                .iter()
                .map(|q| (q.ttfb_us(), weight(q.op_id())))
                .collect();
            (
                api.label(),
                over.len(),
                over_w * 100.0 / all_w.max(1.0),
                weighted_quantile_us_ms(&mut ttfb, 0.5),
                weighted_quantile_us_ms(&mut typical, 0.5),
            )
        })
        .collect();
    let (_, _, share, wait, typ) = per_api[0];
    let stragglers: usize = per_api.iter().map(|a| a.1).sum();
    let shares: Vec<String> = per_api
        .iter()
        .map(|(api, _, share, _, _)| format!("{share:.1}% of {api}"))
        .collect();
    let mut text = per_api
        .iter()
        .map(|(api, n, _, wait, typ)| {
            format!(
                "{n} {api} stragglers wait ~{} for the first byte against ~{} for a typical {api}",
                fmt_ms(*wait),
                fmt_ms(*typ)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    text += &format!("; operation p50 {} · p99 {}", fmt_ms(p50), fmt_ms(p99));
    if let Some(u) = by_unit {
        text += &format!(
            "; `{}` p50 {} · p99 {}",
            u.label,
            fmt_ms(u.p50_ms),
            fmt_ms(u.p99_ms)
        );
    }
    // What few slow requests do to work that sends many (17.0).
    let held = (c.r.units.iter())
        .filter(|u| u.held_up_ratio > 0.0)
        .max_by(|a, b| a.held_up_ms_mean.total_cmp(&b.held_up_ms_mean));
    if let Some(u) = held {
        text += &format!(
            "; one slow operation held up {} of the `{}`s ({} operations each), for {} of their mean {}",
            crate::util::percent(u.held_up_ratio, 0),
            u.label,
            number(u.ops_per_unit),
            fmt_ms(u.held_up_ms_mean),
            fmt_ms(u.mean_ms)
        );
    }
    // What the stragglers cost: the wait beyond a typical request of every request that waits
    // for its first byte past its API's deadline, as a share of all request time.
    let mut ttfb_all: Vec<(u64, f64)> = c
        .reqs()
        .filter(|q| !q.is_error())
        .map(|q| (q.ttfb_us(), weight(q.op_id())))
        .collect();
    let typ_all_us = weighted_quantile_us_ms(&mut ttfb_all, 0.5) * 1000.0;
    let slow: std::collections::HashSet<*const ReqRow> = (affected.iter())
        .flat_map(|a| a.2.iter().map(|q| std::ptr::from_ref(*q)))
        .collect();
    let cost = c.cost(|q| {
        if slow.contains(&std::ptr::from_ref(q)) {
            q.total_us() as f64 - typ_all_us
        } else {
            0.0
        }
    });
    let of_keys = slow_keys(
        c,
        &affected.iter().map(|a| (a.1, &a.2[..])).collect::<Vec<_>>(),
    );
    if let Some(n) = of_keys {
        text += &format!(
            "; they are the requests for {n} {}, slow nearly every time they were asked for",
            if n == 1 { "object" } else { "objects" }
        );
    }
    Some(Finding {
        code: "tail_stragglers".into(),
        severity: Severity::Warning,
        // A client that stood still delayed what was in flight by as much: a wait that its
        // stalls could make is a lead (and a stall too short to be counted, on top).
        confidence: if c.r.self_stats.stalled(c.r.run.window_s)
            && wait - typ <= c.r.self_stats.client_stalled_ms + UNCOUNTED_STALL_MS
        {
            Confidence::Low
        } else if stragglers >= 20 {
            Confidence::High
        } else {
            Confidence::Medium
        },
        cause: if of_keys.is_some() {
            format!(
                "{} requests wait far longer for the server's first byte because of the objects they ask for: the same ones are slow each time, not a few attempts at any of them.",
                join_and(&shares)
            )
        } else if too_loose {
            format!(
                "{} requests wait far longer for the server's first byte than their peers (stragglers), below the deadline of the TailCutLayer configured, which cuts none of them.",
                join_and(&shares)
            )
        } else if configured {
            format!(
                "{} requests wait far longer for the server's first byte than their peers (stragglers), past the deadline of the TailCutLayer already configured.",
                join_and(&shares)
            )
        } else {
            format!(
                "{} requests wait far longer for the server's first byte than their peers (stragglers).",
                join_and(&shares)
            )
        },
        evidence: Evidence {
            text,
            values: values(&[
                ("straggler_ratio", share / 100.0),
                ("straggler_ttfb_ms", wait),
                ("typical_ttfb_ms", typ),
                ("p50_ms", p50),
                ("p99_ms", p99),
                (
                    "replayed_p99_ms",
                    if of_ops {
                        affected[0].3.prediction.predicted
                    } else {
                        f64::NAN
                    },
                ),
                ("affected_apis_count", per_api.len() as f64),
                (COST_KEY, cost),
                (
                    "unit_held_up_ratio",
                    held.map_or(f64::NAN, |u| u.held_up_ratio),
                ),
            ]),
            op_ids: slowest_ops(
                run,
                affected
                    .iter()
                    .flat_map(|a| a.2.iter().map(|q| q.op_id()))
                    .collect::<Vec<_>>(),
            ),
            windows: Vec::new(),
        },
        remedy: remedy("tail_stragglers", of_keys.map(|_| "keys")),
    })
}

/// Another request for a straggler's object is slow this often when the object is what is slow,
/// and this many times as often as any request is.
const SLOW_KEY_RATIO: f64 = 0.5;
const SLOW_KEY_FACTOR: f64 = 2.5;
/// The fewest other requests for the stragglers' objects that say so.
const MIN_KEY_REPEATS: f64 = 10.0;

/// How many objects the stragglers of each API are about, when their slowness is the objects':
/// a straggler sent again is as fast as its peers, a request for a slow object is not (18.2
/// offered to cut these, and `prove` measured it worse).
fn slow_keys(c: &Ctx, affected: &[(crate::trace::Api, &[&ReqRow])]) -> Option<usize> {
    let w = c.run.op_weights();
    let key: HashMap<u64, &str> = (c.run.ops.iter()).map(|o| (o.op_id(), o.key())).collect();
    // Per object, all requests and the slow ones.
    let mut by: HashMap<(&str, &str), (f64, f64)> = HashMap::new();
    let of = |q: &ReqRow| Some((q.api().label(), *key.get(&q.op_id())?));
    let (mut all, mut slow) = (0.0, 0.0);
    for (api, over) in affected {
        for q in c.reqs().filter(|q| q.api() == *api && !q.is_error()) {
            let weight = w.get(&q.op_id()).copied().unwrap_or(1.0);
            all += weight;
            by.entry(of(q)?).or_default().0 += weight;
        }
        for q in *over {
            let weight = w.get(&q.op_id()).copied().unwrap_or(1.0);
            slow += weight;
            by.entry(of(q)?).or_default().1 += weight;
        }
    }
    // Of the other requests for a straggler's object, the slow ones.
    let (mut others, mut again) = (0.0, 0.0);
    for (n, s) in by.values() {
        others += s * (n - 1.0).max(0.0);
        again += s * (s - 1.0).max(0.0);
    }
    let ratio = again / f64::max(others, 1.0);
    let keys = by.values().filter(|(_, s)| *s >= 2.0).count();
    (others >= MIN_KEY_REPEATS
        && ratio >= SLOW_KEY_RATIO
        && ratio >= SLOW_KEY_FACTOR * slow / f64::max(all, 1.0)
        && keys > 0)
        .then_some(keys)
}

/// `a`, `a and b`, `a, b and c`.
fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// A request is hung when it takes this long and ≥ [`HUNG_FACTOR`] × the median request.
const HUNG_MIN_US: u64 = 2_000_000;
/// How many times the median request a hung request takes (and how many times slower than a
/// typical body a hung body moves).
const HUNG_FACTOR: f64 = 20.0;
/// A request body at least this large is sent at the link's rate, not the socket buffer's:
/// [`hung_requests`] reads a long send against the rate of such sends.
const LARGE_SEND_BYTES: u64 = 1 << 20;
/// The most of a body the socket buffers and the proxies on the way hold once the client's
/// send has ended.
const BUFFERED_SEND_BYTES: u64 = 8 << 20;
/// A link slower than this (4 Mbit/s) carries no storage workload: an upload whose send has
/// ended and that waits longer than its buffered bytes take at this rate is stuck.
const SEND_FLOOR_BYTES_PER_S: f64 = 512.0 * 1024.0;

/// The time a request took to upload its body (µs). A send ends once the socket buffers take
/// the body, and the server reads the rest while the client waits for the first byte: for a
/// body of [`LARGE_SEND_BYTES`] or more, the upload is the send and that wait together, as
/// the limit fit reads it (`limits::Obs::upload`; 11.2: `lab://uplink` sent 34–51 ms of a
/// 250 ms part).
fn upload_us(q: &ReqRow) -> u64 {
    if q.bytes_up() >= LARGE_SEND_BYTES {
        q.send_us() + q.ttfb_us()
    } else {
        q.send_us()
    }
}

/// `capped`: the bodies in that direction share a bandwidth cap (`bandwidth_cap`), so a
/// request that spends its time moving its body that way — sending it on a capped uplink,
/// receiving it on a capped downlink — is slow like every other stream, not hung: a timeout
/// would only move the same bytes again.
/// `cuts`: what the client's own timeouts cut; those that had hung are this finding's.
fn hung_requests(c: &Ctx, capped: Option<Direction>, cuts: Option<&Cuts>) -> Option<Finding> {
    // Weighted: sampled rows over-weigh the slow requests.
    let w = c.run.op_weights();
    let mut totals: Vec<(u64, f64)> = c
        .reqs()
        .map(|q| (q.total_us(), w.get(&q.op_id()).copied().unwrap_or(1.0)))
        .collect();
    if totals.len() < 20 {
        return None;
    }
    let median_ms = weighted_quantile_us_ms(&mut totals, 0.5);
    let bound = HUNG_MIN_US.max((median_ms * 1000.0 * HUNG_FACTOR) as u64);
    let cut = cuts.filter(|x| x.hung);
    let timeouts = cut.map_or(0, |_| {
        c.r.resilience
            .error_classes
            .get("timeout")
            .copied()
            .unwrap_or(0)
    });
    // A long body is hung only when it also moved far slower than the bodies of the requests
    // that were not slow: a large object among small requests takes long and is not stuck.
    let body_rate = |q: &ReqRow| q.bytes_down() as f64 / (q.body_us().max(1) as f64 / 1e6);
    let rates: Vec<f64> = c
        .reqs()
        .filter(|q| q.total_us() < bound && q.body_us() > 0 && q.bytes_down() > 0)
        .map(body_rate)
        .collect();
    let typical_rate = (!rates.is_empty()).then(|| super::stats::median(&rates));
    let stuck_body = |q: &ReqRow| typical_rate.is_none_or(|r| body_rate(q) * HUNG_FACTOR < r);
    // A long send likewise (C3, 11.1): 20 PUTs of 32 MiB moving at 16 MiB/s the whole time
    // were called hung, and prove would have tried an I/O timeout of 200 ms on them. Their
    // rate is read against the large uploads' (a small body's rate is the socket buffer's),
    // the slow ones included: uploads that all move alike are slow, not stuck.
    let send_rate = |q: &ReqRow| q.bytes_up() as f64 / (upload_us(q).max(1) as f64 / 1e6);
    let send_rates: Vec<f64> = c
        .reqs()
        .filter(|q| upload_us(q) > 0 && q.bytes_up() >= LARGE_SEND_BYTES)
        .map(send_rate)
        .collect();
    let typical_send = (!send_rates.is_empty()).then(|| super::stats::median(&send_rates));
    // Uploads that hang must not be their own baseline (12.0: one alone, or as many as moved,
    // were never hung). So each is read, too, against the uploads of about its size that did
    // not take long, or, with too few of those, against what a slow link needs for the bytes
    // still in the buffers after the send.
    let moved: Vec<(u64, f64)> = c
        .reqs()
        .filter(|q| q.total_us() < bound && upload_us(q) > 0 && q.bytes_up() >= LARGE_SEND_BYTES)
        .map(|q| (q.bytes_up(), send_rate(q)))
        .collect();
    let stuck_send = |q: &ReqRow| {
        if q.bytes_up() < LARGE_SEND_BYTES
            || typical_send.is_none_or(|r| send_rate(q) * HUNG_FACTOR < r)
        {
            return true;
        }
        let peers: Vec<f64> = moved
            .iter()
            .filter(|(bytes, _)| *bytes >= q.bytes_up() / 4)
            .map(|(_, rate)| *rate)
            .collect();
        if peers.len() >= 3 {
            return send_rate(q) * HUNG_FACTOR < super::stats::median(&peers);
        }
        let buffered = q.bytes_up().min(BUFFERED_SEND_BYTES) as f64;
        // A send the layer did not see (a kept transport) is inside the wait: no floor there.
        q.send_us() > 0 && q.ttfb_us() as f64 / 1e6 > buffered / SEND_FLOOR_BYTES_PER_S
    };
    let hung: Vec<&ReqRow> = c
        .reqs()
        .filter(|q| {
            q.total_us() >= bound
                && match Stage::dominant(q) {
                    Stage::Send => capped != Some(Direction::Upload) && stuck_send(q),
                    Stage::Body => capped != Some(Direction::Download) && stuck_body(q),
                    // A large body's upload runs on into the wait for the first byte: it is
                    // hung only when it also moved far slower than the others (11.2).
                    Stage::Ttfb => waits_for_first_byte(q) && stuck_send(q),
                    Stage::Stall => true,
                    Stage::Queue | Stage::Connect => false,
                }
        })
        .collect();
    if hung.is_empty() && cut.is_none() {
        return None;
    }
    let has_io = c.spec().layers.timeout.is_some();
    let worst_ms = hung.iter().map(|q| q.total_us()).max().unwrap_or(0) as f64 / 1000.0;
    let timed_out = match cut {
        Some(x) => {
            let mut s = format!(
                "{} {} still waiting when the {} timeout ({}) cut {}",
                x.requests,
                if x.requests == 1 {
                    "request was"
                } else {
                    "requests were"
                },
                x.which,
                x.limit,
                if x.requests == 1 { "it" } else { "them" }
            );
            s += &match timeouts {
                // What became of them is not recorded.
                _ if unsettled(c.r) > 0 => String::new(),
                0 => " and a retry was answered".to_owned(),
                n => format!("; {n} operations failed with a timeout"),
            };
            s
        }
        None => String::new(),
    };
    // C4 (11.1): raised by timeouts alone, it says so: 11.0 printed "0 requests took ≥ 2.00s
    // (…; the slowest 0.00ms)", and counted requests and operations as one number.
    let (cause, text) = if hung.is_empty() {
        (
            format!(
                "Requests hung until the {} timeout ({}) cut them.",
                cut.map_or("I/O", |x| x.which),
                cut.map_or_else(String::new, |x| x.limit.to_string())
            ),
            format!(
                "{timed_out} (the median request takes {})",
                fmt_ms(median_ms)
            ),
        )
    } else {
        (
            format!(
                "{} requests hung far beyond the median{}.",
                hung.len(),
                if has_io {
                    " and the I/O timeout did not cut them early"
                } else {
                    ""
                }
            ),
            format!(
                "{} requests took ≥ {} (median request {}; the slowest {}){}",
                hung.len(),
                fmt_ms(bound as f64 / 1000.0),
                fmt_ms(median_ms),
                fmt_ms(worst_ms),
                if cut.is_some() {
                    format!("; {timed_out}")
                } else {
                    String::new()
                }
            ),
        )
    };
    // What they waited beyond a request that is answered.
    let stuck: std::collections::HashSet<*const ReqRow> =
        hung.iter().map(|q| std::ptr::from_ref(*q)).collect();
    let cost = c.cost(|q| {
        let cut = cut.is_some() && q.detail().is_some_and(|d| d.aborted && !d.cut);
        if cut || stuck.contains(&std::ptr::from_ref(q)) {
            q.total_us() as f64 - median_ms * 1000.0
        } else {
            0.0
        }
    });
    let mut vals = vec![
        ("hung_requests_count", hung.len() as f64),
        ("median_request_ms", median_ms),
        ("timeouts_count", timeouts as f64),
        (COST_KEY, cost),
    ];
    if let Some(x) = cut {
        vals.push(("cut_requests_count", x.requests as f64));
        vals.push(("timeout_ms", x.limit.get().as_secs_f64() * 1000.0));
    }
    if !hung.is_empty() {
        vals.push(("slowest_request_ms", worst_ms));
    }
    Some(Finding {
        code: "hung_requests".into(),
        severity: Severity::Warning,
        confidence: if hung.len() >= 3 || cut.is_some_and(|x| x.requests >= 3) {
            Confidence::High
        } else {
            Confidence::Medium
        },
        cause,
        evidence: Evidence {
            text,
            values: values(&vals),
            op_ids: slowest_ops(c.run, hung.iter().map(|q| q.op_id())),
            windows: windows_where(&c.run.reqs, |q| q.total_us() >= bound),
        },
        remedy: remedy("hung_requests", None),
    })
}

/// The per-stream rate past which one stream is at link speed (1 GiB/s, a 10 Gb/s link):
/// splitting a read that already streams this fast frees nothing.
const LINK_STREAM_BYTES_PER_S: f64 = 1024.0 * 1024.0 * 1024.0;

/// The slope of ln rate on ln streams at or below which streams share one resource: halfway
/// from a stream that keeps its rate (0) to one that gets the cap over the streams (−1).
const SHARED_STREAM_SLOPE: f64 = -0.5;

/// The mean wait for a first byte from which a range read is a round trip worth saving.
const MIN_ROUND_TRIP_MS: f64 = 0.1;

/// The least read worth splitting when one stream takes long over it: two chunks of 64 KiB.
const MIN_SPLIT_BYTES: f64 = 128.0 * 1024.0;
/// The mean body time from which a read under 1 MiB is worth splitting.
const MIN_SPLIT_BODY_MS: f64 = 5.0;

fn small_ranges(c: &Ctx, have_cap: bool) -> Option<Finding> {
    if !c.reads() {
        return None;
    }
    let reads: Vec<&ReqRow> = c
        .reqs()
        .filter(|q| q.api() == crate::trace::Api::GetObject && !q.is_error())
        .collect();
    if reads.len() < 5 {
        return None;
    }
    let ops = c.r.summary.ops.max(1) as f64;
    let read_ops = c
        .run
        .ops
        .iter()
        .filter(|o| o.t_us() >= 0 && (o.verb().starts_with("read") || o.verb().contains("parquet")))
        .count()
        .max(1) as f64;
    let per_op = reads.len() as f64 / read_ops.min(ops).max(1.0);
    let bytes: f64 = reads.iter().map(|q| q.bytes_down() as f64).sum();
    let mean = bytes / reads.len() as f64;
    // The time at the service: the wait for a permit of the operator's own limit is not a
    // request's (behind a cap that queues each request as long as it takes, the first byte was
    // 48 % of the time and the sequential ranges went unreported).
    let total: f64 = reads
        .iter()
        .map(|q| q.total_us().saturating_sub(q.queue_us()) as f64)
        .sum::<f64>()
        .max(1.0);
    let ttfb: f64 = reads
        .iter()
        .map(|q| (q.send_us() + q.ttfb_us()) as f64)
        .sum();
    let body: f64 = reads.iter().map(|q| q.body_us() as f64).sum();
    // A first byte that takes no time leaves nothing to save by asking for fewer ranges or for
    // several at once (18.1 found this on `memory://`, 17 µs a range: proved, it cost 39 %).
    let round_trip = ttfb / reads.len() as f64 / 1000.0 >= MIN_ROUND_TRIP_MS;
    // The share of the operations' time the ranges after the first wait for, and the one the
    // bodies take.
    let get = |q: &ReqRow| q.api() == crate::trace::Api::GetObject && !q.is_error();
    let waits = c.cost(|q| {
        if get(q) {
            (q.send_us() + q.ttfb_us()) as f64
        } else {
            0.0
        }
    }) * (1.0 - 1.0 / per_op.max(1.0));
    let bodies = c.cost(|q| if get(q) { q.body_us() as f64 } else { 0.0 });
    let gap_set = c.spec().read.gap.is_some();
    let small_gap = c.spec().read.gap.is_some_and(|g| g.0 < 256 * 1024);
    let concurrent = c.spec().read_concurrent();
    // Many tiny uncoalesced ranges per operation (or already concurrent small ranges without
    // coalescing), waiting for the first byte: coalesce adjacent ranges first so `read.gap`
    // is not shadowed by `read.concurrent = 1`.
    let coalesce_first =
        mean < 64.0 * 1024.0 || small_gap || (concurrent > 1 && mean < 256.0 * 1024.0);
    if round_trip
        && reads.len() >= 50
        && per_op >= 3.0
        && mean < 256.0 * 1024.0
        && ttfb / total >= 0.5
        && coalesce_first
        && (!gap_set || small_gap)
    {
        return Some(Finding {
            code: "small_ranges".into(),
            severity: Severity::Warning,
            confidence: Confidence::Medium,
            cause: "Each read is many small range requests, each paying a full round trip.".into(),
            evidence: Evidence {
                text: format!(
                    "{per_op:.1} range requests per read operation, {} on average; {} of their time waits for the first byte",
                    crate::util::fmt_bytes(mean as u64),
                    crate::util::percent(ttfb / total, 0)
                ),
                values: values(&[
                    ("requests_per_op_mean", per_op),
                    ("mean_request_bytes", mean),
                    ("ttfb_ratio", ttfb / total),
                    ("mean_ttfb_ms", ttfb / reads.len() as f64 / 1000.0),
                    (COST_KEY, waits),
                ]),
                ..Default::default()
            },
            remedy: remedy("small_ranges", Some("gap")),
        });
    }
    // Several ranges per operation fetched one after another, each waiting for its first
    // byte: fetch them concurrently. (Ranges of 64–256 KiB without `read.gap` go here when
    // fetched one at a time and to coalescing above when concurrent: 11.1's third branch for
    // them could never run.)
    if round_trip && reads.len() >= 50 && per_op >= 3.0 && ttfb / total >= 0.5 && concurrent <= 1 {
        return Some(Finding {
            code: "small_ranges".into(),
            severity: Severity::Warning,
            confidence: Confidence::Medium,
            cause:
                "Each read fetches several ranges one after another, each paying a full round trip."
                    .into(),
            evidence: Evidence {
                text: format!(
                    "{per_op:.1} range requests per read operation, {} on average, fetched sequentially (read.concurrent is 1); {} of their time waits for the first byte",
                    crate::util::fmt_bytes(mean as u64),
                    crate::util::percent(ttfb / total, 0)
                ),
                values: values(&[
                    ("requests_per_op_mean", per_op),
                    ("mean_request_bytes", mean),
                    ("ttfb_ratio", ttfb / total),
                    ("mean_ttfb_ms", ttfb / reads.len() as f64 / 1000.0),
                    (COST_KEY, waits),
                ]),
                ..Default::default()
            },
            remedy: remedy("small_ranges", Some("sequential")),
        });
    }
    // Reads whose body takes longer than their first byte, streamed through one request each:
    // split them. How long the body takes says it, not its size alone: 500 KiB at 4 MiB/s are
    // 120 ms of one stream (18.2 asked for 1 MiB). Under a few ms there is nothing to win.
    let slow_body = mean >= 1024.0 * 1024.0
        || (mean >= MIN_SPLIT_BYTES && body / reads.len() as f64 / 1000.0 >= MIN_SPLIT_BODY_MS);
    if !have_cap && concurrent <= 1 && slow_body && body / total >= 0.5 {
        let mut rates: Vec<f64> = reads
            .iter()
            .filter(|q| q.body_us() > 0)
            .map(|q| q.bytes_down() as f64 / (q.body_us() as f64 / 1e6))
            .collect();
        rates.sort_by(f64::total_cmp);
        let per_stream = super::stats::median(&rates);
        // A stream already at link speed has nothing to gain from splitting (W1, 11.0):
        // `lab://uplink`'s loopback reads ran at ~2 GB/s per stream, and 10.1 proposed
        // splitting them ahead of the lab's real fault, its uploads.
        if per_stream >= LINK_STREAM_BYTES_PER_S {
            return None;
        }
        // Nor does a stream whose rate falls as streams are added: the streams share a link,
        // CPU or disk, and more of them only divide it (`lab://uplink` with every core busy:
        // its loopback reads fell below link speed, and `small_ranges` ranked first).
        if super::limits::download_stream_slope(&reads).is_some_and(|s| s <= SHARED_STREAM_SLOPE) {
            return None;
        }
        return Some(Finding {
            code: "small_ranges".into(),
            severity: Severity::Warning,
            confidence: Confidence::Medium,
            cause: if mean >= 1024.0 * 1024.0 {
                "Each large read streams through one request at one stream's rate."
            } else {
                "Each read spends longer on its body, at one stream's rate, than waiting for it."
            }
            .into(),
            evidence: Evidence {
                text: format!(
                    "reads of {} on average spend {} of their time on the body at ~{:.1} MiB/s per stream; reads are not split (read.concurrent is 1)",
                    crate::util::fmt_bytes(mean as u64),
                    crate::util::percent(body / total, 0),
                    per_stream / (1024.0 * 1024.0)
                ),
                values: values(&[
                    ("mean_request_bytes", mean),
                    ("body_time_ratio", body / total),
                    ("stream_bytes_per_s", per_stream),
                    (COST_KEY, bodies),
                ]),
                ..Default::default()
            },
            remedy: remedy("small_ranges", Some("concurrent")),
        });
    }
    None
}

/// A single PUT at least this large is worth splitting into parts (twice S3's smallest part).
const SINGLE_PUT_MIN_BYTES: u64 = 16 << 20;

/// The share of the operations' time the uploads of `api` take.
fn upload_cost(c: &Ctx, api: crate::trace::Api) -> f64 {
    c.cost(|q| {
        if q.api() == api {
            upload_us(q) as f64
        } else {
            0.0
        }
    })
}

/// Large writes sent as one PUT, most of whose time is the upload: one stream carries them.
fn single_put(c: &Ctx) -> Option<Finding> {
    if c.spec().write.chunk.is_some() {
        return None;
    }
    let puts: Vec<&ReqRow> = c
        .reqs()
        .filter(|q| {
            q.api() == crate::trace::Api::PutObject
                && !q.is_error()
                && q.op_id() != 0
                && q.bytes_up() >= SINGLE_PUT_MIN_BYTES
        })
        .collect();
    if puts.len() < 5 {
        return None;
    }
    // One stream at link speed has nothing to gain from another (as [`small_ranges`]).
    let rates: Vec<f64> = (puts.iter())
        .map(|q| q.bytes_up() as f64 / (upload_us(q).max(1) as f64 / 1e6))
        .collect();
    if super::stats::median(&rates) >= LINK_STREAM_BYTES_PER_S {
        return None;
    }
    let up: f64 = puts.iter().map(|q| upload_us(q) as f64).sum();
    let total: f64 = puts
        .iter()
        .map(|q| q.total_us() as f64)
        .sum::<f64>()
        .max(1.0);
    if up / total < 0.5 {
        return None;
    }
    let mean_mib = puts.iter().map(|q| q.bytes_up() as f64).sum::<f64>()
        / puts.len() as f64
        / (1 << 20) as f64;
    Some(Finding {
        code: "slow_multipart".into(),
        severity: Severity::Warning,
        confidence: Confidence::Medium,
        cause: "Large writes go up as one PUT, on one stream.".into(),
        evidence: Evidence {
            text: format!(
                "{} writes of {mean_mib:.0} MiB on average sent in one request each; {} of their time is the upload",
                puts.len(),
                crate::util::percent(up / total, 0)
            ),
            values: values(&[
                ("single_put_mib_mean", mean_mib),
                ("upload_time_ratio", up / total),
                ("upload_ms_mean", up / puts.len() as f64 / 1000.0),
                // The request time (C2, 11.1): what a saturated client's lag must dwarf
                // ([`basis`]), for the reason the parts' is.
                ("put_ms_mean", total / puts.len() as f64 / 1000.0),
                (COST_KEY, upload_cost(c, crate::trace::Api::PutObject)),
            ]),
            op_ids: slowest_ops(c.run, puts.iter().map(|q| q.op_id())),
            windows: Vec::new(),
        },
        remedy: remedy("slow_multipart", Some("single_put")),
    })
}

fn slow_multipart(c: &Ctx) -> Option<Finding> {
    // A disk or memory has no stream to add: the parts of a file are written to one place.
    if !c.network {
        return None;
    }
    let parts: Vec<&ReqRow> = c
        .reqs()
        .filter(|q| q.api() == crate::trace::Api::UploadPart && !q.is_error())
        .collect();
    if parts.len() < 10 {
        return single_put(c);
    }
    if c.spec().write_concurrent() > 1 {
        return None;
    }
    let part_ops: std::collections::HashSet<u64> = parts
        .iter()
        .filter(|q| q.op_id() != 0)
        .map(|q| q.op_id())
        .collect();
    let writes: Vec<&crate::model::OpRow> = c
        .run
        .ops
        .iter()
        .filter(|o| {
            o.t_us() >= 0
                && (o.verb().contains("multipart")
                    || (o.verb().starts_with("write") && part_ops.contains(&o.op_id())))
        })
        .collect();
    if writes.is_empty() {
        return None;
    }
    let per_op = parts.len() as f64 / writes.len() as f64;
    if per_op < 2.0 {
        return None;
    }
    let up: f64 = parts.iter().map(|q| upload_us(q) as f64).sum();
    let total: f64 = parts
        .iter()
        .map(|q| q.total_us() as f64)
        .sum::<f64>()
        .max(1.0);
    Some(Finding {
        code: "slow_multipart".into(),
        severity: Severity::Warning,
        confidence: Confidence::Medium,
        cause: "Multipart writes upload their parts one after another.".into(),
        evidence: Evidence {
            text: format!(
                "{per_op:.1} parts per write uploaded sequentially (write.concurrent is 1); {} of part time is the upload",
                crate::util::percent(up / total, 0)
            ),
            values: values(&[
                ("parts_per_op_mean", per_op),
                ("upload_time_ratio", up / total),
                ("upload_ms_mean", up / parts.len() as f64 / 1000.0),
                ("part_ms_mean", total / parts.len() as f64 / 1000.0),
                (COST_KEY, upload_cost(c, crate::trace::Api::UploadPart)),
            ]),
            op_ids: slowest_ops(c.run, writes.iter().map(|o| o.op_id())),
            windows: Vec::new(),
        },
        remedy: remedy("slow_multipart", None),
    })
}

/// `metadata_cost`: requests that carry no data cost the operations their time. Listings walk
/// more pages than the service needs (`list.limit` below its page), or reads stat each object
/// first (a HEAD before the GET).
fn metadata_cost(c: &Ctx) -> Option<Finding> {
    list_pages(c).or_else(|| stat_before_read(c))
}

/// Ops of the window by id, with the requests of each by API.
fn ops_with<'a>(c: &Ctx<'a>, api: crate::trace::Api) -> HashMap<u64, Vec<&'a ReqRow>> {
    let mut m: HashMap<u64, Vec<&ReqRow>> = HashMap::new();
    for q in c
        .run
        .reqs
        .iter()
        .filter(|q| q.t_us() >= 0 && q.op_id() != 0 && q.api() == api)
    {
        m.entry(q.op_id()).or_default().push(q);
    }
    m
}

/// The keys a service returns in one list page when the client sets no limit, as its API
/// reference documents it (OpenDAL sends no page size then): `None` for a service whose
/// default is not known here, which is never advised to use it. OSS and B2 return 100
/// (`max-keys`, `maxFileCount`), though both take 1 000 or more when asked.
fn service_list_page_count(scheme: &str) -> Option<usize> {
    match scheme {
        "azblob" | "azdls" => Some(5000),
        "s3" | "lab" | "gcs" | "cos" | "obs" => Some(1000),
        "oss" | "b2" => Some(100),
        _ => None,
    }
}

fn list_pages(c: &Ctx) -> Option<Finding> {
    // At or above the service's own page, `list.limit` costs no request (11.2: 1 000 over
    // 5 000 keys fired, and its prove could only be inconclusive).
    let page = service_list_page_count(&c.r.target.scheme)?;
    let limit = c.spec().list.limit.filter(|l| *l < page)?;
    let pages = ops_with(c, crate::trace::Api::ListObjects);
    let lists: Vec<&crate::model::OpRow> = c
        .run
        .ops
        .iter()
        .filter(|o| o.t_us() >= 0 && o.ok() && pages.contains_key(&o.op_id()))
        .collect();
    if lists.len() < 10 {
        return None;
    }
    let n: usize = lists.iter().map(|o| pages[&o.op_id()].len()).sum();
    let per_op = n as f64 / lists.len() as f64;
    if per_op < 2.0 {
        return None;
    }
    Some(Finding {
        code: "metadata_cost".into(),
        severity: Severity::Warning,
        confidence: Confidence::High,
        cause: "Listings walk many small pages, one request each.".into(),
        evidence: Evidence {
            text: format!("{per_op:.1} pages per listing at {limit} keys a page (list.limit)"),
            values: values(&[
                ("pages_per_list_mean", per_op),
                ("list_limit_count", limit as f64),
                (
                    COST_KEY,
                    c.cost(|q| {
                        if q.api() == crate::trace::Api::ListObjects {
                            q.total_us() as f64
                        } else {
                            0.0
                        }
                    }) * (1.0 - 1.0 / per_op),
                ),
            ]),
            op_ids: slowest_ops(c.run, lists.iter().map(|o| o.op_id())),
            windows: Vec::new(),
        },
        remedy: remedy("metadata_cost", Some("list")),
    })
}

/// Share of a read's time below which a stat before it is not worth a finding.
const STAT_SHARE_RATIO: f64 = 0.1;

fn stat_before_read(c: &Ctx) -> Option<Finding> {
    let heads = ops_with(c, crate::trace::Api::HeadObject);
    let gets = ops_with(c, crate::trace::Api::GetObject);
    let reads: Vec<&crate::model::OpRow> = c
        .run
        .ops
        .iter()
        .filter(|o| {
            o.t_us() >= 0
                && o.ok()
                && heads.contains_key(&o.op_id())
                && gets.contains_key(&o.op_id())
        })
        .collect();
    if reads.len() < 20 {
        return None;
    }
    let head_us: f64 = reads
        .iter()
        .flat_map(|o| heads[&o.op_id()].iter())
        .map(|q| q.total_us() as f64)
        .sum();
    // The operations' service time: an open loop's latency also counts how late each started
    // (`breakdown.queue_us`), which shrank a 50 % share to 4.5 % (C5, 11.1).
    let op_us: f64 = reads
        .iter()
        .map(|o| o.latency_us().saturating_sub(o.breakdown().queue_us) as f64)
        .sum::<f64>()
        .max(1.0);
    let share = head_us / op_us;
    if share < STAT_SHARE_RATIO {
        return None;
    }
    Some(Finding {
        code: "metadata_cost".into(),
        severity: Severity::Info,
        confidence: Confidence::High,
        cause: "Reads stat each object before they read it.".into(),
        evidence: Evidence {
            text: format!(
                "{} reads sent a HEAD before their GET; the HEAD took {} of their time",
                reads.len(),
                crate::util::percent(share, 0)
            ),
            values: values(&[
                ("stat_reads_count", reads.len() as f64),
                ("stat_time_ratio", share),
                (
                    COST_KEY,
                    c.cost(|q| {
                        let head = q.api() == crate::trace::Api::HeadObject;
                        let read = head && gets.contains_key(&q.op_id());
                        if read { q.total_us() as f64 } else { 0.0 }
                    }),
                ),
            ]),
            op_ids: slowest_ops(c.run, reads.iter().map(|o| o.op_id())),
            windows: Vec::new(),
        },
        remedy: remedy("metadata_cost", Some("stat")),
    })
}

/// Units of the application's work that read one thing after another (15.0). What oprobe sees
/// is the order: whether a read needed the one before it, only the application knows.
fn serial_reads(c: &Ctx) -> Option<Finding> {
    let u = c.r.units.iter().find(|u| {
        u.units_count >= MIN_SERIAL_UNITS
            && u.waiting_reads_per_unit >= MIN_WAITING_READS
            && u.storage_ratio >= 0.5
            // Each waited for as long as an operation takes: behind one a cache answers at once,
            // the next is not waiting (18.2 read `try_join_all` over a cache as one after
            // another). A trace of before 1.6 does not say how long that is.
            && (u.op_p50_ms <= 0.0 || waited(u) >= MIN_WAITED_RATIO)
    })?;
    let label = &u.label;
    Some(Finding {
        code: "serial_reads".into(),
        severity: Severity::Warning,
        confidence: Confidence::Medium,
        cause: format!(
            "Each `{label}` sends reads one after another; those that do not need each other's result could run at once."
        ),
        evidence: Evidence {
            text: format!(
                "{} of the reads of a `{label}` were sent only after another read had ended ({} operations in {} sequential round trips on average); it takes {} (p50), {} of it with the storage. The trace shows the order, not whether a read needed the one before it",
                number(u.waiting_reads_per_unit),
                number(u.ops_per_unit),
                number(u.round_trips_per_unit),
                fmt_ms(u.p50_ms),
                crate::util::percent(u.storage_ratio, 0),
            ),
            values: values(&[
                ("waiting_reads_per_unit_mean", u.waiting_reads_per_unit),
                ("round_trips_per_unit_mean", u.round_trips_per_unit),
                ("ops_per_unit_mean", u.ops_per_unit),
                ("unit_p50_ms", u.p50_ms),
                ("unit_storage_ratio", u.storage_ratio),
                ("units_count", u.units_count as f64),
                (
                    COST_KEY,
                    if u.op_p50_ms > 0.0 {
                        waited(u).min(u.storage_ratio)
                    } else {
                        f64::NAN
                    },
                ),
            ]),
            ..Default::default()
        },
        remedy: remedy("serial_reads", None),
    })
}

/// The share of a unit its reads spent waiting for the reads before them, each as long as the
/// median operation takes.
fn waited(u: &crate::trace::UnitStats) -> f64 {
    u.waiting_reads_per_unit * u.op_p50_ms / u.mean_ms.max(1e-9)
}

/// The least share of a unit's time for `serial_reads`.
const MIN_WAITED_RATIO: f64 = 0.1;

/// A mean count per unit: whole when it is.
fn number(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// The fewest units, and reads of each that waited for another, for `serial_reads`.
const MIN_SERIAL_UNITS: u64 = 20;
const MIN_WAITING_READS: f64 = 2.0;

fn repeated_reads(c: &Ctx) -> Option<Finding> {
    if c.spec().layers.cache.is_some() || !c.reads() {
        return None;
    }
    // A generated dataset read uniformly says nothing about real reuse (A15): only real
    // objects, a stated skew, or what an application read (a replay) count.
    let ds = &c.r.workload.dataset;
    let replay = c.r.spec.profile.workload.replay.is_some();
    if ds.existing_prefix.is_none() && c.r.workload.access == "uniform" && !replay {
        return None;
    }
    let again = simulate::reread(c.run, 256 << 20)?;
    if again.saved_per_1k < 300.0 {
        return None;
    }
    // The time of the reads the cache would answer.
    let get = |q: &ReqRow| q.api() == crate::trace::Api::GetObject;
    let w = c.run.op_weights();
    let sent: f64 = (c.reqs().filter(|q| get(q)))
        .map(|q| w.get(&q.op_id()).copied().unwrap_or(1.0))
        .sum();
    let read_ops: f64 = (c.run.ops.iter())
        .filter(|o| {
            o.t_us() >= 0
                && o.ok()
                && (o.verb().starts_with("read") || o.verb().contains("parquet"))
        })
        .map(|o| o.weight())
        .sum();
    let saved = again.saved_per_1k / 1000.0 * read_ops / sent.max(1.0);
    let cost = c.cost(|q| if get(q) { q.total_us() as f64 } else { 0.0 }) * saved.min(1.0);
    // The same rule `prove` sizes the cache with: when no in-memory cache fits these reads,
    // the remedy is advice and says why.
    let fit = simulate::sized_cache(c.run);
    let mut text = format!(
        "replaying the reads through an in-memory cache would save {} requests per {} successful read operations",
        crate::model::group_thousands(again.saved_per_1k, 0),
        crate::model::group_thousands(1000.0, 0)
    );
    if let Some(share) = again.bytes_ratio {
        text = format!(
            "{} of the bytes read had been read before; {text}",
            crate::util::percent(share, 0)
        );
    }
    if let Err(why) = &fit {
        text.push_str("; ");
        text.push_str(why);
    }
    Some(Finding {
        code: "repeated_reads".into(),
        severity: Severity::Info,
        confidence: Confidence::Medium,
        cause: "The same bytes are read again and again.".into(),
        evidence: Evidence {
            text,
            values: values(&[
                ("saved_requests_per_1k_ops_mean", again.saved_per_1k),
                (COST_KEY, cost),
            ]),
            ..Default::default()
        },
        remedy: remedy(
            "repeated_reads",
            (c.r.run.app_opendal.as_deref())
                .filter(|v| crate::operator::diff::before_0_60(v))
                .map(|_| "no_layer")
                .or_else(|| fit.as_ref().err().map(|_| "no_cache")),
        ),
    })
}

/// Below this share of requests on a reused connection, `cold_connections` holds whatever the
/// time setup took (a pool that does not hold its connections).
const REUSE_FLOOR_RATIO: f64 = 0.8;

/// The service (or a proxy in front of it) closes the connections the client keeps alive: far
/// more connections were opened than requests were ever in flight, and most requests found no
/// connection to reuse. A pool that holds its connections opens about one per request in
/// flight and reuses them from then on.
fn server_closes(c: &Ctx, cold: usize, reuse_pct: f64) -> bool {
    let workers = c.r.spec.profile.workload.concurrency.max(1);
    let spec = c.spec();
    let fanout = spec
        .read
        .concurrent
        .unwrap_or(1)
        .max(spec.write.concurrent.unwrap_or(1))
        .max(1);
    reuse_pct < 50.0 && cold > 4 * workers * fanout
}

fn cold_connections(c: &Ctx) -> Option<Finding> {
    if !c.network {
        return None;
    }
    // Dials during warmup count too (T11): rows before the window are kept for this.
    let reqs = &c.run.reqs;
    let cold: Vec<&ReqRow> = reqs
        .iter()
        .filter(|q| !q.reused() && q.connect_us() > 0)
        .collect();
    if reqs.len() < 20 || cold.is_empty() {
        return None;
    }
    // Weighted by what each sampled row stands for (warmup rows are never sampled).
    let w = c.run.op_weights();
    let weight = |q: &ReqRow| {
        if q.t_us() < 0 {
            1.0
        } else {
            w.get(&q.op_id()).copied().unwrap_or(1.0)
        }
    };
    let total: f64 = reqs.iter().map(|q| q.total_us() as f64 * weight(q)).sum();
    let connect: f64 = cold.iter().map(|q| q.connect_us() as f64 * weight(q)).sum();
    let share = connect * 100.0 / total.max(1.0);
    let reuse = (reqs.len() - cold.len()) as f64 * 100.0 / reqs.len() as f64;
    if share < 10.0 && !(reuse < REUSE_FLOOR_RATIO * 100.0 && reqs.len() > 50) {
        return None;
    }
    let spec = c.spec();
    let variant = if !spec.http.keep_alive {
        "keep_alive"
    } else if server_closes(c, cold.len(), reuse) {
        "server_close"
    } else if spec.http.version == crate::net::HttpVersion::H2 {
        return None;
    } else {
        "version"
    };
    let p50 = |f: &dyn Fn(&ReqRow) -> u64| {
        let mut v: Vec<(u64, f64)> = cold
            .iter()
            .map(|q| (f(q), weight(q)))
            .filter(|x| x.0 > 0)
            .collect();
        weighted_quantile_us_ms(&mut v, 0.5)
    };
    let (dns, tcp, tls) = (
        p50(&|q| q.dns_us()),
        p50(&|q| q.tcp_us()),
        p50(&|q| q.tls_us()),
    );
    Some(Finding {
        code: "cold_connections".into(),
        severity: if share >= 10.0 {
            Severity::Warning
        } else {
            Severity::Info
        },
        confidence: Confidence::High,
        cause: format!(
            "Connection setup takes {} of request time ({} new connections).",
            crate::util::percent(share / 100.0, 0),
            cold.len()
        ),
        evidence: Evidence {
            text: format!(
                "{} of {} requests opened a connection (reuse {}, warmup included); DNS p50 {} · TCP p50 {} · TLS p50 {}",
                cold.len(),
                reqs.len(),
                crate::util::percent(reuse / 100.0, 0),
                fmt_ms(dns),
                fmt_ms(tcp),
                fmt_ms(tls)
            ),
            values: values(&[
                ("connect_ratio", connect / total.max(1.0)),
                ("cold_requests_count", cold.len() as f64),
                (
                    "reuse_ratio",
                    (reqs.len() - cold.len()) as f64 / reqs.len() as f64,
                ),
                ("dns_p50_ms", dns),
                ("tcp_p50_ms", tcp),
                ("tls_p50_ms", tls),
                (COST_KEY, connect / total.max(1.0)),
            ]),
            op_ids: slowest_ops(c.run, cold.iter().map(|q| q.op_id())),
            windows: windows_where(reqs, |q| !q.reused() && q.connect_us() > 0),
        },
        remedy: remedy("cold_connections", Some(variant)),
    })
}

/// The open loop fell behind: more than [`crate::model::SCHEDULE_BACKLOG_RATIO`] of its
/// scheduled arrivals never started.
fn backlog(r: &Report) -> Option<&crate::trace::OpenLoopStats> {
    r.open_loop.as_ref().filter(|ol| {
        ol.intended_count > 0
            && ol.missed as f64 / ol.intended_count as f64 > crate::model::SCHEDULE_BACKLOG_RATIO
    })
}

/// The client's CPU or its scheduler set the pace (A9, T7): its timing is not the service's.
/// `report.self.client_saturated` already judges the lag against the run's requests (§2,
/// 11.1: [`crate::engine::selfobs::saturated`]).
fn client_busy(r: &Report) -> bool {
    client_busy_ratio(r) >= super::limits::CLIENT_BOUND_RATIO || r.self_stats.client_saturated
}

/// The client counts as saturated for its scheduling lag alone: the lag passed what the run's
/// requests allow while the CPU had room. Something beside the run held its threads; the
/// service's timing is still read, against the lag ([`survives_saturated_client`]), and the
/// finding is a caveat under the others (U4, 11.1).
fn lag_bound(r: &Report) -> bool {
    r.self_stats.client_saturated
        && client_busy_ratio(r) < super::limits::CLIENT_BOUND_RATIO
        && r.self_stats
            .sched_lag_p99_ms
            .is_some_and(|l| l > crate::engine::selfobs::SATURATED_LAG_P99_MS)
}

/// The client's CPU set the pace: [`client_busy`] for more than its lag.
fn cpu_bound(r: &Report) -> bool {
    client_busy(r) && !lag_bound(r)
}

/// How many times its limit ([`crate::engine::selfobs::lag_limit_ms`]) a scheduling lag must
/// be for `client_bound` to be High: at the 5 ms floor, the 20 ms it always was.
const LAG_HIGH_FACTOR: f64 = 4.0;

/// `client_bound`: the client's CPU or its scheduler set the pace (A9, T7), or an open-loop
/// schedule fell behind its workers.
///
/// In the second case the workers are blamed only with evidence (K2-2: 9.2 said "the workers
/// set the pace, not the service: raise `-c`" of a lab that carried the same 400
/// operations/s at 16 workers and at 64). An overloaded open loop keeps every worker busy,
/// so a steady one shows a single level of requests in flight, and nothing in it tells too
/// few workers from a service at its capacity: the finding then says so. Only a run that
/// varied its load can tell — the service queues (the queueing form of `throttling`, and no
/// `client_bound`: [`derive`]), or it answered as fast with every worker in flight as with
/// half of them (`growth`, [`super::limits::ttfb_growth`]) and the workers are the bound.
fn client_bound(c: &Ctx, growth: Option<&TtfbGrowth>) -> Option<Finding> {
    let r = c.r;
    let cpu = client_busy_ratio(r);
    let lag = r.self_stats.sched_lag_p99_ms.unwrap_or(0.0);
    let backlog = backlog(r);
    let busy = client_busy(r);
    if !busy && backlog.is_none() {
        return None;
    }
    let lag_limit = crate::engine::selfobs::lag_limit_ms(
        crate::engine::selfobs::median_request_ms(&c.run.reqs, &c.run.ops),
    );
    let mut text = format!(
        "client CPU {} of its cores; scheduling lag p99 {}",
        crate::util::percent(cpu, 0),
        fmt_ms(lag)
    );
    if let Some(ol) = backlog {
        text += &format!(
            "; {} of {} scheduled arrivals never started (they count in the latency tail as lower bounds)",
            ol.missed, ol.intended_count
        );
    }
    // The arrivals queued behind the workers while the CPU had room (K15): `--rate` asks for
    // more than `-c` workers carried at the operations' latency.
    let conc = r.spec.profile.workload.concurrency.max(1);
    let queued = backlog.filter(|_| !busy);
    if let Some(ol) = queued {
        text += &format!(
            "; the arrivals queued behind the {conc} workers: {:.0}/s scheduled, {:.0}/s carried",
            ol.target_rate, ol.achieved_rate
        );
    }
    // The service answered as fast with every worker in flight as with half of them: it had
    // room, and the workers are the bound.
    let room = growth.filter(|g| queued.is_some() && g.flat());
    if let Some(g) = room {
        text += &format!(
            "; time to first byte stayed at {} from half the requests in flight or fewer to {} in flight ({} there)",
            fmt_ms(g.quiet_ttfb_ms),
            g.busy_inflight_count,
            fmt_ms(g.busy_ttfb_ms)
        );
    }
    let (cause, variant) = match (queued, room) {
        (Some(_), Some(_)) => (
            format!(
                "The {conc} workers set the pace, not the service: the arrivals queued behind them, the service answered as fast with all of them in flight, and the client's CPU had room."
            ),
            Some("workers"),
        ),
        (Some(_), None) => (
            format!(
                "The arrivals queued behind the {conc} workers, all busy for the whole run, while the client's CPU had room: this run cannot tell too few workers from a service at its capacity."
            ),
            Some("undecided"),
        ),
        // W4 (11.0): the scheduler lagged while the CPU had room. 10.1 said "the client
        // process set the pace" next to "CPU 8 %": something on the client held its threads
        // (another process, a blocking call), and its timestamps include that wait. It says
        // what it measured, against what (§2, 11.1), and names no hardware (C8).
        (None, _) if cpu < super::limits::CLIENT_BOUND_RATIO => (
            format!(
                "The client's runtime fell behind its own clock (scheduling lag p99 {}, past the {} this run's requests allow) while its CPU had room ({:.0} %): something on the client's machine held its threads, so the latencies include the client's own wait.",
                fmt_ms(lag),
                fmt_ms(lag_limit),
                cpu * 100.0
            ),
            Some("lag"),
        ),
        (None, _) => (
            "The client process, not the service, set the pace: its numbers understate the service."
                .to_owned(),
            None,
        ),
    };
    Some(Finding {
        code: "client_bound".into(),
        severity: Severity::Warning,
        // A lag well past what the run's requests allow (11.2: a fixed 20 ms was High beside
        // requests of half a second, below the limit itself).
        confidence: if cpu >= 0.95 || lag > LAG_HIGH_FACTOR * lag_limit {
            Confidence::High
        } else {
            Confidence::Medium
        },
        cause,
        evidence: Evidence {
            text,
            values: values(&[
                ("client_cpu_ratio", cpu),
                ("sched_lag_p99_ms", lag),
                ("sched_lag_limit_ms", lag_limit),
                (
                    "missed_arrivals_count",
                    backlog.map_or(0.0, |ol| ol.missed as f64),
                ),
            ]),
            ..Default::default()
        },
        remedy: remedy("client_bound", variant),
    })
}

/// What a finding rests on, beside a client whose scheduling lag (p99) could add to the
/// timing it reads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Basis {
    /// Counts and rejections — failures, throttled responses, pages per listing, reused
    /// connections, re-read bytes, a share of time two inflated times keep alike: a busy
    /// client cannot make them.
    Count,
    /// A typical request's time (a mean or a median, ms): the lag adds at most its p99 to it.
    Typical(f64),
    /// One request's extreme beyond its peers (ms): the lag's own tail, past its p99, could
    /// add as much.
    Tail(f64),
}

/// How many times the lag (p99) a [`Basis::Typical`] time must be to stand.
const TYPICAL_LAG_FACTOR: f64 = 2.0;
/// How many times the lag (p99) a [`Basis::Tail`] excess must be to stand.
const LAG_DWARF_FACTOR: f64 = 10.0;

/// What finding `f` rests on ([`Basis`]). A timing finding with a value missing has nothing to
/// stand on; a code this does not know is timing too.
fn basis(f: &Finding) -> Basis {
    let v = |k: &str| f.evidence.values.get(k).copied();
    let or0 = |x: Option<f64>| Basis::Typical(x.unwrap_or(0.0));
    match f.code.as_str() {
        "errors" | "throttling" | "rate_limit" | "key_limit" | "repeated_reads"
        | "metadata_cost" | "client_bound" | "invalid_run" => Basis::Count,
        // A pool that reused few connections is a count; a share of time spent dialing, when
        // most were reused, is the dials' time.
        "cold_connections" if v("reuse_ratio").is_some_and(|r| r < REUSE_FLOOR_RATIO) => {
            Basis::Count
        }
        "cold_connections" => or0(["dns_p50_ms", "tcp_p50_ms", "tls_p50_ms"]
            .iter()
            .map(|k| v(k))
            .sum::<Option<f64>>()),
        // Operations that failed with a timeout are failures (C4, 11.1).
        "hung_requests" if v("timeouts_count").is_some_and(|n| n > 0.0) => Basis::Count,
        "hung_requests" => Basis::Tail(
            v("slowest_request_ms")
                .zip(v("median_request_ms"))
                .map_or(0.0, |(s, m)| s - m),
        ),
        "tail_stragglers" => Basis::Tail(
            v("straggler_ttfb_ms")
                .zip(v("typical_ttfb_ms"))
                .map_or(0.0, |(s, t)| s - t),
        ),
        // Streams that share a cap spend their time moving bytes (macOS CI: a lag of 5.06 ms
        // dropped the cap of transfers that take a quarter second).
        "bandwidth_cap" => or0(v("typical_transfer_ms")),
        // A part's (or a single PUT's) request, not its send: the send ends when the socket
        // buffers take the body, and a slow reader shows the rest as the wait for the
        // response (`lab://uplink`: 34–51 ms of send in a 250 ms part; C2, 11.1: a 2 s PUT
        // had no value at all, and was dropped at a lag of 6 ms).
        "slow_multipart" => or0(v("part_ms_mean").or(v("put_ms_mean"))),
        // Ranges: the round trip each pays (macOS CI: a lag of 5.38 ms dropped first bytes of
        // ~20 ms); a large read: its body at one stream's rate.
        // How many reads wait in line is a count.
        "serial_reads" => Basis::Count,
        "small_ranges" => or0(v("mean_ttfb_ms").or_else(|| {
            v("mean_request_bytes")
                .zip(v("stream_bytes_per_s").filter(|r| *r > 0.0))
                .map(|(b, r)| b / r * 1000.0)
        })),
        _ => Basis::Typical(0.0),
    }
}

/// The delay a timing finding attributes to the service: what a saturated client's scheduling
/// lag would have to explain. `None` for a finding that counts.
#[cfg(test)]
fn excess_latency_ms(f: &Finding) -> Option<f64> {
    match basis(f) {
        Basis::Count => None,
        Basis::Typical(ms) | Basis::Tail(ms) => Some(ms),
    }
}

/// Whether finding `f` stands beside a saturated client whose scheduling lag (p99) is
/// `lag_ms` — one rule (§2, 11.1; 11.0 had grown an exception per CI failure): a count
/// stands; a timing finding stands when the delay it reports dwarfs what the lag can add:
/// [`TYPICAL_LAG_FACTOR`] times for a typical request, [`LAG_DWARF_FACTOR`] times for one
/// request's extreme (a 300 ms straggler is not a 7 ms poll delay).
fn survives_saturated_client(f: &Finding, lag_ms: f64) -> bool {
    let lag = lag_ms.max(1.0);
    match basis(f) {
        Basis::Count => true,
        Basis::Typical(ms) => ms > TYPICAL_LAG_FACTOR * lag,
        Basis::Tail(ms) => ms > LAG_DWARF_FACTOR * lag,
    }
}

/// All findings of a run, one per code, most severe first, with each remedy's next command.
pub(crate) fn derive(run: &Run) -> Vec<Finding> {
    let r = &run.report;
    let c = Ctx {
        run,
        r,
        network: r.target.scheme != "memory" && r.target.scheme != "fs",
    };
    let mut out: Vec<Finding> = Vec::new();
    let (thr, random) = throttle_family(&c);
    let cuts = client_cuts(&c);
    out.extend(errors(&c, random, cuts.as_ref()));
    out.extend(thr);
    // The queueing form of `throttling` reads the requests' timing alone: only when nothing
    // was rejected (one finding per code), and never on a run whose CPU set the pace. A lag
    // alone does not switch it off (U5, 11.1): the wait is judged against it in [`queueing`].
    let queue = (!cpu_bound(r) && !out.iter().any(|f| f.code == "throttling"))
        .then(|| queueing(&c))
        .flatten();
    // A service that queues is the bound, not the workers an open loop fell behind; a lag
    // stays a caveat on its timing.
    let client = if queue.is_some() && !lag_bound(r) {
        None
    } else {
        let window = (0, (r.run.window_s * 1e6).ceil() as i64);
        let growth = (backlog(r).is_some() && !client_busy(r))
            .then(|| {
                super::limits::ttfb_growth(
                    &run.reqs,
                    window,
                    r.self_stats.sched_lag_p99_ms.map(|ms| ms * 1e3),
                )
            })
            .flatten();
        client_bound(&c, growth.as_ref())
    };
    out.extend(queue);
    let (cap, capped) = bandwidth_cap(&c).unzip();
    let have_cap = cap.is_some();
    out.extend(cap);
    out.extend(hung_requests(&c, capped, cuts.as_ref()));
    out.extend(tail_stragglers(&c));
    out.extend(small_ranges(&c, have_cap));
    out.extend(slow_multipart(&c));
    out.extend(metadata_cost(&c));
    out.extend(cold_connections(&c));
    out.extend(repeated_reads(&c));
    out.extend(serial_reads(&c));
    // A saturated client makes latency findings unreliable (T7): the findings that read the
    // server's timing are dropped unless the delay they report dwarfs what the client's own
    // scheduling lag can add ([`survives_saturated_client`]). An open loop that only fell
    // behind its workers, with the client idle, filters nothing (C1, 11.1: `lab://listing
    // --rate 100` lost `metadata_cost`). A lag alone is a caveat under what else was found.
    if let Some(mut cb) = client {
        if client_busy(r) {
            let lag_ms = r.self_stats.sched_lag_p99_ms.unwrap_or(0.0);
            out.retain(|f| survives_saturated_client(f, lag_ms));
        }
        if lag_bound(r) && !out.is_empty() {
            cb.severity = Severity::Info;
        }
        out.push(cb);
    }
    rank(&mut out);
    // `client_bound` has nothing to prove and its numbers are on the page that shows it: no
    // `next` that loops back to it (U8, 11.1); its remedy says what to do.
    for f in &mut out {
        f.remedy.next = (f.code != "client_bound").then(|| next_command(&r.run.id, f));
    }
    let (kept, _) = validity(r, out);
    kept
}

/// The objective the remedy of finding `code` is proved on, when it is not prove's default
/// (goodput): `p99` for an in-flight or rate limit. Capping the requests in flight takes the
/// throttled operations' retry backoffs out of the tail, but cannot raise goodput while spare
/// workers already keep the service at its limit.
pub(crate) fn proof_objective(code: &str) -> Option<&'static str> {
    matches!(code, "throttling" | "rate_limit").then_some("p99")
}

/// The findings worth a proof (W1, 11.0): those whose next command proves a remedy, in rank
/// order, the low-confidence ones after the rest. A low-confidence finding is a lead, proved
/// only when nothing better is offered: 10.1's `run --prove` took the first provable finding whatever its
/// confidence, and on `lab://noisy` spent 12 pairs (71 s) proving a low-confidence
/// `throttling` before the high-confidence `errors`. The rank (severity, then cost) decides
/// among the rest: a short throttled run's high-confidence `cold_connections` does not go
/// before its `throttling`. A short throttled run whose one finding is a low-confidence
/// `throttling` still proves it: its own next step says so.
pub(crate) fn proof_candidates(findings: &[Finding]) -> Vec<&Finding> {
    let mut c: Vec<&Finding> = findings
        .iter()
        .filter(|f| {
            f.remedy
                .next
                .as_deref()
                .is_some_and(|n| n.starts_with("oprobe prove"))
        })
        .collect();
    // Stable: the rank order holds within the leads and within the rest.
    c.sort_by_key(|f| f.confidence == Confidence::Low);
    c
}

/// The next command of a finding: `oprobe prove RUN CODE` (with the objective it is proved
/// on) when the remedy is a change of the operator, else where to look. A remedy that is not a
/// layer (`key_limit`: the key layout; a bandwidth cap on reads) has nothing to prove: the
/// hot keys and the cap are in `show --detail`.
pub(crate) fn next_command(run_id: &str, f: &Finding) -> String {
    match f.code.as_str() {
        "errors" if f.remedy.path.is_none() => format!("oprobe show {run_id} --by api"),
        _ if !f.remedy.provable() => format!("oprobe show {run_id} --detail"),
        code => match proof_objective(code) {
            Some(obj) => format!("oprobe prove {run_id} {code} --objective {obj}"),
            None => format!("oprobe prove {run_id} {code}"),
        },
    }
}

/// Why a run cannot be judged on performance: it is invalid (no operation completed, more
/// failed than a run is judged at for reasons other than throttling — T10), or it is partial and
/// too short to judge.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Validity {
    pub invalid: Option<String>,
    /// It is the failures that make it so.
    pub failing: bool,
    /// Performance findings are suppressed.
    pub suppress: bool,
    /// A partial run long enough to judge: it keeps the findings it is sure of (medium or
    /// high confidence) and drops the low-confidence leads, which needed the rest of the window.
    pub confident_only: bool,
}

impl Validity {
    /// Why the run cannot be judged on performance (invalid, or partial and too short), or
    /// `None` for a run that can: `prove` refuses such a run, and no finding suggests it.
    pub(crate) fn unjudged(&self, r: &Report) -> Option<String> {
        if let Some(why) = &self.invalid {
            return Some(why.clone());
        }
        let p = r.run.partial.as_ref().filter(|_| self.suppress)?;
        Some(format!(
            "it is partial ({} after {:.1} s of the {:.1} s window)",
            p.reason.describe(),
            p.measured_s,
            r.workload.duration_s
        ))
    }
}

/// The remedies that give a failed request another attempt.
pub(crate) const WANTS_RETRIES: [&str; 2] = ["layers.retry", "layers.retry.max_times"];

/// Whether `f` is transient failures that no retry, or too few, recovered.
fn is_want_of_retries(f: &Finding) -> bool {
    f.code == "errors" && (f.remedy.path.as_deref()).is_some_and(|p| WANTS_RETRIES.contains(&p))
}

/// Whether so many operations of the run fail, for want of a retry, that the failures are all
/// that can be judged of it.
pub(crate) fn wants_retries(r: &Report) -> bool {
    !r.is_trace() && run_validity(r).failing && r.findings.iter().any(is_want_of_retries)
}

/// The run's [`Validity`].
pub(crate) fn run_validity(r: &Report) -> Validity {
    use crate::analysis::diagnosis::MAX_ERROR_RATIO;
    let s = &r.summary;
    let window = r.run.window_s;
    let failed = non_throttle_failures(r);
    let error_ratio = failed as f64 / s.ops.max(1) as f64;
    let invalid = if s.ops == 0 {
        Some("no operation completed in the measurement window".to_owned())
    } else if !r.is_trace() && error_ratio > MAX_ERROR_RATIO {
        Some(format!(
            "{:.1}% of operations failed for reasons other than throttling (a run is judged at {}% or fewer), so latency and throughput describe failures",
            error_ratio * 100.0,
            MAX_ERROR_RATIO * 100.0
        ))
    } else if !r.is_trace()
        && r.workload.warmup_s > 0.0
        && window < r.workload.warmup_s
        // A warm-up the operator's layers need (`tail_cut`, 9.10 V1) is not a misconfigured one.
        && r.spec.profile.operator.layer_warmup().is_none_or(|need| {
            r.workload.warmup_s > need.as_secs_f64() + 1e-6
        })
    {
        Some(format!(
            "the measurement window ({window:.1} s) is shorter than the warmup ({:.1} s)",
            r.workload.warmup_s
        ))
    } else {
        None
    };
    let too_short = window < r.workload.warmup_s.max(1.0);
    // A budget or Ctrl-C cuts a window that was measuring fine: a second or more of it is
    // judged (10.0 P2.2). A fatal error is not.
    let partial = r.run.partial.as_ref();
    let cut = partial.is_some_and(|p| p.reason == crate::model::PartialReason::Error || too_short);
    let suppress = invalid.is_some() || cut;
    let failing = s.ops > 0 && invalid.is_some() && error_ratio > MAX_ERROR_RATIO && !cut;
    Validity {
        failing,
        invalid,
        suppress,
        confident_only: partial.is_some() && !suppress,
    }
}

/// Apply the run's [`Validity`] to `findings`: performance findings are dropped when the run
/// cannot be judged, and `invalid_run` says why. It leads, and no finding suggests `prove`
/// (which refuses such a run): a limit seen in a broken run is a lead, not a remedy to size.
/// Idempotent.
pub(crate) fn validity(r: &Report, findings: Vec<Finding>) -> (Vec<Finding>, Validity) {
    let v = run_validity(r);
    let mut out: Vec<Finding> = findings
        .into_iter()
        .filter(|f| f.code != "invalid_run")
        .filter(|f| !v.suppress || VALID_ON_BROKEN_RUNS.contains(&f.code.as_str()))
        .filter(|f| {
            !v.confident_only
                || f.confidence != Confidence::Low
                || VALID_ON_BROKEN_RUNS.contains(&f.code.as_str())
        })
        .collect();
    rank(&mut out);
    let Some(why) = v.unjudged(r) else {
        return (out, v);
    };
    // The reason the run cannot be judged comes first, and nothing points at `prove`: but of a
    // run that fails for want of a retry, that is the reason, and `prove` can show the remedy
    // (18.4 named `layers.retry` and then refused to prove it).
    let first = v.failing && out.first().is_some_and(is_want_of_retries);
    for f in out.iter_mut().skip(usize::from(first)) {
        if f.remedy
            .next
            .as_deref()
            .is_some_and(|n| n.starts_with("oprobe prove"))
        {
            f.remedy.next = None;
        }
    }
    let mut rem = remedy("invalid_run", None);
    rem.next = Some(format!("oprobe show {} --detail", r.run.id));
    out.insert(
        usize::from(first),
        Finding {
            code: "invalid_run".into(),
            severity: Severity::Warning,
            confidence: Confidence::High,
            cause: format!("The run cannot be judged on performance: {why}."),
            evidence: Evidence {
                text: format!(
                    "{} operations, {} failed ({} throttled out of retries), {:.1} s measured after a {:.1} s warmup",
                    r.summary.ops,
                    r.summary.failed_ops,
                    r.summary.failed_ops - non_throttle_failures(r),
                    r.run.window_s,
                    r.workload.warmup_s
                ),
                values: values(&[
                    ("error_ratio", r.summary.error_rate),
                    ("window_s", r.run.window_s),
                ]),
                ..Default::default()
            },
            remedy: rem,
        },
    );
    (out, v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::analysis::simulate::tests::straggler_run;

    /// Throttling is judged by what it costs: failed operations and retry backoff, not the
    /// mere presence of 429/503 (the demo's 0.3 % throttled requests absorbed by retries).
    #[test]
    fn throttling_severity_follows_its_cost() {
        let max = 0.01;
        assert_eq!(throttle_severity(0.0, 0.01, max), Severity::Info);
        assert_eq!(throttle_severity(0.0, 0.2, max), Severity::Warning);
        assert_eq!(throttle_severity(0.001, 0.0, max), Severity::Warning);
        assert_eq!(throttle_severity(0.02, 0.0, max), Severity::Critical);
        assert_eq!(throttle_severity(0.0, 0.7, max), Severity::Critical);
    }

    /// A saturated client distorts timing, not counts: a run that opened a connection for
    /// most requests, or read the same bytes again and again, says so however busy the client
    /// was (10.0: `--set http.keep_alive=false` on the lab found only `client_bound`, at 0 %
    /// reuse — opening a connection per request is itself what kept the client busy).
    #[test]
    fn counted_findings_survive_a_saturated_client() {
        let f = |code: &str, vals: &[(&str, f64)]| Finding {
            code: code.into(),
            evidence: Evidence {
                values: values(vals),
                ..Default::default()
            },
            ..Default::default()
        };
        let lag = 5.0;
        assert!(survives_saturated_client(
            &f("cold_connections", &[("reuse_ratio", 0.0)]),
            lag
        ));
        // A share of time alone is timing: it falls with the rest.
        assert!(!survives_saturated_client(
            &f(
                "cold_connections",
                &[("reuse_ratio", 0.95), ("connect_ratio", 0.3)]
            ),
            lag
        ));
        assert!(survives_saturated_client(&f("repeated_reads", &[]), lag));
    }

    #[test]
    fn findings_of_one_severity_rank_by_cost() {
        let f = |code: &str, sev, cost: Option<f64>| Finding {
            code: code.into(),
            severity: sev,
            evidence: Evidence {
                values: cost.map(|c| values(&[(COST_KEY, c)])).unwrap_or_default(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut v = vec![
            f("errors", Severity::Warning, None),
            f("throttling", Severity::Warning, Some(0.15)),
            f("tail_stragglers", Severity::Warning, Some(0.4)),
            f("cold_connections", Severity::Critical, None),
        ];
        rank(&mut v);
        let codes: Vec<&str> = v.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(
            codes,
            [
                "cold_connections",
                "tail_stragglers",
                "throttling",
                "errors"
            ]
        );
    }

    /// A complete, empty report as JSON (every field present).
    pub(crate) fn empty_report_json() -> serde_json::Value {
        let r = crate::model::Report {
            schema: crate::model::REPORT_SCHEMA.into(),
            run: Default::default(),
            spec: Default::default(),
            capacity: Default::default(),
            target: crate::model::TargetInfo {
                scheme: "s3".into(),
                display: "s3://bkt/x".into(),
                ..Default::default()
            },
            workload: crate::model::WorkloadInfo {
                preset: "range-reads".into(),
                duration_s: 5.0,
                ..Default::default()
            },
            effective_write: Default::default(),
            verdict: Default::default(),
            summary: Default::default(),
            stages: Default::default(),
            apis: vec![],
            verbs: vec![],
            connections: Default::default(),
            network: Default::default(),
            resilience: Default::default(),
            bytes: Default::default(),
            cache: Default::default(),
            integrity: Default::default(),
            self_stats: Default::default(),
            schedule: Default::default(),
            dimensions: Default::default(),
            sampling: Default::default(),
            open_loop: None,
            timeline: vec![],
            heatmap: Default::default(),
            latency_histogram: Default::default(),
            findings: vec![],
            slowest: vec![],
            cleanup: Default::default(),
            replay: None,
            recorded_workload: None,
            units: Vec::new(),
            warnings: vec![],
        };
        serde_json::to_value(r).unwrap()
    }

    fn base() -> Run {
        let mut run = straggler_run();
        run.report.run.id = "r1".into();
        run.report.run.window_s = 5.0;
        run.report.connections.requests = 1000;
        run
    }

    /// Requests stuck in their body are `hung_requests`': they neither count as stragglers nor
    /// give them their number (macOS CI: 13 hung and 13 delayed were "26 stragglers", sure).
    #[test]
    fn requests_stuck_in_their_body_are_not_stragglers() {
        let mut run = base();
        let slow: Vec<usize> = (0..run.reqs.len()).filter(|i| i % 40 == 7).collect();
        let waiting = slow.len().div_ceil(2);
        for i in &slow[waiting..] {
            let q = &mut run.reqs[*i];
            let total = q.total_us();
            q.ttfb_us = 9_000;
            q.body_us = (total - 9_000) as _;
        }
        let f = derive(&run);
        let t = f.iter().find(|x| x.code == "tail_stragglers").unwrap();
        assert_eq!(t.confidence, Confidence::Medium, "{t:#?}");
        assert!(
            t.evidence.text.starts_with(&format!("{waiting} GetObject")),
            "{t:#?}"
        );
    }

    /// Too few for the operations' p99, but a page of five meets one often enough to set its own
    /// (18.0 found nothing: 0.3 % of the requests made the pages' p99 17 times their p50).
    #[test]
    fn rare_stragglers_that_set_the_p99_of_a_unit_of_work_are_found() {
        let mut run = base();
        for (i, o) in run.ops.iter_mut().enumerate().filter(|(i, _)| i % 40 == 7) {
            if i % 320 != 7 {
                o.latency_us = 10_000;
                run.reqs[i].ttfb_us = 9_000;
            }
        }
        run.report.summary.latency = Default::default();
        let found = |run: &Run| (derive(run).into_iter()).find(|x| x.code == "tail_stragglers");
        assert!(found(&run).is_none(), "an operation's p99 is a typical one");
        run.report.units = vec![crate::trace::UnitStats {
            label: "page".into(),
            units_count: 200,
            p50_ms: 20.0,
            p99_ms: 850.0,
            mean_ms: 37.0,
            ops_per_unit: 5.0,
            ..Default::default()
        }];
        let t = found(&run).expect("the pages' p99 is theirs");
        assert!(
            t.evidence.text.contains("`page` p50 20.0ms · p99 850ms"),
            "{}",
            t.evidence.text
        );
        // A few units have no p99 to speak of.
        run.report.units[0].units_count = 20;
        assert!(found(&run).is_none());
    }

    /// A wait that the client's own stalls could make is a lead; one far beyond them stands.
    #[test]
    fn stragglers_a_client_stall_could_make_are_a_lead() {
        let sure = |stalled_ms: f64| {
            let mut run = base();
            run.report.self_stats.client_stalled_ms = stalled_ms;
            derive(&run)
                .into_iter()
                .find(|x| x.code == "tail_stragglers")
                .unwrap()
                .confidence
        };
        assert_eq!(sure(0.0), Confidence::High);
        // The stragglers wait some 830 ms longer than their peers.
        assert_eq!(sure(200.0), Confidence::High);
        assert_eq!(sure(900.0), Confidence::Low);
    }

    #[test]
    fn stragglers_name_tail_cut_and_no_number() {
        let run = base();
        let f = derive(&run);
        let t = f
            .iter()
            .find(|x| x.code == "tail_stragglers")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert_eq!(t.remedy.path.as_deref(), Some("layers.tail_cut"));
        assert_eq!(
            t.remedy.next.as_deref(),
            Some("oprobe prove r1 tail_stragglers")
        );
        assert!(!t.evidence.op_ids.is_empty());
        assert!(!t.remedy.text.chars().any(|c| c.is_ascii_digit()), "{t:#?}");
    }

    #[test]
    fn a_changing_rate_and_one_rate_agree_across_the_halves() {
        use HypothesisKind::*;
        assert!(same_finding(TimeVarying, RateLimit));
        assert!(same_finding(RateLimit, TimeVarying));
        assert!(same_finding(KeyLimit, KeyLimit));
        assert!(!same_finding(InflightLimit, RateLimit));
        assert!(!same_finding(TimeVarying, InflightLimit));
    }

    /// A configured `TailCutLayer` does not hide stragglers it let through: they are still a
    /// finding (9.9 dropped the finding whenever the layer was configured, so a run of a
    /// proven `op.toml` read "No finding" with p99 unchanged, V2). OpenDAL 0.60's layer acts
    /// from its first samples, so a short warm-up is judged too (0.59 ignored its first 10 s).
    #[test]
    fn stragglers_past_a_configured_tail_cut_are_still_a_finding() {
        let mut run = base();
        run.report.spec.profile.operator.layers.tail_cut = Some(Default::default());
        for warmup_s in [2.0, 0.5] {
            run.report.workload.warmup_s = warmup_s;
            let f = derive(&run);
            let t = f
                .iter()
                .find(|x| x.code == "tail_stragglers")
                .unwrap_or_else(|| panic!("{f:#?}"));
            assert!(t.cause.contains("TailCutLayer"), "{}", t.cause);
        }
    }

    /// A configured `TailCutLayer` whose deadline sits above the stragglers cuts none of them:
    /// they are still a finding (9.10 replayed the configured deadline, cut nothing, and read
    /// "No finding" with p99 unchanged, 9.11 A2).
    #[test]
    fn stragglers_under_a_too_loose_tail_cut_are_still_a_finding() {
        let mut run = base();
        let loose: crate::operator::TailCut =
            toml::from_str("min_deadline = \"1h\"\nmax_deadline = \"2h\"").unwrap();
        run.report.spec.profile.operator.layers.tail_cut = Some(loose);
        run.report.workload.warmup_s = 2.0;
        let f = derive(&run);
        let t = f
            .iter()
            .find(|x| x.code == "tail_stragglers")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert!(t.cause.contains("TailCutLayer"), "{}", t.cause);
    }

    /// Through a transport the layer only wraps, an upload's slow "first byte" includes its
    /// own connect and send: as `hung_requests` does, `tail_stragglers` does not read it as
    /// the server's straggling, while the same tail of requests without a body still is.
    #[test]
    fn slow_uploads_through_a_kept_transport_are_not_stragglers() {
        let kept = |run: &mut Run, bytes_up: u64| {
            for q in run.reqs.iter_mut() {
                (q.conn_id, q.status, q.bytes_up) = (0, 200, bytes_up);
            }
        };
        let mut upload = base();
        kept(&mut upload, 8 << 20);
        let f = derive(&upload);
        assert!(!f.iter().any(|x| x.code == "tail_stragglers"), "{f:#?}");
        let mut reads = base();
        kept(&mut reads, 0);
        let f = derive(&reads);
        assert!(f.iter().any(|x| x.code == "tail_stragglers"), "{f:#?}");
    }

    #[test]
    fn stragglers_name_every_affected_api() {
        let mut run = base();
        // Alternate blocks of 40 requests between two APIs: both get their stragglers.
        for (i, q) in run.reqs.iter_mut().enumerate() {
            if (i / 40) % 2 == 1 {
                q.api = crate::trace::Api::HeadObject;
            }
        }
        let f = derive(&run);
        let t = f
            .iter()
            .find(|x| x.code == "tail_stragglers")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert!(
            t.cause.contains("GetObject") && t.cause.contains("HeadObject"),
            "{}",
            t.cause
        );
        assert!(t.cause.contains(" and "), "{}", t.cause);
        assert!(
            t.evidence.text.contains("GetObject stragglers")
                && t.evidence.text.contains("HeadObject stragglers"),
            "{}",
            t.evidence.text
        );
        assert_eq!(t.evidence.values["affected_apis_count"], 2.0);
    }

    #[test]
    fn sampled_rows_are_weighted_by_what_they_stand_for() {
        // 1 000 kept rows of 10 000 operations: the 25 slowest kept always, the rest a sample.
        let mut run = base();
        run.report.sampling = crate::model::Sampling {
            seen_ops_count: 10_000,
            kept_ops_count: 1000,
            kept_ratio: 0.1,
            always_kept_ops_count: 25,
            ..Default::default()
        };
        let w = run.op_weights();
        // op 8 is a straggler (row 7): it stands for itself.
        assert!(!w.contains_key(&8));
        assert!((w[&1] - 9975.0 / 975.0).abs() < 1e-9, "{}", w[&1]);
        // With the timeline's exact counts: per interval (2 000 operations, 200 rows, 5 of
        // them stragglers).
        run.report.timeline = (0..5)
            .map(|i| crate::trace::TimelinePoint {
                t_s: f64::from(i),
                len_s: 1.0,
                ops_count: 2000,
                ..Default::default()
            })
            .collect();
        let w = run.op_weights();
        assert!((w[&1] - 1995.0 / 195.0).abs() < 1e-9, "{}", w[&1]);
        // Weighted, the stragglers are 0.25 % of the operations, not 2.5 % of the rows: the
        // p99 is a typical operation, and there is no tail to cut.
        assert!(!derive(&run).iter().any(|x| x.code == "tail_stragglers"));
    }

    #[test]
    fn repeated_reads_count_requests_per_thousand_reads() {
        let mut run = base();
        run.report.workload.access = "zipf(1.2)".into();
        run.report.workload.mix = vec![crate::model::MixEntry {
            weight: 1,
            op: "read".into(),
            ..Default::default()
        }];
        let f = derive(&run);
        let rr = f
            .iter()
            .find(|x| x.code == "repeated_reads")
            .unwrap_or_else(|| panic!("{f:#?}"));
        let saved = rr.evidence.values["saved_requests_per_1k_ops_mean"];
        // The text and the labelled value name the same unit and print the same number.
        let n = crate::model::group_thousands(saved, 0);
        assert!(
            rr.evidence.text.contains(&format!(
                "{n} requests per 1\u{202f}000 successful read operations"
            )),
            "{}",
            rr.evidence.text
        );
        let l = rr.evidence.labelled();
        assert_eq!(
            l[0],
            ("Requests saved per 1\u{202f}000 reads".to_owned(), n)
        );
        assert_eq!(rr.remedy.path.as_deref(), Some("layers.cache"));
        // The same small reads of 4 MiB objects: `CacheLayer` caches the chunks they touch,
        // so the cache is still the remedy (9.x's whole-object `FoyerLayer` did not fit).
        run.report.workload.dataset.object_size_bytes = 4 << 20;
        let f = derive(&run);
        let rr = f.iter().find(|x| x.code == "repeated_reads").unwrap();
        assert_eq!(rr.remedy.path.as_deref(), Some("layers.cache"));
        // Of 5 GiB objects, a read at another offset touches another chunk: it is no repeat
        // (11.2: hits were keyed by object, and every read after the first was one).
        run.report.workload.dataset.object_size_bytes = 5 << 30;
        assert!(!derive(&run).iter().any(|x| x.code == "repeated_reads"));
        assert!(crate::analysis::simulate::sized_cache(&run).is_ok());
        // Each read the whole 5 GiB object: no in-memory cache holds one, the replay saves
        // nothing, and there is no finding (nor a cache `prove` would size, 9.2).
        for o in run.ops.iter_mut().filter(|o| o.verb.starts_with("read")) {
            o.bytes = 5 << 30;
        }
        assert!(!derive(&run).iter().any(|x| x.code == "repeated_reads"));
        let why = crate::analysis::simulate::sized_cache(&run).unwrap_err();
        assert!(why.contains("5GiB"), "{why}");
        assert!(crate::analysis::simulate::sized_cache(&run).is_err());
    }

    #[test]
    fn stragglers_are_found_with_opendal_default_retry() {
        // OpenDAL's default backoff (1 s, no jitter) would make a cut request slower: the
        // detection uses the remedy's own short backoff.
        let mut run = base();
        run.report.spec.profile.operator.layers.retry = Some(crate::operator::Retry::default());
        assert!(derive(&run).iter().any(|x| x.code == "tail_stragglers"));
    }

    #[test]
    fn a_backoff_tail_is_not_stragglers() {
        let mut run = base();
        for o in run.ops.iter_mut().filter(|o| o.latency_us > 500_000) {
            o.breakdown.retry_us = o.latency_us - 10_000;
            o.breakdown.backend_us = 10_000;
        }
        for q in run.reqs.iter_mut().filter(|q| q.total_us > 500_000) {
            q.total_us = 10_000;
            q.ttfb_us = 9_990;
        }
        assert!(!derive(&run).iter().any(|x| x.code == "tail_stragglers"));
        let split = tail_split(&run);
        assert_eq!(split[0].0, "backoff", "{split:?}");
    }

    fn throttled(kind: HypothesisKind, explains: f64, conf: Confidence) -> Run {
        let mut run = base();
        run.report.resilience.throttled_responses = 100;
        // Every throttled response was retried.
        run.report.resilience.retries = 100;
        // Throttling that costs: most of the operation time is retry backoff (critical).
        run.report.stages.shares.retry_ratio = 0.6;
        run.report.capacity.hypotheses = vec![Hypothesis {
            kind,
            explains_ratio: explains,
            confidence: conf,
            selected: true,
            params: super::super::hypothesis::HypothesisParams {
                ceiling_inflight_count: Some(24),
                ..Default::default()
            },
            ..Default::default()
        }];
        run
    }

    #[test]
    fn throttling_names_the_concurrent_limit_and_its_model() {
        let run = throttled(HypothesisKind::InflightLimit, 0.95, Confidence::High);
        let f = derive(&run);
        assert_eq!(f[0].code, "throttling", "{f:#?}");
        assert_eq!(
            f[0].remedy.path.as_deref(),
            Some("layers.concurrent_limit.http")
        );
        assert_eq!(f[0].remedy.with, vec!["layers.retry.jitter"]);
        assert!(f[0].remedy.sized);
        assert_eq!(f[0].evidence.values["fitted_inflight_count"], 24.0);
        assert!(!f[0].cause.contains("24"));
    }

    /// A1: the throttling is charged with the backoff after its 429/503 only, not with the
    /// backoff after 5xx (9.3.3: 7 throttled responses beside 16 server errors were "87% of
    /// operation time in retry backoff after 429/503", Critical).
    #[test]
    fn throttling_is_charged_only_with_its_own_backoff() {
        let mut run = throttled(HypothesisKind::InflightLimit, 0.95, Confidence::High);
        run.report.resilience.throttled_responses = 7;
        run.report.resilience.retries = 23;
        run.report.stages.shares.retry_ratio = 0.87;
        let f = derive(&run);
        let t = f.iter().find(|x| x.code == "throttling").unwrap();
        let own = 0.87 * 7.0 / 23.0;
        assert!((t.evidence.values["retry_ratio"] - own).abs() < 1e-9);
        assert!(
            t.cause
                .starts_with("26% of operation time is spent in retry backoff after 429/503"),
            "{}",
            t.cause
        );
    }

    /// The cause (the headline) leads with what throttling costs, not the share of requests.
    #[test]
    fn the_throttling_cause_leads_with_its_cost() {
        let mut run = throttled(HypothesisKind::InflightLimit, 0.95, Confidence::High);
        run.report.connections.requests = 10_000;
        let f = derive(&run);
        assert!(
            f[0].cause
                .starts_with("60% of operation time is spent in retry backoff after 429/503: "),
            "{}",
            f[0].cause
        );
        assert!(
            f[0].cause.contains("throttled 1.0% of requests"),
            "{}",
            f[0].cause
        );
        // Absorbed at no cost: said so.
        run.report.stages.shares.retry_ratio = 0.001;
        let f = derive(&run);
        let t = f.iter().find(|x| x.code == "throttling").unwrap();
        assert_eq!(
            t.cause,
            "The service throttled 1.0% of requests (429/503); retries absorbed them at under 1% of operation time."
        );
    }

    #[test]
    fn high_confidence_needs_the_model_to_explain_most_of_it() {
        let run = throttled(HypothesisKind::InflightLimit, 0.45, Confidence::High);
        assert_eq!(derive(&run)[0].confidence, Confidence::Low);
        let run = throttled(HypothesisKind::InflightLimit, 0.6, Confidence::High);
        assert_eq!(derive(&run)[0].confidence, Confidence::Medium);
        // A rounding error below a threshold is the threshold (no flips between runs).
        let run = throttled(HypothesisKind::InflightLimit, 0.5 - 1e-12, Confidence::High);
        assert_eq!(derive(&run)[0].confidence, Confidence::Medium);
    }

    #[test]
    fn rate_and_key_limits_get_their_own_codes() {
        let run = throttled(HypothesisKind::RateLimit, 0.9, Confidence::High);
        assert_eq!(derive(&run)[0].code, "rate_limit");
        let run = throttled(HypothesisKind::KeyLimit, 0.9, Confidence::High);
        let f = derive(&run);
        assert_eq!(f[0].code, "key_limit");
        assert!(f[0].remedy.path.is_none());
    }

    #[test]
    fn random_throttling_is_errors_not_a_limit() {
        let mut run = throttled(HypothesisKind::None, 0.0, Confidence::High);
        run.report.resilience.server_errors = 20;
        let f = derive(&run);
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert_eq!(e.remedy.path.as_deref(), Some("layers.retry.min_delay"));
        assert_eq!(e.remedy.with, ["layers.retry.jitter"]);
        // Constant throttling selected without high confidence is no evidence of randomness
        // (it has the fewest parameters, so it wins whenever nothing else is shown): the
        // 429/503 stay `throttling`.
        let run = throttled(HypothesisKind::None, 0.0, Confidence::Medium);
        let f = derive(&run);
        let t = f.iter().find(|x| x.code == "throttling").unwrap();
        assert_eq!(t.confidence, Confidence::Low);
        assert!(!f.iter().any(|x| x.code == "errors"), "{f:#?}");
    }

    /// macOS CI (9.2): a 1 s run of 8 workers against a limit of 2 in flight. The first burst
    /// was rejected, the six rejected workers slept through the window in their 1 s backoff,
    /// and two workers ran alone below the limit: a handful of 503s, all at once. The
    /// findings were `client_bound` and `errors`, with no `throttling`.
    #[test]
    fn a_few_throttled_responses_in_one_burst_are_throttling_never_errors() {
        let (mut reqs, mut ops) = (Vec::new(), Vec::new());
        let mut id = 0u64;
        let mut push = |t_us: i64, status: u16, reqs: &mut Vec<ReqRow>, ops: &mut Vec<_>| {
            id += 1;
            let mut q = crate::analysis::outliers::test_req(t_us, 5_000);
            q.op_id = id;
            q.status = status;
            if status == 503 {
                (q.ttfb_us, q.total_us) = (300, 310);
            }
            let mut o = crate::analysis::simulate::tests::op(id, t_us, q.total_us);
            o.throttled = status == 503;
            reqs.push(q);
            ops.push(o);
        };
        // The burst: 8 arrivals within 70 µs, the limit admits two.
        for w in 0..8i64 {
            push(w * 10, if w < 2 { 200 } else { 503 }, &mut reqs, &mut ops);
        }
        // Two workers alone for the rest of the second.
        for i in 1..190i64 {
            for w in 0..2i64 {
                push(i * 5_100 + w * 10, 200, &mut reqs, &mut ops);
            }
        }
        for saturated in [false, true] {
            let mut run = with_capacity(base(), reqs.clone(), ops.clone());
            run.report.resilience.throttled_responses = 6;
            run.report.resilience.status_503 = 6;
            // Their retries ran out past the window's end.
            run.report.summary.failed_ops = 6;
            run.report
                .resilience
                .error_classes
                .insert("rate_limited".into(), 6);
            run.report.self_stats.client_saturated = saturated;
            let f = derive(&run);
            let codes: Vec<&str> = f.iter().map(|x| x.code.as_str()).collect();
            assert!(
                codes.contains(&"throttling"),
                "{codes:?}\n{:#?}",
                run.report.capacity.hypotheses
            );
            assert!(!codes.contains(&"errors"), "{codes:?}");
            assert!(!codes.contains(&"invalid_run"), "{codes:?}");
            assert_eq!(codes.contains(&"client_bound"), saturated, "{codes:?}");
        }
    }

    /// W1 (11.0): the proof goes to the first provable finding in rank order that is not a
    /// low-confidence lead.
    #[test]
    fn the_finding_to_prove_is_the_first_provable_one_leads_last() {
        let f = |code: &str, c: Confidence, prove: bool| {
            let mut f = Finding {
                code: code.into(),
                confidence: c,
                ..Default::default()
            };
            f.remedy.next = Some(if prove {
                format!("oprobe prove r {code}")
            } else {
                "oprobe show r --detail".into()
            });
            f
        };
        let fs = vec![
            f("throttling", Confidence::Low, true),
            f("key_limit", Confidence::High, false),
            f("small_ranges", Confidence::Medium, true),
            f("errors", Confidence::High, true),
        ];
        let c: Vec<&str> = proof_candidates(&fs)
            .iter()
            .map(|f| f.code.as_str())
            .collect();
        assert_eq!(c, ["small_ranges", "errors", "throttling"]);
        // A lead alone is still proved: its next step says so.
        assert_eq!(proof_candidates(&fs[..2])[0].code, "throttling");
    }

    /// W4 (11.0): a lagging scheduler with an idle CPU is not "the client process set the
    /// pace" (10.1 printed that next to "CPU 8 %").
    #[test]
    fn a_lagging_scheduler_with_cpu_to_spare_says_so() {
        let mut run = base();
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(5.8);
        run.report.self_stats.cpu_ratio = Some(0.08);
        let f = derive(&run);
        let c = f
            .iter()
            .find(|x| x.code == "client_bound")
            .expect("client_bound");
        assert!(!c.cause.contains("set the pace"), "{}", c.cause);
        assert!(c.cause.contains("scheduling lag p99"), "{}", c.cause);
    }

    /// K2-1: `layers.throttle.burst` below the write size makes OpenDAL's ThrottleLayer
    /// refuse every write as `RateLimited` before a byte is sent. 9.2 dropped that class from
    /// `errors` and found no 429/503 for `throttling`: a run in which 30 % of the operations
    /// failed had `client_bound` on top and exited 0.
    #[test]
    fn writes_the_throttle_layer_refuses_are_errors_that_name_the_burst() {
        let mut run = base();
        run.report.summary.ops = 1000;
        run.report.summary.failed_ops = 300;
        run.report.summary.error_rate = 0.3;
        run.report
            .resilience
            .error_classes
            .insert("rate_limited".into(), 300);
        assert_eq!(refused_by_client(&run.report), 300);
        assert_eq!(non_throttle_failures(&run.report), 300);
        let f = derive(&run);
        // More failed than a run may: it is invalid, and the errors say why.
        assert_eq!(f[0].code, "invalid_run", "{f:#?}");
        let e = f
            .iter()
            .find(|x| x.code == "errors")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert_eq!(e.severity, Severity::Critical);
        assert!(e.cause.contains("`layers.throttle.burst`"), "{}", e.cause);
        assert!(e.cause.contains("refused 300 writes"), "{}", e.cause);
        assert!(e.evidence.text.contains("rate_limited ×300"), "{e:#?}");
        assert!(
            e.remedy.text.contains("`layers.throttle.burst`") && e.remedy.path.is_none(),
            "{e:#?}"
        );
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        // With 429/503 in the run, the same class is the service's throttling, as before.
        run.report.resilience.throttled_responses = 900;
        assert_eq!(refused_by_client(&run.report), 0);
        assert_eq!(non_throttle_failures(&run.report), 0);
    }

    /// Independent transient failures that ran out of attempts name more attempts; as many
    /// failures as requests, behind `max_times = 0`, are exactly that (10.0: "fix credentials").
    #[test]
    fn transient_failures_out_of_attempts_name_max_times() {
        let mut run = base();
        run.report.spec.profile.operator.layers.retry = Some(crate::operator::Retry {
            max_times: 0,
            ..Default::default()
        });
        run.report.summary.ops = 1000;
        run.report.connections.requests = 1000;
        run.report.resilience.server_errors = 40;
        run.report.resilience.network_errors = 20;
        run.report.summary.failed_ops = 60;
        let classes = &mut run.report.resilience.error_classes;
        classes.insert("server_error".into(), 40);
        classes.insert("unexpected".into(), 20);
        let f = derive(&run);
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert_eq!(
            e.remedy.path.as_deref(),
            Some("layers.retry.max_times"),
            "{e:#?}"
        );
        assert!(
            e.cause.contains("ran out of the operator's 0 retries"),
            "{}",
            e.cause
        );
        run.report.spec.profile.operator.layers.retry = None;
        let f = derive(&run);
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert_eq!(e.remedy.path.as_deref(), Some("layers.retry"), "{e:#?}");
    }

    /// K2-4: 1 of 4 default `lab://flaky` runs had one operation run out of retries, and the
    /// remedy flipped from the retry backoff to "fix credentials, permissions".
    #[test]
    fn an_operation_out_of_retries_keeps_the_retry_remedy_of_its_transient_class() {
        let mut run = base();
        run.report.spec.profile.operator.layers.retry = Some(crate::operator::Retry::default());
        run.report.summary.ops = 1000;
        run.report.resilience.server_errors = 40;
        run.report.resilience.network_errors = 20;
        run.report.summary.failed_ops = 1;
        run.report
            .resilience
            .error_classes
            .insert("server_error".into(), 1);
        let f = derive(&run);
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert_eq!(e.remedy.path.as_deref(), Some("layers.retry.min_delay"));
        assert_eq!(e.remedy.with, ["layers.retry.jitter"]);
        assert!(
            e.cause.contains("1 operation ran out of retries"),
            "{}",
            e.cause
        );
        assert_eq!(e.evidence.values["failed_ops_count"], 1.0);
        // A failure of another kind is not what the retries recovered: not a layer.
        run.report.resilience.error_classes.clear();
        run.report
            .resilience
            .error_classes
            .insert("permission_denied".into(), 1);
        let f = derive(&run);
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert!(e.remedy.path.is_none(), "{e:#?}");
        // Nor are failures that no retry recovered: every failed request is one of theirs.
        run.report.resilience.error_classes.clear();
        run.report
            .resilience
            .error_classes
            .insert("server_error".into(), 15);
        run.report.summary.failed_ops = 15;
        run.report.resilience.network_errors = 0;
        let f = derive(&run);
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert!(e.remedy.path.is_none(), "{e:#?}");
    }

    /// K2-3: `hung_requests` matched the stage `body` while the dominant stage of such a
    /// request was called `transfer`: a body that stalled was never hung.
    #[test]
    fn a_stalled_body_is_hung_and_a_large_or_capped_one_is_not() {
        let stall = |run: &mut Run, bytes: u64| {
            for q in run.reqs.iter_mut().filter(|q| q.op_id % 300 == 1) {
                (q.ttfb_us, q.body_us, q.total_us) = (5_000, 6_000_000, 6_005_010);
                q.bytes_down = bytes;
            }
        };
        // Every request receives 64 KiB in 2 ms; four receive theirs over 6 s.
        let mut run = base();
        for q in &mut run.reqs {
            (q.body_us, q.bytes_down) = (2_000, 64 << 10);
            q.ttfb_us = q.ttfb_us.saturating_sub(2_000);
        }
        let mut stalled = run.clone();
        stall(&mut stalled, 64 << 10);
        assert_eq!(Stage::dominant(&stalled.reqs[0]), Stage::Body);
        let f = derive(&stalled);
        let h = f
            .iter()
            .find(|x| x.code == "hung_requests")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert_eq!(h.evidence.values["hung_requests_count"], 4.0);
        assert_eq!(h.remedy.path.as_deref(), Some("layers.timeout.io"));
        // The same 6 s moving 1 GiB at the pace of every other body: large, not stuck.
        let mut large = run.clone();
        stall(&mut large, 1 << 30);
        let f = derive(&large);
        assert!(!f.iter().any(|x| x.code == "hung_requests"), "{f:#?}");
    }

    /// Through a transport the layer only wraps (`keep_http_transport`), connecting and
    /// sending the body are inside the time to first byte: a slow upload there is not a hung
    /// request, while a request without a body that waits as long still is.
    #[test]
    fn a_slow_upload_through_a_kept_transport_is_not_hung() {
        let slow = |run: &mut Run, bytes_up: u64| {
            for q in run.reqs.iter_mut().filter(|q| q.op_id % 300 == 1) {
                (q.ttfb_us, q.total_us) = (6_000_000, 6_000_010);
                (q.send_us, q.body_us, q.conn_id, q.status) = (0, 0, 0, 200);
                q.bytes_up = bytes_up;
            }
        };
        let mut upload = base();
        slow(&mut upload, 8 << 20);
        assert!(upload.reqs[0].connection_unobserved());
        assert_eq!(Stage::dominant(&upload.reqs[0]), Stage::Ttfb);
        let f = derive(&upload);
        assert!(!f.iter().any(|x| x.code == "hung_requests"), "{f:#?}");
        let mut waiting = base();
        slow(&mut waiting, 0);
        let f = derive(&waiting);
        assert!(f.iter().any(|x| x.code == "hung_requests"), "{f:#?}");
    }

    /// The mirror of the capped uplink: under a bandwidth cap on the response bodies, a
    /// request that spends seconds receiving its body shares the cap, and is not hung.
    #[test]
    fn downloads_under_a_bandwidth_cap_are_not_hung_requests() {
        let (mut reqs, mut ops) = crate::analysis::limits::tests::capped_link(false);
        // Downloads of 4 MiB: up to 4 s when eight share the link.
        for q in &mut reqs {
            q.t_us *= 4;
            q.body_us *= 4;
            q.bytes_down *= 4;
            q.total_us = q.send_us + q.ttfb_us + q.body_us;
        }
        // Quick small reads all along: the median request is fast, and so is its body.
        let end = reqs.iter().map(|q| q.t_us).max().unwrap();
        for i in 0..600u64 {
            let id = 10_000 + i;
            let t = end / 600 * i as i64;
            let mut q = crate::analysis::outliers::test_req(t, 8_000);
            q.op_id = id;
            (q.ttfb_us, q.body_us, q.bytes_down) = (7_000, 990, 1 << 20);
            reqs.push(q);
            ops.push(crate::analysis::simulate::tests::op(id, t, 8_000));
        }
        let run = with_capacity(base(), reqs, ops);
        let slow = run
            .reqs
            .iter()
            .filter(|q| q.total_us >= HUNG_MIN_US && Stage::dominant(q) == Stage::Body)
            .count();
        assert!(slow >= 20, "bodies slow enough to read as hung: {slow}");
        let f = derive(&run);
        let cap = f
            .iter()
            .find(|x| x.code == "bandwidth_cap")
            .unwrap_or_else(|| panic!("{f:#?}\n{:#?}", run.report.capacity.hypotheses));
        assert!(cap.evidence.values["body_time_ratio"] > 0.5, "{cap:#?}");
        assert_eq!(
            cap.evidence
                .values
                .keys()
                .filter(|k| k.starts_with("body"))
                .count(),
            1,
            "{cap:#?}"
        );
        assert!(!f.iter().any(|x| x.code == "hung_requests"), "{f:#?}");
        // The response bodies are capped: no layer lifts the cap, also
        // when the workload writes beside its reads (9.3.2 offered it then).
        assert_eq!(cap.remedy.path, None, "{cap:#?}");
        let mut mixed = run.clone();
        let write = crate::model::MixEntry {
            weight: 1,
            op: "write".into(),
            ..Default::default()
        };
        mixed.report.workload.mix.push(write);
        let f = derive(&mixed);
        let cap = f
            .iter()
            .find(|x| x.code == "bandwidth_cap")
            .expect("the cap");
        assert_eq!(cap.remedy.path, None, "{cap:#?}");
    }

    /// K2-8: operations that waited 990 ms for a slot and then ran 10 ms printed "queue 97 %"
    /// beside "slowest 1 %: server 99 %": the request rows know nothing of the wait before
    /// the first request.
    #[test]
    fn the_tail_split_counts_the_operations_own_queue_time() {
        let mut run = base();
        for o in &mut run.ops {
            o.latency_us = 1_000_000;
            o.breakdown = crate::model::OpBreakdownUs {
                queue_us: 990_000,
                backend_us: 10_000,
                ..Default::default()
            };
        }
        for q in &mut run.reqs {
            (q.ttfb_us, q.total_us) = (9_990, 10_000);
        }
        let split = tail_split(&run);
        assert_eq!(split[0].0, "queue", "{split:?}");
        assert!((split[0].1 - 0.99).abs() < 1e-6, "{split:?}");
        assert_eq!(split[1].0, "ttfb", "{split:?}");
        assert!((split.iter().map(|x| x.1).sum::<f64>() - 1.0).abs() < 1e-9);
    }

    /// An open loop of 1 000 arrivals/s that carried 400/s with CPU to spare.
    fn fell_behind(reqs: Vec<ReqRow>, ops: Vec<crate::model::OpRow>) -> Run {
        let mut run = with_capacity(base(), reqs, ops);
        run.report.self_stats.cpu_ratio = Some(0.08);
        run.report.self_stats.sched_lag_p99_ms = Some(1.5);
        run.report.spec.profile.workload.concurrency = 16;
        run.report.open_loop = Some(crate::trace::OpenLoopStats {
            target_rate: 1000.0,
            achieved_rate: 400.0,
            missed: 1800,
            censored_count: 1800,
            intended_count: 3000,
            ..Default::default()
        });
        run
    }

    /// K2-2: `lab://queueing --rate 1000` carried the lab's 400 operations/s at 16 workers
    /// and at 64, and 9.2 said of both "the workers set the pace, not the service: raise
    /// `-c`". Every worker of an overloaded open loop is busy for the whole window: a steady
    /// one cannot tell a service at its capacity from too few workers, and a run that varied
    /// its load can.
    #[test]
    fn an_open_loop_that_fell_behind_blames_the_workers_only_with_evidence() {
        use crate::analysis::limits::tests::{queueing_bursts, queueing_closed_loops};
        // Steady: 16 workers always in flight, 40 ms each behind four servers of 10 ms. The
        // window's first rows only seem to arrive at 1 to 15 in flight, at the same 40 ms.
        let (reqs, ops) = queueing_closed_loops(&[16]);
        let run = fell_behind(reqs, ops);
        let f = derive(&run);
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        let c = f.iter().find(|x| x.code == "client_bound").unwrap();
        assert!(c.cause.contains("cannot tell"), "{}", c.cause);
        assert!(c.cause.contains("16 workers"), "{}", c.cause);
        assert!(!c.remedy.text.contains("`-c`"), "{}", c.remedy.text);
        assert!(c.remedy.text.contains("shape=ramp"), "{}", c.remedy.text);
        // The load varied, and the time to first byte grew with it: the service queues. It
        // is the bound, not the workers.
        let (reqs, ops) = queueing_bursts(|b| 2 + b % 14);
        let run = fell_behind(reqs, ops);
        let f = derive(&run);
        assert!(!f.iter().any(|x| x.code == "client_bound"), "{f:#?}");
        let t = f
            .iter()
            .find(|x| x.code == "throttling")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert!(t.cause.contains("queues the rest"), "{}", t.cause);
        assert!(t.remedy.path.is_none() && !t.remedy.text.contains("`-c`"));
        assert_eq!(t.remedy.next.as_deref(), Some("oprobe show r1 --detail"));
        // The load varied, and the service answered in 10 ms whatever was in flight: it had
        // room. The workers are the bound, and the finding says what shows it.
        let (mut reqs, ops) = queueing_bursts(|b| 2 + b % 14);
        for (i, q) in reqs.iter_mut().enumerate() {
            q.ttfb_us = 9_500 + (i as u64 % 11) * 100;
            q.total_us = q.ttfb_us + 10;
        }
        let run = fell_behind(reqs, ops);
        let f = derive(&run);
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        let c = f.iter().find(|x| x.code == "client_bound").unwrap();
        assert!(c.cause.contains("16 workers set the pace"), "{}", c.cause);
        assert!(c.remedy.text.contains("`-c`"), "{}", c.remedy.text);
        assert!(
            c.evidence.text.contains("time to first byte stayed at"),
            "{}",
            c.evidence.text
        );
        // A client that is itself saturated stays client-bound whatever its timing says.
        let (reqs, ops) = queueing_bursts(|b| 2 + b % 14);
        let mut run = fell_behind(reqs, ops);
        run.report.self_stats.client_saturated = true;
        let f = derive(&run);
        assert_eq!(f[0].code, "client_bound", "{f:#?}");
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
    }

    #[test]
    fn throttle_driven_failures_keep_the_run_valid() {
        let mut run = throttled(HypothesisKind::InflightLimit, 0.9, Confidence::High);
        run.report.summary.failed_ops = 50;
        run.report.summary.error_rate = 0.05;
        run.report
            .resilience
            .error_classes
            .insert("rate_limited".into(), 50);
        let f = derive(&run);
        assert!(!f.iter().any(|x| x.code == "invalid_run"), "{f:#?}");
        assert_eq!(f[0].code, "throttling");
        // Other failures do make it invalid.
        run.report
            .resilience
            .error_classes
            .insert("rate_limited".into(), 0);
        run.report
            .resilience
            .error_classes
            .insert("permission".into(), 50);
        let f = derive(&run);
        assert!(f.iter().any(|x| x.code == "invalid_run"));
        assert!(f.iter().any(|x| x.code == "throttling"));
        assert!(!f.iter().any(|x| x.code == "tail_stragglers"));
    }

    /// 6.3.0: Ctrl-C after 4 s ranked a throttling finding first with `next: oprobe prove`.
    /// A run that cannot be judged leads with `invalid_run` and suggests no prove.
    #[test]
    fn an_unjudged_run_leads_with_invalid_run_and_suggests_no_prove() {
        use crate::model::PartialReason;
        // A fatal error, or Ctrl-C before a second of the window (10.0 judges a longer one).
        for (reason, window_s) in [
            (PartialReason::Error, 5.0),
            (PartialReason::Interrupted, 0.8),
        ] {
            let mut run = throttled(HypothesisKind::InflightLimit, 0.9, Confidence::High);
            run.report.run.window_s = window_s;
            run.report.findings = derive(&run);
            assert!(
                run.report.findings[0]
                    .remedy
                    .next
                    .as_deref()
                    .unwrap()
                    .starts_with("oprobe prove")
            );
            crate::model::build::mark_partial(&mut run, reason);
            let f = &run.report.findings;
            assert_eq!(f[0].code, "invalid_run", "{f:#?}");
            assert!(f[0].cause.contains("partial"), "{}", f[0].cause);
            assert!(f.iter().any(|x| x.code == "throttling"), "{f:#?}");
            for x in f {
                let next = x.remedy.next.as_deref().unwrap_or_default();
                assert!(!next.starts_with("oprobe prove"), "{}: {next}", x.code);
            }
            assert!(
                crate::app::next::after_run(&run.report)
                    .iter()
                    .all(|n| !n.cli.starts_with("oprobe prove"))
            );
        }
        // An invalid run (failures that are not throttling) leads with invalid_run too.
        let mut run = throttled(HypothesisKind::InflightLimit, 0.9, Confidence::High);
        run.report.summary.failed_ops = 50;
        run.report.summary.error_rate = 0.05;
        run.report
            .resilience
            .error_classes
            .insert("permission".into(), 50);
        let f = derive(&run);
        assert_eq!(f[0].code, "invalid_run", "{f:#?}");
        assert!(f.iter().all(|x| {
            !x.remedy
                .next
                .as_deref()
                .unwrap_or_default()
                .starts_with("oprobe prove")
        }));
    }

    /// 10.0 P2.2: Ctrl-C after 4.8 s and 4 818 operations discarded the run as `invalid_run`.
    /// An interrupted run with a window of a second or more keeps the findings it is sure of
    /// (medium or high confidence), and its remedy can be proved; a low-confidence lead is
    /// dropped (it needed the rest of the window).
    #[test]
    fn an_interrupted_run_keeps_its_confident_findings() {
        use crate::model::PartialReason;
        let mut run = throttled(HypothesisKind::InflightLimit, 0.9, Confidence::High);
        run.report.findings = derive(&run);
        let mut lead = run.report.findings[0].clone();
        lead.code = "tail_stragglers".into();
        lead.confidence = Confidence::Low;
        lead.cause = "a low-confidence lead".into();
        lead.remedy.next = None;
        run.report.findings.push(lead);
        crate::model::build::mark_partial(&mut run, PartialReason::Interrupted);
        let f = &run.report.findings;
        assert_eq!(f[0].code, "throttling", "{f:#?}");
        assert!(!f.iter().any(|x| x.code == "invalid_run"), "{f:#?}");
        assert!(
            !f.iter().any(|x| x.cause == "a low-confidence lead"),
            "{f:#?}"
        );
        let next = f[0].remedy.next.as_deref().unwrap_or_default();
        assert!(next.starts_with("oprobe prove"), "{next}");
        let w = run
            .report
            .warnings
            .iter()
            .find(|w| w.starts_with("partial run: "));
        assert!(
            w.is_some_and(|w| w.contains("low-confidence findings are dropped")),
            "{:?}",
            run.report.warnings
        );
    }

    /// 6.3.0: `--max-requests 500` gave `[Critical] Run invalid`; the docs say a partial run is
    /// Review.
    #[test]
    fn a_partial_run_is_review() {
        use crate::model::{PartialReason, VerdictLevel};
        for reason in [PartialReason::Budget, PartialReason::Interrupted] {
            let mut run = throttled(HypothesisKind::InflightLimit, 0.9, Confidence::High);
            run.report.findings = derive(&run);
            assert_eq!(run.report.worst_severity(), Severity::Critical);
            crate::model::build::mark_partial(&mut run, reason);
            assert_eq!(run.report.verdict.level, VerdictLevel::Review, "{reason:?}");
        }
    }

    #[test]
    fn a_saturated_client_leads_and_drops_latency_findings() {
        let mut run = base();
        run.report.self_stats.client_saturated = true;
        // A lag as long as the stragglers themselves: it could explain them.
        run.report.self_stats.sched_lag_p99_ms = Some(1000.0);
        let f = derive(&run);
        assert_eq!(f[0].code, "client_bound", "{f:#?}");
        assert!(f[0].remedy.path.is_none());
        assert!(!f.iter().any(|x| x.code == "tail_stragglers"));
    }

    /// Serial ranges whose first byte takes ~20 ms are not the client's doing at a 5.38 ms
    /// scheduling lag (macOS CI dropped them as `client_bound` at 9 % CPU); at a lag of half
    /// their first-byte time or more, they could be, and are dropped.
    #[test]
    fn serial_ranges_far_slower_than_the_lag_survive_a_saturated_client() {
        let mut f = Finding {
            code: "small_ranges".into(),
            ..Default::default()
        };
        f.evidence.values.insert("mean_ttfb_ms".into(), 19.0);
        assert!(survives_saturated_client(&f, 5.38));
        assert!(!survives_saturated_client(&f, 10.0));
        f.evidence.values.clear();
        assert!(!survives_saturated_client(&f, 5.38));
        // The rest as before: rejections stand, a straggler must dwarf the lag.
        let t = Finding {
            code: "throttling".into(),
            ..Default::default()
        };
        assert!(survives_saturated_client(&t, 50.0));
    }

    /// Streams sharing a cap take a quarter second each: a scheduling lag just over the
    /// saturation threshold (macOS CI: 5.06 ms at 7 % CPU) cannot have made the cap, so the
    /// finding stays beside `client_bound`; a lag as long as the transfers drops it.
    #[test]
    fn a_bandwidth_cap_that_dwarfs_the_clients_lag_survives_a_saturated_client() {
        let (reqs, ops) = crate::analysis::limits::tests::capped_link(false);
        let mut run = with_capacity(base(), reqs, ops);
        let cap = derive(&run)
            .into_iter()
            .find(|x| x.code == "bandwidth_cap")
            .expect("the capped link is found");
        let transfer_ms = cap.evidence.values["typical_transfer_ms"];
        assert!(transfer_ms > TYPICAL_LAG_FACTOR * 5.06, "{transfer_ms}");
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.cpu_ratio = Some(0.07);
        run.report.self_stats.sched_lag_p99_ms = Some(5.06);
        // Fitted as the report builder fits it (A1, 11.2).
        refit(&mut run);
        let f = derive(&run);
        // A lag with the CPU idle is a caveat under it (U4, 11.1).
        assert_eq!(codes(&f), ["bandwidth_cap", "client_bound"], "{f:#?}");
        run.report.self_stats.sched_lag_p99_ms = Some(transfer_ms);
        let f = derive(&run);
        assert!(!f.iter().any(|x| x.code == "bandwidth_cap"), "{f:#?}");
    }

    /// 11.0 (`lab://uplink` with every core busy proposed `small_ranges` once in nine runs):
    /// a stream whose rate falls as streams are added shares its link, so splitting a read
    /// into more streams frees nothing, even when no `bandwidth_cap` was found. Reads whose
    /// streams keep their rate as more run are split.
    #[test]
    fn large_reads_are_split_only_when_more_streams_keep_their_rate() {
        let (reqs, ops) = crate::analysis::limits::tests::capped_link(false);
        let split = |reqs: Vec<ReqRow>| {
            let mut run = with_capacity(base(), reqs, ops.clone());
            run.report.workload.mix = vec![crate::model::MixEntry {
                weight: 1,
                op: "read".into(),
                ..Default::default()
            }];
            let c = Ctx {
                run: &run,
                r: &run.report,
                network: true,
            };
            small_ranges(&c, false)
        };
        // A shared 8 MiB/s link: each stream's rate is the cap over the streams beside it.
        assert!(split(reqs.clone()).is_none());

        // Each stream at its own 8 MiB/s, however many run.
        let mut own = reqs;
        for q in &mut own {
            q.body_us = 125_000;
            q.total_us = q.send_us + q.ttfb_us + q.body_us;
        }
        let f = split(own).expect("reads at a per-stream rate are split");
        assert_eq!(f.remedy.path.as_deref(), Some("read.concurrent"));
    }

    /// Parts uploaded one after another stand beside a saturated client whose lag is far
    /// below one part's request (macOS CI: a lag of 5.35 ms at 15 % CPU dropped the finding on
    /// `lab://uplink`, whose parts take ~250 ms to send). The client's send time ends when the
    /// socket buffers take the body, so a slow reader shows most of the upload as the wait for
    /// the response (`lab://uplink`: 34–51 ms of send in a 250 ms part; macOS CI dropped the
    /// finding at a lag of 5.32 ms).
    #[test]
    fn sequential_parts_that_dwarf_the_clients_lag_survive_a_saturated_client() {
        let mut reqs = Vec::new();
        let mut ops = Vec::new();
        for w in 0..10u64 {
            let t0 = w as i64 * 1_100_000;
            let mut o = crate::analysis::simulate::tests::op(w + 1, t0, 1_000_000);
            o.verb = std::borrow::Cow::Borrowed("write");
            o.requests = 4;
            ops.push(o);
            for p in 0..4i64 {
                let mut q = crate::analysis::outliers::test_req(t0 + p * 250_000, 250_000);
                q.op_id = w + 1;
                q.api = crate::trace::Api::UploadPart;
                q.method = std::borrow::Cow::Borrowed("PUT");
                q.send_us = 40_000;
                q.ttfb_us = 209_990;
                reqs.push(q);
            }
        }
        let mut run = with_capacity(base(), reqs.clone(), ops.clone());
        run.reqs = reqs;
        run.ops = ops;
        let f = derive(&run)
            .into_iter()
            .find(|x| x.code == "slow_multipart")
            .expect("parts uploaded one after another");
        let upload_ms = excess_latency_ms(&f).expect("a part's time");
        assert!((upload_ms - 250.0).abs() < 1.0, "{upload_ms}");
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.cpu_ratio = Some(0.15);
        run.report.self_stats.sched_lag_p99_ms = Some(5.35);
        refit(&mut run);
        let f = derive(&run);
        // A lag with the CPU idle is a caveat under it (U4, 11.1).
        assert_eq!(codes(&f), ["slow_multipart", "client_bound"], "{f:#?}");
        // A lag of the same order as a part's upload could have made it: it goes.
        run.report.self_stats.sched_lag_p99_ms = Some(upload_ms);
        assert!(!derive(&run).iter().any(|x| x.code == "slow_multipart"));
    }

    #[test]
    fn stragglers_that_dwarf_the_clients_lag_survive_a_saturated_client() {
        let mut run = base();
        let straggler = derive(&run)
            .into_iter()
            .find(|x| x.code == "tail_stragglers")
            .expect("the base run has stragglers");
        let excess = excess_latency_ms(&straggler).unwrap();
        // A small scheduling lag (a busy CI machine) cannot explain them: they stay.
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(excess / (LAG_DWARF_FACTOR * 2.0));
        let f = derive(&run);
        // A lag with the CPU idle is a caveat under it (U4, 11.1).
        assert_eq!(codes(&f), ["tail_stragglers", "client_bound"], "{f:#?}");
        // A lag of the same order could: they go.
        run.report.self_stats.sched_lag_p99_ms = Some(excess);
        assert!(!derive(&run).iter().any(|x| x.code == "tail_stragglers"));
    }

    /// Retried resets alone are an `errors` finding (K4), and failures retries recovered name
    /// the retry backoff, sized by prove, with jitter (K1: 7.0 named jitter alone, and prove
    /// came out worse).
    #[test]
    fn retried_transient_failures_name_the_retry_backoff() {
        let mut run = base();
        run.report.resilience.network_errors = 20;
        let f = derive(&run);
        let e = f
            .iter()
            .find(|x| x.code == "errors")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert_eq!(e.remedy.path.as_deref(), Some("layers.retry.min_delay"));
        assert_eq!(e.remedy.with, ["layers.retry.jitter"]);
        assert!(e.remedy.sized);
        assert_eq!(e.evidence.values["network_errors_count"], 20.0);
        assert!(
            e.evidence.text.contains("lost their connection"),
            "{}",
            e.evidence.text
        );
        assert_eq!(e.remedy.next.as_deref(), Some("oprobe prove r1 errors"));
        // Too few to matter: nothing.
        run.report.resilience.network_errors = 2;
        assert!(!derive(&run).iter().any(|x| x.code == "errors"));
        // Failures that reached the application: not a layer.
        run.report.summary.failed_ops = 1;
        run.report.summary.ops = 1000;
        let f = derive(&run);
        let e = f.iter().find(|x| x.code == "errors").unwrap();
        assert!(e.remedy.path.is_none());
    }

    /// In a production trace, one failed operation (a stat of a missing key) is not a finding:
    /// the same minimum share as a run's retried requests (K14).
    #[test]
    fn one_failure_in_a_trace_is_not_an_errors_finding() {
        let mut run = base();
        run.report.run.source = crate::model::RunSource::Trace;
        run.report.summary.ops = 1000;
        run.report.summary.failed_ops = 1;
        assert!(!derive(&run).iter().any(|x| x.code == "errors"));
        run.report.summary.failed_ops = 5;
        assert!(derive(&run).iter().any(|x| x.code == "errors"));
    }

    /// An open-loop run whose arrivals queue behind the workers names the workers, not the
    /// CPU (K15). That more workers would help is said only with evidence
    /// (`an_open_loop_that_fell_behind_blames_the_workers_only_with_evidence`).
    #[test]
    fn a_rate_above_the_workers_names_the_workers() {
        let mut run = base();
        run.report.self_stats.cpu_ratio = Some(0.1);
        run.report.spec.profile.workload.concurrency = 2;
        run.report.summary.latency.mean = 10.0;
        run.report.open_loop = Some(crate::trace::OpenLoopStats {
            target_rate: 1000.0,
            achieved_rate: 200.0,
            missed: 4000,
            intended_count: 5000,
            ..Default::default()
        });
        let f = derive(&run);
        let c = f
            .iter()
            .find(|x| x.code == "client_bound")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert!(c.cause.contains("2 workers"), "{}", c.cause);
        assert!(
            !c.cause.contains("CPU, not") && !c.remedy.text.contains("more cores"),
            "{c:#?}"
        );
        // The rows show the service answering as fast at many requests in flight as at few
        // (K2-2): that is what lets the finding say more workers would help.
        assert!(c.remedy.text.contains("`-c`"), "{}", c.remedy.text);
        assert!(
            c.evidence.text.contains("time to first byte stayed at"),
            "{}",
            c.evidence.text
        );
        assert!(
            c.evidence.text.contains("1000/s scheduled, 200/s carried"),
            "{}",
            c.evidence.text
        );
    }

    /// `run` with the limit models fitted to its rows, as the report builder fits them.
    fn with_capacity(mut run: Run, reqs: Vec<ReqRow>, ops: Vec<crate::model::OpRow>) -> Run {
        run.report.summary.ops = ops.len() as u64;
        run.report.connections.requests = reqs.len() as u64;
        let last = reqs
            .iter()
            .map(|q| q.t_us + q.total_us as i64)
            .max()
            .unwrap();
        run.report.run.window_s = last as f64 / 1e6;
        (run.reqs, run.ops) = (reqs, ops);
        refit(&mut run);
        run
    }

    /// The limit models fitted again, with the client the report now describes (its CPU, its
    /// scheduler lag), as the report builder fits them (A1, 11.2).
    fn refit(run: &mut Run) {
        run.report.capacity = capacity::estimate_of(run);
    }

    /// A saturated uplink: uploads that share 8 MiB/s take seconds beside each other, among
    /// quick small requests. 9.1 fitted no cap on request bodies and called the slow uploads
    /// hung (a timeout that would only send the same bytes again).
    #[test]
    fn a_saturated_uplink_is_a_bandwidth_cap_not_hung_requests() {
        let (mut reqs, mut ops) = crate::analysis::limits::tests::capped_link(true);
        // Uploads of 4 MiB: up to 4 s when eight share the link.
        for q in &mut reqs {
            q.t_us *= 4;
            q.send_us *= 4;
            q.bytes_up *= 4;
            q.total_us = q.send_us + q.ttfb_us;
        }
        // Quick metadata requests all along: the median request is fast.
        let end = reqs.iter().map(|q| q.t_us).max().unwrap();
        for i in 0..600u64 {
            let id = 10_000 + i;
            let t = end / 600 * i as i64;
            let mut q = crate::analysis::outliers::test_req(t, 8_000);
            q.op_id = id;
            reqs.push(q);
            ops.push(crate::analysis::simulate::tests::op(id, t, 8_000));
        }
        let run = with_capacity(base(), reqs, ops);
        let slow = run
            .reqs
            .iter()
            .filter(|q| q.total_us >= HUNG_MIN_US && Stage::dominant(q) == Stage::Send)
            .count();
        assert!(
            slow >= 20,
            "the trace has uploads slow enough to read as hung: {slow}"
        );
        let f = derive(&run);
        let cap = f
            .iter()
            .find(|x| x.code == "bandwidth_cap")
            .unwrap_or_else(|| panic!("{f:#?}\n{:#?}", run.report.capacity.hypotheses));
        assert_eq!(
            cap.remedy.path.as_deref(),
            Some("layers.throttle.bandwidth")
        );
        assert_eq!(
            cap.remedy.next.as_deref(),
            Some("oprobe prove r1 bandwidth_cap")
        );
        assert!(cap.cause.contains("upload"), "{}", cap.cause);
        assert!(cap.evidence.values["upload_time_ratio"] > 0.5, "{cap:#?}");
        let mib_s = cap.evidence.values["fitted_bytes_per_s"] / (1u64 << 20) as f64;
        assert!((7.0..9.0).contains(&mib_s), "{mib_s}");
        assert!(!f.iter().any(|x| x.code == "hung_requests"), "{f:#?}");
        // A request that hangs waiting for the server is still hung beside the cap.
        let mut run = run;
        for q in run.reqs.iter_mut().filter(|q| q.op_id >= 10_000).take(3) {
            q.ttfb_us = 9_000_000;
            q.total_us = 9_000_010;
        }
        let f = derive(&run);
        assert!(f.iter().any(|x| x.code == "bandwidth_cap"), "{f:#?}");
        let hung = f.iter().find(|x| x.code == "hung_requests").unwrap();
        assert_eq!(hung.evidence.values["hung_requests_count"], 3.0);
    }

    /// A service that queues instead of rejecting: 9.1 fitted the queueing model and no
    /// finding read it. It is `throttling` without a 429/503, reported as advice (K3-8: a cap
    /// moves the queue, and no objective prove measures improves by it).
    #[test]
    fn queueing_is_throttling_without_rejections_and_its_remedy_is_advice() {
        let (reqs, ops) = crate::analysis::limits::tests::queueing_bursts(|b| 2 + b % 14);
        let mut run = with_capacity(base(), reqs, ops);
        run.report.self_stats.sched_lag_p99_ms = Some(1.0);
        let sel = run.report.capacity.asserted().expect("asserted");
        assert_eq!(sel.kind, HypothesisKind::Queueing);
        let f = derive(&run);
        let q = f
            .iter()
            .find(|x| x.code == "throttling")
            .unwrap_or_else(|| panic!("{f:#?}"));
        assert_eq!(q.severity, Severity::Warning);
        assert!(q.confidence >= Confidence::Medium);
        // Advice: no path, nothing sized, and a `next` that shows the evidence.
        assert!(q.remedy.path.is_none() && !q.remedy.sized, "{q:#?}");
        assert!(!q.remedy.provable());
        assert!(
            q.remedy.text.contains("queue") && q.remedy.text.contains("advice"),
            "{}",
            q.remedy.text
        );
        assert!(
            q.remedy.text.contains("`layers.concurrent_limit.http`"),
            "{}",
            q.remedy.text
        );
        assert_eq!(q.remedy.next.as_deref(), Some("oprobe show r1 --detail"));
        let servers = q.evidence.values["fitted_inflight_count"];
        assert!((3.0..=5.0).contains(&servers), "{servers}");
        assert!(q.evidence.values[COST_KEY] > 0.2, "{q:#?}");
        // The wait is the model's: 10 ms × (15 / 4 − 1) at the busiest level.
        assert_eq!(q.evidence.values["busiest_inflight_count"], 15.0);
        let wait = q.evidence.values["busiest_queue_wait_ms"];
        assert!((22.0..=33.0).contains(&wait), "{wait}");
        assert!(q.cause.contains("queues the rest") && q.cause.contains("no request was rejected"));
        // No sizing advice in words (N2): the limit is evidence.
        assert!(!q.cause.contains("concurrency") && !q.cause.contains("run at"));
        assert!(!q.evidence.op_ids.is_empty());
        assert_eq!(f.iter().filter(|x| x.code == "throttling").count(), 1);
        // The same service under a load that never varied asserts nothing: no finding.
        let (reqs, ops) = crate::analysis::limits::tests::queueing_closed_loops(&[12, 14, 16, 19]);
        let steady = with_capacity(base(), reqs, ops);
        let sel = steady.report.capacity.selected().expect("selected");
        assert_eq!(sel.kind, HypothesisKind::Queueing);
        let f = derive(&steady);
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        // A timing-based finding is not kept on a client-bound run.
        let mut bound = run.clone();
        bound.report.self_stats.client_saturated = true;
        let f = derive(&bound);
        assert_eq!(f[0].code, "client_bound", "{f:#?}");
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        // And real rejections keep the one `throttling` finding they always made.
        let mut thr = run;
        thr.report.resilience.throttled_responses = 100;
        let f = derive(&thr);
        let t: Vec<&Finding> = f.iter().filter(|x| x.code == "throttling").collect();
        assert_eq!(t.len(), 1);
        assert!(t[0].evidence.text.contains("throttled responses"), "{t:#?}");
        assert_eq!(
            t[0].remedy.next.as_deref(),
            Some("oprobe prove r1 throttling --objective p99")
        );
    }

    /// K2-6: the growth must stand clear of the client's own scheduling lag, whatever its
    /// size. 9.2 asked for a mean wait of 1 ms instead, which hid a real queue in front of a
    /// fast store and let pass anything slower than about 8 ms.
    #[test]
    fn the_queueing_form_is_judged_against_the_clients_scheduling_lag() {
        // 0.5 ms of service behind 4 servers: a request at 15 in flight waits ≈ 1.4 ms.
        let fast = |lag_ms: f64| {
            let (reqs, ops) =
                crate::analysis::limits::tests::queueing_bursts_of(0.5, |b| 2 + b % 14);
            let mut run = with_capacity(base(), reqs, ops);
            run.report.self_stats.sched_lag_p99_ms = Some(lag_ms);
            derive(&run)
        };
        // A client whose own scheduling adds as much (Windows CI): not a service's queue.
        let f = fast(1.0);
        assert!(!f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        // A client that schedules within 50 µs sees the queue of a fast store.
        let f = fast(0.05);
        let q = f
            .iter()
            .find(|x| x.code == "throttling")
            .unwrap_or_else(|| panic!("{f:#?}"));
        let wait = q.evidence.values["busiest_queue_wait_ms"];
        assert!((1.0..=1.8).contains(&wait), "{wait}");
        // And a lag of 20 ms hides a wait of 27 ms behind a 10 ms service, which the 1 ms
        // rule let through.
        let (reqs, ops) = crate::analysis::limits::tests::queueing_bursts(|b| 2 + b % 14);
        let mut run = with_capacity(base(), reqs, ops);
        run.report.self_stats.sched_lag_p99_ms = Some(20.0);
        assert!(!derive(&run).iter().any(|x| x.code == "throttling"));
    }

    /// A bandwidth cap names ThrottleLayer only where it applies: on writes (K16).
    #[test]
    fn a_bandwidth_cap_on_reads_is_not_a_layer() {
        let reads = remedy("bandwidth_cap", Some("reads"));
        assert!(reads.path.is_none());
        assert!(reads.text.contains("no layer"), "{}", reads.text);
        let writes = remedy("bandwidth_cap", None);
        assert_eq!(writes.path.as_deref(), Some("layers.throttle.bandwidth"));
        let f = Finding {
            code: "bandwidth_cap".into(),
            remedy: reads,
            ..Default::default()
        };
        assert_eq!(next_command("r1", &f), "oprobe show r1 --detail");
    }

    /// 9.0 suggested `prove … key_limit` for a remedy it calls "not a layer" (W9), and the
    /// throttle family's `next` omitted the objective it is proved on (W8).
    #[test]
    fn next_proves_only_layers_on_their_objective() {
        let f = |code: &str, variant: Option<&str>| Finding {
            code: code.into(),
            remedy: remedy(code, variant),
            ..Default::default()
        };
        assert_eq!(
            next_command("r1", &f("key_limit", None)),
            "oprobe show r1 --detail"
        );
        for code in ["throttling", "rate_limit"] {
            assert_eq!(
                next_command("r1", &f(code, None)),
                format!("oprobe prove r1 {code} --objective p99")
            );
        }
        assert_eq!(
            next_command("r1", &f("tail_stragglers", None)),
            "oprobe prove r1 tail_stragglers"
        );
        // Every `prove` a finding suggests is one prove accepts: a layer.
        for c in CODES {
            for v in [None, Some("reads"), Some("retried"), Some("workers")] {
                let x = f(c, v);
                if next_command("r1", &x).starts_with("oprobe prove") {
                    assert!(x.remedy.provable(), "{c} {v:?}");
                }
            }
        }
    }

    #[test]
    fn every_code_has_a_remedy_and_evidence_counts_are_whole() {
        for c in CODES {
            let r = remedy(c, None);
            assert!(!r.text.is_empty(), "{c}");
            let words = r.text.replace("HTTP/2", "HTTP");
            assert!(
                !words.chars().any(|ch| ch.is_ascii_digit()),
                "{c}: {}",
                r.text
            );
        }
        let run = throttled(HypothesisKind::InflightLimit, 0.9, Confidence::High);
        for f in derive(&run) {
            for (k, v) in &f.evidence.values {
                assert!(!k.ends_with("_count") || v.fract() == 0.0, "{k}={v}");
            }
        }
    }

    /// `base()` without its stragglers: a run with nothing to find.
    fn quiet() -> Run {
        let mut run = base();
        for q in &mut run.reqs {
            if q.total_us > 100_000 {
                (q.total_us, q.ttfb_us) = (10_000, 9_990);
            }
        }
        for o in &mut run.ops {
            o.latency_us = o.latency_us.min(10_000);
            o.breakdown.backend_us = o.latency_us;
        }
        run
    }

    /// Each operation of `run` sends a HEAD of `head_us` before its GET (`metadata_cost`'s stat
    /// form).
    fn with_heads(mut run: Run, head_us: u64) -> Run {
        let heads: Vec<ReqRow> = run
            .reqs
            .iter()
            .map(|g| {
                let mut h = crate::analysis::outliers::test_req(g.t_us, head_us);
                h.op_id = g.op_id;
                h.api = crate::trace::Api::HeadObject;
                h.method = std::borrow::Cow::Borrowed("HEAD");
                h.bytes_down = 0;
                h
            })
            .collect();
        run.reqs.extend(heads);
        for o in &mut run.ops {
            o.latency_us += head_us;
            o.requests = 2;
        }
        run
    }

    /// C1 (11.1): `lab://listing --rate 100` lost `metadata_cost` to an open loop that fell
    /// behind an idle client: a backlog is not a busy client, and filters nothing. Beside a
    /// lagging scheduler the count still stands, and leads.
    #[test]
    fn an_open_loop_behind_an_idle_client_keeps_counted_findings() {
        let mut run = with_heads(quiet(), 5_000);
        assert_eq!(codes(&derive(&run)), ["metadata_cost"]);
        run.report.self_stats.cpu_ratio = Some(0.05);
        run.report.self_stats.sched_lag_p99_ms = Some(0.2);
        run.report.open_loop = Some(crate::trace::OpenLoopStats {
            target_rate: 1000.0,
            achieved_rate: 400.0,
            missed: 1800,
            censored_count: 1800,
            intended_count: 3000,
            ..Default::default()
        });
        let f = derive(&run);
        let c = codes(&f);
        assert!(
            c.contains(&"metadata_cost") && c.contains(&"client_bound"),
            "{f:#?}"
        );
        // A lagging scheduler with the CPU idle: the count stands, and the lag is a caveat.
        run.report.open_loop = None;
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(6.0);
        assert_eq!(codes(&derive(&run)), ["metadata_cost", "client_bound"]);
    }

    fn codes(f: &[Finding]) -> Vec<&str> {
        f.iter().map(|x| x.code.as_str()).collect()
    }

    /// U4, C8, U8 (11.1): a scheduler that lagged while the CPU had room is a caveat under
    /// the findings, not their lead; it says what it measured, names no hardware, and its
    /// `next` does not point at the page that shows it.
    #[test]
    fn a_lagging_scheduler_is_a_caveat_under_the_lead() {
        let mut run = base();
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(5.8);
        run.report.self_stats.cpu_ratio = Some(0.08);
        let f = derive(&run);
        assert_eq!(codes(&f), ["tail_stragglers", "client_bound"], "{f:#?}");
        let c = &f[1];
        assert_eq!(c.severity, Severity::Info, "{c:#?}");
        assert!(c.cause.contains("scheduling lag p99 5.80ms"), "{}", c.cause);
        assert!(!c.remedy.text.contains("cores"), "{}", c.remedy.text);
        assert!(
            c.remedy.text.contains("quieter machine"),
            "{}",
            c.remedy.text
        );
        assert_eq!(c.remedy.next, None);
        assert_eq!(c.evidence.values["sched_lag_limit_ms"], 5.0);
        // Alone, it is what the run found: a warning, still with no next.
        let mut run = quiet();
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(5.8);
        run.report.self_stats.cpu_ratio = Some(0.08);
        let f = derive(&run);
        assert_eq!(codes(&f), ["client_bound"], "{f:#?}");
        assert_eq!(f[0].severity, Severity::Warning);
        assert_eq!(f[0].remedy.next, None);
        // A busy CPU still leads, and its remedy is the client's work.
        run.report.self_stats.cpu_ratio = Some(0.95);
        let f = derive(&run);
        assert!(f[0].remedy.text.contains("per-operation work"), "{f:#?}");
        assert_eq!(f[0].remedy.next, None);
    }

    /// 11.2: the fit, the findings and the diagnosis read one client CPU: the probe's, over
    /// the window and the cores in use (11.1 fitted the process's over the run and the
    /// machine's cores, so a client busy on its 2 workers of 16 cores was bound for the
    /// findings and not for the fit).
    #[test]
    fn the_fit_and_the_findings_read_one_client_cpu() {
        let (reqs, ops) = crate::analysis::limits::tests::queueing_bursts(|b| 2 + b % 14);
        let mut run = base();
        run.report.self_stats.cpu_ratio = Some(0.95);
        run.report.self_stats.process.cpu_ratio = 1.9;
        run.report.self_stats.process.cpu_cores = 16;
        let run = with_capacity(run, reqs, ops);
        assert_eq!(
            run.report.capacity.selected().map(|h| h.kind),
            Some(HypothesisKind::ClientBound)
        );
        assert_eq!(client_busy_ratio(&run.report), 0.95);
        assert_eq!(derive(&run)[0].code, "client_bound");
    }

    /// 11.2: `client_bound`'s confidence reads the lag against the run's own limit: 25 ms
    /// is High beside requests of 10 ms, not beside requests of half a second.
    #[test]
    fn client_bound_confidence_reads_the_lag_against_the_requests() {
        let mut run = quiet();
        for q in &mut run.reqs {
            (q.total_us, q.ttfb_us) = (q.total_us * 50, q.ttfb_us * 50);
        }
        run.report.self_stats.cpu_ratio = Some(0.9);
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(25.0);
        let c = |run: &Run| {
            derive(run)
                .into_iter()
                .find(|x| x.code == "client_bound")
                .expect("client_bound")
        };
        let f = c(&run);
        assert_eq!(f.evidence.values["sched_lag_limit_ms"], 50.0, "{f:#?}");
        assert_eq!(f.confidence, Confidence::Medium);
        run.report.self_stats.sched_lag_p99_ms = Some(250.0);
        assert_eq!(c(&run).confidence, Confidence::High);
        let mut run = quiet();
        run.report.self_stats.cpu_ratio = Some(0.9);
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(25.0);
        assert_eq!(c(&run).confidence, Confidence::High);
    }

    /// 11.2: listings that walk several pages are a finding only when `list.limit` is below
    /// the service's own page: 5 000 keys at its 1 000 a page take 5 requests whatever the
    /// client sets, and the prove (`limit = none`) could only come back inconclusive.
    #[test]
    fn list_pages_are_a_finding_only_below_the_services_page() {
        let mut run = quiet();
        for i in 0..10u64 {
            let t = i as i64 * 100_000;
            let mut o = crate::analysis::simulate::tests::op(5000 + i, t, 50_000);
            o.verb = std::borrow::Cow::Borrowed("list");
            o.requests = 5;
            run.ops.push(o);
            for p in 0..5i64 {
                let mut q = crate::analysis::outliers::test_req(t + p * 10_000, 10_000);
                q.op_id = 5000 + i;
                q.api = crate::trace::Api::ListObjects;
                run.reqs.push(q);
            }
        }
        run.report.target.scheme = "s3".into();
        let pages = |run: &Run, limit: usize| {
            let mut run = run.clone();
            run.report.spec.profile.operator.list.limit = Some(limit);
            derive(&run).into_iter().any(|f| {
                f.code == "metadata_cost" && f.remedy.path.as_deref() == Some("list.limit")
            })
        };
        assert!(pages(&run, 100));
        assert!(!pages(&run, 1000));
        run.report.target.scheme = "azblob".into();
        assert!(pages(&run, 1000));
        assert!(!pages(&run, 5000));
        // OSS and B2 list 100 keys when no limit is set: `limit = none` from 500 would send five
        // times the requests (12.0 took them for services of 1 000).
        for scheme in ["oss", "b2"] {
            run.report.target.scheme = scheme.into();
            assert!(!pages(&run, 500), "{scheme}");
            assert!(!pages(&run, 100), "{scheme}");
            assert!(pages(&run, 50), "{scheme}");
        }
        // A service whose page is not known is never advised to use it.
        run.report.target.scheme = "tos".into();
        assert!(!pages(&run, 50));
    }

    /// 11.2: stragglers of the warm-up are not the window's: the finding counts and weighs
    /// the window's requests only.
    #[test]
    fn stragglers_of_the_warm_up_do_not_count() {
        let run = base();
        let text = |run: &Run| {
            derive(run)
                .into_iter()
                .find(|x| x.code == "tail_stragglers")
                .expect("stragglers")
                .evidence
                .text
        };
        let before = text(&run);
        let mut warm = run.clone();
        for q in &run.reqs {
            let mut q = q.clone();
            (q.t_us, q.op_id) = (q.t_us - 10_000_000, q.op_id + 100_000);
            warm.reqs.push(q);
        }
        for o in &run.ops {
            let mut o = o.clone();
            (o.t_us, o.op_id) = (o.t_us - 10_000_000, o.op_id + 100_000);
            warm.ops.push(o);
        }
        assert_eq!(text(&warm), before);
    }

    /// U5 (11.1): a scheduler that lagged with the CPU idle does not switch the queueing form
    /// off; the wait is judged against the lag, as on any run.
    #[test]
    fn a_lagging_scheduler_leaves_a_queue_that_dwarfs_it() {
        let (reqs, ops) = crate::analysis::limits::tests::queueing_bursts(|b| 2 + b % 14);
        let mut run = base();
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.cpu_ratio = Some(0.08);
        run.report.self_stats.sched_lag_p99_ms = Some(5.04);
        // Fitted with the client as the report builder sees it (A1, 11.2: a lag alone
        // selected `ClientBound` in the fit, and only `client_bound` was left).
        let run = with_capacity(run, reqs, ops);
        let f = derive(&run);
        assert!(f.iter().any(|x| x.code == "throttling"), "{f:#?}");
        assert_ne!(f[0].code, "client_bound", "{f:#?}");
    }

    /// C2 (11.1): the single-PUT form of `slow_multipart` carries its request time, so a lag
    /// far below it does not drop it; C3: uploads that move at their usual rate are not hung.
    #[test]
    fn large_single_puts_are_slow_writes_not_hung_and_survive_a_lag() {
        let mut run = quiet();
        for i in 0..20u64 {
            let t = i as i64 * 200_000;
            let mut q = crate::analysis::outliers::test_req(t, 2_010_000);
            q.op_id = 2000 + i;
            q.api = crate::trace::Api::PutObject;
            q.method = std::borrow::Cow::Borrowed("PUT");
            (q.send_us, q.ttfb_us, q.bytes_up, q.bytes_down) = (2_000_000, 10_000, 32 << 20, 0);
            run.reqs.push(q);
            let mut o = crate::analysis::simulate::tests::op(2000 + i, t, 2_010_000);
            o.verb = std::borrow::Cow::Borrowed("write");
            run.ops.push(o);
        }
        let f = derive(&run);
        assert_eq!(codes(&f), ["slow_multipart"], "{f:#?}");
        assert_eq!(f[0].evidence.values["put_ms_mean"], 2010.0);
        assert_eq!(excess_latency_ms(&f[0]), Some(2010.0));
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(6.0);
        let f = derive(&run);
        assert!(f.iter().any(|x| x.code == "slow_multipart"), "{f:#?}");
        // One upload that stalls mid-body is hung.
        let q = run.reqs.last_mut().unwrap();
        (q.send_us, q.total_us, q.bytes_up) = (40_000_000, 40_010_000, 1 << 20);
        run.report.self_stats.client_saturated = false;
        let f = derive(&run);
        let h = f.iter().find(|x| x.code == "hung_requests").expect("hung");
        assert_eq!(h.evidence.values["hung_requests_count"], 1.0);
    }

    /// 11.2: a send ends once the socket buffers take the body, so a large PUT to a slow
    /// reader shows most of its upload as the wait for the first byte. Its upload is the send
    /// and that wait together: it is still a slow single PUT, and not hung while it moved at
    /// the rate of the others.
    #[test]
    fn a_large_put_mostly_in_its_first_byte_is_a_slow_write_not_hung() {
        let mut run = quiet();
        for i in 0..20u64 {
            let t = i as i64 * 200_000;
            let mut q = crate::analysis::outliers::test_req(t, 2_010_000);
            q.op_id = 2000 + i;
            q.api = crate::trace::Api::PutObject;
            q.method = std::borrow::Cow::Borrowed("PUT");
            (q.send_us, q.ttfb_us, q.bytes_up, q.bytes_down) = (40_000, 1_970_000, 32 << 20, 0);
            run.reqs.push(q);
            let mut o = crate::analysis::simulate::tests::op(2000 + i, t, 2_010_000);
            o.verb = std::borrow::Cow::Borrowed("write");
            run.ops.push(o);
        }
        let f = derive(&run);
        assert_eq!(codes(&f), ["slow_multipart"], "{f:#?}");
        assert_eq!(f[0].evidence.values["upload_ms_mean"], 2010.0);
        // One that waited ten times as long for its first byte after the same send is hung.
        let q = run.reqs.last_mut().unwrap();
        (q.ttfb_us, q.total_us) = (60_000_000, 60_040_000);
        let f = derive(&run);
        let h = f.iter().find(|x| x.code == "hung_requests").expect("hung");
        assert_eq!(h.evidence.values["hung_requests_count"], 1.0);
    }

    /// 12.0: uploads that hang are not their own baseline. Beside 1 000 GETs of 10 ms, one to
    /// three PUTs of 32 MiB that wait 60 s after a 40 ms send are hung, alone or with as many
    /// that moved (11.2 compared them with a median they made themselves); PUTs that are just
    /// slow are not.
    #[test]
    fn hung_uploads_are_not_their_own_baseline() {
        let hung = |puts: &[(u64, u64)]| {
            let mut run = quiet();
            for (i, &(ttfb_us, bytes)) in puts.iter().enumerate() {
                let (id, t) = (2000 + i as u64, i as i64 * 200_000);
                let mut q = crate::analysis::outliers::test_req(t, 40_000 + ttfb_us);
                q.op_id = id;
                q.api = crate::trace::Api::PutObject;
                q.method = std::borrow::Cow::Borrowed("PUT");
                (q.send_us, q.ttfb_us, q.bytes_up, q.bytes_down) = (40_000, ttfb_us, bytes, 0);
                let mut o = crate::analysis::simulate::tests::op(id, t, q.total_us);
                o.verb = std::borrow::Cow::Borrowed("write");
                run.reqs.push(q);
                run.ops.push(o);
            }
            derive(&run)
                .iter()
                .find(|x| x.code == "hung_requests")
                .map_or(0.0, |h| h.evidence.values["hung_requests_count"])
        };
        const MIB: u64 = 1 << 20;
        let stuck = (60_000_000, 32 * MIB);
        let moved = (300_000, 32 * MIB);
        assert_eq!(hung(&[stuck]), 1.0);
        assert_eq!(hung(&[stuck; 3]), 3.0);
        assert_eq!(hung(&[stuck, stuck, stuck, moved, moved, moved]), 3.0);
        assert_eq!(hung(&[stuck, stuck, moved]), 2.0);
        // Beside enough that moved, a shorter hang shows too.
        let short = (10_000_000, 32 * MIB);
        assert_eq!(hung(&[short, short, short, moved, moved, moved]), 3.0);
        // Slow, not hung: 16 MiB/s, and small bodies that sat in the socket buffers of a slow
        // link while it sent them.
        assert_eq!(hung(&[(2_000_000, 32 * MIB)]), 0.0);
        assert_eq!(hung(&[(4_000_000, 4 * MIB), (300_000, MIB)]), 0.0);
        // Large slow uploads beside small fast ones are no more hung than alone.
        assert_eq!(
            hung(&[
                (4_000_000, 32 * MIB),
                (4_000_000, 32 * MIB),
                (4_000_000, 32 * MIB),
                (4_000_000, 32 * MIB),
                (5_000, MIB),
                (5_000, MIB),
                (5_000, MIB),
            ]),
            0.0
        );
    }

    /// 12.0: a share below all of it never reads `100%` in a finding.
    #[test]
    fn a_finding_never_rounds_a_share_up_to_all() {
        let mut run = quiet();
        for i in 0..20u64 {
            let t = i as i64 * 200_000;
            let mut q = crate::analysis::outliers::test_req(t, 2_015_000);
            q.op_id = 2000 + i;
            q.api = crate::trace::Api::PutObject;
            q.method = std::borrow::Cow::Borrowed("PUT");
            (q.send_us, q.ttfb_us, q.bytes_up, q.bytes_down) = (2_000_000, 10_000, 32 << 20, 0);
            run.reqs.push(q);
            let mut o = crate::analysis::simulate::tests::op(2000 + i, t, 2_015_000);
            o.verb = std::borrow::Cow::Borrowed("write");
            run.ops.push(o);
        }
        let f = derive(&run);
        let text = &f.iter().find(|x| x.code == "slow_multipart").unwrap();
        let text = &text.evidence.text;
        assert!(text.contains("99.7% of their time is the upload"), "{text}");
    }

    /// C4 (11.1): `hung_requests` raised by timeouts alone says so, not "0 requests took …",
    /// and stands beside a saturated client: it rests on failures.
    #[test]
    fn hung_requests_by_timeouts_alone_say_so_and_stand() {
        let mut run = quiet();
        run.report
            .resilience
            .error_classes
            .insert("timeout".into(), 8);
        let f = derive(&run);
        let h = f.iter().find(|x| x.code == "hung_requests").expect("hung");
        assert!(h.cause.contains("until the I/O timeout"), "{}", h.cause);
        let text = &h.evidence.text;
        assert!(
            text.contains("8 operations failed with a timeout"),
            "{text}"
        );
        assert!(
            !h.evidence.text.contains("0 requests"),
            "{}",
            h.evidence.text
        );
        assert!(!h.evidence.text.contains("0.00ms"), "{}", h.evidence.text);
        assert!(!h.evidence.values.contains_key("slowest_request_ms"));
        run.report.self_stats.client_saturated = true;
        run.report.self_stats.sched_lag_p99_ms = Some(6.0);
        assert!(derive(&run).iter().any(|x| x.code == "hung_requests"));
    }

    /// `quiet` with `n` requests its I/O timeout of `io` cut, each answered by a retry.
    fn with_cuts(io: &str, n: u64) -> Run {
        let mut run = quiet();
        let spec = &mut run.report.spec.profile.operator;
        spec.apply_edits(&[
            ("layers.timeout.io".to_owned(), io.to_owned()),
            ("layers.timeout.op".to_owned(), "60s".to_owned()),
        ])
        .unwrap();
        let limit = spec.layers.timeout.as_ref().unwrap().io.get().as_micros() as u64;
        for i in 0..n {
            let mut q = crate::analysis::outliers::test_req(i as i64 * 100_000, limit + 300);
            q.status = 0;
            q.detail = Some(Box::new(crate::trace::ReqDetail {
                aborted: true,
                ..Default::default()
            }));
            run.reqs.push(q);
        }
        run.report.resilience.network_errors = n;
        run.report.connections.requests += n;
        run
    }

    /// 18.2: a request the client's own timeout cut never "lost its connection". A timeout far
    /// beyond what a request takes cut a hang (`hung_requests`, whose remedy retries sooner);
    /// one near it cut requests the service was still answering (`errors`, whose remedy raises
    /// it); never both.
    #[test]
    fn a_timeout_that_cut_a_hang_is_told_from_one_too_short() {
        let hung = derive(&with_cuts("5s", 20));
        let h = hung
            .iter()
            .find(|f| f.code == "hung_requests")
            .expect("hung");
        assert_eq!(h.evidence.values["cut_requests_count"], 20.0);
        assert!(h.evidence.text.contains("a retry was answered"), "{h:#?}");
        assert!(!hung.iter().any(|f| f.code == "errors"), "{hung:#?}");

        let short = derive(&with_cuts("20ms", 20));
        let e = short.iter().find(|f| f.code == "errors").expect("errors");
        assert_eq!(e.remedy.path.as_deref(), Some("layers.timeout.io"));
        assert!(
            e.cause.contains("cut by the I/O timeout (20ms)"),
            "{}",
            e.cause
        );
        assert!(!e.evidence.text.contains("lost their connection"), "{e:#?}");
        assert!(!short.iter().any(|f| f.code == "hung_requests"));

        // An application that declared nothing: its timeout is read from what it dropped.
        let mut run = with_cuts("5s", 20);
        run.report.spec.profile.operator.layers.timeout = None;
        run.report
            .resilience
            .error_classes
            .insert("timeout".into(), 8);
        let f = derive(&run);
        let h = f.iter().find(|f| f.code == "hung_requests").expect("hung");
        assert_eq!(h.evidence.values["cut_requests_count"], 20.0, "{h:#?}");
    }

    /// 18.2: ranges answered in microseconds (`memory://`) have no round trip to save.
    #[test]
    fn ranges_without_a_round_trip_are_not_small_ranges() {
        let ranges = |ttfb: u64| {
            let mut run = quiet();
            run.reqs.clear();
            run.report.workload.mix = vec![crate::model::MixEntry {
                op: "read_range".into(),
                weight: 1,
                ..Default::default()
            }];
            for o in &mut run.ops {
                o.verb = std::borrow::Cow::Borrowed("read.range");
            }
            for op in run.ops.iter().take(50).cloned().collect::<Vec<_>>() {
                for k in 0..200 {
                    let mut q = crate::analysis::outliers::test_req(op.t_us() + k, ttfb + 2);
                    q.op_id = op.op_id;
                    (q.ttfb_us, q.body_us, q.bytes_down) = (ttfb, 1, 4096);
                    run.reqs.push(q);
                }
            }
            derive(&run).iter().any(|f| f.code == "small_ranges")
        };
        assert!(ranges(2_000));
        assert!(!ranges(17));
    }

    /// C5 (11.1): a HEAD's share is of the operation's service time, not of the time it
    /// waited in an open loop's queue (a 50 % share read as 4.5 %).
    #[test]
    fn the_stat_share_leaves_out_open_loop_queue_time() {
        let mut run = with_heads(quiet(), 9_000);
        for o in &mut run.ops {
            o.latency_us += 100_000;
            o.breakdown.queue_us = 100_000;
        }
        run.report.open_loop = Some(crate::trace::OpenLoopStats {
            target_rate: 200.0,
            achieved_rate: 200.0,
            intended_count: 1000,
            ..Default::default()
        });
        let f = derive(&run);
        let m = f.iter().find(|x| x.code == "metadata_cost").expect("stat");
        assert!(m.evidence.values["stat_time_ratio"] > 0.4, "{m:#?}");
    }

    /// One rule beside a saturated client (11.1): counts stand, a typical request's time must
    /// be twice the lag, one request's extreme ten times; the per-code exceptions are gone.
    #[test]
    fn findings_beside_a_saturated_client_follow_one_rule() {
        let f = |code: &str, vals: &[(&str, f64)]| Finding {
            code: code.into(),
            evidence: Evidence {
                values: values(vals),
                ..Default::default()
            },
            ..Default::default()
        };
        let lag = 6.0;
        for code in [
            "errors",
            "throttling",
            "rate_limit",
            "key_limit",
            "repeated_reads",
            "metadata_cost",
        ] {
            assert!(survives_saturated_client(&f(code, &[]), lag), "{code}");
        }
        let hung = |slowest: f64, timeouts: f64| {
            f(
                "hung_requests",
                &[
                    ("slowest_request_ms", slowest),
                    ("median_request_ms", 10.0),
                    ("timeouts_count", timeouts),
                ],
            )
        };
        assert!(survives_saturated_client(&hung(0.0, 8.0), lag));
        assert!(survives_saturated_client(&hung(2010.0, 0.0), lag));
        assert!(!survives_saturated_client(&hung(60.0, 0.0), lag));
        let ranges = |ttfb: f64| f("small_ranges", &[("mean_ttfb_ms", ttfb)]);
        assert!(survives_saturated_client(&ranges(13.0), lag));
        assert!(!survives_saturated_client(&ranges(11.0), lag));
        let put = f("slow_multipart", &[("put_ms_mean", 2010.0)]);
        assert!(survives_saturated_client(&put, lag));
        // A large read's body at its stream's rate: 1 MiB at 8 MiB/s is 125 ms.
        let split = f(
            "small_ranges",
            &[
                ("mean_request_bytes", (1u64 << 20) as f64),
                ("stream_bytes_per_s", 8.0 * (1u64 << 20) as f64),
            ],
        );
        assert_eq!(excess_latency_ms(&split), Some(125.0));
        // A connection's setup, when the pool reused most of them, is a typical time.
        let setup = f(
            "cold_connections",
            &[
                ("reuse_ratio", 0.95),
                ("dns_p50_ms", 1.0),
                ("tcp_p50_ms", 10.0),
                ("tls_p50_ms", 20.0),
            ],
        );
        assert!(survives_saturated_client(&setup, lag));
        assert!(!survives_saturated_client(&setup, 20.0));
    }

    /// C9 (11.1): a capped downlink's evidence prints the fitted cap, not the run's logical
    /// read + write rate.
    #[test]
    fn a_capped_downlink_prints_the_fitted_rate() {
        let (reqs, ops) = crate::analysis::limits::tests::capped_link(false);
        let mut run = with_capacity(base(), reqs, ops);
        run.report.summary.mib_per_s = 99.0;
        let cap = derive(&run)
            .into_iter()
            .find(|x| x.code == "bandwidth_cap")
            .expect("the capped link is found");
        let fitted = cap.evidence.values["fitted_bytes_per_s"] / (1024.0 * 1024.0);
        assert!((7.0..9.0).contains(&fitted), "{fitted}");
        assert!(
            cap.evidence
                .text
                .ends_with(&format!("flat at {fitted:.1} MiB/s")),
            "{}",
            cap.evidence.text
        );
    }

    /// C10 (11.1): ranges fetched one after another are fetched concurrently; nothing is
    /// split.
    #[test]
    fn sequential_ranges_say_fetch_them_concurrently() {
        let r = remedy("small_ranges", Some("sequential"));
        assert_eq!(r.path.as_deref(), Some("read.concurrent"));
        assert!(r.with.is_empty(), "{r:#?}");
        assert!(!r.text.contains("split"), "{}", r.text);
        assert!(r.text.contains("concurrently"), "{}", r.text);
        let split = remedy("small_ranges", Some("concurrent"));
        assert!(
            split.text.contains("split each large read"),
            "{}",
            split.text
        );
    }

    // ---- 18.3: the loop tells the truth ----

    /// `n` requests of `run`, from `first` on every `step`th, answered 503 for want of nothing
    /// but the service; their operations sent another and succeeded.
    fn failing(mut run: Run, at: impl Fn(usize) -> bool, op_fails: bool) -> Run {
        let mut n = 0;
        for i in (0..run.reqs.len()).filter(|i| at(*i)) {
            run.reqs[i].status = 500;
            run.ops[i].ok = !op_fails;
            n += 1;
        }
        let r = &mut run.report;
        r.resilience.server_errors = n;
        if op_fails {
            r.summary.failed_ops = n;
            r.resilience.error_classes = [("server_error".to_owned(), n)].into();
        } else {
            r.resilience.retries = n;
            r.stages.shares.retry_ratio = 0.2;
        }
        run
    }

    fn of(run: &Run, code: &str) -> Finding {
        let all = derive(run);
        let found = all.iter().find(|x| x.code == code);
        found
            .cloned()
            .unwrap_or_else(|| panic!("no {code}: {all:#?}"))
    }

    /// C: failures that came together are an outage, which a short backoff does not outlast
    /// (18.2 shortened it, and 11 to 13 operations failed that had succeeded); one here and
    /// one there are not.
    #[test]
    fn an_outage_does_not_ask_for_a_shorter_backoff() {
        let outage = failing(
            quiet(),
            |i| (300..330).contains(&i) || (700..720).contains(&i),
            false,
        );
        let f = of(&outage, "errors");
        assert_eq!(f.remedy.path, None, "{f:#?}");
        assert!(f.remedy.text.contains("outlasts the outages"), "{f:#?}");
        assert!(f.evidence.text.contains("came together in time"), "{f:#?}");
        let random = failing(quiet(), |i| i % 20 == 3, false);
        let f = of(&random, "errors");
        assert_eq!(f.remedy.path.as_deref(), Some("layers.retry.min_delay"));
        // The backoff is what they cost.
        assert!((0.2..0.35).contains(&f.evidence.values[COST_KEY]), "{f:#?}");
    }

    /// E: attempts of retries that are not linked may have been recovered.
    #[test]
    fn attempts_of_unlinked_retries_are_not_failed_operations() {
        let mut run = failing(quiet(), |i| i % 20 == 3, true);
        run.report.resilience.retry_linking = crate::trace::RetryLinking::Unlinked;
        assert_eq!(non_throttle_failures(&run.report), 0);
        let f = of(&run, "errors");
        assert_eq!(f.severity, Severity::Warning);
        assert!(
            f.cause
                .contains("cannot tell whether a retry recovered them"),
            "{f:#?}"
        );
        assert!(
            f.remedy
                .text
                .contains(".with_notify(handle.retry_notify())"),
            "{f:#?}"
        );
        // Without a RetryLayer, and with what no retry repeats, a failure is one.
        let mut plain = run.clone();
        plain.report.spec.profile.operator.layers.retry = None;
        assert_eq!(non_throttle_failures(&plain.report), 50);
        assert_eq!(of(&plain, "errors").severity, Severity::Critical);
        run.report.resilience.error_classes = [("permission_denied".to_owned(), 50)].into();
        assert_eq!(non_throttle_failures(&run.report), 50);
        assert_eq!(of(&run, "errors").severity, Severity::Critical);
    }

    /// D: a read of an object that is not there is told as that.
    #[test]
    fn reads_of_missing_objects_are_not_blamed_on_credentials() {
        let mut run = failing(quiet(), |i| i % 10 == 3, true);
        run.reqs
            .iter_mut()
            .filter(|q| q.status == 500)
            .for_each(|q| q.status = 404);
        run.report.resilience.server_errors = 0;
        run.report.resilience.error_classes = [("not_found".to_owned(), 100)].into();
        let f = of(&run, "errors");
        assert_eq!(f.severity, Severity::Critical);
        assert!(
            f.cause.contains("asked for objects that do not exist"),
            "{f:#?}"
        );
        assert!(!f.remedy.text.contains("credentials"), "{f:#?}");
        assert!(!f.evidence.text.contains("lost their connection"), "{f:#?}");
    }

    /// I: the same objects are slow each time: a request sent again would be as slow.
    #[test]
    fn slow_objects_are_not_stragglers_to_cut() {
        let mut run = base();
        assert_eq!(
            of(&run, "tail_stragglers").remedy.path.as_deref(),
            Some("layers.tail_cut")
        );
        // The slow ones all ask for one of five objects, which nothing else asks for.
        for (i, o) in run.ops.iter_mut().enumerate() {
            let slow = i % 40 == 7;
            o.key = if slow {
                format!("slow{}", i % 5)
            } else {
                format!("k{}", i % 100)
            };
        }
        let f = of(&run, "tail_stragglers");
        assert_eq!(f.remedy.path, None, "{f:#?}");
        assert!(f.cause.contains("because of the objects"), "{f:#?}");
        assert!(f.remedy.text.contains("not a layer"), "{f:#?}");
    }

    /// `run` with every request moving `bytes` down over `body_us`, after `ttfb_us`.
    fn moving(mut run: Run, bytes: u64, ttfb_us: u64, body_us: u64) -> Run {
        run.report.target.scheme = "s3".into();
        run.report.workload.mix = vec![crate::model::MixEntry {
            op: "read.range".into(),
            weight: 1,
            ..Default::default()
        }];
        for (q, o) in run.reqs.iter_mut().zip(&mut run.ops) {
            (q.bytes_down, q.ttfb_us, q.body_us) = (bytes, ttfb_us, body_us);
            q.total_us = ttfb_us + body_us;
            q.reused = true;
            (o.bytes, o.latency_us) = (bytes, q.total_us);
            o.breakdown.backend_us = q.total_us;
        }
        run
    }

    /// G: 500 KiB at 4 MiB/s are 120 ms of one stream: the body against the first byte says
    /// that a read is worth splitting, not 1 MiB.
    #[test]
    fn a_read_under_a_mebibyte_on_a_slow_stream_is_split() {
        let slow = moving(quiet(), 500 << 10, 8_000, 120_000);
        let f = of(&slow, "small_ranges");
        assert_eq!(f.remedy.path.as_deref(), Some("read.concurrent"), "{f:#?}");
        assert!(f.evidence.values[COST_KEY] > 0.8, "{f:#?}");
        let none = |run: &Run| derive(run).iter().all(|f| f.code != "small_ranges");
        // Mostly the wait, a short body, or a small one.
        assert!(none(&moving(quiet(), 500 << 10, 200_000, 120_000)));
        assert!(none(&moving(quiet(), 500 << 10, 1_000, 3_000)));
        assert!(none(&moving(quiet(), 64 << 10, 8_000, 16_000)));
    }

    /// K: a disk has no stream to add, and one stream at link speed nothing to gain.
    #[test]
    fn one_upload_at_a_time_is_a_finding_only_on_a_slow_stream() {
        let puts = |api: crate::trace::Api, scheme: &str, upload_us: u64| {
            let mut run = moving(quiet(), 0, 2_000, 0);
            run.report.target.scheme = scheme.into();
            for (q, o) in run.reqs.iter_mut().zip(&mut run.ops) {
                q.api = api;
                q.method = "PUT".into();
                q.bytes_up = 32 << 20;
                q.send_us = upload_us;
                q.total_us = upload_us + 2_000;
                o.verb = "write".into();
                o.bytes = 32 << 20;
                o.latency_us = q.total_us;
            }
            let all = derive(&run);
            all.into_iter()
                .map(|f| f.code)
                .filter(|c| c.contains("put") || c.contains("multipart"))
                .collect::<Vec<_>>()
        };
        let put = crate::trace::Api::PutObject;
        assert_eq!(puts(put, "s3", 640_000), ["slow_multipart"]);
        assert!(puts(put, "s3", 10_000).is_empty(), "3 GiB/s");
        assert!(puts(put, "fs", 640_000).is_empty());
        assert!(puts(crate::trace::Api::UploadPart, "fs", 640_000).is_empty());
    }

    /// L: reads a cache answers at once are not waited for, one after another.
    #[test]
    fn reads_a_cache_answers_at_once_are_not_serial() {
        let with = |op_p50_ms: f64| {
            let mut run = quiet();
            run.report.units = vec![crate::trace::UnitStats {
                label: "page".into(),
                units_count: 200,
                p50_ms: 50.0,
                p99_ms: 60.0,
                mean_ms: 50.0,
                ops_per_unit: 5.0,
                waiting_reads_per_unit: 4.0,
                round_trips_per_unit: 5.0,
                storage_ratio: 0.95,
                op_p50_ms,
                ..Default::default()
            }];
            derive(&run).into_iter().find(|f| f.code == "serial_reads")
        };
        let f = with(10.0).expect("five reads of 10 ms in 50 ms");
        assert!((f.evidence.values[COST_KEY] - 0.8).abs() < 1e-9, "{f:#?}");
        assert!(with(0.0).is_some(), "an earlier trace does not say");
        assert!(with(0.02).is_none());
    }

    /// J: the costliest finding leads, whichever kind it is.
    #[test]
    fn a_cost_is_given_and_leads() {
        // 5 % of operations spend 830 ms more; each reads 500 KiB over 120 ms.
        let run = failing(
            moving(quiet(), 500 << 10, 8_000, 120_000),
            |i| i % 20 == 3,
            false,
        );
        let mut cheap = run;
        cheap.report.stages.shares.retry_ratio = 0.02;
        let all = derive(&cheap);
        assert_eq!(all[0].code, "small_ranges", "{all:#?}");
        for f in &all {
            assert!(f.evidence.values.contains_key(COST_KEY), "{f:#?}");
        }
    }
}
