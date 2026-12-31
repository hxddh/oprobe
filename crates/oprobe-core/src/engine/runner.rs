//! Benchmark session: prepares the dataset once, runs one or many measurement windows
//! (closed- or open-loop) with different knobs, verifies integrity and cleans up.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use opendal::Operator;
use rand::rngs::SmallRng;
use rand::{RngExt, SeedableRng};
use tokio::sync::Semaphore;
use tokio::task::{JoinError, JoinSet};

use super::cleanup::{CleanupSummary, delete_prefix, new_run_prefix};
use super::dataset::{Dataset, PayloadPool, Picker};
use super::gate::Gate;
use super::operator::{admin_operator, admin_operator_with, base_operator, measured_operator_with};
use super::ops::{OpCtx, error_class, execute, execute_planned, planned_verb, verb};
use super::upload::Aborts;
use crate::config::{Knobs, OpKind, OpSpec, Profile, TargetSpec};
use crate::guard::Guard;
use crate::replay::{After, Arrival};
use crate::trace::{OpCompletion, OpScope, OpenLoopStats, Phase, Recorder, Snapshot, TraceRows};

/// Cooperative cancellation shared with signal handlers, the app and the budget guard.
/// Cancelling stops new work, and the `super::gate` cuts the requests in flight.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<CancelState>);

#[derive(Debug, Default)]
struct CancelState {
    cancelled: AtomicBool,
    /// When [`Cancel::cancel`] was first called.
    at: std::sync::OnceLock<Instant>,
    wake: tokio::sync::Notify,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        let _ = self.0.at.set(Instant::now());
        self.0.cancelled.store(true, Ordering::Release);
        self.0.wake.notify_waiters();
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }
    /// When the run was cancelled (`None`: it was not).
    pub(crate) fn cancelled_at(&self) -> Option<Instant> {
        self.0.at.get().copied()
    }
    /// Resolves once [`Cancel::cancel`] has been called (at once: every waiter is woken).
    pub(crate) async fn cancelled(&self) {
        let woken = self.0.wake.notified();
        tokio::pin!(woken);
        // Registered before the flag is read: a cancellation in between still wakes it.
        woken.as_mut().enable();
        if !self.is_cancelled() {
            woken.await;
        }
    }
}

/// Turn a worker task failure into an error instead of losing it (a panicking worker would
/// otherwise silently shrink the load and skew the results).
fn worker_result(r: std::result::Result<(), JoinError>) -> Result<()> {
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.is_panic() => {
            let p = e.into_panic();
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            anyhow::bail!("a benchmark worker panicked: {msg}")
        }
        Err(e) => Err(anyhow::anyhow!("a benchmark worker failed: {e}")),
    }
}

async fn join_workers(mut set: JoinSet<()>) -> Result<()> {
    let mut first_err = None;
    while let Some(r) = set.join_next().await {
        if let Err(e) = worker_result(r)
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// A trial whose window opened this late (or half the window) had a client that stood still: the
/// layer's own shortest stall.
const LATE_WINDOW: Duration = Duration::from_millis(100);
/// Where the warm-up's write slots start: past any slot of the window (four per worker).
const WARMUP_SLOTS: u64 = 1 << 32;

/// Write slots of in-flight open-loop operations: a slot (scratch key) is held by exactly one
/// operation at a time, so concurrent writes never race on the same key (which would make the
/// sampled integrity check compare against the wrong payload).
struct SlotPool(Mutex<(std::collections::VecDeque<u64>, u64)>);

impl SlotPool {
    fn new(n: u64) -> Arc<Self> {
        Arc::new(Self(Mutex::new(((0..n.max(1)).collect(), n.max(1)))))
    }
    fn take(self: &Arc<Self>) -> SlotLease {
        let mut pool = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // The steps of a unit of work share its permit: they can outnumber the slots.
        let slot = pool.0.pop_front().unwrap_or_else(|| {
            pool.1 += 1;
            pool.1 - 1
        });
        drop(pool);
        SlotLease(self.clone(), slot)
    }
}

/// Returns its slot to the pool when dropped (also on panic / cancellation).
struct SlotLease(Arc<SlotPool>, u64);

impl Drop for SlotLease {
    fn drop(&mut self) {
        self.0
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .push_back(self.1);
    }
}

/// Options for one measurement window.
#[derive(Clone, Debug)]
pub struct RunOptions {
    pub duration: Duration,
    pub warmup: Duration,
    pub max_ops: Option<u64>,
    pub rate: Option<f64>,
    /// Capture await-tree call stacks of slow operations.
    pub trace_slow_ops: bool,
    /// End each window at its deadline: an operation still in flight there is dropped (in the
    /// measured window its latency is recorded as censored at the deadline, a lower bound)
    /// instead of the window draining it. A prove trial ends this way; a profile drains.
    pub censor_at_end: bool,
}

impl RunOptions {
    pub(crate) fn from_profile(p: &Profile) -> Self {
        Self {
            duration: p.workload.duration.get(),
            warmup: p.workload.warmup.get(),
            max_ops: p.workload.max_ops,
            rate: p.workload.rate,
            trace_slow_ops: true,
            censor_at_end: false,
        }
    }
}

/// Live progress events for CLIs/TUIs.
#[derive(Clone, Debug)]
pub enum Progress {
    Message(String),
    Snapshot(Box<Snapshot>),
}

pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// How a [`Session`] is opened (safety rails and trace settings).
#[derive(Clone, Debug)]
pub(crate) struct SessionOptions {
    /// Object prefix the run writes under (default: `oprobe-run-<new run id>/`).
    pub run_prefix: Option<String>,
    /// Budgets enforced live (requests, bytes, cost, duration).
    pub guard: Option<Arc<Guard>>,
    /// Trace rows kept per measurement window (`trace.max_requests`).
    pub trace_max_requests: usize,
    /// List (and, when the run writes, write + delete a tiny object) before anything else.
    pub preflight: bool,
    /// Warmed [`opendal::layers::TailCutLayer`] reused across candidate trials of one prove.
    pub tail_cut: Option<opendal::layers::TailCutLayer>,
    /// Where a generated dataset is kept for reuse by the next session (one prove's trials
    /// share theirs); its owner deletes it. `None`: under the run prefix, deleted with it.
    pub dataset_root: Option<String>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            run_prefix: None,
            guard: None,
            trace_max_requests: crate::trace::DEFAULT_MAX_REQUESTS,
            preflight: true,
            tail_cut: None,
            dataset_root: None,
        }
    }
}

pub struct Session {
    pub profile: Profile,
    /// The operator's service target, normalized (the region of an S3 bucket detected).
    pub target: TargetSpec,
    pub base: Operator,
    /// Dataset preparation and verification: behind the run's gate (budgets, cancellation).
    pub admin: Operator,
    /// Cleanup (deleting test data): outside the gate, so nothing stops it.
    pub cleaner: Operator,
    pub run_prefix: String,
    pub dataset: Arc<Dataset>,
    pub mix: Vec<OpSpec>,
    pub warnings: Vec<String>,
    pool: Arc<PayloadPool>,
    written: Arc<Mutex<Vec<(String, u32)>>>,
    pub cancel: Cancel,
    /// Budgets and cancellation, enforced on every request before cleanup.
    gate: Gate,
    /// The upload tasks of this session (the multipart uploads it has to abort).
    aborts: Aborts,
    /// The service's full capability (limits OpenDAL applies, e.g. the minimum part size).
    pub capability: opendal::Capability,
    trial: AtomicU64,
    guard: Option<Arc<Guard>>,
    trace_max_requests: usize,
    last_trace: Mutex<Option<TraceRows>>,
    /// Where the next window streams its rows (the run file), taken by [`Session::run`].
    row_sink: Mutex<Option<Arc<dyn crate::trace::RowSink>>>,
    tail_cut: Option<opendal::layers::TailCutLayer>,
}

impl Session {
    /// Connect to the target and prepare the dataset.
    pub async fn open(profile: Profile, cancel: Cancel, progress: ProgressFn) -> Result<Self> {
        Self::open_with(profile, cancel, progress, SessionOptions::default()).await
    }

    /// [`Session::open`] with safety rails: preflight before any write, budgets armed on
    /// `cancel`, a chosen run prefix.
    ///
    /// A run that is stopped while it opens (Ctrl-C, a signal, Stop) fails as
    /// `run.interrupted`, whatever the request the gate cut made of it: 9.2 reported the cut
    /// preflight probe, "cannot list the target", with a hint to check the credentials.
    pub(crate) async fn open_with(
        profile: Profile,
        cancel: Cancel,
        progress: ProgressFn,
        opts: SessionOptions,
    ) -> Result<Self> {
        let interrupted = |cause: Option<anyhow::Error>, unaborted: Option<String>| {
            let mut e = crate::errors::OprobeError::new(
                crate::errors::ErrorCode::RunInterrupted,
                match unaborted {
                    Some(u) => format!("run interrupted; {u}"),
                    None => "run interrupted".to_owned(),
                },
            );
            if let Some(cause) = cause {
                e = e.with_detail(crate::util::strip_url_credentials(&format!("{cause:#}")));
            }
            anyhow::Error::new(e)
        };
        if cancel.is_cancelled() {
            return Err(interrupted(None, None));
        }
        let (aborts, guard) = (Aborts::new(), opts.guard.clone());
        let opened = Self::open_gated(profile, cancel.clone(), progress, opts, aborts.clone());
        match opened.await {
            // A budget cancels too: its breach is the caller's error to report.
            Err(e) if cancel.is_cancelled() && guard.is_none_or(|g| g.breach().is_none()) => {
                Err(interrupted(Some(e), aborts.failure()))
            }
            opened => opened,
        }
    }

    /// `--dry-run`'s access check: the requests a run opens with, and nothing else. The
    /// target is reached (network targets: the endpoint and its protocol), listed, and, when
    /// `write`, a 1-byte probe is written and deleted under `run_prefix`. No dataset is
    /// uploaded and no budget is charged.
    pub(crate) async fn check_access(
        profile: &Profile,
        run_prefix: &str,
        write: bool,
    ) -> Result<crate::guard::Preflight> {
        profile.validate()?;
        let mut target = profile.operator.target()?;
        super::operator::prepare_target(&mut target).await?;
        let base = base_operator(&target)?;
        if target.is_network() {
            let http = &profile.operator.http;
            super::operator::check_reachable(&base, &target, http, None).await?;
            super::operator::check_protocol(&base, &target, http, None).await?;
        }
        let quick = super::operator::preflight_operator(&base, &target, None)?;
        crate::guard::preflight(&quick, &quick, run_prefix, write)
            .await
            .map_err(|e| super::operator::explain_preflight(e, &target))
    }

