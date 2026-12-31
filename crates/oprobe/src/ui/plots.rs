//! The plots the views draw, built from the app's models: the timeline (goodput with the
//! attempted rate behind it and the intervals with throttled responses or failures shaded, the
//! latency quantiles muted where an interval has too few operations, throughput, requests, and
//! the problems per second on their own axis), the latency distribution as a tail plot, the
//! in-flight levels behind a concurrency ceiling, each finding's
//! evidence, Prove's convergence and the overlays of Compare. Plain functions of plain values,
//! so each is tested without a window.

use crate::analysis::capacity::Confidence;
use crate::app::ProveObjective;
use crate::app::prove::{AbPair, Converged, convergence};
use crate::report::charts::{
    BandwidthView, ColdConnectionsView, LimitSegments, MergedQuantile, QueueingView, problem_shares,
};
use crate::report::view::{ConcurrencyView, EvidenceChart, LatencyCdf, TimelineView};
use crate::ui::chart::{Band, Line, Plot, Rule, Strip, Unit};
use crate::ui::data::{Heat, ProfileModel};
use crate::ui::fmt::Scale;
use crate::ui::i18n::{tr, trf};

/// Series colours in order, for one line per run.
pub const SERIES: [&str; 5] = ["series-a", "series-b", "chart-3", "chart-2", "chart-5"];

/// The end of the timeline's last interval.
fn window(t: &TimelineView) -> f64 {
    match (t.t_s.last(), t.len_s.last()) {
        (Some(s), Some(l)) => s + l,
        _ => 1.0,
    }
}

/// `(t, v)` of a series the view carries (empty when it does not).
fn series(t: &TimelineView, v: &[f64]) -> Vec<(f64, f64)> {
    t.t_s.iter().copied().zip(v.iter().copied()).collect()
}

/// A per-interval count as a rate.
fn per_s(t: &TimelineView, c: &[u64]) -> Vec<f64> {
    c.iter()
        .zip(&t.len_s)
        .map(|(n, l)| *n as f64 / l.max(1e-3))
        .collect()
}

/// A strip's spans: each interval with a share above zero, `(from, to, share)`.
fn spans(t: &TimelineView, share: &[f64]) -> Vec<(f64, f64, f64)> {
    (0..t.len())
        .filter(|i| share.get(*i).is_some_and(|s| *s > 0.0))
        .map(|i| (t.t_s[i], t.t_s[i] + t.len_s[i], share[i]))
        .collect()
}

fn time_plot(t: &TimelineView, y: Scale, unit: Unit, lines: Vec<Line>) -> Plot {
    let mut p = Plot::over_time(window(t), y, unit, lines);
    p.step_w = t.len_s.last().copied().unwrap_or(1.0);
    p
}

/// Goodput over the run (successful operations), the attempted rate (failures included) as a
/// faint line behind it, and the intervals with throttled responses or failed operations
/// marked by strips along the top, each as dark as the share of the interval it touched.
pub fn goodput(t: &TimelineView) -> Option<Plot> {
    if t.is_empty() {
        return None;
    }
    let top = t
        .ops_per_s
        .iter()
        .chain(&t.goodput_ops_per_s)
        .copied()
        .fold(0.0, f64::max);
    let y = Scale::zero_based(top);
    let mut lines = vec![Line::step(
        tr("metric.goodput"),
        "series-a",
        series(t, &t.goodput_ops_per_s),
    )];
    // The attempted rate only when it differs (failures happened).
    if t.ops_per_s
        .iter()
        .zip(&t.goodput_ops_per_s)
        .any(|(a, g)| (a - g).abs() > 1e-9)
    {
        lines.push(Line::step(tr("plot.attempted"), "axis", series(t, &t.ops_per_s)).faint());
    }
    let mut plot = time_plot(t, y, Unit::Rate, lines);
    let (throttled, failed) = problem_shares(t);
    let mut facts = Vec::new();
    for (share, label, token, fact) in [
        (
            &throttled,
            tr("plot.throttled_responses"),
            "warn",
            "chart.fact_throttled",
        ),
        (&failed, tr("plot.error_secs"), "crit", "chart.fact_failed"),
    ] {
        let spans = spans(t, share);
        if spans.is_empty() {
            continue;
        }
        facts.push(trf(fact, &[&spans.len(), &t.len()]));
        plot.strips.push(Strip {
            label: label.to_owned(),
            token,
            spans,
        });
    }
    plot.fact = (!facts.is_empty()).then(|| facts.join("; "));
    Some(plot)
}

/// p50, p99 and p99.9 over the run on a log axis. A quantile with too few operations per
/// interval is drawn over merged windows when core found some (`merged`, C0: `p99 per 2 s`);
/// otherwise an interval with too few operations for a quantile
/// ([`TimelineView::reliable`]) has that quantile drawn faint and dashed, and the readout says
/// so. The summary states the worst p99 (or p50) and when.
pub fn latency(t: &TimelineView, merged: &[MergedQuantile]) -> Option<Plot> {
    if t.is_empty() {
        return None;
    }
    let lo = t
        .p50_ms
        .iter()
        .copied()
        .filter(|v| *v > 0.0)
        .fold(f64::INFINITY, f64::min);
    let hi = t
        .p999_ms
        .iter()
        .chain(&t.p99_ms)
        .copied()
        .fold(0.1, f64::max);
    let hi = t.max_ms.iter().copied().fold(hi, f64::max);
    let hi = merged
        .iter()
        .flat_map(|m| m.latency_ms.iter().copied())
        .fold(hi, f64::max);
    let qs = [
        ("p50", 0.5, "series-a", &t.p50_ms),
        ("p99", 0.99, "stage-server", &t.p99_ms),
        ("p99.9", 0.999, "stage-stall", &t.p999_ms),
    ];
    let end = window(t);
    let mut lines: Vec<Line> = qs
        .iter()
        .map(|(label, q, tok, v)| {
            if let Some(m) = merged.iter().find(|m| (m.q - q).abs() < 1e-9) {
                let mut pts: Vec<(f64, f64)> = m
                    .t_s
                    .iter()
                    .copied()
                    .zip(m.latency_ms.iter().copied())
                    .collect();
                let mut weak = m.weak();
                // The last window holds to its end.
                if let (Some(last), Some(w)) = (pts.last().copied(), weak.last().copied()) {
                    let stop = m.t_s.last().zip(m.len_s.last()).map(|(a, b)| a + b);
                    if let Some(stop) = stop.filter(|s| *s > last.0 && *s <= end + 1e-9) {
                        pts.push((stop, last.1));
                        weak.push(w);
                    }
                }
                // "p99 per 2 s": the merged windows are whole seconds.
                let per = if m.window_s.fract() == 0.0 && m.window_s < 100.0 {
                    format!("{} s", m.window_s as u64)
                } else {
                    crate::ui::fmt::clock_s(m.window_s)
                };
                let l = Line::step(trf("plot.q_per", &[label, &per]), tok, pts).weak(weak);
                return if *label == "p99.9" { l.dashed() } else { l };
            }
            let keep: Vec<usize> = (0..v.len()).filter(|i| v[*i] > 0.0).collect();
            let reliable = t.reliable(*q);
            let l = Line::step(
                *label,
                tok,
                keep.iter().map(|i| (t.t_s[*i], v[*i])).collect(),
            )
            .weak(
                keep.iter()
                    .map(|i| !reliable.get(*i).copied().unwrap_or(true))
                    .collect(),
            );
            // p99.9 often runs just above p99: dashed, so neither hides the other.
            if *label == "p99.9" { l.dashed() } else { l }
        })
        .collect();
    // The slowest operation of each interval, faint behind the quantiles.
    if t.max_ms.len() == t.len() && t.max_ms.iter().any(|v| *v > 0.0) {
        let keep: Vec<usize> = (0..t.len()).filter(|i| t.max_ms[*i] > 0.0).collect();
        lines.push(
            Line::step(
                tr("plot.max"),
                "axis",
                keep.iter().map(|i| (t.t_s[*i], t.max_ms[*i])).collect(),
            )
            .faint(),
        );
    }
    let mut plot = time_plot(
        t,
        Scale::log(if lo.is_finite() { lo } else { 0.1 }, hi),
        Unit::Ms,
        lines,
    );
    plot.notes = too_few(t);
    // The fact: the worst p99 that is an estimate (else the worst p50), and when.
    plot.fact = plot
        .lines
        .iter()
        .filter(|l| !l.faint && l.label != "p99.9" && !l.label.starts_with("p99.9 "))
        .rev()
        .find_map(|l| {
            l.pts
                .iter()
                .enumerate()
                .filter(|(i, _)| !l.is_weak(*i))
                // The first of equal peaks: a step's end point repeats its last value.
                .max_by(|a, b| a.1.1.total_cmp(&b.1.1).then(b.0.cmp(&a.0)))
                .map(|(_, p)| {
                    trf(
                        "chart.fact_peak",
                        &[
                            &l.label,
                            &crate::ui::fmt::dur_ms(p.1),
                            &crate::ui::fmt::clock_s(p.0),
                        ],
                    )
                })
        });
    Some(plot)
}

/// Per interval with too few operations for a quantile: `n=12, too few for p99`.
pub fn too_few(t: &TimelineView) -> Vec<(f64, f64, String)> {
    let names = [(0.5, "p50"), (0.99, "p99"), (0.999, "p99.9")];
    (0..t.len())
        .filter_map(|i| {
            let n = t.ops_count.get(i).copied()?;
            let first = names
                .iter()
                .find(|(q, _)| n < TimelineView::min_ops_for(*q))?;
            Some((
                t.t_s[i],
                t.t_s[i] + t.len_s[i],
                trf("plot.too_few", &[&n, &first.1]),
            ))
        })
        .collect()
}

/// One per-interval series over the run.
fn per_interval(
    t: &TimelineView,
    label: &str,
    token: &'static str,
    unit: Unit,
    v: Vec<f64>,
) -> Option<Plot> {
    if t.is_empty() || v.len() != t.len() {
        return None;
    }
    let y = Scale::zero_based(v.iter().copied().fold(0.0, f64::max));
    Some(time_plot(
        t,
        y,
        unit,
        vec![Line::step(label, token, series(t, &v))],
    ))
}

