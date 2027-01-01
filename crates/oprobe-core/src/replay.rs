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

/// Said of a trace whose application did not declare its operator.
pub(crate) const UNDECLARED: &str = "the application did not say how its operator is built: remedies are shown against OpenDAL's defaults, not against its own layers and options (say so with oprobe-trace's `Config::declare`)";

/// Said of the paths of a declaration that oprobe cannot use.
pub(crate) fn unused_declaration(paths: &[String]) -> String {
    format!(
        "the application declares settings oprobe cannot use, which are left out: {}",
        paths.join(", ")
    )
}

/// Why a replay cannot match a recording whose retries are operations of their own.
const UNLINKED: &str = "the recording has each attempt of a retried operation as one of its own, so a replay retries what was retried already: record with `oprobe_trace::register`, or give the RetryLayer `Handle::retry_notify`";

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
/// Fewer units of work than this say too little of how long one takes on average.
pub(crate) const MIN_UNITS: usize = 10;
/// The fewest a trial takes, when the log holds them.
const MIN_TRIAL_UNITS: f64 = 15.0;
/// How well a trial tells that average: its standard error, as a share of it …
const UNIT_MEAN_ERROR: f64 = 0.1;
/// … and the most units it takes for it.
const MAX_TRIAL_UNITS: f64 = 200.0;
/// The least share of the operations' time in units of work, for the units to stand for the
/// whole (as when two traces are compared).
const MIN_IN_UNITS: f64 = 0.8;

/// The most pages of one listing replayed.
const MAX_PAGES: u64 = 10_000;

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
    /// The operator is a URL and the application did not declare how its own is built: the
    /// replay ran OpenDAL's defaults.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undeclared: bool,
    /// The OpenDAL minor of the application that recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opendal: Option<String>,
    /// Where in it the measured window starts (a prove's pairs each replay their own part).
    #[serde(default, skip_serializing_if = "HumanDuration::is_zero")]
    pub at: HumanDuration,
    /// The run is a part of a proof, whose operator may be a changed one: that it does less than
    /// the recording is what the change is for.
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) in_proof: bool,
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
    /// The units of the application's work, in order of their start.
    pub units: Vec<PlannedUnit>,
    /// What starts when the log says: the units, and the operations in none.
    arrivals: Vec<(Duration, Arrival)>,
    /// The application started a unit when another was done ([`follows`]): what each arrival
    /// waits for. Empty when units came at times of their own.
    after: Vec<After>,
    /// The size of each dataset object.
    pub sizes: Arc<[u64]>,
    /// The length of the replayed part.
    pub window: Duration,
    /// The start times and verbs of the operations that cannot be replayed.
    left_out: Vec<(Duration, String)>,
    /// The most operations in flight at once in the recording.
    pub peak_in_flight: usize,
    /// Operations failed in it, and nothing linked their retries to them.
    unlinked: bool,
}

/// What an arrival waits for in a replay whose units follow one another. At their recorded
/// times, a faster operator would leave the application idle between its units, and a service
/// at its limit less to do than the application gives it: 17.0 proved -53 % on a rate limit
/// that gave DataFusion -27 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    /// A unit: `gap` after no more than `running` units are left in progress.
    Units { running: usize, gap: Duration },
    /// An operation in no unit: this long after the arrival before it.
    Previous(Duration),
}

/// How close to the end of a unit the next one starts, as a share of the mean time between two
/// starts, when one waits for the other; and how many of them have to.
const FOLLOWS_WITHIN: f64 = 0.10;
const FOLLOWS_SHARE: f64 = 0.90;

/// Whether the units (start and length, µs, in order of their start) follow one another: for
/// each, how many were in progress when it started, and how long after the last end that was.
/// Units that come by a clock, or from many clients, start at any moment between two ends: a
/// tenth of them within [`FOLLOWS_WITHIN`]. An application that pauses between its units is
/// told by the pauses being steadier than the time from start to start.
pub(crate) fn follows(units: &[(u64, u64)]) -> Option<Vec<(usize, u64)>> {
    if units.len() < MIN_UNITS {
        return None;
    }
    let mut ends: Vec<u64> = units.iter().map(|(at, us)| at + us).collect();
    ends.sort_unstable();
    let mut out = Vec::with_capacity(units.len());
    let (mut gaps, mut apart) = (Vec::new(), Vec::new());
    for (i, (at, _)) in units.iter().enumerate() {
        let ended = ends.partition_point(|e| e <= at).min(i);
        let gap = if ended == 0 { 0 } else { at - ends[ended - 1] };
        out.push((i - ended, gap));
        if ended > 0 {
            gaps.push(gap);
            apart.push(at - units[i - 1].0);
        }
    }
    if gaps.len() < MIN_UNITS / 2 {
        return None;
    }
    let ((_, gap_spread), (mean, spread)) = (mean_and_spread(&gaps), mean_and_spread(&apart));
    let near = gaps.iter().filter(|g| **g as f64 <= mean * FOLLOWS_WITHIN);
    let at_once = near.count() as f64 >= gaps.len() as f64 * FOLLOWS_SHARE;
    let mean_gap = gaps.iter().sum::<u64>() as f64 / gaps.len() as f64;
    let after_a_pause = gap_spread * mean_gap < 0.25 * spread * mean;
    (at_once || after_a_pause).then_some(out)
}

/// What a replay starts at a recorded time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// `ops[i]`.
    Op(usize),
    /// `units[i]`.
    Unit(usize),
}

/// One unit of the application's work ([`crate::trace::WorkloadUnit`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlannedUnit {
    pub at: Duration,
    pub label: Arc<str>,
    latency_us: u64,
    /// In order of their start (so `after` never falls).
    pub steps: Vec<PlannedStep>,
    /// From its last operation's end to its own.
    pub tail: Duration,
}

/// One operation of a unit: it starts `gap` after the `after`th of the unit's operations to
/// end has ended (0: after the unit's start). Counting ends, not naming one, replays a step
/// after a step, a join of several, and a pool that starts one whenever another ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlannedStep {
    pub op: usize,
    pub after: usize,
    pub gap: Duration,
}

