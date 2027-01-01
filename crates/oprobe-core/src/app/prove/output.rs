//! The result of a prove ([`ProveOutput`]) and how it reads.

use super::*;

/// Result of `oprobe prove`: the proven layer diff with its evidence.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ProveOutput {
    /// Always [`PROVE_SCHEMA`].
    pub schema: String,
    /// This prove (its trials are runs with this `parent_id`).
    pub prove_id: String,
    /// The run whose operator was changed.
    pub run_id: String,
    /// The run's operator as given.
    pub operator_ref: String,
    /// The proven candidate operator (secrets redacted), so `.prove.json` stands on its own.
    pub operator: OperatorSpec,
    /// Where it was validated (design v6 D3): the scheme and target.
    pub environment: String,
    /// The finding whose remedy was proven (absent for `--with` alone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
    /// The change, as `PATH=VALUE` pairs (the sized value included).
    pub change: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizing: Option<Sizing>,
    pub objective: ProveObjective,
    pub verdict: ProveVerdict,
    /// Relative change of the objective (candidate vs baseline) with its 95 % interval,
    /// signed in the metric's own direction (goodput +: more; p99 −: faster). The interval is
    /// sequential (valid whenever the prove stopped) and adjusted for the order of the trials
    /// within a pair; the verdict is whether it excludes no change.
    pub objective_delta: Interval,
    /// The A/A noise floor: the per-pair spread of the objective's log ratio.
    pub noise_floor_ratio: f64,
    /// Interleaved A/B pairs that ran.
    pub pairs_count: u64,
    /// The A/B pairs the prove planned at most (`--pairs`): the interval's sequential boundary
    /// is the one of that plan.
    pub pairs_max_count: u64,
    pub max_throttle_ratio: f64,
    /// The other metrics (shown, never decisive).
    pub secondary: Vec<SecondaryMetric>,
    /// Every trial: sizing, then the A/B pairs.
    pub trials: Vec<ProveTrial>,
    /// Where the change moved the time of the mean operation, stage by stage, the largest
    /// move first (14.0; empty in earlier results). Shown, never decisive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<StageDelta>,
    /// A proof of the whole operator (`oprobe prove RUN`): each change it tried, in order, each
    /// on the operator as far as the ones kept before it had brought it (14.0). Empty for a
    /// proof of one finding or of `--with`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<ProveStep>,
    /// The step (its index in `steps`) whose proof this result is; absent when the final
    /// operator was proven anew against the run's, in trials of its own (the total proof).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_step: Option<u64>,
    /// The proof was interrupted: the result is what had been proven by then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// The operator change as Rust and TOML.
    pub diff: OperatorDiff,
    /// A budget (`--max-duration`, `--max-requests`, `--max-bytes`) stopped the
    /// prove before it could finish: the result reads what was measured (exit 4).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budget_exceeded: bool,
    /// Where the proven operator was written (`--save`, when `verdict == improved`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_to: Option<String>,
    /// `oprobe run` of the run's workload on the proven operator: the next profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The result in one plain sentence (the text's first line).
    #[serde(default)]
    pub lead: String,
    /// The change, typed: each operator path with its value as a JSON value (a number, a
    /// boolean or a string).
    #[serde(default)]
    pub settings: Vec<Setting>,
    /// Print the statistics after the lead sentence (`--detail`; not serialized).
    #[serde(skip)]
    #[schemars(skip)]
    pub detail: bool,
    /// The run's other provable findings, in rank order, as their prove commands: what
    /// to prove after an inconclusive or worse result (not serialized).
    #[serde(skip)]
    #[schemars(skip)]
    pub others: Vec<(String, String)>,
    /// After an inconclusive proof at the most pairs: the same prove with the longer trials
    /// that could decide it (11.1 U7; not serialized: the takeaway note names them).
    #[serde(skip)]
    #[schemars(skip)]
    pub longer_trials: Option<String>,
}

