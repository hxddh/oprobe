//! One call of [`label`]: a unit of the application's work ("a scan", "a compaction"), and what
//! it did with the storage. An operation is OpenDAL's unit; how long a user waits is this one's.
//!
//! A unit is measured whole or not at all: its operations are never sampled. What is kept of
//! the units is bounded ([`UnitAgg`]).

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::Instant;

use hdrhistogram::Histogram;
use serde::{Deserialize, Serialize};

use crate::Recorder;

tokio::task_local! {
    static UNIT: Arc<Unit>;
}

/// The longest label kept, in characters.
const MAX_LABEL_CHARS: usize = 64;
/// Labels whose units are told apart (the units of the others are not measured).
const MAX_LABELS: usize = 64;
/// The most operations a unit's example lists.
const MAX_STEPS: usize = 64;
/// Units per label kept to choose the example from.
const EXAMPLES: usize = 8;
/// Units whose durations are kept one by one (a uniform sample of the window's beyond).
pub const MAX_UNIT_ROWS: usize = 20_000;
/// One operation held a unit up when it took this many times a typical one of the label's …
pub const HELD_UP_FACTOR: f64 = 3.0;
/// … and at least this share of the unit.
pub const HELD_UP_SHARE: f64 = 1.0 / 3.0;
/// Disjoint stretches of storage time a unit keeps open; the oldest are closed beyond.
const MAX_SPANS: usize = 256;

/// Name what the application is doing in `fut`: every operation started in it carries the
/// label, so `oprobe show FILE --by label` tells which part of the application the time, the
/// requests and the throttling belong to; and each call is one *unit* of the application's
/// work, whose duration, requests and waits the profile reports.
///
/// ```
/// # async fn demo(op: opendal_core::Operator) -> opendal_core::Result<()> {
/// oprobe_trace::label("compaction", async {
///     op.read("part-0001").await?;
///     op.delete("part-0001").await
/// })
/// .await
/// # }
/// ```
///
/// Put it around the smallest thing somebody waits for (one scan, one request), not around a
/// worker's loop: a unit counts when it ends. The innermost label names an operation, which
/// counts in the units of the labels around it too. A task spawned inside `fut` does not inherit
/// it (Tokio's task-locals do not): wrap the spawned future in [`same_label`]. (OpenDAL's own
/// tasks need nothing: a reader belongs to the unit that made it.) Use a handful of
/// fixed names, not one per request: past 64 labels the others are reported together.
pub fn label<F: Future>(name: impl Into<Arc<str>>, fut: F) -> impl Future<Output = F::Output> {
    let mut name: Arc<str> = name.into();
    if let Some((end, _)) = name.char_indices().nth(MAX_LABEL_CHARS) {
        name = name[..end].into();
    }
    Labelled {
        name: Some(name),
        unit: None,
        ends: true,
        fut: Box::pin(fut),
    }
}

/// Keep the current [`label`] in a future that runs on a task of its own: its operations then
/// count in the unit that spawned it, not in none.
///
/// ```
/// # async fn demo(op: opendal_core::Operator) {
/// oprobe_trace::label("scan", async {
///     let read = tokio::spawn(oprobe_trace::same_label(async move { op.read("part-0001").await }));
///     let _ = read.await;
/// })
/// .await
/// # }
/// ```
///
/// Outside a label it changes nothing. What still runs when the unit ends is not part of it.
pub fn same_label<F: Future>(fut: F) -> impl Future<Output = F::Output> {
    Labelled {
        name: None,
        unit: Unit::current(),
        ends: false,
        fut: Box::pin(fut),
    }
}

/// A future polled inside a unit.
struct Labelled<F> {
    /// The unit to start at the first poll.
    name: Option<Arc<str>>,
    unit: Option<Arc<Unit>>,
    /// The unit ends with this future.
    ends: bool,
    fut: Pin<Box<F>>,
}

impl<F: Future> Future for Labelled<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        if let Some(name) = this.name.take() {
            this.unit = Some(Unit::start(name, Instant::now(), true));
        }
        let Some(unit) = &this.unit else {
            return this.fut.as_mut().poll(cx);
        };
        let r = UNIT.sync_scope(unit.clone(), || this.fut.as_mut().poll(cx));
        if r.is_ready()
            && this.ends
            && let Some(u) = this.unit.take()
        {
            u.end(false);
        }
        r
    }
}

