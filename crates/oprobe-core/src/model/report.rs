//! The report (`oprobe.report/10`, design v3 §6, v4 §1/§3 and v5 §2; the v9 formats): the
//! machine-clean result of one run, with the run's replayable spec (`spec`) and the capacity
//! estimate (`capacity`).
//!
//! Rules: every numeric field name carries its unit (`_us`, `_ms`, `_s`, `_bytes`, `_per_s`,
//! `_ratio` for dimensionless fractions and multipliers, `_count`); no human-formatted strings
//! in machine fields; enums are lowercase `snake_case`. The JSON Schema is generated from these
//! types (`schemars`). Aggregates shared with the live engine (`trace::Snapshot` parts) carry
//! their unit names through `serde` renames, so their Rust field names may be shorter.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::analysis::diagnosis::{Bottleneck, Severity};
use crate::engine::CleanupSummary;
use crate::model::TraceInfo;
use crate::trace::{
    ApiStats, ByteStats, CacheStats, ConnStats, IntegrityStats, LatencyHistogram, OpBreakdown,
    OpenLoopStats, Quantiles, ResilienceStats, Summary, TimelinePoint, VerbStats,
};

/// Knob values as OpenDAL applies them, which can differ from what was requested.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EffectiveKnobs {
    /// The chunk size the workload asked for (bytes).
    #[serde(rename = "requested_chunk_bytes")]
    pub requested_chunk_size: u64,
    /// Chunk (multipart part size) OpenDAL writes with: the requested chunk clamped to the
    /// service's `write_multi_min_size ..= write_multi_max_size` (reads use it unchanged).
    #[serde(rename = "write_chunk_bytes")]
    pub write_chunk_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "service_min_part_bytes")]
    pub service_min_part_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "service_max_part_bytes")]
    pub service_max_part_size: Option<u64>,
}

impl EffectiveKnobs {
    /// OpenDAL changed the requested write chunk.
    pub fn write_chunk_clamped(&self) -> bool {
        self.requested_chunk_size != 0 && self.write_chunk_size != self.requested_chunk_size
    }
}

/// Schema id of [`Report`].
pub const REPORT_SCHEMA: &str = "oprobe.report/11";

/// The report schemas this version reads: its own and the major before (they read as this
/// version's; the fields 11.0 dropped are ignored).
pub(crate) const REPORT_SCHEMAS_READ: &[&str] = &[REPORT_SCHEMA, "oprobe.report/10"];

/// Unit suffixes a numeric report field name ends with (design §6). Each names its unit:
/// `_us` / `_ms` / `_s` time; `_bytes`, `_mib`, `_gib` sizes (`_mib`/`_gib` only where the
/// value is naturally fractional: `client.rss_mib`); `_bps` bits per second;
/// `_per_s` rates (`ops_per_s`, `mib_per_s`, `requests_per_s`); `_ratio` dimensionless
/// fractions (0–1, shown as a percentage) and multipliers; `_count` counts (also a
/// count per something, e.g. `peak_inflight_per_op_count`, and maps of counts like
/// `status_count`); `_mean` fractional means of counts (`inflight_mean`, v4 §4).
pub(crate) const UNIT_SUFFIXES: &[&str] = &[
    "_us", "_ms", "_s", "_bytes", "_mib", "_gib", "_bps", "_per_s", "_pp", "_ratio", "_count",
    "_mean", "_days",
];

/// Numeric report fields that are not quantities and so carry no unit: identifiers
/// (`id`, `*_id`, `*_ids`, `slowest` op ids, tune trial ids), codes (`exit_code`), the
/// workload `seed`, relative mix `weight`s, the heatmap's `counts` matrix (named by §6), a matrix
/// cell's `rank`, a TCP `port`, HTTP `status` and exit `code`s; the parts of an interval
/// (`estimate`, `low`, `high`) whose unit is in the name of the field holding it
/// (`p99_ms.estimate`);
/// and values whose unit is a sibling `unit` field (`Expectation`, gate checks, tune deltas:
/// `predicted`, `lo`, `hi`, `baseline`, `candidate`, watch SLO `value` and `limit`).
pub(crate) const UNITLESS_FIELDS: &[&str] = &[
    "id",
    "op_ids",
    "slowest",
    "baseline_trial",
    "winner_trial",
    "exit_code",
    "seed",
    "weight",
    "counts",
    "predicted",
    "lo",
    "hi",
    "baseline",
    "candidate",
    "rank",
    "port",
    "status",
    "code",
    "value",
    "limit",
    "abs_limit",
    "estimate",
    "low",
    "high",
    "log_likelihood",
    // Bayesian information criterion of a limit model (a score; lower is better).
    "bic",
];

/// Whether a numeric report field name follows the unit rule.
pub(crate) fn has_unit(name: &str) -> bool {
    UNIT_SUFFIXES.iter().any(|s| name.ends_with(s))
        || UNITLESS_FIELDS.contains(&name)
        || name.ends_with("_id")
        || name.ends_with("_ids")
}

