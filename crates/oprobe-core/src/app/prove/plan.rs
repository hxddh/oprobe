//! Step 1 of a prove: the change (a finding's remedy, or `--with`), its validation, the trial
//! window and the plan's estimate ([`ProofEstimate`]).

use super::*;

/// The first retry backoffs prove searches for transient failures (ms): from a short 20 ms up
/// to half a second.
pub(super) const RETRY_MIN_DELAY_MS: (u64, u64) = (20, 500);

/// Operations each worker should finish in a default trial window, at the run's median.
pub(super) const TRIAL_OPS_PER_WORKER: f64 = 4.0;

/// The trial window, and why it is longer than the default: the user's `--trial`, else the
/// default lengthened to [`TRIAL_OPS_PER_WORKER`] operations at the run's median latency
/// (`op_p50_ms`), or to the change's own minimum; never longer than the run (`run_window`),
/// never under half a second.
pub(super) fn trial_window(
    given: Option<&str>,
    default: Duration,
    run_window: Duration,
    op_p50_ms: f64,
    min_window: Option<(Duration, &str)>,
) -> Result<(Duration, Option<String>)> {
    let cap = run_window.max(Duration::from_millis(500));
    if let Some(d) = given {
        return Ok((crate::input::positive_duration(d)?.min(cap), None));
    }
    let need = if op_p50_ms.is_finite() && op_p50_ms > 0.0 {
        Duration::from_secs_f64(op_p50_ms * TRIAL_OPS_PER_WORKER / 1000.0)
    } else {
        Duration::ZERO
    };
    if let Some((min, why)) = min_window.filter(|(m, _)| *m > default.max(need)) {
        let w = min.min(cap);
        return Ok((
            w,
            (w > default).then(|| {
                format!(
                    "each trial lasts {}, not the default {}: {why} (--trial sets it)",
                    crate::util::fmt_ms(w.as_secs_f64() * 1000.0),
                    crate::util::fmt_ms(default.as_secs_f64() * 1000.0),
                )
            }),
        ));
    }
    if need <= default {
        return Ok((default.min(cap), None));
    }
    let w = need.min(cap);
    Ok((
        w,
        Some(format!(
            "each trial lasts {}, not the default {}: the run's operations took {} at the median, and a shorter trial finishes too few of them to compare (--trial sets it)",
            crate::util::fmt_ms(w.as_secs_f64() * 1000.0),
            crate::util::fmt_ms(default.as_secs_f64() * 1000.0),
            crate::util::fmt_ms(op_p50_ms)
        )),
    ))
}

/// The operations a trial of a replay brings at least, at the log's mean rate.
const TRIAL_REPLAY_OPS: f64 = 200.0;

/// How long a whole proof takes: its sizing trials and its interleaved A/B pairs, each trial
/// a short run (`prove --dry-run`, and the first lines of every prove).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProofEstimate {
    /// The command that runs this proof.
    pub command: String,
    /// The change, as `PATH=VALUE` pairs (a sized value at its starting point); of a proof of
    /// the whole operator, its first.
    pub change: Vec<String>,
    /// A proof of the whole operator: the findings whose remedies it tries, in order. What the
    /// changed operator turns up is added, and a remedy no longer needed is left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    /// Sizing trials at most (0 when the change has no size to search).
    pub sizing_trials_max_count: u64,
    /// The fewest and the most A/B pairs (a pair is two trials: A and B, in either order).
    pub pairs_min_count: u64,
    pub pairs_max_count: u64,
    pub trials_min_count: u64,
    pub trials_max_count: u64,
    /// Wall time of one baseline trial (warmup, window, dataset and cleanup).
    pub trial_eta_s: f64,
    /// Wall time of the whole proof: at least (the fewest trials) and at most (every trial,
    /// within the budget).
    pub eta_min_s: f64,
    pub eta_max_s: f64,
    /// The wall-time budget, when one is set (`--max-duration`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_s: Option<f64>,
    /// Trials the proof would run without the budget, when the budget leaves some out (the
    /// counts above are those that fit in it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unbudgeted_trials_max_count: Option<u64>,
}

/// `42s`, `1m 30s`.
pub(super) fn fmt_secs(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    if s < 60 {
        format!("{s}s")
    } else if s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{}m {}s", s / 60, s % 60)
    }
}

/// What the trials of a proof are expected to take (seconds of wall time).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TrialTimes {
    /// A baseline trial (A).
    pub(super) a_s: f64,
    /// The first sizing or candidate trial (B), which may have a shared layer to warm.
    pub(super) b_first_s: f64,
    /// A later one.
    pub(super) b_warm_s: f64,
    /// The cool-down that follows a trial that ends throttled ([`cool_down`]); 0 when the
    /// base run was not throttled.
    pub(super) cool_s: f64,
}

impl TrialTimes {
    /// Every trial takes `s`, and none is followed by a cool-down.
    #[cfg(test)]
    pub(super) fn even(s: f64) -> Self {
        Self {
            a_s: s,
            b_first_s: s,
            b_warm_s: s,
            cool_s: 0.0,
        }
    }
}

/// What the base run says about the wall time of a trial of its workload, beyond the trial's
/// own warm-up and window (K3-2). 9.2 estimated a trial from the plan's model alone: too low
/// when operations sat in retry backoff past the window and by every cool-down (`lab://hotkey`:
/// "23–45 s" for a proof of 54 s), too high on a fast target (a modelled dataset upload and
/// cleanup that took no time: "too few pairs to decide", and then it decided).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct BaseTiming {
    /// The wall time the run spent around its warm-up, window and tail: opening the session,
    /// the dataset, cleanup, saving. `None` when its timestamps do not say.
    pub(super) overhead_s: Option<f64>,
    /// How long its last operations kept draining after the window closed (an operation in a
    /// retry backoff finishes its retries).
    pub(super) tail_s: f64,
    /// The cool-down a trial that ends as throttled as the run is followed by.
    pub(super) cool_s: f64,
}

impl BaseTiming {
    /// From the run's own numbers: its wall time `wall_s` (seconds between its start and end
    /// stamps), its warm-up and window, the end of its last operation (seconds from the window
    /// start), and the cool-down `cool` its throttling asks for ([`cool_down`]).
    pub(super) fn learn(
        wall_s: Option<f64>,
        warmup_s: f64,
        window_s: f64,
        last_op_end_s: f64,
        cool: Duration,
    ) -> Self {
        let tail_s = (last_op_end_s - window_s).max(0.0);
        Self {
            // The stamps are whole seconds, so their difference is right within a second: the
            // least the run can have spent. An estimate that is short is corrected by the
            // first trial; one that is long would keep a pair that fits from ever starting.
            overhead_s: wall_s
                .filter(|w| w.is_finite())
                .map(|w| (w - 1.0 - warmup_s - window_s - tail_s).max(0.0)),
            tail_s,
            cool_s: cool.as_secs_f64(),
        }
    }

