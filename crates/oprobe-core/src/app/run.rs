//! `oprobe run`: measure each operator, build the report, save the run.

use std::io::IsTerminal;
use std::sync::Arc;

use anyhow::Result;
use schemars::JsonSchema;
use serde::Serialize;

use super::input::*;
use super::{Ctx, live};
use crate::config::Profile;
use crate::engine::measure::Rails;
use crate::engine::{Cancel, Progress, ProgressFn};
use crate::errors::{ErrorCode, OprobeError};
use crate::guard::{Budgets, Guard, Plan};
use crate::model::{Report, Run};
use crate::output::{CommandOutput, OutputFormat};
use crate::report::style::{bold, dim};
use crate::report::{brief, write_file};
use crate::util::ByteSize;

/// Result of `oprobe run`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunOutput {
    pub run_id: String,
    /// The saved run file (absent with `--no-save`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What the run found, in a few fields: the verdict, the key numbers, the findings.
    pub brief: RunBrief,
    /// The full report (`--detail`; `oprobe show RUN -o json` has it too).
    #[serde(rename = "report", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Box<Report>>,
    /// The report (serialized as `report` with `--detail`).
    #[serde(skip)]
    #[schemars(skip)]
    pub report: Report,
    /// The run used an operator a stored prove proved: where it landed against the proof.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<super::runs::Verification>,
    /// The run with its trace rows (not serialized).
    #[serde(skip)]
    #[schemars(skip)]
    pub full: Option<Box<Run>>,
    /// The budget that stopped this run (the run is partial; not serialized: the set's
    /// `error` says it).
    #[serde(skip)]
    #[schemars(skip)]
    pub breach: Option<crate::guard::BudgetBreach>,
}

impl RunOutput {
    pub(crate) fn new(
        run: Run,
        path: Option<String>,
        breach: Option<crate::guard::BudgetBreach>,
    ) -> Self {
        Self {
            run_id: run.id().to_owned(),
            path,
            brief: RunBrief::of(&run.report),
            detail: None,
            report: run.report.clone(),
            verified: None,
            full: Some(Box::new(run)),
            breach,
        }
    }

    /// The run holds a stored proof (`verified`): findings whose remedy it already runs are
    /// not proved again (11.1 U2; [`super::runs::settle_verified`]).
    pub(crate) fn settle(&mut self) {
        let Some(v) = self.verified.clone() else {
            return;
        };
        super::runs::settle_verified(&mut self.report, &v);
        if let Some(full) = &mut self.full {
            super::runs::settle_verified(&mut full.report, &v);
        }
        self.brief = RunBrief::of(&self.report);
    }

    /// Serialize the full report too (`--detail`).
    pub fn with_detail(&mut self) {
        self.detail = Some(Box::new(self.report.clone()));
    }
}

/// The brief of a run (`run -o json`): what an agent acts on. The full report is `--detail`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunBrief {
    /// The target as displayed (credentials removed).
    pub target: String,
    pub preset: String,
    /// Length of the measurement window.
    pub window_s: f64,
    /// Why the run stopped early (absent for a complete run).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<crate::model::PartialInfo>,
    pub verdict: BriefVerdict,
    pub numbers: BriefNumbers,
    /// Every finding, most important first.
    pub findings: Vec<BriefFinding>,
    /// A replay (`--replay`): whether it did the recorded work (`matched`), and in another time
    /// (`differs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay: Option<crate::replay::ReplayCheck>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct BriefVerdict {
    pub level: crate::model::VerdictLevel,
    /// One sentence: where the time went.
    pub headline: String,
    /// The run's own problems (corrupted data, more than 1 % failed, …).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// The key numbers.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct BriefNumbers {
    pub goodput_ops_per_s: f64,
    pub mib_per_s: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub ops_count: u64,
    pub error_ratio: f64,
    pub throttled_request_ratio: f64,
}

