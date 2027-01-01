//! The case of a run (10.0 P4): a finding is the unit of work, from *found* to *proved*,
//! *saved*, *verified* and *observed in production*, or *not holding*. The state is derived
//! from what the store holds (the run's findings, its newest prove, and its case record), so
//! the CLI and the app agree, and runs made by either show the same case.

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::analysis::change::{ChangeVerdict, ProductionChange};
use crate::model::Report;

use super::{App, ProveObjective, ProveVerdict, RunRef};
use crate::store::runs::{CaseObserved, CaseRecord, CaseSaved, CaseVerified};

/// Where a run's case stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseState {
    /// A finding names an operator remedy; nothing proved yet.
    Found,
    /// A prove improved the objective (or traded it off).
    Proved,
    /// The prove found no gain, the verifying run fell short of the proof, or production did
    /// not get better with the change.
    NotHolding,
    /// The proven change was saved to an operator file or entry.
    Saved,
    /// A run of the saved operator on the same workload matched the proof.
    Verified,
    /// Production got better: a trace saved after the change was deployed against the one the
    /// proof replayed.
    Observed,
}

impl CaseState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Proved => "proved",
            Self::NotHolding => "not holding",
            Self::Saved => "saved",
            Self::Verified => "verified",
            Self::Observed => "improved in production",
        }
    }
}

/// A run's case: its state and what it stands on.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Case {
    pub run_id: String,
    pub state: CaseState,
    /// The newest prove of the run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prove_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ProveVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objective: Option<ProveObjective>,
    /// What the newest prove measured: the objective's change (`0.37` is 37 % more).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_ratio: Option<f64>,
    #[serde(flatten)]
    pub record: CaseRecord,
}

impl Case {
    /// One line: the state and what it stands on.
    pub fn line(&self) -> String {
        let pct = |r: f64| format!("{:+.1} %", r * 100.0);
        let rec = &self.record;
        let on = if let Some(o) = &rec.observed {
            let against = match o.verdict {
                // Recorded by 12.x: against this run, without a verdict.
                None => "in production against this run (no interval)".to_owned(),
                Some(v) => format!("in production: {} (observed, not proven)", v.label()),
            };
            let then = if o.verdict.is_none_or(|v| v == ChangeVerdict::Improved) {
                String::new()
            } else {
                format!(
                    "; roll it back, or replay what production does now: `{}`",
                    crate::model::trace_file::replay_command(&o.file)
                )
            };
            format!(
                "{} {} {against}, trace {}{then}",
                o.objective.label(),
                pct(o.observed_ratio),
                o.file
            )
        } else if let Some(v) = &rec.verified {
            format!(
                "run {} observed {} against this run (prove {})",
                v.run_id,
                pct(v.observed_ratio),
                v.prove_id
            )
        } else if let Some(sv) = &rec.saved {
            format!("saved to {}: run it on this workload to verify", sv.to)
        } else if let Some(p) = &self.prove_id {
            match (self.objective, self.change_ratio) {
                (Some(o), Some(r)) => format!("{} {} (prove {p})", o.label(), pct(r)),
                _ => format!("prove {p}"),
            }
        } else {
            "a finding names an operator remedy".to_owned()
        };
        format!("{} — {on}", self.state.label())
    }
}

/// The state of a case: the furthest step it reached. `remedies` counts the run's findings
/// that name an operator remedy; `verdict` is its newest prove's.
pub(crate) fn state(
    remedies: u64,
    verdict: Option<ProveVerdict>,
    rec: &CaseRecord,
) -> Option<CaseState> {
    use super::Held;
    if let Some(o) = &rec.observed {
        return Some(match o.verdict {
            None | Some(ChangeVerdict::Improved) => CaseState::Observed,
            Some(_) => CaseState::NotHolding,
        });
    }
    if let Some(v) = &rec.verified {
        return Some(match v.held {
            Held::Within | Held::Beyond => CaseState::Verified,
            Held::Short => CaseState::NotHolding,
            // One run that cannot tell moves nothing: it is to be run again.
            Held::Unclear if rec.saved.is_some() => CaseState::Saved,
            Held::Unclear => CaseState::Proved,
        });
    }
    if rec.saved.is_some() {
        return Some(CaseState::Saved);
    }
    match verdict {
        Some(v) if v.proven() => Some(CaseState::Proved),
        Some(_) => Some(CaseState::NotHolding),
        None => (remedies > 0).then_some(CaseState::Found),
    }
}