    pub(super) fn of(run: &Run, trial_warmup: Duration) -> Self {
        let r = &run.report;
        // `2026-11-22T10:00:00Z`, as the report writes it.
        let stamp = |s: &str| crate::util::parse_compact_utc(&s.replace(['-', ':'], ""));
        let wall_s = match (stamp(&r.run.started_at), stamp(&r.run.ended_at)) {
            (Some(a), Some(b)) => b.duration_since(a).ok().map(|d| d.as_secs_f64()),
            _ => None,
        };
        let last_op_end_s = run
            .ops
            .iter()
            .map(|o| o.t_us().saturating_add_unsigned(o.latency_us()))
            .max()
            .unwrap_or(0) as f64
            / 1e6;
        Self::learn(
            wall_s,
            r.workload.warmup_s,
            r.run.window_s,
            last_op_end_s,
            cool_down(
                r.resilience.throttled_responses,
                r.resilience.max_retry_after_ms,
                trial_warmup,
            ),
        )
    }

    /// The wall time of a trial of `warmup_s` and `window_s`. A trial stops at its window
    /// (its operations still in flight are censored), so the run's retry tail is not its own.
    /// One that reads the prove's `shared` dataset adds only opening its session and saving
    /// ([`TRIAL_OVERHEAD_S`], W12: 10.1 charged it the run's dataset, analysis and saving,
    /// 2–3× too long); one with its own dataset adds what the run spent around its window,
    /// or `model_overhead_s`, the plan's guess, when the run does not say.
    pub(super) fn trial_s(
        &self,
        warmup_s: f64,
        window_s: f64,
        model_overhead_s: f64,
        shared: bool,
    ) -> f64 {
        let around = if shared {
            TRIAL_OVERHEAD_S
        } else {
            self.overhead_s.unwrap_or(model_overhead_s)
        };
        warmup_s + window_s + around
    }
}

/// An expected wall time that what was measured corrects: the estimate until the first
/// measurement, then the longest one measured (no trial starts that would not end within the
/// budget, so the plan leans long).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Expected {
    pub(super) d: Duration,
    pub(super) measured: bool,
}

impl Expected {
    pub(super) fn new(estimate_s: f64) -> Self {
        Self {
            d: Duration::from_secs_f64(estimate_s.max(0.0)),
            measured: false,
        }
    }

    pub(super) fn get(&self) -> Duration {
        self.d
    }

    pub(super) fn observe(&mut self, took: Duration) {
        self.d = if self.measured {
            self.d.max(took)
        } else {
            took
        };
        self.measured = true;
    }
}

/// The line that corrects the upfront ETA once the first pair has run: `None` while the pair
/// took within a quarter of what was estimated. `pairs_left` is what the plan still allows,
/// `budget_left_s` what the budget does.
pub(super) fn corrected_eta(
    estimated_pair_s: f64,
    measured_pair_s: f64,
    pairs_left: u64,
    budget_left_s: Option<f64>,
) -> Option<String> {
    let off = (measured_pair_s - estimated_pair_s).abs();
    if pairs_left == 0 || off <= 0.25 * estimated_pair_s.max(1e-3) {
        return None;
    }
    let fit = match budget_left_s {
        Some(b) => pairs_left.min((b.max(0.0) / measured_pair_s.max(1e-3)).floor() as u64),
        None => pairs_left,
    };
    Some(format!(
        "· a pair of trials takes {}, not the {} estimated: up to {} more for the {} pair{} that can still run",
        fmt_secs(measured_pair_s),
        fmt_secs(estimated_pair_s),
        fmt_secs(fit as f64 * measured_pair_s),
        fit,
        if fit == 1 { "" } else { "s" }
    ))
}

impl ProofEstimate {
    /// The estimate of a proof of `sizing` (most, fewest) sizing trials and `pairs` (fewest,
    /// most) A/B pairs whose trials take `t`, within `budget`. A trial that ends throttled is
    /// followed by a cool-down: the baseline trials are expected to, as the base run was; the
    /// changed operator's may (the most the proof takes) or may not (the least).
    pub(super) fn new(
        command: String,
        change: Vec<String>,
        sizing: (u64, u64),
        pairs: (u64, u64),
        t: TrialTimes,
        budget: Option<Duration>,
    ) -> Self {
        // (the first pair, a later pair): the cool-down after A, and after B too at worst.
        let pair_s = |worst: bool| {
            let cool = t.cool_s * if worst { 2.0 } else { 1.0 };
            (t.a_s + t.b_first_s + cool, t.a_s + t.b_warm_s + cool)
        };
        let sizing_s = |worst: bool| t.b_first_s + if worst { t.cool_s } else { 0.0 };
        let cost = |s: u64, p: u64, worst: bool| -> f64 {
            let (cold, warm) = pair_s(worst);
            let pairs = if p == 0 {
                0.0
            } else {
                cold + (p - 1) as f64 * warm
            };
            s as f64 * sizing_s(worst) + pairs
        };
        let budget_s = budget.map(|b| b.as_secs_f64());
        let unbudgeted = sizing.0 + 2 * pairs.1;
        // Plan only the trials estimated to fit in the budget (K19): the sizing trials run
        // first, the A/B pairs in what is left; no trial starts that would not end in it.
        let fit = |s: u64, p: u64| -> (u64, u64) {
            let Some(b) = budget_s else {
                return (s, p);
            };
            let (cold, warm) = pair_s(false);
            let s = s.min((b / sizing_s(false).max(1e-3)).floor() as u64);
            let left = (b - s as f64 * sizing_s(false)).max(0.0);
            let fit_p = if left < cold {
                0
            } else {
                1 + ((left - cold) / warm.max(1e-3)).floor() as u64
            };
            (s, p.min(fit_p))
        };
        let (s_min, p_min) = fit(sizing.1, pairs.0);
        let (s_max, p_max) = fit(sizing.0, pairs.1);
        let min = cost(s_min, p_min, false);
        let mut max = cost(sizing.0, pairs.1, true);
        if let Some(b) = budget_s {
            max = max.min(b);
        }
        let trials_min = s_min + 2 * p_min;
        let trials_max = (s_max + 2 * p_max).max(trials_min);
        Self {
            command,
            change,
            findings: Vec::new(),
            sizing_trials_max_count: s_max,
            pairs_min_count: p_min.min(p_max),
            pairs_max_count: p_max.max(p_min),
            trials_min_count: trials_min,
            trials_max_count: trials_max,
            trial_eta_s: t.a_s,
            eta_min_s: min.min(max),
            eta_max_s: max,
            budget_s,
            unbudgeted_trials_max_count: (trials_max < unbudgeted).then_some(unbudgeted),
        }
    }