/// One finding: the cause, and its one remedy.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct BriefFinding {
    pub code: String,
    pub severity: crate::analysis::diagnosis::Severity,
    pub confidence: crate::analysis::capacity::Confidence,
    /// One sentence: what is wrong.
    pub cause: String,
    pub remedy: BriefRemedy,
    /// The next step (`oprobe prove RUN CODE`, or where to look), with its argv.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<crate::output::NextStep>,
}

/// A finding's remedy. Its value is not here: `oprobe prove` sizes it (`settings`).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct BriefRemedy {
    /// The operator path (absent when the remedy is not a layer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Paths changed with it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// The remedy in words.
    pub text: String,
}

impl RunBrief {
    pub(crate) fn of(r: &Report) -> Self {
        let n = crate::report::view::NumbersView::of(r);
        Self {
            target: r.target.display.clone(),
            preset: r.workload.preset.clone(),
            window_s: r.run.window_s,
            partial: r.run.partial.clone(),
            verdict: BriefVerdict {
                level: r.verdict.level,
                headline: r.verdict.headline.clone(),
                problems: r.verdict.problems.clone(),
            },
            numbers: BriefNumbers {
                goodput_ops_per_s: n.goodput_ops_per_s,
                mib_per_s: n.mib_per_s,
                p50_ms: n.p50_ms,
                p99_ms: n.p99_ms,
                ops_count: n.ops_count,
                error_ratio: n.error_ratio,
                throttled_request_ratio: n.throttled_request_ratio,
            },
            findings: crate::report::view::findings(r)
                .into_iter()
                .map(|f| BriefFinding {
                    next: f.next.map(|cli| {
                        let title = if cli.starts_with("oprobe prove") {
                            "prove the remedy"
                        } else {
                            "look closer"
                        };
                        crate::output::NextStep::new(title, cli)
                    }),
                    code: f.code,
                    severity: f.severity,
                    confidence: f.confidence,
                    cause: f.cause,
                    remedy: BriefRemedy {
                        path: f.remedy_path,
                        with: f.remedy_with,
                        text: f.remedy,
                    },
                })
                .collect(),
            replay: r.replay.clone(),
        }
    }
}

impl CommandOutput for RunOutput {
    fn next(&self) -> Vec<crate::output::NextStep> {
        let mut v = crate::app::next::after_run(&self.report);
        // A verified run ends the loop: nothing more to prove.
        if self.verified.as_ref().is_some_and(|x| x.held.confirmed()) {
            v.retain(|n| !n.cli.starts_with("oprobe prove"));
            // Of a replayed production workload it ends in production.
            if let Some(step) = crate::app::next::deploy(&self.report) {
                v.insert(0, step);
            }
        }
        v
    }

    fn text(&self) -> String {
        let mut o = match (&self.detail, &self.full) {
            // `--detail`: the whole profile, as `show RUN --detail`.
            (Some(_), Some(run)) => crate::report::terminal::render_run_with(run, true),
            _ => brief::render(&self.report),
        };
        if let Some(v) = &self.verified {
            let line = v.line();
            o += &format!(
                "  {}\n",
                if v.held.confirmed() {
                    crate::report::style::green(&line)
                } else {
                    crate::report::style::yellow(&line)
                }
            );
            if v.held.confirmed()
                && let Some(step) = crate::app::next::deploy(&self.report)
            {
                o += &format!("  {}:\n  next: {}\n", step.title, step.cli);
            }
        }
        o
    }
    fn exit_code(&self) -> u8 {
        self.report.verdict.exit_code
    }
}

/// Result of `oprobe run OPERATOR…`: one run per operator, in order, on the same workload;
/// with several operators, the comparison side by side.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunSet {
    pub runs: Vec<RunOutput>,
    /// Several operators: the side-by-side table and how each differs from the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<crate::report::view::CompareView>,
    /// The command's error: a spent budget stopped it (`safety.budget_exceeded`, exit 4) and
    /// `runs` holds what finished and the partial run it cut short, all saved; or a later
    /// operator could not run, or, under `run --prove -o json`, the proof failed after the
    /// runs, which stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<crate::errors::ErrorBody>,
    /// `run --prove`: the proof of the run's whole operator (absent when there was none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prove: Option<Box<super::prove::ProveOutput>>,
}