/// The full report of one run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Report {
    /// Always [`REPORT_SCHEMA`].
    pub schema: String,
    pub run: RunInfo,
    /// The replayable definition of the run (what `oprobe prove` replays).
    pub spec: super::spec::RunSpec,
    pub target: TargetInfo,
    pub workload: WorkloadInfo,
    /// The multipart part size OpenDAL wrote with (the requested `write.chunk` clamped to the
    /// service's part-size limits).
    #[serde(default)]
    pub effective_write: EffectiveKnobs,
    pub verdict: Verdict,
    pub summary: Summary,
    pub stages: Stages,
    pub apis: Vec<ApiStats>,
    pub verbs: Vec<VerbStats>,
    pub connections: ConnStats,
    pub network: Network,
    pub resilience: ResilienceStats,
    pub bytes: ByteStats,
    pub cache: CacheStats,
    pub integrity: IntegrityStats,
    /// The observer's own cost and the client's health (design v5 §3; `report.self`).
    #[serde(rename = "self", default)]
    pub self_stats: super::SelfStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_loop: Option<OpenLoopStats>,
    /// Arrival schedule: missed arrivals and the schedule stage (design v5 §3).
    #[serde(default)]
    pub schedule: super::ScheduleStats,
    /// Where the traffic and the trouble are: prefixes, hot keys, sizes, cold/warm, tenants.
    #[serde(default)]
    pub dimensions: super::Dimensions,
    /// How the trace rows were sampled (findings use aggregate counts, never these).
    #[serde(default)]
    pub sampling: super::Sampling,
    /// Per interval: 1 s for the first ten minutes, then 10 s. Operation counts and quantiles
    /// by operation start; requests, throttled responses, retries and failures by when they
    /// happened (see [`TimelinePoint`]).
    pub timeline: Vec<TimelinePoint>,
    pub heatmap: Heatmap,
    /// Every operation's latency as a fine log-scale histogram (20 bins per decade, never
    /// sampled): what the latency CDF is drawn from. Absent in reports before 6.3.
    #[serde(default, skip_serializing_if = "LatencyHistogram::is_empty")]
    pub latency_histogram: LatencyHistogram,
    pub findings: Vec<Finding>,
    /// How much load the target takes: the in-flight ceiling and the per-op request shape.
    #[serde(default)]
    pub capacity: crate::analysis::capacity::Capacity,
    /// Op ids of the slowest operations (slowest first); their rows are in the run file.
    pub slowest: Vec<u64>,
    pub cleanup: CleanupSummary,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// A replay (`run --replay`): how it compares with its recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<crate::replay::ReplayCheck>,
    /// A trace: the workload it records, which `run --replay` replays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_workload: Option<RecordedWorkload>,
    /// The units of the application's work, by label: each call of `oprobe_trace::label` in a
    /// trace, and in a replay of one. Empty when the application labels nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<crate::trace::UnitStats>,
}

/// The workload a trace file records ([`oprobe_trace::Config::record_workload`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordedWorkload {
    /// `crc32c` of the log: the runs that replayed it name it (`workload.replay.fingerprint`).
    #[serde(default)]
    pub fingerprint: String,
    pub ops_count: u64,
    /// The log is complete up to here.
    pub window_s: f64,
    /// The log itself, for the findings that need what a row does not hold (the offsets of a
    /// read); not stored.
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) log: Option<std::sync::Arc<crate::trace::workload::WorkloadLog>>,
}

impl Report {
    /// The most severe finding (info when there are none).
    pub(crate) fn worst_severity(&self) -> Severity {
        self.findings
            .iter()
            .map(|f| f.severity)
            .max()
            .unwrap_or_default()
    }

    /// Goodput: successful operations per second (failed operations never count).
    pub(crate) fn good_ops_per_s(&self) -> f64 {
        let s = &self.summary;
        if self.run.window_s > 0.0 {
            s.ops.saturating_sub(s.failed_ops) as f64 / self.run.window_s
        } else {
            s.ops_per_s
        }
    }

    /// A clean run's one next step (9.4): the same run at four times the concurrency (twice
    /// the rate of an open loop), to look for the ceiling. `None` when the run found
    /// something, stopped early, is a trace or a replay (its load is the recording's), or ran
    /// in process (`memory://` has no ceiling to find, 9.8 U1).
    pub(crate) fn ceiling_spec(&self) -> Option<super::spec::RunSpec> {
        if !self.findings.is_empty()
            || self.run.partial.is_some()
            || self.is_trace()
            || self.spec.operator_ref.is_empty()
            || self.summary.ops == 0
            || self.target.scheme == "memory"
            || self.spec.profile.workload.replay.is_some()
        {
            return None;
        }
        let mut spec = self.spec.clone();
        let w = &mut spec.profile.workload;
        match w.rate {
            Some(rate) => w.rate = Some(rate * 2.0),
            None => w.concurrency = (w.concurrency.saturating_mul(4)).clamp(2, 1024),
        }
        Some(spec)
    }

    /// A production trace (`run.source = trace`), not a run oprobe drove.
    pub fn is_trace(&self) -> bool {
        self.run.source == RunSource::Trace
    }

    /// What made the run, with its version: `oprobe 11.0.0`, or for a trace the layer that
    /// wrote it (`oprobe-trace 1.0.0`, which has its own version line from 1.0).
    pub fn made_by(&self) -> String {
        let maker = if self.is_trace() {
            "oprobe-trace"
        } else {
            "oprobe"
        };
        let mut by = format!("{maker} {}", self.run.oprobe_version);
        if let Some(v) = self.run.app_opendal.as_ref().filter(|_| self.is_trace()) {
            by += &format!(", OpenDAL {v}");
        }
        by
    }

    /// What `oprobe show` takes to open this report again: the run id, or a trace's file (its
    /// `run.label`, the path as it was given).
    pub fn show_ref(&self) -> &str {
        match (&self.run.label, self.is_trace()) {
            (Some(path), true) => path,
            _ => &self.run.id,
        }
    }

