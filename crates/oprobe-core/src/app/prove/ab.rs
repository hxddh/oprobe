//! Steps 3 and 4 of a prove: the interleaved A/B pairs under the sequential test, the gates
//! (throttling, errors, trade-off) and the verdict.

use super::*;

/// The complete A/B pairs of a prove's `trials`, by pair number, on `objective`: each pair's
/// order is the order its two trials ran in (the trials are stored as they ran). A trial whose
/// other half did not run is left out.
pub fn ab_pairs(objective: ProveObjective, trials: &[ProveTrial]) -> Vec<AbPair> {
    let mut by: BTreeMap<u64, (Option<&ProveTrial>, Option<&ProveTrial>, bool)> = BTreeMap::new();
    for t in trials {
        let Some(pair) = t.pair else { continue };
        let e = by.entry(pair).or_default();
        match t.kind {
            TrialKind::Baseline => e.0 = Some(t),
            TrialKind::Candidate => {
                e.1 = Some(t);
                e.2 = e.0.is_none();
            }
            TrialKind::Sizing => {}
        }
    }
    by.into_values()
        .filter_map(|(a, b, candidate_first)| {
            let (a, b) = (a?, b?);
            Some(ab_pair(objective, a, b, candidate_first))
        })
        // A pair that could not be compared was not judged ([`AbPair::comparable`]).
        .filter(AbPair::comparable)
        .collect()
}

/// The A/B pair of a baseline trial `a` and a candidate trial `b` on `objective`.
pub(super) fn ab_pair(
    objective: ProveObjective,
    a: &ProveTrial,
    b: &ProveTrial,
    candidate_first: bool,
) -> AbPair {
    AbPair {
        baseline: objective.value(a),
        candidate: objective.value(b),
        ops_count: a.ops_count.min(b.ops_count),
        resolution: match objective {
            ProveObjective::Goodput => 0.0,
            ProveObjective::P99 => a.p99_spread_ratio.hypot(b.p99_spread_ratio),
            ProveObjective::UnitMean => a.unit_mean_error_ratio.hypot(b.unit_mean_error_ratio),
            // A count of few: the spread of the log ratio of two alike, whose mean is theirs
            // (what the test asks is whether they are).
            ProveObjective::Failures => {
                (2.0 / ((a.failed_ops() + b.failed_ops()) / 2.0 + 0.5)).sqrt()
            }
        },
        candidate_first,
    }
}

/// The `kind` trials of the first `pairs` completed A/B pairs: a trailing trial whose other
/// half did not run (the budget ended between them) is left out of every metric.
pub(super) fn paired(trials: &[ProveTrial], kind: TrialKind, pairs: u64) -> Vec<&ProveTrial> {
    trials
        .iter()
        .filter(|x| x.kind == kind && x.pair.is_some_and(|p| p < pairs))
        .collect()
}

/// The order each of the first `pairs` complete pairs ran in (the candidate first), aligned
/// with [`paired`]: the trials are stored as they ran.
pub(super) fn pair_orders(trials: &[ProveTrial], pairs: u64) -> Vec<bool> {
    let position = |kind: TrialKind, pair: u64| {
        trials
            .iter()
            .position(|t| t.kind == kind && t.pair == Some(pair))
    };
    paired(trials, TrialKind::Baseline, pairs)
        .iter()
        .filter_map(|a| {
            let pair = a.pair?;
            Some(position(TrialKind::Candidate, pair)? < position(TrialKind::Baseline, pair)?)
        })
        .collect()
}

/// How far beyond chance a gate's share must be before it overturns a verdict the A/B test
/// decided: a one-sided two-proportion z. At z > 2 one prove in 40 whose operators throttle
/// alike was turned inconclusive by chance alone (10.0: `lab://noisy` in CI); z > 3 is one
/// in 700, and a change that causes its throttling stands far beyond it.
pub(super) const GATE_Z: f64 = 3.0;
/// The chance of a normal deviate past [`GATE_Z`].
const GATE_CHANCE: f64 = 0.001_35;

/// Whether a share of the changed operator's (`kb` events in `nb`) is the change's own doing:
/// over `limit`, more than the current operator's (`ka` in `na`) by more than `limit` allows,
/// and beyond chance (a one-sided two-proportion test, z > [`GATE_Z`]). `(current, changed)` shares
/// when so. What both operators suffer alike — service errors that follow no load
/// (`lab://noisy`) — passes. The one test of [`throttle_gate`] and [`error_gate`].
pub(super) fn share_gate(
    (ka, na): (f64, f64),
    (kb, nb): (f64, f64),
    limit: f64,
) -> Option<(f64, f64)> {
    if nb == 0.0 {
        return None;
    }
    let b = kb / nb;
    let a = if na > 0.0 { ka / na } else { 0.0 };
    let z = if na > 0.0 {
        let p = (ka + kb) / (na + nb);
        let se = (p * (1.0 - p) * (1.0 / na + 1.0 / nb)).sqrt();
        if se > 0.0 {
            (b - a) / se
        } else {
            f64::INFINITY
        }
    } else {
        f64::INFINITY
    };
    (b > limit && b - a > limit && z > GATE_Z).then_some((a, b))
}

