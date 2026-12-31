//! The trials of a prove: each one a short run of the base profile with or without the
//! change, paced within the wall-time budget, saved as a child of the prove.

use super::*;

/// The shortest cool-down after a throttled trial, and the longest when the service named no
/// `Retry-After` ([`cool_down`]).
pub(super) const COOL_DOWN_DEFAULT: (Duration, Duration) =
    (Duration::from_millis(250), Duration::from_secs(2));
/// The longest cool-down, whatever `Retry-After` the service sent.
pub(super) const COOL_DOWN_MAX: Duration = Duration::from_secs(5);

/// Runs the trials of one prove: the run's profile with a change, under one guard and one
/// wall-time budget; every trial saved as a child of the prove.
pub(super) struct Trials<'a> {
    pub(super) ctx: &'a Ctx,
    pub(super) run: &'a Run,
    pub(super) base: Profile,
    pub(super) prove_id: String,
    /// The dataset every trial reads, generated once.
    pub(super) shared: &'a SharedDataset,
    pub(super) safety: Safety,
    pub(super) guard: Option<std::sync::Arc<crate::guard::Guard>>,
    pub(super) cancel: Cancel,
    /// The wall-time budget and the cool-downs between the trials.
    pub(super) pace: Pacing,
    /// Wall time of one normal (or already-warmed tail-cut) trial of each arm ([`arm`]):
    /// learned from the base run, then corrected by the first trial of that arm.
    pub(super) per_trial: [Expected; 2],
    /// Wall time of one cold tail-cut trial (`TAIL_CUT_WARMUP`).
    pub(super) per_cold_tail_cut: Expected,
    /// Short trial warmup used when no cold `TailCutLayer` needs priming (`TAIL_CUT_WARMUP`).
    pub(super) short_warmup: Duration,
    /// Warmed `TailCutLayer` for Baseline A trials (isolated from Candidate/Sizing).
    pub(super) warmed_baseline_tc: Option<(OperatorSpec, opendal::layers::TailCutLayer, Instant)>,
    /// Warmed `TailCutLayer` for Candidate/Sizing trials matching the exact `OperatorSpec`.
    pub(super) warmed_candidate_tc: Option<(OperatorSpec, opendal::layers::TailCutLayer, Instant)>,
    /// What a trial must stay within to be feasible.
    pub(super) limits: Feasible,
    pub(super) out: Vec<ProveTrial>,
    pub(super) target_name: Option<String>,
    /// The budget breach that stopped the trials (the partial trial run is saved).
    pub(super) breach: Option<anyhow::Error>,
    /// Trials the client stood still in ([`crate::model::SelfStats::stalled`]): those measured
    /// again, and those kept because [`MAX_STALLED_REPEATS`] or the budget ran out.
    pub(super) stalled: (u64, u64),
}

/// Trials measured again at most in one prove because the client stood still in them. A client
/// that keeps doing so is how this machine (or this operator on it) is: its trials then count.
const MAX_STALLED_REPEATS: u64 = 4;

