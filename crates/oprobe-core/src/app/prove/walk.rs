//! `oprobe prove RUN`: the proof of the whole operator (14.0).
//!
//! 1. **Step**: prove the remedy of the main finding on the operator as it stands, exactly as
//!    `prove RUN FINDING` does. Keep the change only when it is proven better.
//! 2. **Look again**: after a kept change, profile the changed operator. What it shows now is
//!    what is tried next. A change that was dropped is tried once more after another was kept:
//!    it may have been hidden behind it.
//! 3. **Total proof**: the run's operator against the final one, in new A/B pairs. The steps
//!    chose what to test; only trials that chose nothing can prove it. A single change that was
//!    the only one tried needs none: its own proof is that comparison.

use super::*;

/// The remedies one proof tries at most.
const MAX_STEPS: usize = 8;
/// The pairs of the total proof a wall-time budget is reserved for.
const RESERVED_PAIRS: f64 = 5.0;
/// The longest window an operator is profiled again for (a replay: its whole log).
const MAX_PROFILE_WINDOW: Duration = Duration::from_secs(30);

/// What became of one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    /// Proven better, and part of the final operator. So is a trade-off of a limit's remedy
    /// (`throttling`, `rate_limit`): while the service refuses requests, every other change is
    /// measured against its refusals. The total proof says what the whole costs.
    Kept,
    /// Better on its objective at a cost to the other metric: yours to choose, not kept.
    TradeOff,
    /// Not proven better.
    Dropped,
}

/// The performance of one side of a comparison: the mean over its trials.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ArmMeans {
    pub goodput_ops_per_s: f64,
    pub p99_ms: f64,
    /// `p99_ms` is a lower bound: a trial ended before its slowest operations did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub p99_censored: bool,
    /// How long a unit of work takes on average, when the application labels its work (17.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mean_ms: Option<f64>,
}

impl ArmMeans {
    pub(super) fn of(trials: &[&ProveTrial]) -> Self {
        Self {
            goodput_ops_per_s: mean(trials, |t| t.goodput_ops_per_s),
            p99_ms: mean(trials, |t| t.p99_ms),
            p99_censored: trials.iter().any(|t| t.censored_ops_count > 0),
            unit_mean_ms: trials
                .iter()
                .any(|t| t.unit_mean_ms.is_some())
                .then(|| mean(trials, |t| t.unit_mean_ms.unwrap_or_default())),
        }
    }
}

/// How the time one stage takes of the mean operation changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StageDelta {
    /// `queue`, `cache`, `connect`, `upload`, `server`, `download`, `retry`, `client`.
    pub stage: String,
    pub baseline_ms: f64,
    pub candidate_ms: f64,
    /// Milliseconds per operation more (positive) or fewer, with a 95 % interval over the pairs.
    pub change_ms: Interval,
}

/// The stages of the first `pairs` pairs of `trials`, the largest move first. A stage neither
/// side spent time in is left out.
pub(super) fn stage_deltas(trials: &[ProveTrial], pairs: u64, max_pairs: usize) -> Vec<StageDelta> {
    let a = paired(trials, TrialKind::Baseline, pairs);
    let b = paired(trials, TrialKind::Candidate, pairs);
    if a.is_empty() || a.len() != b.len() || a.iter().chain(&b).any(|t| t.stages.is_empty()) {
        return Vec::new();
    }
    let of = |ts: &[&ProveTrial], stage: &str| -> Vec<f64> {
        ts.iter()
            .map(|t| {
                t.stages
                    .iter()
                    .find(|s| s.stage == stage)
                    .map_or(0.0, |s| s.ms_per_op)
            })
            .collect()
    };
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let mut out: Vec<StageDelta> = a[0]
        .stages
        .iter()
        .map(|s| {
            let (va, vb) = (of(&a, &s.stage), of(&b, &s.stage));
            StageDelta {
                stage: s.stage.clone(),
                baseline_ms: mean(&va),
                candidate_ms: mean(&vb),
                change_ms: paired_difference(&va, &vb, max_pairs),
            }
        })
        .filter(|d| d.baseline_ms > 0.0 || d.candidate_ms > 0.0)
        .collect();
    out.sort_by(|x, y| {
        y.change_ms
            .estimate
            .abs()
            .total_cmp(&x.change_ms.estimate.abs())
    });
    out
}

