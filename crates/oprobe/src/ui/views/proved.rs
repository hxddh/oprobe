//! A prove's explanation (14.0): each step of a proof of the whole operator with what it
//! brought, the time of each stage before and after, and the sizing curves.

use nsh_core::prelude::*;

use crate::app::ProveObjective;
use crate::app::prove::{ArmMeans, ProveStep, StageDelta, StepOutcome};
use crate::report::view::SizingView;
use crate::ui::chart::Unit;
use crate::ui::chart::chart;
use crate::ui::i18n::{core_text, finding_title, stage, tr, trf};
use crate::ui::kit::{self, Tone, caption, small, strong};
use crate::ui::views::insight::metered;
use crate::ui::{fmt, plots};

fn p99(m: &ArmMeans) -> String {
    format!(
        "{}{}",
        if m.p99_censored { "≥ " } else { "" },
        fmt::dur_ms(m.p99_ms)
    )
}

/// Every step of the proof: the operator it left, on both metrics and one scale, from the
/// run's operator to the final one, each kept or dropped and why.
pub fn steps(steps: &[ProveStep], total: Option<(&ArmMeans, &ArmMeans)>) -> Option<View> {
    if steps.is_empty() {
        return None;
    }
    let arms: Vec<&ArmMeans> = steps
        .iter()
        .filter(|s| s.pairs_count > 0)
        .flat_map(|s| [&s.baseline, &s.candidate])
        .chain(total.into_iter().flat_map(|(a, b)| [a, b]))
        .collect();
    // A replay's goodput is given by its arrivals: how long a unit of work takes stands there
    // when the application labels its work.
    let units = arms.iter().any(|a| a.unit_mean_ms.is_some());
    let main = move |a: &ArmMeans| {
        if units {
            a.unit_mean_ms.unwrap_or_default()
        } else {
            a.goodput_ops_per_s
        }
    };
    let shown = move |a: &ArmMeans| {
        if units {
            fmt::dur_ms(main(a))
        } else {
            format!("{}/s", fmt::compact(main(a)))
        }
    };
    let main_top = arms.iter().map(|a| main(a)).fold(1e-9, f64::max);
    let p99_top = arms.iter().map(|a| a.p99_ms).fold(1e-9, f64::max);
    let bars = move |m: &ArmMeans, tok: &'static str| {
        view()
            .flex_row()
            .gap_3()
            .child(metered(main(m) / main_top, tok, shown(m)))
            .child(metered(m.p99_ms / p99_top, tok, p99(m)))
    };
    let first = steps.iter().find(|s| s.pairs_count > 0);
    let row = |label: String, what: String, tone: Tone, m: Option<&ArmMeans>, tok, why: String| {
        view()
            .gap_1()
            .py_1()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(kit::dot(move || tone))
                    .child(strong(label))
                    .child(small(what).selectable(true)),
            )
            .child(m.map(|m| bars(m, tok)))
            .child((!why.is_empty()).then(|| small(why).selectable(true)))
    };
    Some(
        view()
            .gap_1()
            .test_id("prove-steps")
            .child(caption(tr("prove.steps")))
            .child(
                view()
                    .flex_row()
                    .gap_3()
                    .child(
                        small(tr(if units {
                            "metric.unit_mean"
                        } else {
                            "metric.goodput"
                        }))
                        .flex_1(),
                    )
                    .child(small(tr("metric.p99")).flex_1()),
            )
            .child(first.map(|s| {
                row(
                    tr("prove.step_run").to_owned(),
                    String::new(),
                    Tone::Neutral,
                    Some(&s.baseline),
                    "series-a",
                    String::new(),
                )
            }))
            .children(steps.iter().enumerate().map(|(i, s)| {
                let (tone, key) = match s.outcome {
                    StepOutcome::Kept => (Tone::Ok, "prove.kept"),
                    StepOutcome::TradeOff => (Tone::Warn, "prove.not_kept"),
                    StepOutcome::Dropped => (Tone::Neutral, "prove.dropped"),
                };
                row(
                    format!("{}. {} — {}", i + 1, finding_title(&s.finding), tr(key)),
                    s.change.join(" "),
                    tone,
                    (s.pairs_count > 0).then_some(&s.candidate),
                    if s.outcome == StepOutcome::Kept {
                        "series-b"
                    } else {
                        "inconclusive"
                    },
                    core_text(&s.why),
                )
                .test_id(&format!("prove-step-{i}"))
            }))
            .child(total.map(|(a, b)| {
                row(
                    tr("prove.total").to_owned(),
                    format!("{} → {} · p99 {} → {}", shown(a), shown(b), p99(a), p99(b)),
                    Tone::Info,
                    Some(b),
                    "series-b",
                    String::new(),
                )
                .test_id("prove-total")
            })),
    )
}