/// The newest stored prove of run `id`: its id, verdict, objective and the change it measured.
fn newest_prove(
    app: &App,
    id: &str,
) -> Option<(String, ProveVerdict, ProveObjective, Option<f64>)> {
    app.store().proves().ok()?.into_iter().find_map(|v| {
        (v["run_id"].as_str()? == id).then_some(())?;
        Some((
            v["prove_id"].as_str()?.to_owned(),
            serde_json::from_value(v["verdict"].clone()).ok()?,
            serde_json::from_value(v["objective"].clone()).ok()?,
            v["objective_delta"]["estimate"].as_f64(),
        ))
    })
}

/// The case of stored run `r` (`None` when it has none: no finding with a remedy).
pub(crate) fn case(app: &App, r: &RunRef) -> Result<Option<Case>> {
    let store = app.store();
    let summary = store.summary(&r.0)?;
    let rec = store.case(&summary.id);
    let prove = newest_prove(app, &summary.id);
    let Some(state) = state(summary.remedies_count, prove.as_ref().map(|p| p.1), &rec) else {
        return Ok(None);
    };
    Ok(Some(Case {
        run_id: summary.id,
        state,
        prove_id: prove.as_ref().map(|p| p.0.clone()),
        verdict: prove.as_ref().map(|p| p.1),
        objective: prove.as_ref().map(|p| p.2),
        change_ratio: prove.filter(|p| p.1.proven()).and_then(|p| p.3),
        record: rec,
    }))
}

/// Record that the proven change of run `run_id` was saved.
pub(crate) fn saved(app: &App, run_id: &str, to: &str, operator_ref: Option<&str>) -> Result<()> {
    app.store().update_case(run_id, |c| {
        // A new change to verify and deploy: what became of the one before is not its.
        if c.saved.as_ref().is_some_and(|s| s.to != to) || c.observed.is_some() {
            (c.verified, c.observed) = (None, None);
        }
        c.saved = Some(CaseSaved {
            to: to.to_owned(),
            operator_ref: operator_ref.map(str::to_owned),
        });
    })
}

/// Record a verifying run on the case of the prove's baseline run.
pub(crate) fn verified(app: &App, run_id: &str, v: &super::runs::Verification) -> Result<()> {
    app.store().update_case(&v.baseline_run_id, |c| {
        c.verified = Some(CaseVerified {
            run_id: run_id.to_owned(),
            prove_id: v.prove_id.clone(),
            held: v.held,
            observed_ratio: v.observed_ratio,
        });
    })
}