/// The stages as lines of the detailed text.
pub(super) fn stage_text(stages: &[StageDelta], trials: &[ProveTrial]) -> String {
    if stages.is_empty() {
        return String::new();
    }
    let ms = crate::util::fmt_ms;
    let signed = |v: f64| format!("{}{}", if v < 0.0 { "−" } else { "+" }, ms(v.abs()));
    let mut o =
        dim("time per operation by stage (A → B, change with its 95 % interval; not decisive):\n");
    let cut: u64 = trials
        .iter()
        .filter(|t| t.pair.is_some())
        .map(|t| t.censored_ops_count)
        .sum();
    if cut > 0 {
        o += &dim(&format!(
            "  without the {cut} operations a trial's end cut short: a wait longer than a trial is not in it\n"
        ));
    }
    for s in stages {
        o += &dim(&format!(
            "  {:<9}{:>9} → {:<9} {} [{}, {}]\n",
            s.stage,
            ms(s.baseline_ms),
            ms(s.candidate_ms),
            signed(s.change_ms.estimate),
            signed(s.change_ms.low),
            signed(s.change_ms.high)
        ));
    }
    o
}

/// One change a proof of the whole operator tried.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProveStep {
    /// The finding whose remedy it is.
    pub finding: String,
    pub change: Vec<String>,
    pub outcome: StepOutcome,
    /// Why it was kept or dropped, in one line.
    pub why: String,
    pub objective: ProveObjective,
    pub verdict: ProveVerdict,
    pub objective_delta: Interval,
    pub pairs_count: u64,
    /// The operator as the changes kept before had brought it, and with this change.
    pub baseline: ArmMeans,
    pub candidate: ArmMeans,
    pub secondary: Vec<SecondaryMetric>,
    pub stages: Vec<StageDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizing: Option<Sizing>,
    pub trials: Vec<ProveTrial>,
    /// The run whose finding this is: the run proved, or the profile taken after the last kept
    /// change.
    pub profile_run_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl ProveStep {
    pub fn kept(&self) -> bool {
        self.outcome == StepOutcome::Kept
    }

    fn of(m: &Measured, profile_run_id: &str) -> Self {
        let a = paired(&m.trials, TrialKind::Baseline, m.pairs);
        let b = paired(&m.trials, TrialKind::Candidate, m.pairs);
        let limit = m.finding.as_deref().is_some_and(is_limit);
        let outcome = match m.decided.verdict {
            ProveVerdict::Improved => StepOutcome::Kept,
            ProveVerdict::TradeOff if limit => StepOutcome::Kept,
            ProveVerdict::TradeOff => StepOutcome::TradeOff,
            ProveVerdict::Worse | ProveVerdict::Inconclusive => StepOutcome::Dropped,
        };
        let mut s = Self {
            finding: m.finding.clone().unwrap_or_default(),
            change: m
                .sets
                .iter()
                .map(|(k, v)| crate::operator::redacted_edit(k, v))
                .collect(),
            outcome,
            why: String::new(),
            objective: m.obj,
            verdict: m.decided.verdict,
            objective_delta: m.decided.delta,
            pairs_count: m.pairs,
            baseline: ArmMeans::of(&a),
            candidate: ArmMeans::of(&b),
            secondary: m.decided.secondary.clone(),
            stages: m.stages.clone(),
            sizing: m.sizing.clone(),
            trials: m.trials.clone(),
            profile_run_id: profile_run_id.to_owned(),
            notes: m
                .notes
                .iter()
                .filter(|n| !n.starts_with(METHOD_NOTE))
                .map(|n| crate::util::strip_url_credentials(n))
                .collect(),
        };
        s.why = s.explain();
        s
    }

    /// `p99 997 ms → 146 ms, goodput unchanged; retry −420 ms per operation`.
    fn explain(&self) -> String {
        if self.pairs_count == 0 {
            return "no pair of its trials could be judged".to_owned();
        }
        let ms = crate::util::fmt_ms;
        let (a, b) = (&self.baseline, &self.candidate);
        let p99 =
            |m: &ArmMeans| format!("{}{}", if m.p99_censored { "≥ " } else { "" }, ms(m.p99_ms));
        let moved = match self.objective {
            ProveObjective::P99 => format!("p99 {} → {}", p99(a), p99(b)),
            ProveObjective::UnitMean => format!(
                "time per unit of work {} → {}",
                ms(a.unit_mean_ms.unwrap_or_default()),
                ms(b.unit_mean_ms.unwrap_or_default())
            ),
            ProveObjective::Goodput => format!(
                "goodput {:.0} → {:.0} ops/s",
                a.goodput_ops_per_s, b.goodput_ops_per_s
            ),
            ProveObjective::Failures => {
                let of = |k| {
                    let (n, all) = failures(&paired(&self.trials, k, self.pairs_count));
                    crate::util::percent(n / all.max(1.0), 2)
                };
                format!(
                    "failed operations {} → {}",
                    of(TrialKind::Baseline),
                    of(TrialKind::Candidate)
                )
            }
        };
        let (metric, _) = counterpart(self.objective);
        let cost = (self.secondary.iter())
            .find(|m| m.metric == metric)
            .map(|m| format!(", {}", output::other_metric(m)));
        let head = match self.verdict {
            ProveVerdict::Improved => format!("{moved}{}", cost.unwrap_or_default()),
            ProveVerdict::TradeOff => format!(
                "{moved}{}{}: a trade-off, {}",
                cost.unwrap_or_default(),
                (self.notes.iter())
                    .find_map(|n| n.strip_prefix(FAILS_MORE)?.split_once(", beyond"))
                    .map_or_else(String::new, |(s, _)| format!(", but {s}")),
                if self.kept() {
                    "kept so that what follows is measured without the refusals"
                } else {
                    "yours to choose"
                }
            ),
            ProveVerdict::Worse => format!("{moved}: worse"),
            // A gate overturned an improvement: its note says which.
            ProveVerdict::Inconclusive
                if self.objective_delta.low > 0.0 || self.objective_delta.high < 0.0 =>
            {
                self.notes
                    .iter()
                    .find(|n| n.contains("the verdict is inconclusive"))
                    .cloned()
                    .unwrap_or(moved)
            }
            ProveVerdict::Inconclusive => format!("{moved}: within the noise"),
        };
        // Where the time went from and to, beyond the intervals; of a change that is worse or
        // not proven, only what it added.
        let moved = |down: bool| {
            self.stages
                .iter()
                .find(|s| {
                    if down {
                        s.change_ms.high < 0.0
                    } else {
                        s.change_ms.low > 0.0
                    }
                })
                .map(|s| {
                    format!(
                        "{} {}{}",
                        s.stage,
                        if down { "−" } else { "+" },
                        ms(s.change_ms.estimate.abs())
                    )
                })
        };
        let from = moved(true).filter(|_| self.verdict.proven());
        let stages: Vec<String> = from.into_iter().chain(moved(false)).collect();
        if stages.is_empty() {
            return head;
        }
        format!("{head}; {} per operation", stages.join(", "))
    }

    /// The step on one line of the text result.
    pub(super) fn line(&self) -> String {
        let mark = match self.outcome {
            StepOutcome::Kept => green("  ✓ kept     "),
            StepOutcome::TradeOff => yellow("  ~ not kept "),
            StepOutcome::Dropped => dim("  ✗ dropped  "),
        };
        format!(
            "{mark} {}: {}\n             {}\n",
            self.finding,
            self.change.join(" "),
            dim(&self.why)
        )
    }
}

