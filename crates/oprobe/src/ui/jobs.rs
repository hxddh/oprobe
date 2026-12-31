//! Long work off the UI thread: `App::run` and `App::prove` on a Tokio runtime of their own,
//! drawing their progress from the sink's live stream (`EventBus::subscribe_live`). The UI
//! polls a job's shared state ([`Job::peek`]) and only ever reads copies of it. Loading a run
//! ([`off_thread`]) uses the same runtime.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::app::prove::AbPair;
use crate::app::{App, Cancel, EventSink, ProveOutcome, ProveRequest, RunOutcome, RunRequest};
use crate::engine::Progress;
use crate::events::Live;
use crate::operator::OperatorSpec;
use crate::trace::Phase;

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("oprobe-app")
            .thread_stack_size(8 * 1024 * 1024)
            .build()
            .expect("tokio runtime")
    })
}

/// Run blocking work (loading a run file) on the engine's threads; `None` if it panicked.
pub async fn off_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    runtime().spawn_blocking(move || {
        let _ = tx.send(f());
    });
    rx.await.ok()
}

/// The verdict of a Prove with its evidence and the proven diff.
#[derive(Clone, Debug, PartialEq)]
pub struct Proved {
    pub prove_id: String,
    pub run_id: String,
    pub objective: crate::app::ProveObjective,
    pub verdict: crate::app::ProveVerdict,
    pub delta: (f64, f64, f64),
    pub significant: bool,
    pub pairs: u64,
    /// The A/B pairs in order: each one's objective, fewest operations and trial order.
    pub ab: Vec<AbPair>,
    /// The A/B pairs the prove planned at most (the boundary of its interval).
    pub max_pairs: usize,
    /// Last completed A/B pair's stored `(baseline_run_id, candidate_run_id)`, for Compare.
    pub trial_ids: Option<(String, String)>,
    /// The other metrics (shown, never decisive).
    pub secondary: Vec<Secondary>,
    /// Every metric with its interval, for the forest plot (core's `charts::Forest`; `None`
    /// when no pair was judged).
    pub forest: Option<crate::report::charts::Forest>,
    /// The proven change as `PATH=VALUE` pairs (sized values included).
    pub change: Vec<String>,
    pub rust: String,
    pub toml: String,
    /// The layers as OpenDAL's string configuration; empty when the change is not in them.
    pub options: String,
    /// The sizing sweep (core's [`crate::report::view::SizingView`]) and the path it sized.
    pub sizing: Vec<crate::report::view::SizingView>,
    pub sized_path: Option<String>,
    /// What the prove notes about its method, and where it ran.
    pub notes: Vec<String>,
    pub environment: String,
    /// A's and B's latency distributions, each pooled over its trials (core's
    /// `App::prove_tails`; `None` when the trials are not in the store) (9.9 O5).
    /// The steps of a proof of the whole operator (empty for one change).
    pub steps: Vec<crate::app::prove::ProveStep>,
    /// The time of each stage before and after, with its interval.
    pub stages: Vec<crate::app::prove::StageDelta>,
    /// The means of the total proof's A and B (`None` when a step's proof is the result).
    pub total: Option<(crate::app::prove::ArmMeans, crate::app::prove::ArmMeans)>,
    pub tails: Option<(
        crate::report::view::LatencyCdf,
        crate::report::view::LatencyCdf,
    )>,
}

