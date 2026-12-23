//! Replaying a recorded workload (`oprobe run OPERATOR --replay FILE`): the operations an
//! application asked for ([`crate::trace::Config::record_workload`]), in their order and at
//! their times, with their object sizes and ranges, against another operator on generated
//! objects. [`ReplayCheck`] says whether the replay behaved as the recording did; `prove`
//! stands on it only when it did.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::{DatasetSpec, OpKind, OpSpec, Profile};
use crate::errors::{ErrorCode, OprobeError};
use crate::trace::{RangeAsked, WorkloadLog, WorkloadOp};
use crate::util::{ByteSize, HumanDuration};

/// The longest part of a log replayed when no `-d` asks for more.
const DEFAULT_WINDOW: Duration = Duration::from_secs(60);
/// The most in-flight operations a replay allows by default.
const MAX_CONCURRENCY: usize = 1024;
/// The most a generated dataset takes without a `--max-bytes` that allows more.
pub(crate) const MAX_DATASET_BYTES: u64 = 10 << 30;
/// How far a replay may be from its recording: 10 %, …
const TOLERANCE: f64 = 0.10;
/// … or a latency this close (a timer's worth).
const TOLERANCE_MS: f64 = 1.0;
/// The most operations a faithful replay leaves out.
const MAX_LEFT_OUT: f64 = 0.01;
/// Fewer operations than this have no p99 to compare.
const MIN_OPS: usize = 100;

/// Bounds of a log's values (the file is untrusted input).
const MAX_US: u64 = 366 * 86_400 * 1_000_000;
const MAX_OBJECT: u64 = 1 << 50;

/// The recorded workload a run replays, as its spec stores it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaySpec {
    /// The trace file (absolute path).
    pub file: String,
    /// `crc32c` of the log replayed: another log under the same name is refused.
    pub fingerprint: String,
    /// The part of the log replayed, from its start.
    pub window: HumanDuration,
    /// Where in it the measured window starts (a prove's pairs each replay their own part).
    #[serde(default, skip_serializing_if = "HumanDuration::is_zero")]
    pub at: HumanDuration,
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) plan: Loaded,
}

/// The plan of a [`ReplaySpec`], once its file was read. What it holds follows from the
/// spec's other fields, so it never makes two specs differ.
#[derive(Clone, Default)]
pub(crate) struct Loaded(Option<Arc<ReplayPlan>>);

impl PartialEq for Loaded {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "loaded"
        } else {
            "not loaded"
        })
    }
}

/// The part of a log a run replays, ready to run.
#[derive(Debug, Default)]
pub(crate) struct ReplayPlan {
    /// In order of their times.
    pub ops: Vec<PlannedOp>,
    /// The size of each dataset object.
    pub sizes: Arc<[u64]>,
    /// The length of the replayed part.
    pub window: Duration,
    /// The start times and verbs of the operations that cannot be replayed.
    left_out: Vec<(Duration, String)>,
    /// The most operations in flight at once in the recording.
    pub peak_in_flight: usize,
}

/// One operation to replay.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlannedOp {
    pub at: Duration,
    pub kind: PlannedKind,
    latency_us: u64,
    requests: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlannedKind {
    /// Read `ranges` of dataset object `object` (none: all of it).
    Read {
        object: usize,
        ranges: Box<[Range<u64>]>,
    },
    Stat {
        object: usize,
    },
    /// A write or a delete: any key does.
    Scratch(OpKind),
}

impl PlannedKind {
    /// The mix entry it counts as.
    fn mix_kind(&self) -> OpKind {
        match self {
            Self::Read { ranges, .. } if ranges.is_empty() => OpKind::Read { size: None },
            Self::Read { .. } => OpKind::Read {
                size: Some(ByteSize(self.bytes(&[]))),
            },
            Self::Stat { .. } => OpKind::Stat,
            Self::Scratch(k) => k.clone(),
        }
    }