    async fn open_gated(
        mut profile: Profile,
        cancel: Cancel,
        progress: ProgressFn,
        opts: SessionOptions,
        aborts: Aborts,
    ) -> Result<Self> {
        crate::replay::load(&mut profile)?;
        profile.validate()?;
        let mut target = profile.operator.target()?;
        super::operator::prepare_target(&mut target).await?;
        let base = base_operator(&target)?;
        let run_prefix = opts.run_prefix.clone().unwrap_or_else(new_run_prefix);
        if let Some(g) = &opts.guard {
            g.arm(cancel.clone());
        }
        let gate = Gate::new(opts.guard.clone(), cancel.clone(), aborts.clone());
        let admin = admin_operator_with(&base, &target, Some(&gate))?;
        let cleaner = admin_operator(&base, &target)?;
        let spec = profile.workload.effective_dataset();
        let mut mix = profile.workload.effective_mix();
        // The mix runs on what the service can do.
        let measured_cap = base.info().capability();
        let mut warnings = super::workloads::adapt_mix(&mut mix, &measured_cap, &target.scheme);
        if spec.existing_prefix.is_some() && mix.iter().any(|m| m.op.is_write()) {
            mix.retain(|m| !m.op.is_write());
            warnings.push(
                "`--existing` is read-only: write operations were removed from the mix".into(),
            );
        }
        anyhow::ensure!(
            mix.iter().any(|m| m.weight > 0),
            "{}",
            if spec.existing_prefix.is_some() {
                "the dataset is read-only (existing prefix), but every read operation in the mix has weight 0: give a read/stat/list operation a weight > 0"
            } else {
                "the workload mix needs at least one operation with weight > 0"
            }
        );
        if target.is_network() {
            let http = &profile.operator.http;
            super::operator::check_reachable(&base, &target, http, Some(&gate)).await?;
            super::operator::check_protocol(&base, &target, http, Some(&gate)).await?;
        }
        let needs_objects = mix.iter().any(|m| m.op.needs_dataset() && m.weight > 0);
        if opts.preflight {
            let writes = spec.existing_prefix.is_none()
                && (needs_objects || mix.iter().any(|m| m.weight > 0 && m.op.is_write()));
            // Fail fast: few retries, short timeouts (the admin operator retries for minutes).
            // The probe object is deleted outside the gate, as all test data is.
            let quick = super::operator::preflight_operator(&base, &target, Some(&gate))?;
            let quick_cleaner = super::operator::preflight_operator(&base, &target, None)?;
            crate::guard::preflight(&quick, &quick_cleaner, &run_prefix, writes)
                .await
                .map_err(|e| super::operator::explain_preflight(e, &target))?;
        }
        // A dataset that cannot fit the byte budget is refused before anything is uploaded
        // (9.3.3 started uploading it, and a large enough object aborted the process first).
        // A persisted dataset may already be there, and is then reused, not uploaded: its
        // upload, if it happens, is stopped by the budget call by call.
        if needs_objects
            && spec.existing_prefix.is_none()
            && !spec.persist
            && let Some(max) = opts.guard.as_ref().and_then(|g| g.max_bytes())
        {
            let planned: u64 = (0..spec.objects.max(1))
                .map(|i| spec.size_at(profile.workload.seed, i))
                .fold(0u64, u64::saturating_add);
            if planned > max {
                return Err(crate::errors::OprobeError::new(
                    crate::errors::ErrorCode::SafetyBudgetExceeded,
                    format!(
                        "the dataset alone ({}) does not fit the byte budget ({})",
                        crate::util::fmt_bytes(planned),
                        crate::util::fmt_bytes(max)
                    ),
                )
                .with_hint("lower --objects or --object-size, or raise --max-bytes")
                .into());
            }
        }
        // A prove's later trials read the dataset its first one uploaded: they upload nothing
        // (11.1 charged each of them the whole upload, and stopped the prove early).
        let shared_ready = match opts.dataset_root.as_deref() {
            Some(root) if needs_objects && spec.existing_prefix.is_none() && !spec.persist => {
                let manifest = super::dataset::shared_manifest(root, &spec, profile.workload.seed);
                cleaner.exists(&manifest).await.unwrap_or(false)
            }
            _ => false,
        };
        // So is a dataset whose upload alone would spend the request budget: the run would
        // stop before its window (10.0 P2.2). One request per object, or its parts of ~8 MiB
        // with the multipart upload's create and complete.
        if needs_objects
            && spec.existing_prefix.is_none()
            && !spec.persist
            && !shared_ready
            && let Some(g) = opts.guard.as_ref()
            && let Some(max) = g.max_requests()
        {
            let part = 8u64 << 20;
            let needs: u64 = (0..spec.objects.max(1))
                .map(|i| {
                    let size = spec.size_at(profile.workload.seed, i);
                    match size.div_ceil(part).max(1) {
                        1 => 1,
                        parts => parts + 2,
                    }
                })
                .fold(0u64, u64::saturating_add);
            let left = max.saturating_sub(g.usage().0);
            if needs >= left {
                return Err(crate::errors::OprobeError::new(
                    crate::errors::ErrorCode::SafetyBudgetExceeded,
                    format!(
                        "the dataset upload alone needs {needs} requests, and the request budget leaves {left} of {max}"
                    ),
                )
                .with_hint(format!(
                    "raise --max-requests well above {needs} (`--dry-run` estimates the whole run), or lower --objects"
                ))
                .into());
            }
        }
        let p2 = progress.clone();
        let dataset = Dataset::prepare(
            super::dataset::Via {
                admin: &admin,
                cleaner: &cleaner,
                aborts: &aborts,
            },
            &spec,
            profile.workload.seed,
            (&run_prefix, opts.dataset_root.as_deref()),
            needs_objects,
            &cancel,
            &move |m| p2(Progress::Message(m)),
        )
        .await?;
        // A replay's reads are the recorded ones; its mix only names their kinds.
        if profile.workload.replay.is_none()
            && let Some(OpKind::Read { size: Some(sz) }) = mix
                .iter()
                .map(|m| &m.op)
                .find(|o| matches!(o, OpKind::Read { size: Some(_) }))
            && let Some(min) = dataset.objects.iter().map(|o| o.size).min()
            && sz.0 > min
        {
            warnings.push(format!("range size {sz} exceeds the smallest object ({min} B); those reads become whole-object reads"));
        }
        let max_write = profile
            .workload
            .replay
            .as_ref()
            .and_then(|r| r.plan())
            .map_or_else(
                || super::ops::max_payload(mix.iter().map(|m| &m.op)),
                |plan| plan.max_write(),
            );
        let capability = measured_cap;
        Ok(Self {
            profile,
            target,
            base,
            admin,
            cleaner,
            run_prefix,
            dataset: Arc::new(dataset),
            mix,
            warnings,
            pool: Arc::new(PayloadPool::new(max_write)),
            written: Arc::new(Mutex::new(Vec::new())),
            cancel,
            gate,
            aborts,
            capability,
            trial: AtomicU64::new(0),
            guard: opts.guard,
            trace_max_requests: opts.trace_max_requests,
            last_trace: Mutex::new(None),
            row_sink: Mutex::new(None),
            tail_cut: opts.tail_cut,
        })
    }