impl PlannedUnit {
    /// The unit that ran from `at_us` for `latency_us` and did `ops` (`(index, start, end)`,
    /// µs).
    fn new(at_us: u64, latency_us: u64, label: Arc<str>, mut ops: Vec<(usize, u64, u64)>) -> Self {
        ops.sort_by_key(|o| (o.1, o.0));
        let mut ends: Vec<u64> = ops.iter().map(|o| o.2).collect();
        ends.sort_unstable();
        let steps = ops
            .iter()
            .map(|&(op, start, _)| {
                // An operation cannot have waited for one of no length that starts with it.
                let after = ends
                    .partition_point(|e| *e <= start)
                    .min(ops.partition_point(|o| o.1 < start));
                let since = if after == 0 { at_us } else { ends[after - 1] };
                PlannedStep {
                    op,
                    after,
                    gap: Duration::from_micros(start.saturating_sub(since)),
                }
            })
            .collect();
        let last = ends.last().copied().unwrap_or(at_us);
        Self {
            at: Duration::from_micros(at_us),
            label,
            latency_us,
            steps,
            tail: Duration::from_micros((at_us + latency_us).saturating_sub(last)),
        }
    }
}

/// One operation to replay.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlannedOp {
    pub at: Duration,
    pub kind: PlannedKind,
    /// The unit it is part of.
    unit: Option<usize>,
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
    /// Pages of a listing, one after another: a page is a request, whatever is in it.
    List {
        pages: u32,
    },
    /// Ask for an object that is not there, as an application does to know whether it is.
    Missing {
        read: bool,
    },
    /// A write, a copy or a delete: any key does.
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
            Self::Missing { read: true } => OpKind::Read { size: None },
            Self::Stat { .. } | Self::Missing { read: false } => OpKind::Stat,
            Self::List { .. } => OpKind::List { recursive: false },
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

/// What a replay takes from a trace file.
struct Recorded {
    log: WorkloadLog,
    service: Option<crate::trace::ServiceRecord>,
    /// Retries were not linked to their operation (no `RetryNotify`).
    unlinked: bool,
    /// The requests one read had in flight at once ([`read_concurrency`]).
    read_concurrent: Option<usize>,
}

/// The ranges of a read of an object from its start to its end, however long that is.
pub(crate) fn whole() -> Vec<Range<u64>> {
    std::iter::once(0..u64::MAX).collect()
}

/// How many requests the recorded reads had in flight at once, each of its own, when they did:
/// the application's `.concurrent(n)`, which it need not have declared. 18.4 replayed a Parquet
/// scan that fetched its columns eight at a time one after another, and took half as long again.
fn read_concurrency(rows: &crate::trace::TraceRows) -> Option<usize> {
    let mut of: std::collections::HashMap<u64, Vec<(i64, i64)>> = (rows.ops.iter())
        .filter(|o| o.ok && o.requests > 1 && o.attempts <= 1 && o.verb.starts_with("read"))
        .map(|o| (o.op_id, Vec::new()))
        .collect();
    for r in &rows.reqs {
        if let Some(v) = of.get_mut(&r.op_id) {
            v.push((r.t_us, r.t_us + r.total_us as i64));
        }
    }
    let mut most: Vec<usize> = (of.into_values())
        .filter(|v| v.len() > 1)
        .map(|v| {
            (v.iter())
                .map(|(at, _)| v.iter().filter(|(a, b)| a <= at && at < b).count())
                .max()
                .unwrap_or(1)
        })
        .collect();
    if most.len() < 5 {
        return None;
    }
    // A read of few ranges has as few at once: the limit shows in those of many. Not the very
    // most, which a request sent twice (a tail cut) makes one more.
    most.sort_unstable();
    Some(most[(most.len() - 1) * 9 / 10]).filter(|n| *n > 1)
}

impl Recorded {
    fn plan(&self, window: Duration) -> ReplayPlan {
        let mut plan = ReplayPlan::new(&self.log, window);
        plan.unlinked = self.unlinked && self.log.ops.iter().any(|o| o.error.is_some());
        plan
    }
}

