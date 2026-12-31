//! Compare: two runs, or several operators run on one workload, side by side: the key numbers
//! with the change against the first (latency to p99.9, requests, retries, failures and
//! throttled responses), their goodput, p99 and requests over time and latency tails drawn on
//! one chart each, where the time went, the findings, each backend API's requests and TTFB p99,
//! and how each operator differs from the first.

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;

use super::profile::{stage_bar, verdict_badge};
use super::shell::{Pane, idle, page, veiled};

use crate::ui::chart::chart;
use crate::ui::data::{self, ProfileModel};
use crate::ui::fmt;
use crate::ui::i18n::{core_text, finding_title, tr};
use crate::ui::kit::{caption, empty, mono, section, small, strong};
use crate::ui::plots;
use crate::ui::store::store;

pub fn compare() -> impl IntoElement {
    let s = store();
    let pane = computed(move || {
        Pane::of(
            s.compared.with(|ms| ms.len() >= 2),
            s.loading.get(),
            s.veil.get(),
        )
    });
    dynamic(move || {
        let (ms, pane) = (s.compared.get(), pane.get());
        untracked(|| {
            if ms.len() < 2 {
                idle(pane, || empty(tr("compare.none"), tr("compare.none_hint"))).into_element()
            } else {
                veiled(
                    s,
                    page(
                        view()
                            .child(table(&ms))
                            .child(stage_changes(&ms))
                            .child(overlays(&ms))
                            .child(api_table(&ms)),
                    ),
                )
                .into_element()
            }
        })
    })
}

/// Each run's change by stage against the first (C6), in time per operation: a bar to the
/// left for less time, to the right for more, all on one scale.
fn stage_changes(ms: &[Rc<ProfileModel>]) -> Option<View> {
    use crate::report::charts::stage_changes as changes;
    let names = names(ms);
    let runs: Vec<(String, Vec<crate::report::charts::StageChange>)> = ms[1..]
        .iter()
        .zip(&names[1..])
        .map(|(m, name)| (name.clone(), changes(&ms[0].stage_ms, &m.stage_ms)))
        .filter(|(_, c)| !c.is_empty())
        .collect();
    let max = runs
        .iter()
        .flat_map(|(_, c)| c.iter().map(|x| x.change_ms().abs()))
        .fold(0.0, f64::max);
    if runs.is_empty() || max <= 0.0 {
        return None;
    }
    let half: f32 = if crate::ui::kit::in_terminal() {
        96.0
    } else {
        120.0
    };
    let bar_h = crate::ui::kit::bar_h(8.0);
    let mut v = section(tr("compare.stage_change")).test_id("compare-stage-change");
    for (id, c) in runs {
        let mut block = view()
            .gap(px(2.0))
            .role(AccessibilityRole::Image)
            .label(plots::stage_change_summary(&id, &c))
            .child(small(id.clone()).tabular_nums().number_of_lines(1));
        for x in c {
            let d = x.change_ms();
            let w = ((d.abs() / max) as f32 * half).max(if d == 0.0 { 0.0 } else { 1.0 });
            let bar = move || {
                view()
                    .w(px(w))
                    .h(px(bar_h))
                    .rounded(px(2.0))
                    .bg(crate::ui::kit::token("series-a"))
            };
            let sign = if d < 0.0 { "−" } else { "+" };
            block = block.child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        caption(
                            crate::ui::i18n::tr_dyn(&format!("stage.{}", x.key))
                                .map(str::to_owned)
                                .unwrap_or_else(|| x.key.clone()),
                        )
                        .w(px(HEAD))
                        .number_of_lines(1),
                    )
                    .child(
                        view()
                            .w(px(half))
                            .flex_row()
                            .justify_end()
                            .child((d < 0.0).then(bar)),
                    )
                    .child(
                        view()
                            .w(px(1.0))
                            .h(px(bar_h + 4.0))
                            .bg(move || theme().border),
                    )
                    .child(view().w(px(half)).flex_row().child((d > 0.0).then(bar)))
                    .child(
                        small(format!("{sign}{}", fmt::dur_ms(d.abs())))
                            .tabular_nums()
                            .number_of_lines(1),
                    ),
            );
        }
        v = v.child(block);
    }
    Some(v.child(small(tr("compare.stage_change_note"))))
}

/// Their goodput, p99 and requests over time and their latency tails, one line per run.
fn overlays(ms: &[Rc<ProfileModel>]) -> View {
    let refs: Vec<&ProfileModel> = ms.iter().map(|m| &**m).collect();
    let ops = plots::goodput_overlay(&refs);
    let p99 = plots::p99_overlay(&refs);
    let reqs = plots::requests_overlay(&refs);
    let tail = plots::tail_overlay(&refs);
    section("")
        .test_id("compare-charts")
        .child(small(tr("compare.note")).test_id("compare-note"))
        .child(ops.map(|p| chart(tr("compare.goodput"), 120.0, move || Some(p.clone()))))
        .child(p99.map(|p| {
            view()
                .test_id("compare-p99")
                .child(chart(tr("compare.p99"), 110.0, move || Some(p.clone())))
        }))
        .child(reqs.map(|p| {
            view().test_id("compare-requests").child(chart(
                tr("compare.requests"),
                110.0,
                move || Some(p.clone()),
            ))
        }))
        .child(tail.map(|p| chart(tr("compare.cdf"), 150.0, move || Some(p.clone()))))
}