impl ProveOutput {
    /// The means of the A and of the B trials of the result's pairs (`None` without a pair).
    pub fn arms(&self) -> Option<(ArmMeans, ArmMeans)> {
        let of = |k| {
            let v = ab::paired(&self.trials, k, self.pairs_count);
            (!v.is_empty()).then(|| ArmMeans::of(&v))
        };
        Some((of(TrialKind::Baseline)?, of(TrialKind::Candidate)?))
    }

    /// The findings whose remedies are in the proven operator: the kept steps' of a proof of
    /// the whole operator, else the one finding proved.
    pub fn findings(&self) -> Vec<&str> {
        if self.steps.is_empty() {
            return self.finding.as_deref().into_iter().collect();
        }
        self.steps
            .iter()
            .filter(|s| s.outcome == StepOutcome::Kept)
            .map(|s| s.finding.as_str())
            .collect()
    }

    /// Parse a stored or `-o json` prove result, verifying its schema version.
    pub fn from_json_slice(raw: &[u8]) -> Result<Self, String> {
        let mut v: serde_json::Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
        if v.get("schema").is_none()
            && let Some(inner) = v.get_mut("data")
        {
            v = inner.take();
        }
        match v.get("schema").and_then(|s| s.as_str()) {
            Some(s) if PROVE_SCHEMAS_READ.contains(&s) => {
                v["schema"] = PROVE_SCHEMA.into();
                serde_json::from_value(v).map_err(|e| e.to_string())
            }
            Some(other) => Err(format!(
                "prove schema `{other}` is not supported; this oprobe reads `{PROVE_SCHEMA}`"
            )),
            None => Err("not an oprobe prove result (missing `schema`)".into()),
        }
    }

    /// The A/B pairs to draw the trials of this result with ([`convergence`]): its plan,
    /// within the range the sequential test is calibrated for.
    pub fn planned_pairs(&self) -> usize {
        (self.pairs_max_count as usize).clamp(MIN_DECISIVE_PAIRS, MAX_PAIRS)
    }

    /// Add a note. Every note of a result goes through here: a note may quote an error of the
    /// storage library or of a save, and those quote URLs as configured, so credentials in a
    /// URL (`user:pass@`, a presigned signature) are removed before the note is printed or
    /// stored.
    pub(super) fn add_note(&mut self, note: impl AsRef<str>) {
        self.notes
            .push(crate::util::strip_url_credentials(note.as_ref()));
    }

    pub(super) fn metric_label(m: &str) -> &str {
        match m {
            "p99_ms" => "p99",
            "unit_mean_ms" => "time per unit of work",
            "goodput_ops_per_s" => "goodput",
            "throttled_request_ratio" => "throttled",
            "error_ratio" => "errors",
            "requests_per_op" => "requests/op",
            "backend_bytes_per_logical_byte" => "bytes moved/byte",
            other => other,
        }
    }
}

/// How the note on the proof's method starts: the order of the pairs and what the interval
/// is. It says nothing about this result, so `prove` keeps it out of its summary; the JSON and
/// `show PROVE` carry it (9.5 U1: the longest line of every proof).
pub(super) const METHOD_NOTE: &str = "the A/B order of the pairs is";

/// How the note on what an inconclusive proof means starts.
const TAKEAWAY: &str = "takeaway: ";

/// How the note of what a proven change costs starts: what its own trials do not show as worse.
const COST: &str = "cost: ";