impl<F> Drop for Labelled<F> {
    fn drop(&mut self) {
        // Dropped before it was done: the unit was cancelled, its duration is not one.
        if self.ends
            && let Some(u) = self.unit.take()
        {
            u.end(true);
        }
    }
}

static NEXT_UNIT_ID: AtomicU64 = AtomicU64::new(1);

/// One unit of work, while it runs.
#[derive(Debug)]
pub struct Unit {
    pub id: u64,
    pub label: Arc<str>,
    pub started: Instant,
    /// The unit it is part of.
    parent: Option<Arc<Unit>>,
    /// Whether a run's window measures it (always, in an application).
    measured: bool,
    /// What it did through each recorder (usually one: the application traces one operator).
    did: Mutex<Vec<(Weak<Recorder>, Did)>>,
    /// What has to complete its operations when the unit ends.
    at_end: Mutex<Vec<Weak<dyn EndsWithUnit>>>,
}

/// Something that holds an operation of a unit open past its last call (a reader, which joins
/// the ranges it is asked for).
pub(crate) trait EndsWithUnit: Send + Sync {
    fn unit_ended(&self, unit: &Unit);
}

impl std::fmt::Debug for dyn EndsWithUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EndsWithUnit")
    }
}

impl Unit {
    /// A unit that started at `started`, inside the current one if any.
    pub fn start(label: Arc<str>, started: Instant, measured: bool) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_UNIT_ID.fetch_add(1, Ordering::Relaxed),
            label,
            started,
            parent: Self::current(),
            measured,
            did: Mutex::default(),
            at_end: Mutex::default(),
        })
    }

    pub fn current() -> Option<Arc<Unit>> {
        UNIT.try_with(|u| u.clone()).ok()
    }

    /// Call `f` in the current unit, or in `other` where there is none.
    pub(crate) fn or<T>(other: Option<&Arc<Self>>, f: impl FnOnce() -> T) -> T {
        match other {
            Some(u) if Self::current().is_none() => UNIT.sync_scope(u.clone(), f),
            _ => f(),
        }
    }

    pub(crate) fn flush_at_end(&self, it: Weak<dyn EndsWithUnit>) {
        let mut at_end = self.at_end.lock().unwrap_or_else(|e| e.into_inner());
        // A unit may be long and read much: those gone are let go before the list grows.
        if at_end.len() == at_end.capacity() {
            let mut seen = std::collections::HashSet::new();
            at_end.retain(|w| w.strong_count() > 0 && seen.insert(w.as_ptr().cast::<()>()));
        }
        at_end.push(it);
    }

    /// Run `fut` in this unit (which it does not end).
    pub async fn run<F: Future>(self: &Arc<Self>, fut: F) -> F::Output {
        UNIT.scope(self.clone(), fut).await
    }

    /// The unit around all the units this one is in.
    pub fn outermost(&self) -> &Unit {
        let mut u = self;
        while let Some(p) = &u.parent {
            u = p;
        }
        u
    }

    /// The operation of `recorder` that ended belongs to this unit and those around it.
    pub(crate) fn note(&self, recorder: &Weak<Recorder>, op: &UnitOp<'_>) {
        let mut unit = Some(self);
        while let Some(u) = unit {
            let start = op.started.saturating_duration_since(u.started).as_micros() as u64;
            let mut did = u.did.lock().unwrap_or_else(|e| e.into_inner());
            let i = match did.iter().position(|(r, _)| r.ptr_eq(recorder)) {
                Some(i) => i,
                None => {
                    did.push((recorder.clone(), Did::default()));
                    did.len() - 1
                }
            };
            did[i].1.note(op, start);
            unit = u.parent.as_deref();
        }
    }

    /// It is over: `cancelled` when its future was dropped, its duration then being none.
    pub fn end(&self, cancelled: bool) {
        let ended = Instant::now();
        // Until none is left: a read that ends as failed waits for its retry in turn.
        loop {
            let at_end =
                std::mem::take(&mut *self.at_end.lock().unwrap_or_else(|e| e.into_inner()));
            if at_end.is_empty() {
                break;
            }
            for it in at_end.iter().filter_map(Weak::upgrade) {
                it.unit_ended(self);
            }
        }
        let did = std::mem::take(&mut *self.did.lock().unwrap_or_else(|e| e.into_inner()));
        if !self.measured {
            return;
        }
        for (recorder, did) in did {
            if let Some(r) = recorder.upgrade() {
                r.complete_unit(self, did, ended, cancelled);
            }
        }
    }

    pub(crate) fn is_outermost(&self) -> bool {
        self.parent.is_none()
    }
}