/// The recorded workload of trace file `path`, and the service it names.
fn read_log(path: &std::path::Path) -> Result<Recorded> {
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
    let mut file =
        crate::trace::TraceFile::from_slice(&bytes, &shown.to_string()).map_err(|e| {
            bad(
                format!("cannot read trace file `{shown}`: {e}"),
                "save the profile again with oprobe-trace's `Handle::save`",
            )
        })?;
    let read_concurrent = read_concurrency(&file.take_rows());
    let service = file.service;
    let linking = file.snapshot.resilience.retry_linking;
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
    Ok(Recorded {
        log,
        service,
        unlinked: linking == crate::trace::RetryLinking::Unlinked,
        read_concurrent,
    })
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
        if o.unit.is_some_and(|u| u as usize >= log.units.len()) {
            return Err(format!("workload.ops[{i}].unit names no unit"));
        }
    }
    for (i, u) in log.units.iter().enumerate() {
        if u.t_us > MAX_US || u.latency_us > MAX_US {
            return Err(format!("workload.units[{i}]: a time is out of range"));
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

/// What a log's read asked for, of its object: none for anything else, and for a read whose
/// ranges were not all kept.
fn asked(o: &WorkloadOp) -> Option<Vec<Range<u64>>> {
    if o.error.is_some() || o.truncated || !o.verb.starts_with("read") {
        return None;
    }
    if o.verb == "read.full" {
        return Some(whole());
    }
    (o.ranges.iter())
        .map(|r| match *r {
            (Some(at), n) => Some(at..n.map_or(u64::MAX, |n| at.saturating_add(n))),
            // From the end, of an object whose size the log does not say.
            (None, _) => None,
        })
        .collect::<Option<Vec<_>>>()
        .filter(|v| !v.is_empty())
}

/// The reads of a recorded log, in order, by what they asked for.
pub(crate) fn reads_of(log: &WorkloadLog) -> Vec<Asked> {
    (log.ops.iter())
        .filter(|o| o.error.is_none() && o.verb.starts_with("read") && o.bytes > 0)
        .map(|o| Asked {
            object: o.key as usize,
            ranges: asked(o).unwrap_or_default(),
            bytes: o.bytes,
            requests: o.requests_count,
        })
        .collect()
}

/// One read: the object, the ranges of it (none: not known), and what it took.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    pub object: usize,
    pub ranges: Vec<Range<u64>>,
    pub bytes: u64,
    pub requests: u64,
}

impl ReplayPlan {
    /// The reads of the plan, in order, by what they ask for.
    pub(crate) fn reads(&self) -> Vec<Asked> {
        (self.ops.iter())
            .filter_map(|o| match &o.kind {
                PlannedKind::Read { object, ranges } => Some(Asked {
                    object: *object,
                    ranges: if ranges.is_empty() {
                        whole()
                    } else {
                        ranges.to_vec()
                    },
                    bytes: o.kind.bytes(&self.sizes),
                    requests: o.requests,
                }),
                _ => None,
            })
            .collect()
    }

    /// The part of `log` that starts in its first `window`.
    fn new(log: &WorkloadLog, window: Duration) -> Self {
        let end_us = window.as_micros() as u64;
        // A unit that starts in the window is replayed whole.
        let used: Vec<&WorkloadOp> = log
            .ops
            .iter()
            .filter(|o| match o.unit {
                Some(u) => log.units[u as usize].t_us < end_us,
                None => o.t_us < end_us,
            })
            .collect();
        let mut of_unit: BTreeMap<usize, Vec<(usize, u64, u64)>> = BTreeMap::new();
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
                _ if o.truncated => None,
                "stat" if missing => Some(PlannedKind::Missing { read: false }),
                "read.full" | "read.range" if missing => Some(PlannedKind::Missing { read: true }),
                _ if missing => None,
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
                "copy" => Some(PlannedKind::Scratch(OpKind::Copy)),
                // An object of no bytes, where directories are objects.
                "create_dir" => Some(PlannedKind::Scratch(OpKind::Write { size: ByteSize(0) })),
                "list" if o.requests_count > 0 => Some(PlannedKind::List {
                    pages: o.requests_count.min(MAX_PAGES) as u32,
                }),
                _ => None,
            };
            match kind {
                Some(kind) => {
                    let unit = o.unit.map(|u| u as usize);
                    if let Some(u) = unit {
                        let step = (ops.len(), o.t_us, o.t_us.saturating_add(o.latency_us));
                        of_unit.entry(u).or_default().push(step);
                    }
                    ops.push(PlannedOp {
                        at,
                        kind,
                        unit,
                        latency_us: o.latency_us,
                        requests: o.requests_count,
                    });
                }
                None => left_out.push((at, o.verb.clone())),
            }
        }
        let mut labels: HashMap<&str, Arc<str>> = HashMap::new();
        // Units keep the numbers of those that did something the replay can do.
        let mut number: HashMap<usize, usize> = HashMap::new();
        let mut units: Vec<PlannedUnit> = Vec::with_capacity(of_unit.len());
        for (u, steps) in of_unit {
            let w = &log.units[u];
            let label = labels
                .entry(&w.label)
                .or_insert_with(|| w.label.as_str().into())
                .clone();
            number.insert(u, units.len());
            units.push(PlannedUnit::new(w.t_us, w.latency_us, label, steps));
        }
        for o in &mut ops {
            o.unit = o.unit.and_then(|u| number.get(&u).copied());
        }
        let mut arrivals: Vec<(Duration, Arrival)> = ops
            .iter()
            .enumerate()
            .filter(|(_, o)| o.unit.is_none())
            .map(|(i, o)| (o.at, Arrival::Op(i)))
            .chain(
                units
                    .iter()
                    .enumerate()
                    .map(|(i, u)| (u.at, Arrival::Unit(i))),
            )
            .collect();
        arrivals.sort_by_key(|(at, _)| *at);
        let spans: Vec<(u64, u64)> = (units.iter())
            .map(|u| (u.at.as_micros() as u64, u.latency_us))
            .collect();
        let after = follows(&spans).map_or_else(Vec::new, |f| {
            let mut last = Duration::ZERO;
            (arrivals.iter())
                .map(|(at, a)| {
                    let since = at.saturating_sub(std::mem::replace(&mut last, *at));
                    match a {
                        Arrival::Unit(i) => After::Units {
                            running: f[*i].0,
                            gap: Duration::from_micros(f[*i].1),
                        },
                        Arrival::Op(_) => After::Previous(since),
                    }
                })
                .collect()
        });
        let of_ops = peak(used.iter().map(|o| (o.t_us, o.latency_us)));
        let of_arrivals = peak(arrivals.iter().map(|(at, a)| {
            let us = match a {
                Arrival::Op(i) => ops[*i].latency_us,
                Arrival::Unit(i) => units[*i].latency_us,
            };
            (at.as_micros() as u64, us)
        }));
        Self {
            ops,
            units,
            arrivals,
            after,
            sizes: sizes.into(),
            window,
            left_out,
            peak_in_flight: of_ops.max(of_arrivals),
            unlinked: false,
        }
    }

    /// Its units follow one another, and so do the replay's.
    pub(crate) fn follows(&self) -> bool {
        !self.after.is_empty()
    }

    /// How long past the window's end a trial waits for the units that run on.
    pub(crate) fn unit_grace(&self) -> Duration {
        let mut us: Vec<u64> = self.units.iter().map(|u| u.latency_us).collect();
        let p99 = crate::analysis::stats::exact_quantiles(&mut us).unwrap_or_default();
        Duration::from_secs_f64((p99.p99 * 3.0 / 1000.0).clamp(1.0, 30.0))
    }

    /// The rate of the units, when their durations are what the replay is judged by: there are
    /// enough of them, and what runs outside them, which they would not show, is little.
    pub(crate) fn judged_unit_rate(&self) -> Option<f64> {
        let spent = |in_unit: bool| -> f64 {
            let ops = self.ops.iter().filter(|o| !in_unit || o.unit.is_some());
            ops.map(|o| o.latency_us as f64).sum()
        };
        (self.units.len() >= MIN_UNITS && spent(true) >= MIN_IN_UNITS * spent(false))
            .then(|| self.units.len() as f64 / self.window.as_secs_f64().max(1e-6))
    }

    /// How many units tell their mean to [`UNIT_MEAN_ERROR`], by how much they differ: those a
    /// trial should hold.
    pub(crate) fn units_to_judge(&self) -> f64 {
        let units: Vec<(&str, u64)> = (self.units.iter())
            .map(|u| (&*u.label, u.latency_us))
            .collect();
        let (_, spread) = mean_and_spread_by_label(&units);
        (spread / UNIT_MEAN_ERROR)
            .powi(2)
            .clamp(MIN_TRIAL_UNITS, MAX_TRIAL_UNITS)
    }

    /// Why the units the application labels are not what a proof is judged on: too few.
    pub(crate) fn too_few_units(&self) -> Option<String> {
        let n = self.units.len();
        (n > 0 && n < MIN_UNITS).then(|| {
            format!(
                "the recording holds {n} units of work: it takes at least {MIN_UNITS} to be judged on how long one takes, so this is judged on the operations; record for {} to have them",
                crate::util::HumanDuration(Duration::from_secs(
                    (self.window.as_secs_f64() * MIN_UNITS as f64 / n as f64 * 1.2).ceil() as u64
                ))
            )
        })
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

/// The most of `spans` (start and length, µs) that ran at once.
fn peak(spans: impl Iterator<Item = (u64, u64)>) -> usize {
    let mut edges: Vec<(u64, i32)> = spans
        .flat_map(|(at, us)| [(at, 1), (at + us.max(1), -1)])
        .collect();
    // One that ends when another starts is not in flight with it.
    edges.sort_unstable();
    let mut in_flight = 0i32;
    let running = edges.iter().map(|(_, d)| {
        in_flight += d;
        in_flight
    });
    running.max().unwrap_or(0).max(0) as usize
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
            next: plan.arrivals.partition_point(|(at, _)| *at < from),
            plan,
            from,
            lap: 0,
        }
    }

    /// The operations of unit `u`.
    pub(crate) fn unit_ops(&self, u: usize) -> u64 {
        self.plan.units[u].steps.len() as u64
    }

    /// What the last arrival [`Self::next`] returned waits for, when units follow one another.
    pub(crate) fn after(&self) -> Option<After> {
        self.plan.after.get(self.next.checked_sub(1)?).copied()
    }

    /// The next arrival and when it is due, before `horizon`.
    pub(crate) fn next(&mut self, horizon: Duration) -> Option<(Duration, Arrival)> {
        if self.plan.arrivals.is_empty() {
            return None;
        }
        if self.next >= self.plan.arrivals.len() {
            self.next = 0;
            self.lap += 1;
        }
        let (at, arrival) = self.plan.arrivals[self.next];
        let due = at + self.plan.window * self.lap - self.from;
        if due >= horizon {
            return None;
        }
        self.next += 1;
        Some((due, arrival))
    }
}