    /// Trace rows of the last [`Session::run`] (taken: a second call returns `None`).
    pub fn take_trace(&self) -> Option<TraceRows> {
        self.last_trace
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Stream every row of the next [`Session::run`] window to `sink` (the run file, written
    /// while the run is in progress); the in-memory sample then keeps at most
    /// [`crate::store::runfile::STREAM_MEMORY_ROWS`] rows.
    pub(crate) fn stream_rows(&self, sink: Arc<dyn crate::trace::RowSink>) {
        *self.row_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// The budget guard, when the session has one.
    pub(crate) fn guard(&self) -> Option<&Arc<Guard>> {
        self.guard.as_ref()
    }

    /// What OpenDAL does with `knobs` on this session's service: the write chunk clamped to
    /// its part-size limits.
    pub fn effective_knobs(&self, knobs: &Knobs) -> crate::model::EffectiveKnobs {
        super::stack::effective_knobs(&self.capability, knobs)
    }

    /// Run warmup + one measurement window with `knobs` and return the final snapshot.
    pub async fn run(
        &self,
        knobs: &Knobs,
        opts: &RunOptions,
        progress: Option<ProgressFn>,
    ) -> Result<Snapshot> {
        let trial = self.trial.fetch_add(1, Ordering::Relaxed);
        let recorder = Recorder::new();
        recorder.set_trace_limit(self.trace_max_requests);
        if let Some(sink) = self
            .row_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            recorder.set_row_sink(sink);
            recorder.set_trace_limit(
                self.trace_max_requests
                    .min(crate::store::runfile::STREAM_MEMORY_ROWS),
            );
        }
        // Every request is admitted by the gate before it is sent: in the HTTP transport, or in
        // the `ChargeLayer` beneath an in-process service.
        let tree = opts
            .trace_slow_ops
            .then(|| await_tree::Registry::new(await_tree::Config::default()));
        if let Some(t) = &tree {
            recorder.set_tree_registry(t.clone());
        }
        let mut spec = self.profile.operator.clone();
        knobs.apply_to(&mut spec);
        let op = measured_operator_with(
            &self.base,
            &self.target,
            &spec,
            &recorder,
            tree.clone(),
            self.tail_cut.clone(),
            Some(&self.gate),
        )
        .await?;
        let ctx = Arc::new(OpCtx {
            op,
            picker: Picker::new(
                self.dataset.objects.len(),
                self.profile.workload.effective_access(),
            ),
            dataset: self.dataset.clone(),
            spec,
            pool: self.pool.clone(),
            verify: self.profile.workload.verify,
            recorder: recorder.clone(),
            scratch_prefix: format!("{}writes/t{trial:03}-", self.run_prefix),
            written: self.written.clone(),
            state: super::workloads::WorkloadState::new(self.capability, &self.mix),
            aborts: self.aborts.clone(),
            cancel: self.cancel.clone(),
            service: Default::default(),
        });

        // Background sampler: slow-op call stacks, client CPU/RSS, live snapshots.
        let stop = Arc::new(AtomicBool::new(false));
        let sampler = {
            let stop = stop.clone();
            let rec = recorder.clone();
            let progress = progress.clone();
            let guard = self.guard.clone();
            tokio::spawn(async move {
                let mut cpu = super::procstat::CpuMeter::new();
                let mut tick = tokio::time::interval(Duration::from_millis(20));
                let mut n = 0u64;
                while !stop.load(Ordering::Acquire) {
                    tick.tick().await;
                    n += 1;
                    if let Some(g) = &guard {
                        g.tick();
                    }
                    rec.sample_trees(rec.current_p90_us().max(2_000));
                    rec.sample_series();
                    if n.is_multiple_of(50)
                        && let Some((cpu_ratio, rss)) = cpu.sample()
                    {
                        rec.update_client(cpu_ratio, rss);
                    }
                    if n.is_multiple_of(12)
                        && let Some(cb) = &progress
                    {
                        cb(Progress::Snapshot(Box::new(rec.snapshot())));
                    }
                }
            })
        };

        // A closed loop that ends at its deadline opens its window on a warm-up that goes on:
        // its goodput is what completes between two moments of one steady load. Until 14.0 the
        // warm-up's operations were cut, every worker started at once, and an operation of
        // 140 ms lost 7 % of a 1 s window at its end (a cap read as a cost of 5 %).
        let steady = opts.censor_at_end
            && opts.max_ops.is_none()
            && opts.rate.is_none()
            && self.profile.workload.shape.is_none()
            && self.profile.workload.replay.is_none()
            && !opts.warmup.is_zero();
        // How late that window opened: a client that stood still across the end of the warm-up
        // woke past it, on a Windows runner past the window's own end (a trial of 0 requests),
        // and the recorder watches for stalls only from the opening on.
        let mut opened_late = Duration::ZERO;
        let result = async {
            if steady {
                recorder.set_phase(Phase::Warmup);
                let open = async {
                    let started = Instant::now();
                    tokio::select! {
                        _ = tokio::time::sleep(opts.warmup) => {}
                        _ = self.cancel.cancelled() => {}
                    }
                    recorder.set_phase(Phase::Measure);
                    recorder.watch_client();
                    let late = started.elapsed().saturating_sub(opts.warmup);
                    (super::selfobs::SelfProbe::start(), late)
                };
                let ((probe, late), measured) = tokio::join!(
                    open,
                    self.drive(
                        &ctx,
                        knobs,
                        opts,
                        opts.warmup + opts.duration,
                        None,
                        true,
                        trial,
                        &recorder,
                        tree.as_ref(),
                    )
                );
                opened_late = late;
                let obs = probe.finish(recorder.observer_per_op_us()).await;
                measured?;
                recorder.set_phase(Phase::Verify);
                return Ok::<_, anyhow::Error>(obs);
            }
            if !opts.warmup.is_zero() && !self.cancel.is_cancelled() {
                recorder.set_phase(Phase::Warmup);
                self.drive(
                    &ctx,
                    knobs,
                    opts,
                    opts.warmup,
                    None,
                    false,
                    trial,
                    &recorder,
                    tree.as_ref(),
                )
                .await?;
                // A warmup cut at its deadline dropped its operations, and their uploads abort
                // on their own tasks: they finish before the measured window starts.
                self.aborts.settle(&self.cancel).await;
                // The service is still serving the requests the cut dropped.
                let wait = ctx.service.wait_after_cut();
                if !wait.is_zero() {
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = self.cancel.cancelled() => {}
                    }
                }
            }
            recorder.set_phase(Phase::Measure);
            recorder.watch_client();
            let probe = super::selfobs::SelfProbe::start();
            let measured = self
                .drive(
                    &ctx,
                    knobs,
                    opts,
                    opts.duration,
                    opts.max_ops,
                    true,
                    trial,
                    &recorder,
                    tree.as_ref(),
                )
                .await;
            let obs = probe.finish(recorder.observer_per_op_us()).await;
            measured?;
            recorder.set_phase(Phase::Verify);
            Ok::<_, anyhow::Error>(obs)
        }
        .await;
        stop.store(true, Ordering::Release);
        let _ = sampler.await;
        // Operations that were dropped unfinished abort their uploads on their own tasks:
        // nothing of this window is in flight once they are done.
        self.aborts.settle(&self.cancel).await;
        let obs = result?;
        let mut snap = recorder.snapshot();
        snap.self_obs = Some(obs);
        // A stall, as any in the window: a prove measures the trial again.
        if opened_late >= LATE_WINDOW.min(opts.duration / 2) {
            snap.client.stalled_ms += opened_late.as_secs_f64() * 1e3;
        }
        snap.phase = Phase::Done;
        snap.interrupted = self.cancel.is_cancelled();
        *self.last_trace.lock().unwrap_or_else(|e| e.into_inner()) = Some(recorder.take_trace());
        if let Some(cb) = &progress {
            cb(Progress::Snapshot(Box::new(snap.clone())));
        }
        Ok(snap)
    }

    /// Run one window. When `measured`, the recorder's window is closed at the deadline (or
    /// when the run stops early) so rates cover exactly the window, while operations that
    /// started inside it drain and are still recorded.
    #[allow(clippy::too_many_arguments)]
    async fn drive(
        &self,
        ctx: &Arc<OpCtx>,
        knobs: &Knobs,
        opts: &RunOptions,
        window: Duration,
        max_ops: Option<u64>,
        measured: bool,
        trial: u64,
        recorder: &Arc<Recorder>,
        tree: Option<&await_tree::Registry>,
    ) -> Result<()> {
        // Units that follow one another are done when they are done: a slower turn than the
        // recorded one takes longer for the same work, up to twice as long.
        let plan = (self.profile.workload.replay.as_ref()).and_then(|r| r.plan());
        let follows = plan.is_some_and(|p| p.follows());
        let longest = if follows && measured {
            window * 2
        } else {
            window
        };
        let deadline = Instant::now() + longest;
        let started = Arc::new(AtomicU64::new(0));
        let cum: Vec<(u32, OpKind)> = {
            let mut acc = 0;
            self.mix
                .iter()
                .filter(|m| m.weight > 0)
                .map(|m| {
                    acc += m.weight;
                    (acc, m.op.clone())
                })
                .collect()
        };
        anyhow::ensure!(
            !cum.is_empty(),
            "the workload mix has no operation with weight > 0"
        );
        let total_w = cum.last().map(|c| c.0).unwrap_or(1);
        let cum = Arc::new(cum);
        let pick_kind = move |rng: &mut SmallRng, cum: &Vec<(u32, OpKind)>| -> OpKind {
            let x = rng.random_range(0..total_w);
            cum.iter()
                .find(|(c, _)| x < *c)
                .map(|(_, k)| k.clone())
                .unwrap_or_else(|| cum[0].1.clone())
        };
        let should_stop = {
            let started = started.clone();
            let cancel = self.cancel.clone();
            move || {
                cancel.is_cancelled()
                    || Instant::now() >= deadline
                    || max_ops
                        .map(|m| started.load(Ordering::Relaxed) >= m)
                        .unwrap_or(false)
            }
        };
        let close_window = {
            let rec = recorder.clone();
            move || {
                if measured {
                    rec.close_window(Instant::now().min(deadline));
                }
            }
        };
        // The cancellation stopped work the window still had to do (before its deadline and
        // its last operation): a budget spent then is breached, not just spent.
        let cut_short = {
            let started = started.clone();
            let cancel = self.cancel.clone();
            let guard = self.guard.clone();
            move || {
                if cancel.is_cancelled()
                    && Instant::now() < deadline
                    && !max_ops.is_some_and(|m| started.load(Ordering::Relaxed) >= m)
                    && let Some(g) = &guard
                {
                    g.note_cut_short();
                }
            }
        };
        let seed = self.profile.workload.seed ^ (trial << 32) ^ if measured { 0x5eed } else { 0 };
        // A window that ends at its deadline cuts what is still in flight there: the measured
        // window censors it, and the warmup's operations, never measured, are just dropped.
        let cutoff = (opts.censor_at_end && max_ops.is_none()).then_some(deadline);
        // The warm-up writes keys of its own: a write it dropped at its deadline may still be
        // stored after the window's write to the same key, which verification then read as
        // corrupted.
        let phase_slots = if measured { 0 } else { WARMUP_SLOTS };

        let rate = opts.rate.or_else(|| {
            self.profile
                .workload
                .shape
                .is_some()
                .then(|| self.profile.workload.rate.unwrap_or(0.0))
        });
        match rate {
            None => {
                let mut set = JoinSet::new();
                for w in 0..knobs.concurrency.max(1) {
                    let ctx = ctx.clone();
                    let cum = cum.clone();
                    let stop = should_stop.clone();
                    let close = close_window.clone();
                    let cut = cut_short.clone();
                    let started = started.clone();
                    let rec = recorder.clone();
                    let tree = tree.cloned();
                    set.spawn(async move {
                        let mut rng =
                            SmallRng::seed_from_u64(seed ^ (w as u64).wrapping_mul(0x9E37_79B9));
                        let mut seq = 0u64;
                        while !stop() {
                            // Claim a ticket first so `max_ops` is exact under concurrency.
                            let n = started.fetch_add(1, Ordering::Relaxed);
                            if max_ops.is_some_and(|m| n >= m) {
                                break;
                            }
                            // Window membership is decided here, when the operation is issued:
                            // a ticket under `max_ops` belongs to the window by definition (the
                            // first worker to run out of tickets closes it while others are
                            // still starting theirs).
                            let in_window = measured && (max_ops.is_some() || rec.window_open());
                            let kind = pick_kind(&mut rng, &cum);
                            let slot = (w as u64) * 4 + seq % 4 + phase_slots;
                            seq += 1;
                            run_one(
                                &ctx,
                                &Job::Mix(kind),
                                &mut rng,
                                slot,
                                Instant::now(),
                                cutoff,
                                false,
                                in_window,
                                &rec,
                                tree.as_ref(),
                            )
                            .await;
                            // In-process services (memory://) complete without yielding: let
                            // the runtime run the sampler and cancellation between operations.
                            tokio::task::yield_now().await;
                        }
                        cut();
                        // The first worker to stop ends the window; the rest drain.
                        close();
                    });
                }
                join_workers(set).await?;
                close_window();
            }
            Some(rate) => {
                let conc = knobs.concurrency.max(1);
                let cap = Arc::new(Semaphore::new(conc));
                let slots = SlotPool::new(conc as u64 * 4);
                let wl = &self.profile.workload;
                let t0 = Instant::now();
                let horizon = window.min(deadline.saturating_duration_since(t0));
                let replay = wl
                    .replay
                    .as_ref()
                    .and_then(|r| Some((r, r.plan()?.clone())));
                let mut src = match &replay {
                    Some((r, plan)) => Source::Log {
                        rate,
                        arrivals: crate::replay::Arrivals::new(
                            plan.clone(),
                            r.at.get(),
                            if measured { Duration::ZERO } else { window },
                        ),
                    },
                    None => Source::Clock {
                        clock: super::schedule::ArrivalClock::new(
                            wl.arrivals,
                            wl.shape.clone(),
                            rate,
                            horizon,
                        ),
                        rng: SmallRng::seed_from_u64(seed ^ 0xA771_7A15),
                    },
                };
                // Bounded backlog: an arrival more than `timeout` behind schedule could only
                // time out; such arrivals are dropped (missed, censored) instead of queued.
                let max_queue_delay = knobs.timeout.get().max(Duration::from_secs(1));
                // A constant pace never dispatches faster than itself (GCRA): arrivals that fell
                // behind — the timer woke late, coalesced on macOS, or the process stalled — go
                // out at most `CATCH_UP_BURST` at once and then at the nominal spacing, keeping
                // their intended start (the lag shows in latency; what the window cannot fit
                // is missed). Released all at once, the backlog of a 100 ms stall at 250/s was a
                // burst of 25 requests: more than a service's token bucket allows, so `--rate`
                // advice throttled although the pace was well below the limit. Poisson and
                // shaped schedules keep their own bursts.
                let mut pacer = (wl.arrivals == super::schedule::Arrivals::Constant
                    && wl.shape.is_none()
                    && replay.is_none()
                    && rate.is_finite()
                    && rate > 0.0)
                    .then(|| Duration::try_from_secs_f64(1.0 / rate).ok())
                    .flatten()
                    .map(Pacer::new);
                let mut rng = SmallRng::seed_from_u64(seed);
                let mut missed = 0u64;
                let mut issued = 0u64;
                // Issued operations the cancellation stopped, and a unit's that started after the
                // window or not at all: not operations of the window.
                let stopped = Arc::new(AtomicU64::new(0));
                let mut max_lag = Duration::ZERO;
                let mut set = JoinSet::new();
                let missed_arrival = |at: Instant, now: Instant| {
                    if measured {
                        recorder.record_missed_arrival(
                            at,
                            now.saturating_duration_since(at).as_micros() as u64,
                        );
                    }
                };
                let mut pending = src.next(horizon).map(|(d, op)| (t0 + d, op));
                // The units of a replay in progress, and when the last one ended.
                let (progress, _) = tokio::sync::watch::channel((0usize, t0));
                let progress = Arc::new(progress);
                let mut previous = t0;
                // `pending` holds the next arrival until it is dispatched, so the arrivals still
                // due when the loop stops are counted as missed below.
                'arrivals: while let Some((mut next, mut planned)) = pending {
                    match src.after() {
                        Some(After::Units { running, gap }) => {
                            let mut left = progress.subscribe();
                            tokio::select! {
                                r = left.wait_for(|(n, _)| *n <= running) => {
                                    next = r.map_or(t0, |r| r.1) + gap;
                                }
                                () = tokio::time::sleep_until(deadline.into()) => break,
                                () = self.cancel.cancelled() => break,
                            }
                        }
                        Some(After::Previous(gap)) => next = previous + gap,
                        None => {}
                    }
                    if next >= deadline
                        || self.cancel.is_cancelled()
                        || max_ops.is_some_and(|m| issued >= m)
                    {
                        break;
                    }
                    // Never sleep past the window or through a cancellation: wake at the next
                    // arrival, the deadline, or every 100 ms to check for Ctrl-C / Stop.
                    loop {
                        let now = Instant::now();
                        if now >= next {
                            break;
                        }
                        let wake = next.min(deadline).min(now + Duration::from_millis(100));
                        let left = wake - now;
                        if replay.is_some() && left < PRECISE_WAIT {
                            precise_sleep(left).await;
                        } else if replay.is_some() {
                            tokio::time::sleep_until((wake - PRECISE_WAIT).into()).await;
                        } else {
                            tokio::time::sleep_until(wake.into()).await;
                        }
                        // (An arrival due before the deadline still starts when the timer wakes
                        // a little after it.)
                        if self.cancel.is_cancelled() {
                            break 'arrivals;
                        }
                    }
                    // Wait for a free slot (wrk2-style): the arrival stays queued and its latency
                    // keeps counting from the intended start, so saturation shows in latency.
                    let permit = loop {
                        if let Ok(p) = cap.clone().try_acquire_owned() {
                            break p;
                        }
                        let now = Instant::now();
                        if now >= deadline || self.cancel.is_cancelled() {
                            break 'arrivals;
                        }
                        let wake = deadline.min(now + Duration::from_millis(100));
                        tokio::select! {
                            p = cap.clone().acquire_owned() => {
                                break p.context("open-loop slot semaphore closed")?;
                            }
                            _ = tokio::time::sleep_until(wake.into()) => {}
                        }
                    };
                    while let Some(r) = set.try_join_next() {
                        worker_result(r)?;
                    }
                    if let Some(pacer) = pacer.as_mut() {
                        if let Some(allowed) = pacer.earliest() {
                            loop {
                                let now = Instant::now();
                                if now >= allowed {
                                    break;
                                }
                                if now >= deadline || self.cancel.is_cancelled() {
                                    drop(permit);
                                    break 'arrivals;
                                }
                                let wake =
                                    allowed.min(deadline).min(now + Duration::from_millis(100));
                                tokio::time::sleep_until(wake.into()).await;
                            }
                        }
                        pacer.dispatched(Instant::now());
                    }
                    // Arrivals too far behind are dropped: each is missed, with its wait so far
                    // as the lower bound of its latency.
                    let now = Instant::now();
                    while now.saturating_duration_since(next) > max_queue_delay {
                        // However many arrivals a stall left behind, a stop is heard here
                        // (9.3.3 counted them without awaiting, deaf to Ctrl-C).
                        if self.cancel.is_cancelled() {
                            break 'arrivals;
                        }
                        if missed % 4096 == 4095 {
                            tokio::task::yield_now().await;
                        }
                        for _ in 0..src.ops_of(planned) {
                            missed += 1;
                            missed_arrival(next, now);
                        }
                        match src.next(horizon) {
                            Some((d, op)) if t0 + d < deadline => {
                                (next, planned) = (t0 + d, op);
                            }
                            Some((d, op)) => {
                                pending = Some((t0 + d, op));
                                break 'arrivals;
                            }
                            None => {
                                pending = None;
                                break 'arrivals;
                            }
                        }
                    }
                    max_lag = max_lag.max(next.elapsed());
                    previous = next;
                    let ops = src.ops_of(planned);
                    started.fetch_add(ops, Ordering::Relaxed);
                    issued += ops;
                    let job = match (&replay, planned) {
                        (Some((_, plan)), Some(Arrival::Unit(u))) => {
                            let unit = UnitRun {
                                ctx: ctx.clone(),
                                plan: plan.clone(),
                                unit: u,
                                slots: slots.clone(),
                                phase_slots,
                                // It ends whole, a while past the window's end if need be: cut
                                // there, the slowest units would have no duration.
                                cutoff: cutoff.map(|at| at + plan.unit_grace()),
                                in_window: measured && recorder.window_open(),
                                rec: recorder.clone(),
                                tree: tree.cloned(),
                                cancel: self.cancel.clone(),
                            };
                            let (stopped, seed) = (stopped.clone(), rng.random());
                            let progress = progress.clone();
                            progress.send_modify(|p| p.0 += 1);
                            set.spawn(async move {
                                let n = unit.run(next, seed).await;
                                progress.send_modify(|p| *p = (p.0 - 1, Instant::now()));
                                stopped.fetch_add(n, Ordering::Relaxed);
                                drop(permit);
                            });
                            pending = src.next(horizon).map(|(d, op)| (t0 + d, op));
                            continue;
                        }
                        (Some((_, plan)), Some(Arrival::Op(i))) => Job::Replay(plan.clone(), i),
                        _ => Job::Mix(pick_kind(&mut rng, &cum)),
                    };
                    let mut op_rng = SmallRng::seed_from_u64(rng.random());
                    let lease = slots.take();
                    let ctx = ctx.clone();
                    let rec = recorder.clone();
                    let tree = tree.cloned();
                    let intended = next;
                    // Decided at dispatch: the task may start after the window closed.
                    let in_window = measured && rec.window_open();
                    let stopped = stopped.clone();
                    set.spawn(async move {
                        let outcome = run_one(
                            &ctx,
                            &job,
                            &mut op_rng,
                            lease.1 + phase_slots,
                            intended,
                            cutoff,
                            true,
                            in_window,
                            &rec,
                            tree.as_ref(),
                        )
                        .await;
                        if outcome == Outcome::Stopped {
                            stopped.fetch_add(1, Ordering::Relaxed);
                        }
                        drop(lease);
                        drop(permit);
                    });
                    pending = src.next(horizon).map(|(d, op)| (t0 + d, op));
                }
                if pending.is_some() {
                    cut_short();
                }
                // What followed what was in progress was due at no time of its own: nothing was
                // missed. The window is the part of the log replayed: it ends with it, however
                // soon a faster operator gets there.
                if follows {
                    pending = None;
                    let mut left = progress.subscribe();
                    tokio::select! {
                        _ = left.wait_for(|(n, _)| *n == 0) => {}
                        () = tokio::time::sleep_until(deadline.into()) => {}
                        () = self.cancel.cancelled() => {}
                    }
                }
                // The schedule has no arrival left in the window: the window still runs to
                // its deadline (9.3.3 closed it at the last arrival, so `--rate 2 -d 2s` had a
                // 1.5 s window and reported 2.66 ops/s, and `--rate 0.001` reported 1000 ops/s).
                if !follows && !max_ops.is_some_and(|m| issued >= m) {
                    while !self.cancel.is_cancelled() {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let wake = deadline.min(now + Duration::from_millis(100));
                        tokio::time::sleep_until(wake.into()).await;
                    }
                }
                // A stopped run's window ends when it was stopped, not when the loop noticed
                // (up to 100 ms later): an arrival due in between was never the run's to miss
                // (9.5 C6: it counted as missed, at a latency of 1 µs).
                let window_end = Instant::now()
                    .min(deadline)
                    .min(self.cancel.cancelled_at().unwrap_or(deadline));
                close_window();
                // Arrivals that were due inside the window but never started: censored at
                // (window end − intended start).
                if !max_ops.is_some_and(|m| issued >= m) {
                    while let Some((at, op)) = pending.filter(|(t, _)| *t < window_end) {
                        for _ in 0..src.ops_of(op) {
                            missed += 1;
                            missed_arrival(at, window_end);
                        }
                        pending = src.next(horizon).map(|(d, op)| (t0 + d, op));
                    }
                }
                join_workers(set).await?;
                if measured {
                    // What the cancellation stopped, or a unit did not do in the window, is in
                    // none of the window's numbers (it neither completed nor failed, and it did
                    // not wait unserved either): the arrivals of the window are its operations
                    // and its missed arrivals. 9.2 counted the stopped ones as issued, so an
                    // interrupted run reported more arrivals, and a higher achieved rate, than
                    // its operations add up to.
                    let issued = issued - stopped.load(Ordering::Relaxed);
                    recorder.set_open_loop(OpenLoopStats {
                        target_rate: src.mean_rate(horizon, issued + missed),
                        achieved_rate: issued as f64
                            / window_end
                                .saturating_duration_since(t0)
                                .as_secs_f64()
                                .max(1e-3),
                        missed,
                        max_schedule_lag_ms: max_lag.as_secs_f64() * 1000.0,
                        arrivals: src.label(),
                        intended_count: issued + missed,
                        ..Default::default()
                    });
                }
            }
        }
        Ok(())
    }