/// What a proven change costs besides the metrics it was judged on: an outage its retries no
/// longer outlast (trials of seconds meet none: 18.4 shortened a first backoff to 20 ms, and a
/// backup that had ridden out 3 s without its store then failed), and the requests it sends for
/// the same work, which are paid for.
pub(super) fn costs(
    before: &OperatorSpec,
    after: &OperatorSpec,
    secondary: &[SecondaryMetric],
) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(b) = &after.layers.retry {
        // An operator without retries outlasts nothing: OpenDAL's defaults are what it could have.
        let default = crate::operator::Retry::default();
        let (a, than) = match &before.layers.retry {
            Some(a) => (a, "before"),
            None => (&default, "with OpenDAL's defaults"),
        };
        let (a, b) = (a.outlasts(), b.outlasts());
        if b < a / 2 {
            let ms = |d: std::time::Duration| crate::util::fmt_ms(d.as_secs_f64() * 1000.0);
            v.push(format!(
                "{COST}the retries outlast {} without the service, {} {than}: an operation that meets a longer outage fails (more `layers.retry.max_times` outlast more)",
                ms(b),
                ms(a)
            ));
        }
    }
    let sent = secondary.iter().find(|m| m.metric == "requests_per_op");
    if let Some(m) = sent.filter(|m| m.change.low > 0.0 && m.change.estimate >= MORE_REQUESTS) {
        v.push(format!(
            "{COST}{:.1}× the requests per operation ({:.1} → {:.1}), and a service bills each",
            m.candidate / m.baseline.max(1e-9),
            m.baseline,
            m.candidate
        ));
    }
    v
}

/// What an application on OpenDAL `minor`, older than the one that proved the change, does not
/// have of it, or has differently.
pub(super) fn older_opendal(
    minor: &str,
    before: &OperatorSpec,
    after: &OperatorSpec,
) -> Vec<String> {
    let mut v = Vec::new();
    if before.layers.cache.is_none() && after.layers.cache.is_some() {
        v.push(format!(
            "{COST}the application's OpenDAL {minor} has no CacheLayer (0.60 adds it): this was proven on {}, and needs that upgrade",
            crate::operator::diff::OPENDAL
        ));
    }
    if before.layers.tail_cut.is_none() && after.layers.tail_cut.is_some() {
        v.push(format!(
            "{COST}the application's OpenDAL {minor} has a TailCutLayer that cuts nothing in its first 10 s: what was proven on {} begins there, and only for a layer that lives longer than that",
            crate::operator::diff::OPENDAL
        ));
    }
    v
}

/// The rise of the requests per operation that is worth a word.
const MORE_REQUESTS: f64 = 0.5;

/// How the note starts that says the proof's numbers are not production's.
pub(super) const ELSEWHERE: &str = "this environment's numbers: ";

/// The other performance metric in words, given its relative change: a figure when it moved,
/// "unchanged" only when a change that matters is ruled out (as for two traces, `change.rs`),
/// else both sides, and that this cannot be told (18.0 said "unchanged" of a p99 that fell
/// from 2 s to 55 ms, and by 98 % in the application, because its interval held 0).
pub(super) fn other_metric(m: &SecondaryMetric) -> String {
    use crate::analysis::change::{MIN_CHANGE, RULED_OUT};
    let label = ProveOutput::metric_label(&m.metric);
    let c = &m.change;
    if c.low > 0.0 || c.high < 0.0 {
        return format!("{label} {} %", pct(c.estimate));
    }
    let p99 = m.metric == "p99_ms";
    let far = RULED_OUT[usize::from(p99)];
    if c.estimate.abs() < MIN_CHANGE && c.low > -far && c.high < far {
        return format!("{label} unchanged");
    }
    let value = |v: f64| {
        if p99 {
            crate::util::fmt_ms(v)
        } else {
            format!("{v:.0} ops/s")
        }
    };
    format!(
        "{label} not settled ({} → {})",
        value(m.baseline),
        value(m.candidate)
    )
}

pub(super) fn pct(x: f64) -> String {
    format!("{:+.1}", x * 100.0)
}