impl ReplaySpec {
    pub(crate) fn plan(&self) -> Option<&Arc<ReplayPlan>> {
        self.plan.0.as_ref()
    }
}

/// Make `p` replay the workload recorded in `file`: its first `duration` (the whole log up to
/// 60 s when none is asked for), with the concurrency the recording reached unless
/// `concurrency` was given. With `from_url`, `p`'s operator is a URL's: it takes the layers
/// and options the application declared, beneath `sets`.
pub(crate) fn apply(
    p: &mut Profile,
    file: &str,
    duration: Option<Duration>,
    concurrency_given: bool,
    from_url: bool,
    sets: &[(String, String)],
) -> Result<()> {
    let path = std::path::absolute(file).unwrap_or_else(|_| file.into());
    let recorded = read_log(&path)?;
    let log = &recorded.log;
    let mut undeclared = false;
    if let Some(s) = recorded.service.as_ref().filter(|_| from_url) {
        let mut operator = p.operator.clone();
        let declared = operator.apply_declared(s);
        undeclared = declared.is_none()
            && !sets.iter().any(|(k, _)| {
                ["layers.", "read.", "write."]
                    .iter()
                    .any(|t| k.starts_with(t))
            });
        if let Some(n) = recorded.read_concurrent
            && operator.read.concurrent.is_none()
        {
            operator.read.concurrent = Some(n);
        }
        operator.apply_edits(sets)?;
        p.operator = operator;
    }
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
                    unfinished_note(log)
                ),
            ));
        }
        Some(d) => d,
        None => complete.min(DEFAULT_WINDOW),
    };
    // Whole milliseconds: what a stored spec keeps of a duration.
    let window = Duration::from_millis(window.as_millis() as u64);
    let plan = recorded.plan(window);
    if plan.ops.is_empty() {
        return Err(bad(
            format!("the replay file `{file}` holds no operation to replay"),
            format!(
                "record the reads, writes and stats of a busier period{}",
                unfinished_note(log)
            ),
        ));
    }
    let w = &mut p.workload;
    w.replay = Some(ReplaySpec {
        file: path.display().to_string(),
        fingerprint: fingerprint(log),
        window: HumanDuration(window),
        undeclared,
        opendal: recorded.service.as_ref().and_then(|s| s.opendal.clone()),
        in_proof: false,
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
    let recorded = read_log(std::path::Path::new(&r.file))?;
    if fingerprint(&recorded.log) != r.fingerprint {
        return Err(bad(
            format!("the replay file `{}` changed since the run", r.file),
            "run the replay again with `oprobe run OPERATOR --replay FILE`, then prove that run",
        ));
    }
    let plan = recorded.plan(r.window.get());
    install(p, plan);
    Ok(())
}

/// Make `p` replay `log`, which is in no file.
#[cfg(test)]
pub(crate) fn apply_log(p: &mut Profile, log: &WorkloadLog, window: Duration) {
    p.workload.replay = Some(ReplaySpec {
        file: String::new(),
        fingerprint: fingerprint(log),
        window: HumanDuration(window),
        undeclared: false,
        opendal: None,
        in_proof: false,
        at: HumanDuration(Duration::ZERO),
        plan: Loaded(None),
    });
    install(p, ReplayPlan::new(log, window));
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
    /// The replay did the recorded work: `prove` can stand on it.
    pub matched: bool,
    /// Why it did not (empty when it did).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// What was otherwise than when recorded, though it did the recorded work: how long that
    /// took. What is found and proved on it is then this environment's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub differs: Vec<String>,
    pub recorded: ReplayNumbers,
    pub replayed: ReplayNumbers,
    /// The units of the application's work (each call of `oprobe_trace::label`), when enough
    /// were recorded: their durations are then what the replay is judged by, and `prove` too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<ReplayedUnits>,
    /// Recorded operations that were not replayed (renames, listings no request answered, reads of too many
    /// ranges).
    pub left_out_count: u64,
    /// The application started a unit of work when another was done, and so did the replay (and
    /// a proof on it): a faster operator gets more to do. Otherwise everything starts when it
    /// was recorded to.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub units_follow: bool,
}

/// One side of a [`ReplayCheck`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayNumbers {
    pub ops_count: u64,
    pub requests_count: u64,
    pub p50_ms: f64,
    pub p99_ms: f64,
}