    /// Re-read sampled written objects and compare CRC32C (via the untraced admin operator).
    pub async fn verify_writes(&self, recorder: Option<&Recorder>) -> (u64, u64) {
        let items: Vec<(String, u32)> = self.written.lock().map(|w| w.clone()).unwrap_or_default();
        let (mut ok, mut bad) = (0, 0);
        // The re-read is charged to the budgets, but it is no work the run had to do: what
        // the budget has no room for stays unverified, and the run stays whole.
        if let Some(g) = &self.guard {
            g.optional_work();
        }
        for (path, crc) in items {
            if self.guard.as_ref().is_some_and(|g| g.tripped()) {
                break;
            }
            if let Ok(buf) = self.admin.read(&path).await {
                let got = buf
                    .clone()
                    .fold(0u32, |a, c| crate::util::crc32c_append(a, &c));
                if got == crc {
                    ok += 1;
                } else {
                    bad += 1;
                }
                if let Some(r) = recorder {
                    r.record_integrity(got == crc);
                }
            }
        }
        (ok, bad)
    }

    /// Delete everything this session wrote (unless disabled) and verify. Multipart uploads
    /// still being aborted are awaited first, whatever the cleanup setting: an upload in
    /// progress is never test data to keep. The wait is bounded once the run is cancelled
    /// ([`super::upload::SETTLE_GRACE`]); the uploads that could not be aborted, or could not
    /// be waited for, are named in the summary's error.
    /// The paths of the uploads that could not be aborted (named in [`Self::close`]'s error).
    pub(crate) fn unaborted_uploads(&self) -> Vec<String> {
        self.aborts.unaborted()
    }

    pub async fn close(&self) -> CleanupSummary {
        self.aborts.settle(&self.cancel).await;
        let mut s = self.delete_test_data().await;
        if let Some(e) = self.aborts.failure() {
            s.error = Some(match s.error.take() {
                Some(other) => format!("{other}; {e}"),
                None => e,
            });
        }
        s
    }