    /// `6–20 trials (up to 8 sizing, 3–6 pairs of A and B) · ETA 25s – 1m 10s`.
    pub(crate) fn line(&self) -> String {
        let sizing = if self.sizing_trials_max_count > 0 {
            format!("up to {} sizing, ", self.sizing_trials_max_count)
        } else {
            String::new()
        };
        let pairs = if self.pairs_min_count == self.pairs_max_count {
            format!("{} pairs", self.pairs_min_count)
        } else {
            format!("{}–{} pairs", self.pairs_min_count, self.pairs_max_count)
        };
        let trials = if self.trials_min_count == self.trials_max_count {
            format!("{} trials", self.trials_max_count)
        } else {
            format!("{}–{} trials", self.trials_min_count, self.trials_max_count)
        };
        let eta = if (self.eta_max_s - self.eta_min_s).abs() < 1.0 {
            fmt_secs(self.eta_max_s)
        } else {
            format!(
                "{} – {}",
                fmt_secs(self.eta_min_s),
                fmt_secs(self.eta_max_s)
            )
        };
        let budget = match self.budget_s {
            Some(b) => format!(" (budget {})", fmt_secs(b)),
            None => String::new(),
        };
        let cut = match self.unbudgeted_trials_max_count {
            // An estimate, said as one: the trials run as long as they really fit, and the
            // proof may still decide (9.2 printed "too few pairs to decide" as a fact, then
            // decided).
            Some(all) => {
                let mut c = format!(
                    "; the budget is estimated to fit {} of {all}",
                    self.trials_max_count
                );
                if (self.pairs_max_count as usize) < MIN_DECISIVE_PAIRS {
                    c += &format!(
                        ", fewer than the {MIN_DECISIVE_PAIRS} pairs a verdict needs: raise --max-duration if the proof stops short"
                    );
                }
                c
            }
            None => String::new(),
        };
        let whole = if self.findings.is_empty() {
            String::new()
        } else {
            format!("{} · ", self.findings.join(", "))
        };
        format!("{whole}{trials} ({sizing}{pairs} of A and B{cut}) · ETA {eta}{budget}")
    }

    /// The proof's plan as text (`prove --dry-run`).
    pub(crate) fn text(&self) -> String {
        format!(
            "{} {}\n  {}\n",
            bold("proof"),
            self.change.join(" "),
            self.line()
        )
    }
}

/// The domain of a sized value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Domain {
    Count { min: u64, max: u64 },
    Bytes { min: u64, max: u64 },
    Millis { min: u64, max: u64 },
}

impl Domain {
    pub(super) fn clamp(self, v: u64) -> u64 {
        let (lo, hi) = self.bounds();
        v.clamp(lo, hi)
    }

    pub(super) fn bounds(self) -> (u64, u64) {
        match self {
            Self::Count { min, max } | Self::Bytes { min, max } | Self::Millis { min, max } => {
                (min, max.max(min))
            }
        }
    }

    pub(super) fn fmt(self, v: u64) -> String {
        match self {
            Self::Count { .. } => v.to_string(),
            Self::Bytes { .. } => ByteSize(v).to_string(),
            Self::Millis { .. } => format!("{v}ms"),
        }
    }

    /// The next value up while climbing (doubling; counts at least +1).
    pub(super) fn up(self, v: u64) -> u64 {
        self.clamp(v.saturating_mul(2).max(v + 1))
    }

    pub(super) fn down(self, v: u64) -> u64 {
        self.clamp(v / 2)
    }

    /// A value between `lo` and `hi`, or `None` when they are adjacent (counts) or within
    /// 25 % (sizes, durations).
    pub(super) fn mid(self, lo: u64, hi: u64) -> Option<u64> {
        let (lo, hi) = (lo.min(hi), lo.max(hi));
        match self {
            Self::Count { .. } => (hi - lo > 1).then_some(lo + (hi - lo) / 2),
            _ => (hi as f64 > lo.max(1) as f64 * 1.25)
                .then(|| ((lo.max(1) as f64 * hi as f64).sqrt()) as u64),
        }
    }
}