    /// The logical bytes it moves.
    fn bytes(&self, sizes: &[u64]) -> u64 {
        match self {
            Self::Read { object, ranges } if ranges.is_empty() => {
                sizes.get(*object).copied().unwrap_or(0)
            }
            Self::Read { ranges, .. } => ranges.iter().map(|r| r.end - r.start).sum(),
            Self::Scratch(OpKind::Write { size } | OpKind::MultipartWrite { size }) => size.0,
            _ => 0,
        }
    }
}

fn bad(msg: impl Into<String>, hint: impl Into<String>) -> anyhow::Error {
    OprobeError::new(ErrorCode::UsageInvalidArgument, msg)
        .with_hint(hint)
        .into()
}

pub(crate) fn fingerprint(log: &WorkloadLog) -> String {
    let bytes = serde_json::to_vec(log).unwrap_or_default();
    format!("crc32c:{:08x}", crate::util::crc32c(&bytes))
}

/// The recorded workload of trace file `path`.
fn read_log(path: &std::path::Path) -> Result<WorkloadLog> {
    let shown = path.display();
    let bytes = std::fs::read(path).map_err(|e| {
        bad(
            format!("cannot read the replay file `{shown}`: {e}"),
            "pass a file saved by oprobe-trace's `Handle::save` with `Config::record_workload`",
        )
    })?;
    if !crate::trace::TraceFile::sniff(&bytes[..bytes.len().min(512)]) {
        return Err(bad(
            format!("`{shown}` is not a trace file"),
            "pass a file saved by oprobe-trace's `Handle::save` with `Config::record_workload`",
        ));
    }
    let file = crate::trace::TraceFile::from_slice(&bytes, &shown.to_string()).map_err(|e| {
        bad(
            format!("cannot read trace file `{shown}`: {e}"),
            "save the profile again with oprobe-trace's `Handle::save`",
        )
    })?;
    let log = file.workload.ok_or_else(|| {
        bad(
            format!("trace file `{shown}` records no workload to replay"),
            "record it with oprobe-trace's `Config::record_workload(MAX_OPS)`, then save the trace again",
        )
    })?;
    validate(&log).map_err(|why| {
        bad(
            format!("trace file `{shown}` is corrupt: {why}"),
            "save the profile again with oprobe-trace's `Handle::save`",
        )
    })?;
    Ok(log)
}

/// Every value of `log` in range (times in order, sizes an object can have).
pub(crate) fn validate(log: &WorkloadLog) -> std::result::Result<(), String> {
    if log.complete_us > MAX_US {
        return Err("workload.complete_us is out of range".into());
    }
    let mut last = 0;
    for (i, o) in log.ops.iter().enumerate() {
        if o.t_us < last || o.t_us > MAX_US || o.latency_us > MAX_US {
            return Err(format!("workload.ops[{i}]: a time is out of range"));
        }
        last = o.t_us;
        if extent(o).max(o.bytes) > MAX_OBJECT {
            return Err(format!("workload.ops[{i}]: a size is out of range"));
        }
        if o.requests_count > MAX_US {
            return Err(format!("workload.ops[{i}].requests_count is out of range"));
        }
    }
    Ok(())
}

/// The least size the object of `o` had: how far what was read of it, or written to it, reaches.
fn extent(o: &WorkloadOp) -> u64 {
    if matches!(o.verb.as_str(), "read.full" | "write" | "write.multipart") {
        return o.bytes;
    }
    // A range that kept no length is a stream's, the only one of its operation: its bytes say
    // how far it got. Those of a failed read may be another range's.
    let rest = if o.error.is_none() { o.bytes } else { 0 };
    let end = |(at, n): &RangeAsked| at.unwrap_or(0).saturating_add(n.unwrap_or(rest));
    o.ranges.iter().map(end).max().unwrap_or(0)
}