    async fn delete_test_data(&self) -> CleanupSummary {
        if !self.profile.workload.cleanup {
            return CleanupSummary {
                enabled: false,
                prefix: self.run_prefix.clone(),
                kept_dataset: Some(self.dataset.prefix.clone()),
                ..Default::default()
            };
        }
        if self.dataset.read_only {
            // Read-only benchmark of existing data: nothing was written.
            return CleanupSummary {
                enabled: true,
                prefix: self.run_prefix.clone(),
                verified: true,
                kept_dataset: Some(self.dataset.prefix.clone()),
                ..Default::default()
            };
        }
        let mut s = delete_prefix(&self.cleaner, &self.run_prefix).await;
        if self.dataset.preexisting {
            s.kept_dataset = Some(self.dataset.prefix.clone());
        }
        s
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_one(
    ctx: &Arc<OpCtx>,
    job: &Job,
    rng: &mut SmallRng,
    slot: u64,
    intended: Instant,
    cutoff: Option<Instant>,
    open_loop: bool,
    measured: bool,
    rec: &Arc<Recorder>,
    tree: Option<&await_tree::Registry>,
) -> Outcome {
    // The operation starts now: the timeline, the trace row and the request offsets count from
    // here (W10: 9.0 stamped an open-loop operation at its intended start, so a backlog piled
    // every operation into the first seconds). Its latency still counts from the intended
    // start (no coordinated omission), and the `schedule` stage — how late it started — is
    // queue time.
    let started = Instant::now();
    let schedule_us =
        open_loop.then(|| started.saturating_duration_since(intended).as_micros() as u64);
    // `measured`: the caller decided, when it issued the operation, that it belongs to the
    // measurement window.
    let scope = OpScope::new_at(measured && rec.is_measuring(), started, Some(rec.clone()));
    let measured = scope.measured;
    let name = match job {
        Job::Mix(kind) => verb(kind),
        Job::Replay(plan, i) | Job::Step(plan, i) => planned_verb(&plan.ops[*i].kind),
    };
    rec.op_started_at(scope.id, started);
    let mut key = String::new();
    let fut = scope.run(async {
        match job {
            Job::Mix(kind) => execute(ctx, kind, rng, slot, &mut key).await,
            Job::Replay(plan, i) | Job::Step(plan, i) => {
                execute_planned(ctx, &plan.ops[*i].kind, rng, slot, &mut key).await
            }
        }
    });
    let fut = async {
        match tree {
            Some(reg) => {
                scope.set_tree_registry(reg.clone());
                reg.register(scope.id, name).instrument(fut).await
            }
            None => fut.await,
        }
    };
    // A window that opened on a warm-up still at work (a closed-loop trial) measures what ends
    // in it, whenever it began.
    // (Not a step of a unit: it is of the window its unit started in.)
    let ends_in = cutoff.is_some() && !matches!(job, Job::Step(..));
    let measured = || measured || (ends_in && rec.is_measuring());
    // Cut at `cutoff`: the operation is dropped where it is (its requests are cancelled as a
    // timeout cancels them) and its latency is censored there, a lower bound.
    let res = match cutoff {
        Some(at) => match tokio::time::timeout_at(at.into(), fut).await {
            Ok(r) => r,
            Err(_) => {
                let lower_us = at.saturating_duration_since(intended).as_micros() as u64;
                rec.censor_op(measured(), scope.id, lower_us, &scope.take());
                ctx.service.note_cut();
                return Outcome::Censored;
            }
        },
        None => fut.await,
    };
    let latency_us = intended.elapsed().as_micros() as u64;
    // An operation that ended in an error after the run was cancelled was stopped (the gate
    // refused or cut its requests): it did not fail, and it did not complete. It is not an
    // operation of the window.
    let outcome = if res.is_err() && ctx.cancel.is_cancelled() {
        Outcome::Stopped
    } else {
        Outcome::Ended
    };
    let measured = measured() && outcome == Outcome::Ended;
    let (lr, lw, error) = match res {
        Ok(o) => (o.logical_read, o.logical_write, None),
        Err(e) => {
            let status = scope.with(|d| d.requests.last().map(|r| r.status));
            (0, 0, Some(error_class(&e, status)))
        }
    };
    let data = scope.take();
    ctx.service.served(&data.requests);
    let name = if name == "write"
        && data.requests.iter().any(|r| {
            matches!(
                r.api,
                crate::trace::Api::UploadPart
                    | crate::trace::Api::CreateMultipart
                    | crate::trace::Api::CompleteMultipart
            )
        }) {
        "write.multipart"
    } else {
        name
    };
    rec.complete_op(
        measured,
        OpCompletion {
            verb: name,
            op_id: scope.id,
            started,
            latency_us,
            logical_read: lr,
            logical_write: lw,
            error,
            key,
            data,
            schedule_us,
        },
    );
    outcome
}

/// What became of an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// It ran to its end: it completed or it failed.
    Ended,
    /// The run's cancellation stopped it.
    Stopped,
    /// The window ended first ([`RunOptions::censor_at_end`]): its latency is censored.
    Censored,
}

/// What one arrival runs: an operation of the mix, or one of a recorded workload.
enum Job {
    Mix(OpKind),
    Replay(Arc<crate::replay::ReplayPlan>, usize),
    /// An operation of a unit of work.
    Step(Arc<crate::replay::ReplayPlan>, usize),
}

/// Wait `left` (under [`PRECISE_WAIT`]) on the system's timer: the runtime's wakes on whole
/// milliseconds, up to one late, a lateness the recorded application did not have.
///
/// macOS puts a sleeping thread off: waits of 1 to 2 ms ended 3 to 6 ms late (the median). The runtime's timer ends about one late there, so a wait that sleeps until
/// one before is nearly due when it wakes, and the rest of it is spent yielding.
async fn precise_sleep(left: Duration) {
    if cfg!(target_os = "macos") {
        let due = Instant::now() + left;
        while Instant::now() < due {
            tokio::task::yield_now().await;
        }
    } else {
        let _ = tokio::task::spawn_blocking(move || std::thread::sleep(left)).await;
    }
}

/// Wait until `due`; a wait shorter than a thread's wake-up is none.
async fn wait_until(due: Instant) {
    loop {
        let left = due.saturating_duration_since(Instant::now());
        if left < Duration::from_micros(50) {
            return;
        }
        if left < PRECISE_WAIT {
            return precise_sleep(left).await;
        }
        tokio::time::sleep_until((due - PRECISE_WAIT).into()).await;
        // The runtime's timer may wake a little early for its wheel's tick.
        tokio::task::yield_now().await;
    }
}

/// One unit of recorded work replayed: it starts when it was recorded to, and each of its
/// operations when as many of the unit's operations have ended as had when it was recorded,
/// plus the time the application then took itself.
struct UnitRun {
    ctx: Arc<OpCtx>,
    plan: Arc<crate::replay::ReplayPlan>,
    unit: usize,
    slots: Arc<SlotPool>,
    phase_slots: u64,
    cutoff: Option<Instant>,
    in_window: bool,
    rec: Arc<Recorder>,
    tree: Option<await_tree::Registry>,
    cancel: Cancel,
}

impl UnitRun {
    /// Wait until `due`, the application's own time: `false` when the run was stopped, or the
    /// unit's time was up, before.
    async fn waited(&self, due: Instant) -> bool {
        let at = self.cutoff.map_or(due, |at| at.min(due));
        tokio::select! {
            () = wait_until(at) => {}
            () = self.cancel.cancelled() => {}
        }
        !self.cancel.is_cancelled() && self.cutoff.is_none_or(|at| Instant::now() < at)
    }

    /// Returns how many of its operations are not of the window: they started after it closed,
    /// or the end of the run or of the unit's time kept them from running or stopped them.
    async fn run(self, start: Instant, seed: u64) -> u64 {
        use futures::stream::{FuturesUnordered, StreamExt};
        let planned = &self.plan.units[self.unit];
        let unit = crate::trace::Unit::start(planned.label.clone(), start, self.in_window);
        let past_end = || self.cutoff.is_some_and(|at| Instant::now() >= at);
        let (whole, counted, cut) = unit
            .run(async {
                let mut running = FuturesUnordered::new();
                let mut ends = vec![start];
                let (mut ended, mut counted) = (0u64, 0u64);
                let mut steps = planned.steps.iter().enumerate().peekable();
                loop {
                    while let Some((n, s)) = steps.next_if(|(_, s)| s.after < ends.len()) {
                        let due = ends[s.after] + s.gap;
                        let this = &self;
                        running.push(async move {
                            if !this.waited(due).await {
                                return (Outcome::Stopped, false);
                            }
                            let lease = this.slots.take();
                            let measured = this.in_window && this.rec.window_open();
                            let outcome = run_one(
                                &this.ctx,
                                &Job::Step(this.plan.clone(), s.op),
                                &mut SmallRng::seed_from_u64(seed ^ (n as u64) << 32),
                                lease.1 + this.phase_slots,
                                due,
                                this.cutoff,
                                true,
                                measured,
                                &this.rec,
                                this.tree.as_ref(),
                            )
                            .await;
                            (outcome, measured)
                        });
                    }
                    match running.next().await {
                        Some((o, measured)) => {
                            ended += u64::from(o != Outcome::Stopped);
                            counted += u64::from(measured && o != Outcome::Stopped);
                            ends.push(Instant::now());
                        }
                        None => break,
                    }
                }
                let last = ends[ends.len() - 1];
                let whole =
                    ended == planned.steps.len() as u64 && self.waited(last + planned.tail).await;
                (whole, counted, past_end())
            })
            .await;
        // One cut at the grace's end is kept: its duration so far is a lower bound.
        unit.end(!whole && !cut);
        planned.steps.len() as u64 - counted
    }
}

/// Where open-loop arrivals come from: a rate (constant, Poisson, shaped), the operation
/// picked from the mix at dispatch; or a recorded workload, whose arrivals name theirs.
enum Source {
    Clock {
        clock: super::schedule::ArrivalClock,
        rng: SmallRng,
    },
    Log {
        arrivals: crate::replay::Arrivals,
        rate: f64,
    },
}

impl Source {
    /// The next arrival (offset from the window start, and the operation it names) before
    /// `horizon`.
    fn next(&mut self, horizon: Duration) -> Option<(Duration, Option<Arrival>)> {
        match self {
            Self::Clock { clock, rng } => clock.next(rng, horizon).map(|d| (d, None)),
            Self::Log { arrivals, .. } => arrivals.next(horizon).map(|(d, i)| (d, Some(i))),
        }
    }

    /// What the arrival [`Self::next`] returned last waits for, when it is not a time.
    fn after(&self) -> Option<After> {
        match self {
            Self::Clock { .. } => None,
            Self::Log { arrivals, .. } => arrivals.after(),
        }
    }

    /// The operations arrival `a` brings.
    fn ops_of(&self, a: Option<Arrival>) -> u64 {
        match (self, a) {
            (Self::Log { arrivals, .. }, Some(Arrival::Unit(u))) => arrivals.unit_ops(u),
            _ => 1,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Clock { clock, .. } => clock.label(),
            Self::Log { .. } => "replay".into(),
        }
    }

    /// The mean intended rate over the window (the target rate of a shaped schedule).
    fn mean_rate(&self, window: Duration, intended: u64) -> f64 {
        let clock = match self {
            Self::Clock { clock, .. } => clock,
            Self::Log { rate, .. } if window.is_zero() => return *rate,
            Self::Log { .. } => return intended as f64 / window.as_secs_f64(),
        };
        let steps = 200u32;
        if window.is_zero() {
            return clock.rate_at(Duration::ZERO);
        }
        let dt = window / steps;
        (0..steps)
            .map(|i| clock.rate_at(dt * i + dt / 2))
            .sum::<f64>()
            / f64::from(steps)
    }
}

/// How long before an arrival of a replay its wait moves from the runtime's timer to the
/// system's.
const PRECISE_WAIT: Duration = Duration::from_millis(if cfg!(target_os = "macos") { 1 } else { 2 });

/// Arrivals that fell behind a constant pace go out at most this many at once.
const CATCH_UP_BURST: u32 = 4;

/// How late a timer may wake, with margin (Tokio's timer ticks in milliseconds, and a busy
/// runtime wakes later). A pace faster than this dispatches every arrival due at each wake:
/// held to [`CATCH_UP_BURST`], 9.3.3 reached about 4 000 of `--rate 20000`, and reported the
/// shortfall as latency and missed arrivals. (At 2 ms the schedule still lagged 15 ms behind
/// at 20 000/s; at 5 ms a constant pace keeps up as well as Poisson arrivals do.)
const TIMER_RESOLUTION: Duration = Duration::from_millis(5);

/// The dispatch shaper of a constant pace (GCRA): the next dispatch may happen at the
/// theoretical arrival time less `CATCH_UP_BURST − 1` gaps. On-time arrivals (one per gap) are
/// never held; a backlog left by a late timer or a stall leaves in a burst of at most
/// `CATCH_UP_BURST`, then at the nominal spacing.
#[derive(Clone, Copy, Debug)]
struct Pacer {
    gap: Duration,
    /// Dispatches that may leave at once: [`CATCH_UP_BURST`], or the arrivals due in one
    /// [`TIMER_RESOLUTION`] when the pace is faster than the timer can wake for each.
    burst: u32,
    tat: Option<Instant>,
}

impl Pacer {
    fn new(gap: Duration) -> Self {
        let per_wake = (TIMER_RESOLUTION.as_secs_f64() / gap.as_secs_f64().max(1e-9)).ceil();
        Self {
            gap,
            burst: CATCH_UP_BURST.max(per_wake.min(f64::from(u32::MAX)) as u32),
            tat: None,
        }
    }

