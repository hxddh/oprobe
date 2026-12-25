//! The app's one adapter onto the service layer and its result types: everything the views
//! show is a plain value made here from `oprobe_core` types (`App::list`, `App::show`, the
//! report and its shared views in `report::view`, `OperatorSpec` and its diff). When the core's
//! view model changes, this file is the one to follow it.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;

use crate::analysis::change::ProductionChange;
use crate::analysis::diagnosis::Severity;
use crate::app::{App, RunRef};
use crate::model::{Finding, Report, Run, VerdictLevel};
use crate::operator::OperatorSpec;
use crate::report::view;

/// One stored run in the history.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRow {
    pub id: String,
    pub operator: String,
    pub preset: String,
    pub started_at: String,
    pub verdict: VerdictLevel,
    pub headline: String,
    pub ops_per_s: f64,
    pub p99_ms: f64,
    pub partial: bool,
    /// The run's case (10.0 P4): found, proved, saved, verified…
    pub case: Option<crate::app::CaseState>,
}

/// The stored runs, newest first (`App::list`).
pub fn list(app: &App) -> Result<Vec<RunRow>> {
    Ok(app.list()?.runs.into_iter().map(row).collect())
}

/// The row of a run file opened from outside the store (9.9 L3): its path is its id, so it
/// selects, opens and compares like a stored run. `None` for a stored run's own file (it is
/// listed already) or a file that is not a run.
pub fn opened_row(app: &App, path: &str) -> Option<RunRow> {
    let summary = app.summary(&crate::app::RunRef::from(path)).ok()?;
    let same = |a: &std::path::Path, b: &std::path::Path| {
        std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
    };
    if same(
        &app.store().run_path(&summary.id),
        std::path::Path::new(path),
    ) {
        return None;
    }
    let mut r = row(summary);
    r.id = path.to_owned();
    Some(r)
}

fn row(r: crate::store::RunSummary) -> RunRow {
    RunRow {
        operator: r
            .target_name
            .clone()
            .unwrap_or_else(|| crate::util::display_url(&r.target_display)),
        preset: r.preset.clone().unwrap_or_default(),
        partial: r.partial.is_some(),
        id: r.id,
        started_at: r.started_at,
        verdict: r.verdict_level,
        headline: r.headline,
        ops_per_s: r.ops_per_s,
        p99_ms: r.p99_ms,
        case: r.case,
    }
}

/// One stage's share of operation time.
#[derive(Clone, Debug, PartialEq)]
pub struct StageBar {
    pub key: String,
    pub ratio: f64,
}

/// A finding as the app shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct FindingRow {
    pub code: String,
    pub severity: Severity,
    pub cause: String,
    pub evidence: String,
    /// What its card says under the title (core's [`view::FindingView::card`]: the cause
    /// unless the headline says it, the evidence in words only without named values).
    pub card: view::FindingCard,
    pub advice: String,
    /// The named evidence values: key, core's label, the number and its unit (the view
    /// labels them in its language and formats them like the tiles).
    pub items: Vec<view::EvidenceItem>,
    /// The chart that shows its evidence.
    pub chart: Option<view::EvidenceChart>,
    /// The remedy as operator paths with the value to try (empty value: the path alone).
    pub remedy: Vec<(String, String)>,
    /// What the remedy costs besides what it fixes (core's [`view::FindingView::trade_off`]).
    pub trade_off: Option<&'static str>,
    /// Operations that show the problem ("Show N examples").
    pub op_ids: Vec<u64>,
}

/// One stage segment of a request bar (µs).
#[derive(Clone, Debug, PartialEq)]
pub struct Seg {
    pub stage: &'static str,
    pub us: u64,
    /// A phase of the stage (`dns`, `tcp`, `proxy`, `tls` of `connect`, C3): drawn in the
    /// stage's colour, set apart from the phase before it, and named in the readout.
    pub phase: Option<&'static str>,
}

/// One request of a waterfall: when it started after the operation, and its stages.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub label: String,
    /// Waiting before this attempt since the previous one ended (retry backoff), µs.
    pub backoff_us: u64,
    pub start_us: u64,
    pub total_us: u64,
    pub segs: Vec<Seg>,
    pub failed: bool,
    /// What the response and the connection said, as `(what, value)`, in core's order
    /// ([`view::request_signals`]).
    pub signals: Vec<(&'static str, String)>,
    /// Backend request identifier (`x-amz-request-id`, `x-ms-request-id`, etc.), when recorded.
    pub request_id: Option<String>,
    /// Transport or client error string when no HTTP provider code explained the failure.
    pub error: Option<String>,
    /// Moments on the bar (C3): `(upload-acked|server|retry-after, µs from the request's
    /// start)`, core's [`view::request_marks`]; `retry-after` falls after the bar.
    pub marks: Vec<(&'static str, u64)>,
}

/// One operation with its requests.
#[derive(Clone, Debug, PartialEq)]
pub struct Waterfall {
    pub op_id: u64,
    pub verb: String,
    pub key: String,
    pub latency_us: u64,
    pub bars: Vec<Bar>,
    /// The async call stack captured while it was in flight (slow operations).
    pub await_tree: Option<String>,
}

/// The request heatmap: time buckets × log latency rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heat {
    pub bucket_s: f64,
    pub bounds_ms: Vec<f64>,
    /// `counts[t][row]`.
    pub counts: Vec<Vec<u64>>,
    pub max: u64,
    /// The time axis's end: the timeline's, so a time reads at the same place on both.
    pub span_s: f64,
    /// The fine rows fitted to the data (every row kept), else the report's 20 fixed rows.
    pub fine: bool,
}

/// One verb with its numbers and where its time went.
#[derive(Clone, Debug, PartialEq)]
pub struct VerbRow {
    pub verb: String,
    pub ops_count: u64,
    pub ops_per_s: f64,
    pub mib_per_s: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub error_ratio: f64,
    pub throttled_ratio: f64,
    pub requests_per_op: f64,
    pub stages: Vec<StageBar>,
}