/// The most requests in flight at once, interval by interval (where a concurrency limit
/// shows), and the connections dialed in each interval (churn behind a latency spike), both
/// counts on one axis. The client's CPU has a chart of its own ([`cpu`]).
pub fn inflight(t: &TimelineView) -> Option<Plot> {
    if t.inflight_peak_count.len() != t.len() || t.inflight_peak_count.iter().all(|n| *n == 0) {
        return None;
    }
    let peak: Vec<f64> = t.inflight_peak_count.iter().map(|n| *n as f64).collect();
    let conns: Vec<f64> = t.new_connections_count.iter().map(|n| *n as f64).collect();
    let top = peak.iter().chain(&conns).copied().fold(0.0, f64::max);
    let mut lines = vec![Line::step(tr("plot.peak"), "series-a", series(t, &peak))];
    if conns.len() == t.len() && conns.iter().any(|v| *v > 0.0) {
        lines.push(Line::step(
            tr("plot.new_connections"),
            "stage-connect",
            series(t, &conns),
        ));
    }
    Some(time_plot(t, Scale::zero_based(top), Unit::Count, lines))
}

/// The client's CPU in cores busy, interval by interval (drawn when the client was saturated:
/// [`crate::report::view::TimelineLayout::cpu`]).
pub fn cpu(t: &TimelineView) -> Option<Plot> {
    let cpu = t.cpu_cores().filter(|c| c.len() == t.len())?;
    let top = cpu.iter().copied().fold(0.0, f64::max);
    Some(time_plot(
        t,
        Scale::zero_based(top.max(1.0)),
        Unit::Cores,
        vec![Line::step(
            tr("plot.cpu_cores"),
            "series-a",
            series(t, &cpu),
        )],
    ))
}

/// A horizontal rule at `y` (a ceiling, a target), the axis grown to show it.
pub fn with_rule(mut p: Plot, y: f64, token: &'static str, label: String) -> Plot {
    if y > p.y.max && !p.y.log {
        p.y = Scale::zero_based(y);
    }
    let mut r = Rule::at_y(y, token, label);
    r.dashed = true;
    p.rules.push(r);
    p
}

/// Goodput read as throughput on a right axis: every operation moved `mib_per_op` MiB.
pub fn with_throughput_axis(mut p: Plot, mib_per_op: f64) -> Plot {
    p.y2 = Some((
        mib_per_op,
        Unit::MibRate,
        tr("plot.read_written").to_owned(),
    ));
    p
}

/// Requests sent per second, retries included (the problems have their own chart: on this
/// axis a few retries are flat at zero).
pub fn requests(t: &TimelineView) -> Option<Plot> {
    if t.requests_per_s.len() != t.len() || t.requests_per_s.iter().all(|v| *v <= 0.0) {
        return None;
    }
    let y = Scale::zero_based(t.requests_per_s.iter().copied().fold(0.0, f64::max));
    Some(time_plot(
        t,
        y,
        Unit::Rate,
        vec![Line::step(
            tr("plot.requests"),
            "series-a",
            series(t, &t.requests_per_s),
        )],
    ))
}

/// Problems per second on their own axis: retries, throttled responses and failed operations
/// (each in the interval it happened) — only those that happened; `None` when none did.
pub fn problems(t: &TimelineView) -> Option<Plot> {
    if t.is_empty() {
        return None;
    }
    let lines: Vec<Line> = [
        (tr("plot.retries"), "stage-retry", &t.retries_count),
        (tr("plot.throttled_responses"), "warn", &t.throttled_count),
        (tr("plot.failed_ops"), "crit", &t.errors_count),
        (tr("plot.missed"), "inconclusive", &t.missed_arrivals_count),
    ]
    .into_iter()
    .filter(|(_, _, c)| c.len() == t.len() && c.iter().any(|n| *n > 0))
    .map(|(label, token, c)| Line::step(label, token, series(t, &per_s(t, c))))
    .collect();
    if lines.is_empty() {
        return None;
    }
    let top = lines
        .iter()
        .flat_map(|l| l.pts.iter().map(|p| p.1))
        .fold(0.0, f64::max);
    Some(time_plot(t, Scale::zero_based(top), Unit::Rate, lines))
}

/// Bytes moved per second (read and written, as the operations asked for them), interval by
/// interval: the bandwidth tile over time. `None` when nothing moved.
pub fn throughput(t: &TimelineView) -> Option<Plot> {
    if t.mib_per_s.len() != t.len() || t.mib_per_s.iter().all(|v| *v <= 0.0) {
        return None;
    }
    per_interval(
        t,
        tr("plot.read_written"),
        "series-a",
        Unit::MibRate,
        t.mib_per_s.clone(),
    )
}

/// The hottest keys as horizontal bars, at most five: `(key, share of all requests, share of
/// all throttling)`, the throttling share present when any key drew some (`true`, largest
/// throttling first), else largest request share first (`false`: a key read over and over).
/// Side by side, the two shares show a key limit (a key with a fifth of the requests and four
/// fifths of the throttling) at a glance (9.9 O4: the chart drew one or the other).
pub fn hot_key_bars(m: &ProfileModel) -> (bool, Vec<(String, f64, Option<f64>)>) {
    let keys = &m.spread.hot_keys;
    let throttle = keys
        .iter()
        .any(|k| k.throttle_share_ratio.is_some_and(|r| r > 0.0));
    let mut v: Vec<(String, f64, Option<f64>)> = keys
        .iter()
        .map(|k| {
            let thr = throttle.then(|| k.throttle_share_ratio.unwrap_or(0.0));
            (k.key.clone(), k.share_ratio, thr)
        })
        .filter(|(_, share, thr)| thr.unwrap_or(*share) > 0.0)
        .collect();
    v.sort_by(|a, b| b.2.unwrap_or(b.1).total_cmp(&a.2.unwrap_or(a.1)));
    v.truncate(5);
    (throttle, v)
}

/// Throttled responses per second (each in the interval it arrived).
pub fn throttled_rate(t: &TimelineView) -> Option<Plot> {
    per_interval(
        t,
        tr("plot.throttled_responses"),
        "warn",
        Unit::Rate,
        per_s(t, &t.throttled_count),
    )
}

/// Failed operations per second.
pub fn errors_rate(t: &TimelineView) -> Option<Plot> {
    per_interval(
        t,
        tr("metric.errors"),
        "crit",
        Unit::Rate,
        per_s(t, &t.errors_count),
    )
}

/// Bandwidth over the run.
pub fn bandwidth(t: &TimelineView) -> Option<Plot> {
    per_interval(
        t,
        tr("metric.bandwidth"),
        "series-a",
        Unit::MibRate,
        t.mib_per_s.clone(),
    )
}

/// The heatmap's colour key: the fewest operations in a non-empty cell and the most.
pub fn heat_legend(h: &Heat) -> (u64, u64) {
    let lo = h
        .counts
        .iter()
        .flatten()
        .copied()
        .filter(|n| *n > 0)
        .min()
        .unwrap_or(0);
    (lo, h.max.max(lo))
}

/// The quantiles a tail plot marks: p50, p99 and p99.9 (0: not marked).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Marks {
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub p999_ms: f64,
}

impl Marks {
    /// The marks of a distribution, read off it.
    pub fn of(c: &LatencyCdf) -> Self {
        Self {
            p50_ms: c.quantile(0.5).unwrap_or(0.0),
            p99_ms: c.quantile(0.99).unwrap_or(0.0),
            p999_ms: c.quantile(0.999).unwrap_or(0.0),
        }
    }
}

/// The lowest share a tail plot shows: one operation in 10 000.
pub const TAIL_FLOOR: f64 = 1e-4;

/// Latency distributions as tail plots: the share of operations at or slower than each latency,
/// on log axes (latency across, 100 % down to 0.01 % up the side), one line per `(label, cdf)`;
/// `marks` rules a single distribution's p50, p99 and p99.9. The tail, where every finding
/// lives, gets as much room as the body.
pub fn tail(series: &[(String, &LatencyCdf)], marks: Option<Marks>) -> Option<Plot> {
    let tails: Vec<(String, Vec<(f64, f64)>)> =
        series.iter().map(|(l, c)| (l.clone(), c.tail())).collect();
    let all = tails.iter().flat_map(|(_, t)| t.iter());
    let (lo, hi) = all.fold((f64::INFINITY, 0.0_f64), |(lo, hi), p| {
        (lo.min(p.0), hi.max(p.0))
    });
    if hi <= 0.0 {
        return None;
    }
    let mut plot = Plot {
        x: Scale::log(if lo.is_finite() { lo } else { hi / 1e3 }, hi),
        y: Scale {
            min: TAIL_FLOOR,
            max: 1.0,
            log: true,
        },
        step_w: 0.0,
        x_fmt: Unit::Ms,
        y_fmt: Unit::Tail,
        lines: tails
            .into_iter()
            .zip(SERIES.iter().cycle())
            .enumerate()
            .filter(|(_, ((_, t), _))| !t.is_empty())
            .map(|(i, ((label, t), tok))| Line::joined(label, tok, t).pattern(i))
            .collect(),
        bands: Vec::new(),
        rules: Vec::new(),
        notes: Vec::new(),
        y2: None,
        strips: Vec::new(),
        fact: None,
    };
    if let Some(m) = marks.filter(|m| m.p99_ms > 0.0) {
        let f = crate::ui::fmt::dur_ms;
        plot.fact = Some(trf(
            "chart.fact_marks",
            &[&f(m.p50_ms), &f(m.p99_ms), &f(m.p999_ms)],
        ));
    }
    if let Some(m) = marks {
        for (v, tok, label) in [
            (m.p50_ms, "axis", "p50"),
            (m.p99_ms, "stage-server", "p99"),
            (m.p999_ms, "stage-stall", "p99.9"),
        ] {
            if v > 0.0 {
                plot.rules.push(Rule::at_x(v, tok, label));
            }
        }
    }
    Some(plot)
}

/// The run's own tail plot with its p50, p99 and p99.9 marked.
pub fn own_tail(m: &ProfileModel) -> Option<Plot> {
    tail(
        &[(tr("plot.ops").to_owned(), &m.cdf)],
        Some(Marks {
            p50_ms: m.p50_ms,
            p99_ms: m.p99_ms,
            p999_ms: m.p999_ms,
        }),
    )
}

/// Each verb's latency distribution (C7: whose tail is it?), the busiest four, when the run
/// has more than one verb; each from its own rows when sampling kept every operation, else
/// at the heatmap's row resolution.
pub fn verb_tails(m: &ProfileModel) -> Vec<(String, LatencyCdf)> {
    if m.timeline_verbs.len() < 2 {
        return Vec::new();
    }
    m.timeline_verbs
        .iter()
        .take(4)
        .filter_map(|v| LatencyCdf::of_verb(&m.rows.0, v).map(|c| (v.clone(), c)))
        .collect()
}