/// The change to prove: fixed `PATH=VALUE` pairs and, when the remedy is a size, the path to
/// size with its domain, start value and the pairs that follow the sized value.
#[derive(Clone, Debug)]
pub(super) struct Change {
    pub(super) finding: Option<String>,
    pub(super) fixed: Vec<(String, String)>,
    pub(super) sized: Option<SizedPath>,
    /// Trials need the tail-cut warm-up (the layer's first samples, `TAIL_CUT_WARMUP`).
    pub(super) long_warmup: bool,
    /// The request rate the finding fitted as the service's limit ([`Feasible`]).
    pub(super) max_requests_per_s: Option<f64>,
    /// See [`Feasible::max_requests_per_op`].
    pub(super) max_requests_per_op: Option<f64>,
    /// The shortest trial window that shows what the change removes, and why (a hang the
    /// baseline must pay in full, not cut short at the window).
    pub(super) min_window: Option<(Duration, &'static str)>,
    pub(super) notes: Vec<String>,
}

impl Change {
    /// The operator paths it sets.
    pub(super) fn paths(&self) -> Vec<&str> {
        (self.fixed.iter().map(|(k, _)| k.as_str()))
            .chain(self.sized.as_ref().map(|s| s.path.as_str()))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub(super) struct SizedPath {
    pub(super) path: String,
    pub(super) domain: Domain,
    pub(super) start: u64,
    pub(super) start_why: String,
    /// Extra pairs that depend on the value (`read.chunk` for `read.concurrent`).
    pub(super) follow: fn(u64, &Run) -> Vec<(String, String)>,
    /// Sizing trials cannot measure this value; take `start` as the size.
    pub(super) unmeasured: Option<String>,
    /// `start` is the finding's fitted limit: sizing measures it and one step above
    /// ([`search_fitted`]) instead of searching a bracket.
    pub(super) fitted: bool,
}

pub(super) fn no_follow(_: u64, _: &Run) -> Vec<(String, String)> {
    Vec::new()
}

/// `read.chunk` for `read.concurrent = n`: the mean read split in `n`, at least 256 KiB (of a
/// read under 1 MiB, 64 KiB: one stream takes long enough over it to be split).
pub(super) fn read_chunk_follow(n: u64, run: &Run) -> Vec<(String, String)> {
    let reads: Vec<u64> = run
        .reqs
        .iter()
        .filter(|q| q.api() == crate::trace::Api::GetObject && !q.is_error())
        .map(|q| q.bytes_down())
        .collect();
    let mean = reads.iter().sum::<u64>() / reads.len().max(1) as u64;
    let least = if mean < 1 << 20 { 64 } else { 256 } * 1024;
    let chunk = (mean / n.max(1)).max(least).next_power_of_two();
    vec![("read.chunk".into(), ByteSize(chunk).to_string())]
}

/// `layers.throttle.burst` for a bandwidth: at least the bandwidth and the largest write.
pub(super) fn throttle_burst_follow(bw: u64, run: &Run) -> Vec<(String, String)> {
    let largest = run.reqs.iter().map(|q| q.bytes_up()).max().unwrap_or(0);
    let burst = bw.max(largest).max(16 << 20);
    vec![("layers.throttle.burst".into(), ByteSize(burst).to_string())]
}

pub(super) fn evidence(f: &Finding, key: &str) -> Option<f64> {
    f.evidence
        .values
        .get(key)
        .copied()
        .filter(|v| v.is_finite())
}

/// The mean time a successful request of the measured window holds the service (seconds):
/// from its send to the end of its body ([`crate::analysis::limits::server_interval`]), the
/// time Little's law needs for the requests in flight at a rate. The warm-up (handshakes, a
/// cold cache) and the wait for a connection are not part of it (C11, 11.1).
pub(super) fn mean_request_s(run: &Run) -> f64 {
    let ok: Vec<i64> = run
        .reqs
        .iter()
        .filter(|q| q.t_us() >= 0 && !q.is_error())
        .map(|q| {
            let (start, end) = crate::analysis::limits::server_interval(q);
            end - start
        })
        .collect();
    if ok.is_empty() {
        return 0.01;
    }
    ok.iter().sum::<i64>() as f64 / ok.len() as f64 / 1e6
}

/// The percentile the deadline of a TailCutLayer follows when `share` of the requests are
/// stragglers: the layer's default, or lower, so that three times the stragglers still leave it
/// among the typical requests (17.0). Where the share is near what the percentile leaves out, the
/// first few samples of an API decide whether the deadline is a typical request's or a
/// straggler's: DataFusion's `stat`s at 3–5 % were cut in one trial and never in the next.
pub(super) fn tail_cut_percentile(share: f64) -> u8 {
    let default = crate::operator::TailCut::default().percentile;
    let room = (1.0 - 3.0 * share.clamp(0.0, 1.0)) * 20.0;
    ((room + 1e-9).floor() * 5.0).clamp(50.0, f64::from(default)) as u8
}

/// The `PATH=VALUE` pairs that bring a configured tail cut back to the layer's defaults: the
/// values of `tc` that differ from them (a value left unset where the default sets one, and the
/// reverse, by the default's own).
pub(super) fn tail_cut_back_to_defaults(tc: &crate::operator::TailCut) -> Vec<(String, String)> {
    let table = |t: &crate::operator::TailCut| match toml::Value::try_from(t) {
        Ok(toml::Value::Table(m)) => m,
        _ => Default::default(),
    };
    let (mine, defaults) = (table(tc), table(&crate::operator::TailCut::default()));
    let mut keys: Vec<&String> = mine.keys().chain(defaults.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| mine.get(*k) != defaults.get(*k))
        .map(|k| {
            let v = match defaults.get(k) {
                Some(toml::Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "none".to_owned(),
            };
            (format!("layers.tail_cut.{k}"), v)
        })
        .collect()
}

/// A remedy that is a fixed change, with at most one value to size from a fixed start: what the
/// finding catalog says for it, as data. Remedies whose start or domain comes from the run's
/// evidence (a fitted limit, a median request, a sized cache) stay in [`remedy_change`].
pub(super) struct RemedyTemplate {
    pub(super) code: &'static str,
    /// The finding's remedy path this entry is for (`None`: any).
    pub(super) remedy_path: Option<&'static str>,
    /// A RetryLayer is switched on first when the operator has none.
    pub(super) needs_retry: bool,
    pub(super) fixed: &'static [(&'static str, &'static str)],
    pub(super) sized: Option<SizedTemplate>,
}

/// The value a [`RemedyTemplate`] sizes.
pub(super) struct SizedTemplate {
    pub(super) path: &'static str,
    pub(super) domain: Domain,
    pub(super) start: u64,
    pub(super) start_why: &'static str,
}

pub(super) const REMEDY_TEMPLATES: &[RemedyTemplate] = &[
    RemedyTemplate {
        code: "small_ranges",
        remedy_path: Some("read.concurrent"),
        needs_retry: false,
        fixed: &[],
        sized: Some(SizedTemplate {
            path: "read.concurrent",
            domain: Domain::Count { min: 2, max: 32 },
            start: 4,
            start_why: "four concurrent requests per read",
        }),
    },
    RemedyTemplate {
        code: "small_ranges",
        remedy_path: None,
        needs_retry: false,
        fixed: &[],
        sized: Some(SizedTemplate {
            path: "read.gap",
            domain: Domain::Bytes {
                min: 4 << 10,
                max: 32 << 20,
            },
            start: 2 << 20,
            start_why: "twice OpenDAL's 1 MiB default coalescing gap",
        }),
    },
    // One PUT on one stream: split it in parts, four at once, and size the part.
    RemedyTemplate {
        code: "slow_multipart",
        remedy_path: Some("write.chunk"),
        needs_retry: false,
        fixed: &[("write.concurrent", "4")],
        sized: Some(SizedTemplate {
            path: "write.chunk",
            domain: Domain::Bytes {
                min: 5 << 20,
                max: 64 << 20,
            },
            start: 8 << 20,
            start_why: "S3's common part size",
        }),
    },
    RemedyTemplate {
        code: "slow_multipart",
        remedy_path: None,
        needs_retry: false,
        fixed: &[],
        sized: Some(SizedTemplate {
            path: "write.concurrent",
            domain: Domain::Count { min: 2, max: 32 },
            start: 4,
            start_why: "four parts in flight per write",
        }),
    },
    // Every page is a request: the service's own page (unset) is the fewest.
    RemedyTemplate {
        code: "metadata_cost",
        remedy_path: Some("list.limit"),
        needs_retry: false,
        fixed: &[("list.limit", "none")],
        sized: None,
    },
    RemedyTemplate {
        code: "cold_connections",
        remedy_path: Some("http.keep_alive"),
        needs_retry: false,
        fixed: &[("http.keep_alive", "on")],
        sized: None,
    },
    RemedyTemplate {
        code: "cold_connections",
        remedy_path: None,
        needs_retry: false,
        fixed: &[("http.version", "h2")],
        sized: None,
    },
    // Transient failures that retries recovered (K1): their cost is the retry backoff
    // (OpenDAL waits 1 s first). Size the first backoff from short to long, with jitter: the
    // search climbs only while a longer backoff does better (a service that needs room to
    // recover), and the knee is the shortest as good as the best.
    RemedyTemplate {
        code: "errors",
        remedy_path: Some("layers.retry.min_delay"),
        needs_retry: true,
        fixed: &[("layers.retry.jitter", "on")],
        sized: Some(SizedTemplate {
            path: "layers.retry.min_delay",
            domain: Domain::Millis {
                min: RETRY_MIN_DELAY_MS.0,
                max: RETRY_MIN_DELAY_MS.1,
            },
            start: RETRY_MIN_DELAY_MS.0,
            start_why: "a short first backoff: the failures do not follow the load",
        }),
    },
    // Transient failures that reached the application through an operator without retries.
    RemedyTemplate {
        code: "errors",
        remedy_path: Some("layers.retry"),
        needs_retry: false,
        fixed: &[("layers.retry", "on")],
        sized: None,
    },
    // A 7.0 run's remedy for retried 5xx.
    RemedyTemplate {
        code: "errors",
        remedy_path: Some("layers.retry.jitter"),
        needs_retry: false,
        fixed: &[("layers.retry.jitter", "on")],
        sized: None,
    },
];

/// The template of finding `f`'s remedy, if it is one.
pub(super) fn remedy_template(f: &Finding) -> Option<&'static RemedyTemplate> {
    let path = f.remedy.path.as_deref();
    REMEDY_TEMPLATES
        .iter()
        .find(|t| t.code == f.code && t.remedy_path.is_none_or(|p| Some(p) == path))
}

/// Merging requests sends at most this share of those sent before.
const MERGED_REQUESTS_RATIO: f64 = 0.97;

/// The change of a finding's remedy.
pub(super) fn remedy_change(run: &Run, f: &Finding) -> Result<Change> {
    let mut c = remedy_change_of(run, f)?;
    // What the operator already has is not a change (it would lead the result as one).
    let op = &run.report.spec.profile.operator;
    c.fixed.retain(|(path, value)| {
        let mut changed = op.clone();
        changed.set(path, value).is_err()
            || !crate::operator::diff::diff(op, &changed).changes.is_empty()
    });
    Ok(c)
}

pub(super) fn remedy_change_of(run: &Run, f: &Finding) -> Result<Change> {
    // A remedy that is not a layer (the key layout, a cap on reads, the client, a failing
    // request) has nothing to prove: say where to look instead, as the finding's `next` does.
    if !f.remedy.provable() {
        let next =
            crate::analysis::findings::next_command(&crate::model::spec::shell_quote(run.id()), f);
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!(
                "finding `{}` has no operator remedy to prove: {}",
                f.code, f.remedy.text
            ),
        )
        .with_hint(format!(
            "see it with `{next}`, or pass a change to test with --with PATH=VALUE"
        ))
        .into());
    }
    let r = &run.report;
    let peak = r.capacity.observed.peak_inflight_count.max(1);
    let spec = &r.spec.profile.operator;
    let retry_on = spec.layers.retry.is_some();
    let mut c = Change {
        finding: Some(f.code.clone()),
        fixed: Vec::new(),
        sized: None,
        long_warmup: false,
        max_requests_per_s: None,
        max_requests_per_op: None,
        min_window: None,
        notes: Vec::new(),
    };
    let limit = |start: u64, why: String, fitted: bool| SizedPath {
        path: "layers.concurrent_limit.http".into(),
        domain: Domain::Count {
            min: 1,
            max: (peak * 2).max(start * 2).max(4),
        },
        start,
        start_why: why,
        follow: no_follow,
        unmeasured: None,
        fitted,
    };
    if let Some(t) = remedy_template(f) {
        // Ranges of one object are merged when the gap spans what lies between them.
        if t.sized.as_ref().is_some_and(|s| s.path == "read.gap") {
            let per_op = r.connections.requests as f64 / r.summary.ops.max(1) as f64;
            c.max_requests_per_op = Some(per_op * MERGED_REQUESTS_RATIO);
        }
        if t.needs_retry && !retry_on {
            c.fixed.push(("layers.retry".into(), "on".into()));
        }
        c.fixed.extend(
            t.fixed
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        c.sized = t.sized.as_ref().map(|z| SizedPath {
            path: z.path.into(),
            domain: z.domain,
            start: z.start,
            start_why: z.start_why.into(),
            // A large serial stream is split in chunks; separate ranges are not.
            follow: if z.path == "read.concurrent"
                && f.remedy.with.iter().any(|w| w == "read.chunk")
            {
                read_chunk_follow
            } else {
                no_follow
            },
            unmeasured: None,
            fitted: false,
        });
        return Ok(c);
    }
    match f.code.as_str() {
        "throttling" => {
            c.fixed.push(("layers.retry.jitter".into(), "on".into()));
            let fitted = evidence(f, "fitted_inflight_count");
            let (start, why) = match fitted {
                Some(n) => (n as u64, "the fitted in-flight limit".to_owned()),
                None => (
                    (peak / 2).max(1),
                    "half the requests in flight at the run's peak".to_owned(),
                ),
            };
            c.sized = Some(limit(start.max(1), why, fitted.is_some()));
        }
        "rate_limit" => {
            c.fixed.push(("layers.retry.jitter".into(), "on".into()));
            let lat = mean_request_s(run);
            c.max_requests_per_s = evidence(f, "fitted_requests_per_s").filter(|rps| *rps > 0.0);
            let (start, why) = match evidence(f, "fitted_requests_per_s") {
                Some(rps) => (
                    ((rps * lat).floor() as u64).max(1),
                    format!(
                        "the fitted rate × the mean time a request holds the service ({rps:.0}/s × {})",
                        crate::util::fmt_ms(lat * 1000.0)
                    ),
                ),
                None => (
                    (peak / 2).max(1),
                    "half the requests in flight at the run's peak".to_owned(),
                ),
            };
            c.sized = Some(limit(start, why, c.max_requests_per_s.is_some()));
        }
        "bandwidth_cap" => {
            let writes = r
                .workload
                .mix
                .iter()
                .any(|m| m.weight > 0 && m.op.contains("write"));
            if !writes {
                return Err(OprobeError::new(
                    ErrorCode::UsageInvalidArgument,
                    "finding `bandwidth_cap` on a read workload has no operator remedy to prove (OpenDAL's ThrottleLayer cannot lift a cap on the responses)",
                )
                .with_hint("pass the change to test with --with PATH=VALUE")
                .into());
            }
            let fitted = evidence(f, "fitted_bytes_per_s").is_some();
            let bps = evidence(f, "fitted_bytes_per_s")
                .unwrap_or(r.summary.mib_per_s * 1024.0 * 1024.0)
                .max(1024.0 * 1024.0);
            let mib = ((bps / (1024.0 * 1024.0)).floor() as u64).max(1) << 20;
            c.sized = Some(SizedPath {
                path: "layers.throttle.bandwidth".into(),
                domain: Domain::Bytes {
                    min: 1 << 20,
                    max: (mib * 4).max(64 << 20),
                },
                start: mib,
                start_why: "the fitted aggregate cap".into(),
                follow: throttle_burst_follow,
                unmeasured: None,
                fitted,
            });
        }
        "tail_stragglers" => {
            // A layer already configured keeps its table on `on` (9.11 A2: a deadline set above
            // the stragglers was proved against itself): name each value that differs from the
            // layer's defaults instead.
            let percentile = "layers.tail_cut.percentile";
            match &spec.layers.tail_cut {
                Some(tc) => {
                    c.fixed.extend(tail_cut_back_to_defaults(tc));
                    c.fixed.retain(|(k, _)| k != percentile);
                }
                None => c.fixed.push(("layers.tail_cut".into(), "on".into())),
            }
            let share = f.evidence.values.get("straggler_ratio").copied();
            let p = tail_cut_percentile(share.unwrap_or_default());
            let default = crate::operator::TailCut::default().percentile;
            if p != spec
                .layers
                .tail_cut
                .as_ref()
                .map_or(default, |t| t.percentile)
            {
                c.fixed.push((percentile.into(), p.to_string()));
            }
            let us = crate::analysis::findings::TAIL_CUT_REISSUE_US;
            if retry_on {
                c.fixed
                    .push(("layers.retry.min_delay".into(), format!("{}ms", us / 1000)));
            } else {
                c.fixed.push(("layers.retry".into(), "on".into()));
                c.fixed
                    .push(("layers.retry.min_delay".into(), format!("{}ms", us / 1000)));
            }
            c.long_warmup = true;
            c.notes.push(
                "TailCutLayer re-issues through RetryLayer: its first backoff is shortened so a cut request is retried at once; trials warm up 2 s so the layer has its first samples"
                    .into(),
            );
        }
        "hung_requests" => {
            // A timed-out request is retried only by a RetryLayer: without one the timeout
            // fails the operation instead of waiting it out, and the error gate refuses the
            // change (9.4.0 tested the timeout alone, as `tail_stragglers` once did).
            if !retry_on {
                c.fixed.push(("layers.retry".into(), "on".into()));
            }
            // A cut request is retried at once: OpenDAL's first backoff (1 s) holds the worker
            // about as long as many hangs, and a hang does not follow the load.
            let us = crate::analysis::findings::TAIL_CUT_REISSUE_US;
            c.fixed
                .push(("layers.retry.min_delay".into(), format!("{}ms", us / 1000)));
            let median = evidence(f, "median_request_ms").unwrap_or(100.0);
            let start = ((median * 20.0) as u64).clamp(200, 30_000);
            // A trial cuts its operations at the window: a hang longer than half of it costs
            // the baseline only what is left, and no timeout can show a gain (10.0: macOS CI,
            // 1 s trials against 3 s hangs, a timeout of 982 ms proved nothing).
            if let Some(worst) = evidence(f, "slowest_request_ms").filter(|w| *w > 0.0) {
                c.min_window = Some((
                    Duration::from_secs_f64(worst * 2.0 / 1000.0),
                    "twice the longest hang, so that a trial without the timeout pays it in full",
                ));
            }
            c.sized = Some(SizedPath {
                path: "layers.timeout.io".into(),
                domain: Domain::Millis {
                    min: 50,
                    max: 60_000,
                },
                start,
                start_why: "twenty times the median request".into(),
                follow: no_follow,
                unmeasured: None,
                fitted: false,
            });
        }
        // The client's own timeout cut requests the service was still answering: raise it,
        // from four times the one that fired (the search climbs while a longer one does
        // better), never to it or below.
        "errors"
            if matches!(
                f.remedy.path.as_deref(),
                Some("layers.timeout.io" | "layers.timeout.op")
            ) =>
        {
            let path = f.remedy.path.clone().unwrap_or_default();
            let current = spec.layers.timeout.as_ref().map_or(10_000, |t| {
                let d = if path.ends_with(".io") { t.io } else { t.op };
                d.get().as_millis() as u64
            });
            c.sized = Some(SizedPath {
                path,
                domain: Domain::Millis {
                    min: current + 1,
                    max: 600_000,
                },
                start: (current * 4).max(current + 1),
                start_why: "four times the timeout that cut the requests".into(),
                follow: no_follow,
                unmeasured: None,
                fitted: false,
            });
        }
        // Transient failures ran out of the operator's retries: more attempts, from one more
        // than it has (OpenDAL's default is three).
        "errors" if f.remedy.path.as_deref() == Some("layers.retry.max_times") => {
            let current = spec.layers.retry.as_ref().map_or(0, |x| x.max_times) as u64;
            c.sized = Some(SizedPath {
                path: "layers.retry.max_times".into(),
                domain: Domain::Count {
                    min: current + 1,
                    max: (current + 1).max(10),
                },
                start: (current + 1).max(3),
                start_why: "OpenDAL's default three attempts, or one more than the operator's"
                    .into(),
                follow: no_follow,
                unmeasured: None,
                fitted: false,
            });
        }
        "repeated_reads" => {
            // A whole-object cache that would fetch more than the run read, or hold an
            // object above the ceiling, is advice against itself (K3-7): nothing is sized.
            let cache = crate::analysis::simulate::sized_cache(run)
                .map_err(|why| {
                    OprobeError::new(
                        ErrorCode::UsageInvalidArgument,
                        format!(
                            "finding `repeated_reads` has no cache to prove: a whole-object cache does not fit these reads ({why})"
                        ),
                    )
                    .with_hint(
                        "cache the ranges you re-read in the application; to test a cache anyway, pass --with layers.cache.memory=SIZE",
                    )
                })?;
            c.fixed
                .push(("layers.cache.memory".into(), cache.memory.to_string()));
        }
        code => {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!("finding `{code}` has no operator remedy to prove"),
            )
            .with_hint("pass the change to test with --with PATH=VALUE")
            .into());
        }
    }
    Ok(c)
}