/// The units of a [`ReplayCheck`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayedUnits {
    pub recorded: UnitNumbers,
    pub replayed: UnitNumbers,
}

/// How long the units of one side took.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UnitNumbers {
    pub units_count: u64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    /// How long one took on average, and the standard error of that mean as a share of it.
    #[serde(default)]
    pub mean_ms: f64,
    #[serde(default)]
    pub mean_error_ratio: f64,
    /// How far apart the latencies at the ends of the p99's 95 % rank interval are, as their
    /// log-ratio's standard deviation.
    pub p99_spread_ratio: f64,
}

impl UnitNumbers {
    /// Of each unit's label and length, µs.
    fn of(units: &[(&str, u64)]) -> Self {
        let (mean, spread) = mean_and_spread_by_label(units);
        let mut us: Vec<u64> = units.iter().map(|u| u.1).collect();
        let q = crate::analysis::stats::exact_quantiles(&mut us).unwrap_or_default();
        let ms = |rank: u64| us[(rank.max(1) as usize - 1).min(us.len() - 1)] as f64 / 1000.0;
        Self {
            units_count: us.len() as u64,
            p50_ms: q.p50,
            p99_ms: q.p99,
            mean_ms: mean / 1000.0,
            mean_error_ratio: if us.is_empty() {
                0.0
            } else {
                spread / (us.len() as f64).sqrt()
            },
            p99_spread_ratio: crate::analysis::verdict::p99_rank_band(us.len() as u64)
                .map_or(0.0, |(lo, hi)| {
                    crate::analysis::verdict::p99_spread(ms(lo), ms(hi))
                }),
        }
    }
}

/// The mean of the units (label and length), and their standard deviation as a share of it,
/// each from its label's mean. A trial runs the same units as the other of its pair: that a
/// report takes longer than a lookup is no doubt about either (17.0 took it for one, and a
/// proof whose trials agreed within 0.1 % ran five pairs). Labels of one unit each say
/// nothing of that: the spread is then that of all.
fn mean_and_spread_by_label(units: &[(&str, u64)]) -> (f64, f64) {
    let us: Vec<u64> = units.iter().map(|u| u.1).collect();
    let (mean, all) = mean_and_spread(&us);
    let mut by: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for (label, us) in units {
        by.entry(label).or_default().push(*us);
    }
    let within = us.len() - by.len();
    if within * 2 < us.len() || mean <= 0.0 {
        return (mean, all);
    }
    let squares = by.values().map(|us| {
        let (mean, spread) = mean_and_spread(us);
        (mean * spread).powi(2) * (us.len() - 1) as f64
    });
    let sd = (squares.sum::<f64>() / within as f64).sqrt();
    (mean, sd / mean)
}

