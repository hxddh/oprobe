//! Step 5 of a prove: the result, stored with its trials, and `--save`.

use super::*;

/// `oprobe run` of the run's workload (its preset, `-c`, `-d`, `--existing`, …) on the operator
/// with `sets` applied: the command that profiles the proven operator as the run did.
pub(super) fn profile_command(spec: &crate::model::RunSpec, sets: &[(String, String)]) -> String {
    // The run's own command, then the change as `--set` pairs (the last value of a path wins;
    // a secret value given as an environment variable of its name, as `next` always did).
    let mut args = spec.args();
    for (k, v) in sets {
        let e = crate::operator::redacted_edit(k, v);
        let e = match e.split_once('=') {
            Some((k, crate::model::spec::REDACTED)) => {
                let var = k.rsplit('.').next().unwrap_or(k).to_ascii_uppercase();
                format!("{k}=${{{var}}}")
            }
            _ => e,
        };
        args.push("--set".into());
        args.push(e);
    }
    crate::model::spec::command_line(&args)
}

/// What steps 2 to 4 of a prove measured and decided.
pub(super) struct Measured {
    pub(super) finding: Option<String>,
    pub(super) stages: Vec<StageDelta>,
    pub(super) sets: Vec<(String, String)>,
    pub(super) sizing: Option<Sizing>,
    pub(super) obj: ProveObjective,
    pub(super) decided: Decided,
    pub(super) pairs: u64,
    pub(super) max_pairs: usize,
    pub(super) max_throttle: f64,
    pub(super) trials: Vec<ProveTrial>,
    pub(super) budget_exceeded: bool,
    pub(super) notes: Vec<String>,
    /// The measurement window of one trial.
    pub(super) trial_window: Duration,
}

/// Step 5 of a prove: the result, stored as `<id>.prove.json` (its trials then belong to it,
/// and `orphans` is disarmed), then the operator saved when `--save` asked and the verdict is
/// `improved`.
pub(super) fn save_step(
    ctx: &Ctx,
    run: &Run,
    req: &ProveRequest,
    prove_id: &str,
    m: Measured,
    walked: Walked,
    orphans: &mut OrphanTrials,
) -> Result<ProveOutput> {
    let Measured {
        finding,
        stages,
        sets,
        sizing,
        obj,
        decided:
            Decided {
                verdict,
                delta,
                floor,
                secondary,
                futile,
            },
        pairs,
        max_pairs,
        max_throttle,
        trials,
        budget_exceeded,
        mut notes,
        trial_window,
    } = m;
    if pairs > 0
        && let Some(why) = run.report.replay.as_ref().and_then(|c| c.elsewhere())
    {
        notes.insert(0, format!("{ELSEWHERE}{why}"));
    }
    let base_spec: &OperatorSpec = &run.report.spec.profile.operator;
    // What the result shows and stores: the operator as its file gives it (a relative
    // `http.ca_cert` stays relative, not this machine's absolute path).
    let shown_base = base_spec.as_given(&run.report.spec.operator_ref);
    // The run's other provable findings, for the next step after an unproven change (W1).
    let others = crate::analysis::findings::proof_candidates(&run.report.findings)
        .into_iter()
        .filter(|f| Some(&f.code) != finding.as_ref())
        // A proof of the whole operator has tried them.
        .filter(|f| !walked.steps.iter().any(|s| s.finding == f.code))
        .filter_map(|f| Some((f.code.to_string(), f.remedy.next.clone()?)))
        .collect();
    let mut changed = shown_base.clone();
    changed
        .apply_edits(&sets)
        .context("apply the proven change")?;
    if verdict.proven() {
        notes.extend(costs(base_spec, &changed, &secondary));
    }
    let mut diff = crate::operator::diff::diff(&shown_base, &changed);
    // Its application records traces: the pasted layers keep telling them.
    if run.report.spec.profile.workload.replay.is_some() {
        diff = diff.traced();
    }
    let minor = run.report.run.app_opendal.clone();
    if verdict.proven()
        && let Some(v) = minor
            .as_deref()
            .filter(|v| crate::operator::diff::before_0_60(v))
    {
        notes.extend(older_opendal(v, base_spec, &changed));
    }
    let diff = diff.for_opendal(minor);
    let r = &run.report;
    let environment = if r.spec.operator_ref.starts_with("lab://") {
        format!("{} (local lab)", r.spec.operator_ref)
    } else {
        match &r.target.endpoint {
            Some(e) => format!("{} at {e}", r.target.display),
            None => r.target.display.clone(),
        }
    };
    let raw_edits: Vec<String> = sets.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let save_now = req
        .save
        .as_ref()
        .filter(|_| verdict == ProveVerdict::Improved);
    if let Some(dest) = &req.save
        && save_now.is_none()
    {
        let v_label = verdict.label();
        notes.push(format!(
            "--save `{dest}` skipped: verdict is {v_label}, not improved"
        ));
    }
    let mut longer_trials = None;
    if verdict == ProveVerdict::Inconclusive && pairs > 0 && !budget_exceeded {
        let (note, longer) = inconclusive_takeaway(
            &delta,
            pairs,
            max_pairs as u64,
            trial_window,
            run.report.spec.profile.workload.duration.get(),
            run.report.spec.profile.workload.replay.is_some(),
            futile,
        );
        notes.push(note);
        longer_trials = longer.map(|t| {
            format!(
                "{} --trial {}",
                prove_command(req, run),
                crate::util::HumanDuration(t)
            )
        });
    }
    let run_command = Some(profile_command(&r.spec, &sets));
    let mut out = ProveOutput {
        detail: false,
        schema: PROVE_SCHEMA.to_owned(),
        prove_id: prove_id.to_owned(),
        run_id: run.id().to_owned(),
        operator_ref: r.spec.operator_ref.clone(),
        operator: changed.redacted(),
        environment,
        finding,
        // Secret option values are redacted (the result is printed and stored).
        change: sets
            .iter()
            .map(|(k, v)| crate::operator::redacted_edit(k, v))
            .collect(),
        sizing,
        objective: obj,
        verdict,
        objective_delta: delta,
        noise_floor_ratio: floor,
        pairs_count: pairs,
        pairs_max_count: max_pairs as u64,
        max_throttle_ratio: max_throttle,
        secondary,
        trials,
        stages,
        steps: walked.steps,
        proof_step: walked.proof_step,
        interrupted: walked.interrupted,
        diff,
        budget_exceeded,
        saved_to: None,
        run_command,
        notes: Vec::new(),
        lead: String::new(),
        settings: Vec::new(),
        others,
        longer_trials,
    };
    for note in notes {
        out.add_note(note);
    }
    out.settings = Setting::of(&out.change);
    out.lead = out.lead_sentence();
    // The proof first: a `--save` that fails after it must not lose it.
    // `replace`: this prove's own result, stored before; a new one never replaces another's.
    let store_prove = |out: &ProveOutput, replace: bool| -> Result<bool> {
        let v = serde_json::to_value(out)?;
        let stored = if replace {
            ctx.store().replace_prove(prove_id, &v)
        } else {
            ctx.store().save_prove(prove_id, &v)
        };
        match stored {
            Ok(_) => Ok(true),
            Err(e) => {
                ctx.out.warn(format!("cannot save the prove result: {e:#}"));
                Ok(false)
            }
        }
    };
    // Once stored, its trials belong to the prove (`show --rm PROVE` removes them).
    let stored = store_prove(&out, false)?;
    if stored {
        orphans.armed = false;
    }
    if let Some(dest) = save_now {
        if let Err(e) = save_proven(ctx, run, &mut out, dest, &raw_edits) {
            ctx.out.warn(format!("--save `{dest}` failed: {e:#}"));
            out.add_note(format!("--save `{dest}` failed: {e:#}; the proof is kept"));
        }
        // Stored now, if not before: the trials belong to it.
        if store_prove(&out, stored)? {
            orphans.armed = false;
        }
    }
    Ok(out)
}