/// A candidate that throttles beyond `--max-throttle`, and more than the current operator,
/// proves nothing: what it gained on the objective it took from a limit the service enforces
/// (sized or not). A gain becomes `inconclusive`, with a note saying why ([`gated`]). A candidate
/// that throttles less than the baseline (a cap on a hot key that the service still limits)
/// is judged on its objective.
pub(super) fn throttle_gate(
    verdict: ProveVerdict,
    a_trials: &[&ProveTrial],
    b_trials: &[&ProveTrial],
    max_throttle: f64,
) -> (ProveVerdict, Option<String>) {
    let counts = |ts: &[&ProveTrial]| {
        let requests: u64 = ts.iter().map(|t| t.requests_count).sum();
        let throttled: u64 = ts.iter().map(|t| t.throttled_count).sum();
        (throttled as f64, requests as f64)
    };
    let Some((a, b)) = share_gate(counts(a_trials), counts(b_trials), max_throttle) else {
        return (verdict, None);
    };
    let note = format!(
        "the changed operator throttled {:.2} % of its requests (the current one {:.2} %), over --max-throttle {:.2} %",
        b * 100.0,
        a * 100.0,
        max_throttle * 100.0
    );
    gated(verdict, note)
}

/// What a gate that fired makes of `verdict` (C6, 11.1): it takes back a gain — what was
/// gained came from a limit or from failing — so `improved` and `trade_off` become
/// `inconclusive`. A proven `worse` stays worse (a too-tight timeout that fails 5 % of the
/// operations and lowers goodput is a regression, not a question), with the note as a reason.
fn gated(verdict: ProveVerdict, note: String) -> (ProveVerdict, Option<String>) {
    if verdict.proven() {
        (
            ProveVerdict::Inconclusive,
            Some(format!("{note}: the verdict is inconclusive")),
        )
    } else {
        (verdict, Some(note))
    }
}

/// The other performance metric of an objective, and whether lower is worse for it.
pub(super) fn counterpart(obj: ProveObjective) -> (&'static str, bool) {
    match obj {
        ProveObjective::P99 | ProveObjective::Failures => ("goodput_ops_per_s", true),
        ProveObjective::Goodput | ProveObjective::UnitMean => ("p99_ms", false),
    }
}

/// Whether the objective's other performance metric still leans worse by more than the
/// minimum effect while its interval includes no change: the trade-off gate cannot tell yet.
/// A prove whose objective decided runs on while this holds (v10 P1.5: with 1 s trials the
/// p99 of a cap under a token bucket decided in 3 pairs, before its goodput cost could show,
/// and the cap was called `improved`).
pub(super) fn counterpart_open(obj: ProveObjective, secondary: &[SecondaryMetric]) -> bool {
    if obj == ProveObjective::Failures {
        return false;
    }
    let (metric, lower_is_worse) = counterpart(obj);
    secondary.iter().any(|m| {
        let i = &m.change;
        m.metric == metric
            && i.low <= 0.0
            && i.high >= 0.0
            && if lower_is_worse {
                i.estimate < -MIN_EFFECT
            } else {
                i.estimate > MIN_EFFECT
            }
    })
}

/// An improvement whose other performance metric regressed beyond its own interval is a
/// trade-off (design v10 P1.5): 9.12 called a rate cap "improved on p99 −78 %" while goodput
/// fell 22 % [−26 %, −18 %]. The cost metrics (requests per operation, bytes) are what a
/// remedy pays by design and stay informational; throttling and failures have their gates.
pub(super) fn trade_off_gate(
    verdict: ProveVerdict,
    obj: ProveObjective,
    secondary: &[SecondaryMetric],
) -> (ProveVerdict, Option<String>) {
    // An operation that waits for its retry takes longer than one that fails at once: that is
    // what not failing costs, shown beside it, and nobody's reason to keep the failures.
    if verdict != ProveVerdict::Improved || obj == ProveObjective::Failures {
        return (verdict, None);
    }
    let (metric, lower_is_worse) = counterpart(obj);
    // Goodput regresses downwards, a p99 upwards: the whole interval on that side.
    let regressed = |i: &Interval| {
        if lower_is_worse {
            i.high < 0.0
        } else {
            i.low > 0.0
        }
    };
    let Some(m) = secondary
        .iter()
        .find(|m| m.metric == metric && regressed(&m.change))
    else {
        return (verdict, None);
    };
    let what = match obj {
        ProveObjective::P99 | ProveObjective::Failures => "goodput",
        ProveObjective::Goodput | ProveObjective::UnitMean => "p99",
    };
    let note = format!(
        "trade-off: the objective improved at the cost of {what} {:+.1} % [{:+.1} %, {:+.1} %]: choose it for the objective, or keep the current operator",
        m.change.estimate * 100.0,
        m.change.low * 100.0,
        m.change.high * 100.0
    );
    (ProveVerdict::TradeOff, Some(note))
}