/// One operation, as its unit sees it.
pub(crate) struct UnitOp<'a> {
    pub verb: &'static str,
    pub key: &'a str,
    pub started: Instant,
    /// How long it ran from `started`.
    pub ran_us: u64,
    /// When it backed off before a retry, from `started`, in order.
    pub waits: &'a [(u64, u64)],
    pub bytes: u64,
    pub requests: u64,
    pub failed: bool,
}

/// The time a unit's stretches cover together.
#[derive(Clone, Debug, Default)]
struct Covered {
    closed_us: u64,
    /// The open ones: disjoint, in order.
    spans: Vec<(u64, u64)>,
}

impl Covered {
    fn add(&mut self, mut s: u64, mut e: u64) {
        if e <= s {
            return;
        }
        let from = self.spans.partition_point(|x| x.1 < s);
        let to = self.spans.partition_point(|x| x.0 <= e);
        if from < to {
            (s, e) = (s.min(self.spans[from].0), e.max(self.spans[to - 1].1));
        }
        self.spans.splice(from..to, [(s, e)]);
        if self.spans.len() > MAX_SPANS {
            let (a, b) = self.spans.remove(0);
            self.closed_us += b - a;
        }
    }

    fn us(&self) -> u64 {
        self.closed_us + self.spans.iter().map(|(a, b)| b - a).sum::<u64>()
    }
}

/// What a unit did, kept as its operations end (so in the order of their ends).
#[derive(Clone, Debug, Default)]
pub(crate) struct Did {
    ops: u64,
    failed: u64,
    requests: u64,
    /// The most operations that ran strictly one after another: the round trips no concurrency
    /// inside the unit hid. (Taking each operation that starts after the last one taken ended,
    /// in the order they end, finds the longest such chain.)
    round_trips: u64,
    chain_end_us: u64,
    /// The last operation taken was a read.
    chain_read: bool,
    /// Reads that were sent only after another read had ended.
    waiting_reads: u64,
    /// With an operation running, and with one that was not backing off before a retry.
    running: Covered,
    working: Covered,
    steps: Vec<UnitStep>,
    keys: Vec<u64>,
    /// The operation that took longest.
    slowest: (u64, &'static str),
}

impl Did {
    fn note(&mut self, op: &UnitOp<'_>, start: u64) {
        let end = start + op.ran_us;
        let read = op.verb.starts_with("read");
        self.ops += 1;
        self.failed += u64::from(op.failed);
        self.requests += op.requests;
        if op.ran_us > self.slowest.0 {
            self.slowest = (op.ran_us, op.verb);
        }
        if self.round_trips == 0 || start >= self.chain_end_us {
            self.waiting_reads += u64::from(self.round_trips > 0 && read && self.chain_read);
            self.round_trips += 1;
            self.chain_end_us = end;
            self.chain_read = read;
        }
        self.running.add(start, end);
        let mut from = start;
        for (a, b) in op.waits {
            self.working.add(from, (start + a).min(end));
            from = (start + b).min(end);
        }
        self.working.add(from, end);
        if self.steps.len() < MAX_STEPS {
            let hash = {
                use std::hash::{BuildHasher, BuildHasherDefault};
                BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default()
                    .hash_one(op.key)
            };
            let key = self.keys.iter().position(|k| *k == hash);
            let key = key.unwrap_or_else(|| {
                self.keys.push(hash);
                self.keys.len() - 1
            });
            self.steps.push(UnitStep {
                verb: op.verb.into(),
                key: key as u32,
                start_ms: start as f64 / 1000.0,
                duration_ms: op.ran_us as f64 / 1000.0,
                bytes: op.bytes,
            });
        }
    }

    /// The time an operation was running.
    fn storage_us(&self) -> u64 {
        self.running.us()
    }