/// The run with its trace rows, shared by the views (equal when it is the same run, so a
/// model compares without walking its rows).
#[derive(Clone, Debug)]
pub struct Rows(pub Arc<Run>);

impl PartialEq for Rows {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Everything the Profile view shows of one run.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileModel {
    pub id: String,
    pub operator_ref: String,
    /// The `op.toml` file this run's operator came from, when it exists on disk.
    pub operator_file: Option<std::path::PathBuf>,
    pub operator: OperatorSpec,
    pub preset: String,
    pub window_s: f64,
    pub verdict: VerdictLevel,
    pub headline: String,
    pub good_ops_per_s: f64,
    pub mib_per_s: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub p999_ms: f64,
    pub ops_count: u64,
    pub requests_count: u64,
    pub error_ratio: f64,
    pub throttled_ratio: f64,
    /// Throttled responses (429/503), retries included.
    pub throttled_count: u64,
    pub stages: Vec<StageBar>,
    /// The slowest 1 % of operations, by their real stage split (core's `TimeView.tail`).
    pub tail_stages: Vec<StageBar>,
    pub findings: Vec<FindingRow>,
    pub slowest: Vec<Waterfall>,
    /// The series of the window (every verb).
    pub timeline: view::TimelineView,
    /// p99 and p99.9 over merged windows where one interval has too few operations for them
    /// (core's `charts::merged_quantile`, every verb).
    pub merged: Vec<crate::report::charts::MergedQuantile>,
    /// Which timeline charts carry something of their own (core's `TimelineView::layout`).
    pub layout: view::TimelineLayout,
    /// The limit the run measured, when it found one.
    pub capacity: Option<view::CapacityView>,
    /// The verbs the timeline can be filtered to, busiest first.
    pub timeline_verbs: Vec<String>,
    pub heat: Option<Heat>,
    /// The latency distribution.
    pub cdf: view::LatencyCdf,
    /// Every verb, busiest first.
    pub verbs: Vec<VerbRow>,
    /// The in-flight levels behind a concurrency ceiling (when anything was throttled).
    pub concurrency: Option<view::ConcurrencyView>,
    /// The evidence of the findings that have no series of the timeline (C2), each computed
    /// only when a finding of the run needs it: the time to first byte by level with the
    /// fitted queue, the dials, the capped direction's bytes, each API's slowest requests.
    pub queueing: Option<crate::report::charts::QueueingView>,
    pub cold: Option<crate::report::charts::ColdConnectionsView>,
    pub bandwidth: Option<crate::report::charts::BandwidthView>,
    pub api_stages: Vec<crate::report::charts::ApiStages>,
    /// When a time-varying limit moved (C5).
    pub segments: Option<crate::report::charts::LimitSegments>,
    /// Each stage's mean time per operation (C6: Compare's change by stage).
    pub stage_ms: Vec<(String, f64)>,
    /// What the rows say beyond the totals (core's `Insight`; `None` without them).
    pub insight: Option<crate::report::insight::Insight>,
    /// The units of the application's work, those that take the most time first.
    pub units: Vec<crate::trace::UnitStats>,
    pub setup: view::SetupView,
    pub trust: view::TrustView,
    /// The backend's requests by API, busiest first.
    pub apis: Vec<view::ApiRow>,
    pub retry: view::RetryView,
    pub bytes: view::BytesView,
    pub spread: view::SpreadView,
    /// Core's connection view: reuse, dials and their phases, the kernel's TCP statistics,
    /// the TLS handshakes and the cold start.
    pub conns: view::ConnectionView,
    /// The multipart part size OpenDAL wrote with and the parts it uploaded (runs that wrote).
    pub write_path: Option<view::WritePathView>,
    pub cache: Option<view::CacheView>,
    pub list_path: Option<view::ListView>,
    /// Stored proves for this run (`<id>.prove.json`), newest first.
    pub proves: Vec<super::jobs::Proved>,
    /// The run's case (`App::case`): its state, where the change was saved, its verification.
    pub case: Option<crate::app::Case>,
    /// The finding the case is about (core's `view::case_finding`).
    pub case_finding: Option<String>,
    pub warnings: Vec<String>,
    /// The run and its rows: what a range, a filter or a drill-down is recomputed from.
    pub rows: Rows,
    /// The model is the report's alone, and the rows are still being read
    /// ([`profile_report`]): the row-based sections fill in when [`profile`] replaces it.
    pub rows_pending: bool,
}

impl ProfileModel {
    /// The objective value of this run (goodput or p99).
    pub fn objective(&self, p99: bool) -> f64 {
        if p99 {
            self.p99_ms
        } else {
            self.good_ops_per_s
        }
    }

    /// The run has trace rows (ranges and drill-downs need them).
    pub fn has_rows(&self) -> bool {
        !self.rows.0.ops.is_empty()
    }

    /// The timeline of one verb (`None`: every verb).
    pub fn timeline_for(&self, verb: Option<&str>) -> view::TimelineView {
        verb.and_then(|v| view::TimelineView::for_verb(&self.rows.0.report, v))
            .unwrap_or_else(|| self.timeline.clone())
    }

    /// The quantiles of `t` (the timeline of `verb`) over merged windows: those of every verb
    /// are kept, a verb's are computed.
    pub fn merged_for(&self, t: &view::TimelineView) -> Vec<crate::report::charts::MergedQuantile> {
        if t.verb.is_none() {
            return self.merged.clone();
        }
        merged(t, (!self.rows_pending).then_some(&*self.rows.0))
    }

    /// The latency distribution of one verb (`None`, or a verb without rows: every verb).
    pub fn cdf_for(&self, verb: Option<&str>) -> view::LatencyCdf {
        verb.and_then(|v| view::LatencyCdf::of_verb(&self.rows.0, v))
            .unwrap_or_else(|| self.cdf.clone())
    }

    /// The latency distribution of one verb in the range `[t0, t1)` (`None`: the verb has no
    /// rows there).
    pub fn range_cdf_for(&self, t0: f64, t1: f64, verb: &str) -> Option<view::LatencyCdf> {
        view::LatencyCdf::of_range_verb(&self.rows.0, t0, t1, verb)
    }