/// The operations of `trials` that failed for reasons other than throttling, and all of them.
pub(crate) fn failures(trials: &[&ProveTrial]) -> (f64, f64) {
    let ops: u64 = trials.iter().map(|t| t.ops_count).sum();
    let failed: f64 = trials.iter().map(|t| t.failed_ops()).sum();
    (failed, ops as f64)
}

/// The share of operations each side failed, when the changed operator failed more beyond
/// chance, however few: what is gained is then a trade-off, never plain `improved` (18.2: a
/// shorter backoff "improved" the mean while operations failed that the longer one had saved).
///
/// Beyond chance is as far as [`GATE_Z`] (one in 700), counted exactly: that many of all the
/// failures would fall on the changed operator's share of the operations. Of a handful of
/// failures the normal test says too much, the more so when the sides differ in size.
pub(crate) fn failures_rose((ka, na): (f64, f64), (kb, nb): (f64, f64)) -> Option<(f64, f64)> {
    if na <= 0.0 || nb <= 0.0 || kb / nb <= ka / na {
        return None;
    }
    let (k, p) = (ka + kb, nb / (na + nb));
    // P(X >= kb), X binomial(k, p), from the logarithm of its first term up.
    let ln_choose: f64 = (1..=ka as u64)
        .map(|i| ((kb + i as f64) / i as f64).ln())
        .sum();
    let mut term = (ln_choose + kb * p.ln() + ka * (1.0 - p).ln()).exp();
    let (mut tail, mut x) = (0.0, kb);
    while x <= k && term > 0.0 {
        tail += term;
        term *= (k - x) / (x + 1.0) * p / (1.0 - p);
        x += 1.0;
    }
    (tail < GATE_CHANCE).then_some((ka / na, kb / nb))
}

/// `0.39 % of its operations fail (0.00 % did)`.
pub(super) fn failures_text((a, b): (f64, f64)) -> String {
    format!(
        "{:.2} % of its operations fail ({:.2} % did)",
        b * 100.0,
        a * 100.0
    )
}

/// How the note of a trade-off on failures starts.
pub(super) const FAILS_MORE: &str = "trade-off: with the change, ";