    /// The part of it in which every operation that ran was waiting to be retried.
    fn retry_us(&self) -> u64 {
        self.running.us().saturating_sub(self.working.us())
    }
}

/// One operation of a unit's example.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct UnitStep {
    pub verb: Cow<'static, str>,
    /// The object, numbered by first use in this unit.
    pub key: u32,
    /// Start, from the unit's.
    pub start_ms: f64,
    pub duration_ms: f64,
    pub bytes: u64,
}

/// A unit as it ran, for one whose duration is near the label's median.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct UnitExample {
    pub duration_ms: f64,
    /// Its operations in the order they started (the first 64 to end).
    pub steps: Vec<UnitStep>,
    pub steps_left_out_count: u64,
}

/// The units of one label: each call of [`label`] that ended in the window and used the
/// storage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct UnitStats {
    pub label: String,
    /// Units that ran to their end.
    pub units_count: u64,
    /// Units dropped before their end; they are in no other number.
    #[serde(default, skip_serializing_if = "crate::unit::is_zero")]
    pub cancelled_count: u64,
    /// Units with a failed operation.
    #[serde(default, skip_serializing_if = "crate::unit::is_zero")]
    pub with_errors_count: u64,
    pub units_per_s: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub mean_ms: f64,
    /// Means per unit.
    #[serde(rename = "ops_per_unit_mean")]
    pub ops_per_unit: f64,
    #[serde(rename = "requests_per_unit_mean")]
    pub requests_per_unit: f64,
    /// Operations that had to wait for one another: the longest chain in which each started
    /// after the one before it ended.
    #[serde(rename = "round_trips_per_unit_mean")]
    pub round_trips_per_unit: f64,
    /// Of those, reads sent only after another read had ended.
    #[serde(rename = "waiting_reads_per_unit_mean")]
    pub waiting_reads_per_unit: f64,
    /// The share of the units' time with at least one operation running; the rest is the
    /// application's own.
    pub storage_ratio: f64,
    /// The median operation in these units (of the first 64 of each to end).
    #[serde(default)]
    pub op_p50_ms: f64,
    /// Units held up by one operation: it took at least three times [`Self::op_p50_ms`] and a
    /// third of the unit. Many requests make a unit likely to meet a slow one, so this can be
    /// most units where few requests are slow.
    #[serde(default)]
    pub held_up_ratio: f64,
    /// How much longer than a typical operation those took, as a mean over every unit.
    #[serde(default)]
    pub held_up_ms_mean: f64,
    /// The kind of operation that held units up longest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_up_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<UnitExample>,
}

pub(crate) fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One unit's duration, to compare two windows by.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct UnitRow {
    pub label: String,
    /// Its end, µs from the window start.
    pub t_us: u64,
    pub latency_us: u64,
    /// Its longest operation.
    #[serde(default, skip_serializing_if = "crate::unit::is_zero")]
    pub slowest_op_us: u64,
    /// With an operation running, and the part of it in which each of them only waited to be
    /// retried. (Written since 1.6.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_us: Option<u64>,
    #[serde(default, skip_serializing_if = "crate::unit::is_zero")]
    pub retry_us: u64,
    /// Part of another unit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inner: bool,
}

#[derive(Clone, Copy)]
struct Row {
    label: u32,
    t_us: u64,
    latency_us: u64,
    slowest: (u64, &'static str),
    storage_us: u64,
    retry_us: u64,
    inner: bool,
}

struct LabelAgg {
    latency: Histogram<u64>,
    /// The operations of the units, to know a typical one.
    ops_latency: Histogram<u64>,
    units: u64,
    cancelled: u64,
    with_errors: u64,
    ops: u64,
    requests: u64,
    round_trips: u64,
    waiting_reads: u64,
    storage_us: u64,
    total_us: u64,
    examples: Vec<(u64, Did)>,
}

/// The units of a window.
#[derive(Default)]
pub(crate) struct UnitAgg {
    labels: Vec<(Arc<str>, LabelAgg)>,
    rows: Vec<Row>,
    seen: u64,
}

/// A number below `n` that depends on `seed` alone.
fn below(seed: u64, n: u64) -> u64 {
    let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)) % n.max(1)
}

