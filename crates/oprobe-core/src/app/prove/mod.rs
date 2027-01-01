//! `oprobe prove RUN [FINDING] [--with PATH=VALUE]…` (design v6 §8 "Prove", v14): the only
//! source of numbers. `oprobe prove RUN` proves the whole operator ([`walk`]), one change after
//! another; each of them, and `prove RUN FINDING` or `--with`, goes so:
//!
//! 1. **Choose the change**: the finding's remedy, or `--with`.
//! 2. **Size it**: when the remedy is a size (a limit, a gap, a concurrency), a bracket search
//!    over that one value with short trials picks the objective's knee — the smallest value
//!    within `KNEE_RATIO` of the best — subject to `--max-throttle`.
//! 3. **A/B test**: interleaved A/B pairs in a balanced order (blocks of one `AB` and one
//!    `BA`, drawn from the run's seed) with a sequential test (`AbTest`) on the objective
//!    against a noise floor learned from each side's trial-to-trial spread, until a decision,
//!    the pair limit or the wall-time budget (`--max-duration`). A trial that ends throttled
//!    is followed by a cool-down (`cool_down`), so it does not drain the limit the next
//!    trial — often the other arm — starts against.
//! 4. **Decide**: `improved | worse | inconclusive` on the objective (goodput = successful
//!    operations per second, or p99): whether its sequential, order-adjusted 95 % interval
//!    excludes no change — the one rule every look and the verdict share. A changed operator
//!    that throttles or fails more than the run allows, and more than the current one,
//!    gained nothing it can keep: an improvement is `inconclusive`, and a regression stays
//!    `worse` (`throttle_gate`, `error_gate`).
//!    Intervals are log-ratio (never below −100 %) and Wilson/Newcombe for shares; secondary
//!    metrics are shown, never decisive.
//! 5. **Save**: every trial is a run whose `parent_id` is this prove (hidden from
//!    `show --list` unless `--all`); the result is stored as `<id>.prove.json`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Ctx;
use super::input::{OutputOptions, Safety};
use crate::analysis::stats::Interval;
use crate::analysis::verdict::{
    AbDecision, AbTest, AbVerdict, MIN_EFFECT, P99_CLIFF_RATIO, candidate_first, count_resolution,
    log_ratio, noise_floor_of_pairs, p99_on_a_cliff, p99_rank_band, p99_spread, paired_difference,
    ratio_difference,
};
pub use crate::analysis::verdict::{AbPair, MAX_PAIRS, MIN_DECISIVE_PAIRS};
use crate::config::Profile;
use crate::engine::Cancel;
use crate::errors::{ErrorCode, OprobeError, exit};
use crate::model::{Finding, Run, RunId};
use crate::operator::{OperatorDiff, OperatorSpec};
use crate::output::{CommandOutput, NextStep};
use crate::report::style::{bold, dim, green, red, yellow};
use crate::util::ByteSize;

mod ab;
mod output;
mod plan;
mod save;
mod size;
/// What the trials' p99 is of, when the application labels its work, with the p50 beside it.
fn unit_note(obj: ProveObjective, trials: &[ProveTrial]) -> Option<String> {
    let p50 = |kind: TrialKind| {
        let v: Vec<f64> = (trials.iter().filter(|t| t.kind == kind))
            .filter_map(|t| t.unit_p50_ms)
            .collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    };
    let (a, b) = (p50(TrialKind::Baseline)?, p50(TrialKind::Candidate)?);
    let ms = crate::util::fmt_ms;
    Some(format!(
        "{} of a unit of work the application labels, not of an operation; a unit's p50 {} → {}",
        if obj == ProveObjective::UnitMean {
            "the time judged and the p99 are those"
        } else {
            "p99 is that"
        },
        ms(a),
        ms(b)
    ))
}

#[cfg(test)]
pub(crate) mod tests;
mod trials;
mod walk;

pub use self::ab::{Converged, ab_pairs, convergence};
pub(crate) use self::ab::{failures, failures_rose};
pub use self::output::ProveOutput;
pub use self::plan::ProofEstimate;
pub use self::walk::{ArmMeans, ProveStep, StageDelta, StepOutcome};
use self::{ab::*, output::*, plan::*, save::*, size::*, trials::*, walk::*};

