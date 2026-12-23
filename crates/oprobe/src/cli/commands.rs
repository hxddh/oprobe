//! The commands: clap arguments in, [`crate::app::App`] calls, typed results out. Everything
//! here is presentation (what goes to stdout and stderr, Ctrl-C); the work is in the service
//! layer.

use anyhow::Result;

use super::args::*;
use super::install_ctrl_c;
use crate::app::prove::ProveOutcome;
use crate::app::{Cancel, Ctx, RunOutcome, RunRef, RunRequest, input as i};
use crate::errors::exit;
use crate::report::style::dim;

/// A cancel token that the first Ctrl-C (or SIGTERM, SIGHUP) trips (the second exits).
fn ctrl_c() -> Cancel {
    let cancel = Cancel::new();
    install_ctrl_c(cancel.clone());
    cancel
}

fn safety(a: &SafetyArgs) -> i::Safety {
    i::Safety {
        dry_run: a.dry_run,
        read_only: a.read_only,
        max_requests: a.max_requests,
        max_bytes: a.max_bytes.clone(),
        max_duration: a.max_duration.clone(),
        idempotency_key: None,
    }
}

/// `oprobe run OPERATOR…` (and `oprobe demo`): the operators one after another on the same
/// workload.
pub async fn run(operators: Vec<String>, f: RunFlags, ctx: &Ctx) -> Result<u8> {
    if f.prove && operators.len() > 1 {
        return Err(crate::errors::OprobeError::new(
            crate::errors::ErrorCode::UsageInvalidArgument,
            "--prove changes one run's operator, and this command runs several",
        )
        .with_hint(
            "give one OPERATOR, or run them all and then `oprobe prove RUN` the one to change",
        )
        .into());
    }
    let w = &f.workload;
    let req = RunRequest {
        operators,
        workload: i::WorkloadInput {
            preset: w.preset.clone(),
            concurrency: w.concurrency,
            seed: w.seed,
            duration: w.duration.clone(),
            warmup: None,
            rate: w.rate,
            existing: w.existing.clone(),
            replay: w.replay.clone(),
            objects: w.objects,
            object_size: w.object_size.clone(),
            ..Default::default()
        },
        set: f.set,
        safety: safety(&f.safety),
        ..Default::default()
    };
    // One Ctrl-C handler for the run and the proof after it.
    let cancel = ctrl_c();
    match ctx.app().run(req, ctx.out.clone(), cancel.clone()).await? {
        RunOutcome::Plan(p) => ctx.out.finish(p.as_ref()),
        RunOutcome::Run(mut r) => {
            if f.detail {
                r.runs.iter_mut().for_each(|o| o.with_detail());
            }
            // An interrupted run is not proved.
            let provable = r.provable().filter(|_| !cancel.is_cancelled());
            if f.prove && provable.is_none() && r.error.is_none() {
                ctx.out
                    .warn("nothing to prove: the run found no remedy that an A/B test can prove");
            }
            // In JSON, one document: the proof goes beside the runs.
            if ctx.out.format.is_machine() {
                if let (true, Some((run, finding))) = (f.prove, provable) {
                    let scheme = r
                        .runs
                        .first()
                        .and_then(|o| {
                            crate::config::TargetSpec::from_url(&o.report.spec.profile.operator.url)
                                .ok()
                        })
                        .map_or_else(|| "s3".to_owned(), |t| t.scheme);
                    let proved = prove_after(run, finding, &f.safety, ctx, cancel).await;
                    beside_runs(&mut r, proved, &scheme);
                }
                return ctx.out.finish(r.as_ref());
            }
            // In a terminal, the run's profile first, then the proof as it runs.
            let code = ctx.out.finish(r.as_ref())?;
            // A spent budget: the runs it let finish are on stdout, the error on stderr.
            if let Some(e) = &r.error {
                ctx.out.error(e);
            }
            let Some((run, finding)) = provable else {
                return Ok(code);
            };
            if !f.prove && !(!ctx.out.non_interactive && !ctx.out.quiet && ask_prove()) {
                return Ok(code);
            }
            match prove_after(run, finding, &f.safety, ctx, cancel).await? {
                ProveOutcome::Proved(p) => ctx.out.finish(p.as_ref()),
                ProveOutcome::Plan(p) => ctx.out.finish(p.as_ref()),
            }
        }
    }
}