impl ProveOutput {
    /// The proof as text; with `method`, the note on the proof's method too (`show PROVE`).
    /// The objective's mean over the judged A trials and over the B trials, each with whether
    /// any of its trials was censored (its p99 is then a lower bound).
    pub(super) fn arm_means(&self) -> Option<((f64, bool), (f64, bool))> {
        let arm = |k: TrialKind| {
            let v: Vec<&ProveTrial> = self
                .trials
                .iter()
                .filter(|t| t.kind == k && t.pair.is_some())
                .collect();
            (!v.is_empty()).then(|| {
                let mean = v.iter().map(|t| self.objective.value(t)).sum::<f64>() / v.len() as f64;
                (mean, v.iter().any(|t| t.censored_ops_count > 0))
            })
        };
        Some((arm(TrialKind::Baseline)?, arm(TrialKind::Candidate)?))
    }

    /// The one sentence that leads the result (10.0 P2.4): the change, the objective from A to
    /// B, the other performance metric, and how sure; or why the operator stays as it is.
    pub fn lead_sentence(&self) -> String {
        let change = self
            .change
            .iter()
            .map(|c| format!("`{}`", c.replacen('=', " = ", 1)))
            .collect::<Vec<_>>()
            .join(", ");
        let obj = self.objective.label();
        if self.pairs_count == 0 {
            return format!(
                "Not measured: {change} was not tested (no pair of trials was judged)."
            );
        }
        let value = |(v, censored): (f64, bool)| match self.objective {
            ProveObjective::P99 => {
                format!(
                    "{}{}",
                    if censored { "≥ " } else { "" },
                    crate::util::fmt_ms(v)
                )
            }
            ProveObjective::UnitMean => crate::util::fmt_ms(v),
            ProveObjective::Goodput => format!("{v:.0} ops/s"),
            ProveObjective::Failures => crate::util::percent(v, 2),
        };
        let arm = |k| ab::failures(&ab::paired(&self.trials, k, u64::MAX));
        // Counted over all trials: the mean of their ratios holds half a failure of each.
        let counted = (self.objective == ProveObjective::Failures).then(|| {
            let of = |(k, n): (f64, f64)| (k / n.max(1.0), false);
            (of(arm(TrialKind::Baseline)), of(arm(TrialKind::Candidate)))
        });
        let moved = match counted.or_else(|| self.arm_means()) {
            Some((a, b)) => format!("{obj} {} → {}", value(a), value(b)),
            None => format!("{obj} {} %", pct(self.objective_delta.estimate)),
        };
        let (other, other_label) = match self.objective {
            ProveObjective::P99 | ProveObjective::Failures => ("goodput_ops_per_s", "goodput"),
            ProveObjective::Goodput | ProveObjective::UnitMean => ("p99_ms", "p99"),
        };
        let other = (self.secondary.iter())
            .find(|m| m.metric == other)
            .map(other_metric);
        let d = &self.objective_delta;
        // High: the whole interval is at least half the estimate (the effect is not just
        // beyond chance, it is about the size shown).
        let near = d.low.abs().min(d.high.abs());
        let sure = if d.low.signum() == d.high.signum() && near >= d.estimate.abs() / 2.0 {
            "high"
        } else {
            "moderate"
        };
        let fails = ab::failures_rose(arm(TrialKind::Baseline), arm(TrialKind::Candidate))
            .map(ab::failures_text);
        // The typical one may pay for the mean or the tail.
        let slower = ab::typical_slower(&self.trials, self.pairs_count).map(|(a, b)| {
            let ms = crate::util::fmt_ms;
            format!("the p50 got worse ({} → {})", ms(a), ms(b))
        });
        // Said whatever was decided on the objective.
        let moved = match (&fails, self.verdict) {
            (Some(f), ProveVerdict::Worse | ProveVerdict::Inconclusive) => {
                format!("{moved}, {f}")
            }
            _ => moved,
        };
        match self.verdict {
            ProveVerdict::Improved => {
                let also: String = (other.into_iter())
                    .chain(slower.map(|s| format!("but {s}")))
                    .map(|s| format!(", {s}"))
                    .collect();
                format!("Set {change}: {moved}{also}, {sure} confidence.")
            }
            ProveVerdict::TradeOff => {
                let mut costs: Vec<String> = match (other, &fails) {
                    (Some(other), _) => vec![other],
                    (None, None) => vec![format!("{other_label} worse")],
                    (None, Some(_)) => Vec::new(),
                };
                // What it costs leads; the other metric follows when it is no cost.
                costs.splice(0..0, fails);
                costs.extend(slower);
                format!(
                    "Set {change} if {obj} matters more: {moved}, but {}.",
                    costs.join(", ")
                )
            }
            ProveVerdict::Worse => {
                format!("Keep the current operator: {change} makes {obj} worse ({moved}).")
            }
            // A gain a gate took back: what it cost is in the notes.
            ProveVerdict::Inconclusive if d.low > 0.0 || d.high < 0.0 => format!(
                "Not proven: with {change}, {moved}, but more of its requests were throttled or failed; keep the current operator."
            ),
            ProveVerdict::Inconclusive if d.low.abs().max(d.high.abs()) <= 0.05 => format!(
                "No difference: with {change}, {moved}, within 5 % either way; keep the current operator."
            ),
            // Too little data is no word against the change (17.0).
            ProveVerdict::Inconclusive => format!(
                "Undecided: with {change}, {moved}, but {} pair{} cannot tell that from noise.",
                self.pairs_count,
                if self.pairs_count == 1 { "" } else { "s" }
            ),
        }
    }

