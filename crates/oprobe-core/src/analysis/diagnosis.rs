//! Bottleneck attribution (where operation time went), the stage shares and the run's checks.
//! Findings are [`super::findings`].

use serde::{Deserialize, Serialize};

use super::censoring::StalledOpenLoop;
use crate::trace::Snapshot;
use crate::util::fmt_ms;

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    #[default]
    Info,
    Warning,
    Critical,
}

impl Severity {
    pub fn label(&self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// The layer that dominates operation latency.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Bottleneck {
    #[default]
    None,
    /// Waiting for in-flight request permits / pooled connections.
    ClientQueue,
    /// Client-side processing (CPU, OpenDAL, response consumption).
    Client,
    /// DNS / TCP / TLS / proxy handshakes.
    Connect,
    /// Uploading request bodies.
    Upload,
    /// Server time to first byte.
    ServerLatency,
    /// Downloading response bodies.
    Download,
    /// Rate limiting (429/503).
    Throttling,
    /// Sleeping between retry attempts (errors that are not throttling).
    RetryBackoff,
    /// In-process backend (memory/fs) service time.
    LocalBackend,
}

impl Bottleneck {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Bottleneck::None => "none",
            Bottleneck::ClientQueue => "client queue",
            Bottleneck::Client => "client processing",
            Bottleneck::Connect => "connection setup",
            Bottleneck::Upload => "upload transfer",
            Bottleneck::ServerLatency => "server latency (TTFB)",
            Bottleneck::Download => "download transfer",
            Bottleneck::Throttling => "throttling (429/503)",
            Bottleneck::RetryBackoff => "retry backoff",
            Bottleneck::LocalBackend => "local backend",
        }
    }
}

/// Share of total operation time spent in each layer (fractions sum to ~1).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TimeShares {
    pub queue: f64,
    pub cache: f64,
    pub connect: f64,
    pub upload: f64,
    pub server: f64,
    pub download: f64,
    /// Retry layer sleeping between attempts.
    #[serde(default)]
    pub retry: f64,
    pub client: f64,
}

/// Where a run's operation time went: the dominant layer and a one-line headline.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub(crate) struct Diagnosis {
    pub bottleneck: Bottleneck,
    pub headline: String,
    pub shares: TimeShares,
}

/// Compute where operation time went. Backend time is split into request stages in
/// proportion to the measured per-request stage totals.
pub fn time_shares(s: &Snapshot) -> TimeShares {
    let (mut q, mut c, mut b, mut rt, mut cl) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for v in &s.verbs {
        let n = v.count as f64;
        q += v.breakdown.queue_ms * n;
        c += v.breakdown.cache_ms * n;
        b += v.breakdown.backend_ms * n;
        rt += v.breakdown.retry_ms * n;
        cl += v.breakdown.client_ms * n;
    }
    let total = q + c + b + rt + cl;
    if total <= 0.0 {
        return TimeShares::default();
    }
    // Request-level stage totals (excluding queue and consumer stall).
    let (mut conn, mut up, mut srv, mut down) = (0.0, 0.0, 0.0, 0.0);
    for a in &s.apis {
        let n = a.stages.total.count as f64;
        conn += a.stages.connect.mean * a.stages.connect.count as f64;
        up += a.stages.send.mean * n;
        srv += a.stages.ttfb.mean * n;
        down += a.stages.body.mean * n;
    }
    let net = conn + up + srv + down;
    let f = |x: f64| if net > 0.0 { b * x / net / total } else { 0.0 };
    TimeShares {
        queue: q / total,
        cache: c / total,
        connect: f(conn),
        upload: f(up),
        server: if net > 0.0 { f(srv) } else { b / total },
        download: f(down),
        retry: rt / total,
        client: cl / total,
    }
}