/// The median unit of work (or operation) of each side, when the changed operator's is longer
/// in the judged pairs by more than they vary (Student, one-sided 97.5 %) and by the minimum
/// effect: a mean or a p99 improves while the typical one gets slower (18.2 led with "time per
/// unit 443 → 61.6 ms" of one whose p50 went from 31 to 61.6 ms).
pub(super) fn typical_slower(trials: &[ProveTrial], pairs: u64) -> Option<(f64, f64)> {
    let p50 = |t: &ProveTrial| {
        let v = if t.units_count.is_some() {
            t.unit_p50_ms
        } else {
            t.p50_ms
        };
        v.filter(|v| *v > 0.0)
    };
    let of = |kind| {
        (paired(trials, kind, pairs).into_iter())
            .map(p50)
            .collect::<Option<Vec<f64>>>()
    };
    let (a, b) = (of(TrialKind::Baseline)?, of(TrialKind::Candidate)?);
    if a.len() < MIN_DECISIVE_PAIRS || a.len() != b.len() {
        return None;
    }
    let logs: Vec<f64> = a.iter().zip(&b).map(|(a, b)| (b / a).ln()).collect();
    let n = logs.len() as f64;
    let mean = logs.iter().sum::<f64>() / n;
    let sd = (logs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
    let half = crate::analysis::verdict::t975(n - 1.0) * sd / n.sqrt();
    (mean - half > 0.0 && mean > (1.0 + MIN_EFFECT).ln())
        .then(|| (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n))
}

/// The same gate on failures (K3-1): a candidate whose operations fail (for reasons other than
/// throttling) beyond the error ratio the run allows, and more than the current operator's,
/// proves no gain on any objective ([`gated`]). Operations that fail fast lower a p99 — 9.2 called
/// `layers.timeout.io=200ms` "improved" on p99 for cutting the slow operations off — and what
/// a goodput keeps is not the workload the run measured.
///
/// A rise the gate lets pass is still a cost ([`failures_rose`]).
pub(super) fn error_gate(
    verdict: ProveVerdict,
    a_trials: &[&ProveTrial],
    b_trials: &[&ProveTrial],
    max_error: f64,
) -> (ProveVerdict, Option<String>) {
    let Some((a, b)) = share_gate(failures(a_trials), failures(b_trials), max_error) else {
        return (verdict, None);
    };
    let note = format!(
        "the changed operator failed {:.2} % of its operations (the current one {:.2} %), over the {:.2} % of errors the run allows",
        b * 100.0,
        a * 100.0,
        max_error * 100.0
    );
    gated(verdict, note)
}

/// The note of a p99 proof whose trials' p99 sits on a cliff (K3-9): the latencies around it
/// differ by more than [`P99_CLIFF_RATIO`] within one trial, so which side a trial's p99 lands
/// on is chance and the noise floor is wide. `None` when no trial's does.
/// What the run showed that its baseline trials cannot: its tail and the errors past a trial's
/// window.
#[derive(Clone, Copy, Debug)]
pub(super) struct RunTail {
    pub(super) p99_ms: f64,
    pub(super) max_ms: f64,
    pub(super) error_ratio: f64,
    /// Operations that failed when their retries ran out.
    pub(super) out_of_retries: u64,
}

/// One baseline (v10 P1.6): the A arm is the run's own operator and workload, but a trial cuts
/// at its window what the run let run on. When the run's slowest operations outlived a trial,
/// its A trials cannot show the run's tail, nor the errors that came only after it; the prove
/// says so instead of disagreeing silently (9.12 showed p99 1.01 s and 0.55 % errors for the
/// run, 7.01 s and 0.00 % for its A trials).
pub(super) fn baseline_note(run: RunTail, window_ms: f64, a: &[&ProveTrial]) -> Option<String> {
    if a.is_empty() || run.max_ms < window_ms {
        return None;
    }
    let a_error = a.iter().map(|t| t.error_ratio).sum::<f64>() / a.len() as f64;
    let window = crate::util::fmt_ms(window_ms);
    let mut what = Vec::new();
    if run.p99_ms >= window_ms {
        what.push(format!(
            "its p99 ({}) shows there only as ≥ {window}",
            crate::util::fmt_ms(run.p99_ms)
        ));
    }
    if run.error_ratio > 0.0 && a_error < run.error_ratio / 2.0 {
        let retries = if run.out_of_retries > 0 {
            format!(
                ", {} of them when their retries ran out",
                run.out_of_retries
            )
        } else {
            String::new()
        };
        what.push(format!(
            "its errors ({:.2} %{retries}) came after operations a trial cuts first, so the A trials show {:.2} %",
            run.error_ratio * 100.0,
            a_error * 100.0
        ));
    }
    if what.is_empty() {
        return None;
    }
    Some(format!(
        "the A trials run the run's own operator, but the run's slowest operations took up to {} and a trial ends at {window}: {}; a longer --trial shows them, at the cost of slower trials",
        crate::util::fmt_ms(run.max_ms),
        what.join("; ")
    ))
}

pub(super) fn cliff_note(trials: &[&ProveTrial]) -> Option<String> {
    let on: Vec<f64> = trials
        .iter()
        .map(|t| t.p99_spread_ratio)
        .filter(|s| p99_on_a_cliff(*s))
        .collect();
    let widest = on.iter().copied().reduce(f64::max)?;
    Some(format!(
        "p99 sits on a cliff: lengthen the trial (--trial). In {} of {} trials the latencies around the p99 differ by more than {P99_CLIFF_RATIO:.0}× (up to {:.1}×), so the p99 of a trial is one side or the other by chance",
        on.len(),
        trials.len(),
        (4.0 * widest).exp()
    ))
}

/// Mean of a trial metric.
pub(super) fn mean(ts: &[&ProveTrial], f: impl Fn(&ProveTrial) -> f64) -> f64 {
    if ts.is_empty() {
        return 0.0;
    }
    ts.iter().map(|t| f(t)).sum::<f64>() / ts.len() as f64
}

/// The objective's interval after each A/B pair, as the prove saw it grow (the convergence
/// chart): the estimate, interval and noise floor of the verdict's own test (`AbTest`) over
/// the first 1, 2, … n of `pairs`, of a prove planned for at most `max_pairs`
/// ([`ProveOutput::planned_pairs`]). Its last point is the verdict's interval.
pub fn convergence(
    objective: ProveObjective,
    pairs: &[AbPair],
    max_pairs: usize,
) -> Vec<Converged> {
    let mut test = AbTest::new(objective.higher_is_better(), MIN_DECISIVE_PAIRS, max_pairs);
    pairs
        .iter()
        .map(|p| {
            test.push(*p);
            Converged {
                interval: test.interval(),
                noise_floor_ratio: test.noise_floor(),
            }
        })
        .collect()
}

/// The objective after some pairs (see [`convergence`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Converged {
    /// Relative change of the objective (candidate vs baseline) with its sequential,
    /// order-adjusted 95 % interval.
    pub interval: Interval,
    /// The A/A noise floor (a per-pair log-ratio spread).
    pub noise_floor_ratio: f64,
}