impl RunSet {
    /// What `run --prove` proves: the run whose findings name a remedy a prove can A/B test.
    /// `None` for several runs, a run a budget cut short, or a run with no such finding.
    pub fn provable(&self) -> Option<String> {
        let [one] = self.runs.as_slice() else {
            return None;
        };
        if self.error.is_some() || one.breach.is_some() {
            return None;
        }
        crate::analysis::findings::proof_candidates(&one.report.findings)
            .first()
            .map(|_| one.run_id.clone())
    }

    /// The runs, with the comparison when there are several.
    pub(crate) fn new(runs: Vec<RunOutput>) -> Self {
        let comparison = (runs.len() > 1).then(|| {
            let reports: Vec<&Report> = runs.iter().map(|r| &r.report).collect();
            crate::report::view::CompareView::of(&reports)
        });
        let error = runs
            .iter()
            .find_map(|r| r.breach.as_ref())
            .map(|b| crate::errors::classify(&b.to_error(), ""));
        Self {
            runs,
            comparison,
            error,
            prove: None,
        }
    }
}

impl CommandOutput for RunSet {
    fn next(&self) -> Vec<crate::output::NextStep> {
        if let Some(p) = &self.prove {
            return p.next();
        }
        match self.runs.as_slice() {
            [one] => one.next(),
            _ => vec![crate::app::next::list_runs()],
        }
    }

    fn text(&self) -> String {
        let Some(cmp) = &self.comparison else {
            let mut o: String = self.runs.iter().map(|r| r.text()).collect();
            if let Some(p) = &self.prove {
                o += &p.text();
            }
            return o;
        };
        // Side by side: one row per operator, then each operator's top finding.
        let rows: Vec<Vec<String>> = cmp
            .rows
            .iter()
            .map(|r| {
                vec![
                    r.operator.clone(),
                    format!("{:.1}", r.goodput_ops_per_s),
                    crate::util::fmt_ms(r.p50_ms),
                    crate::util::fmt_ms(r.p99_ms),
                    format!("{:.2}%", r.throttled_request_ratio * 100.0),
                    r.failed_ops_count.to_string(),
                    r.top_finding.clone().unwrap_or_else(|| "—".into()),
                ]
            })
            .collect();
        let mut o = format!(
            "{} {} operators · the same workload\n",
            bold("compare"),
            cmp.rows.len()
        );
        o += &crate::report::style::table(
            &[
                "operator",
                "ops/s",
                "p50",
                "p99",
                "throttled",
                "errors",
                "top finding",
            ],
            &rows,
            2,
        );
        for d in &cmp.differences {
            o += &format!("  {}\n", dim(d));
        }
        for r in &self.runs {
            if let Some(f) = r.report.findings.first() {
                let next = f.remedy.next.clone().unwrap_or_default();
                o += &format!(
                    "  {} {}: {} {}\n",
                    dim("·"),
                    r.report.spec.operator_ref,
                    f.cause,
                    dim(&next)
                );
            }
        }
        // Each run by its id (N3): 9.3.3 printed `oprobe show RUN --detail`, and the ids were
        // to be looked up with `show --list`.
        for r in &self.runs {
            o += &dim(&format!(
                "  oprobe show {} --detail   # {}\n",
                r.report.run.id, r.report.spec.operator_ref
            ));
        }
        o
    }

    fn exit_code(&self) -> u8 {
        if let Some(e) = &self.error {
            return e.exit_code();
        }
        // The loop ends on the proof's verdict.
        if let Some(p) = &self.prove {
            return p.exit_code();
        }
        self.runs.iter().map(|r| r.exit_code()).max().unwrap_or(0)
    }
}

