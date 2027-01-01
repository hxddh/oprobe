//! Did production get better? Two traces of the same application, one saved before a change was
//! deployed and one after, give an answer: improved, unchanged, worse, or not comparable (13.0).
//!
//! It is an observation, not a proof: nothing was randomized, and whatever else changed between
//! the two traces is in it. So it asks for more than a prove does before it says anything:
//!
//! - like with like: operations are compared by kind (verb and size), and both traces are
//!   weighted to one common mix, so a shift from small reads to large ones is no slowdown;
//! - an interval from how much each trace varied within itself, resampling blocks of time (an
//!   operation is no independent sample of its neighbours);
//! - a change of at least [`MIN_CHANGE`];
//! - the units of the application's work, when both traces hold enough ([`crate::trace::label`]):
//!   what somebody waits for, whatever operations a change made of it (15.0: reads sent at once
//!   instead of one after another made every operation slower and the scan 60 % faster);
//! - and none of the reasons that would explain the difference without the change: another
//!   service, a client that stood still, other traffic, a different load.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::stats::{Interval, Rng};
use crate::model::Run;

/// The smallest change of a latency worth a verdict: what two windows of unchanged production
/// can differ by is not in either of them.
pub(crate) const MIN_CHANGE: f64 = 0.10;
/// The change "unchanged" rules out, of p50 and of p99 (a rarer, so a less sure, number): each
/// direction is tested at 95 %, as an equivalence test does.
pub(crate) const RULED_OUT: [f64; 2] = [0.20, 0.30];
/// The half width of a one-sided 95 % bound against that of the interval ([`T_9875`]'s), for
/// any number of blocks (0.68 to 0.71).
const ONE_SIDED: f64 = 0.72;
/// The blocks of time each trace is cut into.
const BLOCKS: usize = 20;
/// The fewest blocks with operations, and the fewest kept operations, a trace needs.
const MIN_BLOCKS: usize = 10;
const MIN_OPS: usize = 200;
/// The fewest units of work for their p99: of fewer, hardly one is beyond it.
const MIN_UNITS_P99: usize = 200;
/// The fewest kept operations of a kind, in each trace, for it to be compared.
const MIN_CLASS_OPS: usize = 20;
/// The least share of either trace's operation time the compared kinds must cover. Of time, not
/// of operations: a change can add quick ones (a chunked read stats the object first), and what
/// is left out must not be able to outweigh what is compared.
const MIN_COVERAGE: f64 = 0.8;
/// How far the loads may differ before a difference in latency can be the load's.
const MAX_LOAD_RATIO: f64 = 1.5;
/// The rise of the failure ratio that is worse whatever the latencies did.
const MAX_ERROR_RISE: f64 = 0.01;
const RESAMPLES: usize = 400;

/// What happened between two production traces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeVerdict {
    /// A latency is lower, and none higher.
    Improved,
    /// Neither latency moved by 10 % or more, and a change of 20 % (p99: 30 %) is ruled out.
    Unchanged,
    /// A latency is higher, or more operations fail.
    Worse,
    /// The two traces cannot answer: `reasons` says why.
    NotComparable,
}

impl ChangeVerdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Improved => "improved",
            Self::Unchanged => "unchanged",
            Self::Worse => "worse",
            Self::NotComparable => "not comparable",
        }
    }
}

/// What two traces are compared by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Compared {
    #[default]
    Operations,
    /// Each call of `oprobe_trace::label`.
    Units,
}

/// Two production traces of one application compared, the earlier one as `before`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProductionChange {
    /// The trace files.
    pub before: String,
    pub after: String,
    pub verdict: ChangeVerdict,
    /// Why the traces are not comparable, or what else to know about the verdict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// What `p50` and `p99` are of: operations, or the units of work the application labels.
    #[serde(default)]
    pub of: Compared,
    /// The change of the p50 at one common mix (of kinds of operations, or of labels), with a 95 % interval: -0.1 is 10 %
    /// lower. Absent when the traces were not measured against each other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50: Option<Interval>,
    /// The change of their p99, as `p50`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99: Option<Interval>,
}

impl ProductionChange {
    /// The verdict in one line, always as an observation.
    pub fn line(&self) -> String {
        let pct = |v: f64| format!("{:+.1} %", v * 100.0);
        let metric = |name: &str, i: &Option<Interval>| {
            i.map(|i| {
                format!(
                    "{name} {} [{}, {}]",
                    pct(i.estimate),
                    pct(i.low),
                    pct(i.high)
                )
            })
        };
        let numbers: Vec<String> = [metric("p50", &self.p50), metric("p99", &self.p99)]
            .into_iter()
            .flatten()
            .collect();
        let what = match self.of {
            Compared::Operations => "production",
            Compared::Units => "production, by unit of work",
        };
        let mut o = format!("{what}: {}", self.verdict.label());
        if !numbers.is_empty() {
            o += &format!(" ({})", numbers.join(", "));
        }
        if !self.reasons.is_empty() {
            o += &format!(": {}", self.reasons.join("; "));
        }
        if self.verdict != ChangeVerdict::NotComparable {
            o += "; observed, not proven: whatever else changed in between is in it";
        }
        o
    }
}