/// The change of `req`: `--with`, or the remedy of the requested (or first provable) finding.
pub(super) fn choose_change(run: &Run, req: &ProveRequest) -> Result<Change> {
    if !req.with.is_empty() {
        let mut fixed = Vec::new();
        for kv in &req.with {
            let (k, v) = kv.split_once('=').ok_or_else(|| {
                OprobeError::new(
                    ErrorCode::UsageInvalidArgument,
                    format!("--with `{kv}` is not PATH=VALUE"),
                )
            })?;
            fixed.push((k.trim().to_owned(), v.trim().to_owned()));
        }
        // The order the pairs are given in does not matter (the app passes its edits as a
        // map): switches first, the fields of a layer switched off dropped.
        let fixed = crate::operator::normalize_edits(&fixed);
        let long_warmup = fixed.iter().any(|(k, v)| {
            k == "layers.tail_cut" && !matches!(v.as_str(), "off" | "false")
                || k.starts_with("layers.tail_cut.")
        });
        return Ok(Change {
            finding: req.finding.clone(),
            fixed,
            sized: None,
            long_warmup,
            max_requests_per_s: None,
            max_requests_per_op: None,
            min_window: None,
            notes: Vec::new(),
        });
    }
    let findings = &run.report.findings;
    let f = match &req.finding {
        Some(code) => {
            let want = code.trim().to_ascii_lowercase().replace('-', "_");
            findings.iter().find(|f| f.code == want).ok_or_else(|| {
                let have: Vec<&str> = findings.iter().map(|f| f.code.as_str()).collect();
                OprobeError::new(
                    ErrorCode::UsageInvalidArgument,
                    format!("run {} has no `{want}` finding", run.id()),
                )
                .with_hint(if have.is_empty() {
                    "it has no findings: pass the change to test with --with PATH=VALUE".to_owned()
                } else {
                    format!("its findings: {}", have.join(", "))
                })
            })?
        }
        // The first provable finding, a low-confidence lead only when there is nothing else;
        // asked explicitly, any provable one.
        None => crate::analysis::findings::proof_candidates(findings)
            .first()
            .copied()
            .or_else(|| findings.iter().find(|f| f.remedy.provable()))
            .ok_or_else(|| {
                OprobeError::new(
                    ErrorCode::UsageInvalidArgument,
                    format!("run {} has no finding with an operator remedy", run.id()),
                )
                .with_hint(nothing_to_prove(findings))
            })?,
    };
    remedy_change(run, f)
}

