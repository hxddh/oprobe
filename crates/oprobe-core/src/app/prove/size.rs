//! Step 2 of a prove: size the remedy's value with short trials (a bracket search for the
//! objective's knee, within `--max-throttle`).

use super::*;

/// The sets of the change at sized value `v` (or with no sized value).
pub(super) fn sets_at(c: &Change, v: Option<u64>, run: &Run) -> Vec<(String, String)> {
    let mut sets = c.fixed.clone();
    if let (Some(s), Some(v)) = (&c.sized, v) {
        sets.push((s.path.clone(), s.domain.fmt(v)));
        sets.extend((s.follow)(v, run));
    }
    sets
}

/// The knee of the evaluated values: the smallest feasible value within [`KNEE_RATIO`] of the
/// best feasible objective; without a feasible value, the least throttled one.
pub(super) fn knee(evals: &BTreeMap<u64, ProveTrial>, obj: ProveObjective) -> (u64, bool) {
    let feasible: Vec<(u64, f64)> = evals
        .iter()
        .filter(|(_, t)| t.feasible)
        .map(|(v, t)| (*v, obj.value(t)))
        // A trial with no measurable objective (no window) is no candidate.
        .filter(|(_, o)| o.is_finite())
        .collect();
    if let Some(best) = feasible
        .iter()
        .map(|x| x.1)
        .reduce(|a, b| if obj.better(a, b) { a } else { b })
    {
        let v = feasible
            .iter()
            .find(|(_, o)| obj.within(*o, best))
            .map(|x| x.0)
            .expect("the best is within itself");
        return (v, true);
    }
    let v = evals
        .iter()
        .min_by(|a, b| {
            a.1.throttled_request_ratio
                .total_cmp(&b.1.throttled_request_ratio)
        })
        .map(|x| *x.0)
        .unwrap_or(0);
    (v, false)
}

/// Measures one value of a sized path ([`search`]): `None` once no more trial can run.
pub(super) trait Measure {
    fn measure(
        &mut self,
        v: u64,
    ) -> impl std::future::Future<Output = Result<Option<ProveTrial>>> + Send;
}

/// The sizing trials of a change.
pub(super) struct SizingTrials<'t, 'a> {
    pub(super) t: &'t mut Trials<'a>,
    pub(super) c: &'t Change,
    pub(super) d: Domain,
}

impl<M: Measure + Send> Measure for &mut M {
    fn measure(
        &mut self,
        v: u64,
    ) -> impl std::future::Future<Output = Result<Option<ProveTrial>>> + Send {
        (**self).measure(v)
    }
}

impl Measure for SizingTrials<'_, '_> {
    async fn measure(&mut self, v: u64) -> Result<Option<ProveTrial>> {
        let sets = sets_at(self.c, Some(v), self.t.run);
        if !self.t.time_left_for_sets(&sets, TrialKind::Sizing) {
            return Ok(None);
        }
        self.t
            .try_trial(&sets, TrialKind::Sizing, None, Some(self.d.fmt(v)))
            .await
    }
}

/// One sizing trial at `v` (cached; `None` when the trial limit or the budget is reached).
pub(super) async fn eval_at(
    evals: &mut BTreeMap<u64, ProveTrial>,
    m: &mut impl Measure,
    v: u64,
    max_trials: usize,
) -> Result<Option<ProveTrial>> {
    if let Some(r) = evals.get(&v) {
        return Ok(Some(r.clone()));
    }
    if evals.len() >= max_trials {
        return Ok(None);
    }
    let Some(r) = m.measure(v).await? else {
        return Ok(None);
    };
    evals.insert(v, r.clone());
    Ok(Some(r))
}

/// What a sizing search that ran `ran` trials found: its `(value, feasible)`, or, when no
/// trial ran (the trial limit or the budget came first), the start value, unmeasured. 9.4.0
/// read a search without a trial as infeasible and said "no value met --max-throttle" of
/// values it never tested.
pub(super) fn sizing_outcome(
    searched: (u64, bool),
    ran: usize,
    start: u64,
) -> (u64, bool, Option<String>) {
    if ran == 0 {
        (
            start,
            true,
            Some("no sizing trial ran (the trial limit or the budget came first): the start value is tested".into()),
        )
    } else {
        (searched.0, searched.1, None)
    }
}