/// One kept operation: its latency, its sampling weight, its block and its kind.
struct Op {
    latency_us: u64,
    weight: f64,
    block: usize,
    class: usize,
}

/// One duration to compare: its kind, when it ended or started, how long it took and how many
/// it stands for.
struct Timed<'a> {
    class: Class<'a>,
    t_us: i64,
    latency_us: u64,
    weight: f64,
}

/// What `r` is compared by.
fn timed(r: &Run, of: Compared) -> Vec<Timed<'_>> {
    match of {
        Compared::Operations => r
            .ops
            .iter()
            .filter(|o| o.ok() && o.t_us() >= 0)
            .map(|o| Timed {
                class: class(o),
                t_us: o.t_us(),
                latency_us: o.latency_us(),
                weight: o.weight(),
            })
            .collect(),
        Compared::Units => r
            .units
            .iter()
            .map(|u| Timed {
                class: (&u.label, 0),
                t_us: u.t_us as i64,
                latency_us: u.latency_us,
                weight: 1.0,
            })
            .collect(),
    }
}

/// Units, when both traces hold them and the storage spends most of its time in them (what is
/// outside a unit would go unseen), however few they are: too few are said to be too few. 18.4
/// compared the operations then, and called queries that took 29 % less time "worse". When
/// labels are there and the operations are compared all the same, why.
fn compared_by(a: &Run, b: &Run) -> (Compared, Option<String>) {
    let held = [a, b].map(|r| !r.units.is_empty());
    if held == [false, false] {
        return (Compared::Operations, None);
    }
    let by_ops = "compared by operation, not by unit of work";
    if let Some(i) = held.iter().position(|h| !h) {
        let name = ["before", "after"][i];
        let why = format!("{by_ops}: the {name} trace holds no labelled unit");
        return (Compared::Operations, Some(why));
    }
    let least = [a, b]
        .map(|r| super::findings::labelled_time_ratio(r).unwrap_or(1.0))
        .into_iter()
        .fold(1.0, f64::min);
    if least >= MIN_COVERAGE {
        return (Compared::Units, None);
    }
    let why = format!(
        "{by_ops}: only {:.0} % of the operation time is inside a label",
        least * 100.0
    );
    (Compared::Operations, Some(why))
}

/// A kind of operation: what it does and the power of four its size is in.
type Class<'a> = (&'a str, u32);

/// `read.full` and `read.range` are one kind, and `write` and `write.multipart`: which of them an
/// operation is can be the very change deployed (`read.chunk` reads a whole object in ranges).
fn class(o: &crate::model::OpRow) -> Class<'_> {
    let verb = o.verb();
    (
        verb.split('.').next().unwrap_or(verb),
        o.bytes().max(1).ilog(4),
    )
}

/// The change from one of `runs` to the other (two traces). The earlier one is `before`; two
/// that overlap (a canary beside the rest) are taken in the order given.
pub(crate) fn between(first: &Run, second: &Run) -> ProductionChange {
    let start = |r: &Run| crate::model::trace_file::parse_rfc3339(&r.report.run.started_at);
    let end = |r: &Run| crate::model::trace_file::parse_rfc3339(&r.report.run.ended_at);
    let swapped = matches!((end(second), start(first)), (Some(e), Some(s)) if e <= s);
    let (a, b) = if swapped {
        (second, first)
    } else {
        (first, second)
    };
    let file = |r: &Run| r.report.show_ref().to_owned();
    let (of, by_ops) = compared_by(a, b);
    let mut out = ProductionChange {
        before: file(a),
        after: file(b),
        verdict: ChangeVerdict::NotComparable,
        reasons: blockers(a, b, of),
        of,
        p50: None,
        p99: None,
    };
    if !out.reasons.is_empty() {
        return out;
    }
    let measured = match compare(a, b, out.of) {
        Ok(m) => m,
        Err(why) => {
            out.reasons.push(why);
            return out;
        }
    };
    (out.p50, out.p99) = (Some(measured.0), measured.1);
    let (verdict, reasons) = judge(
        (measured.0, measured.1),
        load_ratio(a, b, out.of),
        errors_moved(a, b),
        out.of,
    );
    (out.verdict, out.reasons) = (verdict, reasons);
    out.reasons.extend(by_ops);
    out.reasons.extend(measured.2);
    out.reasons.extend(unlinked(a, b));
    out
}

/// What makes the traces two different things, whatever they measured.
fn blockers(a: &Run, b: &Run, of: Compared) -> Vec<String> {
    let mut v = Vec::new();
    let service = |r: &Run| {
        let t = &r.report.target;
        (t.scheme.clone(), t.display.clone(), endpoint(r))
    };
    let (sa, sb) = (service(a), service(b));
    if sa != sb {
        let name = |(_, display, at): &(String, String, Option<String>)| match at {
            Some(at) => format!("{display} at {at}"),
            None if sa.2 != sb.2 => format!("{display} with no custom endpoint recorded"),
            None => display.clone(),
        };
        v.push(format!(
            "the services differ ({} and {})",
            name(&sa),
            name(&sb)
        ));
    }
    for (name, r) in [("before", a), ("after", b)] {
        let s = &r.report.self_stats;
        if s.stalled(r.report.run.window_s) {
            v.push(format!(
                "the client itself stood still for {:.1} s of the {name} trace",
                s.client_stalled_ms / 1000.0
            ));
        }
        let (n, few) = (r.units.len(), MIN_CLASS_OPS);
        if of == Compared::Units {
            if n < few {
                v.push(format!(
                    "the {name} trace holds {n} {} of work, fewer than the {few} a comparison needs: record a longer one",
                    if n == 1 { "unit" } else { "units" }
                ));
            }
        } else if r.ops.iter().filter(|o| o.ok()).count() < MIN_OPS {
            v.push(format!(
                "the {name} trace holds fewer than {MIN_OPS} successful operations"
            ));
        }
    }
    v
}