/// Record what production did (`change`, from the trace `before` to a later one) on the case
/// whose proof stands on that trace: the newest proved run that replayed the workload it
/// recorded, its change saved or verified, before `after` was recorded: a trace from before that
/// says nothing about the change. Nothing is recorded when there is no such run, or when the
/// traces are not comparable.
pub(crate) fn observed(
    app: &App,
    before: &Report,
    after: &Report,
    change: &ProductionChange,
) -> Result<()> {
    if change.verdict == ChangeVerdict::NotComparable {
        return Ok(());
    }
    // Of few units of work the p99 is not compared: how long a typical one takes is.
    let (objective, moved) = match (change.p99, change.p50) {
        (Some(p99), _) => (ProveObjective::P99, p99),
        (None, Some(p50)) => (ProveObjective::UnitMean, p50),
        (None, None) => return Ok(()),
    };
    let Some(w) = &before.recorded_workload else {
        return Ok(());
    };
    let store = app.store();
    let mut tried = std::collections::HashSet::new();
    // As the ids stamp their time: `20261223-015507`.
    let mut recorded_at = after
        .run
        .started_at
        .replace(['-', ':'], "")
        .replace('T', "-");
    recorded_at.truncate(15);
    for v in store.proves()? {
        let Some(id) = v["run_id"]
            .as_str()
            .filter(|id| tried.insert(id.to_string()))
        else {
            continue;
        };
        let proven = serde_json::from_value::<ProveVerdict>(v["verdict"].clone())
            .is_ok_and(ProveVerdict::proven);
        let replayed = proven
            && super::runs::show_report(app, &RunRef::from(id)).is_ok_and(|r| {
                r.spec
                    .profile
                    .workload
                    .replay
                    .is_some_and(|x| x.fingerprint == w.fingerprint)
            });
        if !replayed {
            continue;
        }
        let rec = store.case(id);
        let proved_later = v["prove_id"]
            .as_str()
            .is_none_or(|p| p.get(..15).is_none_or(|at| at > recorded_at.as_str()));
        if proved_later || (rec.saved.is_none() && rec.verified.is_none()) {
            return Ok(());
        }
        let seen = CaseObserved {
            file: change.after.clone(),
            verdict: Some(change.verdict),
            objective,
            observed_ratio: moved.estimate,
        };
        // The app shows a comparison many times: only news is written.
        if rec.observed.as_ref() != Some(&seen) {
            store.update_case(id, |c| c.observed = Some(seen))?;
        }
        return Ok(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Held;

    fn verified(held: Held) -> CaseRecord {
        CaseRecord {
            verified: Some(CaseVerified {
                run_id: "r".into(),
                prove_id: "p".into(),
                held,
                observed_ratio: 0.1,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_case_stands_at_the_furthest_step_it_reached() {
        let none = CaseRecord::default();
        assert_eq!(state(0, None, &none), None);
        assert_eq!(state(2, None, &none), Some(CaseState::Found));
        assert_eq!(
            state(2, Some(ProveVerdict::Improved), &none),
            Some(CaseState::Proved)
        );
        assert_eq!(
            state(2, Some(ProveVerdict::TradeOff), &none),
            Some(CaseState::Proved)
        );
        assert_eq!(
            state(2, Some(ProveVerdict::Inconclusive), &none),
            Some(CaseState::NotHolding)
        );
        let saved = CaseRecord {
            saved: Some(CaseSaved {
                to: "op.toml".into(),
                operator_ref: Some("op.toml".into()),
            }),
            ..Default::default()
        };
        assert_eq!(
            state(2, Some(ProveVerdict::Improved), &saved),
            Some(CaseState::Saved)
        );
        assert_eq!(
            state(2, Some(ProveVerdict::Improved), &verified(Held::Within)),
            Some(CaseState::Verified)
        );
        assert_eq!(
            state(2, Some(ProveVerdict::Improved), &verified(Held::Short)),
            Some(CaseState::NotHolding)
        );
        let observed = CaseRecord {
            observed: Some(CaseObserved {
                verdict: None,
                file: "t.oprobe".into(),
                objective: ProveObjective::P99,
                observed_ratio: -0.3,
            }),
            ..verified(Held::Within)
        };
        // As 12.x recorded it, without a verdict; and with each verdict of 13.0.
        assert_eq!(state(0, None, &observed), Some(CaseState::Observed));
        for (verdict, want) in [
            (ChangeVerdict::Improved, CaseState::Observed),
            (ChangeVerdict::Unchanged, CaseState::NotHolding),
            (ChangeVerdict::Worse, CaseState::NotHolding),
        ] {
            let mut o = observed.clone();
            o.observed.as_mut().unwrap().verdict = Some(verdict);
            assert_eq!(state(0, None, &o), Some(want));
        }
        // A run that cannot tell leaves the case where it was.
        let mut unclear = verified(Held::Unclear);
        let improved = Some(ProveVerdict::Improved);
        assert_eq!(state(1, improved, &unclear), Some(CaseState::Proved));
        unclear.saved = Some(CaseSaved {
            to: "op.toml".into(),
            operator_ref: None,
        });
        assert_eq!(state(1, improved, &unclear), Some(CaseState::Saved));
    }
}