impl Proved {
    /// The catalog's word for the verdict.
    pub fn verdict_key(&self) -> &'static str {
        use crate::app::ProveVerdict::*;
        match self.verdict {
            Improved => "prove.improved",
            TradeOff => "prove.trade_off",
            Worse => "prove.worse",
            Inconclusive => "prove.inconclusive",
        }
    }

    /// Only a change that held is offered for saving, as `prove --save` does.
    pub fn savable(&self) -> bool {
        self.verdict == crate::app::ProveVerdict::Improved && !self.change.is_empty()
    }

    /// With A's and B's pooled tails from the store ([`crate::app::App::prove_tails`]).
    pub fn with_tails(mut self, app: &crate::app::App, p: &crate::app::ProveOutput) -> Self {
        self.tails = app.prove_tails(p);
        self
    }

    /// Convert a [`crate::app::ProveOutput`] (live or loaded from `<id>.prove.json`) into the
    /// UI's [`Proved`] summary.
    pub fn from_output(p: crate::app::ProveOutput) -> Self {
        use crate::app::prove::TrialKind;
        let v = crate::report::view::ProveView::of(&p);
        let trial_ids = (0..p.pairs_count).rev().find_map(|pair| {
            let a = p
                .trials
                .iter()
                .find(|t| t.kind == TrialKind::Baseline && t.pair == Some(pair))?;
            let b = p
                .trials
                .iter()
                .find(|t| t.kind == TrialKind::Candidate && t.pair == Some(pair))?;
            (!a.run_id.is_empty() && !b.run_id.is_empty())
                .then(|| (a.run_id.clone(), b.run_id.clone()))
        });
        let max_pairs = p.planned_pairs();
        let forest = crate::report::charts::Forest::of(&p);
        let total = (!p.steps.is_empty() && p.proof_step.is_none())
            .then(|| p.arms())
            .flatten();
        Self {
            total,
            steps: p.steps,
            stages: p.stages,
            forest,
            prove_id: p.prove_id,
            run_id: p.run_id,
            objective: p.objective,
            verdict: p.verdict,
            delta: (
                p.objective_delta.estimate,
                p.objective_delta.low,
                p.objective_delta.high,
            ),
            significant: p.objective_delta.low > 0.0 || p.objective_delta.high < 0.0,
            pairs: p.pairs_count,
            ab: crate::app::prove::ab_pairs(p.objective, &p.trials),
            max_pairs,
            trial_ids,
            secondary: p.secondary.iter().map(Secondary::of).collect(),
            change: p.change,
            rust: p.diff.rust,
            toml: p.diff.toml,
            options: p.diff.options,
            sizing: v.sizing,
            sized_path: v.sized_path,
            notes: v.notes,
            environment: v.environment,
            tails: None,
        }
    }
}

/// A secondary metric of a Prove: a relative change, or for a share (`throttled`, `errors`) a
/// difference in percentage points.
#[derive(Clone, Debug, PartialEq)]
pub struct Secondary {
    /// `p99_ms`, `goodput_ops_per_s`, `throttled_request_ratio`, `error_ratio`.
    pub metric: String,
    /// Relative change (`0.1` = +10 %), or the difference of two shares (`0.005` = +0.5 pp).
    pub change: f64,
    /// `change` is a difference of shares, shown in percentage points.
    pub points: bool,
}

impl Secondary {
    fn of(s: &crate::app::prove::SecondaryMetric) -> Self {
        Self {
            metric: s.metric.clone(),
            change: s.change.estimate,
            points: s.metric.ends_with("_ratio"),
        }
    }

    /// The metric's name in the app's language.
    pub fn label(&self) -> String {
        metric_label(&self.metric)
    }

    /// `p99 −12.0%`, `Throttled +0.500 pp`.
    pub fn text(&self) -> String {
        let v = if self.points {
            super::fmt::points(self.change)
        } else {
            super::fmt::delta(self.change)
        };
        format!("{} {v}", self.label())
    }
}

/// A prove metric's name in the app's language (`p99_ms` → `p99`).
pub fn metric_label(metric: &str) -> String {
    let key = match metric {
        "p99_ms" => "metric.p99",
        "goodput_ops_per_s" => "metric.goodput",
        "unit_mean_ms" => "metric.unit_mean",
        "throttled_request_ratio" => "metric.throttled",
        "error_ratio" => "metric.errors",
        "requests_per_op" => "metric.requests_per_op",
        "backend_bytes_per_logical_byte" => "metric.bytes_moved",
        other => return other.to_owned(),
    };
    super::i18n::tr(key).to_owned()
}

/// The secondary metrics on one line, captioned as not decisive (shares in percentage
/// points), in the app's language.
pub fn secondary_line(s: &[Secondary]) -> String {
    if s.is_empty() {
        return String::new();
    }
    let items: Vec<String> = s.iter().map(Secondary::text).collect();
    super::i18n::trf("operator.secondary", &[&items.join(" · ")])
}

/// How a job ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The runs it saved, in order.
    Ran(Vec<String>),
    Proved(Box<Proved>),
    Failed {
        message: String,
        hint: Option<String>,
        /// The partial run saved before it failed (a budget stopped it).
        run: Option<String>,
    },
    Stopped,
}

