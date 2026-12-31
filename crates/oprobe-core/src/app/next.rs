//! Next steps shared by command results: each with its CLI command, built from real run ids
//! (no placeholders), and only real 6.0 commands (`run`, `prove`, `show`, `lab`).

use crate::model::spec::shell_quote;
use crate::output::NextStep;

/// `oprobe show RUN --detail`.
pub(crate) fn show(run: &str) -> NextStep {
    NextStep::new(
        "the full profile",
        format!("oprobe show {} --detail", shell_quote(run)),
    )
}

/// `oprobe show RUN --by stage`.
pub(crate) fn by_stage(run: &str) -> NextStep {
    NextStep::new(
        "where the time went, stage by stage",
        format!("oprobe show {} --by stage", shell_quote(run)),
    )
}

/// What follows a verified change of a replayed production workload: deploy it, and compare the
/// trace the run replayed with one saved after. `None` for a run that replayed none.
pub(crate) fn deploy(report: &crate::model::Report) -> Option<NextStep> {
    let before = &report.spec.profile.workload.replay.as_ref()?.file;
    Some(NextStep::new(
        "deploy it, save a new trace, then see whether production got better",
        format!("oprobe show {} AFTER.oprobe", shell_quote(before)),
    ))
}

/// `oprobe show --list`.
pub(crate) fn list_runs() -> NextStep {
    NextStep::new("list stored runs", "oprobe show --list")
}

/// `oprobe prove RUN`: every change the run's findings name, one after another.
pub(crate) fn prove(run: &str) -> NextStep {
    NextStep::new(
        "try each remedy, keep what helps and prove the whole operator",
        format!("oprobe prove {}", shell_quote(run)),
    )
}

/// The steps after a finished run, or a trace (its workload on a test bucket): the proof of its operator (`oprobe prove RUN`) when a
/// finding has a remedy to prove, the profile by stage, the details.
pub(crate) fn after_run(report: &crate::model::Report) -> Vec<NextStep> {
    let id = report.show_ref();
    let mut v = Vec::new();
    if report.is_trace() {
        // Nothing is proved on a trace: its workload first, on an operator for tests.
        v.push(crate::model::trace_file::next_step(report));
    } else if !crate::analysis::findings::proof_candidates(&report.findings).is_empty() {
        v.push(prove(id));
    }
    v.push(by_stage(id));
    v.push(show(id));
    v
}