    /// The earliest time the next dispatch may happen (`None`: now).
    fn earliest(&self) -> Option<Instant> {
        let tolerance = self.gap.saturating_mul(self.burst - 1);
        self.tat.map(|t| t.checked_sub(tolerance).unwrap_or(t))
    }

    fn dispatched(&mut self, now: Instant) {
        self.tat = Some(self.tat.map_or(now, |t| t.max(now)) + self.gap);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// A replay keeps the recorded pauses, also those shorter than the runtime's tick (macOS
    /// ended them 3 to 6 ms late).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_wait_ends_when_it_is_due() {
        let mut late = Vec::new();
        for i in 0..100u64 {
            let due =
                Instant::now() + Duration::from_micros([300, 1000, 1900, 3500][i as usize % 4]);
            wait_until(due).await;
            late.push(Instant::now().saturating_duration_since(due));
        }
        late.sort();
        // Windows steps its clock by 16 ms.
        let bound = Duration::from_millis(if cfg!(windows) { 20 } else { 2 });
        assert!(
            late[50] < bound,
            "median {:?}, p90 {:?}",
            late[50],
            late[90]
        );
    }

    #[test]
    fn a_paced_backlog_leaves_in_a_small_burst_then_at_the_pace() {
        let gap = Duration::from_millis(4);
        let mut p = Pacer::new(gap);
        let t = Instant::now();
        // On time: one arrival per gap is never held.
        for k in 0..10u32 {
            let now = t + gap * k;
            assert!(p.earliest().is_none_or(|e| e <= now), "{k}");
            p.dispatched(now);
        }
        // A 100 ms stall leaves 25 arrivals due at once: 4 go now, then one per gap.
        let woke = t + gap * 10 + Duration::from_millis(100);
        let mut at = Vec::new();
        for _ in 0..25 {
            let when = p.earliest().map_or(woke, |e| e.max(woke));
            p.dispatched(when);
            at.push(when);
        }
        assert!(at[..4].iter().all(|w| *w == woke), "{at:?}");
        for w in at[4..].windows(2) {
            assert_eq!(w[1] - w[0], gap);
        }
    }
    /// E1: a pace faster than the timer keeps up: each wake dispatches what is due.
    #[test]
    fn a_pace_faster_than_the_timer_keeps_up() {
        let gap = Duration::from_micros(50); // 20 000/s
        let mut p = Pacer::new(gap);
        let t = Instant::now();
        let mut sent = 0u32;
        // The timer wakes once a millisecond: 20 arrivals are due at each wake.
        for ms in 0..100u32 {
            let now = t + Duration::from_millis(u64::from(ms));
            while p.earliest().is_none_or(|e| e <= now) && sent < (ms + 1) * 20 {
                p.dispatched(now);
                sent += 1;
            }
        }
        assert_eq!(sent, 2_000, "every arrival due went out");
        // A slow pace keeps the small catch-up burst.
        assert_eq!(Pacer::new(Duration::from_millis(4)).burst, CATCH_UP_BURST);
    }
    use crate::config::Arrivals;

    fn quiet() -> ProgressFn {
        Arc::new(|_| {})
    }

    fn profile(url: &str) -> Profile {
        let mut p = Profile::from_url(url);
        p.workload.preset = crate::config::Preset::ListStat;
        p.workload.dataset = Some(crate::config::DatasetSpec {
            objects: 4,
            object_size: crate::util::ByteSize::kib(4),
            ..Default::default()
        });
        p.workload.verify = false;
        p.workload.concurrency = 1;
        p
    }

    /// P1 (11.1 review): a prove's later trials read the dataset its first trial uploaded,
    /// and are not refused for an upload they do not make. 11.1 charged each of them the
    /// whole upload against `--max-requests` and stopped the prove early.
    #[tokio::test]
    async fn a_trial_on_a_shared_dataset_is_not_charged_its_upload() {
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", crate::lab::LabConfig::default())
            .await
            .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.dataset.as_mut().unwrap().objects = 30;
        let guard = crate::guard::Guard::new(crate::guard::Budgets {
            max_requests_count: Some(60),
            ..Default::default()
        });
        let opts = || SessionOptions {
            guard: Some(guard.clone()),
            dataset_root: Some("oprobe-run-01SHARED/dataset/".to_owned()),
            ..Default::default()
        };
        let first = Session::open_with(p.clone(), Cancel::new(), quiet(), opts())
            .await
            .unwrap();
        first.close().await;
        assert!(guard.usage().0 > 30, "{:?}", guard.usage());
        let second = Session::open_with(p, Cancel::new(), quiet(), opts()).await;
        let second = second.expect("the second trial uploads nothing");
        second.close().await;
        assert!(guard.usage().0 < 60, "{:?}", guard.usage());
    }

    fn opts(ms: u64, rate: Option<f64>) -> RunOptions {
        RunOptions {
            duration: Duration::from_millis(ms),
            warmup: Duration::from_millis(if rate.is_none() { 100 } else { 0 }),
            max_ops: None,
            rate,
            trace_slow_ops: false,
            censor_at_end: false,
        }
    }

    /// 14.0: a trial's window opens on the warm-up's load, still at work: the operations that
    /// end in it are its operations, as those its end cuts are not. Without them an operation of
    /// 400 ms lost 40 % of a 1 s window.
    #[tokio::test]
    async fn a_trial_counts_what_ends_in_its_window() {
        let lab = crate::lab::LabServer::spawn(
            "127.0.0.1:0",
            crate::lab::LabConfig {
                base_ttfb_delay: Duration::from_millis(400),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.concurrency = 4;
        p.workload.mix = vec![crate::config::OpSpec {
            weight: 1,
            op: crate::config::OpKind::Read { size: None },
        }];
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let mut o = opts(1_000, None);
        // Ended operations at 0.4, 0.8, 1.2 s and on; the window opens at 0.6 s.
        o.warmup = Duration::from_millis(600);
        o.censor_at_end = true;
        let snap = s.run(&knobs, &o, None).await.unwrap();
        s.close().await;
        // 0.8, 1.2 and, on a quick machine, 1.6 s: the first four began in the warm-up.
        assert!(snap.summary.ops >= 8, "{:?}", snap.summary);
        assert!(snap.summary.censored_ops >= 1, "{:?}", snap.summary);
        assert!((snap.elapsed_s - 1.0).abs() < 0.2, "{}", snap.elapsed_s);
    }

    /// 14.0: a client that stands still from the warm-up to past the window's end measured
    /// nothing, and says that it stalled: the trial read as one of an operator that serves
    /// nothing, and ended the proof.
    #[tokio::test]
    async fn a_stall_across_the_opening_of_the_window_is_a_stall() {
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", crate::lab::LabConfig::default())
            .await
            .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.concurrency = 4;
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let mut o = opts(300, None);
        o.warmup = Duration::from_millis(300);
        o.censor_at_end = true;
        // One thread runs everything here: this block is the whole client's.
        let block = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            std::thread::sleep(Duration::from_millis(700));
        };
        let (snap, ()) = tokio::join!(s.run(&knobs, &o, None), block);
        s.close().await;
        let snap = snap.unwrap();
        assert!(snap.client.stalled_ms >= 400.0, "{:?}", snap.client);
    }

    /// v10 P1.1: a prove trial ends at its window. An operation still in flight at the deadline
    /// is cut and censored there (a lower bound), and the window does not wait for it.
    #[tokio::test]
    async fn a_window_that_censors_at_its_end_does_not_wait_for_stragglers() {
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", crate::lab::LabConfig::default())
            .await
            .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.concurrency = 4;
        p.operator.set("layers.retry", "off").unwrap();
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        // Every 2nd request answers after 5 s, once the dataset is in place.
        lab.update_faults(crate::lab::LabConfig {
            straggler_every_n: 2,
            straggler_delay: Duration::from_secs(5),
            ..Default::default()
        });
        let knobs = Knobs::of(&s.profile);
        let mut o = opts(400, None);
        // The warmup ends at its deadline too: its operations are not measured, and draining
        // them (a 1 s retry backoff doubling) took most of a 1 s trial's 3 s overhead.
        o.warmup = Duration::from_millis(300);
        o.censor_at_end = true;
        let t = Instant::now();
        let snap = s.run(&knobs, &o, None).await.unwrap();
        let took = t.elapsed();
        lab.update_faults(crate::lab::LabConfig::default());
        s.close().await;
        assert!(took < Duration::from_secs(3), "the window waited: {took:?}");
        assert!(snap.summary.censored_ops >= 1, "{:?}", snap.summary);
        assert_eq!(snap.summary.inflight_ops, 0, "{:?}", snap.summary);
        // A censored latency is the time to the deadline: the tail is a lower bound near it.
        assert!(
            snap.summary.latency.max >= 250.0,
            "{:?}",
            snap.summary.latency
        );
        assert!(
            snap.summary.latency.max < 2_000.0,
            "{:?}",
            snap.summary.latency
        );
    }

    /// v10 P1.1: a cut warmup does not throttle the measured window. What the warmup cut at
    /// its deadline goes on at the service: the writes abort their uploads on tasks of their
    /// own, and the requests the client dropped are still being served. A measured window that
    /// started at once met both past the operator's in-flight cap, and a cap at
    /// `lab://throttle`'s limit of 8 was throttled in some trials (up to 5 % of a 1 s trial's
    /// requests), so a prove sized the cap one below the limit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cut_warmup_leaves_the_service_settled_for_the_window() {
        let lab =
            crate::lab::LabServer::spawn("127.0.0.1:0", crate::lab::Scenario::Throttle.config())
                .await
                .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        // Writes: a cut write aborts its upload on a task of its own.
        p.workload.preset = crate::config::Preset::SmallFiles;
        p.workload.concurrency = 64;
        p.operator.set("layers.retry", "off").unwrap();
        p.operator.set("layers.concurrent_limit.http", "8").unwrap();
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let mut o = opts(1000, None);
        o.warmup = Duration::from_millis(300);
        o.censor_at_end = true;
        let mut ratios = Vec::new();
        for _ in 0..6 {
            let snap = s.run(&knobs, &o, None).await.unwrap();
            ratios.push(snap.summary.throttled_request_ratio);
        }
        s.close().await;
        assert!(ratios.iter().all(|r| *r == 0.0), "throttled: {ratios:?}");
    }