/// An open-loop run's arrivals that never started (C7) shaded on its tail up to their share:
/// they are counted at a lower bound (the window's end), so below that share the tail reads
/// "at least".
pub fn with_never_started(mut p: Plot, missed: u64, intended: u64) -> Plot {
    if missed == 0 || intended == 0 {
        return p;
    }
    let share = (missed as f64 / intended as f64).clamp(TAIL_FLOOR, 1.0);
    p.bands.push(Band {
        label: trf("plot.never_started", &[&crate::ui::fmt::count(missed)]),
        token: "inconclusive",
        pts: vec![(p.x.min, TAIL_FLOOR, share), (p.x.max, TAIL_FLOOR, share)],
        step: false,
        alpha: 0.16,
    });
    let fact = trf(
        "chart.fact_never_started",
        &[&crate::ui::chart::tail_share(share)],
    );
    p.fact = Some(match p.fact.take() {
        Some(f) => format!("{f}; {fact}"),
        None => fact,
    });
    p
}

/// What a screen reader says of Compare's change by stage (C6): each stage's change in time
/// per operation against the first run.
pub fn stage_change_summary(run: &str, changes: &[crate::report::charts::StageChange]) -> String {
    let rows: Vec<String> = changes
        .iter()
        .map(|c| {
            let d = c.change_ms();
            let name = crate::ui::i18n::tr_dyn(&format!("stage.{}", c.key))
                .map(str::to_owned)
                .unwrap_or_else(|| c.key.clone());
            let sign = if d < 0.0 { "−" } else { "+" };
            format!("{name} {sign}{}", crate::ui::fmt::dur_ms(d.abs()))
        })
        .collect();
    trf("compare.stage_change_a11y", &[&run, &rows.join(", ")])
}

/// The share throttled at each in-flight level, the fitted ceiling's interval shaded and its
/// estimate ruled.
pub fn concurrency(c: &ConcurrencyView) -> Option<Plot> {
    if c.levels.is_empty() {
        return None;
    }
    let top = c.levels.iter().map(|l| l.inflight_count).max().unwrap_or(1) as f64;
    let top = c.ceiling.map(|(_, _, hi)| hi.max(top)).unwrap_or(top) + 1.0;
    let y = Scale {
        min: 0.0,
        max: 1.0,
        log: false,
    };
    let mut plot = Plot {
        x: Scale::zero_based(top),
        y,
        step_w: 1.0,
        x_fmt: Unit::Count,
        y_fmt: Unit::Share,
        // Each dot's area by its requests (C2): five requests do not weigh as thousands.
        lines: vec![
            Line::dots(
                tr("plot.throttled_share"),
                "warn",
                c.levels
                    .iter()
                    .map(|l| (l.inflight_count as f64, l.throttled_ratio))
                    .collect(),
            )
            .weighted(
                &c.levels
                    .iter()
                    .map(|l| l.requests_count)
                    .collect::<Vec<_>>(),
            ),
        ],
        bands: Vec::new(),
        rules: Vec::new(),
        notes: Vec::new(),
        y2: None,
        strips: Vec::new(),
        fact: None,
    };
    // 9.9 O3: what was served at each level, as a share of the most: it stops rising at the
    // ceiling, where more in flight only queued or was turned away.
    let peak = c.served_per_s.iter().map(|p| p.1).fold(0.0, f64::max);
    if peak > 0.0 {
        plot.lines.push(
            Line::dots(
                trf(
                    "plot.served_of_peak",
                    &[&format!("{}/s", crate::ui::fmt::sig3(peak))],
                ),
                "series-a",
                c.served_per_s
                    .iter()
                    .map(|&(n, r)| (n as f64, r / peak))
                    .collect(),
            )
            // C4: each level by the time the run held it, in milliseconds.
            .weighted(
                &c.held_s
                    .iter()
                    .map(|s| (s * 1e3).round() as u64)
                    .collect::<Vec<_>>(),
            ),
        );
    }
    if let Some((est, lo, hi)) = c.ceiling {
        plot.bands.push(Band {
            label: tr("plot.limit_interval").to_owned(),
            token: if c.confidence == Confidence::High {
                "series-a"
            } else {
                "inconclusive"
            },
            pts: vec![(lo, y.min, y.max), (hi.max(lo), y.min, y.max)],
            step: false,
            alpha: 0.14,
        });
        plot.rules.push(Rule::at_x(
            est,
            "series-a",
            trf("plot.limit", &[&est.round()]),
        ));
        plot.fact = Some(trf(
            "chart.fact_limit",
            &[&est.round(), &lo.round(), &hi.max(lo).round()],
        ));
    }
    Some(plot)
}

/// The time to first byte at each level of requests in flight (each dot's area by its
/// requests), with the fitted queue drawn over it (C2).
pub fn queueing(q: &QueueingView) -> Option<Plot> {
    if q.levels.is_empty() {
        return None;
    }
    let top = q.levels.iter().map(|l| l.0).max().unwrap_or(1) as f64;
    let hi = q
        .levels
        .iter()
        .map(|l| l.2)
        .fold(q.fitted_ms(top), f64::max);
    let fitted: Vec<(f64, f64)> = (1..=top as u64)
        .map(|l| (l as f64, q.fitted_ms(l as f64)))
        .collect();
    let counts: Vec<u64> = q.levels.iter().map(|l| l.1).collect();
    let mut plot = Plot {
        x: Scale::zero_based(top + 1.0),
        y: Scale::zero_based(hi),
        step_w: 1.0,
        x_fmt: Unit::Count,
        y_fmt: Unit::Ms,
        lines: vec![
            Line::dots(
                tr("plot.ttfb_typical"),
                "series-a",
                q.levels.iter().map(|l| (l.0 as f64, l.2)).collect(),
            )
            .weighted(&counts),
            Line::joined(
                trf("plot.queue_fit", &[&q.servers_count]),
                "stage-server",
                fitted,
            )
            .dashed(),
        ],
        bands: Vec::new(),
        rules: Vec::new(),
        notes: Vec::new(),
        y2: None,
        strips: Vec::new(),
        fact: Some(trf(
            "chart.fact_queue",
            &[
                &crate::ui::fmt::dur_ms(q.service_ms),
                &q.servers_count,
                &crate::ui::fmt::dur_ms(q.fitted_ms(top)),
                &top,
            ],
        )),
    };
    plot.rules.push(Rule::at_x(
        q.servers_count as f64,
        "stage-server",
        trf("plot.servers", &[&q.servers_count]),
    ));
    Some(plot)
}

/// Connections dialed per second over the run, the p99 of each interval's dials in the
/// readout and the summary (C2).
pub fn cold_connections(c: &ColdConnectionsView) -> Option<Plot> {
    if c.t_s.is_empty() {
        return None;
    }
    let end = c.t_s.last().zip(c.len_s.last()).map_or(1.0, |(a, b)| a + b);
    let top = c.new_per_s.iter().copied().fold(0.0, f64::max);
    let mut plot = Plot::over_time(
        end,
        Scale::zero_based(top),
        Unit::Rate,
        vec![Line::step(
            tr("plot.new_connections"),
            "stage-connect",
            c.t_s
                .iter()
                .copied()
                .zip(c.new_per_s.iter().copied())
                .collect(),
        )],
    );
    plot.step_w = c.len_s.last().copied().unwrap_or(1.0);
    plot.notes = (0..c.t_s.len())
        .filter(|i| c.connect_p99_ms[*i] > 0.0)
        .map(|i| {
            (
                c.t_s[i],
                c.t_s[i] + c.len_s[i],
                trf(
                    "plot.dial_p99",
                    &[&crate::ui::fmt::dur_ms(c.connect_p99_ms[i])],
                ),
            )
        })
        .collect();
    let worst = c.connect_p99_ms.iter().copied().fold(0.0, f64::max);
    plot.fact = (worst > 0.0).then(|| trf("chart.fact_dials", &[&crate::ui::fmt::dur_ms(worst)]));
    Some(plot)
}

/// One direction's bodies per second against the fitted cap (C2: the cap is upload or
/// download, not both).
pub fn bandwidth_of(b: &BandwidthView) -> Option<Plot> {
    if b.t_s.is_empty() {
        return None;
    }
    let end = b.t_s.last().zip(b.len_s.last()).map_or(1.0, |(a, c)| a + c);
    let top = b.mib_per_s.iter().copied().fold(0.0, f64::max);
    let label = match b.direction {
        crate::report::charts::Direction::Download => tr("plot.downloaded"),
        crate::report::charts::Direction::Upload => tr("plot.uploaded"),
    };
    let mut plot = Plot::over_time(
        end,
        Scale::zero_based(top),
        Unit::MibRate,
        vec![Line::step(
            label,
            "series-a",
            b.t_s
                .iter()
                .copied()
                .zip(b.mib_per_s.iter().copied())
                .collect(),
        )],
    );
    plot.step_w = b.len_s.last().copied().unwrap_or(1.0);
    match b.cap_mib_per_s {
        Some(cap) => {
            let l = trf(
                "plot.cap",
                &[&format!("{} MiB/s", crate::ui::fmt::sig3(cap))],
            );
            plot.fact = Some(l.clone());
            Some(with_rule(plot, cap, "warn", l))
        }
        None => Some(plot),
    }
}

/// The change points of a time-varying limit ruled across a time chart, each labelled with the
/// rate of the segment it starts (C5); on a chart of requests per second (`rates`), each
/// segment's rate drawn too.
pub fn with_segments(mut p: Plot, s: &LimitSegments, rates: bool) -> Plot {
    for (cp, seg) in s.change_points_s.iter().zip(s.segments.iter().skip(1)) {
        p.rules.push(Rule::at_x(
            *cp,
            "warn",
            format!("→ {}/s", crate::ui::fmt::compact(seg.2)),
        ));
    }
    if rates {
        let mut pts: Vec<(f64, f64)> = s.segments.iter().map(|x| (x.0, x.2)).collect();
        if let Some(last) = s.segments.last() {
            pts.push((last.1, last.2));
        }
        let top = pts.iter().map(|x| x.1).fold(p.y.max, f64::max);
        if !p.y.log && top > p.y.max {
            p.y = Scale::zero_based(top);
        }
        p.lines
            .push(Line::step(tr("plot.segment_rate"), "warn", pts).dashed());
    }
    let rates: Vec<String> = s
        .segments
        .iter()
        .map(|x| format!("{}/s", crate::ui::fmt::compact(x.2)))
        .collect();
    let fact = trf(
        "chart.fact_segments",
        &[&s.change_points_s.len(), &rates.join(" → ")],
    );
    p.fact = Some(match p.fact.take() {
        Some(f) => format!("{f}; {fact}"),
        None => fact,
    });
    p
}