/// What a log that ends early says of the operations it misses, for a hint.
fn unfinished_note(log: &WorkloadLog) -> String {
    match log.unfinished_count {
        0 => String::new(),
        n => format!(
            "; it was saved with {n} operations still running, and a log ends where the first operation it misses started: save once they are done"
        ),
    }
}

impl ReplayPlan {
    /// The part of `log` that starts in its first `window`.
    fn new(log: &WorkloadLog, window: Duration) -> Self {
        let end_us = window.as_micros() as u64;
        let used: Vec<&WorkloadOp> = log.ops.iter().filter(|o| o.t_us < end_us).collect();
        // The least size each object can have: what was read of it, or written to it.
        let mut known: HashMap<u32, u64> = HashMap::new();
        for o in &used {
            let k = known.entry(o.key).or_default();
            *k = (*k).max(extent(o));
        }
        let mut objects: HashMap<u32, usize> = HashMap::new();
        let mut sizes: Vec<u64> = Vec::new();
        let mut left_out = Vec::new();
        let mut ops = Vec::with_capacity(used.len());
        for o in &used {
            let at = Duration::from_micros(o.t_us);
            let missing = o.error.as_deref().is_some_and(|e| e.contains("not_found"));
            let mut object = || {
                *objects.entry(o.key).or_insert_with(|| {
                    sizes.push(known.get(&o.key).copied().unwrap_or(0).max(1));
                    sizes.len() - 1
                })
            };
            let kind = match o.verb.as_str() {
                _ if o.truncated || missing => None,
                "read.full" => Some(PlannedKind::Read {
                    object: object(),
                    ranges: Box::default(),
                }),
                "read.range" => {
                    let object = object();
                    let size = sizes[object];
                    let ranges: Box<[Range<u64>]> = o
                        .ranges
                        .iter()
                        .map(|r| match *r {
                            (Some(at), Some(n)) => at..at.saturating_add(n),
                            (Some(at), None) => at..size,
                            (None, n) => size.saturating_sub(n.unwrap_or(size))..size,
                        })
                        .map(|r| r.start.min(size)..r.end.min(size))
                        .filter(|r| r.start < r.end)
                        .collect();
                    (!ranges.is_empty()).then_some(PlannedKind::Read { object, ranges })
                }
                "stat" => Some(PlannedKind::Stat { object: object() }),
                "write" => Some(PlannedKind::Scratch(OpKind::Write {
                    size: ByteSize(o.bytes),
                })),
                "write.multipart" => Some(PlannedKind::Scratch(OpKind::MultipartWrite {
                    size: ByteSize(o.bytes),
                })),
                "delete" => Some(PlannedKind::Scratch(OpKind::Delete { batch: 1 })),
                _ => None,
            };
            match kind {
                Some(kind) => ops.push(PlannedOp {
                    at,
                    kind,
                    latency_us: o.latency_us,
                    requests: o.requests_count,
                }),
                None => left_out.push((at, o.verb.clone())),
            }
        }
        let mut edges: Vec<(u64, i32)> = used
            .iter()
            .flat_map(|o| [(o.t_us, 1), (o.t_us + o.latency_us.max(1), -1)])
            .collect();
        // An operation that ends when another starts is not in flight with it.
        edges.sort_unstable();
        let mut in_flight = 0i32;
        let peak = edges
            .iter()
            .map(|(_, d)| {
                in_flight += d;
                in_flight
            })
            .max()
            .unwrap_or(0);
        Self {
            ops,
            sizes: sizes.into(),
            window,
            left_out,
            peak_in_flight: peak.max(0) as usize,
        }
    }

    /// The mean rate of the operations replayed.
    fn rate(&self) -> f64 {
        self.ops.len() as f64 / self.window.as_secs_f64().max(1e-6)
    }