    /// 9.5 C1: a write the client timed out but the server stored is not `corrupted`. Writes
    /// reuse their slot's key; before 9.5 a failed write kept the slot's previous CRC, and the
    /// re-read found the new bytes (the lab's straggler stores first, then delays the answer).
    #[tokio::test]
    async fn a_stored_write_that_timed_out_is_not_corrupted() {
        for every in [3usize, 9] {
            let lab = crate::lab::LabServer::spawn(
                "127.0.0.1:0",
                crate::lab::LabConfig {
                    straggler_every_n: every,
                    straggler_delay: Duration::from_millis(400),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let mut p = lab.profile("b");
            p.workload = profile("memory://").workload;
            p.workload.verify = true;
            p.workload.mix = vec![crate::config::OpSpec {
                weight: 1,
                op: crate::config::OpKind::Write {
                    size: crate::util::ByteSize::kib(16),
                },
            }];
            p.operator.set("layers.retry", "off").unwrap();
            p.operator.set("layers.timeout.io", "100ms").unwrap();
            p.operator.set("layers.timeout.op", "100ms").unwrap();
            let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
            let knobs = Knobs::of(&s.profile);
            let mut o = opts(5_000, None);
            o.max_ops = Some(12);
            let snap = s.run(&knobs, &o, None).await.unwrap();
            assert!(
                snap.summary.failed_ops > 0,
                "a straggler timed out: {every}"
            );
            let (ok, bad) = s.verify_writes(None).await;
            assert_eq!(bad, 0, "straggler every {every}: {ok} verified");
            s.close().await;
        }
    }

    /// 11.1 review: the warm-up writes keys of its own. A write it dropped at its deadline
    /// (`censor_at_end`) may be stored after the window wrote the same key, and the re-read
    /// then called the window's write corrupted.
    #[tokio::test]
    async fn the_warmup_never_writes_the_windows_keys() {
        let mut p = profile("memory://");
        p.workload.verify = true;
        p.workload.mix = vec![crate::config::OpSpec {
            weight: 1,
            op: crate::config::OpKind::Write {
                size: crate::util::ByteSize::kib(1),
            },
        }];
        for rate in [None, Some(200.0)] {
            let s = Session::open(p.clone(), Cancel::new(), quiet())
                .await
                .unwrap();
            let knobs = Knobs::of(&s.profile);
            let mut o = opts(150, rate);
            o.warmup = Duration::from_millis(100);
            s.run(&knobs, &o, None).await.unwrap();
            let written: Vec<String> = s
                .written
                .lock()
                .unwrap()
                .iter()
                .map(|w| w.0.clone())
                .collect();
            let warm = |p: &String| p.contains(&format!("w-{WARMUP_SLOTS}"));
            assert!(written.iter().any(warm), "{rate:?}: {written:?}");
            assert!(written.iter().any(|p| !warm(p)), "{rate:?}: {written:?}");
            s.close().await;
        }
    }

    #[tokio::test]
    async fn closed_loop_runs_say_so() {
        let p = profile("memory://");
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let snap = s.run(&knobs, &opts(150, None), None).await.unwrap();
        assert!(snap.summary.ops > 0);
        // Every operation is in the dimensions (aggregates, not sampled rows).
        let dims = crate::model::Dimensions::from_stats(snap.dimensions.as_ref());
        let ops: u64 = dims.prefixes.iter().map(|p| p.ops_count).sum();
        assert_eq!(ops, snap.summary.ops);
        assert!(!dims.hot_keys.is_empty());
        assert!(snap.open_loop.is_none());
        let sched = crate::model::ScheduleStats::from_open_loop(snap.open_loop.as_ref(), 0.15);
        assert!(!sched.open_loop);
    }

    /// 9.5 C6: an open loop that is stopped misses no arrival that was due after the stop.
    /// The window ended when the loop noticed the stop, and the next arrival counted as missed,
    /// at 1 µs. Arrivals due before the stop that a late timer had not started yet are missed
    /// rightly (macOS CI: the timer woke 86 ms late, and 2 of the 14 were): the arrivals counted
    /// are at most those due by the stop, and each is an operation or a missed arrival.
    #[tokio::test]
    async fn a_stopped_open_loop_misses_no_arrival_after_the_stop() {
        let p = profile("memory://");
        let cancel = Cancel::new();
        let s = Session::open(p, cancel.clone(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let (stop_ms, rate) = (330u64, 40.0);
        let stop = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(stop_ms)).await;
            cancel.cancel();
        });
        let snap = s.run(&knobs, &opts(5_000, Some(rate)), None).await.unwrap();
        stop.await.unwrap();
        let ol = snap.open_loop.clone().expect("open-loop stats");
        // Arrivals at 0, 25, …, 325 ms are due by the stop (the window starts after the timer).
        let due_by_stop = (stop_ms as f64 * rate / 1000.0).floor() as u64 + 1;
        assert!(ol.intended_count <= due_by_stop, "{ol:?}");
        assert_eq!(ol.intended_count, snap.summary.ops + ol.missed, "{ol:?}");
        assert_eq!(
            snap.summary.latency.count,
            snap.summary.ops + ol.missed,
            "{:?}",
            snap.summary
        );
    }

    #[tokio::test]
    async fn an_overloaded_open_loop_counts_censored_missed_arrivals() {
        // One slot against a 20 ms server at 500 arrivals/s: most arrivals never start.
        let lab = crate::lab::LabServer::spawn(
            "127.0.0.1:0",
            crate::lab::LabConfig {
                base_ttfb_delay: Duration::from_millis(20),
                throttle_status_code: 503,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.concurrency = 1;
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let snap = s.run(&knobs, &opts(600, Some(500.0)), None).await.unwrap();
        let ol = snap.open_loop.clone().expect("open-loop stats");
        assert_eq!(ol.arrivals, "constant");
        assert!(ol.missed > 100, "{ol:?}");
        assert_eq!(ol.censored_count, ol.missed);
        assert_eq!(ol.intended_count, snap.summary.ops + ol.missed, "{ol:?}");
        // The intended count matches the schedule (500/s × 0.6 s), not what the client managed.
        assert!((ol.intended_count as i64 - 300).abs() <= 3, "{ol:?}");
        let stage = ol.schedule.expect("schedule stage");
        assert_eq!(stage.count, snap.summary.ops);
        assert!(stage.max > 50.0, "{stage:?}");
        // Censored values are part of the latency distribution: the tail shows the backlog.
        assert_eq!(snap.summary.latency.count, snap.summary.ops + ol.missed);
        assert!(
            snap.summary.latency.p99 > 300.0,
            "{:?}",
            snap.summary.latency
        );
        let missed_series: u64 = snap.timeline.iter().map(|t| t.missed_arrivals).sum();
        assert_eq!(missed_series, ol.missed);
        let sched = crate::model::ScheduleStats::from_open_loop(Some(&ol), snap.elapsed_s);
        assert!(sched.open_loop && sched.backlogged());
        assert!(sched.missed_arrivals_ratio > 0.3);
        // The slot wait is queueing, not client work.
        let v = &snap.verbs[0];
        assert!(
            v.breakdown.queue_ms > v.breakdown.client_ms,
            "{:?}",
            v.breakdown
        );
        // Most arrivals never ran, and their latency is only known to be at least their wait:
        // the run fails its checks with no limit set (9.1 looked at the completed operations
        // alone and passed).
        let problems = crate::analysis::diagnosis::run_problems(
            &snap,
            &crate::operator::OperatorSpec::from_url("memory://"),
        );
        let stalled: Vec<_> = problems
            .iter()
            .filter(|p| p.contains("scheduled arrivals never completed"))
            .collect();
        assert_eq!(stalled.len(), 1, "{problems:?}");
        let stalled = crate::analysis::censoring::StalledOpenLoop::of(
            snap.open_loop.as_ref(),
            snap.summary.latency.p99,
        )
        .expect("a stalled open loop");
        assert_eq!(
            (stalled.censored_count, stalled.arrivals_count),
            (ol.missed, ol.intended_count)
        );
        assert_eq!(stalled.p99_at_least_ms, snap.summary.latency.p99);
    }

    /// W10: an open loop that falls behind stamps each operation when it actually starts, so
    /// the timeline spreads them over the window; the lateness stays in the latency as queue.
    #[tokio::test]
    async fn a_backlogged_open_loop_stamps_operations_when_they_start() {
        // One slot against a 20 ms server at 100 arrivals/s: about 45 operations a second
        // start, ever later behind their schedule.
        let lab = crate::lab::LabServer::spawn(
            "127.0.0.1:0",
            crate::lab::LabConfig {
                base_ttfb_delay: Duration::from_millis(20),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.concurrency = 1;
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let snap = s
            .run(&knobs, &opts(2_000, Some(100.0)), None)
            .await
            .unwrap();
        let ops: Vec<u64> = snap.timeline.iter().map(|t| t.ops_count).collect();
        assert!(ops.len() >= 2, "{ops:?}");
        // 9.0: every started operation was due in the first half second: [n, 0].
        assert!(ops[1] * 2 >= ops[0], "{ops:?}");
        // The lateness is in the latency (from the intended start), as queue time.
        let stage = snap.open_loop.as_ref().unwrap().schedule.unwrap();
        assert!(stage.max > 500.0, "{stage:?}");
        assert!(
            snap.summary.latency.max >= stage.max,
            "{:?}",
            snap.summary.latency
        );
        let v = &snap.verbs[0];
        assert!(
            v.breakdown.queue_ms > v.breakdown.backend_ms,
            "{:?}",
            v.breakdown
        );
    }

    /// Wait until the lab has served `n` requests (a state the test then acts on).
    async fn served(lab: &crate::lab::LabHandle, n: u64) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while lab.requests_served() < n {
            assert!(Instant::now() < deadline, "the lab never saw {n} requests");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// A lab that takes an hour to answer: a request sent to it is in flight until it is cut.
    fn stalled() -> crate::lab::LabConfig {
        crate::lab::LabConfig {
            base_ttfb_delay: Duration::from_secs(3600),
            throttle_status_code: 503,
            ..Default::default()
        }
    }

    /// A run stopped while it opens (here: its first probe is in flight) fails as
    /// `run.interrupted`. 9.2 reported what the cut made of the preflight: "preflight: cannot
    /// list the target: ... the run was cancelled", `internal`, with a hint to check the
    /// credentials.
    #[tokio::test]
    async fn a_run_stopped_while_it_opens_is_interrupted() {
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", stalled())
            .await
            .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        let cancel = Cancel::new();
        let open = tokio::spawn(Session::open(p, cancel.clone(), quiet()));
        served(&lab, 1).await;
        cancel.cancel();
        let e = open
            .await
            .unwrap()
            .err()
            .expect("the session does not open");
        let b = crate::errors::classify(&e, "s3");
        assert_eq!(b.code, crate::errors::ErrorCode::RunInterrupted, "{e:#}");
        assert_eq!(b.message, "run interrupted");
        assert_eq!(b.exit_code(), crate::errors::exit::INTERRUPTED);
        assert!(
            !b.hint.unwrap_or_default().contains("credentials"),
            "not a credentials problem"
        );
        // What the stop cut is the detail.
        assert!(b.detail.unwrap_or_default().contains("cancelled"));
        assert_eq!(lab.stored_object_count(), 0);
    }

    /// The arrivals of an interrupted open-loop window are its operations and its missed
    /// arrivals. 9.2 also counted the operations the stop cut (which are in no other number
    /// of the window) as issued: more arrivals, and a higher achieved rate, than happened.
    #[tokio::test]
    async fn an_interrupted_open_loop_does_not_count_what_the_stop_cut() {
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", Default::default())
            .await
            .unwrap();
        let mut p = lab.profile("b");
        p.workload = profile("memory://").workload;
        p.workload.concurrency = 4;
        let cancel = Cancel::new();
        let s = Session::open(p, cancel.clone(), quiet()).await.unwrap();
        // From here on nothing is answered: every operation issued is in flight when the run
        // is stopped.
        lab.update_faults(stalled());
        let sent = lab.requests_served();
        let run = tokio::spawn(async move {
            let knobs = Knobs::of(&s.profile);
            let snap = s.run(&knobs, &opts(600_000, Some(50.0)), None).await;
            (snap.unwrap(), s)
        });
        served(&lab, sent + 4).await;
        cancel.cancel();
        let (snap, s) = run.await.unwrap();
        // The cleanup is answered again.
        lab.update_faults(crate::lab::LabConfig {
            throttle_status_code: 503,
            ..Default::default()
        });
        assert!(s.close().await.verified);
        assert!(snap.interrupted);
        assert_eq!(snap.summary.ops, 0, "nothing completed, nothing failed");
        let ol = snap.open_loop.expect("open-loop stats");
        assert_eq!(ol.intended_count, snap.summary.ops + ol.missed, "{ol:?}");
        assert_eq!(ol.achieved_rate, 0.0, "{ol:?}");
    }

    /// A session that replays one unit: a stat at each of `steps` (ms), the unit ending at
    /// `end_ms`.
    async fn replays_a_unit(steps: &[u64], end_ms: u64, cancel: Cancel) -> Session {
        let op = |t_ms: u64| crate::trace::WorkloadOp {
            t_us: t_ms * 1000,
            verb: "stat".into(),
            key: 0,
            bytes: 0,
            latency_us: 1000,
            requests_count: 1,
            error: None,
            ranges: Vec::new(),
            truncated: false,
            unit: Some(0),
        };
        let log = crate::trace::WorkloadLog {
            complete_us: end_ms * 1000,
            unfinished_count: 0,
            ops: steps.iter().map(|t| op(*t)).collect(),
            units: vec![crate::trace::WorkloadUnit {
                label: "job".into(),
                t_us: 0,
                latency_us: end_ms * 1000,
            }],
        };
        let mut p = profile("memory://");
        crate::replay::apply_log(&mut p, &log, Duration::from_millis(200));
        Session::open(p, cancel, quiet()).await.unwrap()
    }

    /// 15.0: the application's own time in a unit (before a step, or after the last) held a
    /// stopped run open for as long as it was recorded.
    #[tokio::test]
    async fn a_stop_is_heard_in_the_applications_own_time() {
        for (steps, end_ms) in [(&[0, 60_000][..], 60_001), (&[0], 60_000)] {
            let cancel = Cancel::new();
            let s = replays_a_unit(steps, end_ms, cancel.clone()).await;
            let knobs = Knobs::of(&s.profile);
            let o = opts(200, s.profile.workload.rate);
            let stop = async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                cancel.cancel();
            };
            let run = tokio::time::timeout(Duration::from_secs(20), s.run(&knobs, &o, None));
            let (snap, ()) = tokio::join!(run, stop);
            let snap = snap.expect("the stop is heard").unwrap();
            assert_eq!(snap.summary.ops, 1);
            let ol = snap.open_loop.expect("open-loop stats");
            assert_eq!(ol.intended_count, 1, "{ol:?}");
            s.close().await;
        }
    }

    /// 18.0: units recorded one after another are replayed so: a faster service gets the next
    /// one sooner, the same units run, and the window ends with the last.
    #[tokio::test]
    async fn units_that_follow_one_another_do_not_wait_for_the_recorded_clock() {
        let (n, each_ms) = (40u64, 50);
        let log = one_after_another(n, each_ms, 49);
        let mut p = profile("memory://");
        crate::replay::apply_log(&mut p, &log, Duration::from_millis(n * each_ms));
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let o = opts(n * each_ms, s.profile.workload.rate);
        let snap = s.run(&Knobs::of(&s.profile), &o, None).await.unwrap();
        s.close().await;
        assert_eq!(snap.summary.ops, n);
        let ol = snap.open_loop.expect("open-loop stats");
        assert_eq!((ol.intended_count, ol.missed), (n, 0), "{ol:?}");
        assert!(
            snap.elapsed_s < 1.0,
            "2 s of units of 49 ms, now of 1 ms or so: {} s",
            snap.elapsed_s
        );
    }

    /// … and a slower service gets as long as the same units take: a window that ended with the
    /// recorded one replayed 36 of 45 and was called another workload.
    #[tokio::test]
    async fn units_that_follow_one_another_are_all_replayed_by_a_slower_service() {
        let lab = crate::lab::LabServer::spawn(
            "127.0.0.1:0",
            crate::lab::LabConfig {
                base_ttfb_delay: Duration::from_millis(60),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (n, each_ms) = (20u64, 45);
        let mut p = profile("s3://test-bucket/x");
        for (k, v) in [
            ("endpoint", lab.endpoint_url.as_str()),
            ("region", "us-east-1"),
            ("access_key_id", "oprobe-lab"),
            ("secret_access_key", "oprobe-lab-secret"),
        ] {
            p.operator.options.insert(k.into(), v.into());
        }
        let log = one_after_another(n, each_ms, 44);
        crate::replay::apply_log(&mut p, &log, Duration::from_millis(n * each_ms));
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let o = opts(n * each_ms, s.profile.workload.rate);
        let snap = s.run(&Knobs::of(&s.profile), &o, None).await.unwrap();
        s.close().await;
        assert_eq!(snap.summary.ops, n);
        assert!(snap.elapsed_s > 1.0, "{} s for 20 × 60 ms", snap.elapsed_s);
    }

    /// `n` units of one `stat`, `each_ms` apart, of `took_ms`.
    fn one_after_another(n: u64, each_ms: u64, took_ms: u64) -> crate::trace::WorkloadLog {
        crate::trace::WorkloadLog {
            complete_us: n * each_ms * 1000,
            unfinished_count: 0,
            ops: (0..n)
                .map(|i| crate::trace::WorkloadOp {
                    t_us: i * each_ms * 1000,
                    verb: "stat".into(),
                    key: 0,
                    bytes: 0,
                    latency_us: took_ms * 1000,
                    requests_count: 1,
                    error: None,
                    ranges: Vec::new(),
                    truncated: false,
                    unit: Some(i as u32),
                })
                .collect(),
            units: (0..n)
                .map(|i| crate::trace::WorkloadUnit {
                    label: "job".into(),
                    t_us: i * each_ms * 1000,
                    latency_us: took_ms * 1000,
                })
                .collect(),
        }
    }

    /// The same where a trial ends: no later than the units' grace, 30 s at most.
    #[tokio::test]
    async fn a_trial_does_not_outwait_its_units_grace() {
        // The step is due 60 s in, the grace ends after 30.
        let s = replays_a_unit(&[0, 60_000], 60_001, Cancel::new()).await;
        let mut o = opts(200, s.profile.workload.rate);
        o.censor_at_end = true;
        let knobs = Knobs::of(&s.profile);
        let run = s.run(&knobs, &o, None);
        let snap = tokio::time::timeout(Duration::from_secs(45), run).await;
        let snap = snap.expect("the grace ends the unit").unwrap();
        let ol = snap.open_loop.expect("open-loop stats");
        assert_eq!(ol.intended_count, snap.summary.ops + ol.missed, "{ol:?}");
    }

    /// T11: a unit runs whole, and its steps that start after the window are in none of the
    /// window's counts. 15.0 counted them as arrivals.
    #[tokio::test]
    async fn steps_after_the_window_are_not_its_arrivals() {
        let s = replays_a_unit(&[0, 50, 500], 501, Cancel::new()).await;
        let o = opts(200, s.profile.workload.rate);
        let snap = s.run(&Knobs::of(&s.profile), &o, None).await.unwrap();
        assert_eq!(snap.summary.ops, 2);
        let ol = snap.open_loop.expect("open-loop stats");
        assert_eq!(ol.intended_count, snap.summary.ops + ol.missed, "{ol:?}");
    }

    #[tokio::test]
    async fn poisson_and_shaped_arrivals_follow_their_schedule() {
        let mut p = profile("memory://");
        p.workload.arrivals = Arrivals::Poisson;
        p.workload.concurrency = 8;
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let snap = s.run(&knobs, &opts(1000, Some(400.0)), None).await.unwrap();
        let ol = snap.open_loop.unwrap();
        assert_eq!(ol.arrivals, "poisson");
        assert!(
            (ol.intended_count as f64 - 400.0).abs() < 400.0 * 0.15,
            "{ol:?}"
        );
        // 8 slots keep up with 400/s against memory://: no backlog (the `schedule_backlog`
        // threshold is 1 %). An arrival due in the last timer tick before the window closes may
        // still be censored on a coarse-timer platform (Windows: ~15 ms ticks).
        assert!(
            ol.missed as f64 <= ol.intended_count as f64 * 0.01,
            "{ol:?}"
        );

        let mut p = profile("memory://");
        p.workload.shape = Some("ramp:0..400/1s".parse().unwrap());
        p.workload.concurrency = 8;
        let s = Session::open(p, Cancel::new(), quiet()).await.unwrap();
        let knobs = Knobs::of(&s.profile);
        let o = RunOptions::from_profile(&s.profile);
        assert!(o.rate.is_none());
        let snap = s.run(&knobs, &opts(1000, None), None).await.unwrap();
        let ol = snap.open_loop.unwrap();
        assert_eq!(ol.arrivals, "ramp");
        assert!((ol.intended_count as i64 - 200).abs() <= 5, "{ol:?}");
        assert!((ol.target_rate - 200.0).abs() < 5.0, "{ol:?}");
    }

    #[tokio::test]
    async fn lab_protocols_and_the_http2_preflight() {
        use crate::net::HttpVersion;
        let mut ok = Vec::new();
        for (url, http, microscope) in [
            ("lab://clean", HttpVersion::H2, false),
            ("lab://clean?proto=https", HttpVersion::Auto, false),
            ("lab://clean?proto=h2", HttpVersion::H2, false),
        ] {
            let mut p = profile(url);
            p.operator.http.version = http;
            p.workload.concurrency = 4;
            let s = Session::open(p, Cancel::new(), quiet())
                .await
                .unwrap_or_else(|e| panic!("{url} {http:?} {microscope}: {e:#}"));
            let knobs = Knobs::of(&s.profile);
            let snap = s.run(&knobs, &opts(300, None), None).await.unwrap();
            assert_eq!(snap.summary.failed_ops, 0, "{url} {http:?}");
            // (OpenDAL's own client negotiates HTTP/1.1 unless HTTP/2 is asked for.)
            if http == HttpVersion::H2 || microscope {
                assert!(
                    snap.connections.http2_requests > 0,
                    "{url} {http:?} {microscope}"
                );
            }
            // Warmup took the dials; the cold start keeps their cost.
            let cold = snap.connections.cold_start.as_ref().expect("cold start");
            assert!(
                cold.connections_count > 0 && cold.connect.p50 > 0.0,
                "{cold:?}"
            );
            if url.contains("https") || url.contains("proto=h2") {
                assert!(!snap.connections.tls_version.is_empty(), "{url}");
            }
            ok.push(url);
        }
        // A server without HTTP/2 is refused up front with a hint, not failed request by request.
        let mut p = profile("lab://clean?proto=h1");
        p.operator.http.version = HttpVersion::H2;
        let e = Session::open(p, Cancel::new(), quiet())
            .await
            .err()
            .expect("refused");
        let c = crate::errors::classify(&e, "s3");
        assert_eq!(c.code, crate::errors::ErrorCode::NetHttp, "{e:#}");
        assert!(c.hint.unwrap_or_default().contains("proto=h2c"));
        assert!(crate::lab::LabProto::parse("h3").is_err());
    }
}