    /// The result as text: the lead sentence, then with `detail` the statistics (the
    /// interval, the pairs and noise, the sizing, the secondary metrics, every note), then the
    /// diff of a proven change.
    pub(crate) fn render(&self, detail: bool) -> String {
        let d = &self.objective_delta;
        let measured = self.pairs_count > 0;
        let mut lead = format!("{}\n", bold(&self.lead_sentence()));
        for s in &self.steps {
            lead += &s.line();
        }
        if !self.steps.is_empty() {
            lead += &dim(&format!("{}\n", self.whole_line()));
        }
        if !detail {
            let mut o = lead;
            // Nothing was compared: the notes say why.
            if !measured {
                for n in self.notes.iter().filter(|n| !n.starts_with(METHOD_NOTE)) {
                    o += &dim(&format!("note: {n}\n"));
                }
            } else if self.verdict == ProveVerdict::Inconclusive {
                // What would decide it.
                for n in self.notes.iter().filter(|n| n.starts_with(TAKEAWAY)) {
                    o += &dim(&format!("{n}\n"));
                }
            }
            for n in self
                .notes
                .iter()
                .filter(|n| n.starts_with(COST) || n.starts_with(ELSEWHERE))
            {
                o += &dim(&format!("{n}\n"));
            }
            return o + &self.change_text(measured, detail);
        }
        let verdict = match self.verdict {
            ProveVerdict::Improved => green("improved"),
            ProveVerdict::TradeOff => yellow("trade-off"),
            ProveVerdict::Worse => red("worse"),
            ProveVerdict::Inconclusive if !measured => yellow("not measured"),
            ProveVerdict::Inconclusive => yellow("inconclusive"),
        };
        let mut o = lead;
        o += &if measured {
            format!(
                "{} on {}: {} %, 95 % interval [{}, {}] ({} pair{} of trials, noise ±{:.1} %) · {}\n",
                bold(&verdict),
                self.objective.label(),
                pct(d.estimate),
                pct(d.low),
                pct(d.high),
                self.pairs_count,
                if self.pairs_count == 1 { "" } else { "s" },
                self.noise_floor_ratio * 100.0,
                self.environment
            )
        } else {
            format!(
                "{} on {}: no pair of trials was judged · {}\n",
                bold(&verdict),
                self.objective.label(),
                self.environment
            )
        };
        if let Some(s) = &self.sizing {
            let tried: Vec<String> = self
                .trials
                .iter()
                .filter(|t| t.kind == TrialKind::Sizing)
                .filter_map(|t| {
                    t.value
                        .as_ref()
                        .map(|v| format!("{v}{}", if t.feasible { "" } else { "✗" }))
                })
                .collect();
            o += &format!(
                "sized {} = {}{}\n",
                s.path,
                bold(&s.value),
                match &s.unmeasured {
                    Some(why) => format!(" ({why})"),
                    None => format!(
                        " (knee of {}; tried {}{})",
                        self.objective.label(),
                        tried.join(" → "),
                        if s.feasible {
                            ""
                        } else {
                            "; none met --max-throttle"
                        }
                    ),
                }
            );
        }
        // C1: the forest, one row per metric (the objective decisive, the others not).
        if let Some(f) = crate::report::charts::Forest::of(self).filter(|f| f.rows.len() > 1) {
            o += &dim(
                "change by metric (95 % intervals; ┊ no change, ░ noise; only the objective decides):\n",
            );
            for row in f.text_rows(|m| Self::metric_label(m).to_owned(), 32) {
                o += &dim(&format!("  {row}\n"));
            }
        }
        o += &stage_text(&self.stages, &self.trials);
        for n in &self.notes {
            o += &dim(&format!("note: {n}\n"));
        }
        o + &self.change_text(measured, detail)
    }