impl Trials<'_> {
    /// What the proof says about its stalled trials.
    pub(super) fn stall_note(&self) -> Option<String> {
        let s = |n: u64| if n == 1 { "" } else { "s" };
        let (again, kept) = self.stalled;
        let mut parts = Vec::new();
        if again > 0 {
            parts.push(format!(
                "{again} trial{} measured again because the client itself stood still in {}, whichever operator ran",
                s(again),
                if again == 1 { "it" } else { "them" }
            ));
        }
        if kept > 0 {
            parts.push(format!(
                "{kept} kept trial{} include{} time the client itself stood still: the interval is wider for it",
                s(kept),
                if kept == 1 { "s" } else { "" }
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// The wall-time budget of a proof and the cool-downs between its trials (K3-3). A cool-down
/// is part of the budget like a trial: it is reserved before the trial it precedes, also
/// before the second half of a pair, and it is never waited past the end of the budget. (9.2
/// reserved the cool-down a pair's first trial was expected to leave, then waited whatever it
/// did leave: up to 5 s and a trial past `--max-duration`.)
#[derive(Debug)]
pub(super) struct Pacing {
    pub(super) deadline: Option<tokio::time::Instant>,
    /// The cool-down owed before the next trial: the last one ended throttled
    /// ([`cool_down`]).
    pub(super) cool: Duration,
    /// The cool-down that followed the last baseline trial and the last changed one (sizing or
    /// candidate): what the next trial of that arm is expected to need after it.
    pub(super) cool_after: [Duration; 2],
    /// The cool-downs waited: how many, and how long in all.
    pub(super) cooled: (u64, Duration),
}

impl Pacing {
    pub(super) fn new(budget: Option<Duration>) -> Self {
        Self {
            deadline: budget.map(|b| tokio::time::Instant::now() + b),
            cool: Duration::ZERO,
            cool_after: [Duration::ZERO; 2],
            cooled: (0, Duration::ZERO),
        }
    }

    /// `need` more wall time ends within the budget.
    pub(super) fn fits(&self, need: Duration) -> bool {
        self.deadline
            .is_none_or(|d| tokio::time::Instant::now() + need <= d)
    }

    /// The budget that is left (`None`: no budget).
    pub(super) fn left(&self) -> Option<Duration> {
        self.deadline
            .map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
    }

    /// The cool-down owed and a trial of `trial` after it end within the budget.
    pub(super) fn fits_trial(&self, trial: Duration) -> bool {
        self.fits(self.cool + trial)
    }

    /// A trial of `arm` ended and leaves `cool` to wait before the next trial.
    pub(super) fn after_trial(&mut self, arm: usize, cool: Duration) {
        self.cool = cool;
        self.cool_after[arm] = cool;
    }

    /// Wait out the cool-down owed; Ctrl-C interrupts it. `false` when the budget ends before
    /// the cool-down would: nothing is waited, and no trial can follow.
    pub(super) async fn cool_off(&mut self, cancel: &Cancel) -> Result<bool> {
        let wait = self.cool;
        if wait.is_zero() {
            return Ok(true);
        }
        if !self.fits(wait) {
            return Ok(false);
        }
        self.cool = Duration::ZERO;
        if !sleep_unless_cancelled(wait, cancel).await {
            return Err(OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into());
        }
        self.cooled.0 += 1;
        self.cooled.1 += wait;
        Ok(true)
    }
}

/// What a trial must stay within for its value to be one the sizing may choose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Feasible {
    /// The throttled share of its requests ([`sizing_throttle_limit`]).
    pub(super) max_throttle: f64,
    /// The share of its operations that fail (the run's allowed error ratio).
    pub(super) max_error: f64,
    /// The request rate the finding fitted as the service's limit (`rate_limit`): a value
    /// whose trial sends more is over the limit by the proof's own evidence, whether or not
    /// its two seconds were throttled. A token bucket's burst hides the limit from a short
    /// trial: on `lab://ratelimit` (fitted 270/s) a cap of 2 ran 311/s with no throttle
    /// while sizing, was chosen, then throttled 2.7 % in every A/B trial: `worse`.
    pub(super) max_requests_per_s: Option<f64>,
    /// What a value of a remedy that merges requests must stay under: a trial that sends as many
    /// requests an operation as the run did merged nothing, whatever its goodput. Goodput alone
    /// chose a `read.gap` below OpenDAL's own default when a slow trial made it look as good
    /// (macOS CI, 16.4 requests an operation before and after).
    pub(super) max_requests_per_op: Option<f64>,
}

impl Feasible {
    /// The remedy is to merge requests, and a trial of `ops` operations sent as many as before.
    pub(super) fn merges_nothing(&self, ops: u64, requests: u64) -> bool {
        self.max_requests_per_op
            .is_some_and(|max| requests as f64 / ops.max(1) as f64 > max)
    }

    /// A trial of the changed operator that counted `ops` operations, `throttled` of its
    /// `requests` throttled, `error_ratio` of its operations failed, at `requests_per_s`.
    ///
    /// The throttled share is over `max_throttle` only beyond chance: a one-sided test of the
    /// share against the limit, z > 2 (the A/B gate, which overturns a verdict, asks more). A
    /// few throttled answers in a 1 s trial are noise, and refusing the value they fell on
    /// sized a cap below the limit it was fitted at (an in-flight limit of 8 sized 7: −11 %
    /// goodput).
    pub(super) fn admits(
        &self,
        ops: u64,
        requests: u64,
        throttled: u64,
        error_ratio: f64,
        requests_per_s: f64,
    ) -> bool {
        ops > 0
            && !over_beyond_chance(throttled, requests, self.max_throttle)
            && error_ratio <= self.max_error
            && self
                .max_requests_per_s
                .is_none_or(|max| requests_per_s <= max)
            && !self.merges_nothing(ops, requests)
    }
}

/// Whether `k` events in `n` are a share over `limit` beyond chance (one-sided, z > 2).
pub(super) fn over_beyond_chance(k: u64, n: u64, limit: f64) -> bool {
    if n == 0 {
        return false;
    }
    let share = k as f64 / n as f64;
    if share <= limit {
        return false;
    }
    let se = (limit * (1.0 - limit) / n as f64).sqrt();
    se <= 0.0 || (share - limit) / se > 2.0
}

/// How long to wait after a trial before the next one starts. A trial that ended throttled
/// (429/503) leaves the service's limit drained — an empty token bucket, a `Retry-After` still
/// running — and the next trial, often the other arm of its pair, would start against it and
/// be measured worse than it is. The wait follows what the trial saw: the longest
/// `Retry-After`, and at least twice the trials' warm-up (within [`COOL_DOWN_DEFAULT`]), never
/// more than [`COOL_DOWN_MAX`]. A trial that was not throttled needs none.
pub(super) fn cool_down(
    throttled_count: u64,
    max_retry_after_ms: u64,
    warmup: Duration,
) -> Duration {
    if throttled_count == 0 && max_retry_after_ms == 0 {
        return Duration::ZERO;
    }
    let (shortest, longest) = COOL_DOWN_DEFAULT;
    (warmup * 2)
        .clamp(shortest, longest)
        .max(Duration::from_millis(max_retry_after_ms))
        .min(COOL_DOWN_MAX)
}

/// Sleep `wait`; `false` as soon as `cancel` fires instead.
pub(super) async fn sleep_unless_cancelled(wait: Duration, cancel: &Cancel) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(wait) => true,
        _ = cancel.cancelled() => false,
    }
}

/// The arm of a trial (in [`Pacing::cool_after`], [`Trials::per_trial`]): the baseline, or the
/// changed operator.
pub(super) fn arm(kind: TrialKind) -> usize {
    usize::from(kind != TrialKind::Baseline)
}

/// The spread of a trial's p99 ([`p99_spread`]) from its latency histogram: every operation
/// of the window, never sampled, in bins 12 % wide — the cheapest source that is exact in the
/// ranks. The latencies at the two ranks of [`p99_rank_band`] are read as the upper edges of
/// their bins, so a band inside one bin has no spread.
pub(super) fn p99_spread_of(h: &crate::trace::LatencyHistogram) -> f64 {
    let n = h.total();
    let Some((lo, hi)) = p99_rank_band(n) else {
        return 0.0;
    };
    // The middle of a rank's step, so rounding cannot move the quantile to the next rank.
    let at = |rank: u64| h.quantile_ms((rank as f64 - 0.5) / n as f64);
    match (at(lo), at(hi)) {
        (Some(lo), Some(hi)) => p99_spread(lo, hi),
        _ => 0.0,
    }
}

impl Trials<'_> {
    /// Expected wall duration of running `(sets, kind)` next (cold vs warmed `TailCutLayer`).
    pub(super) fn expected_duration(&self, sets: &[(String, String)], kind: TrialKind) -> Duration {
        let mut op = self.base.operator.clone();
        if kind != TrialKind::Baseline {
            let _ = op.apply_edits(sets);
        }
        let per_trial = self.per_trial[arm(kind)].get();
        let Some(tc) = &op.layers.tail_cut else {
            return per_trial;
        };
        let window = tc.window.get();
        let slot = if kind == TrialKind::Baseline {
            &self.warmed_baseline_tc
        } else {
            &self.warmed_candidate_tc
        };
        let warm = window >= Duration::from_secs(20)
            && slot
                .as_ref()
                .is_some_and(|(prev, _, used_at)| *prev == op && used_at.elapsed() < window / 2);
        if warm {
            per_trial
        } else {
            self.per_cold_tail_cut.get()
        }
    }

    pub(super) fn has_time_for(&self, need: Duration) -> bool {
        self.breach.is_none() && !self.cancel.is_cancelled() && self.pace.fits(need)
    }

    /// There is time for the cool-down owed and a trial of `(sets, kind)` after it.
    pub(super) fn time_left_for_sets(&self, sets: &[(String, String)], kind: TrialKind) -> bool {
        self.breach.is_none()
            && !self.cancel.is_cancelled()
            && self.pace.fits_trial(self.expected_duration(sets, kind))
    }

    /// Expected wall duration of an A/B pair run in `order` with the candidate's `sets`: the
    /// cool-down owed, both trials, and the cool-down the first is expected to need before
    /// the second (what last followed a trial of its arm).
    pub(super) fn expected_pair(
        &self,
        order: [TrialKind; 2],
        sets: &[(String, String)],
    ) -> Duration {
        let trial = |kind| {
            let sets = if kind == TrialKind::Baseline {
                &[]
            } else {
                sets
            };
            self.expected_duration(sets, kind)
        };
        self.pace.cool + trial(order[0]) + self.pace.cool_after[arm(order[0])] + trial(order[1])
    }

    /// [`Self::trial`] after the cool-down owed, with a budget breach recorded instead of
    /// returned: `None` once a budget has stopped the trials (no more run), or when the
    /// cool-down does not fit in what is left of the wall-time budget. User cancellation
    /// (`RunInterrupted`) aborts immediately as an error (exit 130).
    pub(super) async fn try_trial(
        &mut self,
        sets: &[(String, String)],
        kind: TrialKind,
        pair: Option<u64>,
        value: Option<String>,
    ) -> Result<Option<ProveTrial>> {
        if self.cancel.is_cancelled() && self.breach.is_none() {
            return Err(OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into());
        }
        if self.breach.is_some() || !self.pace.cool_off(&self.cancel).await? {
            return Ok(None);
        }
        let trial = loop {
            match self.trial(sets, kind, pair, value.clone()).await {
                Ok(None) if !self.pace.cool_off(&self.cancel).await? => return Ok(None),
                Ok(None) => {}
                Ok(Some(t)) => break Ok(t),
                Err(e) => break Err(e),
            }
        };
        match trial {
            Ok(t) => Ok(Some(t)),
            Err(e) if is_budget_breach(&e) => {
                self.ctx
                    .out
                    .warn(format!("{e:#}: the prove stops with what it measured"));
                self.breach = Some(e);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// One trial. `None` when the client stood still in it: it measured the client, not the
    /// operator, and is to be measured again. The rule is the same for every trial and reads
    /// nothing of its result, so it favours neither operator.
    async fn trial(
        &mut self,
        sets: &[(String, String)],
        kind: TrialKind,
        pair: Option<u64>,
        value: Option<String>,
    ) -> Result<Option<ProveTrial>> {
        if self.cancel.is_cancelled() {
            return Err(OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into());
        }
        let mut p = self.base.clone();
        if kind != TrialKind::Baseline {
            p.operator.apply_edits(sets)?;
        }
        let mut shared_tail_cut: Option<(OperatorSpec, opendal::layers::TailCutLayer)> = None;
        let mut cold_tail_cut = false;
        if let Some(params) = crate::operator::build::layer_params(&p.operator, "tail_cut") {
            let window = p
                .operator
                .layers
                .tail_cut
                .as_ref()
                .map(|t| t.window.get())
                .unwrap_or(Duration::from_secs(60));
            let reusable = window >= Duration::from_secs(20);
            let slot = if kind == TrialKind::Baseline {
                &self.warmed_baseline_tc
            } else {
                &self.warmed_candidate_tc
            };
            if reusable
                && let Some((prev_spec, layer, used_at)) = slot
                && *prev_spec == p.operator
                && used_at.elapsed() < window / 2
            {
                p.workload.warmup = crate::util::HumanDuration(self.short_warmup);
                shared_tail_cut = Some((p.operator.clone(), layer.clone()));
            } else {
                p.workload.warmup =
                    crate::util::HumanDuration(self.short_warmup.max(TAIL_CUT_WARMUP));
                cold_tail_cut = true;
                if reusable {
                    let layer = crate::operator::build::tail_cut_layer(&params);
                    shared_tail_cut = Some((p.operator.clone(), layer));
                }
            }
        } else {
            p.workload.warmup = crate::util::HumanDuration(self.short_warmup);
        }
        // Both trials of a pair replay one part of the log, and each pair the next.
        if let Some(r) = &mut p.workload.replay {
            r.at = crate::util::HumanDuration(replay_part(
                r.window.get(),
                p.workload.duration.get(),
                pair.unwrap_or(0),
            ));
        }
        p.name = Some(format!("prove {} {}", self.prove_id, kind_label(kind)));
        p.validate()?;
        let rails = crate::app::run::rails(self.ctx, &p, &self.safety)?;
        let fresh = self.shared.fresh();
        let dataset_root = self.shared.root_for(self.ctx, &p, rails.read_only);
        // The trial that generates the shared dataset is no measure of the others.
        let generates = fresh && dataset_root.is_some();
        let output = OutputOptions::default();
        let started = Instant::now();
        let m = crate::app::measure::measure(
            self.ctx,
            p,
            crate::app::measure::Opts {
                target_name: self.target_name.clone(),
                operator_ref: Some(self.run.report.spec.operator_ref.clone()),
                rails,
                guard: self.guard.clone(),
                output: &output,
                cancel: &self.cancel,
                parent_id: Some(self.prove_id.clone()),
                drain: false,
                tail_cut: shared_tail_cut.as_ref().map(|(_, l)| l.clone()),
                dataset_root,
            },
        )
        .await?;
        // A budget breach came back as the error above ([`crate::app::measure::measure`]).
        if m.cancelled {
            return Err(OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into());
        }
        let elapsed = started.elapsed();
        if !generates {
            if cold_tail_cut {
                self.per_cold_tail_cut.observe(elapsed);
            } else {
                self.per_trial[arm(kind)].observe(elapsed);
            }
        }
        if m.run.report.summary.ops > 0
            && let Some((spec_key, layer)) = shared_tail_cut
        {
            let entry = Some((spec_key, layer, Instant::now()));
            if kind == TrialKind::Baseline {
                self.warmed_baseline_tc = entry;
            } else {
                self.warmed_candidate_tc = entry;
            }
        }
        let r = &m.run.report;
        // How long the application's units of work took, when it says what they are.
        let units = r
            .replay
            .as_ref()
            .and_then(|c| Some(&c.units.as_ref()?.replayed));
        let failed = crate::analysis::findings::non_throttle_failures(r);
        let ops = r.summary.ops;
        let requests = r.connections.requests;
        let thr = r.resilience.throttled_responses;
        let throttled_request_ratio = thr as f64 / requests.max(1) as f64;
        let error_ratio = failed as f64 / ops.max(1) as f64;
        self.pace.after_trial(
            arm(kind),
            cool_down(thr, r.resilience.max_retry_after_ms, self.short_warmup),
        );
        if r.self_stats.stalled(r.run.window_s) {
            if self.stalled.0 < MAX_STALLED_REPEATS && self.time_left_for_sets(sets, kind) {
                self.stalled.0 += 1;
                self.ctx.out.info(dim(&format!(
                    "· {}: the client stood still for {}, measured again",
                    kind_label(kind),
                    crate::util::fmt_ms(r.self_stats.client_stalled_ms)
                )));
                return Ok(None);
            }
            self.stalled.1 += 1;
        }
        let t = ProveTrial {
            kind,
            pair,
            value,
            run_id: m.run.id().to_owned(),
            goodput_ops_per_s: r.good_ops_per_s(),
            p99_ms: units.map_or(r.summary.latency.p99, |u| u.p99_ms),
            p50_ms: Some(r.summary.latency.p50),
            ops_count: ops,
            censored_ops_count: r.summary.censored_ops,
            requests_count: requests,
            throttled_count: thr,
            throttled_request_ratio,
            error_ratio,
            feasible: self.limits.admits(
                ops,
                requests,
                thr,
                error_ratio,
                requests as f64 / r.run.window_s.max(1e-3),
            ),
            p99_spread_ratio: units.map_or_else(
                || p99_spread_of(&r.latency_histogram),
                |u| u.p99_spread_ratio,
            ),
            units_count: units.map(|u| u.units_count),
            unit_p50_ms: units.map(|u| u.p50_ms),
            unit_mean_ms: units.map(|u| u.mean_ms),
            unit_mean_error_ratio: units.map_or(0.0, |u| u.mean_error_ratio),
            backend_bytes: r.bytes.backend_down + r.bytes.backend_up,
            logical_bytes: r.bytes.logical_read + r.bytes.logical_write,
            stages: crate::report::charts::stage_ms_per_op(r, Some(&m.run))
                .into_iter()
                .map(|(stage, ms_per_op)| StageMs { stage, ms_per_op })
                .collect(),
        };
        self.ctx
            .out
            .bus()
            .emit(crate::events::EventKind::Trial { trial: t.clone() });
        self.ctx.out.info(dim(&format!(
            "· {} {}{}: {:.1} ops/s · p99 {}{} · {:.2} % throttled",
            kind_label(kind),
            pair.map(|p| format!("#{} ", p + 1)).unwrap_or_default(),
            t.value.clone().unwrap_or_default(),
            t.goodput_ops_per_s,
            if t.censored_ops_count > 0 { "≥ " } else { "" },
            crate::util::fmt_ms(t.p99_ms),
            t.throttled_request_ratio * 100.0
        )));
        self.out.push(t.clone());
        Ok(Some(t))
    }
}

/// Where pair `pair`'s part of a `window` long log starts, each `trial` long: one after the
/// other, from the start again when the log ends.
fn replay_part(window: Duration, trial: Duration, pair: u64) -> Duration {
    let parts = (window.as_nanos() / trial.as_nanos().max(1)).max(1);
    trial * (u128::from(pair) % parts) as u32
}

/// Deletes the trial runs of prove `prove_id` when dropped armed: a prove that ends before its
/// result is saved (Ctrl-C, an error, a front end dropping the job) leaves no orphan trials.
pub(super) struct OrphanTrials {
    pub(super) store: crate::store::RunStore,
    pub(super) prove_id: String,
    pub(super) armed: bool,
}

impl Drop for OrphanTrials {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        for id in self.store.children(&self.prove_id).unwrap_or_default() {
            let _ = self.store.delete(&id);
        }
    }
}

/// One prove's dataset: generated by its first trial under the prove's own prefix
/// (`oprobe-run-<prove id>/dataset/`) and read by every later one (design v10 P1.2: 9.x
/// uploaded it again for each trial). While the prove runs it holds a pending-cleanup marker
/// for that prefix, so a prove killed hard has its dataset swept by the next run against the
/// target; [`SharedDataset::delete`] removes it when the prove ends.
pub(super) struct SharedDataset {
    pub(super) prove_id: String,
    /// `None` until the first trial that shares the dataset; then the marker, if the target
    /// has data that outlives the process (`memory://` and `lab://` do not), and the profile
    /// that trial ran with: its secrets restored, where the stored spec has them redacted
    /// (11.1 deleted the dataset with the redacted spec, got a 403 and left it billed).
    pub(super) held: std::sync::Mutex<Option<Held>>,
}

pub(super) struct Held {
    pub(super) pending: Option<crate::store::pending::Pending>,
    pub(super) profile: Profile,
}

impl SharedDataset {
    pub(super) fn new(prove_id: String) -> Self {
        Self {
            prove_id,
            held: std::sync::Mutex::new(None),
        }
    }

    pub(super) fn prefix(&self) -> String {
        format!("{}{}/", crate::engine::cleanup::RUN_PREFIX, self.prove_id)
    }

    /// Whether the trials of `p` share one dataset: not when it exists already or is kept, nor
    /// on a read-only run.
    pub(super) fn shares(p: &Profile, read_only: bool) -> bool {
        let ds = p.workload.effective_dataset();
        !(read_only || !p.workload.cleanup || ds.existing_prefix.is_some() || ds.persist)
    }

    /// No trial has asked for the dataset yet: the next one that shares it generates it.
    fn fresh(&self) -> bool {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    }

    /// The root a trial of `p` keeps its dataset under, or `None` when it keeps its own: an
    /// existing or persisted dataset, a read-only run, or no marker could be written (then a
    /// killed prove could not be swept).
    pub(super) fn root_for(&self, ctx: &Ctx, p: &Profile, read_only: bool) -> Option<String> {
        if !Self::shares(p, read_only) {
            return None;
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_none() {
            let marker = p
                .operator
                .target()
                .ok()
                .and_then(|t| crate::store::pending::Marker::of(&t, &self.prefix()));
            let pending = match marker {
                None => None,
                Some(m) => {
                    let dir = crate::store::pending::dir(&ctx.paths.data_dir);
                    match crate::store::pending::Pending::create(&dir, &self.prove_id, &m) {
                        Ok(p) => Some(p),
                        Err(_) => return None,
                    }
                }
            };
            *held = Some(Held {
                pending,
                profile: p.clone(),
            });
        }
        Some(format!("{}dataset/", self.prefix()))
    }

    /// Delete the shared dataset (if a trial made one), then its marker once the prefix is
    /// verified empty; otherwise the marker stays and the next run sweeps the prefix. It deletes
    /// with the profile the trials ran with, never the stored (redacted) spec.
    pub(super) async fn delete(&self, ctx: &Ctx) {
        let Some(Held { pending, profile }) =
            self.held.lock().unwrap_or_else(|e| e.into_inner()).take()
        else {
            return;
        };
        let prefix = self.prefix();
        match crate::engine::cleanup::delete_prefix_of(&profile, &prefix).await {
            Ok(c) if c.verified => {
                if let Some(p) = pending {
                    p.finish();
                }
            }
            Ok(c) => ctx.out.warn(format!(
                "the prove's dataset under {prefix} is not gone ({} objects remain): the next run against this target deletes it",
                c.remaining
            )),
            Err(e) => ctx.out.warn(format!(
                "cannot delete the prove's dataset under {prefix} ({e:#}): the next run against this target deletes it"
            )),
        }
    }
}

/// A guard's budget stopped a trial (`safety.budget_exceeded`).
pub(super) fn is_budget_breach(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<OprobeError>()
            .is_some_and(|o| o.code == ErrorCode::SafetyBudgetExceeded)
    })
}

pub(super) fn kind_label(k: TrialKind) -> &'static str {
    match k {
        TrialKind::Sizing => "sizing",
        TrialKind::Baseline => "A",
        TrialKind::Candidate => "B",
    }
}