/// What [`save_step`] adds to the result of a proof of the whole operator.
#[derive(Default)]
pub(super) struct Walked {
    pub(super) steps: Vec<ProveStep>,
    pub(super) proof_step: Option<u64>,
    pub(super) interrupted: bool,
}

/// The service refuses requests over a limit: what is measured before that is remedied is
/// measured against the refusals.
fn is_limit(code: &str) -> bool {
    matches!(code, "throttling" | "rate_limit")
}

/// The findings a proof of the whole operator tries, in order: as the profile ranks them, its
/// low-confidence leads last. Throttling keeps its rank whatever its confidence: every other
/// number is measured against a limit that is refusing requests.
pub(super) fn remedies(findings: &[Finding]) -> Vec<&Finding> {
    let mut v = crate::analysis::findings::proof_candidates(findings);
    let rank = |f: &Finding| {
        findings
            .iter()
            .position(|x| std::ptr::eq(x, f))
            .unwrap_or(usize::MAX)
    };
    v.sort_by_key(|f| {
        (
            f.confidence == crate::analysis::capacity::Confidence::Low && !is_limit(&f.code),
            rank(f),
        )
    });
    v
}

/// What counts as the same change tried again: the finding, but of failed requests the remedy
/// too. Retries (`layers.retry`) come first, and how long they wait is another question.
fn tried_key(f: &Finding) -> String {
    match &f.remedy.path {
        Some(p) if f.code == "errors" => format!("{} {p}", f.code),
        _ => f.code.to_string(),
    }
}