/// What a screen reader says of the stages by API (C3): each API's slowest 1 %, how long they
/// took and the stage that took most of it.
pub fn stages_by_api_summary(apis: &[crate::report::charts::ApiStages]) -> String {
    let rows: Vec<String> = apis
        .iter()
        .map(|a| {
            let total: f64 = a.tail_ms.iter().map(|x| x.1).sum();
            let top = a.tail_ms.iter().max_by(|x, y| x.1.total_cmp(&y.1));
            let stage = top.map_or(String::new(), |(k, v)| {
                format!(
                    "{} {}",
                    crate::ui::i18n::tr_dyn(&format!("req.{k}")).unwrap_or(k),
                    crate::ui::fmt::ratio(v / total.max(1e-9))
                )
            });
            trf(
                "plot.api_tail_a11y",
                &[&a.api, &crate::ui::fmt::dur_ms(total), &stage],
            )
        })
        .collect();
    trf("plot.stages_by_api_a11y", &[&rows.join("; ")])
}

/// A finding's evidence chart: its heading and plot (`None` when the run lacks the data).
pub fn evidence(m: &ProfileModel, kind: EvidenceChart) -> Option<(&'static str, Plot)> {
    match kind {
        // Nothing throttled (a queue): the time to first byte by level is the evidence.
        EvidenceChart::Concurrency => m
            .concurrency
            .as_ref()
            .and_then(concurrency)
            .map(|p| (tr("plot.by_inflight"), p))
            .or_else(|| {
                m.queueing
                    .as_ref()
                    .and_then(queueing)
                    .map(|p| (tr("plot.ttfb_by_inflight"), p))
            }),
        EvidenceChart::ThrottledOverTime => throttled_rate(&m.timeline).map(|p| {
            let p = match &m.segments {
                Some(s) => with_segments(p, s, false),
                None => p,
            };
            (tr("plot.throttled_rate"), p)
        }),
        EvidenceChart::Bandwidth => match m.bandwidth.as_ref().and_then(bandwidth_of) {
            Some(p) => Some((tr("plot.bandwidth_dir"), p)),
            None => bandwidth(&m.timeline).map(|p| (tr("metric.bandwidth"), p)),
        },
        EvidenceChart::ColdConnections => m
            .cold
            .as_ref()
            .and_then(cold_connections)
            .map(|p| (tr("plot.cold_connections"), p)),
        EvidenceChart::ClientCpu => cpu(&m.timeline).map(|p| (tr("plot.cpu"), p)),
        EvidenceChart::Latency => own_tail(m).map(|p| {
            (
                if m.cdf.exact {
                    tr("plot.tail")
                } else {
                    tr("plot.tail_buckets")
                },
                p,
            )
        }),
        EvidenceChart::ErrorsOverTime => {
            errors_rate(&m.timeline).map(|p| (tr("plot.errors_rate"), p))
        }
        // Bars ([`hot_key_bars`], the stages by API) and numbers, not a plot: the view
        // draws them.
        EvidenceChart::HotKeys | EvidenceChart::Amplification | EvidenceChart::StagesByApi => None,
    }
}

/// `e^±floor − 1`: the noise floor as a relative change either way.
fn noise_band(floor: f64) -> (f64, f64) {
    ((-floor).exp() - 1.0, floor.exp() - 1.0)
}

/// Prove's convergence: each pair's change (candidate / baseline − 1) as a dot, the running
/// estimate with its 95 % interval narrowing as pairs come in, the A/A noise floor around no
/// change, and no change ruled. `ab` holds the objective of each pair, the fewest operations
/// its trials counted (the noise floor is never below that resolution) and the order they ran
/// in; with `max_pairs`, the pairs the prove planned at most, the interval is the verdict's own
/// (sequential, order-adjusted).
pub fn prove(ab: &[AbPair], obj: ProveObjective, max_pairs: usize) -> Option<Plot> {
    if ab.is_empty() {
        return None;
    }
    let conv: Vec<Converged> = convergence(obj, ab, max_pairs);
    let n = ab.len() as f64;
    let d: Vec<(f64, f64)> = ab
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let change = if p.baseline > 0.0 {
                p.candidate / p.baseline - 1.0
            } else {
                0.0
            };
            ((i + 1) as f64, change)
        })
        .collect();
    let floor = conv.last().map(|c| c.noise_floor_ratio).unwrap_or(0.0);
    let (nlo, nhi) = noise_band(floor);
    // The first interval (one pair) is very wide: the axis follows the dots and the later
    // intervals, so the narrowing stays readable (the clip cuts the first).
    let later = conv.iter().skip(if conv.len() > 2 { 1 } else { 0 });
    let lo = d
        .iter()
        .map(|p| p.1)
        .chain(later.clone().map(|c| c.interval.low))
        .fold(nlo, f64::min);
    let hi = d
        .iter()
        .map(|p| p.1)
        .chain(later.map(|c| c.interval.high))
        .fold(nhi, f64::max);
    let x = Scale {
        min: 0.5,
        max: n + 0.5,
        log: false,
    };
    let fact = conv.last().map(|c| {
        let f = crate::ui::fmt::delta;
        trf(
            "chart.fact_change",
            &[
                &f(c.interval.estimate),
                &ab.len(),
                &f(c.interval.low),
                &f(c.interval.high),
            ],
        )
    });
    Some(Plot {
        x,
        y: Scale::span(lo, hi),
        step_w: 1.0,
        x_fmt: Unit::Count,
        y_fmt: Unit::Change,
        lines: vec![
            Line::joined(
                tr("plot.estimate"),
                "series-a",
                conv.iter()
                    .enumerate()
                    .map(|(i, c)| ((i + 1) as f64, c.interval.estimate))
                    .collect(),
            ),
            Line::dots(tr("plot.pair_delta"), "series-b", d),
        ],
        bands: vec![
            Band {
                label: tr("plot.noise").to_owned(),
                token: "inconclusive",
                pts: vec![(x.min, nlo, nhi), (x.max, nlo, nhi)],
                step: false,
                alpha: 0.12,
            },
            Band {
                label: tr("plot.interval").to_owned(),
                token: "series-a",
                pts: conv
                    .iter()
                    .enumerate()
                    .map(|(i, c)| ((i + 1) as f64, c.interval.low, c.interval.high))
                    .collect(),
                step: false,
                alpha: 0.18,
            },
        ],
        rules: vec![Rule::at_y(0.0, "axis", "")],
        notes: Vec::new(),
        y2: None,
        strips: Vec::new(),
        fact,
    })
}