/// The secondary metrics of the A/B trials. Each interval is on the metric's own spread
/// (K3-5): its own paired noise floor ([`noise_floor_of_pairs`]) over its own resolution
/// (a count's, or a p99's order-statistic spread). 9.2 gave every metric the objective's
/// floor: a goodput steady at 300/s printed "[−17 %, +20 %]" beside a noisy p99.
///
/// `candidate_first[i]` is the order pair `i` ran in (`a[i]`, `b[i]`).
pub(super) fn secondary(
    obj: ProveObjective,
    a: &[&ProveTrial],
    b: &[&ProveTrial],
    candidate_first: &[bool],
    max_pairs: usize,
) -> Vec<SecondaryMetric> {
    let mut v = Vec::new();
    let positive = |metric: &str, f: fn(&ProveTrial) -> f64, resolution: f64| {
        let values = |ts: &[&ProveTrial]| ts.iter().map(|t| f(t)).collect::<Vec<_>>();
        let (va, vb) = (values(a), values(b));
        SecondaryMetric {
            metric: metric.to_owned(),
            baseline: mean(a, f),
            candidate: mean(b, f),
            // Sequential, like the objective's: the proof watches it at every pair (W2).
            change: crate::analysis::verdict::sequential(
                log_ratio(
                    &va,
                    &vb,
                    true,
                    noise_floor_of_pairs(&va, &vb, candidate_first, resolution),
                ),
                va.len(),
                max_pairs,
            ),
        }
    };
    match obj {
        ProveObjective::Goodput | ProveObjective::UnitMean | ProveObjective::Failures => {
            let sq = |t: &ProveTrial| t.p99_spread_ratio.powi(2);
            v.push(positive(
                "p99_ms",
                |t| t.p99_ms,
                (mean(a, sq) + mean(b, sq)).sqrt(),
            ));
        }
        ProveObjective::P99 => {}
    }
    if matches!(obj, ProveObjective::P99 | ProveObjective::Failures) {
        let fewest = a.iter().chain(b).map(|t| t.ops_count).min();
        v.push(positive(
            "goodput_ops_per_s",
            |t| t.goodput_ops_per_s,
            fewest.map_or(0.0, count_resolution),
        ));
    }
    // The cost side (9.4): what the change sends per operation, and what it transfers per
    // byte the application asked for. A hedge or a tail cut sends more requests; a cache
    // that fetches whole objects for small ranges transfers more bytes.
    v.push(positive(
        "requests_per_op",
        |t| {
            if t.ops_count == 0 {
                0.0
            } else {
                t.requests_count as f64 / t.ops_count as f64
            }
        },
        0.0,
    ));
    if a.iter().chain(b).all(|t| t.logical_bytes > 0) {
        v.push(positive(
            "backend_bytes_per_logical_byte",
            |t| {
                if t.logical_bytes == 0 {
                    0.0
                } else {
                    t.backend_bytes as f64 / t.logical_bytes as f64
                }
            },
            0.0,
        ));
    }

    let sum =
        |ts: &[&ProveTrial], f: fn(&ProveTrial) -> u64| ts.iter().map(|t| f(t)).sum::<u64>() as f64;
    let (ka, na) = (sum(a, |t| t.throttled_count), sum(a, |t| t.requests_count));
    let (kb, nb) = (sum(b, |t| t.throttled_count), sum(b, |t| t.requests_count));
    v.push(SecondaryMetric {
        metric: "throttled_request_ratio".into(),
        baseline: ka / na.max(1.0),
        candidate: kb / nb.max(1.0),
        change: ratio_difference(ka, na, kb, nb),
    });
    if obj == ProveObjective::Failures {
        return v;
    }
    let err = |ts: &[&ProveTrial]| {
        ts.iter()
            .map(|t| t.error_ratio * t.ops_count as f64)
            .sum::<f64>()
    };
    let (ea, oa) = (err(a), sum(a, |t| t.ops_count));
    let (eb, ob) = (err(b), sum(b, |t| t.ops_count));
    v.push(SecondaryMetric {
        metric: "error_ratio".into(),
        baseline: ea / oa.max(1.0),
        candidate: eb / ob.max(1.0),
        change: ratio_difference(ea.round(), oa, eb.round(), ob),
    });
    v
}

/// The longest run or recording an inconclusive prove asks for.
const MAX_ADVISED_WINDOW_S: f64 = 3600.0;

