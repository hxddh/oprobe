//! Build a [`Report`] (and the full [`Run`]) from what the engine measured.

use std::collections::HashMap;
use std::time::SystemTime;

use super::report::*;
use super::{ReqRow, Run, RunId};
use crate::analysis::censoring::StalledOpenLoop;
use crate::analysis::diagnosis::{Severity, diagnose, run_problems};
use crate::analysis::hypothesis::HypothesisKind;
use crate::config::{Knobs, OpKind, Profile};
use crate::engine::CleanupSummary;
use crate::errors::exit;
use crate::trace::{Snapshot, TraceRows};

/// Everything a report is built from.
pub struct ReportInput<'a> {
    pub run_id: &'a RunId,
    /// Configured target name, when the command used one.
    pub target_name: Option<String>,
    pub profile: &'a Profile,
    /// Knobs the window ran with.
    pub knobs: &'a Knobs,
    /// What OpenDAL did with them on this service (default: not known, as for a trace).
    pub effective: super::EffectiveKnobs,
    pub snapshot: Snapshot,
    pub trace: TraceRows,
    pub cleanup: CleanupSummary,
    pub warnings: Vec<String>,
    pub started_at: SystemTime,
    pub ended_at: SystemTime,
    /// The run's spec (`RunSpec::new` of the profile before the session normalised it, at the
    /// target as given); `None`: derived from `profile` and `target_name`.
    pub spec: Option<super::spec::RunSpec>,
}

/// Replace the recorder's histogram percentiles (summary and per verb) with exact ones from
/// the operation rows, so the report and its findings read the same estimator (design v4
/// §4). Only when the rows are complete: not sampled, the rows of the window are the
/// operations the recorder counted (within 0.05 %, for operations straddling the end), and no
/// latency was censored: a missed open-loop arrival and an operation cut at the end of a prove
/// trial have no row, and their lower bounds must stay in the percentiles (T3: no coordinated
/// omission), so the recorder's histogram is kept.
fn exact_latency(snapshot: &mut Snapshot, ops: &[super::OpRow], sampled: bool) {
    let censored = snapshot.summary.censored_ops > 0
        || snapshot
            .open_loop
            .as_ref()
            .is_some_and(|ol| ol.censored_count > 0 || ol.missed > 0);
    if sampled || ops.is_empty() || censored {
        return;
    }
    let window_us = (snapshot.elapsed_s * 1e6).ceil() as i64;
    let rows: Vec<&super::OpRow> = ops
        .iter()
        .filter(|o| o.t_us() >= 0 && o.t_us() < window_us.max(1))
        .collect();
    let counted = snapshot.summary.ops;
    // At most 0.05 % of the operations without a row (W9, 11.0: 10.1 allowed 1 %, a whole
    // p99's worth): the slowest could be the ones missing, and p99.9 moves by at most as much.
    let close = |n: u64, m: u64| n.abs_diff(m) as f64 <= (m as f64 * 0.0005).max(1.0);
    if !close(rows.len() as u64, counted) {
        return;
    }
    let mut all: Vec<u64> = rows.iter().map(|o| o.latency_us()).collect();
    if let Some(q) = crate::analysis::stats::exact_quantiles(&mut all) {
        snapshot.summary.latency = q;
    }
    for v in &mut snapshot.verbs {
        let mut lat: Vec<u64> = rows
            .iter()
            .filter(|o| o.verb() == v.verb.as_str())
            .map(|o| o.latency_us())
            .collect();
        if close(lat.len() as u64, v.count)
            && let Some(q) = crate::analysis::stats::exact_quantiles(&mut lat)
        {
            v.latency = q;
        }
    }
}

/// The warning a partial run carries in `report.warnings`.
fn partial_warning(
    p: &PartialInfo,
    configured_s: f64,
    v: &crate::analysis::findings::Validity,
) -> String {
    format!(
        "partial run: {} after {:.1} s of the {:.1} s window{}",
        p.reason.describe(),
        p.measured_s,
        configured_s,
        if v.suppress {
            "; performance findings are suppressed"
        } else if v.confident_only {
            "; low-confidence findings are dropped"
        } else {
            ""
        }
    )
}