/// The mean of `us`, and their standard deviation as a share of it.
fn mean_and_spread(us: &[u64]) -> (f64, f64) {
    let n = us.len() as f64;
    let mean = us.iter().map(|u| *u as f64).sum::<f64>() / n.max(1.0);
    let var = us.iter().map(|u| (*u as f64 - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
    (mean, if mean > 0.0 { var.sqrt() / mean } else { 0.0 })
}

/// The ranks that hold quantile `q` of `n` samples 95 times in 100. No upper one when it is
/// past the slowest sample: the p99 of 75 queries may be slower than any of them was.
fn rank_band(n: usize, q: f64) -> (usize, Option<usize>) {
    let (n_f, sd) = (n as f64, (n as f64 * q * (1.0 - q)).sqrt());
    let lo = (n_f * q - 1.96 * sd).floor().max(0.0) as usize;
    let hi = (n_f * q + 1.96 * sd).ceil() as usize;
    (lo.min(n - 1), (hi < n).then_some(hi))
}

/// Whether `a` and `b` are the same within [`TOLERANCE`], given the interval each may be in.
fn close(a: f64, band_a: (f64, f64), b: f64, band_b: (f64, f64)) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= (a.max(b) * TOLERANCE).max(TOLERANCE_MS);
    near(a, b) || (band_a.0 <= band_b.1 && band_b.0 <= band_a.1)
}

/// What the units of a replay do not have in common with the recorded ones: their p50, their
/// p99 as far as so many show one, and the mean, which a proof on them is judged by. `a` and
/// `b` are their labels and durations.
fn units_apart(u: &ReplayedUnits, a: &[(&str, u64)], b: &[(&str, u64)]) -> Vec<String> {
    let sorted = |units: &[(&str, u64)]| {
        let mut us: Vec<u64> = units.iter().map(|u| u.1).collect();
        us.sort_unstable();
        us
    };
    let (a, b) = (&sorted(a), &sorted(b));
    let mut out = Vec::new();
    for (name, q, recorded, replayed) in [
        ("p50", 0.5, u.recorded.p50_ms, u.replayed.p50_ms),
        ("p99", 0.99, u.recorded.p99_ms, u.replayed.p99_ms),
    ] {
        let band = |us: &[u64]| {
            let (lo, hi) = rank_band(us.len(), q);
            let ms = |rank: usize| us[rank] as f64 / 1000.0;
            (ms(lo), hi.map_or(f64::INFINITY, ms))
        };
        if !close(recorded, band(a), replayed, band(b)) {
            out.push(format!(
                "a unit's {name} {}, {} when recorded",
                crate::util::fmt_ms(replayed),
                crate::util::fmt_ms(recorded)
            ));
        }
    }
    let band = |u: &UnitNumbers| {
        let half = 1.96 * u.mean_error_ratio * u.mean_ms;
        (u.mean_ms - half, u.mean_ms + half)
    };
    let (a, b) = (&u.recorded, &u.replayed);
    if !close(a.mean_ms, band(a), b.mean_ms, band(b)) {
        out.push(format!(
            "a unit takes {} on average, {} when recorded",
            crate::util::fmt_ms(b.mean_ms),
            crate::util::fmt_ms(a.mean_ms)
        ));
    }
    out
}

/// Compare the report `r` of a replay with the part of the log it replayed.
pub(crate) fn check(
    p: &Profile,
    r: &crate::model::Report,
    units: &[crate::trace::UnitRow],
) -> Option<ReplayCheck> {
    let spec = p.workload.replay.as_ref()?;
    let plan = spec.plan()?;
    let from = spec.at.get();
    let part = from..from + p.workload.duration.get();
    // An operation is of the part its unit starts in.
    let ops: Vec<&PlannedOp> = plan
        .ops
        .iter()
        .filter(|o| part.contains(&o.at))
        .filter(|o| o.unit.is_none_or(|u| part.contains(&plan.units[u].at)))
        .collect();
    let in_part = plan.units.iter().filter(|u| part.contains(&u.at));
    let recorded_units: Vec<(&str, u64)> = in_part.map(|u| (&*u.label, u.latency_us)).collect();
    let replayed_units: Vec<(&str, u64)> =
        units.iter().map(|u| (&*u.label, u.latency_us)).collect();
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
        units_follow: plan.follows(),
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
    if plan.judged_unit_rate().is_some() && !recorded_units.is_empty() && !replayed_units.is_empty()
    {
        c.units = Some(ReplayedUnits {
            recorded: UnitNumbers::of(&recorded_units),
            replayed: UnitNumbers::of(&replayed_units),
        });
    }
    let unlinked = plan.unlinked && p.operator.layers.retry.is_some();
    let apart = |a: u64, b: u64| (a as f64 - b as f64).abs() > a as f64 * TOLERANCE;
    if c.units.is_none() && ((s.ops as usize) < MIN_OPS || us.len() < MIN_OPS) {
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
        if let Some(u) = &c.units {
            c.differs = units_apart(u, &recorded_units, &replayed_units);
            return Some(c.settled(unlinked, None, spec.in_proof));
        }
        for (name, q, recorded, replayed) in [
            ("p50", 0.5, c.recorded.p50_ms, c.replayed.p50_ms),
            ("p99", 0.99, c.recorded.p99_ms, c.replayed.p99_ms),
        ] {
            let (lo, hi) = rank_band(us.len(), q);
            let ms = |rank: usize| us[rank] as f64 / 1000.0;
            // Nothing else is compared here, so the slowest one stands for the end of the band.
            let band_a = (ms(lo), ms(hi.unwrap_or(us.len() - 1)));
            let n = r.latency_histogram.total() as usize;
            let (lo, hi) = rank_band(n.max(1), q);
            let at = |rank: usize| {
                r.latency_histogram
                    .quantile_ms((rank as f64 + 0.5) / n.max(1) as f64)
            };
            // The histogram's bins are 12 % wide: only how far apart its ranks are is used.
            let spread = match (at(lo), at(hi.unwrap_or(n.max(1) - 1))) {
                (Some(lo), Some(hi)) if lo > 0.0 => (hi / lo).sqrt(),
                _ => 1.0,
            };
            if !close(
                recorded,
                band_a,
                replayed,
                (replayed / spread, replayed * spread),
            ) {
                c.differs.push(format!(
                    "{name} {}, {} when recorded",
                    crate::util::fmt_ms(replayed),
                    crate::util::fmt_ms(recorded)
                ));
            }
        }
    }
    // Judged on operations for want of units: a few slow ones among them decide it.
    Some(c.settled(unlinked, plan.too_few_units(), spec.in_proof))
}

impl ReplayCheck {
    /// Whether it matched. Another duration alone is another place, not other work; with the
    /// recording's retries unlinked (`unlinked`) it is that they are made twice.
    fn settled(mut self, unlinked: bool, few_units: Option<String>, in_proof: bool) -> Self {
        if unlinked || !self.reasons.is_empty() {
            self.reasons.append(&mut self.differs);
        }
        let apart = !self.reasons.is_empty();
        let why = if apart {
            &mut self.reasons
        } else {
            &mut self.differs
        };
        if !why.is_empty() {
            why.extend(few_units);
            why.extend(unlinked.then(|| UNLINKED.to_owned()));
        }
        if in_proof {
            self.differs.append(&mut self.reasons);
        }
        self.matched = self.reasons.is_empty();
        self
    }

    /// What a proof on it says about its numbers, when they are not production's.
    pub(crate) fn elsewhere(&self) -> Option<String> {
        (self.matched && !self.differs.is_empty()).then(|| {
            format!(
                "the replay did the recorded work, but took another time than when recorded ({}): what is found and proved here holds for this environment; for production's numbers, replay it as near to production's service, with production's operator options",
                self.differs.join("; ")
            )
        })
    }

    /// Said of a match whose numbers are not alike (within twice [`TOLERANCE`]), but too few to
    /// be told apart.
    fn as_far_as(&self, pairs: &[(f64, f64)]) -> &'static str {
        let alike =
            |(a, b): &(f64, f64)| (a - b).abs() <= (a.max(*b) * 2.0 * TOLERANCE).max(TOLERANCE_MS);
        if pairs.iter().all(alike) {
            ""
        } else {
            " as far as so few can tell"
        }
    }

    /// The one line a profile shows.
    pub(crate) fn line(&self) -> String {
        if self.matched && !self.differs.is_empty() {
            format!(
                "does the recorded work, but differs: {}",
                self.differs.join("; ")
            )
        } else if let (true, Some(u)) = (self.matched, &self.units) {
            format!(
                "matches the recording{}: {} units of work{}, p50 {} ({} recorded), p99 {} ({} recorded)",
                self.as_far_as(&[
                    (u.recorded.p50_ms, u.replayed.p50_ms),
                    (u.recorded.p99_ms, u.replayed.p99_ms),
                ]),
                u.replayed.units_count,
                if self.units_follow {
                    ", each after another as in the application"
                } else {
                    ""
                },
                crate::util::fmt_ms(u.replayed.p50_ms),
                crate::util::fmt_ms(u.recorded.p50_ms),
                crate::util::fmt_ms(u.replayed.p99_ms),
                crate::util::fmt_ms(u.recorded.p99_ms),
            )
        } else if self.matched {
            format!(
                "matches the recording{}: {} operations, p50 {} ({} recorded), p99 {} ({} recorded)",
                self.as_far_as(&[
                    (self.recorded.p50_ms, self.replayed.p50_ms),
                    (self.recorded.p99_ms, self.replayed.p99_ms),
                ]),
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
            unit: None,
        }
    }

    fn log(ops: Vec<WorkloadOp>, complete_ms: u64) -> WorkloadLog {
        WorkloadLog {
            complete_us: complete_ms * 1000,
            unfinished_count: 0,
            ops,
            units: Vec::new(),
        }
    }

    /// 18.4 replayed a scan that fetched eight column chunks at once one after another: 1.65 s a
    /// scan, 1.12 s when recorded, and "matches the recording".
    #[test]
    fn a_read_s_requests_in_flight_at_once_are_the_recording_s() {
        let mut rows = crate::trace::TraceRows::default();
        let tests = crate::analysis::simulate::tests::straggler_run();
        let (o, q) = (&tests.ops[0], &tests.reqs[0]);
        let mut add = |id: u64, n: usize, at_once: usize| {
            let mut o = o.clone();
            (o.op_id, o.verb, o.requests, o.ok, o.attempts) =
                (id, "read.range".into(), n as u32, true, 1);
            rows.ops.push(o);
            for i in 0..n {
                let mut q = q.clone();
                (q.op_id, q.t_us, q.total_us) = (id, (i / at_once * 1000) as i64, 1000);
                rows.reqs.push(q);
            }
        };
        for id in 1..=10 {
            add(id, 1, 1);
        }
        for id in 11..=30 {
            add(id, 4 + id as usize % 9, 8);
        }
        assert_eq!(read_concurrency(&rows), Some(8));
        // One after another: none at once, whatever their number.
        rows.reqs.clear();
        for o in &mut rows.ops {
            for i in 0..o.requests {
                let mut q = q.clone();
                (q.op_id, q.t_us, q.total_us) = (o.op_id, i as i64 * 1000, 1000);
                rows.reqs.push(q);
            }
        }
        assert_eq!(read_concurrency(&rows), None);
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
                op(4, "rename", 4, 0),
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
        assert_eq!(p.ops.len(), 5, "the last one starts past the window");
        assert_eq!(p.left_out.len(), 1);
        assert_eq!(p.max_write(), 2000);
        assert_eq!(p.peak_in_flight, 7 - 1);
    }

    /// 18.0: attempts recorded as operations of their own are said to be why a replay, which
    /// retries them again, does not match.
    #[test]
    fn a_recording_of_unlinked_retries_is_known() {
        let failed = WorkloadOp {
            error: Some("throttled".into()),
            ..op(1, "stat", 0, 0)
        };
        let plan = |ops: Vec<WorkloadOp>, unlinked| {
            let recorded = Recorded {
                log: log(ops, 100),
                service: None,
                unlinked,
                read_concurrent: None,
            };
            recorded.plan(Duration::from_millis(50)).unlinked
        };
        assert!(plan(vec![failed.clone(), op(2, "stat", 0, 0)], true));
        assert!(!plan(vec![failed], false), "the notifier was there");
        assert!(
            !plan(vec![op(2, "stat", 0, 0)], true),
            "nothing was retried"
        );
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

    /// What a query engine does besides reading: it lists a table's files, asks for files that
    /// may not be there, and copies.
    #[test]
    fn listings_copies_and_missing_objects_are_replayed() {
        let missing = |verb: &str| WorkloadOp {
            error: Some("storage.not_found".into()),
            ..op(3, verb, 0, 0)
        };
        let l = log(
            vec![
                WorkloadOp {
                    requests_count: 3,
                    ..op(1, "list", 0, 0)
                },
                op(2, "copy", 0, 0),
                missing("stat"),
                missing("read.range"),
                missing("copy"),
            ],
            100,
        );
        let p = ReplayPlan::new(&l, Duration::from_millis(50));
        let kinds: Vec<_> = p.ops.iter().map(|o| o.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                PlannedKind::List { pages: 3 },
                PlannedKind::Scratch(OpKind::Copy),
                PlannedKind::Missing { read: false },
                PlannedKind::Missing { read: true },
            ]
        );
        assert_eq!(p.left_out.len(), 1);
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
                .map(|(d, a)| match a {
                    Arrival::Op(i) => (d.as_millis() as u64, i),
                    Arrival::Unit(_) => unreachable!("the log has none"),
                })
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
        assert_eq!(rank_band(1000, 0.5), (469, Some(531)));
        assert_eq!(rank_band(75, 0.99), (72, None));
        assert_eq!(rank_band(1000, 0.99), (983, Some(997)));
    }

    /// 17.0: of 75 queries, one that met two stragglers instead of one is the whole p99: that
    /// refused a faithful replay of DataFusion. A replay that is slower is still told.
    #[test]
    fn one_slow_unit_of_few_is_no_difference() {
        let apart = |a: Vec<u64>, b: Vec<u64>| {
            let of = |us: Vec<u64>| us.into_iter().map(|us| ("q", us)).collect::<Vec<_>>();
            let (a, b) = (of(a), of(b));
            let u = ReplayedUnits {
                recorded: UnitNumbers::of(&a),
                replayed: UnitNumbers::of(&b),
            };
            units_apart(&u, &a, &b)
        };
        // Every other query waits for a straggler.
        let queries = |ms: u64| -> Vec<u64> {
            (0..75)
                .map(|i| (ms + i % 9 + 400 * (i % 2)) * 1000)
                .collect()
        };
        let mut twice = queries(40);
        twice[1] = 833_000;
        assert_eq!(apart(queries(40), twice), Vec::<String>::new());
        let slower: Vec<u64> = queries(40).iter().map(|us| us * 2).collect();
        let said = apart(queries(40), slower);
        assert!(said.iter().any(|s| s.contains("on average")), "{said:?}");
    }

    /// 18.0: an application that starts a unit when another is done, with or without a pause of
    /// its own, is told from one whose units come by a clock or from many clients.
    #[test]
    fn units_that_follow_one_another_are_told_from_a_schedule() {
        // Lengths that vary like those of queries behind a service that sometimes throttles.
        let mut x = 7u64;
        let mut rand = |n: u64| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (x >> 33) % n
        };
        let len: Vec<u64> = (0..200)
            .map(|_| 50_000 + rand(20_000) + if rand(4) == 0 { 1_000_000 } else { 0 })
            .collect();
        let one = |pause: u64| {
            let mut t = 0;
            let next = |us: &u64| {
                let at = t;
                t += us + pause;
                (at, *us)
            };
            len.iter().map(next).collect::<Vec<_>>()
        };
        let f = follows(&one(300)).unwrap();
        assert!(f[1..].iter().all(|x| *x == (0, 300)), "{f:?}");
        assert_eq!(follows(&one(500_000)).unwrap()[9], (0, 500_000));
        // Four workers over one queue.
        let mut free = [0u64; 4];
        let four: Vec<(u64, u64)> = (len.iter())
            .map(|us| {
                let w = (0..4).min_by_key(|w| free[*w]).unwrap();
                let at = free[w];
                free[w] += us + 200;
                (at, *us)
            })
            .collect();
        let f = follows(&four).unwrap();
        assert!(f[10..].iter().all(|x| x.0 == 3), "{f:?}");
        // A clock, sparse or overlapping, and independent clients.
        for every in [2_000_000, 40_000] {
            let clock: Vec<_> = (len.iter().enumerate())
                .map(|(i, us)| (i as u64 * every, *us))
                .collect();
            assert_eq!(follows(&clock), None, "every {every}");
        }
        for mean in [1_500_000, 100_000] {
            let mut t = 0;
            let clients: Vec<_> = (len.iter())
                .map(|us| {
                    t += rand(2 * mean);
                    (t, *us)
                })
                .collect();
            assert_eq!(follows(&clients), None, "mean {mean}");
        }
        assert_eq!(follows(&one(300)[..9]), None, "too few to tell");
    }

    #[test]
    fn units_of_different_kinds_do_not_blur_their_mean() {
        let of = |labels: [&'static str; 3]| {
            let units: Vec<(&str, u64)> = (0..30)
                .map(|i| {
                    (
                        labels[i % 3],
                        [50_000, 60_000, 1_000_000][i % 3] + i as u64 * 100,
                    )
                })
                .collect();
            mean_and_spread_by_label(&units)
        };
        let (mean, spread) = of(["agg", "point", "top"]);
        assert!((371_000.0..372_000.0).contains(&mean) && spread < 0.01);
        assert!(of(["q", "q", "q"]).1 > 1.0);
        let one_each: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        let units: Vec<(&str, u64)> = (one_each.iter().enumerate())
            .map(|(i, l)| (&**l, i as u64))
            .collect();
        assert!(
            mean_and_spread_by_label(&units).1 > 0.5,
            "nothing to tell by"
        );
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

    /// 15.0: a step waits for as many ends as when it was recorded; what the replay cannot do
    /// (a list) is the application's own time.
    #[test]
    fn a_unit_is_replayed_by_its_order_not_by_its_clock() {
        let in_unit = |t, len_ms: u64, verb: &str| WorkloadOp {
            latency_us: len_ms * 1000,
            unit: Some(0),
            ..op(t, verb, 1, 100)
        };
        let mut l = log(
            vec![
                op(1, "stat", 0, 0),
                in_unit(10, 5, "stat"),
                in_unit(15, 10, "rename"),
                in_unit(26, 10, "read.full"),
                in_unit(26, 20, "read.full"),
                // A pool: it started when the first of the two ended.
                in_unit(36, 4, "read.full"),
                // A join: after both, and the third.
                in_unit(48, 1, "write"),
                op(60, "stat", 0, 0),
            ],
            100,
        );
        l.units = vec![crate::trace::WorkloadUnit {
            label: "scan".into(),
            t_us: 9_000,
            latency_us: 43_000,
        }];
        // The unit starts in the window, its last operations do not: it is whole.
        let p = ReplayPlan::new(&l, Duration::from_millis(30));
        let u = &p.units[0];
        let steps: Vec<(usize, u64)> = u
            .steps
            .iter()
            .map(|s| (s.after, s.gap.as_millis() as u64))
            .collect();
        assert_eq!(steps, [(0, 1), (1, 11), (1, 11), (2, 0), (4, 2)]);
        assert_eq!((u.at.as_millis(), u.tail.as_millis()), (9, 3));
        assert_eq!(p.left_out.len(), 1);
        let ms = Duration::from_millis;
        assert_eq!(
            p.arrivals,
            [(ms(1), Arrival::Op(0)), (ms(9), Arrival::Unit(0))]
        );
        let mut bad = l.clone();
        bad.ops[1].unit = Some(1);
        assert!(validate(&bad).is_err());
    }

    /// A few labelled units beside other traffic say nothing of that traffic.
    #[test]
    fn units_stand_for_the_replay_only_when_they_hold_most_of_the_time() {
        let of = |other_ms: u64| {
            let mut ops = Vec::new();
            for i in 0..100u32 {
                let t = u64::from(i) * 10;
                ops.push(WorkloadOp {
                    latency_us: 4_000,
                    unit: Some(i),
                    ..op(t, "read.full", 1, 100)
                });
                ops.push(WorkloadOp {
                    latency_us: other_ms * 1000,
                    ..op(t + 5, "read.full", 2, 100)
                });
            }
            let mut l = log(ops, 1_000);
            l.units = (0..100u64)
                .map(|i| crate::trace::WorkloadUnit {
                    label: "scan".into(),
                    t_us: i * 10_000,
                    latency_us: 4_000,
                })
                .collect();
            ReplayPlan::new(&l, Duration::from_secs(1)).judged_unit_rate()
        };
        assert_eq!(of(1), Some(100.0));
        assert_eq!(of(2), None);
    }
}