/// `run --prove -o json`: the proof goes beside the runs, and so does its error. The runs
/// stand, and the document exits with the error's class (11.1 printed the error alone, and
/// the runs' JSON was lost).
fn beside_runs(r: &mut crate::app::RunSet, proved: Result<ProveOutcome>, scheme: &str) {
    match proved {
        Ok(ProveOutcome::Proved(p)) => r.prove = Some(p),
        Ok(ProveOutcome::Plan(_)) => {}
        Err(e) => r.error = Some(crate::errors::classify(&e, scheme)),
    }
}

/// "prove it now? [Y/n]" on stderr, read from the terminal: yes unless the answer is no.
fn ask_prove() -> bool {
    use std::io::Write;
    let mut e = std::io::stderr();
    let _ = write!(e, "prove it now? [Y/n] ");
    let _ = e.flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    !matches!(line.trim().to_ascii_lowercase().as_str(), "n" | "no")
}

/// `run --prove`: prove `finding`'s remedy on run `run` with the defaults of `oprobe prove`
/// and the run's safety rails (its wall-time budget was the run's).
async fn prove_after(
    run: String,
    finding: String,
    s: &SafetyArgs,
    ctx: &Ctx,
    cancel: Cancel,
) -> Result<ProveOutcome> {
    use crate::app::prove::ProveRequest;
    let req = ProveRequest {
        run,
        finding: Some(finding),
        with: Vec::new(),
        objective: None,
        max_throttle_ratio: None,
        budget: None,
        trial_duration: None,
        pairs: crate::config::prove_defaults::MAX_PAIRS,
        save: None,
        safety: i::Safety {
            dry_run: false,
            read_only: s.read_only,
            max_requests: s.max_requests,
            max_bytes: s.max_bytes.clone(),
            max_duration: None,
            idempotency_key: None,
        },
    };
    ctx.app().prove(req, ctx.out.clone(), cancel).await
}

/// `oprobe show`: a run, the history (`--list`) or removal (`--rm`).
pub fn show(a: ShowArgs, ctx: &Ctx) -> Result<u8> {
    let app = ctx.app();
    if a.list {
        let list = if a.all { app.list_all()? } else { app.list()? };
        return ctx.out.finish(&list.truncate(a.limit));
    }
    if !a.rm.is_empty() {
        let refs: Vec<RunRef> = a.rm.into_iter().map(RunRef).collect();
        return ctx.out.finish(&app.rm(&refs)?);
    }
    let by = a.by.map(|b| match b {
        ByArg::Stage => crate::analysis::slice::By::Stage,
        ByArg::Api => crate::analysis::slice::By::Api,
        ByArg::Conn => crate::analysis::slice::By::Conn,
        ByArg::Label => crate::analysis::slice::By::Label,
    });
    let secs = |v: &Option<String>| -> Result<Option<f64>> {
        Ok(match v {
            Some(s) => Some(crate::input::duration(s)?.as_secs_f64()),
            None => None,
        })
    };
    let (since, until) = (secs(&a.since)?, secs(&a.until)?);
    if a.runs.len() >= 2 {
        if by.is_some() || since.is_some() || until.is_some() {
            return Err(crate::errors::OprobeError::new(
                crate::errors::ErrorCode::UsageInvalidArgument,
                "--by and --since/--until apply to a single run, not a comparison",
            )
            .with_hint("inspect one run at a time, e.g. `oprobe show RUN --by stage`")
            .into());
        }
        let refs: Vec<RunRef> = a.runs.into_iter().map(RunRef).collect();
        let cmp = app.compare(&refs, a.detail)?;
        return ctx.out.finish(&cmp);
    }
    let r = RunRef(a.runs.into_iter().next().unwrap_or_else(|| "last".into()));
    // A prove id (`show --list` lists them): its stored result, as `prove` printed it.
    if let Some(p) = app.show_prove(&r)? {
        if by.is_some() || since.is_some() || until.is_some() || a.detail {
            return Err(crate::errors::OprobeError::new(
                crate::errors::ErrorCode::UsageInvalidArgument,
                "--by, --since/--until and --detail apply to a run, not a prove result",
            )
            .with_hint("inspect one of the prove's trial runs with `oprobe show --list --all`")
            .into());
        }
        return ctx.out.finish(&p);
    }
    let p = app
        .show(r)?
        .with_range(since, until)?
        .with_detail(a.detail)
        .with_by(by)?;
    ctx.out.finish(&p)
}