impl UnitAgg {
    /// A unit of `label` ended `t_us` into the window, after `latency_us`.
    pub(crate) fn add(
        &mut self,
        label: &Arc<str>,
        did: Did,
        t_us: u64,
        latency_us: u64,
        cancelled: bool,
        inner: bool,
    ) {
        let i = match self.labels.iter().position(|(l, _)| l == label) {
            Some(i) => i,
            None if self.labels.len() < MAX_LABELS => {
                let latency =
                    Histogram::new_with_bounds(1, 86_400_000_000, 3).expect("valid histogram bounds");
                self.labels.push((
                    label.clone(),
                    LabelAgg {
                        latency,
                        ops_latency: Histogram::new_with_bounds(1, 86_400_000_000, 2)
                            .expect("valid histogram bounds"),
                        units: 0,
                        cancelled: 0,
                        with_errors: 0,
                        ops: 0,
                        requests: 0,
                        round_trips: 0,
                        waiting_reads: 0,
                        storage_us: 0,
                        total_us: 0,
                        examples: Vec::new(),
                    },
                ));
                self.labels.len() - 1
            }
            None => return,
        };
        let a = &mut self.labels[i].1;
        if cancelled {
            a.cancelled += 1;
            return;
        }
        a.units += 1;
        let _ = a.latency.record(latency_us.clamp(1, 86_400_000_000));
        a.with_errors += u64::from(did.failed > 0);
        a.ops += did.ops;
        a.requests += did.requests;
        a.round_trips += did.round_trips;
        a.waiting_reads += did.waiting_reads;
        let storage_us = did.storage_us().min(latency_us);
        let retry_us = did.retry_us().min(storage_us);
        a.storage_us += storage_us;
        a.total_us += latency_us;
        for s in &did.steps {
            let us = (s.duration_ms * 1000.0) as u64;
            let _ = a.ops_latency.record(us.clamp(1, 86_400_000_000));
        }
        let slowest = did.slowest;
        if a.examples.len() < EXAMPLES {
            a.examples.push((latency_us, did));
        } else {
            let at = below(a.units, a.units) as usize;
            if at < EXAMPLES {
                a.examples[at] = (latency_us, did);
            }
        }
        self.seen += 1;
        let row = Row {
            label: i as u32,
            t_us,
            latency_us,
            slowest,
            storage_us,
            retry_us,
            inner,
        };
        if self.rows.len() < MAX_UNIT_ROWS {
            self.rows.push(row);
        } else {
            let at = below(self.seen, self.seen) as usize;
            if at < MAX_UNIT_ROWS {
                self.rows[at] = row;
            }
        }
    }