/// The bottleneck of a snapshot: the layer with the largest share of operation time
/// (throttling when more than 1 % of requests were throttled, the client when its CPU is
/// saturated) and a headline saying so.
pub(crate) fn diagnose(s: &Snapshot, network: bool) -> Diagnosis {
    let shares = time_shares(s);
    let requests = s.connections.requests.max(1) as f64;
    let thr = s.resilience.throttled_responses;
    let candidates = [
        (Bottleneck::ClientQueue, shares.queue),
        (Bottleneck::Connect, shares.connect),
        (Bottleneck::Upload, shares.upload),
        (
            if network {
                Bottleneck::ServerLatency
            } else {
                Bottleneck::LocalBackend
            },
            shares.server,
        ),
        (Bottleneck::Download, shares.download),
        (Bottleneck::RetryBackoff, shares.retry),
        (Bottleneck::Client, shares.client + shares.cache),
    ];
    let (mut bottleneck, top_share) = candidates
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or((Bottleneck::None, 0.0));
    if s.summary.ops == 0 {
        bottleneck = Bottleneck::None;
    }
    if thr as f64 / requests > 0.01 {
        bottleneck = Bottleneck::Throttling;
    }
    // The client's CPU as the fit and the findings read it (11.2).
    let cpu_busy = crate::engine::selfobs::cpu_busy_ratio(
        s.self_obs.as_ref().and_then(|o| o.cpu_ratio),
        &s.client,
    );
    // A saturated load generator overrides any stage share (A9).
    if cpu_busy >= crate::analysis::limits::CLIENT_BOUND_RATIO
        && !matches!(bottleneck, Bottleneck::Throttling | Bottleneck::None)
    {
        bottleneck = Bottleneck::Client;
    }
    let lat = &s.summary.latency;
    let headline = match bottleneck {
        Bottleneck::None => "No operations completed in the measurement window.".to_owned(),
        Bottleneck::Throttling => format!(
            "Throttling-bound: {} of operation time is retry backoff after 429/503 ({} of requests rejected).",
            crate::util::percent(shares.retry, 0),
            crate::util::percent(thr as f64 / requests, 1)
        ),
        b => format!(
            "{}-bound: {} of operation time is spent in {} (p50 {} / p99 {}).",
            capitalize(b.label()),
            crate::util::percent(top_share, 0),
            b.label(),
            fmt_ms(lat.p50),
            fmt_ms(lat.p99)
        ),
    };
    Diagnosis {
        bottleneck,
        headline,
        shares,
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The most operations a run may fail before the run itself is a problem (1 %).
pub(crate) const MAX_ERROR_RATIO: f64 = 0.01;

/// Whether an attempt that failed as `class` may have been sent again: OpenDAL's RetryLayer
/// retries what is temporary, and a request it or a TailCutLayer dropped shows as cancelled.
/// A `rate_limited` that no 429/503 of the service explains is the client's own refusal.
pub(crate) fn may_be_retried(class: &str, r: &crate::trace::ResilienceStats) -> bool {
    match class {
        "server_error" | "network" | "connect" | "timeout" | "tail_cut" | "cancelled" => true,
        "rate_limited" => r.throttled_responses > 0,
        _ => false,
    }
}

/// Failed operations that may be attempts a retry recovered: those of a trace that did not link
/// its retries (each attempt is an operation of its own there), from an application that
/// retries, by what they failed with. 18.2 called them failed operations.
pub(crate) fn unsettled(
    r: &crate::trace::ResilienceStats,
    operator: &crate::operator::OperatorSpec,
) -> u64 {
    if r.retry_linking != crate::trace::RetryLinking::Unlinked || operator.layers.retry.is_none() {
        return 0;
    }
    (r.error_classes.iter())
        .filter(|(k, _)| may_be_retried(k, r))
        .map(|(_, n)| n)
        .sum()
}

/// The run's own problems, one line each: corrupted data, more than [`MAX_ERROR_RATIO`] of the
/// operations failed, no operation completed, or a stalled open loop. Any problem makes the
/// verdict critical. They are fixed checks, not objectives a user sets (oprobe 10 has no SLA).
///
/// A stalled open loop needs no limit to be judged ([`StalledOpenLoop`]): when more than 1 %
/// of the scheduled arrivals never completed, the p99 of the arrivals has no upper bound,
/// however fast the operations that did complete were.
pub(crate) fn run_problems(s: &Snapshot, operator: &crate::operator::OperatorSpec) -> Vec<String> {
    let mut problems = Vec::new();
    if s.integrity.corrupted > 0 {
        problems.push(format!(
            "{} corrupted objects (CRC32C mismatch); corrupted data is never acceptable",
            s.integrity.corrupted
        ));
    }
    let failed = (s.summary.failed_ops).saturating_sub(unsettled(&s.resilience, operator));
    let error_ratio = failed as f64 / s.summary.ops.max(1) as f64;
    if error_ratio > MAX_ERROR_RATIO {
        problems.push(format!(
            "{:.2}% of operations failed ({failed} of {}), limit {}%",
            error_ratio * 100.0,
            s.summary.ops,
            MAX_ERROR_RATIO * 100.0
        ));
    }
    if s.summary.ops == 0 {
        problems.push("no operation completed in the measurement window".into());
    }
    if let Some(stalled) = StalledOpenLoop::of(s.open_loop.as_ref(), s.summary.latency.p99) {
        problems.push(stalled.describe());
    }
    problems
}

#[cfg(test)]
mod problem_tests {
    use super::*;
    use crate::trace::{Quantiles, Summary, VerbStats};

    fn problems(s: &Snapshot) -> Vec<String> {
        run_problems(s, &crate::operator::OperatorSpec::from_url("s3://b"))
    }

    fn snap(ops: u64, failed: u64) -> Snapshot {
        Snapshot {
            summary: Summary {
                ops,
                failed_ops: failed,
                error_rate: failed as f64 / ops.max(1) as f64,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn errors_above_one_percent_and_any_corruption_are_problems() {
        assert!(problems(&snap(1000, 10)).is_empty(), "1% is allowed");
        let v = problems(&snap(1000, 11));
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("failed"), "{v:?}");
        let mut s = snap(1000, 0);
        s.integrity.corrupted = 1;
        assert!(!problems(&s).is_empty());
        // Throttling absorbed by retries is a finding, never a problem of the run.
        let mut s = snap(100, 0);
        s.verbs = vec![VerbStats {
            verb: "read.full".into(),
            count: 100,
            throttled: 50,
            latency: Quantiles {
                p99: 900.0,
                ..Default::default()
            },
            ..Default::default()
        }];
        s.resilience.throttled_responses = 50;
        s.connections.requests = 400;
        assert!(problems(&s).is_empty());
        assert!(!problems(&snap(0, 0)).is_empty(), "no operation completed");
    }

    /// 12.0: a headline never rounds a stage's share up to all of the time.
    #[test]
    fn a_headline_never_claims_all_of_the_time() {
        let mut s = snap(1000, 0);
        s.verbs = vec![VerbStats {
            verb: "read.full".into(),
            count: 1000,
            ..Default::default()
        }];
        s.verbs[0].breakdown.backend_ms = 99.6;
        s.verbs[0].breakdown.client_ms = 0.4;
        let h = diagnose(&s, true).headline;
        assert!(h.contains("-bound: 99.6% of operation time"), "{h}");
    }

    /// An open-loop run against a target that stalls: the operations that completed were
    /// fast, but most arrivals never completed. 9.1 passed the run; 9.2 failed it only against
    /// a p99 limit no flag could set. It is judged with no limit at all.
    #[test]
    fn a_stalled_open_loop_is_a_problem_without_any_limit() {
        use crate::trace::OpenLoopStats;
        // 200 operations of 5 ms, then `censored` arrivals that never completed.
        let stalled = |censored: u64| {
            let mut s = snap(200, 0);
            s.verbs = vec![VerbStats {
                verb: "read.full".into(),
                count: 200,
                latency: Quantiles {
                    count: 200,
                    p99: 5.0,
                    ..Default::default()
                },
                ..Default::default()
            }];
            // The recorder's distribution holds every arrival, a censored one at its wait.
            s.summary.latency.p99 = if censored > 2 { 7_900.0 } else { 5.0 };
            s.open_loop = Some(OpenLoopStats {
                missed: censored,
                censored_count: censored,
                intended_count: 200 + censored,
                ..Default::default()
            });
            s
        };
        let v = problems(&stalled(800));
        assert_eq!(v.len(), 1, "{v:?}");
        let b = &v[0];
        assert!(
            b.starts_with("800 of 1000 scheduled arrivals never completed (80.0%)"),
            "{b}"
        );
        // The bound is the run's own p99, not a histogram bin's edge (W2).
        assert!(b.contains("the p99 is at least 7.90"), "{b}");
        assert!(b.ends_with("has no upper bound"), "{b}");
        // 1 % of the arrivals cut off at the window's end still bounds the p99: no breach.
        assert!(problems(&stalled(2)).is_empty());
        // Every arrival completed, or a closed loop: nothing to say.
        assert!(problems(&stalled(0)).is_empty());
        let mut closed = stalled(800);
        closed.open_loop = None;
        assert!(problems(&closed).is_empty());
    }
}