/// `oprobe prove`.
pub async fn prove(a: ProveArgs, ctx: &Ctx) -> Result<u8> {
    use crate::app::prove::{ProveObjective, ProveRequest};
    let req = ProveRequest {
        run: a.run,
        finding: a.finding,
        with: a.with,
        objective: a.objective.map(|o| match o {
            ObjectiveArg::Goodput => ProveObjective::Goodput,
            ObjectiveArg::P99 => ProveObjective::P99,
        }),
        max_throttle_ratio: a
            .max_throttle
            .as_deref()
            .map(|v| crate::input::share("--max-throttle", v))
            .transpose()?,
        // One wall-time budget: `--max-duration` bounds the whole proof.
        budget: a.safety.max_duration.clone(),
        trial_duration: a.trial,
        pairs: a.pairs.unwrap_or(crate::config::prove_defaults::MAX_PAIRS),
        save: a.save,
        safety: i::Safety {
            dry_run: a.safety.dry_run,
            read_only: a.safety.read_only,
            max_requests: a.safety.max_requests,
            max_bytes: a.safety.max_bytes.clone(),
            max_duration: None,
            idempotency_key: None,
        },
    };
    match ctx.app().prove(req, ctx.out.clone(), ctrl_c()).await? {
        ProveOutcome::Plan(p) => ctx.out.finish(p.as_ref()),
        ProveOutcome::Proved(mut p) => {
            p.detail = a.detail;
            ctx.out.finish(p.as_ref())
        }
    }
}

/// `oprobe lab`: serve until Ctrl-C.
pub async fn lab(a: LabArgs, ctx: &Ctx) -> Result<u8> {
    let lab = ctx
        .app()
        .lab(i::LabRequest {
            bind: a.bind,
            scenario: a.scenario,
            allow_remote: a.allow_remote,
            max_store_size: a.max_store_size,
            ..Default::default()
        })
        .await?;
    ctx.out.finish(&crate::app::LabOutput::of(&lab))?;
    tokio::signal::ctrl_c().await?;
    ctx.out.info(format!(
        "{} served {} requests",
        dim("lab stopped:"),
        lab.requests_served()
    ));
    Ok(exit::OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::{ErrorCode, OprobeError};
    use crate::output::CommandOutput;

    /// 11.1 review: a proof that fails after `run -o json --prove` keeps the runs' document,
    /// with the proof's error in it, and exits with that error's class.
    #[test]
    fn a_failed_proof_keeps_the_runs_document() {
        let mut r = crate::app::RunSet {
            runs: Vec::new(),
            comparison: None,
            error: None,
            prove: None,
        };
        let e: anyhow::Error = OprobeError::new(ErrorCode::AuthDenied, "access denied").into();
        beside_runs(&mut r, Err(e), "s3");
        let body = r.error.as_ref().unwrap();
        assert_eq!(body.code, ErrorCode::AuthDenied);
        assert_eq!(r.exit_code(), ErrorCode::AuthDenied.exit_code());
        let v = serde_json::to_value(&r).unwrap();
        assert!(v["runs"].is_array(), "{v}");
        assert_eq!(v["error"]["code"], "auth.denied", "{v}");
    }
}