/// Apply the run's validity to its findings, warnings, headline and verdict (after the
/// findings are derived, and again when [`mark_partial`] learns more).
pub(crate) fn finish(run: &mut Run) {
    let breached = !run.report.verdict.problems.is_empty();
    let findings = std::mem::take(&mut run.report.findings);
    let (findings, validity) = crate::analysis::findings::validity(&run.report, findings);
    let unsteady = crate::analysis::steady::unsteady(run);
    let r = &mut run.report;
    r.findings = findings;
    r.warnings.retain(|w| !w.starts_with("partial run: "));
    if let Some(p) = &r.run.partial {
        let w = partial_warning(p, r.workload.duration_s, &validity);
        r.warnings.push(w);
    }
    r.verdict.headline = headline(r);
    // Beside a finding it is a sentence of its own, after it: the finding leads. An open loop
    // that stalled already said that its latencies grew.
    let stalled = StalledOpenLoop::of(r.open_loop.as_ref(), r.summary.latency.p99).is_some();
    let unsteady = unsteady.filter(|_| r.summary.ops > 0 && (r.findings.is_empty() || !stalled));
    if let Some(u) = &unsteady {
        r.verdict.headline = if r.findings.is_empty() {
            format!(
                "No finding explains it, but the run was not steady: {}.",
                u.sentence()
            )
        } else {
            format!(
                "{}. The run was not steady: {}.",
                r.verdict.headline.trim_end_matches('.'),
                u.sentence()
            )
        };
    }
    r.verdict.unsteady = unsteady;
    // Failures that a retry ends lead with what they are: that the rest of the run cannot be
    // judged is the finding after them.
    let named = validity.failing && r.findings.first().is_some_and(|f| f.code == "errors");
    if let Some(why) = validity.invalid.as_ref().filter(|_| !named) {
        r.verdict.headline = format!("Run invalid: {why}.");
    } else if let (Some(p), true) = (&r.run.partial, validity.suppress && !named) {
        r.verdict.headline = format!(
            "Partial run ({} after {:.1} s): too short to judge performance.",
            p.reason.describe(),
            p.measured_s
        );
    }
    let worst = r.worst_severity();
    // A partial run (a budget stop, an interruption) is worth a look, never a judgement: its
    // numbers cover part of the window (docs/reading-the-profile.md).
    r.verdict.level = if r.is_partial() {
        VerdictLevel::Review
    } else if breached || worst == Severity::Critical {
        VerdictLevel::Critical
    } else if worst == Severity::Warning {
        VerdictLevel::Attention
    } else if !r.warnings.is_empty() || unsteady.is_some() {
        VerdictLevel::Review
    } else {
        VerdictLevel::Ok
    };
}

/// How a run varies its own load: the flag a headline names. `prove` has nothing to prove on
/// a run with no finding, so the headline never points at it.
const VARY_THE_LOAD: &str = "`--set shape=ramp:FROM..TO/D` (arrivals per second, over D)";

/// The verdict line (design v6 §3): the top finding's cause; with no finding, where the time
/// went — and when nothing throttled, that a run at a steady load shows no limit, and how to
/// vary the load (N2). An open loop that stalled says so first, with its arithmetic
/// ([`StalledOpenLoop`]): its latencies are lower bounds, whatever the findings say.
pub(crate) fn headline(r: &Report) -> String {
    let what = what_happened(r);
    match StalledOpenLoop::of(r.open_loop.as_ref(), r.summary.latency.p99) {
        Some(stalled) if r.summary.ops > 0 => format!("{}. {what}", stalled.describe()),
        _ => what,
    }
}

/// The bandwidth the operator's ThrottleLayer allows, when the run moved about as much and
/// spent its time in the client: the layer's wait.
fn own_throttle(r: &Report) -> Option<crate::util::ByteSize> {
    let t = r.spec.profile.operator.layers.throttle.as_ref()?;
    (r.stages.bottleneck == crate::analysis::diagnosis::Bottleneck::Client
        && r.summary.mib_per_s * 1024.0 * 1024.0 >= t.bandwidth.0 as f64 * 0.8)
        .then_some(t.bandwidth)
}