    /// What the steps of a proof of the whole operator add up to.
    fn whole_line(&self) -> String {
        let kept = self.steps.iter().filter(|s| s.kept()).count();
        let n = self.steps.len();
        match self.proof_step {
            None => format!(
                "total proof: the run's operator against the one with the {kept} kept change{}, in {} new pairs",
                if kept == 1 { "" } else { "s" },
                self.pairs_count
            ),
            Some(i) if kept > 0 => format!(
                "proven in step {}: {n} change{} tried, {kept} kept",
                i + 1,
                if n == 1 { "" } else { "s" }
            ),
            Some(_) => format!(
                "none of the {n} change{} tried was kept",
                if n == 1 { "" } else { "s" }
            ),
        }
    }

    /// The change: not tested, not proven, or the proven diff (and where it was saved).
    pub(super) fn change_text(&self, measured: bool, detail: bool) -> String {
        let mut o = String::new();
        if !measured {
            // Nothing was compared: a diff here would read as a finished proof.
            o += &dim(&format!("change not tested: {}\n", self.change.join(" ")));
            return o;
        }
        if !self.verdict.proven() {
            // Measured, and not shown better: printed as code to paste it read as a proven
            // diff (9.7). The JSON keeps the diff. A trade-off is proven, at its cost (its
            // note says which).
            o += &dim(&format!("change not proven: {}\n", self.change.join(" ")));
            // A proof worth running next: longer trials, or the next finding (11.1 U7).
            if let Some(n) = self
                .next()
                .first()
                .filter(|n| n.cli.starts_with("oprobe prove"))
            {
                o += &dim(&format!("next: {}\n", n.cli));
            }
            return o;
        }
        let uses = self.diff.rust_uses();
        if !uses.is_empty() {
            o += &dim(&uses);
        }
        o += &self.diff.rust;
        if !self.diff.rust.ends_with('\n') {
            o.push('\n');
        }
        if let Some(order) = self.diff.layer_order() {
            let first = if self.diff.rust.contains("(handle.") {
                "oprobe-trace's layer first, then "
            } else {
                ""
            };
            o += &dim(&format!(
                "each in .layer(…), in this order: {first}{order}\n"
            ));
        }
        if let Some(needs) = self.diff.rust_needs() {
            o += &dim(&format!("Cargo.toml: {needs}\n"));
        }
        if let Some(shared) = self.diff.shared_layers() {
            o += &dim(&format!("{shared}\n"));
        }
        if !self.diff.toml.is_empty() {
            o += &format!("{}\n{}", dim("op.toml:"), self.diff.toml);
        }
        if detail && !self.diff.options.is_empty() {
            let title = "or as options of Operator::from_uri (OpenDAL 0.60):";
            o += &format!("{}\n{}", dim(title), self.diff.options);
        }
        if detail && !self.diff.operator_rust.is_empty() {
            let title = "the whole operator, as Rust that compiles:";
            o += &format!("{}\n{}", dim(title), self.diff.operator_rust);
        }
        if let Some(dest) = &self.saved_to {
            o += &format!("{} {dest}\n", green("saved"));
            // The loop's last step: the saved file on the run's workload, then the two compared
            // (9.11 B3: only the JSON carried it).
            if let Some(cmd) = &self.run_command {
                o += &dim(&format!(
                    "next: {cmd}, then `oprobe show {} last`\n",
                    self.run_id
                ));
            }
        } else {
            // 11.1 U3: the text ended at the diff, while the JSON named the next step.
            let next = self.next();
            if let Some(n) = next.first() {
                o += &dim(&format!("next: {}\n", n.cli));
            }
            if let Some(save) = self.save_command() {
                o += &dim(&format!("save: {save}\n"));
            }
        }
        o
    }