    /// The heatmap of one verb (`None`: every verb, or the rows are sampled).
    pub fn heat_for(&self, verb: Option<&str>) -> Option<Heat> {
        let h = view::HeatmapView::for_verb(&self.rows.0.report, &self.rows.0, verb?)?;
        heat_of(h, &self.timeline)
    }

    /// The time range `[t0, t1)` (seconds into the window), recomputed from the rows.
    pub fn range(&self, t0: f64, t1: f64) -> RangeModel {
        range_of(&self.rows.0, t0, t1)
    }

    /// Operations `ids` (a finding's examples) request by request, at most `n`.
    pub fn examples(&self, ids: &[u64], n: usize) -> Vec<Waterfall> {
        view::examples(&self.rows.0, ids, n)
            .iter()
            .map(waterfall_of)
            .collect()
    }

    /// One operation request by request.
    pub fn waterfall(&self, op_id: u64) -> Option<Waterfall> {
        view::waterfall(&self.rows.0, op_id)
            .as_ref()
            .map(waterfall_of)
    }

    /// The slowest operations behind a heatmap cell: started in `[t0, t1)` with a latency in
    /// `[lo_ms, hi_ms)`, of `verb` when the heatmap is filtered to one.
    pub fn cell_ops(
        &self,
        t0: f64,
        t1: f64,
        lo_ms: f64,
        hi_ms: f64,
        verb: Option<&str>,
    ) -> Vec<view::OpLine> {
        view::ops_in(&self.rows.0, t0, t1, lo_ms, hi_ms, verb, 8)
    }

    /// The slowest requests of `api`, in the window or in `range`.
    pub fn api_requests(&self, api: &str, range: Option<(f64, f64)>) -> Vec<view::ReqLine> {
        view::slowest_requests(&self.rows.0, api, range, 8)
    }
}

/// A time range of a run as the Profile shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeModel {
    pub view: view::RangeView,
    pub insight: Option<crate::report::insight::Insight>,
    pub verbs: Vec<VerbRow>,
    pub slowest: Vec<Waterfall>,
}

/// The time range `[t0, t1)` of `run` (seconds into the window), recomputed from its rows:
/// on any thread (the Profile computes it off the UI thread).
pub fn range_of(run: &Run, t0: f64, t1: f64) -> RangeModel {
    let v = view::RangeView::of(run, t0, t1);
    let slowest = view::examples(run, &v.slowest_op_ids, view::SLOWEST_COUNT)
        .iter()
        .map(waterfall_of)
        .collect();
    RangeModel {
        insight: crate::report::insight::Insight::of(run, Some((t0, t1))),
        verbs: v.verbs.iter().cloned().map(verb_row).collect(),
        slowest,
        view: v,
    }
}

/// A stored run, ready to show (`App::show`).
pub fn profile(app: &App, id: &str) -> Result<ProfileModel> {
    let mut m = profile_rows(app, id)?;
    with_proves_and_case(app, id, &mut m);
    Ok(m)
}

/// A stored run and its rows, without its proves and case ([`proves_and_case`]): what the app
/// reads second, after the report, and keeps for the next time the run is opened.
pub fn profile_rows(app: &App, id: &str) -> Result<ProfileModel> {
    let p = app.show(RunRef::from(id))?;
    let run = match p.full {
        Some(run) => *run,
        None => Run {
            report: p.run.report,
            ops: Vec::new(),
            reqs: Vec::new(),
            units: Vec::new(),
        },
    };
    let m = of_rows(Arc::new(run), true);
    // What building the views freed.
    crate::util::release_memory();
    Ok(m)
}

/// The model of stored run `id` from its report alone, without decoding its rows: what the app
/// paints first while [`profile`] reads them.
pub fn profile_report(app: &App, id: &str) -> Result<ProfileModel> {
    let run = Run {
        report: app.show_report(RunRef::from(id))?,
        ops: Vec::new(),
        reqs: Vec::new(),
        units: Vec::new(),
    };
    let mut m = of_rows(Arc::new(run), false);
    with_proves_and_case(app, id, &mut m);
    Ok(m)
}

fn with_proves_and_case(app: &App, id: &str, m: &mut ProfileModel) {
    let (proves, case) = proves_and_case(app, id, &m.id);
    if let Some(proves) = proves {
        m.proves = proves;
    }
    m.case = case;
}

/// The stored proves of run `run_id` (`None`: the store's proves did not read) and the case of
/// run `id`: what changes of a run after it was stored.
pub fn proves_and_case(
    app: &App,
    id: &str,
    run_id: &str,
) -> (Option<Vec<super::jobs::Proved>>, Option<crate::app::Case>) {
    let proves = app.store().proves().ok().map(|docs| {
        view::proves_of_run(docs, run_id)
            .into_iter()
            .map(|p| super::jobs::Proved::from_output(p.clone()).with_tails(app, &p))
            .collect()
    });
    (proves, app.case(&RunRef::from(id)).ok().flatten())
}

/// A prove opened from a `.prove.json` ([`opened_prove`]).
pub struct OpenedProve {
    pub run_id: String,
    /// The prove, with its tails from the store.
    pub proved: super::jobs::Proved,
    /// The run core makes of the prove when its own run is not stored (`None`: it is).
    pub standalone: Option<ProfileModel>,
}

/// Read and parse prove file `path` once, off the UI thread (11.1 U1). `Ok(None)`: the file is
/// no prove and `named` (a `.prove.json`) is false, so it opens as a run instead.
pub fn opened_prove(app: &App, path: &str, named: bool) -> Result<Option<OpenedProve>, String> {
    let out = match std::fs::read(path)
        .map_err(|e| format!("{:#}", anyhow::Error::from(e)))
        .and_then(|b| crate::app::ProveOutput::from_json_slice(&b).map_err(|e| e.to_string()))
    {
        Ok(out) => out,
        Err(e) if named => return Err(e),
        Err(_) => return Ok(None),
    };
    let stored = !out.run_id.is_empty() && app.store().run_path(&out.run_id).is_file();
    let standalone = (!stored).then(|| of_standalone_prove(&out));
    let proved = super::jobs::Proved::from_output(out.clone()).with_tails(app, &out);
    Ok(Some(OpenedProve {
        run_id: out.run_id,
        proved,
        standalone,
    }))
}