/// Whether a run without findings cannot show a limit because its load held steady: the time
/// is the service's and nothing was rejected, and a limit, if there is one, shows only when
/// the load changes.
pub(crate) fn load_not_varied(r: &Report) -> bool {
    use crate::analysis::diagnosis::Bottleneck::{Download, ServerLatency, Upload};
    let kind = r.capacity.selected().map(|h| h.kind);
    r.findings.is_empty()
        && r.summary.ops > 0
        && r.resilience.throttled_responses == 0
        && !r.is_trace()
        // A replay's load is the recording's: nothing to vary.
        && r.spec.profile.workload.replay.is_none()
        && (kind == Some(HypothesisKind::Queueing)
            || matches!(r.stages.bottleneck, ServerLatency | Download | Upload))
}

fn what_happened(r: &Report) -> String {
    if let Some(f) = r.findings.first() {
        return f.cause.clone();
    }
    if r.summary.ops == 0 {
        return "No operations completed in the measurement window.".into();
    }
    let found = format!(
        "No finding: {} (p50 {} · p99 {}).",
        // The wait for the operator's own throttle is the client's time, not its work (18.2).
        match own_throttle(r) {
            Some(rate) => format!("the operator's own ThrottleLayer ({rate}/s) sets the pace"),
            None => format!("{} dominates", r.stages.bottleneck.label()),
        },
        crate::util::fmt_ms(r.summary.latency.p50),
        crate::util::fmt_ms(r.summary.latency.p99)
    );
    if load_not_varied(r) {
        // One next step (9.8 U1: the headline said a ramp, and `next` four times the load).
        match r.ceiling_spec() {
            Some(_) => format!(
                "{found} The load was not varied, so this run cannot show a limit: the next step runs it at a higher load."
            ),
            None => format!(
                "{found} The load was not varied, so this run cannot show a limit: vary it with {VARY_THE_LOAD}."
            ),
        }
    } else {
        found
    }
}

/// Mark a built run as partial (a budget stopped it, it was cancelled after the window, …):
/// `run.partial`, the warning, suppressed findings and the verdict follow. A budget stop is
/// kept over a plain interruption (the budget is why it was interrupted).
pub(crate) fn mark_partial(run: &mut Run, reason: PartialReason) {
    let r = &mut run.report;
    let reason = match &r.run.partial {
        Some(p) if p.reason == PartialReason::Budget => PartialReason::Budget,
        _ => reason,
    };
    r.run.partial = Some(PartialInfo {
        reason,
        measured_s: r.run.window_s,
    });
    finish(run);
}

fn request_p99(reqs: &[ReqRow], weights: &crate::util::IdMap<f64>) -> RequestStagesP99 {
    let w = |r: &ReqRow| weights.get(&r.op_id()).copied().unwrap_or(1.0);
    let col = |f: &dyn Fn(&ReqRow) -> Option<u64>| -> f64 {
        let mut v: Vec<(u64, f64)> = reqs.iter().filter_map(|r| Some((f(r)?, w(r)))).collect();
        crate::analysis::stats::weighted_quantile_us_ms(&mut v, 0.99)
    };
    RequestStagesP99 {
        queue_ms: col(&|r| Some(r.queue_us())),
        connect_ms: col(&|r| (!r.reused() && r.connect_us() > 0).then(|| r.connect_us())),
        send_ms: col(&|r| Some(r.send_us())),
        ttfb_ms: col(&|r| Some(r.ttfb_us())),
        body_ms: col(&|r| Some(r.body_us())),
        stall_ms: col(&|r| Some(r.stall_us())),
        total_ms: col(&|r| Some(r.total_us())),
    }
}