/// Write the proven change of `out` (`edits`, its secret values whole when they are known) to
/// `dest`, on the operator of `run`, and say in `out` where it went and what to run next.
fn save_proven(
    ctx: &Ctx,
    run: &Run,
    out: &mut ProveOutput,
    dest: &str,
    edits: &[String],
) -> Result<()> {
    let spec = &run.report.spec;
    let saved = ctx
        .app()
        .save_operator(dest, &spec.profile.operator, &spec.operator_ref, edits)?;
    if !saved.also.is_empty() {
        let also: Vec<String> = saved
            .also
            .iter()
            .map(|(k, v)| crate::operator::redacted_edit(k, v))
            .collect();
        let note = format!(
            "`{}` also got what the tested operator had and it had not: {}",
            saved.to,
            also.join(" ")
        );
        out.add_note(note.clone());
        ctx.out.warn(note);
    }
    // The next run is of the saved operator itself, not of the change as `--set` pairs (9.7:
    // `next` still said `--set`).
    if let Some(op) = saved.operator_ref.clone() {
        let mut spec = spec.clone();
        spec.operator_ref = op;
        // The saved operator is what runs: only what it does not say is repeated (9.8: the
        // change came again as `--set` pairs after the file holding it).
        spec.profile.operator = saved.operator.clone();
        out.run_command = Some(crate::model::spec::command_line(
            &spec.args_on(&saved.operator),
        ));
    }
    if let Err(e) = ctx.app().record_saved(run.id(), &saved) {
        ctx.out.warn(format!("cannot record the save: {e:#}"));
    }
    out.saved_to = Some(saved.to);
    Ok(())
}

/// `prove PROVE_ID --save DEST`: the stored proof's change saved as the proof itself would have
/// saved it, no trial run again (18.4: the `save:` line repeated the whole proof).
pub(super) fn save_stored(
    ctx: &Ctx,
    mut out: ProveOutput,
    dest: &str,
    req: &ProveRequest,
) -> Result<ProveOutcome> {
    let id = out.prove_id.clone();
    if req.finding.is_some() || !req.with.is_empty() || req.safety.dry_run {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("saving prove {id} takes its own change and runs no trial"),
        )
        .with_hint(format!(
            "pass only `oprobe prove {id} --save FILE|OPERATOR`"
        ))
        .into());
    }
    if out.verdict != ProveVerdict::Improved {
        let verdict = out.verdict.label();
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("prove {id} is {verdict}, not improved: nothing to save"),
        )
        .with_hint(format!("see what it says with `oprobe show {id}`"))
        .into());
    }
    if out.has_secret() {
        return Err(OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("prove {id} changed a secret value, which its stored result does not hold"),
        )
        .with_hint("prove the change again with --save")
        .into());
    }
    let run = ctx.store().load(&out.run_id)?;
    let edits = out.change.clone();
    save_proven(ctx, &run, &mut out, dest, &edits)?;
    if ctx.store().holds_prove(&id) {
        ctx.store()
            .replace_prove(&id, &serde_json::to_value(&out)?)?;
    }
    Ok(ProveOutcome::Proved(Box::new(out)))
}