/// `(attempts, changes kept before the last attempt)` of each finding tried.
#[derive(Default)]
struct Tried(BTreeMap<String, (usize, usize)>);

impl Tried {
    /// Not tried yet, or tried once and another change was kept since.
    fn allows(&self, code: &str, kept: usize) -> bool {
        self.0
            .get(code)
            .is_none_or(|(n, kept_before)| *n < 2 && kept > *kept_before)
    }

    /// `code` was tried; `kept` changes are kept now, its own included.
    fn add(&mut self, code: &str, kept: usize) {
        let e = self.0.entry(code.to_owned()).or_default();
        *e = (e.0 + 1, kept);
    }
}

/// `sets` followed by `more`; of two values of one path the later stands.
fn merged(sets: &[(String, String)], more: &[(String, String)]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = sets
        .iter()
        .filter(|(k, _)| !more.iter().any(|(m, _)| m == k))
        .cloned()
        .collect();
    v.extend(more.iter().cloned());
    v
}

fn is_interrupted(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<OprobeError>()
            .is_some_and(|o| o.code == ErrorCode::RunInterrupted)
    })
}

/// What a proof of the whole operator is expected to take: every remedy the run names, the
/// profiles between them and the total proof. At least: the first remedy, and a second proof
/// when there is more than one remedy.
fn whole_estimate(
    run: &Run,
    req: &ProveRequest,
    planned: &[(String, Planned)],
    budget: Option<Duration>,
) -> Option<ProofEstimate> {
    let (_, first) = planned.first()?;
    let mut e = first.estimate.clone();
    e.command = prove_command(req, run);
    e.findings = planned.iter().map(|(c, _)| c.clone()).collect();
    if planned.len() > 1 {
        let pair_s = |t: &TrialTimes| t.a_s + t.b_warm_s + t.cool_s;
        let slowest = planned
            .iter()
            .map(|(_, p)| pair_s(&p.times))
            .fold(0.0, f64::max);
        let profile_s = profile_window(run).as_secs_f64() + first.times.a_s;
        for (_, p) in &planned[1..] {
            e.sizing_trials_max_count += p.estimate.sizing_trials_max_count;
            e.pairs_max_count += p.estimate.pairs_max_count;
            e.trials_max_count += p.estimate.trials_max_count;
            e.eta_max_s += p.estimate.eta_max_s + profile_s;
        }
        // The total proof.
        e.pairs_max_count += first.max_pairs as u64;
        e.trials_max_count += 2 * first.max_pairs as u64;
        e.eta_max_s += first.max_pairs as f64 * slowest;
        e.pairs_min_count += first.estimate.pairs_min_count;
        e.trials_min_count += 2 * first.estimate.pairs_min_count;
        e.eta_min_s += first.estimate.pairs_min_count as f64 * pair_s(&first.times);
    }
    if let Some(b) = budget.map(|b| b.as_secs_f64()) {
        e.budget_s = Some(b);
        e.eta_max_s = e.eta_max_s.min(b);
        e.eta_min_s = e.eta_min_s.min(b);
    }
    Some(e)
}