/// Schema id of [`ProveOutput`].
pub const PROVE_SCHEMA: &str = "oprobe.prove/11";

/// The prove schemas this version reads: its own and the major before.
pub(crate) const PROVE_SCHEMAS_READ: &[&str] = &[PROVE_SCHEMA, "oprobe.prove/10"];

/// A value within this share of the best objective is as good: the knee is the smallest one.
pub(crate) const KNEE_RATIO: f64 = 0.03;

/// TailCutLayer sets no deadline before its first samples: trials of a tail-cut change warm up.
use crate::operator::TAIL_CUT_WARMUP;

/// What prove judges a change on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProveObjective {
    /// Successful operations per second.
    #[default]
    Goodput,
    /// The p99 operation latency.
    P99,
    /// How long a unit of work the application labels takes, on average: what a replay of such
    /// an application is judged on (17.0). Its tail counts by how often it comes, so far fewer
    /// units tell two operators apart than a p99 needs.
    UnitMean,
    /// The share of operations that fail: what an operator without retries (or with too few) is
    /// judged on (18.5). Its latency and goodput describe failures, so no proof stood on them,
    /// and the one remedy that mattered could not be proved.
    Failures,
}

impl ProveObjective {
    /// The objective the remedy of finding `code` is proved on (the one its `next` names).
    pub fn of_finding(code: &str) -> Self {
        match crate::analysis::findings::proof_objective(code) {
            Some("p99") => Self::P99,
            _ => Self::Goodput,
        }
    }

    /// The objective the remedy of finding `code` of report `r` is proved on.
    pub fn of(r: &crate::model::Report, code: &str) -> Self {
        let path = (r.findings.iter())
            .find(|f| f.code == code)
            .and_then(|f| f.remedy.path.as_deref());
        match for_retries(r, Some(code), &path.into_iter().collect::<Vec<_>>()) {
            ForRetries::No => Self::of_finding(code),
            _ => Self::Failures,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Goodput => "goodput",
            Self::P99 => "p99",
            Self::UnitMean => "time per unit of work",
            Self::Failures => "failed operations",
        }
    }

    /// The trial field it reads.
    pub(crate) fn metric(self) -> &'static str {
        match self {
            Self::Goodput => "goodput_ops_per_s",
            Self::P99 => "p99_ms",
            Self::UnitMean => "unit_mean_ms",
            Self::Failures => "error_ratio",
        }
    }

    /// The objective of a trial.
    pub(crate) fn value(self, t: &ProveTrial) -> f64 {
        match self {
            Self::Goodput => t.goodput_ops_per_s,
            Self::P99 => t.p99_ms,
            // A trial without a unit has nothing to compare ([`AbPair::comparable`]).
            Self::UnitMean => t.unit_mean_ms.unwrap_or_default(),
            // Half a failure more than were counted: none at all is the best answer, and is
            // compared as a ratio like the rest.
            Self::Failures => (t.failed_ops() + 0.5) / (t.ops_count as f64 + 1.0),
        }
    }

    /// More of the objective is better (goodput), or less is (p99).
    pub fn higher_is_better(self) -> bool {
        self == Self::Goodput
    }

    /// `v` is within the knee ratio of `best`.
    fn within(self, v: f64, best: f64) -> bool {
        match self {
            Self::Goodput => v >= best * (1.0 - KNEE_RATIO),
            Self::P99 | Self::UnitMean | Self::Failures => v <= best * (1.0 + KNEE_RATIO),
        }
    }

    /// `a` is better than `b`.
    fn better(self, a: f64, b: f64) -> bool {
        match self {
            Self::Goodput => a > b,
            Self::P99 | Self::UnitMean | Self::Failures => a < b,
        }
    }
}