/// The host and port of the endpoint a trace recorded, unless it is the service's own: the same
/// bucket name on two S3-compatible deployments is two services. Without the protocol: one
/// that moved to TLS is the same.
fn endpoint(r: &Run) -> Option<String> {
    let e = r.report.spec.profile.operator.options.get("endpoint")?;
    let e = crate::util::redact_url(e);
    let host = e.split_once("://").map_or(e.as_str(), |(_, rest)| rest);
    Some(host.trim_end_matches('/').to_ascii_lowercase())
}

/// What the application asked of the service, after over before: operations (or units of work)
/// per second. Units that follow one another start when one ends, so their rate is their speed,
/// not their load: more of them per second is the improvement itself. Their load is how many the
/// application keeps in progress.
fn load_ratio(a: &Run, b: &Run, of: Compared) -> f64 {
    let rate = |r: &Run| {
        let n = match of {
            Compared::Operations => r.report.summary.ops,
            Compared::Units => r.report.units.iter().map(|u| u.units_count).sum(),
        };
        n as f64 / r.report.run.window_s.max(1e-9)
    };
    if of == Compared::Units
        && let (Some(a), Some(b)) = (units_in_progress(a), units_in_progress(b))
    {
        return b / a;
    }
    rate(b) / rate(a).max(1e-9)
}

/// How many units of work a closed loop keeps in progress, itself included; `None` when they
/// come by a clock or from many clients, and when their rows are a sample.
fn units_in_progress(r: &Run) -> Option<f64> {
    let counted: u64 = r.report.units.iter().map(|u| u.units_count).sum();
    let mut spans: Vec<(u64, u64)> = (r.units.iter())
        .filter(|u| !u.inner)
        .map(|u| (u.t_us.saturating_sub(u.latency_us), u.latency_us))
        .collect();
    if counted as f64 > r.units.len() as f64 * 1.01 {
        return None;
    }
    spans.sort_unstable();
    let running = crate::replay::follows(&spans)?;
    let n = running.len().max(1) as f64;
    Some(1.0 + running.iter().map(|(n, _)| *n as f64).sum::<f64>() / n)
}

/// The failure ratios (before, after) when they differ by more than chance explains. Of a trace
/// that did not link its retries, only the failures no retry recovers count.
fn errors_moved(a: &Run, b: &Run) -> Option<(f64, f64)> {
    let of = |r: &Run| {
        let n = r.report.summary.ops.max(1) as f64;
        let failed =
            (r.report.summary.failed_ops).saturating_sub(super::findings::unsettled(&r.report));
        (failed as f64 / n, n)
    };
    let ((pa, na), (pb, nb)) = (of(a), of(b));
    let p = (pa * na + pb * nb) / (na + nb);
    let se = (p * (1.0 - p) * (1.0 / na + 1.0 / nb)).sqrt();
    ((pb - pa).abs() > 3.0 * se).then_some((pa, pb))
}

/// What of the failures the traces cannot tell.
fn unlinked(a: &Run, b: &Run) -> Option<String> {
    let of = |(name, r): (&str, &Run)| {
        let n = super::findings::unsettled(&r.report);
        (n > 0).then(|| format!("{n} attempts of the {name} trace failed, and it"))
    };
    let which: Vec<String> = [("before", a), ("after", b)]
        .into_iter()
        .filter_map(of)
        .collect();
    (!which.is_empty()).then(|| {
        format!(
            "{} does not link its retries, so whether one recovered them is not known: add `.with_notify(handle.retry_notify())` to the RetryLayer",
            which.join("; ")
        )
    })
}