/// A `.prove.json` whose run is not in the local store (a prove shared by a teammate), shown
/// over the run core makes of it ([`view::prove_run`]).
pub fn of_standalone_prove(p: &crate::app::ProveOutput) -> ProfileModel {
    let mut m = of_rows(Arc::new(view::prove_run(p)), true);
    m.proves = vec![super::jobs::Proved::from_output(p.clone())];
    m
}

fn verb_row(v: view::VerbView) -> VerbRow {
    VerbRow {
        verb: v.verb,
        ops_count: v.ops_count,
        ops_per_s: v.ops_per_s,
        mib_per_s: v.mib_per_s,
        p50_ms: v.p50_ms,
        p99_ms: v.p99_ms,
        error_ratio: v.error_ratio,
        throttled_ratio: v.throttled_ratio,
        requests_per_op: v.requests_per_op,
        stages: v
            .stages
            .into_iter()
            .map(|s| StageBar {
                key: s.key,
                ratio: s.ratio,
            })
            .collect(),
    }
}

/// p99 and p99.9 of `t` over merged windows (C0), where core finds any.
fn merged(t: &view::TimelineView, run: Option<&Run>) -> Vec<crate::report::charts::MergedQuantile> {
    let Some(run) = run else {
        return Vec::new();
    };
    [0.99, 0.999]
        .into_iter()
        .filter_map(|q| crate::report::charts::merged_quantile(t, &run.report, Some(run), q))
        .collect()
}

/// The model of a run with its trace rows.
pub fn of_run(run: &Run) -> ProfileModel {
    of_rows(Arc::new(run.clone()), true)
}

/// The model of a run; without its rows (`loaded` false) every view reads the report alone.
fn of_rows(rows: Arc<Run>, loaded: bool) -> ProfileModel {
    let run: &Run = &rows;
    let r = &run.report;
    let full = loaded.then_some(run);
    let n = view::NumbersView::of(r);
    let time = view::TimeView::of(r, full);
    let timeline = view::TimelineView::of(r);
    let heat = heat_of(view::HeatmapView::of(r, full), &timeline);
    let merged = merged(&timeline, full);
    let has = |codes: &[&str]| r.findings.iter().any(|f| codes.contains(&f.code.as_str()));
    let concurrency = view::ConcurrencyView::of(r, full);
    ProfileModel {
        merged,
        queueing: (has(&["throttling"]) && concurrency.is_none())
            .then(|| full.and_then(crate::report::charts::QueueingView::of))
            .flatten(),
        cold: has(&["cold_connections"])
            .then(|| crate::report::charts::ColdConnectionsView::of(&timeline, run))
            .flatten(),
        bandwidth: has(&["bandwidth_cap"])
            .then(|| crate::report::charts::BandwidthView::of(&timeline, run))
            .flatten(),
        api_stages: if has(&["metadata_cost", "slow_multipart"]) {
            crate::report::charts::stages_by_api(run, 6)
        } else {
            Vec::new()
        },
        segments: crate::report::charts::LimitSegments::of(r),
        stage_ms: crate::report::charts::stage_ms_per_op(r, Some(run)),
        id: r.run.id.clone(),
        operator_ref: r.spec.operator_ref.clone(),
        operator_file: crate::operator::resolve::operator_file_path(&r.spec.operator_ref),
        operator: r.spec.profile.operator.clone(),
        preset: r.workload_label().into_owned(),
        window_s: r.run.window_s,
        verdict: r.verdict.level,
        headline: r.verdict.headline.clone(),
        good_ops_per_s: n.goodput_ops_per_s,
        mib_per_s: n.mib_per_s,
        p50_ms: n.p50_ms,
        p99_ms: n.p99_ms,
        p999_ms: n.p999_ms,
        ops_count: n.ops_count,
        requests_count: n.requests_count,
        error_ratio: n.error_ratio,
        throttled_ratio: n.throttled_request_ratio,
        throttled_count: n.throttled_requests_count,
        stages: time
            .stages
            .into_iter()
            .map(|s| StageBar {
                key: s.key,
                ratio: s.ratio,
            })
            .collect(),
        tail_stages: time
            .tail
            .into_iter()
            .map(|s| StageBar {
                key: s.key,
                ratio: s.ratio,
            })
            .collect(),
        findings: findings(r),
        slowest: view::slowest(run, view::SLOWEST_COUNT)
            .iter()
            .map(waterfall_of)
            .collect(),
        layout: timeline.layout(view::TrustView::of(r).client_saturated),
        capacity: view::CapacityView::of(r),
        timeline,
        timeline_verbs: view::TimelineView::verbs(r),
        heat,
        cdf: view::LatencyCdf::of(r, full),
        verbs: view::verbs(r).into_iter().map(verb_row).collect(),
        concurrency,
        units: crate::report::units::busiest(&r.units)
            .into_iter()
            .cloned()
            .collect(),
        insight: full.and_then(|x| crate::report::insight::Insight::of(x, None)),
        setup: view::SetupView::of(r),
        trust: view::TrustView::of(r),
        apis: view::apis(r),
        retry: view::RetryView::of(r),
        bytes: view::BytesView::of(r),
        spread: view::SpreadView::of(r),
        conns: view::ConnectionView::of(r, full),
        write_path: view::WritePathView::of_with(r, full),
        cache: view::CacheView::of(r),
        list_path: view::ListView::of(r, full),
        proves: Vec::new(),
        case: None,
        case_finding: view::case_finding(r),
        warnings: r.warnings.clone(),
        rows: Rows(rows.clone()),
        rows_pending: !loaded,
    }
}