/// `oprobe prove`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProveRequest {
    /// The run whose operator to change (RUNREF)
    pub run: String,
    /// The finding whose remedy to prove alone (default: the whole operator: every remedy
    /// in turn, what helps kept, the run's operator against the final one at the end)
    pub finding: Option<String>,
    /// The change to prove instead of the finding's remedy: `PATH=VALUE` pairs
    pub with: Vec<String>,
    /// What the change is judged on (unset: the finding's own, [`ProveObjective::of_finding`]:
    /// p99 for `throttling` and `rate_limit`, whose remedies pace and cannot raise goodput).
    /// 9.7: the CLI defaulted to goodput while `next` and the app said p99, so the docs'
    /// `oprobe prove last throttling --save op.toml` ended inconclusive and saved nothing.
    pub objective: Option<ProveObjective>,
    /// Share of throttled requests a sized value may cause (default 0.001)
    pub max_throttle_ratio: Option<f64>,
    /// Wall-time budget of the whole proof, e.g. 5m (`safety.max_duration` when unset): no
    /// trial starts that would not end within it
    pub budget: Option<String>,
    /// A/B pairs at most (3–12; at least 3 are needed to decide)
    pub pairs: usize,
    /// Measurement window of one trial (default 2s, at most the run's own window)
    pub trial_duration: Option<String>,
    /// Write the proven operator to an `op.toml` file or `[operators.NAME]` when `improved`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save: Option<String>,
    pub safety: Safety,
}

impl Default for ProveRequest {
    fn default() -> Self {
        Self {
            run: "last".into(),
            finding: None,
            with: Vec::new(),
            objective: None,
            max_throttle_ratio: None,
            budget: None,
            pairs: crate::config::prove_defaults::MAX_PAIRS,
            trial_duration: None,
            save: None,
            safety: Safety::default(),
        }
    }
}

/// The verdict on the objective.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProveVerdict {
    Improved,
    /// The objective improved, and the other performance metric (goodput for a p99 objective,
    /// p99 for a goodput one) regressed beyond its own interval: a choice, not a fix
    /// (design v10 P1.5).
    TradeOff,
    Worse,
    Inconclusive,
}

impl ProveVerdict {
    /// The objective is proven better: improved, or a trade-off at a stated cost.
    pub fn proven(self) -> bool {
        matches!(self, Self::Improved | Self::TradeOff)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Improved => "improved",
            Self::TradeOff => "trade_off",
            Self::Worse => "worse",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// What a trial was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrialKind {
    /// A sizing trial of the bracket search (the change at `value`).
    Sizing,
    /// The current operator (A).
    Baseline,
    /// The changed operator (B).
    Candidate,
}

/// One trial run of a prove (an event as it finishes, and a row of the result).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProveTrial {
    pub kind: TrialKind,
    /// The A/B pair (0-based) of a baseline or candidate trial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<u64>,
    /// The sized value of a sizing trial (or the candidate's), as `--set` writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The stored trial run (a child of the prove).
    pub run_id: String,
    pub goodput_ops_per_s: f64,
    /// A lower bound ("≥") when `censored_ops_count` > 0.
    pub p99_ms: f64,
    pub ops_count: u64,
    /// The median operation (18.3; absent in earlier results).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ms: Option<f64>,
    /// Operations still in flight when the trial's window ended: cut there, their latencies
    /// are censored at the window's end (lower bounds) and counted in `p99_ms`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub censored_ops_count: u64,
    pub requests_count: u64,
    pub throttled_count: u64,
    pub throttled_request_ratio: f64,
    /// Operations that failed for reasons other than throttling, per operation.
    pub error_ratio: f64,
    /// Within `--max-throttle` and the error ratio a run allows (1 %), and, for the remedy of
    /// a `rate_limit` finding, sending no more requests per second than the fitted limit.
    pub feasible: bool,
    /// How far off this trial's p99 can be, as a log ratio: a quarter of the log width of the
    /// latencies at the ranks 0.99·n ± 2·√(0.0099·n) of its n operations (the p99's
    /// order-statistic interval). Above 0.17 those latencies differ by more than 2×: the p99
    /// sits on a cliff. Absent when 0, and in results of 9.2 and earlier.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub p99_spread_ratio: f64,
    /// Bytes the service sent and received in request and response bodies (9.4; absent in
    /// earlier results): what a remedy costs in transfer, against `logical_bytes`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub backend_bytes: u64,
    /// Bytes the application read and wrote (9.4; absent in earlier results).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub logical_bytes: u64,
    /// The mean operation's time by stage (14.0; absent in earlier results).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<StageMs>,
    /// A replay of an application that labels its work: its units, whose p99 `p99_ms` then is
    /// (15.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_p50_ms: Option<f64>,
    /// How long one took on average (17.0; absent in earlier results), and the standard error of
    /// that mean, as a share of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mean_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unit_mean_error_ratio: f64,
}