/// The time each stage takes of the mean operation, before (A) and after (B) in the colours the
/// other charts of a proof give them, with the change and its
/// 95 % interval.
pub fn stages(v: &[StageDelta]) -> Option<View> {
    let v: Vec<&StageDelta> = v
        .iter()
        .filter(|s| s.baseline_ms.max(s.candidate_ms) >= 0.005)
        .collect();
    if v.is_empty() {
        return None;
    }
    let max = v
        .iter()
        .map(|s| s.baseline_ms.max(s.candidate_ms))
        .fold(1e-9, f64::max);
    let signed = |ms: f64| {
        let sign = if ms < 0.0 { "−" } else { "+" };
        format!("{sign}{}", fmt::dur_ms(ms.abs()))
    };
    Some(
        view()
            .gap_1()
            .test_id("prove-stages")
            .child(caption(tr("prove.stages")))
            .children(v.into_iter().map(|s| {
                let c = &s.change_ms;
                let certain = c.low > 0.0 || c.high < 0.0;
                let better = c.estimate < 0.0;
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(small(stage(&s.stage)).w(px(120.0)).number_of_lines(1))
                    .child(
                        view()
                            .flex_1()
                            .gap(px(2.0))
                            .child(metered(
                                s.baseline_ms / max,
                                "series-a",
                                format!("A {}", fmt::dur_ms(s.baseline_ms)),
                            ))
                            .child(metered(
                                s.candidate_ms / max,
                                "series-b",
                                format!("B {}", fmt::dur_ms(s.candidate_ms)),
                            )),
                    )
                    .child(
                        small(format!(
                            "{} [{}, {}]",
                            signed(c.estimate),
                            signed(c.low),
                            signed(c.high)
                        ))
                        .w(px(230.0))
                        .tabular_nums()
                        .text_color(move || {
                            if !certain {
                                Tone::Neutral.color()
                            } else if better {
                                Tone::Ok.color()
                            } else {
                                Tone::Warn.color()
                            }
                        }),
                    )
            })),
    )
}

/// What `objective` is called.
pub fn objective_key(objective: ProveObjective) -> &'static str {
    match objective {
        ProveObjective::Goodput => "metric.goodput",
        ProveObjective::P99 => "metric.p99",
        ProveObjective::UnitMean => "metric.unit_mean",
        ProveObjective::Failures => "metric.failed_ops",
    }
}

/// A sizing sweep: the objective and the other metric at each value tried, whose readout says
/// how much was throttled and sent there.
pub fn sizing(v: &[SizingView], path: Option<&str>, objective: ProveObjective) -> Option<View> {
    let unit = match objective {
        ProveObjective::Goodput => Unit::Rate,
        ProveObjective::P99 | ProveObjective::UnitMean => Unit::Ms,
        ProveObjective::Failures => Unit::Share,
    };
    let main = plots::sizing(v, unit, false)?;
    // Beside a unit's time, its p99: a time too.
    let other_unit = if objective == ProveObjective::P99 {
        Unit::Rate
    } else {
        Unit::Ms
    };
    let other = plots::sizing(v, other_unit, true);
    let heading = match path {
        Some(path) => trf("plot.sizing_of", &[&path]),
        None => tr("plot.sizing").to_owned(),
    };
    // The objective's is the sweep itself; the other says which metric it is.
    let name = if objective == ProveObjective::P99 {
        "metric.goodput"
    } else {
        "metric.p99"
    };
    Some(
        view()
            .gap_2()
            .test_id("prove-sizing")
            .child(chart(heading.clone(), 120.0, move || Some(main.clone())))
            .child(other.map(|p| {
                chart(format!("{heading} · {}", tr(name)), 90.0, move || {
                    Some(p.clone())
                })
            })),
    )
}