    pub(crate) fn stats(&self, window_s: f64) -> Vec<UnitStats> {
        let mut v: Vec<UnitStats> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, (label, a))| {
                let n = a.units.max(1) as f64;
                let q = |q| {
                    if a.latency.is_empty() {
                        0.0
                    } else {
                        crate::quantile::of_histogram(&a.latency, q) as f64 / 1000.0
                    }
                };
                let p50_ms = q(0.5);
                let near = |us: u64| (us as f64 / 1000.0 - p50_ms).abs();
                let example = a
                    .examples
                    .iter()
                    .min_by(|x, y| near(x.0).total_cmp(&near(y.0)))
                    .map(|(us, d)| {
                        let mut steps = d.steps.clone();
                        steps.sort_by(|x, y| x.start_ms.total_cmp(&y.start_ms));
                        UnitExample {
                            duration_ms: *us as f64 / 1000.0,
                            steps_left_out_count: d.ops - steps.len() as u64,
                            steps,
                        }
                    });
                let op_p50_us = if a.ops_latency.is_empty() {
                    0.0
                } else {
                    crate::quantile::of_histogram(&a.ops_latency, 0.5) as f64
                };
                let held = self.held_up(i as u32, op_p50_us);
                UnitStats {
                    op_p50_ms: op_p50_us / 1000.0,
                    held_up_ratio: held.0,
                    held_up_ms_mean: held.1,
                    held_up_by: held.2.map(str::to_owned),
                    label: label.to_string(),
                    units_count: a.units,
                    cancelled_count: a.cancelled,
                    with_errors_count: a.with_errors,
                    units_per_s: a.units as f64 / window_s.max(1e-3),
                    p50_ms,
                    p99_ms: q(0.99),
                    mean_ms: a.total_us as f64 / n / 1000.0,
                    ops_per_unit: a.ops as f64 / n,
                    requests_per_unit: a.requests as f64 / n,
                    round_trips_per_unit: a.round_trips as f64 / n,
                    waiting_reads_per_unit: a.waiting_reads as f64 / n,
                    storage_ratio: crate::util::ratio(a.storage_us as f64, a.total_us as f64),
                    example,
                }
            })
            .collect();
        // The labels the application spends most time in first.
        v.sort_by(|a, b| {
            let t = |u: &UnitStats| u.mean_ms * u.units_count as f64;
            t(b).total_cmp(&t(a)).then_with(|| a.label.cmp(&b.label))
        });
        v
    }

    /// The share of label `i`'s units one operation held up, how much longer than `typical_us` it
    /// took as a mean over all of them (ms), and the kind that did so longest.
    fn held_up(&self, i: u32, typical_us: f64) -> (f64, f64, Option<&'static str>) {
        let (mut units, mut held, mut beyond_us) = (0u64, 0u64, 0.0);
        let mut by: Vec<(&'static str, f64)> = Vec::new();
        for r in self.rows.iter().filter(|r| r.label == i) {
            let (latency, (us, verb)) = (r.latency_us, r.slowest);
            units += 1;
            let us = us as f64;
            if us < HELD_UP_FACTOR * typical_us || us < HELD_UP_SHARE * latency as f64 {
                continue;
            }
            held += 1;
            let beyond = us.min(latency as f64) - typical_us;
            beyond_us += beyond;
            match by.iter_mut().find(|b| b.0 == verb) {
                Some(b) => b.1 += beyond,
                None => by.push((verb, beyond)),
            }
        }
        let n = units.max(1) as f64;
        let most = by.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|b| b.0);
        (held as f64 / n, beyond_us / n / 1000.0, most)
    }

    pub(crate) fn rows(&self) -> Vec<UnitRow> {
        let mut v = self.rows.clone();
        v.sort_by_key(|r| r.t_us);
        v.into_iter()
            .map(|r| UnitRow {
                slowest_op_us: r.slowest.0,
                label: self.labels[r.label as usize].0.to_string(),
                t_us: r.t_us,
                latency_us: r.latency_us,
                storage_us: Some(r.storage_us),
                retry_us: r.retry_us,
                inner: r.inner,
            })
            .collect()
    }

    /// An upper bound of the statistics' size as JSON.
    pub(crate) fn stats_json_len(&self) -> u64 {
        const PER_LABEL: u64 = 1_200;
        const PER_STEP: u64 = 180;
        self.labels
            .iter()
            .map(|(_, a)| {
                let steps = a.examples.iter().map(|(_, d)| d.steps.len()).max();
                PER_LABEL + steps.unwrap_or(0) as u64 * PER_STEP
            })
            .sum()
    }

    /// About how many bytes the rows take as JSON.
    pub(crate) fn json_len(&self) -> u64 {
        self.rows.len() as u64 * 210
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(verb, start, end)` in ms, given in any order.
    fn did(ops: &[(&'static str, u64, u64)]) -> Did {
        let mut ops = ops.to_vec();
        ops.sort_by_key(|o| o.2);
        let mut d = Did::default();
        for (verb, a, b) in ops {
            d.note(
                &UnitOp {
                    verb,
                    key: "k",
                    started: Instant::now(),
                    ran_us: (b - a) * 1000,
                    waits: &[],
                    bytes: 1,
                    requests: 1,
                    failed: false,
                },
                a * 1000,
            );
        }
        d
    }

    #[test]
    fn round_trips_are_the_waits_no_concurrency_hid() {
        // stat, then six reads one after another.
        let mut serial = vec![("stat", 0, 10)];
        serial.extend((0..6).map(|i| ("read.range", 10 + i * 10, 20 + i * 10)));
        let d = did(&serial);
        assert_eq!((d.round_trips, d.waiting_reads), (7, 5));
        assert_eq!(d.storage_us(), 70_000);
        // The same reads at once.
        let mut at_once = vec![("stat", 0, 10)];
        at_once.extend((0..6).map(|i| ("read.range", 10, 20 + i)));
        let d = did(&at_once);
        assert_eq!((d.round_trips, d.waiting_reads), (2, 0));
        assert_eq!(d.storage_us(), 25_000);
        // A write between two reads: neither read waited for a read alone.
        let d = did(&[("read.full", 0, 5), ("write", 5, 9), ("read.full", 12, 20)]);
        assert_eq!((d.round_trips, d.waiting_reads), (3, 0));
        assert_eq!(d.storage_us(), 17_000, "3 ms were the application's own");
    }

    /// 18.0: a unit waits for a retry while nothing else of it is under way.
    #[test]
    fn a_retry_is_waited_for_only_when_nothing_else_runs() {
        let mut d = Did::default();
        let mut note = |a: u64, b: u64, waits: &[(u64, u64)]| {
            let op = UnitOp {
                verb: "read.full",
                key: "k",
                started: Instant::now(),
                ran_us: b - a,
                waits,
                bytes: 1,
                requests: 1,
                failed: false,
            };
            d.note(&op, a);
        };
        // Three at once: one done at 30, two throttled at 10 and sent again at 110 and 210.
        note(0, 30, &[]);
        note(0, 120, &[(10, 110)]);
        note(0, 220, &[(10, 110), (115, 210)]);
        assert_eq!(d.storage_us(), 220);
        // 30 to 110, and 120 to 210.
        assert_eq!(d.retry_us(), 80 + 90);
    }

    #[test]
    fn a_long_one_does_not_hide_the_chain_beside_it() {
        let d = did(&[
            ("read.full", 0, 100),
            ("read.full", 0, 10),
            ("read.full", 10, 20),
            ("read.full", 20, 30),
        ]);
        assert_eq!(d.round_trips, 3);
        assert_eq!(d.storage_us(), 100_000);
    }

    #[test]
    fn one_slow_operation_among_many_holds_a_unit_up() {
        let mut a = UnitAgg::default();
        let label: Arc<str> = "query".into();
        let add = |a: &mut UnitAgg, slow: Option<&'static str>| {
            let mut ops: Vec<_> = (0..11).map(|_| ("read.range", 0, 7)).collect();
            let end = if let Some(verb) = slow {
                ops.push((verb, 7, 407));
                407
            } else {
                ops.push(("stat", 7, 14));
                14
            };
            a.add(&label, did(&ops), 0, end * 1000, false, false);
        };
        for i in 0..10 {
            let verb = if i < 3 { "read.range" } else { "stat" };
            add(&mut a, (i < 4).then_some(verb));
        }
        let s = &a.stats(1.0)[0];
        assert!((s.op_p50_ms - 7.0).abs() < 0.2, "{s:?}");
        assert_eq!(s.held_up_ratio, 0.4);
        assert!((s.held_up_ms_mean - 0.4 * 393.0).abs() < 1.0, "{s:?}");
        assert_eq!(s.held_up_by.as_deref(), Some("read.range"));
        assert!(a.rows().iter().any(|r| r.slowest_op_us == 400_000));
        // A unit of one operation is that operation: nothing else says it was slow.
        let mut one = UnitAgg::default();
        one.add(&label, did(&[("read.full", 0, 50)]), 0, 50_000, false, false);
        assert_eq!(one.stats(1.0)[0].held_up_ratio, 0.0);
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let mut a = UnitAgg::default();
        for i in 0..50_000u64 {
            let label: Arc<str> = format!("l{}", i % 100).into();
            let did = did(&[("stat", 0, 1)]);
            a.add(&label, did, i, 1000 + i % 7, i % 9 == 0, false);
        }
        assert_eq!(a.rows.len(), MAX_UNIT_ROWS);
        assert!(a.rows.iter().filter(|r| r.t_us > 25_000).count() > 8_000);
        let s = a.stats(1.0);
        assert_eq!(s.len(), MAX_LABELS);
        assert!(s.iter().all(|s| s.example.is_some() && s.cancelled_count > 0));
        let many: Vec<_> = (0..1000).map(|i| ("stat", i * 2, i * 2 + 1)).collect();
        let d = did(&many);
        assert!(d.running.spans.len() <= MAX_SPANS && d.steps.len() == MAX_STEPS);
        assert_eq!((d.storage_us(), d.round_trips), (1_000_000, 1000));
    }
}