/// The verdict of the two measured changes.
fn judge(
    (p50, p99): (Interval, Option<Interval>),
    load: f64,
    errors: Option<(f64, f64)>,
    of: Compared,
) -> (ChangeVerdict, Vec<String>) {
    use ChangeVerdict::*;
    let failing = errors.map(|(a, b)| {
        // Enough digits to tell the two apart.
        let digits = if (a - b).abs() < 0.001 { 2 } else { 1 };
        format!(
            "{:.digits$} % of the operations fail, {:.digits$} % did",
            b * 100.0,
            a * 100.0
        )
    });
    let rise = errors.map_or(0.0, |(a, b)| b - a);
    if rise >= MAX_ERROR_RISE {
        return (Worse, failing.into_iter().collect());
    }
    let better = |i: Interval| i.high < 0.0 && i.estimate <= -MIN_CHANGE;
    let worse = |i: Interval| i.low > 0.0 && i.estimate >= MIN_CHANGE;
    let same = |(i, out): (Interval, f64)| {
        let at = |v: f64| (1.0 + v).max(1e-9).ln();
        let half = (at(i.high) - at(i.estimate)) * ONE_SIDED;
        i.estimate.abs() < MIN_CHANGE && at(i.estimate).abs() + half < at(out)
    };
    let both = || std::iter::once(p50).chain(p99);
    let verdict = if both().any(worse) {
        Worse
    } else if both().any(better) {
        Improved
    } else if both().zip(RULED_OUT).all(same) {
        // As fast as before, and fewer operations fail.
        if rise <= -MAX_ERROR_RISE {
            Improved
        } else {
            Unchanged
        }
    } else {
        return (
            NotComparable,
            vec!["the traces vary too much within themselves to tell: record longer ones".into()],
        );
    };
    // More load slows a service and less speeds it up: a difference the load alone could make
    // is not the change's. One it works against (faster under more load) stands.
    let (more, less) = (load > MAX_LOAD_RATIO, load < 1.0 / MAX_LOAD_RATIO);
    let explained = match verdict {
        Worse => more,
        Improved => less,
        _ => more || less,
    };
    if explained {
        return (
            NotComparable,
            vec![format!(
                "the load differs ({load:.1}× the {} per second), which can explain what changed: compare traces of similar hours",
                match of {
                    Compared::Operations => "operations",
                    Compared::Units => "units of work",
                }
            )],
        );
    }
    // One latency better does not say the other is not worse (18.1 said "improved" beside a p99
    // whose estimate had risen, without a word).
    let mut why: Vec<String> = failing.into_iter().collect();
    if verdict == Improved {
        for (name, i) in std::iter::once(("p50", p50)).chain(p99.map(|p| ("p99", p))) {
            if i.estimate >= MIN_CHANGE {
                why.push(format!(
                    "{name} is {:+.0} % at its estimate and could be worse (up to {:+.0} %): record longer traces to tell",
                    i.estimate * 100.0,
                    i.high * 100.0
                ));
            }
        }
    }
    (verdict, why)
}

/// The change of p50 and p99 at the traces' common mix, and what was left out of it.
type Measured = (Interval, Option<Interval>, Option<String>);

fn compare(a: &Run, b: &Run, of: Compared) -> Result<Measured, String> {
    let p99_known =
        of == Compared::Operations || [a, b].iter().all(|r| r.units.len() >= MIN_UNITS_P99);
    let windows = [a.report.run.window_s, b.report.run.window_s];
    let runs = [timed(a, of), timed(b, of)];
    let mut classes: std::collections::BTreeMap<Class<'_>, [(usize, f64, f64); 2]> =
        Default::default();
    let (mut totals, mut time) = ([0.0f64; 2], [0.0f64; 2]);
    for (i, r) in runs.iter().enumerate() {
        for o in r {
            let c = &mut classes.entry(o.class).or_default()[i];
            c.0 += 1;
            let spent = o.weight * o.latency_us as f64;
            c.1 += o.weight;
            c.2 += spent;
            totals[i] += o.weight;
            time[i] += spent;
        }
    }
    // The kinds both traces have enough of, and the common mix: each one's mean share.
    let mut mix: Vec<f64> = Vec::new();
    let mut index: std::collections::HashMap<Class<'_>, usize> = Default::default();
    let mut covered = [0.0f64; 2];
    for (k, v) in &classes {
        if v.iter().all(|x| x.0 >= MIN_CLASS_OPS) {
            index.insert(*k, mix.len());
            let share = [v[0].1 / totals[0], v[1].1 / totals[1]];
            for i in 0..2 {
                covered[i] += v[i].2 / time[i].max(1.0);
            }
            mix.push((share[0] + share[1]) / 2.0);
        }
    }
    let least = covered[0].min(covered[1]);
    if mix.is_empty() || least < MIN_COVERAGE {
        let kinds = match of {
            Compared::Operations => {
                "the operation time is of a kind (read, write, stat…, and size)"
            }
            Compared::Units => "the units' time is of a label",
        };
        return Err(format!(
            "the traffic differs: only {:.0} % of {kinds} both traces hold enough of",
            least * 100.0
        ));
    }
    let left_out: Vec<&str> = classes
        .keys()
        .filter(|k| !index.contains_key(*k))
        .map(|k| k.0)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let left_out = (least < 0.99).then(|| {
        format!(
            "compared on {:.0} % of the {} time: some {} are in one trace alone",
            least * 100.0,
            match of {
                Compared::Operations => "operation",
                Compared::Units => "units'",
            },
            left_out.join(" and ")
        )
    });
    let side = |i: usize| {
        let len = (windows[i].max(1e-3) * 1e6 / BLOCKS as f64).max(1.0);
        let mut v: Vec<Op> = runs[i]
            .iter()
            .filter_map(|o| {
                Some(Op {
                    latency_us: o.latency_us.max(1),
                    weight: o.weight,
                    block: ((o.t_us as f64 / len) as usize).min(BLOCKS - 1),
                    class: *index.get(&o.class)?,
                })
            })
            .collect();
        v.sort_unstable_by_key(|o| o.latency_us);
        v
    };
    let (a, b) = (side(0), side(1));
    let filled = |v: &[Op]| {
        let mut seen = [false; BLOCKS];
        v.iter().for_each(|o| seen[o.block] = true);
        (0..BLOCKS).filter(|b| seen[*b]).collect::<Vec<usize>>()
    };
    let (blocks_a, blocks_b) = (filled(&a), filled(&b));
    let fewest = blocks_a.len().min(blocks_b.len());
    if fewest < MIN_BLOCKS {
        return Err(format!(
            "a trace's {} came in a few bursts: record a longer one",
            match of {
                Compared::Operations => "operations",
                Compared::Units => "units of work",
            }
        ));
    }
    let mut times = [1.0f64; BLOCKS];
    let one = |v: &[Op], times: &[f64; BLOCKS]| quantiles(v, times, &mix);
    let (qa, qb) = (one(&a, &times), one(&b, &times));
    let point = [(qb[0] / qa[0]).ln(), (qb[1] / qa[1]).ln()];
    let mut rng = Rng::new(0x0bed_1300);
    let mut spread = [(0.0f64, 0.0f64); 2];
    for _ in 0..RESAMPLES {
        let mut draw = |v: &[Op], blocks: &[usize]| {
            times = [0.0; BLOCKS];
            for _ in 0..blocks.len() {
                times[blocks[rng.index(blocks.len())]] += 1.0;
            }
            one(v, &times)
        };
        let (qa, qb) = (draw(&a, &blocks_a), draw(&b, &blocks_b));
        for i in 0..2 {
            let d = (qb[i] / qa[i]).ln() - point[i];
            spread[i].0 += d;
            spread[i].1 += d * d;
        }
    }
    // Student's t on the blocks of the shorter trace, each metric at 97.5 % (two are read), and
    // the blocks' variance as an estimate of the traces' (`n / (n - 1)`).
    let n = fewest as f64;
    let t = T_9875[(fewest - 1).min(T_9875.len() - 1)];
    let interval = |i: usize| {
        let m = RESAMPLES as f64;
        let var = (spread[i].1 / m - (spread[i].0 / m).powi(2)).max(0.0) * n / (n - 1.0);
        let half = t * var.sqrt();
        Interval {
            estimate: point[i].exp() - 1.0,
            low: (point[i] - half).exp() - 1.0,
            high: (point[i] + half).exp() - 1.0,
        }
    };
    let few = (!p99_known)
        .then(|| format!("the p99 is not compared: it needs {MIN_UNITS_P99} units of work"));
    let notes: Vec<String> = left_out.into_iter().chain(few).collect();
    let notes = (!notes.is_empty()).then(|| notes.join("; "));
    Ok((interval(0), p99_known.then(|| interval(1)), notes))
}