/// What an inconclusive prove means (9.10): a change that moves the objective by less than
/// 5 % either way neither helps nor hurts it at this load, and is decided on its cost; a wider
/// interval is one more pairs or longer trials would narrow. At the most pairs (11.1 U7: the
/// note said "--trial" with no value, and `next` offered only the trials), the trial that
/// would decide it is named and returned: the interval narrows with the square root of a
/// trial's length, so trials (half-width / estimate)² × 1.5 as long (the margin covers the
/// sequential boundary) would exclude no change if the estimate holds. When no trial the run
/// allows (`cap`, its own window) is that long, there is too little data: how long a run (or,
/// of a `replay`, a recording) would hold enough is said, never that the change does not help.
pub(super) fn inconclusive_takeaway(
    d: &Interval,
    pairs: u64,
    max_pairs: u64,
    trial: Duration,
    cap: Duration,
    replay: bool,
    // The proof stopped because no more pairs could decide it: the change it could still show.
    futile: Option<f64>,
) -> (String, Option<Duration>) {
    if d.low.abs().max(d.high.abs()) <= 0.05 {
        return ("takeaway: the change moves the objective by less than 5 % either way at this load: it neither helps nor hurts here; decide on its cost (the secondary metrics)".to_owned(), None);
    }
    if let Some(least) = futile {
        return (
            format!(
                "takeaway: a change of about {:.0} % or more is ruled out, and {max_pairs} pairs cannot show a smaller one{}: keep the current operator, or decide on the change's cost (the secondary metrics)",
                least * 100.0,
                if (max_pairs as usize) < MAX_PAIRS {
                    format!(" (--pairs, at most {MAX_PAIRS}, can)")
                } else {
                    String::new()
                }
            ),
            None,
        );
    }
    if pairs < max_pairs {
        return (
            "takeaway: the prove stopped before it could decide: more pairs (--pairs) can decide it"
                .to_owned(),
            None,
        );
    }
    let span = (d.high - d.low).abs() * 100.0;
    let more_pairs = if (max_pairs as usize) < MAX_PAIRS {
        format!(" or more pairs (--pairs, at most {MAX_PAIRS})")
    } else {
        String::new()
    };
    let half = (d.high - d.low).abs() / 2.0;
    let effect = d.estimate.abs();
    let needed = (effect > 1e-3).then(|| trial.as_secs_f64() * (half / effect).powi(2) * 1.5);
    // Longer than this trial, and within the window cap (11.1 suggested `--trial` past it).
    let longer = needed
        .map(|t| Duration::from_secs((t.ceil() as u64).max(trial.as_secs() + 1)))
        .filter(|l| *l <= cap);
    match longer {
        Some(longer) => (
            format!(
                "takeaway: {pairs} pairs could not tell the change from noise (the interval spans {span:.0} points): trials of {} (--trial {}){more_pairs} can decide it, if the change is as large as its estimate ({:+.1} %)",
                crate::util::HumanDuration(longer),
                crate::util::HumanDuration(longer),
                d.estimate * 100.0
            ),
            Some(longer),
        ),
        None => (
            format!(
                "takeaway: too little data to tell: {pairs} pairs of {} trials could not tell the change from noise (the interval spans {span:.0} points), and the {} holds only {}; {}{}",
                crate::util::HumanDuration(trial),
                if replay { "recording" } else { "run" },
                crate::util::HumanDuration(cap),
                match needed
                    .map(|t| t.ceil())
                    .filter(|t| *t <= MAX_ADVISED_WINDOW_S)
                {
                    Some(t) => {
                        let t = crate::util::HumanDuration(Duration::from_secs(t as u64));
                        if replay {
                            format!("a recording of about {t}, replayed whole, can decide it")
                        } else {
                            format!("a run of about {t} (-d {t}) can decide it")
                        }
                    }
                    None => "a change this small is not worth measuring here: decide on its cost"
                        .to_owned(),
                },
                more_pairs
            ),
            None,
        ),
    }
}

/// What step 4 of a prove decided: the verdict after its gates, the objective's interval and
/// noise floor, and the secondary metrics.
pub(super) struct Decided {
    pub(super) verdict: ProveVerdict,
    pub(super) delta: Interval,
    pub(super) floor: f64,
    pub(super) secondary: Vec<SecondaryMetric>,
    /// The pairs stopped because more of them could not decide it: the change they could show.
    pub(super) futile: Option<f64>,
}

