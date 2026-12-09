//! The case of a run (10.0 P4): a finding is the unit of work, from *found* to *proved*,
//! *saved*, *verified* and *observed in production*, or *not holding*. The state is derived
//! from what the store holds (the run's findings, its newest prove, and its case record), so
//! the CLI and the app agree, and runs made by either show the same case.

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{App, ProveObjective, ProveVerdict, RunRef};
use crate::errors::{ErrorCode, OprobeError};
use crate::store::runs::{CaseObserved, CaseRecord, CaseSaved, CaseVerified};

/// Where a run's case stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseState {
    /// A finding names an operator remedy; nothing proved yet.
    Found,
    /// A prove improved the objective (or traded it off).
    Proved,
    /// The prove found no gain, or the verifying run fell short of the proof.
    NotHolding,
    /// The proven change was saved to an operator file or entry.
    Saved,
    /// A run of the saved operator on the same workload matched the proof.
    Verified,
    /// A production trace was taken with the change deployed.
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
            Self::Observed => "observed in production",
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
    #[serde(flatten)]
    pub record: CaseRecord,
}

impl Case {
    /// One line: the state and what it stands on.
    pub fn line(&self) -> String {
        let pct = |r: f64| format!("{:+.1} %", r * 100.0);
        let rec = &self.record;
        let on = if let Some(o) = &rec.observed {
            format!(
                "{} {} in production against this run (no interval), trace {}",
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
            format!("prove {p}")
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
    if rec.observed.is_some() {
        return Some(CaseState::Observed);
    }
    if let Some(v) = &rec.verified {
        return Some(match v.held {
            Held::Within | Held::Beyond => CaseState::Verified,
            Held::Short => CaseState::NotHolding,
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

/// The newest stored prove of run `id`: its id, verdict and objective.
fn newest_prove(app: &App, id: &str) -> Option<(String, ProveVerdict, ProveObjective)> {
    app.store().proves().ok()?.into_iter().find_map(|v| {
        (v["run_id"].as_str()? == id).then_some(())?;
        Some((
            v["prove_id"].as_str()?.to_owned(),
            serde_json::from_value(v["verdict"].clone()).ok()?,
            serde_json::from_value(v["objective"].clone()).ok()?,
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
        objective: prove.map(|p| p.2),
        record: rec,
    }))
}

/// Record that the proven change of run `run_id` was saved.
pub(crate) fn saved(app: &App, run_id: &str, to: &str, operator_ref: Option<&str>) -> Result<()> {
    app.store().update_case(run_id, |c| {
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

/// Mark the case of run `r` observed in production by the trace `trace` (an `.oprobe` file
/// oprobe-trace saved after the change was deployed): the trace's objective against the
/// run's, with no interval.
pub(crate) fn observe(app: &App, r: &RunRef, trace: &RunRef) -> Result<Case> {
    let store = app.store();
    let run = store.load(&r.0)?.report;
    let tpath = store.resolve(&trace.0)?;
    let t = crate::store::runs::load_path(&tpath)?.report;
    if !t.is_trace() {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("`{}` is a run, not a production trace", trace.0),
        )
        .with_hint("drop a trace that oprobe-trace saved after the change was deployed")
        .into());
    }
    let objective = newest_prove(app, &run.run.id).map_or(ProveObjective::P99, |p| p.2);
    let (a, b) = (
        crate::report::view::NumbersView::of(&run),
        crate::report::view::NumbersView::of(&t),
    );
    let (base, now) = match objective {
        ProveObjective::Goodput => (a.goodput_ops_per_s, b.goodput_ops_per_s),
        ProveObjective::P99 => (a.p99_ms, b.p99_ms),
    };
    if base <= 0.0 || now <= 0.0 {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!(
                "`{}` has no {} to observe against run {}",
                trace.0,
                objective.label(),
                run.run.id
            ),
        )
        .with_hint("drop a trace that recorded operations")
        .into());
    }
    store.update_case(&run.run.id, |c| {
        c.observed = Some(CaseObserved {
            file: tpath.display().to_string(),
            objective,
            observed_ratio: now / base - 1.0,
        });
    })?;
    case(app, r)?.ok_or_else(|| anyhow::anyhow!("run {} has no case", run.run.id))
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
                file: "t.oprobe".into(),
                objective: ProveObjective::P99,
                observed_ratio: -0.3,
            }),
            ..verified(Held::Within)
        };
        assert_eq!(state(0, None, &observed), Some(CaseState::Observed));
    }
}