/// What to do about a run none of whose findings names an operator change: what its first one
/// says. (18.2 suggested a cap on the requests in flight whatever the run had found, on a run
/// its own client had slowed for one.)
fn nothing_to_prove(findings: &[Finding]) -> String {
    match findings.first() {
        None => "pass the change to test with --with PATH=VALUE, e.g. --with layers.concurrent_limit.http=16".to_owned(),
        Some(f) => format!(
            "see to `{}` first: {} (or pass a change to test with --with PATH=VALUE)",
            f.code, f.remedy.text
        ),
    }
}

/// Wall time a trial adds to its plan's ETA: opening the session, saving the trial run.
pub(super) const TRIAL_OVERHEAD_S: f64 = 0.5;

/// The warmup of the baseline trials (A): the trial warmup, without the candidate's long one
/// (a tail-cut change warms its own layer; the baseline has none to warm).
pub(super) fn baseline_warmup(base: &Profile, change: &Change) -> Duration {
    let w = base.workload.warmup.get();
    // A base that carries the layer itself warms it as long as the candidate.
    if change.long_warmup && base.operator.layer_warmup().is_none() {
        crate::config::defaults().prove.trial_warmup.get().min(w)
    } else {
        w
    }
}

/// A redacted `PATH=VALUE` for a command line: a secret is read from the environment when the
/// command runs (`options.secret_access_key=${SECRET_ACCESS_KEY}`), and the pair is quoted.
pub(super) fn shell_edit(redacted: &str) -> String {
    let c = match redacted.split_once('=') {
        Some((k, "<redacted>")) => {
            let var = k.rsplit('.').next().unwrap_or(k).to_ascii_uppercase();
            format!("{k}=${{{var}}}")
        }
        _ => redacted.to_owned(),
    };
    crate::model::spec::shell_quote(&c)
}