/// Each backend API: its requests and TTFB p99 in every run, the change against the first.
fn api_table(ms: &[Rc<ProfileModel>]) -> Option<View> {
    let plain: Vec<ProfileModel> = ms.iter().map(|m| (**m).clone()).collect();
    let apis = data::compare_apis(&plain);
    if apis.is_empty() {
        return None;
    }
    let change =
        |v: f64, base: f64| -> Option<String> { (base > 0.0).then(|| fmt::delta(v / base - 1.0)) };
    let min_w = HEAD + ms.len() as f32 * (COL + 8.0);
    let mut inner = view()
        .role(AccessibilityRole::Table)
        .label(tr("compare.apis"))
        .min_w(px(min_w))
        .child(
            row("").children(
                names(ms)
                    .into_iter()
                    .map(|n| cell(strong(n).number_of_lines(1))),
            ),
        );
    for a in &apis {
        let base_n = a.requests_count[0] as f64;
        let base_t = a.ttfb_p99_ms[0];
        inner =
            inner.child(
                row(a.api.clone()).children(
                    a.requests_count.iter().zip(&a.ttfb_p99_ms).enumerate().map(
                        |(i, (n, ttfb))| {
                            let d = (i > 0).then(|| change(*n as f64, base_n)).flatten();
                            let dt = (i > 0).then(|| change(*ttfb, base_t)).flatten();
                            cell(view().gap(px(2.0)).child(pair(fill_req(*n), d)).child(pair(
                                if *n > 0 {
                                    format!("{} {}", tr("compare.ttfb_p99"), fmt::dur_ms(*ttfb))
                                } else {
                                    "—".to_owned()
                                },
                                dt,
                            )))
                        },
                    ),
                ),
            );
    }
    Some(
        section(tr("compare.apis"))
            .test_id("compare-apis")
            .child(scroll().horizontal().min_w(px(0.0)).child(inner)),
    )
}

fn fill_req(n: u64) -> String {
    crate::ui::i18n::trf("compare.requests_of", &[&fmt::count(n)])
}

/// A value and, muted beside it, its change against the first run.
fn pair(v: String, d: Option<String>) -> View {
    view()
        .flex_row()
        .gap_2()
        .child(text(v).text_size(px(13.0)).tabular_nums())
        .child(d.map(|d| {
            text(d)
                .text_size(px(11.0))
                .tabular_nums()
                .text_color(move || theme().muted_foreground)
        }))
}

/// The runs' short names, as the sidebar and the charts write them (whole ids when two are
/// alike).
fn names(ms: &[Rc<ProfileModel>]) -> Vec<String> {
    plots::compact_run_labels(&ms.iter().map(|m| &**m).collect::<Vec<_>>())
}

const COL: f32 = 170.0;
const HEAD: f32 = 120.0;

fn cell(content: impl IntoElement) -> View {
    view()
        .role(AccessibilityRole::Cell)
        .w(px(COL))
        .flex_shrink_0()
        .min_w(px(0.0))
        .child(content)
}

fn row(label: impl IntoReactive<SharedString>) -> View {
    view()
        .role(AccessibilityRole::Row)
        .flex_row()
        .items_center()
        .gap_2()
        .py_1()
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w(px(HEAD))
                .flex_shrink_0()
                .child(caption(label).number_of_lines(1)),
        )
}

fn value(key: &str, v: f64) -> String {
    match key {
        "goodput" | "requests_per_s" => format!("{}/s", fmt::compact(v)),
        "bandwidth" => format!("{} MiB/s", fmt::sig3(v)),
        "p50" | "p99" | "p999" => fmt::dur_ms(v),
        "failed" | "retries" | "throttled_count" => format!("{:.1}/s", v.max(0.0)),
        _ => fmt::ratio(v),
    }
}

/// The row label of a compared metric.
fn label(key: &str) -> &'static str {
    tr(match key {
        "goodput" => "metric.goodput",
        "bandwidth" => "metric.bandwidth",
        "requests_per_s" => "compare.requests_per_s",
        "p50" => "metric.p50",
        "p99" => "metric.p99",
        "p999" => "metric.p999",
        "errors" => "metric.errors",
        "failed" => "compare.failed",
        "retries" => "compare.retries",
        "throttled_count" => "compare.throttled_count",
        _ => "metric.throttled",
    })
}