    /// The workload in words: the preset, `production trace`, or a mix of the run's own (a
    /// lab's: 11.1 U10 called `lab://lossy`'s whole reads of 8 × 4 MiB objects `small-files`)
    /// by its operations and its dataset, `read, 8 × 4.0 MiB`.
    pub fn workload_label(&self) -> std::borrow::Cow<'_, str> {
        use crate::config::OpKind;
        if self.is_trace() {
            return TRACE_WORKLOAD_LABEL.into();
        }
        let w = &self.spec.profile.workload;
        if w.mix.is_empty() {
            return self.workload.preset.as_str().into();
        }
        let mut ops: Vec<&str> = Vec::new();
        for m in w.mix.iter().filter(|m| m.weight > 0) {
            let name = match m.op {
                OpKind::Read { .. } => "read",
                OpKind::ParquetScan { .. } => "parquet scan",
                OpKind::Write { .. } => "write",
                OpKind::MultipartWrite { .. } => "multipart write",
                OpKind::Stat => "stat",
                OpKind::List { .. } => "list",
                OpKind::Delete { .. } => "delete",
                OpKind::Copy => "copy",
                OpKind::PresignedRead => "presigned read",
                OpKind::ConditionalWrite { .. } => "conditional write",
                OpKind::MetadataWrite { .. } => "metadata write",
            };
            if !ops.contains(&name) {
                ops.push(name);
            }
        }
        let mut s = ops.join(" + ");
        if w.replay.is_some() {
            s = format!("replay: {s}");
        }
        if w.mix.iter().any(|m| m.weight > 0 && m.op.needs_dataset()) {
            let ds = w.effective_dataset();
            if w.replay.is_some() {
                // Each has the size it was recorded with.
                s += &format!(", {} objects", ds.objects);
            } else if ds.existing_prefix.is_none() {
                s += &format!(
                    ", {} × {}",
                    ds.objects,
                    crate::util::fmt_bytes(ds.object_size.0)
                );
            }
        }
        s.into()
    }

    /// The run stopped early (`run.partial`).
    pub fn is_partial(&self) -> bool {
        self.run.partial.is_some()
    }

    /// Parse a report from JSON: a bare report, a `{"report": …}` command result, or a
    /// `{"kind":"report", …}` run-file line. Other schemas are rejected with a clear error.
    pub(crate) fn from_json_value(mut v: serde_json::Value) -> anyhow::Result<Self> {
        if v.get("schema").is_none()
            && let Some(inner) = v.get_mut("report")
        {
            v = inner.take();
        }
        let bad = |m: String, hint: String| -> anyhow::Error {
            crate::errors::OprobeError::new(crate::errors::ErrorCode::UsageInvalidArgument, m)
                .with_hint(hint)
                .into()
        };
        let str_of = |k: &str| v.get(k).and_then(|s| s.as_str());
        let run_file_hint = || {
            "pass a run: its id, its `.oprobe` file, a report `.json` or an `oprobe-trace` file"
                .to_owned()
        };
        // Say what the file is and which command takes it, not that it is of another version.
        match str_of("schema") {
            Some(s) if REPORT_SCHEMAS_READ.contains(&s) => {
                v["schema"] = REPORT_SCHEMA.into();
            }
            Some(other) if other.starts_with("oprobe.report/") => {
                return Err(bad(
                    format!(
                        "report schema `{other}` is not supported; this oprobe reads `{REPORT_SCHEMA}`"
                    ),
                    "reports of other oprobe versions are not read: re-run the workload with this oprobe".into(),
                ));
            }
            Some(other) if other.starts_with("oprobe.prove/") => {
                let run = str_of("run_id").unwrap_or("RUN");
                return Err(bad(
                    format!("it is a prove result (`{other}`), not a run"),
                    format!(
                        "open it with `oprobe show FILE`; `prove` and `show --by/--since` take the run it proved: {run}"
                    ),
                ));
            }
            Some(other) => {
                return Err(bad(
                    format!("it is `{other}` output, not an oprobe run report"),
                    run_file_hint(),
                ));
            }
            // The whole result of `oprobe run -o json`: its runs, each with its report.
            None if v.get("runs").and_then(|r| r.as_array()).is_some() => {
                let runs = v["runs"].as_array().map_or(&[][..], |r| r.as_slice());
                let ids: Vec<&str> = runs
                    .iter()
                    .filter_map(|r| r.get("run_id").and_then(|i| i.as_str()))
                    .collect();
                let hint = match ids.as_slice() {
                    [] => {
                        "pass one run's report: `.runs[0].report` of `oprobe run --detail -o json`"
                            .to_owned()
                    }
                    [id] => format!(
                        "pass the run it holds, `{id}`, or its report: `.runs[0].report` of `oprobe run --detail -o json`"
                    ),
                    ids => format!(
                        "pass one of the runs it holds ({}), or one's report: `.runs[N].report` of `oprobe run --detail -o json`",
                        ids.join(", ")
                    ),
                };
                return Err(bad(
                    format!(
                        "it is the result of `oprobe run -o json` ({} runs), not one run's report",
                        runs.len()
                    ),
                    hint,
                ));
            }
            None if str_of("workload_hash").is_some() && str_of("target_id").is_some() => {
                let id = str_of("id").unwrap_or("RUN");
                return Err(bad(
                    "it is a stored run's summary sidecar, not the run".into(),
                    format!("pass the run itself: `{id}` or its file `{id}.oprobe`"),
                ));
            }
            None => {
                return Err(bad(
                    "not an oprobe report: the JSON has no `schema`".into(),
                    run_file_hint(),
                ));
            }
        }
        if let Some(o) = v.as_object_mut() {
            o.remove("kind");
        }
        // A report of this version that does not decode is damaged (11.1 called it internal).
        serde_json::from_value(v).map_err(|e| {
            bad(
                format!("the report is damaged or truncated: {e}"),
                "copy it again, or re-run the workload".to_owned(),
            )
        })
    }
}