fn findings(r: &Report) -> Vec<FindingRow> {
    view::findings(r)
        .into_iter()
        .map(|f| {
            let src = r.findings.iter().find(|x| x.code == f.code);
            FindingRow {
                trade_off: f.trade_off(),
                card: f.card(&r.verdict.headline),
                code: f.code.clone(),
                severity: f.severity,
                cause: f.cause,
                evidence: f.evidence,
                advice: f.remedy,
                items: f.items,
                chart: view::EvidenceChart::of(&f.code),
                remedy: src.map(remedy).unwrap_or_default(),
                op_ids: f.op_ids,
            }
        })
        .collect()
}

/// The remedy of a finding as operator paths: the finding's own remedy path and the paths
/// changed with it, as the core gives them; none when the core says the remedy is not a layer
/// (9.3.3 fell back to a table of its own, and offered `prove` a remedy it then refused).
/// Values are left empty: `oprobe prove` sizes them.
pub fn remedy(f: &Finding) -> Vec<(String, String)> {
    f.remedy
        .path
        .iter()
        .chain(f.remedy.with.iter())
        .map(|p| (p.clone(), String::new()))
        .collect()
}

/// An operation's waterfall (core's [`view::WaterfallOp`]) as bars: each request from the
/// operation's first event, its stages, the wait before it and what it said.
fn waterfall_of(w: &view::WaterfallOp) -> Waterfall {
    let t0 = w.rows.iter().map(|r| r.start_us).min().unwrap_or(0).min(0);
    Waterfall {
        op_id: w.op_id,
        verb: w.verb.clone(),
        key: w.key.clone(),
        latency_us: w.latency_us,
        bars: w
            .rows
            .iter()
            .map(|r| {
                let parts = [
                    ("queue", r.queue_us),
                    ("connect", r.connect_us),
                    ("send", r.send_us),
                    ("ttfb", r.ttfb_us),
                    ("body", r.body_us),
                    // The body waiting for the consumer: client time, not the network's.
                    ("stall", r.stall_us),
                ];
                let phases_sum: u64 = r.connect_phases.iter().map(|p| p.1).sum();
                let mut segs: Vec<Seg> = parts
                    .into_iter()
                    .filter(|(_, us)| *us > 0)
                    .flat_map(|(stage, us)| {
                        // C3: connect by its phases, when they are what it was.
                        if stage == "connect" && phases_sum == us && r.connect_phases.len() > 1 {
                            r.connect_phases
                                .iter()
                                .map(|(p, us)| Seg {
                                    stage,
                                    us: *us,
                                    phase: Some(*p),
                                })
                                .collect::<Vec<_>>()
                        } else {
                            vec![Seg {
                                stage,
                                us,
                                phase: None,
                            }]
                        }
                    })
                    .collect();
                let sum: u64 = segs.iter().map(|s| s.us).sum();
                if r.total_us > sum {
                    segs.push(Seg {
                        stage: "client",
                        us: r.total_us - sum,
                        phase: None,
                    });
                }
                let status = if r.status == 0 {
                    "—".to_owned()
                } else {
                    r.status.to_string()
                };
                let signals: Vec<(&'static str, String)> = r
                    .signals
                    .iter()
                    .map(|s| {
                        let v = match &s.value {
                            view::SignalValue::Us(us) => crate::ui::fmt::dur_us(*us as f64),
                            view::SignalValue::Ms(ms) => crate::ui::fmt::dur_ms(*ms as f64),
                            view::SignalValue::Count(n) => crate::ui::fmt::count(*n),
                            view::SignalValue::Text(t) => t.clone(),
                        };
                        (s.key, v)
                    })
                    .collect();
                let marks = view::request_marks(r)
                    .into_iter()
                    .map(|m| match m {
                        view::RequestMark::UploadAcked(us) => ("upload-acked", us),
                        view::RequestMark::ServerStart(us) => ("server", us),
                        view::RequestMark::RetryAfter(us) => ("retry-after", us),
                    })
                    .collect();
                Bar {
                    marks,
                    backoff_us: r.wait_before_us,
                    label: {
                        let mut l = if r.attempt > 1 {
                            format!("{} #{} {status}", r.api, r.attempt)
                        } else {
                            format!("{} {status}", r.api)
                        };
                        // 9.9 O2: which connection, and whether it was dialled for it.
                        if let Some(id) = r.conn_id {
                            l += &format!(
                                " · conn#{id} {}",
                                crate::ui::i18n::tr(if r.reused { "wf.warm" } else { "wf.cold" })
                            );
                        }
                        l
                    },
                    start_us: (r.start_us - t0).max(0) as u64,
                    total_us: r.total_us,
                    segs,
                    failed: r.status == 0 || r.status >= 400,
                    signals,
                    request_id: r.request_id.clone().filter(|s| !s.is_empty()),
                    error: r
                        .error
                        .clone()
                        .filter(|s| !s.is_empty() && r.provider_code.is_none()),
                }
            })
            .collect(),
        await_tree: w.await_tree.clone(),
    }
}

fn heat_of(h: view::HeatmapView, t: &view::TimelineView) -> Option<Heat> {
    if h.counts.is_empty() {
        return None;
    }
    let cols = h.counts.len() as f64;
    Some(Heat {
        bucket_s: h.bucket_width_s.max(1e-3),
        max: h.max_count(),
        bounds_ms: h.latency_buckets_ms,
        counts: h.counts,
        span_s: (h.bucket_width_s * cols)
            .max(t.t_s.last().zip(t.len_s.last()).map_or(0.0, |(a, b)| a + b)),
        fine: h.fine,
    })
}

// ---------------------------------------------------------------------------------------
// The operator: its layers, read/write and HTTP settings as fields
// ---------------------------------------------------------------------------------------

// The operator's fields come from core's registry: one list for `--set`, the diff and this
// editor.
pub use crate::operator::fields::{Field, FieldKind, parent_layer as layer_of, sections, value_of};

/// The edits as `PATH=VALUE` pairs in the order they apply (core's
/// [`crate::operator::normalize_edits`]): the preview ([`apply`]) and `prove --with`
/// ([`prove_with`]) read the same list.
pub fn normalized(edits: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let pairs: Vec<(String, String)> = edits.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    crate::operator::normalize_edits(&pairs)
}

/// The edits as `prove --with` arguments.
pub fn prove_with(edits: &BTreeMap<String, String>) -> Vec<String> {
    normalized(edits)
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// `base` with `edits` applied; the first edit that does not apply and why.
pub fn apply(
    base: &OperatorSpec,
    edits: &BTreeMap<String, String>,
) -> (OperatorSpec, Option<(String, String)>) {
    let pairs = normalized(edits);
    let mut whole = base.clone();
    if whole.apply_edits(&pairs).is_ok() {
        return (whole, None);
    }
    // Find the edit at fault: apply them one by one.
    let mut s = base.clone();
    let mut bad = None;
    let mut pending_toggle = None;
    for (k, v) in &pairs {
        let mut next = s.clone();
        match next.apply_edits(&[(k.clone(), v.clone())]) {
            Ok(()) => s = next,
            // A layer switched on that needs a field (`concurrent_limit` needs `http`) is
            // complete once its field applies.
            Err(e) if k.matches('.').count() == 1 && OperatorSpec::check_edit(k, v).is_ok() => {
                pending_toggle.get_or_insert((k.clone(), e.message));
            }
            Err(e) => {
                bad.get_or_insert((k.clone(), e.message));
            }
        }
    }
    let toggle_still_off = pending_toggle
        .as_ref()
        .is_some_and(|(k, _)| value_of(&s, k) != "on");
    let bad = bad.or(pending_toggle.filter(|_| toggle_still_off));
    let bad = bad.or_else(|| {
        whole
            .clone()
            .apply_edits(&pairs)
            .err()
            .map(|e| (String::new(), e.message))
    });
    (s, bad)
}

/// The change from `base` to `edited` as Rust and as `op.toml` lines.
pub fn diff(base: &OperatorSpec, edited: &OperatorSpec) -> (String, String) {
    let d = crate::operator::diff::diff(base, edited);
    (d.rust, d.toml)
}

/// The whole operator as Rust that compiles as written (secrets left to the credential chain).
pub fn rust(spec: &OperatorSpec) -> String {
    crate::operator::diff::to_rust(&spec.redacted())
}

// ---------------------------------------------------------------------------------------
// Compare
// ---------------------------------------------------------------------------------------

/// One metric across the compared runs: the values and, from the second on, the change
/// against the first.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricRow {
    pub key: &'static str,
    pub higher_is_better: bool,
    pub values: Vec<f64>,
}

/// The metrics compared side by side.
pub fn compare_rows(ps: &[ProfileModel]) -> Vec<MetricRow> {
    let reports: Vec<&Report> = ps.iter().map(|p| &p.rows.0.report).collect();
    let core = view::CompareView::of(&reports).rows;
    let row = |key, higher_is_better, f: fn(&ProfileModel) -> f64| MetricRow {
        key,
        higher_is_better,
        values: ps.iter().map(f).collect(),
    };
    // Per second, as core gives them: runs of different lengths compare their rates.
    let rate = |key, f: fn(&view::CompareRow) -> f64| MetricRow {
        key,
        higher_is_better: key == "requests_per_s",
        values: core.iter().map(f).collect(),
    };
    vec![
        row("goodput", true, |p| p.good_ops_per_s),
        row("bandwidth", true, |p| p.mib_per_s),
        rate("requests_per_s", |r| r.requests_per_s),
        row("p50", false, |p| p.p50_ms),
        row("p99", false, |p| p.p99_ms),
        row("p999", false, |p| p.p999_ms),
        row("errors", false, |p| p.error_ratio),
        rate("failed", |r| r.failed_ops_per_s),
        rate("retries", |r| r.retries_per_s),
        rate("throttled_count", |r| r.throttled_responses_per_s),
        row("throttled", false, |p| p.throttled_ratio),
    ]
}

/// Each backend API across the compared runs: requests and TTFB p99 per run (core's
/// [`view::CompareView`]).
pub fn compare_apis(ps: &[ProfileModel]) -> Vec<view::CompareApi> {
    let reports: Vec<&Report> = ps.iter().map(|p| &p.rows.0.report).collect();
    view::CompareView::of(&reports).apis
}

/// Differences in workload or service across the compared runs (`CompareView::differences`),
/// and what a stored prove of the first run expected of a later run of its candidate
/// (`App::expectations`, 9.10 Verify).
pub fn compare_differences(app: &App, ps: &[ProfileModel]) -> Vec<String> {
    let reports: Vec<&Report> = ps.iter().map(|p| &p.rows.0.report).collect();
    let mut d = view::CompareView::of(&reports).differences;
    d.extend(app.expectations(&reports));
    d
}

/// Whether production got better between two traces (`App::production_change`, as `oprobe show
/// BEFORE AFTER` says and records it); `None` for anything else, and while rows are being read.
pub fn compare_change(app: &App, ps: &[ProfileModel]) -> Option<ProductionChange> {
    use std::sync::Weak;
    type Last = Option<([Weak<Run>; 2], Option<ProductionChange>)>;
    thread_local! {
        // Of the pair on screen: it resamples every row, and the page is drawn many times.
        static LAST: std::cell::RefCell<Last> = const { std::cell::RefCell::new(None) };
    }
    let [a, b] = ps else { return None };
    if a.rows_pending || b.rows_pending {
        return None;
    }
    let pair = [&a.rows.0, &b.rows.0];
    let is = |w: &Weak<Run>, r: &Arc<Run>| w.upgrade().is_some_and(|w| Arc::ptr_eq(&w, r));
    let known = LAST.with_borrow(|l| {
        l.as_ref()
            .filter(|(w, _)| is(&w[0], pair[0]) && is(&w[1], pair[1]))
            .map(|(_, c)| c.clone())
    });
    known.unwrap_or_else(|| {
        let c = app.production_change(&[&**pair[0], &**pair[1]]);
        LAST.set(Some((pair.map(Arc::downgrade), c.clone())));
        c
    })
}

/// The runs as the sidebar lists them: grouped under their operator, the group of the newest
/// run first, newest first within a group (the keyboard walks this order).
pub fn sidebar_order(runs: &[RunRow]) -> Vec<RunRow> {
    let mut groups: Vec<(&str, Vec<RunRow>)> = Vec::new();
    for r in runs {
        match groups.iter_mut().find(|g| g.0 == r.operator) {
            Some(g) => g.1.push(r.clone()),
            None => groups.push((r.operator.as_str(), vec![r.clone()])),
        }
    }
    groups.into_iter().flat_map(|(_, v)| v).collect()
}

/// What a run of a real target will do (`App::plan`), for New Run to show before Run.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanView {
    /// One line per operator: `target · preset · N workers · warm-up + window`.
    pub targets: Vec<String>,
    /// Estimated operations and requests, bytes moved, in total.
    pub ops: String,
    pub requests: String,
    pub bytes: String,
    /// Objects written and deleted again, and the prefix they are under.
    pub written: u64,
    pub deleted: u64,
    pub prefixes: Vec<String>,
    pub read_only: bool,
    pub eta_s: f64,
    /// The budgets that stop the run (`None`: none is set).
    pub budgets: Option<String>,
    pub warnings: Vec<String>,
    pub command: String,
}