fn remotes(reqs: &[ReqRow], weights: &crate::util::IdMap<f64>) -> Vec<RemoteStats> {
    #[derive(Default)]
    struct RemoteAccum {
        requests: f64,
        errors: f64,
        bytes_down: f64,
        lat: Vec<(u64, f64)>,
    }

    // `None`: network requests that failed with no connection (a reset, a refused dial), kept
    // in their own row so the table counts every request.
    let mut by: HashMap<Option<std::net::SocketAddr>, RemoteAccum> = HashMap::new();
    for r in reqs {
        let key = match r.remote() {
            Some(a) => Some(Some(a)),
            None if r.status() == 0 && r.protocol() != crate::model::WireProtocol::Inproc => {
                Some(None)
            }
            None => None,
        };
        if let Some(a) = key {
            let w = weights.get(&r.op_id()).copied().unwrap_or(1.0);
            let e = by.entry(a).or_default();
            e.requests += w;
            let is_cut = r.detail().is_some_and(|d| d.cut);
            if r.is_error() && r.status() != 404 && !is_cut {
                e.errors += w;
            }
            e.bytes_down += r.bytes_down() as f64 * w;
            e.lat.push((r.total_us(), w));
        }
    }
    let mut out: Vec<RemoteStats> = by
        .into_iter()
        .map(|(a, mut acc)| RemoteStats {
            remote: a.map_or_else(
                || crate::analysis::slice::NO_CONNECTION.to_owned(),
                |a| a.to_string(),
            ),
            requests_count: acc.requests.round() as u64,
            errors_count: acc.errors.round() as u64,
            bytes_down: acc.bytes_down.round() as u64,
            p50_ms: crate::analysis::stats::weighted_quantile_us_ms(&mut acc.lat, 0.50),
            p99_ms: crate::analysis::stats::weighted_quantile_us_ms(&mut acc.lat, 0.99),
        })
        .collect();
    out.sort_by(|a, b| {
        b.requests_count
            .cmp(&a.requests_count)
            .then(a.remote.cmp(&b.remote))
    });
    out
}

fn mix_entry(m: &crate::config::OpSpec) -> MixEntry {
    let mut e = MixEntry {
        weight: m.weight,
        ..Default::default()
    };
    match &m.op {
        OpKind::Read { size } => {
            e.op = "read".into();
            e.size_bytes = size.map(|s| s.0);
        }
        OpKind::ParquetScan {
            columns,
            column_size,
            footer_size,
            suffix,
        } => {
            e.op = "parquet_scan".into();
            e.columns_count = Some(*columns);
            e.column_bytes = Some(column_size.0);
            e.footer_bytes = Some(footer_size.0);
            e.suffix = suffix.then_some(true);
        }
        OpKind::Write { size } => {
            e.op = "write".into();
            e.size_bytes = Some(size.0);
        }
        OpKind::MultipartWrite { size } => {
            e.op = "multipart_write".into();
            e.size_bytes = Some(size.0);
        }
        OpKind::Stat => e.op = "stat".into(),
        OpKind::List { recursive } => {
            e.op = "list".into();
            e.recursive = Some(*recursive);
        }
        OpKind::Delete { batch } => {
            e.op = "delete".into();
            e.batch_count = Some(*batch);
        }
        OpKind::Copy => e.op = "copy".into(),
        OpKind::PresignedRead => e.op = "presigned_read".into(),
        OpKind::ConditionalWrite { size } => {
            e.op = "conditional_write".into();
            e.size_bytes = Some(size.0);
        }
        OpKind::MetadataWrite { size, entries } => {
            e.op = "metadata_write".into();
            e.size_bytes = Some(size.0);
            e.metadata_entries_count = Some(*entries);
        }
    }
    e
}

/// The workload of a profile in report form (preset defaults applied).
pub(crate) fn workload_info(p: &Profile) -> WorkloadInfo {
    let w = &p.workload;
    let ds = w.effective_dataset();
    WorkloadInfo {
        preset: match w.replay {
            Some(_) => "replay".to_owned(),
            None => w.preset.slug().to_owned(),
        },
        duration_s: w.duration.get().as_secs_f64(),
        warmup_s: w.warmup.get().as_secs_f64(),
        max_ops_count: w.max_ops,
        rate_per_s: w.peak_rate(),
        access: w.effective_access().to_string(),
        dataset: DatasetInfo {
            objects_count: ds.objects as u64,
            object_size_bytes: ds.object_size.0,
            partitions_count: ds.partitions as u64,
            existing_prefix: ds.existing_prefix.clone(),
            persist: ds.persist,
        },
        mix: w.effective_mix().iter().map(mix_entry).collect(),
        verify: w.verify,
        cleanup: w.cleanup,
        seed: w.seed,
    }
}