/// The bracket search over one value (step 2) with sizing trials of the change.
pub(super) async fn size(
    t: &mut Trials<'_>,
    c: &Change,
    s: &SizedPath,
    obj: ProveObjective,
    max_trials: usize,
) -> Result<(u64, bool)> {
    let d = s.domain;
    let trials = SizingTrials { t, c, d };
    if s.fitted {
        search_fitted(d, s.start, obj, max_trials, trials).await
    } else if trials.t.limits.max_requests_per_op.is_some() {
        let limits = trials.t.limits;
        search_merging(d, s.start, obj, max_trials, limits, trials).await
    } else {
        search(d, s.start, obj, max_trials, trials).await
    }
}

/// The bracket search for a remedy that merges requests: from the first value, up from `start`,
/// that merges any. Values below it merge nothing and are never chosen ([`Feasible`]).
pub(super) async fn search_merging(
    d: Domain,
    start: u64,
    obj: ProveObjective,
    max_trials: usize,
    limits: Feasible,
    mut trial: impl Measure,
) -> Result<(u64, bool)> {
    let mut evals: BTreeMap<u64, ProveTrial> = BTreeMap::new();
    let mut v = d.clamp(start);
    while let Some(t) = eval_at(&mut evals, &mut trial, v, max_trials).await? {
        let up = d.up(v);
        if !limits.merges_nothing(t.ops_count, t.requests_count) || up == v {
            break;
        }
        v = up;
    }
    search_with(evals, d, v, obj, max_trials, trial).await
}

/// The bracket search over one value of domain `d` from `start`, measuring each value with
/// `trial`: climb (doubling) while feasible and improving, or descend (halving) while
/// infeasible, then bisect between the bracket's ends; the answer is the [`knee`] of
/// everything measured. When the first step up is no better than the start, the best is at or
/// below the start: the search descends while a smaller value is as good, and bisects nothing
/// above (S7: 9.0 sized a 20 ms backoff 20 → 40 → 28 → 33 ms, every step worse than 20).
pub(super) async fn search(
    d: Domain,
    start: u64,
    obj: ProveObjective,
    max_trials: usize,
    trial: impl Measure,
) -> Result<(u64, bool)> {
    search_with(BTreeMap::new(), d, start, obj, max_trials, trial).await
}

/// Fit-first sizing (design v10 P1.3): when the finding fitted the limit, the fitted value
/// and one step above it (a quarter more) are measured — 2 trials, where the bracket search
/// takes 5 or 6 — and the step is kept only when it is feasible and better beyond the knee
/// ratio ([`knee`]). A fitted value that is not feasible (the fit was too high) continues as
/// the bracket search from there, reusing its trial.
pub(super) async fn search_fitted(
    d: Domain,
    start: u64,
    obj: ProveObjective,
    max_trials: usize,
    mut trial: impl Measure,
) -> Result<(u64, bool)> {
    let mut evals: BTreeMap<u64, ProveTrial> = BTreeMap::new();
    let v0 = d.clamp(start);
    let Some(first) = eval_at(&mut evals, &mut trial, v0, max_trials).await? else {
        return Ok((v0, false));
    };
    if !first.feasible {
        return search_with(evals, d, v0, obj, max_trials, trial).await;
    }
    let step = d.clamp(v0.saturating_add((v0 / 4).max(1)));
    if step != v0 {
        eval_at(&mut evals, &mut trial, step, max_trials).await?;
    }
    Ok(knee(&evals, obj))
}