/// What the UI reads of a running job.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub phase: Option<Phase>,
    pub elapsed_s: f64,
    pub total_s: f64,
    /// Goodput over the run so far (the live sparkline).
    pub spark: Vec<f64>,
    pub ops_per_s: f64,
    pub p99_ms: f64,
    pub errors: u64,
    pub throttled: u64,
    pub cleaning: bool,
    /// Prove's A/B trials as they finish (core pairs them: `app::prove::ab_pairs`).
    pub trials: Vec<crate::app::prove::ProveTrial>,
    /// The step a proof of the whole operator is at, its finding (`None`: the total proof)
    /// and what its pairs are judged on.
    pub step: Option<(u64, Option<String>, crate::app::ProveObjective)>,
    /// The A/B pairs the running prove planned at most (`--pairs`).
    pub prove_pairs: usize,
    /// The running prove's plan (core's `ProofEstimate`), once it is made.
    pub estimate: Option<crate::app::prove::ProofEstimate>,
    /// Trials the running prove finished, sizing trials included.
    pub trials_done: usize,
    /// Operators measured so far (a run of several operators).
    pub done_count: usize,
    pub outcome: Option<Outcome>,
}

const SPARK_POINTS: usize = 240;

/// What a job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Run,
    Prove,
}

/// A running `run` or `prove`.
#[derive(Clone)]
pub struct Job {
    state: Arc<Mutex<State>>,
    cancel: Cancel,
    kind: JobKind,
    /// What it works on: a run's operators, a prove's run.
    label: Arc<str>,
    started: std::time::Instant,
}

impl State {
    /// A running prove's progress, for people: its plan first, then trials against the
    /// plan's most and the clock against its ETA (10.0 P4).
    pub fn prove_progress(&self) -> String {
        use crate::ui::fmt::clock_s;
        use crate::ui::i18n::{tr, trf};
        match &self.estimate {
            None => tr("operator.prove_planning").to_owned(),
            Some(e) => trf(
                "operator.prove_progress",
                &[
                    &self.trials_done,
                    &e.trials_max_count,
                    &clock_s(self.elapsed_s),
                    &clock_s(e.eta_max_s),
                ],
            ),
        }
    }
}

impl Job {
    /// The state now (a copy).
    pub fn peek(&self) -> State {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // A prove's clock is the whole proof's, in whole seconds (its trials' snapshots are
        // not shown), against the plan's longest ETA.
        if self.kind == JobKind::Prove && s.outcome.is_none() {
            s.elapsed_s = self.started.elapsed().as_secs() as f64;
            s.total_s = s.estimate.as_ref().map_or(0.0, |e| e.eta_max_s);
        }
        s
    }

    /// Ask the job to stop (it still removes its test data).
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    pub fn finished(&self) -> bool {
        self.peek().outcome.is_some()
    }

    fn start(total_s: f64, kind: JobKind, label: &str) -> (Self, EventSink) {
        let is_prove = kind == JobKind::Prove;
        let state = Arc::new(Mutex::new(State {
            total_s,
            ..Default::default()
        }));
        let sink = EventSink::silent();
        let st = state.clone();
        sink.bus().subscribe_live(Arc::new(move |e: &Live| {
            let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
            match e {
                Live::Progress(Progress::Snapshot(snap)) => {
                    s.phase = Some(snap.phase);
                    s.cleaning = false;
                    // Prove streams discrete completed A/B trials via `EventKind::Trial`;
                    // skipping 100 ms snapshot churn avoids re-rendering the convergence plot
                    // ten times per second while a trial is measuring.
                    if !is_prove && snap.phase == Phase::Measure {
                        s.elapsed_s = snap.elapsed_s;
                        s.ops_per_s = snap.summary.ops_per_s;
                        s.p99_ms = snap.summary.latency.p99;
                        s.errors = snap.summary.failed_ops;
                        s.throttled = snap.resilience.throttled_responses;
                        s.spark.push(snap.summary.ops_per_s);
                        if s.spark.len() > SPARK_POINTS {
                            // Halve the resolution rather than drop the start.
                            s.spark = s
                                .spark
                                .chunks(2)
                                .map(|c| c.iter().sum::<f64>() / c.len() as f64)
                                .collect();
                        }
                    }
                }
                Live::Progress(Progress::Message(_)) => {}
                Live::CleaningUp => s.cleaning = true,
                Live::Finished { .. } => {
                    s.done_count += 1;
                    s.spark.clear();
                }
            }
        }));
        (
            Self {
                state,
                cancel: Cancel::new(),
                kind,
                label: label.into(),
                started: std::time::Instant::now(),
            },
            sink,
        )
    }