impl ProveTrial {
    /// The operations that failed for reasons other than throttling.
    pub(crate) fn failed_ops(&self) -> f64 {
        (self.error_ratio * self.ops_count as f64).round()
    }
}

/// The time one stage takes of a trial's mean operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StageMs {
    /// `queue`, `cache`, `connect`, `upload`, `server`, `download`, `retry`, `client`.
    pub stage: String,
    pub ms_per_op: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// The sizing step: the path, the values tried and the knee.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Sizing {
    /// The sized operator path.
    pub path: String,
    /// The chosen value (the knee), as `--set` writes it.
    pub value: String,
    /// Where the search started and why.
    pub start: String,
    /// Some value met `--max-throttle` (otherwise the least throttled one was chosen).
    pub feasible: bool,
    /// Why no trial ran (the value was taken from the evidence instead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmeasured: Option<String>,
}

/// A secondary metric: shown, never decisive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SecondaryMetric {
    /// `p99_ms`, `goodput_ops_per_s`, `throttled_request_ratio`, `error_ratio`.
    pub metric: String,
    /// Mean over the baseline trials (in the metric's unit).
    pub baseline: f64,
    /// Mean over the candidate trials.
    pub candidate: f64,
    /// Relative change (log ratio) for positive metrics, absolute difference (Newcombe) for
    /// shares; always within range.
    pub change: Interval,
}

/// One operator path and its value (`--with`/`--set PATH=VALUE`, typed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Setting {
    pub path: String,
    pub value: serde_json::Value,
}

impl Setting {
    /// `PATH=VALUE` edits as settings: a value TOML reads as a number or a boolean is one
    /// (`on`/`off` are booleans, as `--set` takes them); anything else is a string.
    pub(crate) fn of(edits: &[String]) -> Vec<Self> {
        edits
            .iter()
            .filter_map(|e| e.split_once('='))
            .map(|(path, raw)| {
                let value = match raw.trim() {
                    "on" => serde_json::Value::Bool(true),
                    "off" => serde_json::Value::Bool(false),
                    v => format!("v = {v}")
                        .parse::<toml::Table>()
                        .ok()
                        .and_then(|t| t.get("v").cloned())
                        .filter(|v| {
                            matches!(
                                v,
                                toml::Value::Integer(_)
                                    | toml::Value::Float(_)
                                    | toml::Value::Boolean(_)
                            )
                        })
                        .and_then(|v| serde_json::to_value(v).ok())
                        .unwrap_or_else(|| serde_json::Value::String(v.to_owned())),
                };
                Self {
                    path: path.to_owned(),
                    value,
                }
            })
            .collect()
    }
}

/// What `prove` produced.
#[derive(Clone, Debug)]
pub enum ProveOutcome {
    /// `safety.dry_run`: the plan of one trial (every trial runs the same workload).
    Plan(Box<super::run::PlanOutput>),
    Proved(Box<ProveOutput>),
}

/// The secret options of `spec` that were given by value: oprobe stores no secret, and where
/// the operator came from (a configured operator, an operator file) does not give them back.
fn unstored_secrets(ctx: &Ctx, spec: &crate::model::RunSpec) -> Vec<String> {
    let redacted = |v: &String| v == crate::model::spec::REDACTED;
    let Ok(replayed) = super::profile::spec_profile(ctx, spec.clone()) else {
        return Vec::new();
    };
    spec.profile
        .operator
        .options
        .iter()
        .filter(|(k, v)| redacted(v) && !replayed.operator.options.contains_key(*k))
        .map(|(k, _)| format!("options.{k}"))
        .collect()
}