    /// What it runs as a mix: how often each kind of operation comes, at its median size.
    fn mix(&self) -> Vec<OpSpec> {
        let mut kinds: BTreeMap<&'static str, (OpKind, Vec<u64>)> = BTreeMap::new();
        for o in &self.ops {
            let kind = o.kind.mix_kind();
            let e = kinds
                .entry(crate::engine::ops_verb(&kind))
                .or_insert_with(|| (kind, Vec::new()));
            e.1.push(o.kind.bytes(&self.sizes));
        }
        kinds
            .into_values()
            .map(|(mut op, mut bytes)| {
                let weight = bytes.len().min(u32::MAX as usize) as u32;
                bytes.sort_unstable();
                let median = ByteSize(bytes[bytes.len() / 2]);
                match &mut op {
                    OpKind::Read { size: Some(size) }
                    | OpKind::Write { size }
                    | OpKind::MultipartWrite { size } => *size = median,
                    _ => {}
                }
                OpSpec { op, weight }
            })
            .collect()
    }

    pub(crate) fn dataset_bytes(&self) -> u64 {
        self.sizes.iter().fold(0, |a, b| a.saturating_add(*b))
    }

    /// The mean logical bytes of an operation.
    pub(crate) fn bytes_per_op(&self) -> f64 {
        let total: f64 = self
            .ops
            .iter()
            .map(|o| o.kind.bytes(&self.sizes) as f64)
            .sum();
        total / self.ops.len().max(1) as f64
    }

    /// The mean requests an operation took when it was recorded.
    pub(crate) fn requests_per_op(&self) -> f64 {
        let total: f64 = self.ops.iter().map(|o| o.requests as f64).sum();
        total / self.ops.len().max(1) as f64
    }