/// Student's t at 0.9875 by degrees of freedom (from 0; up to 9 are never used).
const T_9875: [f64; 20] = [
    f64::INFINITY,
    25.452,
    6.205,
    4.177,
    3.495,
    3.163,
    2.969,
    2.841,
    2.752,
    2.685,
    2.634,
    2.593,
    2.560,
    2.533,
    2.510,
    2.490,
    2.473,
    2.458,
    2.445,
    2.433,
];

/// The p50 and p99 (µs) of `ops` (sorted by latency) with block `i` counted `times[i]` times and
/// each class weighted to its share in `mix`. A class a resample left out has no share in it.
fn quantiles(ops: &[Op], times: &[f64; BLOCKS], mix: &[f64]) -> [f64; 2] {
    let mut class_weight = vec![0.0f64; mix.len()];
    for o in ops {
        class_weight[o.class] += o.weight * times[o.block];
    }
    let scale: Vec<f64> = mix
        .iter()
        .zip(&class_weight)
        .map(|(m, w)| if *w > 0.0 { m / w } else { 0.0 })
        .collect();
    let total: f64 = mix
        .iter()
        .zip(&class_weight)
        .filter(|(_, w)| **w > 0.0)
        .map(|(m, _)| m)
        .sum();
    let mut out = [f64::NAN; 2];
    let mut seen = 0.0;
    for o in ops {
        seen += o.weight * times[o.block] * scale[o.class];
        if out[0].is_nan() && seen >= 0.5 * total {
            out[0] = o.latency_us as f64;
        }
        if seen >= 0.99 * total * (1.0 - 1e-12) {
            out[1] = o.latency_us as f64;
            break;
        }
    }
    // Rounding can leave the last ranks unreached: the slowest operation holds them.
    let last = ops.last().map_or(1.0, |o| o.latency_us as f64);
    out.map(|q| if q.is_nan() { last } else { q })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uniform(r: &mut Rng) -> f64 {
        ((r.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn normal(r: &mut Rng) -> f64 {
        (-2.0 * uniform(r).ln()).sqrt() * (std::f64::consts::TAU * uniform(r)).cos()
    }

    /// A production window: `per_s` operations a second for 10 minutes, small and large reads
    /// (`large` of them), log-normal latencies with a tail, times a service level that wanders
    /// as services do (autocorrelated over about 10 s, ±5 %), all times `factor`.
    #[derive(Clone, Copy)]
    struct Window {
        seed: u64,
        per_s: f64,
        large: f64,
        factor: f64,
        tail_factor: f64,
        started_at: u64,
    }

    const WINDOW: Window = Window {
        seed: 1,
        per_s: 10.0,
        large: 0.2,
        factor: 1.0,
        tail_factor: 1.0,
        started_at: 1_700_000_000,
    };

    impl Window {
        fn run(&self) -> Run {
            let mut r = Rng::new(self.seed);
            let mut run = crate::report::fixture::run();
            let secs = 600;
            let mut level = 0.05 * normal(&mut r);
            let template = crate::analysis::simulate::tests::op(1, 0, 1);
            run.ops.clear();
            for s in 0..secs {
                level = 0.9 * level + 0.05 * (1.0f64 - 0.81).sqrt() * normal(&mut r);
                for _ in 0..self.per_s as usize {
                    let large = uniform(&mut r) < self.large;
                    let mut ms = if large { 80.0 } else { 10.0 } * (0.4 * normal(&mut r)).exp();
                    if uniform(&mut r) < 0.03 {
                        // A tail as services have them: no gap between it and the rest.
                        ms *= 1.0 - 6.0 * self.tail_factor * uniform(&mut r).ln();
                    }
                    let mut o = template.clone();
                    o.op_id = run.ops.len() as u64 + 1;
                    o.t_us = ((f64::from(s) + uniform(&mut r)) * 1e6) as i64;
                    o.latency_us = (ms * self.factor * level.exp() * 1000.0) as u64;
                    o.bytes = if large { 8 << 20 } else { 64 << 10 };
                    o.ok = true;
                    run.ops.push(o);
                }
            }
            let at = |s: u64| {
                crate::util::fmt_rfc3339(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s))
            };
            let rep = &mut run.report;
            rep.run.window_s = f64::from(secs);
            rep.run.started_at = at(self.started_at);
            rep.run.ended_at = at(self.started_at + secs as u64);
            rep.summary.ops = run.ops.len() as u64;
            rep.summary.failed_ops = 0;
            run
        }
    }

    fn after(w: Window) -> Run {
        Window {
            started_at: WINDOW.started_at + 86_400,
            seed: w.seed + 1_000_000,
            ..w
        }
        .run()
    }

    /// The bar of 13.0: over traces whose truth is known, at most 5 % say something false
    /// (a change where there is none, or none or the opposite where there is one).
    #[test]
    fn a_verdict_is_false_at_most_one_time_in_twenty() {
        use ChangeVerdict::*;
        let n = 60u64;
        let small = Window {
            large: 0.0,
            ..WINDOW
        };
        let cases = [
            ("nothing", WINDOW, WINDOW, Unchanged, 0.6),
            // The mix moves from 20 % large reads to 50 %: a raw p50 would be several times
            // higher. Weighting so far from what was recorded costs most of the sample: mostly
            // the answer is that these traces cannot tell, and what counts is that it is not
            // "worse".
            (
                "the mix",
                WINDOW,
                Window {
                    large: 0.5,
                    ..WINDOW
                },
                Unchanged,
                0.2,
            ),
            (
                "25 % faster",
                WINDOW,
                Window {
                    factor: 0.75,
                    ..WINDOW
                },
                Improved,
                0.95,
            ),
            (
                "30 % slower",
                WINDOW,
                Window {
                    factor: 1.3,
                    ..WINDOW
                },
                Worse,
                0.95,
            ),
            // Only the tail: p50 stays (all small reads, whose p99 is in the tail).
            (
                "a third of the tail",
                small,
                Window {
                    tail_factor: 0.33,
                    ..small
                },
                Improved,
                0.9,
            ),
        ];
        let tally = |before: Window, w: Window, truth: ChangeVerdict| {
            let (mut right, mut wrong) = (0u32, 0u32);
            for seed in 0..n {
                let c = between(
                    &Window { seed, ..before }.run(),
                    &after(Window { seed, ..w }),
                );
                match c.verdict {
                    v if v == truth => right += 1,
                    NotComparable => {}
                    _ => wrong += 1,
                }
            }
            (right, wrong)
        };
        let seen: Vec<(&str, (u32, u32), f64)> = std::thread::scope(|s| {
            let jobs: Vec<_> = cases
                .iter()
                .map(|c| (c.0, s.spawn(|| tally(c.1, c.2, c.3)), c.4))
                .collect();
            jobs.into_iter()
                .map(|(what, j, least)| (what, j.join().unwrap(), least))
                .collect()
        });
        for (what, (right, wrong), least) in &seen {
            assert!(
                f64::from(*wrong) <= 0.05 * n as f64,
                "{what} is wrong: {seen:?}"
            );
            assert!(
                f64::from(*right) >= least * n as f64,
                "{what} is not told: {seen:?}"
            );
        }
    }

    #[test]
    fn what_explains_a_difference_without_the_change_is_said_instead() {
        let before = WINDOW.run();
        let why = |r: &Run| {
            let c = between(&before, r);
            assert_eq!(c.verdict, ChangeVerdict::NotComparable, "{}", c.line());
            c.reasons.join("; ")
        };
        let mut other = after(WINDOW);
        other.report.target.display = "s3://another".into();
        assert!(why(&other).contains("the services differ"));
        // The same bucket on two deployments; not one that moved to TLS.
        let at = |e: &str| {
            let mut r = after(WINDOW);
            let options = &mut r.report.spec.profile.operator.options;
            options.insert("endpoint".into(), e.into());
            r
        };
        let here = at("http://minio-a:9000");
        let there = between(&here, &at("http://minio-b:9000"));
        assert_eq!(there.verdict, ChangeVerdict::NotComparable);
        assert!(
            there.line().contains("at minio-a:9000 and "),
            "{}",
            there.line()
        );
        assert!(why(&here).contains("with no custom endpoint recorded"));
        assert!(blockers(&here, &at("https://MinIO-a:9000/"), Compared::Operations).is_empty());
        let mut stalled = after(WINDOW);
        stalled.report.self_stats.client_stalled_ms = 7_000.0;
        assert!(why(&stalled).contains("stood still for 7.0 s of the after trace"));
        let mut few = after(WINDOW);
        few.ops.truncate(100);
        assert!(why(&few).contains("fewer than 200"));
        let mut writes = after(WINDOW);
        for o in &mut writes.ops {
            o.verb = "write".into();
        }
        assert!(why(&writes).contains("the traffic differs: only 0 %"));
        // Slower under three times the load: the load can explain it. Faster under it: it
        // cannot.
        let slow = Window {
            per_s: 30.0,
            factor: 1.5,
            ..WINDOW
        };
        assert!(why(&after(slow)).contains("the load differs (3.0×"));
        let fast = Window {
            per_s: 30.0,
            factor: 0.6,
            ..WINDOW
        };
        assert_eq!(
            between(&before, &after(fast)).verdict,
            ChangeVerdict::Improved
        );
    }

    /// 15.0: the scan sends its reads at once: each operation is slower, and there are fewer
    /// of the kind that waited, but what somebody waits for is faster.
    #[test]
    fn labelled_work_is_compared_by_its_units() {
        let units = |mut r: Run, ms: f64| {
            let mut rng = Rng::new(7);
            let n = r.ops.len() / 8;
            for o in &mut r.ops {
                o.label = Some("scan".into());
            }
            r.units = (0..n)
                .map(|i| crate::trace::UnitRow {
                    slowest_op_us: 0,
                    storage_us: None,
                    retry_us: 0,
                    inner: false,
                    label: "scan".into(),
                    t_us: (i as f64 / n as f64 * 600e6) as u64,
                    latency_us: (ms * (0.1 * normal(&mut rng)).exp() * 1000.0) as u64,
                })
                .collect();
            r.report.units = vec![crate::trace::UnitStats {
                label: "scan".into(),
                units_count: n as u64,
                ..Default::default()
            }];
            r
        };
        let slower_ops = Window {
            factor: 1.4,
            ..WINDOW
        };
        let c = between(&units(WINDOW.run(), 80.0), &units(after(slower_ops), 32.0));
        assert_eq!(
            (c.of, c.verdict),
            (Compared::Units, ChangeVerdict::Improved)
        );
        let p50 = c.p50.unwrap().estimate;
        assert!((-0.65..-0.55).contains(&p50), "{}", c.line());
        assert!(
            c.line()
                .starts_with("production, by unit of work: improved")
        );
        // 18.4: two traces of 40 queries were compared by their operations, and queries that took
        // 29 % less time were "worse".
        let forty = |mut r: Run| {
            let n = r.units.len();
            let mut i = 0;
            r.units.retain(|_| {
                i += 1;
                (i - 1) % (n / 40) == 0
            });
            r
        };
        let (a, b) = (units(WINDOW.run(), 80.0), units(after(slower_ops), 57.0));
        let c = between(&forty(a.clone()), &forty(b.clone()));
        assert_eq!(
            (c.of, c.verdict, c.p99),
            (Compared::Units, ChangeVerdict::Improved, None),
            "{}",
            c.line()
        );
        assert!(c.line().contains("the p99 is not compared"), "{}", c.line());
        // Too few to compare are said to be too few.
        let mut one = b;
        one.units.truncate(1);
        let c = between(&a, &one);
        assert_eq!(
            (c.of, c.verdict),
            (Compared::Units, ChangeVerdict::NotComparable)
        );
        assert!(c.line().contains("holds 1 unit of work"), "{}", c.line());
        // Most of the storage time is outside the labels: they do not speak for the service.
        let mut few = units(after(slower_ops), 32.0);
        for o in few.ops.iter_mut().step_by(2) {
            o.label = None;
        }
        let c = between(&units(WINDOW.run(), 80.0), &few);
        assert_eq!(
            (c.of, c.verdict),
            (Compared::Operations, ChangeVerdict::Worse)
        );
        assert!(
            c.line()
                .contains("compared by operation, not by unit of work: only"),
            "{}",
            c.line()
        );
    }

    #[test]
    fn the_earlier_trace_is_before_and_failures_are_worse() {
        let before = WINDOW.run();
        let mut faster = after(Window {
            factor: 0.7,
            ..WINDOW
        });
        faster.report.run.label = Some("new.oprobe".into());
        faster.report.run.source = crate::model::RunSource::Trace;
        for c in [between(&before, &faster), between(&faster, &before)] {
            assert_eq!(c.verdict, ChangeVerdict::Improved);
            assert_eq!(c.after, "new.oprobe");
            assert!(c.line().contains("observed, not proven"));
        }
        faster.report.summary.failed_ops = faster.report.summary.ops / 20;
        let c = between(&before, &faster);
        assert_eq!(c.verdict, ChangeVerdict::Worse);
        assert!(c.reasons[0].contains("5.0 % of the operations fail"));
    }

    /// 18.2: an application that runs one unit after another and got faster read "the load
    /// differs (6.0× the units of work per second)": its units per second are its speed.
    #[test]
    fn a_closed_loop_that_got_faster_carries_the_same_load() {
        // `workers` run units of about `ms` one after the other for a minute.
        let looped = |mut r: Run, ms: f64, workers: u64, pause_ms: f64| {
            let mut rng = Rng::new(3);
            r.ops.iter_mut().for_each(|o| o.label = Some("page".into()));
            r.units.clear();
            for w in 0..workers {
                let mut at = w * 1_000;
                while at < 60_000_000 {
                    let us = (ms * (0.1 * normal(&mut rng)).exp() * 1000.0) as u64;
                    at += us;
                    r.units.push(crate::trace::UnitRow {
                        slowest_op_us: 0,
                        storage_us: None,
                        retry_us: 0,
                        inner: false,
                        label: "page".into(),
                        t_us: at,
                        latency_us: us,
                    });
                    at += (pause_ms * 1000.0) as u64 + 20;
                }
            }
            r.report.run.window_s = 60.0;
            r.report.units = vec![crate::trace::UnitStats {
                label: "page".into(),
                units_count: r.units.len() as u64,
                ..Default::default()
            }];
            r
        };
        let verdict = |a: Run, b: Run| {
            let c = between(&a, &b);
            assert_eq!(c.of, Compared::Units, "{}", c.line());
            (c.verdict, c.line())
        };
        for pause in [0.0, 40.0] {
            let (v, line) = verdict(
                looped(WINDOW.run(), 90.0, 1, pause),
                looped(after(WINDOW), 15.0, 1, pause),
            );
            assert_eq!(v, ChangeVerdict::Improved, "{line}");
        }
        // Four times the workers, each slower: that is more load.
        let (v, line) = verdict(
            looped(WINDOW.run(), 90.0, 1, 0.0),
            looped(after(WINDOW), 140.0, 4, 0.0),
        );
        assert_eq!(v, ChangeVerdict::NotComparable, "{line}");
        assert!(line.contains("the load differs"), "{line}");
    }

    /// 18.2: failures gone at the same latency read "unchanged", and faster at the price of
    /// failures under 1 % read "improved" without a word.
    #[test]
    fn a_change_in_failures_is_part_of_the_verdict() {
        let failing = |mut r: Run, ratio: f64| {
            r.report.summary.failed_ops = (r.report.summary.ops as f64 * ratio) as u64;
            r
        };
        let same = |a: f64, b: f64| between(&failing(WINDOW.run(), a), &failing(after(WINDOW), b));
        let c = same(0.05, 0.0);
        assert_eq!(c.verdict, ChangeVerdict::Improved, "{}", c.line());
        assert!(c.line().contains("0.0 % of the operations fail, 5.0 % did"));
        assert_eq!(same(0.05, 0.05).verdict, ChangeVerdict::Unchanged);
        assert!(same(0.05, 0.05).reasons.is_empty());
        let faster = after(Window {
            factor: 0.7,
            ..WINDOW
        });
        let c = between(&WINDOW.run(), &failing(faster, 0.008));
        assert_eq!(c.verdict, ChangeVerdict::Improved);
        assert!(
            c.line().contains("0.8 % of the operations fail, 0.0 % did"),
            "{}",
            c.line()
        );
    }

    /// 18.2: the attempts of an unlinked trace, which its RetryLayer recovered, were "3.0 % of
    /// the operations fail" and the change "worse".
    #[test]
    fn attempts_whose_retries_are_not_linked_are_not_failures() {
        let mut b = after(WINDOW);
        let r = &mut b.report;
        r.summary.failed_ops = r.summary.ops / 30;
        r.resilience.failed_ops = r.summary.failed_ops;
        let mut classes = std::collections::BTreeMap::new();
        classes.insert("server_error".to_owned(), r.summary.failed_ops);
        r.resilience.error_classes = classes;
        r.spec.profile.operator.layers.retry = Some(Default::default());
        assert_eq!(between(&WINDOW.run(), &b).verdict, ChangeVerdict::Worse);
        b.report.resilience.retry_linking = crate::trace::RetryLinking::Unlinked;
        let c = between(&WINDOW.run(), &b);
        assert_eq!(c.verdict, ChangeVerdict::Unchanged, "{}", c.line());
        assert!(c.line().contains(".with_notify(handle.retry_notify())"));
        // A missing permission is not what a retry recovers.
        let n = b.report.summary.failed_ops;
        b.report.resilience.error_classes =
            [("permission_denied".to_owned(), n)].into_iter().collect();
        assert_eq!(between(&WINDOW.run(), &b).verdict, ChangeVerdict::Worse);
    }
}
