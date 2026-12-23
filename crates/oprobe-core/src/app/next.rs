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

/// The steps after a finished run: the first provable finding's next command (a lead last) (`oprobe prove RUN CODE`),
/// the profile by stage, the details.
pub(crate) fn after_run(report: &crate::model::Report) -> Vec<NextStep> {
    let id = report.show_ref();
    let mut v = Vec::new();
    if let Some(f) = crate::analysis::findings::proof_candidates(&report.findings).first()
        && let Some(next) = &f.remedy.next
    {
        v.push(NextStep::new(
            format!("prove the {} remedy with an A/B test", f.code),
            next.clone(),
        ));
    }
    v.push(by_stage(id));
    v.push(show(id));
    v
}