    /// The largest payload an operation writes.
    pub(crate) fn max_write(&self) -> usize {
        self.ops
            .iter()
            .filter_map(|o| match &o.kind {
                PlannedKind::Scratch(k) => crate::engine::ops_payload(k),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }
}

/// The arrivals of a replay from one point of its log on, around its end if need be (a
/// warm-up replays what comes before the measured window: the log's end, when the window is
/// at its start).
pub(crate) struct Arrivals {
    plan: Arc<ReplayPlan>,
    from: Duration,
    next: usize,
    lap: u32,
}

impl Arrivals {
    /// From `at` on; with `before`, from that much before it.
    pub(crate) fn new(plan: Arc<ReplayPlan>, at: Duration, before: Duration) -> Self {
        let window = plan.window.as_nanos().max(1);
        let back = before.as_nanos() % window;
        let from = (at.as_nanos() % window + window - back) % window;
        let from = Duration::from_nanos(from as u64);
        Self {
            next: plan.ops.partition_point(|o| o.at < from),
            plan,
            from,
            lap: 0,
        }
    }

    /// The next operation and when it is due, before `horizon`.
    pub(crate) fn next(&mut self, horizon: Duration) -> Option<(Duration, usize)> {
        if self.plan.ops.is_empty() {
            return None;
        }
        if self.next >= self.plan.ops.len() {
            self.next = 0;
            self.lap += 1;
        }
        let due = self.plan.ops[self.next].at + self.plan.window * self.lap - self.from;
        if due >= horizon {
            return None;
        }
        self.next += 1;
        Some((due, self.next - 1))
    }
}

impl ReplaySpec {
    pub(crate) fn plan(&self) -> Option<&Arc<ReplayPlan>> {
        self.plan.0.as_ref()
    }
}

/// Make `p` replay the workload recorded in `file`: its first `duration` (the whole log up to
/// 60 s when none is asked for), with the concurrency the recording reached unless
/// `concurrency` was given.
pub(crate) fn apply(
    p: &mut Profile,
    file: &str,
    duration: Option<Duration>,
    concurrency_given: bool,
) -> Result<()> {
    let path = std::path::absolute(file).unwrap_or_else(|_| file.into());
    let log = read_log(&path)?;
    let complete = Duration::from_micros(log.complete_us);
    let window = match duration {
        Some(d) if d > complete => {
            return Err(bad(
                format!(
                    "the replay file `{file}` records {}, less than the {} asked for",
                    crate::util::fmt_ms(complete.as_secs_f64() * 1000.0),
                    crate::util::fmt_ms(d.as_secs_f64() * 1000.0)
                ),
                format!(
                    "pass a shorter -d, or none to replay what the file holds{}",
                    unfinished_note(&log)
                ),
            ));
        }
        Some(d) => d,
        None => complete.min(DEFAULT_WINDOW),
    };
    // Whole milliseconds: what a stored spec keeps of a duration.
    let window = Duration::from_millis(window.as_millis() as u64);
    let plan = ReplayPlan::new(&log, window);
    if plan.ops.is_empty() {
        return Err(bad(
            format!("the replay file `{file}` holds no operation to replay"),
            format!(
                "record the reads, writes and stats of a busier period{}",
                unfinished_note(&log)
            ),
        ));
    }
    let w = &mut p.workload;
    w.replay = Some(ReplaySpec {
        file: path.display().to_string(),
        fingerprint: fingerprint(&log),
        window: HumanDuration(window),
        at: HumanDuration(Duration::ZERO),
        plan: Loaded(None),
    });
    w.duration = HumanDuration(window);
    if !concurrency_given {
        // Room for a service slower than the one recorded: past it, operations queue.
        w.concurrency = (plan.peak_in_flight * 2).clamp(16, MAX_CONCURRENCY);
    }
    install(p, plan);
    Ok(())
}

/// Read the replay file of `p` again when its spec comes from a stored run. A file that is
/// gone, or holds another log, is an error.
pub(crate) fn load(p: &mut Profile) -> Result<()> {
    let Some(r) = p.workload.replay.as_ref().filter(|r| r.plan().is_none()) else {
        return Ok(());
    };
    let log = read_log(std::path::Path::new(&r.file))?;
    if fingerprint(&log) != r.fingerprint {
        return Err(bad(
            format!("the replay file `{}` changed since the run", r.file),
            "run the replay again with `oprobe run OPERATOR --replay FILE`, then prove that run",
        ));
    }
    let plan = ReplayPlan::new(&log, r.window.get());
    install(p, plan);
    Ok(())
}

fn install(p: &mut Profile, plan: ReplayPlan) {
    let w = &mut p.workload;
    let mut sizes = plan.sizes.to_vec();
    sizes.sort_unstable();
    w.rate = Some(
        plan.rate()
            .clamp(crate::config::MIN_RATE, crate::config::MAX_RATE),
    );
    w.mix = plan.mix();
    let ds = w.dataset.get_or_insert_with(DatasetSpec::default);
    ds.objects = sizes.len().max(1);
    ds.object_size = ByteSize(sizes.get(sizes.len() / 2).copied().unwrap_or(1));
    ds.size_dist = None;
    ds.sizes = (!sizes.is_empty()).then(|| plan.sizes.clone());
    if let Some(r) = &mut w.replay {
        r.plan = Loaded(Some(Arc::new(plan)));
    }
}

/// How a replay compares with its recording, over the same part of the log.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayCheck {
    /// The trace file replayed.
    pub file: String,
    /// The replay behaved as the recording did: `prove` can stand on it.
    pub matched: bool,
    /// Why it did not (empty when it did).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    pub recorded: ReplayNumbers,
    pub replayed: ReplayNumbers,
    /// Recorded operations that were not replayed (lists, copies, reads of missing objects).
    pub left_out_count: u64,
}

/// One side of a [`ReplayCheck`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayNumbers {
    pub ops_count: u64,
    pub requests_count: u64,
    pub p50_ms: f64,
    pub p99_ms: f64,
}