/// Result of `oprobe run --dry-run`: the plan of every operator.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunPlan {
    pub plans: Vec<Plan>,
}

impl CommandOutput for RunPlan {
    /// The access check's error, when the target refused it (the exit code of the run that
    /// would fail on it).
    fn exit_code(&self) -> u8 {
        self.plans
            .iter()
            .filter_map(|p| p.access.as_ref()?.error.as_ref())
            .map(|e| e.exit_code())
            .max()
            .unwrap_or(0)
    }

    fn next(&self) -> Vec<crate::output::NextStep> {
        // A target that refused the check: the run would fail the same way.
        if self.exit_code() != 0 {
            return Vec::new();
        }
        match self.plans.as_slice() {
            [p] => PlanOutput {
                plan: p.clone(),
                proof: None,
            }
            .next(),
            _ => Vec::new(),
        }
    }

    fn warnings(&self) -> Vec<String> {
        self.plans.iter().flat_map(|p| p.warnings.clone()).collect()
    }

    fn text(&self) -> String {
        self.plans
            .iter()
            .map(|p| {
                PlanOutput {
                    plan: p.clone(),
                    proof: None,
                }
                .text()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Result of `--dry-run`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct PlanOutput {
    /// The plan of one run (of one trial, for `prove --dry-run`).
    pub plan: Plan,
    /// `prove --dry-run`: the whole proof, every trial of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<super::prove::ProofEstimate>,
}

impl CommandOutput for PlanOutput {
    fn warnings(&self) -> Vec<String> {
        self.plan.warnings.clone()
    }
    fn next(&self) -> Vec<crate::output::NextStep> {
        if let Some(pr) = &self.proof {
            return vec![crate::output::NextStep::new("prove it", pr.command.clone())];
        }
        let p = &self.plan;
        if p.command.is_empty() {
            return Vec::new();
        }
        vec![crate::output::NextStep::new("run it", p.command.clone())]
    }
    fn text(&self) -> String {
        let p = &self.plan;
        let mut o = String::new();
        if let Some(pr) = &self.proof {
            o += &pr.text();
            o += &dim("each trial:\n");
        }
        let dur = |s: f64| {
            crate::util::HumanDuration(std::time::Duration::from_secs_f64(s.max(0.0))).to_string()
        };
        o += &format!(
            "{} {} · {} · {} workers · {} warmup + {} window{}\n",
            bold(if self.proof.is_some() {
                "trial"
            } else {
                "plan"
            }),
            p.target,
            p.preset,
            p.concurrency_count,
            dur(p.warmup_s),
            dur(p.duration_s),
            if p.read_only { " · read-only" } else { "" }
        );
        o += &format!(
            "  ~{} operations · ~{} requests · ~{} transferred\n",
            p.estimated_ops_count,
            p.estimated_requests_count,
            crate::util::fmt_bytes(p.estimated_bytes)
        );
        o += &format!(
            "  writes {} objects under {} · deletes {}\n",
            p.objects_written_count, p.run_prefix, p.objects_deleted_count
        );
        o += &format!("  ETA {:.0}s\n", p.eta_s);
        if let Some(b) = p.budgets.line() {
            o += &format!("  budgets {b}\n");
        }
        for a in &p.assumptions {
            o += &format!("  {}\n", dim(&format!("assumes {a}")));
        }
        for w in &p.warnings {
            o += &format!("  {} {w}\n", crate::report::style::yellow("warning:"));
        }
        match &p.access {
            Some(a) => {
                o += &a.text();
                o += &dim("dry run: only the access check was sent; nothing was stored\n");
            }
            None => o += &dim("dry run: nothing was sent to the target\n"),
        }
        o
    }
}

impl crate::guard::Access {
    /// `access: list ✓ · write + delete ✓`, or the error and its hint.
    fn text(&self) -> String {
        use crate::report::style::{green, red};
        let mark = |ok: bool| if ok { green("✓") } else { red("✗") };
        let mut parts = vec![format!("list {}", mark(self.list))];
        match self.write_delete {
            Some(ok) => parts.push(format!("write + delete {}", mark(ok))),
            None if self.error.is_none() => parts.push(dim("no writes (read-only)")),
            None => {}
        }
        let mut o = format!("  access: {}\n", parts.join(" · "));
        if let Some(e) = &self.error {
            o += &format!("  {} {}\n", red("error:"), e.message);
            if let Some(h) = &e.hint {
                o += &format!("  {} {h}\n", dim("hint:"));
            }
        }
        o
    }
}

/// `layers: retry, timeout · read.concurrent=1 · http=auto`: the operator in one line.
pub(crate) fn operator_summary(o: &crate::operator::OperatorSpec) -> String {
    let layers: Vec<&str> = crate::operator::diff::LAYER_ORDER
        .iter()
        .copied()
        .filter(|n| crate::operator::diff::layer_rust(o, n).is_some())
        .collect();
    let mut parts = vec![if layers.is_empty() {
        "no layers".to_owned()
    } else {
        format!("layers: {}", layers.join(", "))
    }];
    if let Some(n) = o.http_limit() {
        parts.push(format!("http limit {n}"));
    }
    parts.push(format!("read.concurrent={}", o.read_concurrent()));
    if !o.http.keep_alive {
        parts.push("keep-alive off".into());
    }
    parts.join(" · ")
}

/// Parse the safety flags into budgets; unset ones come from `[defaults.budgets]`.
/// A duration budget that cannot hold `profile`'s warmup and a second of its window (or the
/// whole window, when shorter) is refused before anything is sent: the run it stops could not
/// be judged (10.0 P2.2).
pub(crate) fn refuse_unjudgeable_duration(profile: &Profile, b: &Budgets) -> Result<()> {
    let Some(max) = b.max_duration_s else {
        return Ok(());
    };
    let w = &profile.workload;
    let needs = w.warmup.get().as_secs_f64() + w.duration.get().as_secs_f64().min(1.0);
    if max >= needs {
        return Ok(());
    }
    let s = |v: f64| {
        if v.fract().abs() < 1e-9 {
            format!("{v:.0}s")
        } else {
            format!("{v:.1}s")
        }
    };
    Err(OprobeError::new(
        ErrorCode::SafetyBudgetExceeded,
        format!(
            "the duration budget ({}) is too short: a run that can be judged needs at least {} (its {} warmup and a second of its window)",
            s(max),
            s(needs),
            s(w.warmup.get().as_secs_f64()),
        ),
    )
    .with_hint(format!(
        "raise --max-duration to well over {} (`--dry-run` estimates the whole run), or shorten the warmup with --set warmup=…",
        s(needs)
    ))
    .into())
}

pub(crate) fn budgets(ctx: &Ctx, s: &Safety) -> Result<Budgets> {
    let bad = |flag: &str, e: anyhow::Error| -> anyhow::Error {
        OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("invalid {flag}: {e:#}"),
        )
        .into()
    };
    let mut b = Budgets {
        max_requests_count: s.max_requests,
        max_bytes: s
            .max_bytes
            .as_deref()
            .map(|v| v.parse::<ByteSize>().map(|b| b.0))
            .transpose()
            .map_err(|e| bad("--max-bytes", e))?,
        max_duration_s: s
            .max_duration
            .as_deref()
            .map(|v| {
                crate::input::positive_duration(v)
                    .map(|d| d.as_secs_f64())
                    .map_err(anyhow::Error::from)
            })
            .transpose()
            .map_err(|e| bad("--max-duration", e))?,
    };
    ctx.config()?.defaults.budgets.apply(&mut b)?;
    Ok(b)
}

/// The safety rails of one measurement (a new run id each call).
pub(crate) fn rails(ctx: &Ctx, profile: &Profile, s: &Safety) -> Result<Rails> {
    let budgets = budgets(ctx, s)?;
    // The user chose no object size of a replay: a log of large objects is not generated
    // without a word.
    if let Some(plan) = profile.workload.replay.as_ref().and_then(|r| r.plan())
        && budgets.max_bytes.is_none()
        && plan.dataset_bytes() > crate::replay::MAX_DATASET_BYTES
    {
        return Err(OprobeError::new(
            ErrorCode::SafetyRefused,
            format!(
                "the replay reads objects of {} in all, which it would generate first",
                crate::util::fmt_bytes(plan.dataset_bytes())
            ),
        )
        .with_hint("replay a shorter part with -d, or allow it with --max-bytes")
        .into());
    }
    Rails::new(profile, s.read_only, s.idempotency_key.as_deref(), budgets)
}

/// Progress for this output mode: a live line on a terminal, messages on stderr otherwise.
pub(crate) fn progress_for(ctx: &Ctx, total_s: f64) -> (ProgressFn, Option<Arc<live::LiveLine>>) {
    let quiet = ctx.out.quiet;
    if quiet || ctx.out.non_interactive || !std::io::stderr().is_terminal() {
        let msg: ProgressFn = Arc::new(move |p| {
            if let Progress::Message(m) = p
                && !quiet
            {
                crate::output::stderr_line(m);
            }
        });
        return (msg, None);
    }
    let line = Arc::new(live::LiveLine::new(std::time::Duration::from_secs_f64(
        total_s,
    )));
    let l2 = line.clone();
    (Arc::new(move |p| l2.update(p)), Some(line))
}

/// No progress at all (prove's trials report through prove's own lines).
pub(crate) fn quiet_progress() -> ProgressFn {
    Arc::new(|_| {})
}

/// The `--json` report file.
pub(crate) fn save_outputs(r: &Report, o: &OutputOptions) -> Result<()> {
    if let Some(p) = &o.json {
        write_file(p, &serde_json::to_string_pretty(r)?)?;
    }
    Ok(())
}

/// Measure a resolved profile under the safety rails and the command's guard, build the
/// report and save the run. Every measurement of a command that measures several times passes
/// the same guard, so the budgets cover the whole command; once it has tripped, the next
/// measurement refuses at once. A dry run never gets here ([`super::App::run`] plans it).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn measure_guarded(
    ctx: &Ctx,
    profile: Profile,
    target_name: Option<String>,
    operator_ref: Option<String>,
    safety: &Safety,
    output: &OutputOptions,
    guard: Option<Arc<Guard>>,
    cancel: &Cancel,
) -> Result<RunOutput> {
    let rails = rails(ctx, &profile, safety)?;
    for w in crate::guard::workload_warnings(&profile) {
        ctx.out.warn(w);
    }
    if ctx.out.format == OutputFormat::Text {
        ctx.out.info(format!(
            "{} {} {}",
            bold("oprobe"),
            profile.target().display(),
            dim(&format!(
                "· {} · {} · run {}",
                crate::model::build::workload_info(&profile).preset,
                operator_summary(&profile.operator),
                rails.run_id
            ))
        ));
    }
    let m = super::measure::measure_to_breach(
        ctx,
        profile,
        super::measure::Opts {
            target_name,
            operator_ref,
            rails,
            guard,
            output,
            cancel,
            parent_id: None,
            drain: true,
            tail_cut: None,
            dataset_root: None,
        },
    )
    .await?;
    Ok(RunOutput::new(
        m.run,
        m.path.map(|p| p.display().to_string()),
        m.breach,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 7.0.0 printed a 0.5 s warmup as `0s warmup` (K6).
    #[test]
    fn the_plan_prints_durations_like_everywhere_else() {
        let p = Plan {
            warmup_s: 0.5,
            duration_s: 2.5,
            ..Default::default()
        };
        let text = PlanOutput {
            plan: p,
            proof: None,
        }
        .text();
        assert!(text.contains("500ms warmup + 2500ms window"), "{text}");
    }
}