/// Rows for slow operations that sampling dropped, rebuilt from the recorder's slow-op samples
/// (which also carry the await-tree call stacks).
fn ensure_slowest(snapshot: &Snapshot, trace: &mut TraceRows) {
    let present: std::collections::HashSet<u64> = trace.ops.iter().map(|o| o.op_id()).collect();
    for s in &snapshot.slow_ops {
        if let Some(row) = trace.ops.iter_mut().find(|o| o.op_id() == s.op_id) {
            if row.await_tree().is_none() {
                row.await_tree = s.await_tree.clone();
            }
            continue;
        }
        if present.contains(&s.op_id) {
            continue;
        }
        let us = |ms: f64| (ms * 1000.0).round() as u64;
        let t_us = (s.at_s * 1e6) as i64;
        let mut row = crate::trace::log::op_row(
            s.op_id,
            "",
            s.key.clone(),
            t_us,
            us(s.latency_ms),
            s.bytes,
            s.error.clone(),
            s.requests.iter().any(|r| r.is_throttle()),
            s.retries,
            [
                us(s.breakdown.queue_ms),
                us(s.breakdown.cache_ms),
                us(s.breakdown.backend_ms),
                us(s.breakdown.retry_ms),
                us(s.breakdown.client_ms),
            ],
            s.requests.len() as u64,
        );
        row.verb = std::borrow::Cow::Owned(s.verb.clone());
        row.await_tree = s.await_tree.clone();
        trace.ops.push(row);
        let att = crate::trace::log::attempts(&s.requests);
        for (i, r) in s.requests.iter().cloned().enumerate() {
            let n = att.as_ref().map_or(1, |a| a[i]);
            trace
                .reqs
                .push(crate::trace::log::req_row(r, s.op_id, t_us, n));
        }
    }
    crate::store::runfile::sort_rows(&mut trace.ops, |o| (o.t_us(), o.op_id()));
    crate::store::runfile::sort_rows(&mut trace.reqs, |r| (r.t_us(), r.op_id()));
}