/// The window the changed operator is profiled for: the run's own, within reason.
fn profile_window(run: &Run) -> Duration {
    let w = &run.report.spec.profile.workload;
    let d = w.duration.get();
    if w.replay.is_some() {
        d
    } else {
        d.min(MAX_PROFILE_WINDOW)
    }
}

/// Profile `run`'s workload on its operator with `sets`: what is left to change.
async fn profile_again(
    ctx: &Ctx,
    run: &Run,
    s: &Session,
    sets: &[(String, String)],
) -> Result<Run> {
    let mut p = crate::app::profile::spec_profile(ctx, run.report.spec.clone())?;
    p.operator.apply_edits(sets)?;
    p.workload.duration = crate::util::HumanDuration(profile_window(run));
    if let Some(need) = p.operator.layer_warmup() {
        p.workload.warmup = crate::util::HumanDuration(p.workload.warmup.get().max(need));
    }
    p.name = Some(format!("prove {} profile", s.prove_id()));
    p.validate()?;
    let rails = crate::app::run::rails(ctx, &p, &s.safety)?;
    let dataset_root = s.shared.root_for(ctx, &p, rails.read_only);
    let output = OutputOptions::default();
    let m = crate::app::measure::measure(
        ctx,
        p,
        crate::app::measure::Opts {
            target_name: run.report.target.name.clone(),
            operator_ref: Some(run.report.spec.operator_ref.clone()),
            rails,
            guard: s.guard.clone(),
            output: &output,
            cancel: &s.cancel,
            parent_id: Some(s.prove_id().to_owned()),
            // Cut at its end, the requests in flight there would read as lost connections.
            drain: true,
            tail_cut: None,
            dataset_root,
        },
    )
    .await?;
    if m.cancelled {
        return Err(OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into());
    }
    Ok(m.run)
}

/// Why a proof of the whole operator tried no further change.
enum Stop {
    /// Nothing left worth a change.
    Done,
    Budget,
    Interrupted,
}