/// `oprobe prove RUN [FINDING] [--with …] [--objective p99]`: the command of a request.
pub(super) fn prove_command(req: &ProveRequest, run: &Run) -> String {
    let q = crate::model::spec::shell_quote;
    let mut c = format!("oprobe prove {}", q(run.id()));
    if let Some(f) = &req.finding {
        c += &format!(" {}", q(f));
    }
    for w in &req.with {
        let shown = match w.split_once('=') {
            Some((k, v)) => crate::operator::redacted_edit(k.trim(), v.trim()),
            None => w.clone(),
        };
        c += &format!(" --with {}", shell_edit(&shown));
    }
    if let Some(o) = req.objective {
        c += &format!(" --objective {}", o.label());
    }
    if let Some(b) = req.budget.as_deref().or(req.safety.max_duration.as_deref()) {
        c += &format!(" --max-duration {}", q(b));
    }
    c
}

/// The one wall-time budget of a proof: `budget`, else `safety.max_duration` (the CLI's
/// `--max-duration`).
/// The wall-time budget of the whole proof: `--max-duration` (`budget`), else the config
/// file's `[defaults.budgets] max_duration`. 9.7 E2: the guard took the config's value while
/// the pacing and `--dry-run` did not, so a trial was cut part-way and the proof exited 4,
/// although no trial starts that would not end within the budget.
///
/// A bad config value is the config file's error, naming its key, as for `run` (9.8: it was a
/// usage error about a flag the command line did not have).
pub(super) fn proof_budget(
    req: &ProveRequest,
    config_default: Option<&str>,
) -> Result<Option<Duration>> {
    if let Some(v) = req.budget.as_deref().or(req.safety.max_duration.as_deref()) {
        return Ok(Some(crate::input::duration(v)?));
    }
    let defaults = crate::store::config::BudgetDefaults {
        max_duration: config_default.map(str::to_owned),
        ..Default::default()
    };
    let mut b = crate::guard::Budgets::default();
    defaults.apply(&mut b)?;
    Ok(b.max_duration_s.map(Duration::from_secs_f64))
}

/// The hint of a refusal to prove a production trace: the run to make instead, on a bucket for
/// tests (never the one recorded).
pub(super) fn trace_hint(r: &crate::model::Report) -> String {
    if r.recorded_workload.is_some() {
        return format!(
            "replay what it recorded on a bucket for tests of the same service with `{}`, then \
             prove that run",
            crate::model::trace_file::replay_command(r.run.label.as_deref().unwrap_or("FILE"))
        );
    }
    format!(
        "prove needs a run oprobe drove: run a workload like it on a bucket for tests of the same \
         service with `{}`, then prove that run",
        crate::model::trace_file::run_command(r)
    )
}

/// A run that cannot be judged on performance (invalid, or partial and too short: its
/// `invalid_run` finding) is no baseline: its findings are leads, not remedies to size.
pub(super) fn refuse_unjudged(run: &Run) -> Result<()> {
    let r = &run.report;
    // Its failures can be judged, and what ends them proved.
    if crate::analysis::findings::wants_retries(r) {
        return Ok(());
    }
    let v = crate::analysis::findings::run_validity(r);
    let why = v.unjudged(r).or_else(|| {
        r.findings
            .iter()
            .find(|f| f.code == "invalid_run")
            .map(|f| f.cause.clone())
    });
    let Some(why) = why else {
        return Ok(());
    };
    Err(OprobeError::new(
        ErrorCode::UsageInvalidArgument,
        format!(
            "run {} cannot be judged on performance: {}",
            run.id(),
            why.trim_start_matches("The run cannot be judged on performance: ")
                .trim_end_matches('.')
        ),
    )
    // The run's whole command (K1-2): the operator reference alone drops its `--set` values,
    // and a run against a local endpoint would be repeated against the real service. A
    // window shorter than its warm-up is not cured by running it again (9.3.3 hinted the very
    // command that made it): the command shortens the warm-up to half the window.
    .with_hint(
        if !r.is_trace() && r.workload.warmup_s > 0.0 && r.run.window_s < r.workload.warmup_s {
            let half = crate::util::HumanDuration(std::time::Duration::from_secs_f64(
                (r.workload.duration_s / 2.0).max(0.001),
            ));
            format!(
                "profile again with a warm-up shorter than the window (or a longer -d): {}",
                profile_command(&r.spec, &[("warmup".into(), half.to_string())])
            )
        } else {
            format!(
                "profile the operator again until the run completes: {}",
                profile_command(&r.spec, &[])
            )
        },
    )
    .into())
}

/// What step 1 of a prove leaves: the change, the base profile on its trial window, the
/// budget and the plan's estimate.
pub(super) struct Planned {
    pub(super) max_pairs: usize,
    pub(super) max_throttle: f64,
    pub(super) change: Change,
    pub(super) base: Profile,
    pub(super) trial_window: Duration,
    pub(super) window_note: Option<String>,
    /// The baseline's warm-up (the change's may be longer).
    pub(super) short_warmup: Duration,
    pub(super) budget: Option<Duration>,
    pub(super) estimate: ProofEstimate,
    pub(super) times: TrialTimes,
}

/// Step 1 of a prove: refuse what cannot be proved, choose the change and validate it on the
/// base, size the trial window and estimate the proof. `Err` is the plan of a `--dry-run`.
pub(super) fn plan_step(
    ctx: &Ctx,
    run: &Run,
    req: &ProveRequest,
) -> Result<std::result::Result<Planned, Box<crate::app::run::PlanOutput>>> {
    refuse_run(run, req)?;
    let change = choose_change(run, req)?;
    plan_change(ctx, run, req, change)
}