/// [`search`], with the values already measured in `evals`.
pub(super) async fn search_with(
    mut evals: BTreeMap<u64, ProveTrial>,
    d: Domain,
    start: u64,
    obj: ProveObjective,
    max_trials: usize,
    mut trial: impl Measure,
) -> Result<(u64, bool)> {
    let v0 = d.clamp(start);
    let Some(first) = eval_at(&mut evals, &mut trial, v0, max_trials).await? else {
        return Ok((v0, false));
    };
    let (mut lo, mut hi);
    if first.feasible {
        let (mut prev, mut prev_t) = (v0, first);
        loop {
            let v = d.up(prev);
            if v == prev {
                return Ok(knee(&evals, obj));
            }
            let Some(r) = eval_at(&mut evals, &mut trial, v, max_trials).await? else {
                return Ok(knee(&evals, obj));
            };
            // Keep climbing only while the value is feasible and better than the previous one
            // by more than the knee ratio (9.0 compared the wrong way round, so it never
            // climbed past the first step).
            if r.feasible
                && obj.better(obj.value(&r), obj.value(&prev_t))
                && !obj.within(obj.value(&prev_t), obj.value(&r))
            {
                prev = v;
                prev_t = r;
                continue;
            }
            if prev == v0 && r.feasible {
                // The first step up did not help: look below the start instead.
                let mut cur_t = prev_t;
                loop {
                    let v = d.down(prev);
                    if v == prev {
                        break;
                    }
                    let Some(r) = eval_at(&mut evals, &mut trial, v, max_trials).await? else {
                        break;
                    };
                    let as_good = obj.within(obj.value(&r), obj.value(&cur_t))
                        || obj.better(obj.value(&r), obj.value(&cur_t));
                    if !r.feasible || !as_good {
                        break;
                    }
                    prev = v;
                    cur_t = r;
                }
                return Ok(knee(&evals, obj));
            }
            (lo, hi) = (prev, v);
            break;
        }
    } else {
        let mut prev = v0;
        loop {
            let v = d.down(prev);
            if v == prev {
                return Ok(knee(&evals, obj));
            }
            let Some(r) = eval_at(&mut evals, &mut trial, v, max_trials).await? else {
                return Ok(knee(&evals, obj));
            };
            if r.feasible {
                (lo, hi) = (v, prev);
                break;
            }
            prev = v;
        }
    }
    // Refine: `lo` is feasible. Under an infeasible `hi`, move `lo` up to a feasible middle;
    // under a feasible (worse) `hi`, only to a middle better than `lo` (S7: 9.0 also moved it to
    // a middle merely better than `hi`, walking away from the best). Else move `hi` down.
    while let Some(m) = d.mid(lo, hi) {
        let Some(r) = eval_at(&mut evals, &mut trial, m, max_trials).await? else {
            break;
        };
        let hi_infeasible = evals.get(&hi).is_some_and(|h| !h.feasible);
        let beats_lo = evals
            .get(&lo)
            .is_some_and(|l| !obj.within(obj.value(l), obj.value(&r)));
        if r.feasible && (hi_infeasible || beats_lo) {
            lo = m;
        } else {
            hi = m;
        }
    }
    Ok(knee(&evals, obj))
}

/// The throttled share a sizing trial may reach. A remedy for throttling must bring it under
/// `--max-throttle`; any other remedy must only not add more than `--max-throttle` to what the
/// run already had (503s that follow no load, `lab://noisy`, are not the change's doing).
pub(super) fn sizing_throttle_limit(
    run: &crate::model::Run,
    finding: Option<&str>,
    max_throttle: f64,
) -> f64 {
    if matches!(finding, Some("throttling" | "rate_limit")) {
        return max_throttle;
    }
    let r = &run.report;
    let had = r.resilience.throttled_responses as f64 / r.connections.requests.max(1) as f64;
    max_throttle.max(had + max_throttle)
}

/// Step 2 of a prove: size the remedy's value, when it has one (a note when no value met
/// `--max-throttle`). Returns what the result shows of it and the value itself.
pub(super) async fn size_step(
    t: &mut Trials<'_>,
    change: &Change,
    obj: ProveObjective,
    (max_sizing_trials, max_throttle): (usize, f64),
    notes: &mut Vec<String>,
) -> Result<(Option<Sizing>, Option<u64>)> {
    let mut sizing: Option<Sizing> = None;
    let mut value: Option<u64> = None;
    if let Some(s) = &change.sized {
        let (v, feasible, unmeasured) = match &s.unmeasured {
            Some(why) => (s.domain.clamp(s.start), true, Some(why.clone())),
            None => {
                let sizing_trials =
                    |t: &Trials<'_>| t.out.iter().filter(|x| x.kind == TrialKind::Sizing).count();
                let before = sizing_trials(t);
                let searched = size(t, change, s, obj, max_sizing_trials).await?;
                let ran = sizing_trials(t) - before;
                sizing_outcome(searched, ran, s.domain.clamp(s.start))
            }
        };
        if !feasible {
            notes.push(match change.max_requests_per_s {
                _ if change.max_requests_per_op.is_some() => format!(
                    "no value of {} tried merged requests within --max-throttle: the last resort is tested",
                    s.path
                ),
                Some(rps) => format!(
                    "no value met --max-throttle {:.2} % under the fitted rate limit ({rps:.0} requests/s): the least throttled one is tested",
                    max_throttle * 100.0
                ),
                None => format!(
                    "no value met --max-throttle {:.2} %: the least throttled one is tested",
                    max_throttle * 100.0
                ),
            });
        }
        value = Some(v);
        sizing = Some(Sizing {
            path: s.path.clone(),
            value: s.domain.fmt(v),
            start: format!(
                "{} ({})",
                s.domain.fmt(s.domain.clamp(s.start)),
                s.start_why
            ),
            feasible,
            unmeasured,
        });
    }
    Ok((sizing, value))
}