/// `oprobe prove RUN`.
pub(super) async fn prove_operator(
    ctx: &Ctx,
    run: &Run,
    req: &ProveRequest,
    s: &Session,
) -> Result<ProveOutcome> {
    refuse_run(run, req)?;
    // Each remedy the run names, planned on the run: what the whole is estimated from, and a
    // change that cannot be made refused before anything runs.
    let probe = ProveRequest {
        budget: None,
        safety: Safety {
            dry_run: false,
            max_duration: None,
            ..req.safety.clone()
        },
        ..req.clone()
    };
    let mut planned = Vec::new();
    let mut first_error = None;
    for f in remedies(&run.report.findings) {
        let plan = remedy_change(run, f)
            .and_then(|c| plan_change(ctx, run, &probe, c))
            .map(|p| p.ok());
        match plan {
            Ok(Some(p)) => planned.push((f.code.to_string(), p)),
            Ok(None) => {}
            Err(e) => first_error = first_error.or(Some(e)),
        }
    }
    // A lead without a next command, or no remedy at all: as one change, which says so.
    if planned.is_empty() {
        return match first_error {
            Some(e) => Err(e),
            None => prove_one(ctx, run, req, s).await,
        };
    }
    let config = ctx.config()?;
    let budget = proof_budget(req, config.defaults.budgets.max_duration.as_deref())?;
    let estimate = whole_estimate(run, req, &planned, budget).expect("a remedy was planned");
    if req.safety.dry_run {
        let first = &planned[0].1;
        let mut dry = req.clone();
        dry.finding = Some(planned[0].0.clone());
        let plan = plan_change(ctx, run, &dry, first.change.clone())?;
        return match plan {
            Err(mut p) => {
                p.proof = Some(estimate);
                Ok(ProveOutcome::Plan(p))
            }
            Ok(_) => unreachable!("a dry run plans"),
        };
    }
    ctx.out.info(format!(
        "{} the whole operator · run {} · prove {}",
        bold("prove"),
        run.id(),
        s.prove_id()
    ));
    ctx.out.info(dim(&estimate.line()));
    ctx.out
        .bus()
        .emit(crate::events::EventKind::Estimate { proof: estimate });
    let mut orphans = s.orphans(ctx);

    let mut current = run.clone();
    let mut sets: Vec<(String, String)> = Vec::new();
    let mut steps: Vec<ProveStep> = Vec::new();
    let mut measured: Vec<Measured> = Vec::new();
    let mut tried = Tried::default();
    let mut long_warmup = false;
    let mut min_window: Option<(Duration, &'static str)> = None;
    // The slowest pair so far: what the total proof is reserved for.
    let mut pair_s = 0.0_f64;
    let mut notes: Vec<String> = Vec::new();
    let left = || {
        s.deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
    };
    let kept = |steps: &[ProveStep]| steps.iter().filter(|x| x.kept()).count();
    let stop = loop {
        if s.cancel.is_cancelled() {
            break Stop::Interrupted;
        }
        if steps.len() >= MAX_STEPS {
            notes.push(format!("stopped after {MAX_STEPS} changes"));
            break Stop::Done;
        }
        let k = kept(&steps);
        let todo: Vec<&Finding> = remedies(&current.report.findings)
            .into_iter()
            .filter(|f| tried.allows(&tried_key(f), k))
            .collect();
        let Some(f) = todo.first().copied() else {
            break Stop::Done;
        };
        let code = f.code.to_string();
        let key = tried_key(f);
        // The total proof is owed as soon as this is not the only change tried.
        let reserve = if steps.is_empty() && todo.len() == 1 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(pair_s * RESERVED_PAIRS)
        };
        let step_req = ProveRequest {
            finding: Some(code.clone()),
            budget: left().map(|l| format!("{}ms", l.saturating_sub(reserve).as_millis().max(1))),
            save: None,
            ..req.clone()
        };
        let plan = remedy_change(&current, f).and_then(|c| {
            // Nothing the operator does not have already.
            if c.fixed.is_empty() && c.sized.is_none() {
                return Ok(None);
            }
            Ok(plan_change(ctx, &current, &step_req, c)?.ok())
        });
        let planned = match plan {
            Ok(Some(p)) => p,
            Ok(None) => {
                tried.add(&key, usize::MAX);
                continue;
            }
            Err(e) => {
                notes.push(format!("{code} was not tried: {e:#}"));
                tried.add(&key, usize::MAX);
                continue;
            }
        };
        if !steps.is_empty()
            && left().is_some_and(|l| {
                l.saturating_sub(reserve).as_secs_f64() < planned.estimate.eta_min_s
            })
        {
            break Stop::Budget;
        }
        ctx.out.info(format!(
            "{} {}: {}",
            bold(&format!("step {}", steps.len() + 1)),
            code,
            planned.estimate.change.join(" ")
        ));
        ctx.out.bus().emit(crate::events::EventKind::ProveStep {
            step: steps.len() as u64,
            finding: Some(code.clone()),
            objective: objective_of(
                &step_req,
                Some(&code),
                for_retries(&current.report, Some(&code), &planned.change.paths()),
                &run.report.spec.profile.workload,
            ),
        });
        let (warm, window) = (planned.change.long_warmup, planned.change.min_window);
        pair_s = pair_s.max(planned.times.a_s + planned.times.b_warm_s + planned.times.cool_s);
        let m = match proof(ctx, &current, &step_req, s, planned).await {
            Ok(m) => m,
            Err(e) if is_interrupted(&e) && k > 0 => break Stop::Interrupted,
            Err(e) if is_budget_breach(&e) && !steps.is_empty() => break Stop::Budget,
            Err(e) => return Err(e),
        };
        let step = ProveStep::of(&m, current.id());
        ctx.out.info(step.line().trim_end().to_owned());
        let (is_kept, out_of_budget) = (step.kept(), m.budget_exceeded);
        steps.push(step);
        let step_sets = m.sets.clone();
        measured.push(m);
        // A kept change is in the operator: what is left of its finding is not its to change.
        tried.add(&key, if is_kept { usize::MAX } else { kept(&steps) });
        if is_kept {
            sets = merged(&sets, &step_sets);
            long_warmup |= warm;
            min_window = min_window.into_iter().chain(window).max_by_key(|(d, _)| *d);
        }
        if out_of_budget {
            break Stop::Budget;
        }
        if !is_kept {
            continue;
        }
        let again = profile_window(run).as_secs_f64() + 1.0;
        if left().is_some_and(|l| l.as_secs_f64() < again + pair_s * RESERVED_PAIRS) {
            // The step stands on its own proof, or the total proof takes what is left.
            break Stop::Budget;
        }
        ctx.out.info(dim("· profiling the changed operator"));
        current = match profile_again(ctx, run, s, &sets).await {
            Ok(r) => r,
            Err(e) if is_interrupted(&e) => break Stop::Interrupted,
            Err(e) if is_budget_breach(&e) => break Stop::Budget,
            Err(e) => return Err(e),
        };
        if let Err(why) = refuse_unjudged(&current) {
            notes.push(format!(
                "no further change was tried on the changed operator: {why:#}"
            ));
            break Stop::Done;
        }
    };
    if steps.is_empty() {
        return Err(match stop {
            Stop::Interrupted => {
                OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into()
            }
            _ => first_error.unwrap_or_else(|| {
                OprobeError::new(
                    ErrorCode::SafetyBudgetExceeded,
                    "the budget ran out before one change could be tried",
                )
                .with_hint("raise --max-duration")
                .into()
            }),
        });
    }

    let n_kept = kept(&steps);
    let mut interrupted = matches!(stop, Stop::Interrupted);
    let mut short = matches!(stop, Stop::Budget);
    if short {
        notes.push("the budget ended the proof before every remedy was tried".to_owned());
    }
    let mut total = None;
    // The only change tried, and kept: its proof compared the two operators already.
    if n_kept > 0 && steps.len() > 1 && !interrupted {
        // Judged on what the steps moved most; the trials ahead do not know which it was.
        let objective = steps
            .iter()
            .filter(|x| x.kept())
            .max_by(|a, b| {
                let size = |x: &ProveStep| (1.0 + x.objective_delta.estimate).max(1e-6).ln().abs();
                size(a).total_cmp(&size(b))
            })
            .map(|x| x.objective);
        let total_req = ProveRequest {
            objective: req.objective.or(objective),
            budget: left().map(|l| format!("{}ms", l.as_millis().max(1))),
            save: None,
            ..req.clone()
        };
        let change = Change {
            finding: None,
            fixed: sets.clone(),
            sized: None,
            long_warmup,
            max_requests_per_s: None,
            max_requests_per_op: None,
            min_window,
            notes: Vec::new(),
        };
        let planned = plan_change(ctx, run, &total_req, change)?.ok();
        if let Some(planned) = planned {
            ctx.out.info(format!(
                "{} the run's operator against the final one: {}",
                bold("total proof"),
                planned.estimate.change.join(" ")
            ));
            ctx.out.bus().emit(crate::events::EventKind::ProveStep {
                step: steps.len() as u64,
                finding: None,
                objective: objective_of(
                    &total_req,
                    None,
                    for_retries(&run.report, None, &[]),
                    &run.report.spec.profile.workload,
                ),
            });
            match proof(ctx, run, &total_req, s, planned).await {
                Ok(m) if m.pairs > 0 => {
                    let mut m = either_metric(run, m);
                    // One change kept: the result names its finding.
                    if n_kept == 1 {
                        m.finding = steps.iter().find(|x| x.kept()).map(|x| x.finding.clone());
                    }
                    total = Some(m);
                }
                Ok(_) => short = true,
                Err(e) if is_interrupted(&e) => interrupted = true,
                Err(e) if is_budget_breach(&e) => short = true,
                Err(e) => return Err(e),
            }
        }
    }
    let (mut m, proof_step) = match total {
        Some(m) => (m, None),
        None => {
            // What stands without a total proof: the first kept change, proven on the run's
            // own operator; else a trade-off; else the main cause's result.
            let at = steps
                .iter()
                .position(ProveStep::kept)
                .or_else(|| {
                    steps
                        .iter()
                        .position(|x| x.outcome == StepOutcome::TradeOff)
                })
                .unwrap_or(0);
            if n_kept > 0 && steps.len() > 1 {
                notes.push(format!(
                    "the final operator was not proven as a whole: this is step {} alone, proven on the run's operator",
                    at + 1
                ));
            }
            (measured.swap_remove(at), Some(at as u64))
        }
    };
    m.notes.extend(notes);
    m.budget_exceeded |= short;
    let out = save_step(
        ctx,
        run,
        req,
        s.prove_id(),
        m,
        Walked {
            steps,
            proof_step,
            interrupted,
        },
        &mut orphans,
    )?;
    Ok(ProveOutcome::Proved(Box::new(out)))
}