/// A prove that fails for want of credentials, of a run whose secrets were given by value
/// (`unstored`, [`unstored_secrets`]): the error says they were not stored, and how to give
/// them again. Any other error is returned as it is.
fn explain_unstored_secrets(e: anyhow::Error, scheme: &str, unstored: &[String]) -> anyhow::Error {
    if unstored.is_empty() {
        return e;
    }
    let body = crate::errors::classify(&e, scheme);
    if !matches!(
        body.code,
        ErrorCode::AuthNoCredentials | ErrorCode::AuthDenied
    ) {
        return e;
    }
    OprobeError::new(
        body.code,
        format!(
            "{}: the run was given {} by value, and oprobe stores no secret value",
            body.message,
            unstored.join(", ")
        ),
    )
    .with_hint(
        "provide the credentials through the environment or a configured operator, then prove again",
    )
    .into()
}

/// `oprobe prove`.
pub(crate) async fn prove(ctx: &Ctx, req: ProveRequest, cancel: Cancel) -> Result<ProveOutcome> {
    if let Some(dest) = &req.save
        && let Some(p) = ctx.app().show_prove(&super::RunRef(req.run.clone()))?
    {
        return save_stored(ctx, p.0, dest, &req);
    }
    let run = ctx.store().load(&req.run)?;
    let unstored = unstored_secrets(ctx, &run.report.spec);
    let scheme = run.report.spec.profile.operator.scheme();
    let s = Session::new(ctx, &req, cancel)?;
    // Dropped last: after the trials' own cleanup.
    let _made = run
        .report
        .spec
        .profile
        .operator
        .target()
        .ok()
        .map(|t| crate::engine::operator::MadeDirs::of(&t));
    // Neither a finding nor a change named: the whole operator (14.0).
    let res = if req.finding.is_none() && req.with.is_empty() {
        walk::prove_operator(ctx, &run, &req, &s).await
    } else {
        prove_one(ctx, &run, &req, &s).await
    };
    // Every way out of the trials, an error or an interruption included.
    s.shared.delete(ctx).await;
    res.map_err(|e| explain_unstored_secrets(e, &scheme, &unstored))
}

/// What every trial of one prove shares, whichever of its steps it belongs to: the id its runs
/// are children of, the dataset they read, the budgets and Ctrl-C.
pub(super) struct Session {
    shared: SharedDataset,
    safety: Safety,
    guard: Option<std::sync::Arc<crate::guard::Guard>>,
    cancel: Cancel,
    /// When the wall-time budget of the whole proof ends.
    deadline: Option<Instant>,
}

impl Session {
    fn new(ctx: &Ctx, req: &ProveRequest, cancel: Cancel) -> Result<Self> {
        let config = ctx.config()?;
        let budget = proof_budget(req, config.defaults.budgets.max_duration.as_deref())?;
        let mut safety = req.safety.clone();
        // The budget also bounds the trials themselves (with room for the last one's cleanup).
        safety.max_duration = budget.map(|b| format!("{}ms", (b.as_millis() as u64) * 2));
        let guard = crate::engine::measure::guard_for(&super::run::budgets(ctx, &safety)?);
        Ok(Self {
            shared: SharedDataset::new(RunId::new().to_string()),
            safety,
            guard,
            cancel,
            deadline: budget.map(|b| Instant::now() + b),
        })
    }

    fn prove_id(&self) -> &str {
        &self.shared.prove_id
    }

    /// Until the prove result is saved, its trial runs belong to nothing: an interruption, an
    /// error or a dropped future deletes them, or no `show --rm` could ever reach them.
    fn orphans(&self, ctx: &Ctx) -> OrphanTrials {
        OrphanTrials {
            store: ctx.store(),
            prove_id: self.prove_id().to_owned(),
            armed: true,
        }
    }
}

/// One change: the finding's remedy, or `--with`.
async fn prove_one(ctx: &Ctx, run: &Run, req: &ProveRequest, s: &Session) -> Result<ProveOutcome> {
    let planned = match plan_step(ctx, run, req)? {
        Ok(p) => p,
        Err(plan) => return Ok(ProveOutcome::Plan(plan)),
    };
    let obj = objective_of(
        req,
        planned.change.finding.as_deref(),
        for_retries(
            &run.report,
            planned.change.finding.as_deref(),
            &planned.change.paths(),
        ),
        &planned.base.workload,
    );
    ctx.out.info(format!(
        "{} {} · {} · run {} · prove {}",
        bold("prove"),
        planned.change.finding.as_deref().unwrap_or("change"),
        obj.label(),
        run.id(),
        s.prove_id()
    ));
    ctx.out.info(dim(&planned.estimate.line()));
    ctx.out.bus().emit(crate::events::EventKind::Estimate {
        proof: planned.estimate.clone(),
    });
    let mut orphans = s.orphans(ctx);
    let measured = proof(ctx, run, req, s, planned).await?;
    let out = save_step(
        ctx,
        run,
        req,
        s.prove_id(),
        measured,
        Walked::default(),
        &mut orphans,
    )?;
    Ok(ProveOutcome::Proved(Box::new(out)))
}