/// Step 4 of a prove: the sequential test's verdict at the look it stopped at, whatever
/// stopped it, then the gates (throttling, errors, trade-off), with a note for each.
#[allow(clippy::too_many_arguments)]
pub(super) fn decide(
    ab: AbRun,
    trials: &[ProveTrial],
    (pairs, ran, max_pairs): (u64, u64, usize),
    obj: ProveObjective,
    run: &Run,
    trial_window: Duration,
    (max_throttle, max_error): (f64, f64),
    notes: &mut Vec<String>,
) -> Decided {
    let floor = ab.test.noise_floor();
    let delta = ab.test.interval();
    let verdict = match ab.test.verdict() {
        AbVerdict::Improved => ProveVerdict::Improved,
        AbVerdict::Worse => ProveVerdict::Worse,
        AbVerdict::Inconclusive => ProveVerdict::Inconclusive,
    };
    let few = (pairs as usize) < MIN_DECISIVE_PAIRS;
    let futile = (!few && ab.unjudged.is_none() && ab.decision == AbDecision::Futile)
        .then(|| ab.test.resolvable_change())
        .flatten();
    if let Some(why) = ab.unjudged {
        notes.push(why);
        if few {
            notes.push(format!(
                "only {pairs} pair{} of trials could be judged: at least {MIN_DECISIVE_PAIRS} are needed to decide",
                if pairs == 1 { "" } else { "s" }
            ));
        }
    } else if few {
        notes.push(format!(
            "the budget allowed only {pairs} pair{} of trials: at least {MIN_DECISIVE_PAIRS} are needed to decide",
            if pairs == 1 { "" } else { "s" }
        ));
    } else if ab.decision == AbDecision::Futile {
        // A futility stop says what it gave up on (K3-4).
        notes.push(format!(
            "the proof stopped after {pairs} of at most {max_pairs} pairs: at the noise it measured (±{:.1} % a pair), {max_pairs} pairs could not show a change smaller than about {:.0} %, and the pairs so far rule out one that large",
            floor * 100.0,
            ab.test.resolvable_change().unwrap_or_default() * 100.0
        ));
    } else if verdict == ProveVerdict::Inconclusive {
        notes.push(format!(
            "the sequential test did not decide within {pairs} pairs: the interval still includes no change"
        ));
    }
    let a_trials = paired(trials, TrialKind::Baseline, pairs);
    let b_trials = paired(trials, TrialKind::Candidate, pairs);
    if obj == ProveObjective::P99 {
        let judged: Vec<&ProveTrial> = a_trials.iter().chain(&b_trials).copied().collect();
        notes.extend(cliff_note(&judged));
    }
    let lat = &run.report.summary.latency;
    notes.extend(baseline_note(
        RunTail {
            p99_ms: lat.p99,
            max_ms: lat.max,
            error_ratio: run.report.summary.error_rate,
            out_of_retries: crate::analysis::findings::throttled_out_of_retries(&run.report),
        },
        trial_window.as_secs_f64() * 1000.0,
        &a_trials,
    ));
    // The gates read every complete pair that ran, the unjudged one too: it is the changed
    // operator failing every operation that leaves a pair with nothing to compare.
    let (a_ran, b_ran) = (
        paired(trials, TrialKind::Baseline, ran),
        paired(trials, TrialKind::Candidate, ran),
    );
    let (verdict, throttle_note) = throttle_gate(verdict, &a_ran, &b_ran, max_throttle);
    notes.extend(throttle_note);
    let (verdict, error_note) = error_gate(verdict, &a_ran, &b_ran, max_error);
    notes.extend(error_note);
    let secondary = secondary(
        obj,
        &a_trials,
        &b_trials,
        &pair_orders(trials, pairs),
        max_pairs,
    );
    let (mut verdict, trade_off_note) = trade_off_gate(verdict, obj, &secondary);
    notes.extend(trade_off_note);
    if verdict.proven()
        && let Some(rose) = failures_rose(failures(&a_ran), failures(&b_ran))
    {
        verdict = ProveVerdict::TradeOff;
        notes.push(format!(
            "{FAILS_MORE}{}, beyond chance: choose it for the objective, or keep the current operator",
            failures_text(rose)
        ));
    }
    if ab.ran_on {
        let (what, _) = counterpart(obj);
        notes.push(format!(
            "the objective decided before {}: the proof ran on to {pairs} pairs so that a cost to it could show",
            if what == "p99_ms" { "the p99" } else { "goodput" }
        ));
    }
    Decided {
        futile,
        verdict,
        delta,
        floor,
        secondary,
    }
}

/// What the A/B step leaves: the sequential test at the look it stopped at, why it stopped,
/// the pair it could not judge, and whether it ran on past its objective's decision.
pub(super) struct AbRun {
    pub(super) test: AbTest,
    pub(super) decision: AbDecision,
    pub(super) unjudged: Option<String>,
    pub(super) ran_on: bool,
}