/// Whether production got better from one trace to the next, first on the page.
fn production(c: &crate::analysis::change::ProductionChange) -> View {
    use crate::analysis::change::ChangeVerdict;
    use crate::ui::kit::Tone;
    let (key, tone) = match c.verdict {
        ChangeVerdict::Improved => ("compare.improved", Tone::Ok),
        ChangeVerdict::Unchanged => ("compare.unchanged", Tone::Neutral),
        ChangeVerdict::Worse => ("compare.worse", Tone::Warn),
        ChangeVerdict::NotComparable => ("compare.not_comparable", Tone::Warn),
    };
    let numbers: Vec<String> = [("p50", c.p50), ("p99", c.p99)]
        .into_iter()
        .filter_map(|(name, i)| {
            let i = i?;
            let (e, l, h) = (
                fmt::delta(i.estimate),
                fmt::delta(i.low),
                fmt::delta(i.high),
            );
            Some(format!("{name} {e} [{l}, {h}]"))
        })
        .collect();
    crate::ui::kit::panel()
        .px_3()
        .py_2()
        .gap_1()
        .test_id("compare-production")
        .child(strong(tr(key)).text_color(move || tone.color()))
        .child((!numbers.is_empty()).then(|| small(numbers.join(" · ")).selectable(true)))
        .child(
            (c.of == crate::analysis::change::Compared::Units)
                .then(|| small(tr("compare.by_unit"))),
        )
        .children(
            c.reasons
                .iter()
                .map(|r| small(core_text(r)).selectable(true)),
        )
        .child(small(tr("compare.production_note")))
}

fn table(ms: &[Rc<ProfileModel>]) -> View {
    let plain: Vec<ProfileModel> = ms.iter().map(|m| (**m).clone()).collect();
    let diffs = data::compare_differences(&store().app(), &plain);
    let change = data::compare_change(&store().app(), &plain);
    let names = names(ms);
    let first = plain[0].operator.clone();
    let min_w = HEAD + ms.len() as f32 * (COL + 8.0);
    let mut inner = view()
        .role(AccessibilityRole::Table)
        .label(tr("compare.title"))
        .min_w(px(min_w))
        .child(row("").children(ms.iter().enumerate().map(|(i, m)| {
            let tok = plots::SERIES[i % plots::SERIES.len()];
            cell(
                view()
                    .gap(px(2.0))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(crate::ui::kit::swatch(tok))
                            .child(
                                strong(names[i].clone())
                                    .number_of_lines(1)
                                    .test_id(&format!("compare-col{i}-{}", m.id)),
                            ),
                    )
                    .child(small(m.operator_ref.clone()).number_of_lines(1))
                    .child(
                        small(format!("{} · {}", m.preset, fmt::clock_s(m.window_s)))
                            .number_of_lines(1),
                    )
                    .child(verdict_badge(m.verdict)),
            )
        })));
    for r in data::compare_rows(&plain) {
        let base = r.values[0];
        inner = inner.child(
            row(label(r.key))
                .test_id(&format!("compare-row-{}", r.key))
                .children(r.values.iter().enumerate().map(|(i, v)| {
                    // Shares (errors, throttled) change by percentage points; the others by ratio
                    // (none against a first run of zero: from 0 to 12 retries is no percentage).
                    let share = matches!(r.key, "errors" | "throttled");
                    let shown = if share {
                        fmt::points(v - base)
                    } else if base > 0.0 {
                        fmt::delta(v / base - 1.0)
                    } else if *v == base {
                        fmt::delta(0.0)
                    } else {
                        String::new()
                    };
                    // Neutral: one run each side, so a change is not yet better or worse (run-to-run
                    // noise is in it); the note under the table points to prove.
                    cell(
                        view()
                            .flex_row()
                            .gap_2()
                            .child(text(value(r.key, *v)).text_size(px(13.0)).tabular_nums())
                            .child((i > 0).then(|| {
                                text(shown.clone())
                                    .text_size(px(11.0))
                                    .tabular_nums()
                                    .text_color(move || theme().muted_foreground)
                            })),
                    )
                })),
        );
    }
    let inner = inner
        .child(row(tr("profile.time")).children(ms.iter().map(|m| cell(stage_bar(&m.stages)))))
        .child(row(tr("compare.findings")).children(ms.iter().map(|m| {
            cell(
                view().gap(px(2.0)).children(
                    m.findings
                        .iter()
                        .take(4)
                        .map(|f| small(finding_title(&f.code)).number_of_lines(1)),
                ),
            )
        })))
        .child(
            row(tr("compare.operator")).children(ms.iter().enumerate().map(|(i, m)| {
                let toml = if i == 0 {
                    tr("compare.baseline").to_owned()
                } else {
                    let (_, toml) = data::diff(&first, &m.operator);
                    if toml.trim().is_empty() {
                        tr("compare.same").to_owned()
                    } else {
                        toml
                    }
                };
                cell(mono(toml).selectable(true))
            })),
        );
    crate::ui::kit::section_first("")
        .test_id("compare-table")
        .child(change.map(|c| production(&c)))
        .child((!diffs.is_empty()).then(|| {
            crate::ui::kit::panel()
                .px_3()
                .py_2()
                .gap_1()
                .test_id("compare-differences")
                .children(diffs.into_iter().map(|d| {
                    small(core_text(&d))
                        .text_color(move || crate::ui::kit::Tone::Warn.color())
                        .selectable(true)
                }))
        }))
        .child(scroll().horizontal().min_w(px(0.0)).child(inner))
}
