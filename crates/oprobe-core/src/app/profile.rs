//! Profile assembly: the `OPERATOR` argument, `[defaults]`, the workload flags and `--set`
//! pairs into one validated [`Profile`] (shared by every command and front end).

use anyhow::Result;

use super::Ctx;
use super::input::*;
use crate::config::{DatasetSpec, Profile};
use crate::errors::{ErrorCode, OprobeError};

use crate::operator::resolve::OperatorSource;
use crate::util::HumanDuration;

/// Trace rows kept per run: `$OPROBE_MAX_REQUESTS` > `[defaults] max_requests` > built-in.
pub(crate) fn trace_max_requests(ctx: &Ctx) -> usize {
    std::env::var("OPROBE_MAX_REQUESTS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .or_else(|| ctx.config().ok().and_then(|c| c.defaults.max_requests))
        .unwrap_or(crate::trace::DEFAULT_MAX_REQUESTS)
}

/// Apply `[defaults]` for workload values not given on the command line.
fn apply_defaults(w: &mut WorkloadInput, d: &crate::store::Defaults) {
    if w.preset.is_none() {
        w.preset = d.preset.clone();
    }
    if w.duration.is_none() {
        w.duration = d.duration.clone();
    }
    if w.concurrency.is_none() {
        w.concurrency = d.concurrency;
    }
}

/// Apply the workload flags that were given to `p` (unset flags leave `p` alone). Not
/// validated.
pub(crate) fn apply_workload(p: &mut Profile, w: &WorkloadInput) -> Result<()> {
    if let Some(c) = w.concurrency {
        if c == 0 {
            return Err(crate::input::invalid("-c/--concurrency must be at least 1").into());
        }
        p.workload.concurrency = c;
    }
    if let Some(s) = w.seed {
        p.workload.seed = s;
    }
    let wl = &mut p.workload;
    if let Some(pr) = &w.preset {
        wl.preset = crate::input::preset(pr)?;
        wl.mix.clear();
        wl.dataset = None;
    }
    if let Some(d) = &w.duration {
        wl.duration = HumanDuration(crate::input::positive_duration(d)?);
    }
    if let Some(d) = &w.warmup {
        wl.warmup = HumanDuration(crate::input::duration(d)?);
    }
    if w.max_ops.is_some() {
        wl.max_ops = w.max_ops;
    }
    if let Some(r) = w.rate {
        wl.rate = Some(crate::input::positive("--rate", &r.to_string())?);
    }
    if let Some(a) = &w.access {
        wl.access = crate::input::access(a)?;
    }
    if let Some(a) = &w.arrivals {
        wl.arrivals = a.parse()?;
    }
    if let Some(sh) = &w.shape {
        wl.shape = Some(sh.parse()?);
    }
    if w.existing.is_some() || w.objects.is_some() || w.object_size.is_some() || w.persist_dataset {
        let mut ds: DatasetSpec = wl.effective_dataset();
        if let Some(e) = &w.existing {
            ds.existing_prefix = Some(e.clone());
        }
        if let Some(n) = w.objects {
            ds.objects = n;
        }
        if let Some(n) = w.objects
            && n == 0
        {
            return Err(crate::input::invalid("--objects must be at least 1").into());
        }
        if let Some(s) = &w.object_size {
            if crate::config::SizeDist::is_dist(s) {
                let dist: crate::config::SizeDist = s.parse()?;
                ds.object_size = crate::util::ByteSize(dist.nominal());
                ds.size_dist = Some(dist);
            } else {
                ds.object_size = crate::input::nonzero_size(s)?;
                ds.size_dist = None;
            }
        }
        if w.persist_dataset {
            ds.persist = true;
        }
        wl.dataset = Some(ds);
    }
    if w.no_verify {
        wl.verify = false;
    }
    if w.keep_data {
        wl.cleanup = false;
    }
    Ok(())
}

/// The workload settings given by a flag in `w`, as `p` has them: `(key, value)`.
fn flag_values(p: &Profile, w: &WorkloadInput) -> Vec<(&'static str, String)> {
    let wl = &p.workload;
    let ds = wl.effective_dataset();
    let given = [
        ("preset", w.preset.is_some(), format!("{:?}", wl.preset)),
        (
            "concurrency",
            w.concurrency.is_some(),
            wl.concurrency.to_string(),
        ),
        ("seed", w.seed.is_some(), wl.seed.to_string()),
        ("duration", w.duration.is_some(), wl.duration.to_string()),
        ("warmup", w.warmup.is_some(), wl.warmup.to_string()),
        ("max_ops", w.max_ops.is_some(), format!("{:?}", wl.max_ops)),
        ("rate", w.rate.is_some(), format!("{:?}", wl.rate)),
        (
            "existing",
            w.existing.is_some(),
            format!("{:?}", ds.existing_prefix),
        ),
        ("objects", w.objects.is_some(), ds.objects.to_string()),
        (
            "object_size",
            w.object_size.is_some(),
            format!(
                "{:?}",
                (
                    ds.object_size.0,
                    ds.size_dist.as_ref().map(|d| d.to_string())
                )
            ),
        ),
        ("access", w.access.is_some(), wl.access.to_string()),
    ];
    given
        .into_iter()
        .filter(|(_, g, _)| *g)
        .map(|(k, _, v)| (k, v))
        .collect()
}

/// The profile `oprobe run` measures: the operator (a URL, an `op.toml` file or a configured
/// name), `[defaults]`, the workload flags, then the `--set` pairs. Returns where the operator
/// came from.
pub(crate) fn run_profile(ctx: &Ctx, a: &ProfileRequest) -> Result<(Profile, OperatorSource)> {
    let cfg = ctx.config()?;
    let (operator, source) = crate::operator::resolve::resolve(&a.operator, &cfg)?;
    let mut p = Profile::from_operator(operator);
    let mut w = a.workload.clone();
    apply_defaults(&mut w, &cfg.defaults);
    apply_workload(&mut p, &w)?;
    if a.label.is_some() {
        p.name = a.label.clone();
    }
    let sets = crate::model::Overrides::parse(&a.set)?;
    let mut label = p.name.clone();
    let flagged = flag_values(&p, &a.workload);
    sets.apply(&mut p, &mut label)?;
    // N2: a flag and a `--set` of the same setting that disagree are refused (9.3.3 ran
    // `-c 4 --set concurrency=8` with 8, saying nothing).
    for (key, before) in &flagged {
        if sets.workload.contains_key(*key)
            && let Some((_, after)) = flag_values(&p, &a.workload)
                .into_iter()
                .find(|(k, _)| k == key)
            && &after != before
        {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!("`--set {key}` ({after}) disagrees with its flag ({before})"),
            )
            .with_hint(format!("give {key} once: the flag or `--set {key}=…`"))
            .into());
        }
    }
    p.name = label;
    if let Some(file) = &w.replay {
        let given = |k: &str| sets.workload.contains_key(k);
        if let Some(k) = [
            ("rate", w.rate.is_some()),
            ("arrivals", w.arrivals.is_some()),
            ("shape", w.shape.is_some()),
            ("access", w.access.is_some()),
            ("objects", w.objects.is_some()),
            ("object_size", w.object_size.is_some()),
            ("existing", w.existing.is_some()),
            ("mix", false),
            ("preset", false),
        ]
        .into_iter()
        .find_map(|(k, flag)| (flag || given(k)).then_some(k))
        {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!("`{k}` cannot be set with --replay: the file says what runs, when and on which sizes"),
            )
            .with_hint("drop it; -c, -d and warmup still apply")
            .into());
        }
        let duration =
            (a.workload.duration.is_some() || given("duration")).then(|| p.workload.duration.get());
        let concurrency = a.workload.concurrency.is_some() || given("concurrency");
        let from_url = matches!(source, OperatorSource::Url(_));
        let layers: Vec<(String, String)> = sets.operator.clone().into_iter().collect();
        crate::replay::apply(&mut p, file, duration, concurrency, from_url, &layers)?;
    }
    // A warm-up nobody set takes at most half the window (N1): 9.3.3 warmed up its 2 s before
    // a `-d 1s` window, and such a run could not be proved.
    if w.warmup.is_none() && !sets.workload.contains_key("warmup") {
        let half = p.workload.duration.0 / 2;
        if p.workload.warmup.0 > half {
            p.workload.warmup = crate::util::HumanDuration(half);
        }
    }
    // A layer that acts only after a warm-up is measured after it, whatever warm-up was asked
    // for: 9.9 measured a proven `op.toml` with `tail_cut` before the layer cut anything (V1).
    if let Some(need) = p.operator.layer_warmup()
        && p.workload.warmup.0 < need
    {
        p.workload.warmup = crate::util::HumanDuration(need);
    }
    p.validate()?;
    Ok((p, source))
}

/// The profile replaying `spec` (a stored run's): its operator with the redacted secrets
/// resolved again from the operator reference (configured operator or URL), credentials
/// coming from the environment as for any run.
pub(crate) fn spec_profile(ctx: &Ctx, spec: crate::model::RunSpec) -> Result<Profile> {
    use crate::model::spec::REDACTED;
    let mut p = spec.resolved_profile();
    // Secrets were redacted: take them from where the operator came from when that still
    // resolves (a configured operator, an operator file), else drop them (the environment's
    // credentials apply).
    let known = crate::operator::resolve::replayed_operator(
        &spec.operator_ref,
        &spec.profile.operator,
        &*ctx.config()?,
    )?
    .map(|o| o.options);
    p.operator.options = p
        .operator
        .options
        .into_iter()
        .filter_map(|(k, v)| {
            if v == REDACTED {
                known
                    .as_ref()
                    .and_then(|o| o.get(&k).cloned())
                    .map(|v| (k, v))
            } else {
                Some((k, v))
            }
        })
        .collect();
    crate::replay::load(&mut p)?;
    Ok(p)
}