/// The plan of a run in the app's terms.
pub fn plan_view(p: &crate::app::RunPlan) -> PlanView {
    let b = p
        .plans
        .first()
        .map(|x| x.budgets.clone())
        .unwrap_or_default();
    let mut budgets = Vec::new();
    if let Some(n) = b.max_requests_count {
        budgets.push(crate::ui::i18n::trf("plan.max_requests", &[&n]));
    }
    if let Some(n) = b.max_bytes {
        budgets.push(crate::util::fmt_bytes(n));
    }
    if let Some(s) = b.max_duration_s {
        budgets.push(crate::ui::fmt::clock_s(s));
    }
    PlanView {
        targets: p
            .plans
            .iter()
            .map(|x| {
                crate::ui::i18n::trf(
                    "plan.target",
                    &[
                        &x.target,
                        &x.preset,
                        &x.concurrency_count,
                        &crate::ui::fmt::clock_s(x.warmup_s),
                        &crate::ui::fmt::clock_s(x.duration_s),
                    ],
                )
            })
            .collect(),
        ops: crate::ui::fmt::compact(
            p.plans.iter().map(|x| x.estimated_ops_count).sum::<u64>() as f64
        ),
        requests: crate::ui::fmt::compact(
            p.plans
                .iter()
                .map(|x| x.estimated_requests_count)
                .sum::<u64>() as f64,
        ),
        bytes: crate::util::fmt_bytes(p.plans.iter().map(|x| x.estimated_bytes).sum()),
        written: p.plans.iter().map(|x| x.objects_written_count).sum(),
        deleted: p.plans.iter().map(|x| x.objects_deleted_count).sum(),
        prefixes: p.plans.iter().map(|x| x.run_prefix.clone()).collect(),
        read_only: p.plans.iter().all(|x| x.read_only),
        eta_s: p.plans.iter().map(|x| x.eta_s).sum(),
        budgets: (!budgets.is_empty()).then(|| budgets.join(" · ")),
        warnings: p.plans.iter().flat_map(|x| x.warnings.clone()).collect(),
        command: p
            .plans
            .iter()
            .map(|x| x.command.clone())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the app holds for a big run: `OPROBE_DECODE_BENCH=FILE cargo test --release -p
    /// oprobe --lib profile_memory -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, run by hand"]
    fn profile_memory() {
        let Ok(path) = std::env::var("OPROBE_DECODE_BENCH") else {
            return;
        };
        let rss = || {
            let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
            let get = |k: &str| {
                s.lines()
                    .find(|l| l.starts_with(k))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
                    .unwrap_or(0.0)
                    / 1024.0
            };
            format!(
                "rss {:.0} MiB, peak {:.0} MiB",
                get("VmRSS:"),
                get("VmHWM:")
            )
        };
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::store::Paths {
            config_file: dir.path().join("config.toml"),
            data_dir: dir.path().join("data"),
        };
        let id = "20261213-003713-3171";
        std::fs::create_dir_all(paths.data_dir.join("runs")).unwrap();
        std::fs::copy(
            &path,
            paths.data_dir.join("runs").join(format!("{id}.oprobe")),
        )
        .unwrap();
        let app = App::new(paths);
        println!("before: {}", rss());
        let run = crate::store::read_run_file(&app.store().run_path(id)).unwrap();
        println!("rows read: {} ({} ops)", rss(), run.ops.len());
        drop(run);
        println!("rows dropped: {}", rss());
        let m = profile(&app, id).unwrap();
        println!("model: {} ({} ops)", rss(), m.ops_count);
        let r = range_of(&m.rows.0, 0.0, m.window_s / 10.0);
        println!("range: {} ({} verbs)", rss(), r.verbs.len());
        drop(m);
        println!("dropped: {}", rss());
    }

    /// 9.7: the Operator view shows every operator path core accepts, so an op.toml keeps
    /// what it sets there (9.6 had lost `layers.concurrent_limit.operations` and
    /// `layers.retry.factor`). The connection settings are not remedies and stay in the file.
    #[test]
    fn the_operator_view_shows_every_path_core_accepts() {
        let shown: Vec<&str> = sections()
            .into_iter()
            .flat_map(|(_, fs)| fs.into_iter().map(|f| f.path))
            .collect();
        for p in oprobe_core::operator::fields::set_paths() {
            if matches!(
                p,
                "url" | "options.KEY" | "http.proxy" | "http.ca_cert" | "http.insecure"
            ) {
                continue;
            }
            assert!(shown.contains(&p), "{p} is not in the Operator view");
        }
    }

    /// A5: the app offers the core's remedy and nothing else. 9.3.3 fell back to a table of
    /// its own when the core gave none, and offered `layers.throttle.bandwidth` for a read
    /// bandwidth cap, which `prove` refuses.
    #[test]
    fn a_finding_without_a_layer_remedy_offers_none() {
        let mut f = Finding {
            code: "bandwidth_cap".into(),
            ..Default::default()
        };
        assert!(remedy(&f).is_empty());
        f.remedy.path = Some("layers.concurrent_limit.http".into());
        f.remedy.with = vec!["layers.retry.jitter".into()];
        assert_eq!(
            remedy(&f),
            vec![
                ("layers.concurrent_limit.http".to_owned(), String::new()),
                ("layers.retry.jitter".to_owned(), String::new())
            ]
        );
    }

    /// The app paints a run from its report before its rows are read: the same lead, numbers
    /// and findings, the row-based parts marked pending until the rows replace it.
    #[test]
    fn a_run_paints_from_its_report_before_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::store::Paths {
            config_file: dir.path().join("config.toml"),
            data_dir: dir.path().join("data"),
        };
        let run = crate::report::fixture::run();
        let id = run.report.run.id.clone();
        crate::store::runs::write_run_file(
            &paths.data_dir.join("runs").join(format!("{id}.oprobe")),
            &run,
        )
        .unwrap();
        let app = App::new(paths);
        let first = profile_report(&app, &id).unwrap();
        let full = profile(&app, &id).unwrap();
        assert!(first.rows_pending && !first.has_rows());
        assert!(!full.rows_pending && full.has_rows());
        assert_eq!(first.headline, full.headline);
        assert_eq!(first.ops_count, full.ops_count);
        assert_eq!(first.p99_ms, full.p99_ms);
        assert_eq!(
            first.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
            full.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
        );
        assert!(first.slowest.is_empty() && !full.slowest.is_empty());
    }

    #[test]
    fn every_field_reads_and_writes_back() {
        let base = OperatorSpec::from_url("s3://bucket");
        for (_, fields) in sections() {
            for fd in fields {
                let v = value_of(&base, fd.path);
                if fd.kind == FieldKind::Layer {
                    assert!(v == "on" || v == "off", "{}: {v}", fd.path);
                }
            }
        }
        let mut edits = BTreeMap::new();
        edits.insert("layers.concurrent_limit.http".to_owned(), "24".to_owned());
        edits.insert("layers.concurrent_limit".to_owned(), "on".to_owned());
        edits.insert("layers.retry.jitter".to_owned(), "on".to_owned());
        let (s, bad) = apply(&base, &edits);
        assert_eq!(bad, None);
        assert_eq!(value_of(&s, "layers.concurrent_limit.http"), "24");
        assert_eq!(value_of(&s, "layers.retry.jitter"), "on");
        let (rust, toml) = diff(&base, &s);
        assert!(rust.contains("ConcurrentLimitLayer"), "{rust}");
        assert!(toml.contains("concurrent_limit"), "{toml}");
        edits.insert("read.chunk".to_owned(), "1".to_owned());
        assert_eq!(apply(&base, &edits).1.unwrap().0, "read.chunk");
        edits.remove("read.chunk");
        edits.remove("layers.concurrent_limit.http");
        assert_eq!(
            apply(&base, &edits).1.unwrap().0,
            "layers.concurrent_limit",
            "a limit layer without a limit"
        );
        assert_eq!(layer_of("layers.retry.jitter"), Some("layers.retry"));
        assert_eq!(layer_of("layers.retry"), None);
    }

    #[test]
    fn a_waterfall_bar_has_a_stall_segment_core_signals_and_the_call_stack() {
        let mut run = crate::report::fixture::run();
        run.reqs[2].stall_us = 1_500;
        run.reqs[2].detail = Some(Box::new(crate::model::ReqDetail {
            cut: true,
            cache_status: Some("miss".into()),
            ..Default::default()
        }));
        run.ops[1].await_tree = Some("read\n  http".into());
        let m = of_run(&run);
        let w = m.waterfall(2).unwrap();
        let b = &w.bars[1];
        assert!(b.segs.iter().any(|s| s.stage == "stall" && s.us == 1_500));
        assert!(b.segs.iter().any(|s| s.stage == "body" && s.us == 4_000));
        assert_eq!(
            b.signals,
            vec![
                ("tail_cut", "hedged".to_owned()),
                ("cache_status", "miss".to_owned())
            ]
        );
        assert_eq!(b.request_id.as_deref(), Some("REQ1"));
        assert_eq!(w.await_tree.as_deref(), Some("read\n  http"));
        // The connections are core's one model.
        assert_eq!(m.conns, view::ConnectionView::of(&run.report, Some(&run)));
    }

    /// What the app passes to `prove --with` is what its preview shows: core applies the
    /// same edits, whatever their order, to the same operator.
    #[test]
    fn prove_with_applies_what_the_preview_shows() {
        let base = OperatorSpec::from_url("s3://b/x");
        let mut edits = BTreeMap::new();
        for (k, v) in [
            ("layers.concurrent_limit", "on"),
            ("layers.concurrent_limit.http", "24"),
            ("layers.retry", "off"),
            ("layers.retry.max_times", "5"),
            ("layers.tail_cut.percentile", "99"),
            ("read.gap", "1MiB"),
        ] {
            edits.insert(k.to_owned(), v.to_owned());
        }
        let (preview, bad) = apply(&base, &edits);
        assert_eq!(bad, None);
        assert!(preview.layers.retry.is_none());
        let with = prove_with(&edits);
        // Core's `--with` parsing and application (prove's own path).
        let pairs: Vec<(String, String)> = with
            .iter()
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect();
        let mut proved = base.clone();
        proved.apply_edits(&pairs).unwrap();
        assert_eq!(proved, preview);
        // And the raw map, in any order.
        let mut raw: Vec<(String, String)> = edits.clone().into_iter().collect();
        raw.reverse();
        let mut proved = base.clone();
        proved.apply_edits(&raw).unwrap();
        assert_eq!(proved, preview);
    }
}