/// Steps 2 to 4 of a proof: size the planned change on `run`'s operator, run the pairs, decide.
async fn proof(
    ctx: &Ctx,
    run: &Run,
    req: &ProveRequest,
    s: &Session,
    planned: Planned,
) -> Result<Measured> {
    let Planned {
        max_pairs,
        max_throttle,
        change,
        base,
        trial_window,
        window_note,
        short_warmup,
        budget,
        estimate: _,
        times,
    } = planned;
    let defaults = crate::config::defaults().prove;
    let target_name =
        crate::operator::resolve::resolve(&run.report.spec.operator_ref, &*ctx.config()?)
            .ok()
            .and_then(|(_, s)| s.name());
    let mut t = Trials {
        ctx,
        run,
        base: base.clone(),
        prove_id: s.prove_id().to_owned(),
        shared: &s.shared,
        safety: s.safety.clone(),
        guard: s.guard.clone(),
        cancel: s.cancel.clone(),
        pace: Pacing::new(budget),
        // The changed operator's trials are expected to take what a warmed one does; a cold
        // TailCutLayer's (its long warm-up) have their own expectation.
        per_trial: [Expected::new(times.a_s), Expected::new(times.b_warm_s)],
        per_cold_tail_cut: Expected::new(
            times
                .b_first_s
                .max(times.a_s - short_warmup.as_secs_f64() + TAIL_CUT_WARMUP.as_secs_f64()),
        ),
        short_warmup,
        warmed_baseline_tc: None,
        warmed_candidate_tc: None,
        limits: Feasible {
            max_throttle: sizing_throttle_limit(run, change.finding.as_deref(), max_throttle),
            max_error: crate::analysis::diagnosis::MAX_ERROR_RATIO,
            max_requests_per_s: change.max_requests_per_s,
            max_requests_per_op: change.max_requests_per_op,
        },
        out: Vec::new(),
        target_name,
        breach: None,
        stalled: (0, 0),
    };
    let retries = for_retries(&run.report, change.finding.as_deref(), &change.paths());
    let obj = objective_of(req, change.finding.as_deref(), retries, &base.workload);
    // Step 2: size.
    let mut notes = change.notes.clone();
    notes.extend(window_note);
    if obj == ProveObjective::Failures && req.objective.is_some_and(|o| o != obj) {
        notes.push("the run's operations fail for want of a retry: judged on how many fail, since the latency and goodput of such a run describe failures".to_owned());
    }
    if base.workload.replay.is_some() && req.objective == Some(ProveObjective::Goodput) {
        notes.push("a replay does the work that was recorded, no more: judged on how long it takes, not on goodput".to_owned());
    }
    if let Some(plan) = base.workload.replay.as_ref().and_then(|r| r.plan()) {
        notes.extend(plan.too_few_units());
    }
    if base.workload.replay.as_ref().is_some_and(|r| r.undeclared) {
        notes.push(crate::replay::UNDECLARED.to_owned());
    }
    let (sizing, value) = size_step(
        &mut t,
        &change,
        obj,
        (defaults.max_sizing_trials, max_throttle),
        &mut notes,
    )
    .await?;
    let sets = sets_at(&change, value, run);
    // Step 3: interleaved A/B with the sequential test.
    let ab = ab_step(
        ctx,
        &mut t,
        obj,
        &sets,
        sizing.as_ref().map(|s| s.value.clone()),
        (defaults.min_pairs.max(MIN_DECISIVE_PAIRS), max_pairs),
        run.report.spec.seed,
        change.long_warmup,
        &mut notes,
    )
    .await?;
    let pairs = ab.test.pairs() as u64;
    // Complete pairs that ran, judged or not: what the gates read.
    let ran = pairs + u64::from(ab.unjudged.is_some());
    // Ctrl-C between two trials stops the loop like one during a trial: the prove is
    // interrupted (exit 130, its trials deleted), not a result of the pairs that happened to run.
    if s.cancel.is_cancelled() && t.breach.is_none() {
        return Err(OprobeError::new(ErrorCode::RunInterrupted, "prove interrupted").into());
    }
    // No trial ran at all (the wall-time budget): nothing to show. A breach saved its trial,
    // so the prove is saved too.
    if pairs == 0 && t.out.is_empty() && t.breach.is_none() {
        return Err(t.breach.take().unwrap_or_else(|| {
            OprobeError::new(
                ErrorCode::SafetyBudgetExceeded,
                "the budget ran out before one pair of trials could run",
            )
            .with_hint("raise --max-duration")
            .into()
        }));
    }
    // Trials ran but a budget stopped the prove early: the result reads what was measured,
    // and is saved, so its trials stay attached (`show --rm PROVE` removes them).
    let budget_exceeded = t.breach.is_some() || ran == 0;
    if let Some(e) = &t.breach {
        notes.push(format!(
            "a budget stopped the prove after {pairs} pair{} of trials ({e:#}): the verdict reads what was measured",
            if pairs == 1 { "" } else { "s" }
        ));
    } else if ran == 0 {
        notes.push("the budget ran out before one pair of trials could run".to_owned());
    }
    let cooled = t.pace.cooled;
    if cooled.0 > 0 {
        notes.push(format!(
            "{} trial{} ended throttled: the prove cooled down before the next one ({} in all), so no trial started against a limit the one before it had drained",
            cooled.0,
            if cooled.0 == 1 { "" } else { "s" },
            crate::util::fmt_ms(cooled.1.as_secs_f64() * 1000.0)
        ));
    }
    notes.extend(t.stall_note());
    notes.extend(unit_note(obj, &t.out));
    // Step 4: decide.
    let decided = decide(
        ab,
        &t.out,
        (pairs, ran, max_pairs),
        obj,
        run,
        trial_window,
        (max_throttle, t.limits.max_error),
        &mut notes,
    );
    let stages = stage_deltas(&t.out, pairs, max_pairs);
    Ok(Measured {
        finding: change.finding.clone(),
        stages,
        sets,
        sizing,
        obj,
        decided,
        pairs,
        max_pairs,
        max_throttle,
        trials: std::mem::take(&mut t.out),
        budget_exceeded,
        notes,
        trial_window,
    })
}