    fn finish(
        state: &Arc<Mutex<State>>,
        cancel: &Cancel,
        scheme: &str,
        res: anyhow::Result<Outcome>,
    ) {
        let outcome = match res {
            Ok(o) => o,
            Err(_) if cancel.is_cancelled() => Outcome::Stopped,
            Err(e) => {
                let body = crate::errors::classify(&e, scheme);
                Outcome::Failed {
                    message: body.message,
                    hint: body.hint,
                    run: None,
                }
            }
        };
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.cleaning = false;
        s.outcome = Some(outcome);
    }

    /// `App::run`: measure the operators of `req` one after another.
    pub fn run(app: App, req: RunRequest) -> Self {
        let scheme = req.operators.first().map_or_else(
            || "s3".to_owned(),
            |op| crate::operator::resolve::scheme_of(op, app.config().ok().as_deref()),
        );
        let total = req
            .workload
            .duration
            .as_deref()
            .and_then(|d| crate::util::parse_duration(d).ok())
            .unwrap_or(Duration::from_secs(10))
            .as_secs_f64();
        let (job, sink) = Self::start(total, JobKind::Run, &req.operators.join(" "));
        let (state, cancel) = (job.state.clone(), job.cancel.clone());
        runtime().spawn(async move {
            let res = app.run(req, sink, cancel.clone()).await.map(|o| match o {
                RunOutcome::Run(set) => match set.error {
                    // A spent budget is the job's error, and the partial run is saved. It
                    // cancels the run itself: as an `Err` it read as "stopped" (18.1 said
                    // nothing).
                    Some(e) => Outcome::Failed {
                        message: e.message,
                        hint: e.hint,
                        run: set.runs.into_iter().map(|r| r.run_id).next_back(),
                    },
                    None => Outcome::Ran(set.runs.into_iter().map(|r| r.run_id).collect()),
                },
                RunOutcome::Plan(_) => Outcome::Ran(Vec::new()),
            });
            Self::finish(&state, &cancel, &scheme, res);
        });
        job
    }

    /// `App::prove`: A/B-test a change of `base` (the run's operator).
    pub fn prove(app: App, req: ProveRequest, base: OperatorSpec) -> Self {
        let scheme = crate::operator::resolve::scheme_of(&base.url, None);
        let (job, sink) = Self::start(0.0, JobKind::Prove, &req.run);
        job.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prove_pairs = req.pairs;
        let st_trials = job.state.clone();
        sink.bus()
            .subscribe(Arc::new(move |e: &crate::events::Event| {
                use crate::app::prove::TrialKind;
                use crate::events::EventKind;
                let mut s = st_trials.lock().unwrap_or_else(|e| e.into_inner());
                match &e.kind {
                    EventKind::Estimate { proof } => s.estimate = Some(proof.clone()),
                    EventKind::Trial { trial } => {
                        s.trials_done += 1;
                        // Sizing sweeps are never A/B pairs.
                        if trial.kind != TrialKind::Sizing {
                            s.trials.push(trial.clone());
                        }
                    }
                    // The trials that follow are the next step's.
                    EventKind::ProveStep {
                        step,
                        finding,
                        objective,
                    } => {
                        s.step = Some((*step, finding.clone(), *objective));
                        s.trials.clear();
                    }
                    _ => {}
                }
            }));
        let (state, cancel) = (job.state.clone(), job.cancel.clone());
        runtime().spawn(async move {
            let res = app.prove(req, sink, cancel.clone()).await.map(|o| match o {
                ProveOutcome::Proved(p) => {
                    let tails = app.prove_tails(&p);
                    let mut proved = Proved::from_output(*p);
                    proved.tails = tails;
                    Outcome::Proved(Box::new(proved))
                }
                ProveOutcome::Plan(_) => Outcome::Stopped,
            });
            Self::finish(&state, &cancel, &scheme, res);
        });
        job
    }
}