    /// Write the change of this proof to `op.toml` (`--save`), for an improvement that was not
    /// saved (11.1 U3). The stored result is enough: no trial runs again.
    pub(crate) fn save_command(&self) -> Option<String> {
        (self.verdict == ProveVerdict::Improved && self.saved_to.is_none() && !self.has_secret())
            .then(|| format!("oprobe prove {} --save op.toml", self.prove_id))
    }

    /// Whether the change sets a secret, whose value the result does not hold.
    pub(super) fn has_secret(&self) -> bool {
        let hidden = |c: &String| c.ends_with(&format!("={}", crate::model::spec::REDACTED));
        self.change.iter().any(hidden)
    }
}

impl CommandOutput for ProveOutput {
    fn text(&self) -> String {
        self.render(self.detail)
    }

    fn exit_code(&self) -> u8 {
        if self.interrupted {
            exit::INTERRUPTED
        } else if self.budget_exceeded {
            exit::BUDGET
        } else if self.verdict == ProveVerdict::Worse {
            exit::GATE
        } else {
            exit::OK
        }
    }

    fn next(&self) -> Vec<NextStep> {
        // Nothing was compared: there is no changed operator worth a profile yet. The trials
        // that did run are still stored.
        if self.pairs_count == 0 {
            return if self.trials.is_empty() {
                Vec::new()
            } else {
                vec![NextStep::new("its trials", "oprobe show --list --all")]
            };
        }
        // A change that was not proven better has no operator worth a profile (9.7: after
        // `worse`, `next` said to profile the worse operator): its trials are what is left.
        if !self.verdict.proven() {
            // 11.1 U7: longer trials can decide it (an inconclusive proof at the most pairs).
            let mut v: Vec<NextStep> = self
                .longer_trials
                .iter()
                .map(|cli| NextStep::new("prove it again with longer trials", cli.clone()))
                .collect();
            // W1 (11.0): the next finding is worth a proof (10.1 offered only the trials).
            v.extend(self.others.iter().take(1).map(|(code, cli)| {
                NextStep::new(format!("prove the {code} remedy instead"), cli.clone())
            }));
            v.push(NextStep::new("its trials", "oprobe show --list --all"));
            return v;
        }
        // The run's own workload (preset, `-c`, `-d`, `--existing`, …) on the proven operator;
        // a result stored without it falls back to the operator and the change alone.
        let command = self.run_command.clone().unwrap_or_else(|| {
            let mut sets = String::new();
            for c in &self.change {
                sets += &format!(" --set {}", shell_edit(c));
            }
            format!(
                "oprobe run {}{sets}",
                crate::model::spec::shell_quote(&self.operator_ref)
            )
        });
        let mut v = vec![NextStep::new(
            if self.saved_to.is_some() {
                "profile the saved operator"
            } else {
                "profile the changed operator"
            },
            command,
        )];
        if let Some(save) = self.save_command() {
            v.push(NextStep::new("save it to op.toml", save));
        }
        v.push(NextStep::new("its trials", "oprobe show --list --all"));
        v
    }
}