/// Build the report and keep the trace rows next to it.
pub fn build_run(i: ReportInput<'_>) -> Run {
    let ReportInput {
        run_id,
        target_name,
        profile,
        knobs,
        effective,
        mut snapshot,
        mut trace,
        cleanup,
        warnings,
        started_at,
        ended_at,
        spec,
    } = i;
    let spec = spec.unwrap_or_else(|| {
        let target_ref = target_name
            .clone()
            .or_else(|| profile.target().url.clone())
            .unwrap_or_else(|| profile.target().display());
        super::spec::RunSpec::new(profile, target_ref)
    });
    ensure_slowest(&snapshot, &mut trace);
    super::normalize::answered(&mut snapshot, &mut trace, false);
    super::normalize::fold_sliver(&mut snapshot.timeline, snapshot.elapsed_s);
    let sampled = trace.sampled();
    exact_latency(&mut snapshot, &trace.ops, sampled);
    let t = &profile.target();
    let endpoint = t.endpoint();
    let diagnosis = diagnose(&snapshot, t.is_network());
    let problems = run_problems(&snapshot, &profile.operator);
    let mut options = crate::util::redact_options(&t.options);
    options.remove("ca_cert_pem");
    let interrupted = snapshot.interrupted;
    let workload = workload_info(profile);
    let mut warnings = warnings;
    let chunked_writes = workload
        .mix
        .iter()
        .any(|m| m.weight > 0 && m.op == "multipart_write");
    if chunked_writes
        && effective.write_chunk_size != 0
        && effective.write_chunk_size != knobs.chunk_size.0
    {
        warnings.push(format!(
            "chunk_size {} is outside {}'s multipart part-size limits: OpenDAL wrote {} parts (the requested size was not measured)",
            crate::util::ByteSize(knobs.chunk_size.0),
            t.scheme,
            crate::util::ByteSize(effective.write_chunk_size)
        ));
    }
    // A problem of the run is reported, not an exit code (design v6 §8: 3 is Prove's "refuted").
    let exit_code = if interrupted {
        exit::INTERRUPTED
    } else {
        exit::OK
    };
    let op_weights: crate::util::IdMap<f64> = trace
        .ops
        .iter()
        .filter(|o| (o.weight() - 1.0).abs() > f64::EPSILON)
        .map(|o| (o.op_id(), o.weight()))
        .collect();
    let c = &snapshot.connections;
    let network = Network {
        tls: TlsInfo {
            version: c.tls_version.clone(),
            alpn: c.alpn.clone(),
            cipher: (!c.cipher.is_empty()).then(|| c.cipher.clone()),
            handshake: c.tls,
            handshakes: crate::net::stats::tls_handshakes(&trace.reqs),
        },
        tcp: TcpInfo {
            dns: c.dns,
            connect: c.tcp,
            proxy_connect: c.proxy_connect,
            dialed_count: c.dialed,
            kernel: crate::net::stats::tcp_kernel(&trace.reqs),
        },
        remotes: remotes(&trace.reqs, &op_weights),
    };
    let heatmap = Heatmap::from_timeline(&snapshot.timeline, snapshot.elapsed_s, 120)
        .unwrap_or_else(|| Heatmap::from_ops(&trace.ops, snapshot.elapsed_s, 120));
    let stages = Stages {
        bottleneck: diagnosis.bottleneck,
        shares: (&diagnosis.shares).into(),
        per_verb: snapshot
            .verbs
            .iter()
            .map(|v| VerbBreakdown {
                verb: v.verb.clone(),
                breakdown: v.breakdown,
            })
            .collect(),
        request_p99: request_p99(&trace.reqs, &op_weights),
    };
    let region = t.options.get("region").cloned();
    // Saturation is judged against the run's own requests (§2, 11.1): the probe could not.
    let self_stats = crate::model::SelfStats::from_observation(
        &snapshot.client,
        snapshot.self_obs.as_ref(),
        crate::engine::selfobs::median_request_ms(&trace.reqs, &trace.ops),
    );
    warnings.extend(self_stats.stall_warning(snapshot.elapsed_s));
    let capacity = crate::analysis::capacity::estimate_with(
        &trace.reqs,
        &trace.ops,
        crate::analysis::capacity::Window::measured(snapshot.elapsed_s),
        &crate::analysis::capacity::FitInputs::of(&self_stats),
    );
    let partial = interrupted.then_some(PartialInfo {
        reason: PartialReason::Interrupted,
        measured_s: snapshot.elapsed_s,
    });
    let report = Report {
        schema: REPORT_SCHEMA.to_owned(),
        spec,
        capacity,
        run: RunInfo {
            id: run_id.to_string(),
            source: RunSource::Run,
            label: profile.name.clone(),
            parent_id: None,
            started_at: crate::util::fmt_rfc3339(started_at),
            ended_at: crate::util::fmt_rfc3339(ended_at),
            window_s: snapshot.elapsed_s,
            partial,
            sampled,
            trace: trace.info.clone(),
            oprobe_version: env!("CARGO_PKG_VERSION").to_owned(),
            app_opendal: (profile.workload.replay.as_ref()).and_then(|r| r.opendal.clone()),
            host: HostInfo::current(),
            env: EnvInfo {
                region,
                provider: None,
            },
        },
        target: TargetInfo {
            name: target_name,
            display: t.display(),
            scheme: t.scheme.clone(),
            endpoint: if t.is_network() { endpoint } else { None },
            options,
            proxy: c.proxy.as_deref().map(crate::util::strip_url_credentials),
        },
        workload,
        effective_write: effective,
        verdict: Verdict {
            level: VerdictLevel::Ok,
            headline: diagnosis.headline.clone(),
            exit_code,
            bottleneck: diagnosis.bottleneck,
            problems,
            unsteady: None,
        },
        summary: snapshot.summary.clone(),
        stages,
        apis: snapshot.apis.clone(),
        verbs: snapshot.verbs.clone(),
        connections: snapshot.connections.clone(),
        network,
        resilience: snapshot.resilience.clone(),
        bytes: snapshot.bytes.clone(),
        cache: snapshot.cache.clone(),
        integrity: snapshot.integrity.clone(),
        self_stats,
        schedule: crate::model::ScheduleStats::from_open_loop(
            snapshot.open_loop.as_ref(),
            snapshot.elapsed_s,
        ),
        dimensions: crate::model::Dimensions::from_stats(snapshot.dimensions.as_ref()),
        sampling: crate::model::Sampling::from_stats(&trace.sampling),
        open_loop: snapshot.open_loop.clone(),
        timeline: snapshot.timeline.clone(),
        heatmap,
        latency_histogram: snapshot.latency_histogram.clone(),
        findings: Vec::new(),
        slowest: snapshot.slow_ops.iter().map(|s| s.op_id).collect(),
        cleanup,
        warnings,
        replay: None,
        recorded_workload: None,
        units: snapshot.units.clone(),
    };
    let mut run = Run {
        report,
        ops: trace.ops,
        reqs: trace.reqs,
        units: trace.units,
    };
    // Findings read the finished report and the trace rows (stream B3: analysis::findings).
    run.report.findings = crate::analysis::findings::derive(&run);
    if (profile.workload.replay.as_ref()).is_some_and(|r| r.undeclared) {
        run.report
            .warnings
            .push(crate::replay::UNDECLARED.to_owned());
    }
    run.report.replay = crate::replay::check(profile, &run.report, &run.units);
    let in_proof = (profile.workload.replay.as_ref()).is_some_and(|r| r.in_proof);
    if let Some(why) = (run.report.replay.as_ref())
        .filter(|_| !in_proof)
        .and_then(|c| c.elsewhere())
    {
        run.report.warnings.push(why);
    }
    if let Some(c) = run.report.replay.as_ref().filter(|c| !c.matched) {
        // Nothing found on another workload than the recorded one is proved for it.
        run.report.warnings.push(format!("the replay {}", c.line()));
        for f in &mut run.report.findings {
            if f.remedy.provable() {
                f.remedy.next = None;
            }
        }
    }
    finish(&mut run);
    run
}