/// The ranks that hold quantile `q` of `n` samples 95 times in 100.
fn rank_band(n: usize, q: f64) -> (usize, usize) {
    let (n_f, sd) = (n as f64, (n as f64 * q * (1.0 - q)).sqrt());
    let lo = (n_f * q - 1.96 * sd).floor().max(0.0) as usize;
    let hi = (n_f * q + 1.96 * sd).ceil() as usize;
    (lo.min(n - 1), hi.min(n - 1))
}

/// Whether `a` and `b` are the same within [`TOLERANCE`], given the interval each may be in.
fn close(a: f64, band_a: (f64, f64), b: f64, band_b: (f64, f64)) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= (a.max(b) * TOLERANCE).max(TOLERANCE_MS);
    near(a, b) || (band_a.0 <= band_b.1 && band_b.0 <= band_a.1)
}

/// Compare the report `r` of a replay with the part of the log it replayed.
pub(crate) fn check(p: &Profile, r: &crate::model::Report) -> Option<ReplayCheck> {
    let spec = p.workload.replay.as_ref()?;
    let plan = spec.plan()?;
    let from = spec.at.get();
    let part = from..from + p.workload.duration.get();
    let ops: Vec<&PlannedOp> = plan.ops.iter().filter(|o| part.contains(&o.at)).collect();
    let mut left_out: BTreeMap<&str, u64> = BTreeMap::new();
    for (_, verb) in plan.left_out.iter().filter(|(at, _)| part.contains(at)) {
        *left_out.entry(verb).or_default() += 1;
    }
    let left_out_count: u64 = left_out.values().sum();
    let mut us: Vec<u64> = ops.iter().map(|o| o.latency_us).collect();
    let recorded = crate::analysis::stats::exact_quantiles(&mut us).unwrap_or_default();
    let s = &r.summary;
    let mut c = ReplayCheck {
        file: spec.file.clone(),
        recorded: ReplayNumbers {
            ops_count: ops.len() as u64,
            requests_count: ops.iter().map(|o| o.requests).sum(),
            p50_ms: recorded.p50,
            p99_ms: recorded.p99,
        },
        replayed: ReplayNumbers {
            ops_count: s.ops,
            requests_count: r.connections.requests,
            p50_ms: s.latency.p50,
            p99_ms: s.latency.p99,
        },
        left_out_count,
        ..Default::default()
    };
    let total = c.recorded.ops_count + left_out_count;
    if left_out_count as f64 > total as f64 * MAX_LEFT_OUT {
        let what: Vec<String> = left_out.iter().map(|(v, n)| format!("{n} {v}")).collect();
        c.reasons.push(format!(
            "{left_out_count} of {total} recorded operations are of a kind that is not replayed ({})",
            what.join(", ")
        ));
    }
    let apart = |a: u64, b: u64| (a as f64 - b as f64).abs() > a as f64 * TOLERANCE;
    if (s.ops as usize) < MIN_OPS || us.len() < MIN_OPS {
        c.reasons.push(format!(
            "{} operations are too few to compare a p99 (at least {MIN_OPS})",
            s.ops.min(us.len() as u64)
        ));
    } else {
        if apart(c.recorded.ops_count, s.ops) {
            c.reasons.push(format!(
                "{} operations replayed of {} recorded",
                s.ops, c.recorded.ops_count
            ));
        }
        if apart(c.recorded.requests_count, c.replayed.requests_count) {
            c.reasons.push(format!(
                "{} requests, {} when recorded: the operator's layers or options differ from the application's",
                c.replayed.requests_count, c.recorded.requests_count
            ));
        }
        for (name, q, recorded, replayed) in [
            ("p50", 0.5, c.recorded.p50_ms, c.replayed.p50_ms),
            ("p99", 0.99, c.recorded.p99_ms, c.replayed.p99_ms),
        ] {
            let (lo, hi) = rank_band(us.len(), q);
            let band_a = (us[lo] as f64 / 1000.0, us[hi] as f64 / 1000.0);
            let n = r.latency_histogram.total() as usize;
            let (lo, hi) = rank_band(n.max(1), q);
            let at = |rank: usize| {
                r.latency_histogram
                    .quantile_ms((rank as f64 + 0.5) / n.max(1) as f64)
            };
            // The histogram's bins are 12 % wide: only how far apart its ranks are is used.
            let spread = match (at(lo), at(hi)) {
                (Some(lo), Some(hi)) if lo > 0.0 => (hi / lo).sqrt(),
                _ => 1.0,
            };
            if !close(
                recorded,
                band_a,
                replayed,
                (replayed / spread, replayed * spread),
            ) {
                c.reasons.push(format!(
                    "{name} {}, {} when recorded",
                    crate::util::fmt_ms(replayed),
                    crate::util::fmt_ms(recorded)
                ));
            }
        }
    }
    c.matched = c.reasons.is_empty();
    Some(c)
}