/// Identity and context of the run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunInfo {
    /// Run id (`YYYYMMDD-HHMMSS-xxxx`).
    pub id: String,
    /// Where the traffic came from: a workload oprobe drove (`run`), or a production trace
    /// an embedded `oprobe-trace` layer recorded (`trace`: no workload, nothing to replay).
    #[serde(default)]
    pub source: RunSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The `oprobe prove` this run is a trial of (trials are hidden from `show --list`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// RFC 3339.
    pub started_at: String,
    /// RFC 3339.
    pub ended_at: String,
    /// Length of the measurement window.
    pub window_s: f64,
    /// Why and when the run stopped early (absent for a complete run). A partial run is never
    /// accepted as a baseline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<PartialInfo>,
    /// Trace rows were sampled (more requests than `trace.max_requests`); aggregates are exact.
    pub sampled: bool,
    pub trace: TraceInfo,
    pub oprobe_version: String,
    /// The OpenDAL minor of the application a trace was recorded in, or whose recording a run
    /// replays (18.5; absent when its file does not say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_opendal: Option<String>,
    pub host: HostInfo,
    pub env: EnvInfo,
}

/// Where a run's traffic came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    /// A workload `oprobe run` drove (replayable: `oprobe prove` can A/B it).
    #[default]
    Run,
    /// A production trace written by the `oprobe-trace` layer (`oprobe.trace/11`, or `/10`): the
    /// application's own traffic, with no workload to replay.
    Trace,
}

/// What a production trace's report shows where a run shows its workload preset.
pub(crate) const TRACE_WORKLOAD_LABEL: &str = "production trace";

/// Why a run stopped before its configured end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PartialReason {
    /// Ctrl-C, Stop or a cancelled job.
    #[default]
    Interrupted,
    /// A safety budget (`--max-requests`, `--max-bytes`, `--max-duration`).
    Budget,
    /// A fatal error ended the measurement.
    Error,
}

impl PartialReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::Budget => "budget",
            Self::Error => "error",
        }
    }

    /// `interrupted` / `stopped by a budget` / `stopped by an error`.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::Budget => "stopped by a budget",
            Self::Error => "stopped by an error",
        }
    }
}

/// A run that stopped early (`report.run.partial`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PartialInfo {
    pub reason: PartialReason,
    /// Seconds of the measurement window that ran.
    pub measured_s: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub cpus_count: u64,
    /// FNV-1a hash of the host name (identifies the machine without naming it).
    pub hostname_hash: String,
}

impl HostInfo {
    pub(crate) fn current() -> Self {
        Self {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cpus_count: std::thread::available_parallelism()
                .map(|n| n.get() as u64)
                .unwrap_or(1),
            hostname_hash: format!("{:016x}", super::ids::fnv1a(hostname().as_bytes())),
        }
    }
}

fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer is valid for its length; gethostname NUL-terminates on success.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}

/// Cloud context of the target, when known.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EnvInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Pricing/provider key, e.g. `aws-s3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// The target, with secrets redacted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TargetInfo {
    /// Configured target name, when the run used one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub display: String,
    pub scheme: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Backend options with secrets redacted.
    pub options: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
}

/// The workload, resolved (preset defaults applied).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkloadInfo {
    pub preset: String,
    pub duration_s: f64,
    pub warmup_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ops_count: Option<u64>,
    /// Open-loop arrival rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_per_s: Option<f64>,
    /// Key popularity: `uniform`, `zipf:1.1`, `hotset:0.2/0.8`.
    pub access: String,
    pub dataset: DatasetInfo,
    pub mix: Vec<MixEntry>,
    pub verify: bool,
    pub cleanup: bool,
    pub seed: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DatasetInfo {
    pub objects_count: u64,
    pub object_size_bytes: u64,
    pub partitions_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_prefix: Option<String>,
    pub persist: bool,
}

/// One weighted operation of the mix.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MixEntry {
    pub weight: u32,
    /// `read`, `parquet_scan`, `write`, `multipart_write`, `stat`, `list`.
    pub op: String,
    /// Read range / write size (absent: whole object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recursive: Option<bool>,
    /// `parquet_scan`: footer read with a suffix range, no HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<bool>,
    /// `delete`: keys per batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_count: Option<u32>,
    /// `metadata_write`: user-metadata pairs per object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_entries_count: Option<u32>,
}

/// Overall judgement.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum VerdictLevel {
    #[default]
    Ok,
    /// Worth a look (informational findings, warnings, partial run).
    Review,
    /// Warning findings.
    Attention,
    /// Critical findings or a breached SLA.
    Critical,
}

impl VerdictLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Review => "review",
            Self::Attention => "attention",
            Self::Critical => "critical",
        }
    }

    /// How text output names the level: `OK`, `Review`, `Attention`, `Critical` (JSON keeps
    /// [`Self::as_str`]).
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Review => "Review",
            Self::Attention => "Attention",
            Self::Critical => "Critical",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Verdict {
    pub level: VerdictLevel,
    /// One sentence: where the time went.
    pub headline: String,
    /// What `oprobe run` exits with for this result (0; 130 interrupted; 4/5 when a safety rail
    /// stopped it). A problem of the run is reported, not an exit code: 3 is `prove`'s `worse`.
    pub exit_code: u8,
    pub bottleneck: Bottleneck,
    /// The run's own problems, one line each (corrupted data, more than 1 % of operations
    /// failed, no operation completed, a stalled open loop). Any problem makes the verdict
    /// critical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    /// A run that was not the same from beginning to end: when and how much longer its
    /// operations took. Beside a finding it says when, not that the finding caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsteady: Option<crate::analysis::steady::Unsteady>,
}