/// The total proof's rule: the final operator is better when at least one of goodput and p99 is,
/// and the other is no worse. Its pairs ran on one of the two; when that one shows no gain and
/// the other does, the other is what the result is about (a cost to the first is then a
/// trade-off). Each has its own 2.5 % chance of a false gain, so together at most 5 %.
fn either_metric(run: &Run, mut m: Measured) -> Measured {
    if m.decided.verdict.proven() || run.report.spec.profile.workload.replay.is_some() {
        return m;
    }
    let other = match m.obj {
        ProveObjective::Goodput => ProveObjective::P99,
        ProveObjective::P99 | ProveObjective::UnitMean => ProveObjective::Goodput,
        // Nothing else of such a run can be judged.
        ProveObjective::Failures => return m,
    };
    let min_pairs = crate::config::defaults()
        .prove
        .min_pairs
        .max(MIN_DECISIVE_PAIRS);
    let mut test = AbTest::new(other.higher_is_better(), min_pairs, m.max_pairs);
    for p in ab_pairs(other, &m.trials) {
        test.push(p);
    }
    if test.verdict() != AbVerdict::Improved || test.pairs() as u64 != m.pairs {
        return m;
    }
    let mut notes: Vec<String> = m
        .notes
        .iter()
        .filter(|n| n.starts_with(METHOD_NOTE))
        .cloned()
        .collect();
    let decided = decide(
        AbRun {
            test,
            decision: AbDecision::Decided,
            unjudged: None,
            ran_on: false,
        },
        &m.trials,
        (m.pairs, m.pairs, m.max_pairs),
        other,
        run,
        m.trial_window,
        (m.max_throttle, crate::analysis::diagnosis::MAX_ERROR_RATIO),
        &mut notes,
    );
    if !decided.verdict.proven() {
        return m;
    }
    m.obj = other;
    m.decided = decided;
    m.notes = notes;
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_change_is_tried_once_more_after_another_was_kept() {
        let mut t = Tried::default();
        assert!(t.allows("a", 0));
        t.add("a", 0);
        assert!(!t.allows("a", 0), "nothing changed since");
        assert!(t.allows("a", 1));
        t.add("a", 1);
        assert!(!t.allows("a", 2), "twice is enough");
        // A kept change waits for another one, not for itself.
        t.add("b", 2);
        assert!(!t.allows("b", 2));
        assert!(t.allows("b", 3));
    }

    #[test]
    fn the_later_value_of_a_path_stands() {
        let kv = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(
            merged(&[kv("a", "1"), kv("b", "1")], &[kv("a", "2")]),
            [kv("b", "1"), kv("a", "2")]
        );
    }
}