impl ReplayCheck {
    /// The one line a profile shows.
    pub(crate) fn line(&self) -> String {
        if self.matched {
            format!(
                "matches the recording: {} operations, p50 {} ({} recorded), p99 {} ({} recorded)",
                self.replayed.ops_count,
                crate::util::fmt_ms(self.replayed.p50_ms),
                crate::util::fmt_ms(self.recorded.p50_ms),
                crate::util::fmt_ms(self.replayed.p99_ms),
                crate::util::fmt_ms(self.recorded.p99_ms),
            )
        } else {
            format!("does not match the recording: {}", self.reasons.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(t_ms: u64, verb: &str, key: u32, bytes: u64) -> WorkloadOp {
        WorkloadOp {
            t_us: t_ms * 1000,
            verb: verb.into(),
            key,
            bytes,
            latency_us: 10_000,
            requests_count: 1,
            error: None,
            ranges: Vec::new(),
            truncated: false,
        }
    }

    fn log(ops: Vec<WorkloadOp>, complete_ms: u64) -> WorkloadLog {
        WorkloadLog {
            complete_us: complete_ms * 1000,
            unfinished_count: 0,
            ops,
        }
    }

    /// The objects are as large as what was read of them, a tail read is a tail read, and
    /// what cannot be replayed is counted.
    #[test]
    fn a_plan_reads_what_was_read() {
        let ranged = |ranges: Vec<(Option<u64>, Option<u64>)>| WorkloadOp {
            ranges,
            ..op(2, "read.range", 7, 600)
        };
        let missing = WorkloadOp {
            error: Some("not_found".into()),
            ..op(5, "stat", 9, 0)
        };
        let l = log(
            vec![
                op(1, "read.full", 3, 1000),
                ranged(vec![(Some(100), Some(50)), (Some(9000), Some(1000))]),
                ranged(vec![(None, Some(64))]),
                op(4, "list", 4, 0),
                missing,
                op(6, "write", 3, 2000),
                op(99, "stat", 3, 0),
            ],
            100,
        );
        let p = ReplayPlan::new(&l, Duration::from_millis(50));
        assert_eq!(
            *p.sizes,
            [2000, 10_000],
            "object 3 grew to 2000 when it was written"
        );
        let kinds: Vec<&PlannedKind> = p.ops.iter().map(|o| &o.kind).collect();
        assert_eq!(
            kinds[1],
            &PlannedKind::Read {
                object: 1,
                ranges: Box::new([100..150, 9000..10_000])
            }
        );
        assert_eq!(
            kinds[2],
            &PlannedKind::Read {
                object: 1,
                ranges: std::iter::once(10_000 - 64..10_000).collect()
            }
        );
        assert_eq!(p.ops.len(), 4, "the last one starts past the window");
        assert_eq!(p.left_out.len(), 2);
        assert_eq!(p.max_write(), 2000);
        assert_eq!(p.peak_in_flight, 7 - 1);
    }

    /// #73 review: an object read only to its end was as long as where the read started, and the
    /// read was left out.
    #[test]
    fn a_read_to_the_end_says_how_long_the_object_was() {
        let read = |key, bytes, ranges: Vec<RangeAsked>| WorkloadOp {
            ranges,
            ..op(1, "read.range", key, bytes)
        };
        let l = log(
            vec![
                read(0, 400, vec![(Some(100), None)]),
                // The same range read twice: its bytes count twice, its length does not.
                read(1, 100, vec![(Some(100), Some(50))]),
                read(2, 0, vec![(Some(100), None)]),
            ],
            100,
        );
        let p = ReplayPlan::new(&l, Duration::from_millis(50));
        assert_eq!(*p.sizes, [500, 150, 100]);
        let ranges: Vec<_> = p.ops.iter().map(|o| o.kind.clone()).collect();
        let want = |object, ranges: Vec<Range<u64>>| PlannedKind::Read {
            object,
            ranges: ranges.into(),
        };
        let to_end = std::iter::once(100..500).collect();
        assert_eq!(
            ranges,
            [
                want(0, to_end),
                want(1, std::iter::once(100..150).collect())
            ]
        );
        assert_eq!(p.left_out.len(), 1, "a read that returned nothing");
    }

    /// The measured window replays the log from where it starts; the warm-up what comes
    /// before it, around the log's end.
    #[test]
    fn arrivals_come_when_the_log_says() {
        let plan = Arc::new(ReplayPlan::new(
            &log((0..10).map(|i| op(i * 10, "stat", 0, 0)).collect(), 100),
            Duration::from_millis(100),
        ));
        let ms = Duration::from_millis;
        let all = |at, before, horizon| {
            let mut a = Arrivals::new(plan.clone(), ms(at), ms(before));
            std::iter::from_fn(|| a.next(ms(horizon)))
                .map(|(d, i)| (d.as_millis() as u64, i))
                .collect::<Vec<_>>()
        };
        assert_eq!(all(0, 0, 30), [(0, 0), (10, 1), (20, 2)]);
        assert_eq!(all(35, 0, 30), [(5, 4), (15, 5), (25, 6)]);
        assert_eq!(all(0, 20, 20), [(0, 8), (10, 9)]);
        // A warm-up longer than the log goes round it.
        let long = all(0, 250, 250);
        assert_eq!(long.len(), 25);
        assert_eq!((long[0], long[24]), ((0, 5), (240, 9)));
    }

    /// Differences of 10 % count when the samples are enough to see them.
    #[test]
    fn quantiles_are_close_or_not() {
        assert!(close(100.0, (100.0, 100.0), 109.0, (109.0, 109.0)));
        assert!(!close(100.0, (99.0, 101.0), 120.0, (118.0, 122.0)));
        assert!(close(100.0, (90.0, 119.0), 120.0, (118.0, 130.0)));
        assert!(close(0.4, (0.4, 0.4), 1.2, (1.2, 1.2)), "a timer's worth");
        assert_eq!(rank_band(1000, 0.5), (469, 531));
        assert_eq!(rank_band(100, 0.99), (97, 99));
    }

    #[test]
    fn a_corrupt_log_is_refused() {
        let ok = log(vec![op(1, "stat", 0, 0), op(2, "stat", 0, 0)], 10);
        assert_eq!(validate(&ok), Ok(()));
        for bad in [
            log(vec![op(2, "stat", 0, 0), op(1, "stat", 0, 0)], 10),
            log(vec![op(1, "read.full", 0, u64::MAX)], 10),
            log(
                vec![WorkloadOp {
                    ranges: vec![(Some(u64::MAX), Some(5))],
                    ..op(1, "read.range", 0, 5)
                }],
                10,
            ),
            log(Vec::new(), u64::MAX / 1000),
        ] {
            assert!(validate(&bad).is_err(), "{bad:?}");
        }
    }
}