/// Refuse a run or a request no proof can stand on.
pub(super) fn refuse_run(run: &Run, req: &ProveRequest) -> Result<()> {
    if run.report.is_trace() {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!(
                "`{}` is a production trace, not a run: a proof repeats the workload with and without the change",
                req.run
            ),
        )
        .with_hint(trace_hint(&run.report))
        .into());
    }
    if run.report.run.parent_id.is_some() {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("run {} is a trial of a prove", run.id()),
        )
        .with_hint("prove a run you made: oprobe show --list")
        .into());
    }
    refuse_unjudged(run)?;
    if let Some(c) = run.report.replay.as_ref().filter(|c| !c.matched) {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!(
                "run {} {}: a remedy proved on it would not be proved for the application",
                run.id(),
                c.line()
            ),
        )
        .with_hint("replay it with the application's operator options, or record a longer trace")
        .into());
    }
    // The boundary is calibrated for 3 to 12 pairs: a plan outside it is refused, not
    // silently replaced by another (9.2 ran `--pairs 40` as 12).
    if !(MIN_DECISIVE_PAIRS..=MAX_PAIRS).contains(&req.pairs) {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!(
                "--pairs {} is out of range: a proof plans {MIN_DECISIVE_PAIRS} to {MAX_PAIRS} pairs",
                req.pairs
            ),
        )
        .with_hint(format!(
            "pass --pairs {MIN_DECISIVE_PAIRS} to {MAX_PAIRS} (at least {MIN_DECISIVE_PAIRS} are needed to decide; the sequential test is calibrated up to {MAX_PAIRS})"
        ))
        .into());
    }
    Ok(())
}

/// The rest of step 1 for a `change` already chosen: `run` is the base it is proved on, which
/// in a proof of the whole operator is the operator as far as it got ([`walk`]).
pub(super) fn plan_change(
    ctx: &Ctx,
    run: &Run,
    req: &ProveRequest,
    change: Change,
) -> Result<std::result::Result<Planned, Box<crate::app::run::PlanOutput>>> {
    let max_pairs = req.pairs;
    let defaults = crate::config::defaults().prove;
    let max_throttle = req
        .max_throttle_ratio
        .unwrap_or(defaults.max_throttle_ratio);
    // A `--save` that cannot be written fails now, not after the trials.
    if let Some(dest) = &req.save {
        ctx.app().check_save(
            dest,
            &run.report.spec.profile.operator,
            &run.report.spec.operator_ref,
        )?;
    }
    // The base profile, with credentials resolved again, on a short trial window.
    let mut base = crate::app::profile::spec_profile(ctx, run.report.spec.clone())?;
    // A trial of a replay is as long as it takes the log to bring enough operations.
    let replay_window = base.workload.replay.is_some().then(|| {
        let rate = base
            .workload
            .rate
            .unwrap_or(1.0)
            .max(crate::config::MIN_RATE);
        let units = base.workload.replay.as_ref().and_then(|r| r.plan());
        // … or enough of the application's units of work, when it says what they are.
        let units_s = units.and_then(|p| Some(p.units_to_judge() / p.judged_unit_rate()?));
        (
            Duration::from_secs_f64(units_s.unwrap_or(TRIAL_REPLAY_OPS / rate).ceil()),
            "the replayed workload brings too few operations in less",
        )
    });
    let min_window = change
        .min_window
        .into_iter()
        .chain(replay_window)
        .max_by_key(|(d, _)| *d);
    let (trial_window, window_note) = trial_window(
        req.trial_duration.as_deref(),
        defaults.trial_duration.get(),
        base.workload.duration.get(),
        run.report.summary.latency.p50,
        min_window,
    )?;
    base.workload.duration = crate::util::HumanDuration(trial_window);
    let mut warmup = defaults
        .trial_warmup
        .get()
        .min(base.workload.warmup.get().max(Duration::from_millis(100)));
    // The change's layer, or the base's own (a run that already carries `tail_cut`).
    if change.long_warmup || base.operator.layer_warmup().is_some() {
        warmup = warmup.max(TAIL_CUT_WARMUP);
    }
    base.workload.warmup = crate::util::HumanDuration(warmup);
    base.workload.max_ops = None;
    // Validate the change on the base before anything runs.
    let probe_sets = sets_at(
        &change,
        change.sized.as_ref().map(|s| s.domain.clamp(s.start)),
        run,
    );
    let mut changed = base.operator.clone();
    changed.apply_edits(&probe_sets)?;
    let config = ctx.config()?;
    let budget = proof_budget(req, config.defaults.budgets.max_duration.as_deref())?;
    let short_warmup = baseline_warmup(&base, &change);
    let (estimate, times) = {
        let rails = crate::app::run::rails(ctx, &base, &req.safety)?;
        let mut plan = rails.plan(&base);
        // The trials' warmup is prove's choice (tail-cut's first samples), not the user's (U6).
        if let Some(w) = crate::guard::warmup_warning(&base) {
            plan.warnings.retain(|x| *x != w);
        }
        let sizing = match &change.sized {
            Some(s) if s.unmeasured.is_none() => (defaults.max_sizing_trials as u64, 2),
            _ => (0, 0),
        };
        let max_pairs = max_pairs as u64;
        let min_pairs = (defaults.min_pairs.max(MIN_DECISIVE_PAIRS) as u64).min(max_pairs);
        // What a trial takes around its warm-up and window is learned from the base run
        // (K3-2); the plan's own model of the dataset and the cleanup stands in when the run
        // does not say.
        let timing = BaseTiming::of(run, short_warmup);
        let model_overhead_s = plan.eta_s - plan.warmup_s - plan.duration_s + TRIAL_OVERHEAD_S;
        let shared = SharedDataset::shares(&base, rails.read_only);
        let trial_s = |warmup: Duration| {
            timing.trial_s(
                warmup.as_secs_f64(),
                plan.duration_s,
                model_overhead_s,
                shared,
            )
        };
        // A candidate that needs a long warmup takes longer on its first trial, then reuses
        // its warmed TailCutLayer across the remaining pairs.
        let a_s = trial_s(short_warmup);
        let b_first_s = trial_s(warmup);
        let tc_reusable = change.long_warmup
            && changed
                .layers
                .tail_cut
                .as_ref()
                .map(|t| t.window.get())
                .unwrap_or(Duration::from_secs(60))
                >= Duration::from_secs(20);
        let times = TrialTimes {
            a_s,
            b_first_s,
            b_warm_s: if tc_reusable { a_s } else { b_first_s },
            cool_s: timing.cool_s,
        };
        let estimate = ProofEstimate::new(
            prove_command(req, run),
            probe_sets
                .iter()
                .map(|(k, v)| crate::operator::redacted_edit(k, v))
                .collect(),
            sizing,
            (min_pairs, max_pairs),
            times,
            budget,
        );
        if req.safety.dry_run {
            return Ok(Err(Box::new(crate::app::run::PlanOutput {
                plan,
                proof: Some(estimate),
            })));
        }
        (estimate, times)
    };
    Ok(Ok(Planned {
        max_pairs,
        max_throttle,
        change,
        base,
        trial_window,
        window_note,
        short_warmup,
        budget,
        estimate,
        times,
    }))
}