/// Where operation time went.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Stages {
    pub bottleneck: Bottleneck,
    /// Share of total operation time per layer, 0–1 each (sums to ~1).
    pub shares: StageShares,
    /// Mean breakdown per verb.
    pub per_verb: Vec<VerbBreakdown>,
    /// p99 of each request stage across every request (from the trace rows).
    pub request_p99: RequestStagesP99,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StageShares {
    pub queue_ratio: f64,
    pub cache_ratio: f64,
    pub connect_ratio: f64,
    pub upload_ratio: f64,
    pub server_ratio: f64,
    pub download_ratio: f64,
    pub retry_ratio: f64,
    pub client_ratio: f64,
}

impl From<&crate::analysis::diagnosis::TimeShares> for StageShares {
    fn from(s: &crate::analysis::diagnosis::TimeShares) -> Self {
        Self {
            queue_ratio: s.queue,
            cache_ratio: s.cache,
            connect_ratio: s.connect,
            upload_ratio: s.upload,
            server_ratio: s.server,
            download_ratio: s.download,
            retry_ratio: s.retry,
            client_ratio: s.client,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VerbBreakdown {
    pub verb: String,
    pub breakdown: OpBreakdown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RequestStagesP99 {
    pub queue_ms: f64,
    /// Requests that dialed only.
    pub connect_ms: f64,
    pub send_ms: f64,
    pub ttfb_ms: f64,
    pub body_ms: f64,
    pub stall_ms: f64,
    pub total_ms: f64,
}

/// Network view: TLS, TCP and the remote addresses requests went to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Network {
    pub tls: TlsInfo,
    pub tcp: TcpInfo,
    pub remotes: Vec<RemoteStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TlsInfo {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alpn: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cipher: Option<String>,
    pub handshake: Quantiles,
    /// Full / resumed / HelloRetryRequest handshakes, versions, ciphers and groups.
    #[serde(default)]
    pub handshakes: crate::net::stats::TlsHandshakeStats,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TcpInfo {
    pub dns: Quantiles,
    pub connect: Quantiles,
    pub proxy_connect: Quantiles,
    pub dialed_count: u64,
    /// Kernel TCP statistics at request end (Linux `TCP_INFO`, macOS `TCP_CONNECTION_INFO`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<crate::net::stats::TcpKernelStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RemoteStats {
    /// `ip:port`, or `no connection` for the requests that failed without one (resets).
    pub remote: String,
    pub requests_count: u64,
    pub errors_count: u64,
    #[serde(rename = "down_bytes")]
    pub bytes_down: u64,
    pub p50_ms: f64,
    pub p99_ms: f64,
}

/// Operation latency over time: `counts[t][l]` operations started in time bucket `t` whose
/// latency falls in latency bucket `l` (from the trace rows; sampled when the run is).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Heatmap {
    /// Start of each time bucket, seconds from the window start.
    pub t_buckets_s: Vec<f64>,
    pub bucket_width_s: f64,
    /// Lower bound of each latency bucket (log scale; the last bucket is open-ended).
    pub latency_buckets_ms: Vec<f64>,
    pub counts: Vec<Vec<u64>>,
}

/// Fixed log-scale latency bucket bounds (ms): comparable across runs.
pub(crate) const HEATMAP_LATENCY_BOUNDS_MS: [f64; 20] = [
    0.0, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1_000.0, 2_000.0,
    5_000.0, 10_000.0, 20_000.0, 50_000.0, 100_000.0,
];

const _: () = {
    // The recorder's interval columns use the heatmap's bounds.
    let (a, b) = (
        HEATMAP_LATENCY_BOUNDS_MS,
        crate::trace::recorder::HEAT_BOUNDS_MS,
    );
    let mut i = 0;
    while i < a.len() {
        assert!(a[i] == b[i]);
        i += 1;
    }
};

impl Heatmap {
    /// At most `max_columns` time buckets of whole seconds over `window_s`.
    pub(crate) fn from_ops(ops: &[super::OpRow], window_s: f64, max_columns: usize) -> Self {
        let window = window_s.max(0.0);
        let width = (window / max_columns.max(1) as f64).ceil().max(1.0);
        let n_t = super::normalize::columns(window, width);
        let bounds = HEATMAP_LATENCY_BOUNDS_MS;
        let mut counts = vec![vec![0u64; bounds.len()]; n_t];
        for o in ops {
            let t = (o.t_us().max(0) as f64 / 1e6 / width) as usize;
            let ms = o.latency_us() as f64 / 1000.0;
            let l = bounds.partition_point(|b| *b <= ms).saturating_sub(1);
            counts[t.min(n_t - 1)][l] += 1;
        }
        Self {
            t_buckets_s: (0..n_t).map(|i| i as f64 * width).collect(),
            bucket_width_s: width,
            latency_buckets_ms: bounds.to_vec(),
            counts,
        }
    }

    /// The heatmap of the interval sketches (every operation, not the sampled rows; design v5
    /// §3, M11): at most `max_columns` time buckets of whole seconds over `window_s`. `None`
    /// when the timeline carries no per-interval counts.
    pub(crate) fn from_timeline(
        timeline: &[TimelinePoint],
        window_s: f64,
        max_columns: usize,
    ) -> Option<Self> {
        if timeline.iter().all(|p| p.latency_rows_count.is_empty()) {
            return None;
        }
        let window = window_s.max(0.0);
        let width = (window / max_columns.max(1) as f64).ceil().max(1.0);
        let n_t = super::normalize::columns(window, width);
        let bounds = HEATMAP_LATENCY_BOUNDS_MS;
        let mut counts = vec![vec![0u64; bounds.len()]; n_t];
        for p in timeline {
            let t = (p.t_s.max(0.0) / width) as usize;
            for (row, n) in counts[t.min(n_t - 1)].iter_mut().zip(&p.latency_rows_count) {
                *row += n;
            }
        }
        Some(Self {
            t_buckets_s: (0..n_t).map(|i| i as f64 * width).collect(),
            bucket_width_s: width,
            latency_buckets_ms: bounds.to_vec(),
            counts,
        })
    }
}

/// A finding (design v6 §3 "Explain"): a cause, the evidence (the requests themselves) and
/// **one** OpenDAL remedy. No sizing numbers: a single run varies no load (T1, T2); `oprobe
/// prove` sizes the remedy.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    /// Stable code ([`crate::analysis::catalog`]), e.g. `throttling`, `tail_stragglers`.
    pub code: String,
    pub severity: Severity,
    /// How sure the cause is: `high` only when the limit model explains most of the effect
    /// and agrees across the run's halves (T8).
    #[serde(default)]
    pub confidence: crate::analysis::capacity::Confidence,
    /// One sentence: what is wrong.
    pub cause: String,
    pub evidence: Evidence,
    pub remedy: Remedy,
}

/// The one remedy of a finding: an `OperatorSpec` path (design v6 §8 "Findings → remedies").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Remedy {
    /// The operator path the remedy changes (`layers.concurrent_limit.http`, `read.gap`);
    /// absent when the remedy is not a layer (`key_limit`, `client_bound`, `errors`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Paths changed together with it (`layers.retry.jitter`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// The OpenDAL API, e.g. `ConcurrentLimitLayer::with_http_concurrent_limit`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub opendal: String,
    /// `oprobe prove` sizes the value with a bracket search (otherwise it switches it on).
    pub sized: bool,
    /// The remedy in one sentence (no numbers).
    pub text: String,
    /// The next command (`oprobe prove RUN CODE`, or `oprobe show RUN --by …` when there is
    /// nothing to prove).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

impl Remedy {
    /// `oprobe prove` can test this remedy (it changes the operator).
    pub(crate) fn provable(&self) -> bool {
        self.path.is_some()
    }
}

/// The numbers and trace references behind a finding.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Evidence {
    /// The evidence in words, with numbers.
    pub text: String,
    /// Named measurements (unit-suffixed keys). A `_ratio` is 0–1 (a multiplier where its key
    /// says `_to_`, and `overread_ratio`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, f64>,
    /// Operations that show the problem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub op_ids: Vec<u64>,
    /// Time windows (seconds from the window start) where it shows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<TimeWindow>,
}

impl Evidence {
    /// The named values for people (P2-8): a label without the unit suffix and the value in
    /// its unit — ratios as percentages, times as ms/s, sizes in bytes units, counts as whole
    /// numbers.
    pub(crate) fn labelled(&self) -> Vec<(String, String)> {
        self.values
            .iter()
            .map(|(k, v)| evidence_label(k, *v))
            .collect()
    }
}

/// `throttled_request_ratio` = 0.047 → (`Throttled requests`, `4.7%`).
pub(crate) fn evidence_label(key: &str, v: f64) -> (String, String) {
    use crate::util::{fmt_bytes, fmt_ms};
    let known: Option<&str> = match key {
        "throttled_request_ratio" => Some("Throttled requests"),
        "throttled_op_ratio" => Some("Throttled operations"),
        "error_ratio" => Some("Failed operations"),
        "p99_to_p50_ratio" => Some("p99 / p50"),
        "overread_ratio" => Some("Over-read"),
        "ttfb_ratio" => Some("Time waiting for the first byte"),
        "retry_ratio" => Some("Time in retry backoff"),
        "time_cost_ratio" => Some("Share of the time it costs"),
        "queue_ratio" => Some("Time queued"),
        "connect_ratio" => Some("Time connecting"),
        "reuse_ratio" => Some("Connection reuse"),
        "straggler_ratio" => Some("Stragglers"),
        "straggler_ttfb_ms" => Some("Straggler wait (p50)"),
        "ceiling_lo_inflight_count" => Some("Clean up to (in flight)"),
        "ceiling_hi_inflight_count" => Some("Throttled from (in flight)"),
        "peak_inflight_per_op_count" => Some("In flight per operation (peak)"),
        "extra_requests_per_1k_ops_mean" => Some("Extra requests per 1\u{202f}000 ops"),
        "saved_requests_per_1k_ops_mean" => Some("Requests saved per 1\u{202f}000 reads"),
        "mean_request_bytes" => Some("Mean request size"),
        "tail_cut_deadline_ms" => Some("Tail-cut deadline"),
        "accepted_requests_per_s" => Some("Accepted while throttled"),
        "affected_apis_count" => Some("APIs affected"),
        "p50_ms" => Some("Operation p50"),
        "p99_ms" => Some("Operation p99"),
        "replayed_p99_ms" => Some("p99 with the remedy (replayed)"),
        "typical_ttfb_ms" => Some("Typical time to first byte"),
        "median_request_ms" => Some("Median request"),
        "slowest_request_ms" => Some("Slowest request"),
        "body_time_ratio" => Some("Time receiving the body"),
        "upload_time_ratio" => Some("Time uploading"),
        "upload_ms_mean" => Some("Mean upload time"),
        "part_ms_mean" => Some("Mean part request"),
        "busiest_inflight_count" => Some("Busiest level (in flight)"),
        "busiest_queue_wait_ms" => Some("Wait in the queue there"),
        "busiest_ttfb_ms" => Some("Time to first byte there"),
        "ttfb_growth_ratio" => Some("Added wait per further request in flight"),
        "dns_p50_ms" => Some("DNS p50"),
        "tcp_p50_ms" => Some("TCP connect p50"),
        "tls_p50_ms" => Some("TLS handshake p50"),
        "cold_requests_count" => Some("Requests on new connections"),
        "client_cpu_ratio" => Some("Client CPU"),
        "sched_lag_p99_ms" => Some("Scheduler lag p99"),
        "hot_key_share_ratio" => Some("Hottest key's share"),
        "explains_ratio" => Some("Share it explains"),
        "stream_bytes_per_s" => Some("Per-stream throughput"),
        "fitted_bytes_per_s" => Some("Fitted bandwidth"),
        "typical_transfer_ms" => Some("Typical transfer time"),
        "fitted_requests_per_s" => Some("Fitted request rate"),
        "fitted_inflight_count" => Some("Fitted limit (in flight)"),
        "requests_per_op_mean" => Some("Requests per operation"),
        "parts_per_op_mean" => Some("Parts per operation"),
        "ops_per_unit_mean" => Some("Operations per unit"),
        "round_trips_per_unit_mean" => Some("One after another per unit"),
        "waiting_reads_per_unit_mean" => Some("Reads that waited per unit"),
        "unit_p50_ms" => Some("Unit p50"),
        "unit_storage_ratio" => Some("Unit time with the storage"),
        "unit_held_up_ratio" => Some("Units one slow operation held up"),
        "units_count" => Some("Units"),
        "inflight_per_op_mean" => Some("In flight per operation"),
        "server_errors_count" => Some("Server errors"),
        "failed_ops_count" => Some("Failed operations"),
        "failed_attempts_count" | "failed_attempt_ratio" => Some("Failed attempts"),
        "hung_requests_count" => Some("Hung requests"),
        "timeouts_count" => Some("Timeouts"),
        "throttled_responses_count" => Some("Throttled responses"),
        "rate_limited_failures_count" => Some("Failures from the rate limit"),
        "missed_arrivals_count" => Some("Missed arrivals"),
        "window_s" => Some("Window"),
        _ => None,
    };
    let label = known.map(str::to_owned).unwrap_or_else(|| {
        let bare = UNIT_SUFFIXES
            .iter()
            .filter(|s| key.ends_with(*s))
            .max_by_key(|s| s.len())
            .map_or(key, |s| &key[..key.len() - s.len()]);
        let words = bare.replace('_', " ");
        let mut c = words.chars();
        match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => key.to_owned(),
        }
    });
    let multiplier = key.contains("_to_") || key == "overread_ratio";
    let value = if key.ends_with("_ratio") && multiplier {
        format!("{v:.2}×")
    } else if key.ends_with("_ratio") {
        pct(v * 100.0)
    } else if key.ends_with("_ms") {
        fmt_ms(v)
    } else if key.ends_with("_us") {
        fmt_ms(v / 1000.0)
    } else if key.ends_with("_s") && !key.ends_with("_per_s") {
        format!("{v:.1} s")
    } else if key.ends_with("_bytes") {
        fmt_bytes(v.max(0.0) as u64)
    } else if key.ends_with("_per_s") && key.contains("bytes") {
        format!("{}/s", fmt_bytes(v.max(0.0) as u64))
    } else if key.ends_with("_per_s") {
        let unit = if key.contains("requests") {
            "requests/s"
        } else if key.contains("mib") {
            "MiB/s"
        } else {
            "ops/s"
        };
        format!(
            "{} {unit}",
            group_thousands(v, if v.abs() < 10.0 { 1 } else { 0 })
        )
    } else if key.ends_with("_count") || key.contains("_per_1k_") {
        // Counts, and counts per 1 000 operations, are whole numbers.
        group_thousands(v, 0)
    } else {
        group_thousands(v, 2)
    };
    (label, value)
}

/// A percentage with as many decimals as it needs: `4.7%`, `0.12%`, `100%`.
fn pct(p: f64) -> String {
    if p == 0.0 || p.abs() >= 10.0 {
        // A share just below 100 % never reads as all of it (`99.9%`).
        crate::util::percent(p / 100.0, 0)
    } else if p.abs() >= 0.1 {
        format!("{p:.1}%")
    } else {
        format!("{p:.2}%")
    }
}

/// `12345.6` → `12 346` (narrow no-break spaces between groups of three, `decimals` after the
/// point): the number format of evidence values, also used in evidence texts.
pub(crate) fn group_thousands(v: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, v.abs());
    let (int, frac) = s.split_once('.').map_or((s.as_str(), ""), |(a, b)| (a, b));
    let mut out = String::new();
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(ch);
    }
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    if v < 0.0 && v.abs() >= 0.5 * 10f64.powi(-(decimals as i32)) {
        out.insert(0, '−');
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TimeWindow {
    pub from_s: f64,
    pub to_s: f64,
}

#[cfg(test)]
mod tests {
    /// A share just below 100 % never prints as all of it.
    #[test]
    fn a_share_below_all_never_prints_as_all() {
        assert_eq!(super::pct(99.6), "99.6%");
        assert_eq!(super::pct(100.0), "100%");
        assert_eq!(super::pct(42.4), "42%");
        assert_eq!(super::pct(1.23), "1.2%");
        assert_eq!(super::pct(0.0), "0%");
    }

    /// 11.1 U10: a run of a lab's own workload is labelled by it, not by the preset it starts
    /// from (`lab://lossy · small-files` read 8 × 4 MiB objects whole).
    #[test]
    fn a_workload_of_its_own_is_labelled_by_it() {
        let mut r = crate::report::fixture::report();
        r.spec.profile = crate::config::Profile::from_url("lab://lossy");
        assert_eq!(r.workload_label(), "read, 8 × 4.0 MiB");
        r.spec.profile = crate::config::Profile::from_url("lab://demo");
        assert_eq!(r.workload_label(), r.workload.preset);
    }

    use super::*;

    /// A JSON file that is not a run report says what it is and which command takes it, not
    /// that it is a report "of another version" (9.0 said so of a current prove result and of a
    /// run's sidecar).
    #[test]
    fn a_json_that_is_not_a_report_says_what_it_is() {
        let err = |v: serde_json::Value| {
            let e = Report::from_json_value(v).unwrap_err();
            let b = crate::errors::classify(&e, "s3");
            assert_eq!(b.code, crate::errors::ErrorCode::UsageInvalidArgument);
            (b.message, b.hint.unwrap_or_default())
        };
        // The result of `oprobe run -o json` holds the reports of its runs: it says where.
        let (m, h) = err(serde_json::json!({
            "runs": [
                {"run_id": "20261120-140000-0001", "report": {"schema": REPORT_SCHEMA}},
                {"run_id": "20261120-140100-0002", "report": {"schema": REPORT_SCHEMA}},
            ]
        }));
        assert!(m.contains("`oprobe run -o json` (2 runs)"), "{m}");
        assert!(
            h.contains(".runs[N].report") && h.contains("20261120-140100-0002"),
            "{h}"
        );
        let (_, h) = err(serde_json::json!({"runs": [{"run_id": "20261120-140000-0001"}]}));
        assert!(
            h.contains(".runs[0].report") && h.contains("`20261120-140000-0001`"),
            "{h}"
        );
        let (m, h) = err(serde_json::json!({
            "schema": "oprobe.prove/10", "prove_id": "20261120-143005-a1b2",
            "run_id": "20261120-140000-0001", "verdict": "improved"
        }));
        assert!(m.contains("prove result"), "{m}");
        assert!(
            h.contains("oprobe show") && h.contains("20261120-140000-0001"),
            "{h}"
        );
        assert!(!h.contains("other oprobe versions"), "{h}");
        let (m, h) = err(serde_json::json!({
            "id": "20261120-143005-a1b2", "target_id": "s3://b/", "workload_hash": "sha256:1",
            "headline": "x"
        }));
        assert!(m.contains("sidecar"), "{m}");
        assert!(h.contains("20261120-143005-a1b2.oprobe"), "{h}");
        let (m, h) = err(serde_json::json!({"name": "package", "version": "1.0.0"}));
        assert!(m.contains("not an oprobe report"), "{m}");
        assert!(
            h.contains("`.oprobe` file") && !h.contains("versions"),
            "{h}"
        );
        let (m, h) = err(serde_json::json!({"schema": "oprobe.events/10"}));
        assert!(m.contains("oprobe.events/10"), "{m}");
        assert!(!h.contains("versions"), "{h}");
        // A report of another version still says so.
        let (_, h) = err(serde_json::json!({"schema": "oprobe.report/6"}));
        assert!(h.contains("other oprobe versions"), "{h}");
        let (m, _) = err(serde_json::json!({"schema": "oprobe.report/9"}));
        assert!(m.contains("oprobe.report/11"), "{m}");
    }

    /// 11.0 writes `oprobe.report/11` and reads 10.x reports too: they read as this version's.
    #[test]
    fn a_10_x_report_reads_as_this_versions() {
        assert_eq!(REPORT_SCHEMA, "oprobe.report/11");
        let run = crate::report::fixture::run();
        let mut v = serde_json::to_value(&run.report).unwrap();
        v["schema"] = "oprobe.report/10".into();
        // A 10.x capacity named its source (`this_run`); 11.0 dropped the field.
        if let Some(c) = v.get_mut("capacity").and_then(|c| c.as_object_mut()) {
            c.insert("source".into(), "this_run".into());
        }
        let r = Report::from_json_value(v).unwrap();
        assert_eq!(r.schema, REPORT_SCHEMA);
        assert_eq!(r.findings, run.report.findings);
    }

    /// Every `*_count` field of every registered schema is an integer (design v4 §4).

    #[test]
    fn evidence_values_read_as_labels_units_and_percentages() {
        let e = Evidence {
            values: [
                ("throttled_request_ratio", 0.0468),
                ("p99_ms", 262.918),
                ("retry_ratio", 0.12),
                ("ceiling_lo_inflight_count", 20.0),
                ("mean_request_bytes", 65536.0),
                ("p99_to_p50_ratio", 30.0),
                ("ceiling_requests_per_s", 2410.4),
                ("extra_requests_per_1k_ops_mean", -1031.0),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
            ..Default::default()
        };
        let l: BTreeMap<String, String> = e.labelled().into_iter().collect();
        assert_eq!(l["Throttled requests"], "4.7%");
        assert_eq!(l["Time in retry backoff"], "12%");
        assert_eq!(l["Clean up to (in flight)"], "20");
        assert_eq!(l["p99 / p50"], "30.00×");
        assert_eq!(l["Ceiling requests"], "2\u{202f}410 requests/s");
        assert_eq!(l["Extra requests per 1\u{202f}000 ops"], "−1\u{202f}031");
        assert!(l["Mean request size"].contains("KiB"), "{l:?}");
        assert!(l["Operation p99"].ends_with("ms"), "{l:?}");
        assert!(!l.keys().any(|k| k.contains('_')), "{l:?}");
    }
}