/// Build only the report (the trace rows are dropped).
pub fn build_report(i: ReportInput<'_>) -> Report {
    build_run(i).report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::diagnosis::Bottleneck;
    use crate::analysis::hypothesis::Hypothesis;

    /// v10 P1.1: an operation cut at the end of a prove trial has no row; its censored lower
    /// bound is only in the recorder's histogram, which the rows must then not replace.
    #[test]
    fn censored_operations_keep_the_histogram_percentiles() {
        let mut run = crate::report::fixture::run();
        let ops = std::mem::take(&mut run.ops);
        let mut snap = Snapshot {
            elapsed_s: 10.0,
            ..Default::default()
        };
        snap.summary.ops = ops.len() as u64;
        snap.summary.latency.p99 = 2_000.0;
        let mut exact = snap.clone();
        exact_latency(&mut exact, &ops, false);
        assert_eq!(
            exact.summary.latency.p99, 900.0,
            "the rows replace the histogram"
        );
        snap.summary.censored_ops = 1;
        exact_latency(&mut snap, &ops, false);
        assert_eq!(
            snap.summary.latency.p99, 2_000.0,
            "a censored lower bound is kept"
        );
    }

    /// W9 (11.0): rows missing more operations than the tail can spare keep the histogram.
    /// 10.1 replaced it when the rows were within 1 % of the count: if the missing 1 % are the
    /// slowest, p99 reads near p98 and p99.9 means nothing.
    #[test]
    fn rows_missing_a_tails_worth_of_operations_keep_the_histogram() {
        let template = crate::report::fixture::run().ops[0].clone();
        let ops: Vec<super::super::OpRow> = (0..2000u64)
            .map(|i| super::super::OpRow {
                t_us: i as i64,
                latency_us: 1_000 + i,
                ..template.clone()
            })
            .collect();
        let mut snap = Snapshot {
            elapsed_s: 10.0,
            ..Default::default()
        };
        snap.summary.latency.p99 = 9_999.0;
        // 0.5 % of the operations have no row: within 10.1's 1 %, past the tail's.
        snap.summary.ops = 2010;
        let mut s = snap.clone();
        exact_latency(&mut s, &ops, false);
        assert_eq!(s.summary.latency.p99, 9_999.0);
        // One straddler in 2 000 is fine.
        snap.summary.ops = 2001;
        exact_latency(&mut snap, &ops, false);
        assert_ne!(snap.summary.latency.p99, 9_999.0);
    }

    fn report() -> Report {
        let mut r: Report =
            serde_json::from_value(crate::analysis::findings::tests::empty_report_json()).unwrap();
        r.run.id = "r1".into();
        r.summary.ops = 1000;
        r.summary.latency.p50 = 8.0;
        r.summary.latency.p99 = 21.0;
        r.stages.bottleneck = Bottleneck::ServerLatency;
        r
    }

    /// K2-5: a healthy run read "Inconclusive: latency grows with the requests in flight … —
    /// prove sizes a change", and `prove` refused it (there is no finding to prove). The
    /// headline says the load was not varied and how to vary it, and names no command that
    /// fails.
    #[test]
    fn a_healthy_run_says_how_to_vary_the_load_and_never_points_at_prove() {
        let mut r = report();
        r.spec.operator_ref = "s3://b".into();
        let no_model = headline(&r);
        r.capacity.hypotheses = vec![Hypothesis {
            kind: HypothesisKind::Queueing,
            selected: true,
            ..Default::default()
        }];
        r.stages.bottleneck = Bottleneck::Client;
        // 9.8 U1: one next step. With one (`next`, at a higher load) the headline points at
        // it; without, it names the ramp.
        r.spec.operator_ref = "s3://b".into();
        let with_next = r.ceiling_spec().is_some();
        assert!(with_next);
        let mut no_next = r.clone();
        no_next.target.scheme = "memory".into();
        assert!(no_next.ceiling_spec().is_none());
        for (h, next) in [
            (no_model, with_next),
            (headline(&r), with_next),
            (headline(&no_next), false),
        ] {
            assert!(h.starts_with("No finding: "), "{h}");
            assert!(h.contains("(p50 8.00ms · p99 21.0ms)"), "{h}");
            assert!(h.contains("The load was not varied"), "{h}");
            assert_eq!(h.contains("`--set shape=ramp:FROM..TO/D`"), !next, "{h}");
            assert_eq!(
                h.contains("the next step runs it at a higher load"),
                next,
                "{h}"
            );
            assert!(!h.contains("prove") && !h.contains("Inconclusive"), "{h}");
        }
        // What the headline names exists: `--set` takes the key and the shape parses.
        let mut o = crate::model::spec::Overrides::new();
        o.set("shape", "ramp:50..350/3s").unwrap();
        // The client's own time dominates and no model saw growth: nothing to vary.
        r.capacity.hypotheses.clear();
        let h = headline(&r);
        assert_eq!(
            h,
            "No finding: client processing dominates (p50 8.00ms · p99 21.0ms)."
        );
    }

    /// K4-1: a stalled open loop is judged with no limit. The headline leads with the
    /// arrivals that never completed and what they leave known of the p99, and the verdict
    /// follows the failed check.
    #[test]
    fn a_stalled_open_loop_leads_the_headline() {
        let mut run = Run {
            report: report(),
            ops: vec![],
            reqs: vec![],
            units: vec![],
        };
        let stalled = |missed: u64| crate::trace::OpenLoopStats {
            target_rate: 1000.0,
            achieved_rate: 400.0,
            missed,
            censored_count: missed,
            intended_count: 3000,
            ..Default::default()
        };
        run.report.summary.latency.p99 = 1805.0;
        run.report.open_loop = Some(stalled(1808));
        run.report.verdict.problems = vec!["stalled".into()];
        finish(&mut run);
        let h = &run.report.verdict.headline;
        assert!(
            h.starts_with(
                "1808 of 3000 scheduled arrivals never completed (60.3%): the p99 is at least 1.80s and has no upper bound. "
            ),
            "{h}"
        );
        assert_eq!(run.report.verdict.level, VerdictLevel::Critical);
        // The finding's cause follows the stall.
        run.report.findings = vec![Finding {
            code: "client_bound".into(),
            severity: Severity::Warning,
            cause: "The client process set the pace.".into(),
            ..Default::default()
        }];
        finish(&mut run);
        let h = &run.report.verdict.headline;
        assert!(
            h.ends_with("has no upper bound. The client process set the pace."),
            "{h}"
        );
        // Within 1 % of the arrivals the p99 is still bounded: the headline is the finding's.
        run.report.open_loop = Some(stalled(30));
        run.report.verdict.problems.clear();
        finish(&mut run);
        assert_eq!(
            run.report.verdict.headline,
            "The client process set the pace."
        );
        assert_eq!(run.report.verdict.level, VerdictLevel::Attention);
    }
}