/// Whether a change is there to make fewer operations fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForRetries {
    /// The run fails so many of them that nothing else of it can be judged.
    Alone,
    /// The change gives a failed request another attempt.
    ByDefault,
    No,
}

/// What a change of `paths` on the run of report `r` is for.
fn for_retries(r: &crate::model::Report, finding: Option<&str>, paths: &[&str]) -> ForRetries {
    use crate::analysis::findings::{WANTS_RETRIES, wants_retries};
    if wants_retries(r) {
        ForRetries::Alone
    } else if finding == Some("errors") && paths.iter().any(|p| WANTS_RETRIES.contains(p)) {
        ForRetries::ByDefault
    } else {
        ForRetries::No
    }
}

/// What a proof is judged on: the request's, else the finding's own (9.7 P1).
fn objective_of(
    req: &ProveRequest,
    finding: Option<&str>,
    retries: ForRetries,
    w: &crate::config::WorkloadSpec,
) -> ProveObjective {
    match (retries, req.objective) {
        (ForRetries::Alone, _) | (ForRetries::ByDefault, None) => return ProveObjective::Failures,
        _ => {}
    }
    match (&w.replay, req.objective) {
        // A replay starts its operations when the recording did, whatever the operator: only
        // how long they take can improve, and the units of work they belong to when the
        // application says what those are.
        (Some(_), Some(ProveObjective::P99)) => ProveObjective::P99,
        (Some(r), _) => match r.plan().and_then(|p| p.judged_unit_rate()) {
            Some(_) => ProveObjective::UnitMean,
            None => ProveObjective::P99,
        },
        (None, asked) => asked.unwrap_or_else(|| ProveObjective::of_finding(finding.unwrap_or(""))),
    }
}