/// Prove's sizing sweep: the objective at each value tried, in the order tried, the values
/// that kept the run feasible joined and the others marked apart, the chosen knee ruled with
/// its value. The readout names each trial's value.
///
/// `other` draws the metric that is not the objective, at the same values.
pub fn sizing(trials: &[crate::report::view::SizingView], time: bool, other: bool) -> Option<Plot> {
    let trials: &[crate::report::view::SizingView] = &trials
        .iter()
        .cloned()
        .map(|mut t| {
            if other {
                t.objective = t.other;
            }
            t
        })
        .collect::<Vec<_>>();
    if trials.is_empty() {
        return None;
    }
    // C4: numeric values (a concurrency, a limit) sit at their own value on a zero-based axis,
    // the axis of throughput against concurrency; others at the order they were tried in.
    let numeric: Option<Vec<f64>> = trials
        .iter()
        .map(|t| {
            t.value
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
        })
        .collect();
    let xs: Vec<f64> = numeric
        .clone()
        .unwrap_or_else(|| (1..=trials.len()).map(|i| i as f64).collect());
    let pts = |feasible: bool| -> Vec<(f64, f64)> {
        let mut v: Vec<(f64, f64)> = trials
            .iter()
            .zip(&xs)
            .filter(|(t, _)| t.feasible == feasible)
            .map(|(t, x)| (*x, t.objective))
            .collect();
        if numeric.is_some() {
            v.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        v
    };
    // Each value's readout spans halfway to its neighbours.
    let mut sorted = xs.clone();
    sorted.sort_by(f64::total_cmp);
    let span = |x: f64| -> (f64, f64) {
        let i = sorted.iter().position(|v| *v == x).unwrap_or(0);
        let lo = if i == 0 {
            x - 0.5
        } else {
            (sorted[i - 1] + x) / 2.0
        };
        let hi = sorted.get(i + 1).map_or(x + 0.5, |n| (x + n) / 2.0);
        (lo, hi)
    };
    let top = trials.iter().map(|t| t.objective).fold(0.0, f64::max);
    let n = trials.len() as f64;
    let max_x = xs.iter().copied().fold(0.0, f64::max);
    let feasible = pts(true);
    // A single point draws no line: a dot then.
    let name = match (other, time) {
        (false, _) => tr("plot.sizing_feasible"),
        (true, true) => tr("metric.p99"),
        (true, false) => tr("metric.goodput"),
    };
    let mut lines = vec![if feasible.len() == 1 {
        Line::dots(name, "series-a", feasible)
    } else {
        Line::joined(name, "series-a", feasible)
    }];
    let infeasible = pts(false);
    if !infeasible.is_empty() {
        lines.push(Line::dots(tr("plot.sizing_infeasible"), "warn", infeasible));
    }
    let mut plot = Plot {
        x: if numeric.is_some() {
            Scale::zero_based(max_x * 1.05 + 0.5)
        } else {
            Scale {
                min: 0.5,
                max: n + 0.5,
                log: false,
            }
        },
        y: Scale::zero_based(top),
        step_w: 1.0,
        x_fmt: Unit::Count,
        y_fmt: if time { Unit::Ms } else { Unit::Rate },
        lines,
        bands: Vec::new(),
        rules: Vec::new(),
        notes: trials
            .iter()
            .zip(&xs)
            .map(|(t, x)| {
                let (lo, hi) = span(*x);
                (
                    lo,
                    hi,
                    trf(
                        "plot.sizing_note",
                        &[
                            &trf("plot.sizing_value", &[&t.value]),
                            &crate::ui::fmt::ratio(t.throttled_ratio),
                            &crate::ui::fmt::sig3(t.requests_per_op),
                        ],
                    ),
                )
            })
            .collect(),
        y2: None,
        strips: Vec::new(),
        fact: None,
    };
    if let Some((x, t)) = xs.iter().zip(trials).find(|(_, t)| t.chosen) {
        plot.rules.push(Rule::at_x(*x, "ok", t.value.clone()));
    }
    Some(plot)
}

/// Each run's short name (the end of its id, as the sidebar writes it), or every whole id when
/// two would read alike.
pub fn compact_run_labels(ms: &[&ProfileModel]) -> Vec<String> {
    let shorts: Vec<&str> = ms
        .iter()
        .map(|m| m.id.rsplit('-').next().unwrap_or(&m.id))
        .collect();
    let unique = (0..shorts.len()).all(|i| shorts[i + 1..].iter().all(|s| *s != shorts[i]));
    if unique {
        shorts.into_iter().map(str::to_owned).collect()
    } else {
        ms.iter().map(|m| m.id.clone()).collect()
    }
}

/// Several runs' series over time from their own start, one line each (`f` picks the
/// series; runs without it are left out).
fn overlay(
    ms: &[&ProfileModel],
    y_fmt: Unit,
    log: bool,
    f: impl Fn(&TimelineView) -> &[f64],
) -> Option<Plot> {
    let labels = compact_run_labels(ms);
    let with: Vec<(String, Vec<(f64, f64)>)> = ms
        .iter()
        .zip(labels)
        .map(|(m, label)| {
            let v = f(&m.timeline);
            let pts: Vec<(f64, f64)> = if v.len() == m.timeline.len() {
                series(&m.timeline, v)
                    .into_iter()
                    .filter(|p| !log || p.1 > 0.0)
                    .collect()
            } else {
                Vec::new()
            };
            (label, pts)
        })
        .collect();
    if with.iter().all(|(_, p)| p.is_empty()) {
        return None;
    }
    let w = ms.iter().map(|m| window(&m.timeline)).fold(0.0, f64::max);
    let ys = || with.iter().flat_map(|(_, p)| p.iter().map(|p| p.1));
    let top = ys().fold(0.0, f64::max);
    let y = if log {
        Scale::log(ys().fold(f64::INFINITY, f64::min), top)
    } else {
        Scale::zero_based(top)
    };
    Some(Plot::over_time(
        w,
        y,
        y_fmt,
        with.into_iter()
            .zip(SERIES.iter().cycle())
            .enumerate()
            .map(|(i, ((label, pts), tok))| Line::step(label, tok, pts).pattern(i))
            .collect(),
    ))
}

/// Several runs' goodput over time from their own start, one line each.
pub fn goodput_overlay(ms: &[&ProfileModel]) -> Option<Plot> {
    overlay(ms, Unit::Rate, false, |t| &t.goodput_ops_per_s)
}

/// Several runs' p99 over time on a log axis, one line each.
pub fn p99_overlay(ms: &[&ProfileModel]) -> Option<Plot> {
    overlay(ms, Unit::Ms, true, |t| &t.p99_ms)
}

/// Several runs' requests per second over time, one line each.
pub fn requests_overlay(ms: &[&ProfileModel]) -> Option<Plot> {
    overlay(ms, Unit::Rate, false, |t| &t.requests_per_s)
}

/// Several runs' latency distributions as tail plots, one line each.
pub fn tail_overlay(ms: &[&ProfileModel]) -> Option<Plot> {
    let labels = compact_run_labels(ms);
    let series: Vec<(String, &LatencyCdf)> = labels
        .into_iter()
        .zip(ms.iter())
        .map(|(l, m)| (l, &m.cdf))
        .collect();
    tail(&series, None)
}

/// The operations in each stage over the run, stacked: their sum is the operations in flight
/// (14.0). What each interval held is in the readout.
pub fn stage_timeline(v: &[crate::report::insight::StageInterval], window_s: f64) -> Option<Plot> {
    use crate::report::insight::STAGES;
    let names = STAGES.map(|s| (crate::ui::i18n::stage(s), crate::ui::kit::stage_token(s)));
    let rows: Vec<_> = (v.iter())
        .map(|t| (t.t_s, t.len_s, t.ops_in_stage.clone()))
        .collect();
    stacked_over_time(&names, &rows, window_s)
}

/// The units of work in progress, by what each waits for (18.0).
pub fn unit_pace(p: &crate::report::units::UnitPace, window_s: f64) -> Option<Plot> {
    let names = [
        (tr("units.storage").to_owned(), "stage-server"),
        (tr("units.retry").to_owned(), "stage-retry"),
        (tr("units.own").to_owned(), "stage-client"),
    ];
    let rows: Vec<_> = (p.intervals.iter())
        .map(|t| {
            let v = vec![t.storage_count, t.retry_count, t.own_count];
            (t.t_s, t.len_s, v)
        })
        .collect();
    stacked_over_time(&names, &rows, window_s)
}

/// Counts that add up, by name and color, over intervals: `(start, length, one per name)`.
fn stacked_over_time(
    names: &[(String, &'static str)],
    v: &[(f64, f64, Vec<f64>)],
    window_s: f64,
) -> Option<Plot> {
    if v.len() < 2 {
        return None;
    }
    let total = |t: &(f64, f64, Vec<f64>)| t.2.iter().sum::<f64>();
    let top = v.iter().map(total).fold(0.0, f64::max);
    if top <= 0.0 {
        return None;
    }
    let mut below = vec![0.0f64; v.len()];
    let mut bands = Vec::new();
    // What never holds a hundredth of them draws nothing.
    let used: Vec<usize> = (0..names.len())
        .filter(|k| v.iter().any(|t| t.2[*k] >= top * 0.01))
        .collect();
    for k in &used {
        let pts = v
            .iter()
            .zip(&mut below)
            .map(|(t, b)| {
                let lo = *b;
                *b += t.2[*k];
                (t.0, lo, *b)
            })
            .collect();
        bands.push(Band {
            label: names[*k].0.clone(),
            token: names[*k].1,
            pts,
            step: true,
            alpha: 0.85,
        });
    }
    let mut plot = Plot::over_time(window_s, Scale::zero_based(top), Unit::Count, Vec::new());
    plot.step_w = v.last().map_or(1.0, |t| t.1);
    plot.bands = bands;
    plot.notes = v
        .iter()
        .map(|t| {
            let parts: Vec<String> = used
                .iter()
                .filter(|k| t.2[**k] >= 0.05)
                .map(|k| format!("{} {}", names[*k].0, crate::ui::fmt::sig3(t.2[*k])))
                .collect();
            (t.0, t.0 + t.1, parts.join(" · "))
        })
        .collect();
    // Where most of the time went.
    plot.fact = used
        .iter()
        .map(|k| (*k, v.iter().map(|t| t.2[*k] * t.1).sum::<f64>()))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(k, sum)| {
            let all: f64 = v.iter().map(|t| total(t) * t.1).sum();
            trf(
                "chart.fact_stage",
                &[&names[k].0, &crate::ui::fmt::ratio(sum / all.max(1e-9))],
            )
        });
    Some(plot)
}

/// What the in-flight curve says: a knee, still rising, or that the run cannot tell.
pub fn inflight_fact(c: &crate::report::insight::InflightCurve) -> String {
    match (c.knee_count, c.still_rising) {
        (Some(k), _) => trf("chart.fact_knee", &[&k]),
        (None, true) => tr("chart.fact_no_knee").to_owned(),
        (None, false) => tr("chart.fact_knee_unknown").to_owned(),
    }
}

/// What more requests in flight bought: requests served per second at each level, and the
/// median time to first byte there; the knee ruled on both (14.0).
pub fn inflight_curve(c: &crate::report::insight::InflightCurve) -> (Option<Plot>, Option<Plot>) {
    let held: Vec<u64> = c
        .points
        .iter()
        .map(|p| (p.held_s * 1e3).round() as u64)
        .collect();
    let top = c.points.iter().map(|p| p.inflight_count).max().unwrap_or(1) as f64;
    let of = |label: &str, token: &'static str, unit: Unit, pts: Vec<(f64, f64)>, w: Vec<u64>| {
        let hi = pts.iter().map(|p| p.1).fold(0.0, f64::max);
        (pts.len() > 2 && hi > 0.0).then(|| Plot {
            x: Scale::zero_based(top + 1.0),
            y: Scale::zero_based(hi),
            step_w: 1.0,
            x_fmt: Unit::Count,
            y_fmt: unit,
            lines: vec![Line::dots(label, token, pts).weighted(&w)],
            bands: Vec::new(),
            rules: c
                .knee_count
                .map(|k| Rule::at_x(k as f64, "warn", trf("plot.knee", &[&k])))
                .into_iter()
                .collect(),
            notes: Vec::new(),
            y2: None,
            strips: Vec::new(),
            fact: Some(inflight_fact(c)),
        })
    };
    let served = c
        .points
        .iter()
        .map(|p| (p.inflight_count as f64, p.served_per_s))
        .collect();
    let (pts, w): (Vec<_>, Vec<_>) = c
        .points
        .iter()
        .zip(&held)
        .filter_map(|(p, h)| p.ttfb_p50_ms.map(|v| ((p.inflight_count as f64, v), *h)))
        .unzip();
    (
        of(
            tr("plot.served"),
            "series-a",
            Unit::Rate,
            served,
            held.clone(),
        ),
        of(tr("plot.ttfb_typical"), "stage-server", Unit::Ms, pts, w),
    )
}

/// The connections as lanes over the run: when each was dialed, busy and idle, in the order of
/// their first request (14.0).
pub fn conn_lanes(c: &crate::report::insight::Connections, window_s: f64) -> Option<Plot> {
    if c.lanes.is_empty() {
        return None;
    }
    let n = c.lanes.len() as f64;
    // Spans as one step band: between two of them the band has no height.
    let band = |label: &str, token: &'static str, of: &dyn Fn(usize) -> Vec<(f64, f64)>| {
        (0..c.lanes.len())
            .filter_map(|i| {
                let y = n - i as f64 - 1.0;
                let mut pts = Vec::new();
                for (a, b) in of(i) {
                    pts.push((a, y + 0.12, y + 0.88));
                    pts.push((b, y, y));
                }
                (!pts.is_empty()).then_some(pts)
            })
            .enumerate()
            .map(|(k, pts)| Band {
                // One legend entry for all lanes.
                label: if k == 0 {
                    label.to_owned()
                } else {
                    String::new()
                },
                token,
                pts,
                step: true,
                alpha: 0.85,
            })
            .collect::<Vec<Band>>()
    };
    let mut plot = Plot::over_time(
        window_s,
        Scale {
            min: 0.0,
            max: n,
            log: false,
        },
        Unit::Count,
        Vec::new(),
    );
    plot.bands = band(tr("plot.conn_busy"), "series-a", &|i| {
        c.lanes[i].busy_s.clone()
    });
    plot.bands
        .extend(band(tr("plot.conn_dial"), "stage-connect", &|i| {
            c.lanes[i].dial_s.clone()
        }));
    plot.fact = Some(trf(
        "chart.fact_conns",
        &[&c.connections_count, &crate::ui::fmt::ratio(c.busy_ratio)],
    ));
    Some(plot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::chart::Mark;

    /// Three 1 s intervals: `(attempted, goodput, throttled responses, failures, operations)`.
    fn tl(rows: &[(f64, f64, u64, u64, u64)]) -> TimelineView {
        let n = rows.len();
        TimelineView {
            t_s: (0..n).map(|i| i as f64).collect(),
            len_s: vec![1.0; n],
            ops_per_s: rows.iter().map(|r| r.0).collect(),
            goodput_ops_per_s: rows.iter().map(|r| r.1).collect(),
            mib_per_s: rows.iter().map(|r| r.0 / 10.0).collect(),
            p50_ms: vec![5.0; n],
            p90_ms: vec![30.0; n],
            p99_ms: vec![50.0; n],
            p999_ms: vec![80.0; n],
            max_ms: vec![120.0; n],
            ops_count: rows.iter().map(|r| r.4).collect(),
            throttled_count: rows.iter().map(|r| r.2).collect(),
            errors_count: rows.iter().map(|r| r.3).collect(),
            requests_per_s: rows.iter().map(|r| r.0 * 1.1).collect(),
            retries_count: rows.iter().map(|r| r.2).collect(),
            inflight_peak_count: vec![4; n],
            new_connections_count: vec![0; n],
            cpu_ratio: Vec::new(),
            missed_arrivals_count: vec![0; n],
            drain: None,
            verb: None,
        }
    }

    /// `#rrggbb` → linear RGB.
    fn linear(hex: &str) -> [f64; 3] {
        let h = hex.trim_start_matches('#');
        let c = |i: usize| {
            let v = u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        [c(0), c(2), c(4)]
    }

    fn luminance(hex: &str) -> f64 {
        let [r, g, b] = linear(hex);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// CIELAB of linear RGB (D65).
    fn lab([r, g, b]: [f64; 3]) -> [f64; 3] {
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
        let f = |t: f64| {
            if t > 0.008856 {
                t.cbrt()
            } else {
                7.787 * t + 16.0 / 116.0
            }
        };
        let (fx, fy, fz) = (f(x), f(y), f(z));
        [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
    }

    /// The colour as a deuteranope sees it (Machado et al. 2009, severity 1), in CIELAB.
    fn deuteranope(hex: &str) -> [f64; 3] {
        const M: [[f64; 3]; 3] = [
            [0.367322, 0.860646, -0.227968],
            [0.280085, 0.672501, 0.047413],
            [-0.011820, 0.042940, 1.968881],
        ];
        let c = linear(hex);
        let s = |i: usize| (M[i][0] * c[0] + M[i][1] * c[1] + M[i][2] * c[2]).clamp(0.0, 1.0);
        lab([s(0), s(1), s(2)])
    }

    #[test]
    fn the_palette_reads_apart_for_a_deuteranope_and_at_three_to_one() {
        let theme: serde_json::Value = serde_json::from_str(include_str!("theme.json")).unwrap();
        // Colours that sit side by side in one chart: the stages of a bar, the runs of
        // Compare, the quantiles of the latency chart, the semantic tones.
        let groups: [&[&str]; 4] = [
            &[
                "stage-queue",
                "stage-cache",
                "stage-connect",
                "stage-upload",
                "stage-server",
                "stage-download",
                "stage-stall",
                "stage-retry",
                "stage-client",
            ],
            &SERIES,
            &["series-a", "stage-server", "stage-stall"],
            &["warn", "crit", "ok", "inconclusive"],
        ];
        for mode in ["light", "dark"] {
            let c = &theme["cssVars"][mode];
            let hex = |k: &str| c[k].as_str().unwrap_or_else(|| panic!("{mode}: no {k}"));
            let bg = luminance(hex("background"));
            for g in groups {
                for (i, a) in g.iter().enumerate() {
                    // WCAG 1.4.11: graphics at least 3:1 against the background.
                    let l = luminance(hex(a));
                    let ratio = (l.max(bg) + 0.05) / (l.min(bg) + 0.05);
                    assert!(ratio >= 3.0, "{mode} {a}: {ratio:.2}:1 on the background");
                    for b in &g[i + 1..] {
                        let (x, y) = (deuteranope(hex(a)), deuteranope(hex(b)));
                        let d = (0..3).map(|k| (x[k] - y[k]).powi(2)).sum::<f64>().sqrt();
                        assert!(d >= 10.0, "{mode} {a}/{b}: ΔE {d:.1} for a deuteranope");
                    }
                }
            }
        }
    }

    #[test]
    fn problems_have_their_own_axis_and_the_requests_chart_draws_requests_alone() {
        let t = tl(&[
            (100.0, 100.0, 0, 0, 100),
            (100.0, 60.0, 1, 0, 100),
            (100.0, 60.0, 900, 40, 100),
        ]);
        let rq = requests(&t).unwrap();
        assert_eq!(
            rq.lines.len(),
            1,
            "requests alone: problems are flat on its axis"
        );
        let pr = problems(&t).unwrap();
        let by = |l: &str| pr.lines.iter().find(|x| x.label == l).unwrap();
        // One 429 and nine hundred are not the same line.
        let th = by(tr("plot.throttled_responses"));
        assert_eq!(th.mark, crate::ui::chart::Mark::Step);
        assert_eq!(th.token, "warn");
        assert_eq!(th.pts[1], (1.0, 1.0));
        assert_eq!(th.pts[2], (2.0, 900.0));
        let failed = by(tr("plot.failed_ops"));
        assert_eq!(failed.token, "crit");
        assert_eq!(failed.pts[2], (2.0, 40.0));
        assert_eq!(by(tr("plot.retries")).token, "stage-retry");
        // Its own axis: the most problems per second, not the requests.
        assert!(pr.y.max >= 900.0 && pr.y.max < 1100.0, "{:?}", pr.y);
        // A quiet run draws no problems chart, and only what happened otherwise.
        let quiet = tl(&[(10.0, 10.0, 0, 0, 10), (10.0, 10.0, 0, 0, 10)]);
        assert!(problems(&quiet).is_none());
        let mut failing = quiet.clone();
        failing.errors_count = vec![0, 3];
        let p = problems(&failing).unwrap();
        assert_eq!(p.lines.len(), 1);
        assert_eq!(p.lines[0].label, tr("plot.failed_ops"));
    }

    #[test]
    fn throughput_is_mib_per_second_per_interval() {
        let t = tl(&[(100.0, 100.0, 0, 0, 100), (50.0, 50.0, 0, 0, 50)]);
        let p = throughput(&t).unwrap();
        assert_eq!(p.y_fmt, Unit::MibRate);
        assert_eq!(p.lines[0].pts, vec![(0.0, 10.0), (1.0, 5.0)]);
        let mut none = t.clone();
        none.mib_per_s = vec![0.0, 0.0];
        assert!(throughput(&none).is_none());
    }

    #[test]
    fn hot_keys_are_bars_of_their_share_of_the_throttling() {
        let mut run = crate::report::fixture::run();
        let hk = |key: &str, share: f64, throttle: f64| crate::model::HotKey {
            key: key.into(),
            requests_count: 10,
            share_ratio: share,
            throttle_share_ratio: throttle,
        };
        run.report.dimensions.hot_keys = vec![hk("a", 0.5, 0.1), hk("b", 0.2, 0.8)];
        let m = crate::ui::data::of_run(&run);
        let (throttle, bars) = hot_key_bars(&m);
        assert!(throttle);
        assert_eq!(
            bars,
            vec![
                ("b".to_owned(), 0.2, Some(0.8)),
                ("a".to_owned(), 0.5, Some(0.1))
            ]
        );
        // Nothing throttled (repeated reads): the share of the requests instead.
        run.report.dimensions.hot_keys = vec![hk("a", 0.5, 0.0), hk("b", 0.2, 0.0)];
        let (throttle, bars) = hot_key_bars(&crate::ui::data::of_run(&run));
        assert!(!throttle);
        assert_eq!(bars[0], ("a".to_owned(), 0.5, None));
    }

    #[test]
    fn the_inflight_chart_draws_new_connections_and_the_cpu_has_its_own_axis() {
        let mut t = tl(&[(10.0, 10.0, 0, 0, 10), (10.0, 10.0, 0, 0, 10)]);
        assert_eq!(inflight(&t).unwrap().lines.len(), 1, "nothing dialed");
        assert!(cpu(&t).is_none());
        t.new_connections_count = vec![16, 0];
        t.cpu_ratio = vec![Some(2.5), None];
        let p = inflight(&t).unwrap();
        assert_eq!(p.lines.len(), 2, "CPU is not drawn on the in-flight axis");
        let conns = &p.lines[1];
        assert_eq!(conns.label, tr("plot.new_connections"));
        assert_eq!(conns.mark, crate::ui::chart::Mark::Step);
        assert_eq!(conns.pts[0], (0.0, 16.0));
        assert!(p.y.max >= 16.0);
        assert!(p.summary("In flight").contains('4'), "{}", p.summary("x"));
        let c = cpu(&t).unwrap();
        assert_eq!(c.lines[0].pts[0], (0.0, 2.5));
        assert!(c.y.max < 16.0, "its own axis: {:?}", c.y);
        // A ceiling ruled on it, the axis grown to show it.
        let r = with_rule(p, 40.0, "warn", "limit 40".into());
        assert_eq!(r.rules[0].y, Some(40.0));
        assert!(r.y.max >= 40.0);
    }

    #[test]
    fn p999_is_dashed_and_the_max_drawn_faint() {
        let t = tl(&[(2000.0, 2000.0, 0, 0, 2000), (2000.0, 2000.0, 0, 0, 2000)]);
        let p = latency(&t, &[]).unwrap();
        let by = |l: &str| p.lines.iter().find(|x| x.label == l).unwrap();
        assert!(by("p99.9").dashed && !by("p99").dashed);
        let max = by(tr("plot.max"));
        assert!(max.faint);
        assert_eq!(max.pts[0], (0.0, 120.0));
        assert!(p.y.max >= 120.0);
        // Missed arrivals are a problem per second of their own.
        let mut t = t;
        t.missed_arrivals_count = vec![0, 7];
        let pr = problems(&t).unwrap();
        assert!(
            pr.lines
                .iter()
                .any(|l| l.label == tr("plot.missed") && l.pts[1].1 == 7.0)
        );
        // Goodput read as throughput on the right.
        let g = with_throughput_axis(goodput(&t).unwrap(), 0.5);
        assert!(
            crate::ui::chart::readout_at(&g, 0.5).contains("1000"),
            "{}",
            crate::ui::chart::readout_at(&g, 0.5)
        );
    }

    #[test]
    fn the_timeline_shades_only_the_intervals_with_throttled_responses() {
        let t = tl(&[
            (100.0, 100.0, 0, 0, 100),
            (80.0, 80.0, 4, 0, 80),
            (90.0, 90.0, 0, 0, 90),
        ]);
        let p = goodput(&t).unwrap();
        assert_eq!(p.lines.len(), 1, "no failures: no attempted line");
        // A strip along the top, not a band over the series (C0).
        assert!(p.bands.is_empty());
        assert_eq!(p.strips.len(), 1, "no errors, no error strip");
        let s = &p.strips[0];
        assert_eq!(s.label, tr("plot.throttled_responses"));
        assert_eq!(s.spans.len(), 1, "a clean interval draws nothing");
        // 4 of 88 requests in the second interval.
        assert_eq!((s.spans[0].0, s.spans[0].1), (1.0, 2.0));
        assert!((s.spans[0].2 - 4.0 / 88.0).abs() < 1e-9, "{:?}", s.spans);
        // The screen reader hears where it was throttled.
        let a11y = p.summary("Goodput");
        assert!(
            a11y.contains(&trf("chart.fact_throttled", &[&1, &3])),
            "{a11y}"
        );
        assert!(goodput(&TimelineView::default()).is_none());
        assert_eq!(inflight(&t).unwrap().lines[0].pts[0], (0.0, 4.0));
        // Throttled responses, per second.
        let th = throttled_rate(&t).unwrap();
        assert_eq!(th.lines[0].pts[1], (1.0, 4.0));
        // Requests per second; the retries and the throttled responses on their own axis.
        let rq = requests(&t).unwrap();
        assert_eq!(rq.lines.len(), 1);
        assert!((rq.lines[0].pts[0].1 - 110.0).abs() < 1e-9);
        assert!(rq.summary("Requests").contains("Requests"));
        let pr = problems(&t).unwrap();
        assert_eq!(pr.lines.len(), 2);
        assert_eq!(pr.lines[0].pts[1], (1.0, 4.0));
        assert_eq!(pr.lines[1].label, tr("plot.throttled_responses"));
    }

    #[test]
    fn goodput_is_drawn_over_the_faint_attempted_rate() {
        let t = tl(&[(100.0, 100.0, 0, 0, 100), (100.0, 60.0, 0, 40, 100)]);
        let p = goodput(&t).unwrap();
        assert_eq!(p.lines.len(), 2);
        assert_eq!(p.lines[0].label, tr("metric.goodput"));
        assert!(!p.lines[0].faint);
        assert_eq!(p.lines[0].pts[1], (1.0, 60.0));
        assert_eq!(p.lines[1].label, tr("plot.attempted"));
        assert!(p.lines[1].faint);
        assert_eq!(p.lines[1].pts[1], (1.0, 100.0));
        assert_eq!(p.strips.len(), 1, "the failures are marked");
        assert_eq!(p.strips[0].token, "crit");
        // The screen reader hears the goodput's range, not the attempted rate's.
        let s = p.summary("Goodput");
        assert!(s.starts_with("Goodput"), "{s}");
        assert!(s.contains("60") && s.contains("100/s"), "{s}");
    }

    #[test]
    fn quantiles_of_intervals_with_too_few_operations_are_muted() {
        // 2 000 operations: p99 holds (≥ 1 000), p99.9 does not (< 10 000); 25: only p50
        // (≥ 20).
        let t = tl(&[(2000.0, 2000.0, 0, 0, 2000), (25.0, 25.0, 0, 0, 25)]);
        let p = latency(&t, &[]).unwrap();
        let by = |l: &str| p.lines.iter().find(|x| x.label == l).unwrap();
        assert_eq!(by("p50").weak, vec![false, false]);
        assert_eq!(by("p99").weak, vec![false, true]);
        assert_eq!(by("p99.9").weak, vec![true, true]);
        assert_eq!(
            p.note_at(1.5),
            Some(trf("plot.too_few", &[&25, &"p99"]).as_str())
        );
        assert_eq!(
            p.note_at(0.5),
            Some(trf("plot.too_few", &[&2000, &"p99.9"]).as_str())
        );
        let r = crate::ui::chart::readout_at(&p, 1.5);
        assert!(r.contains("n=25, too few for p99"), "{r}");
    }

    #[test]
    fn a_quantile_with_too_few_operations_per_interval_is_drawn_per_merged_window() {
        let t = tl(&[(950.0, 950.0, 0, 0, 950); 4]);
        let m = crate::report::charts::MergedQuantile {
            q: 0.99,
            window_s: 2.0,
            t_s: vec![0.0, 2.0],
            len_s: vec![2.0, 2.0],
            latency_ms: vec![60.0, 70.0],
            ops_count: vec![1900, 1900],
            exact: true,
        };
        let p = latency(&t, &[m]).unwrap();
        let label = trf("plot.q_per", &[&"p99", &"2 s"]);
        let p99 = p.lines.iter().find(|l| l.label == label).unwrap();
        // Each window holds until the next; the last until the window's end.
        assert_eq!(p99.pts, vec![(0.0, 60.0), (2.0, 70.0), (4.0, 70.0)]);
        assert!(p99.weak.iter().all(|w| !w), "{:?}", p99.weak);
        assert!(!p.lines.iter().any(|l| l.label == "p99"));
        assert_eq!(
            crate::ui::chart::readout_at(&p, 3.0).matches("70").count(),
            1
        );
        // p99.9 has no merged window: still per interval, muted.
        assert!(by_label(&p, "p99.9").weak.iter().all(|w| *w));
        // The screen reader hears the worst p99 and when.
        let a11y = p.summary("Latency");
        assert!(
            a11y.contains(&trf("chart.fact_peak", &[&label, &"70.0 ms", &"2.00 s"])),
            "{a11y}"
        );
    }

    fn by_label<'a>(p: &'a Plot, l: &str) -> &'a Line {
        p.lines.iter().find(|x| x.label == l).unwrap()
    }

    #[test]
    fn compare_draws_each_run_in_its_own_dash_pattern() {
        let mut run = crate::report::fixture::run();
        let a = crate::ui::data::of_run(&run);
        run.report.run.id = "b".into();
        let b = crate::ui::data::of_run(&run);
        let c = crate::ui::data::of_run(&run);
        if let Some(p) = goodput_overlay(&[&a, &b, &c]) {
            let pats: Vec<usize> = p.lines.iter().map(|l| l.pattern).collect();
            assert_eq!(pats, vec![0, 1, 2]);
        } else {
            panic!("the fixture has a timeline");
        }
    }

    #[test]
    fn the_stages_by_api_say_which_stage_took_each_apis_tail() {
        let a = crate::report::charts::ApiStages {
            api: "HeadObject".into(),
            requests_count: 900,
            p99_ms: 80.0,
            tail_ms: vec![("connect", 10.0), ("ttfb", 70.0)],
        };
        let s = stages_by_api_summary(&[a]);
        let row = trf(
            "plot.api_tail_a11y",
            &[
                &"HeadObject",
                &crate::ui::fmt::dur_ms(80.0),
                &format!(
                    "{} {}",
                    crate::ui::i18n::tr_dyn("req.ttfb").unwrap_or("ttfb"),
                    crate::ui::fmt::ratio(70.0 / 80.0)
                ),
            ],
        );
        assert!(s.contains(&row), "{s}");
    }

    #[test]
    fn the_queueing_evidence_weighs_each_level_by_its_requests() {
        let q = QueueingView {
            levels: vec![(1, 10, 10.0), (4, 1000, 10.5), (8, 5, 21.0)],
            service_ms: 10.0,
            servers_count: 4,
        };
        let p = queueing(&q).unwrap();
        let dots = &p.lines[0];
        assert!(dots.dot_radius(1) > dots.dot_radius(0));
        assert!(dots.dot_radius(0) > dots.dot_radius(2));
        let fit = &p.lines[1];
        assert_eq!(fit.pts.last(), Some(&(8.0, 20.0)));
        assert_eq!(p.rules[0].x, Some(4.0));
        assert!(
            p.summary("x").contains(&crate::ui::fmt::dur_ms(20.0)),
            "{}",
            p.summary("x")
        );
    }

    #[test]
    fn a_time_varying_limit_rules_its_change_points() {
        let t = tl(&[(100.0, 100.0, 0, 0, 100); 4]);
        let s = LimitSegments {
            change_points_s: vec![2.0],
            segments: vec![(0.0, 2.0, 200.0), (2.0, 4.0, 80.0)],
        };
        let p = with_segments(requests(&t).unwrap(), &s, true);
        assert_eq!(p.rules[0].x, Some(2.0));
        assert!(p.rules[0].label.contains("80"), "{:?}", p.rules);
        let seg = p.lines.last().unwrap();
        assert_eq!(seg.pts, vec![(0.0, 200.0), (2.0, 80.0), (4.0, 80.0)]);
        assert!(p.y.max >= 200.0);
        let a11y = p.summary("Requests");
        assert!(a11y.contains("200/s → 80.0/s"), "{a11y}");
    }

    #[test]
    fn the_heatmap_key_spans_the_fewest_to_the_most_in_a_cell() {
        let h = Heat {
            bucket_s: 1.0,
            bounds_ms: vec![0.0, 1.0, 10.0],
            counts: vec![vec![0, 3, 0], vec![0, 7, 40]],
            max: 40,
            span_s: 2.0,
            fine: true,
        };
        assert_eq!(heat_legend(&h), (3, 40));
        assert_eq!(heat_legend(&Heat::default()), (0, 0));
    }

    #[test]
    fn a_distribution_is_a_tail_plot_on_log_axes_with_its_quantiles_ruled() {
        let c = LatencyCdf {
            pts: vec![(1.0, 0.5), (10.0, 0.99), (40.0, 0.999), (260.0, 1.0)],
            exact: true,
        };
        let p = tail(
            &[("a".into(), &c)],
            Some(Marks {
                p50_ms: 1.0,
                p99_ms: 10.0,
                p999_ms: 40.0,
            }),
        )
        .unwrap();
        assert!(p.x.log && p.y.log);
        assert_eq!((p.y.min, p.y.max), (TAIL_FLOOR, 1.0));
        assert_eq!(p.y_fmt, Unit::Tail);
        // Every operation is at least as slow as the fastest; the slowest 0.1 % reach 260 ms.
        let pts = &p.lines[0].pts;
        assert_eq!(pts[0], (1.0, 1.0));
        assert!((pts[1].1 - 0.5).abs() < 1e-9);
        let last = pts.last().unwrap();
        assert_eq!(last.0, 260.0);
        assert!((last.1 - 0.001).abs() < 1e-9);
        assert_eq!(p.lines[0].mark, Mark::Line);
        let labels: Vec<&str> = p.rules.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["p50", "p99", "p99.9"]);
        assert!(tail(&[("a".into(), &LatencyCdf::default())], None).is_none());
        assert_eq!(Marks::of(&c).p999_ms, 40.0);
        // The axis reads in plain percentages.
        assert_eq!(crate::ui::chart::tail_share(1e-4), "0.01%");
        assert_eq!(crate::ui::chart::tail_share(1.0), "100%");
        assert_eq!(crate::ui::chart::tail_share(0.0347), "3.47%");
    }

    #[test]
    fn the_concurrency_evidence_shades_the_limit_interval() {
        use crate::report::view::LevelPoint;
        let c = ConcurrencyView {
            served_per_s: vec![(8, 400.0), (24, 1200.0), (30, 1190.0)],
            held_s: vec![0.1, 9.0, 3.0],
            levels: (1..=40)
                .map(|i| LevelPoint {
                    inflight_count: i,
                    requests_count: 100,
                    throttled_ratio: if i > 24 { 0.4 } else { 0.0 },
                })
                .collect(),
            ceiling: Some((24.0, 22.0, 26.0)),
            confidence: Confidence::High,
        };
        let p = concurrency(&c).unwrap();
        assert_eq!(p.lines[0].mark, Mark::Dots);
        assert_eq!(p.lines[0].pts.len(), 40);
        assert_eq!(p.bands[0].pts[0].0, 22.0);
        assert_eq!(p.bands[0].pts[1].0, 26.0);
        assert_eq!(p.rules[0].x, Some(24.0));
        assert!(p.x.max >= 41.0);
        // C4: what was served at each level weighs by the time the run held it, so a level
        // passed through in a tenth of a second reads as a speck.
        let served = &p.lines[1];
        assert_eq!(served.pts.len(), 3);
        assert!(served.dot_radius(0) < 1.5, "{}", served.dot_radius(0));
        assert_eq!(served.dot_radius(1), 4.0);
        assert!(served.dot_radius(2) < served.dot_radius(1));
    }

    #[test]
    fn the_prove_chart_narrows_around_the_estimate() {
        let pair = |i: usize, baseline: f64, candidate: f64, ops_count: u64| AbPair {
            baseline,
            candidate,
            ops_count,
            resolution: 0.0,
            candidate_first: i % 2 == 1,
        };
        let ab: Vec<AbPair> = (0..6)
            .map(|i| pair(i, 100.0 + i as f64, 120.0 + (i % 3) as f64, 10_000))
            .collect();
        let p = prove(&ab, ProveObjective::Goodput, 6).unwrap();
        let est = &p.lines[0].pts;
        let dots = &p.lines[1].pts;
        assert_eq!((est.len(), dots.len()), (6, 6));
        assert!((dots[0].1 - 0.2).abs() < 1e-9);
        let band = &p.bands[1].pts;
        let w = |i: usize| band[i].2 - band[i].1;
        assert!(w(5) < w(1));
        assert!(band[5].1 > 0.0, "six clear pairs exclude no change");
        assert_eq!(p.rules[0].y, Some(0.0));
        assert!(p.y.min <= 0.0 && p.y.max >= 0.2);
        // p99: lower is better; each dot is still candidate / baseline − 1.
        let q = prove(&[pair(0, 50.0, 40.0, 10_000)], ProveObjective::P99, 6).unwrap();
        assert!((q.lines[1].pts[0].1 + 0.2).abs() < 1e-9);
        assert!(prove(&[], ProveObjective::Goodput, 6).is_none());
        // The band is the verdict's interval: the one of the prove's plan.
        let planned = crate::app::prove::convergence(ProveObjective::Goodput, &ab, 6);
        assert_eq!(band[5].1, planned[5].interval.low);
        let longer = prove(&ab, ProveObjective::Goodput, 12).unwrap();
        let wide = &longer.bands[1].pts;
        assert!(wide[5].2 - wide[5].1 > w(5), "a longer plan, a wider look");
        // Few operations per trial: the noise floor is their resolution, as in the verdict.
        let few: Vec<AbPair> = [
            (37.0, 36.0),
            (37.0, 35.0),
            (37.0, 37.0),
            (38.0, 37.0),
            (37.0, 35.0),
        ]
        .iter()
        .enumerate()
        .map(|(i, (a, b))| pair(i, *a, *b, 35))
        .collect();
        let f = prove(&few, ProveObjective::Goodput, 6).unwrap();
        let last = f.bands[1].pts.last().unwrap();
        assert!(last.1 < 0.0 && last.2 > 0.0, "{last:?}");
    }

    #[test]
    fn the_sizing_sweep_marks_the_knee_and_the_infeasible_values() {
        use crate::report::view::SizingView;
        let t = |v: &str, o: f64, feasible: bool, chosen: bool| SizingView {
            value: v.into(),
            objective: o,
            other: 20.0,
            requests_per_op: 1.0,
            throttled_ratio: 0.0,
            feasible,
            chosen,
        };
        let p = sizing(
            &[
                t("8", 100.0, true, false),
                t("16", 180.0, true, true),
                t("32", 90.0, false, false),
            ],
            false,
            false,
        )
        .unwrap();
        // C4: numeric values sit at their own value on a zero-based axis, the axis of
        // throughput against concurrency, so the knee lines up with the fitted limit.
        assert_eq!(p.lines[0].pts, vec![(8.0, 100.0), (16.0, 180.0)]);
        assert_eq!(p.lines[1].pts, vec![(32.0, 90.0)]);
        assert_eq!(p.x.min, 0.0);
        assert!(p.x.max >= 32.0);
        assert_eq!(p.rules[0].x, Some(16.0));
        assert_eq!(p.rules[0].label, "16");
        assert!(p.note_at(31.0).unwrap().contains("32"));
        assert!(p.note_at(9.0).unwrap().contains("8"));
        assert!(sizing(&[], false, false).is_none());
        // Values that are not numbers keep the order they were tried in.
        let p = sizing(
            &[t("4MiB", 100.0, true, false), t("16MiB", 120.0, true, true)],
            false,
            false,
        )
        .unwrap();
        assert_eq!(p.lines[0].pts, vec![(1.0, 100.0), (2.0, 120.0)]);
        assert_eq!(p.rules[0].x, Some(2.0));
    }

    /// C7: the tail of each verb beside every operation's.
    #[test]
    fn the_tail_is_overlaid_by_verb() {
        let mut run = crate::report::fixture::run();
        run.ops[1].verb = std::borrow::Cow::Borrowed("write");
        let v = |verb: &str, n: u64| crate::trace::VerbInterval {
            verb: verb.into(),
            ops_count: n,
            ok_ops_count: n,
            ..Default::default()
        };
        let m = crate::ui::data::of_run(&run);
        assert!(verb_tails(&m).is_empty(), "one verb: no overlay");
        run.report.timeline[0].verbs = vec![v("read.range", 5), v("write", 3)];
        let m = crate::ui::data::of_run(&run);
        let t = verb_tails(&m);
        let labels: Vec<&str> = t.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(labels, ["read.range", "write"]);
        // Each verb's own operations: the write is the 900 ms one.
        let slowest = |c: &LatencyCdf| c.tail().iter().map(|p| p.0).fold(0.0, f64::max);
        assert!(slowest(&t[0].1) < 100.0, "{:?}", t[0].1.tail());
        assert!(slowest(&t[1].1) > 800.0, "{:?}", t[1].1.tail());
    }

    /// C7: arrivals that never started make the tail a lower bound up to their share.
    #[test]
    fn an_open_loop_tail_shades_what_never_started() {
        let m = crate::ui::data::of_run(&crate::report::fixture::run());
        let p = own_tail(&m).unwrap();
        assert!(with_never_started(p.clone(), 0, 1000).bands.is_empty());
        let q = with_never_started(p, 30, 1000);
        let b = &q.bands[0];
        assert_eq!(b.token, "inconclusive");
        assert_eq!(b.pts.first().map(|x| (x.1, x.2)), Some((TAIL_FLOOR, 0.03)));
        assert_eq!(b.pts.first().map(|x| x.0), Some(q.x.min));
        assert_eq!(b.pts.last().map(|x| x.0), Some(q.x.max));
        let fact = q.fact.unwrap();
        assert!(
            fact.contains(&trf("chart.fact_never_started", &[&"3%"])),
            "{fact}"
        );
    }

    /// C6: Compare's change by stage says which stage moved, in time per operation.
    #[test]
    fn the_stage_changes_name_each_stage_and_its_change_per_operation() {
        use crate::report::charts::StageChange;
        let c = |k: &str, base_ms: f64, ms: f64| StageChange {
            key: k.into(),
            base_ms,
            ms,
        };
        let s = stage_change_summary("b", &[c("server", 30.0, 18.0), c("connect", 2.0, 5.0)]);
        let server = crate::ui::i18n::tr_dyn("stage.server").unwrap();
        assert!(s.contains(&format!("{server} −12.0 ms")), "{s}");
        assert!(s.contains("+3.00 ms"), "{s}");
        assert!(s.starts_with(&trf("compare.stage_change_a11y", &[&"b", &""])[..4]));
    }
}