/// Step 3 of a prove: interleaved A/B pairs under the sequential test, until it decides, the
/// pairs run out, or the budget does.
#[allow(clippy::too_many_arguments)]
pub(super) async fn ab_step(
    ctx: &Ctx,
    t: &mut Trials<'_>,
    obj: ProveObjective,
    sets: &[(String, String)],
    candidate_value: Option<String>,
    (min_pairs, max_pairs): (usize, usize),
    seed: u64,
    long_warmup: bool,
    notes: &mut Vec<String>,
) -> Result<AbRun> {
    let mut test = AbTest::new(obj.higher_is_better(), min_pairs, max_pairs);
    let mut decision = AbDecision::Continue;
    let mut method = format!(
        "{METHOD_NOTE} balanced in blocks of two (one AB, one BA), the order within a block drawn from the run's seed ({seed}); the interval is the sequential, order-adjusted 95 % interval of a prove of at most {max_pairs} pairs, and the verdict is whether it excludes no change"
    );
    if long_warmup {
        method += "; the changed operator's TailCutLayer keeps its warmed state from one of its trials to the next, as a long-lived operator's does";
    }
    notes.push(method);
    // A pair that ran but cannot be compared (a trial without the objective): why. It ends
    // the proof, and is judged by nothing but the gates.
    let mut unjudged: Option<String> = None;
    // Whether the proof ran on after its objective decided ([`counterpart_open`]).
    let mut ran_on = false;
    while decision == AbDecision::Continue {
        // Balanced in blocks of one AB and one BA (W11, 9.2): a drift or a carryover that
        // favours whichever trial runs first or second falls on both arms alike, and the
        // test's estimate cancels it.
        let first = candidate_first(seed, test.pairs() as u64);
        let order = if first {
            [TrialKind::Candidate, TrialKind::Baseline]
        } else {
            [TrialKind::Baseline, TrialKind::Candidate]
        };
        let expected_pair = t.expected_pair(order, sets);
        if !t.has_time_for(expected_pair) {
            break;
        }
        let pair_started = Instant::now();
        let (mut a, mut b) = (None, None);
        for (i, kind) in order.into_iter().enumerate() {
            // The pair's time was reserved for both halves before the first started, with the
            // cool-down the first was expected to leave. What it did leave is reserved again
            // now, with the second half after it (K3-3): a pair whose second half would end
            // past the budget is left incomplete, and its first trial out of every metric.
            let second_sets: &[(String, String)] = if kind == TrialKind::Baseline {
                &[]
            } else {
                sets
            };
            if i == 1 && !t.time_left_for_sets(second_sets, kind) {
                break;
            }
            let trial = if kind == TrialKind::Baseline {
                t.try_trial(&[], kind, Some(test.pairs() as u64), None)
                    .await?
            } else {
                t.try_trial(
                    sets,
                    kind,
                    Some(test.pairs() as u64),
                    candidate_value.clone(),
                )
                .await?
            };
            let Some(trial) = trial else { break };
            if kind == TrialKind::Baseline {
                a = Some(trial);
            } else {
                b = Some(trial);
            }
        }
        let (Some(a), Some(b)) = (a, b) else {
            break;
        };
        let pair = ab_pair(obj, &a, &b, first);
        if !pair.comparable() {
            // Never clamped into a ratio (K3-1: a candidate with no latency at all was
            // "improved by 100 %" on p99).
            let (who, value) = if obj.value(&b).is_finite() && obj.value(&b) > 0.0 {
                ("current", obj.value(&a))
            } else {
                ("changed", obj.value(&b))
            };
            unjudged = Some(format!(
                "pair {} was not judged: the {who} operator's trial has no {} to compare (it measured {value}); the proof stops at the pairs before it",
                test.pairs() + 1,
                obj.label()
            ));
            break;
        }
        decision = test.push(pair);
        // The objective decided, but the other metric still leans worse undecided: the
        // trade-off gate needs it decided too, so the proof runs on (to its last pair).
        if decision == AbDecision::Decided && test.pairs() < max_pairs {
            let n = test.pairs() as u64;
            let (a_so_far, b_so_far) = (
                paired(&t.out, TrialKind::Baseline, n),
                paired(&t.out, TrialKind::Candidate, n),
            );
            let so_far = secondary(
                obj,
                &a_so_far,
                &b_so_far,
                &pair_orders(&t.out, n),
                max_pairs,
            );
            if counterpart_open(obj, &so_far) {
                decision = AbDecision::Continue;
                ran_on = true;
            }
        }
        // The first pair corrects the upfront ETA when it was off (K3-2).
        if test.pairs() == 1
            && decision == AbDecision::Continue
            && let Some(line) = corrected_eta(
                expected_pair.as_secs_f64(),
                pair_started.elapsed().as_secs_f64(),
                (max_pairs - 1) as u64,
                t.pace.left().map(|d| d.as_secs_f64()),
            )
        {
            ctx.out.info(dim(&line));
        }
    }
    Ok(AbRun {
        test,
        decision,
        unjudged,
        ran_on,
    })
}