/// The plan of prove `req` (its dry run: nothing is written). It blocks: off the UI thread.
pub fn prove_plan(app: &App, mut req: ProveRequest) -> Result<crate::ui::data::PlanView, String> {
    req.safety.dry_run = true;
    match runtime().block_on(app.prove(req, EventSink::silent(), Cancel::new())) {
        Ok(ProveOutcome::Plan(p)) => Ok(crate::ui::data::prove_plan_view(*p)),
        Ok(ProveOutcome::Proved(_)) => Err("the dry run of a prove ran it".to_owned()),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// Every job that has not ended, so quitting can stop them and wait for their cleanup.
static LIVE: Mutex<Vec<Job>> = Mutex::new(Vec::new());

/// Track `job` until it ends.
pub fn track(job: &Job) {
    let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|j| !j.finished());
    l.push(job.clone());
}

/// Whether any job still runs (its cleanup included).
pub fn busy() -> bool {
    let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|j| !j.finished());
    !l.is_empty()
}

/// A job quitting waits for: what it is, what it works on, and whether it has stopped
/// measuring and is removing its test data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub kind: JobKind,
    pub label: String,
    pub cleaning: bool,
}

/// Ask every job to stop (each still removes its test data).
pub fn stop_all() {
    for j in LIVE.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        j.stop();
    }
}

/// The jobs that have not ended.
pub fn left() -> Vec<Left> {
    let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|j| !j.finished());
    l.iter()
        .map(|j| Left {
            kind: j.kind,
            label: j.label.to_string(),
            cleaning: j.peek().cleaning,
        })
        .collect()
}

/// Give up on the jobs that have not ended (quitting waited long enough): they are no
/// longer waited for. What they were.
pub fn abandon() -> Vec<Left> {
    note_open_uploads();
    let left = left();
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    left
}

/// Stop every job and wait (at most `grace`) until each has cleaned up. The jobs that had
/// not by then are given up on: what they were.
pub fn shutdown(grace: Duration) -> Vec<Left> {
    stop_all();
    let deadline = std::time::Instant::now() + grace;
    let mut noted = std::time::Instant::now() - Duration::from_secs(1);
    while busy() {
        // Until the aborts are done, the writes still open are recorded beside the run's
        // marker, as the CLI does from its first signal: a SIGKILL after SIGTERM (a logout,
        // `docker stop`) leaves them named for the next run (9.10 E3: the app recorded none).
        if noted.elapsed() >= Duration::from_millis(200) {
            note_open_uploads();
            noted = std::time::Instant::now();
        }
        if std::time::Instant::now() >= deadline {
            return abandon();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Vec::new()
}

/// Record the writes still open beside their runs' markers (`note_open_uploads`).
pub fn note_open_uploads() {
    oprobe_core::store::pending::note_open_uploads(&oprobe_core::engine::upload::open_uploads());
}

/// What was left of a job quitting gave up on, for the log and the terminal (the app's
/// dialog says it in the app's language).
pub fn left_line(l: &Left) -> String {
    let what = match l.kind {
        JobKind::Run => format!("the run of {}", l.label),
        JobKind::Prove => format!("the prove of run {}", l.label),
    };
    let state = if l.cleaning {
        "was still removing its test data"
    } else {
        "had not stopped"
    };
    format!(
        "{what} {state} when oprobe quit: objects under its `oprobe-run-*/` prefix may be left on the target (the next run against it removes them)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_shares_read_as_percentage_points_in_both_languages() {
        let s = vec![
            Secondary {
                metric: "p99_ms".into(),
                change: -0.12,
                points: false,
            },
            Secondary {
                metric: "throttled_request_ratio".into(),
                change: 0.005,
                points: true,
            },
            Secondary {
                metric: "error_ratio".into(),
                change: -0.0002,
                points: true,
            },
        ];
        // Each test runs on its own thread: the language is per thread.
        super::super::i18n::set(super::super::i18n::Lang::En);
        let en = secondary_line(&s);
        assert!(en.contains("p99 −12.0%"), "{en}");
        assert!(en.contains("Throttled +0.500 pp"), "{en}");
        assert!(en.contains("Errors −0.0200 pp"), "{en}");
        assert!(en.contains("percentage points"), "{en}");
        super::super::i18n::set(super::super::i18n::Lang::Zh);
        let zh = secondary_line(&s);
        assert!(zh.contains("被限流 +0.500 pp"), "{zh}");
        assert!(zh.contains("百分点"), "{zh}");
        super::super::i18n::set(super::super::i18n::Lang::En);
    }
}
